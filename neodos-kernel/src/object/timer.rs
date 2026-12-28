use crate::object::{ObError, ObOperations, ObId};
use crate::log::LogSubsys;
use crate::kwait::{self, WaitReason};
use crate::slot_table::SlotTable;
use crate::hal::x64::irql::{IrqMutex, raise_irql, lower_irql, DISPATCH_LEVEL};
use core::sync::atomic::{AtomicU32, Ordering};

const MAX_TIMERS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerState {
    Idle,
    Running,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerType {
    Oneshot,
    Periodic,
}

#[derive(Debug, Clone, Copy)]
struct TimerEntry {
    state: TimerState,
    timer_type: TimerType,
    period_ms: u64,
    /// Absolute monotonic deadline in ms (from the HAL tick clock). Timer
    /// processing catches up skipped/contended ticks from this deadline.
    deadline_ms: u64,
    ob_id: ObId,
    /// Public Ob native id, unique across slot reuse (KWait magic source).
    public_id: u32,
    /// Consumable expiry signal (coalesced to at most one per expiry).
    pending: u32,
}

pub struct TimerManager {
    timers: SlotTable<TimerEntry, MAX_TIMERS>,
    /// Simulated clock for direct unit tests of `start`/`tick`.
    sim_clock_ms: u64,
}

impl TimerManager {
    const fn new() -> Self {
        TimerManager {
            timers: SlotTable::new(),
            sim_clock_ms: 0,
        }
    }

    pub fn alloc(&mut self, ob_id: ObId, period_ms: u64, periodic: bool) -> Result<u32, ObError> {
        let entry = TimerEntry {
            state: TimerState::Idle,
            timer_type: if periodic { TimerType::Periodic } else { TimerType::Oneshot },
            period_ms,
            deadline_ms: 0,
            ob_id,
            public_id: 0,
            pending: 0,
        };
        let slot = self.timers.alloc(entry).map_err(|_| ObError::TableFull)?;
        if let Some(t) = self.timers.get_mut(slot) {
            t.public_id = slot as u32;
        }
        Ok(slot as u32)
    }

    fn alloc_with_public_id(
        &mut self, ob_id: ObId, period_ms: u64, periodic: bool, public_id: u32,
    ) -> Result<u32, ObError> {
        let slot = self.alloc(ob_id, period_ms, periodic)?;
        if let Some(s) = self.timers.get_mut(slot as usize) {
            s.public_id = public_id;
        }
        Ok(slot)
    }

    fn slot_for_public_id(&self, public_id: u32) -> Option<usize> {
        self.timers.iter().find_map(|(i, t)| {
            if t.public_id == public_id { Some(i) } else { None }
        })
    }

    pub fn free(&mut self, timer_id: u32) {
        self.timers.free(timer_id as usize);
    }

    /// Start at the manager's simulated clock (unit-test helper).
    pub fn start(&mut self, timer_id: u32) -> bool {
        let now_ms = self.sim_clock_ms;
        self.start_at_ms(timer_id, now_ms)
    }

    /// Start with an explicit absolute monotonic clock value (ms).
    fn start_at_ms(&mut self, timer_id: u32, now_ms: u64) -> bool {
        if let Some(t) = self.timers.get_mut(timer_id as usize) {
            t.state = TimerState::Running;
            t.deadline_ms = now_ms.saturating_add(t.period_ms);
            // Restart discards any unconsumed signal from an older expiry.
            t.pending = 0;
            return true;
        }
        false
    }

    /// Cancel only a Running timer. An expired one-shot stays Expired with
    /// its latched pending signal; Start re-arms and clears that signal.
    pub fn cancel(&mut self, timer_id: u32) -> bool {
        if let Some(t) = self.timers.get_mut(timer_id as usize) {
            if t.state == TimerState::Running {
                t.state = TimerState::Idle;
                t.deadline_ms = 0;
                t.pending = 0;
                return true;
            }
        }
        false
    }

    /// Advance timers one simulated millisecond (unit-test path).
    pub fn tick_collect(&mut self, expired: &mut [u32; MAX_TIMERS]) -> usize {
        self.sim_clock_ms = self.sim_clock_ms.saturating_add(1);
        let now_ms = self.sim_clock_ms;
        self.tick_collect_at(now_ms, expired)
    }

    /// Advance timers to an absolute monotonic time and collect expired public
    /// ids. Caller holds the timer manager lock; pending signals are recorded
    /// per entry so an expiry before waiter registration is never lost.
    pub fn tick_collect_at(&mut self, now_ms: u64, expired: &mut [u32; MAX_TIMERS]) -> usize {
        let mut count = 0usize;
        for t in self.timers.iter_mut().map(|(_, t)| t) {
            if t.state != TimerState::Running || now_ms < t.deadline_ms {
                continue;
            }
            t.pending = t.pending.saturating_add(1).min(1);
            if t.timer_type == TimerType::Periodic {
                let period = t.period_ms.max(1);
                let elapsed = now_ms.saturating_sub(t.deadline_ms);
                let missed = elapsed / period + 1;
                t.deadline_ms = t.deadline_ms.saturating_add(missed.saturating_mul(period));
                if t.deadline_ms <= now_ms {
                    t.deadline_ms = now_ms.saturating_add(period);
                }
                t.state = TimerState::Running;
            } else {
                t.state = TimerState::Expired;
            }
            if count < MAX_TIMERS {
                expired[count] = t.public_id;
                count += 1;
            }
        }
        count
    }

    /// State-only tick kept for local unit tests (no scheduler wakeups).
    pub fn tick(&mut self) {
        let mut expired = [0u32; MAX_TIMERS];
        let _ = self.tick_collect(&mut expired);
    }

    /// One-shot timers stay signaled after expiry until Start/Cancel/free;
    /// every waiter observes the latched expiration rather than only the
    /// first one consuming the coalesced pending count.
    fn latched_expired(&self, public_id: u32) -> bool {
        self.slot_for_public_id(public_id)
            .and_then(|slot| self.timers.get(slot))
            .is_some_and(|t| t.timer_type == TimerType::Oneshot && t.state == TimerState::Expired)
    }

    fn pending_for(&self, public_id: u32) -> u32 {
        self.slot_for_public_id(public_id)
            .and_then(|slot| self.timers.get(slot as usize))
            .map(|t| t.pending)
            .unwrap_or(0)
    }

    fn consume_pending(&mut self, public_id: u32) -> bool {
        let Some(slot) = self.slot_for_public_id(public_id) else { return false; };
        let Some(t) = self.timers.get_mut(slot) else { return false; };
        if t.pending == 0 { return false; }
        t.pending -= 1;
        true
    }

    fn subtract_pending(&mut self, public_id: u32, n: u32) {
        if let Some(slot) = self.slot_for_public_id(public_id) {
            if let Some(t) = self.timers.get_mut(slot) {
                t.pending = t.pending.saturating_sub(n);
            }
        }
    }

    /// How many queued waiters one expiry may wake: periodic timers consume
    /// the single coalesced pending signal (one waiter), while expired
    /// one-shot timers stay latched and release all waiters queued at expiry.
    fn expiry_wake_limit(&self, public_id: u32) -> Option<u32> {
        let slot = self.slot_for_public_id(public_id)?;
        let t = self.timers.get(slot)?;
        if t.timer_type == TimerType::Periodic {
            Some(t.pending)
        } else {
            None
        }
    }
}

/// IRQ-safe leaf lock (never acquire SCHEDULER while holding it; canonical
/// order is SCHEDULER -> TIMER_MANAGER).
static TIMER_MANAGER: IrqMutex<TimerManager> = IrqMutex::new(TimerManager::new());
static NEXT_PUBLIC_TIMER_ID: AtomicU32 = AtomicU32::new(1);
static TICK_CONTENTION: AtomicU32 = AtomicU32::new(0);

/// Observed timer ticks skipped because scheduler/timer locks were contended.
#[allow(dead_code)] // diagnostic counter for tests/forensics
pub fn tick_contention_count() -> u32 {
    TICK_CONTENTION.load(Ordering::Relaxed)
}

/// Access TIMER_MANAGER through the lock-order checker.
fn with_timer<R>(f: impl FnOnce(&mut TimerManager) -> R) -> R {
    let _order = crate::lock_order::Guard::new(crate::lock_order::TIMER_MANAGER);
    let mut guard = TIMER_MANAGER.lock();
    f(&mut guard)
}

pub struct TimerObOps;

impl ObOperations for TimerObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        free_timer(native_id as u32);
    }
}

