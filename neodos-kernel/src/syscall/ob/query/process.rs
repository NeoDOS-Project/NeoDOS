//! Ob query — process / thread info classes.

use crate::object::types::ObInfoClass;
use crate::syscall::{err_to_u64, SyscallError, copy_to_user};
use crate::scheduler::ThreadState;
use crate::syscall::ob::types::{ObProcessInfo, ObThreadInfo, ObTokenInfo};

/// Aggregate a process's thread states into the documented `ObProcessInfo`
/// state encoding (0 Ready, 1 Running, 2 Blocked, 3 Terminated):
///   1 Running    — at least one thread Running on some CPU
///   0 Ready      — no Running thread, at least one Ready
///   2 Blocked    — live threads exist, all Blocked/Suspended/Terminated
///   3 Terminated — no live thread exists
pub(super) fn process_state_aggregate(any_live: bool, any_running: bool, any_ready: bool) -> u8 {
    if !any_live {
        3
    } else if any_running {
        1
    } else if any_ready {
        0
    } else {
        2
    }
}

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::Process as u32
        || info_class == ObInfoClass::Thread as u32
        || info_class == ObInfoClass::ProcessId as u32
        || info_class == ObInfoClass::ProcessArgs as u32
        || info_class == ObInfoClass::ProcessShutdownState as u32
        || info_class == ObInfoClass::TokenInfo as u32
}

/// Querying Process/Thread metadata requires a handle opened with READ and a
/// live DACL grant on the current descriptor (never trust cached rights).
fn authorize_thread_process_query(
    entry: &crate::handle::HandleEntry,
    obj: &crate::object::ObObject,
) -> Result<(), SyscallError> {
    let expected = match obj.obj_type {
        crate::object::ObType::Process | crate::object::ObType::Thread => obj.obj_type,
        _ => return Err(SyscallError::Inval),
    };
    if entry.object_id == 0 || obj.id != entry.object_id {
        return Err(SyscallError::Inval);
    }
    let _ = expected;
    if entry.access & crate::security::acl::ACCESS_READ == 0 {
        return Err(SyscallError::Acces);
    }
    let token = crate::security::current_token();
    if !crate::object::ob_check_access(
        entry.object_id,
        &token,
        crate::security::acl::ACCESS_READ,
    ) {
        return Err(SyscallError::Acces);
    }
    Ok(())
}

