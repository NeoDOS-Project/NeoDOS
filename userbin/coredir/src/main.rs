#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

use libneodos::syscall;
use libneodos::syscall::ObEnumEntry;
use libneodos::i18n;
use libneodos::tr_id;

// ── String IDs (from TOML) ──
const IDS_DIR_OF: u32 = libneodos::i18n::key_id("coredir.dir.of");
const IDS_PROMPT_PAUSE: u32 = libneodos::i18n::key_id("coredir.prompt.pause");
const IDS_FILE_COUNT: u32 = libneodos::i18n::key_id("coredir.file.count");
const IDS_PATH_NOT_FOUND: u32 = libneodos::i18n::key_id("coredir.path.not.found");

const APP_NAME: &str = "coredir";

const PERM_R: u16 = 0x0001;
const PERM_W: u16 = 0x0002;
const PERM_X: u16 = 0x0004;
const PERM_S: u16 = 0x0008;
const PERM_D: u16 = 0x0010;
const PAGE_LINES: usize = 23;

use libneoutil::to_ob_path;

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_u64(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut i = 19;
    if v == 0 { write_str(b"0"); return; }
    while v > 0 {
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if i == 0 { break; }
        i -= 1;
    }
    write_str(&buf[i + 1..=19]);
}

fn fmt_perms(mode: u16) -> [u8; 5] {
    let mut p = [b'-'; 5];
    if mode & PERM_R != 0 { p[0] = b'R'; }
    if mode & PERM_W != 0 { p[1] = b'W'; }
    if mode & PERM_X != 0 { p[2] = b'X'; }
    if mode & PERM_S != 0 { p[3] = b'S'; }
    if mode & PERM_D != 0 { p[4] = b'D'; }
    p
}

fn entry_name(name_buf: &[u8; 260]) -> &str {
    let end = name_buf.iter().position(|&b| b == 0).unwrap_or(name_buf.len());
    core::str::from_utf8(&name_buf[..end]).unwrap_or("?")
}

fn ob_entry_name(e: &ObEnumEntry) -> &str {
    let end = e.name.iter().position(|&b| b == 0).unwrap_or(32);
    core::str::from_utf8(&e.name[..end]).unwrap_or("?")
}

fn read_key() {
    let mut key = [0u8; 1];
    let _ = syscall::sys_read(0, &mut key);
}

fn spaces(n: usize) {
    for _ in 0..n { write_str(b" "); }
}

/// Read args via kernel per-process buffer (fix 1.2: avoids 0x41F000 race).
/// Returns (path, wide, pause).
fn parse_args() -> ([u8; 260], bool, bool) {
    let arg_buf = libneodos::args::read_args();
    let arg_slice = trim_ascii(&arg_buf);

    let mut path = [0u8; 260];
    let mut wide = false;
    let mut pause = false;

    if arg_slice.is_empty() {
        return (path, wide, pause);
    }

    let mut tokens: [(usize, usize); 8] = [(0, 0); 8];
    let mut tok_count = 0usize;
    let mut i = 0usize;
    while i < arg_slice.len() && tok_count < 8 {
        while i < arg_slice.len() && (arg_slice[i] == b' ' || arg_slice[i] == b'\t') { i += 1; }
        if i >= arg_slice.len() { break; }
        let start = i;
        while i < arg_slice.len() && arg_slice[i] != b' ' && arg_slice[i] != b'\t' { i += 1; }
            tokens[tok_count] = (start, i);
        tok_count += 1;
    }

    let mut path_tokens: [(usize, usize); 8] = [(0, 0); 8];
    let mut ptok_count = 0usize;

    for t in 0..tok_count {
        let (start, end) = tokens[t];
        let token = &arg_slice[start..end];
        if token == b"/W" || token == b"/w" {
            wide = true;
        } else if token == b"/P" || token == b"/p" {
            pause = true;
        } else {
            path_tokens[ptok_count] = (start, end);
            ptok_count += 1;
        }
    }

    if ptok_count > 0 {
        let mut pos = 0usize;
        for t in 0..ptok_count {
            if t > 0 {
                if pos < 259 { path[pos] = b' '; pos += 1; }
            }
            let (start, end) = path_tokens[t];
            for &b in &arg_slice[start..end] {
                if pos < 259 { path[pos] = b; pos += 1; }
            }
        }
    }

    (path, wide, pause)
}

