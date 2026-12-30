//! Scheduler lifecycle — extracted from mod.rs
use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec::Vec;
use alloc::collections::VecDeque;
use lazy_static::lazy_static;
use crate::log::LogSubsys;
use crate::object::{self, ObType};
use crate::object::ObId;
use crate::scheduler::types::{Eprocess, Kthread, ThreadState, PRIORITY_NORMAL, TIME_SLICES, KERNEL_STACK_SIZE};
use crate::scheduler::stack::{AlignedKStack, init_ring0_frame};
use crate::scheduler::Scheduler;
use core::sync::atomic::{AtomicU64, Ordering};

/// Soft watermark: queue length at which a spawn attempts a synchronous
/// reclaim before it is considered backpressured (see `spawn_usermode`).
pub const MAX_ZOMBIES: usize = 64;

/// Deterministic hard cap for the zombie queue (NEODOS-01 / #631).
///
/// A terminated PID is enqueued only while it still runs on some CPU, so the
/// number of *genuinely unreapable* entries is bounded by the CPU count.
/// Crossing this cap therefore means reaping lag or stale entries; it is
/// surfaced through `ZOMBIE_OVERFLOW` and an error log (never silently), and
/// the scheduler-aware paths force a synchronous reclaim to fall back under it.
///
/// The cap is enforced by **reclaiming eligible entries** in
/// `defer_reap_with_scheduler`, never by evicting a pending entry: a queued PID
/// is an outstanding reclamation obligation (EPROCESS/KTHREAD slot + kernel
/// stack), so discarding it would leak resources instead of bounding them.
pub const ZOMBIE_HARD_CAP: usize = MAX_ZOMBIES * 2;

/// NeoInit's PID. INV-10: it MUST NEVER BE KILLED (source-of-truth.md §INV-10).
pub const INIT_PID: u32 = 1;

// ── Zombie-lifecycle observability counters (NEODOS-01 / #631) ──────────────
static ZOMBIE_ENQUEUED: AtomicU64 = AtomicU64::new(0);
static ZOMBIE_DEDUP_SKIPPED: AtomicU64 = AtomicU64::new(0);
static ZOMBIE_REQUEUED: AtomicU64 = AtomicU64::new(0);
static ZOMBIE_STALE_DROPPED: AtomicU64 = AtomicU64::new(0);
static ZOMBIE_OVERFLOW: AtomicU64 = AtomicU64::new(0);
static ZOMBIE_BACKPRESSURE: AtomicU64 = AtomicU64::new(0);

/// Snapshot of the zombie queue state and its lifecycle counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ZombieStats {
    pub len: usize,
    pub enqueued: u64,
    pub dedup_skipped: u64,
    pub requeued: u64,
    pub stale_dropped: u64,
    pub overflow: u64,
    pub backpressure_hits: u64,
}

/// Zombie queue state machine.
///
/// Kept free of the "is this PID running?" side effect: that predicate is a
/// parameter of the query/reclaim helpers, so the policy can be unit-tested
/// deterministically (see `scheduler::tests::regressions`).
pub struct ZombieQueue {
    pids: Vec<u32>,
}

#[allow(clippy::new_without_default)]
impl ZombieQueue {
    pub fn new() -> Self {
        ZombieQueue { pids: Vec::with_capacity(MAX_ZOMBIES) }
    }

    #[inline]
    pub fn len(&self) -> usize { self.pids.len() }

    #[inline]
    pub fn is_empty(&self) -> bool { self.pids.is_empty() }

    #[inline]
    pub fn over_hard_cap(&self) -> bool { self.pids.len() >= ZOMBIE_HARD_CAP }

    /// True when `pid` is currently queued (dedup / test query).
    #[inline]
    pub fn contains(&self, pid: u32) -> bool { self.pids.iter().any(|&p| p == pid) }

