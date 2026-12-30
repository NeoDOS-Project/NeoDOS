//! Windows 95-style desktop shell built on the shared ui-kit library.

use crate::gfx::Canvas;
use crate::taskbar;
use crate::widgets::dotted_border;
use crate::window;
use crate::wm;

const W: i32 = 1024;
const H: i32 = 768;

pub struct DesktopWindow {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
    pub minimized: bool,
}

pub fn draw_desktop(
    c: &mut Canvas,
    selected_icon: Option<usize>,
    neotop: Option<DesktopWindow>,
) {
    c.fill(0, 0, W, H, 0x008080);
    draw_desktop_icons(c, selected_icon);
    if let Some(win) = &neotop {
        if !win.minimized {
            draw_neotop_window(c, win);
        }
        let pressed = !win.minimized;
        taskbar::draw(c, Some((b"NeoTop", 6, pressed)));
    } else {
        taskbar::draw(c, None);
    }
}

fn icon_top(i: usize) -> i32 {
    30 + i as i32 * 92
}

/// Hit-test the desktop icon column. Returns the icon index under `(x, y)`.
pub fn hit_desktop_icon(x: i32, y: i32) -> Option<usize> {
    if x < 14 || x >= 114 {
        return None;
    }
    for i in 0..5usize {
        let top = icon_top(i) - 4;
        if y >= top && y < top + 78 {
            return Some(i);
        }
    }
    None
}

fn draw_desktop_icons(c: &mut Canvas, selected: Option<usize>) {
    let kinds: [u8; 5] = [1, 2, 3, 4, 6];
    let labels: [&[u8]; 5] = [
        b"My Documents",
        b"Terminal",
        b"Studio",
        b"Recycle Bin",
        b"NeoTop",
    ];

    if let Some(sel) = selected.filter(|&i| i < 5) {
        let top = icon_top(sel) - 4;
        c.fill_rounded_blend(14, top, 100, 78, 2, 0x000080, 150);
        dotted_border(c, 15, top + 1, 98, 76, 0xFFFFFF);
    }

    for i in 0..5usize {
        let y = icon_top(i);
        c.draw_icon(40, y, 48, kinds[i]);
        c.draw_text_centered(64, y + 50, labels[i], 0xFFFFFF, 1, true);
    }
}

fn draw_neotop_window(c: &mut Canvas, win: &DesktopWindow) {
    window::draw_frame(
        c,
        win.x,
        win.y,
        win.w,
        win.h,
        wm::NEOTOP_WINDOW_TITLE,
        6,
        win.maximized,
    );
    let (cx, cy, cw, ch) = window::client_rect(win.x, win.y, win.w, win.h);
    wm::blit_client_scaled(c, cx, cy, cw, ch);
}
