//! Desktop terminal window running `neoshell.nxe` over pipes.

use libneodos::syscall::{self, ObSetInfoClass};
use libneodos::tr_id;
use crate::gfx::Canvas;
use crate::i18n_ids::*;
use crate::taskbar;
use crate::term::Terminal;
use crate::window::{self, CaptionAction, WindowState};
use crate::ui::DesktopWindow;

const NEOSHELL_OB_PATH: &str =
    "\\Global\\FileSystem\\C:\\NeoDOS\\System\\neoshell.nxe";
pub const TERM_W: i32 = crate::term::CLIENT_W + 8;
pub const TERM_H: i32 = crate::term::CLIENT_H + 32;

const ARGS_ADDR: u64 = 0x41F000;
const ARGS_LEN: usize = 256;

struct Pipes {
    stdin_r: u8,
    stdin_w: u8,
    stdout_r: u8,
    stdout_w: u8,
}

pub struct TerminalWindow {
    pub open: bool,
    pub term: Terminal,
    win: WindowState,
    child_fd: Option<u8>,
    in_fd: Option<u8>,
    out_fd: Option<u8>,
    pipe_seq: u32,
}

impl TerminalWindow {
    pub fn new() -> Self {
        TerminalWindow {
            open: false,
            term: Terminal::new(),
            win: WindowState::new(
                180,
                90,
                TERM_W,
                TERM_H,
                crate::present::SCREEN_W,
                crate::present::SCREEN_H,
                taskbar::TASKBAR_H,
            ),
            child_fd: None,
            in_fd: None,
            out_fd: None,
            pipe_seq: 0,
        }
    }

    pub fn is_open(&self) -> bool { self.open }
    pub fn is_visible(&self) -> bool { self.open && self.win.visible() }
    pub fn is_minimized(&self) -> bool { self.win.minimized }
    pub fn is_maximized(&self) -> bool { self.win.maximized }
    pub fn rect(&self) -> (i32, i32, i32, i32) { self.win.rect() }
    pub fn client_rect(&self) -> (i32, i32, i32, i32) { self.win.client_rect() }

    pub fn caption_at(&self, px: i32, py: i32) -> Option<CaptionAction> {
        if self.open { self.win.caption_at(px, py) } else { None }
    }

    pub fn title_hit(&self, px: i32, py: i32) -> bool {
        self.open && self.win.title_hit(px, py)
    }

    pub fn start_drag(&mut self, px: i32, py: i32) { self.win.start_drag(px, py); }
    pub fn end_drag(&mut self) { self.win.end_drag(); }
    pub fn is_dragging(&self) -> bool { self.win.is_dragging() }
    pub fn drag_to(&mut self, px: i32, py: i32) -> Option<(i32, i32, i32, i32)> {
        self.win.drag_to(px, py)
    }

    pub fn minimize(&mut self) { self.win.minimize(); }
    pub fn restore_minimized(&mut self) { self.win.restore_minimized(); }
    pub fn toggle_maximize(&mut self) { self.win.toggle_maximize(); }

    fn make_pipe_name(&mut self, prefix: &[u8]) -> [u8; 32] {
        let pid = syscall::sys_getpid();
        self.pipe_seq = self.pipe_seq.wrapping_add(1);
        let mut name = [0u8; 32];
        let mut n = 0usize;
        for &b in prefix {
            if n < name.len() { name[n] = b; n += 1; }
        }
        for (vi, v) in [pid as u64, self.pipe_seq as u64].iter().enumerate() {
            if vi != 0 && n < name.len() {
                name[n] = b'_';
                n += 1;
            }
            let mut rev = [0u8; 20];
            let mut len = 0usize;
            let mut x = *v;
            if x == 0 {
                rev[0] = b'0';
                len = 1;
            } else {
                while x > 0 {
                    rev[len] = b'0' + (x % 10) as u8;
                    x /= 10;
                    len += 1;
                }
            }
            for i in 0..len {
                if n < name.len() {
                    name[n] = rev[len - 1 - i];
                    n += 1;
                }
            }
        }
        name
    }

    fn create_pipe(&mut self, prefix: &[u8]) -> Option<(u8, u8)> {
        let name = self.make_pipe_name(prefix);
        let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name_str = core::str::from_utf8(&name[..len]).ok()?;
        let mut fds = [0u64; 2];
        if syscall::sys_ob_create(name_str, 4, Some(&mut fds), 0).is_err() {
            return None;
        }
        Some((fds[0] as u8, fds[1] as u8))
    }

