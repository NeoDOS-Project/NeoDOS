use crate::vfs::partition::PartitionInfo;
use crate::drivers::block::BlockDevice;
use crate::test_case;
use crate::test_eq;
use crate::test_ne;
use crate::test_true;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PageCacheLevel {
    None,
    L1,
    L2,
}

/// Unified I/O stack for block devices with partition awareness and caching.
///
/// An `IoStack` bundles a device reference with optional partition info
/// so all I/O through the stack automatically applies partition offset
/// translation and (optionally) caching.
pub struct IoStack {
    pub device_id: usize,
    pub partition: Option<PartitionInfo>,
    pub cache_level: PageCacheLevel,
    pub stale: bool,
    /// Set once this stack acquired a device reference (#1111).
    owns_ref: bool,
}

impl IoStack {
    pub fn new(device_id: usize) -> Self {
        let stack = IoStack {
            device_id,
            partition: None,
            cache_level: PageCacheLevel::L1,
            stale: false,
            owns_ref: false,
        };
        stack
    }

    pub fn with_partition(device_id: usize, partition: PartitionInfo, cache: PageCacheLevel) -> Self {
        let stack = IoStack {
            device_id,
            partition: Some(partition),
            cache_level: cache,
            stale: false,
            owns_ref: false,
        };
        stack
    }

    /// Acquire a reference on the underlying device (increments refcount).
    pub fn acquire_ref(&self) {
        crate::globals::with_block_devices(|bdevs| { bdevs.acquire(self.device_id); });
    }

    /// Take ownership of a device reference for a mounted stack (#1111).
    ///
    /// Must be called with `BLOCK_DEVICES` unlocked (the boot mount creates the
    /// stack while holding the registry lock).
    pub fn acquire(&mut self) -> bool {
        if self.owns_ref {
            return true;
        }
        crate::globals::with_block_devices(|bdevs| bdevs.acquire(self.device_id));
        self.owns_ref = true;
        true
    }

    /// Release a reference on the underlying device (decrements refcount).
    pub fn release_ref(&self) {
        crate::globals::with_block_devices(|bdevs| { bdevs.release(self.device_id); });
    }

    /// Mark this IoStack as stale (device was removed).
    pub fn mark_stale(&mut self) {
        self.stale = true;
    }

    /// Check if the underlying device is still alive.
    pub fn is_valid(&self) -> bool {
        !self.stale && crate::globals::with_block_devices(|bdevs| bdevs.get(self.device_id).is_some())
    }

    /// Translate a partition-relative LBA to an absolute device LBA.
    /// If no partition is configured, the LBA passes through unchanged.
    pub fn translate_lba(&self, lba: u64) -> u64 {
        match &self.partition {
            Some(p) => p.base_lba + lba,
            None => lba,
        }
    }

    /// Validate a partition-relative range and return the absolute LBA.
    /// Rejects underflow, ranges past `PartitionInfo::sector_count`, the
    /// device limit, zero-length transfers and buffers that cannot hold the
    /// requested sectors (#1004).
    fn checked_translate(&self, lba: u64, count: u64, buf_len: usize) -> Result<u64, ()> {
        if count == 0 || count > u8::MAX as u64 {
            return Err(());
        }
        let end = lba.checked_add(count).ok_or(())?;
        if let Some(p) = &self.partition {
            if end > p.sector_count {
                return Err(());
            }
        }
        let bytes = (count as usize).checked_mul(512).ok_or(())?;
        if buf_len < bytes {
            return Err(());
        }
        let abs_lba = self.translate_lba(lba);
        let device_sectors = crate::globals::with_block_devices(|bdevs| {
            bdevs.get(self.device_id).and_then(|dev| dev.num_sectors())
        });
        if let Some(limit) = device_sectors {
            if abs_lba.checked_add(count).map_or(true, |abs_end| abs_end > limit) {
                return Err(());
            }
        }
        Ok(abs_lba)
    }

    /// Read sectors through the unified I/O path.
    ///
    /// 1. Translate LBA: lba = partition.base_lba + lba_offset
    /// 2. Check cache (if L1/L2): hit → copy
    /// 3. Miss → read from device via submit_irp / read_blocks
    /// 4. Decrypt (future)
    /// 5. Return
    ///
    /// `lba` is partition-relative; `count` is the number of 512-byte sectors.
    pub fn read_sectors(&self, lba: u64, count: u64, buf: &mut [u8]) -> Result<(), ()> {
        if self.stale { return Err(()); }
        let abs_lba = self.checked_translate(lba, count, buf.len())?;

        if self.cache_level != PageCacheLevel::None && count == 1 && buf.len() >= 512 {
            let hit = crate::globals::with_page_cache(|cache_lock| {
                crate::globals::with_block_devices(|bdevs_lock| {
                    if let Some(dev) = bdevs_lock.get(self.device_id) {
                        if let Ok(sector) = cache_lock.get_sector(abs_lba as u32, self.device_id as u64, dev) {
                            buf[..512].copy_from_slice(sector);
                            return true;
                        }
                    }
                    false
                })
            });
            if hit { return Ok(()); }
        }

        crate::globals::with_block_devices(|bdevs_lock| {
            let dev = bdevs_lock.get(self.device_id).ok_or(())?;
            dev.read_blocks(abs_lba, count as u8, buf)
        })
    }

