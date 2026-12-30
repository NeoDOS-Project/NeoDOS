use libneodos::{console, i18n, syscall};
use libneodos::tr_id;
use core;

// ── String IDs (from TOML) ──
const IDS_STARTUP_HINT: u32 = libneodos::i18n::key_id("neoshell.startup.hint");
const IDS_INVALID_DRIVE: u32 = libneodos::i18n::key_id("neoshell.invalid.drive");
const IDS_OB_WAIT_ERROR: u32 = libneodos::i18n::key_id("neoshell.ob.wait.error");
const IDS_CD_NOT_FOUND: u32 = libneodos::i18n::key_id("neoshell.cd.not.found");
const IDS_BAD_COMMAND: u32 = libneodos::i18n::key_id("neoshell.bad.command");
const IDS_PIPE_ERROR: u32 = libneodos::i18n::key_id("neoshell.pipe.error");
const IDS_PIPE_SYNTAX: u32 = libneodos::i18n::key_id("neoshell.pipe.syntax");
const IDS_PIPE_BUILTIN: u32 = libneodos::i18n::key_id("neoshell.pipe.builtin");
const IDS_CALL_USAGE: u32 = libneodos::i18n::key_id("neoshell.call.usage");
const IDS_CALL_NOT_FOUND: u32 = libneodos::i18n::key_id("neoshell.call.not.found");
const IDS_CALL_READ_ERROR: u32 = libneodos::i18n::key_id("neoshell.call.read.error");
const IDS_PROMPT_PAUSE: u32 = libneodos::i18n::key_id("neoshell.prompt.pause");
const IDS_LOCALE_CURRENT: u32 = libneodos::i18n::key_id("neoshell.locale.current");
const IDS_LOCALE_AVAILABLE: u32 = libneodos::i18n::key_id("neoshell.locale.available");
const IDS_LOCALE_SET_OK: u32 = libneodos::i18n::key_id("neoshell.locale.set.ok");
const IDS_LOCALE_SET_ERR: u32 = libneodos::i18n::key_id("neoshell.locale.set.err");
const IDS_LOCALE_USAGE: u32 = libneodos::i18n::key_id("neoshell.locale.usage");

use neoshell_lib::env::{EnvVar, MAX_ENV};
use neoshell_lib::pipeline::{self, MAX_PIPELINE};
use crate::completion::{BUILTINS, set_completion_ctx, shell_complete};
use crate::redir;

const LINE_BUF_SIZE: usize = 256;
const ARGS_ADDR: u64 = 0x41F000;
/// Maximum children one pipeline can create (`MAX_PIPELINE` pipes + 1 stage).
/// The pending cleanup queue reserves exactly this capacity and external
/// commands/pipelines are gated while any prior pending child exists.
const MAX_CHILDREN: usize = MAX_PIPELINE + 1;
const MAX_PENDING: usize = MAX_CHILDREN;

#[derive(Clone, Copy)]
struct PendingSlot {
    fd: Option<u8>,
    stop_confirmed: bool,
}
const EMPTY_PENDING: PendingSlot = PendingSlot { fd: None, stop_confirmed: false };

// ── Public utilities (used by completion.rs) ─────

pub fn make_ascii_uppercase(buf: &mut [u8]) {
    for b in buf.iter_mut() { if *b >= b'a' && *b <= b'z' { *b -= 32; } }
}

pub fn trim_ascii(s: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < s.len() && matches!(s[start], b' ' | b'\t' | b'\r' | b'\n') { start += 1; }
    let mut end = s.len();
    while end > start && matches!(s[end - 1], b' ' | b'\t' | b'\r' | b'\n') { end -= 1; }
    &s[start..end]
}

pub fn first_token(s: &[u8]) -> &[u8] {
    let t = trim_ascii(s);
    t.split(|&b| b == b' ' || b == b'\t').next().unwrap_or(t)
}

pub use libneoutil::to_ob_path;
use neoshell_lib::input::{parse_input_key, InputKey, KeyParse};

mod commands;

// ── Shell ──────────────────────────────────────

