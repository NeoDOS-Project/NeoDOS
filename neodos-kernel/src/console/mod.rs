// src/console.rs
// ANSI-capable console driver: parses escape sequences, renders with 16-color palette

use core::fmt::{Write, Result, Arguments};
use crate::graphics::RENDERER;
use crate::font;

const VGA_WIDTH: usize = 160;
const VGA_HEIGHT: usize = 50;

use core::sync::atomic::{AtomicUsize, AtomicBool, Ordering};

// Active-VT mirrors kept for lock-free IRQ cursor reads and diagnostics.
pub(crate) static ROW: AtomicUsize = AtomicUsize::new(0);
pub(crate) static COL: AtomicUsize = AtomicUsize::new(0);

/// Serializes console state (per-VT active state, VT shadows, parser) and the
/// transition hand-off. Every blocking acquisition disables interrupts first,
/// so a timer/keyboard IRQ can never interrupt a holder on the same CPU and
/// spin on it (INV-3). IRQ-side cursor drawing stays lock-free (`try_lock` on
/// `RENDERER` + atomics).
static CONSOLE_LOCK: spin::Mutex<()> = spin::Mutex::new(());

#[inline]
pub(crate) fn with_console_lock<R>(f: impl FnOnce() -> R) -> R {
    crate::hal::without_interrupts(|| {
        let _guard = CONSOLE_LOCK.lock();
        f()
    })
}

// ── Cursor blink ──
static CURSOR_VISIBLE: AtomicBool = AtomicBool::new(true);
static CURSOR_BLINK_ENABLED: AtomicBool = AtomicBool::new(false);
static CURSOR_BLINK_COUNTER: AtomicUsize = AtomicUsize::new(0);
const CURSOR_BLINK_INTERVAL: usize = 18; // ticks (~every 18ms at 1KHz = ~55 Hz)


mod ansi;
mod tests;

use ansi::{ANSI_NORMAL, ANSI_ESC, handle_ansi_byte, current_fg_rgb_for,
           current_bg_rgb_for, current_fg_rgb, current_bg_rgb, ANSI_COLORS,
           sync_ansi_mirrors};
pub use tests::{register_ansi_tests, register_render_tests};

// ── VgaWriter (fmt::Write) ─────────────────────────────────────────────────
pub struct VgaWriter;

impl Write for VgaWriter {
    fn write_str(&mut self, s: &str) -> Result {
        // Caller owns CONSOLE_LOCK (see `_print`).
        write_active_bytes_locked(s.as_bytes());
        Ok(())
    }
}

fn codepoint_to_byte(cp: u32) -> u8 {
    if cp <= 0xFF {
        cp as u8
    } else {
        match cp {
            0x20AC => 0x80, // €
            0x2500 => 0x82, // ─
            0x2502 => 0x83, // │
            0x2514 => 0x84, // └
            0x251C => 0x85, // ├
            0xFFFD => b'?', // replacement for invalid UTF-8 (#1026)
            _      => 0x81, // full block fallback
        }
    }
}

pub fn _print(args: Arguments) {
    if crate::graphics::emergency_active() { return; }
    with_console_lock(|| {
        let mut writer = VgaWriter;
        let _ = Write::write_fmt(&mut writer, args);
    });
    if crate::graphics::emergency_active() { return; }
    crate::serial_print!("{}", args);
}

pub fn init() {}

#[derive(Clone, Copy)]
pub struct ConsoleState {
    pub row: usize,
    pub col: usize,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
    pub cursor_visible: bool,
    // Per-VT ANSI parser state (#993).
    pub ansi_state: u8,
    pub csi_param: u16,
    pub csi_params: [u16; 8],
    pub csi_count: usize,
    pub csi_has_digit: bool,
    // Per-VT streaming UTF-8 decoder (#1026).
    pub utf8_buf: [u8; 4],
    pub utf8_len: u8,
    pub utf8_need: u8,
}

impl ConsoleState {
    pub const fn new() -> Self {
        ConsoleState {
            row: 0,
            col: 0,
            fg: 7,
            bg: 0,
            bold: false,
            cursor_visible: true,
            ansi_state: ANSI_NORMAL,
            csi_param: 0,
            csi_params: [0; 8],
            csi_count: 0,
            csi_has_digit: false,
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
        }
    }
}

