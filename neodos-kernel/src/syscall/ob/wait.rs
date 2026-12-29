//! Ob wait — extracted from ob.rs
use alloc::string::{String, ToString};
use crate::scheduler::{self, ThreadState};
use crate::object::types::{ObInfoClass, ObSetInfoClass};
use crate::log::LogSubsys;
use crate::syscall::util::copy_from_user;
use crate::syscall::{current_handle_entry, copy_handle_entry_for_child, resolve_chdir_target, err_to_u64, ob_err_to_syscall, SyscallError};

pub fn handler_ob_wait(regs: crate::syscall::Registers) -> u64 {
    let handle_count = regs.rbx as usize;
    let handles_ptr = regs.rcx;
    let wait_type = regs.rdx as u32;
    let timeout_ms = regs.r8;

    if handle_count == 0 || handles_ptr == 0 {
        return err_to_u64(SyscallError::Inval);
    }
    if handle_count > 1 {
        return err_to_u64(SyscallError::NoSys);
    }
    // wait_type: 0 = default (read/connect/accept), 1 = reserved, 2 = writable.
    // Only sockets interpret it today; for every other object it is ignored.
    if wait_type > 2 {
        return err_to_u64(SyscallError::Inval);
    }

    // Fault-safe read of the single handle (NEODOS-04 / #634).
    let mut hbuf = [0u8; 8];
    if copy_from_user(&mut hbuf, handles_ptr).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    let fd = u64::from_ne_bytes(hbuf) as u8;
    let entry = current_handle_entry(fd);

    if entry.object_id == 0 {
        return err_to_u64(SyscallError::BadF);
    }

    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(o) => o,
        None => return err_to_u64(SyscallError::BadF),
    };
    // Process/Thread waits require a read-capable handle and a live DACL grant;
    // automatic process activation additionally requires ACCESS_WRITE below.
    if matches!(obj.obj_type, crate::object::ObType::Process | crate::object::ObType::Thread) {
        let token = crate::security::current_token();
        if entry.access & crate::security::acl::ACCESS_READ == 0
            || !crate::object::ob_check_access(
                entry.object_id,
                &token,
                crate::security::acl::ACCESS_READ,
            )
        {
            return err_to_u64(SyscallError::Acces);
        }
    }

    let reason = match obj.obj_type {
        crate::object::ObType::Process => {
            let pid = obj.native_id as u32;
            crate::kwait::WaitReason::ChildExit { pid }
        }
        crate::object::ObType::Pipe => {
            let pipe_id = obj.native_id as u16;
            let write_wait = wait_type == 2;
            if let Some(result) = crate::object::pipe::PIPE_MANAGER
                .wait_abort_result(pipe_id, write_wait)
            {
                return result;
            }
            if write_wait {
                // Write-intent wait: ready when space is free or the reader
                // closed (the subsequent write reports EPIPE).
                if let Some(true) = crate::object::pipe::pipe_peek_write_ready(pipe_id) {
                    return 0;
                }
                crate::kwait::WaitReason::PipeWrite { pipe_id }
            } else {
                if let Some(true) = crate::object::pipe::pipe_peek_read_ready(pipe_id) {
                    return 0;
                }
                crate::kwait::WaitReason::PipeRead { pipe_id }
            }
        }
        crate::object::ObType::Event => {
            let event_type = obj.native_id as u32;
            crate::kwait::WaitReason::Event { event_type }
        }
        crate::object::ObType::Timer => {
            let timer_id = obj.native_id as u32;
            crate::kwait::WaitReason::Timer { timer_id }
        }
        crate::object::ObType::Semaphore => {
            let sem_id = obj.native_id as u32;
            crate::kwait::WaitReason::Semaphore { sem_id }
        }
        crate::object::ObType::Thread => {
            let tid = obj.native_id as u32;
            crate::kwait::WaitReason::ThreadJoin { tid }
        }
        crate::object::ObType::Socket => {
            // Generic blocking waits for sockets: SocketConnect (in-progress
            // handshake), SocketAccept (listener), SocketRead (data) and, with
            // wait_type 2, SocketWrite (TCP send-buffer space).
            let socket_id = obj.native_id as u32;
            let decision = if wait_type == 2 {
                crate::net::socket::socket_write_wait_reason(socket_id)
            } else {
                crate::net::socket::socket_wait_reason(socket_id)
            };
            match decision {
                Ok(None) => return 0,
                Ok(Some(reason)) => reason,
                Err(()) => return err_to_u64(SyscallError::BadF),
            }
        }
        _ => return err_to_u64(SyscallError::NoSys),
    };
    // Arm a finite timeout for ANY object wait (socket, event, pipe, ...), not
    // just sockets: an event wait without a deadline blocks forever, which
    // stalled the network applier's notification fallback (#364).
    // Arm the deadline inside KWait: registering it before the block left an
    // SMP window where deadline_tick could consume it with no waiter (#920).
    let deadline = if timeout_ms > 0 {
        crate::net::tcp::tcp_deadline_from_ms(timeout_ms)
    } else {
        0
    };
    // A timed-out wait must report a distinct status, not a spurious success.
    let timeout_result = err_to_u64(SyscallError::Timeout);
    let magic = reason.encode_magic();

    // Timers use an atomic consumable-signal check-and-block under
    // SCHEDULER -> TIMER_MANAGER so an expiry before registration or between
    // readiness check and block is never lost.
    if obj.obj_type == crate::object::ObType::Timer {
        let timer_id = obj.native_id as u32;
        return match crate::object::timer::wait_timer_atomic(
            timer_id, deadline, timeout_result,
        ) {
            crate::object::timer::TimerWaitOutcome::Acquired
            | crate::object::timer::TimerWaitOutcome::Blocked => 0,
            crate::object::timer::TimerWaitOutcome::Missing =>
                err_to_u64(SyscallError::BadF),
            crate::object::timer::TimerWaitOutcome::DeadlineTableFull =>
                err_to_u64(SyscallError::NoMem),
        };
    }

    // Semaphores use an atomic check-and-block path under the scheduler lock
    // (canonical SCHEDULER -> SEMAPHORE_MANAGER order) so a release/waiter
    // registration race can never lose a permit or satisfy two waiters.
    if obj.obj_type == crate::object::ObType::Semaphore {
        let sem_id = obj.native_id as u32;
        return match crate::object::semaphore::wait_semaphore_atomic(
            sem_id, deadline, timeout_result,
        ) {
            crate::object::semaphore::SemaphoreWaitOutcome::Acquired
            | crate::object::semaphore::SemaphoreWaitOutcome::Blocked => 0,
            crate::object::semaphore::SemaphoreWaitOutcome::Missing =>
                err_to_u64(SyscallError::BadF),
            crate::object::semaphore::SemaphoreWaitOutcome::DeadlineTableFull =>
                err_to_u64(SyscallError::NoMem),
        };
    }

    // Process and Thread waits need an atomic check-and-block so an object
    // that becomes signaled (or is already terminated) between the readiness
    // check and the block can never leave the waiter sleeping forever.
    if obj.obj_type == crate::object::ObType::Process {
        let pid = obj.native_id as u32;
        if pid == 0 {
            return err_to_u64(SyscallError::Inval);
        }
        let token = crate::security::current_token();
        let may_activate = entry.access & crate::security::acl::ACCESS_WRITE
            == crate::security::acl::ACCESS_WRITE
            && crate::object::ob_check_access(
                entry.object_id,
                &token,
                crate::security::acl::ACCESS_WRITE,
            );
        let mut wait_err: Option<SyscallError> = None;
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let phase = lock.find_eprocess(pid).map(|ep| ep.state);
            // Completion requires explicit quiescence (state Quiescent or a
            // reclaimed/missing EPROCESS), never thread_count==0 alone.
            let dead = lock
                .find_eprocess(pid)
                .is_none_or(|ep| ep.state == crate::scheduler::ProcessState::Quiescent);
            if dead {
                drop(lock);
                crate::scheduler::cleanup_terminated_process(pid);
                return;
            }
            match phase {
                // A half-initialized process must never be waited on/activated.
                Some(crate::scheduler::ProcessState::Initializing) => {
                    wait_err = Some(SyscallError::Inval);
                    return;
                }
                // Automatic hand-off through ObWait is an activation: require
                // write access and a live DACL grant. Read-only waiters may
                // still wait once the creator has activated it.
                Some(crate::scheduler::ProcessState::Suspended) if !may_activate => {
                    wait_err = Some(SyscallError::Acces);
                    return;
                }
                _ => {}
            }
            // Reserve the finite deadline BEFORE activating the child so a full
            // deadline table cannot leave a side-effect activation followed by
            // an error return. `prepare_waiter` bumps the generation and clears
            // stale deadline state; cancel it again on activation failure.
            let mut armed: Option<(u32, u64)> = None;
            if let Some(k) = lock.current_kthread_mut() {
                if k.state != ThreadState::Terminated {
                    let generation = crate::kwait::prepare_waiter(k, timeout_result, deadline);
                    if !crate::kwait::arm_waiter_deadline_gen(
                        magic, k.tid, generation, deadline,
                    ) {
                        wait_err = Some(SyscallError::NoMem);
                        return;
                    }
                    armed = Some((k.tid, generation));
                }
            }
            if phase == Some(crate::scheduler::ProcessState::Suspended) {
                let outcome = lock.process_activation_outcome(pid);
                if outcome == crate::scheduler::lifecycle::ProcessActivationOutcome::NotReady {
                    if let Some((tid, generation)) = armed {
                        crate::kwait::cancel_deadline_for_gen(magic, tid, generation);
                    }
                    wait_err = Some(SyscallError::Inval);
                    return;
                }
                if outcome == crate::scheduler::lifecycle::ProcessActivationOutcome::Activated {
                    kdebug!(LogSubsys::Object, "activated child pid={} before blocking parent pid={}",
                        pid, lock.current_pid());
                }
            }
            // NOTE: the foreground process is *not* inferred from the wait.
            // `neoinit` also waits on `neoshell`, so doing so made Ctrl+C at a
            // fresh prompt kill the shell. The interactive shell declares its
            // foreground command explicitly with
            // `ObSetInfoClass::SetForegroundProcess`.
            // Atomically check-and-block: we hold the lock so the child cannot
            // exit (modify thread_count) between check and block.
            if let Some(k) = lock.current_kthread_mut() {
                if k.state != ThreadState::Terminated {
                    crate::scheduler::Scheduler::remove_from_run_queue(k);
                    k.state = ThreadState::Blocked { waiting_for: magic };
                    k.waiting_for = Some(magic);
                }
            }
            crate::syscall::set_need_resched();
        });
        if let Some(e) = wait_err {
            return err_to_u64(e);
        }
        return 0;
    }

    if obj.obj_type == crate::object::ObType::Thread {
        let tid = obj.native_id as u32;
        let mut wait_err: Option<SyscallError> = None;
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            // A join completes only once the thread is truly quiescent (slot
            // removed, or Terminated + execution_stopped confirmed by the
            // reaper). A remote `Terminated` thread may still be executing on
            // another CPU; never signal its joiner prematurely.
            let already_dead = lock.find_kthread(tid).is_none_or(|k| {
                k.state == ThreadState::Terminated && k.execution_stopped
            });
            if already_dead {
                return;
            }
            if let Some(k) = lock.current_kthread_mut() {
                if k.state != ThreadState::Terminated {
                    let generation = crate::kwait::prepare_waiter(k, timeout_result, deadline);
                    if !crate::kwait::arm_waiter_deadline_gen(
                        magic, k.tid, generation, deadline,
                    ) {
                        wait_err = Some(SyscallError::NoMem);
                        return;
                    }
                    crate::scheduler::Scheduler::remove_from_run_queue(k);
                    k.state = ThreadState::Blocked { waiting_for: magic };
                    k.waiting_for = Some(magic);
                }
            }
            crate::syscall::set_need_resched();
        });
        if let Some(e) = wait_err {
            return err_to_u64(e);
        }
        return 0;
    }

    // Arm a finite timeout for ANY object wait (socket, event, pipe, ...), not
    // just sockets: an event wait without a deadline blocks forever, which
    // stalled the network applier's notification fallback (#364).
    // Arm the deadline inside `kwait_block_with_deadline`: registering it
    // before the block left an SMP window where deadline_tick could consume it
    // with no waiter (#920).
    let event_cfg_gen = match reason {
        crate::kwait::WaitReason::Event { event_type }
            if event_type == crate::eventbus::EVENT_NET_CONFIG_CHANGED =>
        {
            Some(crate::net::config_changed_gen())
        }
        _ => None,
    };
    if obj.obj_type == crate::object::ObType::Event {
        crate::scheduler::bind_current_event_wait(obj.id as u64);
    }
    let block_outcome = crate::kwait::kwait_block_with_deadline_status(
        reason,
        deadline,
        timeout_result,
    );
    match block_outcome {
        crate::kwait::KwaitBlockOutcome::DeadlineTableFull => {
            crate::scheduler::clear_current_event_wait();
            return err_to_u64(SyscallError::NoMem);
        }
        outcome if !outcome.is_blocked() => {
            crate::scheduler::clear_current_event_wait();
        }
        _ => {}
    }
    // Pipe waits are check-then-block: a concurrent read/write/close between
    // the readiness peek above and publishing Blocked could otherwise lose
    // its wakeup. Re-check after blocking and self-wake when ready.
    match reason {
        crate::kwait::WaitReason::PipeRead { pipe_id } => {
            if let Some(result) =
                crate::object::pipe::PIPE_MANAGER.wait_abort_result(pipe_id, false)
            {
                crate::scheduler::abort_or_defer_wait(reason.encode_magic(), result);
            } else if matches!(crate::object::pipe::pipe_peek_read_ready(pipe_id), Some(true)) {
                crate::kwait::kwait_wake(&reason);
            }
        }
        crate::kwait::WaitReason::PipeWrite { pipe_id } => {
            if let Some(result) =
                crate::object::pipe::PIPE_MANAGER.wait_abort_result(pipe_id, true)
            {
                crate::scheduler::abort_or_defer_wait(reason.encode_magic(), result);
            } else if matches!(crate::object::pipe::pipe_peek_write_ready(pipe_id), Some(true)) {
                crate::kwait::kwait_wake(&reason);
            }
        }
        crate::kwait::WaitReason::Event { event_type } => {
            // Destroying and recreating an Event of the same type must not let
            // this waiter (bound to the old Ob incarnation) survive the ABA;
            // abort only this waiter (not other Event objects of same type).
            if crate::object::ob_lookup(obj.id).is_none() {
                crate::scheduler::abort_current_waiter(
                    crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND,
                );
            } else if let Some(result) =
                crate::object::wait_target_abort_result(reason.encode_magic())
            {
                crate::scheduler::abort_current_waiter(result);
            } else if event_type == crate::eventbus::EVENT_NET_CONFIG_CHANGED
                && event_cfg_gen.is_some_and(|g| crate::net::config_changed_gen() != g)
            {
                crate::kwait::kwait_wake(&reason);
            }
        }
        crate::kwait::WaitReason::SocketRead { socket_id }
        | crate::kwait::WaitReason::SocketConnect { socket_id }
        | crate::kwait::WaitReason::SocketAccept { socket_id } => {
            // Same check-then-block race as pipes: if readiness arrived,
            // the wait reason changed (Connect -> Read), or the socket was
            // closed/freed between the probe and publishing Blocked, self-wake.
            let write_intent = wait_type == 2 && reason == crate::kwait::WaitReason::SocketConnect { socket_id };
            if crate::net::socket::socket_wait_needs_self_wake(
                socket_id, write_intent, reason,
            ) {
                if let Some(result) = crate::object::wait_target_abort_result(
                    reason.encode_magic(),
                ) {
                    crate::scheduler::abort_or_defer_wait(
                        reason.encode_magic(), result,
                    );
                } else {
                    crate::kwait::kwait_wake(&reason);
                }
            }
        }
        crate::kwait::WaitReason::SocketWrite { socket_id } => {
            if crate::net::socket::socket_wait_needs_self_wake(socket_id, true, reason) {
                if let Some(result) = crate::object::wait_target_abort_result(
                    reason.encode_magic(),
                ) {
                    crate::scheduler::abort_or_defer_wait(
                        reason.encode_magic(), result,
                    );
                } else {
                    crate::kwait::kwait_wake(&reason);
                }
            }
        }
        _ => {}
    }
    0
}

