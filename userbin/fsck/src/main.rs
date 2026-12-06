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

const APP_NAME: &str = "fsck";
const IDS_ERR_OPEN: u32 = libneodos::i18n::key_id("fsck.err.open");
const IDS_ERR_GENERIC: u32 = libneodos::i18n::key_id("fsck.err.generic");
const IDS_INVALID: u32 = libneodos::i18n::key_id("fsck.invalid");
const IDS_CHECKING: u32 = libneodos::i18n::key_id("fsck.checking");
const IDS_HEADER: u32 = libneodos::i18n::key_id("fsck.header");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

fn current_drive() -> u8 {
    let mut buf = [0u8; 64];
    match syscall::sys_getcwd(&mut buf) {
        Ok(n) if n >= 2 && buf[1] == b':' => buf[0],
        _ => b'C',
    }
}

fn trim_ascii(s: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < s.len() && (s[start] == b' ' || s[start] == b'\t') {
        start += 1;
    }
    let mut end = s.len();
    while end > start && (s[end - 1] == b' ' || s[end - 1] == b'\t') {
        end -= 1;
    }
    &s[start..end]
}

use libneoutil::to_ob_path;

fn print_help() {
    write_str(b"\r\nFSCK [drive:] [/F] [/DEEP]\r\n  Check filesystem integrity on a NeoDOS volume.\r\n  Without /F, only checks and reports errors.\r\n  With /F, attempts to repair detected issues.\r\n  With /DEEP, also reads file content and verifies its CRC32.\r\n\r\n  FSCK C:                  check-only on C:\r\n  FSCK C: /F               check and repair C:\r\n  FSCK C: /DEEP            check metadata and file content\r\n  FSCK C: /F /DEEP         repair and verify file content\r\n\r\n");
}

fn write_u32(mut v: u32) {
    if v == 0 { write_str(b"0"); return; }
    let mut buf = [0u8; 10];
    let mut i = 9;
    while v > 0 {
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        i -= 1;
    }
    write_str(&buf[i + 1..]);
}

fn print_report(stats: &libneodos::syscall::FsckStats, drive: u8) {
    write_str(b"\r\n");
    write_str(tr_id!(IDS_CHECKING).as_bytes());
    write_str(&[drive, b':']);
    write_str(b"\r\n\r\n");
    write_str(tr_id!(IDS_HEADER).as_bytes());
    write_str(b"\r\n");
    write_str(b"  Blocks: ");
    write_u32(stats.total_blocks as u32);
    write_str(b" total, ");
    write_u32(stats.used_blocks as u32);
    write_str(b" used, ");
    write_u32(stats.free_blocks as u32);
    write_str(b" free\r\n");
    write_str(b"  Nodes: ");
    write_u32(stats.total_nodes as u32);
    write_str(b" total, ");
    write_u32(stats.total_dirs as u32);
    write_str(b" dirs, ");
    write_u32(stats.total_files as u32);
    write_str(b" files\r\n");
    if stats.errors > 0 || stats.warnings > 0 {
        write_str(b"  Errors: ");
        write_u32(stats.errors);
        write_str(b" errors, ");
        write_u32(stats.warnings);
        write_str(b" warnings, ");
        write_u32(stats.repaired);
        write_str(b" repaired\r\n");
    }
    write_str(b"\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("fsck");
    let _ = i18n::i18n_load(APP_NAME);
    let args = libneodos::args::read_args();
    if libneodos::args::is_help_flag(&args) {
        print_help();
        syscall::sys_exit(0);
    }

    let arg_str = {
        let end = args.iter().position(|&b| b == 0).unwrap_or(0);
        trim_ascii(&args[..end])
    };

    let drive = if !arg_str.is_empty() && arg_str.len() >= 2 && arg_str[1] == b':' {
        arg_str[0].to_ascii_uppercase()
    } else {
        current_drive()
    };

    let args_str = core::str::from_utf8(arg_str).unwrap_or("");
    let repair = args_str
        .split_ascii_whitespace()
        .any(|t| t.eq_ignore_ascii_case("/F"));
    let deep = args_str
        .split_ascii_whitespace()
        .any(|t| t.eq_ignore_ascii_case("/DEEP"));

    let drive_str = [drive, b':', b'\\'];
    let vfs_str = core::str::from_utf8(&drive_str).unwrap_or("C:\\");
    let mut ob_buf = [0u8; 512];
    let ob_path = to_ob_path(vfs_str, &mut ob_buf);

    let access = if repair {
        libneodos::syscall::ob_access::READ | libneodos::syscall::ob_access::WRITE
    } else {
        libneodos::syscall::ob_access::READ
    };
    let fd = match syscall::sys_ob_open(ob_path, access) {
        Ok(f) => f,
        Err(_) => {
            write_err(b"\r\n");
            write_err(tr_id!(IDS_ERR_OPEN).as_bytes());
            write_err(&[drive]);
            write_err(b"\r\n\r\n");
            syscall::sys_exit(1);
        }
    };

    if repair {
        let _ = syscall::ob_fsck_repair_ex(fd, true, deep);
    }

    let status = if deep {
        syscall::ob_fsck_status_deep(fd)
    } else {
        syscall::ob_fsck_status(fd)
    };
    match status {
        Ok(stats) => {
            print_report(&stats, drive);
        }
        Err(_) => {
            write_err(b"\r\n");
            write_err(tr_id!(IDS_ERR_GENERIC).as_bytes());
            write_err(tr_id!(IDS_INVALID).as_bytes());
            write_err(b"\r\n\r\n");
        }
    }

    let _ = syscall::sys_close(fd);
    syscall::sys_exit(0)
}
