//! Ob syscall handlers — modular split (re-exports)
pub mod types;
pub mod open;
pub mod create;
pub mod query;
pub mod set;
pub mod r#enum;
pub mod wait;
pub mod destroy;

pub use types::*;
// Re-export handlers for SSDT registration (pub(super) in submodules)
pub use open::handler_ob_open;
pub use create::handler_ob_create;
pub use query::handler_ob_query_info;
pub use query::register_ob_stats_tests;
pub use set::handler_ob_set_info;
pub use set::register_ob_set_tests;
pub use r#enum::handler_ob_enum;
pub use wait::handler_ob_wait;
pub use wait::register_ob_wait_tests;
pub use destroy::handler_ob_destroy;

// Snapshot and service remain in mod.rs (not split per spec, kept for minimal change)
use crate::syscall::{err_to_u64, SyscallError, copy_from_user, copy_to_user};
use crate::syscall::util::is_user_ptr_valid;

const SNAPSHOT_OP_CREATE: u32 = 0;
const SNAPSHOT_OP_RESTORE: u32 = 1;
const SNAPSHOT_OP_LIST: u32 = 2;
const SNAPSHOT_OP_PURGE: u32 = 3;
const SNAPSHOT_OP_DELETE: u32 = 4;
const SNAPSHOT_OP_EXTRACT: u32 = 5;

const SERVICE_CONTROL_START: u32 = 0;
const SERVICE_CONTROL_STOP: u32 = 1;
const SERVICE_CONTROL_RESTART: u32 = 2;
const SERVICE_CONTROL_QUERY_STATUS: u32 = 3;
const SERVICE_CONTROL_SET_CONFIG: u32 = 4;