/// Authoritative state of the active VT (protected by `CONSOLE_LOCK`; the
/// inner mutex keeps snapshots safe against accidental re-entry).
static ACTIVE_STATE: spin::Mutex<ConsoleState> = spin::Mutex::new(ConsoleState::new());

pub(crate) fn active_state_snapshot() -> ConsoleState {
    let mut s = *ACTIVE_STATE.lock();
    s.cursor_visible = CURSOR_VISIBLE.load(Ordering::Relaxed);
    s
}

pub(crate) fn store_active_state_unlocked(state: &ConsoleState) {
    let s = *state;
    *ACTIVE_STATE.lock() = s;
    ROW.store(s.row, Ordering::SeqCst);
    COL.store(s.col, Ordering::SeqCst);
    CURSOR_VISIBLE.store(s.cursor_visible, Ordering::Relaxed);
    sync_ansi_mirrors(&s);
}

pub(crate) fn save_state_unlocked() -> ConsoleState {
    active_state_snapshot()
}

pub(crate) fn restore_state_unlocked(state: &ConsoleState) {
    store_active_state_unlocked(state);
    draw_cursor(state.cursor_visible);
}

pub fn save_state() -> ConsoleState {
    with_console_lock(save_state_unlocked)
}

pub fn restore_state(state: &ConsoleState) {
    with_console_lock(|| restore_state_unlocked(state));
}

pub(crate) fn redraw_from_shadow_unlocked(shadow: &crate::input::vt::VtShadowBuffer) {
    // Caller holds CONSOLE_LOCK (VT switch now runs from deferred work, never
    // directly from the keyboard IRQ). Hold the renderer once, IRQ-safe.
    if crate::input::manager::vt_is_graphics(crate::input::active_vt()) {
        return;
    }
    crate::graphics::with_renderer(|r| {
        let Some(r) = r else { return };
        r.clear(ANSI_COLORS[0]);
        let max_row = (r.fb.height / font::cell_height())
            .clamp(1, VGA_HEIGHT)
            .min(crate::input::vt::VT_CONSOLE_ROWS);
        let max_col = (r.fb.width / font::cell_width())
            .clamp(1, VGA_WIDTH)
            .min(crate::input::vt::VT_CONSOLE_COLS);
        for row in 0..max_row {
            for col in 0..max_col {
                let ch = shadow.chars[row][col];
                if ch != 0 {
                    let attr = shadow.attrs[row][col];
                    font::draw_char_on(
                        r, ch, col * font::cell_width(), row * font::cell_height(),
                        attr.fg, attr.bg);
                }
            }
        }
    });
}

pub(crate) fn console_max_row() -> usize {
    crate::graphics::with_renderer(|r| match r {
        Some(r) => (r.fb.height / font::cell_height()).clamp(1, VGA_HEIGHT),
        None => VGA_HEIGHT,
    })
}


// ── Character output ──────────────────────────────────────────────────────

fn flush_invalid_utf8(state: &mut ConsoleState, vt: usize, active: bool) {
    state.utf8_len = 0;
    state.utf8_need = 0;
    emit_codepoint(state, vt, active, 0xFFFD);
}

