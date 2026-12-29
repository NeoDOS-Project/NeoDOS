pub mod types;
pub mod pipe;
pub mod timer;
pub mod semaphore;
pub mod section;
pub mod namespace;
pub mod power;
pub mod resource;

pub mod table;
pub mod security;
#[path = "enum.rs"] pub mod enum_mod;

pub use types::{ObError, ObId, ObType, OB_NAME_LEN};
pub use types::{ObObjectSnapshot, ObEnumEntry};
pub(crate) use table::{ObObject, ObObjectTable, ObOperations, FileHandleOps, FILE_HANDLE_OPS, OB_TABLE, OB_SECURITY, init_object_manager, ob_create_object, ob_destroy_object, ob_lookup, ob_open_object, ob_close_object, ob_reference, ob_dereference, ob_refcount_stats, ob_set_refcount_for_test, ob_count, ob_enum_snapshot, ob_set_object_name, ob_set_object_name_trusted, ob_set_security, ob_check_access, ob_create_object_path};
pub use security::{ob_can_set_security, ob_open_path};
pub use enum_mod::ob_enum_directory;

// NEODOS-06 (#636): Ob dispatch — handlers consult the object's `ObOperations`
// first; `None` means "not handled by Ob, use the legacy path".

/// Determine whether a blocked wait on `magic` refers to a dispatcher object
/// that no longer exists (or whose wait side was closed) and therefore must
/// be aborted with the returned staged error result. Callable with
/// `SCHEDULER` held (lock order: SCHEDULER -> object manager locks); the
/// socket probe is lock-free and the Event registry takes a short lock.
/// Returns `None` for live objects and for wait classes not owned here.
static SOCKET_LIVENESS_HOOK: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Register the lock-free socket-id liveness probe (called by net init) so
/// deferred wake overflow reconciliation can detect destroyed sockets without
/// depending on net internals from the object layer.
pub fn register_socket_liveness_hook(probe: fn(u32) -> bool) {
    SOCKET_LIVENESS_HOOK.store(probe as usize, core::sync::atomic::Ordering::Release);
}

fn socket_public_alive(socket_id: u32) -> bool {
    let raw = SOCKET_LIVENESS_HOOK.load(core::sync::atomic::Ordering::Acquire);
    if raw == 0 {
        return true; // net not initialized; no socket wait can exist yet
    }
    let probe: fn(u32) -> bool = unsafe { core::mem::transmute(raw) };
    probe(socket_id)
}

/// Liveness registry for Event wait objects, keyed by event_type.
/// `WaitReason::Event` only carries the type (ABI-frozen), so destroying the
/// last live Event object of a type aborts waiters blocked on that magic.
/// Creation/destruction and the scheduler-held liveness probe use a short
/// IfMutex + Vec (never held while taking SCHEDULER), tracking arbitrary
/// numbers of distinct event types exactly.
static EVENT_LIVE: crate::hal::x64::irql::IfMutex<alloc::vec::Vec<(u32, u32)>> =
    crate::hal::x64::irql::IfMutex::new(alloc::vec::Vec::new());
/// Set once any Event object of the internal network-config type is created;
/// kernel-internal direct waits on that type before any object exists are
/// legitimate and must not be treated as destroyed-object waits.
static NET_EVENT_OBJECT_SEEN: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

pub(crate) fn event_object_registered(event_type: u32) {
    if event_type == crate::eventbus::EVENT_NET_CONFIG_CHANGED {
        NET_EVENT_OBJECT_SEEN.store(true, core::sync::atomic::Ordering::Release);
    }
    let mut live = EVENT_LIVE.lock();
    if let Some(entry) = live.iter_mut().find(|e| e.0 == event_type) {
        entry.1 = entry.1.saturating_add(1);
    } else {
        live.push((event_type, 1));
    }
}

/// Returns true when the last live Event object of this type was destroyed.
pub(crate) fn event_object_unregistered(event_type: u32) -> bool {
    let mut live = EVENT_LIVE.lock();
    let Some(pos) = live.iter().position(|e| e.0 == event_type) else {
        return false;
    };
    if live[pos].1 <= 1 {
        live.swap_remove(pos);
        true
    } else {
        live[pos].1 -= 1;
        false
    }
}

fn event_type_alive(event_type: u32) -> bool {
    // Short critical section; EVENT_LIVE is never held while acquiring the
    // scheduler lock, so taking it here obeys SCHEDULER -> object order and
    // avoids a conservative false-alive result during destroy/reconcile races.
    let live = EVENT_LIVE.lock();
    if live.iter().any(|e| e.0 == event_type && e.1 > 0) {
        return true;
    }
    // Direct kernel waits on EVENT_NET_CONFIG_CHANGED (without an Event Ob)
    // are not destroyed-object waits until an Event object of that type has
    // actually existed.
    event_type == crate::eventbus::EVENT_NET_CONFIG_CHANGED
        && !NET_EVENT_OBJECT_SEEN.load(core::sync::atomic::Ordering::Acquire)
}

