//! `certctl` — trust store administration.
//!
//! ```text
//! certctl list                      system (S) and user (U) anchors
//! certctl show <huella|índice>      details of one anchor
//! certctl import <fichero>          PEM (one or many) or DER; validates and dedups
//! certctl remove <huella>           user CAs only; system anchors are refused
//! certctl status                    system bundle version/date/count + user count
//! certctl repair                    drop keys left by an interrupted import
//! ```
//!
//! Only certificate *authorities* are accepted: importing a server certificate
//! is refused on purpose (`trusting one specific server certificate` is a
//! different feature). Nothing here can modify the image's bundle.

#![no_std]
#![no_main]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};

use libneodos::{args, i18n, mem, syscall, tr_id};
use libtrust::store;
use libtrust::{Entry, Source};

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() {
            core::ptr::null_mut()
        } else {
            ptr
        }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

// NLT string IDs (must match locale/<lang>.toml).
const IDS_USAGE: u32 = i18n::key_id("certctl.usage");
const IDS_CLOCK: u32 = i18n::key_id("certctl.clock");
const IDS_LIST_EMPTY: u32 = i18n::key_id("certctl.list.empty");
const IDS_LIST_HEADER: u32 = i18n::key_id("certctl.list.header");
const IDS_TOTAL_LABEL: u32 = i18n::key_id("certctl.total.label");
const IDS_TOTAL_SYSTEM_MID: u32 = i18n::key_id("certctl.total.system_mid");
const IDS_TOTAL_USER_END: u32 = i18n::key_id("certctl.total.user_end");
const IDS_NOT_FOUND: u32 = i18n::key_id("certctl.not_found");
const IDS_SHOW_FP: u32 = i18n::key_id("certctl.show.fp");
const IDS_SHOW_TYPE: u32 = i18n::key_id("certctl.show.type");
const IDS_TYPE_SERVER: u32 = i18n::key_id("certctl.type.server");
const IDS_SHOW_ORIGIN: u32 = i18n::key_id("certctl.show.origin");
const IDS_SHOW_SUBJECT: u32 = i18n::key_id("certctl.show.subject");
const IDS_SHOW_ISSUER: u32 = i18n::key_id("certctl.show.issuer");
const IDS_SHOW_VALIDITY: u32 = i18n::key_id("certctl.show.validity");
const IDS_SHOW_LOCATION: u32 = i18n::key_id("certctl.show.location");
const IDS_READ_FAIL: u32 = i18n::key_id("certctl.read_fail");
const IDS_INSTALLED_PREFIX: u32 = i18n::key_id("certctl.installed_prefix");
const IDS_USER_SUFFIX: u32 = i18n::key_id("certctl.user_suffix");
const IDS_ALREADY_PREFIX: u32 = i18n::key_id("certctl.already_prefix");
const IDS_SYSTEM_PREFIX: u32 = i18n::key_id("certctl.system_prefix");
const IDS_SYSTEM_SUFFIX: u32 = i18n::key_id("certctl.system_suffix");
const IDS_REJECTED_PREFIX: u32 = i18n::key_id("certctl.rejected_prefix");
const IDS_DONE_LABEL: u32 = i18n::key_id("certctl.done_label");
const IDS_DONE_INSTALLED_MID: u32 = i18n::key_id("certctl.done_installed_mid");
const IDS_DONE_PRESENT_END: u32 = i18n::key_id("certctl.done_present_end");
const IDS_REMOVE_SYSTEM: u32 = i18n::key_id("certctl.remove_system");
const IDS_REMOVED_PREFIX: u32 = i18n::key_id("certctl.removed_prefix");
const IDS_REMOVE_FAIL: u32 = i18n::key_id("certctl.remove_fail");
const IDS_BUNDLE: u32 = i18n::key_id("certctl.bundle");
const IDS_ABSENT: u32 = i18n::key_id("certctl.absent");
const IDS_PRESENT: u32 = i18n::key_id("certctl.present");
const IDS_VERSION: u32 = i18n::key_id("certctl.version");
const IDS_BUILT: u32 = i18n::key_id("certctl.built");
const IDS_ANCHORS: u32 = i18n::key_id("certctl.anchors");
const IDS_USER_CAS: u32 = i18n::key_id("certctl.user_cas");
const IDS_USABLE: u32 = i18n::key_id("certctl.usable");
const IDS_IGNORED: u32 = i18n::key_id("certctl.ignored");
const IDS_REPAIR: u32 = i18n::key_id("certctl.repair");
const IDS_BAD_ARG: u32 = i18n::key_id("certctl.bad_arg");

