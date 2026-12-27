//! Ob query — file, cwd, volume label and FSCK status.

use crate::object::types::ObInfoClass;
use crate::syscall::{err_to_u64, SyscallError, copy_from_user, copy_to_user};
use crate::scheduler;
use crate::syscall::ob::types::{ObFileInfo, ObFileSecurity};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::File as u32
        || info_class == ObInfoClass::ReadContent as u32
        || info_class == ObInfoClass::VolumeLabel as u32
        || info_class == ObInfoClass::Cwd as u32
        || info_class == ObInfoClass::FsckStatus as u32
        || info_class == ObInfoClass::FsckStatusDeep as u32
        || info_class == ObInfoClass::FileSecurity as u32
        || info_class == ObInfoClass::Xattr as u32
        || info_class == ObInfoClass::IoCompletion as u32
}

/// Re-check the live VFS DACL of the object's path before answering a query.
///
/// A handle carries the access granted at open time, but the descriptor may
/// have changed. `revalidate_path` reports the denial to the Event Bus (#44).
fn revalidate_query(entry: &crate::handle::HandleEntry, access: u32) -> Result<(), SyscallError> {
    if !entry.has_ob_object() {
        return Ok(());
    }
    let Some(obj) = crate::object::ob_lookup(entry.object_id) else {
        return Ok(());
    };
    let Some(path) = obj.name_str().strip_prefix("\\Global\\FileSystem\\") else {
        return Ok(());
    };
    if path.is_empty() {
        return Ok(());
    }
    let token = crate::security::current_token();
    match crate::syscall::revalidate_path(&token, path, access) {
        Some(true) => Ok(()),
        Some(false) => Err(SyscallError::Acces),
        None => Err(SyscallError::NoEnt),
    }
}