fn feed_utf8_byte(state: &mut ConsoleState, vt: usize, active: bool, c: u8) {
    loop {
        if state.ansi_state != ANSI_NORMAL {
            handle_ansi_byte(state, vt, active, c);
            return;
        }
        if state.utf8_len == 0 {
            if c == 0x1b {
                state.ansi_state = ANSI_ESC;
                return;
            }
            let need = match c {
                0x00..=0x7F => {
                    emit_codepoint(state, vt, active, c as u32);
                    return;
                }
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => {
                    emit_codepoint(state, vt, active, 0xFFFD);
                    return;
                }
            };
            state.utf8_buf[0] = c;
            state.utf8_len = 1;
            state.utf8_need = need;
            return;
        }
        // Continuation byte?
        if (c & 0xC0) != 0x80 {
            // Incomplete sequence interrupted by another byte: emit U+FFFD and
            // reprocess the current byte (it may itself start a new sequence).
            flush_invalid_utf8(state, vt, active);
            continue;
        }
        let len = state.utf8_len as usize;
        if len >= 4 {
            flush_invalid_utf8(state, vt, active);
            continue;
        }
        state.utf8_buf[len] = c;
        state.utf8_len += 1;
        if state.utf8_len == state.utf8_need {
            let need = state.utf8_need as usize;
            let cp = match core::str::from_utf8(&state.utf8_buf[..need]) {
                Ok(s) => s.chars().next().map(|ch| ch as u32).unwrap_or(0xFFFD),
                Err(_) => 0xFFFD,
            };
            state.utf8_len = 0;
            state.utf8_need = 0;
            emit_codepoint(state, vt, active, cp);
        }
        return;
    }
}

fn emit_codepoint(state: &mut ConsoleState, vt: usize, active: bool, cp: u32) {
    let max_row = console_max_row().max(1);
    let max_col = console_width().max(1);
    match cp {
        10 => {
            state.row = state.row.saturating_add(1);
            state.col = 0;
        }
        13 => {
            state.col = 0;
        }
        8 => {
            state.col = state.col.saturating_sub(1);
            let row = state.row;
            let col = state.col;
            draw_char_at(state, vt, active, b' ', row, col);
        }
        _ => {
            let ch = codepoint_to_byte(cp);
            let row = state.row;
            let col = state.col;
            draw_char_at(state, vt, active, ch, row, col);
            state.col = state.col.saturating_add(1);
        }
    }

    if state.col >= max_col {
        state.col = 0;
        state.row = state.row.saturating_add(1);
    }
    if state.row >= max_row {
        scroll_for_vt(state, vt, active);
        state.row = max_row - 1;
        state.col = 0;
    }
}

fn process_byte(state: &mut ConsoleState, vt: usize, active: bool, c: u8) {
    if state.ansi_state != ANSI_NORMAL {
        handle_ansi_byte(state, vt, active, c);
        return;
    }
    feed_utf8_byte(state, vt, active, c);
}

fn write_active_bytes_locked(bytes: &[u8]) {
    let vt = crate::input::active_vt();
    let mut state = active_state_snapshot();
    for &b in bytes {
        process_byte(&mut state, vt, true, b);
    }
    store_active_state_unlocked(&state);
}

/// Write a byte buffer exactly as stdout/stdout would: valid UTF-8 is decoded
/// across calls, invalid bytes become U+FFFD, and ANSI parsing/cursor state is
/// kept per VT. Returns the number of bytes accepted (#1026).
pub fn write_bytes_for_vt(vt: usize, bytes: &[u8]) -> usize {
    let vt = if vt < crate::input::vt::VT_COUNT { vt } else { 0 };
    if crate::graphics::emergency_active() {
        return bytes.len();
    }
    with_console_lock(|| {
        let active = crate::input::active_vt();
        if vt == active {
            write_active_bytes_locked(bytes);
        } else {
            crate::input::manager::modify_vt_console_state(vt, |state| {
                for &b in bytes {
                    process_byte(state, vt, false, b);
                }
            });
        }
    });
    bytes.len()
}

fn draw_char_at(state: &ConsoleState, vt: usize, active: bool, c: u8, row: usize, col: usize) {
    let fg = current_fg_rgb_for(state);
    let bg = current_bg_rgb_for(state);
    if active && !crate::input::manager::vt_is_graphics(vt) {
        let x = col * font::cell_width();
        let y = row * font::cell_height();
        font::draw_char(c, x, y, fg, bg);
    }
    let attr = crate::input::vt::VtCellAttr { fg, bg, bold: state.bold };
    crate::input::manager::shadow_put_cell(vt, row, col, c, attr);
}

