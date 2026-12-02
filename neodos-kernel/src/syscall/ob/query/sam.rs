//! Ob query — local SAM accounts (`ObInfoClass::SamUsers`).
//!
//! Feeds the NT-style `NET USER` listing and account details. The data is
//! usernames, full names, SIDs and account flags; passwords hashes are never
//! exposed. Any caller with a read handle to `\Security\Sam` may list
//! accounts (matching Windows' `net user` for standard users).

use crate::object::types::ObInfoClass;
use crate::security::sam::SamDatabase;
use crate::syscall::ob::types::ObSamUserInfo;
use crate::syscall::{copy_to_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::SamUsers as u32
}

/// Serialize up to `out.len()` accounts. Returns the number of entries written.
pub(crate) fn fill_users(db: &SamDatabase, out: &mut [ObSamUserInfo]) -> usize {
    let mut written = 0;
    for entry in db.entries.iter().take(out.len()) {
        let mut info = ObSamUserInfo {
            username: [0u8; 32],
            full_name: [0u8; 48],
            sid: [0u8; 40],
            flags: entry.flags,
            sid_len: 0,
            _pad: [0u8; 3],
        };
        let name = entry.username.as_bytes();
        let len = name.len().min(info.username.len() - 1);
        info.username[..len].copy_from_slice(&name[..len]);
        let full = entry.full_name.as_bytes();
        let flen = full.len().min(info.full_name.len() - 1);
        info.full_name[..flen].copy_from_slice(&full[..flen]);
        info.sid_len = entry.sid.write_binary(&mut info.sid) as u8;
        out[written] = info;
        written += 1;
    }
    written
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

    let entry_size = core::mem::size_of::<ObSamUserInfo>();
    let capacity = buf_size / entry_size;
    if capacity == 0 {
        return err_to_u64(SyscallError::Inval);
    }
    let mut out = alloc::vec::Vec::with_capacity(capacity);
    let written = {
        let db = crate::security::SAM_DB.lock();
        out.resize(capacity, ObSamUserInfo {
            username: [0u8; 32],
            full_name: [0u8; 48],
            sid: [0u8; 40],
            flags: 0,
            sid_len: 0,
            _pad: [0u8; 3],
        });
        fill_users(&db, &mut out)
    };
    let bytes = written * entry_size;
    let raw = unsafe {
        core::slice::from_raw_parts(out.as_ptr() as *const u8, bytes)
    };
    if copy_to_user(buf_ptr, raw).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    bytes as u64
}

pub(crate) fn register_tests() {
    use crate::{test_case, test_eq};

    test_case!("sam_user_info_layout", {
        test_eq!(core::mem::size_of::<ObSamUserInfo>(), 128);
    });

    test_case!("sam_fill_users_reports_accounts", {
        let mut db = SamDatabase::with_builtins();
        db.create_user("bob", b"pw", false).unwrap();
        db.create_user("alice", b"pw", true).unwrap();
        let mut out = [ObSamUserInfo {
            username: [0u8; 32],
            full_name: [0u8; 48],
            sid: [0u8; 40],
            flags: 0,
            sid_len: 0,
            _pad: [0u8; 3],
        }; 8];
        let n = fill_users(&db, &mut out);
        test_eq!(n, 7);
        let mut found_bob = false;
        let mut found_alice = false;
        for info in out.iter().take(n) {
            let name = core::str::from_utf8(&info.username)
                .unwrap_or("")
                .trim_end_matches('\0');
            if name == "bob" {
                found_bob = true;
                test_eq!(info.flags & crate::security::sam::SAM_FLAG_ADMIN, 0);
            }
            if name == "alice" {
                found_alice = true;
                test_eq!(
                    info.flags & crate::security::sam::SAM_FLAG_ADMIN,
                    crate::security::sam::SAM_FLAG_ADMIN
                );
            }
            crate::test_true!(info.sid_len >= 8);
        }
        crate::test_true!(found_bob && found_alice);
        // A smaller buffer truncates instead of overflowing.
        let mut small = [ObSamUserInfo {
            username: [0u8; 32],
            full_name: [0u8; 48],
            sid: [0u8; 40],
            flags: 0,
            sid_len: 0,
            _pad: [0u8; 3],
        }; 2];
        test_eq!(fill_users(&db, &mut small), 2);
    });
}
