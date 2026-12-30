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

// ── Tests ────────────────────────────────────────────────────────────────

pub(crate) fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    // #995: Ctrl+Alt+V must only enqueue the forensic dump; it must not run
    // diagnostics (or alter IF) inside the keyboard IRQ handler.
    test_case!("hotkey_ctrl_alt_v_defers_diag_work", {
        use crate::hal::raw::raw_read_rflags;
        let before_pending = crate::work_queue::WORK_QUEUE.high.pending_count();
        let if_before = unsafe { raw_read_rflags() } & 0x200 != 0;
        // Simulate IRQ context (IF=0) when invoking the hotkey.
        x86_64::instructions::interrupts::disable();
        let handled = dispatch_hotkey(0x2F, KBD_CTRL | KBD_ALT);
        test_true!(handled);
        test_eq!(crate::work_queue::WORK_QUEUE.high.pending_count(), before_pending + 1);
        test_true!(unsafe { raw_read_rflags() } & 0x200 == 0);
        // If our item is the only pending work, run it through the deferred
        // queue and verify it executes there without enabling interrupts.
        if before_pending == 0 && crate::work_queue::WORK_QUEUE.high.pending_count() == 1 {
            let processed = crate::work_queue::WORK_QUEUE.process_high_safe();
            test_eq!(processed, 1);
            test_eq!(crate::work_queue::WORK_QUEUE.high.pending_count(), 0);
            test_true!(unsafe { raw_read_rflags() } & 0x200 == 0);
        }
        if if_before {
            x86_64::instructions::interrupts::enable();
        }
    });

    // #995: diagnostic helpers invoked from deferred IRQ work must preserve
    // the caller's IF state (the old kbd_irq_dump cli/sti always enabled IF).
    test_case!("diag_helpers_preserve_if", {
        use crate::hal::raw::raw_read_rflags;
        let was_if = unsafe { raw_read_rflags() } & 0x200 != 0;
        x86_64::instructions::interrupts::disable();
        test_true!(unsafe { raw_read_rflags() } & 0x200 == 0);
        crate::arch::x64::idt::kbd_irq_dump();
        test_true!(unsafe { raw_read_rflags() } & 0x200 == 0);
        crate::input::vt::vt_diag_dump();
        test_true!(unsafe { raw_read_rflags() } & 0x200 == 0);
        x86_64::instructions::interrupts::enable();
        test_true!(unsafe { raw_read_rflags() } & 0x200 != 0);
        crate::arch::x64::idt::kbd_irq_dump();
        test_true!(unsafe { raw_read_rflags() } & 0x200 != 0);
        crate::input::vt::vt_diag_dump();
        test_true!(unsafe { raw_read_rflags() } & 0x200 != 0);
        if !was_if {
            x86_64::instructions::interrupts::disable();
        }
    });
}