pub fn wait_target_abort_result(magic: u64) -> Option<u64> {
    use crate::kwait::{WaitReason, WAIT_ABORT_RESULT_BAD_HANDLE, WAIT_ABORT_RESULT_NOT_FOUND};
    match WaitReason::decode_magic(magic)? {
        WaitReason::PipeRead { pipe_id } => {
            crate::object::pipe::PIPE_MANAGER.wait_abort_result(pipe_id, false)
        }
        WaitReason::PipeWrite { pipe_id } => {
            crate::object::pipe::PIPE_MANAGER.wait_abort_result(pipe_id, true)
        }
        WaitReason::Timer { timer_id } => {
            if crate::object::timer::timer_exists_public(timer_id) {
                None
            } else {
                Some(WAIT_ABORT_RESULT_NOT_FOUND)
            }
        }
        WaitReason::Semaphore { sem_id } => {
            if crate::object::semaphore::semaphore_exists_public(sem_id) {
                None
            } else {
                Some(WAIT_ABORT_RESULT_NOT_FOUND)
            }
        }
        WaitReason::SocketRead { socket_id }
        | WaitReason::SocketConnect { socket_id }
        | WaitReason::SocketAccept { socket_id }
        | WaitReason::SocketWrite { socket_id } => {
            if socket_public_alive(socket_id) {
                None
            } else {
                Some(WAIT_ABORT_RESULT_BAD_HANDLE)
            }
        }
        WaitReason::Event { event_type } => {
            if event_type_alive(event_type) {
                None
            } else {
                Some(WAIT_ABORT_RESULT_NOT_FOUND)
            }
        }
        _ => None,
    }
}

pub fn ob_dispatch_read(object_id: ObId, offset: u64, buf: &mut [u8]) -> Option<usize> {
    let obj = ob_lookup(object_id)?;
    obj.ops?.read(object_id, obj.native_id, offset, buf)
}
pub fn ob_dispatch_write(object_id: ObId, offset: u64, buf: &[u8]) -> Option<usize> {
    let obj = ob_lookup(object_id)?;
    obj.ops?.write(object_id, obj.native_id, offset, buf)
}
pub fn ob_dispatch_ioctl(object_id: ObId, cmd: u32, arg: u64) -> Option<i64> {
    let obj = ob_lookup(object_id)?;
    obj.ops?.ioctl(object_id, obj.native_id, cmd, arg)
}
pub fn ob_dispatch_wait(object_id: ObId) -> Option<bool> {
    let obj = ob_lookup(object_id)?;
    obj.ops?.wait(object_id, obj.native_id)
}

