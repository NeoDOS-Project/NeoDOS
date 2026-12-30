// ── Unified Wait Engine (KWait)
//
// Replaces all ad-hoc blocking/wake mechanisms with a single abstraction.
// Every blocking operation (pipe read, IRP complete, thread join, child exit,
// event wait, timer) goes through KWait.
//
// ABI frozen at v0.42 — WaitReason variants and magic encoding must not change.
//
// Synchronization and lock-order contract:
// - Every wait operation gets a unique `Kthread::wait_generation` (monotonic,
//   never reset) while the scheduler lock is held. Deadline entries carry
//   `(magic, tid, generation, deadline)` so an expired deadline can only wake
//   the exact wait that armed it; stale timeouts and same-(magic,tid) ABA
//   races are ignored.
// - Lock order is `SCHEDULER -> WAIT_DEADLINES`. Waits arm the deadline under
//   the scheduler critical section that publishes `Blocked`; wakers cancel the
//   exact waiter's deadline under the same scheduler lock; `sweep` takes
//   WAIT_DEADLINES only long enough to pop an expired entry and releases it
//   before taking the scheduler lock in `kwait_wake_timed_out`.
// - A waiter has exactly one terminal transition from `Blocked` to
//   `Ready`: normal wake (`kwait_wake`/`kwait_wake_n`, scheduler wake helpers)
//   or timeout (`kwait_wake_timed_out`). Both check `waiting_for` and the
//   generation under the scheduler lock, clear `waiting_for` atomically with
//   the transition, and clear the staged timeout result on a real wake.
// - `kwait_wake_n` and `kwait_wake` share the same per-waiter wake path; the
//   former stops after `max_waiters` matching waiters.

use crate::scheduler::{self, Kthread, ThreadState, WAIT_RESULT_NONE};
use crate::hal::irql::{self, DISPATCH_LEVEL};

/// Magic number base for each wait reason type — F-03: full-width 64-bit.
/// High 32 bits encode the reason tag, low 32 bits carry the full instance ID
/// (no 16-bit truncation). This eliminates ABA collisions like PID 1 vs 65537.
const TAG_PIPE: u32      = 0x0001;
const TAG_IRP: u32       = 0x0002;
const TAG_THREAD: u32    = 0x0003;
const TAG_CHILD: u32     = 0x0004;
const TAG_EVENT: u32     = 0x0005;
const TAG_TIMER: u32     = 0x0006;
const TAG_APC: u32       = 0x0007;
const TAG_SEMAPHORE: u32 = 0x0008;
const TAG_SOCKET_READ: u32    = 0x0009;
const TAG_SOCKET_CONNECT: u32 = 0x000A;
const TAG_SOCKET_ACCEPT: u32  = 0x000B;
const TAG_KEYBOARD: u32       = 0x000C;
const TAG_SOCKET_WRITE: u32   = 0x000D;
const TAG_SLEEP: u32          = 0x000E;
const TAG_PIPE_WRITE: u32      = 0x000F;

#[inline(always)]
fn make_magic(tag: u32, id: u32) -> u64 {
    ((tag as u64) << 32) | (id as u64)
}
#[inline(always)]
fn magic_tag(magic: u64) -> u32 { (magic >> 32) as u32 }
#[inline(always)]
fn magic_id(magic: u64) -> u32 { (magic & 0xFFFF_FFFF) as u32 }

/// Sentinel waiter id for legacy `register_deadline` callers/tests that are
/// not tied to a concrete Kthread. Real waits always register their TID.
const ANY_TID: u32 = u32::MAX;

/// Staged return values for waiters aborted by object destruction. These match
/// the syscall ABI encoding of `SyscallError::NoEnt` (-2) and `BadF` (-5),
/// defined here so object managers do not depend on the syscall module.
pub const WAIT_ABORT_RESULT_NOT_FOUND: u64 = (-2i64) as u64;
pub const WAIT_ABORT_RESULT_BAD_HANDLE: u64 = (-5i64) as u64;

/// WaitReason encodes what a thread is waiting for.
/// Variants MUST NOT be reordered or removed (ABI freeze v0.42).
/// New variants may be appended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WaitReason {
    /// Waiting for pipe data (pipe_id in low 16 bits)
    PipeRead { pipe_id: u16 },
    /// Waiting for an IRP to complete (irp_id)
    IrpComplete { irp_id: u32 },
    /// Waiting for a thread to exit (tid)
    ThreadJoin { tid: u32 },
    /// Waiting for a child process to exit (pid)
    ChildExit { pid: u32 },
    /// Waiting for an event bus event
    Event { event_type: u32 },
    /// Waiting for a timer to expire (timer_id)
    Timer { timer_id: u32 },
    /// Waiting for an APC to be delivered
    Alertable,
    /// Waiting on a semaphore (sem_id)
    Semaphore { sem_id: u32 },
    /// Waiting for socket data to be readable (socket_id)
    SocketRead { socket_id: u32 },
    /// Waiting for a socket connection to complete (socket_id)
    SocketConnect { socket_id: u32 },
    /// Waiting to accept a new connection (socket_id)
    SocketAccept { socket_id: u32 },
    /// Waiting for space in the TCP send buffer (socket_id).
    SocketWrite { socket_id: u32 },
    /// Waiting for a raw keyboard event on VT `vt` (#466).
    Keyboard { vt: u32 },
    /// Timed sleep or a timeout-only wait: the deadline is the only waker.
    /// `id` keeps concurrent sleepers on distinct magic values (the deadline
    /// registry is keyed by magic, so a shared value would expire all of them).
    Sleep { id: u32 },
    /// Waiting for space in a full pipe, or for the reader to close it so the
    /// writer can report `EPIPE` instead of blocking forever.
    PipeWrite { pipe_id: u16 },
}

