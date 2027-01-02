//! `SNAPSHOT` — NeoFS v2 point-in-time snapshots (Ring 3, NeoShell).
//!
//! Usage:
//!   SNAPSHOT                          list snapshots of the current drive
//!   SNAPSHOT LIST [D:]                list snapshots
//!   SNAPSHOT CREATE [D:]              create a snapshot (prints its id)
//!   SNAPSHOT RESTORE <id> [D:]        roll the volume back to that snapshot
//!   SNAPSHOT DELETE <id> [D:]         delete one snapshot
//!   SNAPSHOT PURGE [D:]               delete all snapshots
//!   SNAPSHOT EXTRACT <id> <src> <dst> copy a file as of the snapshot to dst
//!   SNAPSHOT /?                       this help

#![no_std]
#![no_main]

use libneodos::args;
use libneodos::syscall::{self, ob_access};
use libneodos::{i18n, tr_id};

// NLT string IDs (must match locale/<lang>.toml).
const IDS_FAIL_PREFIX: u32 = i18n::key_id("snapshot.fail.prefix");
const IDS_HELP_USAGE: u32 = i18n::key_id("snapshot.help.usage");
const IDS_HELP_LIST: u32 = i18n::key_id("snapshot.help.list");
const IDS_HELP_CREATE: u32 = i18n::key_id("snapshot.help.create");
const IDS_HELP_RESTORE: u32 = i18n::key_id("snapshot.help.restore");
const IDS_HELP_DELETE: u32 = i18n::key_id("snapshot.help.delete");
const IDS_HELP_PURGE: u32 = i18n::key_id("snapshot.help.purge");
const IDS_HELP_EXTRACT: u32 = i18n::key_id("snapshot.help.extract");
const IDS_LIST_HEADER: u32 = i18n::key_id("snapshot.list.header");
const IDS_ERR_OPEN_VOLUME: u32 = i18n::key_id("snapshot.err.open_volume");
const IDS_ERR_LIST: u32 = i18n::key_id("snapshot.err.list");
const IDS_CREATED_PREFIX: u32 = i18n::key_id("snapshot.created.prefix");
const IDS_CREATED_SUFFIX: u32 = i18n::key_id("snapshot.created.suffix");
const IDS_ERR_CREATE: u32 = i18n::key_id("snapshot.err.create");
const IDS_RESTORED_PREFIX: u32 = i18n::key_id("snapshot.restored.prefix");
const IDS_RESTORED_SUFFIX: u32 = i18n::key_id("snapshot.restored.suffix");
const IDS_ERR_RESTORE: u32 = i18n::key_id("snapshot.err.restore");
const IDS_DELETED_PREFIX: u32 = i18n::key_id("snapshot.deleted.prefix");
const IDS_DELETED_SUFFIX: u32 = i18n::key_id("snapshot.deleted.suffix");
const IDS_ERR_DELETE: u32 = i18n::key_id("snapshot.err.delete");
const IDS_PURGED: u32 = i18n::key_id("snapshot.purged");
const IDS_ERR_PURGE: u32 = i18n::key_id("snapshot.err.purge");
const IDS_ERR_SRC_PATH: u32 = i18n::key_id("snapshot.err.src_path");
const IDS_ERR_DST_PATH: u32 = i18n::key_id("snapshot.err.dst_path");
const IDS_EXTRACTED_PREFIX: u32 = i18n::key_id("snapshot.extracted.prefix");
const IDS_EXTRACTED_BYTES_MID: u32 = i18n::key_id("snapshot.extracted.bytes_mid");
const IDS_EXTRACTED_SUFFIX: u32 = i18n::key_id("snapshot.extracted.suffix");
const IDS_ERR_EXTRACT: u32 = i18n::key_id("snapshot.err.extract");
const IDS_RESTORE_NEEDS_ID: u32 = i18n::key_id("snapshot.restore.needs_id");
const IDS_DELETE_NEEDS_ID: u32 = i18n::key_id("snapshot.delete.needs_id");
const IDS_EXTRACT_NEEDS_ARGS: u32 = i18n::key_id("snapshot.extract.needs_args");

const ENTRY_SIZE: usize = 24;

fn out(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn out_u64(mut n: u64) {
    if n == 0 {
        out(b"0");
        return;
    }
    let mut b = [0u8; 20];
    let mut i = 20usize;
    while n > 0 {
        i -= 1;
        b[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    out(&b[i..]);
}

fn current_drive() -> u8 {
    let mut buf = [0u8; 64];
    match syscall::sys_getcwd(&mut buf) {
        Ok(n) if n >= 2 && buf[1] == b':' => buf[0].to_ascii_uppercase(),
        _ => b'C',
    }
}

fn open_root(drive: u8) -> Result<u8, i64> {
    let prefix = b"\\Global\\FileSystem\\";
    let mut p = [0u8; 32];
    p[..prefix.len()].copy_from_slice(prefix);
    p[prefix.len()] = drive;
    p[prefix.len() + 1] = b':';
    p[prefix.len() + 2] = b'\\';
    let n = prefix.len() + 3;
    let s = core::str::from_utf8(&p[..n]).unwrap_or("\\Global\\FileSystem\\C:\\");
    syscall::sys_ob_open(s, ob_access::READ)
}

fn token<'a>(a: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    while *pos < a.len() && (a[*pos] == b' ' || a[*pos] == b'\t') {
        *pos += 1;
    }
    if *pos >= a.len() {
        return None;
    }
    let start = *pos;
    while *pos < a.len() && a[*pos] != b' ' && a[*pos] != b'\t' && a[*pos] != 0 {
        *pos += 1;
    }
    Some(&a[start..*pos])
}

fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.to_ascii_uppercase() == y.to_ascii_uppercase())
}