fn trim_ascii(s: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < s.len() && (s[start] == b' ' || s[start] == b'\t' || s[start] == b'\0') {
        start += 1;
    }
    let mut end = s.len();
    while end > start && (s[end - 1] == b' ' || s[end - 1] == b'\t' || s[end - 1] == b'\0') {
        end -= 1;
    }
    &s[start..end]
}

fn resolve_path(path_buf: &[u8; 260]) -> [u8; 260] {
    let path_str = entry_name(path_buf);
    if path_str.is_empty() {
        let mut buf = [0u8; 260];
        let mut cwd_buf = [0u8; 256];
        match syscall::sys_getcwd(&mut cwd_buf) {
            Ok(n) if n > 0 => {
                let mut pos = 0;
                for &b in &cwd_buf[..n] {
                    if pos < 259 { buf[pos] = b; pos += 1; }
                }
                if pos < 259 { buf[pos] = 0; }
            }
            _ => {
                buf[..3].copy_from_slice(b"C:\\");
            }
        }
        return buf;
    }

    let bytes = path_str.as_bytes();
    let mut buf = [0u8; 260];
    if bytes[0] == b'\\' || bytes.contains(&b':') {
        let n = bytes.len().min(259);
        buf[..n].copy_from_slice(&bytes[..n]);
    } else {
        let mut cwd_buf = [0u8; 256];
        let mut pos = 0;
        match syscall::sys_getcwd(&mut cwd_buf) {
            Ok(n) if n > 0 => {
                for &b in &cwd_buf[..n] {
                    if pos < 259 { buf[pos] = b; pos += 1; }
                }
                if pos > 0 && buf[pos - 1] != b'\\' {
                    if pos < 259 { buf[pos] = b'\\'; pos += 1; }
                }
            }
            _ => {
                buf[..3].copy_from_slice(b"C:\\");
                pos = 3;
            }
        }
        for &b in bytes {
            if pos < 259 { buf[pos] = b; pos += 1; }
        }
    }
    buf
}

#[derive(Clone, Copy)]
struct Info {
    name: [u8; 260],
    dir: bool,
    mode: u16,
    size: u32,
    owner: [u8; 40],
    owner_len: u8,
}

