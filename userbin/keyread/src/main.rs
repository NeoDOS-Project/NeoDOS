#![no_std]
#![no_main]

//! `keyread` — read raw keyboard events (Ring 3, #466).
//!
//! Enables raw mode for the calling VT, prints up to 10 make/break events
//! (scancode, virtual key, pressed, modifiers, extended), then restores cooked
//! mode and exits. Demonstrates the `ObInfoClass::KeyboardRead` API and the
//! E0 extended-key mapping (#391).

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use libneodos::i18n;
use libneodos::keyboard::{self, KeyEvent};
use libneodos::syscall;
use libneodos::tr_id;

const APP_NAME: &str = "keyread";
const IDS_MSG_RAW_ON: u32 = i18n::key_id("keyread.msg.raw.on");
const IDS_ERR_RAW_ON: u32 = i18n::key_id("keyread.err.raw.on");
const IDS_FIELD_SC: u32 = i18n::key_id("keyread.field.sc");
const IDS_FIELD_VK: u32 = i18n::key_id("keyread.field.vk");
const IDS_FIELD_MOD: u32 = i18n::key_id("keyread.field.mod");
const IDS_FIELD_EXT: u32 = i18n::key_id("keyread.field.ext");
const IDS_MSG_DOWN: u32 = i18n::key_id("keyread.msg.down");
const IDS_MSG_UP: u32 = i18n::key_id("keyread.msg.up");
const IDS_ERR_READ: u32 = i18n::key_id("keyread.err.read");
const IDS_MSG_NO_KEYS: u32 = i18n::key_id("keyread.msg.no.keys");
const IDS_MSG_RAW_OFF: u32 = i18n::key_id("keyread.msg.raw.off");
const IDS_KEY_UP: u32 = i18n::key_id("keyread.key.up");
const IDS_KEY_DOWN: u32 = i18n::key_id("keyread.key.down");
const IDS_KEY_LEFT: u32 = i18n::key_id("keyread.key.left");
const IDS_KEY_RIGHT: u32 = i18n::key_id("keyread.key.right");
const IDS_KEY_HOME: u32 = i18n::key_id("keyread.key.home");
const IDS_KEY_END: u32 = i18n::key_id("keyread.key.end");
const IDS_KEY_PGUP: u32 = i18n::key_id("keyread.key.pgup");
const IDS_KEY_PGDN: u32 = i18n::key_id("keyread.key.pgdn");
const IDS_KEY_INS: u32 = i18n::key_id("keyread.key.ins");
const IDS_KEY_DEL: u32 = i18n::key_id("keyread.key.del");
const IDS_KEY_ESC: u32 = i18n::key_id("keyread.key.esc");
const IDS_KEY_ENTER: u32 = i18n::key_id("keyread.key.enter");
const IDS_KEY_SPACE: u32 = i18n::key_id("keyread.key.space");
const IDS_KEY_TAB: u32 = i18n::key_id("keyread.key.tab");
const IDS_KEY_BACKSPACE: u32 = i18n::key_id("keyread.key.backspace");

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

fn vk_name(vk: u16) -> &'static str {
    match vk {
        keyboard::VK_UP => tr_id!(IDS_KEY_UP),
        keyboard::VK_DOWN => tr_id!(IDS_KEY_DOWN),
        keyboard::VK_LEFT => tr_id!(IDS_KEY_LEFT),
        keyboard::VK_RIGHT => tr_id!(IDS_KEY_RIGHT),
        keyboard::VK_HOME => tr_id!(IDS_KEY_HOME),
        keyboard::VK_END => tr_id!(IDS_KEY_END),
        keyboard::VK_PRIOR => tr_id!(IDS_KEY_PGUP),
        keyboard::VK_NEXT => tr_id!(IDS_KEY_PGDN),
        keyboard::VK_INSERT => tr_id!(IDS_KEY_INS),
        keyboard::VK_DELETE => tr_id!(IDS_KEY_DEL),
        keyboard::VK_ESCAPE => tr_id!(IDS_KEY_ESC),
        keyboard::VK_RETURN => tr_id!(IDS_KEY_ENTER),
        keyboard::VK_SPACE => tr_id!(IDS_KEY_SPACE),
        keyboard::VK_TAB => tr_id!(IDS_KEY_TAB),
        keyboard::VK_BACK => tr_id!(IDS_KEY_BACKSPACE),
        0 => "-",
        _ => "?",
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("keyread");
    let _ = i18n::i18n_load(APP_NAME);
    write_str(tr_id!(IDS_MSG_RAW_ON).as_bytes());
    if keyboard::kbd_set_raw(true).is_err() {
        write_str(tr_id!(IDS_ERR_RAW_ON).as_bytes());
        syscall::sys_exit(1);
    }
    if keyboard::kbd_set_raw(true).is_err() {
        // idempotent; ignore
    }

    let mut evs = [KeyEvent::NONE; 8];
    let mut printed = 0u32;
    let mut idle = 0u32;
    // `kbd_read_event` blocks (with a deadline) and returns 0 on a wake or
    // timeout — like `ob_wait`, the caller re-issues. `idle` bounds the demo.
    while printed < 10 && idle < 20 {
        match keyboard::kbd_read_event(&mut evs, 500) {
            Ok(n) if n > 0 => {
                idle = 0;
                for e in evs.iter().take(n) {
                    write_str(tr_id!(IDS_FIELD_SC).as_bytes());
                    write_dec(e.scancode as u64);
                    write_str(tr_id!(IDS_FIELD_VK).as_bytes());
                    write_dec(e.vk as u64);
                    write_str(b" ");
                    write_str(vk_name(e.vk).as_bytes());
                    write_str(b" ");
                    let state = if e.is_pressed() {
                        tr_id!(IDS_MSG_DOWN)
                    } else {
                        tr_id!(IDS_MSG_UP)
                    };
                    write_str(state.as_bytes());
                    write_str(tr_id!(IDS_FIELD_MOD).as_bytes());
                    write_dec(e.modifiers as u64);
                    if e.is_extended() {
                        write_str(tr_id!(IDS_FIELD_EXT).as_bytes());
                    }
                    write_str(b"\r\n");
                    printed += 1;
                }
            }
            Ok(_) => {
                idle += 1;
            }
            Err(code) => {
                write_str(tr_id!(IDS_ERR_READ).as_bytes());
                write_dec((-code) as u64);
                write_str(b"\r\n");
                break;
            }
        }
    }
    if printed == 0 {
        write_str(tr_id!(IDS_MSG_NO_KEYS).as_bytes());
    }

    let _ = keyboard::kbd_set_raw(false);
    write_str(tr_id!(IDS_MSG_RAW_OFF).as_bytes());
    syscall::sys_exit(0)
}
