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

    let reason = match obj.obj_type {
        crate::object::ObType::Process => {
            let pid = obj.native_id as u32;
            crate::kwait::WaitReason::ChildExit { pid }
        }
        crate::object::ObType::Pipe => {
            let pipe_id = obj.native_id as u8;
            if let Some(true) = crate::object::pipe::pipe_peek_read_ready(pipe_id) {
                return 0;
            }
            crate::kwait::WaitReason::PipeRead { pipe_id: pipe_id as u16 }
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
            if crate::object::semaphore::try_wait_semaphore(sem_id) {
                return 0;
            }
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
    // OB-046 fix: cleanup_terminated_process is now handled by handler_exit
    // via work queue. We only clean up here if the child died before we block.
    // The check-and-block must be atomic to avoid a race where the child exits
    // between the check and the block (leaving the parent blocked forever).
    if obj.obj_type == crate::object::ObType::Process {
        let pid = obj.native_id as u32;
        if pid > 0 {
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                    crate::serial_println!("[OB_WAIT] entry object_type={:?} native_id={} pid_param={}", obj.obj_type, obj.native_id, pid);
                    let already_dead = lock.find_eprocess(pid).is_none_or(|ep| ep.thread_count == 0);
                    crate::serial_println!("[OB_WAIT] pid={} already_dead={} thread_count={} found={}", pid, already_dead, lock.find_eprocess(pid).map(|ep| ep.thread_count).unwrap_or(999), lock.find_eprocess(pid).is_some());
                    if already_dead {
                    drop(lock);
                    crate::scheduler::cleanup_terminated_process(pid);
                } else {
                    // ObCreate leaves new processes Suspended until their
                    // inherited handles are installed. ObWait is the
                    // hand-off point: activate the child before blocking
                    // the parent, otherwise the child is never schedulable.
                    let activated = lock.activate_suspended_process(pid);
                    if activated {
                        crate::serial_println!(
                            "[OB_WAIT] activated child pid={} before blocking parent pid={}",
                            pid, lock.current_pid());
                    }
                    // NOTE: the foreground process is *not* inferred from the
                    // wait. `neoinit` also waits on `neoshell`, so doing so made
                    // Ctrl+C at a fresh prompt kill the shell. The interactive
                    // shell declares its foreground command explicitly with
                    // `ObSetInfoClass::SetForegroundProcess`.
                    // Atomically check-and-block: we hold the lock so the child
                    // cannot exit (modify thread_count) between check and block.
                    if let Some(k) = lock.current_kthread_mut() {
                        crate::kwait::prepare_waiter(
                            k,
                            timeout_result,
                            deadline,
                        );
                        if deadline != 0 {
                            crate::kwait::register_deadline(reason.encode_magic(), deadline);
                        }
                        crate::scheduler::Scheduler::remove_from_run_queue(k);
                        let magic = reason.encode_magic();
                        k.state = ThreadState::Blocked { waiting_for: magic };
                        k.waiting_for = Some(magic);
                    }
                    crate::syscall::set_need_resched();
                }
            });
            return 0;
        }
    }
    // Arm a finite timeout for ANY object wait (socket, event, pipe, ...), not
    // just sockets: an event wait without a deadline blocks forever, which
    // stalled the network applier's notification fallback (#364).
    // Arm the deadline inside `kwait_block_with_deadline`: registering it
    // before the block left an SMP window where deadline_tick could consume it
    // with no waiter (#920).
    let _armed = crate::kwait::kwait_block_with_deadline_status(
        reason,
        deadline,
        timeout_result,
    );
    0
}

// ═══════════════════════════════════════════════════════════════════════
// OB-066: ObDestroy — RAX=66
// ═══════════════════════════════════════════════════════════════════════