pub static TIMER_OPS: TimerObOps = TimerObOps;

pub fn init_timer_manager() {
    kinfo!(LogSubsys::Kernel, "Timer Manager initialized ({} slots)", MAX_TIMERS);
}

fn next_public_id() -> Option<u32> {
    NEXT_PUBLIC_TIMER_ID
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            if v == 0 || v == u32::MAX { None } else { Some(v + 1) }
        })
        .ok()
}

pub fn alloc_timer(ob_id: ObId, period_ms: u64, periodic: bool) -> Result<u32, ObError> {
    let public_id = next_public_id().ok_or(ObError::TableFull)?;
    with_timer(|m| m.alloc_with_public_id(ob_id, period_ms, periodic, public_id))?;
    Ok(public_id)
}

pub fn free_timer(timer_id: u32) {
    let existed = with_timer(|m| {
        if let Some(slot) = m.slot_for_public_id(timer_id) {
            m.free(slot as u32);
            true
        } else {
            false
        }
    });
    if existed {
        // Timer manager lock is already released above. Abort any blocked
        // waiter: deliver immediately when SCHEDULER is free, otherwise leave
        // the obligation in the deferred wake queue (drained with the
        // scheduler lock by schedule()/timer tick). Never skip the wake on
        // contention: that left infinite ObWait(timer) waiters parked forever.
        let magic = WaitReason::Timer { timer_id }.encode_magic();
        let result = crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND;
        crate::scheduler::abort_or_defer_wait(magic, result);
    }
}

