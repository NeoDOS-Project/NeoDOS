use super::*;

fn test_load_result(name: &[u8], base: *mut u8, total_size: usize, isolated: bool) -> NemV3LoadResult {
    NemV3LoadResult {
        base,
        total_size,
        text_base: core::ptr::null_mut(),
        rodata_base: core::ptr::null_mut(),
        data_base: core::ptr::null_mut(),
        text_size: 0,
        rodata_size: 0,
        data_size: 0,
        bss_size: 0,
        entry_init: None,
        entry_event: None,
        entry_activate: None,
        entry_fini: None,
        name: name.to_vec(),
        category: nem::DriverCategory::Demand,
        isolated,
        driver_id: 0,
    }
}

fn write_temp_nem(path: &str, name: &str) {
    use crate::nem::build_valid_nem_v3;
    let raw = build_valid_nem_v3(name, &[0x31, 0xC0, 0xC3], &[], &[], 0, &[]);
    crate::globals::with_vfs(|vfs| {
        let _ = vfs.mkdir("C:\\Temp");
        let _ = vfs.remove_file(path);
        vfs.create(path).map_err(|_| "create")?;
        let (drive, node) = vfs.resolve_path(path).map_err(|_| "resolve")?;
        let mut written = 0usize;
        while written < raw.len() {
            let n = vfs
                .write(drive, node.inode, written as u64, &raw[written..])
                .map_err(|_| "write")?;
            if n == 0 {
                return Err("short write");
            }
            written += n;
        }
        Ok::<(), &'static str>(())
    })
    .expect("write temp nem");
}

// ── Tests ──

