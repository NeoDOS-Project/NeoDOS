//! Boot-time self-tests for the exception/IST fixes (#996, #998, #999, #1000).
//!
//! The dynamic `int $n` test copies the live IDT into a private table, swaps
//! only the handler offset of the target gate (keeping selector, type and
//! **IST index** untouched) and executes `int $n`.  A returning probe handler
//! records the delivery.  If the gate and the TSS disagree on the IST entry —
//! the #996 bug — the CPU loads a null RSP and triple-faults here, which is
//! exactly the regression this test must catch.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use x86_64::structures::DescriptorTablePointer;
use x86_64::structures::idt::InterruptStackFrame;
use x86_64::instructions::tables::sidt;
use x86_64::VirtAddr;

use crate::{test_case, test_eq, test_false, test_ne, test_true};
use super::gpf_dispatch_is_user;
use crate::arch::x64::gdt;

/// Maximum architectural IDT size: 256 entries × 16 bytes.
const IDT_MAX_SIZE: usize = 256 * 16;
const IDT_ENTRY_SIZE: usize = 16;

/// Number of probe invocations (shared by every IST vector under test).
static INT_HITS: AtomicUsize = AtomicUsize::new(0);

/// #999: valid RSP captured by the deliberately invalid-RSP `int 2` helper.
/// The probe handler copies it back into the CPU-pushed interrupt frame so
/// `iretq` returns to the real call stack instead of the non-canonical value.
#[no_mangle]
static SELFTEST_RECOVER_RSP: AtomicU64 = AtomicU64::new(0);

core::arch::global_asm!(
    ".global selftest_int2_with_bad_rsp",
    "selftest_int2_with_bad_rsp:",
    // rdi = deliberately invalid RSP.  Save the real call stack first so the
    // probe handler can restore it into the saved frame.
    "mov [rip + SELFTEST_RECOVER_RSP], rsp",
    "mov rsp, rdi",
    "int 2",
    ".global selftest_int2_with_bad_rsp_after_int",
    "selftest_int2_with_bad_rsp_after_int:",
    "ret",
);

extern "C" {
    fn selftest_int2_with_bad_rsp(bad_rsp: u64);
}

static NMI_BAD_RSP_HITS: AtomicUsize = AtomicUsize::new(0);
static NMI_BAD_RSP_ENTRY: AtomicU64 = AtomicU64::new(0);
static NMI_BAD_RSP_SAVED: AtomicU64 = AtomicU64::new(0);
static NMI_BAD_RSP_FIXED: AtomicU64 = AtomicU64::new(0);

#[repr(C, align(16))]
struct TestIdt([u8; IDT_MAX_SIZE]);

static mut TEST_IDT: TestIdt = TestIdt([0; IDT_MAX_SIZE]);

/// Returns from the software-raised interrupt; records the delivery.
extern "x86-interrupt" fn ist_probe_handler(_frame: InterruptStackFrame) {
    INT_HITS.fetch_add(1, Ordering::SeqCst);
}

/// #999: probe for the invalid-RSP NMI test.  It records the IST stack RSP it
/// was entered on, verifies the CPU saved the deliberately invalid RSP, and
/// repairs the saved frame before returning so `iretq` is safe.
extern "x86-interrupt" fn nmi_bad_rsp_probe_handler(mut frame: InterruptStackFrame) {
    let entry_rsp: u64;
    unsafe {
        core::arch::asm!(
            "mov {}, rsp",
            out(reg) entry_rsp,
            options(nomem, nostack, preserves_flags),
        );
    }
    let saved_rsp = frame.stack_pointer.as_u64();
    let recover_rsp = SELFTEST_RECOVER_RSP.load(Ordering::Acquire);
    NMI_BAD_RSP_ENTRY.store(entry_rsp, Ordering::Release);
    NMI_BAD_RSP_SAVED.store(saved_rsp, Ordering::Release);
    NMI_BAD_RSP_FIXED.store(recover_rsp, Ordering::Release);
    unsafe {
        frame.as_mut().update(|f| {
            f.stack_pointer = VirtAddr::new(recover_rsp);
        });
    }
    NMI_BAD_RSP_HITS.fetch_add(1, Ordering::SeqCst);
}

/// Restores the original IDTR when the test scope ends, even on early return.
struct IdtGuard {
    saved: DescriptorTablePointer,
}

