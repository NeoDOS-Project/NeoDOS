use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::object::{self, ObType};
use crate::object::namespace;
use crate::log::LogSubsys;
use self::super::hive::{Hive, ValueCell};
use self::super::manager::{CM_MANAGER, encode_cell, decode_cell};
use self::super::init::flush_hive_to_vfs;
use self::super::security;
use crate::security::acl::{ACCESS_DELETE, ACCESS_WRITE};
use crate::security::token::Token;

/// Errors that a Cm mutation can report to its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmError {
    /// The caller is not allowed to touch this key.
    Denied,
    /// The key (or its hive) does not exist.
    NotFound,
    /// The hive could not allocate the cell/value.
    NoMemory,
    /// The subkey already exists.
    AlreadyExists,
}

impl From<CmError> for () {
    fn from(_: CmError) {}
}

pub fn cm_load_hive(name: &str, mount_path: &str) -> Result<(), ()> {
    // Reserve the path, capacity and stable hive id atomically before doing
    // any slow VFS/namespace work, so concurrent loaders cannot race (#982).
    let reservation = {
        let mut cm = CM_MANAGER.lock();
        cm.reserve_mount(mount_path).ok_or(())?
    };

    let hive = {
        let file_path = alloc::format!("C:\\System\\Registry\\{}.hiv", name);
        crate::globals::with_vfs(|vfs| {
            let (drive_idx, node) = vfs.resolve_path(&file_path).ok()?;
            let size = node.size as usize;
            if size < 16 { return None; }
            let mut buf = alloc::vec![0u8; size];
            let read = vfs.read(drive_idx, node.inode, 0, &mut buf).ok()?;
            buf.truncate(read);
            let mut hive = Hive::deserialize(&buf).ok()?;
            hive.name = name.to_string();
            Some(hive)
        }).unwrap_or_else(|| Hive::new(name))
    };

    let _ = namespace::ob_create_directory_tree(mount_path);

    let encoded = encode_cell(reservation.id, 0);
    let leaf = match mount_path.rfind('\\') {
        Some(idx) => &mount_path[idx + 1..],
        None => mount_path,
    };
    match object::ob_create_object(
        ObType::Key,
        leaf,
        encoded,
        0,
        None,
    ) {
        Ok(ob_id) => {
            let _ = namespace::ob_insert_object(mount_path, ob_id);
            let mut cm = CM_MANAGER.lock();
            match cm.complete_mount(reservation, name, hive, ob_id) {
                Some(_) => Ok(()),
                None => {
                    drop(cm);
                    let _ = namespace::ob_remove_object(mount_path);
                    Err(())
                }
            }
        }
        Err(_) => {
            CM_MANAGER.lock().cancel_mount(&reservation);
            Err(())
        }
    }
}

pub fn cm_unload_hive(mount_path: &str) -> Result<(), ()> {
    loop {
        let mut cm = CM_MANAGER.lock();
        let hm = cm.find_hive_by_path(mount_path).ok_or(())?;
        if hm.is_core() {
            return Err(());
        }
        if !hm.hive.is_dirty() {
            let _ = cm.unmount(mount_path);
            drop(cm);
            let _ = namespace::ob_remove_object(mount_path);
            return Ok(());
        }
        let snapshot = hm.hive.clone();
        let generation = snapshot.generation();
        drop(cm);
        flush_hive_to_vfs(&snapshot)?;

        let mut cm = CM_MANAGER.lock();
        let Some(hm_mut) = cm.find_hive_by_path_mut(mount_path) else {
            return Err(());
        };
        if hm_mut.is_core() {
            return Err(());
        }
        if !hm_mut.hive.mark_clean(generation) {
            // A write raced the flush; retry with the updated hive.
            continue;
        }
        let _ = cm.unmount(mount_path);
        drop(cm);
        let _ = namespace::ob_remove_object(mount_path);
        return Ok(());
    }
}

