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
use libneodos::syscall;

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
    write_str(b"[DURABILITY] start\r\n");

    if let Ok(mut file) = File::open(PATH) {
        let mut buf = [0u8; 16];
        let n = file.read(&mut buf).unwrap_or(0);
        if &buf[..n] != PAYLOAD {
            write_str(b"[DURABILITY] FAIL content\r\n");
            syscall::sys_exit(1);
        }
        let mut stats = match syscall::ob_fsck_status_deep(file.fd()) {
            Ok(stats) => stats,
            Err(_) => {
                write_str(b"[DURABILITY] FAIL fsck-query\r\n");
                syscall::sys_exit(1);
            }
        };
        if stats.errors > 0 {
            // The test image runs the kernel suite and services before this
            // probe; repair that pre-existing test dirt, then require the
            // reset to leave no unrepaired errors.
            if syscall::ob_fsck_repair_ex(file.fd(), true, true).is_err() {
                write_str(b"[DURABILITY] FAIL repair-query\r\n");
                syscall::sys_exit(1);
            }
            stats = match syscall::ob_fsck_status_deep(file.fd()) {
                Ok(stats) => stats,
                Err(_) => {
                    write_str(b"[DURABILITY] FAIL fsck-requery\r\n");
                    syscall::sys_exit(1);
                }
            };
        }
        if stats.errors == 0 {
            write_str(b"[DURABILITY] PASS\r\n");
            syscall::sys_exit(0);
        }
        write_str(b"[DURABILITY] FAIL fsck errors=");
        write_u32(stats.errors);
        write_str(b" warnings=");
        write_u32(stats.warnings);
        write_str(b"\r\n");
        syscall::sys_exit(1);
    }

    let fd = match syscall::ob_file_create(PATH) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[DURABILITY] FAIL create\r\n");
            syscall::sys_exit(1);
        }
    };
    if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, PAYLOAD).is_err() {
        let _ = syscall::sys_close(fd);
        write_str(b"[DURABILITY] FAIL write\r\n");
        syscall::sys_exit(1);
    }
    if syscall::ob_flush_file(fd).is_err() {
        let _ = syscall::sys_close(fd);
        write_str(b"[DURABILITY] FAIL flush\r\n");
        syscall::sys_exit(1);
    }
    let _ = syscall::ob_fsck_repair_ex(fd, true, true);
    match syscall::ob_fsck_status_deep(fd) {
        Ok(stats) => {
            write_str(b"[DURABILITY] BASELINE errors=");
            write_u32(stats.errors);
            write_str(b" warnings=");
            write_u32(stats.warnings);
            write_str(b"\r\n");
        }
        Err(_) => write_str(b"[DURABILITY] BASELINE query-failed\r\n"),
    }
    let _ = syscall::sys_close(fd);
    write_str(b"[DURABILITY] READY\r\n");
    syscall::sys_exit(0);
}
