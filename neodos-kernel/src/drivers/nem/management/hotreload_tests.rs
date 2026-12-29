use super::*;

// ── Tests ──

pub fn register_hotreload_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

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
}