impl Drop for IdtGuard {
    fn drop(&mut self) {
        unsafe {
            core::arch::asm!("lidt [{}]", in(reg) &self.saved, options(nostack));
        }
    }
}

/// Software IST index the live gate for `vector` currently programs
/// (already converted to the 0-based TSS index).
fn gate_software_ist(vector: usize) -> Result<u16, &'static str> {
    let idtr = sidt();
    let size = idtr.limit as usize + 1;
    if size > IDT_MAX_SIZE || (vector + 1) * IDT_ENTRY_SIZE > size {
        return Err("vector outside the IDT");
    }
    let entry = (idtr.base.as_u64() as *const u8).wrapping_add(vector * IDT_ENTRY_SIZE);
    // Byte 4 holds the hardware IST index in bits 2:0. `set_stack_index`
    // stores software_index + 1 there.
    let hw_ist = unsafe { entry.add(4).read_volatile() } & 0x7;
    if hw_ist == 0 {
        return Err("gate has no IST index");
    }
    Ok((hw_ist - 1) as u16)
}

/// Read the 64-bit handler offset from a live IDT gate.
fn gate_handler_offset(vector: usize) -> Result<u64, &'static str> {
    let idtr = sidt();
    let size = idtr.limit as usize + 1;
    if size > IDT_MAX_SIZE || (vector + 1) * IDT_ENTRY_SIZE > size {
        return Err("vector outside the IDT");
    }
    let entry = (idtr.base.as_u64() as *const u8).wrapping_add(vector * IDT_ENTRY_SIZE);
    let b = unsafe {
        (
            entry.read_volatile(),
            entry.add(1).read_volatile(),
            entry.add(6).read_volatile(),
            entry.add(7).read_volatile(),
            entry.add(8).read_volatile(),
            entry.add(9).read_volatile(),
            entry.add(10).read_volatile(),
            entry.add(11).read_volatile(),
        )
    };
    Ok(u64::from_le_bytes([b.0, b.1, b.2, b.3, b.4, b.5, b.6, b.7]))
}

/// Overwrite only the 64-bit handler offset of a raw IDT gate, preserving
/// selector, IST index and type/attributes.
unsafe fn patch_gate_offset(entry: *mut u8, handler: u64) {
    let b = handler.to_le_bytes();
    // Offset[15:0] → bytes 0..2, offset[31:16] → 6..8, offset[63:32] → 8..12.
    core::ptr::write_volatile(entry, b[0]);
    core::ptr::write_volatile(entry.add(1), b[1]);
    core::ptr::write_volatile(entry.add(6), b[2]);
    core::ptr::write_volatile(entry.add(7), b[3]);
    core::ptr::write_volatile(entry.add(8), b[4]);
    core::ptr::write_volatile(entry.add(9), b[5]);
    core::ptr::write_volatile(entry.add(10), b[6]);
    core::ptr::write_volatile(entry.add(11), b[7]);
}

unsafe fn software_interrupt(vector: usize) {
    match vector {
        2 => core::arch::asm!("int 2", clobber_abi("C")),
        8 => core::arch::asm!("int 8", clobber_abi("C")),
        18 => core::arch::asm!("int 0x12", clobber_abi("C")),
        _ => return,
    }
}

/// Deliver `vector` through a private copy of the live IDT whose gate keeps
/// the real IST index but points at `ist_probe_handler`.
fn exercise_vector(vector: usize) -> Result<(), &'static str> {
    let saved = sidt();
    let size = saved.limit as usize + 1;
    if size > IDT_MAX_SIZE || (vector + 1) * IDT_ENTRY_SIZE > size {
        return Err("vector outside the IDT");
    }
    let dst = unsafe { core::ptr::addr_of_mut!(TEST_IDT.0) as *mut u8 };
    unsafe {
        core::ptr::copy_nonoverlapping(saved.base.as_u64() as *const u8, dst, size);
        patch_gate_offset(
            dst.add(vector * IDT_ENTRY_SIZE),
            ist_probe_handler as *const () as usize as u64,
        );
        let test_idtr = DescriptorTablePointer {
            limit: saved.limit,
            base: VirtAddr::new(dst as u64),
        };
        // The guard restores the original IDTR before this function returns.
        let _guard = IdtGuard { saved };
        core::arch::asm!("lidt [{}]", in(reg) &test_idtr, options(nostack));
        software_interrupt(vector);
    }
    Ok(())
}

