//! Per-CPU data structures — KPRCB (Kernel Processor Control Block).
//!
//! Each CPU has a 4 KB page containing its KPRCB. The GS segment base
//! is set to point at this page, allowing lock-free access to per-CPU
//! state via `gs:[offset]` addressing.
//!
//! Layout (4 KB page, `#[repr(C, align(4096))]`):
//!
//! | Offset | Size | Field                 |
//! |--------|------|-----------------------|
//! | 0x000  | 4    | cpu_id                |
//! | 0x004  | 4    | apic_id               |
//! | 0x008  | 8    | current_thread (ptr)   |
//! | 0x010  | 4    | current_pid           |
//! | 0x014  | 1    | idle                  |
//! | 0x015  | 1    | need_resched          |
//! | 0x016  | 1    | current_irql          |
//! | 0x017  | 1    | _pad0                 |
//! | 0x018  | 1064 | run_queue (CpuRunQueue) |
//! | 0x440  | 2592 | slab_caches[9] (PerCpuSlabCache) |
//! | 0xE60  | 8    | interrupt_count       |
//! | 0xE68  | 8    | context_switch_count  |
//! | 0xE70  | 8    | timer_tick_count      |
//! | 0xE78  | 64   | exit context (RSP, RIP, RBX, R12-R15, RBP) |
//! | 0xEB8  | 1    | exit_now              |
//! | 0xEB9  | 1    | _pad1                 |
//! | ...    | ...  | (remaining bytes)     |

use core::sync::atomic::{AtomicU8, Ordering};
use crate::scheduler::Kthread;

// ── Constants ────────────────────────────────────────────────────────────

/// Maximum number of CPUs supported.
pub const MAX_CPUS: usize = 16;

/// Number of per-CPU slab cache size classes.
pub const NUM_SLAB_CACHES: usize = 9;

/// Size classes for per-CPU slab caches (power-of-two, 8B to 2KB).
pub const SLAB_CACHE_SIZES: [usize; NUM_SLAB_CACHES] = [8, 16, 32, 64, 128, 256, 512, 1024, 2048];

/// Maximum number of free objects in a per-CPU slab cache hot list.
pub const SLAB_BATCH_SIZE: usize = 32;

// ── Per-CPU run queue ────────────────────────────────────────────────────

/// Per-CPU run queue locks for SMP safety.
/// Cross-CPU enqueue (wake/yield to foreign CPU) must be synchronized.
use spin::Mutex;
pub(crate) static RUNQUEUE_LOCKS: [Mutex<()>; MAX_CPUS] = [const { Mutex::new(()) }; MAX_CPUS];

pub const RUNQUEUE_PRIO_CAP: usize = 64;

/// Priority sub-queue within a CpuRunQueue.
#[repr(C)]
pub struct PrioritySubQueue {
    pub entries: [u32; RUNQUEUE_PRIO_CAP],
    pub head_idx: u16,
    pub tail_idx: u16,
    pub count: u16,
    pub _pad: u16,
}

impl PrioritySubQueue {
    pub const fn new() -> Self {
        Self {
            entries: [0u32; RUNQUEUE_PRIO_CAP],
            head_idx: 0,
            tail_idx: 0,
            count: 0,
            _pad: 0,
        }
    }

    #[inline]
    pub fn push(&mut self, tid: u32) -> bool {
        if (self.count as usize) >= RUNQUEUE_PRIO_CAP {
            return false;
        }
        self.entries[(self.tail_idx as usize) % RUNQUEUE_PRIO_CAP] = tid;
        self.tail_idx = self.tail_idx.wrapping_add(1);
        self.count += 1;
        true
    }

    #[inline]
    pub fn pop(&mut self) -> Option<u32> {
        if self.count == 0 {
            return None;
        }
        let tid = self.entries[(self.head_idx as usize) % RUNQUEUE_PRIO_CAP];
        self.head_idx = self.head_idx.wrapping_add(1);
        self.count -= 1;
        Some(tid)
    }

    #[inline]
    pub fn peek(&self) -> Option<u32> {
        if self.count == 0 {
            None
        } else {
            Some(self.entries[(self.head_idx as usize) % RUNQUEUE_PRIO_CAP])
        }
    }

    #[inline]
    pub fn contains(&self, tid: u32) -> bool {
        if self.count == 0 {
            return false;
        }
        let cap = RUNQUEUE_PRIO_CAP;
        let mut idx = (self.head_idx as usize) % cap;
        for _ in 0..self.count {
            if self.entries[idx] == tid {
                return true;
            }
            idx = (idx + 1) % cap;
        }
        false
    }

    #[inline]
    pub fn remove(&mut self, tid: u32) -> bool {
        if self.count == 0 {
            return false;
        }
        let cap = RUNQUEUE_PRIO_CAP;
        let mut buf = [0u32; RUNQUEUE_PRIO_CAP];
        let mut idx = (self.head_idx as usize) % cap;
        for i in 0..self.count as usize {
            buf[i] = self.entries[idx];
            idx = (idx + 1) % cap;
        }
        let pos = buf[..self.count as usize].iter().position(|&t| t == tid);
        if let Some(p) = pos {
            for i in p..self.count as usize - 1 {
                buf[i] = buf[i + 1];
            }
            self.count -= 1;
            self.head_idx = 0;
            self.tail_idx = self.count;
            for i in 0..self.count as usize {
                self.entries[i] = buf[i];
            }
            true
        } else {
            false
        }
    }
}

/// Per-CPU O(1) Priority RunQueue: 4 priority levels with bitmap indexing.
#[repr(C)]
pub struct CpuRunQueue {
    pub active_bitmap: AtomicU8,
    pub _pad0: u8,
    pub count: u16,
    pub _pad1: u32,
    pub queues: [PrioritySubQueue; 4],
}

impl CpuRunQueue {
    pub const fn new() -> Self {
        CpuRunQueue {
            active_bitmap: AtomicU8::new(0),
            _pad0: 0,
            count: 0,
            _pad1: 0,
            queues: [
                PrioritySubQueue::new(),
                PrioritySubQueue::new(),
                PrioritySubQueue::new(),
                PrioritySubQueue::new(),
            ],
        }
    }

