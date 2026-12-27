//! FSCK framework — trait-based filesystem integrity checking.
//!
//! Defines the [`FsckTrait`] contract plus the ABI-stable [`FsckStatsRaw`]
//! returned to user mode. Each filesystem implements it next to its format:
//! [`ne2`] for NeoFS v2 and [`fat32`] for FAT32. The VFS `FileSystem::fsck`
//! method dispatches here, and `ObInfoClass::FsckStatus` /
//! `ObSetInfoClass::FsckRepair` expose it to Ring 3 through `fsck.nxe`.

pub mod fat32;
pub mod ne2;

/// ABI-stable statistics copied back to user mode.
///
/// Layout must stay in sync with `libneodos::syscall::FsckStats`.
#[repr(C)]
pub struct FsckStatsRaw {
    pub total_blocks: u64,
    pub used_blocks: u64,
    pub free_blocks: u64,
    pub total_nodes: u64,
    pub total_dirs: u64,
    pub total_files: u64,
    pub errors: u32,
    pub warnings: u32,
    pub repaired: u32,
}

/// In-kernel FSCK result before ABI conversion.
#[derive(Default, Clone)]
pub struct FsckStats {
    pub total_blocks: u64,
    pub used_blocks: u64,
    pub free_blocks: u64,
    pub total_nodes: u64,
    pub total_dirs: u64,
    pub total_files: u64,
    pub errors: u32,
    pub warnings: u32,
    /// Number of issues actually fixed by a repair pass (0 for check-only).
    pub repaired: u32,
}

impl FsckStats {
    pub fn to_raw(&self) -> FsckStatsRaw {
        FsckStatsRaw {
            total_blocks: self.total_blocks,
            used_blocks: self.used_blocks,
            free_blocks: self.free_blocks,
            total_nodes: self.total_nodes,
            total_dirs: self.total_dirs,
            total_files: self.total_files,
            errors: self.errors,
            warnings: self.warnings,
            repaired: self.repaired,
        }
    }
}

/// Filesystem-agnostic integrity checker.
///
/// `check` must never write to the volume; `repair` performs checks and fixes
/// the subset of issues that can be repaired safely, reporting how many were
/// fixed in [`FsckStats::repaired`].
pub trait FsckTrait {
    /// Run a read-only integrity check.
    fn check(&self) -> FsckStats;
    /// Run an integrity check and repair what can be repaired.
    fn repair(&self) -> FsckStats;
}

/// Register all filesystem checker tests.
pub fn register_fsck_tests() {
    ne2::register_tests();
    fat32::register_tests();
}

// ── Test support ────────────────────────────────────────────────────
//
// Tests are registered at runtime (no `#[cfg(test)]`), so this backing
// device lives here unconditionally and is shared by both checkers.

pub(crate) struct TestBlockDevice {
    pub sectors: alloc::vec::Vec<[u8; 512]>,
    /// Optional sector whose reads fail, to exercise fsck's incomplete-analysis
    /// path (#1047).
    pub fail_lba: Option<u64>,
    /// Volatile write cache (#975): writes land here until `flush` commits
    /// them to `sectors`. `discard_volatile_cache` simulates a power loss.
    pub pending: alloc::vec::Vec<(usize, [u8; 512])>,
    pub volatile: bool,
    /// Writes touching this sector fail (#1108).
    pub fail_write_lba: Option<u64>,
}

/// Number of `flush()` calls on test devices, used to verify the durability
/// path (#975).
static TEST_FLUSH_COUNT: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

