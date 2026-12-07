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
