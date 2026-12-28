//! Inter-Processor Interrupt (IPI) infrastructure.
//!
//! Provides IPI delivery, TLB shootdown, and cross-CPU function call
//! mechanisms for SMP coherence.
//!
//! # IPI Vectors
//!
//! | Vector | Name                | Purpose                          |
//! |--------|---------------------|----------------------------------|
//! | 0xF0   | IPI_RESCHEDULE      | Wake a remote CPU's scheduler    |
//! | 0xF1   | IPI_TLB_SHOOTDOWN   | Invalidate TLB entries           |
//! | 0xF2   | IPI_CALL_FUNCTION   | Execute function on remote CPU   |

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use crate::arch::x64::cpu_local;
use crate::arch::x64::msr;

// ── Constants ────────────────────────────────────────────────────────────

/// ICR (Interrupt Command Register) offsets from LAPIC base.
const ICR_LOW: u64 = 0x0300;
const ICR_HIGH: u64 = 0x0310;

/// Delivery status bit in ICR low dword.
const ICR_DELIVERY_STATUS: u32 = 1 << 12;

/// Delivery mode: Fixed (000).
const ICR_DEST_FIXED: u32 = 0 << 8;

/// Destination shorthand: all excluding self.
const ICR_SHORTHAND_ALL_EXCL_SELF: u32 = 3 << 18;

/// Trigger mode: edge.
const ICR_TRIGGER_EDGE: u32 = 0 << 15;

/// Level: assert.
const ICR_LEVEL_ASSERT: u32 = 1 << 14;

/// Maximum number of CPUs for TLB shootdown tracking.
const MAX_CPUS: usize = cpu_local::MAX_CPUS;

// ── IPI Vector constants ────────────────────────────────────────────────

/// IPI vector for per-CPU reschedule notification.
pub const IPI_RESCHEDULE: u8 = 0xF0;

/// IPI vector for TLB shootdown.
pub const IPI_TLB_SHOOTDOWN: u8 = 0xF1;

/// IPI vector for generic cross-CPU function call.
pub const IPI_CALL_FUNCTION: u8 = 0xF2;

// ── TLB Shootdown state ─────────────────────────────────────────────────

/// Per-sender TLB shootdown payload.  Each CPU owns one slot, so concurrent
/// shootdowns from different CPUs never overwrite each other's range or ACK
/// state.  The receiver processes every active slot that targets it.
#[repr(C)]
pub struct TlbShootdownPayload {
    /// Start address (inclusive, page-aligned).
    pub start: AtomicU64,
    /// End address (exclusive, page-aligned).
    pub end: AtomicU64,
    /// Bitmask of CPUs that must ACK (0 = slot inactive).
    pub target_mask: AtomicU64,
    /// Seqlock generation: odd while the sender updates start/end, even when
    /// the range is stable.  A receiver only acknowledges the even generation
    /// whose range it loaded and flushed.
    pub seq: AtomicU64,
    /// Highest acknowledged generation per target CPU (monotonic).
    pub ack_seq: [AtomicU64; MAX_CPUS],
}

impl TlbShootdownPayload {
    const fn new() -> Self {
        Self {
            start: AtomicU64::new(0),
            end: AtomicU64::new(0),
            target_mask: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            ack_seq: [const { AtomicU64::new(0) }; MAX_CPUS],
        }
    }
}

static TLB_SHOOTDOWN: [TlbShootdownPayload; MAX_CPUS] =
    [const { TlbShootdownPayload::new() }; MAX_CPUS];

// ── Call Function state ──────────────────────────────────────────────────

type CallFunctionCb = unsafe extern "C" fn(u64);

/// Shared call-function payload.
#[repr(C)]
pub struct CallFunctionPayload {
    /// Function pointer to execute on remote CPUs.
    pub func: AtomicU64,
    /// Opaque argument passed to the function.
    pub arg: u64,
    /// Bitmask of CPUs that must ACK.
    pub target_mask: u64,
    /// Number of CPUs that have ACKed.
    pub ack_count: AtomicU8,
    /// Set to 1 when all ACKs received.
    pub done: AtomicBool,
}

