//! Ob set — dispatcher facade (split by domain).
//!
//! `handler_ob_set_info` keeps the original validation prologue (including the
//! SetNicIp tracing) and routes each `ObSetInfoClass` to its owning domain.

use crate::log::LogSubsys;
use crate::object::types::ObSetInfoClass;
use crate::syscall::{current_handle_entry, err_to_u64, SyscallError};
use crate::syscall::util::is_user_ptr_valid;

mod process;
mod keyboard;
pub(crate) mod fs;
mod ipc;
mod net;
mod registry;
mod service;
mod power;
mod object;
mod time;
mod session;
mod sam;
mod display;
mod font;

/// Privilege gate for `ObSetInfo` classes that change system configuration
/// (services, NIC address/gateway, volume label, fsck repair).
pub(crate) use object::object_rename_allowed;

pub(crate) fn require_admin_for_set_info(is_admin: bool) -> Result<(), SyscallError> {
    if is_admin {
        Ok(())
    } else {
        Err(SyscallError::Perm)
    }
}

/// True if `info_class` is routed by some set domain. Completeness guard for
/// ObSetInfoClass (NEODOS-06/#636, CH-06/#510, AUD-006/#526).
pub fn set_class_handled(info_class: u32) -> bool {
    process::handles(info_class)
        || keyboard::handles(info_class)
        || fs::handles(info_class)
        || ipc::handles(info_class)
        || net::handles(info_class)
        || registry::handles(info_class)
        || service::handles(info_class)
        || power::handles(info_class)
        || object::handles(info_class)
        || time::handles(info_class)
        || session::handles(info_class)
        || sam::handles(info_class)
        || display::handles(info_class)
        || font::handles(info_class)
}

/// Set-info classes that carry no payload: the operation ignores the buffer, so
/// a null/empty buffer is valid. All other classes require a non-empty,
/// user-valid buffer. `SocketListen`/`SocketClose` were missing here, so the
/// public ABI rejected them with `EINVAL` before the handler ran.
pub fn set_info_allows_empty_payload(info_class: u32) -> bool {
    info_class == ObSetInfoClass::FileDelete as u32
        || info_class == ObSetInfoClass::ProcessTerminate as u32
        || info_class == ObSetInfoClass::ProcessActivate as u32
        || info_class == ObSetInfoClass::SetForegroundProcess as u32
        || info_class == ObSetInfoClass::DismissBootSplash as u32
        || info_class == ObSetInfoClass::SocketListen as u32
        || info_class == ObSetInfoClass::SocketClose as u32
        || info_class == ObSetInfoClass::SessionLock as u32
        || info_class == ObSetInfoClass::SessionLogoff as u32
        || info_class == ObSetInfoClass::PowerShutdown as u32
        || info_class == ObSetInfoClass::PowerReboot as u32
        || info_class == ObSetInfoClass::FlushFile as u32
        // Classes whose payload is optional/ignored (defaults documented in
        // their handlers); an empty slice must reach the handler (#952).
        || info_class == ObSetInfoClass::TimerStart as u32
        || info_class == ObSetInfoClass::TimerCancel as u32
        || info_class == ObSetInfoClass::SemaphoreRelease as u32
        || info_class == ObSetInfoClass::SectionMapView as u32
        || info_class == ObSetInfoClass::ServiceStart as u32
        || info_class == ObSetInfoClass::ServiceStop as u32
        || info_class == ObSetInfoClass::ServiceRestart as u32
        || info_class == ObSetInfoClass::FsckRepair as u32
        // RegistryDeleteKey with an empty payload deletes the key itself.
        || info_class == ObSetInfoClass::RegistryDeleteKey as u32
        || info_class == ObSetInfoClass::DisplayFreeBuffer as u32
}