pub(super) fn handler_ob_snapshot(regs: super::Registers) -> u64 {
    let fd = regs.rbx as u8;
    let op = regs.rcx as u32;
    let buf_ptr = regs.rdx;
    let buf_size = regs.r8 as usize;

    // #764: snapshot LIST/EXTRACT size a kernel buffer from this length, so
    // reject oversized payloads before resolving the drive or allocating.
    if crate::syscall::ob::query::check_ob_io_buf_cap(buf_size).is_err() {
        return err_to_u64(SyscallError::Inval);
    }

    let drive_idx = match crate::syscall::ob::destroy::resolve_handle_drive(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };

    match op {
        SNAPSHOT_OP_CREATE => {
            let id = crate::globals::with_vfs(|vfs| {
                vfs.snapshot_create(drive_idx)
            });
            match id {
                Ok(id) => id,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        SNAPSHOT_OP_RESTORE => {
            if buf_ptr == 0 || buf_size < 8 {
                return err_to_u64(SyscallError::Inval);
            }
            if !is_user_ptr_valid(buf_ptr, 8) {
                return err_to_u64(SyscallError::Fault);
            }
            let mut b = [0u8; 8];
            if copy_from_user(&mut b, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let snapshot_id = u64::from_ne_bytes(b);
            let result = crate::globals::with_vfs(|vfs| {
                vfs.snapshot_restore(drive_idx, snapshot_id)
            });
            match result {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        SNAPSHOT_OP_DELETE => {
            if buf_ptr == 0 || buf_size < 8 {
                return err_to_u64(SyscallError::Inval);
            }
            if !is_user_ptr_valid(buf_ptr, 8) {
                return err_to_u64(SyscallError::Fault);
            }
            let mut b = [0u8; 8];
            if copy_from_user(&mut b, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let snapshot_id = u64::from_ne_bytes(b);
            let result = crate::globals::with_vfs(|vfs| {
                vfs.snapshot_delete(drive_idx, snapshot_id)
            });
            match result {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        SNAPSHOT_OP_EXTRACT => {
            // RDX -> [id: u64][src_len: u32][dst_len: u32][src bytes][dst bytes]
            if buf_ptr == 0 || buf_size < 16 {
                return err_to_u64(SyscallError::Inval);
            }
            if !is_user_ptr_valid(buf_ptr, 16) {
                return err_to_u64(SyscallError::Fault);
            }
            let mut hdr = [0u8; 16];
            if copy_from_user(&mut hdr, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let id = u64::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7]]);
            let src_len = u32::from_ne_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
            let dst_len = u32::from_ne_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
            let total = 16usize.saturating_add(src_len).saturating_add(dst_len);
            if total > buf_size || !is_user_ptr_valid(buf_ptr, total as u64) {
                return err_to_u64(SyscallError::Inval);
            }
            let mut ksrc = alloc::vec::Vec::with_capacity(src_len);
            ksrc.resize(src_len, 0u8);
            if copy_from_user(&mut ksrc, buf_ptr + 16).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let mut kdst = alloc::vec::Vec::with_capacity(dst_len);
            kdst.resize(dst_len, 0u8);
            if copy_from_user(&mut kdst, buf_ptr + 16 + src_len as u64).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let src = match core::str::from_utf8(&ksrc) { Ok(s) => s, Err(_) => return err_to_u64(SyscallError::Inval) };
            let dst = match core::str::from_utf8(&kdst) { Ok(s) => s, Err(_) => return err_to_u64(SyscallError::Inval) };
            match crate::globals::with_vfs(|vfs| vfs.snapshot_extract(drive_idx, id, src, dst)) {
                Ok(bytes) => bytes,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        SNAPSHOT_OP_LIST => {
            if buf_ptr == 0 || buf_size < 24 {
                return err_to_u64(SyscallError::Inval);
            }
            if !is_user_ptr_valid(buf_ptr, buf_size as u64) {
                return err_to_u64(SyscallError::Fault);
            }
            let mut kernel_buf = alloc::vec::Vec::with_capacity(buf_size);
            kernel_buf.resize(buf_size, 0u8);
            let count = crate::globals::with_vfs(|vfs| {
                vfs.snapshot_list(drive_idx, &mut kernel_buf)
            });
            match count {
                Ok(n) => {
                    let copy_bytes = buf_size.min(n * core::mem::size_of::<crate::fs::snapshot::SnapshotEntryRaw>());
                    if copy_to_user(buf_ptr, &kernel_buf[..copy_bytes]).is_err() {
                        return err_to_u64(SyscallError::Fault);
                    }
                    n as u64
                }
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        SNAPSHOT_OP_PURGE => {
            let result = crate::globals::with_vfs(|vfs| {
                vfs.snapshot_purge(drive_idx)
            });
            match result {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Io),
            }
        }
        _ => err_to_u64(SyscallError::NoSys),
    }
}


pub(super) fn handler_ob_service(regs: super::Registers) -> u64 {
    let fd = regs.rbx as u8;
    let control = regs.rcx as u32;
    let buf_ptr = regs.rdx;
    let buf_len = regs.r8 as usize;

    let entry = crate::syscall::current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }
    if entry.object_id == 0 {
        return err_to_u64(SyscallError::Inval);
    }

    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(o) => o,
        None => return err_to_u64(SyscallError::BadF),
    };
    if obj.obj_type != crate::object::ObType::Service {
        return err_to_u64(SyscallError::Inval);
    }

    match control {
        SERVICE_CONTROL_START => {
            let mut sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            match sm.start_service(idx) {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Busy),
            }
        }
        SERVICE_CONTROL_STOP => {
            let timeout_ms = if buf_len >= 4 && buf_ptr != 0 {
                let mut b = [0u8; 4];
                if copy_from_user(&mut b, buf_ptr).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                u32::from_ne_bytes(b)
            } else {
                0
            };
            let mut sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            match sm.stop_service(idx, timeout_ms) {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Busy),
            }
        }
        SERVICE_CONTROL_RESTART => {
            let timeout_ms = if buf_len >= 4 && buf_ptr != 0 {
                let mut b = [0u8; 4];
                if copy_from_user(&mut b, buf_ptr).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                u32::from_ne_bytes(b)
            } else {
                0
            };
            let mut sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            match sm.restart_service(idx, timeout_ms) {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Busy),
            }
        }
        SERVICE_CONTROL_QUERY_STATUS => {
            if buf_ptr == 0 || buf_len < 29 {
                return err_to_u64(SyscallError::Inval);
            }
            if !is_user_ptr_valid(buf_ptr, 29) {
                return err_to_u64(SyscallError::Fault);
            }
            let sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            let svc = &sm.services[idx];
            let status: [u8; 29] = [
                svc.state as u8,
                svc.pid as u8, (svc.pid >> 8) as u8,
                (svc.pid >> 16) as u8, (svc.pid >> 24) as u8,
                svc.exit_count as u8, (svc.exit_count >> 8) as u8,
                (svc.exit_count >> 16) as u8, (svc.exit_count >> 24) as u8,
                svc.last_exit_code as u8, (svc.last_exit_code >> 8) as u8,
                (svc.last_exit_code >> 16) as u8, (svc.last_exit_code >> 24) as u8,
                (svc.last_exit_code >> 32) as u8, (svc.last_exit_code >> 40) as u8,
                (svc.last_exit_code >> 48) as u8, (svc.last_exit_code >> 56) as u8,
                svc.failure_count as u8, (svc.failure_count >> 8) as u8,
                (svc.failure_count >> 16) as u8, (svc.failure_count >> 24) as u8,
                svc.start_tick as u8, (svc.start_tick >> 8) as u8,
                (svc.start_tick >> 16) as u8, (svc.start_tick >> 24) as u8,
                (svc.start_tick >> 32) as u8, (svc.start_tick >> 40) as u8,
                (svc.start_tick >> 48) as u8, (svc.start_tick >> 56) as u8,
            ];
            if copy_to_user(buf_ptr, &status).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            29
        }
        SERVICE_CONTROL_SET_CONFIG => {
            if buf_ptr == 0 || buf_len < 6 {
                return err_to_u64(SyscallError::Inval);
            }
            if !is_user_ptr_valid(buf_ptr, 6) {
                return err_to_u64(SyscallError::Fault);
            }
            let mut cfg = [0u8; 6];
            if copy_from_user(&mut cfg, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let start_type = cfg[0];
            let restart_policy = cfg[1];
            let max_failures = u32::from_ne_bytes([cfg[2], cfg[3], cfg[4], cfg[5]]);

            use crate::services::{ServiceStartType, ServiceRestartPolicy};
            let st = match start_type {
                0 => ServiceStartType::Boot,
                1 => ServiceStartType::System,
                2 => ServiceStartType::Auto,
                3 => ServiceStartType::Demand,
                4 => ServiceStartType::Disabled,
                _ => return err_to_u64(SyscallError::Inval),
            };
            let rp = match restart_policy {
                0 => ServiceRestartPolicy::Never,
                1 => ServiceRestartPolicy::OnCrash,
                2 => ServiceRestartPolicy::Always,
                _ => return err_to_u64(SyscallError::Inval),
            };
            let mut sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            match sm.set_config(idx, st, rp, max_failures) {
                Ok(()) => 0,
                Err(_) => err_to_u64(SyscallError::Inval),
            }
        }
        _ => err_to_u64(SyscallError::NoSys),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// #764 — user-sized allocation boundaries
// ═══════════════════════════════════════════════════════════════════════

pub fn register_ob_boundary_tests() {
    use crate::syscall::{err_to_u64, Registers, SyscallError};
    use crate::{test_case, test_eq, test_true};

    test_case!("ob_io_buf_cap_boundary", {
        let max = crate::syscall::ob::query::MAX_OB_IO_BUF;
        test_eq!(max, 64 * 1024);
        test_true!(crate::syscall::ob::query::check_ob_io_buf_cap(0).is_ok());
        test_true!(crate::syscall::ob::query::check_ob_io_buf_cap(max).is_ok());
        test_true!(crate::syscall::ob::query::check_ob_io_buf_cap(max + 1).is_err());
        // 32 MB fits in the user window but is twice the 16 MB kernel heap.
        test_true!(crate::syscall::ob::query::check_ob_io_buf_cap(32 * 1024 * 1024).is_err());
    });

    test_case!("ob_query_oversized_payload_rejected", {
        // The cap is enforced before the handle lookup, so an invalid fd and
        // pointer still prove the allocation never starts.
        let regs = Registers::new(
            0,
            0,
            crate::object::types::ObInfoClass::ReadContent as u64,
            1,
            32 * 1024 * 1024,
            0,
        );
        test_eq!(
            crate::syscall::ob::query::handler_ob_query_info(regs),
            err_to_u64(SyscallError::Inval)
        );
    });

    test_case!("ob_set_oversized_payload_rejected", {
        let max = crate::syscall::ob::query::MAX_OB_IO_BUF as u64;
        let regs = Registers::new(
            0,
            0,
            crate::object::types::ObSetInfoClass::Security as u64,
            1,
            max + 1,
            0,
        );
        test_eq!(
            crate::syscall::ob::set::handler_ob_set_info(regs),
            err_to_u64(SyscallError::Inval)
        );
    });

    test_case!("ob_snapshot_oversized_payload_rejected", {
        // Snapshot LIST (op 2) used to size its kernel buffer from `buf_size`.
        let regs = Registers::new(0, 0, 2, 1, 32 * 1024 * 1024, 0);
        test_eq!(handler_ob_snapshot(regs), err_to_u64(SyscallError::Inval));
    });

    test_case!("ob_enum_entries_capped", {
        use crate::syscall::ob::r#enum::{clamp_enum_entries, MAX_OB_ENUM_ENTRIES};
        test_eq!(clamp_enum_entries(0), 0);
        test_eq!(clamp_enum_entries(64), 64);
        test_eq!(clamp_enum_entries(MAX_OB_ENUM_ENTRIES), MAX_OB_ENUM_ENTRIES);
        test_eq!(clamp_enum_entries(usize::MAX), MAX_OB_ENUM_ENTRIES);
    });
}
