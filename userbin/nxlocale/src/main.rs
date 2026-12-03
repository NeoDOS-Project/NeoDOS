#![no_std]
#![no_main]

use libi18n::locale::{fallback_chain, Tag, MAX_CHAIN};
use libneodos::i18n;
use libneodos::syscall;
use libneodos::tr_id;

const APP_NAME: &str = "nxlocale";
const IDS_CURRENT: u32 = 1006;
const IDS_AVAILABLE: u32 = 1007;
const IDS_SET_SUCCESS: u32 = 1008;
const IDS_ERR_UNKNOWN: u32 = 1010;
const IDS_ERR_SET: u32 = 1011;
const IDS_ERR_UNKNOWN_LOCALE: u32 = 1012;
const IDS_NO_LOCALES: u32 = 1013;
const IDS_REGION: u32 = 1014;
const IDS_REGION_NONE: u32 = 1015;
const IDS_RTL_ON: u32 = 1016;
const IDS_RTL_OFF: u32 = 1017;

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

fn print_help() {
    write_str(b"\r\n");
    write_str(b"NXLOCALE [subcommand]\r\n");
    write_str(b"  Locale management tool.\r\n");
    write_str(b"  NXLOCALE                  shows current locale\r\n");
    write_str(b"  NXLOCALE list             lists available locales\r\n");
    write_str(b"  NXLOCALE region           shows regional formats + text direction\r\n");
    write_str(b"  NXLOCALE set <locale> [/FORMAT:<locale>]\r\n");
    write_str(b"                            changes system locale (admin)\r\n\r\n");
}