static CALL_FUNCTION: CallFunctionPayload = CallFunctionPayload {
    func: AtomicU64::new(0),
    arg: 0,
    target_mask: 0,
    ack_count: AtomicU8::new(0),
    done: AtomicBool::new(false),
};

// ── LAPIC ICR access ────────────────────────────────────────────────────

/// Get the LAPIC MMIO base address.
#[inline]
fn lapic_base() -> u64 {
    msr::read_apic_base_msr() & !0xFFF
}

/// Write a 64-bit value to the LAPIC ICR (Interrupt Command Register).
///
/// # Safety
/// LAPIC MMIO must be mapped and accessible.
unsafe fn lapic_write_icr(val: u64) {
    let base = lapic_base();
    if base == 0 { return; }

    let icr_high = (base + ICR_HIGH) as usize;
    let icr_low = (base + ICR_LOW) as usize;

    // Write high dword (destination APIC ID) first
    crate::hal::mmio::write32(icr_high, (val >> 32) as u32);

    // Wait for delivery status to clear before writing low dword
    loop {
        let status = crate::hal::mmio::read32(icr_low);
        if (status & ICR_DELIVERY_STATUS) == 0 { break; }
        crate::hal::raw::raw_pause();
    }

    // Write low dword (vector + delivery mode)
    crate::hal::mmio::write32(icr_low, val as u32);
}

// ── IPI sending ──────────────────────────────────────────────────────────

/// Send an IPI to a specific CPU by APIC ID.
///
/// # Safety
/// The APIC ID must be valid and the IPI vector must have a registered handler.
pub unsafe fn send_ipi(dest_apic_id: u32, vector: u8) {
    // ICR[63:56] is the destination APIC ID; lapic_write_icr writes the high
    // dword to ICR_HIGH (0x310), whose bits 31:24 are the destination field.
    lapic_write_icr(
        ((dest_apic_id as u64) << 56)
        | (vector as u64)
        | ICR_DEST_FIXED as u64
        | ICR_TRIGGER_EDGE as u64
        | ICR_LEVEL_ASSERT as u64
    );
}

/// Send an IPI to all CPUs (including self).
pub unsafe fn send_ipi_all(vector: u8) {
    lapic_write_icr(
        (3u64 << 18) // shorthand: all including self
        | (vector as u64)
        | ICR_DEST_FIXED as u64
        | ICR_TRIGGER_EDGE as u64
        | ICR_LEVEL_ASSERT as u64
    );
}

/// Send an IPI to all CPUs excluding self.
pub unsafe fn send_ipi_all_excl_self(vector: u8) {
    lapic_write_icr(
        (ICR_SHORTHAND_ALL_EXCL_SELF as u64)
        | (vector as u64)
        | ICR_DEST_FIXED as u64
        | ICR_TRIGGER_EDGE as u64
        | ICR_LEVEL_ASSERT as u64
    );
}

/// Send an IPI to a bitmask of CPUs (by logical cpu_id).
/// Only operational CPUs from `ONLINE_MASK` receive IPIs; offline/absent APs
/// are ignored instead of being treated as a contiguous range (#950).
pub unsafe fn send_ipi_mask(mask: u64, vector: u8) {
    let mut targets = mask & cpu_local::online_mask();
    while targets != 0 {
        let cpu = targets.trailing_zeros() as usize;
        targets &= targets - 1;
        if cpu >= cpu_local::MAX_CPUS {
            continue;
        }
        if let Some(kprcb) = cpu_local::kprcb_page(cpu) {
            let apic_id = core::ptr::read_volatile(
                (kprcb + 4) as *const u32 // apic_id at offset 0x004
            );
            send_ipi(apic_id, vector);
        }
    }
}

// ── TLB Shootdown ────────────────────────────────────────────────────────

