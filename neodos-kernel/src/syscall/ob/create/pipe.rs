//! Ob create — pipe objects (paired read/write handles).

use crate::syscall::{err_to_u64, SyscallError, copy_to_user};
use crate::scheduler;
use crate::syscall::ob_err_to_syscall;
use crate::syscall::util::is_user_ptr_writable;

pub(super) fn handles(obj_type: crate::object::ObType) -> bool {
    obj_type == crate::object::ObType::Pipe
}

/// Dispatch the `pipe` object kinds.
pub(super) fn dispatch(
    obj_type: crate::object::ObType,
    path_str: &str,
    fds_out: u64,
    _attrs: u64,
) -> u64 {
    match obj_type {
        crate::object::ObType::Pipe => {
            if fds_out == 0 || !is_user_ptr_writable(fds_out, 16) {
                return err_to_u64(SyscallError::Fault);
            }
            let ob_id = match crate::object::ob_create_object_path(
                &path_str, obj_type, 0, Some(&crate::object::pipe::PIPE_OPS),
            ) {
                Ok(id) => id,
                Err(e) => return err_to_u64(ob_err_to_syscall(e)),
            };
            let pipe_id = match crate::object::ob_lookup(ob_id) {
                Some(obj) => obj.native_id as u16,
                None => {
                    let _ = crate::object::ob_close_object(ob_id);
                    return err_to_u64(SyscallError::BadF);
                }
            };
            let read_entry = crate::handle::HandleEntry {
                object_id: ob_id,
                offset: 0,
                access: 1,
            };
            let write_entry = crate::handle::HandleEntry {
                object_id: ob_id,
                offset: 1,
                access: 2,
            };
            let (rfd, wfd) = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    match crate::handle::alloc_two_handles(&mut ep.handle_table, read_entry, write_entry) {
                        Some((r, w)) => {
                            crate::object::pipe::PIPE_MANAGER.inc_read_ref(pipe_id);
                            crate::object::pipe::PIPE_MANAGER.inc_write_ref(pipe_id);
                            (r as u64, w as u64)
                        }
                        None => (0u64, 0u64)
                    }
                } else {
                    (0u64, 0u64)
                }
            });
            if rfd == 0 {
                let _ = crate::object::ob_close_object(ob_id);
                return err_to_u64(SyscallError::NoMem);
            }
            // Transfer the creation reference to one Ob reference per handle.
            if crate::object::ob_reference(ob_id).is_err()
                || crate::object::ob_reference(ob_id).is_err()
            {
                for fd in [rfd as u8, wfd as u8] {
                    let mut entry = crate::syscall::take_current_handle_if_object(fd, ob_id);
                    if entry.is_open() {
                        entry.close();
                    }
                }
                let _ = crate::object::ob_close_object(ob_id);
                return err_to_u64(SyscallError::NoMem);
            }
            let _ = crate::object::ob_close_object(ob_id);
            let mut out = [0u8; 16];
            out[..8].copy_from_slice(&rfd.to_ne_bytes());
            out[8..].copy_from_slice(&wfd.to_ne_bytes());
            if copy_to_user(fds_out, &out).is_err() {
                // Roll back both published handles/refs; the caller must not be
                // left with undisclosed fds when the output copy faults.
                for fd in [rfd as u8, wfd as u8] {
                    let mut entry = crate::syscall::take_current_handle_if_object(fd, ob_id);
                    if entry.is_open() {
                        entry.close();
                    }
                }
                return err_to_u64(SyscallError::Fault);
            }
            rfd
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
