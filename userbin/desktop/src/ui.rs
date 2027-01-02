//! Windows 95-style desktop shell built on the shared ui-kit library.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::gfx::Canvas;
use desktop::focus::{WindowId, MAX_WINDOWS};
use crate::icon::{self, ICON_PIXELS};
use crate::taskbar::{self, Task};
use crate::term::Terminal;
use crate::termwin;
use crate::i18n_ids::*;
use crate::widgets::dotted_border;
use crate::window;
use crate::wm;
use libneodos::tr_id;

const W: i32 = 1024;
const H: i32 = 768;

pub const NEOSHELL_ICON_INDEX: usize = 1;
pub const NEOTOP_ICON_INDEX: usize = 4;
pub const DOOMRS_ICON_INDEX: usize = 5;

struct IconBuf(UnsafeCell<[u32; ICON_PIXELS]>);
const NXE_NOTE_BUF_SIZE: usize = 32 * 1024;
struct NoteBuf(UnsafeCell<[u8; NXE_NOTE_BUF_SIZE]>);
// SAFETY: desktop is single-threaded; icons are loaded once in main.
unsafe impl Sync for IconBuf {}
unsafe impl Sync for NoteBuf {}
static NEOTOP_ICON: IconBuf = IconBuf(UnsafeCell::new([0u32; ICON_PIXELS]));
static NEOSHELL_ICON: IconBuf = IconBuf(UnsafeCell::new([0u32; ICON_PIXELS]));
static DOOMRS_ICON: IconBuf = IconBuf(UnsafeCell::new([0u32; ICON_PIXELS]));
static NXE_NOTE_BUF: NoteBuf = NoteBuf(UnsafeCell::new([0u8; NXE_NOTE_BUF_SIZE]));
static NEOTOP_ICON_OK: AtomicBool = AtomicBool::new(false);
static NEOSHELL_ICON_OK: AtomicBool = AtomicBool::new(false);
static DOOMRS_ICON_OK: AtomicBool = AtomicBool::new(false);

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

fn log_icon(name: &[u8], msg: &[u8], err: Option<i64>) {
    let _ = libneodos::syscall::sys_write(1, b"[desktop] ");
    let _ = libneodos::syscall::sys_write(1, name);
    let _ = libneodos::syscall::sys_write(1, b" icon ");
    let _ = libneodos::syscall::sys_write(1, msg);
    if let Some(e) = err {
        let _ = libneodos::syscall::sys_write(1, b" err=");
        log_i64(e);
    }
    let _ = libneodos::syscall::sys_write(1, b"\r\n");
}

