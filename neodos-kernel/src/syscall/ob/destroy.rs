//! Ob destroy — extracted from ob.rs
use alloc::string::ToString;
use crate::scheduler::{self};
use crate::syscall::{current_handle_entry, err_to_u64, SyscallError};

pub fn handler_ob_destroy(regs: crate::syscall::Registers) -> u64 {
    let fd = regs.rbx as u8;

    let (object_id, obj_type, name, access, native_id) = crate::hal::without_interrupts(|| {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(ep) = lock.current_eprocess_mut() {
            let entry = ep.handle_table[fd as usize];
            if !entry.is_open() {
                return (0, crate::object::ObType::Unknown, alloc::string::String::new(), 0, 0);
            }
            let oid = entry.object_id;
            let ot = entry.obj_type().unwrap_or(crate::object::ObType::Unknown);
            if oid == 0 {
                return (0, crate::object::ObType::Unknown, alloc::string::String::new(), 0, 0);
            }
            let (obj_name, native) = match crate::object::ob_lookup(oid) {
                Some(o) => (o.name_str().to_string(), o.native_id),
                None => (alloc::string::String::new(), 0),
            };
            (oid, ot, obj_name, entry.access, native)
        } else {
            (0, crate::object::ObType::Unknown, alloc::string::String::new(), 0, 0)
        }
    });

    if object_id == 0 {
        return err_to_u64(SyscallError::BadF);
    }

    if matches!(
        obj_type,
        crate::object::ObType::Directory | crate::object::ObType::Filesystem
    ) && name.starts_with("\\Global\\FileSystem\\")
    {
        // #1016: delete the VFS file/directory and propagate the real error;
        // the old code only handled directories, ignored remove_dir failures
        // and returned success without deleting anything.
        match destroy_fs_path(obj_type, &name, access) {
            Ok(()) => {}
            Err(err) => return err_to_u64(err),
        }
    } else if obj_type == crate::object::ObType::Driver {
        // The Ob handle's native_id is the runtime driver id (the Ob name is
        // "driver/<id>", not the driver's registered name) (#951).
        if let Err(e) = crate::syscall::unload_driver_by_id(native_id as u32, false) {
            let driver_name = if name.ends_with('\0') {
                &name[..name.len() - 1]
            } else {
                &name
            };
            let _ = crate::syscall::unload_driver(driver_name, false);
            if native_id != 0 && e == "Driver not found in runtime" {
                // Keep compatibility with legacy objects named by driver name.
            }
        }
    }

    if name.starts_with("\\Global\\FileSystem\\") {
        let _ = crate::object::namespace::ob_remove_object(&name);
    }

    crate::hal::without_interrupts(|| {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(ep) = lock.current_eprocess_mut() {
            ep.handle_table[fd as usize].close();
        }
    });
    0
}

// Snapshot/service op constants are defined in super::ob (mod.rs) to remain
// alongside handler_ob_snapshot/handler_ob_service as in the original ob.rs.

/// Delete the VFS node backing a `\Global\FileSystem\...` object.
/// `Ok(())` on success; the caller still removes the namespace entry and
/// closes the handle. Errors are propagated to the syscall (#1016).
pub(crate) fn destroy_fs_path(
    obj_type: crate::object::ObType,
    name: &str,
    access: u32,
) -> Result<(), SyscallError> {
    const PREFIX: &str = "\\Global\\FileSystem\\";
    if !name.starts_with(PREFIX) {
        return Err(SyscallError::Inval);
    }
    let vfs_path = &name[PREFIX.len()..];
    if vfs_path.is_empty() {
        return Err(SyscallError::Inval);
    }
    if access & crate::security::acl::ACCESS_DELETE == 0 {
        crate::security::access::audit_vfs_denied(
            &crate::security::current_token(),
            crate::security::acl::ACCESS_DELETE,
            vfs_path,
        );
        return Err(SyscallError::Acces);
    }
    // The handle mask is a snapshot from open time; re-check the live DACL so
    // a descriptor changed after the open still applies (#44/#1016).
    let token = crate::security::current_token();
    match crate::syscall::revalidate_path(&token, vfs_path, crate::security::acl::ACCESS_DELETE) {
        Some(true) => {}
        Some(false) => return Err(SyscallError::Acces),
        None => return Err(SyscallError::NoEnt),
    }
    let result = crate::globals::with_vfs(|vfs| match obj_type {
        crate::object::ObType::Directory => vfs.remove_dir(vfs_path),
        crate::object::ObType::Filesystem => vfs.remove_file(vfs_path),
        _ => Ok(()),
    });
    result.map_err(crate::syscall::vfs_err_to_syscall)
}

