//! Syscall reschedule path — extracted from mod.rs (mechanical split)
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use crate::log::LogSubsys;
use crate::scheduler::{self, ThreadState};

/// #476: validate the dispatch frame a resched returns to the ASM `iretq`.
#[inline]
fn audit_iretq(
    sched: &crate::scheduler::Scheduler,
    rsp: u64,
    k: *const crate::scheduler::Kthread,
    site: &'static str,
) {
    let expect_ring3 = if k.is_null() { false } else { !sched.is_kernel_thread(unsafe { &*k }) };
    crate::scheduler::diag::iretq::audit(sched, rsp, k, expect_ring3, site);
}

// Task C: per-CPU saved user frame. Previously a single global pair, which
// produced false `[SYSCALL_CORRUPT]` reports when two CPUs (BSP + AP) entered
// the syscall path concurrently: CPU1 phase-1 compared its frame against the
// value written by CPU0 phase-0. Indexing by the local APIC/CPU id isolates
// each CPU's in-flight syscall frame. GS is programmed on every CPU by the
// time Ring-3 syscalls run, so `this_cpu_id()` is valid here.
static SAVED_USER_RSP: [AtomicU64; crate::arch::x64::cpu_local::MAX_CPUS] =
    [const { AtomicU64::new(0) }; crate::arch::x64::cpu_local::MAX_CPUS];
static SAVED_USER_RIP: [AtomicU64; crate::arch::x64::cpu_local::MAX_CPUS] =
    [const { AtomicU64::new(0) }; crate::arch::x64::cpu_local::MAX_CPUS];
/// TID that wrote the per-CPU frame above. A blocking syscall can be preempted
/// and another thread can run its own syscall on the same CPU before the first
/// one resumes; that is legitimate and must not be reported as corruption.
static SAVED_USER_TID: [AtomicU32; crate::arch::x64::cpu_local::MAX_CPUS] =
    [const { AtomicU32::new(0) }; crate::arch::x64::cpu_local::MAX_CPUS];

/// TID of the thread currently installed on this CPU (lock-free KPRCB read).
#[inline]
fn current_tid_lockfree() -> u32 {
    unsafe {
        let p = crate::arch::x64::cpu_local::this_cpu_current_thread();
        if p.is_null() { 0 } else { (*p).tid }
    }
}

/// Index of the CPU currently executing the syscall path.
///
/// Syscalls only execute from Ring 3, which is reachable only after per-CPU
/// data is online, so `%gs:0` is a valid, cheap CPU id here. The former
/// `GsBase::read()` guard was an MSR read on *every* syscall; a single atomic
/// load replaces it.
#[inline]
fn syscall_frame_cpu() -> usize {
    if crate::arch::x64::cpu_local::cpu_count() == 0 {
        return 0;
    }
    let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() as usize };
    if cpu < crate::arch::x64::cpu_local::MAX_CPUS { cpu } else { 0 }
}

/// Maximum number of `[SYSCALL_CORRUPT]` reports emitted.
///
/// The check is a best-effort heuristic: the saved frame is per-CPU, so a
/// blocking syscall that is preempted and has another thread run a syscall on
/// the same CPU before it resumes legitimately differs. The syscall's real
/// return frame lives on the kernel stack, so this is diagnostics, not a
/// functional error. Uncapped, the report floods the serial port on every such
/// switch and dominates command latency.
const MAX_CORRUPT_REPORTS: u64 = 16;
static CORRUPT_REPORTS: AtomicU64 = AtomicU64::new(0);

