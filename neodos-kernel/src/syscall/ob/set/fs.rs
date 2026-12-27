//! Ob set — VFS rename/write/cwd/volume-label, file create/delete, FSCK.

use crate::object::types::ObSetInfoClass;
use crate::syscall::{err_to_u64, vfs_err_to_syscall, SyscallError, copy_from_user, copy_to_user};
use crate::scheduler;
use crate::syscall::resolve_chdir_target;
use crate::syscall::util::copy_user_string;
use alloc::string::ToString;

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObSetInfoClass::VfsRename as u32
        || info_class == ObSetInfoClass::WriteContent as u32
        || info_class == ObSetInfoClass::SetCwd as u32
        || info_class == ObSetInfoClass::SetVolumeLabel as u32
        || info_class == ObSetInfoClass::FileSeek as u32
        || info_class == ObSetInfoClass::FileCreate as u32
        || info_class == ObSetInfoClass::FileDelete as u32
        || info_class == ObSetInfoClass::FsckRepair as u32
        || info_class == ObSetInfoClass::FlushFile as u32
        || info_class == ObSetInfoClass::DosDeviceMap as u32
        || info_class == ObSetInfoClass::Xattr as u32
        || info_class == ObSetInfoClass::AsyncRead as u32
        || info_class == ObSetInfoClass::AsyncWrite as u32
        || info_class == ObSetInfoClass::StorageMount as u32
        || info_class == ObSetInfoClass::StorageFormat as u32
        || info_class == ObSetInfoClass::StoragePartition as u32
}

/// Registry key (under the Software hive) that overrides the extension map.
///
/// Values are `REG_DWORD` POSIX modes named after the extension without the
/// dot (`nxe`, `txt`, `toml`, ...), e.g. 493 = 0o755 (#45).
const FILE_PERMISSIONS_KEY: &str = "NeoDOS\\Security\\FilePermissions";