/// Dispatch the `fs` info classes.
pub(super) fn dispatch(
    info_class: u32,
    fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    // #1105: a file/dir object opened on a volume that was unmounted (and
    // possibly remounted under the same letter) is stale.
    if matches!(
        entry.obj_type(),
        Some(crate::object::ObType::Filesystem) | Some(crate::object::ObType::Directory)
    ) && !entry.fs_mount_valid()
    {
        return err_to_u64(SyscallError::BadF);
    }
    match info_class {
        _ if info_class == ObInfoClass::File as u32 => {
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            if let Err(e) = revalidate_query(&entry, crate::security::acl::ACCESS_READ) {
                return err_to_u64(e);
            }
            let drive = entry.drive().unwrap_or(0);
            let inode = entry.native_id().unwrap_or(0) as u32;
            let size = crate::globals::with_vfs(|vfs| {
                vfs.stat(drive as usize, inode).map(|n| n.size).unwrap_or(0)
            });
            let fi = ObFileInfo {
                size: size as u64,
                drive,
                inode,
                padding: [0u8; 3],
            };
            let sz = core::mem::size_of::<ObFileInfo>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let bytes = unsafe {
                core::slice::from_raw_parts(&fi as *const ObFileInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::FileSecurity as u32 => {
            match entry.obj_type() {
                Some(crate::object::ObType::Filesystem)
                | Some(crate::object::ObType::Directory) => {}
                _ => return err_to_u64(SyscallError::Inval),
            }
            if let Err(e) = revalidate_query(&entry, crate::security::acl::ACCESS_READ) {
                return err_to_u64(e);
            }
            let drive = entry.drive().unwrap_or(0);
            let inode = entry.native_id().unwrap_or(0) as u32;
            let (security_id, bytes) = crate::globals::with_vfs(|vfs| {
                (
                    vfs.security_id(drive as usize, inode),
                    vfs.security_bytes(drive as usize, inode),
                )
            });
            let (sd, is_default) = match bytes {
                Some(raw) => match crate::security::acl::deserialize_security_descriptor(&raw) {
                    Some(sd) => (sd, false),
                    None => return err_to_u64(SyscallError::Io),
                },
                None => (crate::security::access::default_vfs_descriptor(), true),
            };
            let mut info = ObFileSecurity {
                security_id,
                owner_len: 0,
                group_len: 0,
                flags: if is_default { 1 } else { 0 },
                owner: [0u8; 40],
                group: [0u8; 40],
            };
            if let Some(owner) = sd.owner {
                info.owner_len = owner.write_binary(&mut info.owner) as u8;
            }
            if let Some(group) = sd.group {
                info.group_len = group.write_binary(&mut info.group) as u8;
            }
            if sd.dacl.is_some() {
                info.flags |= 2;
            }
            let sz = core::mem::size_of::<ObFileSecurity>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }
            let raw = unsafe {
                core::slice::from_raw_parts(
                    &info as *const ObFileSecurity as *const u8,
                    sz,
                )
            };
            if copy_to_user(buf_ptr, raw).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::ReadContent as u32 => {
            if entry.obj_type() == Some(crate::object::ObType::Filesystem)
                && entry.access & crate::security::acl::ACCESS_READ == 0
            {
                return err_to_u64(SyscallError::Acces);
            }
            // #1001: the handle mask is not enough; revalidate the live VFS
            // path (DACL + traversal) before reading, as write/delete do.
            if let Err(e) = revalidate_query(&entry, crate::security::acl::ACCESS_READ) {
                return err_to_u64(e);
            }
            let (drive_idx, inode_num, handle_offset) = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    let e = ep.handle_table[fd as usize];
                    if e.has_ob_object() {
                        if let Some(obj) = crate::object::ob_lookup(e.object_id) {
                            if obj.obj_type == crate::object::ObType::Filesystem {
                                return ((obj.flags & 0xFF) as usize, obj.native_id as u32, e.offset);
                            }
                        }
                    }
                    if let Some(ot) = e.obj_type() {
                        if ot == crate::object::ObType::Filesystem {
                            return (e.drive().unwrap_or(0) as usize, e.native_id().unwrap_or(0) as u32, e.offset);
                        }
                    }
                }
                (usize::MAX, 0, 0)
            });
            if drive_idx == usize::MAX {
                return err_to_u64(SyscallError::Inval);
            }
            let mut temp_buf = alloc::vec![0u8; buf_size];
            let result =
                crate::globals::read(drive_idx, inode_num, handle_offset, &mut temp_buf);
            match result {
                Ok(bytes_read) => {
                    if copy_to_user(buf_ptr, &temp_buf[..bytes_read]).is_err() {
                        return err_to_u64(SyscallError::Fault);
                    }
                    crate::hal::without_interrupts(|| {
                        let s = scheduler::current_scheduler();
                        let mut lock = s.lock();
                        if let Some(ep) = lock.current_eprocess_mut() {
                            ep.handle_table[fd as usize].offset += bytes_read as u64;
                        }
                    });
                    bytes_read as u64
                }
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObInfoClass::VolumeLabel as u32 => {
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_byte = entry.drive().unwrap_or(0xFF);
            if drive_byte == 0xFF {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_char = (b'A' + drive_byte) as char;
            let result = crate::globals::with_vfs(|vfs| {
                vfs.volume_label(drive_char)
            });
            match result {
                Ok(label) => {
                    let bytes = label.as_bytes();
                    let copy_len = bytes.len().min(buf_size.saturating_sub(1));
                    let mut out = alloc::vec::Vec::with_capacity(copy_len + 1);
                    out.extend_from_slice(&bytes[..copy_len]);
                    out.push(0);
                    if copy_to_user(buf_ptr, &out).is_err() {
                        return err_to_u64(SyscallError::Fault);
                    }
                    copy_len as u64
                }
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObInfoClass::Cwd as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 8 {
                return err_to_u64(SyscallError::Inval);
            }
            let (drive, path) = crate::scheduler::get_current_cwd();
            let full = alloc::format!("{}:{}", (b'A' + drive) as char, path);
            let bytes = full.as_bytes();
            let copy_len = bytes.len().min(buf_size.saturating_sub(1));
            let mut out = alloc::vec::Vec::with_capacity(copy_len + 1);
            out.extend_from_slice(&bytes[..copy_len]);
            out.push(0);
            if copy_to_user(buf_ptr, &out).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            copy_len as u64
        }
        _ if info_class == ObInfoClass::FsckStatus as u32
            || info_class == ObInfoClass::FsckStatusDeep as u32 =>
        {
            let deep = info_class == ObInfoClass::FsckStatusDeep as u32;
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_byte = entry.drive().unwrap_or(0xFF);
            if drive_byte == 0xFF {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_char = (b'A' + drive_byte) as char;
            let stat = crate::globals::with_vfs(|vfs| {
                let mut result = crate::fs::fsck::FsckStatsRaw {
                    total_blocks: 0, used_blocks: 0, free_blocks: 0,
                    total_nodes: 0, total_dirs: 0, total_files: 0,
                    errors: 0, warnings: 0, repaired: 0,
                };
                let drive_idx = match crate::fs::vfs::Vfs::drive_index(drive_char) {
                    Some(idx) => idx,
                    None => return result,
                };
                if let Some(mut fs) = vfs.drive_guard(drive_idx) {
                    let _ = fs.fsck(false, deep, &mut result);
                }
                result
            });
            let sz = core::mem::size_of::<crate::fs::fsck::FsckStatsRaw>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let bytes = unsafe {
                core::slice::from_raw_parts(&stat as *const _ as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::IoCompletion as u32 => {
            if buf_size < 16 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut id_buf = [0u8; 8];
            if copy_from_user(&mut id_buf, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let id = u64::from_le_bytes(id_buf);
            match crate::fs::async_io::take_completion(id) {
                Ok(done) => {
                    let total = 16 + done.data.len();
                    if total > buf_size {
                        // Put it back so the caller can retry with a bigger
                        // buffer: completions are one-shot.
                        let _ = crate::fs::async_io::requeue_completion(done);
                        return err_to_u64(SyscallError::NoMem);
                    }
                    let mut out = alloc::vec![0u8; total];
                    out[0..8].copy_from_slice(&id.to_le_bytes());
                    out[8..12].copy_from_slice(&done.status.to_le_bytes());
                    out[12..16].copy_from_slice(&(done.bytes).to_le_bytes());
                    out[16..].copy_from_slice(&done.data);
                    if copy_to_user(buf_ptr, &out).is_err() {
                        return err_to_u64(SyscallError::Fault);
                    }
                    total as u64
                }
                Err(crate::fs::async_io::AsyncError::Pending) => err_to_u64(SyscallError::Again),
                Err(crate::fs::async_io::AsyncError::NotFound) => err_to_u64(SyscallError::NoEnt),
            }
        }
        _ if info_class == ObInfoClass::Xattr as u32 => {
            match entry.obj_type() {
                Some(crate::object::ObType::Filesystem)
                | Some(crate::object::ObType::Directory) => {}
                _ => return err_to_u64(SyscallError::Inval),
            }
            if entry.access & crate::security::acl::ACCESS_READ == 0 {
                return err_to_u64(SyscallError::Acces);
            }
            if let Err(e) = revalidate_query(&entry, crate::security::acl::ACCESS_READ) {
                return err_to_u64(e);
            }
            if buf_size < 1 {
                return err_to_u64(SyscallError::Inval);
            }
            let hdr_len = buf_size.min(65);
            let mut payload = [0u8; 65];
            if copy_from_user(&mut payload[..hdr_len], buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let op = payload[0];
            let raw_name = &payload[1..hdr_len];
            let name = match core::str::from_utf8(raw_name) {
                Ok(s) => s.trim_end_matches('\0'),
                Err(_) => return err_to_u64(SyscallError::Inval),
            };
            let drive = entry.drive().unwrap_or(0);
            let inode = entry.native_id().unwrap_or(0) as u32;
            let mut out = [0u8; 1024];
            let result = match op {
                0 => {
                    if name.is_empty() {
                        return err_to_u64(SyscallError::Inval);
                    }
                    crate::globals::get_xattr(drive as usize, inode, name, &mut out)
                }
                1 => crate::globals::list_xattr(drive as usize, inode, &mut out),
                _ => return err_to_u64(SyscallError::Inval),
            };
            match result {
                Ok(n) if n <= buf_size => {
                    if copy_to_user(buf_ptr, &out[..n]).is_err() {
                        return err_to_u64(SyscallError::Fault);
                    }
                    n as u64
                }
                Ok(_) => err_to_u64(SyscallError::NoMem),
                Err(e) => err_to_u64(crate::syscall::vfs_err_to_syscall(e)),
            }
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
