use crate::kbd::{KBD_SHIFT, KBD_CTRL, KBD_ALT};
use crate::log::LogSubsys;

/// Deferred VT switch worker (runs via the work queue, never in IRQ context).
fn switch_vt_work(data: *mut u8) {
    let vt_num = data as usize;
    crate::input::switch_vt(vt_num);
}

/// Deferred diagnostic dump worker (Ctrl+Alt+V). Console/serial dumps take
/// blocking locks and must never run inside the keyboard IRQ handler.
fn vt_diag_work(_: *mut u8) {
    crate::input::vt::vt_diag_dump();
    crate::arch::x64::idt::kbd_irq_dump();
    crate::interrupts::ioapic::dump_irq_routing(1);
    crate::serial_println!("[293B_DUMP] on-demand forensic dump");
    crate::scheduler::diag::ctx_dump_raw();
    crate::scheduler::diag::rsp_dump_raw();
    crate::scheduler::diag::dr_dump_raw();
    crate::scheduler::diag::kcpu_dump_raw();
    crate::raw_serial_println!("[CORRELATION] last_DOUBLE_RUNNING_seq={} stack_owner_mismatch={}",
        crate::scheduler::diag::dr_last_seq(),
        crate::scheduler::diag::stack_owner_mismatch_count());
}

pub fn dispatch_hotkey(code: u8, modifiers: u8) -> bool {
    let ctrl = (modifiers & KBD_CTRL) != 0;
    let alt = (modifiers & KBD_ALT) != 0;
    let shift = (modifiers & KBD_SHIFT) != 0;

    // Ctrl+Alt+Del → request shutdown (deferred out of IRQ context by `input`)
    if ctrl && alt && code == 0x53 {
        kinfo!(LogSubsys::Kbd, "Ctrl+Alt+Del — requesting shutdown (deferred)");
        crate::input::request_shutdown();
        return true;
    }

    // Alt+F1-F4 → VT switch (scancodes 0x3B-0x3E). Deferred to work queue.
    if alt && !ctrl && !shift && (0x3B..=0x3E).contains(&code) {
        let vt_num = (code - 0x3B) as usize;
        let _ = crate::work_queue::WORK_QUEUE.push_high(switch_vt_work, vt_num as *mut u8);
        return true;
    }

    // Alt+F5-F8 → VT switch to VT 4-7 (scancodes 0x3F-0x42). Deferred.
    if alt && !ctrl && !shift && (0x3F..=0x42).contains(&code) {
        let vt_num = (code - 0x3B) as usize;
        let _ = crate::work_queue::WORK_QUEUE.push_high(switch_vt_work, vt_num as *mut u8);
        return true;
    }

    // Ctrl+Alt+V → deferred VT queue / scheduler diagnostic dump.
    if ctrl && alt && code == 0x2F {
        let _ = crate::work_queue::WORK_QUEUE.push_high(vt_diag_work, core::ptr::null_mut());
        return true;
    }

    false
}
