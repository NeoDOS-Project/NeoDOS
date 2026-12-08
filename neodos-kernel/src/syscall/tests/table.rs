#![allow(unused_imports)]
//! Syscall tests — SSDT validation, permission checks, Ob create/query/set/enum,
//! and A4.6 integration tests.

use super::super::{SYSCALL_TABLE, SYSCALL_PERMISSIONS, check_syscall_permission,
           syscall_dispatch, err_to_u64, SyscallError};


pub fn register_syscall_table_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_false;
    use crate::test_true;

    test_case!("syscall_table_sparse_dispatch", {
        test_true!(SYSCALL_TABLE[0].is_some());
        test_true!(SYSCALL_TABLE[99].is_some());
        test_true!(SYSCALL_TABLE[255].is_none());
    });

    test_case!("ob_create_type_map", {
        use crate::object::ObType;
        use crate::syscall::ob::create::create_obj_type;

        test_eq!(create_obj_type(1), Some(ObType::Process));
        test_eq!(create_obj_type(18), Some(ObType::Socket));
        test_eq!(create_obj_type(19), Some(ObType::Session)); // USR-P1a
        test_eq!(create_obj_type(20), Some(ObType::Service));
        // Unknown and kernel-only types are rejected.
        test_true!(create_obj_type(0).is_none());
        test_true!(create_obj_type(3).is_none()); // Device (kernel only)
        test_true!(create_obj_type(99).is_none());
    });

    test_case!("driver_load_path_policy", {
        use crate::syscall::ob::create::is_allowed_driver_path;

        // Trusted driver directory, with either separator.
        test_true!(is_allowed_driver_path(
            "\\Global\\FileSystem\\C:\\System\\Drivers\\e1000.nem"
        ));
        test_true!(is_allowed_driver_path("C:\\System\\Drivers\\ata.nem"));
        test_true!(is_allowed_driver_path("C:/System/Drivers/rtc.nem"));
        test_true!(is_allowed_driver_path("c:\\system\\drivers\\x.NEM"));
        test_true!(is_allowed_driver_path(
            "C:\\NeoDOS\\System\\drivers\\e1000.nem"
        ));

        // Outside the trusted directory, traversal, or wrong extension.
        test_true!(!is_allowed_driver_path(
            "\\Global\\FileSystem\\C:\\Users\\me\\evil.nem"
        ));
        test_true!(!is_allowed_driver_path(
            "C:\\System\\Drivers\\..\\..\\Users\\evil.nem"
        ));
        test_true!(!is_allowed_driver_path("C:\\System\\Drivers\\evil.dll"));
        test_true!(!is_allowed_driver_path(""));
    });

    test_case!("object_name_protected_namespaces", {
        use crate::object::namespace::is_protected_path;

        test_true!(is_protected_path("\\Global\\FileSystem\\C:\\boot.cfg"));
        test_true!(is_protected_path("\\Global\\FileSystem"));
        test_true!(is_protected_path("\\Device\\Keyboard"));
        test_true!(is_protected_path("\\Process\\12"));
        test_true!(is_protected_path("\\Service\\NeoInit"));
        test_true!(is_protected_path("\\Registry\\Machine"));
        test_false!(is_protected_path("eproc/12"));
        test_false!(is_protected_path("PIPE_R0"));
    });

    test_case!("ob_rename_and_privileged_set_policy", {
        use crate::security::acl::ACCESS_WRITE;
        use crate::syscall::ob::set::{object_rename_allowed, require_admin_for_set_info};

        // Protected namespace objects cannot be renamed, even by an admin.
        test_true!(object_rename_allowed(
            true,
            0,
            "\\Global\\FileSystem\\C:\\boot.cfg",
            "leaf"
        )
        .is_err());
        // The new name must be a leaf, not a path.
        test_true!(object_rename_allowed(true, 0, "eproc/1", "a\\b").is_err());
        test_true!(object_rename_allowed(true, 0, "eproc/1", "C:\\x").is_err());
        // Non-admin needs a writable handle.
        test_true!(object_rename_allowed(false, 0, "eproc/1", "leaf").is_err());
        test_true!(object_rename_allowed(false, ACCESS_WRITE, "eproc/1", "leaf").is_ok());
        test_true!(object_rename_allowed(true, 0, "eproc/1", "leaf").is_ok());

        // Privileged ObSetInfo classes (services, NIC, volume, fsck).
        test_true!(require_admin_for_set_info(true).is_ok());
        test_true!(require_admin_for_set_info(false).is_err());
    });

    test_case!("driver_load_authorization_policy", {
        use crate::syscall::ob::create::authorize_driver_load;

        let trusted = "\\Global\\FileSystem\\C:\\System\\Drivers\\e1000.nem";
        test_true!(authorize_driver_load(true, trusted).is_ok());
        test_true!(authorize_driver_load(true, "C:\\Users\\me\\evil.nem").is_err());
        test_true!(authorize_driver_load(false, trusted).is_err());
    });

    test_case!("se_admin_required_syscall_gate", {
        let perm = SYSCALL_PERMISSIONS[58];
        test_true!(perm.admin); // driver_unload requires admin
    });

    test_case!("se_user_denied_admin_syscall", {
        let user = crate::security::token::Token::new_user();
        test_true!(!user.is_admin_token());
        let result = check_syscall_permission(58, false);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), err_to_u64(SyscallError::Perm));
    });

    test_case!("syscall_permission_admin_check", {
        let result = check_syscall_permission(58, false);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), err_to_u64(SyscallError::Perm));

        let result = check_syscall_permission(58, true);
        test_true!(result.is_ok());

        let result = check_syscall_permission(1, false);
        test_true!(result.is_ok());
    });

    test_case!("syscall_table_validation_boot", {
        const ASSIGNED: &[u64] = &[
            0, 1, 2, 3, 4,
            10, 11, 12,
            20, 21, 22, 23, 24, 25,
            30, 35,
            40, 41, 42, 43, 44, 45, 46, 47, 48,
            50, 51, 52, 53, 54, 55, 56, 57, 58, 59,
            99,
        ];
        for &n in ASSIGNED {
            test_true!(SYSCALL_TABLE[n as usize].is_some());
        }
        test_true!(SYSCALL_TABLE[5].is_none());
        test_true!(SYSCALL_TABLE[100].is_none());
        test_true!(SYSCALL_TABLE[255].is_none());
    });

    test_case!("syscall_enosys_unknown", {
        let result = syscall_dispatch(100, 0, 0, 0, 0, 0);
        test_eq!(result, err_to_u64(SyscallError::NoSys));

        let result = syscall_dispatch(255, 0, 0, 0, 0, 0);
        test_eq!(result, err_to_u64(SyscallError::NoSys));
    });

    test_case!("syscall_add_new_easy", {
        test_true!(SYSCALL_TABLE[0].is_some());
        test_true!(SYSCALL_TABLE[1].is_some());

        test_eq!(SYSCALL_PERMISSIONS[0].admin, false);
        test_eq!(SYSCALL_PERMISSIONS[35].admin, true);

        test_true!(SYSCALL_TABLE[46].is_some());
    });

    // ── A4.6 Integration tests ──

    test_case!("spawn_hello_binary_path_resolve", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let result = crate::globals::with_vfs(|vfs| {
            vfs.resolve_path("C:\\Programs\\coredir.nxe")
        });
        test_true!(result.is_ok());
        if let Ok((_, node)) = result {
            test_true!(node.mode & crate::fs::vfs::MODE_FILE != 0);
            test_true!(node.size >= 4);
        }
    });

    test_case!("spawn_with_fd_redirection_helpers", {
        let read_entry = crate::handle::HandleEntry::pipe_read(1);
        let write_entry = crate::handle::HandleEntry::pipe_write(1);
        let file_entry = crate::handle::HandleEntry::file(2, 42);
        let dir_entry = crate::handle::HandleEntry::dir(2, 0);

        test_true!(read_entry.is_pipe_read());
        test_true!(write_entry.is_pipe_write());
        test_eq!(read_entry.obj_type(), Some(crate::object::ObType::Pipe));
        test_eq!(file_entry.obj_type(), Some(crate::object::ObType::Filesystem));
        test_eq!(dir_entry.obj_type(), Some(crate::object::ObType::Directory));

        let no_redir: u8 = 0xFF;
        test_eq!(no_redir, 255);
        test_true!(no_redir != 0);

        let closed = crate::handle::HandleEntry::closed();
        test_true!(!closed.is_open());
    });

    test_case!("readdir_list_root", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let entries = crate::globals::with_vfs(|vfs| {
            let (drive_idx, node) = vfs.resolve_path("C:\\")?;
            if node.mode & crate::fs::vfs::MODE_DIR == 0 {
                return Err(crate::fs::vfs::VfsError::NotADirectory);
            }
            let mut count = 0u32;
            for i in 0..100 {
                match vfs.readdir(drive_idx, node.inode, i) {
                    Ok(Some(entry)) => {
                        count += 1;
                        if entry.name.is_empty() || entry.node.inode == 0 {
                            return Err(crate::fs::vfs::VfsError::IOError);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            Ok(count)
        });
        test_true!(entries.is_ok());
        if let Ok(count) = entries {
            test_true!(count > 0);
        }
    });

    test_case!("mkdir_rmdir_roundtrip", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let test_dir = "C:\\Temp\\_A46TESTDIR";

        let mkdir_result = crate::globals::with_vfs(|vfs| {
            vfs.mkdir(test_dir)
        });
        test_true!(mkdir_result.is_ok());

        let stat_result = crate::globals::with_vfs(|vfs| {
            vfs.resolve_path(test_dir)
        });
        test_true!(stat_result.is_ok());

        let rmdir_result = crate::globals::with_vfs(|vfs| {
            vfs.remove_dir(test_dir)
        });
        test_true!(rmdir_result.is_ok());

        let stat_again = crate::globals::with_vfs(|vfs| {
            vfs.resolve_path(test_dir)
        });
        test_true!(stat_again.is_err());
    });

    test_case!("unlink_file", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let test_file = "C:\\Temp\\_A46TESTFILE.TXT";

        let create_result = crate::globals::with_vfs(|vfs| {
            vfs.create(test_file)
        });
        test_true!(create_result.is_ok());

        let unlink_result = crate::globals::with_vfs(|vfs| {
            vfs.remove_file(test_file)
        });
        test_true!(unlink_result.is_ok());

        let stat_again = crate::globals::with_vfs(|vfs| {
            vfs.resolve_path(test_file)
        });
        test_true!(stat_again.is_err());
    });

    test_case!("rename_file", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let old_name = "C:\\Temp\\_A46RENOLD.TXT";
        let new_name = "RENEWED.TXT";

        let create_result = crate::globals::with_vfs(|vfs| {
            vfs.create(old_name)
        });
        test_true!(create_result.is_ok());

        let rename_result = crate::globals::with_vfs(|vfs| {
            vfs.rename(old_name, new_name)
        });
        test_true!(rename_result.is_ok());

        let old_stat = crate::globals::with_vfs(|vfs| {
            vfs.resolve_path(old_name)
        });
        test_true!(old_stat.is_err());

        let new_full = "C:\\Temp\\RENEWED.TXT";
        let new_stat = crate::globals::with_vfs(|vfs| {
            vfs.resolve_path(new_full)
        });
        test_true!(new_stat.is_ok());

        let _ = crate::globals::with_vfs(|vfs| {
            vfs.remove_file(new_full)
        });
    });

    // ── OB-004: handler_close via ObObject ──

    test_case!("handler_close_file", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Filesystem, "hclose_file", 0, 0, None
        ).unwrap();
        let result = crate::object::ob_close_object(id);
        test_true!(result.is_ok());
        test_true!(crate::object::ob_lookup(id).is_none());
    });

    test_case!("handler_close_pipe", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Pipe, "hclose_pipe", 0, 0, None
        ).unwrap();
        crate::object::ob_open_object(id, 0).unwrap();
        crate::object::ob_close_object(id).unwrap();
        test_true!(crate::object::ob_lookup(id).is_some());
        crate::object::ob_close_object(id).unwrap();
        test_true!(crate::object::ob_lookup(id).is_none());
    });

    // ═══════════════════════════════════════════════════════════════════
    // OB-011: ObCreate tests
    // ═══════════════════════════════════════════════════════════════════

    test_case!("ob_create_directory", {
        let id = crate::object::ob_create_object_path(
            "\\Global\\TestDir", crate::object::ObType::Directory, 0, None,
        );
        test_true!(id.is_ok());
        let id = id.unwrap();
        test_true!(id > 0);
        let found = crate::object::namespace::ob_lookup_path("\\Global\\TestDir");
        test_true!(found.is_ok());
        test_eq!(found.unwrap(), id);
        crate::object::ob_close_object(id).unwrap();
    });

    test_case!("ob_create_pipe", {
        let id = crate::object::ob_create_object_path(
            "\\Global\\Pipe\\TestPipe", crate::object::ObType::Pipe, 0, None,
        );
        test_true!(id.is_ok());
        let id = id.unwrap();
        test_true!(id > 0);
        crate::object::ob_close_object(id).unwrap();
    });

    test_case!("ob_create_invalid_type", {
        crate::object::namespace::init_object_namespace();
        let _ = crate::object::namespace::ob_create_directory("\\Global");
        let result = crate::object::ob_create_object_path(
            "\\Global\\BadObj", crate::object::ObType::Unknown, 0, None,
        );
        test_true!(result.is_err());
    });

    test_case!("ob_create_duplicate_path", {
        let id1 = crate::object::ob_create_object_path(
            "\\Global\\DupTest", crate::object::ObType::Directory, 0, None,
        );
        test_true!(id1.is_ok());
        let id2 = crate::object::ob_create_object_path(
            "\\Global\\DupTest", crate::object::ObType::Directory, 0, None,
        );
        test_true!(id2.is_err());
        let id1 = id1.unwrap();
        crate::object::ob_close_object(id1).unwrap();
        let _ = crate::object::namespace::ob_remove_object("\\Global\\DupTest");
    });

    test_case!("ob_create_empty_path_fails", {
        let result = crate::object::ob_create_object_path(
            "", crate::object::ObType::Directory, 0, None,
        );
        test_true!(result.is_err());
    });

    // ═══════════════════════════════════════════════════════════════════
    // OB-012: ObQueryInfo tests
    // ═══════════════════════════════════════════════════════════════════

    test_case!("ob_query_info_basic", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Driver, "qinfo_test", 42, 0, None
        ).unwrap();
        let obj = crate::object::ob_lookup(id).unwrap();
        test_eq!(obj.obj_type, crate::object::ObType::Driver);
        test_eq!(obj.native_id, 42);
        test_eq!(obj.refcount, 1);
        crate::object::ob_destroy_object(id).unwrap();
    });

    test_case!("ob_query_info_basic_closed_fd", {
        let closed = crate::handle::HandleEntry::closed();
        test_true!(!closed.is_open());
    });

    test_case!("ob_query_info_name", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Process, "name_query", 7, 0, None
        ).unwrap();
        let obj = crate::object::ob_lookup(id).unwrap();
        test_eq!(obj.name_str(), "name_query");
        crate::object::ob_destroy_object(id).unwrap();
    });

    // ═══════════════════════════════════════════════════════════════════
    // OB-013: ObSetInfo tests
    // ═══════════════════════════════════════════════════════════════════

    test_case!("ob_set_info_object_name", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Filesystem, "old_name", 0, 0, None
        ).unwrap();
        crate::object::ob_set_object_name(id, "new_name").unwrap();
        let obj = crate::object::ob_lookup(id).unwrap();
        test_eq!(obj.name_str(), "new_name");
        crate::object::ob_destroy_object(id).unwrap();
    });

    test_case!("ob_set_info_invalid_fd", {
        let result = crate::object::ob_set_object_name(99999, "test");
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), crate::object::ObError::NotFound);
    });

    test_case!("ob_set_info_name_too_long", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Device, "short", 0, 0, None
        ).unwrap();
        let long_name = "a".repeat(64);
        crate::object::ob_set_object_name(id, &long_name).unwrap();
        let obj = crate::object::ob_lookup(id).unwrap();
        test_eq!(obj.name_str().len(), 64);
        crate::object::ob_destroy_object(id).unwrap();
    });

    // ═══════════════════════════════════════════════════════════════════
    // OB-014: ObEnum tests
    // ═══════════════════════════════════════════════════════════════════

    test_case!("ob_enum_namespace_root", {
        {
            let mut ns = crate::object::namespace::OB_NAMESPACE.lock();
            for dir in &["Device", "DosDevices", "Global", "Driver", "FileSystem", "Ob"] {
                let path = alloc::format!("\\{}", dir);
                let _ = ns.create_directory(&path);
            }
        }
        let entries = crate::object::namespace::ob_enumerate_namespace("\\");
        test_true!(entries.is_ok());
        let entries = entries.unwrap();
        let names: alloc::vec::Vec<&str> = entries.iter()
            .map(|e| {
                let len = e.name.iter().position(|&b| b == 0).unwrap_or(32);
                core::str::from_utf8(&e.name[..len]).unwrap_or("")
            })
            .collect();
        test_true!(names.contains(&"device"));
        test_true!(names.contains(&"global"));
        test_true!(names.contains(&"driver"));
    });

    test_case!("ob_enum_directory_nested", {
        {
            let mut ns = crate::object::namespace::OB_NAMESPACE.lock();
            let _ = ns.create_directory("\\Global");
        }
        let _ = crate::object::namespace::ob_create_directory("\\Global\\EnumTest");
        let entries = crate::object::namespace::ob_enumerate_namespace("\\Global");
        test_true!(entries.is_ok());
        let entries = entries.unwrap();
        let names: alloc::vec::Vec<&str> = entries.iter()
            .map(|e| {
                let len = e.name.iter().position(|&b| b == 0).unwrap_or(32);
                core::str::from_utf8(&e.name[..len]).unwrap_or("")
            })
            .collect();
        test_true!(names.contains(&"enumtest"));
    });

    test_case!("ob_enum_invalid_path", {
        let result = crate::object::namespace::ob_enumerate_namespace("\\NonExistent\\Path");
        test_true!(result.is_err());
    });

    // ═══════════════════════════════════════════════════════════════════
    // Ob create/lookup/destroy integration tests
    // ═══════════════════════════════════════════════════════════════════

    test_case!("ob_create_lookup_extraction", {
        let inode = 42u32;
        let ob_id = crate::object::ob_create_object(
            crate::object::ObType::Filesystem, "OBFILE", inode as u64, 0, None,
        ).expect("ob create");
        let obj = crate::object::ob_lookup(ob_id).unwrap();
        test_eq!(obj.native_id, inode as u64);
        test_eq!(obj.obj_type, crate::object::ObType::Filesystem);
        let extracted_inode = obj.native_id as u32;
        test_eq!(extracted_inode, inode);
        crate::object::ob_destroy_object(ob_id).unwrap();
    });

    test_case!("ob_create_lookup_extraction_write", {
        let inode = 99u32;
        let ob_id = crate::object::ob_create_object(
            crate::object::ObType::Filesystem, "OBWRITE", inode as u64, 0, None,
        ).expect("ob create");
        let obj = crate::object::ob_lookup(ob_id).unwrap();
        test_eq!(obj.native_id, inode as u64);
        let extracted_inode = obj.native_id as u32;
        test_eq!(extracted_inode, inode);
        crate::object::ob_destroy_object(ob_id).unwrap();
    });

    test_case!("ob_err_to_syscall_mapping", {
        use crate::object::ObError;
        let mappings = [
            (ObError::NotFound, SyscallError::NoEnt),
            (ObError::AlreadyExists, SyscallError::Exist),
            (ObError::InvalidParam, SyscallError::Inval),
            (ObError::RefCountHeld, SyscallError::Busy),
            (ObError::OutOfMemory, SyscallError::NoMem),
            (ObError::AccessDenied, SyscallError::Acces),
            (ObError::NotSupported, SyscallError::NoSys),
            (ObError::InvalidType, SyscallError::Inval),
            (ObError::TableFull, SyscallError::NoMem),
        ];
        for (ob_err, expected_syscall) in &mappings {
            let result = super::super::ob_err_to_syscall(*ob_err);
            test_eq!(result as i64, *expected_syscall as i64);
        }
    });

    test_case!("cow_inline_write_read", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let test_file = "C:\\Temp\\_COWINL.TST";
        let data = b"Hello NE2 COW!";
        let result = crate::globals::with_vfs(|vfs| {
            let (drive, _) = vfs.resolve_path("C:\\")?;
            let node = vfs.create(test_file)?;
            vfs.write(drive, node.inode, 0, data)?;
            let mut buf = [0u8; 32];
            let n = vfs.read(drive, node.inode, 0, &mut buf)?;
            if n != data.len() { return Err(crate::fs::vfs::VfsError::IOError); }
            if &buf[..n] != data { return Err(crate::fs::vfs::VfsError::IOError); }
            let _ = vfs.remove_file(test_file);
            Ok(())
        });
        test_true!(result.is_ok());
    });

    // ═══════════════════════════════════════════════════════════════════
    // OB-077: sys_ob_snapshot (RAX=48) tests
    // ═══════════════════════════════════════════════════════════════════

    test_case!("syscall_ob_snapshot_create", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let drive_c = crate::fs::vfs::Vfs::drive_index('C').unwrap();
        let id0 = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_create(drive_c)
        });
        test_true!(id0.is_ok());
        if let Ok(id) = id0 {
            // First snapshot should have ID 0
            test_eq!(id, 0);
        }
        let id1 = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_create(drive_c)
        });
        test_true!(id1.is_ok());
        if let Ok(id) = id1 {
            test_eq!(id, 1);
        }
    });

    test_case!("syscall_ob_snapshot_list", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let drive_c = crate::fs::vfs::Vfs::drive_index('C').unwrap();
        // Create two snapshots
        let _ = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_create(drive_c)
        });
        let _ = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_create(drive_c)
        });
        let mut buf = [0u8; 128];
        let count = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_list(drive_c, &mut buf)
        });
        test_true!(count.is_ok());
        if let Ok(n) = count {
            test_true!(n >= 2);
            // Verify first entry has id=0
            use crate::fs::snapshot::SnapshotEntryRaw;
            let _entry_size = core::mem::size_of::<SnapshotEntryRaw>();
            if n > 0 {
                let raw: SnapshotEntryRaw = unsafe { core::ptr::read_unaligned(buf.as_ptr() as *const SnapshotEntryRaw) };
                test_eq!(raw.id, 0);
                test_true!(raw.root_lba > 0);
                test_true!(raw.timestamp > 0);
            }
        }
    });

    test_case!("syscall_ob_snapshot_restore", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let drive_c = crate::fs::vfs::Vfs::drive_index('C').unwrap();
        let id = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_create(drive_c)
        });
        test_true!(id.is_ok());
        if let Ok(_id) = id {
            let result = crate::globals::with_vfs(|vfs| {
                vfs.snapshot_restore(drive_c, _id)
            });
            test_true!(result.is_ok());
        }
    });

    test_case!("syscall_ob_snapshot_delete", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let drive_c = crate::fs::vfs::Vfs::drive_index('C').unwrap();
        let id = crate::globals::with_vfs(|vfs| vfs.snapshot_create(drive_c)).unwrap();
        // Borrar el snapshot recién creado.
        test_true!(crate::globals::with_vfs(|vfs| vfs.snapshot_delete(drive_c, id)).is_ok());
        // Borrarlo otra vez falla.
        test_true!(crate::globals::with_vfs(|vfs| vfs.snapshot_delete(drive_c, id)).is_err());
        // Restaurarlo también falla.
        test_true!(crate::globals::with_vfs(|vfs| vfs.snapshot_restore(drive_c, id)).is_err());
    });

    test_case!("syscall_ob_snapshot_extract", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let drive_c = crate::fs::vfs::Vfs::drive_index('C').unwrap();
        let src = "C:\\Temp\\_SNAP_SRC.TXT";
        let dst = "C:\\Temp\\_SNAP_OLD.TXT";
        let data = b"snapshot original content 1234567890";

        // Crear el fichero original.
        let created = crate::globals::with_vfs(|vfs| {
            let node = vfs.create(src)?;
            let (drive, _) = vfs.resolve_path("C:\\")?;
            vfs.write(drive, node.inode, 0, data)?;
            Ok::<(), crate::fs::vfs::VfsError>(())
        });
        test_true!(created.is_ok());

        let id = crate::globals::with_vfs(|vfs| vfs.snapshot_create(drive_c)).unwrap();

        // Modificarlo en el árbol actual.
        let modified = crate::globals::with_vfs(|vfs| {
            let (drive, node) = vfs.resolve_path(src)?;
            vfs.write(drive, node.inode, 0, b"MODIFIED")?;
            Ok::<(), crate::fs::vfs::VfsError>(())
        });
        test_true!(modified.is_ok());

        // Extraer la versión del snapshot a dst.
        let n = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_extract(drive_c, id, "\\Temp\\_SNAP_SRC.TXT", "\\Temp\\_SNAP_OLD.TXT")
        });
        test_true!(n.is_ok());
        if let Ok(bytes) = n { test_eq!(bytes as usize, data.len()); }

        // dst debe contener el contenido original.
        let verified = crate::globals::with_vfs(|vfs| {
            let (drive, node) = vfs.resolve_path(dst)?;
            let mut buf = [0u8; 64];
            let r = vfs.read(drive, node.inode, 0, &mut buf)?;
            if &buf[..r] != data { return Err(crate::fs::vfs::VfsError::IOError); }
            Ok::<(), crate::fs::vfs::VfsError>(())
        });
        test_true!(verified.is_ok());

        let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(src));
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(dst));
    });

    test_case!("syscall_ob_snapshot_purge", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let drive_c = crate::fs::vfs::Vfs::drive_index('C').unwrap();
        let _ = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_create(drive_c)
        });
        let count_before = crate::globals::with_vfs(|vfs| {
            let mut buf = [0u8; 128];
            let _ = vfs.snapshot_list(drive_c, &mut buf);
            // Re-read list count from snapshot_table
            vfs.snapshot_list(drive_c, &mut buf).unwrap_or(0)
        });
        test_true!(count_before > 0);
        let result = crate::globals::with_vfs(|vfs| {
            vfs.snapshot_purge(drive_c)
        });
        test_true!(result.is_ok());
        let count_after = crate::globals::with_vfs(|vfs| {
            let mut buf = [0u8; 128];
            vfs.snapshot_list(drive_c, &mut buf).unwrap_or(0)
        });
        test_eq!(count_after, 0);
    });

    test_case!("cow_extent_write_read", {
        if crate::globals::VFS_NAMESPACE.try_lock().is_none() { return Ok(()); }
        let test_file = "C:\\Temp\\_COWEXT.TST";
        let data = b"This is a test for extent-based writes in NeoFS v2. The data must exceed INLINE_MAX (16 bytes) to force extent allocation.";
        let result = crate::globals::with_vfs(|vfs| {
            let (drive, _) = vfs.resolve_path("C:\\")?;
            let node = vfs.create(test_file)?;
            let written = vfs.write(drive, node.inode, 0, data)?;
            if written != data.len() { return Err(crate::fs::vfs::VfsError::IOError); }
            let mut buf = [0u8; 256];
            let n = vfs.read(drive, node.inode, 0, &mut buf)?;
            if n != data.len() { return Err(crate::fs::vfs::VfsError::IOError); }
            if &buf[..n] != data { return Err(crate::fs::vfs::VfsError::IOError); }
            let _ = vfs.remove_file(test_file);
            Ok(())
        });
        test_true!(result.is_ok());
    });

    test_case!("sys_uptime_monotonic", {
        // #467: the monotonic uptime is non-decreasing and reports a sane rate.
        let (m0, hz) = crate::hal::uptime_ms();
        test_true!(hz >= 18); // at least the PIT fallback rate
        let (m1, hz1) = crate::hal::uptime_ms();
        test_true!(m1 >= m0);
        test_eq!(hz1, hz);
    });

    test_case!("vfs_revalidate_runtime_dacl", {
        use crate::security::acl::{ACCESS_READ, ACCESS_WRITE};
        use crate::security::token::Token;

        let path = "C:\\NeoDOS\\System\\config\\roots.der";
        let user = Token::new_user();
        let admin = Token::new_admin();
        test_eq!(crate::syscall::revalidate_path(&user, path, ACCESS_READ), Some(true));
        test_eq!(crate::syscall::revalidate_path(&user, path, ACCESS_WRITE), Some(false));
        test_eq!(crate::syscall::revalidate_path(&admin, path, ACCESS_WRITE), Some(true));
        test_eq!(crate::syscall::revalidate_path(&user, "C:\\does\\not\\exist", ACCESS_WRITE), None);
    });

    test_case!("sys_highres_time_advances", {
        // #467: TSC-based high-resolution time is non-zero with a sane kHz.
        let (t0, khz) = crate::net::tcp::tcp_high_res_time();
        test_true!(khz > 0);
        let (t1, _) = crate::net::tcp::tcp_high_res_time();
        test_true!(t1 >= t0);
    });
}

