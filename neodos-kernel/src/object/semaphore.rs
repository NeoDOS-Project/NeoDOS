use crate::object::{ObError, ObOperations, ObId};
use crate::kwait::{self, WaitReason};
use crate::slot_table::SlotTable;
use spin::Mutex;

const MAX_SEMAPHORES: usize = 64;

#[derive(Debug, Clone, Copy)]
struct SemaphoreEntry {
    count: i32,
    max_count: i32,
    ob_id: ObId,
}

pub struct SemaphoreManager {
    semaphores: SlotTable<SemaphoreEntry, MAX_SEMAPHORES>,
}

impl SemaphoreManager {
    const fn new() -> Self {
        SemaphoreManager {
            semaphores: SlotTable::new(),
        }
    }

    pub fn alloc(
        &mut self,
        ob_id: ObId,
        initial_count: i32,
        max_count: i32,
    ) -> Result<u32, ObError> {
        if initial_count < 0 || max_count <= 0 || initial_count > max_count {
            return Err(ObError::InvalidParam);
        }
        let entry = SemaphoreEntry {
            count: initial_count,
            max_count,
            ob_id,
        };
        self.semaphores
            .alloc(entry)
            .map(|index| index as u32)
            .map_err(|_| ObError::TableFull)
    }

    pub fn free(&mut self, sem_id: u32) {
        self.semaphores.free(sem_id as usize);
    }

    /// Release permits and return `(ok, permits_to_wake)`.  Never calls
    /// `kwait_wake` while holding SEMAPHORE_MANAGER (avoids #957 AB-BA with
    /// SCHEDULER -> SEMAPHORE_MANAGER in process teardown).
    pub fn release_prepare(&mut self, sem_id: u32, release_count: i32) -> (bool, u32) {
        if release_count <= 0 {
            return (false, 0);
        }
        if let Some(s) = self.semaphores.get_mut(sem_id as usize) {
            let was_zero = s.count == 0;
            s.count = s.count.saturating_add(release_count).min(s.max_count);
            let permits = if was_zero && s.count > 0 { s.count as u32 } else { 0 };
            return (true, permits);
        }
        (false, 0)
    }

    /// State-only release kept for local unit tests (no scheduler wakeups).
    pub fn release(&mut self, sem_id: u32, release_count: i32) -> bool {
        self.release_prepare(sem_id, release_count).0
    }

    pub fn wait_decrement(&mut self, sem_id: u32) -> bool {
        if let Some(s) = self.semaphores.get_mut(sem_id as usize) {
            if s.count > 0 {
                s.count -= 1;
                return true;
            }
        }
        false
    }

    pub fn is_used(&self, sem_id: u32) -> bool {
        self.semaphores.contains(sem_id as usize)
    }

    pub fn get_count(&self, sem_id: u32) -> i32 {
        self.semaphores
            .get(sem_id as usize)
            .map_or(-1, |s| s.count)
    }
}

static SEMAPHORE_MANAGER: Mutex<SemaphoreManager> = Mutex::new(SemaphoreManager::new());

/// Access SEMAPHORE_MANAGER through the lock-order checker.  Wakeups run
/// after this helper returns and releases the manager lock (#957).
fn with_semaphore<R>(f: impl FnOnce(&mut SemaphoreManager) -> R) -> R {
    let _order = crate::lock_order::Guard::new(crate::lock_order::SEMAPHORE_MANAGER);
    f(&mut SEMAPHORE_MANAGER.lock())
}

pub struct SemaphoreObOps;

impl ObOperations for SemaphoreObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        with_semaphore(|m| m.free(native_id as u32));
    }
}

pub static SEMAPHORE_OPS: SemaphoreObOps = SemaphoreObOps;

pub fn alloc_semaphore(ob_id: ObId, initial_count: i32, max_count: i32) -> Result<u32, ObError> {
    with_semaphore(|m| m.alloc(ob_id, initial_count, max_count))
}

pub fn free_semaphore(sem_id: u32) {
    with_semaphore(|m| m.free(sem_id));
}