fn scroll_for_vt(state: &ConsoleState, vt: usize, active: bool) {
    // Keep the VT shadow coherent even while graphical rendering is suppressed
    // (splash active / no framebuffer) so VT switches redraw the right content.
    crate::input::manager::scroll_shadow_for(vt);
    if !active || crate::input::manager::vt_is_graphics(vt) {
        return;
    }
    let bg_rgb = current_bg_rgb_for(state);
    crate::graphics::with_renderer(|r| {
        let Some(r) = r else { return };
        let fb = r.fb.base_address as *mut u32;
        let stride = r.fb.stride;
        let row_h = font::cell_height();
        let fb_height_pixels = r.fb.height;
        let visible_rows = fb_height_pixels / row_h;
        if visible_rows < 2 { return; }
        let rows_total = visible_rows * row_h;
        let bg = r.pack_color(bg_rgb);

        unsafe {
            core::ptr::copy(
                fb.add(row_h * stride),
                fb,
                (rows_total - row_h) * stride,
            );

            let last = fb.add((rows_total - row_h) * stride);
            // Fill new blank row with the format-correct background word.
            crate::hal::raw::raw_rep_stosd(last, row_h * stride, bg);
        }
    });
}

pub fn print_str(s: &str) {
    if crate::graphics::emergency_active() { return; }
    with_console_lock(|| {
        write_active_bytes_locked(s.as_bytes());
    });
    if crate::graphics::emergency_active() { return; }
    crate::serial_print!("{}", s);
}

pub fn draw_cursor(visible: bool) {
    // Never paint the cursor over the boot splash, during the dismiss
    // transition, before the mapping is published, during an emergency, or on
    // a VT owned by a graphics client (#465).
    if !crate::graphics::console_ready() {
        return;
    }
    if crate::input::manager::vt_is_graphics(crate::input::active_vt()) {
        return;
    }
    // Cursor blinking is driven from the BSP timer IRQ (`cursor_timer_tick`).
    // INV-3: an IRQ handler MUST NOT block on a spinlock that non-IRQ context
    // can hold with interrupts enabled. If the timer interrupts a thread inside
    // `scroll()`/`draw_char()` while it holds `RENDERER`, a blocking
    // `RENDERER.lock()` here would spin forever on the same CPU with interrupts
    // disabled and wedge the BSP (the observed system-wide freeze). Use
    // `try_lock` and skip this blink frame when the renderer is busy; the next
    // blink tick retries.
    let guard = match RENDERER.try_lock() {
        Some(g) => g,
        None => return,
    };
    if !crate::graphics::console_ready() {
        return;
    }
    let Some(r) = guard.as_ref() else { return };
    // Read the framebuffer geometry from the held guard instead of calling
    // `console_max_row`/`console_width`, which would take the lock again.
    let max_row = (r.fb.height / font::cell_height()).clamp(1, VGA_HEIGHT);
    let max_col = (r.fb.width / font::cell_width()).clamp(1, VGA_WIDTH);
    let row = ROW.load(Ordering::SeqCst).min(max_row - 1);
    let col = COL.load(Ordering::SeqCst).min(max_col - 1);
    let x = col * font::cell_width();
    let y = row * font::cell_height();
    if visible {
        font::draw_char_on(r, b'_', x, y, current_fg_rgb(), current_bg_rgb());
    } else {
        let bg = current_bg_rgb();
        font::draw_char_on(r, b' ', x, y, bg, bg);
    }
}

/// Enable or disable automatic cursor blinking.
/// When enabled, the blink state toggles on each timer tick.
pub fn set_cursor_blink(enabled: bool) {
    if crate::graphics::emergency_active() { return; }
    with_console_lock(|| {
        CURSOR_BLINK_ENABLED.store(enabled, Ordering::SeqCst);
        CURSOR_VISIBLE.store(true, Ordering::SeqCst);
        CURSOR_BLINK_COUNTER.store(0, Ordering::SeqCst);
        draw_cursor(true);
    });
}

/// Called from the timer IRQ every tick.
/// Toggles cursor visibility when blink is enabled.
pub fn cursor_timer_tick() {
    if !CURSOR_BLINK_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if crate::input::manager::vt_is_graphics(crate::input::active_vt()) {
        return;
    }
    let cnt = CURSOR_BLINK_COUNTER.fetch_add(1, Ordering::Relaxed);
    if cnt.is_multiple_of(CURSOR_BLINK_INTERVAL) {
        let visible = !CURSOR_VISIBLE.load(Ordering::Relaxed);
        CURSOR_VISIBLE.store(visible, Ordering::Relaxed);
        draw_cursor(visible);
    }
}

