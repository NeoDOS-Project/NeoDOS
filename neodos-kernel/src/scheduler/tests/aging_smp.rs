//! #953: SMP aging cadence regression tests.
//!
//! Every CPU runs the timer tick, but only the BSP may advance the shared
//! aging clock. AP ticks must neither increment the BSP counter nor trigger
//! extra aging boosts, and the aging window must remain the same on 1, 2 and
//! 4 vCPU configurations.
#![allow(unused_imports)]
use crate::scheduler::types::{
    Kthread, ThreadState, BOOT_TID, PRIORITY_ABOVE_NORMAL, PRIORITY_NORMAL,
    MAX_STARVATION_TICKS, AGING_INTERVAL_TICKS,
};
use crate::scheduler::Scheduler;

use super::add_test_thread;

/// Create a Ready, starved-candidate thread and park the boot thread so timer
/// ticks only exercise the aging clock and the target thread.
fn setup_ready_thread(sched: &mut Scheduler, tid: u32) {
    if let Some(boot) = sched.find_kthread_mut(BOOT_TID) {
        boot.state = ThreadState::Blocked { waiting_for: 0 };
    }
    sched.current_tid = BOOT_TID;
    add_test_thread(sched, tid, tid, 0x400000, PRIORITY_NORMAL, ThreadState::Ready);
}

pub fn register() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("sched_aging_ap_ticks_do_not_advance_bsp_clock", {
        let mut sched = Scheduler::new();
        setup_ready_thread(&mut sched, 2);
        let tid = 2;

        // A bunch of AP ticks on any CPU other than 0 must be ignored.
        for cpu in 1..=3u32 {
            for _ in 0..(2 * AGING_INTERVAL_TICKS) {
                sched.on_timer_tick_for_cpu(cpu, 0x700000, 0x1B);
            }
        }
        test_eq!(sched.timer_ticks, 0);
        {
            let k = sched.find_kthread(tid).unwrap();
            test_eq!(k.priority, PRIORITY_NORMAL);
            test_eq!(k.ticks_since_scheduled, 0);
        }

        // Even a thread already at the starvation threshold is not boosted by
        // AP ticks: only an aging pass triggered by the BSP can boost it.
        sched.find_kthread_mut(tid).unwrap().ticks_since_scheduled = MAX_STARVATION_TICKS;
        for _ in 0..AGING_INTERVAL_TICKS {
            sched.on_timer_tick_for_cpu(1, 0x700000, 0x1B);
        }
        test_eq!(sched.timer_ticks, 0);
        {
            let k = sched.find_kthread(tid).unwrap();
            test_eq!(k.priority, PRIORITY_NORMAL);
            test_eq!(k.ticks_since_scheduled, MAX_STARVATION_TICKS);
        }

        // One BSP aging interval still works and performs exactly one boost.
        for _ in 0..AGING_INTERVAL_TICKS {
            sched.on_timer_tick_for_cpu(0, 0x700000, 0x1B);
        }
        test_eq!(sched.timer_ticks, AGING_INTERVAL_TICKS);
        {
            let k = sched.find_kthread(tid).unwrap();
            test_eq!(k.priority, PRIORITY_ABOVE_NORMAL);
            test_eq!(k.ticks_since_scheduled, 0);
        }

        sched.find_kthread_mut(tid).unwrap().state = ThreadState::Terminated;
        unsafe {
            if crate::arch::x64::cpu_local::kprcb_page(0).is_some() {
                crate::arch::x64::cpu_local::cpu_run_queue_mut(0).clear();
            }
        }
    });

    test_case!("sched_aging_window_same_on_1_2_4_vcpus", {
        // The aging window is defined in BSP ticks. Interleave AP ticks for
        // 1/2/4 vCPU layouts and verify the boost happens at exactly the same
        // BSP tick and exactly once in every layout.
        for vcpus in [1u32, 2, 4] {
            let mut sched = Scheduler::new();
            setup_ready_thread(&mut sched, 2);
            let tid = 2;

            // MAX_STARVATION_TICKS BSP ticks are needed (one aging pass every
            // AGING_INTERVAL_TICKS BSP ticks). AP ticks interleave before each
            // BSP tick to maximize the chance of double-counting.
            for _ in 0..(MAX_STARVATION_TICKS - 1) {
                for ap in 1..vcpus {
                    sched.on_timer_tick_for_cpu(ap, 0x700000, 0x1B);
                }
                sched.on_timer_tick_for_cpu(0, 0x700000, 0x1B);
            }
            test_eq!(sched.timer_ticks, MAX_STARVATION_TICKS - 1);
            {
                let k = sched.find_kthread(tid).unwrap();
                test_eq!(k.priority, PRIORITY_NORMAL);
                test_true!(k.ticks_since_scheduled < MAX_STARVATION_TICKS);
            }

            // More AP ticks right before the window closes must not trigger
            // the boost early or advance the BSP counter.
            for ap in 1..vcpus {
                sched.on_timer_tick_for_cpu(ap, 0x700000, 0x1B);
            }
            test_eq!(sched.timer_ticks, MAX_STARVATION_TICKS - 1);
            test_eq!(sched.find_kthread(tid).unwrap().priority, PRIORITY_NORMAL);

            // The final BSP tick closes the window: exactly one boost.
            sched.on_timer_tick_for_cpu(0, 0x700000, 0x1B);
            test_eq!(sched.timer_ticks, MAX_STARVATION_TICKS);
            {
                let k = sched.find_kthread(tid).unwrap();
                test_eq!(k.priority, PRIORITY_ABOVE_NORMAL);
                test_eq!(k.base_priority, PRIORITY_NORMAL);
                test_eq!(k.ticks_since_scheduled, 0);
            }

            sched.find_kthread_mut(tid).unwrap().state = ThreadState::Terminated;
            unsafe {
                if crate::arch::x64::cpu_local::kprcb_page(0).is_some() {
                    crate::arch::x64::cpu_local::cpu_run_queue_mut(0).clear();
                }
            }
        }
    });
}
