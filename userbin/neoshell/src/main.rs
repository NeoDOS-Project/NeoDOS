#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

mod completion;
mod redir;
mod shell;

use libneodos::i18n;

const APP_NAME: &str = "neoshell";

/// Execute `C:\SHELLTEST.CMD` once if present, then delete it. Used by the
/// neodisk new-disk test to drive a real shell command without argv races.
fn run_startup_script() -> bool {
    use libneodos::syscall;
    let Ok(mut f) = libneodos::fs::File::open("C:\\SHELLTEST.CMD") else {
        return false;
    };
    let mut buf = [0u8; 256];
    let n = f.read(&mut buf).unwrap_or(0);
    let line_len = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
    let line = libneodos::args::trim_ascii(&buf[..line_len]);
    let fd = f.fd();
    let _ = syscall::ob_file_delete(fd);
    if line.is_empty() {
        return false;
    }
    let mut sh = shell::Shell::new();
    sh.run_command(line);
    sh.drain_pending();
    true
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("neoshell");
    let _ = i18n::i18n_load(APP_NAME);

    // `neoshell /C <line>`: run one command line and exit.
    let raw = libneodos::args::read_args();
    let trimmed = libneodos::args::trim_ascii(&raw);
    if trimmed.len() > 3
        && (trimmed.starts_with(b"/C ") || trimmed.starts_with(b"/c "))
    {
        let mut sh = shell::Shell::new();
        sh.run_command(&trimmed[3..]);
        sh.drain_pending();
        libneodos::syscall::sys_exit(0);
    }

    if run_startup_script() {
        libneodos::syscall::sys_exit(0);
    }

    shell::Shell::new().run()
}