fn parse_id(s: &[u8]) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut n = 0u64;
    for &c in s {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (c - b'0') as u64;
    }
    Some(n)
}

fn parse_drive(s: &[u8]) -> Option<u8> {
    if s.len() == 2 && s[1] == b':' && s[0].is_ascii_alphabetic() {
        Some(s[0].to_ascii_uppercase())
    } else {
        None
    }
}

/// Drive prefix of a path (`X:\...` → X), if present.
fn drive_of_path(s: &[u8]) -> Option<u8> {
    if s.len() >= 2 && s[1] == b':' && s[0].is_ascii_alphabetic() {
        Some(s[0].to_ascii_uppercase())
    } else {
        None
    }
}

fn fail(msg: &[u8]) -> ! {
    out(b"\r\n");
    out(tr_id!(IDS_FAIL_PREFIX).as_bytes());
    out(msg);
    out(b"\r\n\r\n");
    syscall::sys_exit(1);
}

fn help() {
    out(b"\r\n");
    out(tr_id!(IDS_HELP_USAGE).as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_HELP_LIST).as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_HELP_CREATE).as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_HELP_RESTORE).as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_HELP_DELETE).as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_HELP_PURGE).as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_HELP_EXTRACT).as_bytes());
    out(b"\r\n\r\n");
}

fn do_list(drive: u8) -> ! {
    let fd = match open_root(drive) {
        Ok(fd) => fd,
        Err(_) => fail(tr_id!(IDS_ERR_OPEN_VOLUME).as_bytes()),
    };
    let mut buf = [0u8; 64 * ENTRY_SIZE];
    match syscall::sys_ob_snapshot_list(fd, &mut buf) {
        Ok(n) => {
            out(b"\r\n");
            out(tr_id!(IDS_LIST_HEADER).as_bytes());
            out(b"\r\n");
            for i in 0..n.min(64) {
                let off = i * ENTRY_SIZE;
                let id = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
                let ts = u64::from_le_bytes(buf[off + 8..off + 16].try_into().unwrap());
                let root = u64::from_le_bytes(buf[off + 16..off + 24].try_into().unwrap());
                out_u64(id);
                out(b"   ");
                out_u64(ts);
                out(b"   ");
                out_u64(root);
                out(b"\r\n");
            }
            out(b"\r\n");
            let _ = syscall::sys_close(fd);
            syscall::sys_exit(0)
        }
        Err(_) => {
            let _ = syscall::sys_close(fd);
            fail(tr_id!(IDS_ERR_LIST).as_bytes())
        }
    }
}

fn do_create(drive: u8) -> ! {
    let fd = match open_root(drive) {
        Ok(fd) => fd,
        Err(_) => fail(tr_id!(IDS_ERR_OPEN_VOLUME).as_bytes()),
    };
    match syscall::sys_ob_snapshot_create(fd) {
        Ok(id) => {
            out(b"\r\n");
            out(tr_id!(IDS_CREATED_PREFIX).as_bytes());
            out_u64(id);
            out(tr_id!(IDS_CREATED_SUFFIX).as_bytes());
            out(b"\r\n\r\n");
            let _ = syscall::sys_close(fd);
            syscall::sys_exit(0)
        }
        Err(_) => {
            let _ = syscall::sys_close(fd);
            fail(tr_id!(IDS_ERR_CREATE).as_bytes())
        }
    }
}

fn do_restore(drive: u8, id: u64) -> ! {
    let fd = match open_root(drive) {
        Ok(fd) => fd,
        Err(_) => fail(tr_id!(IDS_ERR_OPEN_VOLUME).as_bytes()),
    };
    match syscall::sys_ob_snapshot_restore(fd, id) {
        Ok(()) => {
            out(b"\r\n");
            out(tr_id!(IDS_RESTORED_PREFIX).as_bytes());
            out_u64(id);
            out(tr_id!(IDS_RESTORED_SUFFIX).as_bytes());
            out(b"\r\n\r\n");
            let _ = syscall::sys_close(fd);
            syscall::sys_exit(0)
        }
        Err(_) => {
            let _ = syscall::sys_close(fd);
            fail(tr_id!(IDS_ERR_RESTORE).as_bytes())
        }
    }
}

