//! Ob query — user-mode display info (#465).

use crate::display::{self, DisplayError, DisplayInfo};
use crate::object::types::ObInfoClass;
use crate::syscall::{copy_to_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::DisplayInfo as u32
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

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    if info_class != ObInfoClass::DisplayInfo as u32 {
        return err_to_u64(SyscallError::Inval);
    }
    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(o) => o,
        None => return err_to_u64(SyscallError::BadF),
    };
    if obj.obj_type != crate::object::ObType::Display {
        return err_to_u64(SyscallError::Inval);
    }
    let token = crate::security::current_token();
    if entry.access & crate::security::acl::ACCESS_READ == 0
        || !crate::object::ob_check_access(
            entry.object_id,
            &token,
            crate::security::acl::ACCESS_READ,
        )
    {
        return err_to_u64(SyscallError::Acces);
    }
    let sz = core::mem::size_of::<DisplayInfo>();
    if buf_size < sz {
        return err_to_u64(SyscallError::Inval);
    }
    let pid = crate::scheduler::current_pid();
    let info = match display::info(pid) {
        Ok(i) => i,
        Err(e) => return err_to_u64(map_err(e)),
    };
    let bytes = unsafe {
        core::slice::from_raw_parts(&info as *const DisplayInfo as *const u8, sz)
    };
    if copy_to_user(buf_ptr, bytes).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    sz as u64
}