pub fn register_object_tests() {
    use crate::{test_case, test_eq, test_false, test_true};
    namespace::register_namespace_tests();
    resource::register_resource_tests();

    test_case!("ob_create_lookup", {
        let id = ob_create_object(ObType::Process, "test_proc", 42, 0, None).unwrap();
        test_true!(id > 0);
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.id, id);
        test_eq!(obj.obj_type, ObType::Process);
        test_eq!(obj.native_id, 42);
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_destroy_fails_with_ref", {
        let id = ob_create_object(ObType::Driver, "test_drv", 1, 0, None).unwrap();
        ob_reference(id).unwrap();
        let result = ob_destroy_object(id);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), ObError::RefCountHeld);
        ob_dereference(id).unwrap();
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_refcount", {
        let id = ob_create_object(ObType::Device, "ref_test", 0, 0, None).unwrap();
        let r1 = ob_reference(id).unwrap();
        test_eq!(r1, 2);
        let r2 = ob_dereference(id).unwrap();
        test_eq!(r2, 1);
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_double_destroy_fails", {
        let id = ob_create_object(ObType::MemoryRegion, "double", 0, 0, None).unwrap();
        ob_destroy_object(id).unwrap();
        let result = ob_destroy_object(id);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), ObError::NotFound);
    });

    // #661 probe: an ObOperations whose on_destroy records what it can observe
    // about its own object. After the fix the object must already be unlinked.
    static PROBE_CALLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    static PROBE_REACHABLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    static PROBE_REF_OK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    struct ProbeOnDestroyOps;
    impl ObOperations for ProbeOnDestroyOps {
        fn on_destroy(&self, id: ObId, _native_id: u64) {
            use core::sync::atomic::Ordering;
            PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
            if ob_lookup(id).is_some() {
                PROBE_REACHABLE.store(true, Ordering::SeqCst);
            }
            if ob_reference(id).is_ok() {
                PROBE_REF_OK.store(true, Ordering::SeqCst);
            }
        }
    }
    static PROBE_OPS: ProbeOnDestroyOps = ProbeOnDestroyOps;

    test_case!("ob_close_finalize_unlinks_before_callback", {
        // #661: the object must be unlinked BEFORE on_destroy runs, so it cannot
        // be resurrected by a concurrent reference/open and on_destroy cannot
        // run twice.
        use core::sync::atomic::Ordering;
        PROBE_CALLS.store(0, Ordering::SeqCst);
        PROBE_REACHABLE.store(false, Ordering::SeqCst);
        PROBE_REF_OK.store(false, Ordering::SeqCst);
        let id = ob_create_object(ObType::Event, "finalize_probe", 0, 0, Some(&PROBE_OPS)).unwrap();
        ob_close_object(id).unwrap();
        test_eq!(PROBE_CALLS.load(Ordering::SeqCst), 1);
        test_false!(PROBE_REACHABLE.load(Ordering::SeqCst));
        test_false!(PROBE_REF_OK.load(Ordering::SeqCst));
        test_true!(ob_lookup(id).is_none());
        // A second close is NotFound and must NOT invoke on_destroy again.
        test_eq!(ob_close_object(id).unwrap_err(), ObError::NotFound);
        test_eq!(PROBE_CALLS.load(Ordering::SeqCst), 1);
    });

    test_case!("ob_destroy_removes_security_descriptor", {
        // #664: the SecurityDescriptor is released on destroy (no leak, no
        // bleed onto a reused ObId).
        use crate::security::acl::SecurityDescriptor;
        let id = ob_create_object(ObType::Event, "sd_probe", 0, 0, None).unwrap();
        ob_set_security(id, SecurityDescriptor::new()).unwrap();
        test_true!(OB_SECURITY.lock().contains_key(&id));
        ob_destroy_object(id).unwrap();
        test_true!(!OB_SECURITY.lock().contains_key(&id));
    });

    test_case!("ob_refcount_overflow_underflow_observable", {
        // #663: refcount saturation and underflow are observable, not silent.
        let (o0, u0) = ob_refcount_stats();
        let id = ob_create_object(ObType::Event, "rc_probe", 0, 0, None).unwrap();
        // Underflow: decrement an already-zero count.
        ob_dereference(id).unwrap(); // 1 -> 0
        ob_dereference(id).unwrap(); // 0 -> underflow counted
        let (_o1, u1) = ob_refcount_stats();
        test_eq!(u1 - u0, 1);
        // Overflow: reference at u32::MAX saturates and is counted.
        ob_set_refcount_for_test(id, u32::MAX).unwrap();
        ob_reference(id).unwrap();
        let (o2, _u2) = ob_refcount_stats();
        test_eq!(o2 - o0, 1);
        // Restore a destroyable count and clean up.
        ob_set_refcount_for_test(id, 1).unwrap();
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_lookup_not_found", {
        let result = ob_lookup(9999);
        test_true!(result.is_none());
    });

    test_case!("neodos05_ob_id_index_consistency", {
        // Create/destroy churn: the O(log n) id index must stay consistent, and
        // freed slots must be reusable under a fresh id (NEODOS-05 / #635).
        let mut ids = alloc::vec::Vec::new();
        for i in 0..32u64 {
            ids.push(ob_create_object(ObType::Event, "idx", i, 0, None).unwrap());
        }
        for (i, id) in ids.iter().enumerate() {
            if i % 2 == 0 { ob_destroy_object(*id).unwrap(); }
        }
        for (i, id) in ids.iter().enumerate() {
            test_eq!(ob_lookup(*id).is_some(), i % 2 == 1);
        }
        // Slot reuse: a fresh object gets a new id that also resolves.
        let fresh = ob_create_object(ObType::Event, "idx_reuse", 999, 0, None).unwrap();
        test_true!(ob_lookup(fresh).is_some());
        test_true!(!ids.contains(&fresh));
        ob_destroy_object(fresh).unwrap();
        for (i, id) in ids.iter().enumerate() {
            if i % 2 == 1 { ob_destroy_object(*id).unwrap(); }
        }
        for id in &ids {
            test_true!(ob_lookup(*id).is_none());
        }
    });

    test_case!("ob_enum_snapshot", {
        let start_count = ob_count();
        let id1 = ob_create_object(ObType::Process, "snap1", 10, 0, None).unwrap();
        let id2 = ob_create_object(ObType::Driver, "snap2", 20, 0, None).unwrap();
        let snap = ob_enum_snapshot();
        test_eq!(snap.len(), start_count + 2);
        let snap1 = snap.iter().find(|s| s.id == id1).unwrap();
        test_eq!(snap1.name, "snap1");
        test_eq!(snap1.obj_type, ObType::Process);
        ob_destroy_object(id1).unwrap();
        ob_destroy_object(id2).unwrap();
    });

    test_case!("ob_open_close", {
        let id = ob_create_object(ObType::Filesystem, "open_close", 99, 0, None).unwrap();
        ob_open_object(id, 0).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.refcount, 2);
        ob_close_object(id).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.refcount, 1);
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_type_strings", {
        test_eq!(ObType::Process.to_str(), "PROCESS");
        test_eq!(ObType::Driver.to_str(), "DRIVER");
        test_eq!(ObType::Unknown.to_str(), "UNKNOWN");
        test_eq!(ObType::Key.to_str(), "REGKEY");
        test_eq!(ObType::Semaphore.to_str(), "SEMAPHORE");
        test_eq!(ObType::Timer.to_str(), "TIMER");
        test_eq!(ObType::Section.to_str(), "SECTION");
        test_eq!(ObType::Session.to_str(), "SESSION");
    });

    test_case!("ob_session_object", {
        // USR-P1a: Session is a first-class ObType (=19) usable as an object.
        test_eq!(ObType::Session as u32, 19);
        let id = ob_create_object(ObType::Session, "p1a_session", 0, 0, None).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.obj_type, ObType::Session);
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_error_codes", {
        test_eq!(ObError::NotFound.as_err_code(), -1);
        test_eq!(ObError::RefCountHeld.as_err_code(), -4);
        test_eq!(ObError::Success.as_err_code(), 0);
        test_eq!(ObError::Success.to_str(), "SUCCESS");
        test_eq!(ObError::RefCountHeld.to_str(), "REFCOUNT_HELD");
    });

    // ── OB-004: ob_close_object auto-destroy ──

    test_case!("ob_close_object_auto_destroy", {
        let id = ob_create_object(ObType::Filesystem, "close_file", 0, 0, None).unwrap();
        let before = ob_count();
        ob_close_object(id).unwrap();
        test_true!(ob_lookup(id).is_none());
        test_eq!(ob_count(), before - 1);
    });

    test_case!("ob_close_object_keeps_alive_with_refs", {
        let id = ob_create_object(ObType::Pipe, "close_pipe", 0, 0, None).unwrap();
        ob_open_object(id, 0).unwrap(); // refcount 1→2
        ob_close_object(id).unwrap();   // refcount 2→1 (kept alive)
        test_true!(ob_lookup(id).is_some());
        test_eq!(ob_lookup(id).unwrap().refcount, 1);
        ob_close_object(id).unwrap();   // refcount 1→0 → auto-destroy
        test_true!(ob_lookup(id).is_none());
    });

    // ── OB-005: init_object_manager creates root + base types ──

    test_case!("ob_init_root_directory", {
        let snap = ob_enum_snapshot();
        test_true!(ob_count() >= 11);
        let root = snap.iter().find(|s| s.name == "\\");
        test_true!(root.is_some());
        if let Some(r) = root {
            test_eq!(r.obj_type, ObType::Directory);
        }
    });

    test_case!("ob_init_type_entries", {
        let snap = ob_enum_snapshot();
        let names: alloc::vec::Vec<&str> = snap.iter().map(|s| s.name.as_str()).collect();
        test_true!(names.contains(&"Process"));
        test_true!(names.contains(&"Pipe"));
        test_true!(names.contains(&"Device"));
        test_true!(names.contains(&"Filesystem"));
    });

    // ── OB-010: ob_open_path tests ──

    test_case!("ob_open_path_existing_object", {
        // Register an object and insert it into the namespace
        let id = ob_create_object(ObType::Driver, "test_drv", 42, 0, None).unwrap();
        let _ = crate::object::namespace::ob_create_directory("\\Driver"); // ensure dir exists
        let _ = crate::object::namespace::ob_insert_object("\\Driver\\test_drv", id);

        let admin_token = crate::security::token::Token::new_admin();
        let opened_id = ob_open_path("\\Driver\\test_drv", &admin_token,
            crate::security::acl::ACCESS_READ).unwrap();
        test_eq!(opened_id, id);
        // refcount should be 2 (1 from create + 1 from open)
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.refcount, 2);

        // Cleanup: close releases the open reference
        ob_close_object(id).unwrap();
        ob_destroy_object(id).unwrap();
        let _ = crate::object::namespace::ob_remove_object("\\Driver\\test_drv");
    });

    test_case!("ob_open_path_not_found", {
        let admin_token = crate::security::token::Token::new_admin();
        let result = ob_open_path("\\NonExistent\\Path", &admin_token,
            crate::security::acl::ACCESS_READ);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), ObError::NotFound);
    });

    test_case!("ob_open_path_access_denied", {
        // Create an object with a restrictive SD (deny user access)
        let id = ob_create_object(ObType::Driver, "secure_drv", 0, 0, None).unwrap();
        let _ = crate::object::namespace::ob_create_directory("\\Driver");
        let _ = crate::object::namespace::ob_insert_object("\\Driver\\secure_drv", id);

        // Set a SD that denies user tokens ACCESS_READ
        use crate::security::acl::{Acl, Ace, SecurityDescriptor};
        let mut acl = Acl::new();
        let user_sid = crate::security::sid::sid_builtin_user();
        acl.add_ace(Ace::deny(user_sid, crate::security::acl::ACCESS_READ));
        let sd = SecurityDescriptor::new().with_dacl(acl);
        ob_set_security(id, sd).unwrap();

        // Try to open with a user token → should be denied
        let user_token = crate::security::token::Token::new_user();
        let result = ob_open_path("\\Driver\\secure_drv", &user_token,
            crate::security::acl::ACCESS_READ);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), ObError::AccessDenied);

        // Admin should still be able to open (admin bypass)
        let admin_token = crate::security::token::Token::new_admin();
        let opened_id = ob_open_path("\\Driver\\secure_drv", &admin_token,
            crate::security::acl::ACCESS_READ).unwrap();
        test_eq!(opened_id, id);

        ob_close_object(id).unwrap();
        ob_destroy_object(id).unwrap();
        let _ = crate::object::namespace::ob_remove_object("\\Driver\\secure_drv");
    });

    test_case!("ob_security_change_requires_owner_or_admin", {
        use crate::security::acl::SecurityDescriptor;
        use crate::security::token::Token;

        let id = ob_create_object(ObType::Event, "sd_owner_probe", 0, 0, None).unwrap();
        let user = Token::new_user();
        let admin = Token::new_admin();

        // No descriptor: holding a handle is not enough; admin only.
        test_true!(ob_can_set_security(id, &admin));
        test_false!(ob_can_set_security(id, &user));

        let mut sd = SecurityDescriptor::new();
        sd.owner = Some(user.sid);
        ob_set_security(id, sd).unwrap();
        test_true!(ob_can_set_security(id, &user));
        test_true!(ob_can_set_security(id, &admin));

        let guest = Token::new(crate::security::sid::sid_builtin_guest(), false);
        test_false!(ob_can_set_security(id, &guest));

        // Empty DACL (deny all) must not change the ownership rule.
        let mut empty = SecurityDescriptor::new().with_dacl(crate::security::acl::Acl::new());
        empty.owner = Some(user.sid);
        ob_set_security(id, empty).unwrap();
        test_true!(ob_can_set_security(id, &user));
        test_false!(ob_can_set_security(id, &guest));

        ob_destroy_object(id).unwrap();
    });

    test_case!("vfs_trust_bundle_is_in_the_image", {
        // #786: the image builder must ship the trust bundle where libtrust
        // reads it, and the VFS must resolve it for every token.
        let plain = "C:\\NeoDOS\\System\\config\\roots.der";
        let resolved = crate::globals::with_vfs(|vfs| vfs.resolve_path(plain).ok());
        match resolved {
            Some((drive, node)) => crate::serial_println!(
                "[TRUST] roots.der resolved drive={} inode={} size={}",
                drive, node.inode, node.size
            ),
            None => crate::serial_println!("[TRUST] roots.der resolve FAILED"),
        }
        test_true!(resolved.is_some());
        test_true!(resolved.map(|(_, n)| n.size > 16).unwrap_or(false));
    });

    test_case!("ob_open_path_vfs_default_dacl", {
        // Image entries have security_id = 0, i.e. the safe default:
        // Everyone read/execute, SYSTEM/Administrators write. A user can read
        // the system hive but cannot open it for writing.
        let path = "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\SYSTEM.hiv";
        let user = crate::security::token::Token::new_user();
        let id = ob_open_path(path, &user, crate::security::acl::ACCESS_READ)
            .expect("user can read SYSTEM.hiv");
        ob_close_object(id).unwrap();

        let denied = ob_open_path(path, &user, crate::security::acl::ACCESS_WRITE);
        test_eq!(denied, Err(ObError::AccessDenied));

        let admin = crate::security::token::Token::new_admin();
        let id = ob_open_path(path, &admin, crate::security::acl::ACCESS_WRITE)
            .expect("admin can open SYSTEM.hiv for writing");
        ob_close_object(id).unwrap();
    });

    // #971: both separators must produce the same traversal checks.
    test_case!("ob_open_path_slash_checks_directory_execute", {
        use crate::security::acl::{
            Ace, Acl, SecurityDescriptor, ACCESS_EXECUTE, ACCESS_READ,
            serialize_security_descriptor,
        };
        use crate::security::sid::sid_world;
        use crate::security::token::Token;

        let dir = "C:\\Temp\\OB971";
        let file = "C:\\Temp\\OB971\\F.TXT";
        let setup = crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\Temp");
            let _ = vfs.mkdir(dir);
            let _ = vfs.create(file);
            let (dd, dn) = vfs.resolve_path(dir).ok()?;
            let (fd, fnn) = vfs.resolve_path(file).ok()?;
            Some((dd, dn, fd, fnn))
        })
        .expect("create OB971 fixture");

        crate::globals::with_vfs(|vfs| {
            let mut acl = Acl::new();
            acl.add_ace(Ace::deny(sid_world(), ACCESS_EXECUTE));
            let dir_sd = SecurityDescriptor::new().with_dacl(acl);
            let dir_bytes = serialize_security_descriptor(&dir_sd).unwrap();
            vfs.set_security_bytes(setup.0, setup.1.inode, &dir_bytes).unwrap();

            let mut acl = Acl::new();
            acl.add_ace(Ace::allow(sid_world(), ACCESS_READ));
            let file_sd = SecurityDescriptor::new().with_dacl(acl);
            let file_bytes = serialize_security_descriptor(&file_sd).unwrap();
            vfs.set_security_bytes(setup.2, setup.3.inode, &file_bytes).unwrap();
        });

        let user = Token::new_user();
        let backslash = "\\Global\\FileSystem\\C:\\Temp\\OB971\\F.TXT";
        let slash = "\\Global\\FileSystem\\C:/Temp/OB971/F.TXT";
        let mixed = "\\Global\\FileSystem\\C:\\Temp/OB971\\F.TXT";
        let dots = "\\Global\\FileSystem\\C:\\Temp\\.\\OB971\\.\\F.TXT";
        let dots_slash = "\\Global\\FileSystem\\C:/Temp/./OB971/./F.TXT";
        for path in [backslash, slash, mixed, dots, dots_slash] {
            crate::test_eq!(ob_open_path(path, &user, ACCESS_READ), Err(ObError::AccessDenied));
        }

        crate::globals::with_vfs(|vfs| {
            let _ = vfs.remove_file(file);
            let _ = vfs.remove_dir(dir);
        });
    });

    // #1001: a stale FS namespace object without a descriptor must not grant
    // access before the VFS DACL is evaluated.
    test_case!("ob_open_path_ignores_fs_namespace_entry", {
        use crate::security::acl::{
            Ace, Acl, SecurityDescriptor, ACCESS_READ, serialize_security_descriptor,
        };
        use crate::security::sid::sid_world;
        use crate::security::token::Token;

        let dir = "C:\\Temp\\OB1001";
        let file = "C:\\Temp\\OB1001\\F.TXT";
        let setup = crate::globals::with_vfs(|vfs| {
            let _ = vfs.mkdir("C:\\Temp");
            let _ = vfs.mkdir(dir);
            let _ = vfs.create(file);
            let (fd, fnn) = vfs.resolve_path(file).ok()?;
            Some((fd, fnn))
        })
        .expect("create OB1001 fixture");

        crate::globals::with_vfs(|vfs| {
            let mut acl = Acl::new();
            acl.add_ace(Ace::deny(sid_world(), ACCESS_READ));
            let sd = SecurityDescriptor::new().with_dacl(acl);
            let bytes = serialize_security_descriptor(&sd).unwrap();
            vfs.set_security_bytes(setup.0, setup.1.inode, &bytes).unwrap();
        });

        let ns_name = "\\Global\\FileSystem\\C:\\Temp\\OB1001\\F.TXT";
        let stale = ob_create_object(
            ObType::Filesystem,
            ns_name,
            setup.1.inode as u64,
            setup.0 as u32,
            None,
        )
        .unwrap();
        let _ = namespace::ob_create_directory_tree(ns_name);
        namespace::ob_insert_object(ns_name, stale).unwrap();

        let user = Token::new_user();
        crate::test_eq!(ob_open_path(ns_name, &user, ACCESS_READ), Err(ObError::AccessDenied));

        let _ = namespace::ob_remove_object(ns_name);
        let _ = ob_destroy_object(stale);
        crate::globals::with_vfs(|vfs| {
            let _ = vfs.remove_file(file);
            let _ = vfs.remove_dir(dir);
        });
    });

    test_case!("ob_open_path_trust_bundle_is_runtime_immutable", {
        // #786: roots.der ships with the image; neither users nor admins may
        // open it for writing or deleting at runtime.
        use crate::security::acl::{ACCESS_DELETE, ACCESS_READ, ACCESS_WRITE};
        use crate::security::token::Token;

        let user = Token::new_user();
        let admin = Token::new_admin();
        for path in [
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\roots.der",
            // #985: equivalent spellings must hit the same immutable check.
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\..\\config\\roots.der",
            "\\Global\\FileSystem\\C:/NeoDOS/System/config/../config/roots.der",
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\.\\roots.der\\",
        ] {
            for token in [&user, &admin] {
                let id = ob_open_path(path, token, ACCESS_READ)
                    .expect("trust bundle is readable");
                ob_close_object(id).unwrap();
                test_eq!(ob_open_path(path, token, ACCESS_WRITE), Err(ObError::AccessDenied));
                test_eq!(ob_open_path(path, token, ACCESS_DELETE), Err(ObError::AccessDenied));
            }
        }
    });

    test_case!("ob_open_path_protects_system_config_files", {
        // #786: the hive and the trust bundle are readable by everyone but
        // writable only by SYSTEM/Administrators (image entries use the safe
        // default DACL when security_id = 0).
        use crate::security::acl::ACCESS_READ;
        use crate::security::token::Token;

        let user = Token::new_user();
        let admin = Token::new_admin();
        for file in ["SYSTEM.hiv", "SOFTWARE.hiv"] {
            let path = alloc::format!(
                "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\{}",
                file
            );
            let id = ob_open_path(&path, &user, ACCESS_READ)
                .unwrap_or_else(|_| panic!("user cannot read {}", file));
            ob_close_object(id).unwrap();
            test_eq!(
                ob_open_path(&path, &user, crate::security::acl::ACCESS_WRITE),
                Err(ObError::AccessDenied)
            );
            let id = ob_open_path(&path, &admin, crate::security::acl::ACCESS_WRITE)
                .unwrap_or_else(|_| panic!("admin cannot write {}", file));
            ob_close_object(id).unwrap();
        }
    });

    test_case!("ob_open_path_non_existent_object_in_namespace", {
        // Path exists in namespace but ObId doesn't match any ObObject
        let admin_token = crate::security::token::Token::new_admin();
        let result = ob_open_path("\\Driver\\nonexistent", &admin_token,
            crate::security::acl::ACCESS_READ);
        test_true!(result.is_err());
        test_eq!(result.unwrap_err(), ObError::NotFound);
    });

    // ── OBF-03: ObType::Thread ──

    test_case!("ob_type_thread_enum", {
        let t = ObType::Thread;
        test_eq!(t as u32, 16);
        test_eq!(t.to_str(), "THREAD");
    });

    // ── OBF-01: ObInfoClass variants ──

    test_case!("ob_info_class_variants", {
        test_eq!(crate::object::types::ObInfoClass::CpuInfo as u32, 7);
        test_eq!(crate::object::types::ObInfoClass::ReadContent as u32, 15);
        test_eq!(crate::object::types::ObInfoClass::VolumeLabel as u32, 16);
        test_eq!(crate::object::types::ObInfoClass::Basic as u32, 0);
        test_eq!(crate::object::types::ObInfoClass::Process as u32, 3);
    });

    // ── OBF-02: ObSetInfoClass variants ──

    test_case!("ob_set_info_class_variants", {
        test_eq!(crate::object::types::ObSetInfoClass::ProcessTerminate as u32, 4);
        test_eq!(crate::object::types::ObSetInfoClass::VfsRename as u32, 6);
        test_eq!(crate::object::types::ObSetInfoClass::WriteContent as u32, 7);
        test_eq!(crate::object::types::ObSetInfoClass::SetCwd as u32, 8);
        test_eq!(crate::object::types::ObSetInfoClass::SetVolumeLabel as u32, 9);
        test_eq!(crate::object::types::ObSetInfoClass::ProcessPriority as u32, 0);
        test_eq!(crate::object::types::ObSetInfoClass::SetProcessVt as u32, 17);
    });

    // ── OBF-04: Thread ObObject lifecycle ──

    test_case!("ob_thread_create_and_destroy", {
        let id = ob_create_object(ObType::Thread, "\\Ob\\Thread\\42", 42, 0, None).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.obj_type, ObType::Thread);
        test_eq!(obj.native_id, 42);
        ob_destroy_object(id).unwrap();
    });

    test_case!("ob_thread_type_in_enum_snapshot", {
        let id = ob_create_object(ObType::Thread, "\\Ob\\Thread\\99", 99, 0, None).unwrap();
        let snap = ob_enum_snapshot();
        let found = snap.iter().find(|s| s.id == id).unwrap();
        test_eq!(found.obj_type, ObType::Thread);
        test_eq!(found.native_id, 99);
        ob_destroy_object(id).unwrap();
    });

    // ── Legacy compat tests (migrated from kobj/mod.rs) ──

    test_case!("kobj_register_unregister", {
        let id = ob_create_object(ObType::Process, "test_proc", 42, 0, None).unwrap();
        test_true!(id > 0);
        ob_destroy_object(id).unwrap();
    });

    test_case!("kobj_refcount", {
        let id = ob_create_object(ObType::Driver, "test_drv", 1, 0, None).unwrap();
        let r1 = ob_reference(id).unwrap();
        test_eq!(r1, 2);
        let r2 = ob_dereference(id).unwrap();
        test_eq!(r2, 1);
        ob_destroy_object(id).unwrap();
    });

    test_case!("kobj_type_enum", {
        test_eq!(ObType::Process.to_str(), "PROCESS");
        test_eq!(ObType::Driver.to_str(), "DRIVER");
        test_eq!(ObType::Pipe.to_str(), "PIPE");
        test_eq!(ObType::Symlink.to_str(), "SYMLINK");
        test_eq!(ObType::MountPoint.to_str(), "MOUNTPOINT");
        test_eq!(ObType::Unknown.to_str(), "UNKNOWN");
    });

    test_case!("kobj_entry_name", {
        let id = ob_create_object(ObType::Device, "my_device", 0, 0, None).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.name_str(), "my_device");
        test_eq!(obj.obj_type, ObType::Device);
        test_eq!(obj.native_id, 0);
        ob_destroy_object(id).unwrap();
    });

    test_case!("kobj_registry_dynamic", {
        let mut ids = alloc::vec::Vec::new();
        for i in 0..128 {
            let name = alloc::format!("fill_{}", i);
            if let Ok(id) = ob_create_object(ObType::Unknown, &name, 0, 0, None) {
                ids.push(id);
            } else {
                break;
            }
        }
        test_eq!(ids.len(), 128);
        let one_more_id = ob_create_object(ObType::Unknown, "one_more", 0, 0, None).unwrap();
        let extra_id = ob_create_object(ObType::Unknown, "extra", 0, 0, None).unwrap();
        test_true!(extra_id > 0);
        for id in ids {
            ob_destroy_object(id).unwrap();
        }
        ob_destroy_object(one_more_id).unwrap();
        ob_destroy_object(extra_id).unwrap();
    });

    test_case!("kobj_lookup", {
        let id = ob_create_object(ObType::Filesystem, "lookup_test", 99, 0, None).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.native_id, 99);
        test_eq!(obj.obj_type, ObType::Filesystem);
        ob_destroy_object(id).unwrap();
        test_true!(ob_lookup(id).is_none());
    });

    test_case!("kobj_double_unregister", {
        let id = ob_create_object(ObType::MemoryRegion, "double", 0, 0, None).unwrap();
        test_true!(ob_destroy_object(id).is_ok());
        test_true!(ob_destroy_object(id).is_err());
    });

    test_case!("kobj_count", {
        let start = ob_count();
        let id1 = ob_create_object(ObType::Process, "cnt1", 0, 0, None).unwrap();
        let id2 = ob_create_object(ObType::Driver, "cnt2", 0, 0, None).unwrap();
        test_eq!(ob_count(), start + 2);
        ob_destroy_object(id1).unwrap();
        test_eq!(ob_count(), start + 1);
        ob_destroy_object(id2).unwrap();
        test_eq!(ob_count(), start);
    });

    // ── VFS-1.2: ObOpen → VFS ownership ──

    test_case!("vfs_ownership_obid_valid_after_close", {
        // Verify an ObObject created with FileHandleOps can be closed properly
        let id = ob_create_object(ObType::Filesystem, "test_file", 42, 0, Some(&FILE_HANDLE_OPS)).unwrap();
        test_true!(id > 0);
        let obj = ob_lookup(id).unwrap();
        test_eq!(obj.native_id, 42);
        test_eq!(obj.obj_type, ObType::Filesystem);
        test_true!(obj.ops.is_some());

        // ob_close_object should deref then auto-destroy (refcount was 1, goes to 0)
        ob_close_object(id).unwrap();
        test_true!(ob_lookup(id).is_none());
    });

    test_case!("vfs_ownership_namespace_entry_cleanup", {
        // Verify file handles do NOT create namespace entries
        // (VFS-1.2: ephemeral ObObject without namespace insertion)
        let id = ob_create_object(ObType::Filesystem, "test_no_ns", 99, 0, Some(&FILE_HANDLE_OPS)).unwrap();
        test_true!(id > 0);

        // Should NOT be findable via namespace lookup
        let ns_result = crate::object::namespace::ob_lookup_path("\\Global\\FileSystem\\C:\\test_no_ns");
        test_true!(ns_result.is_err());

        // Clean up
        ob_close_object(id).unwrap();
        test_true!(ob_lookup(id).is_none());
    });

    // ── VFS-1.3: Stale namespace entry cleanup ──

    test_case!("vfs_namespace_cleanup_on_destroy", {
        // Create an object and insert it into the namespace
        let id = ob_create_object(ObType::Filesystem, "ns_destroy", 42, 0, None).unwrap();
        let _ = crate::object::namespace::ob_create_directory("\\TestDir");
        let _ = crate::object::namespace::ob_insert_object("\\TestDir\\cleanup_destroy", id);

        // Verify it's in the namespace
        let ns_id = crate::object::namespace::ob_lookup_path("\\TestDir\\cleanup_destroy").unwrap();
        test_eq!(ns_id, id);

        // Destroy the object -> should also remove the namespace entry
        ob_destroy_object(id).unwrap();

        // Verify namespace entry is gone
        let ns_result = crate::object::namespace::ob_lookup_path("\\TestDir\\cleanup_destroy");
        test_true!(ns_result.is_err());
    });

    test_case!("vfs_namespace_cleanup_on_close", {
        // Create an object and insert it into the namespace
        let id = ob_create_object(ObType::Filesystem, "ns_close", 99, 0, None).unwrap();
        let _ = crate::object::namespace::ob_insert_object("\\TestDir\\cleanup_close", id);

        // Verify it's in the namespace
        let ns_id = crate::object::namespace::ob_lookup_path("\\TestDir\\cleanup_close").unwrap();
        test_eq!(ns_id, id);

        // Close the object (refcount 1→0) -> should auto-destroy and clean up namespace
        ob_close_object(id).unwrap();
        test_true!(ob_lookup(id).is_none());

        // Verify namespace entry is gone
        let ns_result = crate::object::namespace::ob_lookup_path("\\TestDir\\cleanup_close");
        test_true!(ns_result.is_err());
    });

    // ── NS-1.1 / NS-1.2: Protected root dirs via ob_insert_object_checked ──

    test_case!("ob_insert_object_checked_rejects_protected_parent", {
        let _ = crate::object::namespace::ob_create_directory("\\TestNS");
        let id = ob_create_object(ObType::Filesystem, "test_protected", 1, 0, None).unwrap();
        // Mark \TestNS as protected
        let _ = crate::object::namespace::ob_set_protected("\\TestNS", true);
        let result = crate::object::namespace::ob_insert_object_checked("\\TestNS\\Hacked", id);
        test_true!(result.is_err());
        // Cleanup: remove the protection, then destroy via the regular insert
        let _ = crate::object::namespace::ob_set_protected("\\TestNS", false);
        let _ = crate::object::namespace::ob_insert_object("\\TestNS\\Hacked", id);
        ob_destroy_object(id).unwrap_or(());
    });

    test_case!("ob_insert_object_checked_allows_normal_insert", {
        let _ = crate::object::namespace::ob_create_directory("\\TestNS");
        let id = ob_create_object(ObType::Filesystem, "test_normal", 1, 0, None).unwrap();
        // Mark it protected, but insert under a non-protected subdir
        let _ = crate::object::namespace::ob_set_protected("\\TestNS", true);
        let _ = crate::object::namespace::ob_create_directory("\\TestNS\\Sub");
        let result = crate::object::namespace::ob_insert_object_checked("\\TestNS\\Sub\\Normal", id);
        test_true!(result.is_ok());
        let _ = crate::object::namespace::ob_remove_object("\\TestNS\\Sub\\Normal");
        ob_destroy_object(id).unwrap_or(());
    });

    test_case!("ob_create_directory_checked_rejects_protected_parent", {
        let _ = crate::object::namespace::ob_create_directory("\\TestNS2");
        let _ = crate::object::namespace::ob_set_protected("\\TestNS2", true);
        let result = crate::object::namespace::ob_create_directory_checked("\\TestNS2\\HackedDir");
        test_true!(result.is_err());
    });

    test_case!("ob_create_directory_checked_allows_non_protected", {
        let _ = crate::object::namespace::ob_create_directory("\\TestNS3");
        let result = crate::object::namespace::ob_create_directory_checked("\\TestNS3\\NormalDir");
        test_true!(result.is_ok());
    });

    test_case!("vfs_namespace_no_orphan_on_close_with_refs", {
        // Create object, reference it, insert into namespace
        let id = ob_create_object(ObType::Filesystem, "ns_ref", 7, 0, None).unwrap();
        let _ = crate::object::namespace::ob_insert_object("\\TestDir\\cleanup_ref", id);
        ob_reference(id).unwrap();  // refcount 1→2

        // Close once (refcount 2→1) — object stays alive, namespace entry stays
        ob_close_object(id).unwrap();
        test_true!(ob_lookup(id).is_some());

        // Namespace entry should still be valid
        let ns_id = crate::object::namespace::ob_lookup_path("\\TestDir\\cleanup_ref").unwrap();
        test_eq!(ns_id, id);

        // Close again (refcount 1→0) — auto-destroy, namespace entry removed
        ob_close_object(id).unwrap();
        test_true!(ob_lookup(id).is_none());

        let ns_result = crate::object::namespace::ob_lookup_path("\\TestDir\\cleanup_ref");
        test_true!(ns_result.is_err());
    });

    // ── VFS-3.1: \Global\FileSystem\ enumeration delegates to VFS ──

    test_case!("vfs_namespace_filesystem_isolation", {
        // Insert a legacy namespace entry under \Global\FileSystem\
        let id = ob_create_object(ObType::Filesystem, "legacy_fs", 1, 0, None).unwrap();
        let _ = crate::object::namespace::ob_create_directory("\\Global\\FileSystem");
        let _ = crate::object::namespace::ob_insert_object("\\Global\\FileSystem\\LegacyEntry", id);

        // ob_enum_directory delegates to VFS, not namespace
        let entries = ob_enum_directory("\\Global\\FileSystem\\").unwrap();
        for e in &entries {
            let name_str = core::str::from_utf8(&e.name).unwrap_or("");
            test_true!(name_str != "LegacyEntry");
        }

        // Cleanup
        let _ = crate::object::namespace::ob_remove_object("\\Global\\FileSystem\\LegacyEntry");
        ob_destroy_object(id).unwrap_or(());
    });

    // ── VFS-3.3: ob_create(Directory) under \Global\FileSystem\ is rejected ──

    test_case!("vfs_namespace_protected_paths", {
        let result = ob_create_object_path(
            "\\Global\\FileSystem\\C:\\ProtectedDir",
            ObType::Directory,
            0, None,
        );
        test_true!(result.is_err());
    });

    // ── PowerManager tests ──

    test_case!("pm_create_powermanager_object", {
        let _ = namespace::ob_create_directory("\\System");
        let id = ob_create_object(ObType::PowerManager, "System\\PowerManager", 0, 0, Some(&power::POWER_MANAGER_OPS));
        test_true!(id.is_ok());
        if let Ok(obj_id) = id {
            let obj = ob_lookup(obj_id).unwrap();
            test_eq!(obj.obj_type, ObType::PowerManager);
            test_eq!(obj.native_id, 0);
            ob_close_object(obj_id).unwrap();
        }
    });

    test_case!("pm_open_powermanager_via_namespace", {
        let _ = namespace::ob_create_directory("\\System");
        let id = ob_create_object(ObType::PowerManager, "System\\PowerManager", 0, 0, Some(&power::POWER_MANAGER_OPS));
        test_true!(id.is_ok());
        if let Ok(obj_id) = id {
            let _ = namespace::ob_insert_object("\\System\\PowerManager", obj_id);
            let token = crate::security::token::Token::new_admin();
            let opened = ob_open_path("\\System\\PowerManager", &token, 3);
            test_true!(opened.is_ok());
            if let Ok(opened_id) = opened {
                let obj = ob_lookup(opened_id).unwrap();
                test_eq!(obj.obj_type, ObType::PowerManager);
                ob_close_object(opened_id).unwrap();
            }
            ob_close_object(obj_id).unwrap();
        }
    });

    test_case!("pm_powermanager_wrong_type_rejected", {
        let id = ob_create_object(ObType::Process, "not_power", 0, 0, None).unwrap();
        let obj = ob_lookup(id).unwrap();
        test_true!(obj.obj_type != ObType::PowerManager);
        ob_destroy_object(id).unwrap();
    });
}
