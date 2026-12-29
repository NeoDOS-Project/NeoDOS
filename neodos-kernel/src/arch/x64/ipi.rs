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

use core::sync::atomic::{AtomicU32, AtomicU8, AtomicU64, Ordering};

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

// A pool of independent shootdown slots (not one per sender CPU): a CPU can
// issue a nested shootdown while an outer one is still waiting with IF=0 (for
// example from a call-function callback or an inline shootdown service), and
// no slot's payload may be overwritten while any target CPU is flushing it.
const TLB_SLOT_IDLE: u8 = 0;
const TLB_SLOT_ACTIVE: u8 = 1;
const TLB_SLOT_CANCELLED: u8 = 2;
const MAX_TLB_SLOTS: usize = MAX_CPUS * 4;

struct TlbSlotData {
    state: u8,
    generation: u64,
    start: u64,
    end: u64,
    target_mask: u64,
    /// Handlers currently reading/flushing this slot's range.
    in_flight: u32,
    /// Highest generation claimed by each CPU (prevents duplicate flushes).
    executed_gen: [u64; MAX_CPUS],
    /// Highest generation flushed/acknowledged by each CPU.
    ack_gen: [u64; MAX_CPUS],
}

impl TlbSlotData {
    const fn new() -> Self {
        Self {
            state: TLB_SLOT_IDLE,
            generation: 0,
            start: 0,
            end: 0,
            target_mask: 0,
            in_flight: 0,
            executed_gen: [0; MAX_CPUS],
            ack_gen: [0; MAX_CPUS],
        }
    }
}

/// Per-slot lock serializes payload publication/cancellation/ACK bookkeeping
/// and disables local interrupts while held so a same-CPU IPI handler can
/// never observe a half-updated slot. Callbacks/flushes run outside the lock.
pub struct TlbShootdownPayload {
    inner: crate::hal::x64::irql::IfMutex<TlbSlotData>,
}

impl TlbShootdownPayload {
    const fn new() -> Self {
        Self {
            inner: crate::hal::x64::irql::IfMutex::new(TlbSlotData::new()),
        }
    }
}

static TLB_SHOOTDOWN: [TlbShootdownPayload; MAX_TLB_SLOTS] =
    [const { TlbShootdownPayload::new() }; MAX_TLB_SLOTS];

// ── Call Function state ──────────────────────────────────────────────────

// Each cross-CPU call owns an independent slot and monotonically increasing
// generation. All slot state (payload, claim, in-flight and ACK bookkeeping)
// is protected by a per-slot IRQ-safe mutex, so a timeout cannot observe a
// handler as "not in flight" between claim and callback entry, and slot reuse
// cannot race with a late IPI from an older generation.

const CALL_SLOT_IDLE: u8 = 0;
const CALL_SLOT_ACTIVE: u8 = 1;
const CALL_SLOT_CANCELLED: u8 = 2;
const CALL_SLOT_PUBLISHING: u8 = 3;
const MAX_CALL_SLOTS: usize = MAX_CPUS * 4;

type CallFunctionCb = unsafe extern "C" fn(u64);

struct CallSlotData {
    state: u8,
    generation: u64,
    func: u64,
    arg: u64,
    target_mask: u64,
    /// Handlers that have claimed this generation and not yet returned from
    /// the callback (or its cancellation check).
    in_flight: u32,
    executed_gen: [u64; MAX_CPUS],
    ack_gen: [u64; MAX_CPUS],
}

impl CallSlotData {
    const fn new() -> Self {
        Self {
            state: CALL_SLOT_IDLE,
            generation: 0,
            func: 0,
            arg: 0,
            target_mask: 0,
            in_flight: 0,
            executed_gen: [0; MAX_CPUS],
            ack_gen: [0; MAX_CPUS],
        }
    }
}

#[repr(C)]
pub struct CallFunctionSlot {
    inner: crate::hal::x64::irql::IfMutex<CallSlotData>,
}

impl CallFunctionSlot {
    const fn new() -> Self {
        Self {
            inner: crate::hal::x64::irql::IfMutex::new(CallSlotData::new()),
        }
    }
}

/// Kept for layout/size tests.
pub type CallFunctionPayload = CallFunctionSlot;

static CALL_SLOTS: [CallFunctionSlot; MAX_CALL_SLOTS] =
    [const { CallFunctionSlot::new() }; MAX_CALL_SLOTS];

