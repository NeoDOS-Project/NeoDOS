//! Ob set — SAM account management (NT `NET USER`).
//!
//! Targets `\Security\Sam` and supports create (`/ADD`), modify
//! (password and/or administrator bit) and delete (`/DELETE`). Every operation
//! is restricted to administrators by `sam_admin_allowed`; the command only
//! needs a read handle, so non-admin callers get `EPERM` from the policy check.

use crate::log::LogSubsys;
use crate::object::types::ObSetInfoClass;
use crate::security::sam::SamError;
use crate::syscall::ob::types::{
    ObSamUser, SAM_USER_FLAG_ADMIN, SAM_USER_SET_ADMIN, SAM_USER_SET_PASSWORD,
};
use crate::syscall::{copy_from_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    matches!(
        info_class,
        x if x == ObSetInfoClass::SamCreateUser as u32
            || x == ObSetInfoClass::SamDeleteUser as u32
            || x == ObSetInfoClass::SamSetUser as u32
    )
}

/// Policy gate for SAM mutations. Kept separate so tests can exercise the
/// non-admin path without forging a process token.
pub(crate) fn sam_admin_allowed(is_admin: bool) -> Result<(), SyscallError> {
    if is_admin {
        Ok(())
    } else {
        Err(SyscallError::Perm)
    }
}

fn field_str(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("")
}

fn field_bytes(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

fn map_error(error: SamError) -> u64 {
    match error {
        SamError::AlreadyExists => err_to_u64(SyscallError::Exist),
        SamError::TooManyEntries => err_to_u64(SyscallError::NoMem),
        SamError::ProtectedAccount => err_to_u64(SyscallError::Perm),
        SamError::EntryNotFound => err_to_u64(SyscallError::NoEnt),
        SamError::InvalidUsername | SamError::InvalidPassword => {
            err_to_u64(SyscallError::Inval)
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    if !handles(info_class) {
        return err_to_u64(SyscallError::Inval);
    }
    let caller = crate::security::current_token();
    if let Err(e) = sam_admin_allowed(caller.is_effective_admin()) {
        return err_to_u64(e);
    }
    if entry.object_id == 0 {
        return err_to_u64(SyscallError::BadF);
    }
    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(obj) => obj,
        None => return err_to_u64(SyscallError::BadF),
    };
    if obj.obj_type != crate::object::ObType::Sam {
        return err_to_u64(SyscallError::Inval);
    }

    let size = core::mem::size_of::<ObSamUser>();
    if buf_size < size {
        return err_to_u64(SyscallError::Inval);
    }
    let mut raw = alloc::vec![0u8; size];
    if copy_from_user(&mut raw, buf_ptr).is_err() {
        return err_to_u64(SyscallError::Fault);
    }

    let payload = unsafe { &*(raw.as_ptr() as *const ObSamUser) };
    let username = field_str(&payload.username);
    let password = field_bytes(&payload.password);
    let flags = payload.flags;

    let result = if info_class == ObSetInfoClass::SamCreateUser as u32 {
        if flags & !SAM_USER_FLAG_ADMIN != 0 {
            Err(SamError::InvalidPassword)
        } else {
            crate::security::create_sam_user(username, password, flags & SAM_USER_FLAG_ADMIN != 0)
        }
    } else if info_class == ObSetInfoClass::SamDeleteUser as u32 {
        if flags != 0 {
            Err(SamError::InvalidPassword)
        } else {
            crate::security::delete_sam_user(username)
        }
    } else {
        // SamSetUser: at least one of password/admin must be requested.
        if flags & !(SAM_USER_FLAG_ADMIN | SAM_USER_SET_ADMIN | SAM_USER_SET_PASSWORD) != 0
            || flags & (SAM_USER_SET_ADMIN | SAM_USER_SET_PASSWORD) == 0
        {
            Err(SamError::InvalidPassword)
        } else {
            let new_password = (flags & SAM_USER_SET_PASSWORD != 0).then_some(password);
            let new_admin = (flags & SAM_USER_SET_ADMIN != 0)
                .then_some(flags & SAM_USER_FLAG_ADMIN != 0);
            crate::security::set_sam_user(username, new_password, new_admin)
        }
    };
    // Never leave the plaintext password in the kernel copy.
    for byte in raw.iter_mut() {
        *byte = 0;
    }

    match result {
        Ok(entry) => {
            kinfo!(
                LogSubsys::Security,
                "SAM: {} '{}' ({}, admin={})",
                match info_class {
                    x if x == ObSetInfoClass::SamCreateUser as u32 => "created",
                    x if x == ObSetInfoClass::SamDeleteUser as u32 => "deleted",
                    _ => "updated",
                },
                entry.username,
                entry.sid,
                entry.is_admin()
            );
            0
        }
        Err(error) => map_error(error),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

pub(crate) fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("sam_account_ops_are_admin_only", {
        test_true!(sam_admin_allowed(true).is_ok());
        test_eq!(sam_admin_allowed(false), Err(SyscallError::Perm));
    });

    test_case!("sam_create_user_payload_layout", {
        let size = core::mem::size_of::<ObSamUser>();
        test_eq!(size, 32 + 64 + 4 + 4);
        test_eq!(SAM_USER_FLAG_ADMIN, 1);
        test_eq!(SAM_USER_SET_ADMIN, 2);
        test_eq!(SAM_USER_SET_PASSWORD, 4);
    });
}
