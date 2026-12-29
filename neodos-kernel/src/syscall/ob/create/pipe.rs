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
            // Acquire the two handle-owned Ob references before publishing
            // anything; the creation reference remains until commit/rollback.
            let mut ob_refs = 1u32; // creation reference
            for _ in 0..2 {
                if crate::object::ob_reference(ob_id).is_err() {
                    for _ in 0..ob_refs {
                        let _ = crate::object::ob_close_object(ob_id);
                    }
                    return err_to_u64(SyscallError::NoMem);
                }
                ob_refs += 1;
            }
            let read_entry = crate::handle::HandleEntry {
                object_id: ob_id,
                offset: 0,
                access: 1,
                pipe_end: 1,
            };
            let write_entry = crate::handle::HandleEntry {
                object_id: ob_id,
                offset: 1,
                access: 2,
                pipe_end: 2,
            };
            // Publish both handles under the scheduler lock only after both
            // pipe endpoint references are reserved. On failure nothing is
            // published and all Ob references are rolled back.
            let pair = crate::hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                let ep = lock.current_eprocess_mut()?;
                ep.handle_table.alloc_two_handles_with(
                    read_entry,
                    write_entry,
                    || {
                        if !crate::object::pipe::PIPE_MANAGER.inc_read_ref(pipe_id) {
                            return false;
                        }
                        if !crate::object::pipe::PIPE_MANAGER.inc_write_ref(pipe_id) {
                            crate::object::pipe::PIPE_MANAGER.rollback_read_ref(pipe_id);
                            return false;
                        }
                        true
                    },
                )
            });
            let Some((rfd, wfd)) = pair else {
                for _ in 0..ob_refs {
                    let _ = crate::object::ob_close_object(ob_id);
                }
                return err_to_u64(SyscallError::NoMem);
            };
            let (rfd, wfd) = (rfd as u64, wfd as u64);
            let mut out = [0u8; 16];
            out[..8].copy_from_slice(&rfd.to_ne_bytes());
            out[8..].copy_from_slice(&wfd.to_ne_bytes());
            if copy_to_user(fds_out, &out).is_err() {
                // Roll back both published handles/refs and the creation ref;
                // the caller must not be left with undisclosed fds.
                for fd in [rfd as u8, wfd as u8] {
                    let mut entry = crate::syscall::take_current_handle_if_object(fd, ob_id);
                    if entry.is_open() {
                        entry.close();
                    }
                }
                let _ = crate::object::ob_close_object(ob_id);
                return err_to_u64(SyscallError::Fault);
            }
            // Drop the creation reference; the two handles own the survivors.
            let _ = crate::object::ob_close_object(ob_id);
            rfd
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
