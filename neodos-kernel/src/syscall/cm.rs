use super::Registers;
use super::{err_to_u64, SyscallError};
use crate::cm;
use crate::hal;
use crate::handle::{HandleEntry, alloc_handle};
use crate::scheduler;
use crate::syscall::{copy_user_string, is_user_ptr_valid, current_handle_entry, copy_from_user, copy_to_user};
use crate::log::LogSubsys;
use alloc::string::ToString;

// ═══════════════════════════════════════════════════════════════════════
// Registry syscall handlers (Cm — Configuration Manager)
// RAX 50-59
// ═══════════════════════════════════════════════════════════════════════

/// Split a registry path into `(mount, subkey)` using the longest matching
/// mount prefix with a component boundary. Pure so it can be tested.
pub(super) fn split_mount_path(
    path: &str,
    mounts: &[alloc::string::String],
) -> Option<(alloc::string::String, alloc::string::String)> {
    let mut best: Option<(alloc::string::String, alloc::string::String)> = None;
    for mp in mounts {
        if path.len() > mp.len() + 1
            && path.starts_with(mp.as_str())
            && path.as_bytes().get(mp.len()) == Some(&b'\\')
        {
            let better = best.as_ref().map_or(true, |(p, _)| mp.len() > p.len());
            if better {
                best = Some((mp.clone(), path[mp.len() + 1..].to_string()));
            }
        }
    }
    best
}

/// RAX 50: cm_open_key(path_ptr) -> handle
/// Open a registry key by path under \Registry.
/// First tries direct Ob namespace lookup (for mount points).
/// If not found, resolves through a hive mount point for deep key paths
/// (e.g. \Registry\Machine\System\CurrentControlSet\Services\NeoInit).
/// Returns fd (>=3) on success.
pub(super) fn handler_cm_open_key(regs: Registers) -> u64 {
    let path_ptr = regs.rbx;

    let path = match copy_user_string(path_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    let token = hal::without_interrupts(|| {
        let s = scheduler::current_scheduler();
        let lock = s.lock();
        lock.current_eprocess()
            .map(|ep| ep.token.clone())
            .unwrap_or(crate::security::DEFAULT_SYSTEM_TOKEN.clone())
    });

    // Mount points can also exist as namespace directories created while
    // mounting (`ob_create_directory_tree`), whose native_id is 0. Open the
    // mount object registered in Cm instead, or sub-operations would resolve
    // against the wrong hive.
    let exact_mount = {
        let cm_locked = cm::CM_MANAGER.lock();
        cm_locked
            .hives
            .iter()
            .find(|hm| hm.mount_path.eq_ignore_ascii_case(&path))
            .and_then(|hm| crate::object::ob_lookup(hm.ob_id))
            .map(|o| o.native_id)
    };
    if let Some(native_id) = exact_mount {
        let leaf = path.rsplit('\\').next().unwrap_or(&path);
        if let Ok(ob_id) = crate::object::ob_create_object(
            crate::object::ObType::Key,
            leaf,
            native_id,
            0,
            None,
        ) {
            let entry = HandleEntry::ob_object(ob_id, 1);
            let fd = hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    alloc_handle(&mut ep.handle_table, entry)
                } else {
                    None
                }
            });
            return match fd {
                Some(f) => f as u64,
                None => err_to_u64(SyscallError::NoMem),
            };
        }
    }

    // Try direct Ob namespace lookup first (handles other mount points exactly).
    if let Ok(ob_id) = crate::object::ob_open_path(&path, &token, 1) {
        let entry = HandleEntry::ob_object(ob_id, 1);
        let fd = hal::without_interrupts(|| {
            let s = scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.current_eprocess_mut() {
                alloc_handle(&mut ep.handle_table, entry)
            } else {
                None
            }
        });
        return match fd {
            Some(f) => f as u64,
            None => err_to_u64(SyscallError::NoMem),
        };
    }

    // Not found as a direct namespace entry — resolve through hive mount points.
    // Several mounts can be prefixes of the same path (`\Registry\Machine` and
    // `\Registry\Machine\Software`); the **longest** one owns the key.
    let (mount_path, subkey_path) = {
        let cm_locked = cm::CM_MANAGER.lock();
        let mounts: alloc::vec::Vec<alloc::string::String> =
            cm_locked.hives.iter().map(|h| h.mount_path.clone()).collect();
        drop(cm_locked);
        match split_mount_path(&path, &mounts) {
            Some(pair) => {
                kdebug!(LogSubsys::Cm, "mount='{}' subkey='{}'", pair.0, pair.1);
                pair
            }
            None => return err_to_u64(SyscallError::NoEnt),
        }
    };

    if subkey_path.is_empty() {
        return err_to_u64(SyscallError::NoEnt);
    }

    // Get the hive's native_id directly from the mount point, bypassing
    // the Ob namespace security check (the mount was already validated).
    let mount_native_id = {
        let cm_locked = cm::CM_MANAGER.lock();
        let native = cm_locked.hives.iter()
            .find(|hm| hm.mount_path == mount_path)
            .and_then(|hm| crate::object::ob_lookup(hm.ob_id))
            .map(|o| o.native_id);
        match native {
            Some(id) => id,
            None => return err_to_u64(SyscallError::NoEnt),
        }
    };

    // Resolve the subkey path within the hive
    kdebug!(LogSubsys::Cm, "mount_native_id={} subkey='{}'", mount_native_id, subkey_path);
    match cm::cm_open_key(mount_native_id, &subkey_path) {
        Ok(subkey_native_id) => {
            let leaf_name = subkey_path.rsplit('\\').next().unwrap_or(&subkey_path);
            match crate::object::ob_create_object(
                crate::object::ObType::Key,
                leaf_name,
                subkey_native_id,
                0,
                None,
            ) {
                Ok(ob_id) => {
                    let entry = HandleEntry::ob_object(ob_id, 1);
                    let fd = hal::without_interrupts(|| {
                        let s = scheduler::current_scheduler();
                        let mut lock = s.lock();
                        if let Some(ep) = lock.current_eprocess_mut() {
                            alloc_handle(&mut ep.handle_table, entry)
                        } else {
                            None
                        }
                    });
                    match fd {
                        Some(f) => f as u64,
                        None => err_to_u64(SyscallError::NoMem),
                    }
                }
                Err(_) => err_to_u64(SyscallError::NoMem),
            }
        }
        Err(()) => err_to_u64(SyscallError::NoEnt),
    }
}

