//! Desktop window manager + external GUI app launcher.
//!
//! Window geometry, dragging, minimize/maximize and caption hit-testing come
//! from the shared `ui-kit/window.rs` component. The app process renders its
//! client area and streams RLE frames over a pipe.

use core::cell::UnsafeCell;
use libneodos::syscall::{self, ObSetInfoClass};
use crate::gfx::Canvas;
use crate::window::{CaptionAction, WindowState};
use crate::window_proto::{
    pack_header, unpack_header, unpack_run, CLIENT_H, CLIENT_PIXELS, CLIENT_W, HEADER_LEN,
    RUN_LEN, WIN_H, WIN_W,
};

const NEOTOP_OB_PATH: &str = "\\Global\\FileSystem\\C:\\NeoDOS\\System\\Tools\\neotop.nxe";
const NEOTOP_TITLE: &[u8] = b"NeoTop - System Monitor";

struct ClientBuf(UnsafeCell<[u32; CLIENT_PIXELS]>);
// SAFETY: desktop is single-threaded; window frames are parsed and drawn on
// the same user thread.
unsafe impl Sync for ClientBuf {}
static CLIENT_BUF: ClientBuf = ClientBuf(UnsafeCell::new([0u32; CLIENT_PIXELS]));

const MAX_READS_PER_POLL: usize = 64;

struct FrameParser {
    hdr: [u8; HEADER_LEN],
    hdr_len: usize,
    run: [u8; RUN_LEN],
    run_len: usize,
    remaining: usize,
    pos: usize,
    expect_header: bool,
}

impl FrameParser {
    fn new() -> Self {
        FrameParser {
            hdr: [0; HEADER_LEN],
            hdr_len: 0,
            run: [0; RUN_LEN],
            run_len: 0,
            remaining: 0,
            pos: 0,
            expect_header: true,
        }
    }

    fn reset(&mut self) {
        self.hdr_len = 0;
        self.run_len = 0;
        self.remaining = 0;
        self.pos = 0;
        self.expect_header = true;
    }

    fn feed(&mut self, client: &mut [u32], bytes: &[u8]) -> bool {
        let mut completed = false;
        for &b in bytes {
            if self.expect_header {
                self.hdr[self.hdr_len] = b;
                self.hdr_len += 1;
                if self.hdr_len == HEADER_LEN {
                    self.hdr_len = 0;
                    if let Some((_fid, w, h)) = unpack_header(&self.hdr) {
                        if w as i32 == CLIENT_W && h as i32 == CLIENT_H {
                            self.remaining = CLIENT_PIXELS;
                            self.pos = 0;
                            self.run_len = 0;
                            self.expect_header = false;
                        } else {
                            self.reset();
                        }
                    } else {
                        self.reset();
                    }
                }
            } else {
                self.run[self.run_len] = b;
                self.run_len += 1;
                if self.run_len == RUN_LEN {
                    self.run_len = 0;
                    let (color, count) = unpack_run(&self.run);
                    let cnt = count as usize;
                    if cnt == 0 || cnt > self.remaining {
                        self.reset();
                        continue;
                    }
                    let end = self.pos + cnt;
                    for px in &mut client[self.pos..end] {
                        *px = color & 0x00FF_FFFF;
                    }
                    self.pos = end;
                    self.remaining -= cnt;
                    if self.remaining == 0 {
                        completed = true;
                        self.expect_header = true;
                        self.hdr_len = 0;
                        self.pos = 0;
                        self.run_len = 0;
                    }
                }
            }
        }
        completed
    }
}

pub enum PipeEvent {
    None,
    Frame,
    Closed,
}

pub struct WindowManager {
    pub open: bool,
    win: WindowState,
    child_fd: Option<u8>,
    pipe_fd: Option<u8>,
    parser: FrameParser,
    pipe_seq: u32,
    pub frames: u32,
}