pub struct Shell {
    line: [u8; LINE_BUF_SIZE],
    pos: usize,
    pending: [u8; LINE_BUF_SIZE],
    pending_len: usize,
    env: [EnvVar; MAX_ENV],
    env_count: usize,
    pid: u32,
    pipeline_seq: u64,
    /// Children whose stop/close is not yet confirmed. Handles stay open (and
    /// retried from idle/readline) until wait confirms quiescence and close
    /// succeeds; never silently orphan a live child.
    pending_fds: [PendingSlot; MAX_PENDING],
}

impl Shell {
    pub fn new() -> Self {
        let mut s = Self {
            line: [0; LINE_BUF_SIZE], pos: 0,
            pending: [0; LINE_BUF_SIZE], pending_len: 0,
            env: [EnvVar { key: [0;32], key_len:0, val:[0;128], val_len:0 }; MAX_ENV], env_count: 0,
            pid: syscall::sys_getpid(),
            pipeline_seq: 0,
            pending_fds: [EMPTY_PENDING; MAX_PENDING],
        };
        let default_path = b"\\Programs";
        if let Ok(fd) = syscall::sys_cm_open_key(
            "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Session Manager\\Environment"
        ) {
            let mut buf = [0u8; 256];
            if let Ok(total) = syscall::sys_cm_query_value(fd, "PATH", &mut buf) {
                if total >= 8 {
                    let dlen = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
                    let dmax = total.saturating_sub(8);
                    let n = dlen.min(dmax);
                    if n > 0 {
                        let data = &buf[8..8 + n];
                        let trimmed = if data.last() == Some(&0) { &data[..n.saturating_sub(1)] } else { data };
                        if !trimmed.is_empty() {
                            s.env_set(b"PATH", trimmed);
                            return s;
                        }
                    }
                }
            }
            let _ = syscall::sys_close(fd);
        }
        s.env_set(b"PATH", default_path);
        s
    }

    fn free_pending_slots(&self) -> usize {
        self.pending_fds.iter().filter(|s| s.fd.is_none()).count()
    }

    /// Reserve cleanup capacity before creating/activating children. The
    /// caller refuses to start a new external command/pipeline unless the
    /// queue can hold every child it may create.
    fn reserve_pending_capacity(&self, needed: usize) -> bool {
        self.free_pending_slots() >= needed
    }

    /// Transfer ownership of an unconfirmed child handle into the persistent
    /// queue. Capacity is reserved before creation; if it is ever exhausted
    /// anyway, block and retry existing entries rather than dropping or closing
    /// the live handle.
    fn track_pending(&mut self, fd: u8) {
        loop {
            for slot in self.pending_fds.iter_mut() {
                if slot.fd.is_none() {
                    slot.fd = Some(fd);
                    slot.stop_confirmed = false;
                    return;
                }
            }
            // Defensive backpressure: never lose ownership. Retry existing
            // slots until one frees; report periodically.
            self.retry_pending();
            if self.reserve_pending_capacity(1) { continue; }
            write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
            write_err(b"\r\n");
            let _ = syscall::sys_sleep_ms(20);
            let _ = syscall::sys_yield();
        }
    }

    fn pending_count(&self) -> usize {
        self.pending_fds.iter().filter(|s| s.fd.is_some()).count()
    }