    /// Enqueue `pid` at most once. Returns `false` when it was a duplicate.
    ///
    /// This **never evicts** a pending entry to respect the cap: a queued PID is
    /// an outstanding reclamation obligation (EPROCESS/KTHREAD slot + kernel
    /// stack), so dropping it would leak those resources rather than bound them.
    /// The cap is enforced by `defer_reap_with_scheduler`, which admits this PID
    /// and then reclaims other eligible entries; when none is eligible the
    /// overflow is surfaced through `ZOMBIE_OVERFLOW` and the entries are
    /// retained. `ZOMBIE_STALE_DROPPED` is reserved for entries whose staleness
    /// was confirmed by a reclaim miss.
    pub fn enqueue(&mut self, pid: u32) -> bool {
        if pid == 0 { return false; }
        if self.pids.iter().any(|&p| p == pid) {
            ZOMBIE_DEDUP_SKIPPED.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.pids.push(pid);
        ZOMBIE_ENQUEUED.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Re-queue a PID that is still alive (dedup; counted separately).
    ///
    /// Like `enqueue`, this never evicts a pending entry. `requeue` only puts
    /// back a PID that was just removed from this same queue (a reclaim attempt
    /// that turned out unsafe), so it restores the previous length and cannot
    /// grow the queue past the cap on its own.
    pub fn requeue(&mut self, pid: u32) {
        if pid == 0 { return; }
        if !self.pids.iter().any(|&p| p == pid) {
            self.pids.push(pid);
            ZOMBIE_REQUEUED.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Index of the first enqueued PID that is neither `exclude` nor currently
    /// running, according to `is_running`.
    pub fn find_reclaimable<F: Fn(u32) -> bool>(
        &self,
        exclude: u32,
        is_running: F,
    ) -> Option<usize> {
        self.pids.iter().position(|&p| p != exclude && !is_running(p))
    }

    /// Remove and return the PID at `pos`, if any.
    pub fn take_at(&mut self, pos: usize) -> Option<u32> {
        if pos < self.pids.len() { Some(self.pids.remove(pos)) } else { None }
    }

    /// True when the queue is at the soft watermark and no entry can be
    /// reclaimed (every entry is still running).
    pub fn backpressured<F: Fn(u32) -> bool>(&self, is_running: F) -> bool {
        if self.pids.len() < MAX_ZOMBIES { return false; }
        !self.pids.iter().any(|&p| !is_running(p))
    }
}

lazy_static! {
    // IRQ-safe: the idle loop and scheduler paths inspect this queue while
    // interrupts may be enabled; a timer IRQ must never re-enter a plain mutex
    // held by the interrupted context (INV-3 / rule 3.5.1).
    static ref ZOMBIE_QUEUE: crate::hal::x64::irql::IfMutex<ZombieQueue> =
        crate::hal::x64::irql::IfMutex::new(ZombieQueue::new());
}

/// Snapshot the zombie queue state and lifecycle counters.
pub fn zombie_queue_stats() -> ZombieStats {
    let q = ZOMBIE_QUEUE.lock();
    ZombieStats {
        len: q.len(),
        enqueued: ZOMBIE_ENQUEUED.load(Ordering::Relaxed),
        dedup_skipped: ZOMBIE_DEDUP_SKIPPED.load(Ordering::Relaxed),
        requeued: ZOMBIE_REQUEUED.load(Ordering::Relaxed),
        stale_dropped: ZOMBIE_STALE_DROPPED.load(Ordering::Relaxed),
        overflow: ZOMBIE_OVERFLOW.load(Ordering::Relaxed),
        backpressure_hits: ZOMBIE_BACKPRESSURE.load(Ordering::Relaxed),
    }
}

/// Test-only: enqueue a PID into the process-global zombie queue so the real
/// `reap_pending_zombies` path (confirmed-stale removal, overflow accounting)
/// can be exercised without a live EPROCESS.
#[doc(hidden)]
pub fn zombie_enqueue_for_test(pid: u32) {
    ZOMBIE_QUEUE.lock().enqueue(pid);
}

/// Defer EPROCESS slot recycling until after context switch (NEODOS-01 / #631).
///
/// The PID's KTHREAD stacks remain valid while the current thread still
/// executes, so the slot cannot be recycled until no CPU runs the PID. Called
/// with the scheduler lock held by every enqueue path (`terminate_current`,
/// `kill_pid`, `cleanup_terminated_process`). It enqueues the PID (dedup) and
/// then synchronously reclaims the oldest not-running zombies until the queue
/// falls back under `ZOMBIE_HARD_CAP`, so the cap is actually enforced.
///
/// The queue must never silently lose a live PID (F-DEV-02), so enqueue is
/// infallible; unreclaimable overflow is surfaced through `ZOMBIE_OVERFLOW`.
pub fn defer_reap_with_scheduler(sched: &mut Scheduler, pid: u32) {
    if pid == 0 { return; }
    ZOMBIE_QUEUE.lock().enqueue(pid);

    loop {
        let pos = {
            let q = ZOMBIE_QUEUE.lock();
            if !q.over_hard_cap() { break; }
            // Skip the newly queued pid: it is still running on this CPU until
            // the context switch, so it must not be reclaimed here.
            q.find_reclaimable(pid, |p| crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(p))
        };
        let pos = match pos {
            Some(p) => p,
            None => {
                // Every remaining zombie still executes on some CPU: it cannot
                // be reclaimed here. The queue is bounded by the CPU count in
                // practice, so this is an observable anomaly, not a loss.
                ZOMBIE_OVERFLOW.fetch_add(1, Ordering::Relaxed);
                kerror!(LogSubsys::Sched,
                    "zombie hard cap {} reached; all {} entries still running (pid {})",
                    ZOMBIE_HARD_CAP, zombie_queue_len(), pid);
                break;
            }
        };
        let pid_to_reclaim = match ZOMBIE_QUEUE.lock().take_at(pos) {
            Some(p) => p,
            None => break,
        };
        // Double-check after dropping the queue lock.
        if crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(pid_to_reclaim) {
            ZOMBIE_QUEUE.lock().requeue(pid_to_reclaim);
            break;
        }
        if !sched.recycle_terminated(pid_to_reclaim) {
            // A failed recycle may be a deferred address-space teardown (the
            // EPROCESS still exists), not a stale entry.  Keep the obligation
            // until the root is quiescent; only drop records with no process.
            if sched.find_eprocess(pid_to_reclaim).is_some()
                || crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(pid_to_reclaim)
            {
                ZOMBIE_QUEUE.lock().requeue(pid_to_reclaim);
            } else {
                ZOMBIE_STALE_DROPPED.fetch_add(1, Ordering::Relaxed);
                kwarn!(LogSubsys::Sched,
                    "stale zombie pid {} dropped from queue after reclaim miss",
                    pid_to_reclaim);
            }
            // A failed recycle may depend on another CPU leaving the root; do
            // not spin retrying the same PID while holding the scheduler lock.
            break;
        }
    }
}

/// Expose queue length for spawn backpressure checks.
pub fn zombie_queue_len() -> usize {
    ZOMBIE_QUEUE.lock().len()
}

/// True when `pid` is queued in the process-global zombie queue (diagnostics).
pub fn zombie_queue_contains(pid: u32) -> bool {
    ZOMBIE_QUEUE.lock().contains(pid)
}

/// Remove `pid` from the zombie queue after a direct `recycle_terminated`
/// success so no stale obligation remains for a validly reclaimed process.
pub(crate) fn zombie_remove_recycled(pid: u32) {
    let mut q = ZOMBIE_QUEUE.lock();
    if let Some(pos) = q.pids.iter().position(|&p| p == pid) {
        let _ = q.take_at(pos);
    }
}

/// Reclaim eligible zombies from the idle loop (safe point on the idle stack).
/// Without this, a victim that was the last non-idle thread could stay queued
/// forever because the idle CPU never enters `schedule()` again (#945 D945-5).
pub fn reap_zombies_from_idle() {
    if ZOMBIE_QUEUE.lock().is_empty() {
        return;
    }
    let old_irql = unsafe {
        crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL)
    };
    {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        // Idle runs on its own stack, not on any victim's kernel stack.
        reap_pending_zombies(&mut lock, 0);
    }
    unsafe { crate::hal::irql::lower_irql(old_irql) };
}

/// Check if spawn should be backpressured: the queue is at the soft watermark
/// and no zombie can be reclaimed (all still running). Records a backpressure
/// hit so the condition is observable.
pub fn is_zombie_backpressured() -> bool {
    let bp = ZOMBIE_QUEUE.lock()
        .backpressured(|p| crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(p));
    if bp {
        ZOMBIE_BACKPRESSURE.fetch_add(1, Ordering::Relaxed);
    }
    bp
}

/// Try to reap *all* zombies that are not running on ANY CPU.
/// Called from schedule() with scheduler lock already held, after the next
/// thread has been committed but BEFORE the caller switches RSP to it.
/// `exclude_pid` is the pid currently executing on this CPU (the context being
/// switched away from): its kernel stack is still under us until the caller's
/// `mov rsp`/`iretq`, so it MUST NOT be reclaimed here (F-02-A). Any other
/// pid is safe to reclaim.
/// F-01 ensures we never free a pid still running on any CPU; F-06 ensures we
/// drain the whole eligible set per schedule, so a burst of 1000 exits is reaped
/// in one schedule, not 1000 schedules.
pub fn reap_pending_zombies(sched: &mut Scheduler, exclude_pid: u32) {
    // NEODOS-03 (#633): free any quarantine stacks no CPU is mid-switch on.
    drain_kstack_quarantine();
    // Quick check without the queue lock when there is nothing to do.
    if ZOMBIE_QUEUE.lock().is_empty() { return; }

    // Drain loop: keep reaping while there is an eligible zombie.
    loop {
        let pos = {
            let q = ZOMBIE_QUEUE.lock();
            if q.is_empty() { break; }
            // First zombie not running on any CPU and not the stacked pid.
            q.find_reclaimable(exclude_pid, |p| {
                crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(p)
            })
        };
        let pid = match pos {
            Some(p) => match ZOMBIE_QUEUE.lock().take_at(p) {
                Some(pid) => pid,
                None => break,
            },
            None => break,
        };
        // Double-check after dropping the queue lock.
        if crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(pid) {
            ZOMBIE_QUEUE.lock().requeue(pid);
            continue;
        }
        // Recycle may take other locks (Ob), but not the zombie queue, so safe.
        if !sched.recycle_terminated(pid) {
            // Keep the reclamation obligation when the EPROCESS still exists
            // (e.g. address-space root active on another CPU); only stale
            // records with no process are dropped.
            if sched.find_eprocess(pid).is_some()
                || crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(pid)
            {
                ZOMBIE_QUEUE.lock().requeue(pid);
            } else {
                ZOMBIE_STALE_DROPPED.fetch_add(1, Ordering::Relaxed);
                kwarn!(LogSubsys::Sched,
                    "stale zombie pid {} already reaped; dropping stale queue entry",
                    pid);
            }
            // Retry on a later schedule/idle drain, never spin here with the
            // scheduler lock held.
            break;
        }
        // Continue loop to reap the next eligible zombie.
    }
}

// ── NEODOS-03 (#633): kernel-stack quarantine ───────────────────────────────
//
// A terminated thread's kernel stack must not be freed while another CPU is in
// the window between repointing `KPRCB.current_thread` and executing the
// `mov rsp` that leaves that stack (#476). Instead of *leaking* the stack
// (`core::mem::forget`, the previous workaround), it is retained here and freed
// by `drain_kstack_quarantine` once no CPU is mid-switch on it.
pub(crate) struct QuarantinedStack {
    top: u64,
    stack: Box<AlignedKStack>,
}

/// Bounded: at most one stack per CPU can be mid-switch at a time, so the cap is
/// generous; crossing it means an owner CPU is stuck and is surfaced via metrics.
const KSTACK_QUARANTINE_CAP: usize = crate::arch::x64::cpu_local::MAX_CPUS * 4;

static KSTACK_QUARANTINE: crate::hal::x64::irql::IfMutex<Vec<QuarantinedStack>> =
    crate::hal::x64::irql::IfMutex::new(Vec::new());
static KSTACK_Q_CURRENT: AtomicU64 = AtomicU64::new(0);
static KSTACK_Q_PUSHES: AtomicU64 = AtomicU64::new(0);
static KSTACK_Q_DRAINED: AtomicU64 = AtomicU64::new(0);
static KSTACK_Q_MAX: AtomicU64 = AtomicU64::new(0);
static KSTACK_Q_OVERFLOW: AtomicU64 = AtomicU64::new(0);

fn quarantine_push(top: u64, stack: Box<AlignedKStack>) {
    let mut q = KSTACK_QUARANTINE.lock();
    if q.len() >= KSTACK_QUARANTINE_CAP {
        // Drain first: a conflicting stack is only mid-switch on a CPU for a
        // few instructions, so entries should become drainable immediately.
        q.retain(|e| crate::scheduler::diag::kstack::reclaim_conflict(e.top).is_some());
        if q.len() >= KSTACK_QUARANTINE_CAP {
            KSTACK_Q_OVERFLOW.fetch_add(1, Ordering::Relaxed);
            kerror!(LogSubsys::Sched,
                "kstack quarantine overflow: {} entries (cap {}); retaining, not freeing a possibly-live stack",
                q.len(), KSTACK_QUARANTINE_CAP);
        }
    }
    q.push(QuarantinedStack { top, stack });
    KSTACK_Q_PUSHES.fetch_add(1, Ordering::Relaxed);
    let cur = q.len() as u64;
    KSTACK_Q_CURRENT.store(cur, Ordering::Relaxed);
    if cur > KSTACK_Q_MAX.load(Ordering::Relaxed) {
        KSTACK_Q_MAX.store(cur, Ordering::Relaxed);
    }
}

/// Free every quarantined stack that no CPU is still abandoning. Cheap when the
/// quarantine is empty (single atomic load). Called on every schedule from
/// `reap_pending_zombies`, with the scheduler lock held.
pub fn drain_kstack_quarantine() {
    if KSTACK_Q_CURRENT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut q = KSTACK_QUARANTINE.lock();
    let before = q.len();
    // Keep (retain) only stacks still mid-switch on some CPU; the rest are freed.
    q.retain(|e| crate::scheduler::diag::kstack::reclaim_conflict(e.top).is_some());
    let drained = (before - q.len()) as u64;
    if drained > 0 {
        KSTACK_Q_DRAINED.fetch_add(drained, Ordering::Relaxed);
        KSTACK_Q_CURRENT.store(q.len() as u64, Ordering::Relaxed);
    }
}

/// (current, pushes, drained, high_water, overflow). `current` must return to 0
/// (no leak); `overflow` must stay 0 in normal operation.
pub fn kstack_quarantine_stats() -> (u64, u64, u64, u64, u64) {
    (
        KSTACK_Q_CURRENT.load(Ordering::Relaxed),
        KSTACK_Q_PUSHES.load(Ordering::Relaxed),
        KSTACK_Q_DRAINED.load(Ordering::Relaxed),
        KSTACK_Q_MAX.load(Ordering::Relaxed),
        KSTACK_Q_OVERFLOW.load(Ordering::Relaxed),
    )
}

/// Test-only: allocate a stack and enqueue it, returning the queue length.
#[doc(hidden)]
pub fn quarantine_push_for_test() -> u64 {
    let stack = AlignedKStack::new_boxed();
    let top = stack.0.as_ptr() as u64 + KERNEL_STACK_SIZE as u64;
    quarantine_push(top, stack);
    KSTACK_Q_CURRENT.load(Ordering::Relaxed)
}

/// Free all external resources owned by an EPROCESS: user memory slot, demand
/// paging heap, mmap regions and handle-table entries.
///
/// F-02-B: idempotent — safe to call after `terminate_current` already released
/// them (guards on `user_slot.take()`, `heap_base != 0`, empty mmap, closed
/// handles). Used by `recycle_terminated` and `kill_pid` so resources are freed
/// exactly once regardless of which path reclaims the process.
fn free_eprocess_resources(
    eproc: &mut Eprocess,
    pipe_wakes: &mut Vec<crate::object::pipe::PipeWake>,
) -> bool {
    // Address-space teardown is centralized in the paging layer.  A private
    // root owns all user frames/TEB/stack/heap/mmap and page-table pages, so it
    // must be destroyed as a unit after the current CPU leaves it and only
    // when no other CPU still has it installed.
    let root = eproc.address_space.root;
    if root != 0 {
        // Two-phase teardown: preflight every failure condition BEFORE any
        // destructive action (section-view removal, CR3 switch, page-table
        // mutation). A deferred retry must observe exactly the same state.
        let root_aligned = root & crate::arch::x64::vmm::PTE_ADDR_MASK;
        let kroot = crate::arch::x64::paging::kernel_pml4();
        if root_aligned == 0
            || root_aligned == kroot
            || crate::arch::x64::vmm::active_root() == root_aligned
            || crate::arch::x64::vmm::is_root_active(root_aligned)
            || !crate::arch::x64::vmm::root_is_registered(root_aligned)
        {
            kwarn!(LogSubsys::Sched,
                "pid {} address space still active/unregistered; deferring teardown", eproc.pid);
            return false;
        }
        // Drop section-view metadata bound to this root BEFORE the page tables
        // are freed, so a later section destroy cannot touch a recycled root.
        let _ = crate::object::section::drop_views_for_root(root);
        if !crate::arch::x64::paging::destroy_address_space(root) {
            // Preflight passed but a concurrent installer won the race; the
            // zombie path retries (section views are idempotent metadata).
            kwarn!(LogSubsys::Sched,
                "pid {} address space became active during teardown; deferring", eproc.pid);
            return false;
        }
        // Display surfaces are owned by this root: their frames were just
        // released with the address space, so only metadata/VT claims remain.
        crate::display::release_for_root(root);
        crate::display::release_for_pid(eproc.pid);
        eproc.address_space.root = 0;
        eproc.address_space.loaded_segments.clear();
    } else {
        // Legacy/synthetic metadata without a private root: keep the old
        // range based cleanup (tests construct Eprocess::new_ring3 directly).
        if eproc.heap_base != 0 {
            crate::arch::x64::paging::heap_free_range(
                eproc.heap_base,
                eproc.heap_base + crate::arch::x64::paging::PROCESS_HEAP_SIZE,
            );
            let heap_idx = ((eproc.heap_base - crate::arch::x64::paging::PROCESS_HEAP_BASE)
                / crate::arch::x64::paging::PROCESS_HEAP_SIZE) as u8;
            crate::arch::x64::paging::heap_slot_reset(heap_idx as usize);
        }
        for r in eproc.mmap_regions.iter() {
            crate::arch::x64::paging::mmap_free_range(r.base, r.base + r.len);
        }
        crate::display::release_for_pid(eproc.pid);
    }
    if let Some(slot) = eproc.user_slot.take() {
        crate::arch::x64::paging::free_user_slot(slot);
    }
    if eproc.heap_base != 0 {
        let heap_idx = ((eproc.heap_base - crate::arch::x64::paging::PROCESS_HEAP_BASE)
            / crate::arch::x64::paging::PROCESS_HEAP_SIZE) as u8;
        crate::arch::x64::paging::heap_slot_reset(heap_idx as usize);
        crate::arch::x64::paging::free_heap_slot(heap_idx);
        eproc.heap_base = 0;
        eproc.heap_break = 0;
    }
    eproc.mmap_regions.clear();
    eproc.mmap_next = crate::arch::x64::paging::MMAP_BASE;
    for i in 0..eproc.handle_table.len() {
        let h = eproc.handle_table[i];
        if h.is_pipe_read() {
            let pipe_id = h.native_id().unwrap_or(0) as u16;
            if crate::object::pipe::PIPE_MANAGER.dec_read_ref_deferred(pipe_id) {
                pipe_wakes.push(crate::object::pipe::PipeWake { pipe_id, writers: true });
            }
        } else if h.is_pipe_write() {
            let pipe_id = h.native_id().unwrap_or(0) as u16;
            if crate::object::pipe::PIPE_MANAGER.dec_write_ref_deferred(pipe_id) {
                pipe_wakes.push(crate::object::pipe::PipeWake { pipe_id, writers: false });
            }
        }
        // Drop the handle's Ob reference for every object type, including
        // pipes: otherwise the pipe object and its namespace entry leak and a
        // later pipeline using the same name fails with AlreadyExists (#1138).
        if h.has_ob_object() {
            let _ = crate::object::ob_close_object(h.object_id);
        }
        eproc.handle_table.set(i as u8, crate::handle::HandleEntry::closed());
    }
    // The private root (or legacy ranges) has been destroyed: no user stack
    // mapping/ownership can survive process teardown.
    eproc.user_stacks.reset_free();
    true
}

/// Result of attempting to activate a process's initial thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessActivationOutcome {
    /// Suspended fully-initialized process became Runnable.
    Activated,
    /// Already runnable/running/terminating/finished (idempotent no-op).
    AlreadyActive,
    /// Process exists but is still `Initializing`; never activate it.
    NotReady,
    /// No EPROCESS with that PID exists (idempotent no-op).
    NotFound,
}

/// Errors from the process initialization/publication step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizeProcessError {
    NotFound,
    NotInitializing,
    NoOb,
    Namespace,
    Security,
    NoMem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadCreateError {
    NoProcess,
    BadState,
    InvalidEntry,
    StackExhausted,
    NoMem,
    Security,
    TableFull,
}

/// Release the scheduler's own Ob references for a process exactly once.
/// Safe to call on repeated teardown retries: fields are `take()`n before the
/// close, so outstanding user handles keep the Completion objects alive and a
/// second teardown attempt is a no-op (never a duplicate decrement).
fn release_process_ob_refs(ep: &mut Eprocess) {
    if let Some(ob_id) = ep.ob_id.take() {
        let ns_path = alloc::format!("\\Process\\{}", ep.pid);
        if let Ok(found) = crate::object::namespace::ob_lookup_path(&ns_path) {
            if found == ob_id {
                let _ = crate::object::namespace::ob_remove_object(&ns_path);
            }
        }
        let _ = object::ob_close_object(ob_id);
    }
    if let Some(kid) = ep.obj_id.take() {
        let _ = object::ob_close_object(kid);
    }
}

/// Release the scheduler's own Thread/Process Ob reference exactly once.
fn release_thread_ob_ref(th: &mut Kthread) {
    if let Some(kid) = th.obj_id.take() {
        let _ = object::ob_close_object(kid);
    }
}

impl Scheduler {
    /// Install the final security token/args/stdio, attach the process DACL,
    /// publish `\\Process\\<pid>` and move `Initializing -> Suspended`.
    ///
    /// The caller must hold the scheduler lock (or call through the
    /// `usermode::finalize_process_*` wrappers). On failure every mutation is
    /// rolled back: the process stays `Initializing` and unpublished.
    pub fn finalize_process_initialization(
        &mut self,
        pid: u32,
        token_override: Option<crate::security::token::Token>,
        args: &[u8; 256],
        stdio: Option<&mut [crate::handle::HandleEntry; 3]>,
        creator_token: &crate::security::token::Token,
    ) -> Result<ObId, FinalizeProcessError> {
        self.finalize_process_initialization_inner(
            pid, token_override, args, stdio, creator_token, false,
        ).map(|(id, _)| id)
    }

    /// Transactional variant for `ObCreate(Process)`: the creator's handle is
    /// reserved inside the same scheduler critical section as SD/namespace
    /// publication, so the child is never externally activatable without a
    /// valid creator handle and there is no fallible post-publish step.
    pub fn finalize_process_initialization_with_handle(
        &mut self,
        pid: u32,
        token_override: Option<crate::security::token::Token>,
        args: &[u8; 256],
        stdio: Option<&mut [crate::handle::HandleEntry; 3]>,
        creator_token: &crate::security::token::Token,
    ) -> Result<(ObId, u8), FinalizeProcessError> {
        self.finalize_process_initialization_inner(
            pid, token_override, args, stdio, creator_token, true,
        ).map(|(id, fd)| (id, fd.expect("handle requested")))
    }

    fn finalize_process_initialization_inner(
        &mut self,
        pid: u32,
        token_override: Option<crate::security::token::Token>,
        args: &[u8; 256],
        mut stdio: Option<&mut [crate::handle::HandleEntry; 3]>,
        creator_token: &crate::security::token::Token,
        want_creator_handle: bool,
    ) -> Result<(ObId, Option<u8>), FinalizeProcessError> {
        let ep_idx = self.eprocesses.iter().position(|e| {
            e.as_ref().is_some_and(|ep| ep.pid == pid)
        }).ok_or(FinalizeProcessError::NotFound)?;
        let (ob_id, child_token) = {
            let ep = self.eprocesses[ep_idx].as_ref().unwrap();
            if ep.state != crate::scheduler::types::ProcessState::Initializing {
                return Err(FinalizeProcessError::NotInitializing);
            }
            let ob_id = ep.ob_id.ok_or(FinalizeProcessError::NoOb)?;
            (ob_id, token_override.clone().unwrap_or_else(|| ep.token.clone()))
        };
        if !crate::security::session::token_session_valid(creator_token)
            || !crate::security::session::token_session_valid(&child_token)
        {
            return Err(FinalizeProcessError::Security);
        }
        // Preflight creator handle capacity before any externally visible
        // mutation (same scheduler lock serializes handle-table allocation).
        let creator_idx = if want_creator_handle {
            let cur_pid = self.current_pid();
            let idx = self.eprocesses.iter().position(|e| {
                e.as_ref().is_some_and(|ep| ep.pid == cur_pid)
            }).ok_or(FinalizeProcessError::NoOb)?;
            if !self.eprocesses[idx].as_ref().unwrap().handle_table.has_handle_capacity() {
                return Err(FinalizeProcessError::NoMem);
            }
            Some(idx)
        } else {
            None
        };

        let sd = crate::security::access::descriptor_for_process(creator_token, &child_token);
        crate::object::ob_set_security(ob_id, sd).map_err(|_| FinalizeProcessError::Security)?;

        // Snapshot mutable state for exact rollback on namespace failure.
        let (old_token, old_args, old_stdio) = {
            let ep = self.eprocesses[ep_idx].as_ref().unwrap();
            (
                ep.token.clone(),
                ep.args,
                [
                    ep.handle_table.get(0),
                    ep.handle_table.get(1),
                    ep.handle_table.get(2),
                ],
            )
        };
        let caller_stdio_snapshot = stdio.as_ref().map(|entries| **entries);
        {
            let ep = self.eprocesses[ep_idx].as_mut().unwrap();
            if let Some(token) = token_override {
                ep.token = token;
            }
            ep.args.copy_from_slice(args);
            if let Some(entries) = stdio.as_deref_mut() {
                for i in 0..3 {
                    ep.handle_table.set(i as u8, entries[i]);
                    entries[i] = crate::handle::HandleEntry::closed();
                }
            }
        }

        // Reserve the creator handle/reference before publishing the namespace
        // entry; the preflight above guarantees the table operation succeeds.
        let mut creator_handle: Option<(usize, u8)> = None;
        if let Some(cidx) = creator_idx {
            if crate::object::ob_reference(ob_id).is_err() {
                self.rollback_finalize_state(ep_idx, old_token, old_args, old_stdio,
                    stdio, caller_stdio_snapshot);
                return Err(FinalizeProcessError::NoOb);
            }
            let entry = crate::handle::HandleEntry::ob_object(
                ob_id, crate::security::acl::ACCESS_ALL,
            );
            let fd = self.eprocesses[cidx]
                .as_mut()
                .and_then(|ep| ep.handle_table.alloc_handle(entry));
            match fd {
                Some(fd) => creator_handle = Some((cidx, fd)),
                None => {
                    let _ = crate::object::ob_close_object(ob_id);
                    self.rollback_finalize_state(ep_idx, old_token, old_args, old_stdio,
                        stdio, caller_stdio_snapshot);
                    return Err(FinalizeProcessError::NoMem);
                }
            }
        }

        let ns_path = alloc::format!("\\Process\\{}", pid);
        if crate::object::namespace::ob_insert_object(&ns_path, ob_id).is_err() {
            if let Some((cidx, fd)) = creator_handle.take() {
                if let Some(ep) = self.eprocesses[cidx].as_mut() {
                    ep.handle_table.set(fd, crate::handle::HandleEntry::closed());
                }
                let _ = crate::object::ob_close_object(ob_id);
            }
            self.rollback_finalize_state(ep_idx, old_token, old_args, old_stdio,
                stdio, caller_stdio_snapshot);
            return Err(FinalizeProcessError::Namespace);
        }
        let ep = self.eprocesses[ep_idx].as_mut().unwrap();
        ep.state = crate::scheduler::types::ProcessState::Suspended;
        Ok((ob_id, creator_handle.map(|(_, fd)| fd)))
    }

    fn rollback_finalize_state(
        &mut self,
        ep_idx: usize,
        old_token: crate::security::token::Token,
        old_args: [u8; 256],
        old_stdio: [crate::handle::HandleEntry; 3],
        stdio: Option<&mut [crate::handle::HandleEntry; 3]>,
        caller_snapshot: Option<[crate::handle::HandleEntry; 3]>,
    ) {
        if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
            ep.token = old_token;
            ep.args = old_args;
            for i in 0..3 {
                ep.handle_table.set(i as u8, old_stdio[i]);
            }
        }
        if let (Some(entries), Some(snapshot)) = (stdio, caller_snapshot) {
            *entries = snapshot;
        }
    }

    /// Find the first free slot index in eprocesses vec, growing if full.
    /// P0.2: use try_reserve to avoid panic on OOM (was push() panic).
    pub fn alloc_eprocess_slot(&mut self) -> Option<usize> {
        if let Some(pos) = self.eprocesses.iter().position(|e| e.is_none()) {
            Some(pos)
        } else {
            if self.eprocesses.len() >= crate::scheduler::MAX_EPROCESSES {
                return None;
            }
            let idx = self.eprocesses.len();
            if self.eprocesses.try_reserve(1).is_err() { return None; }
            self.eprocesses.push(None);
            Some(idx)
        }
    }

    /// Find the first free slot index in kthreads vec, growing if full.
    /// P0.2: try_reserve for OOM safety.
    pub fn alloc_kthread_slot(&mut self) -> Option<usize> {
        if let Some(pos) = self.kthreads.iter().position(|t| t.is_none()) {
            Some(pos)
        } else {
            if self.kthreads.len() >= crate::scheduler::MAX_KTHREADS {
                return None;
            }
            let idx = self.kthreads.len();
            if self.kthreads.try_reserve(1).is_err() { return None; }
            self.kthreads.push(None);
            Some(idx)
        }
    }

    pub fn add_ring3_process(
        &mut self,
        entry: u64,
        user_stack_top: u64,
        slot_idx: u8,
        cwd_drive: u8,
        cwd_path: &str,
        heap_base: u64,
        parent_pid: u32,
    ) -> Result<u32, &'static str> {
        // IDs are monotonic and never reused (ABA safety). Refuse allocation
        // when the u32 namespace is exhausted instead of wrapping to 0/older.
        if self.next_pid == u32::MAX || self.next_tid == u32::MAX {
            return Err("PID/TID space exhausted");
        }
        // Find free slots first before consuming PID/TID
        let ep_slot = self.alloc_eprocess_slot()
            .ok_or("EPROCESS table full")?;
        let th_slot = self.alloc_kthread_slot()
            .ok_or("KTHREAD table full")?;

        let pid = self.next_pid;
        self.next_pid += 1;

        let tid = self.next_tid;
        self.next_tid += 1;

        let mut eproc = Eprocess::new_ring3(pid, slot_idx, cwd_drive, cwd_path, heap_base, parent_pid);
        eproc.user_stacks.set_initial_owner(tid);
        let mut thread = Kthread::new_ring3(tid, pid, entry, user_stack_top);

        let name = alloc::format!("eproc/{}", pid);
        if let Ok(kid) = object::ob_create_object(ObType::Process, &name, pid as u64, 0, None) {
            eproc.obj_id = Some(kid);
        }

        // Private process object; namespace publication is deferred to
        // finalize_process_initialization after token/args/stdio/SD install.
        let ob_name = alloc::format!("proc/{}", pid);
        if let Ok(ob_id) = object::ob_create_object(ObType::Process, &ob_name, pid as u64, 0, None) {
            eproc.ob_id = Some(ob_id);
        }

        let tname = alloc::format!("kthread/{}", tid);
        if let Ok(kid) = object::ob_create_object(ObType::Thread, &tname, tid as u64, 0, None) {
            thread.obj_id = Some(kid);
        }

        eproc.thread_count = 1;

        // NT6.1: Inherit token from parent process
        if parent_pid > 0 {
            if let Some(parent_ep) = self.find_eprocess(parent_pid) {
                eproc.token = parent_ep.token.clone();
                eproc.vt_num = parent_ep.vt_num;
            }
        }

        self.put_eprocess(ep_slot, eproc);
        thread.state = ThreadState::Suspended;
        self.put_kthread(th_slot, Box::new(thread));

        kdebug!(LogSubsys::Sched, "[SCHED] CREATE TID={} PID={} priority={} state=Suspended (Ring 3)",
            tid, pid, PRIORITY_NORMAL);

        crate::trace_sched!(1, pid, 0); // ADD_PROCESS
        Ok(pid)
    }

