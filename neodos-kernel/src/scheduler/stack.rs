//! Scheduler stack handling — extracted from mod.rs
use alloc::boxed::Box;
use core::sync::atomic::{AtomicU64, Ordering};
use crate::scheduler::types::{KERNEL_STACK_SIZE, STACK_CANARY};

pub(crate) use crate::scheduler::types::IDLE_STACK_SIZE;

/// Fixed BSP bootstrap stack top set by `_start` (`mov esp, 0x1FFF0000`).
/// Placed below the top 64 KiB of 512 MiB RAM that firmware commonly reports
/// as reserved, so the whole registered stack window lies in recorded RAM.
/// The boot stack grows down from here; memory init reserves at least 128 KiB
/// below the current RSP, so this exact registered window is disjoint from
/// buddy-managed frames and covers the whole boot/test call depth.
pub const BOOT_STACK_TOP: u64 = 0x1FFF_0000;
pub const BOOT_STACK_REGION_SIZE: usize = 128 * 1024;

// ── Lock-free live kernel-stack registry ────────────────────────────────
//
// Panic diagnostics may read only addresses inside an explicitly registered
// live stack allocation (Kthread stacks, AP/bootstrap/idle/IST stacks), never
// arbitrary kernel heap. Each slot is seqlock-protected: odd = update in
// progress, even nonzero = live, 0 = free. Writers are serialized by a normal
// spin lock; panic readers are lock-free and fail closed on instability.
const MAX_LIVE_STACKS: usize = 1200;
/// Largest registered stack span (covers the 128 KiB bootstrap window).
const MAX_LIVE_STACK_SPAN: u64 = 0x40000;
static LIVE_STACK_SEQ: [AtomicU64; MAX_LIVE_STACKS] =
    [const { AtomicU64::new(0) }; MAX_LIVE_STACKS];
static LIVE_STACK_BASE: [AtomicU64; MAX_LIVE_STACKS] =
    [const { AtomicU64::new(0) }; MAX_LIVE_STACKS];
static LIVE_STACK_TOP: [AtomicU64; MAX_LIVE_STACKS] =
    [const { AtomicU64::new(0) }; MAX_LIVE_STACKS];
static LIVE_STACK_NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
// IRQ-safe: stack creation/drop can happen in kernel workers and during
// timer-driven reclamation while other CPUs allocate stacks.
static LIVE_STACK_LOCK: crate::hal::x64::irql::IfMutex<()> =
    crate::hal::x64::irql::IfMutex::new(());

pub fn live_stack_count() -> usize {
    let _g = LIVE_STACK_LOCK.lock();
    (0..MAX_LIVE_STACKS).filter(|&i| LIVE_STACK_SEQ[i].load(Ordering::Acquire) != 0).count()
}

/// Register a verified live kernel stack `[base, top)`. Idempotent for the
/// same base/top; fails closed if the fixed registry is full or input invalid.
pub fn register_live_stack(base: u64, top: u64) -> bool {
    if base == 0 || top <= base || top - base > MAX_LIVE_STACK_SPAN {
        return false;
    }
    let _g = LIVE_STACK_LOCK.lock();
    // Already registered?
    for i in 0..MAX_LIVE_STACKS {
        let s = LIVE_STACK_SEQ[i].load(Ordering::Acquire);
        if s != 0 && s & 1 == 0
            && LIVE_STACK_BASE[i].load(Ordering::Relaxed) == base
            && LIVE_STACK_TOP[i].load(Ordering::Relaxed) == top
        {
            return true;
        }
    }
    let mut free_idx = None;
    for i in 0..MAX_LIVE_STACKS {
        if LIVE_STACK_SEQ[i].load(Ordering::Acquire) == 0 {
            free_idx = Some(i);
            break;
        }
    }
    let Some(i) = free_idx else { return false; };
    let seq = LIVE_STACK_NEXT_SEQ.fetch_add(2, Ordering::Relaxed);
    let odd = if seq == 0 || seq & 1 == 0 { seq | 1 } else { seq };
    LIVE_STACK_SEQ[i].store(odd, Ordering::Release);
    LIVE_STACK_BASE[i].store(base, Ordering::Relaxed);
    LIVE_STACK_TOP[i].store(top, Ordering::Relaxed);
    LIVE_STACK_SEQ[i].store(odd.wrapping_add(1), Ordering::Release);
    true
}