fn do_delete(drive: u8, id: u64) -> ! {
    let fd = match open_root(drive) {
        Ok(fd) => fd,
        Err(_) => fail(tr_id!(IDS_ERR_OPEN_VOLUME).as_bytes()),
    };
    match syscall::sys_ob_snapshot_delete(fd, id) {
        Ok(()) => {
            out(b"\r\n");
            out(tr_id!(IDS_DELETED_PREFIX).as_bytes());
            out_u64(id);
            out(tr_id!(IDS_DELETED_SUFFIX).as_bytes());
            out(b"\r\n\r\n");
            let _ = syscall::sys_close(fd);
            syscall::sys_exit(0)
        }
        Err(_) => {
            let _ = syscall::sys_close(fd);
            fail(tr_id!(IDS_ERR_DELETE).as_bytes())
        }
    }
}

fn do_purge(drive: u8) -> ! {
    let fd = match open_root(drive) {
        Ok(fd) => fd,
        Err(_) => fail(tr_id!(IDS_ERR_OPEN_VOLUME).as_bytes()),
    };
    match syscall::sys_ob_snapshot_purge(fd) {
        Ok(()) => {
            out(b"\r\n");
            out(tr_id!(IDS_PURGED).as_bytes());
            out(b"\r\n\r\n");
            let _ = syscall::sys_close(fd);
            syscall::sys_exit(0)
        }
        Err(_) => {
            let _ = syscall::sys_close(fd);
            fail(tr_id!(IDS_ERR_PURGE).as_bytes())
        }
    }
}

fn do_extract(drive: u8, id: u64, src: &[u8], dst: &[u8]) -> ! {
    let src = match core::str::from_utf8(src) {
        Ok(s) => s,
        Err(_) => fail(tr_id!(IDS_ERR_SRC_PATH).as_bytes()),
    };
    let dst = match core::str::from_utf8(dst) {
        Ok(s) => s,
        Err(_) => fail(tr_id!(IDS_ERR_DST_PATH).as_bytes()),
    };
    let fd = match open_root(drive) {
        Ok(fd) => fd,
        Err(_) => fail(tr_id!(IDS_ERR_OPEN_VOLUME).as_bytes()),
    };
    match syscall::sys_ob_snapshot_extract(fd, id, src, dst) {
        Ok(bytes) => {
            out(b"\r\n");
            out(tr_id!(IDS_EXTRACTED_PREFIX).as_bytes());
            out_u64(bytes);
            out(tr_id!(IDS_EXTRACTED_BYTES_MID).as_bytes());
            out_u64(id);
            out(tr_id!(IDS_EXTRACTED_SUFFIX).as_bytes());
            out(b"\r\n\r\n");
            let _ = syscall::sys_close(fd);
            syscall::sys_exit(0)
        }
        Err(_) => {
            let _ = syscall::sys_close(fd);
            fail(tr_id!(IDS_ERR_EXTRACT).as_bytes())
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("snapshot");
    let _ = i18n::i18n_load("snapshot");
    let raw = args::read_args();
    let a = args::trim_ascii(&raw);
    if a.is_empty() {
        do_list(current_drive());
    }
    if args::is_help_flag(a) {
        help();
        syscall::sys_exit(0);
    }

    let mut toks: [&[u8]; 6] = [&[]; 6];
    let mut nt = 0usize;
    let mut pos = 0usize;
    while nt < 6 {
        match token(a, &mut pos) {
            Some(t) => {
                toks[nt] = t;
                nt += 1;
            }
            None => break,
        }
    }
    let cmd = toks[0];

    if eq_ci(cmd, b"LIST") {
        let drive = parse_drive(toks[1]).unwrap_or_else(current_drive);
        do_list(drive);
    } else if eq_ci(cmd, b"CREATE") {
        let drive = parse_drive(toks[1]).unwrap_or_else(current_drive);
        do_create(drive);
    } else if eq_ci(cmd, b"PURGE") {
        let drive = parse_drive(toks[1]).unwrap_or_else(current_drive);
        do_purge(drive);
    } else if eq_ci(cmd, b"RESTORE") {
        let id = match parse_id(toks[1]) {
            Some(id) => id,
            None => fail(tr_id!(IDS_RESTORE_NEEDS_ID).as_bytes()),
        };
        let drive = parse_drive(toks[2]).unwrap_or_else(current_drive);
        do_restore(drive, id);
    } else if eq_ci(cmd, b"DELETE") {
        let id = match parse_id(toks[1]) {
            Some(id) => id,
            None => fail(tr_id!(IDS_DELETE_NEEDS_ID).as_bytes()),
        };
        let drive = parse_drive(toks[2]).unwrap_or_else(current_drive);
        do_delete(drive, id);
    } else if eq_ci(cmd, b"EXTRACT") {
        let id = match parse_id(toks[1]) {
            Some(id) => id,
            None => fail(tr_id!(IDS_EXTRACT_NEEDS_ARGS).as_bytes()),
        };
        if toks[2].is_empty() || toks[3].is_empty() {
            fail(b"EXTRACT needs <id> <src> <dst>");
        }
        let drive = drive_of_path(toks[2]).or_else(|| drive_of_path(toks[3])).unwrap_or_else(current_drive);
        do_extract(drive, id, toks[2], toks[3]);
    } else {
        help();
        syscall::sys_exit(0);
    }
}