pub fn handler_ob_set_info(regs: crate::syscall::Registers) -> u64 {
    let fd = regs.rbx as u8;
    let info_class = regs.rcx as u32;
    let buf_ptr = regs.rdx;
    let buf_size = regs.r8 as usize;

    if info_class == ObSetInfoClass::SetNicIp as u32 {
        kdebug!(LogSubsys::Object, "ObSetInfo SetNicIp: fd={} class={} buf_ptr=0x{:x} buf_size={}", fd, info_class, buf_ptr, buf_size);
    }

    // Classes that carry no payload accept a null/empty buffer.
    if !set_info_allows_empty_payload(info_class) {
        if buf_ptr == 0 || buf_size == 0 {
            if info_class == ObSetInfoClass::SetNicIp as u32 {
                kdebug!(LogSubsys::Object, "ObSetInfo SetNicIp: REJECTED (null buf)");
            }
            return err_to_u64(SyscallError::Inval);
        }
        if crate::syscall::ob::query::check_ob_io_buf_cap(buf_size).is_err() {
            return err_to_u64(SyscallError::Inval);
        }
        if !is_user_ptr_valid(buf_ptr, buf_size as u64) {
            if info_class == ObSetInfoClass::SetNicIp as u32 {
                kdebug!(LogSubsys::Object, "ObSetInfo SetNicIp: REJECTED (invalid user ptr)");
            }
            return err_to_u64(SyscallError::Fault);
        }
    }

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        if info_class == ObSetInfoClass::SetNicIp as u32 {
            kdebug!(LogSubsys::Object, "ObSetInfo SetNicIp: REJECTED (fd {} not open)", fd);
        }
        return err_to_u64(SyscallError::BadF);
    }

    match info_class {
        _ if process::handles(info_class) => process::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if keyboard::handles(info_class) => keyboard::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if fs::handles(info_class) => fs::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if ipc::handles(info_class) => ipc::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if net::handles(info_class) => net::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if registry::handles(info_class) => registry::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if service::handles(info_class) => service::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if power::handles(info_class) => power::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if object::handles(info_class) => object::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if time::handles(info_class) => time::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if session::handles(info_class) => session::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if sam::handles(info_class) => sam::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if display::handles(info_class) => display::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ if font::handles(info_class) => font::dispatch(info_class, fd, entry, buf_ptr, buf_size),
        _ => err_to_u64(SyscallError::Inval),
    }
}

