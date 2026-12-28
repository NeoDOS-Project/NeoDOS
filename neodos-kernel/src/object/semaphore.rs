use crate::object::{ObError, ObOperations, ObId};
use crate::kwait::{self, WaitReason};
use crate::slot_table::SlotTable;
use core::sync::atomic::{AtomicU32, Ordering};

const MAX_SEMAPHORES: usize = 64;

#[derive(Debug, Clone, Copy)]
struct SemaphoreEntry {
    count: i32,
    max_count: i32,
    ob_id: ObId,
    /// Public, never-reused id exposed to waiters (WaitReason magic source).
    /// Distinct from the manager slot index so a recycled slot can never wake
    /// a stale waiter from a destroyed semaphore.
    public_id: u32,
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
            public_id: 0,
        };
        self.semaphores
            .alloc(entry)
            .map(|index| index as u32)
            .map_err(|_| ObError::TableFull)
    }

    fn alloc_with_public_id(
        &mut self,
        ob_id: ObId,
        initial_count: i32,
        max_count: i32,
        public_id: u32,
    ) -> Result<u32, ObError> {
        if initial_count < 0 || max_count <= 0 || initial_count > max_count {
            return Err(ObError::InvalidParam);
        }
        let entry = SemaphoreEntry {
            count: initial_count,
            max_count,
            ob_id,
            public_id,
        };
        self.semaphores
            .alloc(entry)
            .map(|index| index as u32)
            .map_err(|_| ObError::TableFull)
    }

    fn slot_for_public_id(&self, public_id: u32) -> Option<usize> {
        self.semaphores.iter().find_map(|(i, s)| {
            if s.public_id == public_id { Some(i) } else { None }
        })
    }

    fn free_public(&mut self, public_id: u32) -> bool {
        let Some(slot) = self.slot_for_public_id(public_id) else { return false; };
        self.semaphores.free(slot);
        true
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

    fn is_used_public(&self, public_id: u32) -> bool {
        self.slot_for_public_id(public_id).is_some()
    }

    fn wait_decrement_public(&mut self, public_id: u32) -> bool {
        let Some(slot) = self.slot_for_public_id(public_id) else { return false; };
        if let Some(s) = self.semaphores.get_mut(slot) {
            if s.count > 0 {
                s.count -= 1;
                return true;
            }
        }
        false
    }

    fn release_prepare_public(&mut self, public_id: u32, release_count: i32) -> (bool, u32) {
        if release_count <= 0 {
            return (false, 0);
        }
        let Some(slot) = self.slot_for_public_id(public_id) else { return (false, 0); };
        if let Some(s) = self.semaphores.get_mut(slot) {
            let was_zero = s.count == 0;
            s.count = s.count.saturating_add(release_count).min(s.max_count);
            let permits = if was_zero && s.count > 0 { s.count as u32 } else { 0 };
            return (true, permits);
        }
        (false, 0)
    }

    fn get_count_public(&self, public_id: u32) -> i32 {
        self.slot_for_public_id(public_id)
            .and_then(|slot| self.semaphores.get(slot))
            .map_or(-1, |s| s.count)
    }
}

static SEMAPHORE_MANAGER: crate::hal::x64::irql::IfMutex<SemaphoreManager> =
    crate::hal::x64::irql::IfMutex::new(SemaphoreManager::new());
static NEXT_PUBLIC_SEM_ID: AtomicU32 = AtomicU32::new(1);

fn next_public_id() -> Option<u32> {
    NEXT_PUBLIC_SEM_ID
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            if v == 0 || v == u32::MAX { None } else { Some(v + 1) }
        })
        .ok()
}

/// Access SEMAPHORE_MANAGER through the lock-order checker.  Wakeups run
/// after this helper returns and releases the manager lock (#957).
fn with_semaphore<R>(f: impl FnOnce(&mut SemaphoreManager) -> R) -> R {
    let _order = crate::lock_order::Guard::new(crate::lock_order::SEMAPHORE_MANAGER);
    f(&mut SEMAPHORE_MANAGER.lock())
}