/// Outcome of an atomic semaphore wait attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemaphoreWaitOutcome {
    /// A permit was reserved and consumed; caller returns success immediately.
    Acquired,
    /// No permit was available; caller is now Blocked on the semaphore wait.
    Blocked,
    /// Semaphore no longer exists.
    Missing,
    /// Deadline table exhausted: the caller was not parked and must report
    /// an explicit resource error instead of blocking without a timeout.
    DeadlineTableFull,
}

/// Atomically check/decrement the semaphore count and, if a permit is not
/// available, publish the current thread Blocked while holding the scheduler
/// lock. Release publishes permits under the same scheduler lock, so a permit
/// can never be lost between a waiter's check and its block, and one permit
/// can satisfy at most one waiter.
pub fn wait_semaphore_atomic(
    sem_id: u32,
    deadline_tsc: u64,
    timeout_result: u64,
) -> SemaphoreWaitOutcome {
    use crate::hal::irql::{raise_irql, lower_irql, DISPATCH_LEVEL};
    let magic = WaitReason::Semaphore { sem_id }.encode_magic();
    let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
    let mut sched = crate::scheduler::current_scheduler().lock();
    let exists = with_semaphore(|m| m.is_used(sem_id));
    if !exists {
        drop(sched);
        unsafe { lower_irql(old_irql) };
        return SemaphoreWaitOutcome::Missing;
    }
    if with_semaphore(|m| m.wait_decrement(sem_id)) {
        drop(sched);
        unsafe { lower_irql(old_irql) };
        return SemaphoreWaitOutcome::Acquired;
    }
    let mut blocked = false;
    let mut deadline_full = false;
    if let Some(k) = sched.current_kthread_mut() {
        if k.state != crate::scheduler::ThreadState::Terminated {
            let generation = crate::kwait::prepare_waiter(k, timeout_result, deadline_tsc);
            if crate::kwait::arm_waiter_deadline_gen(magic, k.tid, generation, deadline_tsc) {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = crate::scheduler::ThreadState::Blocked { waiting_for: magic };
                k.waiting_for = Some(magic);
                blocked = true;
            } else {
                deadline_full = true;
            }
        }
    }
    if blocked {
        crate::scheduler::request_resched();
    }
    drop(sched);
    unsafe { lower_irql(old_irql) };
    if deadline_full {
        SemaphoreWaitOutcome::DeadlineTableFull
    } else if blocked {
        SemaphoreWaitOutcome::Blocked
    } else {
        SemaphoreWaitOutcome::Acquired
    }
}

/// Release permits under the scheduler lock so publication, waiter
/// reservation and transfer are one atomic step with respect to every waiter.
pub fn release_semaphore(sem_id: u32, release_count: i32) -> bool {
    use crate::hal::irql::{raise_irql, lower_irql, DISPATCH_LEVEL};
    if release_count <= 0 {
        return false;
    }
    let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
    let mut sched = crate::scheduler::current_scheduler().lock();
    let _order = crate::lock_order::Guard::new(crate::lock_order::SEMAPHORE_MANAGER);
    let mut mgr = SEMAPHORE_MANAGER.lock();
    let available = match mgr.semaphores.get_mut(sem_id as usize) {
        Some(s) => {
            s.count = s.count.saturating_add(release_count).min(s.max_count);
            s.count
        }
        None => {
            drop(mgr);
            drop(_order);
            drop(sched);
            unsafe { lower_irql(old_irql) };
            return false;
        }
    };
    if available > 0 {
        let woken = kwait::wake_waiters_n_locked(
            &mut sched,
            &WaitReason::Semaphore { sem_id },
            Some(available as u32),
        );
        if woken > 0 {
            if let Some(s) = mgr.semaphores.get_mut(sem_id as usize) {
                s.count = s.count.saturating_sub(woken as i32).max(0);
            }
        }
    }
    drop(mgr);
    drop(_order);
    drop(sched);
    unsafe { lower_irql(old_irql) };
    true
}

pub fn get_semaphore_count(sem_id: u32) -> i32 {
    with_semaphore(|m| m.get_count(sem_id))
}

