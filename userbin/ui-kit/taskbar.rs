//! Classic Windows 95 taskbar component: Start button, task buttons and tray.

use crate::gfx::Canvas;
use crate::widgets::{bevel_raised, bevel_sunken};

/// Height reserved at the bottom of the desktop for the taskbar.
pub const TASKBAR_H: i32 = 28;
const TASK_X: i32 = 86;
const TASK_GAP: i32 = 4;

#[derive(Clone, Copy)]
pub struct Task<'a> {
    pub title: &'a [u8],
    pub kind: u8,
    pub pressed: bool,
    pub icon: Option<&'a [u32]>,
}

fn task_width(title: &[u8]) -> i32 {
    (title.len() as i32 * 8 + 40).max(120)
}

fn task_rect_at(c: &Canvas, x: i32, title: &[u8]) -> (i32, i32, i32, i32) {
    (x, c.h - TASKBAR_H + 3, task_width(title), 23)
}

/// Hit-test the visible task buttons (in draw order).
pub fn hit_task(c: &Canvas, tasks: &[Task<'_>], px: i32, py: i32) -> Option<usize> {
    let mut x = TASK_X;
    for (i, task) in tasks.iter().enumerate() {
        let (bx, by, bw, bh) = task_rect_at(c, x, task.title);
        if px >= bx && px < bx + bw && py >= by && py < by + bh {
            return Some(i);
        }
        x += bw + TASK_GAP;
    }
    None
}

pub fn draw(c: &mut Canvas, tasks: &[Task<'_>], start_label: &[u8]) {
    let w = c.w;
    let h = c.h;
    let ty = h - TASKBAR_H;
    c.fill(0, ty, w, TASKBAR_H, 0xC0C0C0);
    c.hline(0, ty, w, 0xFFFFFF);
    c.hline(0, ty + 1, w, 0xDFDFDF);

    // Start button (plain text, no trademarked logo).
    bevel_raised(c, 2, ty + 3, 74, 23);
    c.draw_text(17, ty + 6, start_label, 0x000000, 1, false);

    c.vline(80, ty + 4, 20, 0x808080);
    c.vline(81, ty + 4, 20, 0xFFFFFF);

    let mut x = TASK_X;
    for task in tasks {
        let (bx, by, bw, bh) = task_rect_at(c, x, task.title);
        if task.pressed {
            bevel_sunken(c, bx, by, bw, bh);
            c.fill(bx + 1, by + 1, bw - 2, bh - 2, 0xD4D0C8);
        } else {
            bevel_raised(c, bx, by, bw, bh);
        }
        if let Some(pixels) = task.icon {
            c.draw_argb_icon(bx + 4, by + 3, 16, pixels);
        } else {
            c.draw_icon(bx + 4, by + 3, 16, task.kind);
        }
        c.draw_text(bx + 24, by + 3, task.title, 0x000000, 1, false);
        x += bw + TASK_GAP;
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