    /// Add a new EPROCESS + initial KTHREAD (Ring 3) with ALL resources
    /// pre-allocated outside the scheduler lock.
    ///
    /// The caller MUST:
    /// 1. Allocate kernel_stack via Box::new before entering the lock
    /// 2. Pre-compute rsp = init_ring3_frame(kernel_stack_top, entry, user_stack_top)
    /// 3. Ensure scheduler Vecs have capacity (call ensure_slots())
    ///
    /// Inside the lock we only:
    /// - Assign PID/TID
    /// - Move eproc + thread into the Vecs
    /// - Update states
    /// NO heap allocations, NO Ob operations, NO string formatting.
    #[allow(clippy::too_many_arguments)]
    pub fn add_ring3_process_with_stack(
        &mut self,
        entry: u64,
        slot_idx: u8,
        cwd_drive: u8,
        cwd_path: &str,
        heap_base: u64,
        parent_pid: u32,
        name: &str,
        rsp: u64,
        kernel_stack_top: u64,
        kernel_stack: Box<AlignedKStack>,
        mut obj_id: Option<ObId>,
        mut ob_id: Option<ObId>,
        mut thread_obj_id: Option<ObId>,
        parent_token: crate::security::token::Token,
        address_space: crate::memory::address_space::AddressSpace,
    ) -> Result<u32, &'static str> {
        if kernel_stack_top == 0 {
            kerror!(LogSubsys::Sched, "[BUGCHECK] TID=NEW kernel_stack_top=0");
            return Err("kernel_stack_top is 0");
        }
        if self.next_pid == u32::MAX || self.next_tid == u32::MAX {
            return Err("PID/TID space exhausted");
        }