pub fn start_timer(timer_id: u32) -> bool {
    let now_ms = crate::hal::uptime_ms().0;
    start_timer_at(timer_id, now_ms)
}

/// Start at an explicit monotonic time (ms); production uses `uptime_ms()`.
#[doc(hidden)]
pub fn start_timer_at(timer_id: u32, now_ms: u64) -> bool {
    with_timer(|m| {
        let Some(slot) = m.slot_for_public_id(timer_id) else { return false; };
        m.start_at_ms(slot as u32, now_ms)
    })
}

pub fn cancel_timer(timer_id: u32) -> bool {
    with_timer(|m| {
        let Some(slot) = m.slot_for_public_id(timer_id) else { return false; };
        m.cancel(slot as u32)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerWaitOutcome {
    /// Consumed an already-pending expiry signal (or no current thread).
    Acquired,
    /// Published Blocked under the scheduler+timer locks.
    Blocked,
    /// Timer no longer exists.
    Missing,
    /// Deadline table exhausted; caller was not blocked.
    DeadlineTableFull,
}

/// Atomic check-and-block for ObWait(Timer): consumes a pending expiry or
/// publishes the waiter Blocked while holding SCHEDULER -> TIMER_MANAGER.
pub fn wait_timer_atomic(
    timer_id: u32,
    deadline_tsc: u64,
    timeout_result: u64,
) -> TimerWaitOutcome {
    let magic = WaitReason::Timer { timer_id }.encode_magic();
    let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
    let mut sched = crate::scheduler::current_scheduler().lock();
    let _order = crate::lock_order::Guard::new(crate::lock_order::TIMER_MANAGER);
    let mut mgr = TIMER_MANAGER.lock();
    if mgr.slot_for_public_id(timer_id).is_none() {
        drop(mgr);
        drop(_order);
        drop(sched);
        unsafe { lower_irql(old_irql) };
        return TimerWaitOutcome::Missing;
    }
    // Consume the coalesced pending signal first so the observable pending
    // count drops, then fall back to the latched one-shot expired state so
    // every waiter still observes a signaled one-shot timer.
    if mgr.consume_pending(timer_id) || mgr.latched_expired(timer_id) {
        drop(mgr);
        drop(_order);
        drop(sched);
        unsafe { lower_irql(old_irql) };
        return TimerWaitOutcome::Acquired;
    }
    let mut blocked = false;
    let mut deadline_full = false;
    if let Some(k) = sched.current_kthread_mut() {
        if k.state != crate::scheduler::ThreadState::Terminated {
            let generation = kwait::prepare_waiter(k, timeout_result, deadline_tsc);
            if kwait::arm_waiter_deadline_gen(magic, k.tid, generation, deadline_tsc) {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Blocked { waiting_for: magic };
                k.waiting_for = Some(magic);
                blocked = true;
            } else {
                deadline_full = true;
            }
        }
    }
    drop(mgr);
    drop(_order);
    if blocked {
        crate::scheduler::request_resched();
    }
    drop(sched);
    unsafe { lower_irql(old_irql) };
    if deadline_full {
        TimerWaitOutcome::DeadlineTableFull
    } else if blocked {
        TimerWaitOutcome::Blocked
    } else {
        TimerWaitOutcome::Acquired
    }
}

/// Timer IRQ tick. Non-blocking: try_locks scheduler then TIMER_MANAGER; if
/// either is contended the real monotonic deadline catches up on the next
/// tick, so skipped ticks never accumulate drift (contention stays observable
/// via `tick_contention_count`). Expiry sets a consumable pending signal and
/// wakes queued waiters atomically.
pub fn tick() {
    tick_at(crate::hal::uptime_ms().0);
}

/// Timer tick against an explicit monotonic clock (ms).
#[doc(hidden)]
pub fn tick_at(now_ms: u64) {
    let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
    let mut sched = match crate::scheduler::current_scheduler().try_lock() {
        Some(g) => g,
        None => {
            TICK_CONTENTION.fetch_add(1, Ordering::Relaxed);
            unsafe { lower_irql(old_irql) };
            return;
        }
    };
    let _order = crate::lock_order::Guard::new(crate::lock_order::TIMER_MANAGER);
    let mut mgr = match TIMER_MANAGER.try_lock() {
        Some(g) => g,
        None => {
            TICK_CONTENTION.fetch_add(1, Ordering::Relaxed);
            drop(sched);
            unsafe { lower_irql(old_irql) };
            return;
        }
    };
    let mut expired = [0u32; MAX_TIMERS];
    let count = mgr.tick_collect_at(now_ms, &mut expired);
    for &public_id in &expired[..count] {
        let reason = WaitReason::Timer { timer_id: public_id };
        // One-shot expiration is latched (all queued waiters observe it);
        // periodic expiration carries one consumable signal per expiry.
        let limit = mgr.expiry_wake_limit(public_id);
        let woken = kwait::wake_waiters_n_locked(&mut sched, &reason, limit);
        if woken > 0 {
            mgr.subtract_pending(public_id, woken);
        }
    }
    drop(mgr);
    drop(_order);
    drop(sched);
    unsafe { lower_irql(old_irql) };
}

pub fn public_timer_pending(timer_id: u32) -> u32 {
    with_timer(|m| m.pending_for(timer_id))
}

/// True while a timer with this public id still exists (never reused across
/// slot recycling). Used by deferred-wake overflow reconciliation.
pub fn timer_exists_public(public_id: u32) -> bool {
    with_timer(|m| m.slot_for_public_id(public_id).is_some())
}

pub fn free_timer_for_test(public_id: u32) -> bool {
    with_timer(|m| {
        if let Some(slot) = m.slot_for_public_id(public_id) {
            m.free(slot as u32);
            true
        } else {
            false
        }
    })
}

pub fn register_timer_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("timer_alloc_free", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 1000, false).unwrap();
        test_eq!(id, 0);
        let id2 = mgr.alloc(43, 500, true).unwrap();
        test_eq!(id2, 1);
        mgr.free(id);
        let id3 = mgr.alloc(44, 200, false).unwrap();
        test_eq!(id3, 0);
        mgr.free(id2);
        mgr.free(id3);
    });

    test_case!("timer_table_full", {
        let mut mgr = TimerManager::new();
        for i in 0..MAX_TIMERS {
            test_true!(mgr.alloc(i as u64, 100, false).is_ok());
        }
        test_eq!(mgr.alloc(999, 100, false), Err(ObError::TableFull));
    });

    test_case!("timer_start_cancel", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 100, false).unwrap();
        test_true!(mgr.start(id));
        test_true!(mgr.cancel(id));
        mgr.free(id);
    });

    test_case!("timer_oneshot_expires", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 2, false).unwrap();
        mgr.start(id);
        mgr.tick();
        let t = *mgr.timers.get(id as usize).unwrap();
        test_eq!(t.state, TimerState::Running);
        mgr.tick();
        let t = *mgr.timers.get(id as usize).unwrap();
        test_eq!(t.state, TimerState::Expired);
        test_eq!(t.pending, 1);
        mgr.free(id);
    });

    test_case!("timer_periodic_restarts", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 2, true).unwrap();
        mgr.start(id);
        mgr.tick();
        mgr.tick();
        let t = *mgr.timers.get(id as usize).unwrap();
        test_eq!(t.state, TimerState::Running);
        test_eq!(t.deadline_ms, 4);
        test_eq!(t.pending, 1);
        mgr.free(id);
    });

    test_case!("timer_cancel_expired_returns_false", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 1, false).unwrap();
        mgr.start(id);
        mgr.tick();
        test_true!(!mgr.cancel(id));
        mgr.free(id);
    });

    test_case!("timer_free_unused", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 100, false).unwrap();
        mgr.free(id);
        test_true!(mgr.timers.get(id as usize).is_none());
    });

    test_case!("timer_pending_consumable_and_start_clears", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 1, false).unwrap();
        mgr.start(id);
        mgr.tick();
        test_eq!(mgr.pending_for(id), 1);
        // Multiple ticks on an already-expired one-shot do not add signals.
        mgr.tick();
        test_eq!(mgr.pending_for(id), 1);
        test_true!(mgr.consume_pending(id));
        test_eq!(mgr.pending_for(id), 0);
        test_true!(!mgr.consume_pending(id));
        // Restart clears pending from the old expiry.
        mgr.start(id);
        test_eq!(mgr.pending_for(id), 0);
        mgr.tick();
        test_eq!(mgr.pending_for(id), 1);
    });

    test_case!("timer_pending_periodic_coalesces_and_cancel_clears", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 1, true).unwrap();
        mgr.start(id);
        mgr.tick();
        mgr.tick();
        test_eq!(mgr.pending_for(id), 1);
        test_true!(mgr.cancel(id));
        test_eq!(mgr.pending_for(id), 0);
        mgr.free(id);
    });


    test_case!("timer_atomic_wait_expiry_before_and_during_registration", {
        let timer_id = alloc_timer(0xFFFF_FE50, 1, false).unwrap();
        let orig = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed));
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = crate::scheduler::ThreadState::Running;
            k.waiting_for = None;
            (saved, saved_tid)
        });

        // Already-expired before registration: pending signal is consumable
        // and the waiter returns immediately without blocking.
        test_true!(start_timer_at(timer_id, 100));
        let expired_count = with_timer(|m| {
            let mut expired = [0u32; MAX_TIMERS];
            m.tick_collect_at(101, &mut expired)
        });
        test_true!(expired_count >= 1);
        test_eq!(public_timer_pending(timer_id), 1);
        test_eq!(wait_timer_atomic(timer_id, 0, 0), TimerWaitOutcome::Acquired);
        test_eq!(public_timer_pending(timer_id), 0);
        let still_running = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            s.kthreads[0].as_ref().unwrap().state
        });
        test_eq!(still_running, crate::scheduler::ThreadState::Running);

        // Expiry while blocked wakes the waiter and consumes pending atomically.
        test_true!(start_timer_at(timer_id, 200));
        let far = crate::hal::rdtsc().saturating_add(1_000_000_000_000_000);
        test_eq!(
            wait_timer_atomic(timer_id, far, 0xFFFF_FFFF_FFFF_FFEF),
            TimerWaitOutcome::Blocked,
        );
        let blocked = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        let magic = WaitReason::Timer { timer_id }.encode_magic();
        test_eq!(blocked.0, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(blocked.1, Some(magic));
        crate::object::timer::tick_at(201);
        let woken = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        test_eq!(woken.0, crate::scheduler::ThreadState::Ready);
        test_eq!(woken.1, None);
        test_eq!(public_timer_pending(timer_id), 0);

        // Timeout firing before expiry wakes the waiter with timeout; the
        // later timer expiry remains pending (no lost expiry).
        test_true!(start_timer_at(timer_id, 300));
        test_eq!(
            wait_timer_atomic(timer_id, far, 0xFFFF_FFFF_FFFF_FFEF),
            TimerWaitOutcome::Blocked,
        );
        test_true!(crate::kwait::deadline_tick(far) >= 1);
        let timed = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
             k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed))
        });
        test_eq!(timed.0, crate::scheduler::ThreadState::Ready);
        test_true!(timed.1);
        test_eq!(timed.2, 0xFFFF_FFFF_FFFF_FFEF);
        crate::object::timer::tick_at(301);
        test_eq!(public_timer_pending(timer_id), 1);

        // Missing timer is reported without blocking.
        test_eq!(
            wait_timer_atomic(u32::MAX - 7, 0, 0),
            TimerWaitOutcome::Missing,
        );

        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = orig.0.0;
            k.waiting_for = orig.0.1;
            k.wait_generation = orig.0.2;
            k.timed_out.store(orig.0.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(orig.0.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = orig.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
        let _ = free_timer_for_test(timer_id);
    });

    test_case!("timer_periodic_wakes_one_waiter_per_signal", {
        use crate::scheduler::{Kthread, ThreadState};
        let timer_id = alloc_timer(0xFFFF_FE6A, 10, true).unwrap();
        let magic = WaitReason::Timer { timer_id }.encode_magic();
        let other_tid = 0xFFFF_FE60u32;
        let (orig, slot2, pushed) = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let mut other = Kthread::new_ring3(other_tid, other_tid, 0x400000, 0x800000);
            other.cpu = 0;
            other.waiting_for = Some(magic);
            other.state = ThreadState::Blocked { waiting_for: magic };
            let (slot2, pushed) = if let Some(slot) =
                s.kthreads.iter().position(|k| k.is_none())
            {
                s.kthreads[slot] = Some(alloc::boxed::Box::new(other));
                (slot, false)
            } else {
                s.kthreads.push(Some(alloc::boxed::Box::new(other)));
                (s.kthreads.len() - 1, true)
            };
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed));
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.waiting_for = Some(magic);
            k.state = ThreadState::Blocked { waiting_for: magic };
            ((saved, saved_tid), slot2, pushed)
        });
        test_true!(start_timer_at(timer_id, 100));
        tick_at(110);
        let (boot_state, other_state) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            (s.kthreads[0].as_ref().unwrap().state,
             s.kthreads[slot2].as_ref().unwrap().state)
        });
        let ready_count = [boot_state, other_state]
            .iter().filter(|st| **st == ThreadState::Ready).count();
        test_eq!(ready_count, 1);
        test_eq!(public_timer_pending(timer_id), 0);

        // Next period publishes another consumable signal for the remaining
        // blocked waiter.
        tick_at(120);
        let other_state = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            s.kthreads[slot2].as_ref().unwrap().state
        });
        test_eq!(other_state, ThreadState::Ready);
        test_eq!(public_timer_pending(timer_id), 0);

        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = orig.0.0;
            k.waiting_for = orig.0.1;
            k.wait_generation = orig.0.2;
            k.timed_out.store(orig.0.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(orig.0.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = orig.1;
            if let Some(other) = s.kthreads[slot2].as_ref() {
                crate::scheduler::Scheduler::remove_from_run_queue(other);
            }
            if pushed {
                let _ = s.kthreads.pop();
            } else {
                s.kthreads[slot2] = None;
            }
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
        crate::kwait::cancel_deadlines_for_tid(other_tid);
        let _ = free_timer_for_test(timer_id);
    });

    test_case!("timer_absolute_deadlines_do_not_drift_on_skipped_ticks", {
        let mut mgr = TimerManager::new();
        let one = mgr.alloc(50, 5, false).unwrap();
        test_true!(mgr.start_at_ms(one, 100));
        let mut expired = [0u32; MAX_TIMERS];
        test_eq!(mgr.tick_collect_at(104, &mut expired), 0);
        test_eq!(mgr.tick_collect_at(105, &mut expired), 1);
        test_eq!(expired[0], mgr.slot_for_public_id(one).map(|i| mgr.timers.get(i).unwrap().public_id).unwrap_or(u32::MAX));

        let per = mgr.alloc(51, 3, true).unwrap();
        test_true!(mgr.start_at_ms(per, 100));
        // Several periods elapse before this contended tick: still expires
        // and advances the absolute deadline to the next future boundary.
        test_eq!(mgr.tick_collect_at(110, &mut expired), 1);
        let slot = mgr.slot_for_public_id(per).unwrap();
        let t = mgr.timers.get(slot).unwrap();
        test_eq!(t.state, TimerState::Running);
        test_eq!(t.deadline_ms, 112);
        test_eq!(t.pending, 1);
        test_eq!(mgr.tick_collect_at(111, &mut expired), 0);
        test_eq!(mgr.tick_collect_at(112, &mut expired), 1);
        mgr.free(one);
        mgr.free(per);
    });

    test_case!("timer_destroy_aborts_blocked_waiter", {
        let timer_id = alloc_timer(0xFFFF_FE51, 1000, false).unwrap();
        let orig = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed));
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = crate::scheduler::ThreadState::Running;
            k.waiting_for = None;
            (saved, saved_tid)
        });
        let far = crate::hal::rdtsc().saturating_add(1_000_000_000_000_000);
        test_eq!(wait_timer_atomic(timer_id, far, 0xFFFF_FFFF_FFFF_FFEF), TimerWaitOutcome::Blocked);
        free_timer(timer_id);
        let (state, timed, res) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
             k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed))
        });
        test_eq!(state, crate::scheduler::ThreadState::Ready);
        test_true!(timed);
        test_eq!(res, crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = orig.0.0;
            k.waiting_for = orig.0.1;
            k.wait_generation = orig.0.2;
            k.timed_out.store(orig.0.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(orig.0.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = orig.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });

}
