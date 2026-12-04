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
use libneodos::syscall::ObInfoClass;
use libi18n::Context;

const APP_NAME: &str = "ver";

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

// Migrated app: symbolic dotted keys (keymap) with stable numeric ids.
const IDS_USAGE: u32 = libneodos::i18n::key_id("ver.usage.line1");
const IDS_USAGE_LINE2: u32 = libneodos::i18n::key_id("ver.usage.line2");
const IDS_FALLBACK: u32 = libneodos::i18n::key_id("ver.fallback");

fn load_context() -> Context<'static> {
    let mut context = Context::new();
    if let Some(bytes) = i18n::i18n_catalog_nlt(APP_NAME) {
        let _ = context.init(i18n::i18n_language(), APP_NAME, bytes);
    }
    context
}

fn print_help(context: &mut Context<'_>) {
    write_str(b"\r\n");
    write_str(context.tr(IDS_USAGE).unwrap_or("VER").as_bytes());
    write_str(b"\r\n");
    write_str(
        context
            .tr(IDS_USAGE_LINE2)
            .unwrap_or("  Shows the NeoDOS kernel version.")
            .as_bytes(),
    );
    write_str(b"\r\n\r\n");
}

fn get_version_via_ob(buf: &mut [u8]) -> Result<usize, i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\Version", libneodos::syscall::ob_access::READ)?;
    let n = syscall::sys_ob_query_info(fd, ObInfoClass::Version, buf)?;
    let _ = syscall::sys_close(fd);
    let end = buf.iter().position(|&b| b == 0).unwrap_or(n);
    Ok(end)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("ver");
    let _ = i18n::i18n_load(APP_NAME);
    let mut context = load_context();
    if libneodos::args::is_help_flag(&libneodos::args::read_args()) {
        print_help(&mut context);
        syscall::sys_exit(0);
    }
    let mut buf = [0u8; 256];
    match get_version_via_ob(&mut buf) {
        Ok(n) if n > 0 => {
            write_str(b"\r\n");
            write_str(&buf[..n]);
            write_str(b"\r\n\r\n");
        }
        _ => {
            write_str(b"\r\n");
            write_str(
                context
                    .tr(IDS_FALLBACK)
                    .unwrap_or("NeoDOS Kernel")
                    .as_bytes(),
            );
            write_str(b"\r\n\r\n");
        }
    }
    syscall::sys_exit(0)
}
