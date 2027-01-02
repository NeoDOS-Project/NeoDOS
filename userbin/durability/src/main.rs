//! #975: two-boot reset durability probe.
//!
//! First boot writes and flushes `C:\DURA.TXT`; after the host resets the VM,
//! the second boot verifies the content and runs deep fsck.

#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

use libneodos::fs::File;
use libneodos::{i18n, syscall, tr_id};

// NLT string IDs (must match locale/<lang>.toml).
const IDS_START: u32 = i18n::key_id("durability.start");
const IDS_FAIL_CONTENT: u32 = i18n::key_id("durability.fail.content");
const IDS_FAIL_FSCK_QUERY: u32 = i18n::key_id("durability.fail.fsck_query");
const IDS_FAIL_FSCK_ERRORS: u32 = i18n::key_id("durability.fail.fsck_errors");
const IDS_WARNINGS: u32 = i18n::key_id("durability.warnings");
const IDS_FAIL_CREATE: u32 = i18n::key_id("durability.fail.create");
const IDS_FAIL_WRITE: u32 = i18n::key_id("durability.fail.write");
const IDS_FAIL_FLUSH: u32 = i18n::key_id("durability.fail.flush");
const IDS_BASELINE_ERRORS: u32 = i18n::key_id("durability.baseline.errors");
const IDS_BASELINE_QUERY_FAILED: u32 = i18n::key_id("durability.baseline.query_failed");
const IDS_READY: u32 = i18n::key_id("durability.ready");
const IDS_PASS: u32 = i18n::key_id("durability.pass");

const PATH: &str = "C:\\DURA.TXT";
const PAYLOAD: &[u8] = b"DURA_OK";

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_u32(mut v: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    if v == 0 { write_str(b"0"); return; }
    while v > 0 { i -= 1; buf[i] = b'0' + (v % 10) as u8; v /= 10; }
    write_str(&buf[i..]);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("durability");
    let _ = i18n::i18n_load("durability");
    write_str(tr_id!(IDS_START).as_bytes());
    write_str(b"\r\n");

    if let Ok(mut file) = File::open(PATH) {
        let mut buf = [0u8; 16];
        let n = file.read(&mut buf).unwrap_or(0);
        if &buf[..n] != PAYLOAD {
            write_str(tr_id!(IDS_FAIL_CONTENT).as_bytes());
        write_str(b"\r\n");
            syscall::sys_exit(1);
        }
        let stats = match syscall::ob_fsck_status_deep(file.fd()) {
            Ok(stats) => stats,
            Err(_) => {
                write_str(tr_id!(IDS_FAIL_FSCK_QUERY).as_bytes());
            write_str(b"\r\n");
                syscall::sys_exit(1);
            }
        };
        // The verdict is read-only: a repair would mask a post-reset
        // inconsistency (#1117).
        if stats.errors == 0 {
            write_str(tr_id!(IDS_PASS).as_bytes());
        write_str(b"\r\n");
            syscall::sys_exit(0);
        }
        write_str(tr_id!(IDS_FAIL_FSCK_ERRORS).as_bytes());
        write_u32(stats.errors);
        write_str(tr_id!(IDS_WARNINGS).as_bytes());
        write_u32(stats.warnings);
        write_str(b"\r\n");
        syscall::sys_exit(1);
    }

    let fd = match syscall::ob_file_create(PATH) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(tr_id!(IDS_FAIL_CREATE).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
    };
    if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, PAYLOAD).is_err() {
        let _ = syscall::sys_close(fd);
        write_str(tr_id!(IDS_FAIL_WRITE).as_bytes());
        write_str(b"\r\n");
        syscall::sys_exit(1);
    }
    if syscall::ob_flush_file(fd).is_err() {
        let _ = syscall::sys_close(fd);
        write_str(tr_id!(IDS_FAIL_FLUSH).as_bytes());
        write_str(b"\r\n");
        syscall::sys_exit(1);
    }
    match syscall::ob_fsck_status_deep(fd) {
        Ok(stats) => {
            write_str(tr_id!(IDS_BASELINE_ERRORS).as_bytes());
            write_u32(stats.errors);
            write_str(tr_id!(IDS_WARNINGS).as_bytes());
            write_u32(stats.warnings);
            write_str(b"\r\n");
        }
        Err(_) => {
            write_str(tr_id!(IDS_BASELINE_QUERY_FAILED).as_bytes());
            write_str(b"\r\n");
        }
    }
    let _ = syscall::sys_close(fd);
    write_str(tr_id!(IDS_READY).as_bytes());
    write_str(b"\r\n");
    syscall::sys_exit(0);
}