/// Run `vector` once and require the probe handler to have run exactly once.
fn expect_delivery(vector: usize, label: &'static str) -> Result<(), &'static str> {
    let before = INT_HITS.load(Ordering::SeqCst);
    exercise_vector(vector)?;
    if INT_HITS.load(Ordering::SeqCst) != before + 1 {
        return Err(label);
    }
    Ok(())
}

/// Deliver `int 2` with RSP set to `bad_rsp` through a private IDT whose #2
/// gate keeps the real NMI IST index but points at `nmi_bad_rsp_probe_handler`.
fn exercise_int2_with_bad_rsp(bad_rsp: u64) -> Result<(), &'static str> {
    let saved = sidt();
    let size = saved.limit as usize + 1;
    if size > IDT_MAX_SIZE || 3 * IDT_ENTRY_SIZE > size {
        return Err("vector 2 outside the IDT");
    }
    let dst = unsafe { core::ptr::addr_of_mut!(TEST_IDT.0) as *mut u8 };
    unsafe {
        core::ptr::copy_nonoverlapping(saved.base.as_u64() as *const u8, dst, size);
        patch_gate_offset(
            dst.add(2 * IDT_ENTRY_SIZE),
            nmi_bad_rsp_probe_handler as *const () as usize as u64,
        );
        let test_idtr = DescriptorTablePointer {
            limit: saved.limit,
            base: VirtAddr::new(dst as u64),
        };
        let _guard = IdtGuard { saved };
        core::arch::asm!("lidt [{}]", in(reg) &test_idtr, options(nostack));
        selftest_int2_with_bad_rsp(bad_rsp);
    }
    Ok(())
}

/// Per-AP #DF IST self-test result (0 = ok, 1 = bad gate, 2 = bad TSS top,
/// 3 = int $8 delivery failed).
static AP_DF_RESULT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Per-AP IST self-test result for the generic NMI/#MC worker.
static AP_IST_RESULT: AtomicU64 = AtomicU64::new(0);

/// Run the dynamic IST gate/TSS/delivery check on the CPU receiving this IPI
/// for vector 2 (NMI), 8 (#DF) or 18 (#MC).
unsafe extern "C" fn ap_ist_worker(arg: u64) {
    let vector = arg as usize;
    let expected = match vector {
        2 => gdt::NMI_IST_INDEX,
        8 => gdt::DOUBLE_FAULT_IST_INDEX,
        18 => gdt::MACHINE_CHECK_IST_INDEX,
        _ => {
            AP_IST_RESULT.store(4, Ordering::Release);
            return;
        }
    };
    let code = match gate_software_ist(vector) {
        Ok(idx) if idx == expected => {
            let top = gdt::ist_stack_top(expected);
            if top == 0 || top % 16 != 0 {
                2
            } else if expect_delivery(vector, "int on AP did not reach probe").is_ok() {
                0
            } else {
                3
            }
        }
        _ => 1,
    };
    AP_IST_RESULT.store(code, Ordering::Release);
}

/// Run the #996 dynamic check on the CPU receiving this IPI call-function.
unsafe extern "C" fn ap_df_ist_worker(_arg: u64) {
    let code = match gate_software_ist(8) {
        Ok(idx) if idx == gdt::DOUBLE_FAULT_IST_INDEX => {
            let top = gdt::ist_stack_top(gdt::DOUBLE_FAULT_IST_INDEX);
            if top == 0 || top % 16 != 0 {
                2u64
            } else if expect_delivery(8, "int $8 on AP did not reach probe").is_ok() {
                0
            } else {
                3
            }
        }
        _ => 1,
    };
    AP_DF_RESULT.store(code, Ordering::Release);
}

struct SchedModeGuard;
impl Drop for SchedModeGuard {
    fn drop(&mut self) {
        crate::scheduler::SCHED_TEST_MODE.store(false, Ordering::Release);
        x86_64::instructions::interrupts::disable();
    }
}

