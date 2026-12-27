//! Export table for libneodos NXL at 0x1e000000.
//! Thin-client library calls into the NXL via this ABI table.

pub const NXL_BASE: u64 = 0x1e00_0000;
pub const EXPORT_TABLE_OFFSET: u64 = 0x00;
pub const ABI_VERSION: u32 = 8;

/// Mirrors `AbiTable` (v8) from libneodos-nxl — version-first, Ob-based ABI.
#[repr(C)]
pub struct AbiTable {
    // ABI version first (uniform across all NXL export tables).
    pub version: u32,
    // Core syscall wrappers
    pub sys_exit: extern "C" fn(u32) -> !,
    pub sys_write: extern "C" fn(u8, *const u8, usize) -> i64,
    pub sys_read: extern "C" fn(u8, *mut u8, usize) -> i64,
    pub sys_getpid: extern "C" fn() -> u32,
    pub sys_yield: extern "C" fn(),
    pub sys_close: extern "C" fn(u8) -> i64,
    pub sys_brk: extern "C" fn(u64) -> i64,
    pub sys_mmap: extern "C" fn(u64, u64, u16, u16, u64) -> i64,
    pub sys_munmap: extern "C" fn(u64, u64) -> i64,
    // I/O helpers
    pub stdout_write: extern "C" fn(*const u8, usize) -> i64,
    pub stderr_write: extern "C" fn(*const u8, usize) -> i64,
    pub stdin_read: extern "C" fn(*mut u8, usize) -> i64,
    pub dll_print: extern "C" fn(*const u8, usize),
    pub dll_eprint: extern "C" fn(*const u8, usize),
    // Ob-based file I/O
    pub file_open: extern "C" fn(*const u8) -> i64,
    pub file_read: extern "C" fn(u8, *mut u8, usize) -> i64,
    pub file_write: extern "C" fn(u8, *const u8, usize) -> i64,
    // Memory helpers
    pub brk: extern "C" fn(u64) -> i64,
    pub sbrk: extern "C" fn(i64) -> i64,
    pub mmap: extern "C" fn(u64, u16, u16) -> i64,
    pub munmap: extern "C" fn(u64, u64) -> i64,
    // Error constants
    pub err_einval: i64,
    pub err_enonet: i64,
    pub err_enomem: i64,
    pub err_eacces: i64,
    pub err_ebadf: i64,
    pub err_efault: i64,
    pub err_enosys: i64,
    pub err_eagain: i64,
    pub err_epipe: i64,
    pub err_eenoent: i64,
    pub err_enotdir: i64,
    pub err_eisdir: i64,
    pub err_eio: i64,
    pub err_enodev: i64,
    pub err_ebusy: i64,
    // Process / library
    pub sys_loadlib: extern "C" fn(*const u8) -> i64,
    // Object Manager (Ob) API — RAX 60–66
    pub sys_ob_open: extern "C" fn(*const u8, u32) -> i64,
    pub sys_ob_create: extern "C" fn(*const u8, u32, *mut u64, u64) -> i64,
    pub sys_ob_query_info: extern "C" fn(u8, u32, *mut u8, usize) -> i64,
    pub sys_ob_set_info: extern "C" fn(u8, u32, *const u8, usize) -> i64,
    pub sys_ob_enum: extern "C" fn(u8, *mut u8, usize) -> i64,
    pub sys_ob_wait: extern "C" fn(u8) -> i64,
}

// Compile-time freeze of the core export-table layout (v8, version-first).
// The producer (`libneodos-nxl`) asserts the same offsets, so the two sides
// cannot drift silently.
const _: () = {
    assert!(core::mem::offset_of!(AbiTable, version) == 0);
    assert!(core::mem::offset_of!(AbiTable, sys_exit) == 8);
    assert!(core::mem::offset_of!(AbiTable, sys_write) == 16);
    assert!(core::mem::size_of::<AbiTable>() == 8 + 43 * 8);
};

/// Get a reference to the DLL export table
pub fn get_table() -> &'static AbiTable {
    let table = unsafe { &*((NXL_BASE + EXPORT_TABLE_OFFSET) as *const AbiTable) };
    // Fail closed on a layout/version mismatch: calling through a v7/v9
    // layout as v8 would jump to the wrong function pointers (#1035).
    if table.version != ABI_VERSION {
        unsafe { core::arch::asm!("ud2", options(noreturn)); }
    }
    table
}