pub fn unregister_live_stack(base: u64) {
    if base == 0 {
        return;
    }
    let _g = LIVE_STACK_LOCK.lock();
    for i in 0..MAX_LIVE_STACKS {
        let s = LIVE_STACK_SEQ[i].load(Ordering::Acquire);
        if s != 0 && s & 1 == 0 && LIVE_STACK_BASE[i].load(Ordering::Relaxed) == base {
            LIVE_STACK_SEQ[i].store(0, Ordering::Release);
            LIVE_STACK_BASE[i].store(0, Ordering::Relaxed);
            LIVE_STACK_TOP[i].store(0, Ordering::Relaxed);
        }
    }
}

/// Lock-free panic-safe query: find a stable live stack fully containing
/// `[addr, addr + len)`. Returns `(base, top)` or `None` fail-closed.
pub fn live_stack_containing(addr: u64, len: u64) -> Option<(u64, u64)> {
    let end = addr.checked_add(len)?;
    if len == 0 || addr == 0 || end <= addr {
        return None;
    }
    for i in 0..MAX_LIVE_STACKS {
        let s1 = LIVE_STACK_SEQ[i].load(Ordering::Acquire);
        if s1 == 0 || s1 & 1 != 0 {
            continue;
        }
        let base = LIVE_STACK_BASE[i].load(Ordering::Relaxed);
        let top = LIVE_STACK_TOP[i].load(Ordering::Relaxed);
        let s2 = LIVE_STACK_SEQ[i].load(Ordering::Acquire);
        if s1 != s2 || s1 & 1 != 0 || base == 0 || top <= base || top - base > MAX_LIVE_STACK_SPAN {
            continue;
        }
        if addr >= base && end <= top {
            return Some((base, top));
        }
    }
    None
}

/// True when the whole `[base, top)` is currently registered live.
pub fn live_stack_range_matches(base: u64, top: u64) -> bool {
    if base == 0 || top <= base || top - base > MAX_LIVE_STACK_SPAN {
        return false;
    }
    match live_stack_containing(base, top - base) {
        Some((lo, hi)) => lo <= base && hi >= top,
        None => false,
    }
}

#[repr(align(16))]
pub struct AlignedKStack(pub [u8; KERNEL_STACK_SIZE]);

impl AlignedKStack {
    pub fn new_boxed() -> Box<Self> {
        Self::try_new_boxed().expect("AlignedKStack::new_boxed OOM")
    }

    pub fn try_new_boxed() -> Option<Box<Self>> {
        // Allocate the zeroed stack directly in the heap: constructing a
        // `[0u8; KERNEL_STACK_SIZE]` temporary on the caller's (also 16 KiB)
        // kernel stack overflows it when called from a spawned process.
        let layout = core::alloc::Layout::new::<Self>();
        let raw = unsafe { alloc::alloc::alloc_zeroed(layout) } as *mut AlignedKStack;
        if raw.is_null() {
            return None;
        }
        let mut stack = unsafe { Box::from_raw(raw) };
        let base = stack.0.as_mut_ptr() as u64;
        let top = base + KERNEL_STACK_SIZE as u64;
        if !register_live_stack(base, top) {
            return None;
        }
        unsafe {
            (stack.0.as_mut_ptr() as *mut u64).write(STACK_CANARY);
        }
        Some(stack)
    }
}

impl Drop for AlignedKStack {
    fn drop(&mut self) {
        unregister_live_stack(self.0.as_ptr() as u64);
    }
}

/// #348: address of the canary for a kernel stack described by its top and its
/// actual size. `None` when the top is a sentinel (0) or the size is 0.
///
/// The canary is the first word of the owned stack, i.e. `ks_top - size`. This
/// is a pure function so the bounds arithmetic can be unit-tested without
/// touching real memory.
#[inline]
pub fn kernel_stack_canary_addr(ks_top: u64, stack_size: usize) -> Option<u64> {
    if ks_top == 0 || stack_size == 0 {
        return None;
    }
    Some(ks_top.saturating_sub(stack_size as u64))
}

