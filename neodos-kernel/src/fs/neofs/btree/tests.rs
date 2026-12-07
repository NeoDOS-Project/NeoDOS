// ── Tests ──────────────────────────────────────────────────────────

use alloc::format;
use alloc::vec::Vec;
use super::*;

pub fn register_btree_tests() {
    crate::test_case!("btree_node_serialize_roundtrip", {
        let mut node = BTreeNode::new(NodeType::Leaf);
        node.entries.push(BTreeEntry { key: b"hello".to_vec(), value: b"world".to_vec() });
        node.entries.push(BTreeEntry { key: b"test".to_vec(), value: b"123".to_vec() });
        let mut buf = [0u8; NODE_SIZE];
        node.serialize(&mut buf).unwrap();
        let loaded = BTreeNode::deserialize(&buf).unwrap();
        crate::test_eq!(loaded.entries[0].key.as_slice(), b"hello");
        crate::test_eq!(loaded.entries[0].value.as_slice(), b"world");
    });

    crate::test_case!("btree_node_checksum_detect_corruption", {
        let mut node = BTreeNode::new(NodeType::Leaf);
        node.entries.push(BTreeEntry { key: b"data".to_vec(), value: b"important".to_vec() });
        let mut buf = [0u8; NODE_SIZE];
        node.serialize(&mut buf).unwrap();
        buf[20] ^= 0xFF;
        crate::test_true!(BTreeNode::deserialize(&buf).is_none());
    });

    crate::test_case!("btree_serialize_rejects_overflow", {
        // Entries that do not fit must fail *before* publishing `count`: the
        // old code wrote the count and serialized a truncated node (#759).
        let mut node = BTreeNode::new(NodeType::Leaf);
        for _ in 0..64 {
            node.entries.push(BTreeEntry {
                key: alloc::vec![b'k'; 64],
                value: alloc::vec![0u8; 64],
            });
        }
        let mut buf = [0u8; NODE_SIZE];
        crate::test_true!(node.serialize(&mut buf).is_err());
        // Nothing was written: no header/count, no partial entries.
        crate::test_true!(buf.iter().all(|b| *b == 0));

        // A node on the exact boundary still serializes.
        let mut fits = BTreeNode::new(NodeType::Leaf);
        fits.entries.push(BTreeEntry {
            key: alloc::vec![b'k'; 128],
            value: alloc::vec![0u8; NODE_SIZE - HEADER_SIZE - 4 - 128],
        });
        crate::test_true!(fits.serialize(&mut buf).is_ok());
    });

    crate::test_case!("btree_insert_lookup", {
        let mut io = MemBTreeIO::new();
        let r = BTree::insert(&mut io, 0, b"c", b"3").unwrap();
        let r = BTree::insert(&mut io, r, b"a", b"1").unwrap();
        let r = BTree::insert(&mut io, r, b"b", b"2").unwrap();
        crate::test_eq!(BTree::lookup(&io, r, b"a"), Some(b"1".to_vec()));
        crate::test_eq!(BTree::lookup(&io, r, b"b"), Some(b"2".to_vec()));
        crate::test_eq!(BTree::lookup(&io, r, b"c"), Some(b"3".to_vec()));
        crate::test_eq!(BTree::lookup(&io, r, b"d"), None);
    });

    crate::test_case!("btree_delete", {
        let mut io = MemBTreeIO::new();
        let r = BTree::insert(&mut io, 0, b"x", b"42").unwrap();
        let r = BTree::insert(&mut io, r, b"y", b"99").unwrap();
        crate::test_eq!(BTree::lookup(&io, r, b"x"), Some(b"42".to_vec()));
        let r2 = BTree::delete(&mut io, r, b"x").unwrap();
        crate::test_eq!(BTree::lookup(&io, r2.unwrap(), b"x"), None);
        crate::test_eq!(BTree::lookup(&io, r2.unwrap(), b"y"), Some(b"99".to_vec()));
    });

    crate::test_case!("btree_walk_ordered", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        for k in &[b"d", b"b", b"f", b"a", b"c", b"e"] {
            r = BTree::insert(&mut io, r, k.as_slice(), k.as_slice()).unwrap();
        }
        let mut walked = Vec::new();
        let _ = BTree::walk(&io, r, &mut |e| walked.push(e.key.clone()));
        let walked_str: Vec<&str> = walked.iter().map(|k| core::str::from_utf8(k).unwrap()).collect();
        crate::test_eq!(walked_str, ["a", "b", "c", "d", "e", "f"]);
    });

    crate::test_case!("btree_cow_preserves_old_root", {
        let mut io = MemBTreeIO::new();
        let r1 = BTree::insert(&mut io, 0, b"k1", b"v1").unwrap();
        let r2 = BTree::insert(&mut io, r1, b"k2", b"v2").unwrap();
        crate::test_eq!(BTree::lookup(&io, r1, b"k1"), Some(b"v1".to_vec()));
        crate::test_eq!(BTree::lookup(&io, r1, b"k2"), None);
        crate::test_eq!(BTree::lookup(&io, r2, b"k1"), Some(b"v1".to_vec()));
        crate::test_eq!(BTree::lookup(&io, r2, b"k2"), Some(b"v2".to_vec()));
    });

    // ── Node split / merge tests ──────────────────────────────────

    crate::test_case!("btree_forced_split", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        // Insert MAX_ENTRIES + 1 keys to force split + internal node
        for i in 0..=MAX_ENTRIES {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        // Verify all
        for i in 0..=MAX_ENTRIES {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            let found = BTree::lookup(&io, r, k.as_bytes());
            crate::test_eq!(found, Some(v.as_bytes().to_vec()));
        }
        // Walk should visit all entries in order
        let mut count = 0;
        let mut prev_key: Option<Vec<u8>> = None;
        let _ = BTree::walk(&io, r, &mut |e| {
            if let Some(ref p) = prev_key {
                if e.key.as_slice() <= p.as_slice() {
                    // Force test failure via panic
                    panic!("btree walk out of order: {:?} <= {:?}", e.key, p);
                }
            }
            prev_key = Some(e.key.clone());
            count += 1;
        });
        crate::test_eq!(count, MAX_ENTRIES + 1);
    });

    crate::test_case!("btree_empty_internal_root_does_not_panic", {
        // A zeroed/freed block deserializes as an internal node with no
        // entries. Lookup and insert must fail cleanly instead of indexing
        // entries[0] and panicking (#844).
        let mut io = MemBTreeIO::new();
        let root = io.write_node(&BTreeNode::new(NodeType::Internal)).unwrap();
        crate::test_eq!(BTree::lookup(&io, root, b"k"), None);
        crate::test_eq!(BTree::insert(&mut io, root, b"k", b"v"), None);
    });

    crate::test_case!("btree_delete_merges_then_insert", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 120;
        for i in 0..n {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        // Delete a regular subset so leaves merge (and may collapse a parent).
        for i in (0..n).step_by(4) {
            let k = format!("key{:04}", i);
            if let Some(new_root) = BTree::delete(&mut io, r, k.as_bytes()).unwrap() {
                r = new_root;
            }
        }
        // Inserting after merges must not hit an empty internal node.
        for i in 0..n {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        for i in 0..n {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            crate::test_eq!(BTree::lookup(&io, r, k.as_bytes()), Some(v.into_bytes()));
        }
    });

    crate::test_case!("btree_split_then_delete_all", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 50;
        for i in 0..n {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        // Delete all in reverse order (forces merges)
        for i in (0..n).rev() {
            let k = format!("key{:04}", i);
            let result = BTree::delete(&mut io, r, k.as_bytes()).unwrap();
            match result {
                Some(new_root) => r = new_root,
                None => { r = 0; break; }
            }
        }
        // Tree should be empty
        crate::test_eq!(r, 0);
    });

    crate::test_case!("btree_split_then_delete_half", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 100;
        for i in 0..n {
            let k = format!("key{:04}", i);
            let v = format!("val{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        // Delete even keys
        for i in (0..n).step_by(2) {
            let k = format!("key{:04}", i);
            let result = BTree::delete(&mut io, r, k.as_bytes()).unwrap();
            if let Some(new_root) = result { r = new_root; }
        }
        // Verify odd keys remain
        for i in 0..n {
            let k = format!("key{:04}", i);
            let found = BTree::lookup(&io, r, k.as_bytes());
            if i % 2 == 0 {
                crate::test_eq!(found, None);
            } else {
                let v = format!("val{:04}", i);
                crate::test_eq!(found, Some(v.as_bytes().to_vec()));
            }
        }
    });

    // ── Stress tests ──────────────────────────────────────────────

    crate::test_case!("btree_stress_insert_500", {
        // Use 2-byte keys/values so serialized size stays within 4KB
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 300;
        for i in 0..n {
            let k = [(i >> 8) as u8, (i & 0xff) as u8];
            let v = [((i + 1) >> 8) as u8, ((i + 1) & 0xff) as u8];
            r = BTree::insert(&mut io, r, &k, &v).unwrap();
        }
        // Verify all inserted
        for i in 0..n {
            let k = [(i >> 8) as u8, (i & 0xff) as u8];
            let v = [((i + 1) >> 8) as u8, ((i + 1) & 0xff) as u8];
            let found = BTree::lookup(&io, r, &k);
            if found != Some(v.to_vec()) {
                crate::test_true!(false);
            }
        }
        // Walk count
        let mut count = 0;
        let _ = BTree::walk(&io, r, &mut |_| count += 1);
        crate::test_eq!(count, n);
    });

    crate::test_case!("btree_stress_insert_delete_300", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 300;
        // Insert
        for i in 0..n {
            let k = [(i >> 8) as u8, (i & 0xff) as u8];
            r = BTree::insert(&mut io, r, &k, &k).unwrap();
        }
        // Delete half
        for i in (0..n).step_by(2) {
            let k = [(i >> 8) as u8, (i & 0xff) as u8];
            let result = BTree::delete(&mut io, r, &k).unwrap();
            if let Some(new_root) = result { r = new_root; }
        }
        // Verify
        for i in 0..n {
            let k = [(i >> 8) as u8, (i & 0xff) as u8];
            let found = BTree::lookup(&io, r, &k);
            if i % 2 == 0 {
                if found.is_some() { crate::test_true!(false); }
            } else {
                if found != Some(k.to_vec()) { crate::test_true!(false); }
            }
        }
    });

    crate::test_case!("btree_stress_random_sequence", {
        use alloc::vec::Vec;
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 300;
        let mut keys: Vec<Vec<u8>> = (0..n)
            .map(|i| [((i * 137 + 42) % n) as u8, (((i * 137 + 42) / n) & 0xff) as u8].to_vec())
            .collect();
        for k in &keys {
            r = BTree::insert(&mut io, r, k, k).unwrap();
        }
        for k in &keys {
            let found = BTree::lookup(&io, r, k);
            if found != Some(k.clone()) { crate::test_true!(false); }
        }
        keys.reverse();
        for k in &keys {
            let result = BTree::delete(&mut io, r, k).unwrap();
            match result {
                Some(new_root) => r = new_root,
                None => { r = 0; break; }
            }
        }
        crate::test_eq!(r, 0);
    });

    crate::test_case!("btree_persistence_roundtrip", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let entries: &[&[u8]] = &[b"alpha", b"bravo", b"charlie", b"delta", b"echo"];
        for e in entries {
            r = BTree::insert(&mut io, r, e, e).unwrap();
        }

        // Serialize all nodes
        let saved_nodes = io.nodes.clone();

        // Create new IO and restore
        let io2 = MemBTreeIO { nodes: saved_nodes, next_lba: io.next_lba };
        for e in entries {
            let found = BTree::lookup(&io2, r, e);
            crate::test_eq!(found, Some(e.to_vec()));
        }
    });

    crate::test_case!("btree_internal_routing_correct", {
        // Test that forces multiple internal nodes and verifies correct routing
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = MAX_ENTRIES + 50;
        for i in 0..n {
            let k = format!("rt{:04}", i);
            let v = format!("rv{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        // Verify all in forward and reverse
        for i in 0..n {
            let k = format!("rt{:04}", i);
            let v = format!("rv{:04}", i);
            crate::test_eq!(BTree::lookup(&io, r, k.as_bytes()), Some(v.as_bytes().to_vec()));
        }
        for i in (0..n).rev() {
            let k = format!("rt{:04}", i);
            let v = format!("rv{:04}", i);
            crate::test_eq!(BTree::lookup(&io, r, k.as_bytes()), Some(v.as_bytes().to_vec()));
        }
    });

    crate::test_case!("btree_merge_preserves_order", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let n = 20;
        // Insert
        for i in 0..n {
            let k = format!("mo{:04}", i);
            let v = format!("mv{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), v.as_bytes()).unwrap();
        }
        // Delete all but last (forces merges)
        for i in 0..n - 1 {
            let k = format!("mo{:04}", i);
            let result = BTree::delete(&mut io, r, k.as_bytes()).unwrap();
            if let Some(new_root) = result { r = new_root; }
        }
        // Verify last key remains
        let last_k = format!("mo{:04}", n - 1);
        let last_v = format!("mv{:04}", n - 1);
        crate::test_eq!(BTree::lookup(&io, r, last_k.as_bytes()), Some(last_v.as_bytes().to_vec()));
        // Walk should have exactly 1 entry
        let mut count = 0;
        let _ = BTree::walk(&io, r, &mut |_| count += 1);
        crate::test_eq!(count, 1);
    });

    crate::test_case!("btree_empty_tree", {
        let io = MemBTreeIO::new();
        crate::test_eq!(BTree::lookup(&io, 0, b"any"), None);
        let result = BTree::delete(&mut MemBTreeIO::new(), 0, b"any");
        crate::test_eq!(result, Some(None));
    });

    crate::test_case!("btree_wide_values_multileaf", {
        // Valores de 128 bytes (como un DirEntry): ~28 entradas por hoja, así
        // que 60 fuerzan árbol multi-hoja. Antes del split por bytes, el
        // serializador truncaba la hoja (count > entradas escritas).
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        let value = alloc::vec![0xABu8; 128];
        for i in 0..60u32 {
            let k = format!("f{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), &value).unwrap();
        }
        for i in 0..60u32 {
            let k = format!("f{:04}", i);
            crate::test_eq!(BTree::lookup(&io, r, k.as_bytes()), Some(value.clone()));
        }
        let mut count = 0;
        let _ = BTree::walk(&io, r, &mut |_| count += 1);
        crate::test_eq!(count, 60);

        // Borrar 40 (fuerza merges/borrows) y comprobar las 20 restantes.
        for i in 0..40u32 {
            let k = format!("f{:04}", i);
            let nr = BTree::delete(&mut io, r, k.as_bytes()).unwrap();
            r = nr.unwrap_or(0);
        }
        let mut count = 0;
        let _ = BTree::walk(&io, r, &mut |_| count += 1);
        crate::test_eq!(count, 20);
        for i in 40..60u32 {
            let k = format!("f{:04}", i);
            crate::test_true!(BTree::lookup(&io, r, k.as_bytes()).is_some());
        }
    });

    // ── Ciclos y profundidad (#986) ───────────────────────────────

    /// Store a node at a fixed LBA, bypassing the allocator.
    fn put_node(io: &mut MemBTreeIO, lba: u64, node: &BTreeNode) {
        let mut buf = [0u8; NODE_SIZE];
        node.serialize(&mut buf).unwrap();
        io.nodes.push((lba, buf));
    }

    fn internal_pointing_to(lba: u64, child: u64) -> BTreeNode {
        let mut node = BTreeNode::new(NodeType::Internal);
        node.entries.push(BTreeEntry {
            key: Vec::new(),
            value: child.to_le_bytes().to_vec(),
        });
        node
    }

    crate::test_case!("btree_walk_lbas_cycle_terminates", {
        let mut io = MemBTreeIO::new();
        put_node(&mut io, 5, &internal_pointing_to(5, 5));
        let mut seen = Vec::new();
        let r = BTree::walk_lbas(&io, 5, &mut |lba| seen.push(lba));
        crate::test_eq!(r, Err(WalkError::Cycle));
        crate::test_eq!(seen, [5]);
    });

    crate::test_case!("btree_walk_cycle_terminates", {
        let mut io = MemBTreeIO::new();
        put_node(&mut io, 5, &internal_pointing_to(5, 5));
        let r = BTree::walk(&io, 5, &mut |_| {});
        crate::test_eq!(r, Err(WalkError::Cycle));
    });

    crate::test_case!("btree_walk_indirect_cycle_terminates", {
        // A→B→A
        let mut io = MemBTreeIO::new();
        put_node(&mut io, 5, &internal_pointing_to(5, 6));
        put_node(&mut io, 6, &internal_pointing_to(6, 5));
        let r = BTree::walk_lbas(&io, 5, &mut |_| {});
        crate::test_eq!(r, Err(WalkError::Cycle));
    });

    crate::test_case!("btree_walk_deep_tree_terminates", {
        // 70 internal nodes in a chain: depth exceeds WALK_MAX_DEPTH (64).
        let mut io = MemBTreeIO::new();
        for lba in 1..=70u64 {
            put_node(&mut io, lba, &internal_pointing_to(lba, lba + 1));
        }
        put_node(&mut io, 71, &BTreeNode::new(NodeType::Leaf));
        let r = BTree::walk_lbas(&io, 1, &mut |_| {});
        crate::test_eq!(r, Err(WalkError::TooDeep));
    });

    crate::test_case!("btree_walk_valid_tree_not_regressed", {
        let mut io = MemBTreeIO::new();
        let mut r = 0;
        for i in 0..60u32 {
            let k = format!("v{:04}", i);
            r = BTree::insert(&mut io, r, k.as_bytes(), k.as_bytes()).unwrap();
        }
        crate::test_eq!(BTree::walk_lbas(&io, r, &mut |_| {}), Ok(()));
        let mut count = 0;
        crate::test_eq!(BTree::walk(&io, r, &mut |_| count += 1), Ok(()));
        crate::test_eq!(count, 60);
    });

    crate::test_case!("btree_lookup_cycle_terminates", {
        let mut io = MemBTreeIO::new();
        put_node(&mut io, 5, &internal_pointing_to(5, 5));
        crate::test_eq!(BTree::lookup(&io, 5, b"any"), None);
    });
}
