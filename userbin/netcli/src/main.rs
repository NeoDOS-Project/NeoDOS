#![no_std]
#![no_main]

//! `netcli` — a minimal TCP client utility (Ring 3, public socket ABI).
//!
//! Usage:
//!   netcli <ip> <port>     connect, send `PING!`, verify the echoed reply
//!   netcli selftest        loopback client/server round-trip (no NIC needed)
//!
//! Demonstrates: connect + accept readiness via `ob_wait`, finite wait
//! timeouts, a bidirectional exchange and clean closure.

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use libneodos::syscall;
use libneodos::{i18n, tr_id};
use libneodos::syscall::{
    ob_socket_accept, ob_socket_bind, ob_socket_close, ob_socket_connect, ob_socket_create,
    ob_socket_listen, ob_socket_recv, ob_socket_send, sys_ob_query_info,
    sys_ob_wait_timeout, sys_ob_wait_write_timeout, ObInfoClass,
};

struct SbrkAlloc;
unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = libneodos::mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}
#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

const SOCK_TCP: u32 = 1;
const TCP_ESTABLISHED: u32 = 4;
const TCP_CLOSED: u32 = 0;
const TIMEOUT_MS: u64 = 100;

const APP_NAME: &str = "netcli";

// NLT string IDs (must match data/locale/*/netcli.toml).
const IDS_FAIL_PREFIX: u32 = i18n::key_id("netcli.fail.prefix");
const IDS_TIMEOUT_PREFIX: u32 = i18n::key_id("netcli.timeout.prefix");
const IDS_CONNECTING: u32 = i18n::key_id("netcli.connecting");
const IDS_SELFTEST: u32 = i18n::key_id("netcli.selftest");
const IDS_ACCEPT_TIMEOUT: u32 = i18n::key_id("netcli.accept.timeout");
const IDS_PASS: u32 = i18n::key_id("netcli.pass");
const IDS_FAIL: u32 = i18n::key_id("netcli.fail");
const IDS_STEP_CREATE: u32 = i18n::key_id("netcli.step.create");
const IDS_STEP_BIND: u32 = i18n::key_id("netcli.step.bind");
const IDS_STEP_CONNECT: u32 = i18n::key_id("netcli.step.connect");
const IDS_STEP_BIND_SRV: u32 = i18n::key_id("netcli.step.bind.srv");
const IDS_STEP_LISTEN_SRV: u32 = i18n::key_id("netcli.step.listen.srv");
const IDS_STEP_BIND_CLI: u32 = i18n::key_id("netcli.step.bind.cli");
const IDS_STEP_CONNECT_CLI: u32 = i18n::key_id("netcli.step.connect.cli");
const IDS_STEP_CLI: u32 = i18n::key_id("netcli.step.cli");
const IDS_STEP_CONN: u32 = i18n::key_id("netcli.step.conn");

/// True when the finite wait completed/expired; false on a hard wait error.
fn wait_ok(fd: u8, ms: u64) -> bool {
    match sys_ob_wait_timeout(fd, ms) {
        Ok(()) => true,
        Err(e) if e == syscall::ETIMEDOUT => true,
        Err(_) => false,
    }
}

fn wait_write_ok(fd: u8, ms: u64) -> bool {
    match sys_ob_wait_write_timeout(fd, ms) {
        Ok(()) => true,
        Err(e) if e == syscall::ETIMEDOUT => true,
        Err(_) => false,
    }
}

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_marker(s: &[u8]) {
    let mut buf = [0u8; 256];
    let n = s.len().min(250);
    buf[..2].copy_from_slice(b"\r\n");
    buf[2..2 + n].copy_from_slice(&s[..n]);
    buf[2 + n..4 + n].copy_from_slice(b"\r\n");
    write_str(&buf[..4 + n]);
}
fn write_dec(mut v: u32) {
    let mut b = [0u8; 10];
    let mut i = b.len();
    if v == 0 { write_str(b"0"); return; }
    while v > 0 && i > 0 { i -= 1; b[i] = b'0' + (v % 10) as u8; v /= 10; }
    write_str(&b[i..]);
}
fn fail(what: &str) -> ! {
    write_str(tr_id!(IDS_FAIL_PREFIX).as_bytes());
    write_str(what.as_bytes());
    write_str(b"\r\n");
    syscall::sys_exit(1)
}