/// Largest import file we accept. A PEM bundle with several roots is far
/// smaller; the extra byte detects a file that does not fit instead of
/// trusting a truncated read.
const MAX_IMPORT_FILE: usize = 64 * 1024;

fn out(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}
fn print_usage(to_err: bool) {
    let line = tr_id!(IDS_USAGE).as_bytes();
    if to_err {
        err(line);
        err(b"\r\n");
    } else {
        out(line);
        out(b"\r\n");
    }
}
fn fail(s: &str) -> ! {
    err(b"certctl: ");
    err(s.as_bytes());
    err(b"\r\n");
    syscall::sys_exit(1)
}
fn dec(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut i = 19;
    if v == 0 {
        out(b"0");
        return;
    }
    while v > 0 {
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    out(&buf[i..=19]);
}

/// `YYYY-MM-DD` from Unix seconds (UTC).
fn date(unix: i64) {
    if unix <= 0 {
        out(b"?");
        return;
    }
    let days = unix.div_euclid(86_400);
    let (y, m, d) = civil(days);
    dec(y as u64);
    out(b"-");
    if m < 10 {
        out(b"0");
    }
    dec(m as u64);
    out(b"-");
    if d < 10 {
        out(b"0");
    }
    dec(d as u64);
}

/// Civil date from days since 1970 (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn print_entry(index: usize, e: &Entry) {
    dec(index as u64);
    out(if e.source == Source::System {
        b". [S] "
    } else {
        b". [U] "
    });
    let short = &e.fingerprint.as_bytes()[..16.min(e.fingerprint.len())];
    out(short);
    out(b"  ");
    out(e.subject.as_bytes());
    out(b"  ");
    date(e.not_before);
    out(b"..");
    date(e.not_after);
    out(b"\r\n");
}

fn read_file(path: &str) -> Result<alloc::vec::Vec<u8>, ()> {
    // Use the VFS/NXL file API (same as every other tool), not
    // ObQueryInfo(ReadContent), which is not the supported bulk-read path.
    let mut file = libneodos::fs::File::open(path).map_err(|_| ())?;
    let mut out = alloc::vec::Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = file.read(&mut chunk).map_err(|_| ())?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
        if out.len() > MAX_IMPORT_FILE {
            return Err(());
        }
    }
    Ok(out)
}

fn now_or_fail() -> i64 {
    match libclock::system::unix_seconds() {
        Ok(now) => now,
        Err(_) => fail(tr_id!(IDS_CLOCK)),
    }
}

fn cmd_list() {
    let system = store::system_entries();
    let user = store::user_entries();
    if system.is_empty() && user.is_empty() {
        out(b"certctl: ");
        out(tr_id!(IDS_LIST_EMPTY).as_bytes());
        out(b"\r\n");
        return;
    }
    out(tr_id!(IDS_LIST_HEADER).as_bytes());
    out(b"\r\n");
    let mut index = 1;
    for e in system.iter() {
        print_entry(index, e);
        index += 1;
    }
    for e in user.iter() {
        print_entry(index, e);
        index += 1;
    }
    out(tr_id!(IDS_TOTAL_LABEL).as_bytes());
    dec(system.len() as u64);
    out(tr_id!(IDS_TOTAL_SYSTEM_MID).as_bytes());
    dec(user.len() as u64);
    out(tr_id!(IDS_TOTAL_USER_END).as_bytes());
    out(b"\r\n");
}

