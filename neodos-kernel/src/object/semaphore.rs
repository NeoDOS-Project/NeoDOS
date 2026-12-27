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
            s.count = (s.count + release_count).min(s.max_count);
            let permits = if was_zero && s.count > 0 { s.count as u32 } else { 0 };
            return (true, permits);
        }
        (false, 0)
    }

    /// Consume permits transferred to woken waiters.
    pub fn consume_woken(&mut self, sem_id: u32, woken: u32) {
        if let Some(s) = self.semaphores.get_mut(sem_id as usize) {
            s.count = s.count.saturating_sub(woken as i32).max(0);
        }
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

pub fn release_semaphore(sem_id: u32, release_count: i32) -> bool {
    let (ok, permits) = with_semaphore(|m| m.release_prepare(sem_id, release_count));
    if !ok || permits == 0 {
        return ok;
    }
    let woken = kwait::kwait_wake_n(&WaitReason::Semaphore { sem_id }, permits);
    if woken > 0 {
        with_semaphore(|m| m.consume_woken(sem_id, woken));
    }
    ok
}

pub fn try_wait_semaphore(sem_id: u32) -> bool {
    with_semaphore(|m| m.wait_decrement(sem_id))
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
}
