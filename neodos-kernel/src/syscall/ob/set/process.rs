//! Ob set — process/thread priority, terminate and VT foreground.

use crate::object::types::ObSetInfoClass;
use crate::syscall::{err_to_u64, SyscallError, copy_from_user};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObSetInfoClass::ProcessPriority as u32
        || info_class == ObSetInfoClass::ThreadPriority as u32
        || info_class == ObSetInfoClass::ProcessTerminate as u32
        || info_class == ObSetInfoClass::ProcessActivate as u32
        || info_class == ObSetInfoClass::SetForegroundProcess as u32
        || info_class == ObSetInfoClass::SetProcessVt as u32
        || info_class == ObSetInfoClass::DismissBootSplash as u32
}

/// Authorize an interactive VT operation on `\Global\Info\VtInfo`.
///
/// Three independent gates, matching the NT handle/DACL model:
/// 1. target object must be the `Key` with `native_id == 11` (`VtInfo`);
/// 2. the caller's handle must have been opened with `ACCESS_WRITE`;
/// 3. the object's *current* DACL must still grant `ACCESS_WRITE` to the
///    caller's token (revalidated with `ob_check_access`, never cached).
pub(super) fn authorize_vt_info(
    entry: &crate::handle::HandleEntry,
    obj: &crate::object::ObObject,
    token: &crate::security::token::Token,
    desired_access: u32,
) -> Result<(), SyscallError> {
    if entry.object_id == 0 || obj.id != entry.object_id {
        return Err(SyscallError::Inval);
    }
    if obj.obj_type != crate::object::ObType::Key || obj.native_id != 11 {
        return Err(SyscallError::Inval);
    }
    if entry.access & desired_access != desired_access {
        return Err(SyscallError::Acces);
    }
    if !crate::object::ob_check_access(entry.object_id, token, desired_access) {
        return Err(SyscallError::Acces);
    }
    Ok(())
}