/// Validate the field ranges of an `ObSetInfoClass::DateTime` payload.
///
/// `year` is a two-digit Gregorian year (0–99, interpreted as 2000–2099), so
/// every year divisible by 4 in range is a leap year.
pub fn validate_datetime(second: u8, minute: u8, hour: u8, day: u8, month: u8, year: u8) -> bool {
    if month < 1 || month > 12 {
        return false;
    }
    if day < 1 || day > 31 {
        return false;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return false;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if year % 4 == 0 {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    day <= max_day
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

pub fn register_ob_set_tests() {
    use crate::{test_case, test_eq, test_true};

    // #745: a range that starts inside the heap region but is not fully inside
    // this process's break must be rejected, not accepted through the USER
    // window shortcut (that path wrote past the break and panicked).
    test_case!("ob_user_ptr_past_heap_break_rejected", {
        let (base, brk) = crate::scheduler::current_process_heap_range();
        // The suite also runs from kernel threads, which have no heap.
        if base != 0 && brk > base {
            test_true!(crate::syscall::util::is_user_ptr_valid(base, 8));
            test_true!(!crate::syscall::util::is_user_ptr_valid(brk, 8));
            test_true!(!crate::syscall::util::is_user_ptr_valid(brk + 0x1000, 8));
            // A range that starts before the break but ends past it is rejected.
            test_true!(!crate::syscall::util::is_user_ptr_valid(brk - 4, 8));
        }
    });

    // #45: default permissions for newly created files.
    test_case!("file_default_permissions_by_extension", {
        use fs::default_file_mode;
        test_eq!(default_file_mode("C:\\A.NXE"), Some(0o755));
        test_eq!(default_file_mode("c:\\dir\\a.TxT"), Some(0o644));
        test_eq!(default_file_mode("a.toml"), Some(0o644));
        test_eq!(default_file_mode("a.bin"), None);
        test_eq!(default_file_mode("noext"), None);
        test_eq!(default_file_mode("a."), None);
    });

    test_case!("file_default_permissions_registry_override", {
        fn permission_key() -> Option<u64> {
            let mut key = crate::cm::cm_hive_root_native_id("\\Registry\\Machine\\Software")?;
            for part in ["NeoDOS", "Security", "FilePermissions"] {
                key = crate::cm::cm_open_key(key, part)
                    .or_else(|_| crate::cm::cm_create_key(key, part))
                    .ok()?;
            }
            Some(key)
        }

        // A unique extension keeps the override from affecting other tests.
        if let Some(key) = permission_key() {
            let mode = 0o600u32;
            let ok = crate::cm::cm_set_value(
                key,
                "t45",
                crate::cm::hive::REG_DWORD,
                &mode.to_le_bytes(),
            ).is_ok();
            test_true!(ok);
            test_eq!(fs::default_file_mode("X.T45"), Some(mode));
            let _ = crate::cm::cm_delete_value(key, "t45");
        }
    });

    test_case!("file_create_descriptor_selection", {
        use crate::security::access::se_access_check;
        use crate::security::acl::{ACCESS_EXECUTE, ACCESS_READ};
        use crate::security::sid::sid_builtin_user;
        use crate::security::token::Token;

        let token = Token::new(sid_builtin_user(), false);
        // New .txt: 0644 has no execute rights for the owner.
        let txt = fs::new_file_descriptor("C:\\A.TXT", false, None, &token);
        test_true!(se_access_check(&token, Some(&txt), ACCESS_READ));
        test_true!(!se_access_check(&token, Some(&txt), ACCESS_EXECUTE));
        // Unknown extension inherits the parent/default descriptor (full owner).
        let bin = fs::new_file_descriptor("C:\\A.BIN", false, None, &token);
        test_true!(se_access_check(&token, Some(&bin), ACCESS_EXECUTE));
        // An existing .txt is not re-permissioned on truncate.
        let existing = fs::new_file_descriptor("C:\\A.TXT", true, None, &token);
        test_true!(se_access_check(&token, Some(&existing), ACCESS_EXECUTE));
    });

    test_case!("ob_set_empty_payload_classes", {
        use crate::object::types::ObSetInfoClass as C;
        // No-payload classes accept a null/empty buffer (Ring 3 calls these
        // with an empty slice). SocketListen/SocketClose were previously
        // rejected with EINVAL before the handler ran.
        test_true!(set_info_allows_empty_payload(C::SocketListen as u32));
        test_true!(set_info_allows_empty_payload(C::SocketClose as u32));
        test_true!(set_info_allows_empty_payload(C::FileDelete as u32));
        test_true!(set_info_allows_empty_payload(C::SetForegroundProcess as u32));
        // Power shutdown/reboot carry no payload; the userland wrappers pass an
        // empty slice (#510).
        test_true!(set_info_allows_empty_payload(C::PowerShutdown as u32));
        test_true!(set_info_allows_empty_payload(C::PowerReboot as u32));
        // #952: optional-payload classes must reach their handlers as well.
        for c in [
            C::TimerStart, C::TimerCancel, C::SemaphoreRelease,
            C::SectionMapView, C::ServiceStart, C::ServiceStop,
            C::ServiceRestart, C::FsckRepair,
        ] {
            test_true!(set_info_allows_empty_payload(c as u32));
        }
        // Payload-carrying classes still require a non-empty, valid buffer.
        test_true!(!set_info_allows_empty_payload(C::SectionUnmapView as u32));
        test_true!(!set_info_allows_empty_payload(C::FileSeek as u32));
        test_true!(!set_info_allows_empty_payload(C::SocketSend as u32));
        test_true!(!set_info_allows_empty_payload(C::SocketConnect as u32));
        test_true!(!set_info_allows_empty_payload(C::SocketBind as u32));
        test_true!(!set_info_allows_empty_payload(C::SetNicIp as u32));
    });

    test_case!("socket_close_releases_handle_and_ob", {
        use crate::handle::HandleEntry;
        use crate::net::types::SocketType;
        use crate::object::ObType;
        // #1034: 300 open/close cycles must reuse the same fd slot and destroy
        // the Ob object instead of leaking entries until the table is full.
        for i in 0..300u32 {
            let socket_id = crate::net::socket::socket_alloc(SocketType::Udp)
                .ok_or("socket_alloc failed")?;
            let name = alloc::format!("\\Socket\\__close_test_{}", i);
            let ob_id = crate::object::ob_create_object(
                ObType::Socket, &name, socket_id as u64, 0, None,
            ).map_err(|_| "ob_create failed")?;
            let (fd, entry) = {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                let ep = lock.find_eprocess_mut(0).ok_or("no boot eprocess")?;
                let entry = HandleEntry::ob_object(ob_id, 0);
                let fd = ep.handle_table.alloc_handle(entry).ok_or("fd table exhausted")?;
                (fd, entry)
            };
            let rc = net::dispatch(
                ObSetInfoClass::SocketClose as u32,
                fd,
                entry,
                0,
                0,
            );
            test_eq!(rc, 0);
            {
                let s = crate::scheduler::current_scheduler();
                let lock = s.lock();
                let ep = lock.find_eprocess(0).ok_or("no boot eprocess")?;
                test_true!(!ep.handle_table.get(fd).is_open());
            }
            test_true!(crate::object::ob_lookup(ob_id).is_none());
        }
    });

    test_case!("ob_set_datetime_accepts_valid", {
        test_true!(validate_datetime(0, 0, 0, 1, 1, 0));
        test_true!(validate_datetime(59, 59, 23, 29, 2, 24)); // 2024-02-29
        test_true!(validate_datetime(60, 0, 12, 31, 12, 99)); // leap second
    });

    test_case!("ob_set_datetime_rejects_invalid", {
        test_true!(!validate_datetime(0, 0, 24, 1, 1, 0)); // hour
        test_true!(!validate_datetime(0, 60, 0, 1, 1, 0)); // minute
        test_true!(!validate_datetime(0, 0, 0, 0, 1, 0)); // day 0
        test_true!(!validate_datetime(0, 0, 0, 1, 0, 0)); // month 0
        test_true!(!validate_datetime(0, 0, 0, 1, 13, 0)); // month 13
        test_true!(!validate_datetime(0, 0, 0, 30, 2, 24)); // Feb 30
        test_true!(!validate_datetime(0, 0, 0, 29, 2, 23)); // 2023 not leap
        test_true!(!validate_datetime(0, 0, 0, 31, 4, 24)); // Apr 31
    });

    // #487: hostname normalization/validation for `SetHostname`.
    test_case!("ob_set_hostname_validation", {
        test_true!(net::validate_hostname("neodos-pc").is_ok());
        test_true!(net::validate_hostname("neodos-525400123456").is_ok());
        test_true!(net::validate_hostname("host.example.com").is_ok());
        test_true!(net::validate_hostname("_svc-1").is_ok());
        test_true!(net::validate_hostname("x").is_ok());
        test_true!(net::validate_hostname("neodos-pc\0").is_ok());
        test_true!(net::validate_hostname("").is_err());
        test_true!(net::validate_hostname("-bad").is_err());
        test_true!(net::validate_hostname("bad-").is_err());
        test_true!(net::validate_hostname("has space").is_err());
        test_true!(net::validate_hostname("bad!char").is_err());
        test_true!(net::validate_hostname("a/b").is_err());
    });

    test_case!("neodos06_ob_class_coverage", {
        // Complete coverage guard (NEODOS-06/#636, CH-06/#510, AUD-006/#526):
        // every ObInfoClass variant must be routed by a query domain.
        // Bump the upper bound when a new variant is appended.
        for c in 0..=crate::object::types::ObInfoClass::PowerPlanInfo as u32 {
            test_true!(crate::syscall::ob::query::info_class_handled(c));
        }
        for c in (55..=61u32).chain([63, 64, 65, 66, 67, 68]) {
            test_true!(crate::syscall::ob::query::info_class_handled(c));
        }
        // Every defined ObSetInfoClass variant must be routed.
        for c in [
            0u32, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
            22, 23, 24, 25, 26, 27, 28, 29, 33, 34, 35, 36, 37, 38, 39, 41, 42, 43, 44, 45,
            46, 47, 49, 50, 51, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69,
            70, 71, 72, 73, 74, 75, 76, 77, 78,
        ] {
            test_true!(set_class_handled(c));
        }
    });

    test_case!("power_plan_abi_layout", {
        use crate::object::types::{ObPowerPlanInfo, ObPowerPolicyUpdate};
        use crate::test_eq;
        // ABI-stable payloads shared with libneodos.
        test_eq!(core::mem::size_of::<ObPowerPlanInfo>(), 64);
        test_eq!(core::mem::size_of::<ObPowerPolicyUpdate>(), 8);
        // The plan classes carry a payload; they must not be added to the
        // empty-payload allowlist.
        test_true!(!set_info_allows_empty_payload(
            crate::object::types::ObSetInfoClass::PowerSetPlan as u32
        ));
        test_true!(!set_info_allows_empty_payload(
            crate::object::types::ObSetInfoClass::PowerSetPolicy as u32
        ));
    });

    test_case!("flush_file_requires_write_access", {
        test_true!(fs::flush_access_allowed(crate::security::acl::ACCESS_WRITE));
        test_true!(!fs::flush_access_allowed(crate::security::acl::ACCESS_READ));
    });

    process::register_tests();
    sam::register_tests();

    // #491: the RTC-write ACK guard lives in `time` (the module that already
    // owns the `rtc_bridge` dependency).
    time::register_tests();
}
// ═══════════════════════════════════════════════════════════════════════
// OB-014: ObEnum — RAX=64
// ═══════════════════════════════════════════════════════════════════════