/// Check if cursor blink is currently enabled.
pub fn cursor_blink_enabled() -> bool {
    CURSOR_BLINK_ENABLED.load(Ordering::SeqCst)
}

pub fn clear_screen() {
    if crate::graphics::emergency_active() { return; }
    with_console_lock(|| {
        let vt = crate::input::active_vt();
        let mut state = active_state_snapshot();
        state.row = 0;
        state.col = 0;
        crate::input::manager::clear_shadow_for(vt);
        let bg = current_bg_rgb_for(&state);
        if !crate::input::manager::vt_is_graphics(vt) {
            crate::graphics::with_renderer(|r| {
                if let Some(r) = r {
                    r.clear(bg);
                }
            });
        }
        store_active_state_unlocked(&state);
    });
}

/// Dismiss the bootloader splash and hand the display to the interactive
/// console. Called from userland (NeoShell/NeoLogon/future NeoUI) through
/// `ObSetInfoClass::DismissBootSplash`, and from critical boot failures.
/// The state transition is claimed atomically (only one caller wins) so the
/// ANSI/cursor/ROW/COL/VT reset happens exactly once, under the console lock
/// while graphical rendering is blocked (`Dismissing`), and only then is the
/// framebuffer cleared and `ConsoleReady` published.
pub fn dismiss_boot_splash() -> bool {
    let promoted = with_console_lock(|| {
        if !crate::graphics::try_begin_splash_dismiss() {
            return false;
        }
        let mut state = active_state_snapshot();
        state.row = 0;
        state.col = 0;
        state.cursor_visible = true;
        ansi::reset_ansi_fields(&mut state);
        store_active_state_unlocked(&state);
        CURSOR_BLINK_ENABLED.store(false, Ordering::SeqCst);
        CURSOR_VISIBLE.store(true, Ordering::SeqCst);
        CURSOR_BLINK_COUNTER.store(0, Ordering::SeqCst);
        crate::input::reset_vt_state();
        crate::graphics::finish_splash_dismiss()
    });
    if promoted {
        // Affirmative, machine-checkable hand-off evidence for readiness
        // tests; only the real console dismissal path emits it, never a
        // synthetic state-machine test or Emergency transition.
        crate::serial_println!("[console] splash state=ConsoleReady");
    }
    promoted
}

/// Panic-path reveal: switch graphics to Emergency and best-effort clear the
/// splash without blocking on the renderer lock or touching console/VT state.
pub fn reveal_boot_splash_for_panic() {
    crate::graphics::reveal_for_panic();
}

/// Best-effort panic text output to the framebuffer. No allocation, no
/// blocking lock, no ANSI/VT/console state mutation.
pub fn emergency_print_args(args: Arguments) {
    struct EmergencyWriter;
    impl Write for EmergencyWriter {
        fn write_str(&mut self, s: &str) -> Result {
            crate::graphics::emergency_write_str(s);
            Ok(())
        }
    }
    let mut w = EmergencyWriter;
    let _ = Write::write_fmt(&mut w, args);
}

/// Restore the text console after the active VT's graphics client released it
/// (free buffer or process exit). Caller must have cleared the VT mode first.
pub fn restore_text_after_graphics(vt: usize) {
    if vt != crate::input::active_vt() {
        return;
    }
    with_console_lock(|| {
        let state = crate::input::manager::vt_console_state(vt)
            .unwrap_or_else(ConsoleState::new);
        restore_state_unlocked(&state);
        crate::input::manager::redraw_vt_shadow(vt);
    });
}

pub(crate) fn console_width() -> usize {
    crate::graphics::with_renderer(|r| match r {
        Some(r) => (r.fb.width / font::cell_width()).clamp(1, VGA_WIDTH),
        None => VGA_WIDTH,
    })
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::console::_print(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\r\n"));
    ($($arg:tt)*) => ($crate::print!("{}\r\n", format_args!($($arg)*)));
}
