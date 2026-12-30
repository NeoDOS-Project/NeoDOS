//! Serial-only debug log device (`\Device\DebugLog`).
//!
//! Writes go to the kernel serial log (COM1) and never to the visible VT
//! console/framebuffer. Use it for high-frequency diagnostics that should not
//! disturb interactive screen output.

use crate::syscall::{self, ob_access};

/// Object Manager path of the serial-only debug log device.
pub const DEBUG_LOG_PATH: &str = "\\Device\\DebugLog";

/// Handle to the serial-only debug log device.
pub struct DebugLog {
    fd: u8,
}

impl DebugLog {
    /// Open `\Device\DebugLog` with WRITE access.
    pub fn open() -> Result<Self, i64> {
        let fd = syscall::sys_ob_open(DEBUG_LOG_PATH, ob_access::WRITE)?;
        Ok(Self { fd })
    }

    /// File descriptor of the open device handle.
    pub fn fd(&self) -> u8 {
        self.fd
    }

    /// Write raw bytes to the serial log only.
    pub fn write(&self, text: &[u8]) -> Result<usize, i64> {
        syscall::sys_write(self.fd, text)
    }

    /// Close the device handle.
    pub fn close(self) {
        let _ = syscall::sys_close(self.fd);
    }
}
