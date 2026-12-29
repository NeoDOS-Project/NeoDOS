//! Scheduler wake paths — extracted from mod.rs
use crate::scheduler::types::{ProcessState, ThreadState};
use crate::scheduler::Scheduler;

static FOREGROUND_CLEAR_HOOK: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

pub fn set_foreground_clear_hook(hook: fn(u32)) {
    FOREGROUND_CLEAR_HOOK.store(hook as usize, core::sync::atomic::Ordering::Release);
}

fn clear_foreground_hook(pid: u32) {
    let raw = FOREGROUND_CLEAR_HOOK.load(core::sync::atomic::Ordering::Acquire);
    if raw != 0 {
        let f: fn(u32) = unsafe { core::mem::transmute(raw) };
        f(pid);
    }
}

impl Scheduler {
    pub fn wake_waiters(&mut self, pid: u32) {
        // The foreground process is gone: Ctrl+C must no longer target it.
        // Called on both normal exit and termination. Input is wired via a
        // boot-registered hook (scheduler must not depend on input).
        clear_foreground_hook(pid);
        // A remote kill is not "exited" for waiters until the victim has left
        // every CPU and the reaper finalizes it (#945 D945-4). Normal exits set
        // thread_count=0 before notifying.
        // Completion is an explicit quiescent state published only after
        // teardown succeeded; thread_count==0 alone is NOT completion while
        // the exiting CPU still executes the termination path.
        let dead = self.find_eprocess(pid).is_none_or(|ep| {
            ep.state == ProcessState::Quiescent && !ep.kill_pending
        });
        if !dead {
            return;
        }
        // Legacy magic waitpid (0x8000_0000 | pid) — kept for compat, now u64
        let legacy_magic: u64 = (pid as u64) | 0x8000_0000;
        // KWait ChildExit magic — F-03 full-width
        let kwait_magic = crate::kwait::WaitReason::ChildExit { pid }.encode_magic();
        for k in self.kthreads.iter_mut().flatten() {
            if k.waiting_for == Some(legacy_magic) || k.waiting_for == Some(kwait_magic) {
                if matches!(k.state, ThreadState::Blocked { .. }) {
                    let magic = k.waiting_for.unwrap_or(kwait_magic);
                    k.waiting_for = None;
                    crate::kwait::clear_waiter_timeout(k, magic);
                    Self::make_thread_ready(k);
                    #[cfg(feature = "forensic")]
                    {
                        let cpu_target = k.cpu;
                        let cpu_current = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
                        let rq_target_len = unsafe { crate::arch::x64::cpu_local::cpu_run_queue_mut(cpu_target as usize).len() };
                        let rq_current_len = unsafe { crate::arch::x64::cpu_local::this_cpu_run_queue_mut().len() };
                        crate::serial_println!("[SMPSCHED] ENQUEUE pid={} tid={} cpu_target={} cpu_current={} rq_target_len={} rq_current_len={} equal={}", k.pid, k.tid, cpu_target, cpu_current, rq_target_len, rq_current_len, rq_target_len==rq_current_len);
                    }
                }
            }
        }
    }

    pub fn wake_blocked_on_magic(&mut self, magic: u64) {
        for k in self.kthreads.iter_mut().flatten() {
            if k.waiting_for == Some(magic) && matches!(k.state, ThreadState::Blocked { .. }) {
                k.waiting_for = None;
                k.wait_wake_magic.store(magic, core::sync::atomic::Ordering::Release);
                crate::kwait::clear_waiter_timeout(k, magic);
                Self::make_thread_ready(k);
            }
        }
    }

