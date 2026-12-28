//! Ob create — process and thread objects.

use crate::syscall::{err_to_u64, SyscallError, copy_from_user};
use crate::scheduler;
use crate::syscall::copy_handle_entry_for_child;

pub(super) fn handles(obj_type: crate::object::ObType) -> bool {
    obj_type == crate::object::ObType::Process
        || obj_type == crate::object::ObType::Thread
}


const CHILD_ARGS_ADDR: u64 = 0x41F000;
const CHILD_ARGS_LEN: usize = 256;

/// Copy the parent's argv page atomically before creating any process state.
/// Returns `Err(())` (mapped to EFAULT) if the page is not valid user memory
/// or the bounded lock-friendly retry still cannot copy it. A failed copy must
/// never produce a child with zeroed args.
fn read_child_args() -> Result<[u8; CHILD_ARGS_LEN], ()> {
    let mut args_buf = [0u8; CHILD_ARGS_LEN];
    if CHILD_ARGS_ADDR < crate::arch::x64::paging::USER_BASE
        || CHILD_ARGS_ADDR.saturating_add(CHILD_ARGS_LEN as u64)
            > crate::arch::x64::paging::USER_LIMIT
    {
        return Err(());
    }
    // copy_from_user can report EFAULT under heavy SMP lock contention even
    // though the parent page is valid; retry briefly, then fail the syscall
    // instead of silently spawning with empty args.
    for _ in 0..32 {
        if copy_from_user(&mut args_buf, CHILD_ARGS_ADDR).is_ok() {
            return Ok(args_buf);
        }
        core::hint::spin_loop();
    }
    Err(())
}

/// Resolve and duplicate the parent's three standard-stream handles for the
/// child. Explicit descriptor numbers (anything other than `0xFF`) must be
/// open and point at a live object; `0xFF` inherits the parent's 0/1/2 entry
/// (including a closed entry). Each duplicated entry owns its own pipe/Ob
/// references; on later failure the caller must close it.
fn duplicate_child_stdio(
    stdin_fd: u8,
    stdout_fd: u8,
    stderr_fd: u8,
) -> Result<[crate::handle::HandleEntry; 3], SyscallError> {
    let mut out = [
        crate::handle::HandleEntry::closed(),
        crate::handle::HandleEntry::closed(),
        crate::handle::HandleEntry::closed(),
    ];
    let result = crate::hal::without_interrupts(|| -> Result<(), SyscallError> {
        let s = scheduler::current_scheduler();
        let lock = s.lock();
        let ep = lock.current_eprocess().ok_or(SyscallError::Io)?;
        let mut slots = 0usize;
        for (requested, inherit_fd) in [(stdin_fd, 0u8), (stdout_fd, 1u8), (stderr_fd, 2u8)] {
            let fd = if requested != 0xFF { requested } else { inherit_fd };
            let entry = ep.handle_table.get(fd);
            if requested != 0xFF && (!entry.is_open() || !entry.is_open_and_valid()) {
                // Close any entries duplicated before this failure outside the
                // scheduler lock (see below).
                break;
            }
            out[slots] = copy_handle_entry_for_child(&entry);
            slots += 1;
        }
        if slots < 3 {
            return Err(SyscallError::BadF);
        }
        Ok(())
    });
    if result.is_err() {
        close_stdio_entries(&mut out);
    }
    result.map(|()| out)
}

fn close_stdio_entries(entries: &mut [crate::handle::HandleEntry; 3]) {
    for entry in entries.iter_mut() {
        if entry.is_open() {
            entry.close();
        }
    }
}

/// Tear down a child created by ObCreate that never became visible or ran.
/// Suspended children own no user-visible handles yet (or only the private
/// stdio copied during creation); `kill_pid` frees the EPROCESS, its address
/// space, kernel stack, process Ob objects and any attached handles.
fn abort_suspended_child(pid: u32) {
    crate::hal::without_interrupts(|| {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if lock.find_eprocess(pid).is_some() && lock.kill_pid(pid) {
            lock.wake_waiters(pid);
        }
    });
}

