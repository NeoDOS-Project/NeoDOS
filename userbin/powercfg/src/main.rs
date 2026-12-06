#![no_std]
#![no_main]

//! `powercfg` — query and configure the active power plan (#62).
//!
//! Usage:
//!   powercfg /QUERY              show the active plan and its policies
//!   powercfg /SET:<0-2>          Balanced=0, Performance=1, PowerSaver=2
//!   powercfg /POLICY:<id>:<val>  set one policy of the active plan
//!   powercfg /?                  this help
//!
//! Policy ids: 0 display timeout, 1 sleep timeout, 2 hibernate enabled,
//! 3 CPU policy, 4 lid action, 5 power-button action.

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

const APP_NAME: &str = "powercfg";

const IDS_USAGE: u32 = i18n::key_id("powercfg.usage");
const IDS_USAGE_LINE2: u32 = i18n::key_id("powercfg.usage.line2");
const IDS_PLAN: u32 = i18n::key_id("powercfg.plan");
const IDS_SET_OK: u32 = i18n::key_id("powercfg.set.ok");
const IDS_POLICY_OK: u32 = i18n::key_id("powercfg.policy.ok");
const IDS_ERR_ARG: u32 = i18n::key_id("powercfg.err.arg");
const IDS_ERR_API: u32 = i18n::key_id("powercfg.err.api");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn write_dec(mut v: u32) {
    let mut b = [0u8; 10];
    let mut i = b.len();
    if v == 0 { write_str(b"0"); return; }
    while v > 0 && i > 0 { i -= 1; b[i] = b'0' + (v % 10) as u8; v /= 10; }
    write_str(&b[i..]);
}
fn fail(id: u32, code: i32) -> ! {
    write_str(tr_id!(id).as_bytes());
    write_str(b"\r\n");
    syscall::sys_exit(code as u32)
}
fn parse_u32(raw: &[u8]) -> Option<u32> {
    if raw.is_empty() { return None; }
    let mut v: u32 = 0;
    for &b in raw {
        if !b.is_ascii_digit() { return None; }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

fn show_plan(info: &libneodos::syscall::PowerPlanInfo) {
    write_str(tr_id!(IDS_PLAN).as_bytes());
    write_str(b": ");
    let end = info.name.iter().position(|&b| b == 0).unwrap_or(info.name.len());
    write_str(&info.name[..end]);
    write_str(b" (");
    write_dec(info.active_index);
    write_str(b"/");
    write_dec(info.plan_count);
    write_str(b")\r\n");
    write_str(b"  display=");
    write_dec(info.display_timeout_minutes);
    write_str(b" sleep=");
    write_dec(info.sleep_timeout_minutes);
    write_str(b" hibernate=");
    write_dec(info.hibernate_enabled);
    write_str(b" cpu=");
    write_dec(info.cpu_policy);
    write_str(b" lid=");
    write_dec(info.lid_action);
    write_str(b" button=");
    write_dec(info.power_button_action);
    write_str(b"\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("powercfg");
    let _ = i18n::i18n_load(APP_NAME);

    let args = libneodos::args::read_args();
    if libntargs::has_help(&args) {
        write_str(tr_id!(IDS_USAGE).as_bytes());
        write_str(b"\r\n");
        write_str(tr_id!(IDS_USAGE_LINE2).as_bytes());
        write_str(b"\r\n");
        syscall::sys_exit(0);
    }

    let mut action = false;
    for token in libneodos::args::trim_ascii(&args)
        .split(|&b| b == b' ' || b == b'\t' || b == 0)
        .filter(|t| !t.is_empty())
    {
        if libntargs::eq_switch(token, b"/QUERY") {
            action = true;
            match syscall::ob_power_plan_info() {
                Ok(info) => show_plan(&info),
                Err(_) => fail(IDS_ERR_API, 1),
            }
        } else if let Some(raw) = libntargs::switch_value(token, b"/SET") {
            action = true;
            let index = parse_u32(raw).unwrap_or_else(|| fail(IDS_ERR_ARG, 1));
            if syscall::ob_power_set_plan(index).is_err() {
                fail(IDS_ERR_API, 1);
            }
            write_str(tr_id!(IDS_SET_OK).as_bytes());
            write_str(b"\r\n");
            if let Ok(info) = syscall::ob_power_plan_info() {
                show_plan(&info);
            }
        } else if let Some(raw) = libntargs::switch_value(token, b"/POLICY") {
            action = true;
            let (id_raw, val_raw) = match raw.iter().position(|&b| b == b':') {
                Some(i) => (&raw[..i], &raw[i + 1..]),
                None => fail(IDS_ERR_ARG, 1),
            };
            let id = parse_u32(id_raw).unwrap_or_else(|| fail(IDS_ERR_ARG, 1));
            let value = parse_u32(val_raw).unwrap_or_else(|| fail(IDS_ERR_ARG, 1));
            if syscall::ob_power_set_policy(id, value).is_err() {
                fail(IDS_ERR_API, 1);
            }
            write_str(tr_id!(IDS_POLICY_OK).as_bytes());
            write_str(b"\r\n");
            if let Ok(info) = syscall::ob_power_plan_info() {
                show_plan(&info);
            }
        } else {
            fail(IDS_ERR_ARG, 1);
        }
    }

    if !action {
        match syscall::ob_power_plan_info() {
            Ok(info) => show_plan(&info),
            Err(_) => fail(IDS_ERR_API, 1),
        }
    }
    syscall::sys_exit(0)
}