fn create_socket(prefix: &[u8]) -> u8 {
    let mut name = [0u8; 24];
    for n in 0..8u32 {
        name[..prefix.len()].copy_from_slice(prefix);
        let mut len = prefix.len();
        name[len] = b'-'; len += 1;
        name[len] = b'0' + (n % 10) as u8; len += 1;
        let path = core::str::from_utf8(&name[..len]).unwrap_or("\\NetCli-0");
        if let Ok(fd) = ob_socket_create(path, SOCK_TCP, 0) { return fd; }
    }
    fail(tr_id!(IDS_STEP_CREATE))
}

fn tcp_state(fd: u8) -> u32 {
    let mut b = [0u8; 4];
    match sys_ob_query_info(fd, ObInfoClass::TcpStatus, &mut b) {
        Ok(4) => u32::from_ne_bytes(b),
        _ => u32::MAX,
    }
}

/// Block (with a finite timeout) until `fd` reaches `want`.
fn wait_state(fd: u8, want: u32, what: &str) -> bool {
    for _ in 0..20u32 {
        let st = tcp_state(fd);
        if st == want { return true; }
        if st == TCP_CLOSED { return false; }
        if !wait_ok(fd, TIMEOUT_MS) { return false; }
    }
    write_str(tr_id!(IDS_TIMEOUT_PREFIX).as_bytes()); write_str(what.as_bytes()); write_str(b"\r\n");
    false
}

fn recv_exact(fd: u8, buf: &mut [u8], want: usize) -> bool {
    let mut got = 0usize;
    for _ in 0..20u32 {
        if got >= want { return true; }
        match ob_socket_recv(fd, &mut buf[got..]) {
            Ok(0) => return false, // peer closed before the full payload
            Ok(n) => got += n,
            Err(_) => { if !wait_ok(fd, TIMEOUT_MS) { return false; } }
        }
    }
    false
}

fn send_all(fd: u8, data: &[u8]) -> bool {
    let mut off = 0usize;
    for _ in 0..20u32 {
        if off >= data.len() { return true; }
        match ob_socket_send(fd, &data[off..]) {
            Ok(n) if n > 0 => off += n,
            // Full 16 KiB send buffer: block until an ACK frees space.
            Err(syscall::EAGAIN) => { if !wait_write_ok(fd, 50) { return false; } }
            _ => { if !wait_ok(fd, 50) { return false; } }
        }
    }
    false
}

fn run_client(ip: [u8; 4], port: u16) -> bool {
    write_str(tr_id!(IDS_CONNECTING).as_bytes()); write_str(b"\r\n");
    let c = create_socket(b"\\NetCli");
    ob_socket_bind(c, [0, 0, 0, 0], 0).unwrap_or_else(|_| fail(tr_id!(IDS_STEP_BIND)));
    ob_socket_connect(c, ip, port).unwrap_or_else(|_| fail(tr_id!(IDS_STEP_CONNECT)));
    if !wait_state(c, TCP_ESTABLISHED, tr_id!(IDS_STEP_CONNECT)) { let _ = ob_socket_close(c); return false; }
    if !send_all(c, b"PING!") { return false; }
    let mut buf = [0u8; 8];
    if !recv_exact(c, &mut buf, 5) { return false; }
    let ok = &buf[..5] == &b"PING!"[..];
    let _ = ob_socket_close(c);
    ok
}

