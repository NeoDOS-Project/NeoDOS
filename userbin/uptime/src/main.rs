#![no_std]
#![no_main]

//! `uptime` — show the monotonic system uptime (#467).
//!
//! Unlike `datetime` (wall clock from the RTC), this reads the kernel's
//! monotonic uptime, which never decreases and is unaffected by clock steps.
//!
//! Usage:
//!   uptime          human form: "up 0h 3m 12s (192000 ms, tick 1000 Hz)"
//!   uptime -r       raw: the millisecond count only
//!   uptime -v       also print the high-resolution TSC clock

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use libneodos::syscall;
use libneodos::{i18n, tr_id};

struct SbrkAlloc;
unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = libneodos::mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}
#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

const APP_NAME: &str = "uptime";

// NLT string IDs (must match data/locale/*/uptime.toml).
const IDS_USAGE: u32 = i18n::key_id("uptime.usage");
const IDS_ERR_CLOCK_UNAVAILABLE: u32 = i18n::key_id("uptime.err.clock.unavailable");
const IDS_UP: u32 = i18n::key_id("uptime.up");
const IDS_UNIT_DAYS: u32 = i18n::key_id("uptime.unit.days");
const IDS_UNIT_HOURS: u32 = i18n::key_id("uptime.unit.hours");
const IDS_UNIT_MINUTES: u32 = i18n::key_id("uptime.unit.minutes");
const IDS_UNIT_SECONDS: u32 = i18n::key_id("uptime.unit.seconds");
const IDS_MONOTONIC_PREFIX: u32 = i18n::key_id("uptime.monotonic.prefix");
const IDS_TICK: u32 = i18n::key_id("uptime.tick");
const IDS_HZ_SUFFIX: u32 = i18n::key_id("uptime.hz.suffix");
const IDS_HIGHRES_TSC: u32 = i18n::key_id("uptime.highres.tsc");
const IDS_HIGHRES_KHZ: u32 = i18n::key_id("uptime.highres.khz");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn write_dec(mut v: u64) {
    let mut b = [0u8; 20];
    let mut i = b.len();
    if v == 0 { write_str(b"0"); return; }
    while v > 0 && i > 0 { i -= 1; b[i] = b'0' + (v % 10) as u8; v /= 10; }
    write_str(&b[i..]);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("uptime");
    let _ = i18n::i18n_load(APP_NAME);
    let args = libneodos::args::read_args();
    let mut raw = false;
    let mut verbose = false;
    for token in libneodos::args::trim_ascii(&args).split(|&b| b == b' ' || b == b'\t' || b == 0) {
        if libntargs::has_help(token) {
            write_str(tr_id!(IDS_USAGE).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(0);
        } else if libntargs::eq_switch(token, b"/RAW") {
            raw = true;
        } else if libntargs::eq_switch(token, b"/VERBOSE") {
            verbose = true;
        }
    }

    let (ms, hz) = match syscall::ob_uptime() {
        Ok(v) => v,
        Err(_) => {
            write_str(tr_id!(IDS_ERR_CLOCK_UNAVAILABLE).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
    };

    if raw {
        write_dec(ms);
        write_str(b"\r\n");
    } else {
        let total_s = ms / 1000;
        let (d, h, m, s) = (
            total_s / 86400,
            (total_s % 86400) / 3600,
            (total_s % 3600) / 60,
            total_s % 60,
        );
        write_str(tr_id!(IDS_UP).as_bytes());
        if d > 0 { write_dec(d); write_str(tr_id!(IDS_UNIT_DAYS).as_bytes()); }
        write_dec(h); write_str(tr_id!(IDS_UNIT_HOURS).as_bytes());
        write_dec(m); write_str(tr_id!(IDS_UNIT_MINUTES).as_bytes());
        write_dec(s); write_str(tr_id!(IDS_UNIT_SECONDS).as_bytes());
        write_str(tr_id!(IDS_MONOTONIC_PREFIX).as_bytes());
        write_dec(ms); write_str(tr_id!(IDS_TICK).as_bytes());
        write_dec(hz as u64); write_str(tr_id!(IDS_HZ_SUFFIX).as_bytes());
        write_str(b"\r\n");
    }

    if verbose {
        if let Ok((tsc, khz)) = syscall::ob_high_res_time() {
            write_str(tr_id!(IDS_HIGHRES_TSC).as_bytes());
            write_dec(tsc);
            write_str(tr_id!(IDS_HIGHRES_KHZ).as_bytes());
            write_dec(khz as u64);
            write_str(b"\r\n");
        }
    }
    syscall::sys_exit(0)
}