/// Verify gate, TSS stack top and software delivery for `vector` on every
/// online AP, mirroring the #DF-only test above.
fn check_ist_on_all_online_cpus(vector: usize) -> Result<(), &'static str> {
    let online = crate::arch::x64::cpu_local::online_mask();
    let remotes = online & !1u64;
    if remotes == 0 {
        return Ok(());
    }
    crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Release);
    let _mode = SchedModeGuard;
    x86_64::instructions::interrupts::enable();
    let mut bits = remotes;
    while bits != 0 {
        let cpu = bits.trailing_zeros();
        bits &= bits - 1;
        AP_IST_RESULT.store(9, Ordering::Release);
        let target = 1u64 << cpu;
        let expected = crate::arch::x64::ipi::call_function_async_start(
            ap_ist_worker, vector as u64, target,
        )
        .map_err(|_| "call_function_async_start failed")?;
        crate::arch::x64::ipi::call_function_async_wait(expected)
            .map_err(|_| "AP did not ack IST test")?;
        if AP_IST_RESULT.load(Ordering::Acquire) != 0 {
            return Err("AP IST check failed");
        }
    }
    Ok(())
}

pub fn register_tests() {
    // ── #996: #DF gate and TSS entry must reference the same IST slot ──
    test_case!("idt_df_ist_gate_matches_tss", {
        let gate_ist = gate_software_ist(8)?;
        test_eq!(gate_ist, gdt::DOUBLE_FAULT_IST_INDEX);
        let top = gdt::ist_stack_top(gdt::DOUBLE_FAULT_IST_INDEX);
        test_ne!(top, 0);
        test_eq!(top % 16, 0);
        // The live #8 gate must point at the real double-fault handler; the
        // probe test below swaps only the offset on a private copy of the IDT.
        test_eq!(
            gate_handler_offset(8)?,
            super::double_fault_handler as *const () as usize as u64
        );
    });

    // #996 regression: executing `int $8` must switch to the configured IST
    // and return through the probe handler instead of triple-faulting.
    test_case!("idt_int8_uses_df_ist", {
        expect_delivery(8, "int $8 did not reach the probe handler")?;
    });

    // #996: verify the same gate/TSS agreement and `int $8` delivery on every
    // other online CPU (APs have their own TSS/IST stacks).
    test_case!("idt_int8_uses_df_ist_on_all_online_cpus", {
        let online = crate::arch::x64::cpu_local::online_mask();
        let remotes = online & !1u64;
        if remotes != 0 {
            crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Release);
            let _mode = SchedModeGuard;
            x86_64::instructions::interrupts::enable();
            let mut bits = remotes;
            while bits != 0 {
                let cpu = bits.trailing_zeros();
                bits &= bits - 1;
                AP_DF_RESULT.store(9, Ordering::Release);
                let target = 1u64 << cpu;
                let expected = crate::arch::x64::ipi::call_function_async_start(
                    ap_df_ist_worker, 0, target,
                ).map_err(|_| "call_function_async_start failed")?;
                crate::arch::x64::ipi::call_function_async_wait(expected)
                    .map_err(|_| "AP did not ack #DF IST test")?;
                test_eq!(AP_DF_RESULT.load(Ordering::Acquire), 0);
            }
        }
    });

    // ── #999: NMI and #MC gates must also have a live IST stack ──
    test_case!("idt_nmi_ist_gate_matches_tss", {
        let gate_ist = gate_software_ist(2)?;
        test_eq!(gate_ist, gdt::NMI_IST_INDEX);
        let top = gdt::ist_stack_top(gdt::NMI_IST_INDEX);
        test_ne!(top, 0);
        test_eq!(top % 16, 0);
        test_eq!(
            gate_handler_offset(2)?,
            super::nmi_handler as *const () as usize as u64
        );
    });

    test_case!("idt_nmi_delivery_uses_ist", {
        expect_delivery(2, "int $2 did not reach the probe handler")?;
    });

    test_case!("idt_mc_ist_gate_matches_tss", {
        let gate_ist = gate_software_ist(18)?;
        test_eq!(gate_ist, gdt::MACHINE_CHECK_IST_INDEX);
        let top = gdt::ist_stack_top(gdt::MACHINE_CHECK_IST_INDEX);
        test_ne!(top, 0);
        test_eq!(top % 16, 0);
        test_eq!(
            gate_handler_offset(18)?,
            super::machine_check_handler as *const () as usize as u64
        );
    });

    test_case!("idt_mc_delivery_uses_ist", {
        expect_delivery(18, "int $0x12 did not reach the probe handler")?;
    });

    // #999: the same IST gate/TSS/delivery contract on every online AP.
    test_case!("idt_nmi_uses_ist_on_all_online_cpus", {
        check_ist_on_all_online_cpus(2)?;
    });

    test_case!("idt_mc_uses_ist_on_all_online_cpus", {
        check_ist_on_all_online_cpus(18)?;
    });

    // #999: NMI with an unusable RSP must switch to the NMI IST stack, run the
    // handler and return cleanly after the probe repairs the saved frame.
    test_case!("idt_nmi_invalid_rsp_uses_ist_and_returns", {
        let gate_ist = gate_software_ist(2)?;
        test_eq!(gate_ist, gdt::NMI_IST_INDEX);
        let (lo, hi) = gdt::ist_stack_bounds(gdt::NMI_IST_INDEX)
            .ok_or("NMI IST bounds unavailable")?;
        test_true!(hi > lo);
        const BAD_RSP: u64 = 0x0000_8000_0000_0000; // non-canonical
        NMI_BAD_RSP_HITS.store(0, Ordering::SeqCst);
        NMI_BAD_RSP_ENTRY.store(0, Ordering::SeqCst);
        NMI_BAD_RSP_SAVED.store(0, Ordering::SeqCst);
        NMI_BAD_RSP_FIXED.store(0, Ordering::SeqCst);
        exercise_int2_with_bad_rsp(BAD_RSP)?;
        let recover_rsp = SELFTEST_RECOVER_RSP.load(Ordering::Acquire);
        test_ne!(recover_rsp, 0);
        test_ne!(recover_rsp, BAD_RSP);
        test_eq!(NMI_BAD_RSP_HITS.load(Ordering::SeqCst), 1);
        test_eq!(NMI_BAD_RSP_SAVED.load(Ordering::Acquire), BAD_RSP);
        test_eq!(NMI_BAD_RSP_FIXED.load(Ordering::Acquire), recover_rsp);
        let entry_rsp = NMI_BAD_RSP_ENTRY.load(Ordering::Acquire);
        test_true!(entry_rsp >= lo && entry_rsp < hi);
    });

    // ── #999: MCA status registers are readable when CPUID advertises MCA ──
    test_case!("machine_check_status_readable", {
        let banks = crate::crash::machine_check_bank_count();
        test_true!(banks <= 255);
        // Must not #GP: the helper checks CPUID before touching the MSRs.
        let _ = crate::crash::machine_check_global_status();
    });

    // ── #998: #GP diagnostics reach completion with SCHEDULER held ──
    test_case!("gpf_diag_with_scheduler_lock_held_completes", {
        let outer_if = crate::hal::x64::interrupts_enabled();
        let (started_off, ended_off, inside_if_after, panic_locked) =
            crate::hal::without_interrupts(|| {
                let started_off = !crate::hal::x64::interrupts_enabled();
                let sched = crate::scheduler::current_scheduler();
                let _held = sched.lock();
                // The panic path must detect the held lock without blocking.
                let panic_locked = crate::scheduler::try_lock_for_panic().is_none();
                // Same lock-free diagnostics as gpf_handler, lock held.
                crate::raw_serial_println!(
                    "[TEST] #GP diagnostics with SCHEDULER held");
                crate::scheduler::diag::dump_raw();
                crate::scheduler::diag::sys_dump_raw();
                crate::scheduler::diag::frame_dump_raw();
                crate::scheduler::diag::ctx_dump_raw();
                crate::scheduler::diag::rsp_dump_raw();
                crate::scheduler::diag::dr_dump_raw();
                crate::scheduler::diag::kcpu_dump_raw();
                let _ = crate::scheduler::diag::dr_last_seq();
                super::frame_dump();
                super::netd_diag_dump();
                super::final_iretq_dump();
                super::gdt_dump();
                super::decode_gpf_error(0);
                super::timer_diag_dump();
                super::diag::timer::timer_diag_dump_secondary();
                (
                    started_off,
                    !crate::hal::x64::interrupts_enabled(),
                    crate::hal::x64::interrupts_enabled(),
                    panic_locked,
                )
            });
        test_true!(started_off);
        test_true!(ended_off);
        test_false!(inside_if_after);
        test_true!(panic_locked);
        test_eq!(crate::hal::x64::interrupts_enabled(), outer_if);
    });

    // ── #998: GPF diagnostics must not leave IF enabled ──
    test_case!("gpf_diag_preserves_if", {
        let outer_if = crate::hal::x64::interrupts_enabled();
        let (started_off, ended_off, inside_if_after) =
            crate::hal::without_interrupts(|| {
                let started_off = !crate::hal::x64::interrupts_enabled();
                super::frame_dump();
                super::netd_diag_dump();
                super::final_iretq_dump();
                super::gdt_dump();
                super::timer_diag_dump();
                super::diag::timer::timer_diag_dump_secondary();
                (started_off, !crate::hal::x64::interrupts_enabled(),
                 crate::hal::x64::interrupts_enabled())
            });
        test_true!(started_off);
        test_true!(ended_off);
        test_false!(inside_if_after);
        test_eq!(crate::hal::x64::interrupts_enabled(), outer_if);
    });

    // ── #1000: a Ring-0 #GP is never dispatched as a user exception ──
    test_case!("gpf_ring0_user_window_is_not_user", {
        let user_base = crate::arch::x64::paging::USER_BASE;
        // Ring 0 CS + RIP inside the user window: kernel corruption, not user.
        test_false!(gpf_dispatch_is_user(0x08, user_base + 0x1000));
        // Genuine Ring 3 frame.
        test_true!(gpf_dispatch_is_user(0x1B, user_base + 0x1000));
        // Ring 0 CS outside the window also stays kernel.
        test_false!(gpf_dispatch_is_user(0x08, 0xffff_ffff_8000_0000));
    });

    // #1000: explicitly construct/validate a manipulated iretq frame.  Ring-0
    // CS + user-window RIP fails the user-thread audit and stays on the kernel
    // panic path (CS RPL decides), never terminating a user thread.
    test_case!("gpf_manipulated_iretq_frame_stays_kernel", {
        use crate::scheduler::diag::iretq::{
            validate, Frame, IretqBad, KERNEL_CS, USER_CS, USER_SS,
        };
        let ks_base = 0x24b0000u64;
        let ks_top = 0x24b4000u64;
        let frame_addr = ks_base + 0x200;
        let user_rip = crate::arch::x64::paging::USER_BASE + 0x1000;
        // Manipulated iretq frame: Ring-0 CS with RIP inside the user window.
        let manipulated = Frame {
            rip: user_rip,
            cs: KERNEL_CS,
            rflags: 0x202,
            rsp: 0,
            ss: 0,
        };
        // The user-return audit rejects it as a ring-mismatched frame.
        test_eq!(
            validate(frame_addr, ks_base, ks_top, &manipulated, true),
            Some(IretqBad::RingMismatch)
        );
        // #GP dispatch consults CS only, so it must not take the user path.
        test_false!(gpf_dispatch_is_user(manipulated.cs, manipulated.rip));
        // Malformed user frames are rejected by the iretq validator too.
        let bad_kernel_rip = Frame {
            rip: 0xffff_8000_0000_0000,
            cs: USER_CS,
            rflags: 0x202,
            rsp: 0x10_0000,
            ss: USER_SS,
        };
        test_eq!(
            validate(frame_addr, ks_base, ks_top, &bad_kernel_rip, true),
            Some(IretqBad::InvalidRip)
        );
        let bad_user_rsp = Frame {
            rip: 0x0040_1000,
            cs: USER_CS,
            rflags: 0x202,
            rsp: 0x0000_8000_0000_0000,
            ss: USER_SS,
        };
        test_eq!(
            validate(frame_addr, ks_base, ks_top, &bad_user_rsp, true),
            Some(IretqBad::InvalidRsp)
        );
        // A well-formed Ring-3 frame still dispatches as a user exception.
        let good_user = Frame {
            rip: 0x0040_1000,
            cs: USER_CS,
            rflags: 0x202,
            rsp: 0x10_0000,
            ss: USER_SS,
        };
        test_eq!(validate(frame_addr, ks_base, ks_top, &good_user, true), None);
        test_true!(gpf_dispatch_is_user(good_user.cs, good_user.rip));
    });
}