#[no_mangle]
pub extern "C" fn syscall_trace_frame(frame_rsp: u64, phase: u64) {
    const CPU_FRAME: u64 = 15 * 8;
    let frame = frame_rsp.wrapping_add(CPU_FRAME) as *const u64;
    let (rip, cs, rflags, user_rsp) = unsafe {
        let rip = *frame.add(0);
        let cs = *frame.add(1);
        let rflags = *frame.add(2);
        let user_rsp = if cs & 3 == 3 { *frame.add(3) } else { 0 };
        (rip, cs, rflags, user_rsp)
    };

    let cpu = syscall_frame_cpu();

    // #476: validate the exact frame the ASM is about to `pop 15; iretq`.
    if phase == 1 {
        let k = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
        crate::scheduler::diag::iretq::audit_self(frame_rsp, k, "syscall_iretq");
    }

    // Phase 1 (#293 forensics): record the syscall identity for the filtered
    // TID. Lock-free, no allocation, uses the already-saved GPR/return frame.
    //   [frame_rsp + 0]  = saved RAX = syscall number
    //   [frame_rsp + 120]= RIP, +128 CS, +136 RFLAGS, +144 RSP(user), +152 SS
    if crate::scheduler::diag::sys_trace_enabled() {
        let nr = unsafe { *(frame_rsp as *const u64) } as u32;
        // `current_tid_for_this_cpu` would take the scheduler lock; read the
        // per-CPU KPRCB pointer/tid instead (GS-based, no lock).
        let (tid, pid) = unsafe {
            let ptr = crate::arch::x64::cpu_local::this_cpu_current_thread();
            if ptr.is_null() { (0, 0) } else { ((*ptr).tid, (*ptr).pid) }
        };
        // Capture the *complete* return frame, including SS, so a corrupted
        // frame (bad CS/SS/RIP) is reconstructable from the ring. Validated
        // against the canonical layout documented in the syscall ABI.
        let (f_rip, f_cs, f_rflags, f_rsp, f_ss) = unsafe {
            (*frame.add(0), *frame.add(1), *frame.add(2), *frame.add(3), *frame.add(4))
        };
        crate::scheduler::diag::sys_ev(
            phase as u8, nr, tid, pid, rip, user_rsp, frame_rsp);
        // Out-of-band capture of the raw frame slots (no filter beyond trace).
        crate::scheduler::diag::frame_ev(
            phase as u8, tid, pid, f_rip, f_cs, f_rflags, f_rsp, f_ss);
    }

    if phase == 0 && cs & 3 == 3 {
        SAVED_USER_RSP[cpu].store(user_rsp, Ordering::Relaxed);
        SAVED_USER_RIP[cpu].store(rip, Ordering::Relaxed);
        SAVED_USER_TID[cpu].store(current_tid_lockfree(), Ordering::Relaxed);
    }

    if phase == 1 && cs & 3 == 3 {
        let saved_rsp = SAVED_USER_RSP[cpu].load(Ordering::Relaxed);
        let saved_rip = SAVED_USER_RIP[cpu].load(Ordering::Relaxed);
        // Another thread ran a syscall on this CPU between this thread's
        // phase-0 and phase-1 (e.g. a blocking syscall was preempted): the
        // saved frame belongs to the other thread, so there is nothing to
        // compare.
        let same_thread = SAVED_USER_TID[cpu].load(Ordering::Relaxed) == current_tid_lockfree();
        if same_thread && (saved_rsp != user_rsp || saved_rip != rip) {
            // Take the scheduler lock only for a report that will actually be
            // printed; doing it on the common path made every syscall a global
            // contention point.
            if CORRUPT_REPORTS.fetch_add(1, Ordering::Relaxed) < MAX_CORRUPT_REPORTS {
                let (tid, pid) = crate::hal::without_interrupts(|| {
                    let lock = scheduler::current_scheduler().lock();
                    (lock.current_tid_for_this_cpu(), lock.current_pid())
                });
                crate::serial_println!(
                    "[SYSCALL_CORRUPT] cpu={} pid={} tid={} RIP saved=0x{:x} now=0x{:x} RSP saved=0x{:x} now=0x{:x}",
                    cpu, pid, tid, saved_rip, rip, saved_rsp, user_rsp);
            }
        }
    }

    // High-frequency frame dump: only under LOG_SYSCALL=TRACE.
    if crate::log::log_enabled(crate::log::LogSubsys::Syscall, crate::log::LogLevel::Trace) {
        let need = crate::syscall::NEED_RESCHED.load(Ordering::SeqCst);
        let (tid, pid, state) = crate::hal::without_interrupts(|| {
            let lock = scheduler::current_scheduler().lock();
            let tid = lock.current_tid_for_this_cpu();
            let pid = lock.current_pid();
            let state = lock.find_kthread(tid).map(|k| k.state.to_u8());
            (tid, pid, state)
        });
        crate::serial_println!(
            "[SYSCALL_FRAME] phase={} pid={} tid={} rip=0x{:x} cs=0x{:x} rsp=0x{:x} rflags=0x{:x} need_resched={} state={}",
            phase, pid, tid, rip, cs, user_rsp, rflags, need, state.unwrap_or(255));
    }
}