// ═══════════════════════════════════════════════════════════════════════
// OB-066: ObDestroy — RAX=66
// ═══════════════════════════════════════════════════════════════════════



// ═══════════════════════════════════════════════════════════════════════
// Tests — #1138 wait semantics
// ═══════════════════════════════════════════════════════════════════════

pub fn register_ob_wait_tests() {
    use crate::object::{ob_create_object, ob_destroy_object, ObType};
    use crate::handle::HandleEntry;
    use crate::syscall::{Registers, err_to_u64, SyscallError};
    use crate::{test_case, test_eq, test_true};

    const TEST_FD: u8 = 15;

    /// Install a temporary user root with one page at USER_BASE, a temporary
    /// handle at TEST_FD, and the 8-byte handle array at USER_BASE.
    fn with_wait_fixture<R>(
        entry: HandleEntry,
        fd_value: u8,
        f: impl FnOnce(u64) -> R,
    ) -> R {
        use crate::arch::x64::{paging, vmm};
        let root = paging::create_address_space().expect("create test root");
        paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
            .expect("map test page");
        let (saved_root, saved_handle) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved_root = (
                ep.address_space.root,
                ep.user_slot,
                ep.heap_base,
                ep.heap_break,
            );
            ep.address_space.root = root;
            ep.user_slot = Some(0);
            ep.heap_base = 0;
            ep.heap_break = 0;
            let saved_handle = ep.handle_table.get(TEST_FD);
            ep.handle_table.set(TEST_FD, entry);
            (saved_root, saved_handle)
        });
        vmm::install_root(root);
        let _ = crate::syscall::copy_to_user(paging::USER_BASE, &[fd_value]);
        let r = f(paging::USER_BASE);
        vmm::install_root(paging::kernel_pml4());
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.handle_table.set(TEST_FD, saved_handle);
                ep.address_space.root = saved_root.0;
                ep.user_slot = saved_root.1;
                ep.heap_base = saved_root.2;
                ep.heap_break = saved_root.3;
            }
        });
        assert!(paging::destroy_address_space(root));
        r
    }

    fn restore_boot_thread(orig: (crate::scheduler::ThreadState, Option<u64>)) {
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(k) = lock.find_kthread_mut(0) {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = orig.0;
                k.waiting_for = orig.1;
                k.timed_out.store(false, core::sync::atomic::Ordering::Relaxed);
                k.wait_timeout_result.store(
                    crate::scheduler::WAIT_RESULT_NONE,
                    core::sync::atomic::Ordering::Relaxed,
                );
            }
        });
    }

    fn boot_thread_state() -> (crate::scheduler::ThreadState, Option<u64>) {
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            let k = lock.find_kthread(0).expect("boot kthread");
            (k.state, k.waiting_for)
        })
    }

    test_case!("ob_wait_rejects_invalid_args", {
        let regs = |count, ptr, ty| Registers::new(45, count, ptr, ty, 0, 0);
        test_eq!(handler_ob_wait(regs(0, 1, 0)), err_to_u64(SyscallError::Inval));
        test_eq!(handler_ob_wait(regs(1, 0, 0)), err_to_u64(SyscallError::Inval));
        test_eq!(handler_ob_wait(regs(2, 1, 0)), err_to_u64(SyscallError::NoSys));
        test_eq!(handler_ob_wait(regs(1, 1, 3)), err_to_u64(SyscallError::Inval));
        // Non-null but unmapped user pointer: fault-safe read fails.
        test_eq!(handler_ob_wait(regs(1, 0x1000, 0)), err_to_u64(SyscallError::Fault));
    });

    test_case!("ob_wait_closed_handle_is_ebadf", {
        let r = with_wait_fixture(HandleEntry::closed(), TEST_FD, |ptr| {
            handler_ob_wait(Registers::new(45, 1, ptr, 0, 0, 0))
        });
        test_eq!(r, err_to_u64(SyscallError::BadF));
    });

    test_case!("ob_wait_invalid_object_handle_is_ebadf", {
        let r = with_wait_fixture(
            HandleEntry::ob_object(0x00FF_FFF0, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 0, 0)),
        );
        test_eq!(r, err_to_u64(SyscallError::BadF));
    });

    test_case!("ob_wait_process_already_exited_returns_immediately", {
        let id = ob_create_object(ObType::Process, "wait_exited", 0xFFFF_FE01, 0, None).unwrap();
        let r = with_wait_fixture(
            HandleEntry::ob_object(id, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 0, 0)),
        );
        test_eq!(r, 0);
        // An already-dead process must not publish the caller as Blocked.
        let (state, _) = boot_thread_state();
        test_eq!(state, crate::scheduler::ThreadState::Running);
        let _ = ob_destroy_object(id);
    });

    test_case!("ob_wait_thread_already_terminated_returns_immediately", {
        let id = ob_create_object(ObType::Thread, "wait_dead_thread", 0xFFFF_FE02, 0, None).unwrap();
        let r = with_wait_fixture(
            HandleEntry::ob_object(id, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 0, 0)),
        );
        test_eq!(r, 0);
        let (state, _) = boot_thread_state();
        test_eq!(state, crate::scheduler::ThreadState::Running);
        let _ = ob_destroy_object(id);
    });

    test_case!("ob_wait_thread_waits_until_execution_stopped", {
        use crate::scheduler::ThreadState;
        let target = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let tid = lock.kthreads.iter().flatten()
                .find(|k| k.tid != crate::scheduler::BOOT_TID)
                .map(|k| k.tid)?;
            let k = lock.find_kthread_mut(tid)?;
            let saved = (k.state, k.execution_stopped);
            k.state = ThreadState::Terminated;
            k.execution_stopped = false;
            Some((tid, saved))
        });
        if let Some((tid, saved)) = target {
            let orig_boot = boot_thread_state();
            let id = ob_create_object(ObType::Thread, "wait_quiesce_thread", tid as u64, 0, None).unwrap();
            let r = with_wait_fixture(
                HandleEntry::ob_object(id, 1),
                TEST_FD,
                |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 50, 0)),
            );
            test_eq!(r, 0);
            let (state, waiting) = boot_thread_state();
            let magic = crate::kwait::WaitReason::ThreadJoin { tid }.encode_magic();
            test_eq!(state, ThreadState::Blocked { waiting_for: magic });
            test_eq!(waiting, Some(magic));
            // Mark quiescence and wake: the join can now complete.
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(k) = lock.find_kthread_mut(tid) {
                    k.execution_stopped = true;
                }
            });
            crate::scheduler::wake_thread_joiner(tid);
            let (state2, waiting2) = boot_thread_state();
            test_true!(state2 == ThreadState::Ready || state2 == ThreadState::Running);
            test_eq!(waiting2, None);
            restore_boot_thread(orig_boot);
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(k) = lock.find_kthread_mut(tid) {
                    k.state = saved.0;
                    k.execution_stopped = saved.1;
                }
            });
            let _ = ob_destroy_object(id);
        }
    });

    test_case!("ob_wait_timeout_arms_deadline_and_reports_timeout", {
        use crate::kwait::{self, WaitReason, pending_deadlines};
        let orig = boot_thread_state();
        let id = ob_create_object(ObType::Event, "wait_timeout_evt", 0x5151, 0, None).unwrap();
        let before = pending_deadlines();
        let r = with_wait_fixture(
            HandleEntry::ob_object(id, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 50, 0)),
        );
        test_eq!(r, 0);
        let magic = WaitReason::Event { event_type: 0x5151 }.encode_magic();
        let (state, waiting) = boot_thread_state();
        test_eq!(state, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(waiting, Some(magic));
        test_eq!(pending_deadlines(), before + 1);
        // Expire the armed deadline and verify the staged -ETIMEDOUT result.
        let far = crate::hal::rdtsc().saturating_add(1_000_000_000_000_000);
        test_true!(kwait::deadline_tick(far) >= 1);
        test_eq!(pending_deadlines(), before);
        let (timed_out, staged, state_after) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            let k = lock.find_kthread(0).unwrap();
            (
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
                k.state,
            )
        });
        test_true!(timed_out);
        test_eq!(staged, err_to_u64(SyscallError::Timeout));
        test_eq!(state_after, crate::scheduler::ThreadState::Ready);
        kwait::cancel_deadline(magic);
        restore_boot_thread(orig);
        let _ = ob_destroy_object(id);
    });

    test_case!("ob_wait_event_destroyed_aborts_waiter", {
        use crate::kwait::WaitReason;
        let orig = boot_thread_state();
        let id = ob_create_object(ObType::Event, "destroy_wait_evt", 0x6161, 0, None).unwrap();
        let r = with_wait_fixture(
            HandleEntry::ob_object(id, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 0, 0)),
        );
        test_eq!(r, 0);
        let magic = WaitReason::Event { event_type: 0x6161 }.encode_magic();
        // Destroy the event object: the blocked waiter must be aborted with
        // the staged NOT_FOUND result instead of staying blocked forever.
        let _ = ob_destroy_object(id);
        let (state, stored, timed_out, staged) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            let k = lock.find_kthread(0).unwrap();
            (
                k.state,
                k.waiting_for,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
            )
        });
        test_true!(matches!(state, crate::scheduler::ThreadState::Ready
            | crate::scheduler::ThreadState::Running));
        test_eq!(stored, None);
        test_true!(timed_out);
        test_eq!(staged, crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);
        test_eq!(
            crate::object::wait_target_abort_result(magic),
            Some(crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND)
        );
        // Creating a fresh Event of the same type makes the wait key live again.
        let id2 = ob_create_object(ObType::Event, "destroy_wait_evt2", 0x6161, 0, None).unwrap();
        test_eq!(crate::object::wait_target_abort_result(magic), None);
        restore_boot_thread(orig);
        let _ = ob_destroy_object(id2);
    });

    test_case!("ob_wait_process_wake_after_block_clears_deadline", {
        use crate::kwait::{WaitReason, pending_deadlines};
        let orig = boot_thread_state();
        let pid = 0xFFFF_FE03u32;
        let slot = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let slot = lock.alloc_eprocess_slot().unwrap();
            let mut ep = crate::scheduler::Eprocess::new_kernel(pid);
            ep.thread_count = 1;
            lock.put_eprocess(slot, ep);
            slot
        });
        let id = ob_create_object(ObType::Process, "wait_live", pid as u64, 0, None).unwrap();
        let before = pending_deadlines();
        let r = with_wait_fixture(
            HandleEntry::ob_object(id, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 1000, 0)),
        );
        test_eq!(r, 0);
        let magic = WaitReason::ChildExit { pid }.encode_magic();
        let (state, _) = boot_thread_state();
        test_eq!(state, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(pending_deadlines(), before + 1);
        // Simulate child exit: real wake must clear timed_out and the deadline.
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(pid) {
                ep.thread_count = 0;
                ep.state = crate::scheduler::ProcessState::Quiescent;
            }
            lock.wake_waiters(pid);
        });
        let (state_after, waiting_after, timed_out) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            let k = lock.find_kthread(0).unwrap();
            (
                k.state,
                k.waiting_for,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
            )
        });
        test_eq!(state_after, crate::scheduler::ThreadState::Ready);
        test_eq!(waiting_after, None);
        test_true!(!timed_out);
        test_eq!(pending_deadlines(), before);
        restore_boot_thread(orig);
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            lock.clear_eprocess_slot(slot);
        });
        let _ = ob_destroy_object(id);
    });

    test_case!("ob_wait_thread_join_wake_after_block_clears_deadline", {
        use crate::kwait::{WaitReason, pending_deadlines};
        let orig = boot_thread_state();
        let tid = 0u32; // boot thread exists and is live for the pre-check
        let id = ob_create_object(ObType::Thread, "wait_live_thread", tid as u64, 0, None).unwrap();
        let before = pending_deadlines();
        let r = with_wait_fixture(
            HandleEntry::ob_object(id, 1),
            TEST_FD,
            |ptr| handler_ob_wait(Registers::new(45, 1, ptr, 0, 1000, 0)),
        );
        test_eq!(r, 0);
        let magic = WaitReason::ThreadJoin { tid }.encode_magic();
        let (state, _) = boot_thread_state();
        test_eq!(state, crate::scheduler::ThreadState::Blocked { waiting_for: magic });
        test_eq!(pending_deadlines(), before + 1);
        crate::scheduler::wake_thread_joiner(tid);
        let (state_after, waiting_after, timed_out) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            let k = lock.find_kthread(0).unwrap();
            (
                k.state,
                k.waiting_for,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
            )
        });
        test_eq!(state_after, crate::scheduler::ThreadState::Ready);
        test_eq!(waiting_after, None);
        test_true!(!timed_out);
        test_eq!(pending_deadlines(), before);
        restore_boot_thread(orig);
        let _ = ob_destroy_object(id);
    });
}