impl WaitReason {
    /// Encode this wait reason into a magic u64 for the scheduler — F-03 full-width.
    /// High 32: tag, Low 32: full instance ID (no truncation).
    pub fn encode_magic(&self) -> u64 {
        match *self {
            WaitReason::PipeRead { pipe_id }  => make_magic(TAG_PIPE, pipe_id as u32),
            WaitReason::IrpComplete { irp_id } => make_magic(TAG_IRP, irp_id),
            WaitReason::ThreadJoin { tid }     => make_magic(TAG_THREAD, tid),
            WaitReason::ChildExit { pid }      => make_magic(TAG_CHILD, pid),
            WaitReason::Event { event_type }   => make_magic(TAG_EVENT, event_type),
            WaitReason::Timer { timer_id }      => make_magic(TAG_TIMER, timer_id),
            WaitReason::Alertable              => make_magic(TAG_APC, 0),
            WaitReason::Semaphore { sem_id }   => make_magic(TAG_SEMAPHORE, sem_id),
            WaitReason::SocketRead { socket_id }   => make_magic(TAG_SOCKET_READ, socket_id),
            WaitReason::SocketConnect { socket_id } => make_magic(TAG_SOCKET_CONNECT, socket_id),
            WaitReason::SocketAccept { socket_id }  => make_magic(TAG_SOCKET_ACCEPT, socket_id),
            WaitReason::SocketWrite { socket_id }   => make_magic(TAG_SOCKET_WRITE, socket_id),
            WaitReason::Keyboard { vt }             => make_magic(TAG_KEYBOARD, vt),
            WaitReason::Sleep { id }                => make_magic(TAG_SLEEP, id),
            WaitReason::PipeWrite { pipe_id }       => make_magic(TAG_PIPE_WRITE, pipe_id as u32),
        }
    }

    pub fn decode_magic(magic: u64) -> Option<WaitReason> {
        let tag = magic_tag(magic);
        let id = magic_id(magic);
        Some(match tag {
            TAG_PIPE      => WaitReason::PipeRead { pipe_id: id as u16 },
            TAG_IRP       => WaitReason::IrpComplete { irp_id: id },
            TAG_THREAD    => WaitReason::ThreadJoin { tid: id },
            TAG_CHILD     => WaitReason::ChildExit { pid: id },
            TAG_TIMER     => WaitReason::Timer { timer_id: id },
            TAG_EVENT     => WaitReason::Event { event_type: id },
            TAG_APC       => WaitReason::Alertable,
            TAG_SEMAPHORE => WaitReason::Semaphore { sem_id: id },
            TAG_SOCKET_READ    => WaitReason::SocketRead { socket_id: id },
            TAG_SOCKET_CONNECT => WaitReason::SocketConnect { socket_id: id },
            TAG_SOCKET_ACCEPT  => WaitReason::SocketAccept { socket_id: id },
            TAG_SOCKET_WRITE   => WaitReason::SocketWrite { socket_id: id },
            TAG_KEYBOARD       => WaitReason::Keyboard { vt: id },
            TAG_SLEEP          => WaitReason::Sleep { id },
            TAG_PIPE_WRITE     => WaitReason::PipeWrite { pipe_id: id as u16 },
            _ => return None,
        })
    }
}

/// Result of publishing the current thread as blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KwaitBlockOutcome {
    /// Parked without a finite deadline (or the deadline was cleared).
    Blocked,
    /// Parked with the finite deadline atomically registered.
    BlockedWithDeadline,
    /// Current thread was already Terminated; it was not parked.
    NotBlocked,
    /// Deadline table is full; the caller was NOT parked and must propagate
    /// an explicit resource error instead of blocking without a timeout.
    DeadlineTableFull,
}

impl KwaitBlockOutcome {
    pub fn is_blocked(self) -> bool {
        matches!(self, KwaitBlockOutcome::Blocked | KwaitBlockOutcome::BlockedWithDeadline)
    }
}

/// Block the current thread with the given wait reason.
/// The thread will be in Blocked state until `kwait_wake` is called with
/// a matching magic value.
pub fn kwait_block(reason: WaitReason) {
    let _ = kwait_block_with_deadline(reason, 0);
}

/// Prepare a thread that is about to be published `Blocked`.
///
/// Clears any timeout delivery left from a previous wait and stages the value
/// the syscall/timer return hook injects into the saved `RAX` slot when the
/// deadline expires. `WAIT_RESULT_NONE` leaves the handler's value.
pub fn prepare_waiter(k: &mut Kthread, timeout_result: u64, deadline_tsc: u64) -> u64 {
    use core::sync::atomic::Ordering;
    // Drop any stale deadline left by a previous wait of this thread. Called
    // under the scheduler lock (lock order: SCHEDULER -> WAIT_DEADLINES).
    WAIT_DEADLINES.lock().retain(|e| e.tid != k.tid);
    k.wait_generation = k.wait_generation.wrapping_add(1);
    if k.wait_generation == 0 {
        k.wait_generation = 1;
    }
    k.timed_out.store(false, Ordering::Release);
    k.wait_timeout_result.store(
        if deadline_tsc != 0 { timeout_result } else { WAIT_RESULT_NONE },
        Ordering::Release,
    );
    k.wait_generation
}

/// Block the current thread and arm a finite deadline atomically with respect
/// to the deadline tick.
///
/// Returns `true` when a finite deadline was armed, i.e. when this wait can end
/// through `deadline_tick` and must be prepared to report a timeout.
///
/// The deadline must be registered *inside* the scheduler critical section
/// that publishes the thread `Blocked`. Registering it before taking the lock
/// left a window on SMP: `deadline_tick` on another CPU could expire and
/// remove the deadline before this thread was blocked, so the wake found no
/// waiter and the thread slept forever (2-vCPU netcli stall, #920).
pub fn kwait_block_with_deadline(reason: WaitReason, deadline_tsc: u64) -> KwaitBlockOutcome {
    kwait_block_with_deadline_status(reason, deadline_tsc, WAIT_RESULT_NONE)
}