/// Perform a synchronous TLB shootdown for a virtual address range.
///
/// Sends `IPI_TLB_SHOOTDOWN` to all CPUs that might have the page cached.
/// Blocks until all target CPUs acknowledge the invalidation.
///
/// # Arguments
/// * `start` — Start address (inclusive, page-aligned)
/// * `end` — End address (exclusive, page-aligned)
/// * `target_mask` — Bitmask of CPUs to invalidate (excluding self is automatic)
///
/// # Returns
/// `Ok(())` if all CPUs acknowledged, `Err(())` on timeout.
pub fn tlb_shootdown(start: u64, end: u64, target_mask: u64) -> Result<(), ()> {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;
    if my_cpu >= MAX_CPUS {
        return Err(());
    }

    // Local invalidation always runs: a caller may ask for a shootdown on a
    // single-CPU system or after excluding itself.
    for page in (start..end).step_by(4096) {
        crate::hal::flush_tlb(page);
    }

    // Build target mask from the online bitmap, excluding self.  Offline or
    // never-initialized logical IDs must never wait for an ACK that cannot
    // arrive.
    let effective_mask = target_mask & cpu_local::online_mask() & !(1u64 << my_cpu);
    if effective_mask == 0 || start >= end {
        return Ok(()); // Local invalidation already ran above
    }

    let slot = &TLB_SHOOTDOWN[my_cpu];
    // Seqlock update: odd generation while start/end are in flux, then an even
    // generation published before target_mask/IPI.  Late ACKs from an older
    // generation carry their old sequence and can never satisfy this one.
    let writing = slot.seq.load(Ordering::Relaxed).wrapping_add(1) | 1;
    slot.target_mask.store(0, Ordering::Release);
    slot.seq.store(writing, Ordering::Release);
    slot.start.store(start, Ordering::Relaxed);
    slot.end.store(end, Ordering::Relaxed);
    let seq = writing.wrapping_add(1) & !1;
    slot.seq.store(seq, Ordering::Release);
    slot.target_mask.store(effective_mask, Ordering::Release);
    core::sync::atomic::compiler_fence(Ordering::SeqCst);

    // Send IPI to all target CPUs
    unsafe { send_ipi_mask(effective_mask, IPI_TLB_SHOOTDOWN); }

    // Wait for per-CPU ACKs of this exact generation with timeout.
    // Never force IF=1 here: callers may hold non-IRQ-safe locks such as the
    // scheduler or USER_MEMORY_LOCK, and enabling the timer could deadlock
    // (timer handler takes SCHEDULER). Instead, service pending inbound
    // shootdowns locally while spinning so concurrent shootdowns with IF=0
    // acknowledge each other without re-enabling interrupts.
    let mut attempts = 0u32;
    const MAX_ATTEMPTS: u32 = 20_000_000;
    let mut result = Err(());
    loop {
        service_inbound_tlb_shootdowns();
        let mut remaining = effective_mask;
        let mut all_acked = true;
        while remaining != 0 {
            let cpu = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            if cpu >= MAX_CPUS || slot.ack_seq[cpu].load(Ordering::Acquire) < seq {
                all_acked = false;
                break;
            }
        }
        if all_acked {
            result = Ok(());
            break;
        }
        unsafe { crate::hal::raw::raw_pause(); }
        attempts += 1;
        if attempts >= MAX_ATTEMPTS {
            // Do not silently pretend the range was invalidated.  The slot is
            // deactivated so a later request can use it; the caller must defer
            // frame reclamation until a future successful shootdown.
            let mut acked = 0u64;
            for cpu in 0..MAX_CPUS {
                if slot.ack_seq[cpu].load(Ordering::Acquire) >= seq {
                    acked |= 1u64 << cpu;
                }
            }
            kwarn!(crate::log::LogSubsys::Memory,
                "TLB shootdown timeout seq={} start=0x{:x} end=0x{:x} targets=0x{:x} acked=0x{:x}",
                seq, start, end, effective_mask, acked);
            result = Err(());
            break;
        }
    }
    slot.target_mask.store(0, Ordering::Release);
    result
}

