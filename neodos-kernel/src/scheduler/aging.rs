//! Scheduler aging — extracted from mod.rs
use crate::scheduler::types::{PRIORITY_COUNT, PRIORITY_HIGH, TIME_SLICES, ThreadState, IDLE_TID, AGING_INTERVAL_TICKS, MAX_STARVATION_TICKS};
use crate::scheduler::Scheduler;

impl Scheduler {
    pub fn set_process_priority(&mut self, pid: u32, priority: u8) -> bool {
        if priority >= PRIORITY_COUNT { return false; }
        let mut found = false;
        for k in self.kthreads.iter_mut().flatten() {
            if k.pid == pid {
                let old_prio = k.priority;
                k.priority = priority;
                k.base_priority = priority;
                let idx = priority as usize;
                k.time_slice_remaining = TIME_SLICES[idx];
                k.ticks_since_scheduled = 0;
                if k.state == ThreadState::Ready && old_prio != priority {
                    Self::remove_from_run_queue(k);
                    Self::enqueue_to_cpu_run_queue(k);
                }
                found = true;
            }
        }
        found
    }

    pub fn set_thread_priority(&mut self, tid: u32, priority: u8) -> bool {
        if priority >= PRIORITY_COUNT { return false; }
        let Some(k) = self.find_kthread_mut(tid) else { return false; };
        let old_prio = k.priority;
        k.priority = priority;
        k.base_priority = priority;
        let idx = priority as usize;
        k.time_slice_remaining = TIME_SLICES[idx];
        k.ticks_since_scheduled = 0;
        if k.state == ThreadState::Ready && old_prio != priority {
            Self::remove_from_run_queue(k);
            Self::enqueue_to_cpu_run_queue(k);
        }
        true
    }

    pub fn reset_time_slice(&mut self) {
        if let Some(k) = self.current_kthread_mut() {
            let idx = (k.priority as usize).min(PRIORITY_COUNT as usize - 1);
            k.time_slice_remaining = TIME_SLICES[idx];
            k.ticks_since_scheduled = 0;
        }
    }

    // ── Aging ──

    /// Advance the BSP-owned global aging clock for one timer tick.
    ///
    /// Every CPU runs the timer tick, but only the BSP counts it; AP ticks
    /// must not accelerate the shared aging clock (#953). The CPU id is
    /// explicit so SMP regression tests on the single-CPU kernel test harness
    /// can drive BSP and AP ticks deterministically.
    pub(crate) fn advance_aging_clock(&mut self, this_cpu: u32) {
        if this_cpu != 0 {
            return;
        }
        self.timer_ticks += 1;
        if self.timer_ticks.is_multiple_of(AGING_INTERVAL_TICKS) {
            self.apply_aging();
        }
    }

    pub(crate) fn apply_aging(&mut self) {
        for k in self.kthreads.iter_mut().flatten() {
            if !k.is_idle && k.state == ThreadState::Ready {
                k.ticks_since_scheduled = k.ticks_since_scheduled.saturating_add(AGING_INTERVAL_TICKS);
                if k.ticks_since_scheduled >= MAX_STARVATION_TICKS && k.priority > PRIORITY_HIGH {
                    // Boost a thread that has been Ready (not running) for a
                    // full starvation window. The boost persists while the
                    // thread stays Ready; it is ended by the dispatch that
                    // actually runs the thread (`account_dispatch` restores
                    // `base_priority`). Resetting the counter here must not by
                    // itself cancel the boost.
                    Self::remove_from_run_queue(k);
                    k.priority -= 1;
                    k.ticks_since_scheduled = 0;
                    Self::enqueue_to_cpu_run_queue(k);
                }
            }
        }
    }
}
