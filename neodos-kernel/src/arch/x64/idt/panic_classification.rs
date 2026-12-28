use core::fmt;
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

// ── Global classification store ─────────────────────────────────────
// Written by exception handlers before calling panic!(),
// read by the #[panic_handler] to enrich the crash dump.

static PANIC_CLASS: AtomicU8 = AtomicU8::new(0); // PanicClass::Unspecified

/// Exclusive owner token for the panic path. 0 = no panic in progress.
static PANIC_OWNER: AtomicU64 = AtomicU64::new(0);

/// Claim the single panic dump slot. Returns true for the first caller only;
/// re-entrant/concurrent panics must print a short raw notice and halt rather
/// than recurse through the full dump or contend on locks.
pub fn claim_panic_owner(owner_hint: u64) -> bool {
    let token = if owner_hint == 0 { 1 } else { owner_hint };
    PANIC_OWNER
        .compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

pub fn panic_owner() -> u64 {
    PANIC_OWNER.load(Ordering::Acquire)
}

#[doc(hidden)]
pub fn reset_panic_owner_for_test() {
    PANIC_OWNER.store(0, Ordering::Release);
}

#[doc(hidden)]
pub fn reset_panic_class_for_test() {
    PANIC_CLASS.store(0, Ordering::Release);
}

#[inline]
pub fn set_panic_class(class: PanicClass) {
    PANIC_CLASS.store(class as u8, Ordering::SeqCst);
}

#[inline]
pub fn current_panic_class() -> PanicClass {
    match PANIC_CLASS.load(Ordering::Relaxed) {
        1 => PanicClass::Gpf,
        2 => PanicClass::PageFault,
        3 => PanicClass::DoubleFault,
        4 => PanicClass::StackCorruption,
        5 => PanicClass::InvalidIretq,
        6 => PanicClass::IrqReentrancy,
        7 => PanicClass::AbiMismatch,
        8 => PanicClass::PageTableCorruption,
        9 => PanicClass::InvalidContextSwitch,
        10 => PanicClass::SchedPanic,
        11 => PanicClass::MemoryCorruption,
        12 => PanicClass::UnknownCpuException,
        13 => PanicClass::AssertionFailed,
        _ => PanicClass::Unspecified,
    }
}

// ── Macro to panic with a classification ────────────────────────────

#[macro_export]
macro_rules! panic_with_class {
    ($class:expr, $($arg:tt)*) => {{
        $crate::panic_classification::set_panic_class($class);
        panic!($($arg)*);
    }};
}

// ── Forensic dump ───────────────────────────────────────────────────
// Dumps trace buffer + scheduler state to serial.  Called from the
// panic handler after disabling interrupts.

pub fn dump_forensic_info() {
    // Raw, lock-free serial writer: the panic may have interrupted a holder of
    // SERIAL1, and no heap allocation is allowed on this path.
    use core::fmt::Write;
    let mut w = crate::arch::x64::serial::RawSerialWriter;
    let _ = writeln!(w, "\n--- Trace buffer (last {} entries) ---", crate::trace::TRACE_DUMP_COUNT);
    crate::trace::TRACE.dump(crate::trace::TRACE_DUMP_COUNT, &mut w);

    let _ = writeln!(w, "--- Scheduler state ---");
    let ticks = crate::hal::get_ticks();
    let _ = writeln!(w, "  Timer ticks: {}", ticks);
    if let Some(sched) = crate::scheduler::try_lock_for_panic() {
        let _ = writeln!(w, "  Current TID: {}  Next TID: {}  Next PID: {}", sched.current_tid, sched.next_tid, sched.next_pid);
        for (i, t) in sched.kthreads.iter().enumerate() {
            if let Some(k) = t {
                let ptr = &**k as *const crate::scheduler::Kthread as u64;
                if !crate::arch::x64::paging::kernel_identity_range_mapped(
                    ptr, core::mem::size_of::<crate::scheduler::Kthread>() as u64,
                ) {
                    let _ = writeln!(w, "  [{}] <invalid Kthread pointer 0x{:x}>", i, ptr);
                    continue;
                }
                let _ = writeln!(w, "  [{}] TID={} PID={} state={:?} cpu={} rsp=0x{:x} ks_top=0x{:x} ks_size={} idle={} ticks={} name={}",
                    i, k.tid, k.pid, k.state, k.cpu, k.rsp, k.kernel_stack_top, k.kernel_stack_size, k.is_idle, k.cpu_ticks, k.name());
            }
        }
        // #476: two live (non-Terminated) threads must never share a kernel
        // stack. A match means a stack was freed/reused while still owned
        // (kernel-stack UAF), which produces wild RIPs on a later dispatch.
        for (i, a_opt) in sched.kthreads.iter().enumerate() {
            let Some(a) = a_opt else { continue };
            let aptr = &**a as *const crate::scheduler::Kthread as u64;
            if !crate::arch::x64::paging::kernel_identity_range_mapped(
                aptr, core::mem::size_of::<crate::scheduler::Kthread>() as u64,
            ) { continue; }
            if a.state == crate::scheduler::ThreadState::Terminated { continue; }
            for (j, b_opt) in sched.kthreads.iter().enumerate().skip(i + 1) {
                let Some(b) = b_opt else { continue };
                let bptr = &**b as *const crate::scheduler::Kthread as u64;
                if !crate::arch::x64::paging::kernel_identity_range_mapped(
                    bptr, core::mem::size_of::<crate::scheduler::Kthread>() as u64,
                ) { continue; }
                if b.state == crate::scheduler::ThreadState::Terminated { continue; }
                if a.kernel_stack_top != 0 && a.kernel_stack_top == b.kernel_stack_top {
                    let _ = writeln!(w, "  [DUP_KSTOP] tid={} pid={} <-> tid={} pid={} ks_top=0x{:x}",
                        a.tid, a.pid, b.tid, b.pid, a.kernel_stack_top);
                }
            }
        }
    } else {
        let _ = writeln!(w, "  (scheduler lock contended)");
    }

    // #476: per-CPU KPRCB identity + live rsp/ks_top of the current thread.
    // The global scheduler dump above can disagree with the per-CPU view
    // (a CPU may still execute on a thread whose pid is no longer current);
    // both are needed to reason about kernel-stack ownership.
    let _ = writeln!(w, "--- KPRCB per CPU ---");
    for cpu in 0..crate::arch::x64::cpu_local::MAX_CPUS {
        let kprcb = unsafe { crate::arch::x64::cpu_local::KPRCB_PAGES[cpu] };
        if kprcb == 0
            || kprcb & 0xFFF != 0
            || !crate::arch::x64::paging::kernel_identity_range_mapped(kprcb, 0x1000)
        {
            continue;
        }
        let cur = crate::arch::x64::paging::safe_read_u64(
            kprcb + crate::arch::x64::cpu_local::OFFSET_CURRENT_THREAD as u64).unwrap_or(0);
        let pid = crate::arch::x64::paging::safe_read_u32(
            kprcb + crate::arch::x64::cpu_local::OFFSET_CURRENT_PID as u64).unwrap_or(0);
        let idle = crate::arch::x64::paging::safe_read_u8(
            kprcb + crate::arch::x64::cpu_local::OFFSET_IDLE as u64).unwrap_or(0);
        let valid_cur = cur != 0
            && crate::arch::x64::paging::kernel_identity_range_mapped(
                cur, core::mem::size_of::<crate::scheduler::Kthread>() as u64);
        let (tid, rsp, ks_top) = if valid_cur {
            (
                crate::arch::x64::paging::safe_read_u32(
                    cur + core::mem::offset_of!(crate::scheduler::Kthread, tid) as u64).unwrap_or(0),
                crate::arch::x64::paging::safe_read_u64(
                    cur + core::mem::offset_of!(crate::scheduler::Kthread, rsp) as u64).unwrap_or(0),
                crate::arch::x64::paging::safe_read_u64(
                    cur + core::mem::offset_of!(crate::scheduler::Kthread, kernel_stack_top) as u64).unwrap_or(0),
            )
        } else {
            (0u32, 0u64, 0u64)
        };
        let _ = writeln!(w, "  cpu={} kprcb=0x{:x} cur=0x{:x} tid={} pid={} rsp=0x{:x} ks_top=0x{:x} idle={}",
            cpu, kprcb, cur, tid, pid, rsp, ks_top, idle);
    }

    let _ = writeln!(w, "--- End forensic dump ---");
}

// ── Panic classification ────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PanicClass {
    /// Unclassified panic — no matching pattern found.
    Unspecified = 0,
    /// General protection fault — check error code + RIP for sub-classification.
    Gpf = 1,
    /// Page fault — check error code for cause (protection violation, non-present).
    PageFault = 2,
    /// Double fault — exception during exception handling (likely stack or TSS issue).
    DoubleFault = 3,
    /// Stack overflow or misaligned RSP detected.
    StackCorruption = 4,
    /// IRETQ with wrong stack frame layout (e.g., Ring0→Ring0 IRETQ).
    InvalidIretq = 5,
    /// Interrupt handler entered while another IRQ was active.
    IrqReentrancy = 6,
    /// ABI version mismatch between kernel and module/bootloader.
    AbiMismatch = 7,
    /// Page table entry or mapping corrupted.
    PageTableCorruption = 8,
    /// Context switch attempted from illegal scheduler state.
    InvalidContextSwitch = 9,
    /// Scheduler state machine violation.
    SchedPanic = 10,
    /// Heap allocator metadata corruption.
    MemoryCorruption = 11,
    /// Reserved CPU exception (vector 0–19, DPL=0).
    UnknownCpuException = 12,
    /// Explicit assertion failure.
    AssertionFailed = 13,
}