    /// Abort waiters blocked on `magic` because the underlying dispatcher
    /// object was destroyed. Unlike a normal wake, the synthetic return value
    /// is staged so `syscall_apply_wait_result` reports an error instead of a
    /// spurious success once the thread resumes.
    pub fn abort_blocked_on_magic(&mut self, magic: u64, result: u64) {
        for k in self.kthreads.iter_mut().flatten() {
            if k.waiting_for == Some(magic) && matches!(k.state, ThreadState::Blocked { .. }) {
                k.waiting_for = None;
                k.wait_wake_magic.store(0, core::sync::atomic::Ordering::Release);
                crate::kwait::cancel_deadline_for_gen(magic, k.tid, k.wait_generation);
                k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                k.wait_timeout_result.store(result, core::sync::atomic::Ordering::Release);
                Self::make_thread_ready(k);
            } else if k.state == ThreadState::Ready
                && k.wait_wake_magic.load(core::sync::atomic::Ordering::Acquire) == magic
            {
                // A deferred abort raced after the normal wake was popped but
                // before the woken thread returned to Ring 3: stage the error
                // so the return hook replaces the success result.
                k.wait_wake_magic.store(0, core::sync::atomic::Ordering::Release);
                k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                k.wait_timeout_result.store(result, core::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Abort blocked waiters for one exact Event ObId (leaving waiters on
    /// other Event objects of the same event_type untouched).
    pub fn abort_blocked_event_ob(&mut self, magic: u64, ob_id: u64, result: u64) -> bool {
        let mut matched = false;
        for k in self.kthreads.iter_mut().flatten() {
            if k.waiting_for == Some(magic)
                && matches!(k.state, ThreadState::Blocked { .. })
                && k.wait_event_ob.load(core::sync::atomic::Ordering::Acquire) == ob_id
            {
                matched = true;
                k.waiting_for = None;
                k.wait_event_ob.store(0, core::sync::atomic::Ordering::Release);
                crate::kwait::cancel_deadline_for_gen(magic, k.tid, k.wait_generation);
                k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                k.wait_timeout_result.store(result, core::sync::atomic::Ordering::Release);
                Self::make_thread_ready(k);
            }
        }
        matched
    }

    /// Abort a single waiter identified by TID (used for post-block Event
    /// object incarnation checks).
    pub fn abort_current_blocked(&mut self, tid: u32, result: u64) -> bool {
        for k in self.kthreads.iter_mut().flatten() {
            if k.tid == tid && matches!(k.state, ThreadState::Blocked { .. }) {
                let magic = k.waiting_for.unwrap_or(0);
                k.waiting_for = None;
                k.wait_event_ob.store(0, core::sync::atomic::Ordering::Release);
                if magic != 0 {
                    crate::kwait::cancel_deadline_for_gen(magic, k.tid, k.wait_generation);
                }
                k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                k.wait_timeout_result.store(result, core::sync::atomic::Ordering::Release);
                Self::make_thread_ready(k);
                return true;
            }
        }
        false
    }

    /// Abort blocked waiters whose dispatcher object no longer exists. This
    /// is the overflow recovery path: it does not depend on any queued magic,
    /// so even an obligation dropped by a full ring is delivered exactly once.
    fn reconcile_destroyed_waiters(&mut self) {
        for k in self.kthreads.iter_mut().flatten() {
            if !matches!(k.state, ThreadState::Blocked { .. }) {
                // A normal wake already made this waiter Ready, but it has not
                // returned to Ring 3 yet. If its target was destroyed and the
                // abort ring overflowed, stage the error on the Ready thread.
                if k.state == ThreadState::Ready {
                    let magic = k.wait_wake_magic.load(core::sync::atomic::Ordering::Acquire);
                    if magic != 0 {
                        if let Some(result) = crate::object::wait_target_abort_result(magic) {
                            if result != crate::scheduler::WAIT_RESULT_NONE {
                                k.wait_wake_magic.store(0, core::sync::atomic::Ordering::Release);
                                k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                                k.wait_timeout_result.store(result, core::sync::atomic::Ordering::Release);
                            }
                        }
                    }
                }
                continue;
            }
            let Some(magic) = k.waiting_for else { continue; };
            if let Some(crate::kwait::WaitReason::Event { .. }) =
                crate::kwait::WaitReason::decode_magic(magic)
            {
                let ob = k.wait_event_ob.load(core::sync::atomic::Ordering::Acquire);
                if ob != 0 && crate::object::ob_lookup(ob).is_none() {
                    k.waiting_for = None;
                    k.wait_event_ob.store(0, core::sync::atomic::Ordering::Release);
                    crate::kwait::cancel_deadline_for_gen(magic, k.tid, k.wait_generation);
                    k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                    k.wait_timeout_result.store(
                        crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND,
                        core::sync::atomic::Ordering::Release,
                    );
                    Self::make_thread_ready(k);
                    continue;
                }
            }
            let Some(result) = crate::object::wait_target_abort_result(magic) else { continue; };
            if result == crate::scheduler::WAIT_RESULT_NONE {
                k.waiting_for = None;
                crate::kwait::clear_waiter_timeout(k, magic);
                Self::make_thread_ready(k);
            } else {
                k.waiting_for = None;
                crate::kwait::cancel_deadline_for_gen(magic, k.tid, k.wait_generation);
                k.timed_out.store(true, core::sync::atomic::Ordering::Release);
                k.wait_timeout_result.store(result, core::sync::atomic::Ordering::Release);
                Self::make_thread_ready(k);
            }
        }
    }

    /// Conservative recovery for a normal socket wake dropped on ring
    /// saturation. Socket waits are level-triggered: a spurious wake makes the
    /// caller re-check readiness and wait again, while dropping the wake could
    /// strand it indefinitely. Only socket wait reasons are signalled here.
    fn reconcile_socket_normal_wakes(&mut self) {
        use crate::kwait::WaitReason;
        for k in self.kthreads.iter_mut().flatten() {
            if !matches!(k.state, ThreadState::Blocked { .. }) {
                continue;
            }
            let Some(magic) = k.waiting_for else { continue; };
            let Some(reason) = WaitReason::decode_magic(magic) else { continue; };
            if !matches!(
                reason,
                WaitReason::SocketRead { .. }
                    | WaitReason::SocketConnect { .. }
                    | WaitReason::SocketAccept { .. }
                    | WaitReason::SocketWrite { .. }
            ) {
                continue;
            }
            k.waiting_for = None;
            k.wait_wake_magic.store(magic, core::sync::atomic::Ordering::Release);
            crate::kwait::clear_waiter_timeout(k, magic);
            Self::make_thread_ready(k);
        }
    }

    /// Deliver all pending destroyed-object wait aborts and normal wake
    /// obligations. Must be called with the scheduler lock held.
    pub(crate) fn drain_deferred_wakes(&mut self) {
        loop {
            if let Some((ob, magic, result)) = crate::scheduler::pop_deferred_event_abort() {
                let _ = self.abort_blocked_event_ob(magic, ob, result);
                continue;
            }
            if crate::scheduler::take_deferred_event_abort_overflow() {
                self.reconcile_destroyed_waiters();
                continue;
            }
            let (next, overflow) = {
                let mut q = crate::scheduler::DEFERRED_WAKES.lock();
                let next = q.pop();
                let overflow = if next.is_none() {
                    q.take_overflow()
                } else {
                    (false, false)
                };
                (next, overflow)
            };
            if let Some(w) = next {
                if w.result == crate::scheduler::WAIT_RESULT_NONE {
                    self.wake_blocked_on_magic(w.magic);
                } else {
                    self.abort_blocked_on_magic(w.magic, w.result);
                }
                continue;
            }
            let (abort_overflow, normal_overflow) = overflow;
            if abort_overflow {
                self.reconcile_destroyed_waiters();
            }
            if normal_overflow {
                self.reconcile_socket_normal_wakes();
            }
            if abort_overflow || normal_overflow {
                continue;
            }
            break;
        }
    }

    // ── Priority ──

}