    /// Write sectors through the unified I/O path.
    ///
    /// Translates LBA and writes to the device. L2 uses write-back caching:
    /// single-sector writes go through the page cache and are marked dirty
    /// for deferred flush; multi-sector or L1 writes go direct to device.
    pub fn write_sectors(&self, lba: u64, count: u64, buf: &[u8]) -> Result<(), ()> {
        if self.stale { return Err(()); }
        let abs_lba = self.checked_translate(lba, count, buf.len())?;

        if self.cache_level == PageCacheLevel::L2 && count == 1 && buf.len() >= 512 {
            let hit = crate::globals::with_page_cache(|cache_lock| {
                crate::globals::with_block_devices(|bdevs_lock| {
                    if let Some(dev) = bdevs_lock.get(self.device_id) {
                        if let Ok(sector) = cache_lock.get_sector_mut(abs_lba as u32, self.device_id as u64, dev) {
                            sector.copy_from_slice(&buf[..512]);
                            crate::globals::NEED_CACHE_FLUSH.store(true, core::sync::atomic::Ordering::Relaxed);
                            return true;
                        }
                    }
                    false
                })
            });
            if hit { return Ok(()); }
        }

        let res = crate::globals::with_block_devices(|bdevs_lock| {
            let dev = bdevs_lock.get(self.device_id).ok_or(())?;
            dev.write_blocks(abs_lba, count as u8, buf)
        });

        // L1 is read-cached: direct writes bypass the page cache, so evict any
        // overlapping cached page or a later read would observe stale bytes
        // (e.g. FSCK repairing a block that was just written to the device).
        if self.cache_level == PageCacheLevel::L1 {
            crate::globals::with_page_cache(|cache_lock| {
                cache_lock.invalidate_range(self.device_id as u64, abs_lba, abs_lba + count);
            });
        }

        res
    }

    /// Convenience: read a single sector.
    pub fn read_sector(&self, lba: u64) -> Result<[u8; 512], ()> {
        let mut buf = [0u8; 512];
        self.read_sectors(lba, 1, &mut buf)?;
        Ok(buf)
    }

    /// Convenience: write a single sector.
    pub fn write_sector(&self, lba: u64, data: &[u8; 512]) -> Result<(), ()> {
        self.write_sectors(lba, 1, data)
    }

    /// Flush the device's volatile write cache. The page cache must have been
    /// drained first; this is the durability barrier (#975).
    pub fn flush(&self) -> Result<(), ()> {
        if self.stale {
            return Err(());
        }
        crate::globals::with_block_devices(|bdevs| {
            bdevs.get(self.device_id).ok_or(())?.flush()
        })
    }

    /// Obtain a mutable reference to the underlying block device.
    /// Used by filesystems that need direct device access (e.g. for BlockCache).
    pub fn with_device<F, R>(&self, f: F) -> Result<R, ()>
    where
        F: FnOnce(&mut dyn BlockDevice) -> R,
    {
        if self.stale { return Err(()); }
        crate::globals::with_block_devices(|bdevs_lock| {
            let dev = bdevs_lock.get(self.device_id).ok_or(())?;
            Ok(f(dev))
        })
    }
}

// ── A5.1 Tests ────────────────────────────────────────────────────────

fn test_iostack_partition_offset() -> Result<(), &'static str> {
    let part = PartitionInfo::new(2048, 204800, [0; 16]);
    let stack = IoStack::with_partition(0, part, PageCacheLevel::None);
    test_eq!(stack.translate_lba(0), 2048);
    test_eq!(stack.translate_lba(100), 2148);
    test_eq!(stack.translate_lba(204800), 206848);
    Ok(())
}

fn test_iostack_no_partition() -> Result<(), &'static str> {
    let stack = IoStack::new(0);
    test_eq!(stack.translate_lba(0), 0);
    test_eq!(stack.translate_lba(100), 100);
    test_eq!(stack.translate_lba(999999), 999999);
    Ok(())
}

fn test_iostack_cache_levels() -> Result<(), &'static str> {
    let part = PartitionInfo::new(0, 1000, [0; 16]);
    let stack_none = IoStack::with_partition(0, part, PageCacheLevel::None);
    let stack_l1 = IoStack::with_partition(0, part, PageCacheLevel::L1);
    let stack_l2 = IoStack::with_partition(0, part, PageCacheLevel::L2);
    test_eq!(stack_none.cache_level, PageCacheLevel::None);
    test_eq!(stack_l1.cache_level, PageCacheLevel::L1);
    test_eq!(stack_l2.cache_level, PageCacheLevel::L2);
    Ok(())
}

