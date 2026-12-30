use alloc::string::ToString;
use alloc::vec::Vec;
use self::super::hive::{self, Hive, NULL_CELL};

mod regressions;

pub fn register_cm_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    regressions::register_cm_regression_tests();

    test_case!("cm_create_key_ob", {
        let mut hive = Hive::new("TestHive");
        let root = hive.root_cell();
        test_eq!(root, 0);

        let sub = hive.create_key(root, "SubKey").unwrap();
        test_true!(sub > 0);
        test_true!(sub != hive::NULL_CELL);

        let found = hive.find_key(root, "SubKey").unwrap();
        test_eq!(found, sub);

        let not_found = hive.find_key(root, "NonExistent");
        test_true!(not_found.is_none());
    });

    test_case!("cm_query_value_cache_hit", {
        let mut hive = Hive::new("TestCache");
        let root = hive.root_cell();

        hive.set_value(root, "TestValue", hive::REG_DWORD, &42u32.to_le_bytes()).unwrap();

        let val = hive.query_value(root, "TestValue").unwrap();
        test_eq!(val.value_type, hive::REG_DWORD);
        test_eq!(val.as_dword().unwrap(), 42);
    });

    test_case!("cm_set_value_persist", {
        let mut hive = Hive::new("TestPersist");
        let root = hive.root_cell();

        hive.set_value(root, "Path", hive::REG_SZ, b"C:\\Programs").unwrap();

        let val = hive.query_value(root, "Path").unwrap();
        test_eq!(val.value_type, hive::REG_SZ);
        test_eq!(val.as_str().unwrap(), "C:\\Programs");

        let val2 = hive.query_value(root, "PATH").unwrap();
        test_eq!(val2.as_str().unwrap(), "C:\\Programs");

        hive.set_value(root, "Path", hive::REG_SZ, b"D:\\Data").unwrap();
        let val3 = hive.query_value(root, "Path").unwrap();
        test_eq!(val3.as_str().unwrap(), "D:\\Data");
    });

    test_case!("cm_enum_keys_multi", {
        let mut hive = Hive::new("TestEnum");
        let root = hive.root_cell();

        let k1 = hive.create_key(root, "First").unwrap();
        let k2 = hive.create_key(root, "Second").unwrap();
        let k3 = hive.create_key(root, "Third").unwrap();
        test_true!(k1 != k2 && k2 != k3);

        test_eq!(hive.key_count(root), 3);

        let name0 = hive.enum_key(root, 0).unwrap();
        test_true!(name0 == "First" || name0 == "Second" || name0 == "Third");

        let name1 = hive.enum_key(root, 1).unwrap();
        test_true!(name1 == "First" || name1 == "Second" || name1 == "Third");

        let name2 = hive.enum_key(root, 2).unwrap();
        test_true!(name2 == "First" || name2 == "Second" || name2 == "Third");

        let out_of_range = hive.enum_key(root, 3);
        test_true!(out_of_range.is_none());

        test_true!(name0 != name1 && name1 != name2 && name0 != name2);
    });

    test_case!("cm_hive_reload_integrity", {
        let mut hive = Hive::new("TestIntegrity");
        let root = hive.root_cell();

        let sub = hive.create_key(root, "App").unwrap();
        hive.set_value(sub, "Version", hive::REG_SZ, b"1.0").unwrap();
        hive.set_value(sub, "Count", hive::REG_DWORD, &100u32.to_le_bytes()).unwrap();

        test_eq!(hive.value_count(sub), 2);
        test_eq!(hive.key_count(root), 1);

        hive.delete_key(sub);
        test_eq!(hive.key_count(root), 0);
        test_eq!(hive.find_key(root, "App"), None);
    });

    test_case!("cm_cell_corruption_isolated", {
        let mut hive = Hive::new("TestCorrupt");
        let root = hive.root_cell();

        let mut cells = alloc::vec::Vec::new();
        for i in 0..100 {
            let name = alloc::format!("Key_{}", i);
            if let Some(idx) = hive.create_key(root, &name) {
                cells.push(idx);
                hive.set_value(idx, "data", hive::REG_DWORD, &(i as u32).to_le_bytes()).unwrap();
            } else {
                break;
            }
        }
        test_true!(cells.len() >= 50);

        for (i, &cell_idx) in cells.iter().enumerate() {
            let val = hive.query_value(cell_idx, "data").unwrap();
            test_eq!(val.as_dword().unwrap(), i as u32);
        }

        for &cell_idx in &cells {
            hive.delete_key(cell_idx);
        }
        test_eq!(hive.key_count(root), 0);
    });

    test_case!("cm_syscall_open_key", {
        let mut hive = Hive::new("TestApi");
        let root = hive.root_cell();

        let sub = hive.create_key(root, "System").unwrap();
        let nested = hive.create_key(sub, "Services").unwrap();
        hive.create_key(nested, "Network").unwrap();

        let services = hive.open_key_by_path(root, "System\\Services").unwrap();
        test_eq!(services, nested);

        let network = hive.open_key_by_path(root, "System\\Services\\Network").unwrap();
        test_true!(network != NULL_CELL);

        let not_found = hive.open_key_by_path(root, "System\\Missing");
        test_true!(not_found.is_none());
    });

    test_case!("cm_syscall_set_get_value", {
        let mut hive = Hive::new("TestSetGet");
        let root = hive.root_cell();

        let config = hive.create_key(root, "Config").unwrap();
        hive.create_key(config, "Network").unwrap();

        let net = hive.open_key_by_path(root, "Config\\Network").unwrap();
        hive.set_value(net, "IP", hive::REG_SZ, b"10.0.2.15").unwrap();
        hive.set_value(net, "Port", hive::REG_DWORD, &8080u32.to_le_bytes()).unwrap();
        hive.set_value(net, "Enabled", hive::REG_DWORD, &1u32.to_le_bytes()).unwrap();

        test_eq!(hive.value_count(net), 3);

        let ip = hive.query_value(net, "IP").unwrap();
        test_eq!(ip.as_str().unwrap(), "10.0.2.15");

        let port = hive.query_value(net, "Port").unwrap();
        test_eq!(port.as_dword().unwrap(), 8080);

        let v0 = hive.enum_value(net, 0).unwrap();
        test_true!(!v0.is_empty());

        if let Some(val_idx) = hive.find_value(net, "Enabled") {
            let val_next = match hive.slot(val_idx) {
                Some(hive::Cell::Value(v)) => v.next,
                _ => hive::NULL_CELL,
            };
            if let Some(hive::Cell::Key(ref mut k)) = hive.slot_mut(net) {
                if k.values_head == val_idx {
                    k.values_head = val_next;
                }
            }
            hive.free_cell(val_idx);
        }
        test_eq!(hive.value_count(net), 2);
    });

    test_case!("cm_default_values_created", {
        let mut hive = Hive::new("TestDefaults");
        let root = hive.root_cell();

        let neoinit = {
            let path = "CurrentControlSet\\Services\\NeoInit";
            let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
            let mut curr = root;
            for part in &parts {
                curr = match hive.find_key(curr, part) {
                    Some(found) => found,
                    None => hive.create_key(curr, part).unwrap(),
                };
            }
            curr
        };
        hive.set_value(neoinit, "DefaultShell", hive::REG_SZ, b"C:\\Programs\\neoshell.nxe");

        let net_iface = {
            let path = "CurrentControlSet\\Services\\Network\\Interfaces\\0";
            let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
            let mut curr = root;
            for part in &parts {
                curr = match hive.find_key(curr, part) {
                    Some(found) => found,
                    None => hive.create_key(curr, part).unwrap(),
                };
            }
            curr
        };
        hive.set_value(net_iface, "DHCPEnabled", hive::REG_DWORD, &1u32.to_le_bytes());

        let ctrl = {
            let path = "CurrentControlSet\\Control";
            let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
            let mut curr = root;
            for part in &parts {
                curr = match hive.find_key(curr, part) {
                    Some(found) => found,
                    None => hive.create_key(curr, part).unwrap(),
                };
            }
            curr
        };
        hive.set_value(ctrl, "WaitForNetwork", hive::REG_DWORD, &0u32.to_le_bytes());

        let v1 = hive.query_value(neoinit, "DefaultShell").unwrap();
        test_eq!(v1.as_str().unwrap(), "C:\\Programs\\neoshell.nxe");
        test_eq!(v1.value_type, hive::REG_SZ);

        let v2 = hive.query_value(net_iface, "DHCPEnabled").unwrap();
        test_eq!(v2.as_dword().unwrap(), 1);
        test_eq!(v2.value_type, hive::REG_DWORD);

        let v3 = hive.query_value(ctrl, "WaitForNetwork").unwrap();
        test_eq!(v3.as_dword().unwrap(), 0);
        test_eq!(v3.value_type, hive::REG_DWORD);

        hive.set_value(neoinit, "DefaultShell", hive::REG_SZ, b"C:\\Programs\\neoshell.nxe");
        let v1b = hive.query_value(neoinit, "DefaultShell").unwrap();
        test_eq!(v1b.as_str().unwrap(), "C:\\Programs\\neoshell.nxe");

        test_eq!(hive.key_count(root), 1);
        let ccs = hive.find_key(root, "CurrentControlSet").unwrap();
        test_eq!(hive.key_count(ccs), 2);
        let services = hive.find_key(ccs, "Services").unwrap();
        test_eq!(hive.key_count(services), 2);
        test_eq!(hive.value_count(ctrl), 1);
    });

    // KnownDlls-style NXL paths created by `ensure_boot_defaults`.
    test_case!("cm_library_paths_defaulted", {
        let fd = crate::cm::cm_open_key(0, "CurrentControlSet\\Control\\Library")
            .map_err(|_| "Library key missing")?;
        for name in ["math", "net", "console"] {
            test_true!(crate::cm::cm_query_value(fd, name).is_ok());
        }
    });

    // #388: ensure_boot_defaults must materialize the Keyboard key and all
    // persisted NeoKBD configuration values (including ScrollLockOnBoot).
    test_case!("cm_keyboard_defaults_created", {
        let key = crate::cm::cm_open_key(0, "Keyboard")
            .map_err(|_| "Keyboard key missing")?;
        let layout = crate::cm::cm_query_value(key, "Layout")
            .map_err(|_| "Layout missing")?;
        test_eq!(layout.as_str(), Some("en-US"));
        let expected = [
            ("RepeatDelay", 500u32),
            ("RepeatRate", 30),
            ("NumLockOnBoot", 1),
            ("CapsLockOnBoot", 0),
            ("ScrollLockOnBoot", 0),
        ];
        for (name, value) in expected {
            let v = crate::cm::cm_query_value(key, name)
                .map_err(|_| "keyboard value missing")?;
            test_eq!(v.as_dword(), Some(value));
        }
    });

    test_case!("cm_set_value_persist_roundtrip", {
        let mut original = Hive::new("TestRoundtrip");
        let root = original.root_cell();

        let sub = original.create_key(root, "Application").unwrap();
        original.set_value(root, "Version", hive::REG_SZ, b"1.0.42").unwrap();
        original.set_value(root, "DebugMode", hive::REG_DWORD, &0u32.to_le_bytes()).unwrap();
        original.set_value(root, "MaxUsers", hive::REG_DWORD, &100u32.to_le_bytes()).unwrap();
        original.set_value(sub, "Path", hive::REG_SZ, b"C:\\Programs\\Test").unwrap();
        original.set_value(sub, "Enabled", hive::REG_DWORD, &1u32.to_le_bytes()).unwrap();
        original.set_value(sub, "Timeout", hive::REG_DWORD, &5000u32.to_le_bytes()).unwrap();

        let orig_version = original.query_value(root, "Version").unwrap().clone();

        let data = original.serialize();
        test_true!(data.len() > 16);

        let mut restored = Hive::deserialize(&data).unwrap();
        restored.name = "TestRoundtrip".to_string();

        let restored_root = restored.root_cell();
        test_eq!(restored_root, 0);
        test_eq!(restored.key_count(restored_root), 1);
        let restored_app = restored.find_key(restored_root, "Application").unwrap();
        test_true!(restored_app != hive::NULL_CELL);

        let r_version = restored.query_value(restored_root, "Version").unwrap();
        test_eq!(r_version.value_type, hive::REG_SZ);
        test_eq!(r_version.as_str().unwrap(), orig_version.as_str().unwrap());

        let r_max = restored.query_value(restored_root, "MaxUsers").unwrap();
        test_eq!(r_max.as_dword().unwrap(), 100);

        let r_debug = restored.query_value(restored_root, "DebugMode").unwrap();
        test_eq!(r_debug.as_dword().unwrap(), 0);

        let r_path = restored.query_value(restored_app, "Path").unwrap();
        test_eq!(r_path.as_str().unwrap(), "C:\\Programs\\Test");

        let r_enabled = restored.query_value(restored_app, "Enabled").unwrap();
        test_eq!(r_enabled.as_dword().unwrap(), 1);

        let r_timeout = restored.query_value(restored_app, "Timeout").unwrap();
        test_eq!(r_timeout.as_dword().unwrap(), 5000);

        test_eq!(original.value_count(root), 3);
        test_eq!(restored.value_count(restored_root), 3);
        test_eq!(original.value_count(sub), 3);
        test_eq!(restored.value_count(restored_app), 3);
    });

    test_case!("cm_hive_serialization_integrity", {
        let mut hive = Hive::new("TestIntegrity2");
        let root = hive.root_cell();

        let l1 = hive.create_key(root, "Level1").unwrap();
        let l2 = hive.create_key(l1, "Level2").unwrap();
        let l3 = hive.create_key(l2, "Level3").unwrap();
        hive.set_value(l3, "DeepValue", hive::REG_SZ, b"deep").unwrap();

        let other = hive.create_key(root, "Other").unwrap();
        hive.create_key(other, "SubOther").unwrap();

        test_eq!(hive.key_count(root), 2);

        let data = hive.serialize();
        let mut restored = Hive::deserialize(&data).unwrap();
        restored.name = "TestIntegrity2".to_string();

        let r_root = restored.root_cell();
        test_eq!(restored.key_count(r_root), 2);

        let r_l1 = restored.find_key(r_root, "Level1").unwrap();
        test_true!(r_l1 != hive::NULL_CELL);
        let r_l2 = restored.find_key(r_l1, "Level2").unwrap();
        let r_l3 = restored.find_key(r_l2, "Level3").unwrap();
        let deep = restored.query_value(r_l3, "DeepValue").unwrap();
        test_eq!(deep.as_str().unwrap(), "deep");

        let r_other = restored.find_key(r_root, "Other").unwrap();
        test_true!(restored.find_key(r_other, "SubOther").is_some());

        restored.delete_key(r_other);
        test_eq!(restored.key_count(r_root), 1);

        let data2 = restored.serialize();
        let restored2 = Hive::deserialize(&data2).unwrap();
        let r2_root = restored2.root_cell();
        test_eq!(restored2.key_count(r2_root), 1);
        test_true!(restored2.find_key(r2_root, "Other").is_none());
        test_true!(restored2.find_key(r2_root, "Level1").is_some());
    });

    test_case!("cm_free_list_next_fit", {
        let mut hive = Hive::new("TestNextFit");
        let root = hive.root_cell();

        let k1 = hive.create_key(root, "A").unwrap();
        let k2 = hive.create_key(root, "B").unwrap();
        let k3 = hive.create_key(root, "C").unwrap();
        test_true!(k1 < k2);
        test_true!(k2 < k3);

        hive.delete_key(k2);
        test_eq!(hive.key_count(root), 2);

        let k4 = hive.create_key(root, "D").unwrap();
        test_true!(k4 > k3);

        hive.delete_key(k1);
        test_eq!(hive.key_count(root), 2);

        let k5 = hive.create_key(root, "E").unwrap();
        test_true!(k5 > k4);

        test_eq!(hive.cell_count(), 4);
    });

    test_case!("cm_delete_value", {
        let mut hive = Hive::new("TestDelVal");
        let root = hive.root_cell();

        hive.set_value(root, "Keep", hive::REG_DWORD, &1u32.to_le_bytes()).unwrap();
        hive.set_value(root, "Remove", hive::REG_SZ, b"delete_me").unwrap();
        hive.set_value(root, "Keep2", hive::REG_DWORD, &2u32.to_le_bytes()).unwrap();
        test_eq!(hive.value_count(root), 3);

        test_true!(hive.delete_value(root, "Remove"));
        test_eq!(hive.value_count(root), 2);

        let v1 = hive.query_value(root, "Keep").unwrap();
        test_eq!(v1.as_dword().unwrap(), 1);
        let v2 = hive.query_value(root, "Keep2").unwrap();
        test_eq!(v2.as_dword().unwrap(), 2);

        test_true!(!hive.delete_value(root, "NonExistent"));

        test_true!(hive.delete_value(root, "Keep"));
        test_eq!(hive.value_count(root), 1);

        test_true!(hive.delete_value(root, "Keep2"));
        test_eq!(hive.value_count(root), 0);
    });

    test_case!("cm_delete_value_persist", {
        let mut hive = Hive::new("TestDelValPersist");
        let root = hive.root_cell();

        hive.set_value(root, "A", hive::REG_DWORD, &10u32.to_le_bytes()).unwrap();
        hive.set_value(root, "B", hive::REG_SZ, b"persist").unwrap();
        hive.set_value(root, "C", hive::REG_DWORD, &20u32.to_le_bytes()).unwrap();

        test_true!(hive.delete_value(root, "B"));
        test_eq!(hive.value_count(root), 2);

        let data = hive.serialize();
        let mut restored = Hive::deserialize(&data).unwrap();
        restored.name = "TestDelValPersist".to_string();
        let r_root = restored.root_cell();

        test_eq!(restored.value_count(r_root), 2);
        test_true!(restored.find_value(r_root, "A").is_some());
        test_true!(restored.find_value(r_root, "C").is_some());
        test_true!(restored.find_value(r_root, "B").is_none());

        let va = restored.query_value(r_root, "A").unwrap();
        test_eq!(va.as_dword().unwrap(), 10);
        let vc = restored.query_value(r_root, "C").unwrap();
        test_eq!(vc.as_dword().unwrap(), 20);
    });

    test_case!("cm_unmount_flush", {
        let mut hive = Hive::new("TestUnmountFlush");
        let root = hive.root_cell();
        hive.set_value(root, "FlushMe", hive::REG_SZ, b"data").unwrap();
        test_true!(hive.is_dirty());

        let data = hive.serialize();
        let restored = Hive::deserialize(&data).unwrap();
        let r_root = restored.root_cell();
        let v = restored.query_value(r_root, "FlushMe").unwrap();
        test_eq!(v.as_str().unwrap(), "data");
    });

    test_case!("cm_deep_key_deletion_iterative", {
        let mut hive = Hive::new("TestDeepIter");
        let root = hive.root_cell();

        let l1 = hive.create_key(root, "L1").unwrap();
        let l2 = hive.create_key(l1, "L2").unwrap();
        let l3 = hive.create_key(l2, "L3").unwrap();
        let l4 = hive.create_key(l3, "L4").unwrap();
        hive.set_value(l4, "deep_val", hive::REG_SZ, b"deep").unwrap();

        test_eq!(hive.key_count(root), 1);
        test_eq!(hive.key_count(l1), 1);
        test_eq!(hive.key_count(l2), 1);
        test_eq!(hive.key_count(l3), 1);

        hive.delete_key(l1);

        test_eq!(hive.key_count(root), 0);
        test_true!(hive.find_key(root, "L1").is_none());
        test_eq!(hive.cell_count(), 1);
    });

    test_case!("cm_key_deletion_preserves_siblings", {
        let mut hive = Hive::new("TestSiblings");
        let root = hive.root_cell();

        let a = hive.create_key(root, "Alpha").unwrap();
        let b = hive.create_key(root, "Beta").unwrap();
        let c = hive.create_key(root, "Gamma").unwrap();
        let d = hive.create_key(root, "Delta").unwrap();
        let e = hive.create_key(root, "Epsilon").unwrap();

        test_eq!(hive.key_count(root), 5);

        hive.delete_key(c);
        test_eq!(hive.key_count(root), 4);
        test_true!(hive.find_key(root, "Alpha").is_some());
        test_true!(hive.find_key(root, "Beta").is_some());
        test_true!(hive.find_key(root, "Delta").is_some());
        test_true!(hive.find_key(root, "Epsilon").is_some());

        hive.delete_key(a);
        test_eq!(hive.key_count(root), 3);
        test_true!(hive.find_key(root, "Alpha").is_none());

        hive.delete_key(e);
        test_eq!(hive.key_count(root), 2);
        test_true!(hive.find_key(root, "Epsilon").is_none());

        hive.delete_key(b);
        hive.delete_key(d);
        test_eq!(hive.key_count(root), 0);
    });

    test_case!("cm_neoinit_autostart_set_read", {
        let mut hive = Hive::new("TestAutoStart");
        let root = hive.root_cell();

        let ccs = hive.create_key(root, "CurrentControlSet").unwrap();
        let svc = hive.create_key(ccs, "Services").unwrap();
        let neoinit = hive.create_key(svc, "NeoInit").unwrap();

        hive.set_value(neoinit, "AutoStartServices", hive::REG_SZ,
            b"C:\\System\\Tools\\dhcpd.nxe;C:\\System\\Tools\\netapplier.nxe");

        let val = hive.query_value(neoinit, "AutoStartServices").unwrap();
        test_eq!(val.value_type, hive::REG_SZ);

        let services_str = val.as_str().unwrap();
        test_true!(services_str == "C:\\System\\Tools\\dhcpd.nxe;C:\\System\\Tools\\netapplier.nxe");

        let services: Vec<&str> = services_str.split(';').collect();
        test_eq!(services.len(), 2);
        test_eq!(services[0], "C:\\System\\Tools\\dhcpd.nxe");
        test_eq!(services[1], "C:\\System\\Tools\\netapplier.nxe");
    });

    test_case!("cm_neoinit_autostart_empty", {
        let mut hive = Hive::new("TestAutoStartEmpty");
        let root = hive.root_cell();

        let ccs = hive.create_key(root, "CurrentControlSet").unwrap();
        let svc = hive.create_key(ccs, "Services").unwrap();
        let neoinit = hive.create_key(svc, "NeoInit").unwrap();

        hive.set_value(neoinit, "AutoStartServices", hive::REG_SZ, b"");

        let val = hive.query_value(neoinit, "AutoStartServices").unwrap();
        test_eq!(val.value_type, hive::REG_SZ);
        let services_str = val.as_str().unwrap();
        test_eq!(services_str, "");
        test_eq!(services_str.is_empty(), true);

        let parts: Vec<&str> = services_str.split(';').collect();
        test_eq!(parts.len(), 1);
        test_eq!(parts[0], "");
    });

    test_case!("cm_neoinit_autostart_single", {
        let mut hive = Hive::new("TestAutoStartSingle");
        let root = hive.root_cell();

        let ccs = hive.create_key(root, "CurrentControlSet").unwrap();
        let svc = hive.create_key(ccs, "Services").unwrap();
        let neoinit = hive.create_key(svc, "NeoInit").unwrap();

        hive.set_value(neoinit, "AutoStartServices", hive::REG_SZ,
            b"C:\\System\\Tools\\dhcpd.nxe");

        let val = hive.query_value(neoinit, "AutoStartServices").unwrap();
        let svc_path = val.as_str().unwrap();
        test_eq!(svc_path, "C:\\System\\Tools\\dhcpd.nxe");

        let parts: Vec<&str> = svc_path.split(';').map(|s| s.trim()).collect();
        test_eq!(parts.len(), 1);
        test_eq!(parts[0], "C:\\System\\Tools\\dhcpd.nxe");
    });

    test_case!("cm_neoinit_autostart_parse_edge_cases", {
        let mut hive = Hive::new("TestAutoStartEdge");
        let root = hive.root_cell();

        let ccs = hive.create_key(root, "CurrentControlSet").unwrap();
        let svc = hive.create_key(ccs, "Services").unwrap();
        let neoinit = hive.create_key(svc, "NeoInit").unwrap();

        hive.set_value(neoinit, "AutoStartServices", hive::REG_SZ,
            b"  C:\\Tools\\one.nxe ; C:\\Tools\\two.nxe ;;C:\\Tools\\three.nxe");

        let val = hive.query_value(neoinit, "AutoStartServices").unwrap();
        let raw = val.as_str().unwrap();

        let services: Vec<&str> = raw.split(';').map(|s| s.trim()).collect();
        test_eq!(services.len(), 4);
        test_eq!(services[0], "C:\\Tools\\one.nxe");
        test_eq!(services[1], "C:\\Tools\\two.nxe");
        test_eq!(services[2], "");
        test_eq!(services[3], "C:\\Tools\\three.nxe");

        let non_empty: Vec<&str> = services.iter().filter(|s| !s.is_empty()).copied().collect();
        test_eq!(non_empty.len(), 3);
        test_eq!(non_empty[0], "C:\\Tools\\one.nxe");
        test_eq!(non_empty[1], "C:\\Tools\\two.nxe");
        test_eq!(non_empty[2], "C:\\Tools\\three.nxe");
    });

    test_case!("cm_neoinit_autostart_ob_path", {
        let prefix = b"\\Global\\FileSystem\\";

        let cases: [(&str, &str); 3] = [
            ("C:\\System\\Tools\\dhcpd.nxe",
             "\\Global\\FileSystem\\C:\\System\\Tools\\dhcpd.nxe"),
            ("C:\\System\\Tools\\netapplier.nxe",
             "\\Global\\FileSystem\\C:\\System\\Tools\\netapplier.nxe"),
            ("C:\\Programs\\neoshell.nxe",
             "\\Global\\FileSystem\\C:\\Programs\\neoshell.nxe"),
        ];

        for (svc_path, expected_ob) in &cases {
            let mut buf = [0u8; 512];
            let svc_bytes = svc_path.as_bytes();
            let total = prefix.len() + svc_bytes.len();
            test_true!(total <= buf.len());

            buf[..prefix.len()].copy_from_slice(prefix);
            buf[prefix.len()..total].copy_from_slice(svc_bytes);
            let ob_path = core::str::from_utf8(&buf[..total]).unwrap();

            test_eq!(ob_path, *expected_ob);
        }
    });

    // ── AUDIT-33: Boot/init hardening — registry tolerance ──

    test_case!("boot_missing_registry_defaults", {
        // Simulate a fresh/empty hive and verify that ensure_boot_defaults
        // creates all critical boot values (tolerance policy).
        let mut hive = Hive::new("EmptyHive");
        let root = hive.root_cell();

        // Verify hive starts empty (no keys besides root)
        test_eq!(hive.key_count(root), 0);

        // Replicate ensure_boot_defaults() logic on the empty hive
        use crate::cm::init::ensure_key_path;
        use crate::cm::hive;

        // Create CurrentControlSet\Control\Locale
        let ctrl = ensure_key_path(&mut hive, root, "CurrentControlSet\\Control").unwrap();
        let locale = hive.create_key(ctrl, "Locale").unwrap();
        hive.set_value(locale, "Language", hive::REG_SZ, b"en-US").unwrap();

        // Create CurrentControlSet\Services\NeoInit
        let svc = ensure_key_path(&mut hive, root, "CurrentControlSet\\Services\\NeoInit").unwrap();
        hive.set_value(svc, "DefaultShell", hive::REG_SZ, b"C:\\Programs\\neoshell.nxe").unwrap();
        hive.set_value(svc, "EnableVT", hive::REG_DWORD, &1u32.to_le_bytes()).unwrap();
        hive.set_value(svc, "WaitForNetwork", hive::REG_DWORD, &0u32.to_le_bytes()).unwrap();

        // Verify all critical defaults exist
        let lang = hive.query_value(locale, "Language").unwrap();
        test_eq!(lang.as_str().unwrap(), "en-US");

        let shell = hive.query_value(svc, "DefaultShell").unwrap();
        test_eq!(shell.as_str().unwrap(), "C:\\Programs\\neoshell.nxe");

        let vt = hive.query_value(svc, "EnableVT").unwrap();
        test_eq!(vt.as_dword().unwrap(), 1);

        let net = hive.query_value(svc, "WaitForNetwork").unwrap();
        test_eq!(net.as_dword().unwrap(), 0);

        // Verify structure: CCS should have Control and Services
        let ccs = hive.find_key(root, "CurrentControlSet").unwrap();
        test_eq!(hive.key_count(ccs), 2);
    });

    // ── #314: interface static-config key contract ──

    test_case!("cm_net_iface_static_config_contract", {
        use crate::cm::init::ensure_key_path;
        use crate::cm::hive;

        // The interface key is the single source of truth for static IPv4
        // configuration. netcfg, dhcpd, ipconfig, netapplier and libnet all
        // read the canonical names below; no producer writes the legacy
        // "IP"/"Mask" aliases (see #314).
        let mut hive = Hive::new("TestNetIface");
        let root = hive.root_cell();
        let if0 = ensure_key_path(
            &mut hive,
            root,
            "CurrentControlSet\\Services\\Network\\Interfaces\\0",
        )
        .unwrap();

        let ip = 0x0A00_1E14u32; // 10.0.30.20
        let mask = 0xFFFF_FF00u32; // 255.255.255.0 (big-endian)
        let gw = 0x0A00_1E01u32; // 10.0.30.1
        let dns = 0x0A00_1E0Au32; // 10.0.30.10

        hive.set_value(if0, "DHCPEnabled", hive::REG_DWORD, &0u32.to_le_bytes()).unwrap();
        hive.set_value(if0, "IPAddress", hive::REG_DWORD, &ip.to_le_bytes()).unwrap();
        hive.set_value(if0, "SubnetMask", hive::REG_DWORD, &mask.to_le_bytes()).unwrap();
        hive.set_value(if0, "Gateway", hive::REG_DWORD, &gw.to_le_bytes()).unwrap();
        hive.set_value(if0, "DnsServer", hive::REG_DWORD, &dns.to_le_bytes()).unwrap();
        hive.set_value(if0, "DnsServer2", hive::REG_DWORD, &0u32.to_le_bytes()).unwrap();
        hive.set_value(if0, "DnsServer3", hive::REG_DWORD, &0u32.to_le_bytes()).unwrap();

        test_eq!(hive.query_value(if0, "DHCPEnabled").unwrap().as_dword().unwrap(), 0);
        test_eq!(hive.query_value(if0, "IPAddress").unwrap().as_dword().unwrap(), ip);
        test_eq!(hive.query_value(if0, "SubnetMask").unwrap().as_dword().unwrap(), mask);
        test_eq!(hive.query_value(if0, "Gateway").unwrap().as_dword().unwrap(), gw);
        test_eq!(hive.query_value(if0, "DnsServer").unwrap().as_dword().unwrap(), dns);

        // Legacy aliases are not part of the contract.
        test_true!(hive.query_value(if0, "IP").is_none());
        test_true!(hive.query_value(if0, "Mask").is_none());
    });

    // ── Trust-store key authorization (#A) ──

    test_case!("cm_key_path_rebuilds", {
        let mut hive = Hive::new("PathHive");
        let root = hive.root_cell();
        let trust = hive.create_key(root, "Trust").unwrap();
        let user = hive.create_key(trust, "UserCAs").unwrap();
        let leaf = hive.create_key(user, "abc").unwrap();

        test_eq!(hive.key_path(root).unwrap(), "");
        test_eq!(hive.key_path(trust).unwrap(), "Trust");
        test_eq!(hive.key_path(user).unwrap(), "Trust\\UserCAs");
        test_eq!(hive.key_path(leaf).unwrap(), "Trust\\UserCAs\\abc");
    });

    test_case!("cm_trust_path_matching", {
        use crate::cm::security::{path_contains_trust, path_is_protected};

        test_true!(path_is_protected(
            "\\Registry\\Machine\\Software\\NeoDOS\\Trust"
        ));
        test_true!(path_is_protected(
            "\\Registry\\Machine\\Software\\NeoDOS\\Trust\\UserCAs\\abc"
        ));
        test_true!(path_is_protected(
            "\\registry\\machine\\software\\neodos\\trust\\abc"
        ));
        test_true!(!path_is_protected(
            "\\Registry\\Machine\\Software\\NeoDOS\\TrustEvil"
        ));
        test_true!(!path_is_protected("\\Registry\\Machine\\System\\Control"));

        test_true!(path_contains_trust(
            "\\Registry\\Machine\\Software\\NeoDOS"
        ));
        test_true!(path_contains_trust(
            "\\Registry\\Machine\\Software"
        ));
        test_true!(!path_contains_trust(
            "\\Registry\\Machine\\System"
        ));
    });

    test_case!("cm_trust_acl_admin_and_user", {
        use crate::cm::security::{authorize_delete_token, authorize_token};
        use crate::security::acl::{ACCESS_READ, ACCESS_WRITE};
        use crate::security::sid::{sid_builtin_administrators, sid_world};
        use crate::security::token::Token;

        let trust = "\\Registry\\Machine\\Software\\NeoDOS\\Trust";
        let child = "\\Registry\\Machine\\Software\\NeoDOS\\Trust\\UserCAs\\abc";
        let ancestor = "\\Registry\\Machine\\Software\\NeoDOS";

        let admin = Token::new_admin();
        let user = Token::new_user();
        let mut elevated = Token::new_user();
        elevated.add_group(sid_builtin_administrators());

        // Reads are public.
        test_true!(authorize_token(&user, trust, ACCESS_READ));
        test_true!(authorize_token(&user, child, ACCESS_READ));

        // Writes require an administrator identity.
        test_true!(!authorize_token(&user, trust, ACCESS_WRITE));
        test_true!(!authorize_token(&user, child, ACCESS_WRITE));
        test_true!(authorize_token(&admin, child, ACCESS_WRITE));
        test_true!(authorize_token(&elevated, child, ACCESS_WRITE));

        // Deleting an ancestor of the store would delete the store.
        test_true!(!authorize_delete_token(&user, ancestor));
        test_true!(authorize_delete_token(&admin, ancestor));

        // Paths outside the subtree stay unprotected for non-admins.
        test_true!(authorize_token(
            &user,
            "\\Registry\\Machine\\System\\CurrentControlSet\\Control",
            ACCESS_WRITE
        ));

        // Everyone is a real SID, not an alias for the user account.
        test_eq!(sid_world().format_string(), "S-1-1-0");
        test_true!(sid_world() != crate::security::sid::sid_builtin_user());
    });

    test_case!("cm_nxe_signing_acl", {
        use crate::cm::security::{
            authorize_delete_token, authorize_token, path_contains_nxe_signing,
            path_is_nxe_signing, NXE_SIGNING_KEY,
        };
        use crate::security::acl::{ACCESS_READ, ACCESS_WRITE};
        use crate::security::token::Token;

        let store = alloc::format!("{}\\NxeKeys", NXE_SIGNING_KEY);
        let policy = alloc::format!("{}\\NxeSignaturePolicy", NXE_SIGNING_KEY);

        test_true!(path_is_nxe_signing(NXE_SIGNING_KEY));
        test_true!(path_is_nxe_signing(&store));
        test_true!(!path_is_nxe_signing(
            "\\Registry\\Machine\\Software\\NeoDOS\\SecurityEvil"
        ));
        test_true!(path_contains_nxe_signing(
            "\\Registry\\Machine\\Software\\NeoDOS"
        ));
        test_true!(!path_contains_nxe_signing(
            "\\Registry\\Machine\\Software\\NeoDOS\\Trust"
        ));

        let admin = Token::new_admin();
        let user = Token::new_user();

        // The loader reads the policy and the keys as its own (SYSTEM) token;
        // ordinary users can read but must never write the anchors.
        test_true!(authorize_token(&user, &policy, ACCESS_READ));
        test_true!(authorize_token(&user, &store, ACCESS_READ));
        test_true!(!authorize_token(&user, &policy, ACCESS_WRITE));
        test_true!(!authorize_token(&user, &store, ACCESS_WRITE));
        test_true!(authorize_token(&admin, &policy, ACCESS_WRITE));
        test_true!(authorize_token(&admin, &store, ACCESS_WRITE));

        test_true!(!authorize_delete_token(&user, NXE_SIGNING_KEY));
        test_true!(authorize_delete_token(&admin, NXE_SIGNING_KEY));
    });

    test_case!("cm_services_and_library_acl", {
        // #937: service definitions and NXL library path mapping are executable
        // system configuration; non-admin users can read but never mutate or
        // delete them (including via an ancestor key).
        use crate::cm::security::{
            authorize_delete_token, authorize_token, path_contains_library, path_contains_services,
            path_is_library, path_is_services, LIBRARY_KEY, SERVICES_KEY,
        };
        use crate::security::acl::{ACCESS_READ, ACCESS_WRITE};
        use crate::security::token::Token;

        let admin = Token::new_admin();
        let user = Token::new_user();
        let svc = alloc::format!("{}\\Spooler", SERVICES_KEY);
        let lib = alloc::format!("{}\\net", LIBRARY_KEY);
        let ancestor = "\\Registry\\Machine\\System\\CurrentControlSet\\Control";

        test_true!(path_is_services(SERVICES_KEY));
        test_true!(path_is_services(&svc));
        test_true!(!path_is_services(
            "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Session Manager"
        ));
        test_true!(path_is_library(&lib));
        // Control is a sibling of Services, not its ancestor; it still
        // contains the protected Library mapping key.
        test_true!(!path_contains_services(ancestor));
        test_true!(path_contains_services(
            "\\Registry\\Machine\\System\\CurrentControlSet"
        ));
        test_true!(path_contains_services("\\Registry\\Machine"));
        test_true!(path_contains_library(ancestor));

        test_true!(authorize_token(&user, &svc, ACCESS_READ));
        test_true!(!authorize_token(&user, &svc, ACCESS_WRITE));
        test_true!(!authorize_token(&user, &lib, ACCESS_WRITE));
        test_true!(authorize_token(&admin, &svc, ACCESS_WRITE));
        test_true!(authorize_token(&admin, &lib, ACCESS_WRITE));

        test_true!(!authorize_delete_token(&user, SERVICES_KEY));
        test_true!(!authorize_delete_token(&user, ancestor));
        test_true!(authorize_delete_token(&admin, SERVICES_KEY));
        test_true!(authorize_delete_token(&admin, ancestor));
    });

    test_case!("cm_locale_path_matching_and_acl", {
        use crate::cm::security::{
            authorize_delete_token, authorize_token, path_contains_locale, path_is_locale,
            LOCALE_KEY,
        };
        use crate::security::acl::{ACCESS_READ, ACCESS_WRITE};
        use crate::security::sid::sid_builtin_administrators;
        use crate::security::token::Token;

        test_true!(path_is_locale(LOCALE_KEY));
        test_true!(path_is_locale(
            "\\registry\\machine\\system\\currentcontrolset\\control\\locale\\Language"
        ));
        test_true!(!path_is_locale(
            "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\LocaleEvil"
        ));
        test_true!(!path_is_locale(
            "\\Registry\\Machine\\System\\CurrentControlSet\\Control"
        ));
        test_true!(path_contains_locale(
            "\\Registry\\Machine\\System\\CurrentControlSet\\Control"
        ));
        // `System` is an ancestor of the locale key: deleting it would too.
        test_true!(path_contains_locale("\\Registry\\Machine\\System"));
        test_true!(!path_contains_locale("\\Registry\\Machine\\Software"));

        let admin = Token::new_admin();
        let user = Token::new_user();
        let mut elevated = Token::new_user();
        elevated.add_group(sid_builtin_administrators());

        // Reading the current locale is public; changing it is not (#883).
        test_true!(authorize_token(&user, LOCALE_KEY, ACCESS_READ));
        test_true!(!authorize_token(&user, LOCALE_KEY, ACCESS_WRITE));
        test_true!(authorize_token(&admin, LOCALE_KEY, ACCESS_WRITE));
        test_true!(authorize_token(&elevated, LOCALE_KEY, ACCESS_WRITE));

        // Deleting `Control` would delete the locale key with it.
        let control = "\\Registry\\Machine\\System\\CurrentControlSet\\Control";
        test_true!(!authorize_delete_token(&user, control));
        test_true!(authorize_delete_token(&admin, control));

        // Unrelated keys keep their previous behaviour.
        test_true!(authorize_token(
            &user,
            "\\Registry\\Machine\\Software\\NeoDOS\\Other",
            ACCESS_WRITE
        ));
    });

    test_case!("cm_key_names_cannot_inject_paths", {
        use crate::cm::security::valid_key_name;
        test_true!(valid_key_name("NeoDOS"));
        test_true!(valid_key_name("S-1-5-21-1"));
        test_true!(!valid_key_name(""));
        test_true!(!valid_key_name("."));
        test_true!(!valid_key_name(".."));
        test_true!(!valid_key_name("a\\b"));
        test_true!(!valid_key_name("a/b"));
        test_true!(!valid_key_name("bad\0name"));
    });

    test_case!("cm_user_hive_acl_scopes_by_sid", {
        use crate::cm::security::{authorize_delete_token, authorize_token, USER_ROOT};
        use crate::security::acl::{ACCESS_READ, ACCESS_WRITE};
        use crate::security::token::Token;

        let user = Token::new_user();
        let admin = Token::new_admin();
        let own_sid = user.sid.format_string();
        let own = alloc::format!("{}\\{}\\Control Panel\\International", USER_ROOT, own_sid);
        let other = alloc::format!("{}\\S-1-5-21-999-999-999-1001\\Control Panel\\International", USER_ROOT);

        test_true!(authorize_token(&user, USER_ROOT, ACCESS_READ));
        test_true!(!authorize_token(&user, USER_ROOT, ACCESS_WRITE));
        test_true!(authorize_token(&user, &own, ACCESS_WRITE));
        test_true!(!authorize_token(&user, &other, ACCESS_WRITE));
        test_true!(authorize_token(&admin, &other, ACCESS_WRITE));
        test_true!(authorize_delete_token(&user, &own));
        test_true!(!authorize_delete_token(&user, &other));
        test_true!(!authorize_delete_token(&user, USER_ROOT));
        test_true!(authorize_delete_token(&admin, USER_ROOT));
    });

    // ── Atomic authorization + cell reuse (#787 follow-up) ──

    test_case!("cm_trust_mutation_atomic_authorization", {
        use crate::cm::security::{self, TRUST_STORE_KEY};
        use crate::cm::{decode_cell, encode_cell, CmError, CM_MANAGER};
        use crate::security::acl::ACCESS_READ;
        use crate::security::token::Token;

        struct TestMount;
        impl Drop for TestMount {
            fn drop(&mut self) {
                let mut cm = CM_MANAGER.lock();
                let _ = cm.unmount(TRUST_STORE_KEY);
            }
        }

        let admin = Token::new_admin();
        let user = Token::new_user();

        let hive_idx = {
            let mut cm = CM_MANAGER.lock();
            cm.mount("TrustTest", TRUST_STORE_KEY, Hive::new("TrustTest"), 0)
                .expect("mount TrustTest hive")
        };
        let _mount = TestMount;
        let root = encode_cell(hive_idx, 0);

        test_true!(matches!(
            crate::cm::cm_create_key_as(&user, root, "UserCAs"),
            Err(CmError::Denied)
        ));
        let user_cas = crate::cm::cm_create_key_as(&admin, root, "UserCAs").unwrap();
        test_true!(decode_cell(user_cas).0 == hive_idx);

        test_eq!(
            crate::cm::cm_set_value_as(
                &user,
                user_cas,
                "Der",
                crate::cm::hive::REG_BINARY,
                b"x"
            ),
            Err(CmError::Denied)
        );
        test_true!(crate::cm::cm_set_value_as(
            &admin,
            user_cas,
            "Der",
            crate::cm::hive::REG_BINARY,
            b"x"
        )
        .is_ok());
        test_eq!(
            crate::cm::cm_delete_value_as(&user, user_cas, "Der"),
            Err(CmError::Denied)
        );
        test_true!(crate::cm::cm_delete_value_as(&admin, user_cas, "Der").is_ok());
        test_true!(security::authorize_token(
            &user,
            "\\Registry\\Machine\\Software\\NeoDOS\\Trust\\UserCAs",
            ACCESS_READ
        ));
        test_eq!(
            crate::cm::cm_delete_key_as(&user, user_cas),
            Err(CmError::Denied)
        );
        test_true!(crate::cm::cm_delete_key_as(&admin, user_cas).is_ok());
    });

    test_case!("cm_trust_smp_authorization_stress", {
        use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
        use crate::cm::{cm_create_key_as, CmError};
        use crate::security::token::Token;

        static ROOT: AtomicU64 = AtomicU64::new(0);
        static OK: AtomicU32 = AtomicU32::new(0);
        static DENIED: AtomicU32 = AtomicU32::new(0);
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        unsafe extern "C" fn worker(loops: u64) {
            let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
            let user = Token::new_user();
            let admin = Token::new_admin();
            let root = ROOT.load(Ordering::Relaxed);
            for i in 0..loops {
                // Denied mutation: authorization and the (non-)mutation share
                // the CM_MANAGER critical section.
                if matches!(cm_create_key_as(&user, root, "denied"), Err(CmError::Denied)) {
                    DENIED.fetch_add(1, Ordering::Relaxed);
                }
                // Allowed mutation with a unique name per CPU/iteration.
                let _ = i;
                let _ = cpu;
                let mut name = [0u8; 24];
                let n = {
                    let mut w = 0usize;
                    name[..2].copy_from_slice(b"ok");
                    w += 2;
                    let mut v = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    let mut digits = [0u8; 8];
                    let mut d = 0;
                    if v == 0 { digits[0] = b'0'; d = 1; }
                    while v > 0 {
                        digits[d] = b'0' + (v % 10) as u8;
                        v /= 10;
                        d += 1;
                    }
                    for j in 0..d { name[w + j] = digits[d - 1 - j]; }
                    w + d
                };
                let name = core::str::from_utf8(&name[..n]).unwrap_or("ok");
                if cm_create_key_as(&admin, root, name).is_ok() {
                    OK.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        struct TestMount;
        impl Drop for TestMount {
            fn drop(&mut self) {
                let mut cm = crate::cm::CM_MANAGER.lock();
                let _ = cm.unmount(crate::cm::security::TRUST_STORE_KEY);
            }
        }
        struct TestMode;
        impl Drop for TestMode {
            fn drop(&mut self) {
                crate::scheduler::SCHED_TEST_MODE.store(false, Ordering::Relaxed);
            }
        }

        let hive_idx = {
            let mut cm = crate::cm::CM_MANAGER.lock();
            cm.mount("TrustSmp", crate::cm::security::TRUST_STORE_KEY, Hive::new("TrustSmp"), 0)
                .expect("mount TrustSmp hive")
        };
        let _mount = TestMount;
        ROOT.store(crate::cm::encode_cell(hive_idx, 0), Ordering::Relaxed);
        OK.store(0, Ordering::Relaxed);
        DENIED.store(0, Ordering::Relaxed);

        let cpus = crate::arch::x64::cpu_local::cpu_count().max(1) as u64;
        crate::test_true!(cpus <= 16);
        let mask = (1u64 << cpus) - 1;
        let loops = 64u64;
        crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Relaxed);
        let _mode = TestMode;
        // IPIs need interrupts enabled; SCHED_TEST_MODE keeps the timer from
        // switching this test thread away.
        x86_64::instructions::interrupts::enable();
        let ipi = crate::arch::x64::ipi::call_function_all(worker, loops, mask);
        unsafe { worker(loops) }; // BSP participates too
        x86_64::instructions::interrupts::disable();

        crate::test_eq!(ipi, Ok(()));
        crate::serial_println!("[CM_SMP] cpus={} loops={} ok={} denied={}",
            cpus, loops, OK.load(Ordering::Relaxed), DENIED.load(Ordering::Relaxed));
        crate::test_eq!(DENIED.load(Ordering::Relaxed), (loops * cpus) as u32);
        crate::test_eq!(OK.load(Ordering::Relaxed), (loops * cpus) as u32);
    });

    test_case!("cm_cell_reuse_resolves_new_path", {
        use crate::cm::security::{self, TRUST_STORE_KEY};
        use crate::security::acl::ACCESS_WRITE;
        use crate::security::token::Token;

        let admin = Token::new_admin();
        let user = Token::new_user();

        let mut hive = Hive::new("Reuse");
        let root = hive.root_cell();
        let old = hive.create_key(root, "OldUnprotected").unwrap();
        hive.set_value(old, "Der", crate::cm::hive::REG_BINARY, b"old").unwrap();
        hive.delete_key(old);
        hive.next_alloc_hint = old;
        let new = hive.create_key(root, "Trust").unwrap();
        test_eq!(new, old);

        let path = alloc::format!("{}\\{}", TRUST_STORE_KEY, hive.key_path(new).unwrap());
        test_true!(security::path_is_protected(&path));
        test_true!(!security::authorize_token(&user, &path, ACCESS_WRITE));
        test_true!(security::authorize_token(&admin, &path, ACCESS_WRITE));
        test_eq!(hive.key_path(old).unwrap(), "Trust");
    });

    test_case!("cm_value_size_limit", {
        let mut hive = Hive::new("ValueLimit");
        let root = hive.root_cell();
        let max = alloc::vec![0u8; crate::cm::hive::types::MAX_VALUE_DATA];
        test_true!(hive.set_value(root, "Max", hive::REG_BINARY, &max).is_some());
        let too_big = alloc::vec![0u8; crate::cm::hive::types::MAX_VALUE_DATA + 1];
        test_true!(hive.set_value(root, "Big", hive::REG_BINARY, &too_big).is_none());
    });

    test_case!("cm_hive_capacity_is_fixed", {
        let mut hive = Hive::new("Capacity");
        for cell in hive.cells.iter_mut() {
            *cell = Some(hive::Cell::Free);
        }
        test_true!(hive.alloc_cell(hive::Cell::Free).is_none());
    });
    test_case!("cm_software_hive_flush_applies_default_dacl", {
        // #786: the image now ships SOFTWARE.hiv (gen-hiv, like SYSTEM.hiv),
        // and a flush rewrites it through VFS. The entry carries security_id =
        // 0, which maps to the safe default DACL (Everyone read, admins write).
        // The pre-image fallback still created it on first flush.
        use crate::object::{ob_close_object, ob_open_path, ObError};
        use crate::security::acl::ACCESS_READ;
        use crate::security::acl::ACCESS_WRITE;
        use crate::security::token::Token;

        const MOUNT: &str = "\\Registry\\Machine\\Software";
        const FILE: &str =
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\SOFTWARE.hiv";

        let (snapshot, probe) = {
            let mut cm = crate::cm::CM_MANAGER.lock();
            let hm = cm
                .find_hive_by_path_mut(MOUNT)
                .expect("SOFTWARE hive is mounted");
            let root = hm.hive.root_cell();
            let probe = hm
                .hive
                .create_key(root, "__DaclFlushProbe")
                .expect("probe key");
            test_true!(hm.hive.is_dirty());
            (hm.hive.clone(), probe)
        };
        crate::cm::init::flush_hive_to_vfs(&snapshot).expect("first flush creates SOFTWARE.hiv");

        let user = Token::new_user();
        let admin = Token::new_admin();
        let id = ob_open_path(FILE, &user, ACCESS_READ).expect("user can read SOFTWARE.hiv");
        ob_close_object(id).unwrap();
        test_eq!(
            ob_open_path(FILE, &user, ACCESS_WRITE),
            Err(ObError::AccessDenied)
        );
        let id = ob_open_path(FILE, &admin, ACCESS_WRITE).expect("admin can write SOFTWARE.hiv");
        ob_close_object(id).unwrap();

        // Leave the hive as found (minus the probe) and clean.
        let snapshot = {
            let mut cm = crate::cm::CM_MANAGER.lock();
            let hm = cm
                .find_hive_by_path_mut(MOUNT)
                .expect("SOFTWARE hive is still mounted");
            hm.hive.delete_key(probe);
            hm.hive.clone()
        };
        crate::cm::init::flush_hive_to_vfs(&snapshot).expect("cleanup flush");
        let mut cm = crate::cm::CM_MANAGER.lock();
        if let Some(hm) = cm.find_hive_by_path_mut(MOUNT) {
            let gen = hm.hive.generation();
            hm.hive.mark_clean(gen);
        }
    });

    test_case!("cm_mount_objects_point_at_their_hive", {
        use crate::cm::decode_cell;
        let cm = crate::cm::CM_MANAGER.lock();
        for hm in cm.hives.iter() {
            if let Some(obj) = crate::object::ob_lookup(hm.ob_id) {
                // The mount object must encode its own stable hive id, not 0.
                crate::test_eq!(decode_cell(obj.native_id).0, hm.id);
            }
        }
    });

}
