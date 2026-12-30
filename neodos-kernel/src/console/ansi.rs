//! ANSI colour handling, parser state and CSI execution.
//!
//! Parser/cursor/colour state lives in the per-VT [`ConsoleState`] (`#993`), so
//! a partial escape sequence or split UTF-8 sequence from one VT/process can
//! never consume another VT's output. The active VT's state is mirrored into
//! atomics below for lock-free readers/tests.

use core::sync::atomic::{AtomicU8, AtomicU32, AtomicBool, Ordering};
use crate::font;
use crate::console::{ConsoleState, console_max_row, console_width};

// ── ANSI color table (16 standard VGA/ANSI colors) ─────────────────────────
pub(crate) const ANSI_COLORS: [u32; 16] = [
    0x000000, //  0: Black
    0xAA0000, //  1: Red
    0x00AA00, //  2: Green
    0xAA5500, //  3: Brown
    0x0000AA, //  4: Blue
    0xAA00AA, //  5: Magenta
    0x00AAAA, //  6: Cyan
    0xAAAAAA, //  7: White (light gray)
    0x555555, //  8: Bright Black (gray)
    0xFF5555, //  9: Bright Red
    0x55FF55, // 10: Bright Green
    0xFFFF55, // 11: Bright Yellow
    0x5555FF, // 12: Bright Blue
    0xFF55FF, // 13: Bright Magenta
    0x55FFFF, // 14: Bright Cyan
    0xFFFFFF, // 15: Bright White
];

// ── ANSI parser state machine ─────────────────────────────────────────────
pub(crate) const ANSI_NORMAL: u8 = 0;
pub(crate) const ANSI_ESC: u8 = 1;
pub(crate) const ANSI_CSI: u8 = 2;

// Color encoding: bits [31:24] = mode (0=ANSI 16-color, 1=256-color, 2=truecolor)
//                 bits [23:0]  = value (index for 0/1, RGB for truecolor)
pub(crate) const CM_ANSI: u32 = 0;
pub(crate) const CM_256: u32 = 1;
pub(crate) const CM_TRUECOLOR: u32 = 2;
const CM_SHIFT: u32 = 24;

pub(crate) fn enc_color(mode: u32, val: u32) -> u32 { (mode << CM_SHIFT) | (val & 0x00FF_FFFF) }
pub(crate) fn dec_mode(c: u32) -> u32 { (c >> CM_SHIFT) & 0x3 }
pub(crate) fn dec_val(c: u32) -> u32 { c & 0x00FF_FFFF }

/// Active-VT mirrors of the per-VT console state (read by IRQ cursor/tests).
pub(crate) static ANSI_STATE: AtomicU8 = AtomicU8::new(ANSI_NORMAL);
pub(crate) static ANSI_FG: AtomicU32 = AtomicU32::new(7);
pub(crate) static ANSI_BG: AtomicU32 = AtomicU32::new(0);
pub(crate) static ANSI_BOLD: AtomicBool = AtomicBool::new(false);

pub(crate) fn sync_ansi_mirrors(state: &ConsoleState) {
    ANSI_STATE.store(state.ansi_state, Ordering::Relaxed);
    ANSI_FG.store(state.fg, Ordering::Relaxed);
    ANSI_BG.store(state.bg, Ordering::Relaxed);
    ANSI_BOLD.store(state.bold, Ordering::Relaxed);
}

pub(crate) fn xterm_256_to_rgb(index: u8) -> u32 {
    if index < 16 {
        ANSI_COLORS[index as usize]
    } else if index < 232 {
        let i = index - 16;
        let r = (i / 36) % 6;
        let g = (i / 6) % 6;
        let b = i % 6;
        let to_byte = |v: u8| -> u8 { if v == 0 { 0 } else { v * 40 + 55 } };
        (to_byte(r) as u32) << 16
            | (to_byte(g) as u32) << 8
            | to_byte(b) as u32
    } else {
        let s = ((index - 232) * 10 + 8) as u32;
        (s << 16) | (s << 8) | s
    }
}

fn resolve_color_raw(enc: u32, bold: bool, is_fg: bool) -> u32 {
    let mode = dec_mode(enc);
    let val = dec_val(enc) as u8;
    match mode {
        CM_ANSI => {
            if is_fg {
                let idx = if bold && val < 8 { val + 8 } else { val };
                ANSI_COLORS[idx as usize]
            } else {
                ANSI_COLORS[val as usize]
            }
        }
        CM_256 => xterm_256_to_rgb(val),
        CM_TRUECOLOR => enc & 0x00FF_FFFF,
        _ => if is_fg { ANSI_COLORS[7] } else { ANSI_COLORS[0] },
    }
}

