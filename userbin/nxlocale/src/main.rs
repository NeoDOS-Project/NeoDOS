#![no_std]
#![no_main]

use libi18n::locale::{fallback_chain, Tag, MAX_CHAIN};
use libneodos::i18n::{self, LocaleSource};
use libneodos::syscall;
use libneodos::tr_id;

const APP_NAME: &str = "nxlocale";
const IDS_CURRENT: u32 = i18n::key_id("nxlocale.current");
const IDS_AVAILABLE: u32 = i18n::key_id("nxlocale.available");
const IDS_SET_SUCCESS: u32 = i18n::key_id("nxlocale.set.success");
const IDS_ERR_UNKNOWN: u32 = i18n::key_id("nxlocale.err.unknown");
const IDS_ERR_SET: u32 = i18n::key_id("nxlocale.err.set");
const IDS_ERR_UNKNOWN_LOCALE: u32 = i18n::key_id("nxlocale.err.unknown_locale");
const IDS_NO_LOCALES: u32 = i18n::key_id("nxlocale.no_locales");
const IDS_REGION: u32 = i18n::key_id("nxlocale.region");
const IDS_REGION_NONE: u32 = i18n::key_id("nxlocale.region.none");
const IDS_RTL_ON: u32 = i18n::key_id("nxlocale.rtl.on");
const IDS_RTL_OFF: u32 = i18n::key_id("nxlocale.rtl.off");
const IDS_SOURCE: u32 = i18n::key_id("nxlocale.source");
const IDS_SOURCE_SYSTEM: u32 = i18n::key_id("nxlocale.source.system");
const IDS_SOURCE_USER: u32 = i18n::key_id("nxlocale.source.user");
const IDS_SOURCE_APP: u32 = i18n::key_id("nxlocale.source.app");
const IDS_CLEAR_OK: u32 = i18n::key_id("nxlocale.clear.ok");
const IDS_VALIDATE_OK: u32 = i18n::key_id("nxlocale.validate.ok");
const IDS_VALIDATE_FAIL: u32 = i18n::key_id("nxlocale.validate.fail");
const IDS_HELP_TITLE: u32 = i18n::key_id("nxlocale.help.title");
const IDS_HELP_CURRENT: u32 = i18n::key_id("nxlocale.help.current");
const IDS_HELP_LIST: u32 = i18n::key_id("nxlocale.help.list");
const IDS_HELP_REGION: u32 = i18n::key_id("nxlocale.help.region");
const IDS_HELP_SET: u32 = i18n::key_id("nxlocale.help.set");
const IDS_HELP_CLEAR: u32 = i18n::key_id("nxlocale.help.clear");
const IDS_HELP_VALIDATE: u32 = i18n::key_id("nxlocale.help.validate");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

fn write_id(id: u32) {
    write_str(tr_id!(id).as_bytes());
}

fn print_help() {
    write_str(b"\r\n");
    write_id(IDS_HELP_TITLE);
    write_str(b"\r\n");
    write_str(b"  ");
    write_id(IDS_HELP_CURRENT);
    write_str(b"\r\n  ");
    write_id(IDS_HELP_LIST);
    write_str(b"\r\n  ");
    write_id(IDS_HELP_REGION);
    write_str(b"\r\n  ");
    write_id(IDS_HELP_SET);
    write_str(b"\r\n  ");
    write_id(IDS_HELP_CLEAR);
    write_str(b"\r\n  ");
    write_id(IDS_HELP_VALIDATE);
    write_str(b"\r\n\r\n");
}

