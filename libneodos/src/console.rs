//! Console NXL wrapper — readline, history, completion, progress bars, spinner.
//!
//! Loaded lazily on first use via `sys_loadlib`.
//! ```ignore
//! let input = console::readline("C:\\> ");
//! ```

use core::sync::atomic::{AtomicU64, Ordering};

const EXPORT_TABLE_OFFSET: u64 = 0x00;

static CONSOLE_BASE: AtomicU64 = AtomicU64::new(0);

pub use libconsole_abi::CompletionHandler;
pub use libconsole_abi::ConsoleAbiTable;
use libconsole_abi::CONSOLE_ABI_VERSION;

fn check_table(table: &'static ConsoleAbiTable) -> Option<&'static ConsoleAbiTable> {
    // Refuse an unknown ABI revision instead of calling shifted pointers.
    if table.version == CONSOLE_ABI_VERSION {
        Some(table)
    } else {
        None
    }
}

fn get_table() -> Option<&'static ConsoleAbiTable> {
    let base = CONSOLE_BASE.load(Ordering::Relaxed);
    if base != 0 {
        return Some(unsafe { &*((base + EXPORT_TABLE_OFFSET) as *const ConsoleAbiTable) });
    }
    // Path from the Registry (KnownDlls-style) with fallback (crate::nxl).
    let mut pbuf = [0u8; 260];
    let n = crate::nxl::library_path("console", &mut pbuf)?;
    let path = core::str::from_utf8(&pbuf[..n]).ok()?;
    match crate::loadlib(path) {
        Ok(base) => {
            let table = unsafe { &*((base + EXPORT_TABLE_OFFSET) as *const ConsoleAbiTable) };
            let table = check_table(table)?;
            CONSOLE_BASE.store(base, Ordering::Relaxed);
            Some(table)
        }
        Err(_) => None,
    }
}

/// Check whether console.nxl is currently loaded.
pub fn is_loaded() -> bool {
    CONSOLE_BASE.load(Ordering::Relaxed) != 0
}

/// Query whether the kernel boot splash is currently active, preserving the
/// exact error code. `Ok(true)` while the splash owns the framebuffer,
/// `Ok(false)` once dismissed or when no graphical splash was shown; `Err` is
/// an open/query/DACL failure (ENOSYS/EINVAL for unsupported kernels, EACCES/
/// EPERM for permission problems). NeoInit uses the error variant to
/// distinguish unsupported vs denied vs broken readiness.
pub fn boot_splash_active_checked() -> Result<bool, i64> {
    let fd = crate::syscall::sys_ob_open(
        "\\Global\\Info\\VtInfo",
        crate::syscall::ob_access::READ,
    )?;
    let mut byte = [0u8; 1];
    let result = crate::syscall::sys_ob_query_info(
        fd,
        crate::syscall::ObInfoClass::BootSplash,
        &mut byte,
    );
    let _ = crate::syscall::sys_close(fd);
    result.map(|n| n >= 1 && byte[0] != 0)
}

/// Backwards-compatible Option wrapper around [`boot_splash_active_checked`].
/// Returns `None` when the query failed. Callers that must distinguish failure
/// from "inactive" should use the checked variant.
pub fn boot_splash_active() -> Option<bool> {
    boot_splash_active_checked().ok()
}

/// Dismiss the kernel boot splash, returning the real open/set/close error.
/// Idempotent when the splash is already gone (kernel returns success).
pub fn try_dismiss_boot_splash() -> Result<(), i64> {
    let fd = crate::syscall::sys_ob_open(
        "\\Global\\Info\\VtInfo",
        crate::syscall::ob_access::WRITE,
    )?;
    let result = crate::syscall::sys_ob_set_info(
        fd,
        crate::syscall::ObSetInfoClass::DismissBootSplash,
        &[],
    );
    let close_result = crate::syscall::sys_close(fd);
    result.and(close_result)
}

/// Dismiss the kernel boot splash (best-effort compatibility wrapper).
/// Safe to call repeatedly; no-op without a splash. New code should call
/// [`try_dismiss_boot_splash`] and handle the error.
pub fn dismiss_boot_splash() {
    let _ = try_dismiss_boot_splash();
}

// ── Input ──────────────────────────────────────

/// Read a line into a buffer with editing support.
/// Returns the length of the input, or 0 / -1 on error.
pub fn readline_buf(prompt: &str, buf: &mut [u8]) -> i32 {
    let table = match get_table() {
        Some(t) => t,
        None => return -1,
    };
    let mut pbuf = [0u8; 128];
    let plen = core::cmp::min(prompt.len(), 127);
    pbuf[..plen].copy_from_slice(&prompt.as_bytes()[..plen]);
    pbuf[plen] = 0;
    let maxlen = buf.len() as i32;
    unsafe { (table.readline)(pbuf.as_ptr(), buf.as_mut_ptr(), maxlen) }
}

/// Read a single key byte from the console.
pub fn read_byte() -> i32 {
    match get_table() {
        Some(t) => (t.read_byte)(),
        None => -1,
    }
}

// ── Output ─────────────────────────────────────

/// Write text to stdout.
pub fn write(text: &[u8]) -> i32 {
    match get_table() {
        Some(t) => unsafe { (t.write)(text.as_ptr(), text.len() as i32) },
        None => -1,
    }
}