/// #348: validate the canary of a stack with an explicit `stack_size`.
///
/// `stack_size` is the owned span (`Kernel_stack_size` on a Kthread), not the
/// global `KERNEL_STACK_SIZE`: the idle threads own shorter stacks. The previous
/// implementation always subtracted `KERNEL_STACK_SIZE`, so for the 4 KiB
/// `IDLE_STACK` it read 12 KiB below the owned stack and reported a false
/// overflow.
pub fn check_kernel_stack_canary_sized(
    ks_top: u64,
    stack_size: usize,
    pid: u32,
    tid: u32,
    current_rsp: u64,
) {
    let Some(bottom) = kernel_stack_canary_addr(ks_top, stack_size) else { return };
    let canary = unsafe { *(bottom as *const u64) };
    if canary != STACK_CANARY {
        crate::serial_println!(
            "\n!!! CRITICAL KERNEL STACK OVERFLOW DETECTED !!!\n             PID={} TID={} ks_top=0x{:x} size={} current_rsp=0x{:x} bottom=0x{:x} canary=0x{:x} expected=0x{:x}",
            pid, tid, ks_top, stack_size, current_rsp, bottom, canary, STACK_CANARY
        );
        panic!("KERNEL STACK CANARY CORRUPTED FOR TID={}", tid);
    }
}

/// #476: is `rsp` inside the kernel stack described by `ks_top`/`stack_size`?
///
/// Used to reject storing a foreign stack pointer into a thread during the
/// window where `KPRCB.current_thread` has been repointed but the CPU is still
/// on the previous stack. Unknown stacks (`ks_top == 0`) are treated as valid
/// so legitimate saves are never blocked.
#[inline]
pub fn rsp_in_kernel_stack(ks_top: u64, stack_size: usize, rsp: u64) -> bool {
    if ks_top == 0 || stack_size == 0 {
        return true;
    }
    let base = ks_top.saturating_sub(stack_size as u64);
    rsp >= base && rsp < ks_top
}

/// #476: store the live `rsp` only when it lies on `k`'s own kernel stack.
///
/// During the `KPRCB.current_thread` → `mov rsp` transition the per-CPU
/// identity can be committed before the CPU has switched stacks; a save from
/// that window would store a foreign stack into `k.rsp` and corrupt the
/// thread's dispatch frame. The boot thread is exempt (it runs on the bootstrap
/// stack, not `boot_ks_top`).
#[inline]
pub fn save_live_rsp_checked(k: &mut crate::scheduler::Kthread, rsp: u64, site: &'static str) {
    if k.tid == crate::scheduler::BOOT_TID
        || rsp_in_kernel_stack(k.kernel_stack_top, k.kernel_stack_size, rsp)
    {
        k.rsp = rsp;
    } else {
        crate::raw_serial_println!(
            "[RSP_FOREIGN] site={} tid={} pid={} ks_top=0x{:x} ks_size={} rsp=0x{:x} k.cpu={} state={:?}",
            site, k.tid, k.pid, k.kernel_stack_top, k.kernel_stack_size, rsp, k.cpu, k.state);
    }
}

/// Backwards-compatible wrapper for callers that own a full `KERNEL_STACK_SIZE`
/// stack (heap-allocated kernel threads). Idle-aware callers use
/// [`check_kernel_stack_canary_sized`].
pub fn check_kernel_stack_canary(ks_top: u64, pid: u32, tid: u32, current_rsp: u64) {
    check_kernel_stack_canary_sized(ks_top, KERNEL_STACK_SIZE, pid, tid, current_rsp);
}

/// #348: initialize the canary at the bottom of a raw stack of the given size.
///
/// Used for the static per-CPU idle stacks, which are not `AlignedKStack` boxes
/// and therefore never received a canary. Must be called before the stack is
/// used.
pub fn init_raw_stack_canary(stack_bottom: *mut u8, stack_size: usize) {
    if stack_bottom.is_null() || stack_size < core::mem::size_of::<u64>() {
        return;
    }
    unsafe {
        (stack_bottom as *mut u64).write(STACK_CANARY);
    }
}

/// #348: initialize the BSP idle stack canary. Idempotent; called once during
/// `Scheduler::new` before the idle Kthread is published.
pub unsafe fn init_idle_stack_canary() {
    init_raw_stack_canary(IDLE_STACK.as_mut_ptr(), IDLE_STACK_SIZE);
}

