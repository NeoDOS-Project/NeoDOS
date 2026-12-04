//! High-level system-information helpers (#327).
//!
//! Thin wrappers over `\Global\Info\*` / `ObQueryInfo` so userland does not
//! repeat the open + query + close boilerplate. Every path closes its handle,
//! including error paths.

use core::mem::size_of;

use crate::syscall::{
    self, ob_access, CpuInfoFull, DateTime, DriveInfo, MemInfo, ObInfoClass,
};

/// Kernel version string, NUL-padded to 64 bytes.
pub fn sys_version() -> Result<[u8; 64], i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\Version", ob_access::READ)?;
    let mut buf = [0u8; 64];
    let n = match syscall::sys_ob_query_info(fd, ObInfoClass::Version, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(fd);
    if n > buf.len() {
        return Err(syscall::EINVAL);
    }
    Ok(buf)
}

/// Physical and heap memory counters.
pub fn sys_mem_info() -> Result<MemInfo, i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\Memory", ob_access::READ)?;
    let mut buf = [0u8; 256];
    let n = match syscall::sys_ob_query_info(fd, ObInfoClass::Memory, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(fd);
    if n < size_of::<MemInfo>() {
        return Err(syscall::EINVAL);
    }
    Ok(unsafe { core::ptr::read_unaligned(buf.as_ptr() as *const MemInfo) })
}

/// CPU identity and feature summary.
pub fn sys_cpu_info() -> Result<CpuInfoFull, i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\CpuInfo", ob_access::READ)?;
    let mut buf = [0u8; 256];
    let n = match syscall::sys_ob_query_info(fd, ObInfoClass::CpuInfo, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(fd);
    if n < size_of::<CpuInfoFull>() {
        return Err(syscall::EINVAL);
    }
    Ok(unsafe { core::ptr::read_unaligned(buf.as_ptr() as *const CpuInfoFull) })
}

const ZERO_DRIVE: DriveInfo = DriveInfo {
    letter: 0,
    present: 0,
    fs_type: [0; 16],
    label: [0; 32],
    total_sectors: 0,
};

/// All 26 drive slots; entries with `present == 0` are unused.
pub fn sys_drive_list() -> Result<[DriveInfo; 26], i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\Drives", ob_access::READ)?;
    let mut buf = [0u8; size_of::<DriveInfo>() * 26];
    let n = match syscall::sys_ob_query_info(fd, ObInfoClass::Drives, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(fd);
    let entry = size_of::<DriveInfo>();
    let count = (n / entry).min(26);
    let mut out = [ZERO_DRIVE; 26];
    for (i, slot) in out.iter_mut().take(count).enumerate() {
        *slot = unsafe {
            core::ptr::read_unaligned((buf.as_ptr() as *const DriveInfo).add(i))
        };
    }
    Ok(out)
}

/// Current wall-clock date/time.
pub fn sys_date_time() -> Result<DateTime, i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\DateTime", ob_access::READ)?;
    let mut buf = [0u8; 64];
    let n = match syscall::sys_ob_query_info(fd, ObInfoClass::DateTime, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = syscall::sys_close(fd);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(fd);
    if n < size_of::<DateTime>() {
        return Err(syscall::EINVAL);
    }
    Ok(unsafe { core::ptr::read_unaligned(buf.as_ptr() as *const DateTime) })
}

/// Service state returned by `ObInfoClass::ServiceStatus` (29-byte ABI).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    pub state: u8,
    pub pid: u32,
    pub exit_count: u32,
    pub last_exit_code: i64,
    pub failure_count: u32,
    pub start_tick: u64,
}

/// Status of a service object opened by the caller.
pub fn sys_service_status(fd: u8) -> Result<ServiceStatus, i64> {
    let mut buf = [0u8; 29];
    let n = syscall::sys_ob_query_info(fd, ObInfoClass::ServiceStatus, &mut buf)?;
    if n < 29 {
        return Err(syscall::EINVAL);
    }
    Ok(unsafe { core::ptr::read_unaligned(buf.as_ptr() as *const ServiceStatus) })
}