/// [`kwait_block_with_deadline`] with the staged timeout value (see
/// [`prepare_waiter`]). Used by `sys_ob_wait`, which must report `-Timeout`
/// instead of a spurious success when the deadline expires.
///
/// If the fixed deadline table has no free slot, the thread is NOT parked and
/// `DeadlineTableFull` is returned; callers must map it to an error rather than
/// sleeping forever without a timeout.
pub fn kwait_block_with_deadline_status(
    reason: WaitReason,
    deadline_tsc: u64,
    timeout_result: u64,
) -> KwaitBlockOutcome {
    let magic = reason.encode_magic();
    let armed = deadline_tsc != 0;
    let old_irql = unsafe { irql::raise_irql(DISPATCH_LEVEL) };
    let mut lock = scheduler::current_scheduler().lock();
    let mut outcome = KwaitBlockOutcome::NotBlocked;
    if let Some(k) = lock.current_kthread_mut() {
        // A remote kill may have marked this thread Terminated while it was
        // already inside the syscall. Never overwrite Terminated with Blocked
        // (or a later wake could revive it, #945 D945-1).
        if k.state != ThreadState::Terminated {
            let generation = prepare_waiter(k, timeout_result, deadline_tsc);
            if arm_waiter_deadline_gen(magic, k.tid, generation, deadline_tsc) {
                let before = k.state.to_u8();
                scheduler::Scheduler::remove_from_run_queue(k);
                k.state = ThreadState::Blocked { waiting_for: magic };
                k.waiting_for = Some(magic);
                outcome = if armed {
                    KwaitBlockOutcome::BlockedWithDeadline
                } else {
                    KwaitBlockOutcome::Blocked
                };
                crate::trace_sched_state!(k.tid, before, k.state.to_u8(), 3u8); // KWAIT_BLOCK
            } else {
                outcome = KwaitBlockOutcome::DeadlineTableFull;
            }
        }
    }
    if outcome.is_blocked() {
        crate::scheduler::request_resched();
    }
    drop(lock);
    unsafe { irql::lower_irql(old_irql) };
    outcome
}

/// Wake up to `max_waiters` threads blocked on `reason` and return how many
/// were actually woken.  Used by counting objects (semaphores) so one release
/// cannot wake every waiter (#957).
pub fn wake_waiters_n_locked(
    scheduler: &mut crate::scheduler::Scheduler,
    reason: &WaitReason,
    max_waiters: Option<u32>,
) -> u32 {
    let magic = reason.encode_magic();
    let mut woken = 0u32;
    for k in scheduler.kthreads.iter_mut().flatten() {
        if max_waiters.is_some_and(|limit| woken >= limit) {
            break;
        }
        if k.state == ThreadState::Terminated {
            continue;
        }
        if k.waiting_for == Some(magic) && matches!(k.state, ThreadState::Blocked { .. }) {
            let tid = k.tid;
            let generation = k.wait_generation;
            k.waiting_for = None;
            k.wait_wake_magic.store(magic, core::sync::atomic::Ordering::Release);
            // A real wake supersedes this waiter's timeout: clear both the
            // timeout marker and the staged result, and cancel only the
            // deadline armed for this exact wait generation.
            k.timed_out.store(false, core::sync::atomic::Ordering::Release);
            k.wait_timeout_result
                .store(crate::scheduler::WAIT_RESULT_NONE, core::sync::atomic::Ordering::Release);
            cancel_deadline_for_gen(magic, tid, generation);
            scheduler::Scheduler::make_thread_ready(k);
            scheduler::request_resched();
            woken += 1;
        }
    }
    woken
}

fn wake_waiters(reason: &WaitReason, max_waiters: Option<u32>) -> u32 {
    let old_irql = unsafe { irql::raise_irql(DISPATCH_LEVEL) };
    let mut scheduler = scheduler::current_scheduler().lock();
    let woken = wake_waiters_n_locked(&mut scheduler, reason, max_waiters);
    drop(scheduler);
    unsafe { irql::lower_irql(old_irql) };
    woken
}

/// Wake ALL threads blocked on a specific wait reason.
/// The scheduler scans all threads and transitions Blocked → Ready
/// for those whose `waiting_for` matches the encoded magic.
pub fn kwait_wake(reason: &WaitReason) {
    let _ = wake_waiters(reason, None);
}

/// Wake one waiter under the scheduler lock (deadline expiry path).
fn wake_timed_out_locked(
    scheduler: &mut crate::scheduler::Scheduler,
    reason: &WaitReason,
    tid: Option<u32>,
    generation: u64,
) {
    let magic = reason.encode_magic();
    for k in scheduler.kthreads.iter_mut().flatten() {
        if k.state == ThreadState::Terminated {
            continue;
        }
        if let Some(wanted) = tid {
            if k.tid != wanted || k.wait_generation != generation {
                continue;
            }
        } else if k.wait_generation != generation {
            // Legacy ANY_TID entry: only wake a waiter that was not armed
            // through prepare_waiter (generation 0), never a real wait.
            continue;
        }
        if k.waiting_for == Some(magic) && matches!(k.state, ThreadState::Blocked { .. }) {
            k.timed_out.store(true, core::sync::atomic::Ordering::Release);
            k.waiting_for = None;
            crate::scheduler::Scheduler::make_thread_ready(k);
            crate::scheduler::request_resched();
        }
    }
}

/// Wake the waiters of `reason` because their finite deadline expired, marking
/// them as timed out so the return hook can deliver the staged timeout value.
/// Kept for deterministic tests; production sweeps call `wake_timed_out_locked`
/// while already holding the scheduler lock (canonical SCHEDULER ->
/// WAIT_DEADLINES order).
fn kwait_wake_timed_out(
    reason: &WaitReason,
    tid: Option<u32>,
    generation: u64,
    try_only: bool,
) -> bool {
    let old_irql = unsafe { irql::raise_irql(DISPATCH_LEVEL) };
    let mut scheduler = if try_only {
        match scheduler::current_scheduler().try_lock() {
            Some(lock) => lock,
            None => {
                unsafe { irql::lower_irql(old_irql) };
                return false;
            }
        }
    } else {
        scheduler::current_scheduler().lock()
    };
    wake_timed_out_locked(&mut scheduler, reason, tid, generation);
    drop(scheduler);
    unsafe { irql::lower_irql(old_irql) };
    true
}

/// Fixed-size deadline entry. The registry is preallocated so IRQ sweeps never
/// allocate and its memory is strictly bounded.
#[derive(Clone, Copy)]
struct DeadlineEntry {
    magic: u64,
    tid: u32,
    generation: u64,
    deadline: u64,
}

/// One deadline per live kthread, plus reserved slots for legacy
/// `register_deadline`/diagnostic entries that are not tied to a thread.
const DEADLINE_CAP: usize = crate::scheduler::MAX_KTHREADS + 16;

struct DeadlineTable {
    entries: [Option<DeadlineEntry>; DEADLINE_CAP],
}

