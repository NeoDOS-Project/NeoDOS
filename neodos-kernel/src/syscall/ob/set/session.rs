//! Ob set — login sessions (#37/#39/#40).
//!
//! `SessionLogon` authenticates the credentials against SAM and binds the
//! issued token to the session object. `SessionLock`/`SessionLogoff` are
//! restricted to an administrator or to the session's own identity.

use crate::object::types::ObSetInfoClass;
use crate::security::session::{self};
use crate::syscall::ob::types::ObSessionCredentials;
use crate::syscall::{copy_from_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObSetInfoClass::SessionLogon as u32
        || info_class == ObSetInfoClass::SessionLock as u32
        || info_class == ObSetInfoClass::SessionLogoff as u32
        || info_class == ObSetInfoClass::SessionUnlock as u32
}

/// Extract a NUL-terminated UTF-8 field from a fixed-size credentials buffer.
fn field_str(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("")
}

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    if entry.object_id == 0 {
        return err_to_u64(SyscallError::Inval);
    }
    let Some((session_id, session_generation)) =
        session::lifetime_for_ob(entry.object_id)
    else {
        return err_to_u64(SyscallError::Inval);
    };
    let require_write = |entry: &crate::handle::HandleEntry| -> bool {
        if entry.object_id == 0 { return false; }
        let token = crate::security::current_token();
        entry.access & crate::security::acl::ACCESS_WRITE != 0
            && crate::object::ob_check_access(
                entry.object_id, &token, crate::security::acl::ACCESS_WRITE)
    };

    match info_class {
        _ if info_class == ObSetInfoClass::SessionLogon as u32 => {
            if !require_write(&entry) {
                return err_to_u64(SyscallError::Perm);
            }
            let size = core::mem::size_of::<ObSessionCredentials>();
            if buf_size < size {
                return err_to_u64(SyscallError::Inval);
            }
            let mut raw = alloc::vec![0u8; size];
            if copy_from_user(&mut raw, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let mut username = [0u8; 32];
            let mut password = [0u8; 64];
            username.copy_from_slice(&raw[..32]);
            password.copy_from_slice(&raw[32..96]);
            let username = field_str(&username);
            let password = field_str(&password);
            if username.is_empty() {
                return err_to_u64(SyscallError::Inval);
            }

            match session::logon_for_ob(
                entry.object_id,
                session_id,
                session_generation,
                username,
                password.as_bytes(),
            ) {
                Ok(token) => {
                    crate::serial_println!(
                        "[SEC] session {} logged on as {} (admin={})",
                        session_id,
                        token.sid,
                        token.is_admin_token()
                    );
                    0
                }
                Err(session::SessionError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(session::SessionError::AlreadyActive) => err_to_u64(SyscallError::Exist),
                Err(session::SessionError::AccessDenied) => err_to_u64(SyscallError::Perm),
                Err(session::SessionError::Auth(_)) => {
                    crate::serial_println!("[SEC] session {} logon failed", session_id);
                    err_to_u64(SyscallError::Perm)
                }
                Err(_) => err_to_u64(SyscallError::Inval),
            }
        }
        _ if info_class == ObSetInfoClass::SessionLock as u32 => {
            let token = crate::security::current_token();
            let pid = crate::hal::without_interrupts(|| {
                crate::scheduler::current_scheduler().lock().current_pid()
            });
            match session::lock_for_caller(
                entry.object_id,
                session_id,
                session_generation,
                &token,
                pid,
            ) {
                Ok(()) => 0,
                Err(session::SessionError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(session::SessionError::AccessDenied) => err_to_u64(SyscallError::Perm),
                Err(_) => err_to_u64(SyscallError::Inval),
            }
        }
        _ if info_class == ObSetInfoClass::SessionLogoff as u32 => {
            let token = crate::security::current_token();
            let pid = crate::hal::without_interrupts(|| {
                crate::scheduler::current_scheduler().lock().current_pid()
            });
            match session::logoff_for_caller(
                entry.object_id,
                session_id,
                session_generation,
                &token,
                pid,
            ) {
                Ok(()) => {
                    crate::serial_println!("[SEC] session {} logged off", session_id);
                    0
                }
                Err(session::SessionError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(session::SessionError::AccessDenied) => err_to_u64(SyscallError::Perm),
                Err(_) => err_to_u64(SyscallError::Inval),
            }
        }
        _ if info_class == ObSetInfoClass::SessionUnlock as u32 => {
            if !require_write(&entry) {
                return err_to_u64(SyscallError::Perm);
            }
            let size = core::mem::size_of::<ObSessionCredentials>();
            if buf_size < size {
                return err_to_u64(SyscallError::Inval);
            }
            let mut raw = alloc::vec![0u8; size];
            if copy_from_user(&mut raw, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let mut password = [0u8; 64];
            password.copy_from_slice(&raw[32..96]);
            let password = field_str(&password);
            match session::unlock_for_ob(
                entry.object_id,
                session_id,
                session_generation,
                password.as_bytes(),
            ) {
                Ok(()) => {
                    crate::serial_println!("[SEC] session {} unlocked", session_id);
                    0
                }
                Err(session::SessionError::NotFound) => err_to_u64(SyscallError::NoEnt),
                Err(session::SessionError::AccessDenied) => err_to_u64(SyscallError::Perm),
                Err(session::SessionError::Auth(_)) => err_to_u64(SyscallError::Perm),
                Err(_) => err_to_u64(SyscallError::Inval),
            }
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