        // Reserve both table slots before creating any Ob object or taking a
        // PID/TID. A failed reservation must not leak `eproc/<pid>`,
        // `proc/<pid>`, `kthread/<tid>` or a namespace entry.
        let ep_slot = self.resolve_eprocess_slot()?;
        let th_slot = self.resolve_kthread_slot()?;

        let pid = self.next_pid;
        let tid = self.next_tid;

        const _: () = ();
        let made_obj = obj_id.is_none();
        let made_ob = ob_id.is_none();
        let made_thread = thread_obj_id.is_none();
        // F-04: create Ob objects inside the lock with the *real* pid/tid.
        // The process object is deliberately NOT inserted into
        // `\Process\<pid>` here: it remains in `Initializing` until
        // `finalize_process_initialization` installs the final token, argv,
        // stdio handles and security descriptor. Any failure closes every
        // object created so far (transactional rollback).
        if made_obj {
            let name = alloc::format!("eproc/{}", pid);
            match object::ob_create_object(object::ObType::Process, &name, pid as u64, 0, None) {
                Ok(id) => obj_id = Some(id),
                Err(_) => return Err("NoMem for process Ob object"),
            }
        }
        if made_ob {
            let ob_name = alloc::format!("proc/{}", pid);
            match object::ob_create_object(object::ObType::Process, &ob_name, pid as u64, 0, None) {
                Ok(id) => ob_id = Some(id),
                Err(_) => {
                    if let Some(id) = obj_id.take() { let _ = object::ob_close_object(id); }
                    return Err("NoMem for process namespace Ob object");
                }
            }
        }
        if made_thread {
            let tname = alloc::format!("kthread/{}", tid);
            match object::ob_create_object(object::ObType::Thread, &tname, tid as u64, 0, None) {
                Ok(id) => thread_obj_id = Some(id),
                Err(_) => {
                    if let Some(id) = ob_id.take() { let _ = object::ob_close_object(id); }
                    if let Some(id) = obj_id.take() { let _ = object::ob_close_object(id); }
                    return Err("NoMem for thread Ob object");
                }
            }
        }
        crate::serial_println!("[SPAWN] pid={} tid={} name={} obj_id={:?} ob_id={:?} thread_obj_id={:?}", pid, tid, name, obj_id, ob_id, thread_obj_id);

