//! Regression tests for Cm hive robustness, identity and flush fixes
//! (#976, #982, #983, #1018).

use alloc::vec::Vec;

use crate::cm::hive::{self, Cell, Hive, NULL_CELL};

fn put_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn key_entry(
    cell_idx: u32,
    name: &str,
    parent: u32,
    subkeys_head: u32,
    subkeys_sibling: u32,
    values_head: u32,
    sec_desc: u32,
) -> Vec<u8> {
    let mut b = Vec::new();
    put_u32(&mut b, cell_idx);
    b.push(1);
    put_u16(&mut b, name.len() as u16);
    b.extend_from_slice(name.as_bytes());
    put_u32(&mut b, parent);
    put_u32(&mut b, subkeys_head);
    put_u32(&mut b, subkeys_sibling);
    put_u32(&mut b, values_head);
    put_u32(&mut b, sec_desc);
    b.extend_from_slice(&0u64.to_le_bytes());
    b
}

fn value_entry(
    cell_idx: u32,
    name: &str,
    value_type: u32,
    data: &[u8],
    next: u32,
) -> Vec<u8> {
    let mut b = Vec::new();
    put_u32(&mut b, cell_idx);
    b.push(2);
    put_u16(&mut b, name.len() as u16);
    b.extend_from_slice(name.as_bytes());
    put_u32(&mut b, value_type);
    put_u32(&mut b, data.len() as u32);
    b.extend_from_slice(data);
    put_u32(&mut b, next);
    b
}

fn entry_checksum(entry: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut pos = 0usize;
    sum = sum.wrapping_add(u32::from_le_bytes(entry[pos..pos + 4].try_into().unwrap()));
    pos += 4;
    let cell_type = entry[pos] as u32;
    sum = sum.wrapping_add(cell_type);
    pos += 1;
    let name_len = u16::from_le_bytes(entry[pos..pos + 2].try_into().unwrap()) as usize;
    sum = sum.wrapping_add(name_len as u32);
    pos += 2;
    for &byte in &entry[pos..pos + name_len] {
        sum = sum.wrapping_add(byte as u32);
    }
    pos += name_len;
    match cell_type {
        1 => {
            for _ in 0..5 {
                sum = sum.wrapping_add(u32::from_le_bytes(
                    entry[pos..pos + 4].try_into().unwrap(),
                ));
                pos += 4;
            }
            let last_write = u64::from_le_bytes(entry[pos..pos + 8].try_into().unwrap());
            sum = sum.wrapping_add(last_write as u32);
            sum = sum.wrapping_add((last_write >> 32) as u32);
        }
        2 => {
            sum = sum.wrapping_add(u32::from_le_bytes(
                entry[pos..pos + 4].try_into().unwrap(),
            ));
            pos += 4;
            let data_len = u32::from_le_bytes(entry[pos..pos + 4].try_into().unwrap()) as usize;
            sum = sum.wrapping_add(data_len as u32);
            pos += 4;
            for &byte in &entry[pos..pos + data_len] {
                sum = sum.wrapping_add(byte as u32);
            }
            pos += data_len;
            sum = sum.wrapping_add(u32::from_le_bytes(
                entry[pos..pos + 4].try_into().unwrap(),
            ));
        }
        3 => {
            let sd_len = u32::from_le_bytes(entry[pos..pos + 4].try_into().unwrap()) as usize;
            sum = sum.wrapping_add(sd_len as u32);
            pos += 4;
            for &byte in &entry[pos..pos + sd_len] {
                sum = sum.wrapping_add(byte as u32);
            }
            pos += sd_len;
            sum = sum.wrapping_add(u32::from_le_bytes(
                entry[pos..pos + 4].try_into().unwrap(),
            ));
        }
        _ => {}
    }
    sum
}

fn raw_hive(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut checksum = 0u32;
    for entry in entries {
        checksum = checksum.wrapping_add(entry_checksum(entry));
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"NEOH");
    put_u32(&mut out, 1);
    put_u32(&mut out, entries.len() as u32);
    put_u32(&mut out, checksum);
    for entry in entries {
        out.extend_from_slice(entry);
    }
    out
}