/// Native id of a mounted hive's root cell, or `None` when the hive is not
/// mounted. Used by kernel components that address a hive by mount path
/// instead of going through the namespace.
pub fn cm_hive_root_native_id(mount_path: &str) -> Option<u64> {
    let cm = CM_MANAGER.lock();
    let hm = cm.find_hive_by_path(mount_path)?;
    Some(encode_cell(hm.id, 0))
}

pub fn cm_open_key(key_native_id: u64, subkey_path: &str) -> Result<u64, ()> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let cm = CM_MANAGER.lock();
    let hm = cm.find_hive_by_id(hive_id).ok_or(())?;
    let found = hm.hive.open_key_by_path(cell_idx, subkey_path).ok_or(())?;
    Ok(encode_cell(hive_id, found))
}

pub fn cm_create_key(key_native_id: u64, name: &str) -> Result<u64, CmError> {
    let token = crate::security::current_token();
    cm_create_key_as(&token, key_native_id, name)
}

pub(crate) fn cm_create_key_as(
    token: &Token,
    key_native_id: u64,
    name: &str,
) -> Result<u64, CmError> {
    if !security::valid_key_name(name) {
        return Err(CmError::NotFound);
    }
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let mut cm = CM_MANAGER.lock();
    let hm = cm.find_hive_by_id_mut(hive_id).ok_or(CmError::NotFound)?;
    let path = security::new_key_path(&hm.mount_path, &hm.hive, cell_idx, name)
        .ok_or(CmError::NotFound)?;
    let allowed = security::authorize_token(token, &path, ACCESS_WRITE);
    kdebug!(crate::log::LogSubsys::Cm, "create path='{}' allowed={}", path, allowed);
    if !allowed {
        drop(cm);
        security::deny(&path, ACCESS_WRITE);
        return Err(CmError::Denied);
    }
    let new_idx = hm
        .hive
        .create_key(cell_idx, name)
        .ok_or(CmError::AlreadyExists)?;
    Ok(encode_cell(hive_id, new_idx))
}

pub fn cm_delete_key(key_native_id: u64) -> Result<(), CmError> {
    let token = crate::security::current_token();
    cm_delete_key_as(&token, key_native_id)
}

pub(crate) fn cm_delete_key_as(token: &Token, key_native_id: u64) -> Result<(), CmError> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let mut cm = CM_MANAGER.lock();
    let path = {
        let hm = cm.find_hive_by_id(hive_id).ok_or(CmError::NotFound)?;
        security::full_path(&hm.mount_path, &hm.hive, cell_idx).ok_or(CmError::NotFound)?
    };
    if !security::authorize_delete_token(token, &path) {
        drop(cm);
        security::deny(&path, ACCESS_DELETE);
        return Err(CmError::Denied);
    }
    let hm = cm.find_hive_by_id_mut(hive_id).ok_or(CmError::NotFound)?;
    hm.hive.delete_key(cell_idx);
    Ok(())
}

pub fn cm_enum_key(key_native_id: u64, index: u32) -> Result<String, ()> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let cm = CM_MANAGER.lock();
    let hm = cm.find_hive_by_id(hive_id).ok_or(())?;
    hm.hive.enum_key(cell_idx, index).ok_or(())
}

pub fn cm_set_value(
    key_native_id: u64,
    name: &str,
    value_type: u32,
    data: &[u8],
) -> Result<(), CmError> {
    let token = crate::security::current_token();
    cm_set_value_as(&token, key_native_id, name, value_type, data)
}

pub(crate) fn cm_set_value_as(
    token: &Token,
    key_native_id: u64,
    name: &str,
    value_type: u32,
    data: &[u8],
) -> Result<(), CmError> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let mut cm = CM_MANAGER.lock();
    let path = {
        let hm = cm.find_hive_by_id(hive_id).ok_or(CmError::NotFound)?;
        security::full_path(&hm.mount_path, &hm.hive, cell_idx).ok_or(CmError::NotFound)?
    };
    let allowed = security::authorize_token(token, &path, ACCESS_WRITE);
    kdebug!(crate::log::LogSubsys::Cm, "create path='{}' allowed={}", path, allowed);
    if !allowed {
        drop(cm);
        security::deny(&path, ACCESS_WRITE);
        return Err(CmError::Denied);
    }
    let hm = cm.find_hive_by_id_mut(hive_id).ok_or(CmError::NotFound)?;
    hm.hive
        .set_value(cell_idx, name, value_type, data)
        .ok_or(CmError::NoMemory)
}

