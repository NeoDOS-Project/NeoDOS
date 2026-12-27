//! Ob create — process and thread objects.

use crate::syscall::{err_to_u64, SyscallError, copy_from_user};
use crate::scheduler;
use crate::syscall::copy_handle_entry_for_child;

pub(super) fn handles(obj_type: crate::object::ObType) -> bool {
    obj_type == crate::object::ObType::Process
        || obj_type == crate::object::ObType::Thread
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
                Err(crate::usermode::CreateProcessError::NotFound) => return err_to_u64(SyscallError::NoEnt),
                Err(crate::usermode::CreateProcessError::InvalidElf) => return err_to_u64(SyscallError::Inval),
                Err(crate::usermode::CreateProcessError::SignatureRejected) => return err_to_u64(SyscallError::Perm),
                Err(crate::usermode::CreateProcessError::NoMemory) => return err_to_u64(SyscallError::NoMem),
            };
            let child_pid = created.pid;
            crate::serial_println!("[OB] Process spawned: child_pid={} entry=0x{:x}", child_pid, created.entry);

            // The initial thread stays `Suspended` until ObWait hands it off, so
            // replacing the inherited token here is race-free and keeps
            // `infra::usermode` free of the SAM/token policy.
            if let Some(token) = user_token {
                crate::hal::without_interrupts(|| {
                    let s = scheduler::current_scheduler();
                    let mut lock = s.lock();
                    if let Some(ep) = lock.find_eprocess_mut(child_pid) {
                        crate::serial_println!(
                            "[SEC] pid={} spawned as {} (admin={})",
                            child_pid,
                            token.sid,
                            token.is_admin_token()
                        );
                        ep.token = token;
                    }
                });
            }

            // ── Fix 1.2: per-process args storage ──
            // Atomically copy args from the shared 0x41F000 buffer into the child's
            // Eprocess.args. This eliminates the data-race where concurrent pipeline
            // spawns overwrite the shared buffer before the child has read it.
            // The legacy buffer is still written for backward-compat, but the child
            // now receives its args via the kernel-stored copy (ProcessArgs query).
            {
                const ARGS_ADDR: u64 = 0x41F000;
                let mut args_buf = [0u8; 256];
                let mut copy_ok = false;
                if ARGS_ADDR >= crate::arch::x64::paging::USER_BASE
                    && ARGS_ADDR.saturating_add(256) <= crate::arch::x64::paging::USER_LIMIT
                {
                    // copy_from_user uses a bounded spin on SCHEDULER and can
                    // report EFAULT under heavy SMP contention even though the
                    // parent page is valid. Retry briefly instead of silently
                    // spawning the child with zeroed argv.
                    for _ in 0..32 {
                        if copy_from_user(&mut args_buf, ARGS_ADDR).is_ok() {
                            copy_ok = true;
                            break;
                        }
                        core::hint::spin_loop();
                    }
                }
                if !copy_ok {
                    crate::serial_println!(
                        "[OB] WARN args copy_from_user failed for child_pid={} path={}",
                        child_pid, path_str
                    );
                }
                if copy_ok {
                    crate::hal::without_interrupts(|| {
                        let s = scheduler::current_scheduler();
                        let mut lock = s.lock();
                        if let Some(ep) = lock.find_eprocess_mut(child_pid) {
                            ep.args.copy_from_slice(&args_buf);
                        }
                    });
                }
            }

            // Attach the child's standard streams. 0xFF means "inherit the
            // parent's corresponding stream" (including redirected files or
            // capture pipes), not "reset to the console sentinel"; otherwise a
            // pipeline/redirection child would escape the shell's stdout.
            {
                let (parent_stdin_entry, parent_stdout_entry, parent_stderr_entry) = crate::hal::without_interrupts(|| {
                    let s = scheduler::current_scheduler();
                    let lock = s.lock();
                    let get_parent_entry = |fd: u8| -> Option<crate::handle::HandleEntry> {
                        lock.current_eprocess().map(|ep| ep.handle_table.get(fd))
                    };
                    let sin = if stdin_fd != 0xFF { get_parent_entry(stdin_fd) } else { get_parent_entry(0) };
                    let sout = if stdout_fd != 0xFF { get_parent_entry(stdout_fd) } else { get_parent_entry(1) };
                    let serr = if stderr_fd != 0xFF { get_parent_entry(stderr_fd) } else { get_parent_entry(2) };
                    (sin, sout, serr)
                });
                crate::hal::without_interrupts(|| {
                    let s = scheduler::current_scheduler();
                    let mut lock = s.lock();
                    if let Some(ep) = lock.find_eprocess_mut(child_pid) {
                        if let Some(ref entry) = parent_stdin_entry {
                            let child_entry = copy_handle_entry_for_child(entry);
                            ep.handle_table.set(0, child_entry);
                        }
                        if let Some(ref entry) = parent_stdout_entry {
                            let child_entry = copy_handle_entry_for_child(entry);
                            ep.handle_table.set(1, child_entry);
                        }
                        if let Some(ref entry) = parent_stderr_entry {
                            let child_entry = copy_handle_entry_for_child(entry);
                            ep.handle_table.set(2, child_entry);
                        }
                    }
                });
            }

            let ob_id = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler().lock();
                if let Some(ep) = s.find_eprocess(child_pid) {
                    ep.ob_id
                } else {
                    None
                }
            });
            let actual_ob_id = match ob_id {
                Some(id) => id,
                None => return err_to_u64(SyscallError::Io),
            };
            {
                let obj = crate::object::ob_lookup(actual_ob_id);
                crate::serial_println!("[OB_CREATE] child_pid={} ob_id={} obj_type={:?} native_id={}", child_pid, actual_ob_id, obj.map(|o| o.obj_type), obj.map(|o| o.native_id).unwrap_or(9999));
            }

            if crate::object::ob_open_object(actual_ob_id, 0).is_err() {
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
                    let _ = crate::object::ob_close_object(actual_ob_id);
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