/// RAX 51: cm_create_key(fd, name_ptr) -> handle
/// Create a subkey under the key referenced by fd.
pub(super) fn handler_cm_create_key(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;
    let name_ptr = regs.rcx;

    let name = match copy_user_string(name_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    // Get the ObObject's native_id (which encodes hive_idx + cell_idx)
    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    match cm::cm_create_key(native_id, &name) {
        Ok(new_native_id) => {
            // Create a new ObObject for the subkey
            let ob_id = match crate::object::ob_create_object(
                crate::object::ObType::Key,
                &name,
                new_native_id,
                0,
                None,
            ) {
                Ok(id) => id,
                Err(_) => return err_to_u64(SyscallError::NoMem),
            };
            let new_entry = HandleEntry::ob_object(ob_id, 1);
            let new_fd = hal::without_interrupts(|| {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.current_eprocess_mut() {
                    alloc_handle(&mut ep.handle_table, new_entry)
                } else {
                    None
                }
            });
            match new_fd {
                Some(f) => f as u64,
                None => err_to_u64(SyscallError::NoMem),
            }
        }
        Err(cm::CmError::Denied) => err_to_u64(SyscallError::Perm),
        Err(cm::CmError::AlreadyExists) => err_to_u64(SyscallError::Exist),
        Err(cm::CmError::NotFound) => err_to_u64(SyscallError::NoEnt),
        Err(cm::CmError::NoMemory) => err_to_u64(SyscallError::NoMem),
    }
}

/// RAX 52: cm_query_value(fd, name_ptr, buf_ptr, buf_len) -> size
/// Query a value on the key referenced by fd.
pub(super) fn handler_cm_query_value(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;
    let name_ptr = regs.rcx;
    let buf_ptr = regs.rdx;
    let buf_len = regs.r8 as usize;

    let name = match copy_user_string(name_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    match cm::cm_query_value(native_id, &name) {
        Ok(val) => {
            let data = &val.data;
            let total_size = 8 + data.len(); // type(u32) + len(u32) + data

            if buf_ptr != 0 && buf_len >= 8 {
                // Write value type + data size to the user buffer
                let header = [
                    (val.value_type & 0xFF) as u8,
                    ((val.value_type >> 8) & 0xFF) as u8,
                    ((val.value_type >> 16) & 0xFF) as u8,
                    ((val.value_type >> 24) & 0xFF) as u8,
                    (data.len() & 0xFF) as u8,
                    ((data.len() >> 8) & 0xFF) as u8,
                    ((data.len() >> 16) & 0xFF) as u8,
                    ((data.len() >> 24) & 0xFF) as u8,
                ];

                let copy_len = if buf_len >= total_size { total_size } else { buf_len };

                if is_user_ptr_valid(buf_ptr, copy_len as u64) {
                    if copy_to_user(buf_ptr, &header).is_err() {
                        return err_to_u64(SyscallError::Fault);
                    }
                    if copy_len > 8 && buf_len >= 8 + data.len() {
                        let data_copy = &data[..core::cmp::min(data.len(), buf_len - 8)];
                        if copy_to_user(buf_ptr + 8, data_copy).is_err() {
                            return err_to_u64(SyscallError::Fault);
                        }
                    }
                }
            }

            total_size as u64
        }
        Err(_) => err_to_u64(SyscallError::NoEnt),
    }
}

/// RAX 53: cm_set_value(fd, name_ptr, value_type, data_ptr, data_len)
/// Set a value on the key referenced by fd.
pub(super) fn handler_cm_set_value(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;
    let name_ptr = regs.rcx;
    let value_type = regs.rdx as u32;
    let data_ptr = regs.r8;
    let data_len = regs.r9 as usize;

    if data_len > crate::cm::hive::types::MAX_VALUE_DATA {
        return err_to_u64(SyscallError::Inval);
    }

    let name = match copy_user_string(name_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    // Validate user data pointer
    if data_ptr != 0 && data_len > 0 && !is_user_ptr_valid(data_ptr, data_len as u64) {
        return err_to_u64(SyscallError::Fault);
    }

    let mut data = alloc::vec::Vec::with_capacity(data_len);
    if data_len > 0 {
        data.resize(data_len, 0u8);
        if copy_from_user(&mut data, data_ptr).is_err() {
            return err_to_u64(SyscallError::Fault);
        }
    }

    match cm::cm_set_value(native_id, &name, value_type, &data) {
        Ok(()) => 0,
        Err(cm::CmError::Denied) => err_to_u64(SyscallError::Perm),
        Err(cm::CmError::NotFound) => err_to_u64(SyscallError::NoEnt),
        Err(_) => err_to_u64(SyscallError::NoMem),
    }
}

/// Length in bytes required to return an enumeration name (capped at 255
/// bytes plus the trailing NUL).
pub(crate) fn enum_name_len(name: &str) -> usize {
    core::cmp::min(name.len(), 255) + 1
}

/// Write a NUL-terminated enumeration name into `buf`. A short buffer returns
/// `Inval` and is left untouched, so callers never see a partial name (#1015).
pub(crate) fn write_enum_name(name: &str, buf: &mut [u8]) -> Result<usize, SyscallError> {
    let len = core::cmp::min(name.len(), 255);
    let needed = len + 1;
    if buf.len() < needed {
        return Err(SyscallError::Inval);
    }
    buf[..len].copy_from_slice(&name.as_bytes()[..len]);
    buf[len] = 0;
    Ok(needed)
}

/// Copy an enumeration result to the user buffer, enforcing `buf_len` before
/// any write so adjacent user bytes are never overwritten.
fn enum_name_to_user(name: &str, buf_ptr: u64, buf_len: usize) -> u64 {
    let needed = enum_name_len(name);
    if buf_len < needed {
        return err_to_u64(SyscallError::Inval);
    }
    if !is_user_ptr_valid(buf_ptr, needed as u64) {
        return err_to_u64(SyscallError::Fault);
    }
    let mut out = [0u8; 256];
    let n = match write_enum_name(name, &mut out[..needed]) {
        Ok(n) => n,
        Err(e) => return err_to_u64(e),
    };
    if copy_to_user(buf_ptr, &out[..n]).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    n as u64
}

/// RAX 54: cm_enum_key(fd, index, buf_ptr, buf_len) -> length incl. NUL, 0 at end
/// Enumerate subkeys of the key referenced by fd. Returns `EINVAL` when the
/// user buffer is too small for the NUL-terminated key name.
pub(super) fn handler_cm_enum_key(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;
    let index = regs.rcx as u32;
    let buf_ptr = regs.rdx;
    let buf_len = regs.r8 as usize;

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    match cm::cm_enum_key(native_id, index) {
        Ok(name) => enum_name_to_user(&name, buf_ptr, buf_len),
        Err(_) => 0, // No more entries
    }
}

/// RAX 55: cm_enum_value(fd, index, buf_ptr, buf_len) -> length incl. NUL, 0 at end
/// Enumerate values of the key referenced by fd. Returns `EINVAL` when the
/// user buffer is too small for the NUL-terminated value name.
pub(super) fn handler_cm_enum_value(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;
    let index = regs.rcx as u32;
    let buf_ptr = regs.rdx;
    let buf_len = regs.r8 as usize;

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    match cm::cm_enum_value(native_id, index) {
        Ok(name) => enum_name_to_user(&name, buf_ptr, buf_len),
        Err(_) => 0,
    }
}

/// RAX 56: cm_delete_key(fd)
pub(super) fn handler_cm_delete_key(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    match cm::cm_delete_key(native_id) {
        Ok(()) => 0,
        Err(cm::CmError::Denied) => err_to_u64(SyscallError::Perm),
        Err(cm::CmError::NotFound) => err_to_u64(SyscallError::NoEnt),
        Err(_) => err_to_u64(SyscallError::Inval),
    }
}

/// RAX 57: cm_flush_key(fd)
pub(super) fn handler_cm_flush_key(regs: Registers) -> u64 {
    let fd = regs.rbx as u8;

    // A hive flush persists every dirty key in the hive (including Services);
    // non-admin callers must not be able to force persistence of changes they
    // would not otherwise be authorized to make (#937).
    if !crate::syscall::is_current_admin() {
        return err_to_u64(SyscallError::Perm);
    }

    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    let native_id = match entry.native_id() {
        Some(id) => id,
        None => return err_to_u64(SyscallError::Inval),
    };

    match cm::cm_flush_key(native_id) {
        Ok(()) => 0,
        Err(_) => err_to_u64(SyscallError::Io),
    }
}

/// RAX 58: cm_load_hive(name_ptr, mount_point_ptr) [admin]
pub(super) fn handler_cm_load_hive(regs: Registers) -> u64 {
    let name_ptr = regs.rbx;
    let mount_ptr = regs.rcx;

    let name = match copy_user_string(name_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };
    let mount = match copy_user_string(mount_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    match cm::cm_load_hive(&name, &mount) {
        Ok(()) => 0,
        Err(_) => err_to_u64(SyscallError::Exist),
    }
}

/// RAX 59: cm_unload_hive(mount_point_ptr) [admin]
pub(super) fn handler_cm_unload_hive(regs: Registers) -> u64 {
    let mount_ptr = regs.rbx;

    let mount = match copy_user_string(mount_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    match cm::cm_unload_hive(&mount) {
        Ok(()) => 0,
        Err(_) => err_to_u64(SyscallError::NoEnt),
    }
}
