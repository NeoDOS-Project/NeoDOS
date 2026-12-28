//! Boot-time self-tests for the exception/IST fixes (#996, #998, #999, #1000).
//!
//! The dynamic `int $n` test copies the live IDT into a private table, swaps
//! only the handler offset of the target gate (keeping selector, type and
//! **IST index** untouched) and executes `int $n`.  A returning probe handler
//! records the delivery.  If the gate and the TSS disagree on the IST entry —
//! the #996 bug — the CPU loads a null RSP and triple-faults here, which is
//! exactly the regression this test must catch.

use core::sync::atomic::{AtomicUsize, Ordering};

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

#[repr(C, align(16))]
struct TestIdt([u8; IDT_MAX_SIZE]);

static mut TEST_IDT: TestIdt = TestIdt([0; IDT_MAX_SIZE]);

/// Returns from the software-raised interrupt; records the delivery.
extern "x86-interrupt" fn ist_probe_handler(_frame: InterruptStackFrame) {
    INT_HITS.fetch_add(1, Ordering::SeqCst);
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
            ist_probe_handler as usize as u64,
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

/// Per-AP #DF IST self-test result (0 = ok, 1 = bad gate, 2 = bad TSS top,
/// 3 = int $8 delivery failed).
static AP_DF_RESULT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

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
            super::double_fault_handler as usize as u64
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
    });

    test_case!("idt_mc_delivery_uses_ist", {
        expect_delivery(18, "int $0x12 did not reach the probe handler")?;
    });

    // ── #999: MCA status registers are readable when CPUID advertises MCA ──
    test_case!("machine_check_status_readable", {
        let banks = crate::crash::machine_check_bank_count();
        test_true!(banks <= 255);
        // Must not #GP: the helper checks CPUID before touching the MSRs.
        let _ = crate::crash::machine_check_global_status();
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
}