pub fn register_cm_regression_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    // ── #1018: deserialize validation ─────────────────────────────────

    test_case!("cm_deserialize_rejects_duplicate_cell_idx", {
        let data = raw_hive(&[
            key_entry(0, "ROOT", NULL_CELL, NULL_CELL, NULL_CELL, NULL_CELL, NULL_CELL),
            key_entry(0, "DUP", NULL_CELL, NULL_CELL, NULL_CELL, NULL_CELL, NULL_CELL),
        ]);
        test_true!(Hive::deserialize(&data).is_err());
    });

    test_case!("cm_deserialize_rejects_invalid_references", {
        // subkeys_head points at a Value cell instead of a Key.
        let wrong_type = raw_hive(&[
            key_entry(0, "ROOT", NULL_CELL, 1, NULL_CELL, NULL_CELL, NULL_CELL),
            value_entry(1, "V", hive::REG_DWORD, &7u32.to_le_bytes(), NULL_CELL),
        ]);
        test_true!(Hive::deserialize(&wrong_type).is_err());

        // Out-of-range subkey index.
        let out_of_range = raw_hive(&[
            key_entry(0, "ROOT", NULL_CELL, 2000, NULL_CELL, NULL_CELL, NULL_CELL),
        ]);
        test_true!(Hive::deserialize(&out_of_range).is_err());

        // Value chain next pointer refers to a Key cell.
        let bad_next = raw_hive(&[
            key_entry(0, "ROOT", NULL_CELL, NULL_CELL, NULL_CELL, 1, NULL_CELL),
            value_entry(1, "V", hive::REG_DWORD, &1u32.to_le_bytes(), 2),
            key_entry(2, "K", 0, NULL_CELL, NULL_CELL, NULL_CELL, NULL_CELL),
        ]);
        test_true!(Hive::deserialize(&bad_next).is_err());

        // Sanity check: the raw builder produces a loadable hive when valid.
        let valid = raw_hive(&[
            key_entry(0, "ROOT", NULL_CELL, 1, NULL_CELL, NULL_CELL, NULL_CELL),
            key_entry(1, "Child", 0, NULL_CELL, NULL_CELL, NULL_CELL, NULL_CELL),
        ]);
        let hive = Hive::deserialize(&valid).unwrap();
        test_eq!(hive.key_count(0), 1);
        test_eq!(hive.find_key(0, "Child"), Some(1));
    });

    test_case!("cm_hive_cyclic_traversals_are_bounded", {
        let mut hive = Hive::new("Cycle");
        let root = hive.root_cell();
        let a = hive.create_key(root, "A").unwrap();
        let b = hive.create_key(a, "B").unwrap();

        // Build sibling/child cycles that would loop forever without guards.
        if let Some(Cell::Key(k)) = hive.slot_mut(root) {
            k.subkeys_head = a;
        }
        if let Some(Cell::Key(k)) = hive.slot_mut(a) {
            k.subkeys_head = b;
            k.subkeys_sibling = b;
        }
        if let Some(Cell::Key(k)) = hive.slot_mut(b) {
            k.subkeys_sibling = a;
        }

        test_true!(hive.find_key(root, "missing").is_none());
        test_true!(hive.enum_key(root, u32::MAX).is_none());
        test_true!(hive.key_count(root) <= hive::MAX_CELLS as u32);
        hive.delete_key(a);
        test_true!(hive.key_count(root) <= hive::MAX_CELLS as u32);

        // Value chains use the same guards.
        let mut vhive = Hive::new("ValueCycle");
        let vroot = vhive.root_cell();
        let key = vhive.create_key(vroot, "K").unwrap();
        vhive
            .set_value(key, "A", hive::REG_DWORD, &1u32.to_le_bytes())
            .unwrap();
        let v = vhive.find_value(key, "A").unwrap();
        if let Some(Cell::Value(vc)) = vhive.slot_mut(v) {
            vc.next = v;
        }
        test_true!(vhive.find_value(key, "missing").is_none());
        test_true!(vhive.enum_value(key, u32::MAX).is_none());
        test_true!(vhive.value_count(key) <= hive::MAX_CELLS as u32);
        test_true!(!vhive.delete_value(key, "missing"));
    });

    // ── #976: set_value target validation ─────────────────────────────

    test_case!("cm_set_value_rejects_deleted_and_non_key_targets", {
        let mut hive = Hive::new("SetValueTarget");
        let root = hive.root_cell();
        let deleted = hive.create_key(root, "Gone").unwrap();
        hive.delete_key(deleted);
        let before = hive.cell_count();
        test_true!(hive
            .set_value(deleted, "Orphan", hive::REG_DWORD, &1u32.to_le_bytes())
            .is_none());
        test_eq!(hive.cell_count(), before);

        let live = hive.create_key(root, "Live").unwrap();
        hive.set_value(live, "Existing", hive::REG_DWORD, &1u32.to_le_bytes())
            .unwrap();
        let value_cell = hive.find_value(live, "Existing").unwrap();
        let before_non_key = hive.cell_count();
        test_true!(hive
            .set_value(value_cell, "Evil", hive::REG_DWORD, &2u32.to_le_bytes())
            .is_none());
        test_eq!(hive.cell_count(), before_non_key);
        test_true!(hive.find_value(live, "Evil").is_none());
    });

    // ── #983: generation-aware flush ──────────────────────────────────

    test_case!("cm_flush_generation_rejects_concurrent_write", {
        let mut hive = Hive::new("FlushGen");
        let root = hive.root_cell();
        hive.set_value(root, "A", hive::REG_DWORD, &1u32.to_le_bytes())
            .unwrap();
        let snapshot = hive.clone();
        let generation = snapshot.generation();
        test_true!(hive.is_dirty());

        // Simulate a write landing while the snapshot is being flushed.
        hive.set_value(root, "B", hive::REG_DWORD, &2u32.to_le_bytes())
            .unwrap();
        test_true!(hive.generation() > generation);
        test_true!(!hive.mark_clean(generation));
        test_true!(hive.is_dirty());

        // A fresh snapshot carries the newer generation and can be acked.
        let snapshot2 = hive.clone();
        test_true!(snapshot2.find_value(root, "B").is_some());
        test_true!(hive.mark_clean(snapshot2.generation()));
        test_true!(!hive.is_dirty());
    });

    // ── #982: stable hive identity and core protection ────────────────

    test_case!("cm_unmount_keeps_stable_hive_ids", {
        use crate::cm::{cm_create_key_as, decode_cell, CM_MANAGER};
        use crate::security::token::Token;

        struct Cleanup(Vec<&'static str>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let mut cm = CM_MANAGER.lock();
                for path in &self.0 {
                    let _ = cm.unmount(path);
                }
            }
        }

        let mount_b = "\\Registry\\Machine\\__TestStableB";
        let mount_a = "\\Registry\\Machine\\__TestStableA";
        let mount_c = "\\Registry\\Machine\\__TestStableC";
        let mut cleanup = Cleanup(Vec::new());

        let id_b = {
            let mut cm = CM_MANAGER.lock();
            let id = cm
                .mount("StableB", mount_b, Hive::new("StableB"), 0)
                .unwrap();
            cleanup.0.push(mount_b);
            id
        };
        let (id_a, key_a) = {
            let mut cm = CM_MANAGER.lock();
            let id = cm
                .mount("StableA", mount_a, Hive::new("StableA"), 0)
                .unwrap();
            cleanup.0.push(mount_a);
            let hm = cm.find_hive_by_id_mut(id).unwrap();
            let root = hm.hive.root_cell();
            let cell = hm.hive.create_key(root, "Keep").unwrap();
            (id, crate::cm::encode_cell(id, cell))
        };
        test_true!(id_a != id_b);

        // Unmount the earlier hive: A must not be renumbered.
        {
            let mut cm = CM_MANAGER.lock();
            test_true!(cm.unmount(mount_b));
            cleanup.0.retain(|p| *p != mount_b);
        }

        let id_c = {
            let mut cm = CM_MANAGER.lock();
            test_true!(cm.find_hive_by_id(id_a).is_some());
            test_true!(cm.find_hive_by_id(id_b).is_none());
            let id = cm
                .mount("StableC", mount_c, Hive::new("StableC"), 0)
                .unwrap();
            cleanup.0.push(mount_c);
            id
        };
        test_true!(id_c != id_a && id_c != id_b);

        // Key handles created before the unmount still resolve in hive A.
        let admin = Token::new_admin();
        let child = cm_create_key_as(&admin, key_a, "Child").unwrap();
        test_eq!(decode_cell(child).0, id_a);
        test_true!(cm_create_key_as(&admin, key_a, "Child2").is_ok());
    });

    test_case!("cm_core_hives_cannot_be_unmounted", {
        use crate::cm::manager::{SOFTWARE_MOUNT, SYSTEM_MOUNT};
        use crate::cm::{cm_hive_root_native_id, cm_unload_hive, CM_MANAGER};

        let sys_root = cm_hive_root_native_id(SYSTEM_MOUNT);
        let sw_root = cm_hive_root_native_id(SOFTWARE_MOUNT);
        test_true!(sys_root.is_some());
        test_true!(sw_root.is_some());

        test_true!(cm_unload_hive(SYSTEM_MOUNT).is_err());
        test_true!(cm_unload_hive(SOFTWARE_MOUNT).is_err());

        let mut cm = CM_MANAGER.lock();
        test_true!(!cm.unmount(SYSTEM_MOUNT));
        test_true!(!cm.unmount(SOFTWARE_MOUNT));
        test_true!(cm.find_hive_by_path(SYSTEM_MOUNT).is_some());
        test_true!(cm.find_hive_by_path(SOFTWARE_MOUNT).is_some());
        drop(cm);

        test_eq!(cm_hive_root_native_id(SYSTEM_MOUNT), sys_root);
        test_eq!(cm_hive_root_native_id(SOFTWARE_MOUNT), sw_root);
    });
}
