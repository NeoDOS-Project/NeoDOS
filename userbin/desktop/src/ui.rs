//! Windows 95-style desktop shell built on the shared ui-kit library.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::gfx::Canvas;
use crate::icon::{self, ICON_PIXELS, ICON_SIZE};
use crate::taskbar;
use crate::widgets::dotted_border;
use crate::window;
use crate::wm;

const W: i32 = 1024;
const H: i32 = 768;

struct IconBuf(UnsafeCell<[u32; ICON_PIXELS]>);
struct NxeFileBuf(UnsafeCell<[u8; 256 * 1024]>);
// SAFETY: desktop is single-threaded; the icon is loaded once in main.
unsafe impl Sync for IconBuf {}
unsafe impl Sync for NxeFileBuf {}
static NEOTOP_ICON: IconBuf = IconBuf(UnsafeCell::new([0u32; ICON_PIXELS]));
static NXE_ICON_BUF: NxeFileBuf = NxeFileBuf(UnsafeCell::new([0u8; 256 * 1024]));
static NEOTOP_ICON_OK: AtomicBool = AtomicBool::new(false);

fn log_i64(mut v: i64) {
    let neg = v < 0;
    if neg { v = -v; }
    let mut b = [0u8; 24];
    let mut i = b.len();
    if v == 0 { i -= 1; b[i] = b'0'; }
    while v > 0 && i > 0 {
        i -= 1;
        b[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    if neg && i > 0 { i -= 1; b[i] = b'-'; }
    let _ = libneodos::syscall::sys_write(1, &b[i..]);
}

/// Load NeoTop's icon embedded in its NXE metadata (`NEM_ICON`, tag 0x0012).
pub fn load_neotop_icon() {
    const NXE_PATH: &str = "C:\\NeoDOS\\System\\Tools\\neotop.nxe";
    let mut file = match libneodos::fs::File::open(NXE_PATH) {
        Ok(f) => f,
        Err(e) => {
            let _ = libneodos::syscall::sys_write(1, b"[desktop] icon open failed err=");
            log_i64(e);
            let _ = libneodos::syscall::sys_write(1, b"\r\n");
            return;
        }
    };
    let buf = unsafe { &mut *NXE_ICON_BUF.0.get() };
    let n = match file.read(buf) {
        Ok(n) => n,
        Err(e) => {
            let _ = libneodos::syscall::sys_write(1, b"[desktop] icon read failed err=");
            log_i64(e);
            let _ = libneodos::syscall::sys_write(1, b"\r\n");
            return;
        }
    };
    let pixels = unsafe { &mut *NEOTOP_ICON.0.get() };
    if icon::extract_nxe_icon(&buf[..n], pixels) {
        NEOTOP_ICON_OK.store(true, Ordering::Relaxed);
        let _ = libneodos::syscall::sys_write(1, b"[desktop] icon loaded from NXE\r\n");
    } else {
        let _ = libneodos::syscall::sys_write(1, b"[desktop] icon decode failed\r\n");
    }
}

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
    let icon_pixels = if NEOTOP_ICON_OK.load(Ordering::Relaxed) {
        Some(unsafe { &*NEOTOP_ICON.0.get() }.as_slice())
    } else {
        None
    };
    if let Some(win) = &neotop {
        if !win.minimized {
            draw_neotop_window(c, win, icon_pixels);
        }
        let pressed = !win.minimized;
        taskbar::draw(c, Some((b"NeoTop", 6, pressed)), icon_pixels);
    } else {
        taskbar::draw(c, None, icon_pixels);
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
        if i == 4 && NEOTOP_ICON_OK.load(Ordering::Relaxed) {
            let pixels = unsafe { &*NEOTOP_ICON.0.get() };
            c.draw_argb_icon(40, y, 48, pixels);
        } else {
            c.draw_icon(40, y, 48, kinds[i]);
        }
        c.draw_text_centered(64, y + 50, labels[i], 0xFFFFFF, 1, true);
    }
}

fn draw_neotop_window(c: &mut Canvas, win: &DesktopWindow, icon_pixels: Option<&[u32]>) {
    window::draw_frame(
        c,
        win.x,
        win.y,
        win.w,
        win.h,
        wm::NEOTOP_WINDOW_TITLE,
        6,
        icon_pixels,
        win.maximized,
    );
    let (cx, cy, cw, ch) = window::client_rect(win.x, win.y, win.w, win.h);
    wm::blit_client_scaled(c, cx, cy, cw, ch);
}