pub fn register_semaphore_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("semaphore_alloc_free", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 0, 5).unwrap();
        test_eq!(id, 0);
        let id2 = mgr.alloc(43, 3, 10).unwrap();
        test_eq!(id2, 1);
        mgr.free(id);
        let id3 = mgr.alloc(44, 1, 5).unwrap();
        test_eq!(id3, 0);
        mgr.free(id2);
        mgr.free(id3);
    });

    test_case!("semaphore_table_full", {
        let mut mgr = SemaphoreManager::new();
        for i in 0..MAX_SEMAPHORES {
            test_true!(mgr.alloc(i as u64, 0, 1).is_ok());
        }
        test_eq!(mgr.alloc(999, 0, 1), Err(ObError::TableFull));
    });

    test_case!("semaphore_invalid_params", {
        let mut mgr = SemaphoreManager::new();
        test_true!(mgr.alloc(42, -1, 5).is_err());
        test_true!(mgr.alloc(42, 0, 0).is_err());
        test_true!(mgr.alloc(42, 5, 3).is_err());
    });

    test_case!("semaphore_wait_decrements", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 3, 5).unwrap();
        test_true!(mgr.wait_decrement(id));
        test_eq!(mgr.get_count(id), 2);
        test_true!(mgr.wait_decrement(id));
        test_eq!(mgr.get_count(id), 1);
        test_true!(mgr.wait_decrement(id));
        test_eq!(mgr.get_count(id), 0);
        mgr.free(id);
    });

    test_case!("semaphore_wait_when_zero", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 0, 5).unwrap();
        test_true!(!mgr.wait_decrement(id));
        mgr.free(id);
    });

    test_case!("semaphore_release_increments", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 0, 5).unwrap();
        test_true!(mgr.release(id, 1));
        test_eq!(mgr.get_count(id), 1);
        test_true!(mgr.release(id, 2));
        test_eq!(mgr.get_count(id), 3);
        mgr.free(id);
    });

    test_case!("semaphore_release_caps_at_max", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 3, 5).unwrap();
        test_true!(mgr.release(id, 10));
        test_eq!(mgr.get_count(id), 5);
        mgr.free(id);
    });

    test_case!("semaphore_release_negative_fails", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 0, 5).unwrap();
        test_true!(!mgr.release(id, 0));
        test_true!(!mgr.release(id, -1));
        mgr.free(id);
    });

    test_case!("semaphore_full_lifecycle", {
        let mut mgr = SemaphoreManager::new();
        let id = mgr.alloc(42, 2, 3).unwrap();
        // Consume both initial counts
        test_true!(mgr.wait_decrement(id));
        test_true!(mgr.wait_decrement(id));
        test_true!(!mgr.wait_decrement(id));
        // Release
        test_true!(mgr.release(id, 1));
        test_true!(mgr.wait_decrement(id));
        test_true!(!mgr.wait_decrement(id));
        mgr.free(id);
    });

    test_case!("semaphore_atomic_wait_timeout_preserves_permit", {
        // Boot thread blocks on an empty semaphore with a far deadline.
        let sem_id = alloc_semaphore(0xFFFF_FE70, 0, 2).unwrap();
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
        test_eq!(
            wait_semaphore_atomic(sem_id, far, 0xFFFF_FFFF_FFFF_FFEF),
            SemaphoreWaitOutcome::Blocked,
        );
        let blocked = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        let magic = WaitReason::Semaphore { sem_id }.encode_magic();
        test_eq!(blocked.0, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(blocked.1, Some(magic));
        // Timeout cancels the wait without consuming a permit.
        test_true!(crate::kwait::deadline_tick(far) >= 1);
        test_true!(release_semaphore(sem_id, 1));
        test_eq!(get_semaphore_count(sem_id), 1);
        // A fresh atomic wait consumes the preserved permit immediately.
        test_eq!(wait_semaphore_atomic(sem_id, 0, 0), SemaphoreWaitOutcome::Acquired);
        test_eq!(get_semaphore_count(sem_id), 0);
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
        free_semaphore(sem_id);
    });

}