/// The BSP idle thread's static stack. Shorter than `KERNEL_STACK_SIZE`; its
/// canary lives at [`IDLE_STACK`] itself.
pub static mut IDLE_STACK: [u8; IDLE_STACK_SIZE] = [0; IDLE_STACK_SIZE];

pub fn spawn_net_kthread(entry: u64) -> Option<u32> {
    crate::hal::without_interrupts(|| {
        crate::scheduler::current_scheduler()
            .lock()
            .spawn_kthread_named(entry, crate::scheduler::types::PRIORITY_NORMAL, "netpump")
    })
}

// Frame init helpers — preserved exactly (unsafe boundaries, alignment, layout)
pub(crate) fn init_ring0_frame(kernel_stack_top: u64, entry: u64) -> u64 {
    let mut sp = kernel_stack_top & !0xF;
    // Tests may hand a USER_ACCESSIBLE address as the synthetic stack; the
    // SMAP allow-window keeps the store legal on SMAP hardware (#639).
    crate::hal::safe::with_user_access(|| unsafe {
        let stack = sp as *mut u64;
        stack.offset(-1).write(0x10);
        stack.offset(-2).write(kernel_stack_top);
        stack.offset(-3).write(0x202);
        stack.offset(-4).write(0x08);
        stack.offset(-5).write(entry);
        for j in 6..21 {
            stack.offset(-(j as isize)).write(0);
        }
        sp -= 20 * 8;
    });
    sp
}

pub fn init_ring3_frame(kernel_stack_top: u64, entry: u64, user_stack_top: u64) -> u64 {
    let mut sp = kernel_stack_top & !0xF;
    // Tests (and the first process stack) may place this frame in the
    // USER_ACCESSIBLE window; Ring-0 stores need the SMAP allow-window (#639).
    crate::hal::safe::with_user_access(|| unsafe {
        let stack = sp as *mut u64;
        stack.offset(-1).write(0x23);
        stack.offset(-2).write(user_stack_top);
        stack.offset(-3).write(0x202);
        stack.offset(-4).write(0x1B);
        stack.offset(-5).write(entry);
        for j in 6..21 {
            stack.offset(-(j as isize)).write(0);
        }
        sp -= 20 * 8;
    });
    sp
}

pub(crate) fn idle_task() -> ! {
    // An AP becomes operational only once it reaches its idle context with
    // KPRCB.current_thread/idle/TSS installed and interrupts enabled.  The
    // online bitmap then exposes it to IPI/TLB masks; BSP is idempotent here.
    let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
    crate::arch::x64::cpu_local::mark_cpu_online(cpu);
    loop {
        // The work queue and event bus are global and single-driver: only the
        // BSP idle thread may drain them. AP idle threads just halt (their
        // timer drives preemption). Running these on both CPUs corrupts the
        // shared queues (Phase 13 SMP).
        let is_bsp = crate::hal::safe::GsBase::read() == 0
            || unsafe { crate::arch::x64::cpu_local::this_cpu_id() == 0 };
        // While AP scheduling is disabled (boot test suite), AP idles must
        // stay completely out of scheduler/reaper state so tests are
        // deterministic. Once enabled, every idle CPU may reap quiescent
        // zombies on its own stack.
        if is_bsp || crate::scheduler::ap_sched_active() {
            // Safe point for deferred reclamation: zombies whose victim switched
            // away on this or another CPU can be freed here on the idle stack
            // even when no other runnable thread exists (#945 D945-5).
            crate::scheduler::lifecycle::reap_zombies_from_idle();
        }
        if is_bsp {
            // Periodically retry quarantined frames whose TLB shootdown timed
            // out (#943 C10); without this they would leak until the next
            // unrelated shootdown.
            crate::arch::x64::paging::retry_pending_tlb_frees();
            crate::hal::without_interrupts(|| {
                crate::work_queue::WORK_QUEUE.process_high();
                crate::work_queue::WORK_QUEUE.process_low();
            });
            crate::eventbus::EVENT_BUS.dispatch_pending();
        }
        crate::hal::hlt_once();
    }
}