/// Identifies one call-function request: slot + generation + targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallFunctionToken {
    slot: usize,
    generation: u64,
    target_mask: u64,
}

impl CallFunctionToken {
    /// Number of remote CPUs that must ACK this request.
    pub fn expected_acks(&self) -> u32 {
        self.target_mask.count_ones()
    }
}

// ── LAPIC ICR access ────────────────────────────────────────────────────

/// Bounded poll count for the xAPIC ICR delivery-status bit. A stuck bit is
/// reported as an error instead of hanging the sending CPU forever.
const ICR_DELIVERY_POLL_LIMIT: u32 = 1_000_000;
/// TSC budget for draining in-flight handlers after cancellation.
const IPI_DRAIN_TIMEOUT_CYCLES: u64 = 2_000_000_000;

/// Per-CPU serialization for LAPIC ICR accesses. Each CPU owns its local
/// LAPIC, so serialization is per logical CPU; IF is saved/restored by IfMutex
/// and IRQL is untouched. The index falls back to CPU 0 before GS is set.
static ICR_LOCKS: [crate::hal::x64::irql::IfMutex<()>; MAX_CPUS] =
    [const { crate::hal::x64::irql::IfMutex::new(()) }; MAX_CPUS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpiSendError {
    NoLapic,
    DeliveryTimeout,
}

impl IpiSendError {
    pub fn as_str(self) -> &'static str {
        match self {
            IpiSendError::NoLapic => "no local APIC",
            IpiSendError::DeliveryTimeout => "ICR delivery-status timeout",
        }
    }
}

fn icr_lock_index() -> usize {
    if crate::hal::safe::GsBase::read() == 0 {
        return 0;
    }
    let id = unsafe { cpu_local::this_cpu_id() } as usize;
    if id < MAX_CPUS { id } else { 0 }
}

/// Get the LAPIC MMIO base address.
#[inline]
fn lapic_base() -> u64 {
    msr::read_apic_base_msr() & !0xFFF
}

/// Bounded wait for the ICR delivery-status bit to clear. Parameterized over
/// the status reader so fault-injection tests can prove the timeout policy.
#[inline]
pub(crate) fn wait_icr_idle_with(mut read_low: impl FnMut() -> u32, limit: u32) -> bool {
    for _ in 0..limit {
        if read_low() & ICR_DELIVERY_STATUS == 0 {
            return true;
        }
        unsafe { crate::hal::raw::raw_pause(); }
    }
    false
}

/// Serialized raw LAPIC ICR write for one complete request. Waits for any
/// previous delivery to finish before updating the destination register, then
/// writes destination and low vector while interrupts stay disabled under the
/// per-CPU lock, so local IRQ handlers cannot inject another IPI between the
/// two halves. Returns an explicit error on missing LAPIC or timeout.
pub(crate) unsafe fn send_icr_raw(val: u64) -> Result<(), IpiSendError> {
    let base = lapic_base();
    if base == 0 {
        return Err(IpiSendError::NoLapic);
    }
    let _lock = ICR_LOCKS[icr_lock_index()].lock();
    let icr_high = (base + ICR_HIGH) as usize;
    let icr_low = (base + ICR_LOW) as usize;
    if !wait_icr_idle_with(
        || crate::hal::mmio::read32(icr_low),
        ICR_DELIVERY_POLL_LIMIT,
    ) {
        return Err(IpiSendError::DeliveryTimeout);
    }
    // Destination must be programmed only while the previous ICR request is
    // no longer pending; IF is disabled for both writes.
    crate::hal::mmio::write32(icr_high, (val >> 32) as u32);
    if !wait_icr_idle_with(
        || crate::hal::mmio::read32(icr_low),
        ICR_DELIVERY_POLL_LIMIT,
    ) {
        return Err(IpiSendError::DeliveryTimeout);
    }
    crate::hal::mmio::write32(icr_low, val as u32);
    Ok(())
}

// ── IPI sending ──────────────────────────────────────────────────────────

/// Send an IPI to a specific CPU by APIC ID.
///
/// # Safety
/// The APIC ID must be valid and the IPI vector must have a registered handler.
pub unsafe fn send_ipi(dest_apic_id: u32, vector: u8) -> Result<(), IpiSendError> {
    send_icr_raw(
        ((dest_apic_id as u64) << 56)
        | (vector as u64)
        | ICR_DEST_FIXED as u64
        | ICR_TRIGGER_EDGE as u64
        | ICR_LEVEL_ASSERT as u64,
    )
}

