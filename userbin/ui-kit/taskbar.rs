//! Classic Windows 95 taskbar component: Start button, task buttons and tray.

use crate::gfx::Canvas;
use crate::widgets::{bevel_raised, bevel_sunken};

/// Height reserved at the bottom of the desktop for the taskbar.
pub const TASKBAR_H: i32 = 28;

pub fn task_button_rect(c: &Canvas, title: &[u8]) -> (i32, i32, i32, i32) {
    let w = (title.len() as i32 * 8 + 40).max(120);
    (86, c.h - TASKBAR_H + 3, w, 23)
}

pub fn hit_task_button(c: &Canvas, title: &[u8], px: i32, py: i32) -> bool {
    let (x, y, w, h) = task_button_rect(c, title);
    px >= x && px < x + w && py >= y && py < y + h
}

pub fn draw(c: &mut Canvas, task: Option<(&[u8], u8, bool)>, icon_pixels: Option<&[u32]>) {
    let w = c.w;
    let h = c.h;
    let ty = h - TASKBAR_H;
    c.fill(0, ty, w, TASKBAR_H, 0xC0C0C0);
    c.hline(0, ty, w, 0xFFFFFF);
    c.hline(0, ty + 1, w, 0xDFDFDF);

    // Start button (plain text, no trademarked logo).
    bevel_raised(c, 2, ty + 3, 74, 23);
    c.draw_text(17, ty + 6, b"Start", 0x000000, 1, false);

    c.vline(80, ty + 4, 20, 0x808080);
    c.vline(81, ty + 4, 20, 0xFFFFFF);

    if let Some((title, kind, pressed)) = task {
        let (bx, by, bw, bh) = task_button_rect(c, title);
        if pressed {
            bevel_sunken(c, bx, by, bw, bh);
            c.fill(bx + 1, by + 1, bw - 2, bh - 2, 0xD4D0C8);
        } else {
            bevel_raised(c, bx, by, bw, bh);
        }
        if let Some(pixels) = icon_pixels {
            c.draw_argb_icon(bx + 4, by + 3, 16, pixels);
        } else {
            c.draw_icon(bx + 4, by + 3, 16, kind);
        }
        c.draw_text(bx + 24, by + 3, title, 0x000000, 1, false);
    }

    // System tray clock: local wall-clock time from the RTC/Registry.
    let tray_w = 90;
    let tx = w - tray_w - 2;
    bevel_sunken(c, tx, ty + 3, tray_w, 23);
    c.fill_circle(tx + 10, ty + 14, 3, 0x008000);
    let clock = current_time();
    c.draw_text(tx + 34, ty + 6, &clock, 0x000000, 1, false);
}

/// Current local wall-clock time formatted as `HH:MM` (24-hour, NUL-free).
/// Falls back to `--:--` when the RTC is unavailable.
pub fn current_time() -> [u8; 5] {
    let mut out = *b"--:--";
    if let Ok(dt) = libneodos::syscall::ob_get_local_datetime() {
        if dt.valid != 0 && dt.hour < 24 && dt.minute < 60 {
            out[0] = b'0' + dt.hour / 10;
            out[1] = b'0' + dt.hour % 10;
            out[2] = b':';
            out[3] = b'0' + dt.minute / 10;
            out[4] = b'0' + dt.minute % 10;
        }
    }
    out
}
