//! Filesystem Ob wrappers (file create/delete) and FSCK.

use super::{EINVAL, sys_ob_query_info, sys_ob_set_info, ObInfoClass, ObSetInfoClass};

/// ob_file_create: create a file via ob_set_info(FileCreate).
/// Calls sys_ob_set_info on the process context with FileCreate class.
/// Returns the new file fd on success.
pub fn ob_file_create(path: &str) -> Result<u8, i64> {
    let bytes = path.as_bytes();
    if bytes.len() >= 255 { return Err(EINVAL); }
    let mut buf = [0u8; 256];
    buf[..bytes.len()].copy_from_slice(bytes);
    let ptr = buf.as_ptr() as u64;
    let len = bytes.len() as u64;
    let r = unsafe { ob_syscall_4!(43, 1u64, ObSetInfoClass::FileCreate as u32 as u64, ptr, len) };
    if r < 0 { Err(r) } else { Ok(r as u8) }
}

/// ob_file_delete: delete a file by fd via ob_set_info(FileDelete).
/// Calls sys_ob_set_info(fd, FileDelete, null, 0).
pub fn ob_file_delete(fd: u8) -> Result<(), i64> {
    let dummy: u64 = 0;
    let r = unsafe { ob_syscall_4!(43, fd as u64, ObSetInfoClass::FileDelete as u32 as u64, &dummy as *const u64 as u64, 8u64) };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// FsckStats — mirrors kernel's FsckStatsRaw.
#[repr(C)]
pub struct FsckStats {
    pub total_blocks: u64,
    pub used_blocks: u64,
    pub free_blocks: u64,
    pub total_nodes: u64,
    pub total_dirs: u64,
    pub total_files: u64,
    pub errors: u32,
    pub warnings: u32,
    pub repaired: u32,
}

fn ob_fsck_status_class(drive_fd: u8, class: ObInfoClass) -> Result<FsckStats, i64> {
    let mut stats = FsckStats {
        total_blocks: 0, used_blocks: 0, free_blocks: 0,
        total_nodes: 0, total_dirs: 0, total_files: 0,
        errors: 0, warnings: 0, repaired: 0,
    };
    let buf = unsafe {
        core::slice::from_raw_parts_mut(
            &mut stats as *mut FsckStats as *mut u8,
            core::mem::size_of::<FsckStats>(),
        )
    };
    sys_ob_query_info(drive_fd, class, buf).map(|_| stats)
}

/// ob_fsck_status: run read-only fsck check via ob_query_info(FsckStatus).
/// `drive_fd` = fd from ob_open on a file in the target filesystem.
pub fn ob_fsck_status(drive_fd: u8) -> Result<FsckStats, i64> {
    ob_fsck_status_class(drive_fd, ObInfoClass::FsckStatus)
}

/// ob_fsck_status_deep: read-only fsck that also verifies file content CRCs
/// (`fsck --deep`).
pub fn ob_fsck_status_deep(drive_fd: u8) -> Result<FsckStats, i64> {
    ob_fsck_status_class(drive_fd, ObInfoClass::FsckStatusDeep)
}

/// ob_fsck_repair_ex: run fsck via ob_set_info(FsckRepair).
/// Payload bit0 = repair, bit1 = deep (verify file content CRCs).
pub fn ob_fsck_repair_ex(drive_fd: u8, repair: bool, deep: bool) -> Result<(), i64> {
    let flags = (repair as u8) | ((deep as u8) << 1);
    sys_ob_set_info(drive_fd, ObSetInfoClass::FsckRepair, &[flags])
}

/// ob_fsck_repair: run fsck with repair via ob_set_info(FsckRepair).
/// `drive_fd` = fd from ob_open on a file in the target filesystem.
/// `repair` = true to attempt fixes, false for read-only check.
pub fn ob_fsck_repair(drive_fd: u8, repair: bool) -> Result<(), i64> {
    ob_fsck_repair_ex(drive_fd, repair, false)
}


/// Map (or update) a subst-style drive alias `letter -> target` (#77).
///
/// `letter` and `target` are ASCII drive letters (`b'X'`, `b'C'`). The target
/// must be a mounted drive. Admin/SYSTEM only; the kernel persists the alias
/// in the Registry and updates `\\DosDevices`.
pub fn ob_dos_device_map(letter: u8, target: &str) -> Result<(), i64> {
    let target = target.as_bytes();
    if target.len() > 60 {
        return Err(EINVAL);
    }
    let mut buf = [0u8; 64];
    buf[0] = letter;
    buf[1] = 0;
    buf[2..2 + target.len()].copy_from_slice(target);
    let len = (2 + target.len()) as u64;
    let r = unsafe {
        ob_syscall_4!(
            43,
            1u64,
            ObSetInfoClass::DosDeviceMap as u32 as u64,
            buf.as_ptr() as u64,
            len
        )
    };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Remove a subst-style drive alias (#77). Admin/SYSTEM only.
pub fn ob_dos_device_delete(letter: u8) -> Result<(), i64> {
    let mut buf = [0u8; 2];
    buf[0] = letter;
    buf[1] = 1;
    let r = unsafe {
        ob_syscall_4!(
            43,
            1u64,
            ObSetInfoClass::DosDeviceMap as u32 as u64,
            buf.as_ptr() as u64,
            2u64
        )
    };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Get an extended attribute (#80). Returns the value length.
pub fn ob_get_xattr(fd: u8, name: &str, out: &mut [u8]) -> Result<usize, i64> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(EINVAL);
    }
    // The kernel reads the name from the same buffer it writes the value to,
    // so request the full maximum to leave room for the result.
    let mut req = [0u8; 1 + 64 + 1024];
    req[0] = 0;
    req[1..1 + bytes.len()].copy_from_slice(bytes);
    let n = sys_ob_query_info(fd, ObInfoClass::Xattr, &mut req)?;
    if n > out.len() {
        return Err(EINVAL);
    }
    out[..n].copy_from_slice(&req[..n]);
    Ok(n)
}

/// List extended attribute names, NUL-separated (#80).
pub fn ob_list_xattr(fd: u8, out: &mut [u8]) -> Result<usize, i64> {
    let mut req = [0u8; 1 + 1024];
    req[0] = 1;
    let n = sys_ob_query_info(fd, ObInfoClass::Xattr, &mut req)?;
    if n > out.len() {
        return Err(EINVAL);
    }
    out[..n].copy_from_slice(&req[..n]);
    Ok(n)
}

/// Set an extended attribute (#80).
pub fn ob_set_xattr(fd: u8, name: &str, value: &[u8]) -> Result<(), i64> {
    let n = name.as_bytes();
    if n.is_empty() || n.len() > 64 || value.len() > 1024 {
        return Err(EINVAL);
    }
    let mut buf = [0u8; 2 + 64 + 1024];
    let total = 2 + n.len() + value.len();
    buf[0] = 0;
    buf[1] = n.len() as u8;
    buf[2..2 + n.len()].copy_from_slice(n);
    buf[2 + n.len()..total].copy_from_slice(value);
    sys_ob_set_info(fd, ObSetInfoClass::Xattr, &buf[..total])
}

/// Remove an extended attribute (#80).
pub fn ob_remove_xattr(fd: u8, name: &str) -> Result<(), i64> {
    let n = name.as_bytes();
    if n.is_empty() || n.len() > 64 {
        return Err(EINVAL);
    }
    let mut buf = [0u8; 2 + 64];
    buf[0] = 1;
    buf[1] = n.len() as u8;
    buf[2..2 + n.len()].copy_from_slice(n);
    sys_ob_set_info(fd, ObSetInfoClass::Xattr, &buf[..2 + n.len()])
}

/// Queue an async VFS read (#82); returns the request id.
pub fn ob_async_read(fd: u8, offset: u64, len: usize, priority: u8) -> Result<u64, i64> {
    if len == 0 || len > 64 * 1024 || priority > 2 {
        return Err(EINVAL);
    }
    let mut buf = [0u8; 13];
    buf[0] = priority;
    buf[1..9].copy_from_slice(&offset.to_le_bytes());
    buf[9..13].copy_from_slice(&(len as u32).to_le_bytes());
    let r = unsafe {
        ob_syscall_4!(43, fd as u64, ObSetInfoClass::AsyncRead as u32 as u64,
            buf.as_ptr() as u64, buf.len() as u64)
    };
    if r < 0 { Err(r) } else { Ok(r as u64) }
}

/// Queue an async VFS write (#82); returns the request id.
pub fn ob_async_write(fd: u8, offset: u64, data: &[u8], priority: u8) -> Result<u64, i64> {
    if data.is_empty() || data.len() > 4096 || priority > 2 {
        return Err(EINVAL);
    }
    let mut buf = [0u8; 13 + 4096];
    buf[0] = priority;
    buf[1..9].copy_from_slice(&offset.to_le_bytes());
    buf[9..13].copy_from_slice(&(data.len() as u32).to_le_bytes());
    buf[13..13 + data.len()].copy_from_slice(data);
    let r = unsafe {
        ob_syscall_4!(43, fd as u64, ObSetInfoClass::AsyncWrite as u32 as u64,
            buf.as_ptr() as u64, (13 + data.len()) as u64)
    };
    if r < 0 { Err(r) } else { Ok(r as u64) }
}

/// Poll an async completion (#82). `EAGAIN` means "not finished yet"; on
/// success returns `(status, bytes_written)` and copies read data to `out`.
pub fn ob_io_completion(fd: u8, id: u64, out: &mut [u8]) -> Result<(i32, usize), i64> {
    let mut buf = [0u8; 16 + 4096];
    buf[0..8].copy_from_slice(&id.to_le_bytes());
    let n = sys_ob_query_info(fd, ObInfoClass::IoCompletion, &mut buf)?;
    if n < 16 {
        return Err(EINVAL);
    }
    let status = i32::from_le_bytes(buf[8..12].try_into().unwrap_or([0; 4]));
    let bytes = u32::from_le_bytes(buf[12..16].try_into().unwrap_or([0; 4])) as usize;
    let data_len = n - 16;
    if data_len > out.len() {
        return Err(EINVAL);
    }
    out[..data_len].copy_from_slice(&buf[16..n]);
    Ok((status, bytes))
}