/// Handle IPI_TLB_SHOOTDOWN on the receiving CPU.
///
/// Called from the IDT handler for vector 0xF1.  Processes every active sender
/// slot addressed to this CPU, invalidates its range and sets this CPU's ACK
/// bit.  No global lock is needed, so two concurrent shootdowns cannot deadlock
/// even when both senders have interrupts disabled while waiting for ACKs.
#[no_mangle]
pub extern "C" fn ipi_tlb_shootdown_handler_impl() {
    service_inbound_tlb_shootdowns();
}

/// Process every active shootdown slot addressed to the current CPU. Used
/// both from the IPI handler and inline while a sender with IF=0 waits for
/// ACKs, so shootdowns never require temporarily enabling interrupts.
fn service_inbound_tlb_shootdowns() {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;
    if my_cpu >= MAX_CPUS {
        return;
    }
    let my_bit = 1u64 << my_cpu;

    for slot in TLB_SHOOTDOWN.iter() {
        // Retry a few times if the sender is updating the seqlock or advances
        // to a newer generation while we flush; the pending IPI for the newer
        // generation is delivered after this handler returns if we run out.
        for _ in 0..4 {
            let targets = slot.target_mask.load(Ordering::Acquire);
            if targets & my_bit == 0 {
                break;
            }
            let seq = slot.seq.load(Ordering::Acquire);
            if seq == 0 || seq & 1 != 0 {
                continue;
            }
            if slot.ack_seq[my_cpu].load(Ordering::Acquire) >= seq {
                break;
            }
            let start = slot.start.load(Ordering::Acquire);
            let end = slot.end.load(Ordering::Acquire);
            if slot.seq.load(Ordering::Acquire) != seq {
                continue;
            }
            if start < end {
                for page in (start..end).step_by(4096) {
                    crate::hal::flush_tlb(page);
                }
            }
            // ACK only the generation whose range was read and flushed.  A
            // late ACK for an older generation never satisfies a newer seq.
            slot.ack_seq[my_cpu].fetch_max(seq, Ordering::SeqCst);
            if slot.seq.load(Ordering::Acquire) == seq {
                break;
            }
        }
    }
}

// ── Call Function ─────────────────────────────────────────────────────────

/// Execute a function on all specified CPUs synchronously.
///
/// # Arguments
/// * `func` — Function to execute (must be safe to call on any CPU)
/// * `arg` — Opaque argument
/// * `target_mask` — Bitmask of CPUs (excluding self is automatic)
///
/// # Returns
/// `Ok(())` if all CPUs acknowledged, `Err(())` on timeout.
pub fn call_function_all(func: CallFunctionCb, arg: u64, target_mask: u64) -> Result<(), ()> {
    let expected = call_function_async_start(func, arg, target_mask)?;
    call_function_async_wait(expected)
}

/// Publish a call-function request and send the IPI without waiting for ACKs.
/// Returns the expected ACK count (0 when only the caller was targeted).
/// Only one call-function request may be outstanding at a time.
#[doc(hidden)]
pub fn call_function_async_start(
    func: CallFunctionCb,
    arg: u64,
    target_mask: u64,
) -> Result<u8, ()> {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;

    let effective_mask = target_mask & cpu_local::online_mask() & !(1u64 << my_cpu);
    if effective_mask == 0 {
        return Ok(0);
    }

    // Write payload
    {
        let payload = &CALL_FUNCTION as *const CallFunctionPayload as *mut CallFunctionPayload;
        unsafe {
            (*payload).func.store(func as usize as u64, Ordering::SeqCst);
            (*payload).arg = arg;
            (*payload).target_mask = effective_mask;
            (*payload).ack_count.store(0, Ordering::SeqCst);
            (*payload).done.store(false, Ordering::SeqCst);
            core::sync::atomic::compiler_fence(Ordering::SeqCst);
        }
    }

    let expected_acks = effective_mask.count_ones() as u8;

    // Send IPI
    unsafe { send_ipi_mask(effective_mask, IPI_CALL_FUNCTION); }
    Ok(expected_acks)
}

