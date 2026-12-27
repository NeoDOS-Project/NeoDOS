//! Scheduler SMP / work stealing — extracted from mod.rs
use crate::scheduler::Scheduler;

pub(crate) static STEAL_ATTEMPTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub(crate) static STEAL_SUCCESS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

impl Scheduler {
    /// Try to steal a thread from another CPU's run queue.
    /// Returns the TID if found, or None if all queues are empty.
    /// K20 fix: migration updates Kthread.cpu atomically under scheduler lock
    /// so physical queue owner and logical ownership stay consistent.
    pub(crate) fn try_work_steal(&mut self) -> Option<u32> {
        STEAL_ATTEMPTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        // Phase 4: during k18/k19 tests, AP stealing via the *global*
        // scheduler is paused to avoid racing with the test's manipulation
        // of global runqueues. The test's *local* Scheduler (kprcb_thread_in_self()==false)
        // must still be able to steal, so we only block the global path.
        if crate::scheduler::SCHED_TEST_MODE.load(core::sync::atomic::Ordering::Relaxed)
            && self.kprcb_thread_in_self()
        {
            return None;
        }
        let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
        for victim in 0..crate::arch::x64::cpu_local::MAX_CPUS {
            if victim == my_cpu || !crate::arch::x64::cpu_local::cpu_is_online(victim) {
                continue;
            }
            let stolen = unsafe { self.steal_and_migrate(victim, my_cpu) };
            if stolen > 0 {
                // We stole at least one thread, pop from our queue
                return Self::try_dequeue_local();
            }
        }
        None
    }

    /// Steal TIDs from victim CPU's runqueue to thief CPU's runqueue,
    /// updating Kthread.cpu for each migrated thread.
    /// Must be called with scheduler lock held and interrupts disabled.
    /// SMP-safe: locks both queues in consistent order.
    /// Returns number of TIDs successfully migrated.
    /// On destination-full, restores old cpu and pushes TID back to victim.
    pub(crate) unsafe fn steal_and_migrate(&mut self, victim: usize, thief: usize) -> u32 {
        use crate::arch::x64::cpu_local::{KPRCB_PAGES, MAX_CPUS};
        let need_skip = unsafe { victim >= MAX_CPUS || thief >= MAX_CPUS || KPRCB_PAGES[victim] == 0 || KPRCB_PAGES[thief] == 0 };
        if need_skip {
            return 0;
        }
        // Lock both queues in order to avoid deadlock
        let (first, second) = if victim < thief { (victim, thief) } else { (thief, victim) };
        let _g1 = crate::arch::x64::cpu_local::RUNQUEUE_LOCKS[first].lock();
        let _g2 = if first != second {
            Some(crate::arch::x64::cpu_local::RUNQUEUE_LOCKS[second].lock())
        } else {
            None
        };
        let victim_rq = crate::arch::x64::cpu_local::cpu_run_queue_mut(victim);
        let thief_rq = crate::arch::x64::cpu_local::cpu_run_queue_mut(thief);
        let mut stolen: u32 = 0;
        while victim_rq.count > 0 {
            if (thief_rq.count as usize) >= (crate::arch::x64::cpu_local::RUNQUEUE_PRIO_CAP * 4) {
                break;
            }
            // Peek tid at victim head
            let tid = match victim_rq.peek_highest() {
                Some(t) => t,
                None => break,
            };
            // Only Ready threads are stealable. A non-Ready tid in a runqueue is
            // invalid (e.g. a stray entry left behind by a race); drop it instead
            // of migrating it, otherwise a Running thread could be dispatched on
            // two CPUs at once (Phase 13 SMP).
            let is_ready = tid != crate::scheduler::types::BOOT_TID
                && self
                    .find_kthread(tid)
                    .map(|k| k.state == crate::scheduler::types::ThreadState::Ready)
                    .unwrap_or(false);
            if !is_ready {
                let _ = victim_rq.pop();
                if crate::scheduler::sched_forensic_verbose() {
                    crate::serial_println!("[KCPU] steal-drop victim={} tid={} (not Ready)", victim, tid);
                }
                continue;
            }
            // Phase 13-A.3 (I-RUNREADY): never migrate a KTHREAD that a CPU
            // still owns as its live current thread. Leave it at the victim
            // head (do not pop) so no queue entry is lost; it becomes stealable
            // once the owner commits its next context.
            let kptr = self
                .find_kthread(tid)
                .map(|k| k as *const crate::scheduler::Kthread)
                .unwrap_or(core::ptr::null());
            if crate::scheduler::schedule::candidate_owned_elsewhere(kptr, thief as u32) {
                break;
            }
            // Pop victim. `peek_highest` and `pop` run under the same
            // runqueue locks, so a `None` here means a broken queue invariant
            // (stale bitmap/count), not normal contention. Never panic the
            // whole kernel from the work-stealing fast path (#603/#490).
            let tid_popped = match victim_rq.pop() {
                Some(t) => t,
                None => {
                    if crate::scheduler::sched_forensic_verbose() {
                        crate::serial_println!(
                            "[KCPU] steal-pop-empty victim={} peeked_tid={}", victim, tid);
                    }
                    break;
                }
            };
            debug_assert_eq!(tid, tid_popped);
            let prio = self
                .find_kthread(tid_popped)
                .map(|k| k.priority)
                .unwrap_or(crate::scheduler::types::PRIORITY_NORMAL);
            // Update ownership optimistically
            let old_cpu: Option<u32> = if let Some(k) = self.find_kthread_mut(tid_popped) {
                let old = k.cpu;
                crate::scheduler::diag::kcpu_ev(
                    crate::scheduler::diag::SITE_KCPU_STEAL, k, thief as u32);
                k.cpu = thief as u32;
                Some(old)
            } else {
                None
            };
            // Try push to thief
            if thief_rq.push_priority(tid_popped, prio) {
                stolen += 1;
                STEAL_SUCCESS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                if thief != 0 && crate::scheduler::sched_forensic_verbose() {
                    crate::serial_println!(
                        "[KCPU] steal thief={} victim={} tid={} old_cpu={:?} state={:?}",
                        thief, victim, tid_popped, old_cpu,
                        self.find_kthread(tid_popped).map(|k| k.state));
                }
            } else {
                // Rollback: restore cpu and push back to victim
                if let Some(old) = old_cpu {
                    if let Some(k) = self.find_kthread_mut(tid_popped) {
                        crate::scheduler::diag::kcpu_ev(
                            crate::scheduler::diag::SITE_KCPU_STEAL_REVERT, k, old);
                        k.cpu = old;
                    }
                }
                let _ = victim_rq.push_priority(tid_popped, prio);
                break;
            }
        }
        stolen
    }

}