/// Send a fixed self-IPI using shorthand=01 through the serialized ICR path.
pub unsafe fn send_ipi_self(vector: u8) -> Result<(), IpiSendError> {
    send_icr_raw(
        (1u64 << 18)
            | (vector as u64)
            | ICR_DEST_FIXED as u64
            | ICR_TRIGGER_EDGE as u64
            | ICR_LEVEL_ASSERT as u64,
    )
}

/// Send an IPI to all CPUs (including self).
pub unsafe fn send_ipi_all(vector: u8) -> Result<(), IpiSendError> {
    send_icr_raw(
        (2u64 << 18) // shorthand: all including self (01=self, 10=all, 11=all-excl-self)
        | (vector as u64)
        | ICR_DEST_FIXED as u64
        | ICR_TRIGGER_EDGE as u64
        | ICR_LEVEL_ASSERT as u64,
    )
}

/// Send an IPI to all CPUs excluding self.
pub unsafe fn send_ipi_all_excl_self(vector: u8) -> Result<(), IpiSendError> {
    send_icr_raw(
        (ICR_SHORTHAND_ALL_EXCL_SELF as u64)
        | (vector as u64)
        | ICR_DEST_FIXED as u64
        | ICR_TRIGGER_EDGE as u64
        | ICR_LEVEL_ASSERT as u64,
    )
}

