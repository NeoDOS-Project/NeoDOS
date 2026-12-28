//! neodisk — storage CLI over `\Global\Info\Storage` (#495-#499).
//!
//! Read model (`list`/`select`/`detail`, `/JSON`) plus destructive storage
//! operations (format, GPT create/delete, mount/unmount/assign) guarded by
//! `/YES` or an interactive confirmation (#496).

#![no_std]
#![no_main]

use libneodos::syscall;
use libneodos::syscall::storage::{
    self, StorageDisk, StorageMount, StoragePartition, StorageVolume,
};

const EXIT_OK: u32 = 0;
const EXIT_USAGE: u32 = 2;
const EXIT_SELECTION: u32 = 3;
const EXIT_NOT_FOUND: u32 = 4;
const EXIT_IO: u32 = 7;
const EXIT_FS: u32 = 8;
const EXIT_UNSUPPORTED: u32 = 5;
const EXIT_DESTRUCTIVE: u32 = 9;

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

fn write_u64(mut v: u64) {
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

fn write_hex16(guid: &[u8; 16]) {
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

fn out_str(buf: &[u8]) -> &str {
    storage::storage_str(buf)
}

fn utf16_name(raw: &[u8; 72]) -> [u8; 37] {
    // GPT names are UTF-16LE; the CLI renders ASCII until a NUL.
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

fn json_str(s: &str) {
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

fn json_header(command: &str) {
    write_str(b"{\"schema\":\"neodisk/1\",\"ok\":true,\"command\":\"");
    write_str(command.as_bytes());
    write_str(b"\",\"data\":[");
}

fn json_footer() {
    write_str(b"]}\r\n");
}

fn read_storage() -> Result<u8, u32> {
    syscall::sys_ob_open("\\Global\\Info\\Storage", syscall::ob_access::READ)
        .map_err(|_| EXIT_IO)
}

fn list_disks(json: bool) -> u32 {
    let fd = match read_storage() { Ok(f) => f, Err(e) => return e };
    let mut items = [StorageDisk {
        version: 0, size: 0, index: 0, sector_size: 0, num_sectors: 0,
        name_len: 0, name: [0; 31], _pad: [0; 7],
    }; 16];
    let n = syscall::storage_list_disks(fd, &mut items).unwrap_or(0);
    let _ = syscall::sys_close(fd);
    if json { json_header("list.disk"); } else { write_str(b"Disks:\r\n"); }
    for (i, d) in items[..n].iter().enumerate() {
        let name = out_str(&d.name);
        if json {
            if i > 0 { write_str(b","); }
            write_str(b"{\"index\":"); write_u64(d.index as u64);
            write_str(b",\"name\":"); json_str(name);
            write_str(b",\"sector_size\":"); write_u64(d.sector_size as u64);
            write_str(b",\"num_sectors\":"); write_u64(d.num_sectors);
            write_str(b",\"bytes\":"); write_u64(d.num_sectors.saturating_mul(512));
            write_str(b"}");
        } else {
            write_str(b"  Disk "); write_u64(d.index as u64);
            write_str(b"  "); write_str(name.as_bytes());
            write_str(b"  sectors="); write_u64(d.num_sectors);
            write_str(b"  size_mb=");
            write_u64(d.num_sectors.saturating_mul(512) / (1024 * 1024));
            write_str(b"\r\n");
        }
    }
    if json { json_footer(); }
    EXIT_OK
}

fn list_partitions(disk: u32, json: bool) -> u32 {
    let fd = match read_storage() { Ok(f) => f, Err(e) => return e };
    let mut items = [StoragePartition {
        version: 0, size: 0, disk: 0, number: 0, base_lba: 0, sector_count: 0,
        type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
    }; 16];
    let n = syscall::storage_list_partitions(fd, disk, &mut items).unwrap_or(0);
    let _ = syscall::sys_close(fd);
    if json { json_header("list.partition"); } else { write_str(b"Partitions:\r\n"); }
    for (i, p) in items[..n].iter().enumerate() {
        let name_buf = utf16_name(&p.name);
        let name = out_str(&name_buf);
        if json {
            if i > 0 { write_str(b","); }
            write_str(b"{\"disk\":"); write_u64(p.disk as u64);
            write_str(b",\"number\":"); write_u64(p.number as u64);
            write_str(b",\"base_lba\":"); write_u64(p.base_lba);
            write_str(b",\"sector_count\":"); write_u64(p.sector_count);
            write_str(b",\"type_guid\":\"");
            write_hex16(&p.type_guid);
            write_str(b"\",\"unique_guid\":\"");
            write_hex16(&p.unique_guid);
            write_str(b"\",\"attributes\":"); write_u64(p.attributes);
            write_str(b",\"name\":"); json_str(name);
            write_str(b"}");
        } else {
            write_str(b"  Partition "); write_u64(p.number as u64);
            write_str(b"  disk="); write_u64(p.disk as u64);
            write_str(b"  start="); write_u64(p.base_lba);
            write_str(b"  sectors="); write_u64(p.sector_count);
            write_str(b"  name="); write_str(name.as_bytes());
            write_str(b"\r\n");
        }
    }
    if n == 0 { if json { json_footer(); } else { write_str(b"  (none)\r\n"); } return EXIT_NOT_FOUND; }
    if json { json_footer(); }
    EXIT_OK
}

fn list_volumes(json: bool) -> u32 {
    let fd = match read_storage() { Ok(f) => f, Err(e) => return e };
    let mut items = [StorageVolume {
        version: 0, size: 0, disk: 0, partition: 0, letter: 0, _pad0: [0; 3],
        fs_type: [0; 8], label_len: 0, label: [0; 31], total_sectors: 0, _pad1: [0; 4],
    }; 32];
    let n = syscall::storage_list_volumes(fd, &mut items).unwrap_or(0);
    let _ = syscall::sys_close(fd);
    if json { json_header("list.volume"); } else { write_str(b"Volumes:\r\n"); }
    for (i, v) in items[..n].iter().enumerate() {
        let fs = out_str(&v.fs_type);
        let label = out_str(&v.label[..v.label_len as usize]);
        if json {
            if i > 0 { write_str(b","); }
            write_str(b"{\"letter\":");
            if v.letter == 0 { write_str(b"null"); } else { write_str(b"\""); write_str(&[v.letter]); write_str(b"\""); }
            write_str(b",\"fs_type\":"); json_str(fs);
            write_str(b",\"label\":"); json_str(label);
            write_str(b",\"total_sectors\":"); write_u64(v.total_sectors);
            write_str(b",\"disk\":"); write_u64(v.disk as u64);
            write_str(b",\"partition\":"); write_u64(v.partition as u64);
            write_str(b"}");
        } else {
            write_str(b"  "); 
            if v.letter == 0 { write_str(b"-:  "); } else { write_str(&[v.letter]); write_str(b":  "); }
            write_str(fs.as_bytes()); write_str(b"  "); write_str(label.as_bytes());
            write_str(b"  sectors="); write_u64(v.total_sectors as u64);
            write_str(b"\r\n");
        }
    }
    if json { json_footer(); }
    EXIT_OK
}

fn list_mounts(json: bool) -> u32 {
    let fd = match read_storage() { Ok(f) => f, Err(e) => return e };
    let mut items = [StorageMount {
        version: 0, size: 0, letter: 0, _pad0: [0; 3], fs_type: [0; 8],
        device_len: 0, device: [0; 63], _pad1: [0; 4],
    }; 16];
    let n = syscall::storage_list_mounts(fd, &mut items).unwrap_or(0);
    let _ = syscall::sys_close(fd);
    if json { json_header("list.mount"); } else { write_str(b"Mounts:\r\n"); }
    for (i, m) in items[..n].iter().enumerate() {
        let fs = out_str(&m.fs_type);
        let device = out_str(&m.device[..m.device_len as usize]);
        if json {
            if i > 0 { write_str(b","); }
            write_str(b"{\"letter\":\""); write_str(&[m.letter]); write_str(b"\",\"fs_type\":");
            json_str(fs);
            write_str(b",\"device\":"); json_str(device);
            write_str(b"}");
        } else {
            write_str(b"  "); write_str(&[m.letter]); write_str(b":  ");
            write_str(fs.as_bytes()); write_str(b"  "); write_str(device.as_bytes());
            write_str(b"\r\n");
        }
    }
    if json { json_footer(); }
    EXIT_OK
}

fn self_test() -> u32 {
    let fd = match read_storage() { Ok(f) => f, Err(e) => return e };
    let mut disks = [StorageDisk {
        version: 0, size: 0, index: 0, sector_size: 0, num_sectors: 0,
        name_len: 0, name: [0; 31], _pad: [0; 7],
    }; 4];
    let mut partitions = [StoragePartition {
        version: 0, size: 0, disk: 0, number: 0, base_lba: 0, sector_count: 0,
        type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
    }; 4];
    let mut volumes = [StorageVolume {
        version: 0, size: 0, disk: 0, partition: 0, letter: 0, _pad0: [0; 3],
        fs_type: [0; 8], label_len: 0, label: [0; 31], total_sectors: 0, _pad1: [0; 4],
    }; 4];
    let mut mounts = [StorageMount {
        version: 0, size: 0, letter: 0, _pad0: [0; 3], fs_type: [0; 8],
        device_len: 0, device: [0; 63], _pad1: [0; 4],
    }; 4];
    let ok = syscall::storage_list_disks(fd, &mut disks).unwrap_or(0) >= 1
        && syscall::storage_list_partitions(fd, 0, &mut partitions).is_ok()
        && syscall::storage_list_volumes(fd, &mut volumes).unwrap_or(0) >= 1
        && syscall::storage_list_mounts(fd, &mut mounts).unwrap_or(0) >= 1;
    let _ = syscall::sys_close(fd);
    if ok { write_marker(b"[NEODISK] SELFTEST PASS"); EXIT_OK } else { write_marker(b"[NEODISK] SELFTEST FAIL"); EXIT_IO }
}

/// `/CONTRACTTEST` (#500): verifies the CLI contract without touching any
/// device: destructive classification, the non-TTY gate, letter parsing and
/// the complete documented exit-code mapping from #495.
fn contract_test() -> u32 {
    let mut ok = true;
    macro_rules! check {
        ($cond:expr, $name:expr) => {
            if $cond {
                write_str(b"[NEODISK] PASS ");
            } else {
                write_str(b"[NEODISK] FAIL ");
                ok = false;
            }
            write_str($name);
            write_str(b"\r\n");
        };
    }
    check!(is_destructive("format volume 0 1"), b"destructive.format");
    check!(is_destructive("create partition /DISK:1"), b"destructive.create");
    check!(is_destructive("delete partition /DISK:1 0"), b"destructive.delete");
    check!(!is_destructive("list disk"), b"readonly.list");
    check!(!is_destructive("mount volume 0 1"), b"readonly.mount");

    check!(destructive_gate("format volume 0 1") == Some(EXIT_DESTRUCTIVE), b"gate.no_yes");
    check!(destructive_gate("format volume 0 1 /YES").is_none(), b"gate.yes");
    check!(destructive_gate("format volume 0 1 /DRYRUN").is_none(), b"gate.dry_run");
    check!(destructive_gate("list volume").is_none(), b"gate.readonly");

    check!(map_err(syscall::EPERM) == 6, b"exit.eperm");
    check!(map_err(syscall::EACCES) == 6, b"exit.eacces");
    check!(map_err(syscall::ENOENT) == EXIT_NOT_FOUND, b"exit.enoent");
    check!(map_err(syscall::EBUSY) == 10, b"exit.ebusy");
    check!(map_err(syscall::EINVAL) == EXIT_USAGE, b"exit.einval");
    check!(map_err(syscall::ENOSYS) == EXIT_UNSUPPORTED, b"exit.enosys");
    check!(map_err(syscall::EIO) == EXIT_IO, b"exit.eio");
    check!(map_fs_err(syscall::EIO) == EXIT_FS, b"exit.efs");
    check!(map_fs_err(syscall::ENOENT) == EXIT_NOT_FOUND, b"exit.efs_fallback");
    check!(dispatch("list partition", false, &mut None) == EXIT_SELECTION, b"exit.selection");
    check!(EXIT_OK == 0, b"exit.ok");
    check!(parse_letter("d:") == Some(b'D'), b"letter.lower");
    check!(parse_letter("Z") == Some(b'Z'), b"letter.upper");
    check!(parse_letter("ab") == None, b"letter.invalid");

    if ok {
        write_marker(b"[NEODISK] CONTRACT PASS");
        EXIT_OK
    } else {
        write_marker(b"[NEODISK] CONTRACT FAIL");
        EXIT_IO
    }
}

/// `/FORMATTEST` (#1114 integration): format partition 1 of the second disk
/// as a new NE2 volume through the same StorageFormat path as the CLI, then
/// verify that the read model discovers the NEW label.
/// Emit `prefix<decimal>\r\n` in a single write so concurrent userland
/// processes cannot interleave the number away.
fn emit_num(prefix: &[u8], v: u32) {
    let mut buf = [0u8; 80];
    let mut n = prefix.len().min(60);
    buf[..n].copy_from_slice(&prefix[..n]);
    let mut tmp = [0u8; 10];
    let mut k = 0usize;
    let mut x = v;
    if x == 0 {
        tmp[0] = b'0';
        k = 1;
    } else {
        while x > 0 {
            tmp[k] = b'0' + (x % 10) as u8;
            k += 1;
            x /= 10;
        }
    }
    while k > 0 {
        k -= 1;
        buf[n] = tmp[k];
        n += 1;
    }
    buf[n] = b'\r';
    buf[n + 1] = b'\n';
    write_str(&buf[..n + 2]);
}

fn format_test() -> u32 {
    write_str(b"[NEODISK] FORMATTEST start\r\n");
    let dbg = match read_storage() { Ok(f) => f, Err(_) => return EXIT_IO };
    let mut disks = [StorageDisk {
        version: 0, size: 0, index: 0, sector_size: 0, num_sectors: 0,
        name_len: 0, name: [0; 31], _pad: [0; 7],
    }; 4];
    let dn = syscall::storage_list_disks(dbg, &mut disks).unwrap_or(0);
    emit_num(b"[NEODISK] FORMATTEST disks=", dn as u32);
    for d in &disks[..dn] {
        emit_num(b"[NEODISK] disk idx=", d.index);
        emit_num(b"[NEODISK] disk sectors=", d.num_sectors as u32);
    }
    let mut parts = [StoragePartition {
        version: 0, size: 0, disk: 0, number: 0, base_lba: 0, sector_count: 0,
        type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
    }; 16];
    let pn = syscall::storage_list_partitions(dbg, 1, &mut parts).unwrap_or(0);
    emit_num(b"[NEODISK] FORMATTEST disk1 parts=", pn as u32);
    for p in &parts[..pn] {
        emit_num(b"[NEODISK] part number=", p.number);
        emit_num(b"[NEODISK] part type0=", p.type_guid[0] as u32);
    }
    let _ = syscall::sys_close(dbg);
    match syscall::storage_format(1, 1, 0, "NEW", false, false) {
        Ok(()) => {}
        Err(e) => {
            emit_num(b"[NEODISK] FORMATTEST FAIL format err=", (-e) as u32);
            return EXIT_IO;
        }
    }
    let fd = match read_storage() { Ok(f) => f, Err(e) => return e };
    let mut items = [StorageVolume {
        version: 0, size: 0, disk: 0, partition: 0, letter: 0, _pad0: [0; 3],
        fs_type: [0; 8], label_len: 0, label: [0; 31], total_sectors: 0, _pad1: [0; 4],
    }; 32];
    let n = syscall::storage_list_volumes(fd, &mut items).unwrap_or(0);
    let _ = syscall::sys_close(fd);
    let found = items[..n].iter().any(|v| {
        v.disk == 1
            && v.partition == 1
            && &v.fs_type[..3] == b"NE2"
            && &v.label[..v.label_len as usize] == b"NEW"
    });
    if !found {
        write_str(b"[NEODISK] FORMATTEST FAIL verify\r\n");
        return EXIT_IO;
    }

    // Mount the new volume, write a shell script and run the real shell.
    match syscall::storage_mount_partition(1, 1, b'N') {
        Ok(b'N') => {}
        _ => {
            write_str(b"[NEODISK] FORMATTEST FAIL mount\r\n");
            return EXIT_IO;
        }
    }
    // The host test script provides C:\SHELLTEST.CMD in the image. If it is
    // missing (manual run), fall back to the default one-line write.
    if let Ok(script_fd) = syscall::ob_file_create("C:\\SHELLTEST.CMD") {
        let script = b"echo shell-write-ok > N:\\SHELL.TXT";
        let _ = syscall::sys_write(script_fd, script);
        let _ = syscall::sys_close(script_fd);
    }

    let attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
    let ob_path = "\\Global\\FileSystem\\C:\\Programs\\neoshell.nxe";
    match syscall::sys_ob_create(ob_path, 1, None, attrs) {
        Ok(fd) => {
            let wait_res = syscall::sys_ob_wait(fd);
            let _ = syscall::sys_close(fd);
            if wait_res.is_err() {
                write_str(b"[NEODISK] SHELLTEST FAIL wait\r\n");
                return EXIT_IO;
            }
        }
        Err(_) => {
            write_str(b"[NEODISK] SHELLTEST FAIL spawn\r\n");
            return EXIT_IO;
        }
    }

    let mut buf = [0u8; 64];
    let mut n = 0usize;
    for _ in 0..8 {
        if let Ok(mut f) = libneodos::fs::File::open("N:\\SHELL.TXT") {
            n = f.read(&mut buf).unwrap_or(0);
            if n > 0 {
                break;
            }
        }
        let _ = syscall::sys_yield();
    }
    let ok = buf[..n.min(buf.len())]
        .windows(b"shell-write-ok".len())
        .any(|w| w == b"shell-write-ok");
    if ok {
        write_str(b"[NEODISK] SHELLTEST PASS\r\n");
        write_str(b"[NEODISK] FORMATTEST PASS\r\n");
        EXIT_OK
    } else {
        emit_num(b"[NEODISK] SHELLTEST FAIL read n=", n as u32);
        EXIT_IO
    }
}

/// `/VERIFY`: read back the file written by the shell and require its content.
fn verify_test() -> u32 {
    // The shell may have run in another process; make sure the volume is
    // mounted in this one too (Busy means it already is).
    let _ = syscall::storage_mount_partition(1, 1, b'N');
    let mut buf = [0u8; 64];
    let n = match libneodos::fs::File::open("N:\\SHELL.TXT") {
        Ok(mut f) => f.read(&mut buf).unwrap_or(0),
        Err(_) => 0,
    };
    let ok = buf[..n.min(buf.len())]
        .windows(b"shell-write-ok".len())
        .any(|w| w == b"shell-write-ok");
    if ok {
        write_str(b"[NEODISK] SHELLTEST PASS\r\n");
        write_str(b"[NEODISK] FORMATTEST PASS\r\n");
        EXIT_OK
    } else {
        write_str(b"[NEODISK] SHELLTEST FAIL read\r\n");
        write_str(&buf[..n.min(buf.len())]);
        write_str(b"\r\n");
        EXIT_IO
    }
}

fn help() {
    write_str(b"\r\nneodisk [list disk|partition|volume|mount] [/DISK:n] [/JSON]\r\n");
    write_str(b"  neodisk                       interactive session\r\n");
    write_str(b"  neodisk list partition /DISK:0\r\n");
    write_str(b"  neodisk /JSON list volume\r\n");
    write_str(b"  neodisk mount volume 0 1 [/LETTER:D]\r\n");
    write_str(b"  neodisk unmount D: | assign D: E: | remove E:\r\n");
    write_str(b"  neodisk format volume 0 1 /FS:ne2 /LABEL:DATA /YES\r\n");
    write_str(b"  neodisk create partition /DISK:0 /TYPE:neofs /SIZE:64\r\n");
    write_str(b"  neodisk delete partition /DISK:0 1 [/FORCE]\r\n\r\n");
}

fn map_err(e: i64) -> u32 {
    match e {
        syscall::EPERM | syscall::EACCES => 6,
        syscall::ENOENT => EXIT_NOT_FOUND,
        syscall::EBUSY => 10,
        syscall::EINVAL => EXIT_USAGE,
        syscall::ENOSYS => EXIT_UNSUPPORTED,
        _ => EXIT_IO,
    }
}

/// Filesystem-level failures use the documented exit 8; everything else
/// falls back to the generic mapping.
fn map_fs_err(e: i64) -> u32 {
    if e == syscall::EIO { EXIT_FS } else { map_err(e) }
}

fn has_switch(text: &str, name: &str) -> bool {
    text.split_whitespace().any(|t| t.eq_ignore_ascii_case(name))
}

fn is_destructive(command: &str) -> bool {
    let c = command.trim_start();
    c.starts_with("format")
        || c.starts_with("create partition")
        || c.starts_with("delete partition")
        || c.starts_with("create volume")
        || c.starts_with("delete volume")
}

/// Returns `Some(EXIT_DESTRUCTIVE)` when a destructive one-shot command was
/// invoked without `/YES` or `/DRYRUN` (#496/#500). Read-only commands and
/// confirmed/dry-run invocations return `None`.
fn destructive_gate(text: &str) -> Option<u32> {
    if !is_destructive(text) {
        return None;
    }
    let dry_run = has_switch(text, "/DRYRUN") || has_switch(text, "--dry-run");
    let confirmed = has_switch(text, "/YES") || has_switch(text, "--yes");
    if dry_run || confirmed { None } else { Some(EXIT_DESTRUCTIVE) }
}

fn parse_letter(t: &str) -> Option<u8> {
    let b = t.trim_end_matches(':').as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphabetic() {
        Some(b[0].to_ascii_uppercase())
    } else {
        None
    }
}

fn dispatch(args: &str, json: bool, selected_disk: &mut Option<u32>) -> u32 {
    let mut toks = args.split_whitespace();
    let Some(cmd) = toks.next() else { return EXIT_USAGE; };
    match cmd {
        "list" => {
            let Some(kind) = toks.next() else { return EXIT_USAGE; };
            match kind {
                "disk" | "disks" => list_disks(json),
                "partition" | "partitions" => {
                    let mut disk = *selected_disk;
                    while let Some(t) = toks.next() {
                        if let Some(v) = t.strip_prefix("/DISK:").or_else(|| t.strip_prefix("/disk:")) {
                            disk = v.parse::<u32>().ok();
                        } else if t == "/DISK" || t == "/disk" {
                            disk = toks.next().and_then(|v| v.parse::<u32>().ok());
                        }
                    }
                    match disk {
                        Some(d) => list_partitions(d, json),
                        None => { write_str(b"neodisk: select a disk first (select disk N)\r\n"); EXIT_SELECTION }
                    }
                }
                "volume" | "volumes" | "filesystem" | "filesystems" => list_volumes(json),
                "mount" | "mounts" => list_mounts(json),
                _ => EXIT_USAGE,
            }
        }
        "select" => {
            let Some(kind) = toks.next() else { return EXIT_USAGE; };
            let Some(n) = toks.next().and_then(|v| v.parse::<u32>().ok()) else { return EXIT_USAGE; };
            if kind == "disk" { *selected_disk = Some(n); write_str(b"Disk selected.\r\n"); EXIT_OK }
            else { EXIT_USAGE }
        }
        "detail" => {
            let Some(kind) = toks.next() else { return EXIT_USAGE; };
            match kind {
                "disk" => match *selected_disk {
                    Some(d) => { let _ = d; list_disks(json) }
                    None => EXIT_SELECTION,
                },
                "partition" => match *selected_disk {
                    Some(d) => list_partitions(d, json),
                    None => EXIT_SELECTION,
                },
                _ => EXIT_USAGE,
            }
        }
        "mount" => {
            if toks.next() != Some("volume") { return EXIT_USAGE; }
            let Some(disk) = toks.next().and_then(|v| v.parse::<u32>().ok()) else { return EXIT_USAGE; };
            let Some(part) = toks.next().and_then(|v| v.parse::<u32>().ok()) else { return EXIT_USAGE; };
            let mut letter = 0u8;
            while let Some(t) = toks.next() {
                if let Some(v) = t.strip_prefix("/LETTER:").or_else(|| t.strip_prefix("/letter:")) {
                    letter = parse_letter(v).unwrap_or(0);
                }
            }
            match syscall::storage_mount_partition(disk, part, letter) {
                Ok(l) => {
                    write_str(b"Mounted as "); write_str(&[l]); write_str(b":\r\n"); EXIT_OK
                }
                Err(e) => map_fs_err(e),
            }
        }
        "create" => {
            if toks.next() != Some("partition") { return EXIT_USAGE; }
            let mut disk = 0u32;
            let mut type_code = 1u8;
            let mut size_mb = 0u64;
            let mut force = false;
            let mut dry = false;
            while let Some(t) = toks.next() {
                if let Some(v) = t.strip_prefix("/DISK:").or_else(|| t.strip_prefix("/disk:")) {
                    disk = v.parse().unwrap_or(0);
                } else if let Some(v) = t.strip_prefix("/TYPE:").or_else(|| t.strip_prefix("/type:")) {
                    type_code = if v.eq_ignore_ascii_case("esp") { 0 }
                        else if v.eq_ignore_ascii_case("neofs") || v.eq_ignore_ascii_case("neodos") { 1 }
                        else if v.eq_ignore_ascii_case("msr") { 2 }
                        else if v.eq_ignore_ascii_case("recovery") { 3 }
                        else if v.eq_ignore_ascii_case("basic") || v.eq_ignore_ascii_case("data") { 4 }
                        else { return EXIT_USAGE; };
                } else if let Some(v) = t.strip_prefix("/SIZE:").or_else(|| t.strip_prefix("/size:")) {
                    size_mb = v.parse().unwrap_or(0);
                } else if t.eq_ignore_ascii_case("/FORCE") || t.eq_ignore_ascii_case("--force") {
                    force = true;
                } else if t.eq_ignore_ascii_case("/DRYRUN") || t.eq_ignore_ascii_case("--dry-run") {
                    dry = true;
                }
            }
            if size_mb == 0 { return EXIT_USAGE; }
            match syscall::storage_create_partition(disk, type_code, size_mb * 2048, force, dry) {
                Ok(slot) => {
                    write_str(b"Created partition "); write_u64(slot as u64); write_str(b":\r\n");
                    EXIT_OK
                }
                Err(e) => map_err(e),
            }
        }
        "delete" => {
            if toks.next() != Some("partition") { return EXIT_USAGE; }
            let mut disk = 0u32;
            let mut part = None;
            let mut force = false;
            let mut dry = false;
            while let Some(t) = toks.next() {
                if let Some(v) = t.strip_prefix("/DISK:").or_else(|| t.strip_prefix("/disk:")) {
                    disk = v.parse().unwrap_or(0);
                } else if t.eq_ignore_ascii_case("/FORCE") || t.eq_ignore_ascii_case("--force") {
                    force = true;
                } else if t.eq_ignore_ascii_case("/DRYRUN") || t.eq_ignore_ascii_case("--dry-run") {
                    dry = true;
                } else if let Ok(v) = t.parse::<u32>() {
                    part = Some(v);
                }
            }
            let Some(part) = part else { return EXIT_USAGE; };
            match syscall::storage_delete_partition(disk, part, force, dry) {
                Ok(()) => { write_str(b"Deleted.\r\n"); EXIT_OK }
                Err(e) if e == syscall::EBUSY && !force => {
                    write_str(b"neodisk: system partition; add /FORCE\r\n");
                    EXIT_DESTRUCTIVE
                }
                Err(e) => map_err(e),
            }
        }
        "format" => {
            if toks.next() != Some("volume") { return EXIT_USAGE; }
            let Some(disk) = toks.next().and_then(|v| v.parse::<u32>().ok()) else { return EXIT_USAGE; };
            let Some(part) = toks.next().and_then(|v| v.parse::<u32>().ok()) else { return EXIT_USAGE; };
            let mut fs = 0u8;
            let mut label = [0u8; 32];
            let mut label_len = 0usize;
            let mut force = false;
            let mut dry = false;
            while let Some(t) = toks.next() {
                if let Some(v) = t.strip_prefix("/FS:").or_else(|| t.strip_prefix("/fs:")) {
                    fs = if v.eq_ignore_ascii_case("fat32") { 1 } else { 0 };
                } else if let Some(v) = t.strip_prefix("/LABEL:").or_else(|| t.strip_prefix("/label:")) {
                    let b = v.as_bytes();
                    label_len = b.len().min(32);
                    label[..label_len].copy_from_slice(&b[..label_len]);
                } else if t.eq_ignore_ascii_case("/FORCE") || t.eq_ignore_ascii_case("--force") {
                    force = true;
                } else if t.eq_ignore_ascii_case("/DRYRUN") || t.eq_ignore_ascii_case("--dry-run") {
                    dry = true;
                }
            }
            let label = core::str::from_utf8(&label[..label_len]).unwrap_or("");
            match syscall::storage_format(disk, part, fs, label, force, dry) {
                Ok(()) => { write_str(b"Formatted.\r\n"); EXIT_OK }
                Err(e) => {
                    if e == syscall::ENOSYS {
                        write_str(b"neodisk: FAT32 runtime format is not supported\r\n");
                    }
                    map_fs_err(e)
                }
            }
        }
        "unmount" | "remove" => {
            let Some(letter) = toks.next().and_then(parse_letter) else { return EXIT_USAGE; };
            match syscall::storage_unmount(letter) {
                Ok(()) => { write_str(b"Unmounted.\r\n"); EXIT_OK }
                Err(e) => map_err(e),
            }
        }
        "assign" => {
            let Some(from) = toks.next().and_then(parse_letter) else { return EXIT_USAGE; };
            let Some(to) = toks.next().and_then(parse_letter) else { return EXIT_USAGE; };
            match syscall::storage_assign(from, to) {
                Ok(()) => { write_str(b"Assigned.\r\n"); EXIT_OK }
                Err(e) => map_err(e),
            }
        }
        "exit" | "quit" => EXIT_OK,
        "help" | "/?" | "--help" => { help(); EXIT_OK }
        _ => EXIT_USAGE,
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let raw = libneodos::args::read_args();
    let text = core::str::from_utf8(libneodos::args::trim_ascii(&raw)).unwrap_or("");
    let lowered_has = |needle: &str| text.split_whitespace().any(|t| t.eq_ignore_ascii_case(needle));

    if lowered_has("/SELFTEST") || lowered_has("--selftest") {
        syscall::sys_exit(self_test());
    }
    if lowered_has("/CONTRACTTEST") || lowered_has("--contract-test") {
        syscall::sys_exit(contract_test());
    }
    if lowered_has("/FORMATTEST") || lowered_has("--format-test")
        || lowered_has("/FORMATONLY") {
        syscall::sys_exit(format_test());
    }
    if lowered_has("/VERIFY") || lowered_has("--verify") {
        syscall::sys_exit(verify_test());
    }
    let json = lowered_has("/JSON") || lowered_has("--json");
    // Remove the JSON switch from the command text without allocating.
    let mut cbuf = [0u8; 256];
    let mut clen = 0usize;
    for tok in text.split_whitespace() {
        if tok.eq_ignore_ascii_case("/JSON") || tok.eq_ignore_ascii_case("--json") {
            continue;
        }
        if clen + tok.len() + 1 > cbuf.len() {
            break;
        }
        if clen > 0 {
            cbuf[clen] = b' ';
            clen += 1;
        }
        cbuf[clen..clen + tok.len()].copy_from_slice(tok.as_bytes());
        clen += tok.len();
    }
    let command = core::str::from_utf8(&cbuf[..clen]).unwrap_or("");

    if command.is_empty() {
        // Minimal interactive session.
        write_str(b"\r\nNEODISK (read-only storage CLI)\r\n");
        let mut selected: Option<u32> = None;
        let mut line = [0u8; 128];
        loop {
            write_str(b"NEODISK> ");
            let n = match syscall::sys_read(0, &mut line) {
                Ok(n) => n,
                Err(_) => syscall::sys_exit(EXIT_IO),
            };
            let cmd = core::str::from_utf8(&line[..n]).unwrap_or("").trim();
            if cmd.is_empty() { continue; }
            if cmd.eq_ignore_ascii_case("exit") || cmd.eq_ignore_ascii_case("quit") {
                syscall::sys_exit(EXIT_OK);
            }
            if destructive_gate(cmd).is_some() {
                write_str(b"Type YES to confirm: ");
                let mut answer_buf = [0u8; 16];
                let m = match syscall::sys_read(0, &mut answer_buf) {
                    Ok(m) => m,
                    Err(_) => syscall::sys_exit(EXIT_IO),
                };
                let answer = core::str::from_utf8(&answer_buf[..m]).unwrap_or("").trim();
                if answer != "YES" {
                    write_str(b"\r\nRejected (confirmation must be exactly YES).\r\n");
                    continue;
                }
            }
            let code = dispatch(cmd, json, &mut selected);
            if code != EXIT_OK { write_str(b"\r\n"); }
        }
    }

    if command.eq_ignore_ascii_case("help") || command == "/?" {
        help();
        syscall::sys_exit(EXIT_OK);
    }
    if let Some(code) = destructive_gate(command) {
        write_str(b"neodisk: destructive operation requires /YES (or /DRYRUN)\r\n");
        syscall::sys_exit(code);
    }
    syscall::sys_exit(dispatch(command, json, &mut None))
}
