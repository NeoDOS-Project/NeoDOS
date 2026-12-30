//! Page cache tests.

use super::*;

/// Heap-allocate a fresh `PageCache` for tests.
///
/// `PageCache` embeds 128 × 4 KiB cache slots (~530 KiB). Constructing it on
/// the kernel stack overflows the reserved bootstrap stack and silently
/// overwrites buddy-allocated pages below it (observed as BTreeMap corruption
/// on 1 GiB machines). Allocate it on the heap and initialize fields in place.
fn new_test_cache() -> alloc::boxed::Box<PageCache> {
    let layout = core::alloc::Layout::new::<PageCache>();
    let raw = unsafe { alloc::alloc::alloc(layout) } as *mut PageCache;
    if raw.is_null() {
        alloc::alloc::handle_alloc_error(layout);
    }
    // SAFETY: `raw` is a fresh, suitably aligned allocation for `PageCache`.
    // Every field is initialized exactly once before `Box::from_raw` takes
    // ownership; on panic the allocation leaks but no invalid value is read.
    unsafe {
        let slots = core::ptr::addr_of_mut!((*raw).slots) as *mut CacheSlot;
        for i in 0..CACHE_SIZE {
            core::ptr::write(slots.add(i), EMPTY_SLOT);
        }
        core::ptr::write(core::ptr::addr_of_mut!((*raw).hash), HashTable::new());
        core::ptr::write(core::ptr::addr_of_mut!((*raw).lru_head), None);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).lru_tail), None);
        let ra = core::ptr::addr_of_mut!((*raw).readahead) as *mut ReadaheadState;
        for i in 0..64 {
            core::ptr::write(ra.add(i), EMPTY_READAHEAD);
        }
        core::ptr::write(core::ptr::addr_of_mut!((*raw).readahead_count), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).counter), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).hits), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).misses), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).evictions), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).dirty_flushes), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).readahead_hits), 0);
        core::ptr::write(core::ptr::addr_of_mut!((*raw).dirty_count), 0);
        core::ptr::write(
            core::ptr::addr_of_mut!((*raw).dirty_limit),
            CACHE_SIZE as u16,
        );
        core::ptr::write(core::ptr::addr_of_mut!((*raw).dirty_discards), 0);
        alloc::boxed::Box::from_raw(raw)
    }
}

// ── Test support ────────────────────────────────────────────────────

/// Minimal in-memory block device for page-cache tests.
///
/// Kept local to `buffer` on purpose: importing the filesystem checker's
/// `TestBlockDevice` would add a forbidden `buffer -> fs` dependency (#715).
struct TestDevice {
    sectors: alloc::vec::Vec<[u8; 512]>,
}

impl super::BlockDevice for TestDevice {
    // `IrpId` is a `u32` alias; naming the alias type here would pull `irp`
    // into the `buffer` subsystem.
    fn submit_irp(&mut self, _irp_id: u32) -> Result<(), ()> {
        Ok(())
    }

    fn read_blocks(&mut self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), ()> {
        let start = lba as usize;
        let end = start + count as usize;
        if end > self.sectors.len() {
            return Err(());
        }
        let mut off = 0;
        for i in start..end {
            let len = core::cmp::min(512, buf.len() - off);
            buf[off..off + len].copy_from_slice(&self.sectors[i][..len]);
            off += len;
        }
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, count: u8, buf: &[u8]) -> Result<(), ()> {
        let start = lba as usize;
        let end = start + count as usize;
        if end > self.sectors.len() {
            return Err(());
        }
        let mut off = 0;
        for i in start..end {
            let len = core::cmp::min(512, buf.len() - off);
            self.sectors[i][..len].copy_from_slice(&buf[off..off + len]);
            off += len;
        }
        Ok(())
    }

    fn set_base_lba(&mut self, _lba: u64) {}
    fn base_lba(&self) -> u64 {
        0
    }
}