/// Deliver a staged KWait result into the saved Ring-3 `RAX` slot just before
/// `iretq`. Implemented in the scheduler layer (`scheduler::wait_result`).
///
/// A blocked syscall has already computed its return value and its stack frame
/// is abandoned until the thread is dispatched again; that is the only point
/// where a deadline expiry can turn the value into `-Timeout` (`sys_ob_wait`)
/// instead of the spurious success the handler returned before blocking.
#[no_mangle]
pub extern "C" fn syscall_try_resched(current_rsp: u64) -> u64 {
    let old_thread = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
    // #902: a blocking syscall may have marked this thread Blocked. Its user
    // `rsp` is stale; the context that must be resumed later is this syscall
    // frame (15 GPRs + iret frame). Save it before any switch-away.
    if !old_thread.is_null() {
        crate::hal::without_interrupts(|| {
            let s = scheduler::current_scheduler();
            let mut lock = s.lock();
            let tid = lock.current_tid_for_this_cpu();
            if let Some(k) = lock.find_kthread_mut(tid) {
                if matches!(k.state, ThreadState::Blocked { .. }) {
                    crate::scheduler::stack::save_live_rsp_checked(
                        k, current_rsp, "resched_early");
                }
            }
        });
    }
    if cfg!(feature = "validation") && crate::invariants::is_in_timer_irq() {
        kdebug!(LogSubsys::Syscall, "resched called from timer IRQ context!");
    }

    let (has_non_idle, current_terminated) = crate::hal::without_interrupts(|| {
        let scheduler = scheduler::current_scheduler().lock();
        let tid = scheduler.current_tid_for_this_cpu();
        let terminated = scheduler
            .find_kthread(tid)
            .is_some_and(|k| k.state == ThreadState::Terminated);
        (scheduler.has_non_idle_threads(), terminated)
    });

    // F-05 / #945 D945-7: a Terminated current thread must never iretq back to
    // Ring 3 just because no other non-idle thread is currently Ready.  Continue
    // into the reschedule path so it switches to idle and gets reaped.
    if !has_non_idle && !current_terminated {
        return current_rsp;
    }

    crate::hal::without_interrupts(|| {
        let s = scheduler::current_scheduler();
        let mut scheduler = s.lock();

        let tid = scheduler.current_tid_for_this_cpu();
        let pid = scheduler.current_pid();
        kdebug!(LogSubsys::Syscall,
            "[SYSCALL_RESCHED] before pid={} tid={} current_rsp=0x{:x}", pid, tid, current_rsp);
        // Phase 7: high-frequency; only emit to serial when trace logging is on.
        if crate::log::log_enabled(LogSubsys::Syscall, crate::log::LogLevel::Trace) {
            crate::serial_println!("[SYSCALL_RESCHED] before pid={} tid={} current_rsp=0x{:x}", pid, tid, current_rsp);
        }
        if tid > 0 {
            if let Some(k) = scheduler.current_kthread_mut() {
                crate::scheduler::diag::rsp_ev(crate::scheduler::diag::SITE_RSP_RESCHED, k, current_rsp);
                crate::scheduler::stack::save_live_rsp_checked(k, current_rsp, "resched");
                // Phase 13-A: consume a pending cooperative yield now that the
                // live `rsp` has been saved; only now is it safe to publish the
                // thread as Ready/enqueued for another CPU.
                k.yield_requested = false;
                // The CPU actually executing the thread owns its re-enqueue.
                k.cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
                crate::scheduler::diag::ev(
                    crate::scheduler::diag::EV_RESCHED_SAVE, k.cpu, k.tid, k.rsp,
                    k.state.to_u8() as u64);
                // #338: this is the syscall return path, so `current_rsp` is the
                // saved Ring-3 return frame; publishing `Ready` here is exactly
                // how a thread preempted inside a syscall is restored to a valid
                // dispatchable state. Assert the invariant rather than silently
                // enqueueing a frame `schedule_with(true)` will never accept.
                // Kernel threads (netd) do not enter this path (Ring-0 threads
                // have no Ring-3 syscall return); the check is exact here.
                if k.state == ThreadState::Running {
                    debug_assert!(
                        scheduler::schedule::frame_is_ring3(k),
                        "#338: syscall resched published a non-Ring3 dispatch frame (tid={} pid={})",
                        k.tid, k.pid
                    );
                    scheduler::Scheduler::make_thread_ready(k);
                } else if cfg!(feature = "validation") {
                    kdebug!(LogSubsys::Syscall, "Context switch from non-Running state: {:?}", k.state);
                }
            }
        }

        let next = scheduler.schedule_with_handoff(true, true);
        scheduler.consistency_check("resched");
        {
            let n = unsafe { &*next };
            if (tid == 5 || n.tid == 5) && n.rsp != 0 && crate::scheduler::sched_forensic_verbose() {
                let cs = unsafe { *((n.rsp + 128) as *const u64) };
                crate::serial_println!(
                    "[T5_RS] entry={} next={} next_rsp=0x{:x} next_cs=0x{:x} current={} kprcb={:?}",
                    tid, n.tid, n.rsp, cs, scheduler.current_tid,
                    crate::arch::x64::cpu_local::try_per_cpu_tid());
            }
        }
        if next.is_null() {
            return current_rsp;
        }
        let next_ks_top = unsafe { (*next).kernel_stack_top };
        let next_rsp = unsafe { (*next).rsp };
        if next_rsp == 0 {
            panic!("syscall_try_resched: next TID={} has rsp=0 (prev={}, ks_top=0x{:x})",
                unsafe { (*next).tid }, tid, next_ks_top);
        }
        let next_tid = unsafe { (*next).tid };
        let next_pid = unsafe { (*next).pid };
        let next_frame = (next_rsp + 15 * 8) as *const u64;
        let (next_rip, next_cs, next_rflags) = unsafe {
            (*next_frame.add(0), *next_frame.add(1), *next_frame.add(2))
        };

        // A syscall entered from Ring 3 normally returns to a user frame, but
        // the scheduler may legitimately pick a Ring-0 kernel worker (netpump,
        // asyncio, writeback) or the #355 idle hand-off. Preserve Blocked state
        // (e.g., NeoInit in sys_ob_wait): never restore a Blocked thread to
        // Running; dispatch an accepted non-Ring-3 target, otherwise revert and
        // continue with the Ring-3 fallback (or this CPU's idle).
        if next_cs & 3 != 3 {
            // #355: the scheduler handed off to this CPU's idle so a starved
            // Ring-0 kernel thread can run from Ring-0 on the next selection.
            // `schedule_with` already committed the idle; accept the dispatch
            // (do not revive the current thread).
            //
            // A genuine kernel thread (`is_kernel`, not idle) is also a valid
            // non-Ring-3 target: it runs in Ring 0 by design and its saved
            // context is a dispatch frame, so it may be resumed directly from
            // the syscall return without the transient-frame hazard that
            // `require_ring3` guards against. This lets a Ready kernel thread be
            // dispatched promptly instead of only via the starvation hand-off.
            let this_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
            let handoff = scheduler::Scheduler::take_kernel_handoff(this_cpu);
            let fallback_ring3 = scheduler.select_fallback_ring3(this_cpu);
            let revert_fallback = match scheduler::schedule::resched_non_ring3_action(
                handoff, next, fallback_ring3,
            ) {
                scheduler::schedule::ReschedNonRing3::Dispatch => {
                    if handoff {
                        crate::serial_println!("[K355] resched handoff -> idle tid={}", next_tid);
                    } else {
                        kdebug!(LogSubsys::Syscall,
                            "[SYSCALL_RESCHED] kernel-thread dispatch tid={} pid={}", next_tid, next_pid);
                    }
                    unsafe {
                        crate::arch::x64::cpu_local::this_cpu_set_current_thread_site(
                            next, crate::scheduler::diag::SITE_SET_RESCHED_CHOSEN);
                        crate::arch::x64::cpu_local::this_cpu_set_current_pid(next_pid);
                        crate::arch::x64::cpu_local::this_cpu_inc_context_switch_count();
                    }
                    audit_iretq(&scheduler, next_rsp, next, "resched_kernel_dispatch");
                    { unsafe { crate::arch::x64::fpu::switch_threads(old_thread, next); } return next_rsp; }
                }
                scheduler::schedule::ReschedNonRing3::Revert { fallback_ring3 } => fallback_ring3,
            };
            let current_is_blocked = scheduler.find_kthread(tid)
                .map(|k| matches!(k.state, ThreadState::Blocked { .. }))
                .unwrap_or(false);
            let current_is_terminated = scheduler.find_kthread(tid)
                .map(|k| k.state == ThreadState::Terminated)
                .unwrap_or(false);
            unsafe {
                (*next).state = ThreadState::Ready;
                scheduler::Scheduler::enqueue_to_cpu_run_queue(&*next);
            }
            // TERMINATED has precedence over KEEP_CURRENT (fix 02e74d3)
            if current_is_terminated {
                // Fall through to alternative search / idle — never KEEP_CURRENT
            } else if !current_is_blocked {
                // #346: `schedule_with(require_ring3=true)` can commit the idle
                // Kthread (a Ring-0 frame) as `next` before this recovery runs.
                // We are not switching to it after all, so undo the side effects
                // it applied beyond `state`: its idle fallback updated this CPU's
                // `KPRCB.current_thread/current_pid/idle` (schedule.rs). Leaving
                // that stale lets the next timer tick treat TID=1 (the BSP idle,
                // whose stack is the 4 KiB `IDLE_STACK`) as the running context
                // and store a Ring-3 frame pointer into its `rsp`; the idle then
                // reads as a bogus Ring-3 dispatch candidate (the canary check
                // itself now uses the idle's real size, #348). Restore the
                // scheduler and per-CPU identity to the thread we are actually
                // resuming.
                let (cur_ptr, cur_pid, old_ks_top) = scheduler
                    .resume_current_after_rejected_dispatch(tid)
                    .map(|(p, p_pid, ks)| (p, p_pid, ks))
                    .unwrap_or((core::ptr::null_mut(), pid, next_ks_top));
                if !cur_ptr.is_null() {
                    unsafe {
                        crate::arch::x64::cpu_local::sync_per_cpu_current(cur_ptr, cur_pid);
                    }
                }
                // schedule() may have installed the rejected candidate's root;
                // restore the root of the thread we are actually resuming.
                let cur_root = scheduler.address_space_root_for_pid(cur_pid);
                if cur_root != 0 {
                    crate::arch::x64::vmm::install_root(cur_root);
                }
                unsafe { crate::arch::x64::gdt::prepare_ring3_return(old_ks_top, tid, pid); }
                return current_rsp;
            }
            // Unified fallback for BLOCKED and TERMINATED: search Ring3 Ready, else idle.
            // This reuses the existing idle mechanism (no new idle design).
            {
                let this_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
                // #354: use the shared fallback selector, which enforces the
                // I-RUNREADY cross-CPU guard (`candidate_owned_elsewhere`) like
                // every other dispatch site. This path previously did its own
                // unguarded linear scan.
                if let Some(chosen_idx) = revert_fallback {
                    // Dequeue from its current CPU's run queue *before* re-homing,
                    // so the removal targets the queue it is actually on.
                    unsafe {
                        scheduler::Scheduler::remove_from_run_queue(scheduler.kthreads[chosen_idx].as_ref().unwrap());
                    }
                    let (chosen_tid, chosen_pid, chosen_rsp, chosen_ks_top, chosen_ks_size) = {
                        let k = scheduler.kthreads[chosen_idx].as_mut().unwrap();
                        k.cpu = this_cpu; // re-home: parity with the global scan
                        crate::scheduler::diag::run_ev(crate::scheduler::diag::RUN_SITE_RESCHED_CHOSEN, k);
                        k.state = ThreadState::Running;
                        // Manual dispatch path: grant a fresh slice, restore
                        // any aging boost, reset starvation ticks and arm CPU
                        // accounting exactly like schedule() does.
                        scheduler::Scheduler::account_dispatch(k);
                        (k.tid, k.pid, k.rsp, k.kernel_stack_top, k.kernel_stack_size)
                    };
                    scheduler.current_tid = chosen_tid;
                    scheduler::check_kernel_stack_canary_sized(chosen_ks_top, chosen_ks_size, chosen_pid, chosen_tid, chosen_rsp);
                    // Post-commit ownership detector (parity with schedule.rs).
                    unsafe {
                        let kptr = &**scheduler.kthreads[chosen_idx].as_ref().unwrap() as *const scheduler::Kthread;
                        scheduler::schedule::note_dispatch_owner_check(kptr, this_cpu);
                    }
                    unsafe { crate::arch::x64::gdt::prepare_ring3_return(chosen_ks_top, chosen_tid, chosen_pid); }
                    unsafe {
                        let kptr = &mut **scheduler.kthreads[chosen_idx].as_mut().unwrap() as *mut scheduler::Kthread;
                        crate::arch::x64::cpu_local::sync_per_cpu_current_site(
                            kptr, chosen_pid, crate::scheduler::diag::SITE_SET_RESCHED_CHOSEN);
                        crate::arch::x64::cpu_local::this_cpu_inc_context_switch_count();
                    }
                    unsafe {
                        let frame = (chosen_rsp + 15 * 8) as *const u64;
                        let rip = *frame.add(0);
                        let cs = *frame.add(1);
                        kdebug!(LogSubsys::Syscall,
                            "[SYSCALL_RESCHED] after (blocked/terminated) old_pid={} old_tid={} next_pid={} next_tid={} next_rsp=0x{:x} next_rip=0x{:x} next_cs=0x{:x}",
                            pid, tid, chosen_pid, chosen_tid, chosen_rsp, rip, cs);
                    }
                    {
                        let kptr = &**scheduler.kthreads[chosen_idx].as_ref().unwrap() as *const scheduler::Kthread;
                        audit_iretq(&scheduler, chosen_rsp, kptr, "resched_chosen");
                    }
                    let chosen_root = scheduler.address_space_root_for_pid(chosen_pid);
                    if chosen_root != 0 {
                        crate::arch::x64::vmm::install_root(chosen_root);
                    }
                    crate::trace_cswitch!(tid as u64, chosen_tid as u64);
                    unsafe {
                        let chosen_ptr = &**scheduler.kthreads[chosen_idx].as_ref().unwrap()
                            as *const scheduler::Kthread as *mut scheduler::Kthread;
                        crate::arch::x64::fpu::switch_threads(old_thread, chosen_ptr);
                    }
                    return chosen_rsp;
                } else {
                    // No Ring3 Ready — switch to *this CPU's* idle thread.
                    //
                    // #293 root-cause fix: only an idle Kthread that belongs to
                    // the current CPU may be selected. The previous code took
                    // the first `is_idle` in the global table, so two CPUs could
                    // adopt the same idle/0 and run on one kernel stack
                    // (STACK_OWNER_MISMATCH -> SMP4 fault). The invariant is
                    // `idle.k.cpu == this_cpu`; no cross-CPU idle is ever used.
                    let this_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
                    let mut idle_ptr: *mut scheduler::Kthread = core::ptr::null_mut();
                    for k_opt in scheduler.kthreads.iter_mut() {
                        if let Some(k) = k_opt {
                            if k.is_idle && k.cpu == this_cpu {
                                idle_ptr = &mut **k as *mut scheduler::Kthread;
                                break;
                            }
                        }
                    }
                    if !idle_ptr.is_null() {
                        unsafe {
                            let idle = &mut *idle_ptr;
                            scheduler::Scheduler::remove_from_run_queue(idle);
                            if idle.state != ThreadState::Terminated {
                                scheduler.current_tid = idle.tid;
                                crate::scheduler::diag::run_ev(crate::scheduler::diag::RUN_SITE_RESCHED_IDLE, idle);
                                idle.state = ThreadState::Running;
                                idle.time_slice_remaining = scheduler::IDLE_TIME_SLICE;
                                crate::arch::x64::cpu_local::sync_per_cpu_current_site(
                                    idle_ptr, (*idle_ptr).pid,
                                    crate::scheduler::diag::SITE_SET_RESCHED_IDLE_FALLBACK);
                                crate::arch::x64::cpu_local::this_cpu_inc_context_switch_count();
                                let kroot = crate::arch::x64::paging::kernel_pml4();
                                if kroot != 0 {
                                    crate::arch::x64::vmm::install_root(kroot);
                                }
                                audit_iretq(&scheduler, idle.rsp, idle_ptr, "resched_idle_fallback");
                                crate::arch::x64::fpu::switch_threads(old_thread, idle_ptr);
                                return idle.rsp;
                            }
                        }
                    }
                    if current_is_terminated {
                        panic!("[SYSCALL_RESCHED] Terminated tid={} has no Ring3 target and idle unavailable", tid);
                    } else {
                        panic!("[SYSCALL_RESCHED] Blocked tid={} has no Ring3 target and idle unavailable", tid);
                    }
                }
            }
        }

        // ── BUGCHECK: Pre-iretq diagnostic ──
        if next_ks_top == 0 {
            crate::serial_println!(
                "\n!!! BUGCHECK: kernel_stack_top=0 for next TID={} (would triple-fault) !!!\n\
                 old_tid={} next_pid={} next_rsp=0x{:x} next_rip=0x{:x} next_cs=0x{:x}",
                next_tid, tid, next_pid, next_rsp, next_rip, next_cs);
            panic!("BUGCHECK: next TID={} has kernel_stack_top=0", next_tid);
        }
        if next_rsp == 0 {
            crate::serial_println!(
                "\n!!! BUGCHECK: rsp=0 for next TID={} (would triple-fault) !!!\n\
                 old_tid={} next_pid={} next_ks_top=0x{:x} next_rip=0x{:x} next_cs=0x{:x}",
                next_tid, tid, next_pid, next_ks_top, next_rip, next_cs);
            panic!("BUGCHECK: next TID={} has rsp=0", next_tid);
        }
        if next_cs & 3 != 3 {
            crate::serial_println!(
                "\n!!! BUGCHECK: next TID={} has non-Ring3 CS=0x{:x} (would iretq to Ring 0) !!!",
                next_tid, next_cs);
            panic!("BUGCHECK: next TID={} CS is not Ring 3", next_tid);
        }
        // Validate that the iretq frame has correct segment selectors
        let (rrsp, rss) = unsafe {
            let frame = (next_rsp + 15 * 8) as *const u64;
            let rsp = *frame.add(3);
            let ss  = *frame.add(4);
            (rsp, ss)
        };
        if rss != 0x23 {
            crate::serial_println!(
                "\n!!! BUGCHECK: next TID={} has SS=0x{:x} (expected 0x23) !!!",
                next_tid, rss);
        }
        if crate::log::log_enabled(LogSubsys::Syscall, crate::log::LogLevel::Trace) {
            crate::serial_println!(
                "[RING3_SWITCH] tid={}→{} pid={} ks_top=0x{:x} rsp=0x{:x} rip=0x{:x} cs=0x{:x} ss=0x{:x} user_rsp=0x{:x}",
                tid, next_tid, next_pid, next_ks_top, next_rsp, next_rip, next_cs, rss, rrsp);
        }

        scheduler::check_kernel_stack_canary_sized(
            next_ks_top, unsafe { (*next).kernel_stack_size }, next_pid, next_tid, next_rsp);
        unsafe { crate::arch::x64::gdt::prepare_ring3_return(next_ks_top, next_tid, next_pid); }
        // Keep the per-CPU view in sync with Scheduler. Timer-driven
        // switches update KPRCB, but syscall-return switches previously
        // updated only `current_tid` and RSP0.
        unsafe {
            crate::arch::x64::cpu_local::this_cpu_set_current_thread_site(next, crate::scheduler::diag::SITE_SET_RESCHED_NEXT);
            crate::arch::x64::cpu_local::this_cpu_set_current_pid(next_pid);
            crate::arch::x64::cpu_local::this_cpu_inc_context_switch_count();
        }
        kdebug!(LogSubsys::Syscall,
            "[SYSCALL_RESCHED] after old_pid={} old_tid={} next_pid={} next_tid={} next_rsp=0x{:x} next_rip=0x{:x} next_cs=0x{:x} next_rflags=0x{:x}",
            pid, tid, next_pid, next_tid, next_rsp,
            next_rip, next_cs, next_rflags);
        if crate::log::log_enabled(LogSubsys::Syscall, crate::log::LogLevel::Trace) {
            crate::serial_println!(
                "[SYSCALL_RESCHED] after old_pid={} old_tid={} next_pid={} next_tid={} next_rsp=0x{:x} next_rip=0x{:x} next_cs=0x{:x}",
                pid, tid, next_pid, next_tid, next_rsp, next_rip, next_cs);
        }
        // Ensure the selected thread's root is installed even if the scheduler
        // path did not already do it (idempotent when CR3 already matches).
        let next_root = scheduler.address_space_root_for_pid(next_pid);
        if next_root != 0 {
            crate::arch::x64::vmm::install_root(next_root);
        }
        audit_iretq(&scheduler, next_rsp, next, "resched_next");
        crate::trace_cswitch!(tid as u64, unsafe { (*next).tid } as u64);
        // A syscall-return switch to another Ring-3 thread must save the
        // outgoing thread's FPU/SIMD state and restore the incoming thread's
        // state exactly like timer/exception context switches do.
        unsafe { crate::arch::x64::fpu::switch_threads(old_thread, next); }
        next_rsp
    })
}