pub fn cm_delete_value(key_native_id: u64, name: &str) -> Result<(), CmError> {
    let token = crate::security::current_token();
    cm_delete_value_as(&token, key_native_id, name)
}

pub(crate) fn cm_delete_value_as(
    token: &Token,
    key_native_id: u64,
    name: &str,
) -> Result<(), CmError> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let mut cm = CM_MANAGER.lock();
    let path = {
        let hm = cm.find_hive_by_id(hive_id).ok_or(CmError::NotFound)?;
        security::full_path(&hm.mount_path, &hm.hive, cell_idx).ok_or(CmError::NotFound)?
    };
    let allowed = security::authorize_token(token, &path, ACCESS_WRITE);
    kdebug!(crate::log::LogSubsys::Cm, "create path='{}' allowed={}", path, allowed);
    if !allowed {
        drop(cm);
        security::deny(&path, ACCESS_WRITE);
        return Err(CmError::Denied);
    }
    let hm = cm.find_hive_by_id_mut(hive_id).ok_or(CmError::NotFound)?;
    if hm.hive.delete_value(cell_idx, name) {
        Ok(())
    } else {
        Err(CmError::NotFound)
    }
}

pub fn cm_query_value(key_native_id: u64, name: &str) -> Result<ValueCell, ()> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let cm = CM_MANAGER.lock();
    let hm = cm.find_hive_by_id(hive_id).ok_or(())?;
    hm.hive.query_value(cell_idx, name).ok_or(())
}

pub fn cm_enum_value(key_native_id: u64, index: u32) -> Result<String, ()> {
    let (hive_id, cell_idx) = decode_cell(key_native_id);
    let cm = CM_MANAGER.lock();
    let hm = cm.find_hive_by_id(hive_id).ok_or(())?;
    hm.hive.enum_value(cell_idx, index).ok_or(())
}

pub fn cm_flush_key(key_native_id: u64) -> Result<(), ()> {
    let (hive_id, _cell_idx) = decode_cell(key_native_id);

    loop {
        let snapshot = {
            let cm = CM_MANAGER.lock();
            let hm = cm.find_hive_by_id(hive_id).ok_or(())?;
            if !hm.hive.is_dirty() {
                return Ok(());
            }
            hm.hive.clone()
        };
        let generation = snapshot.generation();
        flush_hive_to_vfs(&snapshot)?;

        let mut cm = CM_MANAGER.lock();
        let Some(hm) = cm.find_hive_by_id_mut(hive_id) else {
            return Ok(());
        };
        if hm.hive.mark_clean(generation) {
            return Ok(());
        }
        // The hive changed while we flushed: loop and persist the new state.
    }
}

pub fn cm_flush_all_hives() {
    let ids: Vec<u32> = {
        let cm = CM_MANAGER.lock();
        cm.hives.iter()
            .filter(|hm| hm.hive.is_dirty())
            .map(|hm| hm.id)
            .collect()
    };

    if ids.is_empty() {
        return;
    }

    kinfo!(LogSubsys::Cm, "Flushing {} dirty hive(s) to disk...", ids.len());

    for hive_id in ids {
        loop {
            let snapshot = {
                let cm = CM_MANAGER.lock();
                match cm.find_hive_by_id(hive_id) {
                    Some(hm) if hm.hive.is_dirty() => hm.hive.clone(),
                    _ => break,
                }
            };
            let generation = snapshot.generation();
            if flush_hive_to_vfs(&snapshot).is_err() {
                kwarn!(LogSubsys::Cm, "Failed to flush hive '{}'", snapshot.name);
                break;
            }
            let mut cm = CM_MANAGER.lock();
            match cm.find_hive_by_id_mut(hive_id) {
                Some(hm) => {
                    if hm.hive.mark_clean(generation) {
                        break;
                    }
                }
                None => break,
            }
        }
    }
}