impl DeadlineTable {
    const fn new() -> Self {
        Self { entries: [None; DEADLINE_CAP] }
    }

    fn retain(&mut self, mut keep: impl FnMut(&DeadlineEntry) -> bool) {
        for slot in self.entries.iter_mut() {
            if let Some(e) = slot {
                if !keep(e) {
                    *slot = None;
                }
            }
        }
    }

    fn insert_or_update(&mut self, entry: DeadlineEntry) -> bool {
        if let Some(slot) = self.entries.iter_mut().find(|s| {
            s.is_some_and(|e| e.magic == entry.magic
                && e.tid == entry.tid
                && e.generation == entry.generation)
        }) {
            *slot = Some(entry);
            return true;
        }
        if let Some(slot) = self.entries.iter_mut().find(|s| s.is_none()) {
            *slot = Some(entry);
            return true;
        }
        false
    }

    fn take_expired(&mut self, now: u64) -> Option<DeadlineEntry> {
        let idx = self.entries.iter().position(|slot| {
            slot.is_some_and(|e| now.wrapping_sub(e.deadline) < (1u64 << 63))
        })?;
        self.entries[idx].take()
    }

    fn len(&self) -> usize {
        self.entries.iter().filter(|s| s.is_some()).count()
    }
}

static DEADLINE_OVERFLOW: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Finite-timeout waiters: `(magic, waiter_tid, wait_generation, deadline_tsc)`.
///
/// Keyed per waiter and per wait generation so two threads blocked on the same
/// object with different deadlines cannot overwrite or cancel each other's
/// timeout, and a re-wait on the same `(magic, tid)` after a timeout/wake can
/// never be terminated by a stale deadline (ABA). Legacy `register_deadline`
/// uses [`ANY_TID`] with generation 0.
///
/// The table is fixed-size (no heap allocation in IRQ sweeps) and protected by
/// an [`crate::hal::irql::IrqMutex`] so every non-IRQ acquisition masks
/// interrupts; the timer IRQ path only uses `try_lock` and leaves entries in
/// place when either the scheduler or the deadline lock is contended.
static WAIT_DEADLINES: crate::hal::irql::IrqMutex<DeadlineTable> =
    crate::hal::irql::IrqMutex::new(DeadlineTable::new());

/// Arm (or clear, when `deadline_tsc == 0`) the finite deadline for one exact
/// wait generation. Called with the scheduler lock held when arming a real
/// waiter (lock order `SCHEDULER -> WAIT_DEADLINES`).
pub fn arm_waiter_deadline_gen(magic: u64, tid: u32, generation: u64, deadline_tsc: u64) -> bool {
    if deadline_tsc == 0 {
        cancel_deadline_for_gen(magic, tid, generation);
        return true;
    }
    let entry = DeadlineEntry { magic, tid, generation, deadline: deadline_tsc };
    if WAIT_DEADLINES.lock().insert_or_update(entry) {
        true
    } else {
        DEADLINE_OVERFLOW.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        kerror!(crate::log::LogSubsys::Sched,
            "KWait deadline table full ({} entries); refusing extra deadline", DEADLINE_CAP);
        false
    }
}

/// Legacy/test entry point: arm/update a deadline keyed by `(magic, tid)`
/// independent of a concrete wait generation. Production waits use
/// [`arm_waiter_deadline_gen`] with `Kthread::wait_generation`.
pub fn arm_waiter_deadline(magic: u64, tid: u32, deadline_tsc: u64) -> bool {
    if deadline_tsc == 0 {
        cancel_deadline_for(magic, tid);
        return true;
    }
    let entry = DeadlineEntry { magic, tid, generation: 0, deadline: deadline_tsc };
    if WAIT_DEADLINES.lock().insert_or_update(entry) {
        true
    } else {
        DEADLINE_OVERFLOW.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        false
    }
}

/// Register a finite deadline for a wait magic independent of a specific
/// waiter. Kept for tests/diagnostics; real wait paths use
/// [`arm_waiter_deadline_gen`].
pub fn register_deadline(magic: u64, deadline_tsc: u64) -> bool {
    arm_waiter_deadline(magic, ANY_TID, deadline_tsc)
}

/// Drop any finite deadline associated with `magic` (all waiters). Prefer the
/// per-waiter/per-generation helpers on real wake paths so a new wait on the
/// same magic is never cancelled accidentally.
pub fn cancel_deadline(magic: u64) {
    WAIT_DEADLINES.lock().retain(|e| e.magic != magic);
}

/// Drop every finite deadline for one `(magic, tid)` pair (all generations).
pub fn cancel_deadline_for(magic: u64, tid: u32) {
    WAIT_DEADLINES.lock().retain(|e| !(e.magic == magic && e.tid == tid));
}

/// Drop the exact deadline armed by one wait generation.
pub fn cancel_deadline_for_gen(magic: u64, tid: u32, generation: u64) {
    WAIT_DEADLINES
        .lock()
        .retain(|e| !(e.magic == magic && e.tid == tid && e.generation == generation));
}

/// Drop every deadline belonging to a thread that has terminated or is being
/// reclaimed, so a dead thread can never keep a stale timer entry alive.
pub fn cancel_deadlines_for_tid(tid: u32) {
    if tid == ANY_TID {
        return;
    }
    WAIT_DEADLINES.lock().retain(|e| e.tid != tid);
}

/// Clear timeout state when a waiter is woken by real readiness (process
/// exit, thread exit, pipe/socket/event) instead of by its deadline.
/// Must be called under the scheduler lock so the generation is stable.
pub fn clear_waiter_timeout(k: &mut Kthread, magic: u64) {
    k.timed_out.store(false, core::sync::atomic::Ordering::Release);
    k.wait_timeout_result
        .store(crate::scheduler::WAIT_RESULT_NONE, core::sync::atomic::Ordering::Release);
    cancel_deadline_for_gen(magic, k.tid, k.wait_generation);
}

/// Wake any waiters whose deadline has passed. Called from `net_tick` (and by
/// tests) with the current TSC. Returns the number of deadlines expired in this
/// pass (bounded to [`DEADLINE_SWEEP_MAX`] so one tick is bounded).
pub fn deadline_tick(now: u64) -> usize {
    sweep(now, false)
}

