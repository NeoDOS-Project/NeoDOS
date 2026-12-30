//! Serial-only debug log device (`\Device\DebugLog`).
//!
//! Ring 3 callers that need diagnostics in the serial log without disturbing
//! the visible VT console open this device with WRITE access and call
//! `sys_write`. Writes are forwarded only to COM1; the framebuffer/VT console
//! is never touched.

use crate::object::{ob_create_object_path, ObId, ObOperations, ObType};

/// Object Manager path of the serial-only debug log device.
pub const DEBUG_LOG_PATH: &str = "\\Device\\DebugLog";

pub struct DebugLogOps;

impl ObOperations for DebugLogOps {
    fn write(&self, _id: ObId, _native_id: u64, _offset: u64, buf: &[u8]) -> Option<usize> {
        if !buf.is_empty() {
            let text = alloc::string::String::from_utf8_lossy(buf);
            crate::serial_print!("{}", text);
        }
        Some(buf.len())
    }
}

pub static DEBUG_LOG_OPS: DebugLogOps = DebugLogOps;

/// Create `\Device\DebugLog` at boot (idempotent).
pub fn init() {
    let _ = crate::object::namespace::ob_create_directory("\\Device");
    if crate::object::namespace::ob_lookup_path(DEBUG_LOG_PATH).is_ok() {
        return;
    }
    match ob_create_object_path(DEBUG_LOG_PATH, ObType::Device, 0, Some(&DEBUG_LOG_OPS)) {
        Ok(_) => crate::serial_println!("[OB] DebugLog device created at {}", DEBUG_LOG_PATH),
        Err(e) => crate::serial_println!(
            "[OB] DebugLog device creation failed at {}: {:?}",
            DEBUG_LOG_PATH,
            e
        ),
    }
}