/// Authorize a Process/Thread operation: the handle must have been opened
/// with the required access bit and the object's current DACL must still grant
/// it to the caller's token (never trust a cached handle right alone).
pub(super) fn authorize_process_op(
    entry: &crate::handle::HandleEntry,
    obj: &crate::object::ObObject,
    token: &crate::security::token::Token,
    expected_type: crate::object::ObType,
    desired_access: u32,
) -> Result<(), SyscallError> {
    if entry.object_id == 0 || obj.id != entry.object_id || obj.obj_type != expected_type {
        return Err(SyscallError::Inval);
    }
    if entry.access & desired_access != desired_access {
        return Err(SyscallError::Acces);
    }
    if !crate::object::ob_check_access(entry.object_id, token, desired_access) {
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
        _ if info_class == ObSetInfoClass::ProcessPriority as u32 => {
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
            let token = crate::security::current_token();
            if let Err(e) = authorize_process_op(
                &entry, &obj, &token, crate::object::ObType::Process,
                crate::security::acl::ACCESS_WRITE,
            ) { return err_to_u64(e); }
            if buf_size < 4 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut pb = [0u8; 4];
            if copy_from_user(&mut pb, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let priority = u32::from_ne_bytes(pb);
            if priority > 3 {
                return err_to_u64(SyscallError::Inval);
            }
            let pid = obj.native_id as u32;
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                lock.set_process_priority(pid, priority as u8);
            });
            0
        }
        _ if info_class == ObSetInfoClass::ThreadPriority as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Process && obj.obj_type != crate::object::ObType::Thread {
                return err_to_u64(SyscallError::Inval);
            }
            let token = crate::security::current_token();
            if let Err(e) = authorize_process_op(
                &entry, &obj, &token, obj.obj_type,
                crate::security::acl::ACCESS_WRITE,
            ) { return err_to_u64(e); }
            if buf_size < 4 {
                return err_to_u64(SyscallError::Inval);
            }
            let mut pb = [0u8; 4];
            if copy_from_user(&mut pb, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let priority = u32::from_ne_bytes(pb);
            if priority > 3 {
                return err_to_u64(SyscallError::Inval);
            }
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if obj.obj_type == crate::object::ObType::Process {
                    let pid = obj.native_id as u32;
                    for k in lock.kthreads.iter_mut().flatten() {
                        if k.pid == pid {
                            k.priority = priority as u8;
                        }
                    }
                } else {
                    let tid = obj.native_id as u32;
                    if let Some(k) = lock.find_kthread_mut(tid) {
                        k.priority = priority as u8;
                    }
                }
            });
            0
        }
        _ if info_class == ObSetInfoClass::ProcessActivate as u32 => {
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
            let pid = obj.native_id as u32;
            if pid == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let token = crate::security::current_token();
            if let Err(e) = authorize_process_op(
                &entry, &obj, &token, crate::object::ObType::Process,
                crate::security::acl::ACCESS_WRITE,
            ) { return err_to_u64(e); }
            let outcome = crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                lock.process_activation_outcome(pid)
            });
            match outcome {
                crate::scheduler::lifecycle::ProcessActivationOutcome::Activated => {
                    crate::syscall::set_need_resched();
                    0
                }
                // Idempotent after finalization: already active/finished or
                // no live EPROCESS for a stale handle is a no-op success.
                crate::scheduler::lifecycle::ProcessActivationOutcome::AlreadyActive
                | crate::scheduler::lifecycle::ProcessActivationOutcome::NotFound => 0,
                // Never start a half-initialized process through ProcessActivate.
                crate::scheduler::lifecycle::ProcessActivationOutcome::NotReady =>
                    err_to_u64(SyscallError::Inval),
            }
        }
        _ if info_class == ObSetInfoClass::ProcessTerminate as u32 => {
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
            let pid = obj.native_id as u32;
            if pid == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let token = crate::security::current_token();
            if let Err(e) = authorize_process_op(
                &entry, &obj, &token, crate::object::ObType::Process,
                crate::security::acl::ACCESS_WRITE,
            ) { return err_to_u64(e); }
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if lock.kill_pid(pid) {
                    // Completion is published by recycle_terminated after CPU
                    // quiescence (immediate kills wake there too).
                    0
                } else {
                    err_to_u64(SyscallError::NoEnt)
                }
            })
        }
        _ if info_class == ObSetInfoClass::SetForegroundProcess as u32 => {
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
            let pid = obj.native_id as u32;
            if pid == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let token = crate::security::current_token();
            if let Err(e) = authorize_process_op(
                &entry, &obj, &token, crate::object::ObType::Process,
                crate::security::acl::ACCESS_WRITE,
            ) { return err_to_u64(e); }
            crate::input::manager::set_foreground_pid(pid);
            0
        }
        _ if info_class == ObSetInfoClass::SetProcessVt as u32 => {
            if entry.object_id == 0 { return err_to_u64(SyscallError::Inval); }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            let token = crate::security::current_token();
            if let Err(e) = authorize_vt_info(
                &entry,
                &obj,
                &token,
                crate::security::acl::ACCESS_WRITE,
            ) {
                return err_to_u64(e);
            }
            if buf_size < 1 { return err_to_u64(SyscallError::Inval); }
            let mut vb = [0u8; 1];
            if copy_from_user(&mut vb, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let new_vt = vb[0];
            if new_vt >= crate::input::vt::VT_COUNT as u8 { return err_to_u64(SyscallError::Inval); }
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() { ep.vt_num = new_vt; }
            });
            0
        }
        _ if info_class == ObSetInfoClass::DismissBootSplash as u32 => {
            if entry.object_id == 0 { return err_to_u64(SyscallError::Inval); }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            let token = crate::security::current_token();
            if let Err(e) = authorize_vt_info(
                &entry,
                &obj,
                &token,
                crate::security::acl::ACCESS_WRITE,
            ) {
                return err_to_u64(e);
            }
            // Idempotent: a repeated or concurrent request succeeds even when
            // another caller already performed the transition.
            let _ = crate::console::dismiss_boot_splash();
            0
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}

