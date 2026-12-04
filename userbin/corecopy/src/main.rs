#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

use libneodos::syscall;
use libneodos::i18n;
use libneodos::tr_id;

// ── String IDs (from TOML) ──
const IDS_MISSING_SRC_DST: u32 = libneodos::i18n::key_id("corecopy.missing.src.dst");
const IDS_READ_FAILED: u32 = libneodos::i18n::key_id("corecopy.read.failed");
const IDS_WRITE_FAILED: u32 = libneodos::i18n::key_id("corecopy.write.failed");
const IDS_OPEN_SRC_FAILED: u32 = libneodos::i18n::key_id("corecopy.open.src.failed");

const APP_NAME: &str = "corecopy";

use libneoutil::to_ob_path;

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

#[used]
#[link_section = ".rodata"]
static COPY_HELP: &[u8] = b"::HELP::\
COPY [drive:][path]src [drive:][path]dst\r\n\
  Copy a file from source to destination.\r\n\
  COPY C:\\file.txt D:\\backup.txt\r\n\
::END::";

use libneodos::path::normalize_path;

fn split_first_token(args: &[u8]) -> (&[u8], &[u8]) {
    let trimmed = libneodos::args::trim_ascii(args);
    if trimmed.is_empty() {
        return (b"", b"");
    }
    let mut idx = 0;
    while idx < trimmed.len() && trimmed[idx] != b' ' && trimmed[idx] != b'\t' {
        idx += 1;
    }
    let first = &trimmed[..idx];
    let rest = libneodos::args::trim_ascii(&trimmed[idx..]);
    (first, rest)
}

fn print_usage() {
    write_str(b"\r\nUsage: COPY [drive:][path]src [drive:][path]dst\r\n");
    write_str(b"  Copy a file.\r\n");
    write_str(b"  COPY C:\\file.txt D:\\backup.txt\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("corecopy");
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

    let (src_token, dst_token) = split_first_token(args);

    if src_token.is_empty() || dst_token.is_empty() {
        write_err(b"\r\n");
        write_err(tr_id!(IDS_MISSING_SRC_DST).as_bytes());
        write_err(b"\r\n");
        syscall::sys_exit(1);
    }

    let normalized_src = normalize_path(src_token);
    let end_src = normalized_src.iter().position(|&b| b == 0).unwrap_or(normalized_src.len());
    let src_path = core::str::from_utf8(&normalized_src[..end_src]).unwrap_or("C:\\");

    let normalized_dst = normalize_path(dst_token);
    let end_dst = normalized_dst.iter().position(|&b| b == 0).unwrap_or(normalized_dst.len());
    let dst_path = core::str::from_utf8(&normalized_dst[..end_dst]).unwrap_or("C:\\");

    let mut ob_buf = [0u8; 512];
    let ob_path = to_ob_path(src_path, &mut ob_buf);
    let src_fd = match syscall::sys_ob_open(ob_path, libneodos::syscall::ob_access::READ) {
        Ok(f) => f,
        Err(_) => {
            write_err(b"\r\n");
            write_err(tr_id!(IDS_OPEN_SRC_FAILED).as_bytes());
            write_err(b"\r\n");
            syscall::sys_exit(1);
        }
    };

    // Remove destination if it exists (via Ob)
    {
        let mut ob_buf2 = [0u8; 512];
        let ob_dst = to_ob_path(dst_path, &mut ob_buf2);
        if let Ok(old_fd) = syscall::sys_ob_open(ob_dst, libneodos::syscall::ob_access::READ | libneodos::syscall::ob_access::DELETE) {
            let _ = syscall::ob_file_delete(old_fd);
            let _ = syscall::sys_close(old_fd);
        }
    }

    let dst_fd = match syscall::ob_file_create(dst_path) {
        Ok(f) => f,
        Err(e) => {
            write_err(b"\r\n");
            write_err(tr_id!(IDS_WRITE_FAILED).as_bytes());
            write_err(b": ");
            let err_str: &[u8] = libneoutil::errno_str(e).as_bytes();
            write_err(err_str);
            write_err(b"\r\n");
            let _ = syscall::sys_close(src_fd);
            syscall::sys_exit(1);
        }
    };

    let mut buf = [0u8; 4096];
    let mut failed = false;
    loop {
        match syscall::sys_ob_query_info(src_fd, libneodos::syscall::ObInfoClass::ReadContent, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if syscall::sys_ob_set_info(dst_fd, libneodos::syscall::ob_set_info_class::WRITE_CONTENT, &buf[..n]).is_err() {
                    write_err(b"\r\n");
                    write_err(tr_id!(IDS_WRITE_FAILED).as_bytes());
                    write_err(b"\r\n");
                    failed = true;
                    break;
                }
            }
            Err(e) => {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_READ_FAILED).as_bytes());
                write_err(b": ");
                let err_str: &[u8] = match e {
                    -1 => b"-1",
                    -2 => b"-2",
                    -3 => b"-3",
                    -4 => b"-4",
                    -5 => b"-5",
                    -6 => b"-6",
                    -7 => b"-7",
                    -8 => b"-8",
                    -13 => b"-13",
                    n if n < 0 => b"<-1",
                    _ => b"UNKN",
                };
                write_err(err_str);
                write_err(b"\r\n");
                failed = true;
                break;
            }
        }
    }

    let _ = syscall::sys_close(src_fd);
    let _ = syscall::sys_close(dst_fd);
    if failed {
        syscall::sys_exit(1)
    } else {
        syscall::sys_exit(0)
    }
}