/// Dispatch the `process` object kinds.
pub(super) fn dispatch(
    obj_type: crate::object::ObType,
    path_str: &str,
    _fds_out: u64,
    attrs: u64,
) -> u64 {
    match obj_type {
        crate::object::ObType::Process => {
            crate::serial_println!("[OB] handler_ob_create Process: path='{}'", path_str);

            let stdin_fd = (attrs & 0xFF) as u8;
            let stdout_fd = ((attrs >> 8) & 0xFF) as u8;
            let stderr_fd = ((attrs >> 16) & 0xFF) as u8;

            // Optional identity override for the child:
            //   bit 32 — default unprivileged account (NeoInit -> shell);
            //   bit 33 — the active session passed in bits 40..47 (login UI).
            // NeoInit's path is admin/SYSTEM only; the session path is gated by
            // possession of the session handle, which only the login process
            // gets after authenticating. Tokens are always built by the kernel.
            const ATTR_SPAWN_USER: u64 = 1u64 << 32;
            const ATTR_SPAWN_SESSION: u64 = 1u64 << 33;
            let as_user = attrs & ATTR_SPAWN_USER != 0;
            let spawn_session = attrs & ATTR_SPAWN_SESSION != 0;
            if as_user && spawn_session {
                return err_to_u64(SyscallError::Inval);
            }
            let user_token = if spawn_session {
                let session_fd = ((attrs >> 40) & 0xFF) as u8;
                let entry = crate::syscall::current_handle_entry(session_fd);
                if !entry.is_open() {
                    return err_to_u64(SyscallError::BadF);
                }
                // Spawning into a session requires a handle granted write
                // access by the session's DACL (#936).
                if entry.access & crate::security::acl::ACCESS_WRITE == 0 {
                    return err_to_u64(SyscallError::Perm);
                }
                let session_id = match crate::security::session::id_for_ob(entry.object_id) {
                    Some(id) => id,
                    None => return err_to_u64(SyscallError::Inval),
                };
                let caller_pid = crate::hal::without_interrupts(|| {
                    crate::scheduler::current_scheduler().lock().current_pid()
                });
                let caller_token = crate::security::current_token();
                let token = {
                    let mgr = crate::security::SESSIONS.lock();
                    match mgr.get(session_id) {
                        Some(s) if s.state == crate::security::session::SessionState::Active => {
                            // Using another process's session requires
                            // SE_IMPERSONATE_PRIVILEGE on the CALLER token; the
                            // login UI may use the session it just created.
                            if crate::security::token::token_may_impersonate_session(
                                &caller_token, caller_pid, s.owner_pid,
                            ) {
                                s.token.clone()
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                };
                match token {
                    Some(token) => Some(token),
                    None => return err_to_u64(SyscallError::Perm),
                }
            } else if as_user {
                if !crate::syscall::is_current_admin() {
                    return err_to_u64(SyscallError::Perm);
                }
                let entry = crate::security::SAM_DB
                    .lock()
                    .find_by_username("NeoDOS")
                    .cloned();
                match entry {
                    Some(entry) if !entry.is_disabled() && !entry.is_locked() => {
                        Some(crate::security::token::Token::from_sam(&entry, 1))
                    }
                    _ => return err_to_u64(SyscallError::NoEnt),
                }
            } else {
                None
            };

            // Validate/copy argv and duplicate the inherited streams *before*
            // creating the process. Any invalid argument or closed explicit
            // descriptor fails cleanly with no child (and no leaked refs).
            let args_buf = match read_child_args() {
                Ok(a) => a,
                Err(()) => {
                    crate::serial_println!(
                        "[OB] args copy_from_user failed path={} (EFault)",
                        path_str
                    );
                    return err_to_u64(SyscallError::Fault);
                }
            };
            let mut child_stdio = match duplicate_child_stdio(stdin_fd, stdout_fd, stderr_fd) {
                Ok(e) => e,
                Err(e) => return err_to_u64(e),
            };

            let (cwd_drive, cwd_path, parent_pid) = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler().lock();
                let pid = s.current_pid();
                let cwd = if let Some(ep) = s.find_eprocess(pid) {
                    (ep.cwd_drive, ep.cwd_path.clone())
                } else {
                    (2u8, alloc::string::String::from("\\"))
                };
                (cwd.0, cwd.1, pid)
            });

            // Shared kernel process-creation path (also used by the Service
            // Manager): VFS read + user slot + ELF load + spawn_usermode.
            let created = match crate::usermode::create_process_from_ob_path(
                &path_str, cwd_drive, &cwd_path, parent_pid, &path_str,
            ) {
                Ok(c) => c,
                Err(err) => {
                    close_stdio_entries(&mut child_stdio);
                    return match err {
                        crate::usermode::CreateProcessError::NotFound => err_to_u64(SyscallError::NoEnt),
                        crate::usermode::CreateProcessError::InvalidElf => err_to_u64(SyscallError::Inval),
                        crate::usermode::CreateProcessError::SignatureRejected => err_to_u64(SyscallError::Perm),
                        crate::usermode::CreateProcessError::NoMemory => err_to_u64(SyscallError::NoMem),
                    };
                }
            };
            let child_pid = created.pid;
            crate::serial_println!("[OB] Process spawned: child_pid={} entry=0x{:x}", child_pid, created.entry);

            // The initial thread is `Suspended` until activation (ObWait or
            // ObSetInfo ProcessActivate), so installing token/args/handles here
            // is race-free.
            let state_ok = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                let Some(ep) = lock.find_eprocess_mut(child_pid) else {
                    return false;
                };
                if let Some(token) = user_token {
                    crate::serial_println!(
                        "[SEC] pid={} spawned as {} (admin={})",
                        child_pid,
                        token.sid,
                        token.is_admin_token()
                    );
                    ep.token = token;
                }
                ep.args.copy_from_slice(&args_buf);
                true
            });
            if !state_ok {
                close_stdio_entries(&mut child_stdio);
                abort_suspended_child(child_pid);
                return err_to_u64(SyscallError::Io);
            }

            let stdio_attached = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.find_eprocess_mut(child_pid) {
                    ep.handle_table.set(0, child_stdio[0]);
                    ep.handle_table.set(1, child_stdio[1]);
                    ep.handle_table.set(2, child_stdio[2]);
                    true
                } else {
                    false
                }
            });
            if !stdio_attached {
                close_stdio_entries(&mut child_stdio);
                abort_suspended_child(child_pid);
                return err_to_u64(SyscallError::Io);
            }

            let ob_id = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let lock = s.lock();
                if let Some(ep) = lock.find_eprocess(child_pid) {
                    ep.ob_id
                } else {
                    None
                }
            });
            let actual_ob_id = match ob_id {
                Some(id) => id,
                None => {
                    abort_suspended_child(child_pid);
                    return err_to_u64(SyscallError::Io);
                }
            };
            {
                let obj = crate::object::ob_lookup(actual_ob_id);
                crate::serial_println!("[OB_CREATE] child_pid={} ob_id={} obj_type={:?} native_id={}", child_pid, actual_ob_id, obj.map(|o| o.obj_type), obj.map(|o| o.native_id).unwrap_or(9999));
            }

            if crate::object::ob_open_object(actual_ob_id, 0).is_err() {
                abort_suspended_child(child_pid);
                return err_to_u64(SyscallError::Io);
            }

            let entry = crate::handle::HandleEntry::ob_object(actual_ob_id, 0);
            let fd = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    crate::handle::alloc_handle(&mut ep.handle_table, entry)
                } else {
                    None
                }
            });
            match fd {
                Some(fd) => {
                    crate::serial_println!("[OB_CREATE] fd={} for child_pid={} ob_id={}", fd, child_pid, actual_ob_id);
                    fd as u64
                },
                None => {
                    // Drop the handle reference taken above, then reap the
                    // suspended child and its inherited handles/objects.
                    let _ = crate::object::ob_close_object(actual_ob_id);
                    abort_suspended_child(child_pid);
                    err_to_u64(SyscallError::NoMem)
                }
            }
        }
        crate::object::ObType::Thread => {
            let entry = attrs;
            let tid = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                let pid = lock.current_pid();
                if pid == 0 {
                    return None;
                }
                let stack = if let Some(ep) = lock.find_eprocess(pid) {
                    if let Some(slot_idx) = ep.user_slot {
                        let stack_top = crate::arch::x64::paging::user_slot_stack_top(slot_idx);
                        stack_top - 0x1000
                    } else {
                        0
                    }
                } else {
                    0
                };
                if stack == 0 {
                    return None;
                }
                lock.add_thread_to_process(pid, entry, stack)
            });
            let tid = match tid {
                Some(id) => id,
                None => return err_to_u64(SyscallError::NoMem),
            };
            let ns_path = alloc::format!("\\Ob\\Thread\\{}", tid);
            let ob_id = match crate::object::ob_create_object(
                crate::object::ObType::Thread, &ns_path,
                tid as u64, 0, None,
            ) {
                Ok(id) => id,
                Err(_) => return err_to_u64(SyscallError::NoMem),
            };
            let _ = crate::object::namespace::ob_insert_object(&ns_path, ob_id);
            let entry = crate::handle::HandleEntry::ob_object(ob_id, 0);
            let fd = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    crate::handle::alloc_handle(&mut ep.handle_table, entry)
                } else {
                    None
                }
            });
            match fd {
                Some(fd) => fd as u64,
                None => {
                    let _ = crate::object::ob_close_object(ob_id);
                    err_to_u64(SyscallError::NoMem)
                }
            }
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