/// Append a decimal number to `out`, returning the new end offset.
fn append_num(out: &mut [u8], mut pos: usize, mut v: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = 20;
    if v == 0 {
        if pos < out.len() { out[pos] = b'0'; pos += 1; }
        return pos;
    }
    while v > 0 && i > 0 {
        i -= 1;
        tmp[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    for &b in &tmp[i..] {
        if pos < out.len() { out[pos] = b; pos += 1; }
    }
    pos
}

/// Format a binary NT SID as `S-R-A-SA...`; 0 if invalid.
fn fmt_sid(raw: &[u8], len: u8, out: &mut [u8; 48]) -> usize {
    let len = (len as usize).min(raw.len());
    if len < 8 { return 0; }
    let count = raw[1] as usize;
    if count > 8 || len < 8 + count * 4 { return 0; }
    let authority = u64::from_be_bytes([0, 0, raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]]);
    let mut pos = 0usize;
    out[pos] = b'S'; pos += 1;
    out[pos] = b'-'; pos += 1;
    pos = append_num(out, pos, raw[0] as u64);
    out[pos] = b'-'; pos += 1;
    pos = append_num(out, pos, authority);
    for i in 0..count {
        out[pos] = b'-'; pos += 1;
        let at = 8 + i * 4;
        let v = u32::from_le_bytes([raw[at], raw[at+1], raw[at+2], raw[at+3]]) as u64;
        pos = append_num(out, pos, v);
    }
    pos
}

/// Query the owner SID for `dir_path\name`; empty when unavailable.
fn query_owner(dir_path: &str, name: &str) -> ([u8; 40], u8) {
    let mut vfs_path = [0u8; 260];
    let mut n = 0usize;
    for &b in dir_path.as_bytes() {
        if n < 259 { vfs_path[n] = b; n += 1; }
    }
    if n > 0 && vfs_path[n - 1] != b'\\' {
        if n < 259 { vfs_path[n] = b'\\'; n += 1; }
    }
    for &b in name.as_bytes() {
        if n < 259 { vfs_path[n] = b; n += 1; }
    }
    let mut ob_buf = [0u8; 512];
    let Some(ob_path) = libneoutil::to_ob_path_bytes(&vfs_path[..n], &mut ob_buf) else {
        return ([0u8; 40], 0);
    };
    let Ok(fd) = syscall::sys_ob_open(ob_path, libneodos::syscall::ob_access::READ) else {
        return ([0u8; 40], 0);
    };
    let owner = match syscall::ob_query_file_security(fd) {
        Ok(info) => (info.owner, info.owner_len),
        Err(_) => ([0u8; 40], 0),
    };
    let _ = syscall::sys_close(fd);
    owner
}

fn list_directory(dir_path: &[u8], wide: bool, pause: bool) {
    write_str(b"\r\n ");
    write_str(tr_id!(IDS_DIR_OF).as_bytes());
    write_str(dir_path);
    write_str(b"\r\n\r\n");

    let path_str = core::str::from_utf8(dir_path).unwrap_or("C:\\");
    let mut path_end = path_str.len();
    while path_end > 0 && (dir_path[path_end - 1] == b' ' || dir_path[path_end - 1] == 0) {
        path_end -= 1;
    }
    let clean_path = core::str::from_utf8(&dir_path[..path_end]).unwrap_or("C:\\");

    let mut ob_buf = [0u8; 512];
    let ob_path = to_ob_path(clean_path, &mut ob_buf);
    match syscall::sys_ob_open(ob_path, libneodos::syscall::ob_access::READ) {
        Ok(fd) => {
            let mut entries: [Info; 256] = [Info {
                name: [0u8; 260],
                dir: false,
                mode: 0,
                size: 0,
                owner: [0u8; 40],
                owner_len: 0,
            }; 256];
            let mut count = 0usize;

            let mut ob_entries: [ObEnumEntry; 256] = core::array::from_fn(|_| ObEnumEntry {
                id: 0, obj_type: 0, name: [0u8; 32], mode: 0, _pad: [0u8; 2], size: 0,
            });

            match syscall::sys_ob_enum(fd, &mut ob_entries) {
                Ok(n) => {
                    for i in 0..n {
                        let raw = &ob_entries[i];
                        let n = ob_entry_name(raw);
                        if n.is_empty() || n == "." || n == ".." { continue; }
                        if count >= 256 { break; }
                        let mut nb = [0u8; 260];
                        let b = n.as_bytes();
                        let cl = b.len().min(259);
                        nb[..cl].copy_from_slice(&b[..cl]);
                        let is_dir = raw.obj_type == 11; // ObType::Directory
                        let (owner, owner_len) = query_owner(clean_path, n);
                        entries[count] = Info {
                            name: nb,
                            dir: is_dir,
                            mode: raw.mode,
                            size: raw.size,
                            owner,
                            owner_len,
                        };
                        count += 1;
                    }
                }
                Err(_) => { write_str(b"enum error\r\n"); }
            }
            let _ = syscall::sys_close(fd);

            let mut line_count = 0usize;

            if wide {
                let cols = 5;
                let cell_w: usize = 15;
                let rows = (count + cols - 1) / cols;
                for r in 0..rows {
                    for c in 0..cols {
                        let idx = r + c * rows;
                        if idx < count {
                            let n = entry_name(&entries[idx].name);
                            write_str(n.as_bytes());
                            spaces(cell_w.saturating_sub(n.len()));
                        } else {
                            spaces(cell_w);
                        }
                    }
                    write_str(b"\r\n");
                    line_count += 1;
                    if pause && line_count >= PAGE_LINES {
                        write_str(tr_id!(IDS_PROMPT_PAUSE).as_bytes());
                        read_key();
                        write_str(b"\r\n");
                        line_count = 0;
                    }
                }
            } else {
                for i in 0..count {
                    let e = &entries[i];
                    let n = entry_name(&e.name);
                    let perms = fmt_perms(e.mode);

                    let mut line_buf = [b' '; 64];
                    let name_len = n.len().min(12);
                    line_buf[..name_len].copy_from_slice(&n.as_bytes()[..name_len]);

                    let type_str: &[u8] = if e.dir { b"<DIR>" } else { b"     " };
                    line_buf[13..18].copy_from_slice(type_str);

                    line_buf[19..24].copy_from_slice(&perms);

                    let mut v = e.size as u64;
                    let mut si = 19usize;
                    let mut tmp = [0u8; 20];
                    if v == 0 {
                        tmp[19] = b'0';
                        si = 18;
                    } else {
                        while v > 0 {
                            tmp[si] = b'0' + (v % 10) as u8;
                            v /= 10;
                            if si == 0 { break; }
                            si -= 1;
                        }
                    }
                    let size_src = &tmp[si + 1..=19];
                    let size_start = 25 + (10 - size_src.len());
                    line_buf[size_start..size_start + size_src.len()].copy_from_slice(size_src);

                    let mut sid_buf = [0u8; 48];
                    let sid_len = fmt_sid(&e.owner, e.owner_len, &mut sid_buf);
                    if sid_len > 0 {
                        let copy = sid_len.min(23);
                        line_buf[36..36 + copy].copy_from_slice(&sid_buf[..copy]);
                    } else {
                        line_buf[36] = b'?';
                    }

                    write_str(b"  ");
                    write_str(&line_buf[..60]);
                    write_str(b"\r\n");

                    line_count += 1;
                    if pause && line_count >= PAGE_LINES {
                        write_str(tr_id!(IDS_PROMPT_PAUSE).as_bytes());
                        read_key();
                        write_str(b"\r\n");
                        line_count = 0;
                    }
                }
            }

            write_str(b"\r\n");
            write_u64(count as u64);
            write_str(tr_id!(IDS_FILE_COUNT).as_bytes());
            write_str(b"\r\n");
        }
        Err(_) => {
            write_str(tr_id!(IDS_PATH_NOT_FOUND).as_bytes());
            write_str(b"\r\n");
        }
    }
}

#[used]
#[link_section = ".rodata"]
static DIR_HELP: &[u8] = b"::HELP::\
DIR [path] [/W] [/P]\r\n\
  Lists directory contents.\r\n\
  path   Directory to list (default: current dir)\r\n\
  /W     Wide format: 5 columns, names only\r\n\
  /P     Pause after each screenful\r\n\
  Normal output includes OWNER as an NT SID (S-1-5-18 = SYSTEM).\r\n\
::END::";

fn print_help() {
    write_str(b"\r\nDIR [path] [/W] [/P]\r\n  Lists directory contents.\r\n  path   Directory to list (default: current dir)\r\n  /W     Wide format: 5 columns, names only\r\n  /P     Pause after each screenful\r\n\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("coredir");
    let _ = i18n::i18n_load(APP_NAME);

    if libneodos::args::is_help_flag(&libneodos::args::read_args()) {
        print_help();
        syscall::sys_exit(0);
    }
    let (path_buf, wide, pause) = parse_args();
    let dir_path = resolve_path(&path_buf);
    let path_end = dir_path.iter().position(|&b| b == 0).unwrap_or(dir_path.len());
    list_directory(&dir_path[..path_end], wide, pause);
    syscall::sys_exit(0)
}