    /// Retry pending stop/close once per slot. A slot distinguishes confirmed
    /// execution stop (wait returned Ok) from close-pending so a dead child
    /// with a failed close is not repeatedly terminated. Failures keep the
    /// handle and slot until both wait and close are confirmed.
    fn retry_pending(&mut self) {
        for slot in self.pending_fds.iter_mut() {
            let Some(fd) = slot.fd else { continue; };
            if !slot.stop_confirmed {
                if syscall::ob_terminate_and_reap(fd, 250).is_ok() {
                    slot.stop_confirmed = true;
                } else {
                    continue;
                }
            }
            if slot.stop_confirmed && syscall::sys_close(fd).is_ok() {
                *slot = EMPTY_PENDING;
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        self.pending_count() > 0
    }

    /// Keep servicing pending children until all stop/close are confirmed.
    /// Used by `/C` and startup-script paths so they never exit while a child
    /// may still be alive (which would let the kernel close handles for us).
    pub fn drain_pending(&mut self) {
        while self.has_pending() {
            self.retry_pending();
            if self.has_pending() {
                let _ = syscall::sys_sleep_ms(50);
                let _ = syscall::sys_yield();
            }
        }
    }

    fn env_get(&self, key: &[u8]) -> Option<&[u8]> {
        for i in 0..self.env_count {
            if self.env[i].key_len == key.len() && &self.env[i].key[..key.len()] == key {
                return Some(&self.env[i].val[..self.env[i].val_len]);
            }
        }
        None
    }

    fn env_set(&mut self, key: &[u8], val: &[u8]) {
        let kl = key.len().min(31); let vl = val.len().min(127);
        for i in 0..self.env_count {
            if self.env[i].key_len == kl && &self.env[i].key[..kl] == key {
                self.env[i].val[..vl].copy_from_slice(&val[..vl]); self.env[i].val_len = vl; return;
            }
        }
        if self.env_count < MAX_ENV {
            let i = self.env_count; self.env[i].key[..kl].copy_from_slice(&key[..kl]); self.env[i].key_len = kl;
            self.env[i].val[..vl].copy_from_slice(&val[..vl]); self.env[i].val_len = vl; self.env_count += 1;
        }
    }

    fn prompt(&mut self) {
        let mut out = [0u8; 384];
        let mut p = 0usize;

        let mut cwdb = [0u8; 256];
        match syscall::sys_getcwd(&mut cwdb) {
            Ok(n) if n > 0 => {
                let sl = n.min(384 - p);
                out[p..p + sl].copy_from_slice(&cwdb[..sl]); p += sl;
            }
            _ => {
                let fallback = b"C:\\";
                let sl = fallback.len().min(384 - p);
                out[p..p + sl].copy_from_slice(&fallback[..sl]); p += sl;
            }
        }
        let suffix = b"> ";
        let sl = suffix.len().min(384 - p);
        out[p..p + sl].copy_from_slice(&suffix[..sl]); p += sl;

        write_str(&out[..p]);
    }

    fn get_drive(&self) -> u8 {
        let mut b = [0u8; 256];
        match syscall::sys_getcwd(&mut b) { Ok(n) if n > 0 && b[1] == b':' => b[0], _ => b'C' }
    }

    // ── Readline ────────────────────────────

    fn read_line_key() -> Option<InputKey> {
        let first = console::read_byte();
        if first < 0 {
            return None;
        }
        let mut seq = [0u8; 8];
        seq[0] = first as u8;
        let mut n = 1usize;
        loop {
            match parse_input_key(&seq[..n]) {
                KeyParse::Key(key, _) => return Some(key),
                KeyParse::Incomplete => {
                    if n >= seq.len() {
                        return Some(InputKey::Unknown);
                    }
                    let next = console::read_byte();
                    if next < 0 {
                        return Some(InputKey::Escape);
                    }
                    seq[n] = next as u8;
                    n += 1;
                }
            }
        }
    }

    fn readline(&mut self) {
        self.pos = 0;
        let _ = syscall::sys_cursor_blink(true);
        write_str(b"\x5F");
        let mut empty_loops: u64 = 0;
        let mut max_empty: u64 = 0;
        let mut browsing = false;
        loop {
            let key = match Self::read_line_key() {
                Some(key) => key,
                None => {
                    empty_loops += 1;
                    if empty_loops > max_empty { max_empty = empty_loops; }
                    if empty_loops % 4096 == 0 && self.has_pending() {
                        self.retry_pending();
                    }
                    // Fase 5: yield to avoid starvation (minimal fix)
                    let _ = syscall::sys_yield();
                    // Fase 4: log only on thresholds to avoid flood
                    if empty_loops == 100_000 || empty_loops == 1_000_000 || empty_loops == 10_000_000 {
                        write_str(b"\r\n[SHELL_BUSY] empty_loops=");
                        let mut tmp=[0u8;20]; let mut v=empty_loops; let mut i=19;
                        if v==0 { tmp[i]=b'0'; } else { while v>0 { tmp[i]=b'0'+(v%10) as u8; v/=10; if i==0 {break;} i-=1; } }
                        write_str(&tmp[i..]);
                        write_str(b" max=");
                        let mut tmp2=[0u8;20]; let mut v2=max_empty; let mut j=19;
                        if v2==0 { tmp2[j]=b'0'; } else { while v2>0 { tmp2[j]=b'0'+(v2%10) as u8; v2/=10; if j==0 {break;} j-=1; } }
                        write_str(&tmp2[j..]);
                        write_str(b"\r\n");
                    }
                    continue;
                }
            };
            empty_loops = 0;
            write_str(b"\x08 \x08");
            match key {
                InputKey::Enter => {
                    write_str(b"\r\n");
                    if self.pos > 0 {
                        let trimmed = trim_ascii(&self.line[..self.pos]);
                        if !trimmed.is_empty() {
                            let mut e = [0u8; 128];
                            let n = trimmed.len().min(127);
                            e[..n].copy_from_slice(&trimmed[..n]); e[n] = 0;
                            console::history_add_raw(e.as_ptr());
                        }
                    }
                    break;
                }
                InputKey::Backspace => {
                    if self.pos > 0 { self.pos -= 1; write_str(b"\x08 \x08"); }
                }
                InputKey::Up => {
                    if !browsing {
                        self.pending_len = self.pos;
                        self.pending[..self.pos].copy_from_slice(&self.line[..self.pos]);
                    }
                    let ptr = console::history_prev();
                    if !ptr.is_null() {
                        browsing = true;
                        write_str(b"\r");
                        for _ in 0..self.pos { write_str(b" "); }
                        write_str(b"\r");
                        let s = unsafe {
                            let mut n = 0;
                            while n < LINE_BUF_SIZE - 1 && *ptr.add(n) != 0 { n += 1; }
                            core::slice::from_raw_parts(ptr, n)
                        };
                        self.pos = s.len().min(LINE_BUF_SIZE - 1);
                        self.line[..self.pos].copy_from_slice(&s[..self.pos]);
                        write_str(&self.line[..self.pos]);
                    }
                }
                InputKey::Down => {
                    let ptr = console::history_next();
                    write_str(b"\r");
                    for _ in 0..self.pos { write_str(b" "); }
                    write_str(b"\r");
                    if !ptr.is_null() {
                        let s = unsafe {
                            let mut n = 0;
                            while n < LINE_BUF_SIZE - 1 && *ptr.add(n) != 0 { n += 1; }
                            core::slice::from_raw_parts(ptr, n)
                        };
                        self.pos = s.len().min(LINE_BUF_SIZE - 1);
                        self.line[..self.pos].copy_from_slice(&s[..self.pos]);
                    } else {
                        browsing = false;
                        self.pos = self.pending_len;
                        self.line[..self.pos].copy_from_slice(&self.pending[..self.pos]);
                    }
                    write_str(&self.line[..self.pos]);
                }
                InputKey::Tab => {
                    let t = trim_ascii(&self.line[..self.pos]);
                    if !t.is_empty() {
                        let word = first_token(t);
                        let wlen = word.len();
                        if !t[..wlen].contains(&(b' ')) && !t[..wlen].contains(&(b'\t')) {
                            let mut cbuf = [0u8; 512];
                            let n = shell_complete(self.line.as_ptr(), self.pos as i32, cbuf.as_mut_ptr(), 512);
                            if n > 0 {
                                let mut first = 0;
                                while first < 512 && cbuf[first] != 0 { first += 1; }
                                if n == 1 {
                                    for _ in 0..wlen {
                                        if self.pos > 0 { self.pos -= 1; write_str(b"\x08 \x08"); }
                                    }
                                    let lower = {
                                        let mut b = [0u8; 32];
                                        b[..first].copy_from_slice(&cbuf[..first]);
                                        for c in b[..first].iter_mut() { if *c >= b'A' && *c <= b'Z' { *c += 32; } }
                                        b
                                    };
                                    self.line[self.pos..self.pos+first].copy_from_slice(&lower[..first]);
                                    self.pos += first;
                                    write_str(&lower[..first]);
                                    if self.pos < LINE_BUF_SIZE - 1 { self.line[self.pos] = b' '; self.pos += 1; write_str(b" "); }
                                } else {
                                    write_str(b"\r\n");
                                    let mut ci = 0usize;
                                    while ci < 512 && cbuf[ci] != 0 {
                                        while ci < 512 && cbuf[ci] != 0 { write_str(&[cbuf[ci]]); ci += 1; }
                                        ci += 1; write_str(b"  ");
                                    }
                                    write_str(b"\r\n");
                                    self.prompt();
                                    write_str(&self.line[..self.pos]);
                                }
                            }
                        }
                    }
                }
                InputKey::Byte(c) if c >= 0x20 => {
                    if self.pos < LINE_BUF_SIZE - 1 {
                        self.line[self.pos] = c;
                        self.pos += 1;
                        write_str(&[c]);
                    }
                }
                _ => {}
            }
            if self.pos > 0 { write_str(b"\x5F"); }
        }
        // Fase 4: report max busy loops for this line
        if max_empty > 1000 {
            write_str(b"\r\n[SHELL_BUSY] line done max_empty=");
            let mut tmp=[0u8;20]; let mut v=max_empty; let mut i=19;
            if v==0 { tmp[i]=b'0'; } else { while v>0 { tmp[i]=b'0'+(v%10) as u8; v/=10; if i==0 {break;} i-=1; } }
            write_str(&tmp[i..]);
            write_str(b"\r\n");
        }
        let _ = syscall::sys_cursor_blink(false);
    }

    // ── Command execution ───────────────────

    /// Build a command path under `dir`. `nested` selects the installed
    /// package layout `<dir>\<cmd>\<cmd>.nxe`; otherwise `<dir>\<cmd>.nxe`.
    fn command_candidate(&self, dir: &[u8], cmd: &[u8], nested: bool) -> [u8; 260] {
        let dr = self.get_drive();
        let mut f = [0u8; 260];
        let mut p = 0usize;
        let is_abs = dir.len() >= 2 && dir[1] == b':'
            && ((dir[0] >= b'A' && dir[0] <= b'Z') || (dir[0] >= b'a' && dir[0] <= b'z'));
        if is_abs {
            for &b in dir { if p < 255 { f[p] = b; p += 1; } }
        } else {
            f[p] = dr; p += 1; f[p] = b':'; p += 1;
            for &b in dir { if p < 255 { f[p] = b; p += 1; } }
        }
        if p > 0 && f[p - 1] != b'\\' && p < 255 { f[p] = b'\\'; p += 1; }
        for pass in 0..if nested { 2 } else { 1 } {
            for &b in cmd {
                if p < 255 {
                    f[p] = if b.is_ascii_uppercase() { b + 32 } else { b };
                    p += 1;
                }
            }
            if pass == 0 && nested {
                if p < 255 && f[p - 1] != b'\\' { f[p] = b'\\'; p += 1; }
            }
        }
        if p + 4 < 260 { f[p] = b'.'; f[p+1] = b'n'; f[p+2] = b'x'; f[p+3] = b'e'; p += 4; }
        f
    }

    fn resolve_path(&self, cmd: &[u8]) -> Result<[u8; 260], ()> {
        let pv = self.env_get(b"PATH").unwrap_or(b"\\Programs");
        let mut s = 0usize;
        loop {
            while s < pv.len() && pv[s] == b';' { s += 1; }
            if s >= pv.len() { break; }
            let mut e = s; while e < pv.len() && pv[e] != b';' { e += 1; }
            let dir = &pv[s..e];
            // Installed app packages live at `<programs>\<cmd>\<cmd>.nxe`
            // (side-by-side updates); fall back to the flat system binary.
            for nested in [true, false] {
                let f = self.command_candidate(dir, cmd, nested);
                let n = f.iter().position(|&b| b == 0).unwrap_or(f.len());
                let fs = core::str::from_utf8(&f[..n]).unwrap_or("");
                let mut ob = [0u8; 512];
                let obp = to_ob_path(fs, &mut ob);
                if let Ok(fd) = syscall::sys_ob_open(obp, syscall::ob_access::READ) {
                    let _ = syscall::sys_close(fd);
                    return Ok(f);
                }
            }
            s = e + 1;
        }
        let mut cwb = [0u8; 256];
        let cwd = match syscall::sys_getcwd(&mut cwb) { Ok(n) if n>2 => &cwb[..n], _ => return Err(()) };
        let f = {
            let mut f = [0u8; 260]; let mut p = 0;
            for &b in cwd { if p < 255 { f[p] = b; p += 1; } }
            if p > 0 && f[p-1] != b'\\' && p < 255 { f[p] = b'\\'; p += 1; }
            for &b in cmd { if p < 255 { f[p] = if b.is_ascii_uppercase() { b + 32 } else { b }; p += 1; } }
            if p+4 < 260 { f[p]=b'.'; f[p+1]=b'n'; f[p+2]=b'x'; f[p+3]=b'e'; p+=4; }
            f
        };
        let n = f.iter().position(|&b| b == 0).unwrap_or(f.len());
        let fs = core::str::from_utf8(&f[..n]).unwrap_or("");
        let mut ob = [0u8; 512];
        let obp = to_ob_path(fs, &mut ob);
        if let Ok(fd) = syscall::sys_ob_open(obp, syscall::ob_access::READ) { let _ = syscall::sys_close(fd); return Ok(f); }
        Err(())
    }

    /// Execute one command line without entering the interactive loop.
    /// Used by `/C` (non-interactive shell) for scripted tests.
    pub fn run_command(&mut self, line: &[u8]) {
        self.execute_line(line);
    }

    pub fn run(&mut self) -> ! {
        // The interactive UI is ready: replace the boot splash with the console.
        match libneodos::console::try_dismiss_boot_splash() {
            Ok(()) => write_str(b"[neoshell] ready dismiss=ok\r\n"),
            Err(e) => {
                write_str(b"[neoshell] ready dismiss=FAILED errno ");
                write_u64((-e) as u64);
                write_str(b"\r\n");
            }
        }
        let mut vb = [0u8; 128];
        let ver = if let Ok(fd) = syscall::sys_ob_open("\\Global\\Info\\Version", syscall::ob_access::READ) {
            let b = if let Ok(n) = syscall::sys_ob_query_info(fd, syscall::ObInfoClass::Version, &mut vb) {
                let e = vb.iter().position(|&b|b==0).unwrap_or(n.min(vb.len()));
                &vb[..e]
            } else { b"?.?.?" };
            let _ = syscall::sys_close(fd); b
        } else { b"?.?.?" };
        write_str(ver); write_str(b" [VT"); write_str(&[b'0'+get_vt_num()]); write_str(b"]\r\n");
        write_str(tr_id!(IDS_STARTUP_HINT).as_bytes()); write_str(b"\r\n");

        console::register_completion(Some(shell_complete));

        // Session-bound shells exit when their login session is closed. The
        // first shell (legacy session 1) has no registered session and skips
        // the check.
        let my_session = syscall::ob_query_token_info()
            .map(|info| info.session_id)
            .unwrap_or(0);
        let mut session_path = [0u8; 24];
        let mut session_path_len = 0usize;
        if my_session >= 2 {
            for &b in b"\\Session\\" {
                session_path[session_path_len] = b;
                session_path_len += 1;
            }
            let mut v = my_session as u64;
            let mut digits = [0u8; 10];
            let mut d = 0usize;
            while v > 0 {
                digits[d] = b'0' + (v % 10) as u8;
                v /= 10;
                d += 1;
            }
            while d > 0 {
                d -= 1;
                session_path[session_path_len] = digits[d];
                session_path_len += 1;
            }
        }

        loop {
            if self.has_pending() {
                self.retry_pending();
            }
            if my_session >= 2 {
                let path = core::str::from_utf8(&session_path[..session_path_len]).unwrap_or("");
                let alive = match syscall::sys_ob_open(path, syscall::ob_access::READ) {
                    Ok(fd) => {
                        let ok = syscall::ob_query_session_info(fd)
                            .map(|info| info.state == 0)
                            .unwrap_or(false);
                        let _ = syscall::sys_close(fd);
                        ok
                    }
                    Err(_) => false,
                };
                if !alive {
                    self.retry_pending();
                    if self.has_pending() {
                        write_err(tr_id!(IDS_OB_WAIT_ERROR).as_bytes());
                        write_err(b"\r\n");
                        let _ = syscall::sys_sleep_ms(100);
                        continue;
                    }
                    write_str(b"\r\nSesion finalizada.\r\n");
                    syscall::sys_exit(0);
                }
            }
            let drive = self.get_drive();
            let path = self.env_get(b"PATH").unwrap_or(b"\\Programs");
            set_completion_ctx(drive, path);

            self.prompt();
            self.readline();
            let mut lb = [0u8; LINE_BUF_SIZE];
            let n = self.pos.min(LINE_BUF_SIZE-1);
            lb[..n].copy_from_slice(&self.line[..n]);
            let trimmed = trim_ascii(&lb[..n]);
            if !trimmed.is_empty() { self.execute_line(trimmed); }
        }
    }
}

// ── Internal utilities ──────────────────────────

/// Build a collision-free pipe name `\Pipe\p<pid>_<seq>_<idx>`.
fn make_pipe_name<'a>(out: &'a mut [u8; 32], pid: u32, seq: u64, idx: u64) -> &'a str {
    const PREFIX: &[u8] = b"\\Pipe\\p";
    let mut pos = 0usize;
    for &b in PREFIX {
        if pos < out.len() - 1 { out[pos] = b; pos += 1; }
    }
    let push_dec = |mut v: u64, out: &mut [u8; 32], pos: &mut usize, sep: u8| {
        if sep != 0 && *pos < out.len() - 1 { out[*pos] = sep; *pos += 1; }
        let mut digits = [0u8; 20];
        let mut nd = 0usize;
        loop {
            digits[nd] = b'0' + (v % 10) as u8;
            nd += 1;
            v /= 10;
            if v == 0 { break; }
        }
        while nd > 0 && *pos < out.len() - 1 {
            nd -= 1;
            out[*pos] = digits[nd];
            *pos += 1;
        }
    };
    push_dec(pid as u64, out, &mut pos, 0);
    push_dec(seq, out, &mut pos, b'_');
    push_dec(idx, out, &mut pos, b'_');
    out[pos] = 0;
    unsafe { core::str::from_utf8_unchecked(&out[..pos]) }
}