impl PanicClass {
    pub fn to_str(&self) -> &'static str {
        match self {
            PanicClass::Unspecified => "UNSPECIFIED",
            PanicClass::Gpf => "GPF",
            PanicClass::PageFault => "PAGE_FAULT",
            PanicClass::DoubleFault => "DOUBLE_FAULT",
            PanicClass::StackCorruption => "STACK_CORRUPTION",
            PanicClass::InvalidIretq => "INVALID_IRETQ",
            PanicClass::IrqReentrancy => "IRQ_REENTRANCY",
            PanicClass::AbiMismatch => "ABI_MISMATCH",
            PanicClass::PageTableCorruption => "PAGE_TABLE_CORRUPTION",
            PanicClass::InvalidContextSwitch => "INVALID_CONTEXT_SWITCH",
            PanicClass::SchedPanic => "SCHED_PANIC",
            PanicClass::MemoryCorruption => "MEMORY_CORRUPTION",
            PanicClass::UnknownCpuException => "UNKNOWN_CPU_EXCEPTION",
            PanicClass::AssertionFailed => "ASSERTION_FAILED",
        }
    }
}

/// Location of known architectural failure points.
/// Used to match a crash RIP against known dangerous patterns.
#[repr(C)]
pub struct PanicSignature {
    pub rip_lower: u64,
    pub rip_upper: u64,
    pub classification: PanicClass,
    pub description: &'static str,
}