pub fn register_hotreload_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use crate::test_ne;

    test_case!("hotreload_resource_track_untrack", {
        let mut registry = ResourceRegistry::new();
        registry.track(1, ResourceType::BlockDevice, 0);
        registry.track(1, ResourceType::BlockDevice, 1);
        registry.track(2, ResourceType::BlockDevice, 2);
        let res1 = registry.resources_for(1);
        test_eq!(res1.len(), 2);
        let res2 = registry.resources_for(2);
        test_eq!(res2.len(), 1);
        // Untrack one
        registry.untrack(1, ResourceType::BlockDevice, 0);
        let res1 = registry.resources_for(1);
        test_eq!(res1.len(), 1);
        test_eq!(res1[0].resource_id, 1);
        // Untrack all
        let removed = registry.untrack_all(2);
        test_eq!(removed.len(), 1);
        test_eq!(registry.resources_for(2).len(), 0);
    });

    test_case!("hotreload_resource_track_max", {
        let mut registry = ResourceRegistry::new();
        for i in 0..100 {
            registry.track(1, ResourceType::BlockDevice, i);
        }
        test_eq!(registry.resources_for(1).len(), 100);
        let removed = registry.untrack_all(1);
        test_eq!(removed.len(), 100);
    });

    test_case!("hotreload_registry_register", {
        let mut registry = HotReloadRegistry::new();
        let result = NemV3LoadResult {
            base: core::ptr::null_mut(),
            total_size: 4096,
            text_base: core::ptr::null_mut(),
            rodata_base: core::ptr::null_mut(),
            data_base: core::ptr::null_mut(),
            text_size: 1024,
            rodata_size: 1024,
            data_size: 1024,
            bss_size: 1024,
            entry_init: None,
            entry_event: None,
            entry_activate: None,
            entry_fini: None,
            name: b"TEST".to_vec(),
            category: nem::DriverCategory::System,
            isolated: false,
            driver_id: 0,
        };
        registry.register(42, &result);
        let entry = registry.get(42);
        test_true!(entry.is_some());
        test_eq!(entry.unwrap().driver_id, 42);
        registry.unregister(42);
        test_true!(registry.get(42).is_none());
    });

    test_case!("hotreload_registry_reregister", {
        let mut registry = HotReloadRegistry::new();
        let result1 = NemV3LoadResult {
            base: core::ptr::null_mut(),
            total_size: 4096,
            text_base: core::ptr::null_mut(),
            rodata_base: core::ptr::null_mut(),
            data_base: core::ptr::null_mut(),
            text_size: 1024,
            rodata_size: 1024,
            data_size: 1024,
            bss_size: 1024,
            entry_init: None,
            entry_event: None,
            entry_activate: None,
            entry_fini: None,
            name: b"RELOAD".to_vec(),
            category: nem::DriverCategory::System,
            isolated: false,
            driver_id: 0,
        };
        registry.register(1, &result1);
        let name1 = core::str::from_utf8(&registry.get(1).unwrap().name).unwrap_or("").to_string();
        test_eq!(name1.as_str(), "RELOAD");
        // Re-register same ID — replaces old entry
        let result2 = NemV3LoadResult {
            base: core::ptr::null_mut(),
            total_size: 2048,
            text_base: core::ptr::null_mut(),
            rodata_base: core::ptr::null_mut(),
            data_base: core::ptr::null_mut(),
            text_size: 512,
            rodata_size: 512,
            data_size: 512,
            bss_size: 512,
            entry_init: None,
            entry_event: None,
            entry_activate: None,
            entry_fini: None,
            name: b"V2".to_vec(),
            category: nem::DriverCategory::Boot,
            isolated: true,
            driver_id: 0,
        };
        registry.register(1, &result2);
        let entry = registry.get(1).unwrap();
        let name2 = core::str::from_utf8(&entry.name).unwrap_or("");
        test_eq!(name2, "V2");
        test_eq!(entry.isolated, true);
        test_eq!(entry.isolated_size, 2048);
    });

    test_case!("hotreload_init_event_handler", {
        // Verify the handler registration doesn't crash
        let id = driver_runtime::register_driver("HOTRELOAD_TEST", crate::nem::NemDriverType::Null, 1, 0).unwrap();
        let result = NemV3LoadResult {
            base: core::ptr::null_mut(),
            total_size: 100,
            text_base: core::ptr::null_mut(),
            rodata_base: core::ptr::null_mut(),
            data_base: core::ptr::null_mut(),
            text_size: 0,
            rodata_size: 0,
            data_size: 0,
            bss_size: 0,
            entry_init: None,
            entry_event: None,
            entry_activate: None,
            entry_fini: None,
            name: b"HOTRELOAD_TEST".to_vec(),
            category: nem::DriverCategory::System,
            isolated: false,
            driver_id: 0,
        };
        register_load_result(id, &result);
        let reg = HOT_RELOAD_REGISTRY.lock();
        let entry = reg.get(id);
        test_true!(entry.is_some());
        test_eq!(entry.unwrap().driver_id, id);
        drop(reg);
        HOT_RELOAD_REGISTRY.lock().unregister(id);
        driver_runtime::DRIVER_RUNTIME.lock().remove(id);
    });

    test_case!("hotreload_state_transitions", {
        // Test that the new state transitions work
        let mut rt = driver_runtime::DriverRuntime::new();
        let id = rt.register("HOTRELOAD", crate::nem::NemDriverType::Null, 1, 0).unwrap();
        // Full pipeline to Active
        rt.try_transition(id, DriverState::Initialized).unwrap();
        rt.try_transition(id, DriverState::Registered).unwrap();
        rt.try_transition(id, DriverState::Bound).unwrap();
        rt.try_transition(id, DriverState::Active).unwrap();
        test_eq!(rt.get(id).unwrap().state, DriverState::Active);
        // Active → Unloading (new transition) is an exclusive claim: a
        // second concurrent unload must be rejected.
        test_true!(rt.try_transition(id, DriverState::Unloading).is_ok());
        test_eq!(rt.get(id).unwrap().state, DriverState::Unloading);
        test_true!(rt.try_transition(id, DriverState::Unloading).is_err());
        // Unloading → Unloaded (new transition)
        test_true!(rt.try_transition(id, DriverState::Unloaded).is_ok());
        test_eq!(rt.get(id).unwrap().state, DriverState::Unloaded);
        // Unloaded → Loaded (reload path, new transition)
        test_true!(rt.try_transition(id, DriverState::Loaded).is_ok());
        test_eq!(rt.get(id).unwrap().state, DriverState::Loaded);
        rt.remove(id);
    });

    test_case!("hotreload_invalid_transitions", {
        let mut rt = driver_runtime::DriverRuntime::new();
        let id = rt.register("BAD", crate::nem::NemDriverType::Null, 1, 0).unwrap();
        // Cannot go from Loaded to Unloading (must be Active first)
        test_true!(rt.try_transition(id, DriverState::Unloading).is_err());
        // Cannot go from Unloaded to Active (must go through pipeline)
        rt.try_transition(id, DriverState::Unloaded).ok();
        test_true!(rt.try_transition(id, DriverState::Active).is_err());
        // Unloaded → Loaded is valid (reload path)
        test_true!(rt.try_transition(id, DriverState::Loaded).is_ok());
        rt.remove(id);
    });

    test_case!("hotreload_state_counts_with_unloading", {
        let mut rt = driver_runtime::DriverRuntime::new();
        let id = rt.register("COUNT1", crate::nem::NemDriverType::Null, 1, 0).unwrap();
        let _id2 = rt.register("COUNT2", crate::nem::NemDriverType::Echo, 1, 0).unwrap();
        // id through pipeline to Active, then to Unloading
        rt.try_transition(id, DriverState::Initialized).unwrap();
        rt.try_transition(id, DriverState::Registered).unwrap();
        rt.try_transition(id, DriverState::Bound).unwrap();
        rt.try_transition(id, DriverState::Active).unwrap();
        rt.try_transition(id, DriverState::Unloading).unwrap();
        let counts = rt.state_counts();
        // Should have: 1 Unloading, 1 Loaded
        let mut found_unloading = false;
        let mut found_loaded = false;
        for (state, count) in &counts {
            if *state == DriverState::Unloading { found_unloading = true; test_eq!(*count, 1); }
            if *state == DriverState::Loaded { found_loaded = true; test_eq!(*count, 1); }
        }
        test_true!(found_unloading);
        test_true!(found_loaded);
        rt.remove(id);
        rt.remove(_id2);
    });

    test_case!("hotreload_unload_non_existent", {
        let result = unload_driver("NONEXISTENT_DRIVER_XYZ", false);
        test_true!(result.is_err());
    });

    test_case!("hotreload_error_codes", {
        // Verify new error codes exist
        test_eq!(driver_runtime::ERR_UNLOAD_FAILED, 10);
        test_eq!(driver_runtime::ERR_UNLOAD_TIMEOUT, 11);
        test_eq!(driver_runtime::err_to_str(driver_runtime::ERR_UNLOAD_FAILED), "UNLOAD_FAILED");
        test_eq!(driver_runtime::err_to_str(driver_runtime::ERR_UNLOAD_TIMEOUT), "UNLOAD_TIMEOUT");
    });

    test_case!("hotreload_pipeline_step_unloading", {
        test_eq!(PipelineStep::Unloading as u8, 6);
        test_eq!(PipelineStep::Unloading.to_str(), "UNLOAD");
    });

    static TEST_ACK_TARGET: AtomicU32 = AtomicU32::new(0);

    fn test_ordered_ack_emitter(ev: &Event) {
        if ev.event_type != EVENT_DRIVER_UNLOAD {
            return;
        }
        let target = TEST_ACK_TARGET.load(Ordering::SeqCst);
        if target != 0 && ev.data0 as u32 == target {
            let _ = crate::eventbus::EVENT_BUS.push_event(
                EVENT_DRIVER_UNLOAD_ACK,
                SOURCE_KERNEL,
                0,
                ev.data0,
                0,
                0,
            );
        }
    }

    test_case!("hotreload_state_faulted_to_unloading", {
        let mut rt = driver_runtime::DriverRuntime::new();
        let id = rt.register("HRFLTST", crate::nem::NemDriverType::Null, 1, 0).unwrap();
        rt.try_transition(id, DriverState::Faulted).unwrap();
        test_true!(rt.try_transition(id, DriverState::Unloading).is_ok());
        test_eq!(rt.get(id).unwrap().state, DriverState::Unloading);
        test_true!(rt.try_transition(id, DriverState::Unloaded).is_ok());
        test_eq!(rt.get(id).unwrap().state, DriverState::Unloaded);
        rt.remove(id);
    });

    test_case!("hotreload_unload_faulted_releases_all_resources", {
        let regions_before = crate::drivers::isolation::iter_isolated_regions().len();
        let id = driver_runtime::register_driver_ext(
            "HRFLT",
            crate::nem::NemDriverType::Null,
            1, 0, 1, 1, 1,
            nem::DriverCategory::Demand,
        ).expect("register");
        {
            let mut rt = driver_runtime::DRIVER_RUNTIME.lock();
            rt.try_transition(id, DriverState::Initialized).unwrap();
            rt.try_transition(id, DriverState::Registered).unwrap();
            rt.try_transition(id, DriverState::Bound).unwrap();
            rt.try_transition(id, DriverState::Active).unwrap();
            rt.set_error(id, driver_runtime::ERR_INIT_FAILED, true);
            test_eq!(rt.get(id).unwrap().state, DriverState::Faulted);
        }
        let base = crate::drivers::isolation::allocate_driver_slot(id, 0x4000).expect("slot");
        test_true!(crate::drivers::isolation::alloc_isolated_page(base, 0x2).is_some());
        let result = test_load_result(b"HRFLT", base as *mut u8, 0x4000, true);
        register_load_result(id, &result);
        let tracked_ob = crate::object::ob_create_object(
            crate::object::ObType::Directory, "HRFLT_OBJ", 0, 0, None,
        ).expect("tracked ob");
        let ns_path = "\\Global\\HRFLT_OBJ";
        let _ = crate::object::namespace::ob_create_directory_tree(ns_path);
        test_true!(crate::object::namespace::ob_insert_object(ns_path, tracked_ob).is_ok());
        test_true!(crate::object::namespace::ob_lookup_path(ns_path).is_ok());
        track_resource(id, ResourceType::ObNamespace, tracked_ob as u32);

        let r = unload_driver("HRFLT", true);
        test_true!(r.is_ok());
        test_true!(driver_runtime::get_driver(id).is_none());
        test_true!(crate::drivers::isolation::driver_base(id).is_none());
        test_eq!(crate::drivers::isolation::iter_isolated_regions().len(), regions_before);
        test_true!(HOT_RELOAD_REGISTRY.lock().get(id).is_none());
        test_eq!(RESOURCE_REGISTRY.lock().resources_for(id).len(), 0);
        test_true!(crate::object::namespace::ob_lookup_path(ns_path).is_err());
        let _ = crate::object::ob_destroy_object(tracked_ob);
    });

    test_case!("hotreload_reload_faulted_driver_replaces_it", {
        let path = "C:\\Temp\\HRRLD.NEM";
        write_temp_nem(path, "HRRLD");
        let old_id = driver_runtime::register_driver_ext(
            "HRRLD",
            crate::nem::NemDriverType::Null,
            1, 0, 1, 1, 1,
            nem::DriverCategory::Demand,
        ).expect("register");
        {
            let mut rt = driver_runtime::DRIVER_RUNTIME.lock();
            rt.try_transition(old_id, DriverState::Initialized).unwrap();
            rt.try_transition(old_id, DriverState::Registered).unwrap();
            rt.try_transition(old_id, DriverState::Bound).unwrap();
            rt.try_transition(old_id, DriverState::Active).unwrap();
            rt.set_error(old_id, driver_runtime::ERR_INIT_FAILED, true);
        }
        let old_base = crate::drivers::isolation::allocate_driver_slot(old_id, 0x4000).expect("slot");
        let old_result = test_load_result(b"HRRLD", old_base as *mut u8, 0x4000, true);
        register_load_result(old_id, &old_result);

        let r = reload_driver(path);
        test_true!(r.is_ok());
        test_true!(driver_runtime::get_driver(old_id).is_none());
        test_true!(crate::drivers::isolation::driver_base(old_id).is_none());
        let new_drv = driver_runtime::get_driver_by_name("HRRLD").expect("reloaded driver");
        test_ne!(new_drv.id, old_id);
        test_eq!(new_drv.state, DriverState::Active);
        test_true!(crate::drivers::isolation::driver_base(new_drv.id).is_some());
        test_true!(unload_driver("HRRLD", true).is_ok());
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(path));
    });

    test_case!("hotreload_unload_ordered_ack_on_single_cpu", {
        let id = driver_runtime::register_driver("HRACK", crate::nem::NemDriverType::Null, 1, 0)
            .expect("register");
        {
            let mut rt = driver_runtime::DRIVER_RUNTIME.lock();
            rt.try_transition(id, DriverState::Initialized).unwrap();
            rt.try_transition(id, DriverState::Registered).unwrap();
            rt.try_transition(id, DriverState::Bound).unwrap();
            rt.try_transition(id, DriverState::Active).unwrap();
        }
        TEST_ACK_TARGET.store(id, Ordering::SeqCst);
        let registered = crate::eventbus::EVENT_BUS.register_handler(
            EVENT_DRIVER_UNLOAD,
            test_ordered_ack_emitter,
            "hr990_ack",
        );
        test_true!(registered.is_ok());
        UNLOAD_ACK_FLAG.store(false, Ordering::SeqCst);
        let start = crate::hal::get_ticks();
        let r = unload_driver("HRACK", false);
        let elapsed = crate::hal::get_ticks().wrapping_sub(start);
        let _ = crate::eventbus::EVENT_BUS.unregister_handler(test_ordered_ack_emitter);
        TEST_ACK_TARGET.store(0, Ordering::SeqCst);
        test_true!(r.is_ok());
        test_true!(UNLOAD_ACK_FLAG.load(Ordering::SeqCst));
        test_true!(elapsed < UNLOAD_DRAIN_TIMEOUT_TICKS);
        test_true!(driver_runtime::get_driver(id).is_none());
    });
}