/// Dispatch the `process` info classes.
pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    match info_class {
        _ if info_class == ObInfoClass::Process as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Process {
                return err_to_u64(SyscallError::Inval);
            }
            if let Err(e) = authorize_thread_process_query(&entry, &obj) {
                return err_to_u64(e);
            }
            let pid = obj.native_id as u32;
            let pi = crate::hal::without_interrupts(|| {
                use crate::scheduler::ProcessState;
                let s = crate::scheduler::current_scheduler();
                let lock = s.lock();
                if let Some(ep) = lock.find_eprocess(pid) {
                    // Process lifecycle owns terminal/not-yet-runnable states;
                    // only active processes aggregate live thread states.
                    let lifecycle_state = match ep.state {
                        ProcessState::Initializing | ProcessState::Suspended => Some(2u8),
                        ProcessState::Terminating
                        | ProcessState::Quiescent
                        | ProcessState::Reclaimed => Some(3u8),
                        ProcessState::Runnable | ProcessState::Running => None,
                    };
                    let mut prio = 2u8;
                    let mut found_live = false;
                    let mut any_running = false;
                    let mut any_ready = false;
                    let mut any_thread = false;
                    for k in lock.kthreads.iter().flatten() {
                        if k.pid != pid {
                            continue;
                        }
                        if !any_thread {
                            prio = k.priority;
                            any_thread = true;
                        }
                        if k.state == ThreadState::Terminated {
                            continue;
                        }
                        found_live = true;
                        match k.state {
                            ThreadState::Running => any_running = true,
                            ThreadState::Ready => any_ready = true,
                            _ => {}
                        }
                    }
                    let state = lifecycle_state.unwrap_or_else(|| {
                        process_state_aggregate(found_live, any_running, any_ready)
                    });
                    ObProcessInfo {
                        pid,
                        parent_pid: ep.parent_pid,
                        priority: prio,
                        thread_count: ep.thread_count,
                        state,
                        padding: [0u8; 2],
                    }
                } else {
                    // Reclaimed/never-created: a stale Process handle must
                    // report Terminated (3), never Ready (0).
                    ObProcessInfo {
                        pid, parent_pid: 0, priority: 0,
                        thread_count: 0, state: 3, padding: [0u8; 2],
                    }
                }
            });
            let sz = core::mem::size_of::<ObProcessInfo>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let bytes = unsafe {
                core::slice::from_raw_parts(&pi as *const ObProcessInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::Thread as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Process
                && obj.obj_type != crate::object::ObType::Thread
            {
                return err_to_u64(SyscallError::Inval);
            }
            if let Err(e) = authorize_thread_process_query(&entry, &obj) {
                return err_to_u64(e);
            }
            let is_thread_obj = obj.obj_type == crate::object::ObType::Thread;
            let obj_native = obj.native_id as u32;
            let ti = crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let lock = s.lock();
                let mut found = ObThreadInfo {
                    tid: 0, pid: if is_thread_obj { 0 } else { obj_native },
                    state: 4 /* Terminated */, priority: 0, padding: [0u8; 2],
                };
                for k in lock.kthreads.iter().flatten() {
                    let matches = if is_thread_obj {
                        k.tid == obj_native
                    } else {
                        k.pid == obj_native
                    };
                    if !matches || k.state == ThreadState::Terminated {
                        continue;
                    }
                    found.tid = k.tid;
                    found.pid = k.pid;
                    found.state = k.state.to_u8();
                    found.priority = k.priority;
                    break;
                }
                found
            });
            let sz = core::mem::size_of::<ObThreadInfo>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let bytes = unsafe {
                core::slice::from_raw_parts(&ti as *const ObThreadInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::ProcessId as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 12 {
                return err_to_u64(SyscallError::Inval);
            }
            if buf_size < 4 { return err_to_u64(SyscallError::Inval); }
            let pid = crate::hal::without_interrupts(|| {
                crate::scheduler::current_scheduler().lock().current_pid()
            });
            let bytes = (pid as u32).to_le_bytes();
            if copy_to_user(buf_ptr, &bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            4u64
        }
        _ if info_class == ObInfoClass::ProcessArgs as u32 => {
            // Per-process args buffer: return current process's args (fix 1.2)
            // Usable via any valid handle, or via \Global\Info\Process handle.
            // This isolates concurrent pipeline args — kernel copies from 0x41F000
            // at spawn time into the child's Eprocess.args.
            let args = crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler().lock();
                if let Some(ep) = s.current_eprocess() {
                    ep.args
                } else {
                    [0u8; 256]
                }
            });
            let arg_len = args.iter().position(|&b| b == 0).unwrap_or(256);
            let copy_len = core::cmp::min(arg_len, buf_size.saturating_sub(1));
            if copy_len > 0 {
                if copy_to_user(buf_ptr, &args[..copy_len]).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
            }
            if buf_size > 0 {
                if copy_to_user(buf_ptr + copy_len as u64, &[0u8]).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
            }
            return arg_len as u64;
        }
        _ if info_class == ObInfoClass::TokenInfo as u32 => {
            let token = crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let lock = s.lock();
                lock.current_eprocess()
                    .map(|ep| ep.token.clone())
                    .unwrap_or(crate::security::DEFAULT_SYSTEM_TOKEN.clone())
            });
            let mut info = ObTokenInfo {
                sid_len: 0,
                group_count: 0,
                is_admin: token.is_admin_token() as u8,
                integrity: token.integrity_level.to_u8(),
                session_id: token.session_id,
                sid: [0u8; 40],
                groups: [[0u8; 40]; 8],
                group_lens: [0u8; 8],
            };
            info.sid_len = token.sid.write_binary(&mut info.sid) as u8;
            for (i, group) in token.groups.iter().take(8).enumerate() {
                info.group_lens[i] = group.write_binary(&mut info.groups[i]) as u8;
                info.group_count += 1;
            }
            let sz = core::mem::size_of::<ObTokenInfo>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }
            let raw = unsafe {
                core::slice::from_raw_parts(&info as *const ObTokenInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, raw).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::ProcessShutdownState as u32 => {
            // #358: report whether a graceful shutdown has been requested for
            // the calling process (which must be a registered service).
            // Returns 1 byte: 0 = normal execution, 1 = shutdown requested.
            if buf_size < 1 { return err_to_u64(SyscallError::Inval); }
            let pid = crate::hal::without_interrupts(|| {
                crate::scheduler::current_scheduler().lock().current_pid()
            });
            let requested = {
                let sm = crate::services::SERVICE_MANAGER.try_lock();
                match sm {
                    Some(sm) => sm
                        .find_by_pid(pid)
                        .map(|idx| sm.services[idx].shutdown_requested)
                        .unwrap_or(false),
                    // Contended: report "not requested" rather than blocking the
                    // service during a shutdown storm; it will re-query.
                    None => false,
                }
            };
            if copy_to_user(buf_ptr, &[requested as u8]).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            1u64
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