/// Wait for the ACKs of a previously started call-function request.
#[doc(hidden)]
pub fn call_function_async_wait(expected_acks: u8) -> Result<(), ()> {
    if expected_acks == 0 {
        return Ok(());
    }
    // Wait for ACKs with a TSC-based deadline: the remote callback may perform
    // real work (e.g. registry authorization stress), so a fixed short spin
    // budget is not a valid timeout.
    let start_tsc = unsafe { crate::hal::raw::raw_read_tsc() };
    // Generous deadline: the remote callback may do serialized registry work
    // and diagnostic serial output on slow/emulated CPUs.
    const TIMEOUT_CYCLES: u64 = 30_000_000_000;
    // Never forcibly enable interrupts: preserve the caller's IF/IRQL state
    // (callers may hold SCHEDULER/USER_MEMORY_LOCK). If IF is disabled, an
    // inbound CALL_FUNCTION IPI remains pending and this bounded wait times out
    // with Err instead of creating an IRQ/lock inversion.
    let result = loop {
        // A remote callback may itself perform a TLB shootdown that targets
        // this CPU while the caller is waiting with IF=0. Service inbound
        // shootdowns inline so such callbacks cannot deadlock.
        service_inbound_tlb_shootdowns();
        let acked = CALL_FUNCTION.ack_count.load(Ordering::SeqCst);
        if acked >= expected_acks {
            break Ok(());
        }
        unsafe { crate::hal::raw::raw_pause(); }
        if unsafe { crate::hal::raw::raw_read_tsc() }.wrapping_sub(start_tsc) >= TIMEOUT_CYCLES {
            break Err(());
        }
    };
    result
}

/// Handle IPI_CALL_FUNCTION on the receiving CPU.
///
/// Called from the IDT handler for vector 0xF2.
#[no_mangle]
pub extern "C" fn ipi_call_function_handler_impl() {
    let func_addr = CALL_FUNCTION.func.load(Ordering::SeqCst);
    let arg = CALL_FUNCTION.arg;

    if func_addr != 0 {
        let func: CallFunctionCb = unsafe { core::mem::transmute(func_addr) };
        unsafe { func(arg); }
    }

    // Signal ACK
    CALL_FUNCTION.ack_count.fetch_add(1, Ordering::SeqCst);
}

// ── Init ─────────────────────────────────────────────────────────────────

/// Initialize the IPI subsystem. Called during boot after APIC is configured.
pub fn init() {
    kinfo!(crate::log::LogSubsys::Interrupts, "Initializing IPI subsystem");
    kinfo!(crate::log::LogSubsys::Interrupts, "Vectors: RESCHEDULE=0x{:X} TLB_SHOOTDOWN=0x{:X} CALL_FUNCTION=0x{:X}",
                           IPI_RESCHEDULE, IPI_TLB_SHOOTDOWN, IPI_CALL_FUNCTION);
    kinfo!(crate::log::LogSubsys::Interrupts, "Ready");
}

// ── Tests ────────────────────────────────────────────────────────────────

