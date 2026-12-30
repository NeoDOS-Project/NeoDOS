//! Ob query — relative mouse events (`MousePoll = 66`).
//!
//! Non-blocking drain of the caller's VT mouse ring. Each output entry is a
//! 16-byte `MouseEvent`; returns the number of bytes written (0 when empty).

use alloc::vec::Vec;
use crate::input::mouse::MouseEvent;
use crate::object::types::ObInfoClass;
use crate::syscall::{copy_to_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::MousePoll as u32
}

fn ev_bytes(ev: &MouseEvent) -> &[u8] {
    // SAFETY: MouseEvent is #[repr(C)] Copy and exactly 16 bytes.
    unsafe {
        core::slice::from_raw_parts(ev as *const MouseEvent as *const u8, core::mem::size_of::<MouseEvent>())
    }
}

fn drain(ring: &crate::input::mouse::MouseEventRing, max: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(max * core::mem::size_of::<MouseEvent>());
    let mut n = 0usize;
    while n < max {
        match ring.pop() {
            Some(ev) => {
                out.extend_from_slice(ev_bytes(&ev));
                n += 1;
            }
            None => break,
        }
    }
    out
}

pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    if info_class != ObInfoClass::MousePoll as u32 {
        return err_to_u64(SyscallError::Inval);
    }
    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(o) => o,
        None => return err_to_u64(SyscallError::BadF),
    };
    if obj.obj_type != crate::object::ObType::Mouse {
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

    let vt = crate::scheduler::current_vt_num() as usize;
    let ring = match crate::input::manager::mouse_ring_for(vt) {
        Some(r) => r,
        None => return err_to_u64(SyscallError::Inval),
    };
    let evsz = core::mem::size_of::<MouseEvent>();
    let max = buf_size / evsz;
    if max == 0 {
        return err_to_u64(SyscallError::Inval);
    }
    let out = drain(ring, max);
    if out.is_empty() {
        return 0;
    }
    if copy_to_user(buf_ptr, &out).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    out.len() as u64
}