fn find(target: &str) -> Option<Entry> {
    let all: alloc::vec::Vec<Entry> = store::system_entries()
        .into_iter()
        .chain(store::user_entries())
        .collect();
    // By 1-based index, or by fingerprint prefix (>= 8 hex chars).
    if let Ok(n) = target.parse::<usize>() {
        return all.get(n.saturating_sub(1)).cloned();
    }
    let t = target.to_ascii_lowercase();
    if t.len() < 8 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    all.into_iter().find(|e| e.fingerprint.starts_with(&t))
}

fn cmd_show(target: &str) {
    let Some(e) = find(target) else {
        fail(tr_id!(IDS_NOT_FOUND))
    };
    out(tr_id!(IDS_SHOW_FP).as_bytes());
    out(e.fingerprint.as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_SHOW_TYPE).as_bytes());
    out(if e.is_ca { b"CA" } else { tr_id!(IDS_TYPE_SERVER).as_bytes() });
    out(b"\r\n");
    out(tr_id!(IDS_SHOW_ORIGIN).as_bytes());
    out(e.source.as_str().as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_SHOW_SUBJECT).as_bytes());
    out(e.subject.as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_SHOW_ISSUER).as_bytes());
    out(e.issuer.as_bytes());
    out(b"\r\n");
    out(tr_id!(IDS_SHOW_VALIDITY).as_bytes());
    date(e.not_before);
    out(b" .. ");
    date(e.not_after);
    out(b"\r\n");
    out(tr_id!(IDS_SHOW_LOCATION).as_bytes());
    out(e.location.as_bytes());
    out(b"\r\n");
}

fn cmd_import(path: &str) {
    let Ok(bytes) = read_file(path) else {
        fail(tr_id!(IDS_READ_FAIL))
    };
    let now = now_or_fail();
    let results = store::import_all(&bytes, now);
    let mut installed = 0;
    let mut present = 0;
    for r in results {
        match r {
            Ok(store::Imported::Installed(fp)) => {
                out(tr_id!(IDS_INSTALLED_PREFIX).as_bytes());
                out(&fp.as_bytes()[..16]);
                out(tr_id!(IDS_USER_SUFFIX).as_bytes());
                out(b"\r\n");
                installed += 1;
            }
            Ok(store::Imported::AlreadyUser(fp)) => {
                out(tr_id!(IDS_ALREADY_PREFIX).as_bytes());
                out(&fp.as_bytes()[..16]);
                out(tr_id!(IDS_USER_SUFFIX).as_bytes());
                out(b"\r\n");
                present += 1;
            }
            Ok(store::Imported::AlreadySystem(fp)) => {
                out(tr_id!(IDS_SYSTEM_PREFIX).as_bytes());
                out(&fp.as_bytes()[..16]);
                out(tr_id!(IDS_SYSTEM_SUFFIX).as_bytes());
                out(b"\r\n");
                present += 1;
            }
            Err(e) => {
                err(tr_id!(IDS_REJECTED_PREFIX).as_bytes());
                err(e.as_str().as_bytes());
                err(b"\r\n");
            }
        }
    }
    if installed == 0 && present == 0 {
        syscall::sys_exit(1);
    }
    out(tr_id!(IDS_DONE_LABEL).as_bytes());
    dec(installed as u64);
    out(tr_id!(IDS_DONE_INSTALLED_MID).as_bytes());
    dec(present as u64);
    out(tr_id!(IDS_DONE_PRESENT_END).as_bytes());
    out(b"\r\n");
}