pub(crate) fn test_flush_count() -> u32 {
    TEST_FLUSH_COUNT.load(core::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn reset_test_flush_count() {
    TEST_FLUSH_COUNT.store(0, core::sync::atomic::Ordering::Relaxed);
}

impl crate::drivers::block::BlockDevice for TestBlockDevice {
    fn submit_irp(&mut self, _irp_id: crate::irp::IrpId) -> Result<(), ()> {
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ()> {
        TEST_FLUSH_COUNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        for (idx, data) in self.pending.drain(..) {
            if idx < self.sectors.len() {
                self.sectors[idx] = data;
            }
        }
        Ok(())
    }

    fn discard_volatile_cache(&mut self) {
        self.pending.clear();
    }

    fn set_write_fail_lba(&mut self, lba: Option<u64>) {
        self.fail_write_lba = lba;
    }

    fn read_blocks(&mut self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), ()> {
        if let Some(fail) = self.fail_lba {
            if lba <= fail && fail < lba.saturating_add(count as u64) {
                return Err(());
            }
        }
        let start = lba as usize;
        let end = start + count as usize;
        if end > self.sectors.len() {
            return Err(());
        }
        let mut off = 0;
        for i in start..end {
            let len = core::cmp::min(512, buf.len() - off);
            let sector = self
                .pending
                .iter()
                .rev()
                .find(|(idx, _)| *idx == i)
                .map(|(_, data)| data)
                .unwrap_or(&self.sectors[i]);
            buf[off..off + len].copy_from_slice(&sector[..len]);
            off += len;
        }
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, count: u8, buf: &[u8]) -> Result<(), ()> {
        if let Some(fail) = self.fail_write_lba {
            if lba <= fail && fail < lba.saturating_add(count as u64) {
                return Err(());
            }
        }
        let start = lba as usize;
        let end = start + count as usize;
        if end > self.sectors.len() {
            return Err(());
        }
        let mut off = 0;
        for i in start..end {
            let len = core::cmp::min(512, buf.len() - off);
            if self.volatile {
                let mut sector = [0u8; 512];
                if let Some((_, current)) = self.pending.iter().rev().find(|(idx, _)| *idx == i) {
                    sector = *current;
                } else {
                    sector = self.sectors[i];
                }
                sector[..len].copy_from_slice(&buf[off..off + len]);
                self.pending.retain(|(idx, _)| *idx != i);
                self.pending.push((i, sector));
            } else {
                self.sectors[i][..len].copy_from_slice(&buf[off..off + len]);
            }
            off += len;
        }
        Ok(())
    }

    fn set_base_lba(&mut self, _lba: u64) {}
    fn base_lba(&self) -> u64 {
        0
    }
}

/// Register an in-memory device and return its index.
pub(crate) fn register_test_device(sectors: alloc::vec::Vec<[u8; 512]>) -> usize {
    register_test_device_with_failure(sectors, None)
}

/// Register an in-memory device with a volatile write cache (#975). Writes are
/// only committed by `flush`; `simulate_power_loss` drops them.
pub(crate) fn register_volatile_test_device(sectors: alloc::vec::Vec<[u8; 512]>) -> usize {
    register_test_device_inner(sectors, None, true)
}

/// Register a test device whose reads of `fail_lba` fail (#1047).
pub(crate) fn register_failing_test_device(
    sectors: alloc::vec::Vec<[u8; 512]>,
    fail_lba: u64,
) -> usize {
    register_test_device_with_failure(sectors, Some(fail_lba))
}

/// Inject a write failure on the test device (#1108).
pub(crate) fn set_test_write_failure(dev_id: usize, lba: Option<u64>) {
    crate::globals::with_block_devices(|bdevs| {
        if let Some(dev) = bdevs.get(dev_id) {
            dev.set_write_fail_lba(lba);
        }
    });
}

/// Simulate an ungraceful reset: drop the device's volatile cache and the
/// in-memory page cache without committing anything (#975).
pub(crate) fn simulate_power_loss(dev_id: usize) {
    crate::globals::with_block_devices(|bdevs| {
        if let Some(dev) = bdevs.get(dev_id) {
            dev.discard_volatile_cache();
        }
    });
    crate::globals::with_page_cache(|pc| pc.invalidate_device(dev_id as u64));
}

fn register_test_device_with_failure(
    sectors: alloc::vec::Vec<[u8; 512]>,
    fail_lba: Option<u64>,
) -> usize {
    register_test_device_inner(sectors, fail_lba, false)
}

fn register_test_device_inner(
    sectors: alloc::vec::Vec<[u8; 512]>,
    fail_lba: Option<u64>,
    volatile: bool,
) -> usize {
    let dev = TestBlockDevice {
        sectors,
        fail_lba,
        pending: alloc::vec::Vec::new(),
        volatile,
        fail_write_lba: None,
    };
    let id = crate::globals::with_block_devices(|bdevs| {
        bdevs.register(alloc::boxed::Box::new(dev)).unwrap()
    });
    // Device indices are reused after `force_remove`; drop any pages the
    // previous device at this index left behind.
    crate::globals::with_page_cache(|pc| {
        pc.invalidate_device(id as u64);
    });
    id
}
