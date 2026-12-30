use crate::error::ret;
use crate::syscall::{syscall_1, syscall_2, syscall_3, syscall_4};

// ============================================================
// Raw syscall wrappers — Filesystem domain
// ---------------------------------------------------------------
// All FS operations go through the Ob API (RAX 60-66).
// ============================================================
#[no_mangle]
pub extern "C" fn nxl_sys_close(fd: u8) -> i64 {
    ret(unsafe { syscall_1(23, fd as u64) })
}

// ============================================================
// Object Manager (Ob) wrappers — RAX 60–66
// ============================================================
#[no_mangle]
pub extern "C" fn nxl_sys_ob_open(path: *const u8, access_mask: u32) -> i64 {
    ret(unsafe { syscall_2(40, path as u64, access_mask as u64) })
}

#[no_mangle]
pub extern "C" fn nxl_sys_ob_create(path: *const u8, obj_type: u32, fds_out: *mut u64, attrs: u64) -> i64 {
    ret(unsafe { syscall_4(41, path as u64, obj_type as u64, fds_out as u64, attrs) })
}

#[no_mangle]
pub extern "C" fn nxl_sys_ob_query_info(fd: u8, info_class: u32, buf: *mut u8, buf_size: usize) -> i64 {
    ret(unsafe { syscall_4(42, fd as u64, info_class as u64, buf as u64, buf_size as u64) })
}

#[no_mangle]
pub extern "C" fn nxl_sys_ob_set_info(fd: u8, info_class: u32, buf: *const u8, buf_size: usize) -> i64 {
    ret(unsafe { syscall_4(43, fd as u64, info_class as u64, buf as u64, buf_size as u64) })
}

#[no_mangle]
pub extern "C" fn nxl_sys_ob_enum(dir_fd: u8, buf: *mut u8, max_entries: usize) -> i64 {
    ret(unsafe { syscall_3(44, dir_fd as u64, buf as u64, max_entries as u64) })
}

#[no_mangle]
pub extern "C" fn nxl_sys_ob_wait(fd: u8) -> i64 {
    let handles: [u64; 1] = [fd as u64];
    // Explicit timeout_ms = 0 (indefinite wait) in R8 (#1138).
    ret(unsafe { syscall_4(45, 1, &handles as *const u64 as u64, 0, 0) })
}

// ============================================================
// Ob-based file I/O (replaces legacy RAX 12/25-28)
// ============================================================
/// File read via ob_query_info(ReadContent=15)
#[no_mangle]
pub extern "C" fn nxl_file_read(fd: u8, buf: *mut u8, len: usize) -> i64 {
    nxl_sys_ob_query_info(fd, 15, buf, len)
}

/// File write via ob_set_info(WriteContent=7)
#[no_mangle]
pub extern "C" fn nxl_file_write(fd: u8, buf: *const u8, len: usize) -> i64 {
    nxl_sys_ob_set_info(fd, 7, buf, len) // 7 = WriteContent (used in NXL ABI, value stable)
}

/// File open via ob_open (RAX=60). Request read-write first so `File::write`
/// works; fall back to read-only for files/tokens without write access (#1017).
#[no_mangle]
pub extern "C" fn nxl_file_open(path: *const u8) -> i64 {
    let rw = nxl_sys_ob_open(path, 1 | 2);
    if rw >= 0 { rw } else { nxl_sys_ob_open(path, 1) }
}
