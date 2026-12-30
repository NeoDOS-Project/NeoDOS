//! Ob set — user-mode display map/present/free (#465).

use crate::display::{self, DamageRect, DisplayError, DisplayMap, DisplayPresent};
use crate::object::types::ObSetInfoClass;
use crate::syscall::{copy_from_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObSetInfoClass::DisplayMapBuffer as u32
        || info_class == ObSetInfoClass::DisplayPresent as u32
        || info_class == ObSetInfoClass::DisplayFreeBuffer as u32
}

fn map_err(e: DisplayError) -> SyscallError {
    match e {
        DisplayError::InvalidParam => SyscallError::Inval,
        DisplayError::NoMem => SyscallError::NoMem,
        DisplayError::Busy => SyscallError::Busy,
        DisplayError::NoDev => SyscallError::NoDev,
        DisplayError::Permission => SyscallError::Acces,
    }
}

fn authorize(
    entry: crate::handle::HandleEntry,
    desired_access: u32,
) -> Result<(), SyscallError> {
    let obj = crate::object::ob_lookup(entry.object_id).ok_or(SyscallError::BadF)?;
    if obj.obj_type != crate::object::ObType::Display {
        return Err(SyscallError::Inval);
    }
    if entry.access & desired_access != desired_access {
        return Err(SyscallError::Acces);
    }
    let token = crate::security::current_token();
    if !crate::object::ob_check_access(entry.object_id, &token, desired_access) {
        return Err(SyscallError::Acces);
    }
    Ok(())
}

fn caller_context() -> Option<(u32, u64, u8)> {
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let lock = s.lock();
        let ep = lock.current_eprocess()?;
        Some((ep.pid, ep.address_space.root, ep.vt_num))
    })
}

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    match info_class {
        x if x == ObSetInfoClass::DisplayMapBuffer as u32 => {
            if let Err(e) = authorize(entry, crate::security::acl::ACCESS_WRITE) {
                return err_to_u64(e);
            }
            if buf_size < core::mem::size_of::<DisplayMap>() {
                return err_to_u64(SyscallError::Inval);
            }
            let mut raw = [0u8; 16];
            if copy_from_user(&mut raw, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let map: DisplayMap = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const DisplayMap) };
            let Some((pid, root, vt)) = caller_context() else {
                return err_to_u64(SyscallError::Inval);
            };
            match display::map_surface(pid, root, vt, map.width, map.height, map.format) {
                Ok(va) => va,
                Err(e) => err_to_u64(map_err(e)),
            }
        }
        x if x == ObSetInfoClass::DisplayPresent as u32 => {
            if let Err(e) = authorize(entry, crate::security::acl::ACCESS_WRITE) {
                return err_to_u64(e);
            }
            if buf_size < core::mem::size_of::<DisplayPresent>() {
                return err_to_u64(SyscallError::Inval);
            }
            let mut raw = [0u8; 24];
            if copy_from_user(&mut raw, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let p: DisplayPresent =
                unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const DisplayPresent) };
            if p.flags & !1 != 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let rect = if p.flags & 1 != 0 {
                Some(DamageRect { x: p.x, y: p.y, width: p.width, height: p.height })
            } else {
                None
            };
            let pid = crate::scheduler::current_pid();
            match display::present(pid, rect) {
                Ok(()) => 0,
                Err(e) => err_to_u64(map_err(e)),
            }
        }
        x if x == ObSetInfoClass::DisplayFreeBuffer as u32 => {
            if let Err(e) = authorize(entry, crate::security::acl::ACCESS_WRITE) {
                return err_to_u64(e);
            }
            let Some((pid, root, _vt)) = caller_context() else {
                return err_to_u64(SyscallError::Inval);
            };
            match display::free_buffer(pid, root) {
                Ok(()) => 0,
                Err(e) => err_to_u64(map_err(e)),
            }
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
