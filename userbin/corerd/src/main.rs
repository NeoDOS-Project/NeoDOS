#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

use libneodos::i18n;
use libneodos::syscall;
use libneodos::tr_id;

const APP_NAME: &str = "corerd";
const IDS_USAGE: u32 = libneodos::i18n::key_id("corerd.usage");
const IDS_USAGE_LINE2: u32 = libneodos::i18n::key_id("corerd.usage.line2");
const IDS_USAGE_LINE3: u32 = libneodos::i18n::key_id("corerd.usage.line3");
const IDS_ERR_CANNOT_REMOVE: u32 = libneodos::i18n::key_id("corerd.err.cannot.remove");
const IDS_ERR_CANNOT_OPEN: u32 = libneodos::i18n::key_id("corerd.err.cannot.open");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

use libneoutil::to_ob_path;

use libneodos::path::normalize_path_required as normalize_path;

fn print_usage() {
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE2).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE3).as_bytes());
    write_str(b"\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("corerd");
    let _ = i18n::i18n_load(APP_NAME);
    let raw_args = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw_args);

    if args.is_empty() {
        print_usage();
        syscall::sys_exit(0);
    }

    if libneodos::args::is_help_flag(args) {
        print_usage();
        syscall::sys_exit(0);
    }

    let normalized = normalize_path(args);
    let end = normalized.iter().position(|&b| b == 0).unwrap_or(normalized.len());
    let path = core::str::from_utf8(&normalized[..end]).unwrap_or("C:\\");

    let mut ob_buf = [0u8; 512];
    let ob_path = to_ob_path(path, &mut ob_buf);
    // #1016: ObDestroy requires ACCESS_DELETE on the handle, not READ.
    match syscall::sys_ob_open(
        ob_path,
        libneodos::syscall::ob_access::READ | libneodos::syscall::ob_access::DELETE,
    ) {
        Ok(fd) => {
            match syscall::sys_ob_destroy(fd) {
                Ok(_) => {
                    write_str(b"\r\n");
                    syscall::sys_exit(0);
                }
                Err(_) => {
                    let _ = syscall::sys_close(fd);
                    write_err(b"\r\n");
                    write_err(tr_id!(IDS_ERR_CANNOT_REMOVE).as_bytes());
                    write_err(b"\r\n");
                    syscall::sys_exit(1);
                }
            }
        }
        Err(_) => {
            write_err(b"\r\n");
            write_err(tr_id!(IDS_ERR_CANNOT_OPEN).as_bytes());
            write_err(b"\r\n");
            syscall::sys_exit(1);
        }
    }
}
