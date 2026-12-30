#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use libneodos::{i18n, syscall, tr_id};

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

const APP_NAME: &str = "neoedit";
const IDS_USAGE: u32 = i18n::key_id("neoedit.usage");
const IDS_PROMPT: u32 = i18n::key_id("neoedit.prompt");
const IDS_HELP: u32 = i18n::key_id("neoedit.help");
const IDS_SAVED: u32 = i18n::key_id("neoedit.saved");
const IDS_READ_ERR: u32 = i18n::key_id("neoedit.read.error");
const IDS_WRITE_ERR: u32 = i18n::key_id("neoedit.write.error");
const IDS_NO_FILE: u32 = i18n::key_id("neoedit.no.file");
const IDS_LINE: u32 = i18n::key_id("neoedit.line");

fn write_str(s: &[u8]) { let _ = syscall::sys_write(1, s); }
fn write_err(s: &[u8]) { let _ = syscall::sys_write(2, s); }
fn write_id(id: u32) { write_str(tr_id!(id).as_bytes()); }

fn write_num(mut v: usize) {
    let mut b = [0u8; 20];
    let mut i = b.len();
    if v == 0 { write_str(b"0"); return; }
    while v > 0 { i -= 1; b[i] = b'0' + (v % 10) as u8; v /= 10; }
    write_str(&b[i..]);
}

fn read_line(buf: &mut [u8]) -> usize {
    let mut len = 0usize;
    loop {
        let mut c = [0u8; 1];
        if syscall::sys_read(0, &mut c).ok() != Some(1) { continue; }
        match c[0] {
            b'\r' | b'\n' => { write_str(b"\r\n"); return len; }
            0x08 | 0x7F => {
                if len > 0 { len -= 1; write_str(b"\x08 \x08"); }
            }
            b if b >= 0x20 => {
                if len + 1 < buf.len() {
                    buf[len] = b; len += 1;
                    write_str(&[b]);
                }
            }
            _ => {}
        }
    }
}

fn load(path: &str) -> Vec<Vec<u8>> {
    let mut lines: Vec<Vec<u8>> = Vec::new();
    let mut ob_buf = [0u8; 512];
    let ob = libneoutil::to_ob_path(path, &mut ob_buf);
    let Ok(fd) = syscall::sys_ob_open(ob, syscall::ob_access::READ) else {
        return lines;
    };
    // Read in <=32 KiB chunks: ObQueryInfo(ReadContent) caps each call at
    // 64 KiB and advances the handle offset. No fixed maximum file size.
    let mut data: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut chunk) {
            Ok(0) => break,
            Ok(n) if n <= chunk.len() => {
                data.extend_from_slice(&chunk[..n]);
                if data.len() > 16 * 1024 * 1024 {
                    break;
                }
            }
            _ => break,
        }
    }
    let _ = syscall::sys_close(fd);
    for line in data.split(|&b| b == b'\n') {
        let mut l = line;
        if l.last() == Some(&b'\r') { l = &l[..l.len() - 1]; }
        if !l.is_empty() || !lines.is_empty() { lines.push(l.to_vec()); }
    }
    if lines.last().map(|l| l.is_empty()).unwrap_or(false) { lines.pop(); }
    lines
}

fn save(path: &str, lines: &[Vec<u8>]) -> bool {
    let mut out: Vec<u8> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 { out.extend_from_slice(b"\r\n"); }
        out.extend_from_slice(line);
    }
    let Ok(fd) = syscall::ob_file_create(path) else { return false; };
    let mut ok = true;
    for part in out.chunks(32 * 1024) {
        if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, part).is_err() {
            ok = false;
            break;
        }
    }
    if ok && syscall::ob_flush_file(fd).is_err() {
        ok = false;
    }
    let _ = syscall::sys_close(fd);
    ok
}

fn show(lines: &[Vec<u8>]) {
    for (i, line) in lines.iter().enumerate() {
        write_num(i + 1);
        write_str(b": ");
        write_str(line);
        write_str(b"\r\n");
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    i18n::i18n_set_app_name(APP_NAME);
    if i18n::i18n_load_from_package().is_err() {
        libneodos::embed_catalogs!("neoedit");
        let _ = i18n::i18n_load(APP_NAME);
    }

    let raw = libneodos::args::read_args();
    let path = core::str::from_utf8(libneodos::args::trim_ascii(&raw)).unwrap_or("");
    if path.is_empty() || libneodos::args::is_help_flag(&raw) {
        write_id(IDS_USAGE);
        write_str(b"\r\n");
        syscall::sys_exit(if path.is_empty() { 1 } else { 0 });
    }
    let path = String::from(path);
    let mut lines = load(&path);
    write_id(IDS_NO_FILE);
    write_str(b" ");
    write_str(path.as_bytes());
    write_str(b"\r\n");
    show(&lines);
    loop {
        write_id(IDS_PROMPT);
        write_str(b"> ");
        let mut buf = [0u8; 256];
        let n = read_line(&mut buf);
        let cmd = &buf[..n];
        if cmd == b"q" || cmd == b"q!" { syscall::sys_exit(0); }
        if cmd == b"h" || cmd == b"?" {
            write_id(IDS_HELP);
            write_str(b"\r\n");
            continue;
        }
        if cmd == b"l" { show(&lines); continue; }
        if cmd == b"s" {
            if save(&path, &lines) {
                write_id(IDS_SAVED);
                write_str(b"\r\n");
            } else {
                write_err(tr_id!(IDS_WRITE_ERR).as_bytes());
                write_err(b"\r\n");
            }
            continue;
        }
        if let Some(rest) = cmd.strip_prefix(b"a ") {
            lines.push(rest.to_vec());
            continue;
        }
        if let Some(rest) = cmd.strip_prefix(b"d ") {
            if let Ok(n) = core::str::from_utf8(rest).unwrap_or("").parse::<usize>() {
                if n >= 1 && n <= lines.len() { lines.remove(n - 1); }
            }
            continue;
        }
        write_id(IDS_HELP);
        write_str(b"\r\n");
    }
}