fn is_cmd(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn source_id(source: LocaleSource) -> u32 {
    match source {
        LocaleSource::App => IDS_SOURCE_APP,
        LocaleSource::User => IDS_SOURCE_USER,
        LocaleSource::System => IDS_SOURCE_SYSTEM,
    }
}

fn print_effective(app: Option<&str>) {
    let (locale, source) = i18n::effective_locale(app);
    write_str(b"\r\n");
    write_id(IDS_CURRENT);
    write_str(locale.language().as_str().as_bytes());
    if !locale.shares_format() {
        write_str(b" (format: ");
        write_str(locale.format().as_str().as_bytes());
        write_str(b")");
    }
    write_str(b"\r\n");
    write_id(IDS_SOURCE);
    write_id(source_id(source));
    write_str(b"\r\n\r\n");
}

/// `/SELFTEST[:ADMIN]` (QEMU, #883/#884): read the system locale, build its
/// fallback chain, exercise the user scope (store → inherit, clear → system)
/// and, as admin, rewrite the system locale.
fn run_selftest(admin: bool) -> u32 {
    let locale = i18n::system::locale();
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

    // User scope: write the current language, verify the effective locale
    // comes from the user key, then clear it and verify system inheritance.
    let language = *locale.language();
    if i18n::set_user_locale_with_format(language.as_str(), None).is_err() {
        write_str(b"[NXLOCALE] FAIL user set\r\n");
        return 1;
    }
    let (effective, source) = i18n::effective_locale(Some(APP_NAME));
    if effective.language() != &language || source != LocaleSource::User {
        write_str(b"[NXLOCALE] FAIL user inheritance\r\n");
        return 1;
    }
    if i18n::clear_user_locale().is_err() {
        write_str(b"[NXLOCALE] FAIL user clear\r\n");
        return 1;
    }
    let (_, source) = i18n::effective_locale(Some(APP_NAME));
    if source != LocaleSource::System {
        write_str(b"[NXLOCALE] FAIL system fallback\r\n");
        return 1;
    }

    if admin {
        if i18n::system::write_system(&language, Some(&language)).is_err() {
            write_str(b"[NXLOCALE] FAIL admin set\r\n");
            return 1;
        }
        let after = i18n::system::locale();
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

    let denied = match syscall::sys_cm_open_key(i18n::system::LOCALE_KEY) {
        Ok(fd) => {
            let result = syscall::sys_cm_set_value(
                fd,
                i18n::system::LANGUAGE_VALUE,
                syscall::REG_SZ,
                language.as_bytes(),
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
    write_str(b" user-scope=ok region=ok acl=denied\r\n");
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
    libneodos::embed_catalogs!("nxlocale");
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
        print_effective(Some(APP_NAME));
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
        write_id(IDS_AVAILABLE);
        write_str(b"\r\n");

        if locales.is_empty() {
            write_str(b"  ");
            write_id(IDS_NO_LOCALES);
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

    if is_cmd(cmd, b"validate") || libntargs::eq_switch(cmd, b"/VALIDATE") {
        let tag = match parse_tag(libneodos::args::trim_ascii(rest)) {
            Some(tag) => tag,
            None => {
                write_err(b"\r\n");
                write_id(IDS_VALIDATE_FAIL);
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            }
        };
        write_str(b"\r\n");
        write_id(IDS_VALIDATE_OK);
        write_str(b" ");
        write_str(tag.as_str().as_bytes());
        write_str(b"\r\n\r\n");
        syscall::sys_exit(0);
    }

    if is_cmd(cmd, b"set") || libntargs::eq_switch(cmd, b"/SET") {
        let mut tokens = libneodos::args::trim_ascii(rest)
            .split(|&b| b == b' ' || b == b'\t')
            .filter(|part| !part.is_empty());
        let Some(language_arg) = tokens.next() else {
            write_err(b"\r\n");
            write_id(IDS_ERR_UNKNOWN_LOCALE);
            write_err(b"\r\n\r\n");
            syscall::sys_exit(1);
        };
        let language = match parse_tag(language_arg) {
            Some(tag) => tag,
            None => {
                write_err(b"\r\n");
                write_id(IDS_ERR_UNKNOWN_LOCALE);
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            }
        };

        let mut format: Option<Tag> = None;
        let mut scope_user = false;
        let mut scope_system = false;
        let mut scope_app: Option<&[u8]> = None;
        let mut clear = false;
        for token in tokens {
            if libntargs::eq_switch(token, b"/USER") {
                scope_user = true;
            } else if libntargs::eq_switch(token, b"/SYSTEM") {
                scope_system = true;
            } else if let Some(value) = libntargs::switch_value(token, b"/APP") {
                scope_app = Some(value);
            } else if let Some(value) = libntargs::switch_value(token, b"/FORMAT") {
                match parse_tag(value) {
                    Some(tag) => format = Some(tag),
                    None => {
                        write_err(b"\r\n");
                        write_id(IDS_ERR_UNKNOWN_LOCALE);
                        write_err(b"\r\n\r\n");
                        syscall::sys_exit(1);
                    }
                }
            } else if libntargs::eq_switch(token, b"/CLEAR") {
                clear = true;
            } else {
                write_err(b"\r\n");
                write_id(IDS_ERR_UNKNOWN);
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            }
        }

        let scopes = scope_user as u8 + scope_system as u8 + scope_app.is_some() as u8;
        if scopes > 1 {
            write_err(b"\r\n");
            write_id(IDS_ERR_UNKNOWN);
            write_err(b"\r\n\r\n");
            syscall::sys_exit(1);
        }

        if clear {
            let result = if let Some(app) = scope_app {
                let app = core::str::from_utf8(app).unwrap_or("");
                i18n::clear_app_locale(app)
            } else {
                // Default clear scope is the user preference: clearing the
                // system locale would leave no language at all.
                i18n::clear_user_locale()
            };
            match result {
                Ok(()) => {
                    write_str(b"\r\n");
                    write_id(IDS_CLEAR_OK);
                    write_str(b"\r\n\r\n");
                    syscall::sys_exit(0);
                }
                Err(_) => {
                    write_err(b"\r\n");
                    write_id(IDS_ERR_SET);
                    write_err(b"\r\n\r\n");
                    syscall::sys_exit(1);
                }
            }
        }

        let is_admin = syscall::ob_query_token_info()
            .map(|info| info.is_admin != 0)
            .unwrap_or(false);

        let result = if let Some(app) = scope_app {
            let app = core::str::from_utf8(app).unwrap_or("");
            i18n::set_app_locale(app, language.as_str(), format.as_ref().map(|t| t.as_str()))
        } else if scope_system || (!scope_user && is_admin) {
            i18n::system::write_system(&language, format.as_ref())
        } else {
            i18n::set_user_locale_with_format(
                language.as_str(),
                format.as_ref().map(|t| t.as_str()),
            )
        };

        match result {
            Ok(()) => {
                i18n::i18n_reload_all();
                write_str(b"\r\n");
                write_id(IDS_SET_SUCCESS);
                write_str(b"\r\n\r\n");
                syscall::sys_exit(0);
            }
            Err(_) => {
                write_err(b"\r\n");
                write_id(IDS_ERR_SET);
                write_err(b"\r\n\r\n");
                syscall::sys_exit(1);
            }
        }
    }

    if is_cmd(cmd, b"region") || libntargs::eq_switch(cmd, b"/REGION") {
        let (locale, _) = i18n::effective_locale(Some(APP_NAME));
        write_str(b"\r\n");
        write_id(IDS_REGION);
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
                write_id(IDS_REGION_NONE);
                write_str(b"\r\n");
            }
        }
        write_str(b"  ");
        if i18n::i18n_is_rtl() {
            write_id(IDS_RTL_ON);
        } else {
            write_id(IDS_RTL_OFF);
        }
        write_str(b"\r\n\r\n");
        syscall::sys_exit(0);
    }

    write_err(b"\r\n");
    write_id(IDS_ERR_UNKNOWN);
    write_err(b"\r\n\r\n");
    syscall::sys_exit(1)
}