pub(super) fn register_tests() {
    use crate::test_case;
    use crate::test_eq;

    test_case!("vt_info_auth_requires_write_handle_and_dacl", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Key, "VtInfoAuthTest", 11, 0, None,
        ).unwrap();
        crate::object::ob_set_security(
            id,
            crate::security::access::descriptor_for_vt_info(),
        ).unwrap();
        let obj = crate::object::ob_lookup(id).unwrap();
        let user = crate::security::token::Token::new_user();
        let write_h = crate::handle::HandleEntry::ob_object(id, crate::security::acl::ACCESS_WRITE);
        let read_h = crate::handle::HandleEntry::ob_object(id, crate::security::acl::ACCESS_READ);

        // Authorized interactive user with a WRITE handle.
        test_eq!(
            authorize_vt_info(&write_h, &obj, &user, crate::security::acl::ACCESS_WRITE),
            Ok(())
        );
        // Read-only handle is rejected even with a valid token.
        test_eq!(
            authorize_vt_info(&read_h, &obj, &user, crate::security::acl::ACCESS_WRITE),
            Err(SyscallError::Acces)
        );
        // Non-interactive / unprivileged token cannot write.
        let mut plain = crate::security::token::Token::new_user();
        plain.groups.clear();
        plain.session_id = 0;
        test_eq!(
            authorize_vt_info(&write_h, &obj, &plain, crate::security::acl::ACCESS_WRITE),
            Err(SyscallError::Acces)
        );
        // Admin/SYSTEM bypass via the explicit descriptor.
        let admin = crate::security::token::Token::new_admin();
        test_eq!(
            authorize_vt_info(&write_h, &obj, &admin, crate::security::acl::ACCESS_WRITE),
            Ok(())
        );
        // Type/target mismatch is EINVAL even for an authorized caller.
        let bad_target = crate::object::ob_create_object(
            crate::object::ObType::Key, "VtInfoBadTarget", 10, 0, None,
        ).unwrap();
        let bad_target_obj = crate::object::ob_lookup(bad_target).unwrap();
        let bad_target_h = crate::handle::HandleEntry::ob_object(
            bad_target, crate::security::acl::ACCESS_WRITE,
        );
        test_eq!(
            authorize_vt_info(&bad_target_h, &bad_target_obj, &admin, crate::security::acl::ACCESS_WRITE),
            Err(SyscallError::Inval)
        );
        let bad_type = crate::object::ob_create_object(
            crate::object::ObType::Event, "VtInfoBadType", 11, 0, None,
        ).unwrap();
        let bad_type_obj = crate::object::ob_lookup(bad_type).unwrap();
        let bad_type_h = crate::handle::HandleEntry::ob_object(
            bad_type, crate::security::acl::ACCESS_WRITE,
        );
        test_eq!(
            authorize_vt_info(&bad_type_h, &bad_type_obj, &admin, crate::security::acl::ACCESS_WRITE),
            Err(SyscallError::Inval)
        );

        // DACL is revalidated on every call: revoking write after the handle
        // was opened must deny the operation.
        let mut read_only = crate::security::acl::Acl::new();
        read_only.insert_ace_canonical(crate::security::acl::Ace::allow(
            crate::security::sid::sid_builtin_users(),
            crate::security::acl::ACCESS_READ,
        ));
        crate::object::ob_set_security(
            id,
            crate::security::acl::SecurityDescriptor::new().with_dacl(read_only),
        ).unwrap();
        test_eq!(
            authorize_vt_info(&write_h, &obj, &user, crate::security::acl::ACCESS_WRITE),
            Err(SyscallError::Acces)
        );
        // Repeated checks stay deterministic.
        test_eq!(
            authorize_vt_info(&write_h, &obj, &user, crate::security::acl::ACCESS_WRITE),
            Err(SyscallError::Acces)
        );

        let _ = crate::object::ob_destroy_object(id);
        let _ = crate::object::ob_destroy_object(bad_target);
        let _ = crate::object::ob_destroy_object(bad_type);
    });

    test_case!("ob_set_process_activate_validation", {
        use crate::object::types::ObSetInfoClass;
        // Missing handle / wrong object type fail; a Process handle for a pid
        // with no live EPROCESS is an idempotent no-op success.
        let closed = crate::handle::HandleEntry::closed();
        test_eq!(dispatch(ObSetInfoClass::ProcessActivate as u32, 0, closed, 0, 0), err_to_u64(SyscallError::Inval));

        let ev = crate::object::ob_create_object(
            crate::object::ObType::Event, "act_ev", 1, 0, None,
        ).unwrap();
        let ev_entry = crate::handle::HandleEntry::ob_object(ev, 0);
        test_eq!(dispatch(ObSetInfoClass::ProcessActivate as u32, 0, ev_entry, 0, 0), err_to_u64(SyscallError::Inval));
        let _ = crate::object::ob_destroy_object(ev);

        let proc_obj = crate::object::ob_create_object(
            crate::object::ObType::Process, "act_proc", 0xFFFF_FE98, 0, None,
        ).unwrap();
        // Access-less / read-only process handles must never activate or
        // terminate: the handle right and the DACL are both checked.
        let no_access = crate::handle::HandleEntry::ob_object(proc_obj, 0);
        test_eq!(
            dispatch(ObSetInfoClass::ProcessActivate as u32, 0, no_access, 0, 0),
            err_to_u64(SyscallError::Acces)
        );
        let read_only = crate::handle::HandleEntry::ob_object(
            proc_obj, crate::security::acl::ACCESS_READ,
        );
        test_eq!(
            dispatch(ObSetInfoClass::ProcessActivate as u32, 0, read_only, 0, 0),
            err_to_u64(SyscallError::Acces)
        );
        let proc_entry = crate::handle::HandleEntry::ob_object(
            proc_obj, crate::security::acl::ACCESS_WRITE,
        );
        test_eq!(dispatch(ObSetInfoClass::ProcessActivate as u32, 0, proc_entry, 0, 0), 0);
        let _ = crate::object::ob_destroy_object(proc_obj);

        let pid0 = crate::object::ob_create_object(
            crate::object::ObType::Process, "act_proc0", 0, 0, None,
        ).unwrap();
        let pid0_entry = crate::handle::HandleEntry::ob_object(
            pid0, crate::security::acl::ACCESS_WRITE,
        );
        test_eq!(dispatch(ObSetInfoClass::ProcessActivate as u32, 0, pid0_entry, 0, 0), err_to_u64(SyscallError::Inval));
        let _ = crate::object::ob_destroy_object(pid0);
    });

    test_case!("process_authorization_checks_handle_right_and_dacl", {
        use crate::object::ObType;
        use crate::security::acl::{ACCESS_ALL, ACCESS_READ, ACCESS_WRITE};
        use crate::security::access::descriptor_for_process;
        use crate::security::token::Token;
        let admin = Token::new_admin();
        let user = Token::new_user();
        let id = crate::object::ob_create_object(
            ObType::Process, "auth_proc", 0xFFFF_FE97, 0, None,
        ).unwrap();
        let obj = crate::object::ob_lookup(id).unwrap();
        // Admin-created process: SYSTEM/Admins full, Users read-only.
        crate::object::ob_set_security(id, descriptor_for_process(&admin, &admin)).unwrap();
        let admin_write = crate::handle::HandleEntry::ob_object(id, ACCESS_ALL);
        let user_write = crate::handle::HandleEntry::ob_object(id, ACCESS_WRITE);
        let user_read = crate::handle::HandleEntry::ob_object(id, ACCESS_READ);
        let no_access = crate::handle::HandleEntry::ob_object(id, 0);
        test_eq!(authorize_process_op(&admin_write, &obj, &admin, ObType::Process, ACCESS_WRITE), Ok(()));
        test_eq!(authorize_process_op(&user_write, &obj, &user, ObType::Process, ACCESS_WRITE), Err(SyscallError::Acces));
        test_eq!(authorize_process_op(&user_write, &obj, &user, ObType::Process, ACCESS_READ), Err(SyscallError::Acces));
        test_eq!(authorize_process_op(&user_read, &obj, &user, ObType::Process, ACCESS_READ), Ok(()));
        test_eq!(authorize_process_op(&user_read, &obj, &user, ObType::Process, ACCESS_WRITE), Err(SyscallError::Acces));
        test_eq!(authorize_process_op(&no_access, &obj, &admin, ObType::Process, ACCESS_WRITE), Err(SyscallError::Acces));
        // Type mismatch is rejected even with full rights.
        test_eq!(authorize_process_op(&admin_write, &obj, &admin, ObType::Thread, ACCESS_WRITE), Err(SyscallError::Inval));
        // Revoking the DACL grant denies even a handle opened with write.
        let mut deny_user = crate::security::acl::Acl::new();
        deny_user.insert_ace_canonical(crate::security::acl::Ace::allow(
            crate::security::sid::sid_builtin_system(), ACCESS_ALL,
        ));
        crate::object::ob_set_security(
            id,
            crate::security::acl::SecurityDescriptor::new().with_dacl(deny_user),
        ).unwrap();
        test_eq!(authorize_process_op(&user_write, &obj, &user, ObType::Process, ACCESS_WRITE), Err(SyscallError::Acces));
        let _ = crate::object::ob_destroy_object(id);
    });
}