pub(crate) fn current_fg_rgb_for(state: &ConsoleState) -> u32 {
    resolve_color_raw(state.fg, state.bold, true)
}

pub(crate) fn current_bg_rgb_for(state: &ConsoleState) -> u32 {
    resolve_color_raw(state.bg, false, false)
}

/// Lock-free active-VT color lookup for the timer IRQ cursor path.
pub(crate) fn current_fg_rgb() -> u32 {
    resolve_color_raw(
        ANSI_FG.load(Ordering::Relaxed),
        ANSI_BOLD.load(Ordering::Relaxed),
        true,
    )
}

pub(crate) fn current_bg_rgb() -> u32 {
    resolve_color_raw(ANSI_BG.load(Ordering::Relaxed), false, false)
}

/// Reset ANSI attributes, parser and UTF-8 decoder fields of a state.
pub(crate) fn reset_ansi_fields(state: &mut ConsoleState) {
    state.fg = enc_color(CM_ANSI, 7);
    state.bg = enc_color(CM_ANSI, 0);
    state.bold = false;
    state.ansi_state = ANSI_NORMAL;
    state.csi_param = 0;
    state.csi_params = [0; 8];
    state.csi_count = 0;
    state.csi_has_digit = false;
    state.utf8_buf = [0; 4];
    state.utf8_len = 0;
    state.utf8_need = 0;
}

fn reset_csi(state: &mut ConsoleState) {
    state.csi_param = 0;
    state.csi_params = [0; 8];
    state.csi_count = 0;
    state.csi_has_digit = false;
}

// ── ANSI escape handler ───────────────────────────────────────────────────
pub(crate) fn handle_ansi_byte(state: &mut ConsoleState, vt: usize, active: bool, c: u8) {
    match state.ansi_state {
        ANSI_ESC => {
            if c == b'[' {
                // Enter CSI — reset parameter accumulators
                state.ansi_state = ANSI_CSI;
                reset_csi(state);
            } else {
                // Not a CSI sequence; abort back to normal
                state.ansi_state = ANSI_NORMAL;
            }
        }
        ANSI_CSI => {
            match c {
                b'0'..=b'9' => {
                    // Saturate instead of overflowing u16 on huge parameters (#1028).
                    state.csi_param = state.csi_param
                        .saturating_mul(10)
                        .saturating_add((c - b'0') as u16);
                    state.csi_has_digit = true;
                }
                b';' => {
                    if state.csi_count < state.csi_params.len() {
                        let i = state.csi_count;
                        state.csi_params[i] = state.csi_param;
                        state.csi_count += 1;
                    }
                    state.csi_param = 0;
                    state.csi_has_digit = false;
                }
                _ => {
                    // Command byte — finalise params and execute
                    if state.csi_has_digit && state.csi_count < state.csi_params.len() {
                        let i = state.csi_count;
                        state.csi_params[i] = state.csi_param;
                        state.csi_count += 1;
                    }
                    execute_ansi_csi(state, vt, active, c);
                    state.ansi_state = ANSI_NORMAL;
                    reset_csi(state);
                }
            }
        }
        _ => {
            state.ansi_state = ANSI_NORMAL;
        }
    }
}

