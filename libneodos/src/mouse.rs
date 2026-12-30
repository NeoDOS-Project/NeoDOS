//! User-mode mouse input API over `\Device\Mouse`.
//!
//! Polls normalized relative mouse events (`MouseEvent`, 16 bytes) from the
//! kernel input ring for the caller's VT.

use crate::syscall::{self, ObInfoClass, ob_access};

/// Canonical mouse device path in the Object Manager namespace.
pub const MOUSE_PATH: &str = "\\Device\\Mouse";

pub const MOUSE_BUTTON_LEFT: u32 = 1 << 0;
pub const MOUSE_BUTTON_RIGHT: u32 = 1 << 1;
pub const MOUSE_BUTTON_MIDDLE: u32 = 1 << 2;

/// Normalized relative mouse event (mirrors `input::mouse::MouseEvent`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseEvent {
    /// Horizontal movement in pixels (positive = right).
    pub dx: i32,
    /// Vertical movement in pixels (positive = down).
    pub dy: i32,
    /// Button bitmask at the time of the event.
    pub buttons: u32,
    /// Reserved (currently 0).
    pub flags: u32,
}

impl MouseEvent {
    pub const NONE: MouseEvent = MouseEvent { dx: 0, dy: 0, buttons: 0, flags: 0 };

    pub fn left(&self) -> bool {
        self.buttons & MOUSE_BUTTON_LEFT != 0
    }

    pub fn right(&self) -> bool {
        self.buttons & MOUSE_BUTTON_RIGHT != 0
    }

    pub fn middle(&self) -> bool {
        self.buttons & MOUSE_BUTTON_MIDDLE != 0
    }
}

/// Handle to `\\Device\\Mouse`.
pub struct Mouse {
    fd: u8,
}

impl Mouse {
    /// Open `\\Device\\Mouse` with read access.
    pub fn open() -> Result<Mouse, i64> {
        let fd = syscall::sys_ob_open(MOUSE_PATH, ob_access::READ)?;
        Ok(Mouse { fd })
    }

    pub fn fd(&self) -> u8 {
        self.fd
    }

    /// Non-blocking drain of pending events into `out`. Returns the number of
    /// events copied (0 when the queue is empty).
    pub fn poll(&self, out: &mut [MouseEvent]) -> Result<usize, i64> {
        if out.is_empty() {
            return Ok(0);
        }
        let size = core::mem::size_of::<MouseEvent>();
        let bytes = unsafe {
            core::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, out.len() * size)
        };
        let n = syscall::sys_ob_query_info(self.fd, ObInfoClass::MousePoll, bytes)?;
        Ok((n / size).min(out.len()))
    }
}

impl Drop for Mouse {
    fn drop(&mut self) {
        let _ = syscall::sys_close(self.fd);
    }
}