pub fn register_ipi_tests() {
    crate::testing::register("ipi_constants", || {
        crate::test_eq!(IPI_RESCHEDULE, 0xF0u8);
        crate::test_eq!(IPI_TLB_SHOOTDOWN, 0xF1u8);
        crate::test_eq!(IPI_CALL_FUNCTION, 0xF2u8);
        Ok(())
    });

    crate::testing::register("ipi_tlb_shootdown_struct", || {
        // Verify TLB shootdown payload layout
        crate::test_true!(core::mem::size_of::<TlbShootdownPayload>() > 0);
        Ok(())
    });

    crate::testing::register("ipi_call_function_struct", || {
        // Verify call function payload layout
        crate::test_true!(core::mem::size_of::<CallFunctionPayload>() > 0);
        Ok(())
    });

    crate::testing::register("ipi_tlb_shootdown_local_only", || {
        // On single-CPU (BSP only), shootdown with no targets should succeed trivially
        let result = tlb_shootdown(0x1000, 0x2000, 0);
        crate::test_true!(result.is_ok());
        Ok(())
    });

    crate::testing::register("ipi_call_function_no_targets", || {
        // Call function with no targets (mask=0) should succeed trivially
        unsafe extern "C" fn noop(_arg: u64) {}
        let result = call_function_all(noop, 0, 0);
        crate::test_true!(result.is_ok());
        Ok(())
    });

    crate::testing::register("ipi_tlb_shootdown_preserves_caller_if", || {
        use core::sync::atomic::AtomicU64;
        static REMOTE_MASK: AtomicU64 = AtomicU64::new(0);
        static REMOTE_OK: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn remote_shootdown_worker(_arg: u64) {
            let mask = REMOTE_MASK.load(Ordering::Acquire);
            let ok = tlb_shootdown(0x1000, 0x2000, mask).is_ok();
            REMOTE_OK.store(if ok { 1 } else { 0 }, Ordering::Release);
        }

        let before = unsafe { crate::hal::raw::raw_read_rflags() } & 0x200;
        // IF=0 path: helper must preserve interrupts disabled and restore state.
        let r = crate::hal::without_interrupts(|| tlb_shootdown(0x1000, 0x2000, 0));
        crate::test_true!(r.is_ok());
        crate::test_true!((unsafe { crate::hal::raw::raw_read_rflags() } & 0x200) == 0);
        crate::test_eq!(
            unsafe { crate::hal::raw::raw_read_rflags() } & 0x200,
            if before != 0 { 0x200 } else { 0 }
        );

        // Real remote shootdown with caller IF unchanged (both enabled and
        // disabled), exercising inline inbound servicing without forcing sti.
        let online = crate::arch::x64::cpu_local::online_mask();
        let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
        let remote_mask = online & !(1u64 << my_cpu);
        if remote_mask != 0 {
            let run_remote = |mask: u64| -> bool {
                REMOTE_MASK.store(mask, Ordering::Release);
                REMOTE_OK.store(0, Ordering::Release);
                let expected = match call_function_async_start(remote_shootdown_worker, 0, remote_mask) {
                    Ok(n) => n,
                    Err(()) => return false,
                };
                if call_function_async_wait(expected).is_err() { return false; }
                REMOTE_OK.load(Ordering::Acquire) == 1
            };
            let if_before = unsafe { crate::hal::raw::raw_read_rflags() } & 0x200;
            crate::test_true!(run_remote(online));
            crate::test_eq!(
                unsafe { crate::hal::raw::raw_read_rflags() } & 0x200,
                if_before
            );
            let ok = crate::hal::without_interrupts(|| run_remote(online));
            crate::test_true!(ok);
            crate::test_true!(
                (unsafe { crate::hal::raw::raw_read_rflags() } & 0x200) == 0
            );
        }
        // Restore the exact runner IF state for subsequent tests.
        if before == 0 {
            x86_64::instructions::interrupts::disable();
        } else {
            x86_64::instructions::interrupts::enable();
        }
        crate::test_eq!(unsafe { crate::hal::raw::raw_read_rflags() } & 0x200, before);
        Ok(())
    });

    crate::testing::register("ipi_tlb_shootdown_concurrent_stress", || {
        use core::sync::atomic::Ordering;
        let mask = crate::arch::x64::cpu_local::online_mask();
        let cpus = mask.count_ones() as u64;
        crate::test_true!(cpus >= 1 && cpus <= 16);
        if cpus <= 1 {
            for iter in 0..16u64 {
                let s = 0x1000 + iter * 0x4000;
                crate::test_true!(tlb_shootdown(s, s + 0x3000, mask).is_ok());
            }
            return Ok(());
        }
        let remote_mask = {
            let mut m = mask & !1u64;
            1u64 << m.trailing_zeros()
        };
        let remote_cpu = remote_mask.trailing_zeros() as usize;

        // Real mappings in a process root: one remote CPU has the root
        // installed and reads both VAs (populating its TLB), then the BSP
        // remaps them and two concurrent disjoint shootdowns must invalidate both.
        let root = match crate::arch::x64::paging::create_address_space() {
            Some(r) => r,
            None => return Err("create_address_space failed"),
        };
        let mut pages = [core::ptr::null_mut::<u8>(); 4];
        let mut acquired = 0usize;
        for slot in pages.iter_mut() {
            let p = crate::hal::alloc_page();
            if p.is_null() { break; }
            *slot = p;
            acquired += 1;
        }
        let guard = TlbStressGuard { root, remote_cpu, pages, acquired };

        crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Relaxed);
        x86_64::instructions::interrupts::enable();
        let va_a = crate::arch::x64::paging::MMAP_BASE;
        let va_b = va_a + 0x1000;
        let map_flags = crate::arch::x64::vmm::PTE_WRITABLE | crate::arch::x64::vmm::PTE_USER;
        let map = |va: u64, phys: u64| -> bool {
            crate::arch::x64::vmm::map_user_leaf_in_root(root, va, phys, map_flags).is_ok()
        };

        for iter in 0..32u64 {
            let old_a = 0x1111_0000_0000_0000u64 ^ (iter << 8);
            let new_a = 0x2222_0000_0000_0000u64 ^ (iter << 8);
            let old_b = 0x3333_0000_0000_0000u64 ^ (iter << 8);
            let new_b = 0x4444_0000_0000_0000u64 ^ (iter << 8);
            unsafe {
                core::ptr::write_volatile(pages[0] as *mut u64, old_a);
                core::ptr::write_volatile(pages[1] as *mut u64, new_a);
                core::ptr::write_volatile(pages[2] as *mut u64, old_b);
                core::ptr::write_volatile(pages[3] as *mut u64, new_b);
            }
            if !map(va_a, pages[0] as u64) || !map(va_b, pages[2] as u64) {
                return Err("map old failed");
            }
            // Setup flush: remove any entry left by the previous iteration.
            crate::test_true!(tlb_shootdown(va_a, va_b + 0x1000, mask).is_ok());

            TLB_STRESS_ROOT.store(root, Ordering::Release);
            TLB_STRESS_VA_A.store(va_a, Ordering::Release);
            TLB_STRESS_VA_B.store(va_b, Ordering::Release);
            TLB_STRESS_MASK.store(mask, Ordering::Release);

            // Warm CPU1's TLB and verify it observes the old mappings.
            let expected = call_function_async_start(tlb_stress_read_worker, 0, remote_mask)
                .map_err(|_| "read start failed")?;
            call_function_async_wait(expected).map_err(|_| "read wait timeout")?;
            crate::test_eq!(TLB_STRESS_READ_A.load(Ordering::Acquire), old_a);
            crate::test_eq!(TLB_STRESS_READ_B.load(Ordering::Acquire), old_b);

            // Remap both VAs in the root WITHOUT flushing CPU1's TLB.
            if !map(va_a, pages[1] as u64) || !map(va_b, pages[3] as u64) {
                return Err("map new failed");
            }

            // Concurrent disjoint shootdowns: CPU1 flushes range B while the
            // BSP flushes range A; both target every online CPU.
            TLB_STRESS_READY.store(0, Ordering::Release);
            TLB_STRESS_DONE.store(0, Ordering::Release);
            TLB_STRESS_RESULT.store(0, Ordering::Release);
            TLB_STRESS_GO.store(0, Ordering::Release);
            let expected = call_function_async_start(tlb_stress_worker, 0, remote_mask)
                .map_err(|_| "async start failed")?;
            while TLB_STRESS_READY.load(Ordering::Acquire) == 0 {
                unsafe { crate::hal::raw::raw_pause(); }
            }
            TLB_STRESS_GO.store(1, Ordering::Release);
            crate::test_true!(tlb_shootdown(va_a, va_a + 0x1000, mask).is_ok());
            call_function_async_wait(expected).map_err(|_| "async wait timeout")?;
            crate::test_eq!(TLB_STRESS_DONE.load(Ordering::Acquire), 1);
            crate::test_eq!(TLB_STRESS_RESULT.load(Ordering::Acquire), 1);

            // Both sender slots must carry every target ACK for their latest
            // generation and be deactivated afterwards.
            for (sender, slot) in [
                (0usize, &TLB_SHOOTDOWN[0]),
                (remote_cpu, &TLB_SHOOTDOWN[remote_cpu]),
            ] {
                crate::test_eq!(slot.target_mask.load(Ordering::Acquire), 0);
                let seq = slot.seq.load(Ordering::Acquire);
                crate::test_true!(seq != 0 && (seq & 1) == 0);
                let targets = mask & !(1u64 << sender);
                let mut rem = targets;
                while rem != 0 {
                    let cpu = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    crate::test_true!(slot.ack_seq[cpu].load(Ordering::Acquire) >= seq);
                }
            }

            // CPU1 must now see the new physical pages through both VAs.
            let expected = call_function_async_start(tlb_stress_read_worker, 0, remote_mask)
                .map_err(|_| "verify start failed")?;
            call_function_async_wait(expected).map_err(|_| "verify wait timeout")?;
            crate::test_eq!(TLB_STRESS_READ_A.load(Ordering::Acquire), new_a);
            crate::test_eq!(TLB_STRESS_READ_B.load(Ordering::Acquire), new_b);
        }
        drop(guard);
        Ok(())
    });
}