/// Send an IPI to a bitmask of CPUs (by logical cpu_id). Only operational CPUs
/// from `ONLINE_MASK` receive IPIs. Tries every online target and returns the
/// first programming/delivery error, if any.
pub unsafe fn send_ipi_mask(mask: u64, vector: u8) -> Result<(), IpiSendError> {
    let mut targets = mask & cpu_local::online_mask();
    let mut first_err = None;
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
            if let Err(e) = send_ipi(apic_id, vector) {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

// ── TLB Shootdown ────────────────────────────────────────────────────────

/// Allocate and publish a shootdown slot under its lock. Returns the slot
/// index once state/payload are visible to handlers.
fn start_tlb_slot(start: u64, end: u64, target_mask: u64) -> Option<usize> {
    for (idx, slot) in TLB_SHOOTDOWN.iter().enumerate() {
        let mut inner = slot.inner.lock();
        if inner.state == TLB_SLOT_CANCELLED && inner.in_flight == 0 {
            inner.state = TLB_SLOT_IDLE;
            inner.target_mask = 0;
        }
        if inner.state != TLB_SLOT_IDLE {
            continue;
        }
        let next = inner.generation.wrapping_add(1);
        if next == 0 {
            continue;
        }
        inner.generation = next;
        inner.start = start;
        inner.end = end;
        inner.target_mask = target_mask;
        inner.in_flight = 0;
        inner.state = TLB_SLOT_ACTIVE;
        return Some(idx);
    }
    None
}

fn tlb_all_acked(inner: &TlbSlotData, generation: u64) -> bool {
    let mut remaining = inner.target_mask & cpu_local::online_mask();
    while remaining != 0 {
        let cpu = remaining.trailing_zeros() as usize;
        remaining &= remaining - 1;
        if cpu >= MAX_CPUS || inner.ack_gen[cpu] < generation {
            return false;
        }
    }
    true
}

/// Try to drain in-flight handlers of a cancelled TLB slot within a bounded
/// TSC budget. On success the slot returns to IDLE; on timeout it remains
/// CANCELLED with in_flight > 0 and will never be reused.
fn drain_tlb_in_flight(slot: &TlbShootdownPayload, generation: u64) -> bool {
    let start_tsc = unsafe { crate::hal::raw::raw_read_tsc() };
    loop {
        service_inbound_tlb_shootdowns();
        {
            let mut inner = slot.inner.lock();
            if inner.generation != generation {
                // The slot was already drained and reused by another shootdown;
                // never touch the new generation's state.
                return true;
            }
            if inner.in_flight == 0 {
                inner.state = TLB_SLOT_IDLE;
                inner.target_mask = 0;
                return true;
            }
        }
        if unsafe { crate::hal::raw::raw_read_tsc().wrapping_sub(start_tsc) } >= IPI_DRAIN_TIMEOUT_CYCLES {
            // Leave the slot CANCELLED; never publish IDLE while a handler
            // may still reference its range.
            kwarn!(crate::log::LogSubsys::Memory,
                "TLB shootdown slot gen={} poisoned: in-flight handler did not drain",
                generation);
            return false;
        }
        unsafe { crate::hal::raw::raw_pause(); }
    }
}

/// Perform a synchronous TLB shootdown for a virtual address range.
///
/// Sends `IPI_TLB_SHOOTDOWN` to all CPUs that might have the page cached and
/// blocks until all target CPUs acknowledge the invalidation. Never forces
/// interrupts on; callers with IF=0 service inbound shootdowns inline while
/// waiting so symmetric/nested shootdowns cannot deadlock.
///
/// # Returns
/// `Ok(())` if all CPUs acknowledged, `Err(())` on timeout.
pub fn tlb_shootdown(start: u64, end: u64, target_mask: u64) -> Result<(), ()> {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;
    if my_cpu >= MAX_CPUS {
        return Err(());
    }

    // Local invalidation always runs before any remote request.
    if start < end {
        for page in (start..end).step_by(4096) {
            crate::hal::flush_tlb(page);
        }
    }

    let effective_mask = target_mask & cpu_local::online_mask() & !(1u64 << my_cpu);
    if effective_mask == 0 || start >= end {
        return Ok(());
    }

    let Some(slot_idx) = start_tlb_slot(start, end, effective_mask) else {
        kwarn!(crate::log::LogSubsys::Memory,
            "TLB shootdown slot table exhausted start=0x{:x} end=0x{:x}", start, end);
        return Err(());
    };
    let slot = &TLB_SHOOTDOWN[slot_idx];
    let generation = slot.inner.lock().generation;
    if let Err(e) = unsafe { send_ipi_mask(effective_mask, IPI_TLB_SHOOTDOWN) } {
        let need_drain = {
            let mut inner = slot.inner.lock();
            if inner.generation == generation && inner.state == TLB_SLOT_ACTIVE {
                inner.state = TLB_SLOT_CANCELLED;
                inner.target_mask = 0;
                inner.in_flight > 0
            } else {
                false
            }
        };
        if need_drain {
            drain_tlb_in_flight(slot, generation);
        } else {
            let mut inner = slot.inner.lock();
            if inner.generation == generation && inner.in_flight == 0 {
                inner.state = TLB_SLOT_IDLE;
                inner.target_mask = 0;
            }
        }
        kwarn!(crate::log::LogSubsys::Memory,
            "TLB shootdown send failed start=0x{:x} end=0x{:x}: {}",
            start, end, e.as_str());
        return Err(());
    }

    // Wait for per-CPU ACKs of this exact generation with timeout. Service
    // inbound shootdowns inline while waiting; no lock is held here.
    let mut attempts = 0u32;
    const MAX_ATTEMPTS: u32 = 20_000_000;
    loop {
        service_inbound_tlb_shootdowns();
        {
            let mut inner = slot.inner.lock();
            if inner.generation != generation || inner.state != TLB_SLOT_ACTIVE {
                return Err(());
            }
            if tlb_all_acked(&inner, generation) {
                inner.state = TLB_SLOT_IDLE;
                inner.target_mask = 0;
                return Ok(());
            }
        }
        unsafe { crate::hal::raw::raw_pause(); }
        attempts += 1;
        if attempts >= MAX_ATTEMPTS {
            let (pending, acked_mask, waiting) = {
                let mut inner = slot.inner.lock();
                let mut acked = 0u64;
                for cpu in 0..MAX_CPUS {
                    if inner.ack_gen[cpu] >= generation {
                        acked |= 1u64 << cpu;
                    }
                }
                let pending = inner.target_mask & cpu_local::online_mask() & !acked;
                if inner.state == TLB_SLOT_ACTIVE && inner.generation == generation {
                    inner.state = TLB_SLOT_CANCELLED;
                }
                (pending, acked & inner.target_mask, inner.in_flight)
            };
            if pending != 0 {
                let _ = unsafe { send_ipi_mask(pending, IPI_TLB_SHOOTDOWN) };
            }
            // Bound the drain of already-claimed handlers. If a CPU is wedged
            // inside the flush, leave the slot CANCELLED/poisoned (never
            // reused) and return Err so callers quarantine their frames.
            let drained = drain_tlb_in_flight(slot, generation);
            let in_flight_left = slot.inner.lock().in_flight;
            kwarn!(crate::log::LogSubsys::Memory,
                "TLB shootdown timeout gen={} start=0x{:x} end=0x{:x} targets=0x{:x} acked=0x{:x} in_flight={} drained={}",
                generation, start, end, effective_mask, acked_mask, waiting, drained);
            let _ = in_flight_left;
            return Err(());
        }
    }
}

/// Handle IPI_TLB_SHOOTDOWN on the receiving CPU.
#[no_mangle]
pub extern "C" fn ipi_tlb_shootdown_handler_impl() {
    service_inbound_tlb_shootdowns();
}

/// Service inbound TLB shootdowns from non-IPI wait loops (for example while
/// spinning for SPLIT_LOCK with IF=0). Breaks the circular wait where one CPU
/// holds SPLIT_LOCK awaiting a shootdown ACK from a CPU blocked on that lock.
pub(crate) fn service_inbound_tlb_shootdowns_inline() {
    service_inbound_tlb_shootdowns();
}

/// Process every active shootdown slot addressed to the current CPU. Claiming
/// (setting `executed_gen` + `in_flight`) is atomic under the slot lock; the
/// range flush runs outside the lock, then ACK is published under the lock.
fn service_inbound_tlb_shootdowns() {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;
    if my_cpu >= MAX_CPUS {
        return;
    }
    let my_bit = 1u64 << my_cpu;

    for slot in TLB_SHOOTDOWN.iter() {
        let claimed = {
            let mut inner = slot.inner.lock();
            if inner.state != TLB_SLOT_ACTIVE
                || inner.target_mask & my_bit == 0
                || inner.executed_gen[my_cpu] >= inner.generation
            {
                None
            } else {
                let gen = inner.generation;
                inner.executed_gen[my_cpu] = gen;
                inner.in_flight = inner.in_flight.saturating_add(1);
                Some((gen, inner.start, inner.end))
            }
        };
        let Some((gen, start, end)) = claimed else { continue; };
        if start < end {
            for page in (start..end).step_by(4096) {
                crate::hal::flush_tlb(page);
            }
        }
        let mut inner = slot.inner.lock();
        inner.in_flight = inner.in_flight.saturating_sub(1);
        if inner.generation == gen && inner.ack_gen[my_cpu] < gen {
            inner.ack_gen[my_cpu] = gen;
        }
    }
}

/// Test/diagnostic helper: number of shootdown slots not currently idle.
pub fn tlb_active_slot_count() -> usize {
    TLB_SHOOTDOWN
        .iter()
        .filter(|s| s.inner.lock().state != TLB_SLOT_IDLE)
        .count()
}

// ── Call Function ─────────────────────────────────────────────────────────

/// Slots in these states may be inspected/claimed by an inbound IPI handler.
/// PUBLISHING/IDLE are not serviceable: a late IPI must not observe a new
/// allocation before its generation and payload are published.
#[inline]
fn call_slot_serviceable(state: u8) -> bool {
    state == CALL_SLOT_ACTIVE || state == CALL_SLOT_CANCELLED
}

fn call_all_targets_acked(data: &CallSlotData, generation: u64, target_mask: u64) -> bool {
    let mut remaining = target_mask & cpu_local::online_mask();
    while remaining != 0 {
        let cpu = remaining.trailing_zeros() as usize;
        remaining &= remaining - 1;
        if cpu >= MAX_CPUS || data.ack_gen[cpu] < generation {
            return false;
        }
    }
    true
}

fn call_acked_mask(data: &CallSlotData, generation: u64) -> u64 {
    let mut mask = 0u64;
    for cpu in 0..MAX_CPUS {
        if data.ack_gen[cpu] >= generation {
            mask |= 1u64 << cpu;
        }
    }
    mask
}

fn drain_call_in_flight(slot: &CallFunctionSlot, generation: u64) -> bool {
    let start_tsc = unsafe { crate::hal::raw::raw_read_tsc() };
    loop {
        service_inbound_tlb_shootdowns();
        {
            let mut data = slot.inner.lock();
            if data.generation != generation || data.in_flight == 0 {
                return true;
            }
        }
        if unsafe { crate::hal::raw::raw_read_tsc().wrapping_sub(start_tsc) }
            >= IPI_DRAIN_TIMEOUT_CYCLES
        {
            return false;
        }
        unsafe { crate::hal::raw::raw_pause(); }
    }
}

#[cold]
fn krnl_panic_ipi_cancel(generation: u64, reason: &str) -> ! {
    crate::raw_serial_println!(
        "[IPI] FATAL: call-function cancellation could not quiesce gen={} ({})",
        generation, reason);
    panic!("IPI call-function cancellation failed to quiesce (reason={})", reason);
}

/// Execute a function on all specified CPUs synchronously.
/// Returns `Ok(())` once every target CPU executed (or acknowledged
/// cancellation of) the request, and `Err(())` on timeout. A timed-out request
/// is retracted: pending targets observe CANCELLED and never invoke the stale
/// payload, and any callback already in flight completes before returning.
pub fn call_function_all(func: CallFunctionCb, arg: u64, target_mask: u64) -> Result<(), ()> {
    let token = call_function_async_start(func, arg, target_mask)?;
    call_function_async_wait(token)
}

/// Publish a call-function request and send the IPI without waiting for ACKs.
#[doc(hidden)]
pub fn call_function_async_start(
    func: CallFunctionCb,
    arg: u64,
    target_mask: u64,
) -> Result<CallFunctionToken, ()> {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;
    let effective_mask = target_mask & cpu_local::online_mask() & !(1u64 << my_cpu);
    if effective_mask == 0 {
        return Ok(CallFunctionToken {
            slot: usize::MAX,
            generation: 0,
            target_mask: 0,
        });
    }
    for (idx, slot) in CALL_SLOTS.iter().enumerate() {
        let generation = {
            let mut data = slot.inner.lock();
            match data.state {
                CALL_SLOT_CANCELLED if data.in_flight == 0 => {
                    data.state = CALL_SLOT_IDLE;
                }
                _ => {}
            }
            if data.state != CALL_SLOT_IDLE {
                continue;
            }
            let next = data.generation.wrapping_add(1);
            if next == 0 {
                continue;
            }
            data.generation = next;
            data.func = func as usize as u64;
            data.arg = arg;
            data.target_mask = effective_mask;
            data.in_flight = 0;
            data.executed_gen = [0; MAX_CPUS];
            data.ack_gen = [0; MAX_CPUS];
            data.state = CALL_SLOT_ACTIVE;
            next
        };
        if let Err(e) = unsafe { send_ipi_mask(effective_mask, IPI_CALL_FUNCTION) } {
            // Some targets may have received the IPI before the failure.
            // Retract the slot and wait (bounded) for any claimed callback
            // before returning an error to the caller.
            let need_drain = {
                let mut data = slot.inner.lock();
                if data.generation == generation && data.state == CALL_SLOT_ACTIVE {
                    data.state = CALL_SLOT_CANCELLED;
                    data.target_mask = 0;
                    data.in_flight > 0
                } else {
                    false
                }
            };
            if need_drain && !drain_call_in_flight(slot, generation) {
                krnl_panic_ipi_cancel(generation, "send failure");
            }
            {
                let mut data = slot.inner.lock();
                if data.generation == generation && data.in_flight == 0 {
                    data.state = CALL_SLOT_IDLE;
                    data.target_mask = 0;
                }
            }
            kwarn!(crate::log::LogSubsys::Interrupts,
                "call-function IPI send failed: {}", e.as_str());
            return Err(());
        }
        return Ok(CallFunctionToken {
            slot: idx,
            generation,
            target_mask: effective_mask,
        });
    }
    Err(())
}

/// One CPU's handling of call-function slots, called from the IPI handler.
/// Each CPU invokes a given `(slot, generation)` callback at most once, and
/// never invokes a cancelled generation.
fn service_inbound_call_functions() {
    let my_cpu = unsafe { cpu_local::this_cpu_id() } as usize;
    if my_cpu >= MAX_CPUS {
        return;
    }
    let my_bit = 1u64 << my_cpu;
    for slot in CALL_SLOTS.iter() {
        let work = {
            let mut data = slot.inner.lock();
            if !call_slot_serviceable(data.state) {
                None
            } else {
                let generation = data.generation;
                if generation == 0
                    || data.target_mask & my_bit == 0
                    || data.ack_gen[my_cpu] >= generation
                    || data.executed_gen[my_cpu] >= generation
                {
                    None
                } else if data.state == CALL_SLOT_CANCELLED {
                    data.ack_gen[my_cpu] = generation;
                    None
                } else {
                    data.executed_gen[my_cpu] = generation;
                    data.in_flight = data.in_flight.saturating_add(1);
                    Some((generation, data.func, data.arg))
                }
            }
        };
        let Some((generation, func_addr, arg)) = work else { continue; };
        if func_addr != 0 {
            let func: CallFunctionCb = unsafe { core::mem::transmute(func_addr) };
            unsafe { func(arg); }
        }
        let mut data = slot.inner.lock();
        if data.generation == generation {
            data.in_flight = data.in_flight.saturating_sub(1);
            if data.ack_gen[my_cpu] < generation {
                data.ack_gen[my_cpu] = generation;
            }
        }
    }
}

/// Wait for the ACKs of a previously started call-function request.
#[doc(hidden)]
pub fn call_function_async_wait(token: CallFunctionToken) -> Result<(), ()> {
    call_function_async_wait_timeout(token, 30_000_000_000)
}

/// Wait with an explicit TSC budget (used by tests to exercise retraction).
#[doc(hidden)]
pub fn call_function_async_wait_timeout(
    token: CallFunctionToken,
    timeout_cycles: u64,
) -> Result<(), ()> {
    if token.target_mask == 0 {
        return Ok(());
    }
    if token.slot >= MAX_CALL_SLOTS {
        return Err(());
    }
    let slot = &CALL_SLOTS[token.slot];
    {
        let data = slot.inner.lock();
        if data.state != CALL_SLOT_ACTIVE || data.generation != token.generation {
            return Err(());
        }
    }
    let start_tsc = unsafe { crate::hal::raw::raw_read_tsc() };
    let result = loop {
        // Preserve caller IF/IRQL: only inbound TLB shootdowns are serviced
        // inline so callbacks that shoot down while the caller has IF=0 cannot
        // deadlock. Call-function IPIs remain pending while IF=0.
        service_inbound_tlb_shootdowns();
        {
            let mut data = slot.inner.lock();
            if data.generation != token.generation || data.state == CALL_SLOT_IDLE {
                break Err(());
            }
            if data.state == CALL_SLOT_ACTIVE
                && call_all_targets_acked(&data, token.generation, token.target_mask)
            {
                data.state = CALL_SLOT_IDLE;
                break Ok(());
            }
            if data.state != CALL_SLOT_ACTIVE {
                break Err(());
            }
        }
        unsafe { crate::hal::raw::raw_pause(); }
        if unsafe { crate::hal::raw::raw_read_tsc() }.wrapping_sub(start_tsc) >= timeout_cycles {
            let (pending, waiting) = {
                let mut data = slot.inner.lock();
                if data.generation != token.generation || data.state != CALL_SLOT_ACTIVE {
                    break Err(());
                }
                let acked = call_acked_mask(&data, token.generation);
                let pending = token.target_mask & cpu_local::online_mask() & !acked;
                data.state = CALL_SLOT_CANCELLED;
                (pending, data.in_flight)
            };
            if pending != 0 {
                let _ = unsafe { send_ipi_mask(pending, IPI_CALL_FUNCTION) };
            }
            let _ = waiting;
            // Bound the drain of callbacks already in flight. State is
            // CANCELLED so no new handler can enter the payload. If a target
            // CPU is wedged inside the callback, returning would let the
            // caller invalidate payload memory still in use: fail explicitly.
            if !drain_call_in_flight(slot, token.generation) {
                krnl_panic_ipi_cancel(token.generation, "timeout");
            }
            {
                let mut data = slot.inner.lock();
                if data.generation == token.generation && data.in_flight == 0 {
                    data.state = CALL_SLOT_IDLE;
                    data.target_mask = 0;
                }
            }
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
    service_inbound_call_functions();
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
    crate::testing::register("lapic_icr_status_wait_bounded", || {
        // Status stuck set: bounded poll must fail instead of spinning forever.
        crate::test_true!(!wait_icr_idle_with(|| ICR_DELIVERY_STATUS, 16));
        // Status clears after two polls: succeeds and respects the bound.
        let mut polls = 0u32;
        crate::test_true!(wait_icr_idle_with(
            || {
                polls += 1;
                if polls <= 2 { ICR_DELIVERY_STATUS } else { 0 }
            },
            16,
        ));
        crate::test_eq!(polls, 3);
        Ok(())
    });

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
    crate::testing::register("ipi_call_function_publishing_not_serviceable", || {
        // A slot being published is not visible to an inbound (possibly late)
        // IPI: only ACTIVE and CANCELLED may be claimed/acknowledged.
        crate::test_true!(!call_slot_serviceable(CALL_SLOT_IDLE));
        crate::test_true!(!call_slot_serviceable(CALL_SLOT_PUBLISHING));
        crate::test_true!(call_slot_serviceable(CALL_SLOT_ACTIVE));
        crate::test_true!(call_slot_serviceable(CALL_SLOT_CANCELLED));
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

    crate::testing::register("ipi_call_function_timeout_retracts_and_reuses_slot", || {
        use core::sync::atomic::{AtomicU64, Ordering};
        static COUNT: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn counted(_arg: u64) {
            COUNT.fetch_add(1, Ordering::AcqRel);
        }
        let online = crate::arch::x64::cpu_local::online_mask();
        let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
        let remote_mask = online & !(1u64 << my_cpu);
        if remote_mask == 0 {
            return Ok(());
        }
        // Force cancellation with a zero/very small timeout while the remote
        // callback may be pending or in flight. Whatever the winner, the
        // callback may run at most once and the slot must be reusable later.
        let expected = remote_mask.count_ones() as u64;
        for _ in 0..32 {
            COUNT.store(0, Ordering::Release);
            let token = match call_function_async_start(counted, 0, remote_mask) {
                Ok(t) => t,
                Err(()) => return Err("call_function start failed"),
            };
            let _ = call_function_async_wait_timeout(token, 1);
            let after_timeout = COUNT.load(Ordering::Acquire);
            crate::test_true!(after_timeout <= expected);
            // Let any cancelled late IPI arrive and prove it cannot execute
            // the next generation's request early/multiple times.
            COUNT.store(0, Ordering::Release);
            let token2 = match call_function_async_start(counted, 0, remote_mask) {
                Ok(t) => t,
                Err(()) => return Err("call_function start failed"),
            };
            crate::test_true!(call_function_async_wait(token2).is_ok());
            crate::test_eq!(COUNT.load(Ordering::Acquire), expected);
        }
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
        // Check IF *inside* the without_interrupts closure where IF is known
        // to be 0, then verify the wrapper restores the outer runner state.
        let (local_ok, inside_if_off) = crate::hal::without_interrupts(|| {
            let ok = tlb_shootdown(0x1000, 0x2000, 0).is_ok();
            (ok, (unsafe { crate::hal::raw::raw_read_rflags() } & 0x200) == 0)
        });
        crate::test_true!(local_ok);
        crate::test_true!(inside_if_off);
        crate::test_eq!(
            unsafe { crate::hal::raw::raw_read_rflags() } & 0x200,
            before
        );

        // Real remote shootdown with caller IF unchanged, exercising inline
        // inbound servicing without forcing sti.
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
            crate::test_true!(run_remote(online));
            crate::test_eq!(
                unsafe { crate::hal::raw::raw_read_rflags() } & 0x200,
                before
            );
            let (ok, if_off) = crate::hal::without_interrupts(|| {
                let ok = run_remote(online);
                (ok, (unsafe { crate::hal::raw::raw_read_rflags() } & 0x200) == 0)
            });
            crate::test_true!(ok);
            crate::test_true!(if_off);
            crate::test_eq!(
                unsafe { crate::hal::raw::raw_read_rflags() } & 0x200,
                before
            );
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

            // All shootdown slots must be released once both concurrent
            // shootdowns completed.
            crate::test_eq!(tlb_active_slot_count(), 0);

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
        let mut restored = self.remote_cpu == 0 || self.root == 0;
        if self.remote_cpu > 0 && self.root != 0 {
            x86_64::instructions::interrupts::enable();
            restored = call_function_all(
                tlb_stress_restore_root,
                0,
                1u64 << self.remote_cpu,
            ).is_ok();
        }
        crate::scheduler::SCHED_TEST_MODE.store(false, core::sync::atomic::Ordering::Relaxed);
        x86_64::instructions::interrupts::disable();
        let destroyed = if self.root != 0 {
            crate::arch::x64::paging::destroy_address_space(self.root)
        } else {
            true
        };
        // Never free test frames while a remote CPU may still have the test
        // root installed or destroy_address_space failed to reclaim them.
        if restored && destroyed {
            for i in 0..self.acquired {
                if !self.pages[i].is_null() {
                    crate::hal::free_page(self.pages[i]);
                    self.pages[i] = core::ptr::null_mut();
                }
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