fn rd_u16(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn rd_u32(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn rd_u64(buf: &[u8], off: usize) -> Option<u64> {
    let b = buf.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn read_full(file: &mut libneodos::fs::File, buf: &mut [u8]) -> Result<(), i64> {
    let mut pos = 0usize;
    while pos < buf.len() {
        let n = file.read(&mut buf[pos..])?;
        if n == 0 {
            return Err(libneodos::syscall::EINVAL);
        }
        pos += n;
    }
    Ok(())
}

/// Decode the `NEM_ICON` embedded in an NXE's `.note.neodos` PT_NOTE segment.
/// Reads only the ELF/program headers and the note segment, so large app
/// binaries (DoomRS is >500 KiB) do not need to be buffered in full.
fn decode_nxe_icon(path: &str, out: &mut [u32; ICON_PIXELS]) -> Result<bool, i64> {
    let mut file = libneodos::fs::File::open(path)?;
    let mut ehdr = [0u8; 64];
    read_full(&mut file, &mut ehdr)?;
    if &ehdr[0..4] != b"\x7fELF" || ehdr[4] != 2 || ehdr[5] != 1 {
        return Ok(false);
    }
    let phoff = rd_u64(&ehdr, 32).ok_or(libneodos::syscall::EINVAL)?;
    let phentsize = rd_u16(&ehdr, 54).ok_or(libneodos::syscall::EINVAL)? as usize;
    let phnum = rd_u16(&ehdr, 56).ok_or(libneodos::syscall::EINVAL)? as usize;
    if phentsize < 56 || phnum == 0 || phnum > 128 {
        return Ok(false);
    }
    for i in 0..phnum {
        let ph_off = phoff
            .checked_add((i * phentsize) as u64)
            .ok_or(libneodos::syscall::EINVAL)?;
        let ph_off = i64::try_from(ph_off).map_err(|_| libneodos::syscall::EINVAL)?;
        file.seek(ph_off, 0)?;
        let mut ph = [0u8; 56];
        read_full(&mut file, &mut ph)?;
        if rd_u32(&ph, 0) != Some(4) {
            continue;
        }
        let seg_off = rd_u64(&ph, 8).ok_or(libneodos::syscall::EINVAL)?;
        let seg_len = rd_u64(&ph, 32).ok_or(libneodos::syscall::EINVAL)?;
        if seg_len == 0 || seg_len > NXE_NOTE_BUF_SIZE as u64 {
            return Ok(false);
        }
        let seg_off = i64::try_from(seg_off).map_err(|_| libneodos::syscall::EINVAL)?;
        file.seek(seg_off, 0)?;
        let note = unsafe { &mut *NXE_NOTE_BUF.0.get() };
        let len = seg_len as usize;
        read_full(&mut file, &mut note[..len])?;
        return Ok(icon::extract_nxe_icon_note(&note[..len], out));
    }
    Ok(false)
}

fn load_nxe_icon(
    name: &[u8],
    path: &str,
    out: &mut [u32; ICON_PIXELS],
    ok: &AtomicBool,
) {
    match decode_nxe_icon(path, out) {
        Ok(true) => {
            ok.store(true, Ordering::Relaxed);
            log_icon(name, b"loaded from NXE", None);
        }
        Ok(false) => log_icon(name, b"decode failed", None),
        Err(e) => log_icon(name, b"load failed", Some(e)),
    }
}

/// Load the application icons embedded in the NXE metadata (`NEM_ICON`, tag
/// 0x0012) for the desktop shortcuts.
pub fn load_app_icons() {
    let neotop = unsafe { &mut *NEOTOP_ICON.0.get() };
    load_nxe_icon(
        b"neotop",
        "C:\\NeoDOS\\System\\Tools\\neotop.nxe",
        neotop,
        &NEOTOP_ICON_OK,
    );
    let neoshell = unsafe { &mut *NEOSHELL_ICON.0.get() };
    load_nxe_icon(
        b"neoshell",
        "C:\\NeoDOS\\System\\neoshell.nxe",
        neoshell,
        &NEOSHELL_ICON_OK,
    );
    let doomrs = unsafe { &mut *DOOMRS_ICON.0.get() };
    load_nxe_icon(
        b"doomrs",
        "C:\\NeoDOS\\System\\Tools\\doomrs.nxe",
        doomrs,
        &DOOMRS_ICON_OK,
    );
}

pub fn neotop_icon() -> Option<&'static [u32]> {
    if NEOTOP_ICON_OK.load(Ordering::Relaxed) {
        Some(unsafe { &*NEOTOP_ICON.0.get() }.as_slice())
    } else {
        None
    }
}

pub fn neoshell_icon() -> Option<&'static [u32]> {
    if NEOSHELL_ICON_OK.load(Ordering::Relaxed) {
        Some(unsafe { &*NEOSHELL_ICON.0.get() }.as_slice())
    } else {
        None
    }
}

pub fn doomrs_icon() -> Option<&'static [u32]> {
    if DOOMRS_ICON_OK.load(Ordering::Relaxed) {
        Some(unsafe { &*DOOMRS_ICON.0.get() }.as_slice())
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub struct DesktopWindow {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
    pub minimized: bool,
}

/// App-specific content drawn inside a registered desktop window. Focus and
/// stacking come from `WindowView`/`FocusManager`, so adding a new variant here
/// does not change window-focus logic.
#[derive(Clone, Copy)]
pub enum WindowContent<'a> {
    NeoTop(DesktopWindow),
    Terminal(DesktopWindow, &'a Terminal),
}

#[derive(Clone, Copy)]
pub struct WindowView<'a> {
    pub id: WindowId,
    pub content: WindowContent<'a>,
    pub active: bool,
}

const EMPTY_TASK: Task<'static> = Task {
    title: b"",
    kind: 0,
    pressed: false,
    icon: None,
};

fn build_tasks(windows: &[WindowView<'_>]) -> ([Task<'static>; MAX_WINDOWS], usize) {
    let neotop_px = neotop_icon();
    let shell_px = neoshell_icon();
    let mut tasks = [EMPTY_TASK; MAX_WINDOWS];
    let mut count = 0usize;
    for view in windows {
        if count >= MAX_WINDOWS {
            break;
        }
        tasks[count] = match &view.content {
            WindowContent::NeoTop(win) => Task {
                title: tr_id!(IDS_APP_NEOTOP).as_bytes(),
                kind: 6,
                pressed: view.active && !win.minimized,
                icon: neotop_px,
            },
            WindowContent::Terminal(win, _) => Task {
                title: tr_id!(IDS_APP_NEOSHELL).as_bytes(),
                kind: 2,
                pressed: view.active && !win.minimized,
                icon: shell_px,
            },
        };
        count += 1;
    }
    (tasks, count)
}