struct TlbStressGuard {
    root: u64,
    remote_cpu: usize,
    pages: [*mut u8; 4],
    acquired: usize,
}

impl Drop for TlbStressGuard {
    fn drop(&mut self) {
        if self.remote_cpu > 0 && self.root != 0 {
            x86_64::instructions::interrupts::enable();
            let _ = call_function_all(
                tlb_stress_restore_root,
                0,
                1u64 << self.remote_cpu,
            );
        }
        crate::scheduler::SCHED_TEST_MODE.store(false, core::sync::atomic::Ordering::Relaxed);
        x86_64::instructions::interrupts::disable();
        if self.root != 0 {
            let _ = crate::arch::x64::paging::destroy_address_space(self.root);
        }
        for i in 0..self.acquired {
            if !self.pages[i].is_null() {
                crate::hal::free_page(self.pages[i]);
            }
        }
    }
}

unsafe extern "C" fn tlb_stress_restore_root(_arg: u64) {
    let kroot = crate::arch::x64::paging::kernel_pml4();
    if kroot != 0 {
        crate::arch::x64::vmm::install_root(kroot);
    }
}

static TLB_STRESS_ROOT: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_VA_A: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_VA_B: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_READ_A: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_READ_B: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_READY: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_GO: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_DONE: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_RESULT: AtomicU64 = AtomicU64::new(0);
static TLB_STRESS_MASK: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn tlb_stress_read_worker(_arg: u64) {
    let root = TLB_STRESS_ROOT.load(Ordering::Acquire);
    crate::arch::x64::vmm::install_root(root);
    let va_a = TLB_STRESS_VA_A.load(Ordering::Acquire);
    let va_b = TLB_STRESS_VA_B.load(Ordering::Acquire);
    // These test mappings carry PTE_USER; SMAP is enabled on real CPUs/QEMU,
    // so open an explicit STAC/CLAC window for the supervisor read.
    let (a, b) = crate::hal::safe::with_user_access(|| unsafe {
        (
            core::ptr::read_volatile(va_a as *const u64),
            core::ptr::read_volatile(va_b as *const u64),
        )
    });
    TLB_STRESS_READ_A.store(a, Ordering::Release);
    TLB_STRESS_READ_B.store(b, Ordering::Release);
}

unsafe extern "C" fn tlb_stress_worker(_arg: u64) {
    let root = TLB_STRESS_ROOT.load(Ordering::Acquire);
    crate::arch::x64::vmm::install_root(root);
    TLB_STRESS_READY.store(1, Ordering::Release);
    while TLB_STRESS_GO.load(Ordering::Acquire) == 0 {
        crate::hal::raw::raw_pause();
    }
    let va_b = TLB_STRESS_VA_B.load(Ordering::Acquire);
    let r = tlb_shootdown(
        va_b,
        va_b + 0x1000,
        TLB_STRESS_MASK.load(Ordering::Acquire),
    );
    TLB_STRESS_RESULT.store(if r.is_ok() { 1 } else { 0 }, Ordering::Release);
    TLB_STRESS_DONE.store(1, Ordering::Release);
}