pub struct SemaphoreObOps;

impl ObOperations for SemaphoreObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        free_semaphore(native_id as u32);
    }
}

pub static SEMAPHORE_OPS: SemaphoreObOps = SemaphoreObOps;

pub fn alloc_semaphore(ob_id: ObId, initial_count: i32, max_count: i32) -> Result<u32, ObError> {
    let public_id = next_public_id().ok_or(ObError::TableFull)?;
    with_semaphore(|m| m.alloc_with_public_id(ob_id, initial_count, max_count, public_id))?;
    Ok(public_id)
}

pub fn free_semaphore(sem_id: u32) {
    let freed = with_semaphore(|m| m.free_public(sem_id));
    if freed {
        let magic = WaitReason::Semaphore { sem_id }.encode_magic();
        let result = crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND;
        crate::scheduler::abort_or_defer_wait(magic, result);
    }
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
    // Hold SEMAPHORE_MANAGER across the availability check and the Blocked
    // publication (canonical SCHEDULER -> SEMAPHORE_MANAGER). Destruction
    // waits for this guard, so a destroyed object can only be observed before
    // registration (Missing) or after the waiter is already Blocked (its
    // queued abort wakes it); no lost wake window exists between them.
    let _order = crate::lock_order::Guard::new(crate::lock_order::SEMAPHORE_MANAGER);
    let mut mgr = SEMAPHORE_MANAGER.lock();
    if !mgr.is_used_public(sem_id) {
        drop(mgr);
        drop(_order);
        drop(sched);
        unsafe { lower_irql(old_irql) };
        return SemaphoreWaitOutcome::Missing;
    }
    if mgr.wait_decrement_public(sem_id) {
        drop(mgr);
        drop(_order);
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
    drop(mgr);
    drop(_order);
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
    let slot = mgr.slot_for_public_id(sem_id);
    let available = match slot.and_then(|i| mgr.semaphores.get_mut(i)) {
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
            if let Some(s) = slot.and_then(|i| mgr.semaphores.get_mut(i)) {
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
    with_semaphore(|m| m.get_count_public(sem_id))
}

pub fn register_semaphore_tests() {
    use crate::{test_case, test_eq, test_ne, test_true};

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


    test_case!("semaphore_public_ids_not_reused_and_destroy_aborts_waiter", {
        // Public IDs must be monotonic across slot reuse (no stale waiter can
        // be satisfied by a new semaphore in the same slot).
        let a = alloc_semaphore(0xF001, 0, 1).unwrap();
        let b = alloc_semaphore(0xF002, 0, 1).unwrap();
        test_ne!(a, b);
        free_semaphore(a);
        let c = alloc_semaphore(0xF003, 0, 1).unwrap();
        test_ne!(c, a);
        test_ne!(c, b);
        free_semaphore(b);
        free_semaphore(c);

        // Destroying a semaphore with an active waiter wakes it with an error
        // result instead of leaving it parked forever.
        let sem_id = alloc_semaphore(0xF004, 0, 1).unwrap();
        let orig = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(Ordering::Relaxed),
                k.wait_timeout_result.load(Ordering::Relaxed));
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = crate::scheduler::ThreadState::Running;
            k.waiting_for = None;
            (saved, saved_tid)
        });
        let far = crate::hal::rdtsc().saturating_add(1_000_000_000_000_000);
        test_eq!(wait_semaphore_atomic(sem_id, far, 0xFFFF_FFFF_FFFF_FFEF), SemaphoreWaitOutcome::Blocked);
        free_semaphore(sem_id);
        let (state, timed, res) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.timed_out.load(Ordering::Relaxed), k.wait_timeout_result.load(Ordering::Relaxed))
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
            k.timed_out.store(orig.0.3, Ordering::Relaxed);
            k.wait_timeout_result.store(orig.0.4, Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = orig.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });

}