fn is_cmd(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// `/SELFTEST[:ADMIN]` (QEMU, #883): read the system locale, build its fallback
/// chain and list catalogs. A user run also proves writes are denied; an admin
/// run rewrites the same language/format and reads it back.
fn run_selftest(admin: bool) -> u32 {
    let locale = libi18n::system::locale();
    let mut chain = [*locale.language(); MAX_CHAIN];
    let chain_len = fallback_chain(locale.language(), &mut chain);
    if chain_len == 0 || !chain[..chain_len].contains(locale.language()) {
        write_str(b"[NXLOCALE] FAIL fallback chain\r\n");
        return 1;
    }
    if i18n::i18n_available_locales().is_empty() {
        write_str(b"[NXLOCALE] FAIL no locales\r\n");
        return 1;
    }
    if i18n::i18n_region().is_none() {
        write_str(b"[NXLOCALE] FAIL no regional profile\r\n");
        return 1;
    }
    if admin {
        let language = *locale.language();
        if libi18n::system::write_system(&language, Some(&language)).is_err() {
            write_str(b"[NXLOCALE] FAIL admin set\r\n");
            return 1;
        }
        let after = libi18n::system::locale();
        if after.language() != &language || after.format() != &language {
            write_str(b"[NXLOCALE] FAIL admin read-back\r\n");
            return 1;
        }
        write_str(b"[NXLOCALE] PASS admin set lang=");
        write_str(after.language().as_str().as_bytes());
        write_str(b" format=");
        write_str(after.format().as_str().as_bytes());
        write_str(b"\r\n");
        return 0;
    }

    let denied = match syscall::sys_cm_open_key(libi18n::system::LOCALE_KEY) {
        Ok(fd) => {
            let result = syscall::sys_cm_set_value(
                fd,
                libi18n::system::LANGUAGE_VALUE,
                syscall::REG_SZ,
                locale.language().as_bytes(),
            );
            let _ = syscall::sys_close(fd);
            matches!(result, Err(e) if e == syscall::EPERM)
        }
        Err(_) => false,
    };
    if !denied {
        write_str(b"[NXLOCALE] FAIL non-admin write was not denied\r\n");
        return 1;
    }

    write_str(b"[NXLOCALE] PASS lang=");
    write_str(locale.language().as_str().as_bytes());
    write_str(b" format=");
    write_str(locale.format().as_str().as_bytes());
    write_str(b" chain=");
    write_str(chain[0].as_str().as_bytes());
    write_str(b" region=ok acl=denied\r\n");
    0
}

fn parse_tag(bytes: &[u8]) -> Option<Tag> {
    core::str::from_utf8(bytes)
        .ok()
        .and_then(|s| Tag::parse(s).ok())
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    let _ = i18n::i18n_load(APP_NAME);

    let raw = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw);

    if let Some(mode) = libntargs::switch_value(args, b"/SELFTEST") {
        syscall::sys_exit(run_selftest(mode.eq_ignore_ascii_case(b"ADMIN")));
    }
    if libntargs::eq_switch(args, b"/SELFTEST") {
        syscall::sys_exit(run_selftest(false));
    }

    if args.is_empty() || libneodos::args::is_help_flag(&raw) {
        if libneodos::args::is_help_flag(&raw) {
            print_help();
            syscall::sys_exit(0);
        }

        let locale = libi18n::system::locale();
        write_str(b"\r\n");
        write_str(tr_id!(IDS_CURRENT).as_bytes());
        write_str(locale.language().as_str().as_bytes());
        if !locale.shares_format() {
            write_str(b" (format: ");
            write_str(locale.format().as_str().as_bytes());
            write_str(b")");
        }
        write_str(b"\r\n\r\n");
        syscall::sys_exit(0);
    }

    let (cmd, rest) = {
        if let Some(pos) = args.iter().position(|&b| b == b' ' || b == b'\t') {
            (&args[..pos], libneodos::args::trim_ascii(&args[pos + 1..]))
        } else {
            (args, &[][..] as &[u8])
        }
    };

    if is_cmd(cmd, b"list") || libntargs::eq_switch(cmd, b"/LIST") {
        let locales = i18n::i18n_available_locales();
        write_str(b"\r\n");
        write_str(tr_id!(IDS_AVAILABLE).as_bytes());
        write_str(b"\r\n");

        if locales.is_empty() {
            write_str(b"  ");
            write_str(tr_id!(IDS_NO_LOCALES).as_bytes());
            write_str(b"\r\n");
        } else {
            for locale in locales.split(';') {
                if let Some(tag) = parse_tag(locale.as_bytes()) {
                    write_str(b"  ");
                    write_str(tag.as_str().as_bytes());
                    write_str(b"\r\n");
                }
            }
        }
        write_str(b"\r\n");
        syscall::sys_exit(0);
    }

    if is_cmd(cmd, b"set") || libntargs::eq_switch(cmd, b"/SET") {
        let mut tokens = libneodos::args::trim_ascii(rest)
            .split(|&b| b == b' ' || b == b'\t')
            .filter(|part| !part.is_empty());
        let Some(language_arg) = tokens.next() else {
            write_err(b"\r\n");
            write_err(tr_id!(IDS_ERR_UNKNOWN_LOCALE).as_bytes());
            write_err(b"\r\n\r\n");
            syscall::sys_exit(1);
        };
        let language = match parse_tag(language_arg) {
            Some(tag) => tag,
            None => {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_ERR_UNKNOWN_LOCALE).as_bytes());
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            }
        };
        let mut format: Option<Tag> = None;
        for token in tokens {
            let Some(value) = libntargs::switch_value(token, b"/FORMAT") else {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_ERR_UNKNOWN).as_bytes());
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            };
            match parse_tag(value) {
                Some(tag) => format = Some(tag),
                None => {
                    write_err(b"\r\n");
                    write_err(tr_id!(IDS_ERR_UNKNOWN_LOCALE).as_bytes());
                    write_err(b"\r\n\r\n");
                    syscall::sys_exit(1);
                }
            }
        }

        match libi18n::system::write_system(&language, format.as_ref()) {
            Ok(()) => {
                i18n::i18n_reload_all();
                write_str(b"\r\n");
                write_str(tr_id!(IDS_SET_SUCCESS).as_bytes());
                write_str(b"\r\n\r\n");
                syscall::sys_exit(0);
            }
            Err(_) => {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_ERR_SET).as_bytes());
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            }
        }
    }

    if is_cmd(cmd, b"region") || libntargs::eq_switch(cmd, b"/REGION") {
        let locale = libi18n::system::locale();
        write_str(b"\r\n");
        write_str(tr_id!(IDS_REGION).as_bytes());
        write_str(b"\r\n");
        write_str(b"  format: ");
        write_str(locale.format().as_str().as_bytes());
        write_str(b"\r\n");
        let mut number = [0u8; 32];
        write_str(b"  sample number: ");
        write_str(i18n::i18n_format_number(1_234_567, &mut number).as_bytes());
        write_str(b"\r\n");
        let mut date = [0u8; 32];
        write_str(b"  sample date: ");
        write_str(i18n::i18n_format_date(2026, 12, 3, false, &mut date).as_bytes());
        write_str(b"\r\n");
        match i18n::i18n_region() {
            Some(r) => {
                write_str(b"  decimal: ");
                write_str(r.decimal_separator.as_bytes());
                write_str(b" thousands: ");
                write_str(r.thousands_separator.as_bytes());
                write_str(b" currency: ");
                write_str(r.currency_symbol.as_bytes());
                write_str(b" date: ");
                write_str(r.date_short.as_bytes());
                write_str(b" time: ");
                write_str(r.time_pattern.as_bytes());
                write_str(b"\r\n");
            }
            None => {
                write_str(b"  ");
                write_str(tr_id!(IDS_REGION_NONE).as_bytes());
                write_str(b"\r\n");
            }
        }
        write_str(b"  ");
        if i18n::i18n_is_rtl() {
            write_str(tr_id!(IDS_RTL_ON).as_bytes());
        } else {
            write_str(tr_id!(IDS_RTL_OFF).as_bytes());
        }
        write_str(b"\r\n\r\n");
        syscall::sys_exit(0);
    }

    write_err(b"\r\n");
    write_err(tr_id!(IDS_ERR_UNKNOWN).as_bytes());
    write_err(b"\r\n\r\n");
    syscall::sys_exit(1)
}
