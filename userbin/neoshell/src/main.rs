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

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("neoshell");
    let _ = i18n::i18n_load(APP_NAME);
    shell::Shell::new().run()
}