/// Loopback client+server round-trip in one process (exercises accept).
///
/// `attempt` selects a fresh server port: a transient lost SYN must not leave
/// the listener bound and poison the next attempt (2-vCPU test flake, #920).
fn run_selftest(attempt: u32) -> bool {
    let port = 46101 + (attempt as u16) * 10;
    write_str(tr_id!(IDS_SELFTEST).as_bytes()); write_str(b"\r\n");
    let srv = create_socket(b"\\NetCliSrv");
    ob_socket_bind(srv, [127, 0, 0, 1], port).unwrap_or_else(|_| fail(tr_id!(IDS_STEP_BIND_SRV)));
    ob_socket_listen(srv).unwrap_or_else(|_| fail(tr_id!(IDS_STEP_LISTEN_SRV)));
    let cli = create_socket(b"\\NetCliCli");
    ob_socket_bind(cli, [0, 0, 0, 0], 0).unwrap_or_else(|_| fail(tr_id!(IDS_STEP_BIND_CLI)));
    ob_socket_connect(cli, [127, 0, 0, 1], port).unwrap_or_else(|_| fail(tr_id!(IDS_STEP_CONNECT_CLI)));

    // Accept with a bounded timeout. Print progress so a slow/lost loopback
    // exchange does not look like a hard stall to the test runner.
    let mut conn = None;
    for i in 0..20u32 {
        if let Ok(fd) = ob_socket_accept(srv) { conn = Some(fd); break; }
        if i % 5 == 0 {
            write_str(b"[netcli] waiting for accept\r\n");
        }
        if !wait_ok(srv, TIMEOUT_MS) { break; }
    }
    let conn = match conn {
        Some(c) => c,
        None => {
            write_str(tr_id!(IDS_ACCEPT_TIMEOUT).as_bytes()); write_str(b"\r\n");
            let _ = ob_socket_close(cli);
            let _ = ob_socket_close(srv);
            return false;
        }
    };
    if !wait_state(cli, TCP_ESTABLISHED, tr_id!(IDS_STEP_CLI)) || !wait_state(conn, TCP_ESTABLISHED, tr_id!(IDS_STEP_CONN)) {
        let _ = ob_socket_close(cli);
        let _ = ob_socket_close(conn);
        let _ = ob_socket_close(srv);
        return false;
    }
    let ok = send_all(cli, b"PING!") && {
        let mut b = [0u8; 8];
        recv_exact(conn, &mut b, 5) && &b[..5] == &b"PING!"[..]
    };
    let _ = ob_socket_close(cli);
    let _ = ob_socket_close(conn);
    let _ = ob_socket_close(srv);
    ok
}

fn parse_u16(s: &[u8]) -> Option<u16> {
    let mut v: u32 = 0;
    if s.is_empty() { return None; }
    for &c in s { if !c.is_ascii_digit() { return None; } v = v * 10 + (c - b'0') as u32; if v > 65535 { return None; } }
    Some(v as u16)
}
fn parse_ip(s: &[u8]) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut idx = 0usize; let mut cur = 0u32; let mut seen = 0u32;
    for &c in s {
        if c == b'.' { if idx >= 4 || seen == 0 { return None; } out[idx] = cur as u8; idx += 1; cur = 0; seen = 0; }
        else if c.is_ascii_digit() { cur = cur * 10 + (c - b'0') as u32; seen += 1; if cur > 255 { return None; } }
        else { return None; }
    }
    if idx != 3 || seen == 0 { return None; }
    out[3] = cur as u8;
    Some(out)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("netcli");
    let _ = i18n::i18n_load(APP_NAME);
    let args = libneodos::args::read_args();
    let mut tok: [&[u8]; 4] = [&[]; 4];
    let mut n = 0usize;
    for w in args.split(|&b| b == b' ' || b == b'\t' || b == b'\0' || b == b'\r' || b == b'\n') {
        if w.is_empty() { continue; }
        if n < tok.len() { tok[n] = w; }
        n += 1;
    }
    let ok = if n == 0 || tok[0] == &b"selftest"[..] {
        let mut ok = false;
        for attempt in 0..3u32 {
            if run_selftest(attempt) { ok = true; break; }
            write_str(b"[netcli] selftest retry\r\n");
        }
        ok
    } else {
        match (tok.get(0).and_then(|s| parse_ip(*s)), tok.get(1).and_then(|s| parse_u16(*s))) {
            (Some(ip), Some(p)) => run_client(ip, p),
            // No readable args (spawned without a command line): self-test.
            _ => run_selftest(0),
        }
    };
    if ok { write_marker(tr_id!(IDS_PASS).as_bytes()); syscall::sys_exit(0) }
    else { write_marker(tr_id!(IDS_FAIL).as_bytes()); syscall::sys_exit(1) }
}