impl WindowManager {
    pub fn new() -> Self {
        WindowManager {
            open: false,
            win: WindowState::new(
                190,
                70,
                WIN_W,
                WIN_H,
                crate::present::SCREEN_W,
                crate::present::SCREEN_H,
                crate::taskbar::TASKBAR_H,
            ),
            child_fd: None,
            pipe_fd: None,
            parser: FrameParser::new(),
            pipe_seq: 0,
            frames: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_visible(&self) -> bool {
        self.open && self.win.visible()
    }

    pub fn is_minimized(&self) -> bool {
        self.win.minimized
    }

    pub fn is_maximized(&self) -> bool {
        self.win.maximized
    }

    pub fn rect(&self) -> (i32, i32, i32, i32) {
        self.win.rect()
    }

    pub fn client_rect(&self) -> (i32, i32, i32, i32) {
        self.win.client_rect()
    }

    pub fn caption_at(&self, px: i32, py: i32) -> Option<CaptionAction> {
        if !self.open {
            return None;
        }
        self.win.caption_at(px, py)
    }

    pub fn title_hit(&self, px: i32, py: i32) -> bool {
        self.open && self.win.title_hit(px, py)
    }

    pub fn start_drag(&mut self, px: i32, py: i32) {
        self.win.start_drag(px, py);
    }

    pub fn end_drag(&mut self) {
        self.win.end_drag();
    }

    pub fn is_dragging(&self) -> bool {
        self.win.is_dragging()
    }

    pub fn drag_to(&mut self, px: i32, py: i32) -> Option<(i32, i32, i32, i32)> {
        self.win.drag_to(px, py)
    }

    pub fn minimize(&mut self) {
        self.win.minimize();
    }

    pub fn restore_minimized(&mut self) {
        self.win.restore_minimized();
    }

    pub fn toggle_maximize(&mut self) {
        self.win.toggle_maximize();
    }

    fn make_pipe_name(&mut self) -> [u8; 32] {
        let pid = syscall::sys_getpid();
        self.pipe_seq = self.pipe_seq.wrapping_add(1);
        let mut name = [0u8; 32];
        let mut n = 0usize;
        for &b in b"\\Pipe\\neotop_w" {
            name[n] = b;
            n += 1;
        }
        let vals = [pid as u64, self.pipe_seq as u64];
        for (vi, &v) in vals.iter().enumerate() {
            if vi != 0 {
                name[n] = b'_';
                n += 1;
            }
            let mut tmp = [0u8; 20];
            let mut len = 0usize;
            let mut x = v;
            if x == 0 {
                tmp[0] = b'0';
                len = 1;
            } else {
                let mut rev = [0u8; 20];
                while x > 0 {
                    rev[len] = b'0' + (x % 10) as u8;
                    x /= 10;
                    len += 1;
                }
                for i in 0..len {
                    tmp[i] = rev[len - 1 - i];
                }
            }
            for &b in &tmp[..len] {
                if n < name.len() {
                    name[n] = b;
                    n += 1;
                }
            }
        }
        name
    }

    pub fn launch(&mut self) {
        if self.open {
            return;
        }
        let name = self.make_pipe_name();
        let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let Ok(name_str) = core::str::from_utf8(&name[..len]) else { return };
        let mut fds = [0u64; 2];
        if syscall::sys_ob_create(name_str, 4, Some(&mut fds), 0).is_err() {
            return;
        }
        let rfd = fds[0] as u8;
        let wfd = fds[1] as u8;
        let attrs = 0xFFu64 | ((wfd as u64) << 8) | (0xFFu64 << 16);
        let child = syscall::sys_ob_create(
            NEOTOP_OB_PATH,
            syscall::ob_type::PROCESS,
            None,
            attrs,
        );
        let _ = syscall::sys_close(wfd);
        match child {
            Ok(cfd) => {
                let _ = syscall::sys_ob_set_info(cfd, ObSetInfoClass::ProcessActivate, &[]);
                self.child_fd = Some(cfd);
                self.pipe_fd = Some(rfd);
                self.parser.reset();
                self.frames = 0;
                self.open = true;
                self.win.reset(190, 70);
                let pixels = unsafe {
                    core::slice::from_raw_parts_mut(
                        CLIENT_BUF.0.get() as *mut u32,
                        CLIENT_PIXELS,
                    )
                };
                pixels.fill(0xC0C0C0);
                let _ = syscall::sys_write(1, b"[desktop] launched neotop window\r\n");
            }
            Err(_) => {
                let _ = syscall::sys_close(rfd);
                let _ = syscall::sys_write(1, b"[desktop] neotop launch failed\r\n");
            }
        }
    }

    fn close_resources(&mut self) {
        if let Some(fd) = self.pipe_fd.take() {
            let _ = syscall::sys_close(fd);
        }
        if let Some(fd) = self.child_fd.take() {
            let _ = syscall::sys_ob_set_info(fd, ObSetInfoClass::ProcessTerminate, &[]);
            let _ = syscall::sys_close(fd);
        }
        self.win.end_drag();
    }

    pub fn close(&mut self) {
        if !self.open {
            return;
        }
        self.close_resources();
        self.open = false;
        let _ = syscall::sys_write(1, b"[desktop] closed neotop window\r\n");
    }

    /// Poll the app pipe non-blockingly, parsing incoming RLE frames.
    pub fn poll_pipe(&mut self) -> PipeEvent {
        let Some(fd) = self.pipe_fd else { return PipeEvent::None };
        let mut got_frame = false;
        for _ in 0..MAX_READS_PER_POLL {
            let mut fds = [syscall::PollFd {
                fd: fd as i32,
                events: syscall::POLLIN,
                revents: 0,
            }];
            let ready = syscall::sys_poll(&mut fds, 0).unwrap_or(0);
            if ready == 0 {
                break;
            }
            let rev = fds[0].revents;
            if rev & syscall::POLLIN != 0 {
                let mut buf = [0u8; 256];
                match syscall::sys_read(fd, &mut buf) {
                    Ok(n) if n > 0 => {
                        let pixels = unsafe {
                            core::slice::from_raw_parts_mut(
                                CLIENT_BUF.0.get() as *mut u32,
                                CLIENT_PIXELS,
                            )
                        };
                        if self.parser.feed(pixels, &buf[..n]) {
                            got_frame = true;
                            self.frames = self.frames.wrapping_add(1);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        self.close_resources();
                        self.open = false;
                        return PipeEvent::Closed;
                    }
                }
                if got_frame {
                    return PipeEvent::Frame;
                }
                continue;
            }
            if rev & (syscall::POLLHUP | syscall::POLLERR) != 0 {
                self.close_resources();
                self.open = false;
                return PipeEvent::Closed;
            }
            break;
        }
        PipeEvent::None
    }
}

pub const NEOTOP_WINDOW_TITLE: &[u8] = NEOTOP_TITLE;

/// Blit the current client framebuffer into a destination rectangle, using
/// nearest-neighbour scaling when the window is maximized.
pub fn blit_client_scaled(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let src = unsafe { &*CLIENT_BUF.0.get() };
    let sw = CLIENT_W;
    let sh = CLIENT_H;
    for dy in 0..h {
        let py = y + dy;
        if py < 0 || py >= c.h {
            continue;
        }
        let sy = ((dy as i64 * sh as i64) / h as i64).min((sh - 1) as i64) as i32;
        for dx in 0..w {
            let px = x + dx;
            if px < 0 || px >= c.w {
                continue;
            }
            let sx = ((dx as i64 * sw as i64) / w as i64).min((sw - 1) as i64) as i32;
            let color = src[(sy * sw + sx) as usize];
            c.put(px, py, color);
        }
    }
}