/// Write text + CRLF to stdout.
pub fn write_line(text: &[u8]) -> i32 {
    match get_table() {
        Some(t) => unsafe { (t.write_line)(text.as_ptr(), text.len() as i32) },
        None => -1,
    }
}

// ── Colors / Display ───────────────────────────

/// Set foreground and background color (ANSI index 0-15).
pub fn set_color(fg: u8, bg: u8) {
    if let Some(t) = get_table() {
        (t.set_color)(fg, bg);
    }
}

/// Set foreground and background using xterm 256-color palette (0-255).
pub fn set_color_256(fg: u8, bg: u8) {
    if let Some(t) = get_table() {
        (t.set_color_256)(fg, bg);
    }
}

/// Set foreground and background using 24-bit truecolor (0-255 each channel).
pub fn set_truecolor(fg_r: u8, fg_g: u8, fg_b: u8, bg_r: u8, bg_g: u8, bg_b: u8) {
    if let Some(t) = get_table() {
        (t.set_truecolor)(fg_r, fg_g, fg_b, bg_r, bg_g, bg_b);
    }
}

/// Reset colors to defaults.
pub fn reset_color() {
    if let Some(t) = get_table() {
        (t.reset_color)();
    }
}

/// Clear entire screen.
pub fn clear_screen() {
    if let Some(t) = get_table() {
        (t.clear_screen)();
    }
}

/// Move cursor to home position (0,0).
pub fn cursor_home() {
    if let Some(t) = get_table() {
        (t.cursor_home)();
    }
}

// ── History ────────────────────────────────────

/// Add a raw C-string to the history.
pub fn history_add_raw(text: *const u8) {
    if let Some(t) = get_table() {
        unsafe { (t.history_add)(text) };
    }
}

/// Add a command to the history.
pub fn history_add(text: &str) {
    if let Some(t) = get_table() {
        let mut buf = [0u8; 128];
        let len = core::cmp::min(text.len(), 127);
        buf[..len].copy_from_slice(&text.as_bytes()[..len]);
        buf[len] = 0;
        unsafe { (t.history_add)(buf.as_ptr()) };
    }
}

/// Get previous history entry (for up-arrow browsing).
/// Returns null pointer when at oldest entry.
pub fn history_prev() -> *const u8 {
    match get_table() {
        Some(t) => (t.history_prev)(),
        None => core::ptr::null(),
    }
}

/// Get next history entry (for down-arrow browsing).
/// Returns null pointer when back at current input.
pub fn history_next() -> *const u8 {
    match get_table() {
        Some(t) => (t.history_next)(),
        None => core::ptr::null(),
    }
}

/// Reset history browse position.
pub fn history_reset() {
    if let Some(t) = get_table() {
        (t.history_reset)();
    }
}

/// Get number of history entries.
pub fn history_count() -> i32 {
    match get_table() {
        Some(t) => (t.history_get_count)(),
        None => 0,
    }
}

/// Get a history entry by index (0 = oldest).
/// Returns null pointer if index is out of range.
pub fn history_entry(index: i32) -> *const u8 {
    match get_table() {
        Some(t) => (t.history_get_entry)(index),
        None => core::ptr::null(),
    }
}

// ── Completion ─────────────────────────────────

/// Register a TAB completion handler.
pub fn register_completion(handler: Option<CompletionHandler>) {
    if let Some(t) = get_table() {
        (t.completion_register)(handler);
    }
}

// ── Progress bars ──────────────────────────────

/// Create a new progress bar with a title and total.
pub fn progress_begin(title: &str, total: u64) -> i32 {
    let table = match get_table() {
        Some(t) => t,
        None => return -1,
    };
    let mut buf = [0u8; 64];
    let len = core::cmp::min(title.len(), 63);
    buf[..len].copy_from_slice(&title.as_bytes()[..len]);
    buf[len] = 0;
    unsafe { (table.progress_begin)(buf.as_ptr(), total) }
}

/// Update progress bar current position.
pub fn progress_update(id: i32, current: u64) {
    if let Some(t) = get_table() {
        (t.progress_update)(id, current);
    }
}

/// Set or update the status message below the bar.
pub fn progress_set_message(id: i32, text: &str) {
    if let Some(t) = get_table() {
        let mut buf = [0u8; 128];
        let len = core::cmp::min(text.len(), 127);
        buf[..len].copy_from_slice(&text.as_bytes()[..len]);
        buf[len] = 0;
        unsafe { (t.progress_set_message)(id, buf.as_ptr()) };
    }
}

/// Mark progress as complete (100%).
pub fn progress_finish(id: i32) {
    if let Some(t) = get_table() {
        (t.progress_finish)(id);
    }
}

// ── Spinner ────────────────────────────────────

/// Start a spinner with a title (for tasks with unknown duration).
pub fn spinner_begin(title: &str) {
    if let Some(t) = get_table() {
        let mut buf = [0u8; 64];
        let len = core::cmp::min(title.len(), 63);
        buf[..len].copy_from_slice(&title.as_bytes()[..len]);
        buf[len] = 0;
        unsafe { (t.spinner_begin)(buf.as_ptr()) };
    }
}

/// Advance the spinner animation frame.
pub fn spinner_update() {
    if let Some(t) = get_table() {
        (t.spinner_update)();
    }
}

/// Stop the spinner and clear its line.
pub fn spinner_finish() {
    if let Some(t) = get_table() {
        (t.spinner_finish)();
    }
}