fn test_iostack_partition_read_device() -> Result<(), &'static str> {
    // Test that reading through IoStack with partition offset
    // correctly reads the device. Device 0 must be available.
    let sector0 = crate::globals::with_block_devices(|bdevs| -> Result<[u8; 512], &'static str> {
        if bdevs.count() == 0 {
            return Err("NO_DEVICE");
        }
        let dev = bdevs.get(0).ok_or("No device 0")?;
        let saved = dev.base_lba();
        dev.set_base_lba(0);
        let s = dev.read_sector(0).map_err(|_| "Failed to read sector 0")?;
        dev.set_base_lba(saved);
        Ok(s)
    });
    let sector0 = match sector0 {
        Ok(s) => s,
        Err("NO_DEVICE") => return Ok(()),
        Err(e) => return Err(e),
    };

    // Use IoStack without cache to avoid stale cache from boot-time GPT reads
    let stack = IoStack {
        device_id: 0,
        partition: None,
        cache_level: PageCacheLevel::None,
        stale: false,
        owns_ref: false,
    };
    let io_sector = stack.read_sector(0).map_err(|_| "IoStack read failed")?;
    test_eq!(io_sector, sector0);
    Ok(())
}

impl Drop for IoStack {
    fn drop(&mut self) {
        if self.owns_ref {
            self.release_ref();
        }
    }
}

fn test_iostack_partition_offset_correct() -> Result<(), &'static str> {
    let part = PartitionInfo::new(500, 1000, [0; 16]);
    let stack = IoStack::with_partition(0, part, PageCacheLevel::None);
    test_eq!(stack.translate_lba(0), 500);
    test_eq!(stack.translate_lba(1), 501);
    test_eq!(stack.translate_lba(999), 1499);
    Ok(())
}

pub fn register_tests() {
    test_case!("iostack_partition_offset", { test_iostack_partition_offset()?; });
    test_case!("iostack_no_partition", { test_iostack_no_partition()?; });
    test_case!("iostack_cache_levels", { test_iostack_cache_levels()?; });
    test_case!("iostack_partition_read_device", { test_iostack_partition_read_device()?; });
    test_case!("iostack_partition_offset_correct", { test_iostack_partition_offset_correct()?; });
    test_case!("iostack_rejects_out_of_partition", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 2048]);
        let part = PartitionInfo::new(1000, 100, [0; 16]);
        let io = IoStack::with_partition(dev_id, part, PageCacheLevel::None);
        let mut buf = [0u8; 1024];

        // Last sector of the partition is valid; one past it is not.
        test_true!(io.read_sectors(99, 1, &mut buf).is_ok());
        test_true!(io.read_sectors(100, 1, &mut buf).is_err());
        // A range that starts inside but ends outside is rejected as a whole.
        test_true!(io.read_sectors(99, 2, &mut buf).is_err());
        test_true!(io.write_sectors(100, 1, &buf).is_err());
        test_true!(io.write_sectors(99, 1, &buf).is_ok());
        // Zero length and short buffers are rejected before touching the device.
        test_true!(io.read_sectors(0, 0, &mut buf).is_err());
        test_true!(io.read_sectors(0, 1, &mut [0u8; 1]).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
    test_case!("vfs_invalid_drive_index_rejected", {
        let mut vfs = crate::fs::vfs::Vfs::new_test();
        test_true!(vfs.read(26, 0, 0, &mut [0u8; 1]).is_err());
        test_true!(vfs.write(999, 0, 0, &[0u8; 1]).is_err());
        test_true!(vfs.stat(26, 0).is_err());
        test_true!(vfs.readdir(26, 0, 0).is_err());
    });
    test_case!("vfs_rejects_names_longer_than_name_max", {
        // Name validation happens before drive/parent resolution, so it works
        // even with no filesystem mounted (#759).
        use crate::fs::vfs::{NAME_MAX, VfsError};
        let mut vfs = crate::fs::vfs::Vfs::new_test();
        let long = "L".repeat(NAME_MAX + 12);
        let path = alloc::format!("C:\\{}", long);
        test_eq!(vfs.create(&path).unwrap_err(), VfsError::NameTooLong);
        test_eq!(vfs.mkdir(&path).unwrap_err(), VfsError::NameTooLong);
        test_eq!(
            vfs.rename("C:\\A.TXT", &path).unwrap_err(),
            VfsError::NameTooLong
        );
        // A name of exactly NAME_MAX bytes gets past validation (then fails
        // because the drive is not mounted, which is a different error).
        let max = "M".repeat(NAME_MAX);
        let ok_path = alloc::format!("C:\\{}", max);
        test_ne!(vfs.create(&ok_path).unwrap_err(), VfsError::NameTooLong);
    });
}