fn extension_of(path: &str) -> Option<alloc::string::String> {
    let name = path.rsplit(['\\', '/']).next()?;
    let (_, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 16 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn registry_file_mode(ext: &str) -> Option<u32> {
    let root = crate::cm::cm_hive_root_native_id("\\Registry\\Machine\\Software")?;
    let key = crate::cm::cm_open_key(root, FILE_PERMISSIONS_KEY).ok()?;
    let value = crate::cm::cm_query_value(key, ext).ok()?;
    if value.value_type == crate::cm::hive::REG_DWORD {
        value.as_dword()
    } else {
        None
    }
}

/// POSIX mode for a newly created file: Registry override, then built-ins.
pub(crate) fn default_file_mode(path: &str) -> Option<u32> {
    let ext = extension_of(path)?;
    registry_file_mode(&ext)
        .or_else(|| crate::security::access::default_mode_for_extension(&ext))
}

/// Descriptor for a file being created: extension defaults for a new file,
/// otherwise the parent's descriptor (existing files keep inheritance).
pub(crate) fn new_file_descriptor(
    path: &str,
    existed: bool,
    parent: Option<&[u8]>,
    token: &crate::security::token::Token,
) -> crate::security::acl::SecurityDescriptor {
    if !existed {
        if let Some(mode) = default_file_mode(path) {
            return crate::security::access::descriptor_for_mode(token, mode);
        }
    }
    crate::security::access::child_descriptor(parent, token)
}

/// `FlushFileBuffers` needs a writable handle.
pub(crate) fn flush_access_allowed(access: u32) -> bool {
    access & crate::security::acl::ACCESS_WRITE != 0
}

/// Re-check the current DACL of an existing VFS path at operation time.
///
/// A handle carries the access granted at open time, but the descriptor may
/// have changed (or the handle may be reused after a rename). Mutations call
/// this before touching the file; `None` means the path no longer resolves
/// (the caller keeps the handle-based decision for unlinked handles).
pub(crate) fn revalidate_path( token: &crate::security::token::Token, path: &str, access: u32) -> Option<bool> {
    crate::globals::with_vfs(|vfs| {
        let (drive, node) = vfs.resolve_path(path).ok()?;
        let descriptor = vfs.security_bytes(drive, node.inode);
        let allowed = crate::security::access::vfs_access_check(
            token,
            descriptor.as_deref(),
            access,
        );
        if !allowed {
            crate::security::access::audit_vfs_denied(token, access, path);
        }
        Some(allowed)
    })
}

/// Dispatch the `fs` info classes.
pub(super) fn dispatch(
    info_class: u32,
    fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    // #1105: reject writes/renames/truncates through a handle whose volume was
    // unmounted or replaced.
    if matches!(
        entry.obj_type(),
        Some(crate::object::ObType::Filesystem) | Some(crate::object::ObType::Directory)
    ) && !entry.fs_mount_valid()
    {
        return err_to_u64(SyscallError::BadF);
    }
    match info_class {
        _ if info_class == ObSetInfoClass::VfsRename as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            if entry.access & crate::security::acl::ACCESS_DELETE == 0 {
                return err_to_u64(SyscallError::Acces);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            let obj_name = obj.name_str();
            if !obj_name.starts_with("\\Global\\FileSystem\\") {
                return err_to_u64(SyscallError::Inval);
            }
            let old_vfs_path = &obj_name["\\Global\\FileSystem\\".len()..];
            if old_vfs_path.is_empty() {
                return err_to_u64(SyscallError::Inval);
            }
            if crate::paths::is_runtime_immutable(old_vfs_path) {
                crate::security::access::audit_vfs_denied(
                    &crate::security::current_token(),
                    crate::security::acl::ACCESS_DELETE,
                    old_vfs_path,
                );
                return err_to_u64(SyscallError::Acces);
            }
            if revalidate_path(
                &crate::security::current_token(),
                old_vfs_path,
                crate::security::acl::ACCESS_DELETE,
            ) == Some(false)
            {
                return err_to_u64(SyscallError::Acces);
            }
            let new_path = {
                let mut tmp = [0u8; 256];
                let copy_len = buf_size.min(255);
                if copy_from_user(&mut tmp[..copy_len], buf_ptr).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                match core::str::from_utf8(&tmp[..copy_len]) {
                    Ok(s) => s.to_string(),
                    Err(_) => return err_to_u64(SyscallError::Inval),
                }
            };
            if new_path.is_empty() {
                return err_to_u64(SyscallError::Inval);
            }
            if crate::paths::is_runtime_immutable(&new_path) {
                crate::security::access::audit_vfs_denied(
                    &crate::security::current_token(),
                    crate::security::acl::ACCESS_DELETE,
                    &new_path,
                );
                return err_to_u64(SyscallError::Acces);
            }
            // A rename must not replace a protected target without DELETE on
            // that target. Checking only the source handle would allow
            // renaming an unprotected file over roots.der/SOFTWARE.hiv.
            let token = crate::security::current_token();
            let target_allowed = crate::globals::with_vfs(|vfs| {
                match vfs.resolve_path(&new_path) {
                    Ok((drive, node)) => {
                        let sd = vfs.security_bytes(drive, node.inode);
                        Some(crate::security::access::vfs_access_check(
                            &token,
                            sd.as_deref(),
                            crate::security::acl::ACCESS_DELETE,
                        ))
                    }
                    Err(_) => None,
                }
            });
            if target_allowed == Some(false) {
                crate::security::access::audit_vfs_denied(
                    &token,
                    crate::security::acl::ACCESS_DELETE,
                    &new_path,
                );
                return err_to_u64(SyscallError::Acces);
            }
            match crate::globals::rename_path(old_vfs_path, &new_path) {
                Ok(_) => {
                    let _ = crate::object::namespace::ob_remove_object(obj_name);
                    let new_ob_name = alloc::format!("\\Global\\FileSystem\\{}", new_path);
                    let _ = crate::object::ob_set_object_name_trusted(entry.object_id, &new_ob_name);
                    {
                        let _ = crate::object::namespace::ob_create_directory_tree(&new_ob_name);
                    }
                    let _ = crate::object::namespace::ob_insert_object(&new_ob_name, entry.object_id);
                    0
                }
                Err(e) => err_to_u64(vfs_err_to_syscall(e)),
            }
        }
        _ if info_class == ObSetInfoClass::WriteContent as u32 => {
            if entry.obj_type() == Some(crate::object::ObType::Filesystem)
                && entry.access & crate::security::acl::ACCESS_WRITE == 0
            {
                return err_to_u64(SyscallError::Acces);
            }
            // #87: the `\Resource\` namespace is a read-only view. Reject writes
            // on the object name too, so a handle that somehow carried WRITE
            // still cannot mutate an installed package.
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                if crate::object::resource::is_resource_path(obj.name_str()) {
                    crate::security::access::audit_vfs_denied(
                        &crate::security::current_token(),
                        crate::security::acl::ACCESS_WRITE,
                        obj.name_str(),
                    );
                    return err_to_u64(SyscallError::Acces);
                }
            }
            // Revalidate the current DACL, not only the access granted at open.
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                let name = obj.name_str();
                if let Some(path) = name.strip_prefix("\\Global\\FileSystem\\") {
                    let token = crate::security::current_token();
                    if crate::paths::is_runtime_immutable(path) {
                        crate::security::access::audit_vfs_denied(
                            &token,
                            crate::security::acl::ACCESS_WRITE,
                            path,
                        );
                        return err_to_u64(SyscallError::Acces);
                    }
                    if revalidate_path(&token, path, crate::security::acl::ACCESS_WRITE) == Some(false) {
                        return err_to_u64(SyscallError::Acces);
                    }
                }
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
            if copy_from_user(&mut temp_buf, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let result =
                crate::globals::write(drive_idx, inode_num, handle_offset, &temp_buf);
            match result {
                Ok(bytes_written) => {
                    crate::hal::without_interrupts(|| {
                        let s = scheduler::current_scheduler();
                        let mut lock = s.lock();
                        if let Some(ep) = lock.current_eprocess_mut() {
                            ep.handle_table[fd as usize].offset += bytes_written as u64;
                        }
                    });
                    if bytes_written > 0 {
                        if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                            if let Some(p) = obj.name_str().strip_prefix("\\Global\\FileSystem\\") {
                                crate::fs::notify::modified(p);
                            }
                        }
                    }
                    bytes_written as u64
                }
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObSetInfoClass::FlushFile as u32 => {
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            if !flush_access_allowed(entry.access) {
                return err_to_u64(SyscallError::Acces);
            }
            let drive = entry.drive().unwrap_or(0xFF);
            if drive == 0xFF {
                return err_to_u64(SyscallError::Inval);
            }
            let inode = entry.native_id().unwrap_or(0) as u32;
            match crate::globals::sync_inode(drive as usize, inode) {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObSetInfoClass::SetCwd as u32 => {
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
            let path_str = match copy_user_string(buf_ptr) {
                Ok(s) => s,
                Err(_) => return err_to_u64(SyscallError::Fault),
            };
            if path_str.is_empty() {
                return err_to_u64(SyscallError::Inval);
            }
            match resolve_chdir_target(path_str) {
                Ok((new_drive, new_cwd_path)) => {
                    crate::scheduler::set_current_cwd(new_drive, &new_cwd_path);
                    0
                }
                Err(_) => err_to_u64(SyscallError::NoEnt),
            }
        }
        _ if info_class == ObSetInfoClass::SetVolumeLabel as u32 => {
            // AUDIT-005 / #813: volume metadata is privileged and needs write access.
            if !crate::syscall::is_current_admin()
                || entry.access & crate::security::acl::ACCESS_WRITE == 0
            {
                return err_to_u64(SyscallError::Perm);
            }
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_byte = entry.drive().unwrap_or(0xFF);
            if drive_byte == 0xFF {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_char = (b'A' + drive_byte) as char;
            let label = match copy_user_string(buf_ptr) {
                Ok(s) => s,
                Err(_) => return err_to_u64(SyscallError::Fault),
            };
            if label.len() > 31 || label.is_empty() {
                return err_to_u64(SyscallError::Inval);
            }
            match crate::globals::set_volume_label_path(drive_char, &label) {
                Ok(_) => 0,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObSetInfoClass::FileSeek as u32 => {
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            if entry.access & crate::security::acl::ACCESS_READ == 0 {
                return err_to_u64(SyscallError::Acces);
            }
            // FileSeek payload is 8-byte offset + 1-byte whence.
            if buf_size < 9 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut payload = [0u8; 9];
            if copy_from_user(&mut payload, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let offset = i64::from_le_bytes([
                payload[0], payload[1], payload[2], payload[3],
                payload[4], payload[5], payload[6], payload[7],
            ]);
            let whence = payload[8];
            let drive = entry.drive().unwrap_or(0xFF);
            let inode = entry.native_id().unwrap_or(0) as u32;
            if drive == 0xFF {
                return err_to_u64(SyscallError::Inval);
            }
            let size = crate::globals::stat(drive as usize, inode).ok()
                .map(|n| n.size as u64)
                .unwrap_or(0);
            let base: i128 = match whence {
                0 => 0,
                1 => entry.offset as i128,
                2 => size as i128,
                _ => return err_to_u64(SyscallError::Inval),
            };
            let new = base + offset as i128;
            if new < 0 || new > u64::MAX as i128 {
                return err_to_u64(SyscallError::Inval);
            }
            crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    ep.handle_table[fd as usize].offset = new as u64;
                }
            });
            0
        }
        _ if info_class == ObSetInfoClass::FileCreate as u32 => {
            if buf_size < 3 { return err_to_u64(SyscallError::Inval); }
            let path_str = match copy_user_string(buf_ptr) {
                Ok(s) => s,
                Err(_) => return err_to_u64(SyscallError::Fault),
            };
            if !path_str.contains(':') { return err_to_u64(SyscallError::Inval); }
            if crate::paths::is_runtime_immutable(&path_str) {
                crate::security::access::audit_vfs_denied(
                    &crate::security::current_token(),
                    crate::security::acl::ACCESS_WRITE,
                    &path_str,
                );
                return err_to_u64(SyscallError::Acces);
            }
            let token = crate::security::current_token();
            // Accept `\` and `/` (the VFS treats them as equivalent) and check
            // the volume root when there is no separator (AUDIT-008 / #816).
            let parent = match crate::paths::parent_dir(&path_str) {
                Some(p) => p,
                None => return err_to_u64(SyscallError::Inval),
            };
            let parent_descriptor = {
                let info = crate::globals::with_vfs(|vfs| {
                    let (drive, node) = vfs.resolve_path(&parent).ok()?;
                    let descriptor = vfs.security_bytes(drive, node.inode);
                    let allowed = crate::security::access::vfs_access_check(
                        &token,
                        descriptor.as_deref(),
                        crate::security::acl::ACCESS_WRITE | crate::security::acl::ACCESS_EXECUTE,
                    );
                    Some((allowed, descriptor))
                });
                match info {
                    Some((true, descriptor)) => descriptor,
                    Some((false, _)) => {
                        crate::security::access::audit_vfs_denied(
                            &token,
                            crate::security::acl::ACCESS_WRITE | crate::security::acl::ACCESS_EXECUTE,
                            &parent,
                        );
                        return err_to_u64(SyscallError::Acces);
                    }
                    None => return err_to_u64(SyscallError::NoEnt),
                }
            };
            // Default permissions apply only to a new file; recreating an
            // existing one keeps the inherited/current descriptor.
            let existed = crate::globals::resolve_path(&path_str).is_ok();
            let node = match crate::globals::create_path(&path_str) {
                Ok(n) => n,
                Err(e) => return err_to_u64(vfs_err_to_syscall(e)),
            };
            let drive_idx = {
                let drive_letter = path_str.as_bytes()[0].to_ascii_uppercase();
                (drive_letter - b'A') as usize
            };
            let inode = node.inode;
            if existed {
                crate::fs::notify::modified(&path_str);
            }
            let descriptor = new_file_descriptor(
                &path_str,
                existed,
                parent_descriptor.as_deref(),
                &token,
            );
            if let Some(bytes) = crate::security::acl::serialize_security_descriptor(&descriptor) {
                let _ = crate::globals::with_vfs(|vfs| {
                    vfs.set_security_bytes(drive_idx, inode, &bytes)
                });
            }
            let ob_name = alloc::format!("\\Global\\FileSystem\\{}", path_str);
            let flags = drive_idx as u32
                | (crate::globals::with_vfs(|vfs| vfs.mount_id(drive_idx)) << 8);
            let ob_id = match crate::object::ob_create_object(
                crate::object::ObType::Filesystem, &ob_name,
                inode as u64, flags, None,
            ) {
                Ok(id) => id,
                Err(_) => return err_to_u64(SyscallError::NoMem),
            };
            // #1001: do not publish FS objects in the Ob namespace. A namespace
            // entry without a SecurityDescriptor made `ob_open_path` grant any
            // access before the VFS DACL/traversal checks. Opens resolve by VFS.
            let entry = crate::handle::HandleEntry::ob_object(ob_id, u32::MAX);
            let fd = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    crate::handle::alloc_handle(&mut ep.handle_table, entry)
                } else { None }
            });
            match fd {
                Some(fd_val) => {
                    if buf_size >= 1 {
                        if copy_to_user(buf_ptr, &[fd_val]).is_err() {
                            return err_to_u64(SyscallError::Fault);
                        }
                    }
                    fd_val as u64
                }
                None => {
                    let _ = crate::object::ob_close_object(ob_id);
                    err_to_u64(SyscallError::NoMem)
                }
            }
        }
        _ if info_class == ObSetInfoClass::FileDelete as u32 => {
            if entry.object_id == 0 { return err_to_u64(SyscallError::BadF); }
            if entry.access & crate::security::acl::ACCESS_DELETE == 0 {
                return err_to_u64(SyscallError::Acces);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Filesystem {
                return err_to_u64(SyscallError::Inval);
            }
            let obj_name = obj.name_str();
            if !obj_name.starts_with("\\Global\\FileSystem\\") {
                return err_to_u64(SyscallError::Inval);
            }
            let vfs_path = &obj_name["\\Global\\FileSystem\\".len()..];
            if vfs_path.is_empty() {
                return err_to_u64(SyscallError::Inval);
            }
            if crate::paths::is_runtime_immutable(vfs_path) {
                crate::security::access::audit_vfs_denied(
                    &crate::security::current_token(),
                    crate::security::acl::ACCESS_DELETE,
                    vfs_path,
                );
                return err_to_u64(SyscallError::Acces);
            }
            if revalidate_path(
                &crate::security::current_token(),
                vfs_path,
                crate::security::acl::ACCESS_DELETE,
            ) == Some(false)
            {
                return err_to_u64(SyscallError::Acces);
            }
            let _ = crate::globals::remove_file_path(vfs_path);
            let _ = crate::object::namespace::ob_remove_object(obj_name);
            crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    ep.handle_table[fd as usize].close();
                }
            });
            0
        }
        _ if info_class == ObSetInfoClass::FsckRepair as u32 => {
            // AUDIT-005 / #813: repairing a filesystem mutates metadata and is
            // an administrator operation.
            if !crate::syscall::is_current_admin()
                || entry.access & crate::security::acl::ACCESS_WRITE == 0
            {
                return err_to_u64(SyscallError::Perm);
            }
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_byte = entry.drive().unwrap_or(0xFF);
            if drive_byte == 0xFF {
                return err_to_u64(SyscallError::Inval);
            }
            let drive_char = (b'A' + drive_byte) as char;
            // Payload bitfield: bit0 = repair, bit1 = deep (verify file
            // content CRCs). An empty payload keeps the legacy check-only
            // behaviour, and `[1]` keeps working for existing callers.
            let mut flags = 0u8;
            if buf_size >= 1 {
                let mut b = [0u8; 1];
                if copy_from_user(&mut b, buf_ptr).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                flags = b[0];
            }
            let repair = flags & 0x01 != 0;
            let deep = flags & 0x02 != 0;
            crate::globals::with_vfs(|vfs| {
                let mut result = crate::fs::fsck::FsckStatsRaw {
                    total_blocks: 0, used_blocks: 0, free_blocks: 0,
                    total_nodes: 0, total_dirs: 0, total_files: 0,
                    errors: 0, warnings: 0, repaired: 0,
                };
                let drive_idx = match crate::fs::vfs::Vfs::drive_index(drive_char) {
                    Some(idx) => idx,
                    None => return,
                };
                if let Some(mut fs) = vfs.drive_guard(drive_idx) {
                    let _ = fs.fsck(repair, deep, &mut result);
                }
                // Repair may have changed the namespace; drop cached metadata.
                vfs.invalidate_lookup_drive(drive_idx);
                vfs.invalidate_path_cache();
            });
            0
        }
        _ if info_class == ObSetInfoClass::AsyncRead as u32
            || info_class == ObSetInfoClass::AsyncWrite as u32 =>
        {
            if entry.obj_type() != Some(crate::object::ObType::Filesystem) {
                return err_to_u64(SyscallError::Inval);
            }
            let is_write = info_class == ObSetInfoClass::AsyncWrite as u32;
            let needed = if is_write { crate::security::acl::ACCESS_WRITE } else { crate::security::acl::ACCESS_READ };
            if entry.access & needed == 0 {
                return err_to_u64(SyscallError::Acces);
            }
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                if let Some(path) = obj.name_str().strip_prefix("\\Global\\FileSystem\\") {
                    if revalidate_path(&crate::security::current_token(), path, needed) == Some(false) {
                        return err_to_u64(SyscallError::Acces);
                    }
                }
            }
            if buf_size < 13 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut hdr = [0u8; 13];
            if copy_from_user(&mut hdr, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let priority = hdr[0];
            if priority > 2 {
                return err_to_u64(SyscallError::Inval);
            }
            let offset = u64::from_le_bytes(hdr[1..9].try_into().unwrap_or([0; 8]));
            let len = u32::from_le_bytes(hdr[9..13].try_into().unwrap_or([0; 4])) as usize;
            if len == 0 || len > 64 * 1024 {
                return err_to_u64(SyscallError::Inval);
            }
            let drive = entry.drive().unwrap_or(0);
            let inode = entry.native_id().unwrap_or(0) as u32;
            let result = if is_write {
                if buf_size != 13 + len {
                    return err_to_u64(SyscallError::Inval);
                }
                let mut data = alloc::vec![0u8; len];
                if copy_from_user(&mut data, buf_ptr + 13).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                crate::fs::async_io::enqueue_write(drive as usize, inode, offset, &data, priority)
            } else {
                crate::fs::async_io::enqueue_read(drive as usize, inode, offset, len, priority)
            };
            match result {
                Ok(id) => id,
                Err(()) => err_to_u64(SyscallError::NoMem),
            }
        }
        _ if info_class == ObSetInfoClass::StoragePartition as u32 => {
            if !crate::syscall::is_current_admin() {
                return err_to_u64(SyscallError::Perm);
            }
            if buf_size < 20 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut p = [0u8; 20];
            if copy_from_user(&mut p, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let op = p[0];
            let type_code = p[1];
            let force = p[2] & 1 != 0;
            let dry_run = p[2] & 2 != 0;
            let disk = u32::from_le_bytes(p[4..8].try_into().unwrap_or([0; 4]));
            let partition = u32::from_le_bytes(p[8..12].try_into().unwrap_or([0; 4]));
            let size = u64::from_le_bytes(p[12..20].try_into().unwrap_or([0; 8]));
            let result = match op {
                0 => crate::storage::create_partition(disk, type_code, size, force, dry_run)
                    .map(|slot| slot as u64),
                1 => crate::storage::delete_partition(disk, partition, force, dry_run).map(|_| 0),
                _ => return err_to_u64(SyscallError::Inval),
            };
            match result {
                Ok(v) => v,
                Err(crate::storage::PartitionOpError::Invalid) => err_to_u64(SyscallError::Inval),
                Err(crate::storage::PartitionOpError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(crate::storage::PartitionOpError::NoSpace) => err_to_u64(SyscallError::NoMem),
                Err(crate::storage::PartitionOpError::Busy) => err_to_u64(SyscallError::Busy),
                Err(crate::storage::PartitionOpError::Io) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObSetInfoClass::StorageFormat as u32 => {
            if !crate::syscall::is_current_admin() {
                return err_to_u64(SyscallError::Perm);
            }
            if buf_size < 43 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut p = [0u8; 43];
            if copy_from_user(&mut p, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let disk = u32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4]));
            let partition = u32::from_le_bytes(p[4..8].try_into().unwrap_or([0; 4]));
            let fs = match p[8] {
                0 => crate::storage::FormatFs::NeoFs2,
                1 => crate::storage::FormatFs::Fat32,
                _ => return err_to_u64(SyscallError::Inval),
            };
            let label_len = (p[9] as usize).min(32);
            let label = match core::str::from_utf8(&p[10..10 + label_len]) {
                Ok(s) => s,
                Err(_) => return err_to_u64(SyscallError::Inval),
            };
            let force = p[42] & 1 != 0;
            let dry_run = p[42] & 2 != 0;
            match crate::storage::format_partition(disk, partition, label, fs, force, dry_run) {
                Ok(()) => 0,
                Err(crate::storage::FormatError::Invalid) => err_to_u64(SyscallError::Inval),
                Err(crate::storage::FormatError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(crate::storage::FormatError::Busy) => err_to_u64(SyscallError::Busy),
                Err(crate::storage::FormatError::NotSupported) => err_to_u64(SyscallError::NoSys),
                Err(crate::storage::FormatError::Io) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObSetInfoClass::StorageMount as u32 => {
            if !crate::syscall::is_current_admin() {
                return err_to_u64(SyscallError::Perm);
            }
            if buf_size < 11 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut p = [0u8; 11];
            if copy_from_user(&mut p, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let op = p[0];
            let letter = p[1] as char;
            let target = p[2] as char;
            let disk = u32::from_le_bytes(p[3..7].try_into().unwrap_or([0; 4]));
            let partition = u32::from_le_bytes(p[7..11].try_into().unwrap_or([0; 4]));
            let result = match op {
                0 => crate::storage::mount_partition(
                    disk,
                    partition,
                    if letter == '\0' { None } else { Some(letter) },
                ).map(|l| l as u64),
                1 | 3 => crate::storage::unmount_letter(letter).map(|_| 0),
                2 => crate::storage::assign_letter(letter, target).map(|_| 0),
                _ => return err_to_u64(SyscallError::Inval),
            };
            match result {
                Ok(v) => v,
                Err(crate::storage::MountError::Invalid) => err_to_u64(SyscallError::Inval),
                Err(crate::storage::MountError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(crate::storage::MountError::Busy) => err_to_u64(SyscallError::Busy),
                Err(crate::storage::MountError::Io) => err_to_u64(SyscallError::Io),
            }
        }
        _ if info_class == ObSetInfoClass::Xattr as u32 => {
            match entry.obj_type() {
                Some(crate::object::ObType::Filesystem)
                | Some(crate::object::ObType::Directory) => {}
                _ => return err_to_u64(SyscallError::Inval),
            }
            if entry.access & crate::security::acl::ACCESS_WRITE == 0 {
                return err_to_u64(SyscallError::Acces);
            }
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                if let Some(path) = obj.name_str().strip_prefix("\\Global\\FileSystem\\") {
                    if revalidate_path(&crate::security::current_token(), path,
                        crate::security::acl::ACCESS_WRITE) == Some(false) {
                        return err_to_u64(SyscallError::Acces);
                    }
                }
            }
            if buf_size < 3 {
                return err_to_u64(SyscallError::Inval);
            }
            let hdr_len = buf_size.min(2 + 64);
            let mut hdr = [0u8; 66];
            if copy_from_user(&mut hdr[..hdr_len], buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let op = hdr[0];
            let name_len = hdr[1] as usize;
            if name_len == 0 || name_len > 64 || 2 + name_len > hdr_len {
                return err_to_u64(SyscallError::Inval);
            }
            let name = match core::str::from_utf8(&hdr[2..2 + name_len]) {
                Ok(s) => s,
                Err(_) => return err_to_u64(SyscallError::Inval),
            };
            if (name.starts_with("security.") || name.starts_with("trusted."))
                && !crate::syscall::is_current_admin()
            {
                return err_to_u64(SyscallError::Perm);
            }
            let value_len = buf_size - 2 - name_len;
            let mut value = alloc::vec![0u8; value_len];
            if value_len > 0
                && copy_from_user(&mut value, buf_ptr + (2 + name_len) as u64).is_err()
            {
                return err_to_u64(SyscallError::Fault);
            }
            let drive = entry.drive().unwrap_or(0);
            let inode = entry.native_id().unwrap_or(0) as u32;
            let result = match op {
                0 => crate::globals::set_xattr(drive as usize, inode, name, &value),
                1 => crate::globals::remove_xattr(drive as usize, inode, name),
                _ => return err_to_u64(SyscallError::Inval),
            };
            match result {
                Ok(()) => 0,
                Err(e) => err_to_u64(vfs_err_to_syscall(e)),
            }
        }
        _ if info_class == ObSetInfoClass::DosDeviceMap as u32 => {
            // System-wide namespace change: admin/SYSTEM only.
            if !crate::syscall::is_current_admin() {
                return err_to_u64(SyscallError::Perm);
            }
            if buf_size < 2 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut header = [0u8; 2];
            if copy_from_user(&mut header, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let letter = header[0] as char;
            if !letter.is_ascii_alphabetic() {
                return err_to_u64(SyscallError::Inval);
            }
            if header[1] & 0x01 != 0 {
                return match crate::fs::vfs::mount::unmap_dos_device(letter) {
                    Ok(()) => 0,
                    Err(e) => err_to_u64(vfs_err_to_syscall(e)),
                };
            }

            let mut target_buf = [0u8; 64];
            let len = (buf_size - 2).min(target_buf.len());
            if len == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let Some(ptr) = buf_ptr.checked_add(2) else {
                return err_to_u64(SyscallError::Inval);
            };
            if copy_from_user(&mut target_buf[..len], ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let Ok(raw) = core::str::from_utf8(&target_buf[..len]) else {
                return err_to_u64(SyscallError::Inval);
            };
            let target = raw.trim_end_matches(['\0', ':']);
            let mut chars = target.chars();
            let Some(target) = chars.next() else {
                return err_to_u64(SyscallError::Inval);
            };
            if !target.is_ascii_alphabetic() || chars.next().is_some() {
                return err_to_u64(SyscallError::Inval);
            }
            match crate::fs::vfs::mount::map_dos_device(letter, target) {
                Ok(()) => 0,
                Err(e) => err_to_u64(vfs_err_to_syscall(e)),
            }
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