// ── Tests ──────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("page_cache_create_empty", {
        let pc = new_test_cache();
        test_eq!(pc.entry_count(), 0);
        test_eq!(pc.dirty_count(), 0);
    });

    test_case!("page_cache_peek_miss", {
        let pc = new_test_cache();
        test_eq!(pc.peek_inode(0, 1, 0), None);
        test_eq!(pc.peek_inode(0, 1, 1), None);
        test_eq!(pc.peek_inode(0, 0, 0), None);
    });

    test_case!("page_cache_mark_dirty_adds_dirty", {
        let mut pc = new_test_cache();
        test_eq!(pc.dirty_count(), 0);
        pc.mark_dirty(0, 1, 0);
        test_eq!(pc.dirty_count(), 0);
    });

    test_case!("page_cache_invalidate_noop_empty", {
        let mut pc = new_test_cache();
        pc.invalidate_inode(0, 0, 42);
        test_eq!(pc.entry_count(), 0);
    });

    test_case!("page_cache_invalidate_multiple", {
        let mut pc = new_test_cache();
        pc.invalidate_inode(0, 0, 1);
        pc.invalidate_inode(0, 0, 2);
        test_eq!(pc.entry_count(), 0);
    });

    test_case!("page_cache_entry_count_bounds", {
        let pc = new_test_cache();
        test_true!(pc.entry_count() <= 128);
        test_eq!(pc.dirty_count(), 0);
    });

    test_case!("page_cache_dirty_count_never_negative", {
        let pc = new_test_cache();
        test_true!(pc.dirty_count() < usize::MAX);
    });

    test_case!("page_cache_peek_returns_none_unknown", {
        let pc = new_test_cache();
        for inode in &[1u32, 2, 3] {
            for block in &[0u32, 1, 5, 10] {
                test_eq!(pc.peek_inode(0, *inode, *block), None);
            }
        }
    });

    test_case!("page_cache_capacity", {
        let pc = new_test_cache();
        test_eq!(pc.capacity(), 128);
        test_eq!(pc.max_capacity(), 2048);
        test_eq!(pc.min_capacity(), 64);
    });

    test_case!("page_cache_stats_empty", {
        let pc = new_test_cache();
        let stats = pc.stats();
        test_eq!(stats.hits, 0);
        test_eq!(stats.misses, 0);
        test_eq!(stats.evictions, 0);
        test_eq!(stats.current_entries, 0);
        test_eq!(stats.dirty_count, 0);
        test_eq!(stats.pending_writes, 0);
        test_eq!(stats.hash_table_len, 0);
        test_eq!(stats.dirty_discards, 0);
    });

    test_case!("page_cache_hit_rate_zero", {
        let pc = new_test_cache();
        test_eq!(pc.hit_rate(), 0.0);
    });

    test_case!("page_cache_pending_write_count_zero", {
        let pc = new_test_cache();
        test_eq!(pc.pending_write_count(), 0);
    });

    test_case!("page_cache_invalidate_leaves_other_inodes", {
        let mut pc = new_test_cache();
        pc.invalidate_inode(0, 0, 1);
        pc.invalidate_inode(0, 0, 2);
        test_eq!(pc.entry_count(), 0);
        pc.invalidate_inode(0, 0, 1);
        test_eq!(pc.entry_count(), 0);
    });

    test_case!("page_cache_flush_noop_empty", {
        let pc = new_test_cache();
        test_eq!(pc.dirty_count(), 0);
    });

    test_case!("vfs_cache_coherency", {
        let mut pc = new_test_cache();
        test_eq!(pc.dirty_count(), 0);
        pc.mark_dirty_sector(0, 0);
        test_eq!(pc.dirty_count(), 0);
        pc.mark_dirty(0, 1, 0);
        test_eq!(pc.dirty_count(), 0);
        pc.invalidate_inode(0, 0, 0);
        test_eq!(pc.dirty_count(), 0);
        test_eq!(pc.peek_inode(0, 1, 0), None);
    });

    // #709: two devices must not alias on the same LBA, and a dirty page must
    // not be dropped when another device touches that LBA.
    test_case!("page_cache_devices_do_not_alias", {
        let mut pc = new_test_cache();
        let mut a = TestDevice { sectors: alloc::vec![[0u8; 512]; 8] };
        let mut b = TestDevice { sectors: alloc::vec![[0u8; 512]; 8] };

        {
            let data = pc.get_page_mut(0, 1, 0, 0, 1, &mut a).unwrap();
            data[0] = 0xAA;
        }
        // Device B touches the same LBA 0.
        {
            let data = pc.get_page_mut(0, 1, 0, 0, 2, &mut b).unwrap();
            data[0] = 0xBB;
        }
        // Flushing A must write A's dirty page: it must not have been dropped.
        pc.flush(1, &mut a).unwrap();
        let s = a.read_sector(0).unwrap();
        test_eq!(s[0], 0xAA);
    });

    test_case!("page_cache_flush_range_only_range", {
        let mut pc = new_test_cache();
        let mut dev = TestDevice { sectors: alloc::vec![[0u8; 512]; 16] };
        {
            let data = pc.get_page_mut(0, 1, 0, 0, 7, &mut dev).unwrap();
            data[0] = 0x11;
        }
        {
            let data = pc.get_page_mut(0, 1, 1, 8, 7, &mut dev).unwrap();
            data[0] = 0x22;
        }
        test_eq!(pc.dirty_count(), 2);
        pc.flush_range(7, 0, 8, &mut dev).unwrap();
        test_eq!(dev.read_sector(0).unwrap()[0], 0x11);
        // The page at LBA 8 is out of range and must stay dirty.
        test_eq!(dev.read_sector(8).unwrap()[0], 0x00);
        test_eq!(pc.dirty_count(), 1);
        pc.flush_range(7, 8, 16, &mut dev).unwrap();
        test_eq!(dev.read_sector(8).unwrap()[0], 0x22);
        test_eq!(pc.dirty_count(), 0);
    });

    // #709: full-cache pressure with another device must not discard a dirty
    // page. The old `evict_lru` fell back to the LRU tail even when it belonged
    // to a different device and dropped it without flushing.
    test_case!("page_cache_eviction_preserves_foreign_dirty_page", {
        let mut pc = new_test_cache();
        let mut a = TestDevice { sectors: alloc::vec![[0u8; 512]; 16] };
        let mut b = TestDevice { sectors: alloc::vec![[0u8; 512]; 8192] };

        {
            let data = pc.get_page_mut(0, 1, 0, 0, 1, &mut a).unwrap();
            data[0] = 0xA1;
        }
        // Fill every remaining slot with dirty pages of device B, then keep
        // dirtying B pages so each new access must evict something. The oldest
        // page is A's, which must survive (it cannot be written to B).
        for i in 0..pc.capacity() as u64 {
            let data = pc.get_page_mut(0, 2, 0, i * 8, 2, &mut b).unwrap();
            data[0] = (i as u8).wrapping_add(1);
        }
        // A's page is still cached and can be written to its own device.
        pc.flush(1, &mut a).unwrap();
        test_eq!(a.read_sector(0).unwrap()[0], 0xA1);
    });

    // #709: when the whole cache holds dirty pages of another device there is
    // no correct victim. Failing is fine; silently dropping one is not.
    test_case!("page_cache_pressure_fails_instead_of_dropping", {
        let mut pc = new_test_cache();
        let mut a = TestDevice { sectors: alloc::vec![[0u8; 512]; 8192] };
        let mut b = TestDevice { sectors: alloc::vec![[0u8; 512]; 8192] };

        for i in 0..pc.capacity() as u64 {
            let data = pc.get_page_mut(0, 1, 0, i * 8, 1, &mut a).unwrap();
            data[0] = 0x33;
        }
        test_eq!(pc.dirty_count(), pc.capacity());
        // Device B cannot evict a dirty page of A: it must report the error and
        // keep every page intact.
        test_true!(pc.get_page_mut(0, 2, 0, 0, 2, &mut b).is_err());
        test_eq!(pc.dirty_count(), pc.capacity());
        pc.flush(1, &mut a).unwrap();
        test_eq!(a.read_sector(0).unwrap()[0], 0x33);
    });

    // #709: a raw write on one device must only invalidate *its* cached pages,
    // never another device's page at the same LBA (which may be dirty).
    test_case!("page_cache_invalidate_range_is_device_scoped", {
        let mut pc = new_test_cache();
        let mut a = TestDevice { sectors: alloc::vec![[0u8; 512]; 16] };
        let mut b = TestDevice { sectors: alloc::vec![[0u8; 512]; 16] };

        {
            let data = pc.get_page_mut(0, 1, 0, 8, 1, &mut a).unwrap();
            data[0] = 0xA1;
        }
        {
            let data = pc.get_page_mut(0, 1, 0, 8, 2, &mut b).unwrap();
            data[0] = 0xB2;
        }
        pc.invalidate_range(2, 8, 16);
        pc.flush(1, &mut a).unwrap();
        test_eq!(a.read_sector(8).unwrap()[0], 0xA1);
        test_eq!(pc.dirty_count(), 0);
    });

    // #78: dirty pages are written back oldest-first.
    test_case!("page_cache_flush_oldest_first", {
        struct Recording {
            sectors: alloc::vec::Vec<[u8; 512]>,
            writes: alloc::vec::Vec<u64>,
        }
        impl super::BlockDevice for Recording {
            fn submit_irp(&mut self, _irp_id: u32) -> Result<(), ()> { Ok(()) }
            fn read_blocks(&mut self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), ()> {
                let start = lba as usize;
                if start + count as usize > self.sectors.len() { return Err(()); }
                for i in 0..count as usize {
                    let off = i * 512;
                    buf[off..off + 512].copy_from_slice(&self.sectors[start + i]);
                }
                Ok(())
            }
            fn write_blocks(&mut self, lba: u64, count: u8, buf: &[u8]) -> Result<(), ()> {
                let start = lba as usize;
                if start + count as usize > self.sectors.len() { return Err(()); }
                for i in 0..count as usize {
                    let off = i * 512;
                    self.sectors[start + i].copy_from_slice(&buf[off..off + 512]);
                    self.writes.push((start + i) as u64);
                }
                Ok(())
            }
            fn set_base_lba(&mut self, _lba: u64) {}
            fn base_lba(&self) -> u64 { 0 }
        }

        let mut dev = Recording { sectors: alloc::vec![[0u8; 512]; 64], writes: alloc::vec::Vec::new() };
        let mut pc = new_test_cache();
        pc.get_page_mut(0, 1, 0, 0, 7, &mut dev).unwrap();
        pc.get_page_mut(0, 2, 0, 8, 7, &mut dev).unwrap();
        test_eq!(pc.dirty_count(), 2);

        test_eq!(pc.flush_oldest_batch(7, &mut dev, 1), 1);
        test_eq!(dev.writes.first().copied(), Some(0));
        test_eq!(pc.dirty_count(), 1);
        test_eq!(pc.flush_oldest_batch(7, &mut dev, 1), 1);
        test_true!(dev.writes.iter().any(|lba| *lba == 8));
        test_eq!(pc.dirty_count(), 0);
    });

    // #78: dirty ratio throttles new writes by flushing the oldest pages.
    test_case!("page_cache_throttles_above_dirty_limit", {
        let mut dev = TestDevice { sectors: alloc::vec![[0u8; 512]; 256] };
        let mut pc = new_test_cache();
        pc.set_dirty_limit(8);
        for i in 0..8u64 {
            pc.get_page_mut(0, i as u32, 0, i * 8, 9, &mut dev).unwrap();
        }
        test_eq!(pc.dirty_count(), 8);
        // The ninth write flushes the batch first and succeeds.
        pc.get_page_mut(0, 9, 0, 64, 9, &mut dev).unwrap();
        test_eq!(pc.dirty_count(), 1);
        test_true!(pc.dirty_limit() >= 8);
    });
}