fn execute_ansi_csi(state: &mut ConsoleState, vt: usize, active: bool, cmd: u8) {
    let count = state.csi_count;
    let params = state.csi_params;

    match cmd {
        b'm' => { // SGR — Select Graphic Rendition
            if count == 0 {
                state.fg = enc_color(CM_ANSI, 7);
                state.bg = enc_color(CM_ANSI, 0);
                state.bold = false;
            }
            let mut i = 0;
            while i < count {
                let p = params[i];
                match p {
                    0 => {
                        state.fg = enc_color(CM_ANSI, 7);
                        state.bg = enc_color(CM_ANSI, 0);
                        state.bold = false;
                    }
                    1 => { state.bold = true; }
                    22 => { state.bold = false; }
                    30..=37 => { state.fg = enc_color(CM_ANSI, (p - 30) as u32); }
                    38 => {
                        i += 1;
                        if i < count && params[i] == 5 && i + 1 < count {
                            i += 1;
                            state.fg = enc_color(CM_256, params[i] as u32);
                        } else if i < count && params[i] == 2 && i + 3 < count {
                            let r = (params[i + 1] & 0xFF) as u32;
                            let g = (params[i + 2] & 0xFF) as u32;
                            let b = (params[i + 3] & 0xFF) as u32;
                            state.fg = enc_color(CM_TRUECOLOR, (r << 16) | (g << 8) | b);
                            i += 3;
                        }
                    }
                    39 => { state.fg = enc_color(CM_ANSI, 7); }
                    40..=47 => { state.bg = enc_color(CM_ANSI, (p - 40) as u32); }
                    48 => {
                        i += 1;
                        if i < count && params[i] == 5 && i + 1 < count {
                            i += 1;
                            state.bg = enc_color(CM_256, params[i] as u32);
                        } else if i < count && params[i] == 2 && i + 3 < count {
                            let r = (params[i + 1] & 0xFF) as u32;
                            let g = (params[i + 2] & 0xFF) as u32;
                            let b = (params[i + 3] & 0xFF) as u32;
                            state.bg = enc_color(CM_TRUECOLOR, (r << 16) | (g << 8) | b);
                            i += 3;
                        }
                    }
                    49 => { state.bg = enc_color(CM_ANSI, 0); }
                    90..=97 => { state.fg = enc_color(CM_ANSI, (p - 90 + 8) as u32); }
                    100..=107 => { state.bg = enc_color(CM_ANSI, (p - 100 + 8) as u32); }
                    _ => {}
                }
                i += 1;
            }
        }

        b'H' | b'f' => { // CUP / HVP — cursor position, clamped to console bounds
            let row = if count >= 1 { params[0].max(1).saturating_sub(1) as usize } else { 0 };
            let col = if count >= 2 { params[1].max(1).saturating_sub(1) as usize } else { 0 };
            let max_row = console_max_row().max(1);
            let max_col = console_width().max(1);
            state.row = row.min(max_row - 1);
            state.col = col.min(max_col - 1);
        }

        b'J' => { // ED — erase in display
            let mode = if count >= 1 { params[0] } else { 0 };
            if mode == 2 {
                // Clear entire screen
                state.row = 0;
                state.col = 0;
                crate::input::manager::clear_shadow_for(vt);
                if active && !crate::input::manager::vt_is_graphics(vt) {
                    let bg = current_bg_rgb_for(state);
                    crate::graphics::with_renderer(|r| {
                        if let Some(r) = r {
                            r.clear(bg);
                        }
                    });
                }
            }
            // mode 0 and 1 are not implemented
        }

        b'A' => { // CUU — cursor up
            let n = if count >= 1 { params[0].max(1) as usize } else { 1 };
            state.row = state.row.saturating_sub(n);
        }

        b'B' => { // CUD — cursor down
            let n = if count >= 1 { params[0].max(1) as usize } else { 1 };
            let max_row = console_max_row().max(1);
            state.row = core::cmp::min(state.row.saturating_add(n), max_row - 1);
        }

        b'C' => { // CUF — cursor right
            let n = if count >= 1 { params[0].max(1) as usize } else { 1 };
            let max_col = console_width().max(1);
            state.col = core::cmp::min(state.col.saturating_add(n), max_col - 1);
        }

        b'D' => { // CUB — cursor left
            let n = if count >= 1 { params[0].max(1) as usize } else { 1 };
            state.col = state.col.saturating_sub(n);
        }

        b'G' => { // CHA — cursor horizontal absolute
            let col = if count >= 1 { params[0].max(1).saturating_sub(1) as usize } else { 0 };
            let max_col = console_width().max(1);
            state.col = core::cmp::min(col, max_col - 1);
        }

        b'K' => { // EL — erase in line
            let mode = if count >= 1 { params[0] } else { 0 };
            if mode == 0 || mode == 2 {
                let row = state.row.min(console_max_row().max(1) - 1);
                let start_col = if mode == 0 { state.col } else { 0 };
                let max_col = console_width();
                crate::input::manager::clear_shadow_line_for(
                    vt,
                    row,
                    start_col,
                    max_col.min(crate::input::vt::VT_CONSOLE_COLS),
                );
                if active && !crate::input::manager::vt_is_graphics(vt) {
                    let bg = current_bg_rgb_for(state);
                    crate::graphics::with_renderer(|r| {
                        let Some(r) = r else { return };
                        for col in start_col..max_col {
                            let x = col * font::cell_width();
                            let y = row * font::cell_height();
                            font::draw_char_on(r, b' ', x, y, bg, bg);
                        }
                    });
                }
            }
        }

        _ => {} // unsupported — silently ignore
    }
}