/// IRQ-safe variant for the timer tick. Never blocks: it uses `try_lock` on
/// both the scheduler and the deadline registry, leaving entries intact for
/// the next tick if either is contended (INV-3 / rule 3.5.1). No allocation or
/// reinsertion occurs in this path.
pub fn deadline_tick_try(now: u64) -> usize {
    sweep(now, true)
}

/// Maximum deadlines serviced per sweep pass; the rest expire on the next tick.
/// Keeps each sweep bounded in IRQ context.
const DEADLINE_SWEEP_MAX: usize = 32;

fn sweep(now: u64, try_only: bool) -> usize {
    if try_only { sweep_try_irq(now) } else { sweep_blocking(now) }
}

/// Non-blocking IRQ timer sweep: try-lock scheduler then deadline table. If
/// either is contended the entry stays queued for a later tick; no blocking
/// lock, allocation or reinsertion occurs on this path.
fn sweep_try_irq(now: u64) -> usize {
    let mut expired = 0usize;
    let old_irql = unsafe { irql::raise_irql(DISPATCH_LEVEL) };
    let Some(mut sched) = scheduler::current_scheduler().try_lock() else {
        unsafe { irql::lower_irql(old_irql) };
        return 0;
    };
    let Some(mut deadlines) = WAIT_DEADLINES.try_lock() else {
        drop(sched);
        unsafe { irql::lower_irql(old_irql) };
        return 0;
    };
    while expired < DEADLINE_SWEEP_MAX {
        let Some(entry) = deadlines.take_expired(now) else { break };
        if let Some(reason) = WaitReason::decode_magic(entry.magic) {
            let waiter = if entry.tid == ANY_TID { None } else { Some(entry.tid) };
            wake_timed_out_locked(&mut sched, &reason, waiter, entry.generation);
        }
        expired += 1;
    }
    drop(deadlines);
    drop(sched);
    unsafe { irql::lower_irql(old_irql) };
    expired
}

/// Blocking deadline sweep for normal kernel context (network pump/tests).
fn sweep_blocking(now: u64) -> usize {
    let mut expired = 0usize;
    let old_irql = unsafe { irql::raise_irql(DISPATCH_LEVEL) };
    let mut sched = scheduler::current_scheduler().lock();
    let mut deadlines = WAIT_DEADLINES.lock();
    while expired < DEADLINE_SWEEP_MAX {
        let Some(entry) = deadlines.take_expired(now) else { break };
        if let Some(reason) = WaitReason::decode_magic(entry.magic) {
            let waiter = if entry.tid == ANY_TID { None } else { Some(entry.tid) };
            wake_timed_out_locked(&mut sched, &reason, waiter, entry.generation);
        }
        expired += 1;
    }
    drop(deadlines);
    drop(sched);
    unsafe { irql::lower_irql(old_irql) };
    expired
}

/// Number of registered finite deadlines (diagnostics/tests).
pub fn pending_deadlines() -> usize {
    WAIT_DEADLINES.lock().len()
}

/// Number of deadline insertions rejected because the fixed table was full.
pub fn deadline_table_overflow_count() -> u64 {
    DEADLINE_OVERFLOW.load(core::sync::atomic::Ordering::Relaxed)
}

// ── Tests ──