/// Terminate and reap created pipeline children after a setup failure.
fn terminate_children(cf: &mut [u8; MAX_PIPELINE + 1], spawned: usize) -> bool {
    let mut failed = false;
    for i in 0..spawned {
        let fd = cf[i];
        if fd == 0xFF { continue; }
        match syscall::ob_terminate_and_reap(fd, 5_000) {
            Ok(()) => {
                if syscall::sys_close(fd).is_err() {
                    failed = true;
                } else {
                    cf[i] = 0xFF;
                }
            }
            Err(_) => {
                // Timeout/terminate/wait error is not success; keep the handle
                // pending instead of pretending the child was accounted for.
                failed = true;
            }
        }
    }
    // Return true when cleanup failed so callers report it (old contract used
    // inverted `wait_failed`; maintain that meaning: true = error).
    failed
}

fn after_first_token(s: &[u8]) -> &[u8] {
    let t = trim_ascii(s);
    if let Some(p) = t.iter().position(|&b| b == b' ' || b == b'\t') {
        trim_ascii(&t[p + 1..])
    } else { &[] }
}

fn write_str(s: &[u8]) { let _ = syscall::sys_write(1, s); }
fn write_err(s: &[u8]) { let _ = syscall::sys_write(2, s); }

fn write_u64(v: u64) {
    if v == 0 { write_str(b"0"); return; }
    let mut b = [0u8; 20]; let mut i = 19; let mut n = v;
    while n > 0 { b[i] = b'0' + (n % 10) as u8; n /= 10; if i == 0 { break; } i -= 1; }
    write_str(&b[i..=19]);
}

fn get_vt_num() -> u8 {
    let mut b = [0u8; 4];
    if let Ok(fd) = syscall::sys_ob_open("\\Global\\Info\\VtInfo", syscall::ob_access::READ) {
        if let Ok(n) = syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut b) {
            if n >= 1 { let _ = syscall::sys_close(fd); return b[0]; }
        }
        let _ = syscall::sys_close(fd);
    }
    0
}
