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

const APP_NAME: &str = "echo";
const IDS_USAGE: u32 = libneodos::i18n::key_id("echo.usage");
const IDS_USAGE_LINE2: u32 = libneodos::i18n::key_id("echo.usage.line2");
const IDS_USAGE_LINE3: u32 = libneodos::i18n::key_id("echo.usage.line3");
const IDS_USAGE_LINE4: u32 = libneodos::i18n::key_id("echo.usage.line4");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn print_help() {
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE2).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE3).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE4).as_bytes());
    write_str(b"\r\n\r\n");
}

fn args_to_slice(buf: &[u8; 256]) -> &[u8] {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    &buf[..end]
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("echo");
    let _ = i18n::i18n_load(APP_NAME);
    let raw = libneodos::args::read_args();
    if libneodos::args::is_help_flag(&raw) {
        print_help();
        syscall::sys_exit(0);
    }
    let args = args_to_slice(&raw);
    write_str(b"\r\n");
    if !args.is_empty() {
        write_str(args);
    }
    write_str(b"\r\n");
    syscall::sys_exit(0)
}