fn cmd_remove(target: &str) {
    // A corrupt entry may be omitted from `list`, so accept a full fingerprint
    // even when `find` cannot build an Entry for it.
    let fingerprint = match find(target) {
        Some(e) => {
            if e.source == Source::System {
                fail(tr_id!(IDS_REMOVE_SYSTEM));
            }
            e.fingerprint
        }
        None => {
            let t = target.to_ascii_lowercase();
            if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
                t
            } else {
                fail(tr_id!(IDS_NOT_FOUND))
            }
        }
    };
    match store::remove(&fingerprint) {
        Ok(()) => {
            out(tr_id!(IDS_REMOVED_PREFIX).as_bytes());
            out(&fingerprint.as_bytes()[..16]);
            out(b"\r\n");
        }
        Err(_) => fail(tr_id!(IDS_REMOVE_FAIL)),
    }
}

fn cmd_status() {
    let (info, _) = store::system_bundle();
    out(tr_id!(IDS_BUNDLE).as_bytes());
    out(if info.count == 0 {
        tr_id!(IDS_ABSENT).as_bytes()
    } else {
        tr_id!(IDS_PRESENT).as_bytes()
    });
    out(b"\r\n");
    out(tr_id!(IDS_VERSION).as_bytes());
    dec(info.version as u64);
    out(b"\r\n");
    out(tr_id!(IDS_BUILT).as_bytes());
    date(info.built_unix);
    out(b"\r\n");
    out(tr_id!(IDS_ANCHORS).as_bytes());
    dec(info.count as u64);
    out(b"\r\n");
    out(tr_id!(IDS_USER_CAS).as_bytes());
    dec(store::user_entries().len() as u64);
    out(b"\r\n");

    // Diagnostic view: entries that were skipped because they are corrupt,
    // expired, not a CA, etc. `repair` only removes structural corruption.
    let now = libclock::system::trusted_now_unix()
        .or_else(|_| libclock::system::unix_seconds())
        .unwrap_or(0);
    let report = store::anchor_report(now);
    out(tr_id!(IDS_USABLE).as_bytes());
    dec(report.roots.len() as u64);
    out(b"\r\n");
    if !report.rejected.is_empty() {
        out(tr_id!(IDS_IGNORED).as_bytes());
        dec(report.rejected.len() as u64);
        out(b"\r\n");
        for r in report.rejected.iter().take(16) {
            out(b"  ");
            out(&r.fingerprint.as_bytes()[..16.min(r.fingerprint.len())]);
            out(b"  ");
            out(r.issue.as_str().as_bytes());
            out(b"\r\n");
        }
    }
}

fn run(argv: &[&[u8]]) -> i32 {
    if argv.is_empty() {
        print_usage(true);
        return 2;
    }
    let cmd = argv[0];
    if cmd.eq_ignore_ascii_case(b"/?") {
        print_usage(false);
        return 0;
    }
    let arg = argv.get(1).copied().unwrap_or(b"");
    match cmd {
        b"list" => cmd_list(),
        b"status" => cmd_status(),
        b"repair" => {
            let n = store::repair();
            out(tr_id!(IDS_REPAIR).as_bytes());
            dec(n as u64);
            out(b"\r\n");
        }
        b"show" | b"remove" | b"import" => {
            let Ok(a) = core::str::from_utf8(arg) else {
                fail(tr_id!(IDS_BAD_ARG))
            };
            if a.is_empty() {
                print_usage(true);
                return 2;
            }
            match cmd {
                b"show" => cmd_show(a),
                b"remove" => cmd_remove(a),
                _ => cmd_import(a),
            }
        }
        _ => {
            print_usage(true);
            return 2;
        }
    }
    0
}

/// Split the argument line on spaces (quotes are not supported, like the shell).
fn split_args(line: &[u8]) -> alloc::vec::Vec<&[u8]> {
    let mut out = alloc::vec::Vec::new();
    for token in line.split(|b| *b == b' ' || *b == b'\t') {
        if !token.is_empty() {
            out.push(token);
        }
    }
    out
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    libneodos::i18n::i18n_init();
    libneodos::embed_catalogs!("certctl");
    let _ = libneodos::i18n::i18n_load("certctl");
    let raw = args::read_args();
    let argv = split_args(args::trim_ascii(&raw));
    let code = run(&argv);
    syscall::sys_exit(code as u32)
}