        let mut eproc = Eprocess {
            pid,
            name: crate::scheduler::types::KernelName::from_path(name),
            parent_pid,
            handle_table: crate::handle::HandleTable::with_defaults(),
            cwd_drive,
            cwd_path: cwd_path.to_string(),
            heap_base,
            heap_break: heap_base,
            user_slot: Some(slot_idx),
            mmap_regions: alloc::vec::Vec::new(),
            mmap_next: crate::arch::x64::paging::MMAP_BASE,
            thread_count: 1,
            exit_code: 0,
            state: crate::scheduler::types::ProcessState::Initializing,
            kill_pending: false,
            obj_id,
            ob_id,
            address_space,
            token: parent_token,
            vt_num: 0,
            args: [0u8; 256],
            user_stacks: crate::scheduler::user_stack::UserStackTable::for_process(Some(slot_idx)),
        };

        let mut thread = Kthread::new_ring3_with_stack(tid, pid, entry, rsp, kernel_stack_top, kernel_stack);
        thread.obj_id = thread_obj_id;
        // Phase 14-A: the process's initial thread inherits the process name.
        thread.name = crate::scheduler::types::KernelName::from_path(name);
        thread.state = ThreadState::Suspended;
        eproc.user_stacks.set_initial_owner(tid);

        self.next_pid += 1;
        self.next_tid += 1;
        self.put_eprocess(ep_slot, eproc);
        self.put_kthread(th_slot, Box::new(thread));