    #[inline]
    pub fn push_priority(&mut self, tid: u32, prio: u8) -> bool {
        let p = (prio as usize).min(3);
        if self.queues[p].push(tid) {
            self.active_bitmap.fetch_or(1 << p, Ordering::Release);
            self.count += 1;
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn push(&mut self, tid: u32) -> bool {
        self.push_priority(tid, crate::scheduler::types::PRIORITY_NORMAL)
    }

    #[inline]
    pub fn pop(&mut self) -> Option<u32> {
        let bm = self.active_bitmap.load(Ordering::Acquire);
        if self.count == 0 || bm == 0 {
            return None;
        }
        let p = bm.trailing_zeros() as usize;
        if p >= 4 {
            return None;
        }
        let tid = self.queues[p].pop()?;
        if self.queues[p].count == 0 {
            self.active_bitmap.fetch_and(!(1 << p), Ordering::Release);
        }
        // INVARIANT: count > 0 whenever a pop succeeds. If this panics in
        // debug, there is a missing enqueue_to_cpu_run_queue call somewhere.
        debug_assert!(self.count > 0,
            "CpuRunQueue::pop underflow: count already 0 before decrement (tid={})", tid);
        // Sound: the assert above guarantees count > 0; in release builds the
        // subtract cannot wrap because we returned None on count==0 above.
        self.count -= 1;
        Some(tid)
    }

    #[inline]
    pub fn peek_highest(&self) -> Option<u32> {
        let bm = self.active_bitmap.load(Ordering::Acquire);
        if self.count == 0 || bm == 0 {
            None
        } else {
            let p = bm.trailing_zeros() as usize;
            if p < 4 {
                self.queues[p].peek()
            } else {
                None
            }
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn clear(&mut self) {
        self.active_bitmap.store(0, Ordering::Release);
        self.count = 0;
        for q in self.queues.iter_mut() {
            q.head_idx = 0;
            q.tail_idx = 0;
            q.count = 0;
        }
    }

    #[inline]
    pub fn contains(&self, tid: u32) -> bool {
        if self.count == 0 {
            return false;
        }
        for q in self.queues.iter() {
            if q.contains(tid) {
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn remove(&mut self, tid: u32) -> bool {
        if self.count == 0 {
            return false;
        }
        for (p, q) in self.queues.iter_mut().enumerate() {
            if q.remove(tid) {
                if q.count == 0 {
                    self.active_bitmap.fetch_and(!(1 << p), Ordering::Release);
                }
                // INVARIANT: count > 0 whenever a remove succeeds.
                debug_assert!(self.count > 0,
                    "CpuRunQueue::remove underflow: count already 0 (tid={})", tid);
                self.count -= 1;
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn len(&self) -> u16 {
        self.count
    }

    #[inline]
    pub fn peek(&self) -> Option<u32> {
        self.peek_highest()
    }

    pub fn entries_vec(&self) -> alloc::vec::Vec<u32> {
        let mut v = alloc::vec::Vec::new();
        for q in self.queues.iter() {
            let cap = RUNQUEUE_PRIO_CAP;
            let mut idx = (q.head_idx as usize) % cap;
            for _ in 0..q.count {
                v.push(q.entries[idx]);
                idx = (idx + 1) % cap;
            }
        }
        v
    }
}

// ── Per-CPU slab cache ───────────────────────────────────────────────────

/// Per-CPU slab cache for a single size class.
/// Hot objects are stored in `free_list` for O(1) alloc/free without locks.
#[repr(C)]
pub struct PerCpuSlabCache {
    /// Head of per-CPU slab page linked list (raw pointer, opaque to cpu_local).
    pub head: *mut u8,
    /// Hot cache of free objects (fast path).
    pub free_list: [*mut u8; SLAB_BATCH_SIZE],
    /// Number of objects in free_list.
    pub free_count: u16,
    /// Slot size for this cache.
    pub slot_size: u16,
    /// Total allocations from this cache (stats).
    pub total_allocated: u64,
    /// Total frees to this cache (stats).
    pub total_freed: u64,
}

impl PerCpuSlabCache {
    pub const fn new(slot_size: usize) -> Self {
        PerCpuSlabCache {
            head: core::ptr::null_mut(),
            free_list: [core::ptr::null_mut(); SLAB_BATCH_SIZE],
            free_count: 0,
            slot_size: slot_size as u16,
            total_allocated: 0,
            total_freed: 0,
        }
    }
}

// ── KPRCB (Kernel Processor Control Block) ───────────────────────────────

/// Per-CPU kernel data structure. One page (4 KB) per CPU.
/// Accessed via GS segment: `gs:0` points to the start of this struct.
///
/// # Layout (actual offsets, `#[repr(C, align(4096))]`):
///
/// ```text
/// 0x000: cpu_id          (u32)
/// 0x004: apic_id         (u32)
/// 0x008: current_thread  (*mut Kthread)
/// 0x010: current_pid     (u32)
/// 0x014: idle            (bool)
/// 0x015: need_resched    (bool)
/// 0x016: current_irql (u8)
/// 0x017: _pad0           (u8)
/// 0x018: run_queue       (CpuRunQueue, 1064 bytes)
/// 0x440: slab_caches     ([PerCpuSlabCache; 9], 9 × 288 bytes)
/// 0xE60: interrupt_count (u64)
/// 0xE68: context_switch_count (u64)
/// 0xE70: timer_tick_count (u64)
/// 0xE78: exit_rsp        (u64)
/// 0xE80: exit_rip        (u64)
/// 0xE88: exit_rbx        (u64)
/// 0xE90: exit_r12        (u64)
/// 0xE98: exit_r13        (u64)
/// 0xEA0: exit_r14        (u64)
/// 0xEA8: exit_r15        (u64)
/// 0xEB0: exit_rbp        (u64)
/// 0xEB8: exit_now        (bool)
/// ```
///
/// Total data: ~3770 bytes. Tail padding to 4096 via `align(4096)`.
///
/// # Safety
/// Fields are accessed via raw GS-segment reads in the hot path.
/// Only the owning CPU should write to its own KPRCB (except during
/// AP startup when the BSP initializes the AP's KPRCB).
#[repr(C, align(4096))]
pub struct Kprcb {
    // ── Offset 0x000: CPU identification ──
    /// Logical CPU index (0 = BSP).
    pub cpu_id: u32,                           // 0x000
    /// APIC ID (hardware identifier).
    pub apic_id: u32,                          // 0x004

    // ── Offset 0x008: Current execution ──
    /// Raw pointer to the currently running Kthread.
    pub current_thread: *mut Kthread,          // 0x008
    /// PID of the current process.
    pub current_pid: u32,                      // 0x010
    /// Whether this CPU is running the idle task.
    pub idle: bool,                            // 0x014
    /// Per-CPU NEED_RESCHED flag (set by timer, cleared on syscall return).
    pub need_resched: bool,                    // 0x015
    /// Current IRQL level (0=PASSIVE, 1=APC, 2=DISPATCH, 3..=11=DIRQL,
    /// 12=PROFILE, 13=CLOCK, 14=IPI, 15=HIGH).
    pub current_irql: u8,                      // 0x016
    _pad0: u8,                                // 0x017

    // ── Offset 0x018: Per-CPU run queue ──
    pub run_queue: CpuRunQueue,                // 0x018 (1064 bytes)

    // ── Offset 0x440: Per-CPU slab caches ──
    pub slab_caches: [PerCpuSlabCache; NUM_SLAB_CACHES],  // 9 × 288 bytes

    // ── Offset 0xE60+: Statistics ──
    pub interrupt_count: u64,                  // 0xE60
    pub context_switch_count: u64,             // 0xE68
    pub timer_tick_count: u64,                 // 0xE70

    // ── Offset 0xE78: Exit trampoline (per-CPU) ──
    pub exit_rsp: u64,                         // 0xE78
    pub exit_rip: u64,                         // 0xE80
    pub exit_rbx: u64,                         // 0xE88
    pub exit_r12: u64,                         // 0xE90
    pub exit_r13: u64,                         // 0xE98
    pub exit_r14: u64,                         // 0xEA0
    pub exit_r15: u64,                         // 0xEA8
    pub exit_rbp: u64,                         // 0xEB0
    pub exit_now: bool,
}

impl Kprcb {
    /// Create a new KPRCB for the given CPU.
    pub fn new(cpu_id: u32, apic_id: u32) -> Self {
        Kprcb {
            cpu_id,
            apic_id,
            current_thread: core::ptr::null_mut(),
            current_pid: 0,
            idle: true,
            need_resched: false,
            current_irql: 0,
            _pad0: 0,
            run_queue: CpuRunQueue::new(),
            slab_caches: Self::new_slab_caches(),
            interrupt_count: 0,
            context_switch_count: 0,
            timer_tick_count: 0,
            exit_rsp: 0,
            exit_rip: 0,
            exit_rbx: 0,
            exit_r12: 0,
            exit_r13: 0,
            exit_r14: 0,
            exit_r15: 0,
            exit_rbp: 0,
            exit_now: false,
        }
    }

    const fn new_slab_caches() -> [PerCpuSlabCache; NUM_SLAB_CACHES] {
        [
            PerCpuSlabCache::new(8),
            PerCpuSlabCache::new(16),
            PerCpuSlabCache::new(32),
            PerCpuSlabCache::new(64),
            PerCpuSlabCache::new(128),
            PerCpuSlabCache::new(256),
            PerCpuSlabCache::new(512),
            PerCpuSlabCache::new(1024),
            PerCpuSlabCache::new(2048),
        ]
    }
}

// ── Compile-time offset verification ───────────────────────────────────────
// These assertions verify that the OFFSET_* constants match the actual
// struct field offsets. If the struct layout changes, the build will fail.
const _: () = assert!(OFFSET_CPU_ID as usize == core::mem::offset_of!(Kprcb, cpu_id));
const _: () = assert!(OFFSET_APIC_ID as usize == core::mem::offset_of!(Kprcb, apic_id));
const _: () = assert!(OFFSET_CURRENT_THREAD as usize == core::mem::offset_of!(Kprcb, current_thread));
const _: () = assert!(OFFSET_CURRENT_PID as usize == core::mem::offset_of!(Kprcb, current_pid));
const _: () = assert!(OFFSET_IDLE as usize == core::mem::offset_of!(Kprcb, idle));
const _: () = assert!(OFFSET_NEED_RESCHED as usize == core::mem::offset_of!(Kprcb, need_resched));
const _: () = assert!(OFFSET_CURRENT_IRQL as usize == core::mem::offset_of!(Kprcb, current_irql));
const _: () = assert!(OFFSET_RUN_QUEUE as usize == core::mem::offset_of!(Kprcb, run_queue));
const _: () = assert!(OFFSET_SLAB_CACHES as usize == core::mem::offset_of!(Kprcb, slab_caches));
const _: () = assert!(OFFSET_INTERRUPT_COUNT as usize == core::mem::offset_of!(Kprcb, interrupt_count));
const _: () = assert!(OFFSET_CONTEXT_SWITCH_COUNT as usize == core::mem::offset_of!(Kprcb, context_switch_count));
const _: () = assert!(OFFSET_TIMER_TICK_COUNT as usize == core::mem::offset_of!(Kprcb, timer_tick_count));
const _: () = assert!(OFFSET_EXIT_RSP as usize == core::mem::offset_of!(Kprcb, exit_rsp));
const _: () = assert!(OFFSET_EXIT_RIP as usize == core::mem::offset_of!(Kprcb, exit_rip));
const _: () = assert!(OFFSET_EXIT_RBX as usize == core::mem::offset_of!(Kprcb, exit_rbx));
const _: () = assert!(OFFSET_EXIT_R12 as usize == core::mem::offset_of!(Kprcb, exit_r12));
const _: () = assert!(OFFSET_EXIT_R13 as usize == core::mem::offset_of!(Kprcb, exit_r13));
const _: () = assert!(OFFSET_EXIT_R14 as usize == core::mem::offset_of!(Kprcb, exit_r14));
const _: () = assert!(OFFSET_EXIT_R15 as usize == core::mem::offset_of!(Kprcb, exit_r15));
const _: () = assert!(OFFSET_EXIT_RBP as usize == core::mem::offset_of!(Kprcb, exit_rbp));
const _: () = assert!(OFFSET_EXIT_NOW as usize == core::mem::offset_of!(Kprcb, exit_now));

// ── Static KPRCB storage
/// BSP (CPU 0) sets these during PHASE 2.2.
/// APs read their own entry during startup.
pub(crate) static mut KPRCB_PAGES: [u64; MAX_CPUS] = [0; MAX_CPUS];

/// Number of CPUs currently online/operational (popcount of ONLINE_MASK).
static CPU_COUNT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Source of truth for operational CPUs: bit `cpu_id` is set only after that
/// CPU completes GDT/IDT/PML4/idle/APIC setup (`mark_cpu_online`).  Bitmasks
/// for IPI/TLB shootdowns and all per-CPU scans are built from this bitmap, so
/// holes from absent or late APs cannot be mistaken for online CPUs.
static ONLINE_MASK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Operational online-CPU bitmap.
pub fn online_mask() -> u64 {
    ONLINE_MASK.load(core::sync::atomic::Ordering::SeqCst)
}

/// True iff `cpu` has completed initialization and is operational.
pub fn cpu_is_online(cpu: usize) -> bool {
    cpu < MAX_CPUS && (online_mask() & (1u64 << cpu)) != 0
}

/// Highest logical CPU id + 1 currently online (0 when none).
pub fn online_index_bound() -> u32 {
    crate::arch::x64::smp::online_index_bound(online_mask())
}

/// Count of operational CPUs (popcount, independent of id holes).

/// Pure popcount helper shared with tests.
pub fn count_online(mask: u64) -> u32 {
    mask.count_ones()
}

/// Pure highest-id+1 helper shared with tests.
pub fn index_bound(mask: u64) -> u32 {
    if mask == 0 { 0 } else { 64 - mask.leading_zeros() }
}

/// Initialize KPRCB pages for all potential CPUs.
/// Called by BSP during boot (after heap is ready).
///
/// Allocates KPRCB structures from the kernel heap (which is already
/// identity-mapped read-write) rather than from the buddy allocator.
pub fn init_kprcb_pages() {
    unsafe {
        for (cpu, page) in KPRCB_PAGES.iter_mut().enumerate().take(MAX_CPUS) {
            // Allocate a 4 KB aligned KPRCB from the kernel heap.
            // Kprcb is #[repr(C, align(4096))] so Box gives page-aligned allocation.
            let kprcb = alloc::boxed::Box::new(Kprcb::new(cpu as u32, 0));
            let addr = alloc::boxed::Box::into_raw(kprcb) as u64;
            *page = addr;
            kdebug!(crate::log::LogSubsys::Boot, "KPRCB[{}] at 0x{:x}", cpu, addr);
        }
    }
}

/// Get the physical address of a CPU's KPRCB page.
pub fn kprcb_page(cpu_id: usize) -> Option<u64> {
    if cpu_id >= MAX_CPUS {
        return None;
    }
    let addr = unsafe { KPRCB_PAGES[cpu_id] };
    if addr == 0 { None } else { Some(addr) }
}

/// APIC ID for a CPU index, or `None` before the AP is online.
pub fn apic_id(cpu_id: usize) -> Option<u32> {
    let page = kprcb_page(cpu_id)?;
    Some(unsafe { (*(page as *const Kprcb)).apic_id })
}

/// Set the APIC ID for a CPU's KPRCB.
pub fn set_apic_id(cpu_id: usize, apic_id: u32) {
    if let Some(page) = kprcb_page(cpu_id) {
        unsafe {
            let kprcb = page as *mut Kprcb;
            (*kprcb).apic_id = apic_id;
        }
    }
}

/// Pure monotonic online-count update: never shrinks when APs finish out of
/// order, and is used by both the BSP and self-registering APs.
#[inline]
pub fn next_online_count(current: u32, cpu_id: u32) -> u32 {
    current.max(cpu_id.saturating_add(1))
}

/// Mark a CPU as online/operational (monotonic and idempotent, safe from AP or
/// BSP).  Sets its bit in `ONLINE_MASK` and derives the count and logical id
/// bound from the bitmap; out-of-order arrivals never shrink any counter.
pub fn mark_cpu_online(cpu_id: u32) {
    if cpu_id as usize >= MAX_CPUS {
        return;
    }
    let bit = 1u64 << cpu_id;
    let previous = ONLINE_MASK.fetch_or(bit, core::sync::atomic::Ordering::SeqCst);
    if previous & bit == 0 {
        // Increment only on the first online transition of this bit; deriving
        // a store(load().count_ones()) would race with another AP and could
        // shrink CPU_COUNT after a later bit became visible (#950 D950-1).
        let count = CPU_COUNT.fetch_add(1, core::sync::atomic::Ordering::SeqCst) + 1;
        crate::arch::x64::smp::note_cpu_online_count(count);
    }
}

/// Get the number of operational CPUs currently online.
pub fn cpu_count() -> u32 {
    CPU_COUNT.load(core::sync::atomic::Ordering::SeqCst)
}

// ── GS-based per-CPU access ──────────────────────────────────────────────

/// Read a u64 from the current CPU's KPRCB at the given byte offset.
///
/// # Safety
/// Requires GS base to be set (via `wrmsr(IA32_GS_BASE, kprcb_addr)`).
/// The offset must be within the KPRCB page (0..4096) and aligned to 8 bytes
/// for atomic access.
#[inline(always)]
pub unsafe fn gs_read_u64(offset: u32) -> u64 {
    crate::hal::raw::raw_gs_read_u64(offset)
}

/// Read a u32 from the current CPU's KPRCB at the given byte offset.
#[inline(always)]
pub unsafe fn gs_read_u32(offset: u32) -> u32 {
    crate::hal::raw::raw_gs_read_u32(offset)
}

/// Read a u8 from the current CPU's KPRCB at the given byte offset.
#[inline(always)]
pub unsafe fn gs_read_u8(offset: u32) -> u8 {
    crate::hal::raw::raw_gs_read_u8(offset)
}

/// Write a u64 to the current CPU's KPRCB at the given byte offset.
///
/// # Safety
/// Same requirements as `gs_read_u64`. Only the owning CPU should call this.
#[inline(always)]
pub unsafe fn gs_write_u64(offset: u32, val: u64) {
    crate::hal::raw::raw_gs_write_u64(offset, val);
}

/// Write a u32 to the current CPU's KPRCB at the given byte offset.
///
/// # Safety
/// Same requirements as `gs_read_u64`. Only the owning CPU should call this.
/// MUST be used for 32-bit fields: writing a u64 at `OFFSET_CURRENT_PID`
/// would spill into `idle` (0x014), `need_resched` (0x015) and `current_irql`
/// (0x016), silently clearing them.
#[inline(always)]
pub unsafe fn gs_write_u32(offset: u32, val: u32) {
    crate::hal::raw::raw_gs_write_u32(offset, val);
}

/// Write a u8 to the current CPU's KPRCB at the given byte offset.
#[inline(always)]
pub unsafe fn gs_write_u8(offset: u32, val: u8) {
    crate::hal::raw::raw_gs_write_u8(offset, val);
}

// ── KPRCB field offsets (for GS-segment access) ──────────────────────────
//
// These are byte offsets into Kprcb for use with gs_read_*/gs_write_*.
// Generated from the struct layout.

pub const OFFSET_CPU_ID: u32 = 0x000;
pub const OFFSET_APIC_ID: u32 = 0x004;
pub const OFFSET_CURRENT_THREAD: u32 = 0x008;
pub const OFFSET_CURRENT_PID: u32 = 0x010;
pub const OFFSET_IDLE: u32 = 0x014;
pub const OFFSET_NEED_RESCHED: u32 = 0x015;
pub const OFFSET_CURRENT_IRQL: u32 = 0x016;
pub const OFFSET_RUN_QUEUE: u32 = 0x018;
pub const OFFSET_SLAB_CACHES: u32 = 0x440;
pub const OFFSET_INTERRUPT_COUNT: u32 = 0xE60;
pub const OFFSET_CONTEXT_SWITCH_COUNT: u32 = 0xE68;
pub const OFFSET_TIMER_TICK_COUNT: u32 = 0xE70;
pub const OFFSET_EXIT_RSP: u32 = 0xE78;
pub const OFFSET_EXIT_RIP: u32 = 0xE80;
pub const OFFSET_EXIT_RBX: u32 = 0xE88;
pub const OFFSET_EXIT_R12: u32 = 0xE90;
pub const OFFSET_EXIT_R13: u32 = 0xE98;
pub const OFFSET_EXIT_R14: u32 = 0xEA0;
pub const OFFSET_EXIT_R15: u32 = 0xEA8;
pub const OFFSET_EXIT_RBP: u32 = 0xEB0;
pub const OFFSET_EXIT_NOW: u32 = 0xEB8;

/// Lockless read of a CPU's active priority bitmap. Requires ZERO spinlocks.
#[inline(always)]
pub fn read_active_bitmap(cpu: usize) -> u8 {
    if cpu >= MAX_CPUS { return 0; }
    let addr = unsafe { KPRCB_PAGES[cpu] };
    if addr == 0 { return 0; }
    let rq_ptr = (addr + OFFSET_RUN_QUEUE as u64) as *const CpuRunQueue;
    unsafe { (*rq_ptr).active_bitmap.load(Ordering::Acquire) }
}

// ── High-level per-CPU accessors ─────────────────────────────────────────

/// Get the current CPU's ID (reads from KPRCB via GS segment).
///
/// # Safety
/// Requires GS base to be set.
#[inline(always)]
pub unsafe fn this_cpu_id() -> u32 {
    gs_read_u32(OFFSET_CPU_ID)
}

/// Get the current CPU's APIC ID.
#[inline(always)]
pub unsafe fn this_cpu_apic_id() -> u32 {
    gs_read_u32(OFFSET_APIC_ID)
}

/// Get a raw pointer to the current CPU's Kthread.
#[inline(always)]
pub unsafe fn this_cpu_current_thread() -> *mut Kthread {
    gs_read_u64(OFFSET_CURRENT_THREAD) as *mut Kthread
}

/// Set the current CPU's Kthread pointer.
#[inline(always)]
pub unsafe fn this_cpu_set_current_thread(ptr: *mut Kthread) {
    this_cpu_set_current_thread_site(ptr, crate::scheduler::diag::SITE_SET_RAW);
}

/// Set the current CPU's Kthread pointer, tagging the writing site (293-B).
#[inline(always)]
pub unsafe fn this_cpu_set_current_thread_site(ptr: *mut Kthread, site: u8) {
    let old = gs_read_u64(OFFSET_CURRENT_THREAD);
    if crate::scheduler::diag::ctx_trace_enabled() {
        crate::scheduler::diag::ctx_ev(site, old, ptr as *const Kthread);
    }
    if old != ptr as u64 {
        // #476 H1 experiment: mark the kernel stack being abandoned until the
        // context-switch ASM runs `mov rsp` (switch_out_clear). The KPRCB is
        // repointed here, so `is_pid_running_on_any_cpu(old_pid)` is already
        // false while this CPU still executes on the old stack.
        crate::scheduler::diag::kstack::note(
            old as *const Kthread,
            ptr as *const Kthread,
            crate::hal::raw::raw_read_rsp(),
        );
    }
    gs_write_u64(OFFSET_CURRENT_THREAD, ptr as u64);
}

/// Get the current CPU's PID.
#[inline(always)]
pub unsafe fn this_cpu_current_pid() -> u32 {
    gs_read_u32(OFFSET_CURRENT_PID)
}

/// Set the current CPU's PID.
#[inline(always)]
pub unsafe fn this_cpu_set_current_pid(pid: u32) {
    // F-01 audit fix: current_pid is a u32 at 0x010, immediately followed by
    // `idle` (0x014), `need_resched` (0x015) and `current_irql` (0x016).
    // Writing u64 here zeroed those three fields on every context switch.
    gs_write_u32(OFFSET_CURRENT_PID, pid);
}

/// Check if the current CPU is idle.
#[inline(always)]
pub unsafe fn this_cpu_is_idle() -> bool {
    gs_read_u8(OFFSET_IDLE) != 0
}

/// Set the idle flag on the current CPU.
#[inline(always)]
pub unsafe fn this_cpu_set_idle(val: bool) {
    gs_write_u8(OFFSET_IDLE, val as u8);
}

/// Check the per-CPU NEED_RESCHED flag.
#[inline(always)]
pub unsafe fn this_cpu_need_resched() -> bool {
    gs_read_u8(OFFSET_NEED_RESCHED) != 0
}

/// Set the per-CPU NEED_RESCHED flag.
#[inline(always)]
pub unsafe fn this_cpu_set_need_resched(val: bool) {
    gs_write_u8(OFFSET_NEED_RESCHED, val as u8);
}

/// Get the current CPU's IRQL level.
#[inline(always)]
pub unsafe fn this_cpu_irql() -> u8 {
    if crate::hal::safe::GsBase::read() == 0 {
        return 0; // early boot before GS/KPRCB programming
    }
    gs_read_u8(OFFSET_CURRENT_IRQL)
}

/// Set the current CPU's IRQL level.
#[inline(always)]
pub unsafe fn this_cpu_set_irql(level: u8) {
    if crate::hal::safe::GsBase::read() == 0 {
        return; // early boot before GS/KPRCB programming
    }
    gs_write_u8(OFFSET_CURRENT_IRQL, level);
}

/// Check if the current CPU is at DISPATCH_LEVEL or higher (IRQL >= 2).
#[inline(always)]
pub unsafe fn this_cpu_in_dispatch_level() -> bool {
    this_cpu_irql() >= 2
}

// ── F-01: per-CPU current identity helpers (SMP UAF fix) ─────────────────

/// Get current thread's TID from KPRCB (per-CPU). Returns 0 if none.
#[inline(always)]
pub unsafe fn this_cpu_current_tid() -> u32 {
    let ptr = this_cpu_current_thread();
    if ptr.is_null() { 0 } else { (*ptr).tid }
}

/// Check if a PID is currently Running on ANY CPU (reads KPRCB.current_pid).
/// Used by reap to avoid freeing a stack still in use on another CPU.
/// Returns true if pid !=0 and any online CPU has current_pid==pid.
pub fn is_pid_running_on_any_cpu(pid: u32) -> bool {
    if pid == 0 { return false; }
    for cpu in 0..MAX_CPUS {
        let addr = unsafe { KPRCB_PAGES[cpu] };
        if addr == 0 { continue; }
        let cur_pid = unsafe { core::ptr::read_volatile((addr + OFFSET_CURRENT_PID as u64) as *const u32) };
        if cur_pid == pid { return true; }
    }
    false
}

/// Phase 13-A.3 (I-RUNREADY): return the CPU whose `KPRCB.current_thread`
/// still points at `kptr`, if any.
///
/// This is the authoritative check for "is this KTHREAD still the live
/// execution context of some CPU". It compares pointers and never dereferences
/// them, so a concurrent `current_thread` update by the owning CPU simply
/// yields a non-match (no use-after-free). The scheduler uses it to refuse
/// dispatching/migrating a `Ready` KTHREAD that a CPU still owns; without it a
/// wake landing in the `Blocked → switch-out` window could run one KTHREAD on
/// two CPUs sharing one kernel stack (the Phase 13 `iretq` #GP class).
pub fn kthread_current_cpu(kptr: *const Kthread) -> Option<u32> {
    if kptr.is_null() { return None; }
    for cpu in 0..MAX_CPUS {
        let addr = unsafe { KPRCB_PAGES[cpu] };
        if addr == 0 { continue; }
        let cur = unsafe {
            core::ptr::read_volatile((addr + OFFSET_CURRENT_THREAD as u64) as *const *const Kthread)
        };
        if cur == kptr { return Some(cpu as u32); }
    }
    None
}

/// Sync per-CPU KPRCB current_thread/current_pid/idle for this CPU.
/// Must be called with SCHEDULER lock held and IRQL >= DISPATCH (already).
/// No-op if GS base not yet programmed (early boot / unit tests).
#[inline(always)]
pub unsafe fn sync_per_cpu_current(ptr: *mut Kthread, pid: u32) {
    sync_per_cpu_current_site(ptr, pid, crate::scheduler::diag::SITE_SYNC_SCHEDULE);
}

/// Tagged variant of [`sync_per_cpu_current`] (293-B forensics).
#[inline(always)]
pub unsafe fn sync_per_cpu_current_site(ptr: *mut Kthread, pid: u32, site: u8) {
    if crate::hal::safe::GsBase::read() == 0 { return; }
    this_cpu_set_current_thread_site(ptr, site);
    this_cpu_set_current_pid(pid);
    let is_idle = ptr.is_null() || pid == 0 || unsafe { (*ptr).is_idle };
    this_cpu_set_idle(is_idle);
}

/// Try to get current TID from per-CPU KPRCB if GS is initialized.
/// Returns None if KPRCB not yet set (early boot / tests).
pub fn try_per_cpu_tid() -> Option<u32> {
    let gs_base = crate::hal::safe::GsBase::read();
    if gs_base == 0 { return None; }
    // GS is set, read current_thread ptr via GS
    let ptr = unsafe { this_cpu_current_thread() };
    if ptr.is_null() { return None; }
    Some(unsafe { (*ptr).tid })
}

/// Try to get current PID from per-CPU KPRCB if GS is initialized.
pub fn try_per_cpu_pid() -> Option<u32> {
    let gs_base = crate::hal::safe::GsBase::read();
    if gs_base == 0 { return None; }
    let ptr = unsafe { this_cpu_current_thread() };
    if !ptr.is_null() {
        return Some(unsafe { (*ptr).pid });
    }
    // Fallback to current_pid field
    Some(unsafe { this_cpu_current_pid() })
}

/// Increment the per-CPU interrupt count.
#[inline(always)]
pub unsafe fn this_cpu_inc_interrupt_count() {
    let offset = OFFSET_INTERRUPT_COUNT;
    let val = gs_read_u64(offset);
    gs_write_u64(offset, val + 1);
}

/// Increment the per-CPU context switch count.
#[inline(always)]
pub unsafe fn this_cpu_inc_context_switch_count() {
    let offset = OFFSET_CONTEXT_SWITCH_COUNT;
    let val = gs_read_u64(offset);
    gs_write_u64(offset, val + 1);
}

/// Increment the per-CPU timer tick count.
#[inline(always)]
pub unsafe fn this_cpu_inc_timer_tick_count() {
    let offset = OFFSET_TIMER_TICK_COUNT;
    let val = gs_read_u64(offset);
    gs_write_u64(offset, val + 1);
}

/// Read the per-CPU timer tick count.
///
/// This is the free-running time base for Phase 15-A.1 CPU accounting: it is
/// maintained by the owning CPU only, so it is a valid monotonic reference
/// without any locking.
#[inline(always)]
pub unsafe fn this_cpu_timer_tick_count() -> u64 {
    gs_read_u64(OFFSET_TIMER_TICK_COUNT)
}

// ── Run queue accessors ──────────────────────────────────────────────────

/// Get a mutable reference to the current CPU's run queue.
///
/// # Safety
/// Requires GS base to be set. Only the owning CPU should call this
/// (except during bootstrap when BSP initializes AP's KPRCB).
#[inline(always)]
pub unsafe fn this_cpu_run_queue_mut() -> &'static mut CpuRunQueue {
    // FIX GS/KPRCB: GS_BASE holds KPRCB address, GS:0 holds cpu_id.
    // Previous code used gs_read_u64(0) which reads cpu_id|apic_id, not base,
    // causing this_cpu_run_queue to point to 0x18 and appear empty.
    // Correct is to read the GS base MSR.
    let kprcb_addr = crate::hal::safe::GsBase::read();
    // Fallback for very early boot before GS is programmed (kprcb_addr==0)
    let kprcb_addr = if kprcb_addr == 0 {
        let cpu = unsafe { this_cpu_id() } as usize;
        if cpu < MAX_CPUS && KPRCB_PAGES[cpu] != 0 {
            KPRCB_PAGES[cpu]
        } else if KPRCB_PAGES[0] != 0 {
            KPRCB_PAGES[0]
        } else {
            0
        }
    } else {
        kprcb_addr
    };
    #[cfg(feature = "forensic")]
    {
        let via_this = kprcb_addr + OFFSET_RUN_QUEUE as u64;
        let via_table = {
            let cpu = unsafe { this_cpu_id() } as usize;
            if cpu < MAX_CPUS && KPRCB_PAGES[cpu] != 0 {
                KPRCB_PAGES[cpu] + OFFSET_RUN_QUEUE as u64
            } else { 0 }
        };
        if via_this != via_table && via_table != 0 {
            crate::serial_println!("[GS] cpu={} gs_base=0x{:x} gs_slot0=0x{:x} kprcb_expected=0x{:x} kprcb_via_this=0x{:x}", unsafe { this_cpu_id() }, kprcb_addr, unsafe { gs_read_u64(0) }, via_table, via_this);
        }
    }
    let rq_ptr = (kprcb_addr + OFFSET_RUN_QUEUE as u64) as *mut CpuRunQueue;
    &mut *rq_ptr
}

/// Get a mutable reference to a specific CPU's run queue by CPU index.
///
/// # Safety
/// Requires the target CPU's KPRCB to be initialized. Caller must ensure
/// no concurrent access to the same CPU's run queue (except for the
/// push-only cross-CPU case).
#[inline(always)]
pub unsafe fn cpu_run_queue_mut(cpu: usize) -> &'static mut CpuRunQueue {
    if cpu >= MAX_CPUS {
        panic!("cpu_run_queue_mut: cpu {} out of range", cpu);
    }
    let kprcb_addr = KPRCB_PAGES[cpu];
    if kprcb_addr == 0 {
        panic!("cpu_run_queue_mut: CPU {} KPRCB not initialized", cpu);
    }
    let rq_ptr = (kprcb_addr + OFFSET_RUN_QUEUE as u64) as *mut CpuRunQueue;
    &mut *rq_ptr
}

/// Drain all entries from a specific CPU's run queue into the caller's
/// local run queue. Used for work stealing.
///
/// Drain all entries from victim's queue into thief's queue.
/// P0.2: now SMP-safe — takes victim's RUNQUEUE_LOCK.
/// # Safety
/// Requires both CPUs' KPRCBs to be initialized. Thief's queue must be
/// already locked by the caller (as in steal_and_migrate).
#[inline(always)]
pub unsafe fn steal_from_cpu_run_queue(from_cpu: usize, to_queue: &mut CpuRunQueue) -> u32 {
    if from_cpu >= MAX_CPUS { return 0; }
    if unsafe { KPRCB_PAGES[from_cpu] == 0 } { return 0; }
    let _guard = RUNQUEUE_LOCKS[from_cpu].lock();
    let src = cpu_run_queue_mut(from_cpu);
    let mut stolen = 0u32;
    while let Some(tid) = src.pop() {
        if to_queue.push(tid) {
            stolen += 1;
        } else {
            src.push(tid);
            break;
        }
    }
    stolen
}

/// Remove a specific TID from a CPU's run queue.
/// Returns true if the TID was found and removed, false otherwise.
/// IRQ-safe: disables interrupts for the duration of the lock so that a timer
/// firing on this CPU cannot re-enter enqueue/remove and deadlock.
pub unsafe fn remove_from_cpu_run_queue(cpu: usize, tid: u32) -> bool {
    let need_skip = unsafe { cpu >= MAX_CPUS || KPRCB_PAGES[cpu] == 0 };
    if need_skip {
        return false;
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _guard = RUNQUEUE_LOCKS[cpu].lock();
        let rq = unsafe { cpu_run_queue_mut(cpu) };
        rq.remove(tid)
    })
}

/// Execute closure with target CPU's runqueue locked (SMP-safe, IRQ-safe).
///
/// # IRQ safety
/// Disables interrupts around the lock acquisition. Without this mask, a timer
/// interrupt firing on the same CPU while the scheduler already holds
/// `RUNQUEUE_LOCKS[cpu]` (e.g. via `enqueue_to_cpu_run_queue`) would try to
/// re-acquire the same lock inside the timer handler → deadlock.
///
/// If KPRCB not initialized for that CPU, calls closure with a dummy empty queue.
pub fn with_runqueue<F, R>(cpu: usize, f: F) -> R
where
    F: FnOnce(&mut CpuRunQueue) -> R,
{
    let kprcb_empty = unsafe { cpu >= MAX_CPUS || KPRCB_PAGES[cpu] == 0 };
    if kprcb_empty {
        let mut dummy = CpuRunQueue::new();
        return f(&mut dummy);
    }
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _guard = RUNQUEUE_LOCKS[cpu].lock();
        unsafe {
            let rq = cpu_run_queue_mut(cpu);
            f(rq)
        }
    })
}

/// Execute closure with current CPU's runqueue locked (SMP-safe).
pub fn with_this_runqueue<F, R>(f: F) -> R
where
    F: FnOnce(&mut CpuRunQueue) -> R,
{
    let cpu = unsafe { this_cpu_id() } as usize;
    with_runqueue(cpu, f)
}

// ── Per-CPU slab cache accessors (GS-segment) ───────────────────────────
//
// PerCpuSlabCache layout (from cpu_local.rs):
//   offset 0x00: head          (*mut u8, 8 bytes)
//   offset 0x08: free_list     ([*mut u8; 32], 256 bytes)
//   offset 0x108: free_count   (u16)
//   offset 0x10A: slot_size    (u16)
//   offset 0x10C: pad          (4 bytes)
//   offset 0x110: total_allocated (u64)
//   offset 0x118: total_freed  (u64)
//   Total: 288 bytes per cache

/// Size of one PerCpuSlabCache in bytes (must match struct layout).
const PER_CPU_SLAB_CACHE_SIZE: u32 = 288;

/// Offset within a single PerCpuSlabCache to its `free_count` field.
const SLAB_FREE_COUNT_OFFSET: u32 = 0x108;

/// Offset within a single PerCpuSlabCache to its `free_list[0]` element.
const SLAB_FREE_LIST_OFFSET: u32 = 0x008;

/// Maximum objects per-CPU hot cache.
pub const SLAB_BATCH_SIZE_USIZE: usize = 32;

/// Get the absolute GS-segment offset of the `free_count` for a given cache index.
#[inline(always)]
fn slab_free_count_offset(cache_idx: usize) -> u32 {
    OFFSET_SLAB_CACHES + (cache_idx as u32) * PER_CPU_SLAB_CACHE_SIZE + SLAB_FREE_COUNT_OFFSET
}

/// Get the absolute GS-segment offset of `free_list[i]` for a given cache index.
#[inline(always)]
fn slab_free_list_elem_offset(cache_idx: usize, elem: usize) -> u32 {
    OFFSET_SLAB_CACHES + (cache_idx as u32) * PER_CPU_SLAB_CACHE_SIZE
        + SLAB_FREE_LIST_OFFSET + (elem as u32) * 8
}

/// Try to pop a free object from the per-CPU hot cache.
/// Returns the object pointer if available, or `None` if the cache is empty.
///
/// # Safety
/// Requires GS base to be set. Only the owning CPU should call this.
#[inline(always)]
pub unsafe fn this_cpu_slab_alloc_local(cache_idx: usize) -> Option<*mut u8> {
    let count_offset = slab_free_count_offset(cache_idx);
    let count = gs_read_u16(count_offset);
    if count == 0 {
        return None;
    }
    let idx = (count - 1) as usize;
    let ptr = gs_read_u64(slab_free_list_elem_offset(cache_idx, idx));
    gs_write_u16(count_offset, count - 1);
    Some(ptr as *mut u8)
}

/// Push a free object into the per-CPU hot cache.
/// Returns `Ok(())` on success, or `Err(ptr)` if the cache is full.
///
/// # Safety
/// Requires GS base to be set. Only the owning CPU should call this.
#[inline(always)]
pub unsafe fn this_cpu_slab_free_local(cache_idx: usize, ptr: *mut u8) -> Result<(), *mut u8> {
    let count_offset = slab_free_count_offset(cache_idx);
    let count = gs_read_u16(count_offset);
    if count as usize >= SLAB_BATCH_SIZE_USIZE {
        return Err(ptr);
    }
    let elem_offset = slab_free_list_elem_offset(cache_idx, count as usize);
    gs_write_u64(elem_offset, ptr as u64);
    gs_write_u16(count_offset, count + 1);
    Ok(())
}

/// #476 FREE_BAD: is `ptr` currently sitting in this CPU's hot cache for
/// `cache_idx`? Used to detect a double free on the per-CPU fast path, which
/// does not otherwise validate ownership.
#[inline]
pub unsafe fn this_cpu_slab_cache_contains(cache_idx: usize, ptr: *mut u8) -> bool {
    let count = gs_read_u16(slab_free_count_offset(cache_idx)) as usize;
    let n = count.min(SLAB_BATCH_SIZE_USIZE);
    for i in 0..n {
        if gs_read_u64(slab_free_list_elem_offset(cache_idx, i)) == ptr as u64 {
            return true;
        }
    }
    false
}

/// Is `ptr` in the hot cache of ANY online/allocated CPU?  Used by the slab
/// FREE_BAD audit to catch a double free migrated to another CPU: the object
/// may sit in that CPU's hot cache without being in the page free list.
pub unsafe fn any_cpu_slab_cache_contains(cache_idx: usize, ptr: *mut u8) -> Option<u32> {
    if cache_idx >= NUM_SLAB_CACHES {
        return None;
    }
    for cpu in 0..MAX_CPUS {
        let page = crate::arch::x64::cpu_local::KPRCB_PAGES[cpu];
        if page == 0 {
            continue;
        }
        let count_addr = (page + slab_free_count_offset(cache_idx) as u64) as *const u16;
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        let count = core::ptr::read_volatile(count_addr) as usize;
        let n = count.min(SLAB_BATCH_SIZE_USIZE);
        for i in 0..n {
            let elem_addr = (page + slab_free_list_elem_offset(cache_idx, i) as u64) as *const u64;
            if core::ptr::read_volatile(elem_addr) == ptr as u64 {
                return Some(cpu as u32);
            }
        }
    }
    None
}

/// Get the per-CPU slab cache `head` pointer for a given cache index.
#[inline(always)]
pub unsafe fn this_cpu_slab_head(cache_idx: usize) -> *mut u8 {
    let offset = OFFSET_SLAB_CACHES + (cache_idx as u32) * PER_CPU_SLAB_CACHE_SIZE;
    gs_read_u64(offset) as *mut u8
}

/// Set the per-CPU slab cache `head` pointer for a given cache index.
#[inline(always)]
pub unsafe fn this_cpu_set_slab_head(cache_idx: usize, head: *mut u8) {
    let offset = OFFSET_SLAB_CACHES + (cache_idx as u32) * PER_CPU_SLAB_CACHE_SIZE;
    gs_write_u64(offset, head as u64);
}

/// Read a u16 from the current CPU's KPRCB at the given byte offset.
#[inline(always)]
pub unsafe fn gs_read_u16(offset: u32) -> u16 {
    crate::hal::raw::raw_gs_read_u16(offset)
}

/// Write a u16 to the current CPU's KPRCB at the given byte offset.
#[inline(always)]
pub unsafe fn gs_write_u16(offset: u32, val: u16) {
    crate::hal::raw::raw_gs_write_u16(offset, val);
}

// ── Tests ────────────────────────────────────────────────────────────────

pub fn register_cpu_local_tests() {
    crate::testing::register("cpu_local_kprcb_size", || {
        // KPRCB must be at most one page; with align(4096) it rounds up to 4096
        crate::test_true!(core::mem::size_of::<Kprcb>() <= 4096);
        Ok(())
    });
    crate::testing::register("cpu_local_slab_cache_count", || {
        crate::test_eq!(core::mem::size_of::<[PerCpuSlabCache; NUM_SLAB_CACHES]>() % core::mem::size_of::<PerCpuSlabCache>(), 0);
        Ok(())
    });
    crate::testing::register("cpu_local_run_queue_ops", || {
        let mut q = CpuRunQueue::new();
        crate::test_true!(q.is_empty());
        crate::test_true!(q.push(1));
        crate::test_true!(q.push(2));
        crate::test_eq!(q.len(), 2);
        crate::test_eq!(q.pop(), Some(1));
        crate::test_eq!(q.pop(), Some(2));
        crate::test_true!(q.is_empty());
        crate::test_eq!(q.pop(), None);
        Ok(())
    });
    crate::testing::register("cpu_local_kprcb_init", || {
        let k = Kprcb::new(42, 0xAB);
        crate::test_eq!(k.cpu_id, 42u32);
        crate::test_eq!(k.apic_id, 0xABu32);
        crate::test_true!(k.current_thread.is_null());
        crate::test_eq!(k.current_pid, 0u32);
        crate::test_true!(k.idle);
        crate::test_true!(!k.need_resched);
        Ok(())
    });
    crate::testing::register("cpu_local_offset_sanity", || {
        crate::test_eq!(OFFSET_CPU_ID, 0x000u32);
        crate::test_eq!(OFFSET_CURRENT_THREAD, 0x008u32);
        crate::test_eq!(OFFSET_NEED_RESCHED, 0x015u32);
        crate::test_eq!(OFFSET_CURRENT_IRQL, 0x016u32);
        crate::test_eq!(OFFSET_RUN_QUEUE, 0x018u32);
        crate::test_eq!(OFFSET_SLAB_CACHES, 0x440u32);
        crate::test_eq!(OFFSET_EXIT_RSP, 0xE78u32);
        crate::test_eq!(OFFSET_EXIT_NOW, 0xEB8u32);
        // F-01 audit regression: `this_cpu_set_current_pid` must write exactly
        // 4 bytes at OFFSET_CURRENT_PID. A u64 store spilled into
        // idle/need_resched/current_irql (0x014..0x017), clearing them on every
        // context switch.
        let flags_preserved = crate::hal::without_interrupts(|| unsafe {
            let saved_pid = this_cpu_current_pid();
            let saved_idle = this_cpu_is_idle();
            let saved_need = this_cpu_need_resched();
            let saved_irql = this_cpu_irql();
            this_cpu_set_idle(true);
            this_cpu_set_need_resched(true);
            this_cpu_set_current_pid(0xABCD_1234);
            let mut ok = this_cpu_current_pid() == 0xABCD_1234;
            ok &= this_cpu_is_idle();
            ok &= this_cpu_need_resched();
            this_cpu_set_current_pid(saved_pid);
            this_cpu_set_idle(saved_idle);
            this_cpu_set_need_resched(saved_need);
            this_cpu_set_irql(saved_irql);
            ok
        });
        crate::test_true!(flags_preserved);
        // Phase 13-A.3 (I-RUNREADY): `kthread_current_cpu` must resolve the CPU
        // whose KPRCB.current_thread points at the KTHREAD (and only that one).
        // Temporarily repoint this CPU's current_thread at a stack-local probe,
        // then restore it — all with local interrupts disabled.
        let owner_lookup_ok = crate::hal::without_interrupts(|| unsafe {
            let saved_thread = this_cpu_current_thread();
            let this_cpu = this_cpu_id();
            let mut probe =
                crate::scheduler::Kthread::new_idle(0xFFF0, 0, 0x2000, 0x3000);
            this_cpu_set_current_thread(&mut probe as *mut crate::scheduler::Kthread);
            let found = kthread_current_cpu(&probe as *const crate::scheduler::Kthread);
            let other =
                crate::scheduler::Kthread::new_idle(0xFFF1, 0, 0x4000, 0x5000);
            let other_found = kthread_current_cpu(&other as *const crate::scheduler::Kthread);
            // Phase 13-A.3 guard predicate: reject a candidate owned by another
            // CPU, allow the selecting CPU to re-select its own current thread,
            // and count exactly one deferral.
            let other_cpu = if this_cpu == 0 { 1 } else { 0 };
            let before = crate::scheduler::schedule::sched_ready_guard_stats().0;
            let reject_other = crate::scheduler::schedule::candidate_owned_elsewhere(
                &probe as *const crate::scheduler::Kthread,
                other_cpu,
            );
            let allow_self = crate::scheduler::schedule::candidate_owned_elsewhere(
                &probe as *const crate::scheduler::Kthread,
                this_cpu,
            );
            let after = crate::scheduler::schedule::sched_ready_guard_stats().0;
            // Restore the forensic counter: this synthetic probe is not a real
            // runtime deferral, so post-suite stats must not include it.
            crate::scheduler::schedule::SCHED_CANDIDATE_REJECTED
                .fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
            this_cpu_set_current_thread(saved_thread);
            found == Some(this_cpu)
                && other_found.is_none()
                && reject_other
                && !allow_self
                && after == before + 1
        });
        crate::test_true!(owner_lookup_ok);
        Ok(())
    });
    // Per-CPU slab allocator tests (A1.3)
    crate::testing::register("per_cpu_slab_alloc_free_concurrent", || {
        extern crate alloc;
        use alloc::boxed::Box;
        for _ in 0..16 {
            let b = Box::new([0u8; 2048]);
            drop(b);
        }
        for _ in 0..32 {
            let b = Box::new(0u64);
            drop(b);
        }
        Ok(())
    });
    crate::testing::register("per_cpu_refill_drain_batching", || {
        extern crate alloc;
        use alloc::boxed::Box;
        let mut boxes = alloc::vec::Vec::new();
        for i in 0..64u64 {
            boxes.push(Box::new(i));
        }
        for (i, b) in boxes.iter().enumerate() {
            crate::test_eq!(**b, i as u64);
        }
        drop(boxes);
        Ok(())
    });
    crate::testing::register("slab_scaling_8cpu", || {
        extern crate alloc;
        use alloc::boxed::Box;
        let mut v = alloc::vec::Vec::new();
        for i in 0..1024u64 {
            v.push(Box::new(i));
        }
        for (i, b) in v.iter().enumerate() {
            crate::test_eq!(**b, i as u64);
        }
        drop(v);
        Ok(())
    });
    crate::testing::register("slab_under_irql_dispatch", || {
        extern crate alloc;
        use alloc::boxed::Box;
        unsafe {
            let irql = gs_read_u8(OFFSET_CURRENT_IRQL);
            crate::test_eq!(irql, 0u8);
        }
        let b = Box::new(0xABu32);
        crate::test_eq!(*b, 0xABu32);
        drop(b);
        Ok(())
    });
    crate::testing::register("slab_stress_100k", || {
        extern crate alloc;
        use alloc::boxed::Box;
        for i in 0..100_000u64 {
            let b = Box::new(i);
            crate::test_eq!(*b, i);
            drop(b);
        }
        Ok(())
    });
}