    pub fn launch(&mut self) {
        if self.open {
            return;
        }
        let (stdin_r, stdin_w) = match self.create_pipe(b"\\Pipe\\nsi") {
            Some(p) => p,
            None => {
                let _ = syscall::sys_write(1, b"[desktop] neoshell stdin pipe failed\r\n");
                return;
            }
        };
        let (stdout_r, stdout_w) = match self.create_pipe(b"\\Pipe\\nso") {
            Some(p) => p,
            None => {
                let _ = syscall::sys_close(stdin_r);
                let _ = syscall::sys_close(stdin_w);
                let _ = syscall::sys_write(1, b"[desktop] neoshell stdout pipe failed\r\n");
                return;
            }
        };
        // Child inherits empty args rather than the desktop's own command line.
        unsafe { core::ptr::write_bytes(ARGS_ADDR as *mut u8, 0, ARGS_LEN); }
        let attrs = stdin_r as u64 | ((stdout_w as u64) << 8) | ((stdout_w as u64) << 16);
        let child = syscall::sys_ob_create(NEOSHELL_OB_PATH, syscall::ob_type::PROCESS, None, attrs);
        match child {
            Ok(cfd) => {
                let _ = syscall::sys_close(stdin_r);
                let _ = syscall::sys_close(stdout_w);
                let _ = syscall::sys_ob_set_info(cfd, ObSetInfoClass::ProcessActivate, &[]);
                self.child_fd = Some(cfd);
                self.in_fd = Some(stdin_w);
                self.out_fd = Some(stdout_r);
                self.open = true;
                self.win.reset(180, 90);
                self.term.reset();
                let _ = syscall::sys_write(1, b"[desktop] launched neoshell window\r\n");
            }
            Err(_) => {
                let _ = syscall::sys_close(stdin_r);
                let _ = syscall::sys_close(stdin_w);
                let _ = syscall::sys_close(stdout_r);
                let _ = syscall::sys_close(stdout_w);
                let _ = syscall::sys_write(1, b"[desktop] neoshell launch failed\r\n");
            }
        }
    }

    fn close_resources(&mut self) {
        if let Some(fd) = self.in_fd.take() {
            let _ = syscall::sys_close(fd);
        }
        if let Some(fd) = self.out_fd.take() {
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
        let _ = syscall::sys_write(1, b"[desktop] closed neoshell window\r\n");
    }

    /// Feed keyboard bytes to the shell process through its stdin pipe.
    pub fn send_input(&mut self, bytes: &[u8]) {
        let Some(fd) = self.in_fd else { return };
        let _ = syscall::sys_write(fd, bytes);
    }

    /// Poll stdout non-blockingly and feed the terminal parser.
    /// Returns true when new output was rendered.
    pub fn poll_output(&mut self) -> bool {
        let Some(fd) = self.out_fd else { return false };
        let mut changed = false;
        for _ in 0..8 {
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
            let mut read_any = false;
            if rev & syscall::POLLIN != 0 {
                let mut buf = [0u8; 256];
                match syscall::sys_read(fd, &mut buf) {
                    Ok(n) if n > 0 => {
                        self.term.feed(&buf[..n]);
                        changed = true;
                        read_any = true;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        self.close_resources();
                        self.open = false;
                        return changed;
                    }
                }
            }
            if rev & (syscall::POLLHUP | syscall::POLLERR) != 0 && !read_any {
                self.close_resources();
                self.open = false;
                return changed;
            }
            if !read_any && rev & (syscall::POLLHUP | syscall::POLLERR) != 0 {
                self.close_resources();
                self.open = false;
                return changed;
            }
        }
        changed
    }
}

pub fn draw_frame(
    c: &mut Canvas,
    win: &DesktopWindow,
    term: &Terminal,
    icon_pixels: Option<&[u32]>,
    active: bool,
) {
    window::draw_frame(
        c,
        win.x,
        win.y,
        win.w,
        win.h,
        tr_id!(IDS_APP_NEOSHELL).as_bytes(),
        2,
        icon_pixels,
        win.maximized,
        active,
    );
    let (cx, cy, cw, ch) = window::client_rect(win.x, win.y, win.w, win.h);
    term.render(c, cx, cy, cw, ch);
}