pub fn register_destroy_tests() {
    use crate::security::acl::ACCESS_DELETE;

    crate::test_case!("ob_destroy_file_removes_vfs_node", {
        let path = "C:\\Temp\\DEST16.TXT";
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\Temp");
            let _ = vfs.create(path);
        });
        let name = "\\Global\\FileSystem\\C:\\Temp\\DEST16.TXT";
        crate::test_eq!(
            destroy_fs_path(crate::object::ObType::Filesystem, name, ACCESS_DELETE),
            Ok(())
        );
        let exists = crate::globals::with_vfs(|vfs| vfs.resolve_path(path).is_ok());
        crate::test_false!(exists);
    });

    crate::test_case!("ob_destroy_nonempty_dir_returns_busy", {
        let dir = "C:\\Temp\\DEST16D";
        let inner = "C:\\Temp\\DEST16D\\F.TXT";
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\Temp");
            let _ = vfs.mkdir(dir);
            let _ = vfs.create(inner);
        });
        let name = "\\Global\\FileSystem\\C:\\Temp\\DEST16D";
        crate::test_true!(
            destroy_fs_path(crate::object::ObType::Directory, name, ACCESS_DELETE).is_err()
        );
        let exists = crate::globals::with_vfs(|vfs| vfs.resolve_path(dir).is_ok());
        crate::test_true!(exists);
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.remove_file(inner);
            let _ = vfs.remove_dir(dir);
        });
    });

    crate::test_case!("ob_destroy_requires_delete_access", {
        let path = "C:\\Temp\\DEST16A.TXT";
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\Temp");
            let _ = vfs.create(path);
        });
        let name = "\\Global\\FileSystem\\C:\\Temp\\DEST16A.TXT";
        crate::test_eq!(
            destroy_fs_path(crate::object::ObType::Filesystem, name, crate::security::acl::ACCESS_READ),
            Err(crate::syscall::SyscallError::Acces)
        );
        let exists = crate::globals::with_vfs(|vfs| vfs.resolve_path(path).is_ok());
        crate::test_true!(exists);
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.remove_file(path);
        });
    });

    crate::test_case!("ob_destroy_ignores_non_fs_paths", {
        crate::test_eq!(
            destroy_fs_path(crate::object::ObType::Filesystem, "\\Driver\\x", ACCESS_DELETE),
            Err(crate::syscall::SyscallError::Inval)
        );
    });
}

/// Resolve drive index from a filesystem root handle.
pub(crate) fn resolve_handle_drive(fd: u8) -> Result<usize, u64> {
    let entry = current_handle_entry(fd);
    if !entry.is_open() {
        return Err(err_to_u64(SyscallError::BadF));
    }

    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(o) => o,
        None => return Err(err_to_u64(SyscallError::BadF)),
    };

    if obj.obj_type != crate::object::ObType::Directory {
        return Err(err_to_u64(SyscallError::Inval));
    }

    // #1105: do not delete through a handle from a replaced mount.
    if !entry.fs_mount_valid() {
        return Err(err_to_u64(SyscallError::BadF));
    }
    let drive_idx = if let Some(d) = entry.drive() {
        d as usize
    } else {
        return Err(err_to_u64(SyscallError::Inval));
    };

    Ok(drive_idx)
}