        kdebug!(LogSubsys::Sched, "PID {} created (Initializing, private Ob {})", pid,
            if obj_id.is_some() { "yes" } else { "no" });
        crate::trace_sched!(1, pid, 0);
        Ok(pid)
    }

    /// Publish a fully-initialized suspended process's initial thread as
    /// `Ready` (`Suspended -> Runnable -> Ready`). Idempotent: only a process
    /// in `ProcessState::Suspended` can activate. `Initializing` is refused
    /// until `finalize_process_initialization` installed token/args/stdio/SD
    /// and published the namespace object.
    pub fn process_activation_outcome(&mut self, pid: u32) -> ProcessActivationOutcome {
        let Some(ep) = self.find_eprocess(pid) else {
            return ProcessActivationOutcome::NotFound;
        };
        match ep.state {
            crate::scheduler::types::ProcessState::Initializing => {
                return ProcessActivationOutcome::NotReady;
            }
            crate::scheduler::types::ProcessState::Suspended => {}
            _ => return ProcessActivationOutcome::AlreadyActive,
        }
        let mut activated = false;
        for k in self.kthreads.iter_mut().flatten() {
            if k.pid == pid && k.state == ThreadState::Suspended {
                Self::make_thread_ready(k);
                activated = true;
            }
        }
        if activated {
            if let Some(ep) = self.find_eprocess_mut(pid) {
                ep.state = crate::scheduler::types::ProcessState::Runnable;
            }
            ProcessActivationOutcome::Activated
        } else {
            ProcessActivationOutcome::AlreadyActive
        }
    }

    /// Compatibility boolean wrapper used by tests and internal callers.
    pub fn activate_suspended_process(&mut self, pid: u32) -> bool {
        matches!(self.process_activation_outcome(pid), ProcessActivationOutcome::Activated)
    }

    /// #501: mark the Ring-3 bootstrap hand-off *target* thread `Running`.
    ///
    /// Resolves the thread by `target_tid`, never via `current_kthread_mut()`:
    /// since #482 the per-CPU `KPRCB.current_thread` still points at the
    /// bootstrap thread until the deferred publication that happens just
    /// before the Ring-3 `iretq`, so `current_kthread_mut()` resolves to boot
    /// and would leave the target `Suspended`. `schedule()` only ever commits
    /// `Ready` candidates, so a `Suspended` target is never scheduled again —
    /// NeoInit never reaches its first syscall and the shell never starts.
    ///
    /// Returns `true` when a thread with `target_tid` was found.
    pub fn mark_handoff_target_running(&mut self, target_tid: u32) -> bool {
        let found = match self.find_kthread_mut(target_tid) {
            Some(k) => {
                // A hand-off target must not remain stale in a run queue if it
                // was already activated/Ready, and it is committed Running so
                // it needs the same fresh slice/accounting/priority baseline as
                // any other dispatch.
                Self::remove_from_run_queue(k);
                crate::scheduler::diag::run_ev(crate::scheduler::diag::RUN_SITE_USERMODE, k);
                k.state = ThreadState::Running;
                Self::account_dispatch(k);
                true
            }
            None => false,
        };
        if found {
            let pid = self.find_kthread(target_tid).map(|k| k.pid).unwrap_or(0);
            if let Some(ep) = self.find_eprocess_mut(pid) {
                if ep.state == crate::scheduler::types::ProcessState::Runnable
                    || ep.state == crate::scheduler::types::ProcessState::Suspended
                {
                    ep.state = crate::scheduler::types::ProcessState::Running;
                }
            }
        }
        found
    }

    /// Ensure the eprocesses and kthreads Vecs have at least one free slot,
    /// growing them now so no realloc happens inside the critical section.
    /// P0.2: use try_reserve to avoid panic on OOM (was push() panic).
    pub fn ensure_slots(&mut self) -> Result<(), &'static str> {
        if self.eprocesses.iter().position(|e| e.is_none()).is_none() {
            self.eprocesses.try_reserve(1).map_err(|_| "NoMem for eprocess slot")?;
            self.eprocesses.push(None);
        }
        if self.kthreads.iter().position(|t| t.is_none()).is_none() {
            self.kthreads.try_reserve(1).map_err(|_| "NoMem for kthread slot")?;
            self.kthreads.push(None);
        }
        Ok(())
    }

    /// Resolve a free eprocess slot. `Err` (never panic) when none is free —
    /// the caller must have called `ensure_slots()` (NEODOS-08 / #638).
    pub(crate) fn resolve_eprocess_slot(&mut self) -> Result<usize, &'static str> {
        self.eprocesses.iter().position(|e| e.is_none())
            .ok_or("EPROCESS table full (ensure_slots not called or OOM)")
    }

    /// Resolve a free kthread slot. `Err` (never panic) when none is free.
    pub(crate) fn resolve_kthread_slot(&mut self) -> Result<usize, &'static str> {
        self.kthreads.iter().position(|t| t.is_none())
            .ok_or("KTHREAD table full (ensure_slots not called or OOM)")
    }

    /// Add an additional thread to an existing EPROCESS (Ring 3).
    /// Legacy/test helper: validates the process before consuming a TID so a
    /// failed allocation cannot leak IDs, and only publishes the thread after
    /// all potentially failing steps succeed.
    pub fn add_thread_to_process(&mut self, pid: u32, entry: u64, _user_stack: u64) -> Option<u32> {
        let ep_idx = self.eprocesses.iter().position(|e| {
            e.as_ref().is_some_and(|ep| ep.pid == pid)
        })?;
        let _slot_idx = self.eprocesses[ep_idx].as_ref()?.user_slot?;
        if self.next_tid == u32::MAX {
            return None;
        }
        let th_slot = self.alloc_kthread_slot()?;
        let tid = self.next_tid;
        let (stack_id, region) = self.eprocesses[ep_idx]
            .as_mut()?
            .user_stacks
            .reserve(tid)?;
        let mut thread = Kthread::new_ring3(tid, pid, entry, region.usable_top);
        let tname = alloc::format!("kthread/{}", tid);
        if let Ok(kid) = object::ob_create_object(ObType::Thread, &tname, tid as u64, 0, None) {
            thread.obj_id = Some(kid);
        }
        let activated = self.eprocesses[ep_idx]
            .as_mut()
            .is_some_and(|eproc| eproc.user_stacks.activate(stack_id, tid, region.generation));
        if !activated {
            // Roll back the reservation and any Ob thread object created for
            // the failed publication; no slot/state may become visible.
            if let Some(kid) = thread.obj_id.take() {
                let _ = object::ob_close_object(kid);
            }
            if let Some(eproc) = self.eprocesses[ep_idx].as_mut() {
                let _ = eproc.user_stacks.abort_reservation(stack_id, tid, region.generation);
            }
            drop(thread);
            return None;
        }
        if let Some(eproc) = self.eprocesses[ep_idx].as_mut() {
            eproc.thread_count += 1;
        }
        self.next_tid += 1;
        thread.state = ThreadState::Suspended;
        self.put_kthread(th_slot, Box::new(thread));
        if let Some(k) = self.kthreads[th_slot].as_mut() {
            Self::make_thread_ready(k);
        }
        Some(tid)
    }

    /// Transactional `ObCreate(Thread)` for the current process: one
    /// authoritative Thread object with an explicit owner/DACL, a creator
    /// handle/reserved reference, a distinct per-thread user stack slice and
    /// entry validation. The thread becomes Ready only after every fallible
    /// step succeeded; failures roll back the object/handle/slot exactly once.
    pub fn create_thread_in_current_process(
        &mut self,
        entry: u64,
        creator_token: &crate::security::token::Token,
    ) -> Result<(u32, u8), ThreadCreateError> {
        let pid = self.current_pid();
        let ep_idx = self.eprocesses.iter().position(|e| {
            e.as_ref().is_some_and(|ep| ep.pid == pid)
        }).ok_or(ThreadCreateError::NoProcess)?;
        let (slot_idx, ep_token, root) = {
            let ep = self.eprocesses[ep_idx].as_ref().unwrap();
            match ep.state {
                crate::scheduler::types::ProcessState::Runnable
                | crate::scheduler::types::ProcessState::Running => {}
                _ => return Err(ThreadCreateError::BadState),
            }
            let slot = ep.user_slot.ok_or(ThreadCreateError::NoProcess)?;
            (slot, ep.token.clone(), ep.address_space.root)
        };
        let code_base = crate::arch::x64::paging::user_slot_code_base(slot_idx);
        let code_end = code_base.saturating_add(
            crate::arch::x64::paging::user_slot_code_size(slot_idx),
        );
        if entry < code_base || entry >= code_end {
            return Err(ThreadCreateError::InvalidEntry);
        }
        if !self.eprocesses[ep_idx].as_ref().unwrap().handle_table.has_handle_capacity() {
            return Err(ThreadCreateError::TableFull);
        }
        if self.next_tid == u32::MAX {
            return Err(ThreadCreateError::NoMem);
        }
        let tid = self.next_tid;
        // Transactional stack-ownership reservation: independent of
        // thread_count, unique region, guard page, mapped/zeroed before the
        // thread can become visible.
        let (stack_id, region, was_mapped) = {
            let ep = self.eprocesses[ep_idx].as_mut().unwrap();
            let (id, region) = ep.user_stacks.reserve(tid)
                .ok_or(ThreadCreateError::StackExhausted)?;
            let was_mapped = region.mapped;
            (id, region, was_mapped)
        };
        let mut newly_mapped = false;
        if root != 0 && !was_mapped {
            if !crate::arch::x64::paging::map_thread_stack_in_root(
                root, region.usable_base, region.usable_top, region.guard_base,
            ) {
                if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
                    let _ = ep.user_stacks.abort_reservation(stack_id, tid, region.generation);
                }
                return Err(ThreadCreateError::NoMem);
            }
            newly_mapped = true;
            if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
                ep.user_stacks.mark_mapped(stack_id);
            }
        }
        let rollback_stack = |this: &mut Scheduler| {
            if newly_mapped && root != 0 {
                let _ = crate::arch::x64::paging::release_owned_pages_in_root(
                    root, region.usable_base, region.usable_top,
                );
            }
            if let Some(ep) = this.eprocesses[ep_idx].as_mut() {
                let _ = ep.user_stacks.abort_reservation(stack_id, tid, region.generation);
                if newly_mapped {
                    // Re-insertion after clearing `mapped` for an unmapped
                    // reservation keeps future reuse from assuming present.
                    if let Some(r) = ep.user_stacks.region_mut(stack_id) {
                        r.mapped = false;
                    }
                }
            }
        };

        let th_slot = match self.alloc_kthread_slot() {
            Some(s) => s,
            None => {
                rollback_stack(self);
                return Err(ThreadCreateError::NoMem);
            }
        };
        let ob_id = match object::ob_create_object(
            ObType::Thread,
            &alloc::format!("thread/{}", tid),
            tid as u64,
            0,
            None,
        ) {
            Ok(id) => id,
            Err(_) => {
                rollback_stack(self);
                return Err(ThreadCreateError::NoMem);
            }
        };
        let sd = crate::security::access::descriptor_for_process(creator_token, &ep_token);
        if crate::object::ob_set_security(ob_id, sd).is_err() {
            let _ = object::ob_close_object(ob_id);
            rollback_stack(self);
            return Err(ThreadCreateError::Security);
        }
        if object::ob_reference(ob_id).is_err() {
            let _ = object::ob_close_object(ob_id);
            rollback_stack(self);
            return Err(ThreadCreateError::NoMem);
        }
        let handle_entry = crate::handle::HandleEntry::ob_object(
            ob_id, crate::security::acl::ACCESS_ALL,
        );
        let fd = self.eprocesses[ep_idx]
            .as_mut()
            .and_then(|ep| ep.handle_table.alloc_handle(handle_entry));
        let fd = match fd {
            Some(fd) => fd,
            None => {
                // Drop the handle reference and the scheduler reference.
                let _ = object::ob_close_object(ob_id);
                let _ = object::ob_close_object(ob_id);
                rollback_stack(self);
                return Err(ThreadCreateError::TableFull);
            }
        };
        let mut thread = Kthread::new_ring3(tid, pid, entry, region.usable_top);
        thread.obj_id = Some(ob_id);
        thread.state = ThreadState::Suspended;
        let activated = self.eprocesses[ep_idx]
            .as_mut()
            .is_some_and(|ep| ep.user_stacks.activate(stack_id, tid, region.generation));
        if !activated {
            // The handle and the thread's Ob reference were already created;
            // undo both exactly once before releasing the stack reservation.
            if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
                ep.handle_table.set(fd, crate::handle::HandleEntry::closed());
            }
            // One close drops the handle reference, the other the Thread
            // object's initial reference (thread.obj_id).
            let _ = object::ob_close_object(ob_id);
            let _ = object::ob_close_object(ob_id);
            rollback_stack(self);
            return Err(ThreadCreateError::NoMem);
        }
        if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
            ep.thread_count += 1;
        }
        self.next_tid += 1;
        self.put_kthread(th_slot, Box::new(thread));
        if let Some(k) = self.kthreads[th_slot].as_mut() {
            Self::make_thread_ready(k);
        }
        crate::scheduler::request_resched();
        Ok((tid, fd))
    }

    pub fn spawn_kthread(&mut self, entry: u64, priority: u8) -> Option<u32> {
        self.spawn_kthread_named(entry, priority, "kthread")
    }

    /// Phase 14-A: kernel-thread spawn with an explicit bounded name.
    pub fn spawn_kthread_named(&mut self, entry: u64, priority: u8, name: &str) -> Option<u32> {
        if self.next_pid == u32::MAX || self.next_tid == u32::MAX {
            return None;
        }
        let th_slot = match self.alloc_kthread_slot() {
            Some(s) => s,
            None => return None,
        };
        let ep_slot = match self.alloc_eprocess_slot() {
            Some(s) => s,
            None => return None,
        };
        let tid = self.next_tid;
        self.next_tid += 1;

        // Heap-allocated kernel stack: avoids BSS linker aliasing that
        // corrupted the initial iretq frame when a static array was used.
        let stack = AlignedKStack::new_boxed();
        let kernel_stack_top = stack.0.as_ptr() as u64 + KERNEL_STACK_SIZE as u64;
        let rsp = init_ring0_frame(kernel_stack_top, entry);

        let kthread = Kthread {
            rax: 0, rbx: 0, rcx: 0, rdx: 0,
            rsi: 0, rdi: 0, r8: 0, r9: 0,
            r10: 0, r11: 0, r12: 0, r13: 0,
            r14: 0, r15: 0, rbp: 0,
            rsp,
            rip: entry, rflags: 0x202,
            fx: crate::arch::x64::fpu::FxArea::initial(),
            tid,
            pid: self.next_pid,
            state: ThreadState::Suspended,
            cpu_ticks: 0,
            cpu_time: 0,
            cpu_time_base: Kthread::CPU_TIME_UNSET,
            waiting_for: None,
            wait_generation: 0,
            wait_event_ob: core::sync::atomic::AtomicU64::new(0),
            wait_wake_magic: core::sync::atomic::AtomicU64::new(0),
            execution_stopped: false,
            priority,
            base_priority: priority,
            time_slice_remaining: TIME_SLICES[priority as usize],
            ticks_since_scheduled: 0,
            kernel_stack_top,
            kernel_stack_size: KERNEL_STACK_SIZE,
            kernel_stack: Some(stack),
            teb_base: 0, cpu: 0,
            obj_id: None,
            kernel_apc_queue: VecDeque::new(),
            user_apc_queue: VecDeque::new(),
            apc_pending: false,
            is_idle: false,
            is_kernel: true,
            yield_requested: false,
            run_queue_deferred: core::sync::atomic::AtomicBool::new(false),
            timed_out: core::sync::atomic::AtomicBool::new(false),
            wait_timeout_result: core::sync::atomic::AtomicU64::new(crate::scheduler::types::WAIT_RESULT_NONE),
            name: crate::scheduler::types::KernelName::from_path(name),
        };

        let pid = self.next_pid;
        self.next_pid += 1;
        self.put_eprocess(ep_slot, Eprocess::new_kernel(pid));
        self.put_kthread(th_slot, Box::new(kthread));
        // Fase 3 P1/P5: capturar frame inicial 18 slots y canary
        let (kptr, base, top, init_rsp, ent) = {
            let k = self.kthreads[th_slot].as_ref().unwrap();
            // #348: derive the canary base from the thread's actual stack size.
            let b = k.kernel_stack_top.wrapping_sub(k.kernel_stack_size as u64);
            (&**k as *const Kthread as u64, b, k.kernel_stack_top, k.rsp, k.rip)
        };
        if let Some(k) = self.kthreads[th_slot].as_mut() {
            Self::make_thread_ready(k);
        }
        crate::arch::x64::idt::netd_record_create(kptr, base, top, init_rsp, ent);

        kdebug!(LogSubsys::Sched, "[SCHED] CREATE TID={} PID={} priority={} state=Ready",
            tid, self.next_pid - 1, priority);

        // Kernel threads are enqueued like any other Ready thread; the boot
        // thread (TID 0) is never enqueued, so the global priority scan remains
        // the fairness backstop.  See docs/scheduler/scheduler.md.
        Some(tid)
    }

    // ── Kill / Recycle ──

    /// Wake pipe readers/writers whose end closed during teardown. The
    /// scheduler lock is already held by the caller, so this uses the
    /// scheduler-local wake helper instead of KWait's public locking wrappers.
    fn wake_pipe_waits(&mut self, wakes: &[crate::object::pipe::PipeWake]) {
        for wake in wakes {
            let reason = if wake.writers {
                crate::kwait::WaitReason::PipeWrite { pipe_id: wake.pipe_id }
            } else {
                crate::kwait::WaitReason::PipeRead { pipe_id: wake.pipe_id }
            };
            self.wake_blocked_on_magic(reason.encode_magic());
            crate::scheduler::request_resched();
        }
    }

    /// Wake all threads blocked in `ObWait(Thread)`.  Used when kill terminates
    /// threads so ThreadJoin waiters cannot remain blocked forever (#945 D945-2).
    fn wake_thread_join_waiters(&mut self, tids: &[u32]) {
        for tid in tids {
            let magic = crate::kwait::WaitReason::ThreadJoin { tid: *tid }.encode_magic();
            for k in self.kthreads.iter_mut().flatten() {
                if k.state == ThreadState::Terminated {
                    continue;
                }
                if k.waiting_for == Some(magic)
                    && matches!(k.state, ThreadState::Blocked { .. })
                {
                    k.waiting_for = None;
                    crate::kwait::clear_waiter_timeout(k, magic);
                    Self::make_thread_ready(k);
                }
            }
        }
    }

    /// Kill an entire EPROCESS and all its threads.
    pub fn kill_pid(&mut self, pid: u32) -> bool {
        if pid == 0 { return false; }
        // INV-10 (source-of-truth.md): NeoInit (PID 1) must never be killed.
        // Refuse silently; callers treat `false` as "not killed".
        if pid == INIT_PID
            || (crate::usermode::neoinit_pid() != 0
                && pid == crate::usermode::neoinit_pid())
        {
            return false;
        }

        // Collect thread TIDs first: a missing process (or an already
        // reclaimed one) has no side effects and must return false.
        let tids = self.thread_tids_for_pid(pid);
        if tids.is_empty() { return false; }

        // Find eprocess slot
        let ep_idx = self.eprocesses.iter().position(|e| {
            e.as_ref().is_some_and(|ep| ep.pid == pid)
        });
        if let Some(idx) = ep_idx {
            if self.eprocesses[idx].as_ref().is_some_and(|ep| ep.kill_pending) {
                // Repeated kill request while deferred teardown is in flight.
                return true;
            }
            if let Some(ep) = self.eprocesses[idx].as_mut() {
                ep.state = crate::scheduler::types::ProcessState::Terminating;
                for tid in &tids {
                    ep.user_stacks.mark_releasing_for_tid(*tid);
                }
                // Ob refs and namespace remain owned until quiescent recycle;
                // repeated kill requests below are safe no-ops.
            }
        }

        // F-02-B / #945: if any thread of this pid is executing (or its root is
        // still active on a CPU), mark it Terminated but defer resource release,
        // waiters and Service Manager notification until the reaper runs with
        // no CPU executing the victim.
        let running = crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(pid);
        let mut deferred_kill = false;
        if let Some(ep_idx) = ep_idx {
            if running {
                if let Some(eproc) = self.eprocesses[ep_idx].as_mut() {
                    eproc.exit_code = -1;
                    eproc.kill_pending = true;
                }
                deferred_kill = true;
            } else {
                let mut pipe_wakes: Vec<crate::object::pipe::PipeWake> = Vec::new();
                let freed = match self.eprocesses[ep_idx].as_mut() {
                    Some(eproc) => free_eprocess_resources(eproc, &mut pipe_wakes),
                    None => true,
                };
                self.wake_pipe_waits(&pipe_wakes);
                if freed {
                    if let Some(eproc) = self.eprocesses[ep_idx].as_mut() {
                        release_process_ob_refs(eproc);
                        eproc.state = crate::scheduler::types::ProcessState::Quiescent;
                    }
                    self.clear_eprocess_slot(ep_idx);
                    zombie_remove_recycled(pid);
                } else {
                    if let Some(eproc) = self.eprocesses[ep_idx].as_mut() {
                        eproc.exit_code = -1;
                        eproc.kill_pending = true;
                        eproc.state = crate::scheduler::types::ProcessState::Terminating;
                    }
                    deferred_kill = true;
                }
            }
        }

        // Free all kernel stacks and unregister thread KOBJs.  Deferred kills
        // keep the Kthreads (and stacks) until the zombie reaper confirms no
        // CPU owns them.
        let mut victim_cpus: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for tid in &tids {
            if let Some(th) = self.find_kthread_mut(*tid) {
                crate::kwait::cancel_deadlines_for_tid(*tid);
                // A Ready thread must leave its CPU run queue even when the
                // process is not currently executing on any CPU (immediate
                // kill): otherwise a stale TID remains enqueued after the
                // KTHREAD slot is recycled.
                Self::remove_from_run_queue(th);
                if deferred_kill {
                    th.state = ThreadState::Terminated;
                    th.execution_stopped = false;
                    victim_cpus.push(th.cpu);
                } else {
                    // Completion is immediate (no CPU owns the pid): release
                    // the scheduler's Thread reference exactly once now.
                    release_thread_ob_ref(th);
                    th.state = ThreadState::Terminated;
                    th.execution_stopped = true;
                }
            }
            if deferred_kill {
                continue;
            }
            let th_idx = self.kthreads.iter().position(|t| {
                t.as_ref().is_some_and(|k| k.tid == *tid)
            });
            if let Some(th_idx) = th_idx {
                // #476 H1 experiment: guard the stack before dropping.
                if let Some(th) = self.kthreads[th_idx].as_mut() {
                    Self::guard_kstack_reclaim(th);
                }
                self.clear_kthread_slot(th_idx);
            }
        }

        if deferred_kill {
            // Signal victim CPUs so a Ring-0 syscall return or timer tick leaves
            // the Terminated context promptly instead of waiting for the next
            // full timeslice (#945 D945-3).
            let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
            for cpu in victim_cpus {
                if cpu == my_cpu || !crate::arch::x64::cpu_local::cpu_is_online(cpu as usize) {
                    continue;
                }
                if let Some(page) = crate::arch::x64::cpu_local::kprcb_page(cpu as usize) {
                    unsafe {
                        core::ptr::write_volatile(
                            (page + crate::arch::x64::cpu_local::OFFSET_NEED_RESCHED as u64)
                                as *mut u8,
                            1,
                        );
                    }
                    if let Some(apic) = crate::arch::x64::cpu_local::apic_id(cpu as usize) {
                        unsafe {
                            let _ = crate::arch::x64::ipi::send_ipi(
                                apic,
                                crate::arch::x64::ipi::IPI_RESCHEDULE,
                            );
                        }
                    }
                }
            }
            // Scheduler lock is held here: use the bounded, scheduler-aware
            // reclaim so the hard cap is enforced synchronously.
            defer_reap_with_scheduler(self, pid);
        } else {
            // Immediate kill: the process is gone from the EPROCESS table, so
            // waiters can observe exit safely.  Keep Ctrl+C/foreground cleanup,
            // ThreadJoin and Service Manager notifications converging through
            // the same paths as a normal exit.
            self.wake_thread_join_waiters(&tids);
            self.wake_waiters(pid);
            crate::services::notify_process_exit(pid, -1);
        }

        crate::trace_sched!(2, pid, 0); // KILL_PROCESS
        true
    }

    /// Never free a kernel stack that another CPU is still abandoning (KPRCB
    /// repointed, `mov rsp` not yet executed). Instead of leaking it
    /// (`core::mem::forget`, the #476 H1 workaround), the stack is moved to the
    /// bounded quarantine and freed later by `drain_kstack_quarantine` once no
    /// CPU is mid-switch on it (NEODOS-03 / #633). Returns true on conflict.
    fn guard_kstack_reclaim(th: &mut Kthread) -> bool {
        let top = th.kernel_stack_top;
        if let Some((owner, _otid, _opid, orsp, nks)) =
            crate::scheduler::diag::kstack::reclaim_conflict(top)
        {
            let reclaimer = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
            crate::scheduler::diag::kstack::record_conflict(
                reclaimer, owner, th.tid as u64, th.pid as u64,
                top, th.kernel_stack_size as u64, orsp, nks);
            if let Some(b) = th.take_kernel_stack() {
                quarantine_push(top, b);
            }
            true
        } else {
            false
        }
    }

    /// Recycle a terminated EPROCESS (only when last thread exits).
    /// F-02-B: releases EPROCESS resources itself (idempotent), so it is safe
    /// even when the caller did not free them first.
    pub fn recycle_terminated(&mut self, pid: u32) -> bool {
        if pid == 0 { return false; }

        // Remove eprocess slot
        let ep_idx = self.eprocesses.iter().position(|e| {
            e.as_ref().is_some_and(|ep| ep.pid == pid)
        });
        if let Some(ep_idx) = ep_idx {
            let deferred_kill = self.eprocesses[ep_idx]
                .as_ref()
                .is_some_and(|ep| ep.kill_pending);
            let tids: Vec<u32> = self.thread_tids_for_pid(pid);
            // F-02-B: release external resources exactly once (idempotent; may
            // already be done by terminate_current).  If a CPU still uses the
            // root, keep the whole EPROCESS/threads so the zombie queue retries
            // instead of leaking frames/handles or dropping the obligation.
            let mut pipe_wakes: Vec<crate::object::pipe::PipeWake> = Vec::new();
            let freed = match self.eprocesses[ep_idx].as_mut() {
                Some(ep) => free_eprocess_resources(ep, &mut pipe_wakes),
                None => true,
            };
            self.wake_pipe_waits(&pipe_wakes);
            if !freed {
                return false;
            }
            // Freeing the address space/resources succeeded and the slot is
            // quiescent: release the scheduler's Ob refs exactly once now.
            if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
                // Closed user handles were already dropped by
                // free_eprocess_resources; process Ob refs are still ours.
                release_process_ob_refs(ep);
                ep.state = crate::scheduler::types::ProcessState::Quiescent;
            }
            let exit_code = if deferred_kill {
                // The victim has left every CPU: mark the process dead now,
                // before publishing completion.
                if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
                    ep.thread_count = 0;
                    ep.exit_code = -1;
                    ep.kill_pending = false;
                }
                -1
            } else {
                self.eprocesses[ep_idx]
                    .as_ref()
                    .map_or(-1, |ep| ep.exit_code)
            };
            // Quiescence confirmed by the caller (no CPU runs this pid and its
            // address-space root is no longer active): mark every thread
            // stopped before signaling joiners/process waiters. Completion is
            // published only here, never at initial termination request.
            for tid in &tids {
                if let Some(th) = self.find_kthread_mut(*tid) {
                    th.state = ThreadState::Terminated;
                    th.execution_stopped = true;
                    crate::kwait::cancel_deadlines_for_tid(*tid);
                    release_thread_ob_ref(th);
                }
            }
            self.wake_thread_join_waiters(&tids);
            self.wake_waiters(pid);
            crate::services::notify_process_exit(pid, exit_code);
            // Remove all remaining threads (should be 0 at this point)
            for tid in &tids {
                let th_idx = self.kthreads.iter().position(|t| {
                    t.as_ref().is_some_and(|k| k.tid == *tid)
                });
                if let Some(th_idx) = th_idx {
                    if let Some(th) = self.kthreads[th_idx].as_mut() {
                        release_thread_ob_ref(th);
                        // #476 H1 experiment: do not free a stack another CPU
                        // is still abandoning (leaked instead).
                        Self::guard_kstack_reclaim(th);
                    }
                    self.clear_kthread_slot(th_idx);
                }
            }
            if let Some(ep) = self.eprocesses[ep_idx].as_mut() {
                ep.state = crate::scheduler::types::ProcessState::Reclaimed;
            }
            // Drop eprocess (frees handle_table Vec, mmap_regions Vec, cwd_path String)
            self.clear_eprocess_slot(ep_idx);
            zombie_remove_recycled(pid);
            crate::trace_sched!(3, pid, 0); // RECYCLE_SLOT
            true
        } else {
            false
        }
    }

    /// Centralized termination for current thread/process (used by sys_exit and exception path).
    /// Mirrors handler_exit logic: decrement thread_count, free resources if last thread, wake waiters, defer reap.
    /// Must be called with scheduler lock held and interrupts disabled. Caller must set need_resched after.
    /// F-01: uses per-CPU identity (KPRCB) when available and belongs to this Scheduler, not global current_tid.
    pub fn terminate_current(&mut self, exit_code: i64) -> Option<u32> {
        // P0.2: also take USER_MEMORY_LOCK (order SCHEDULER -> USER_MEMORY_LOCK)
        // to make free/unmap atomic against copy_user_string validation+read.
        let _mem_guard = crate::syscall::util::USER_MEMORY_LOCK.lock();
        // F-01: per-CPU current thread (SMP) — fallback to global for tests/early boot/local schedulers
        let (tid, pid) = if self.kprcb_thread_in_self() {
            if let Some(t) = crate::arch::x64::cpu_local::try_per_cpu_tid() {
                let p = crate::arch::x64::cpu_local::try_per_cpu_pid().unwrap_or_else(|| self.current_pid());
                (t, p)
            } else {
                (self.current_tid, self.current_pid())
            }
        } else {
            (self.current_tid, self.current_pid())
        };
        if tid == 0 || pid == 0 { return None; }
        // Remove from runqueue using the correct Kthread (per-CPU tid).
        // execution_stopped stays false until a later schedule reaps this tid
        // on another stack (this CPU is still executing the termination path).
        if let Some(k) = self.find_kthread_mut(tid) {
            Self::remove_from_run_queue(k);
            k.state = ThreadState::Terminated;
            k.execution_stopped = false;
        } else if let Some(k) = self.current_kthread_mut() {
            // Fallback (should not happen)
            Self::remove_from_run_queue(k);
            k.state = ThreadState::Terminated;
            k.execution_stopped = false;
        }
        crate::kwait::cancel_deadlines_for_tid(tid);
        // #765: the stack of this thread is still the live context of this
        // CPU. Defer reclamation to a later schedule() on another stack.
        self.reap_pending.push(tid);
        let mut do_reap: Option<u32> = None;
        let mut pipe_wakes: Vec<crate::object::pipe::PipeWake> = Vec::new();
        if let Some(ep) = self.find_eprocess_mut(pid) {
            ep.thread_count = ep.thread_count.saturating_sub(1);
            ep.exit_code = exit_code;
            ep.user_stacks.mark_releasing_for_tid(tid);
            if ep.thread_count == 0 {
                ep.state = crate::scheduler::types::ProcessState::Terminating;
                // Free all external resources through the single idempotent
                // teardown path (including the private address-space root).
                // A false result leaves the EPROCESS for the zombie retry.
                let _ = free_eprocess_resources(ep, &mut pipe_wakes);
                // Process/Thread completion is published by the reaper only
                // after quiescence is confirmed (no CPU still executing this
                // pid/thread). Schedule the zombie here.
                do_reap = Some(pid);
            }
        }
        // Pipe readers/writers were already woken by the teardown path. Thread
        // joiners are NOT woken here: execution_stopped is still false while
        // this CPU runs the termination path; the reaper publishes completion
        // after quiescence.
        self.wake_pipe_waits(&pipe_wakes);
        // Check waitpid global
        if let Some(ep) = self.find_eprocess(pid) {
            if ep.thread_count == 0 && pid == crate::usermode::current_wait_pid() {
                crate::usermode::request_exit_to_kernel();
            }
        }
        if let Some(pid) = do_reap {
            defer_reap_with_scheduler(self, pid);
        }
        Some(pid)
    }

    /// Remove a single terminated thread.  Returns true if the thread was found.
    /// Does NOT free EPROCESS resources — only frees the kernel stack.
    /// Reclaim terminated threads whose kernel stack is no longer the live
    /// execution context of any CPU (#765).
    ///
    /// Called at the start of scheduling: by then the caller is running on a
    /// different stack, so any pending thread whose `KPRCB.current_thread` no
    /// longer points at it can be freed safely. Threads still current on some
    /// CPU (or this one) stay queued for the next safe point.
    pub fn reap_terminated(&mut self) -> usize {
        if self.reap_pending.is_empty() {
            return 0;
        }
        let pending = core::mem::take(&mut self.reap_pending);
        let current = self.current_tid_for_this_cpu();
        let mut reaped = 0usize;
        for tid in pending {
            let Some(kthread) = self.find_kthread(tid) else { continue };
            let kptr = kthread as *const Kthread;
            let still_running =
                crate::arch::x64::cpu_local::kthread_current_cpu(kptr).is_some();
            if tid == current || still_running {
                self.reap_pending.push(tid);
                continue;
            }
            if self.recycle_thread(tid) {
                reaped += 1;
            }
        }
        reaped
    }

    pub fn recycle_thread(&mut self, tid: u32) -> bool {
        let th_idx = self.kthreads.iter().position(|t| {
            t.as_ref().is_some_and(|k| k.tid == tid)
        });
        let Some(th_idx) = th_idx else { return false };
        // Mark quiescent and publish ThreadJoin completion before releasing the
        // slot. The scheduler's own Ob reference is dropped with ob_close so an
        // outstanding joiner handle keeps the completion object alive.
        let mut owner_pid = 0u32;
        if let Some(th) = self.kthreads[th_idx].as_mut() {
            owner_pid = th.pid;
            th.execution_stopped = true;
            crate::kwait::cancel_deadlines_for_tid(tid);
            release_thread_ob_ref(th);
            // #476 H1 experiment: guard the stack before dropping.
            Self::guard_kstack_reclaim(th);
        }
        // User-stack ownership is released only here, after this thread is
        // quiescent on every CPU; sanitize pages before the region becomes
        // reusable by a later thread. Process teardown resets the table.
        if let Some(ep) = self.find_eprocess_mut(owner_pid) {
            ep.user_stacks.mark_releasing_for_tid(tid);
            if let Some(region) = ep.user_stacks.release_for_tid(tid) {
                let root = ep.address_space.root;
                if root != 0 && region.mapped {
                    crate::arch::x64::paging::sanitize_thread_stack_in_root(
                        root, region.usable_base, region.usable_top,
                    );
                }
            }
        }
        self.wake_thread_join_waiters(&[tid]);
        self.clear_kthread_slot(th_idx);
        crate::trace_sched!(3, tid as u64, 1);
        true
    }

    // ── Wake helpers ──

}
