#![no_std]
#![no_main]

use libneodos::i18n;
use libneodos::syscall;
use libneodos::tr_id;

const APP_NAME: &str = "subst";

const IDS_USAGE: u32 = i18n::key_id("subst.usage");
const IDS_USAGE_LINE2: u32 = i18n::key_id("subst.usage.line2");
const IDS_USAGE_LINE3: u32 = i18n::key_id("subst.usage.line3");
const IDS_MAP_OK: u32 = i18n::key_id("subst.map.ok");
const IDS_DEL_OK: u32 = i18n::key_id("subst.del.ok");
const IDS_ERR_MAP: u32 = i18n::key_id("subst.err.map");
const IDS_ERR_DEL: u32 = i18n::key_id("subst.err.del");
const IDS_ERR_PERM: u32 = i18n::key_id("subst.err.perm");
const IDS_ERR_USAGE: u32 = i18n::key_id("subst.err.usage");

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
    write_str(b"\r\n\r\n");
}

fn drive_letter(arg: &str) -> Option<u8> {
    let bytes = arg.trim_end_matches(':').as_bytes();
    if bytes.len() == 1 && bytes[0].is_ascii_alphabetic() {
        Some(bytes[0].to_ascii_uppercase())
    } else {
        None
    }
}

fn print_err(id: u32, err: i64) -> u32 {
    write_str(b"\r\n");
    if err == syscall::EPERM || err == syscall::EACCES {
        write_str(tr_id!(IDS_ERR_PERM).as_bytes());
    } else {
        write_str(tr_id!(id).as_bytes());
    }
    write_str(b"\r\n\r\n");
    1
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("subst");
    let _ = i18n::i18n_load(APP_NAME);

    let raw = libneodos::args::read_args();
    if libneodos::args::is_help_flag(&raw) {
        print_help();
        syscall::sys_exit(0);
    }
    let text = core::str::from_utf8(libneodos::args::trim_ascii(&raw)).unwrap_or("");
    let mut parts = text.split_whitespace();

    let code = match (parts.next(), parts.next(), parts.next()) {
        (Some("/D") | Some("/d"), Some(letter), None) => {
            match drive_letter(letter) {
                Some(letter) => match syscall::ob_dos_device_delete(letter) {
                    Ok(()) => {
                        write_str(b"\r\n");
                        write_str(tr_id!(IDS_DEL_OK).as_bytes());
                        write_str(&[letter.to_ascii_uppercase()]);
                        write_str(b":\r\n\r\n");
                        0
                    }
                    Err(e) => print_err(IDS_ERR_DEL, e),
                },
                None => {
                    write_str(b"\r\n");
                    write_str(tr_id!(IDS_ERR_USAGE).as_bytes());
                    write_str(b"\r\n\r\n");
                    1
                }
            }
        }
        (Some(letter), Some(target), None) => {
            match (drive_letter(letter), drive_letter(target)) {
                (Some(letter), Some(target)) => {
                    let target_buf = [target, b':'];
                    let target_str = core::str::from_utf8(&target_buf).unwrap_or("C:");
                    match syscall::ob_dos_device_map(letter, target_str) {
                        Ok(()) => {
                            write_str(b"\r\n");
                            write_str(tr_id!(IDS_MAP_OK).as_bytes());
                            write_str(&[letter.to_ascii_uppercase()]);
                            write_str(b": -> ");
                            write_str(&[target]);
                            write_str(b":\r\n\r\n");
                            0
                        }
                        Err(e) => print_err(IDS_ERR_MAP, e),
                    }
                }
                _ => {
                    write_str(b"\r\n");
                    write_str(tr_id!(IDS_ERR_USAGE).as_bytes());
                    write_str(b"\r\n\r\n");
                    1
                }
            }
        }
        _ => {
            print_help();
            1
        }
    };
    syscall::sys_exit(code)
}
