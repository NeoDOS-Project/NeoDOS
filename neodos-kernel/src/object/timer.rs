use crate::object::{ObError, ObOperations, ObId};
use crate::log::LogSubsys;
use crate::kwait::{self, WaitReason};
use crate::slot_table::SlotTable;
use spin::Mutex;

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
    remaining_ms: u64,
    ob_id: ObId,
}

pub struct TimerManager {
    timers: SlotTable<TimerEntry, MAX_TIMERS>,
}

impl TimerManager {
    const fn new() -> Self {
        TimerManager {
            timers: SlotTable::new(),
        }
    }

    pub fn alloc(&mut self, ob_id: ObId, period_ms: u64, periodic: bool) -> Result<u32, ObError> {
        let entry = TimerEntry {
            state: TimerState::Idle,
            timer_type: if periodic { TimerType::Periodic } else { TimerType::Oneshot },
            period_ms,
            remaining_ms: 0,
            ob_id,
        };
        self.timers
            .alloc(entry)
            .map(|index| index as u32)
            .map_err(|_| ObError::TableFull)
    }

    pub fn free(&mut self, timer_id: u32) {
        self.timers.free(timer_id as usize);
    }

    pub fn start(&mut self, timer_id: u32) -> bool {
        if let Some(t) = self.timers.get_mut(timer_id as usize) {
            t.state = TimerState::Running;
            t.remaining_ms = t.period_ms;
            return true;
        }
        false
    }

    pub fn cancel(&mut self, timer_id: u32) -> bool {
        if let Some(t) = self.timers.get_mut(timer_id as usize) {
            if t.state == TimerState::Running {
                t.state = TimerState::Idle;
                t.remaining_ms = 0;
                return true;
            }
        }
        false
    }

    /// Advance timers and collect expired timer ids.  Never wakes waiters while
    /// holding TIMER_MANAGER: the caller must call `kwait_wake` after dropping
    /// the manager lock so TIMER_MANAGER -> SCHEDULER cannot deadlock (#938).
    pub fn tick_collect(&mut self, expired: &mut [u32; MAX_TIMERS]) -> usize {
        let mut count = 0usize;
        for (i, t) in self.timers.iter_mut() {
            if t.state != TimerState::Running {
                continue;
            }
            if t.remaining_ms > 1 {
                t.remaining_ms -= 1;
                continue;
            }
            t.remaining_ms = 0;
            t.state = TimerState::Expired;
            if t.timer_type == TimerType::Periodic {
                t.state = TimerState::Running;
                t.remaining_ms = t.period_ms;
            }
            if count < MAX_TIMERS {
                expired[count] = i as u32;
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
}

static TIMER_MANAGER: Mutex<TimerManager> = Mutex::new(TimerManager::new());

/// Access TIMER_MANAGER through the lock-order checker.  The guard is always
/// dropped before the caller wakes waiters (#938).
fn with_timer<R>(f: impl FnOnce(&mut TimerManager) -> R) -> R {
    let _order = crate::lock_order::Guard::new(crate::lock_order::TIMER_MANAGER);
    f(&mut TIMER_MANAGER.lock())
}

pub struct TimerObOps;

impl ObOperations for TimerObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        with_timer(|m| m.free(native_id as u32));
    }
}

pub static TIMER_OPS: TimerObOps = TimerObOps;

pub fn init_timer_manager() {
    kinfo!(LogSubsys::Kernel, "Timer Manager initialized ({} slots)", MAX_TIMERS);
}

pub fn tick() {
    let mut expired = [0u32; MAX_TIMERS];
    let count = with_timer(|m| m.tick_collect(&mut expired));
    for &timer_id in &expired[..count] {
        kwait::kwait_wake(&WaitReason::Timer { timer_id });
    }
}

pub fn alloc_timer(ob_id: ObId, period_ms: u64, periodic: bool) -> Result<u32, ObError> {
    with_timer(|m| m.alloc(ob_id, period_ms, periodic))
}

pub fn free_timer(timer_id: u32) {
    with_timer(|m| m.free(timer_id));
}

pub fn start_timer(timer_id: u32) -> bool {
    with_timer(|m| m.start(timer_id))
}

pub fn cancel_timer(timer_id: u32) -> bool {
    with_timer(|m| m.cancel(timer_id))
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
        // After 1 tick, still running
        mgr.tick();
        let t = *mgr.timers.get(id as usize).unwrap();
        test_eq!(t.state, TimerState::Running);
        // After 2nd tick, expired
        mgr.tick();
        let t = *mgr.timers.get(id as usize).unwrap();
        test_eq!(t.state, TimerState::Expired);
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
        test_eq!(t.remaining_ms, t.period_ms);
        mgr.free(id);
    });

    test_case!("timer_cancel_expired_returns_false", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 1, false).unwrap();
        mgr.start(id);
        mgr.tick();
        test_true!(!mgr.cancel(id)); // already expired, cancel returns false
        mgr.free(id);
    });

    test_case!("timer_free_unused", {
        let mut mgr = TimerManager::new();
        let id = mgr.alloc(42, 100, false).unwrap();
        mgr.free(id);
        test_true!(mgr.timers.get(id as usize).is_none());
    });
}
