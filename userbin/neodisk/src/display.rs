//! Presentation helpers for `neodisk`: byte writers, numeric/JSON formatting
//! and the localized help screen.
//!
//! The functions in this module are the exact output primitives that used to
//! live in `main.rs`; only the human-readable literals were moved to the NLT
//! catalogs. Protocol markers (`[NEODISK] ...`) intentionally stay in `main.rs`.

use libneodos::syscall;
use libneodos::syscall::storage;
use libneodos::tr_id;

use crate::text_ids::*;

pub(crate) fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

pub(crate) fn write_marker(s: &[u8]) {
    let mut buf = [0u8; 256];
    let n = s.len().min(250);
    buf[..2].copy_from_slice(b"\r\n");
    buf[2..2 + n].copy_from_slice(&s[..n]);
    buf[2 + n..4 + n].copy_from_slice(b"\r\n");
    write_str(&buf[..4 + n]);
}

pub(crate) fn write_u64(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if v == 0 {
        write_str(b"0");
        return;
    }
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    write_str(&buf[i..]);
}

pub(crate) fn write_hex16(guid: &[u8; 16]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let groups = [4usize, 2, 2, 2, 6];
    let mut pos = 0usize;
    for (g, len) in groups.iter().enumerate() {
        if g > 0 {
            write_str(b"-");
        }
        for _ in 0..*len {
            let b = guid[pos];
            write_str(&[HEX[(b >> 4) as usize], HEX[(b & 0xF) as usize]]);
            pos += 1;
        }
    }
}

pub(crate) fn out_str(buf: &[u8]) -> &str {
    storage::storage_str(buf)
}

/// GPT names are UTF-16LE; the CLI renders ASCII until a NUL.
pub(crate) fn utf16_name(raw: &[u8; 72]) -> [u8; 37] {
    let mut name = [0u8; 37];
    let mut len = 0usize;
    let mut i = 0usize;
    while i + 1 < raw.len() && len < 36 {
        let ch = u16::from_le_bytes([raw[i], raw[i + 1]]);
        if ch == 0 {
            break;
        }
        name[len] = if ch < 0x80 { ch as u8 } else { b'?' };
        len += 1;
        i += 2;
    }
    name
}

pub(crate) fn json_str(s: &str) {
    write_str(b"\"");
    for &b in s.as_bytes() {
        match b {
            b'"' => write_str(b"\\\""),
            b'\\' => write_str(b"\\\\"),
            0x20..=0x7E => write_str(&[b]),
            _ => write_str(b"?"),
        }
    }
    write_str(b"\"");
}

pub(crate) fn json_header(command: &str) {
    write_str(b"{\"schema\":\"neodisk/1\",\"ok\":true,\"command\":\"");
    write_str(command.as_bytes());
    write_str(b"\",\"data\":[");
}

pub(crate) fn json_footer() {
    write_str(b"]}\r\n");
}

pub(crate) fn help() {
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_USAGE).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_INTERACTIVE).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_LIST_PARTITION).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_JSON_VOLUME).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_MOUNT_VOLUME).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_UNMOUNT_ASSIGN_REMOVE).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_FORMAT_VOLUME).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_CREATE_PARTITION).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_HELP_DELETE_PARTITION).as_bytes());
    write_str(b"\r\n\r\n");
}