pub fn register_kwait_tests() {
    use crate::{test_case, test_eq, test_ne, test_true};
    use core::sync::atomic::Ordering;

    test_case!("kwait_magic_pipe_read", {
        let r = WaitReason::PipeRead { pipe_id: 3 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_irp_complete", {
        let r = WaitReason::IrpComplete { irp_id: 42 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_thread_join", {
        let r = WaitReason::ThreadJoin { tid: 7 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_child_exit", {
        let r = WaitReason::ChildExit { pid: 1 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_event", {
        let r = WaitReason::Event { event_type: 5 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_alertable", {
        let r = WaitReason::Alertable;
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_timer", {
        let r = WaitReason::Timer { timer_id: 5 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_pipe_write", {
        let r = WaitReason::PipeWrite { pipe_id: 7 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
        // Must be distinct from the read side so a reader wake cannot steal a
        // writer wait (and vice versa).
        let rd = WaitReason::PipeRead { pipe_id: 7 };
        test_ne!(m, rd.encode_magic());
    });

    test_case!("kwait_magic_semaphore", {
        let r = WaitReason::Semaphore { sem_id: 3 };
        let m = r.encode_magic();
        let d = WaitReason::decode_magic(m).unwrap();
        test_eq!(d, r);
    });

    test_case!("kwait_magic_unique_tags", {
        let reasons = [
            WaitReason::PipeRead { pipe_id: 1 },
            WaitReason::IrpComplete { irp_id: 2 },
            WaitReason::ThreadJoin { tid: 3 },
            WaitReason::ChildExit { pid: 4 },
            WaitReason::Event { event_type: 5 },
            WaitReason::Alertable,
            WaitReason::Semaphore { sem_id: 1 },
        ];
        let mut magics = alloc::vec::Vec::new();
        for r in &reasons {
            let m = r.encode_magic() & 0xFFFF_FFFF_0000_0000;
            test_true!(!magics.contains(&m));
            magics.push(m);
        }
    });

    test_case!("kwait_decode_nonexistent", {
        let result = WaitReason::decode_magic(0xDEAD_0000_0000_0000);
        test_true!(result.is_none());
    });

    test_case!("kwait_same_instance_same_magic", {
        let a = WaitReason::PipeRead { pipe_id: 5 };
        let b = WaitReason::PipeRead { pipe_id: 5 };
        test_eq!(a.encode_magic(), b.encode_magic());
    });

    test_case!("kwait_different_instance_different_magic", {
        let a = WaitReason::PipeRead { pipe_id: 1 };
        let b = WaitReason::PipeRead { pipe_id: 2 };
        test_ne!(a.encode_magic(), b.encode_magic());
    });

    test_case!("kwait_timer_instance_magic", {
        let a = WaitReason::Timer { timer_id: 1 };
        let b = WaitReason::Timer { timer_id: 2 };
        test_ne!(a.encode_magic(), b.encode_magic());
        test_eq!(a.encode_magic() & 0xFFFF_FFFF_0000_0000, make_magic(TAG_TIMER, 0) & 0xFFFF_FFFF_0000_0000);
    });

    test_case!("kwait_semaphore_instance_magic", {
        let a = WaitReason::Semaphore { sem_id: 5 };
        let b = WaitReason::Semaphore { sem_id: 5 };
        test_eq!(a.encode_magic(), b.encode_magic());
        let c = WaitReason::Semaphore { sem_id: 6 };
        test_ne!(a.encode_magic(), c.encode_magic());
    });

    // F-03: ABA collision must not happen — PID 1 vs 65537 (0x1_0001) previously collided on 16-bit
    test_case!("kwait_aba_pid_full_width", {
        let a = WaitReason::ChildExit { pid: 1 };
        let b = WaitReason::ChildExit { pid: 65537 }; // 1 + 0x10000
        test_ne!(a.encode_magic(), b.encode_magic());
        let c = WaitReason::ThreadJoin { tid: 1 };
        let d = WaitReason::ThreadJoin { tid: 65537 };
        test_ne!(c.encode_magic(), d.encode_magic());
        // Large PID near u32::MAX
        let e = WaitReason::ChildExit { pid: 0xFFFF_FFFE };
        let f = WaitReason::ChildExit { pid: 0xFFFF_FFFF };
        test_ne!(e.encode_magic(), f.encode_magic());
        test_eq!(WaitReason::decode_magic(a.encode_magic()).unwrap(), a);
        test_eq!(WaitReason::decode_magic(b.encode_magic()).unwrap(), b);
    });

    // ── K17 Gap 1: real kwait_block/kwait_wake functional (global scheduler, BOOT_TID) ──
    test_case!("k17_kwait_block_wake_real_transitions", {
        // Save original BOOT_TID state
        let orig = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, s.current_tid)
        });
        // Ensure current is BOOT_TID and Running
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.current_tid = crate::scheduler::BOOT_TID;
            if let Some(k) = s.kthreads[0].as_mut() {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Running;
                k.waiting_for = None;
            }
        });
        let reason = WaitReason::Event { event_type: 77 };
        let magic = reason.encode_magic();
        crate::kwait::kwait_block(reason);
        let after_block = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        test_eq!(after_block.0, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(after_block.1, Some(magic));
        // First wake → Ready
        crate::kwait::kwait_wake(&reason);
        let after_wake = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            s.kthreads[0].as_ref().unwrap().state
        });
        test_eq!(after_wake, crate::scheduler::ThreadState::Ready);
        // Second wake → still Ready (or Running if scheduled), still no waiting_for, idempotent
        crate::kwait::kwait_wake(&reason);
        let after_second = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        // After second wake, thread must not be Blocked and waiting_for must be None.
        // It may be Ready or Running depending on scheduler activity between wakes.
        test_true!(after_second.0 == crate::scheduler::ThreadState::Ready || after_second.0 == crate::scheduler::ThreadState::Running);
        test_eq!(after_second.1, None);
        // Restore original state
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.state = orig.0;
                k.waiting_for = orig.1;
                // BOOT_TID never in queue, ensure removed
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                if orig.0 == crate::scheduler::ThreadState::Running {
                    // keep Running
                } else if orig.0 == crate::scheduler::ThreadState::Ready {
                    // shouldn't happen for boot at test time, but handle
                    k.state = crate::scheduler::ThreadState::Running;
                }
            }
            s.current_tid = orig.2;
        });
    });

    test_case!("k17_kwait_double_wake_real_idempotent_global", {
        let reason = WaitReason::Timer { timer_id: 42 };
        let magic = reason.encode_magic();
        // Save
        let orig = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, s.current_tid)
        });
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.current_tid = crate::scheduler::BOOT_TID;
            if let Some(k) = s.kthreads[0].as_mut() {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Running;
                k.waiting_for = None;
            }
        });
        crate::kwait::kwait_block(reason);
        crate::kwait::kwait_wake(&reason);
        let state1 = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            s.kthreads[0].as_ref().unwrap().state
        });
        test_eq!(state1, crate::scheduler::ThreadState::Ready);
        crate::kwait::kwait_wake(&reason);
        let state2 = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            s.kthreads[0].as_ref().unwrap().state
        });
        // Second wake is idempotent — should remain Ready or may become Running if scheduled
        test_true!(state2 == crate::scheduler::ThreadState::Ready || state2 == crate::scheduler::ThreadState::Running);
        // restore
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.state = orig.0;
                k.waiting_for = orig.1;
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                if orig.0 == crate::scheduler::ThreadState::Ready {
                    k.state = crate::scheduler::ThreadState::Running;
                }
            }
            s.current_tid = orig.2;
        });
        let _ = magic;
    });

    test_case!("kwait_deadline_expires", {
        let reason = WaitReason::SocketRead { socket_id: 4242 };
        let magic = reason.encode_magic();
        let before = pending_deadlines();
        register_deadline(magic, 1000);
        test_eq!(pending_deadlines(), before + 1);
        // Not yet expired.
        test_eq!(deadline_tick(999), 0);
        test_eq!(pending_deadlines(), before + 1);
        // Expired: the entry is consumed exactly once.
        test_eq!(deadline_tick(1000), 1);
        test_eq!(pending_deadlines(), before);
        // A zero deadline is ignored (indefinite wait).
        register_deadline(WaitReason::SocketAccept { socket_id: 1 }.encode_magic(), 0);
        test_eq!(pending_deadlines(), before);
    });

    test_case!("kwait_deadline_idempotent_and_cancel", {
        let magic = WaitReason::SocketRead { socket_id: 7777 }.encode_magic();
        let before = pending_deadlines();
        // Re-registering the same magic replaces the deadline (no duplicate).
        register_deadline(magic, 1000);
        register_deadline(magic, 5000);
        test_eq!(pending_deadlines(), before + 1);
        // Cancellation on normal readiness drops it.
        cancel_deadline(magic);
        test_eq!(pending_deadlines(), before);
    });

    test_case!("kwait_deadline_does_not_wake_reused_magic_early", {
        let magic = WaitReason::SocketRead { socket_id: 8888 }.encode_magic();
        let before = pending_deadlines();
        register_deadline(magic, 10_000);
        // A later wait on the same socket supersedes the old deadline.
        register_deadline(magic, 1_000_000);
        // A tick past the OLD deadline must not consume the new one.
        test_eq!(deadline_tick(10_001), 0);
        test_eq!(pending_deadlines(), before + 1);
        test_eq!(deadline_tick(1_000_000), 1);
        test_eq!(pending_deadlines(), before);
    });

    test_case!("kwait_deadline_per_waiter_no_collision", {
        let reason = WaitReason::SocketRead { socket_id: 42424 };
        let magic = reason.encode_magic();
        let before = pending_deadlines();
        arm_waiter_deadline(magic, 101, 1000);
        arm_waiter_deadline(magic, 102, 2000);
        test_eq!(pending_deadlines(), before + 2);
        // The earlier waiter times out; the later waiter keeps its deadline.
        test_eq!(deadline_tick(1000), 1);
        test_eq!(pending_deadlines(), before + 1);
        test_eq!(deadline_tick(1999), 0);
        test_eq!(deadline_tick(2000), 1);
        test_eq!(pending_deadlines(), before);
    });

    test_case!("kwait_deadline_cancel_one_waiter_keeps_other", {
        let reason = WaitReason::SocketRead { socket_id: 42425 };
        let magic = reason.encode_magic();
        let before = pending_deadlines();
        arm_waiter_deadline(magic, 201, 1000);
        arm_waiter_deadline(magic, 202, 2000);
        test_eq!(pending_deadlines(), before + 2);
        // Real wake of waiter 201 cancels only its own deadline.
        cancel_deadline_for(magic, 201);
        test_eq!(pending_deadlines(), before + 1);
        test_eq!(deadline_tick(1000), 0);
        test_eq!(deadline_tick(2000), 1);
        test_eq!(pending_deadlines(), before);
    });

    test_case!("kwait_deadline_clear_on_unarmed_rewait", {
        let reason = WaitReason::SocketRead { socket_id: 42426 };
        let magic = reason.encode_magic();
        let before = pending_deadlines();
        arm_waiter_deadline(magic, 301, 1000);
        test_eq!(pending_deadlines(), before + 1);
        // Re-arming with deadline 0 (indefinite wait) must drop the old entry.
        arm_waiter_deadline(magic, 301, 0);
        test_eq!(pending_deadlines(), before);
        test_eq!(deadline_tick(1000), 0);
        test_eq!(pending_deadlines(), before);
    });

    test_case!("kwait_magic_sleep_round_trip", {
        let r = WaitReason::Sleep { id: 4242 };
        let m = r.encode_magic();
        test_eq!(WaitReason::decode_magic(m).unwrap(), r);
        test_eq!(m & 0xFFFF_FFFF_0000_0000, make_magic(TAG_SLEEP, 0) & 0xFFFF_FFFF_0000_0000);
    });

    test_case!("kwait_sleep_ids_are_distinct", {
        // A shared magic would make one deadline expire every sleeper.
        let a = WaitReason::Sleep { id: 7 };
        let b = WaitReason::Sleep { id: 8 };
        test_ne!(a.encode_magic(), b.encode_magic());
    });

    test_case!("kwait_deadline_expiry_sets_timed_out", {
        // Park the boot thread as a real Blocked waiter, expire its deadline
        // and check the flag the return hook consumes.
        let orig = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, s.current_tid)
        });
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.current_tid = crate::scheduler::BOOT_TID;
            if let Some(k) = s.kthreads[0].as_mut() {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Running;
                k.waiting_for = None;
            }
        });
        let reason = WaitReason::Sleep { id: 0xFFFF_FF01 };
        let magic = reason.encode_magic();
        // Far enough in the future that no real timer tick can sweep it before
        // this test calls deadline_tick explicitly.
        let deadline = crate::hal::rdtsc().saturating_add(1_000_000_000_000);
        test_eq!(
            kwait_block_with_deadline_status(reason, deadline, 0xFFFF_FFFF_FFFF_FFEF),
            KwaitBlockOutcome::BlockedWithDeadline
        );
        let blocked = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        test_eq!(blocked.0, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(blocked.1, Some(magic));
        test_true!(deadline_tick(deadline) >= 1);
        let after = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.timed_out.load(core::sync::atomic::Ordering::Relaxed))
        });
        test_eq!(after.0, crate::scheduler::ThreadState::Ready);
        test_eq!(after.1, None);
        test_true!(after.2);
        // Restore.
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.state = orig.0;
                k.waiting_for = orig.1;
                k.timed_out.store(false, core::sync::atomic::Ordering::Relaxed);
                k.wait_timeout_result.store(WAIT_RESULT_NONE, core::sync::atomic::Ordering::Relaxed);
                crate::scheduler::Scheduler::remove_from_run_queue(k);
            }
            s.current_tid = orig.2;
        });
    });

    test_case!("kwait_generation_prevents_stale_timeout_aba", {
        let reason = WaitReason::Event { event_type: 0xABCD_1148 };
        let magic = reason.encode_magic();
        let orig = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.wait_generation, k.timed_out.load(Ordering::Relaxed), s.current_tid)
        });
        // Park boot thread as wait generation 7.
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.current_tid = crate::scheduler::BOOT_TID;
            if let Some(k) = s.kthreads[0].as_mut() {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Blocked { waiting_for: magic };
                k.waiting_for = Some(magic);
                k.wait_generation = 7;
                k.timed_out.store(false, Ordering::Relaxed);
            }
        });
        // A stale deadline from an older generation (6) must be ignored.
        kwait_wake_timed_out(&reason, Some(crate::scheduler::BOOT_TID), 6, false);
        let still_blocked = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.timed_out.load(Ordering::Relaxed))
        });
        test_eq!(still_blocked.0, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_true!(!still_blocked.1);
        // The exact generation expires once.
        kwait_wake_timed_out(&reason, Some(crate::scheduler::BOOT_TID), 7, false);
        let expired = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.timed_out.load(Ordering::Relaxed))
        });
        test_eq!(expired.0, crate::scheduler::ThreadState::Ready);
        test_eq!(expired.1, None);
        test_true!(expired.2);
        // A second expiry (normal wake race) is a no-op.
        kwait_wake_timed_out(&reason, Some(crate::scheduler::BOOT_TID), 7, false);
        let after_second = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            s.kthreads[0].as_ref().unwrap().state
        });
        test_true!(after_second == crate::scheduler::ThreadState::Ready
            || after_second == crate::scheduler::ThreadState::Running);
        // Restore.
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.state = orig.0;
                k.waiting_for = orig.1;
                k.wait_generation = orig.2;
                k.timed_out.store(orig.3, Ordering::Relaxed);
                k.wait_timeout_result.store(WAIT_RESULT_NONE, Ordering::Relaxed);
                crate::scheduler::Scheduler::remove_from_run_queue(k);
            }
            s.current_tid = orig.4;
        });
    });

    test_case!("kwait_real_wake_cancels_exact_generation_deadline", {
        let reason = WaitReason::Event { event_type: 0xABCD_1149 };
        let magic = reason.encode_magic();
        let orig = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.wait_generation, s.current_tid)
        });
        let before = pending_deadlines();
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.current_tid = crate::scheduler::BOOT_TID;
            if let Some(k) = s.kthreads[0].as_mut() {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                let generation = prepare_waiter(k, 0xFFFF_FFFF_FFFF_FFEF, 10_000_000);
                arm_waiter_deadline_gen(magic, k.tid, generation, 10_000_000);
                k.state = crate::scheduler::ThreadState::Blocked { waiting_for: magic };
                k.waiting_for = Some(magic);
            }
        });
        test_eq!(pending_deadlines(), before + 1);
        kwait_wake(&reason);
        let after = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.timed_out.load(Ordering::Relaxed),
             k.wait_timeout_result.load(Ordering::Relaxed))
        });
        test_true!(after.0 == crate::scheduler::ThreadState::Ready
            || after.0 == crate::scheduler::ThreadState::Running);
        test_eq!(after.1, None);
        test_true!(!after.2);
        test_eq!(after.3, WAIT_RESULT_NONE);
        test_eq!(pending_deadlines(), before);
        // A late timeout for the same generation cannot flip a new ready thread.
        kwait_wake_timed_out(&reason, Some(crate::scheduler::BOOT_TID), 0, false);
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.state = orig.0;
                k.waiting_for = orig.1;
                k.wait_generation = orig.2;
                k.timed_out.store(false, Ordering::Relaxed);
                k.wait_timeout_result.store(WAIT_RESULT_NONE, Ordering::Relaxed);
                crate::scheduler::Scheduler::remove_from_run_queue(k);
            }
            s.current_tid = orig.3;
        });
    });

    test_case!("kwait_prepare_purges_old_deadlines_and_bumps_generation", {
        let before = pending_deadlines();
        let (g1, g2) = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            let g1 = prepare_waiter(k, 0, 1000);
            arm_waiter_deadline_gen(
                WaitReason::Event { event_type: 77 }.encode_magic(),
                k.tid,
                g1,
                1000,
            );
            let g2 = prepare_waiter(k, 0, 0);
            (g1, g2)
        });
        test_ne!(g1, g2);
        test_eq!(pending_deadlines(), before);
        test_eq!(deadline_tick(1000), 0);
        // Restore boot thread generation.
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.wait_generation = 0;
                k.timed_out.store(false, Ordering::Relaxed);
                k.wait_timeout_result.store(WAIT_RESULT_NONE, Ordering::Relaxed);
            }
        });
    });

    test_case!("kwait_deadline_table_full_refuses_block", {
        // Fill the fixed table to capacity with synthetic entries; a finite
        // wait must fail closed with DeadlineTableFull instead of parking
        // without a timeout.
        let before = pending_deadlines();
        let overflow_before = deadline_table_overflow_count();
        let make_magic = |i: u32| WaitReason::Sleep { id: 0x9000_0000 | i }.encode_magic();
        let make_tid = |i: u32| 0x8000_0000u32.wrapping_add(i);
        let mut attempted = 0u32;
        for i in 0..(DEADLINE_CAP as u32 + 1) {
            attempted = i + 1;
            if !arm_waiter_deadline_gen(make_magic(i), make_tid(i), 1, 10_000_000) {
                break;
            }
        }
        test_eq!(pending_deadlines(), DEADLINE_CAP);
        test_true!(deadline_table_overflow_count() > overflow_before);
        let orig = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.wait_generation,
             k.timed_out.load(Ordering::Relaxed),
             k.wait_timeout_result.load(Ordering::Relaxed), s.current_tid)
        });
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.current_tid = crate::scheduler::BOOT_TID;
            if let Some(k) = s.kthreads[0].as_mut() {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Running;
                k.waiting_for = None;
            }
        });
        let outcome = kwait_block_with_deadline_status(
            WaitReason::Sleep { id: 0xDEAD_BEEF }, 1_000_000, 0xFFFF_FFFF_FFFF_FFEF,
        );
        test_eq!(outcome, KwaitBlockOutcome::DeadlineTableFull);
        let state = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for, k.timed_out.load(Ordering::Relaxed))
        });
        test_eq!(state.0, crate::scheduler::ThreadState::Running);
        test_eq!(state.1, None);
        test_true!(!state.2);
        // Cleanup synthetic entries and restore the boot thread.
        for i in 0..attempted {
            cancel_deadline_for_gen(make_magic(i), make_tid(i), 1);
        }
        test_eq!(pending_deadlines(), before);
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            if let Some(k) = s.kthreads[0].as_mut() {
                k.state = orig.0;
                k.waiting_for = orig.1;
                k.wait_generation = orig.2;
                k.timed_out.store(orig.3, Ordering::Relaxed);
                k.wait_timeout_result.store(orig.4, Ordering::Relaxed);
                crate::scheduler::Scheduler::remove_from_run_queue(k);
            }
            s.current_tid = orig.5;
        });
    });

    test_case!("kwait_deadline_tick_try_leaves_entries_when_contended", {
        // Simulate the timer IRQ arriving while the scheduler lock is held on
        // this CPU: the IRQ-safe path must not block and must leave the
        // deadline queued for a later tick (no lost timeout).
        let reason = WaitReason::Sleep { id: 0xABCD_5151 };
        let magic = reason.encode_magic();
        let before = pending_deadlines();
        register_deadline(magic, 10);
        let expired = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let _held = s.lock();
            deadline_tick_try(1000)
        });
        test_eq!(expired, 0);
        test_eq!(pending_deadlines(), before + 1);
        test_true!(deadline_tick(1000) >= 1);
        test_eq!(pending_deadlines(), before);
    });

}