// ── Classification engine ───────────────────────────────────────────

/// Classify a panic based on RIP, exception vector, and error code.
///
/// Architecture-level classification must not guess from broad hard-coded RIP
/// ranges (the old `0x4000000..0x4010000` range misclassified every kernel
/// fault as `InvalidIretq`); the exception vector/error code is authoritative.
/// `rip` — instruction pointer at panic,
/// `vector` — CPU exception vector (0..31) or 0 if not an exception.
/// `error_code` — CPU error code, if any.
/// `is_double_fault` — true if this is a double-fault handler entry.
pub fn classify(rip: u64, vector: u8, error_code: u64, is_double_fault: bool) -> PanicClass {
    if is_double_fault {
        return PanicClass::DoubleFault;
    }

    let _ = rip;
    // Classify by exception vector
    match vector {
        0x0D => {
            // GPF — check if IRETQ instruction
            if error_code == 0x15c {
                PanicClass::InvalidIretq
            } else {
                PanicClass::Gpf
            }
        }
        0x0E => {
            // Page fault — check error code
            let pf_cause = error_code;
            if pf_cause & 0x01 == 0 {
                // Non-present page
                PanicClass::PageFault
            } else {
                // Protection violation
                PanicClass::PageTableCorruption
            }
        }
        0x08 => PanicClass::DoubleFault,
        v if v < 0x20 => PanicClass::UnknownCpuException,
        _ => PanicClass::Unspecified,
    }
}

impl fmt::Display for PanicClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_str())
    }
}