pub fn draw_desktop(
    c: &mut Canvas,
    selected_icon: Option<usize>,
    windows: &[WindowView<'_>],
) {
    c.fill(0, 0, W, H, 0x008080);
    draw_desktop_icons(c, selected_icon);
    let neotop_px = neotop_icon();
    let shell_px = neoshell_icon();

    for view in windows {
        match &view.content {
            WindowContent::NeoTop(win) if !win.minimized => {
                draw_neotop_window(c, win, neotop_px, view.active);
            }
            WindowContent::Terminal(win, term) if !win.minimized => {
                draw_terminal_window(c, win, *term, shell_px, view.active);
            }
            _ => {}
        }
    }
    let (tasks, count) = build_tasks(windows);
    taskbar::draw(c, &tasks[..count], tr_id!(IDS_TASKBAR_START).as_bytes());
}

/// Taskbar hit-test returning the opaque window id under `(px, py)`.
pub fn task_hit(
    c: &Canvas,
    windows: &[WindowView<'_>],
    px: i32,
    py: i32,
) -> Option<WindowId> {
    let (tasks, count) = build_tasks(windows);
    taskbar::hit_task(c, &tasks[..count], px, py)
        .and_then(|index| windows.get(index).map(|view| view.id))
}

fn icon_top(i: usize) -> i32 {
    30 + i as i32 * 92
}

/// Hit-test the desktop icon column. Returns the icon index under `(x, y)`.
pub fn hit_desktop_icon(x: i32, y: i32) -> Option<usize> {
    if x < 14 || x >= 114 {
        return None;
    }
    for i in 0..6usize {
        let top = icon_top(i) - 4;
        if y >= top && y < top + 78 {
            return Some(i);
        }
    }
    None
}

fn draw_desktop_icons(c: &mut Canvas, selected: Option<usize>) {
    let kinds: [u8; 6] = [1, 2, 3, 4, 6, 0];
    let labels: [&[u8]; 6] = [
        tr_id!(IDS_ICON_MY_DOCUMENTS).as_bytes(),
        tr_id!(IDS_APP_NEOSHELL).as_bytes(),
        tr_id!(IDS_ICON_STUDIO).as_bytes(),
        tr_id!(IDS_ICON_RECYCLE_BIN).as_bytes(),
        tr_id!(IDS_APP_NEOTOP).as_bytes(),
        tr_id!(IDS_APP_DOOMRS).as_bytes(),
    ];

    if let Some(sel) = selected.filter(|&i| i < 6) {
        let top = icon_top(sel) - 4;
        c.fill_rounded_blend(14, top, 100, 78, 2, 0x000080, 150);
        dotted_border(c, 15, top + 1, 98, 76, 0xFFFFFF);
    }

    for i in 0..6usize {
        let y = icon_top(i);
        let pixels = match i {
            NEOSHELL_ICON_INDEX => neoshell_icon(),
            NEOTOP_ICON_INDEX => neotop_icon(),
            DOOMRS_ICON_INDEX => doomrs_icon(),
            _ => None,
        };
        if let Some(px) = pixels {
            c.draw_argb_icon(40, y, 48, px);
        } else {
            c.draw_icon(40, y, 48, kinds[i]);
        }
        c.draw_text_centered(64, y + 50, labels[i], 0xFFFFFF, 1, true);
    }
}

fn draw_neotop_window(
    c: &mut Canvas,
    win: &DesktopWindow,
    icon_pixels: Option<&[u32]>,
    active: bool,
) {
    window::draw_frame(
        c,
        win.x,
        win.y,
        win.w,
        win.h,
        tr_id!(IDS_WINDOW_NEOTOP_TITLE).as_bytes(),
        6,
        icon_pixels,
        win.maximized,
        active,
    );
    let (cx, cy, cw, ch) = window::client_rect(win.x, win.y, win.w, win.h);
    wm::blit_client_scaled(c, cx, cy, cw, ch);
}

fn draw_terminal_window(
    c: &mut Canvas,
    win: &DesktopWindow,
    term: &Terminal,
    icon_pixels: Option<&[u32]>,
    active: bool,
) {
    termwin::draw_frame(c, win, term, icon_pixels, active);
}
