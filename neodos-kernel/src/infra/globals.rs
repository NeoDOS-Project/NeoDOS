use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;
use lazy_static::lazy_static;
pub use crate::buffer::page_cache::PageCache;

/// Enable lock contention diagnostic output. Set to true at boot to trace
/// VFS/PAGE_CACHE/BLOCK_DEVICES lock wait/acquisition/release.
pub static LOCK_DIAG: AtomicBool = AtomicBool::new(false);

lazy_static! {
    pub static ref BLOCK_DEVICES: Mutex<crate::drivers::block::BlockDeviceManager> = Mutex::new(crate::drivers::block::BlockDeviceManager::new());
}
pub static PAGE_CACHE: Mutex<PageCache> = Mutex::new(PageCache::new());
pub static VFS_NAMESPACE: Mutex<crate::fs::vfs::Vfs> = Mutex::new(crate::fs::vfs::Vfs::new());

pub static NEED_CACHE_FLUSH: AtomicBool = AtomicBool::new(false);
pub static LAST_FLUSH_TICK: AtomicU64 = AtomicU64::new(0);
pub const FLUSH_INTERVAL_TICKS: u64 = 180;
/// Write-back interval in timer ticks (#78); configurable via the Registry.
pub static WRITEBACK_INTERVAL_TICKS: AtomicU64 = AtomicU64::new(FLUSH_INTERVAL_TICKS);
/// Dirty-page ratio (1..=100) that triggers throttling (#78).
pub static WRITEBACK_DIRTY_RATIO: AtomicU32 = AtomicU32::new(75);

/// Partition base LBA for primary block device (set during boot from GPT scan).
pub static PRIMARY_PARTITION_BASE: AtomicU64 = AtomicU64::new(0);

fn diag_enabled() -> bool {
    LOCK_DIAG.load(Ordering::Relaxed)
}

fn lock_wait(name: &str) {
    if diag_enabled() {
        let tid = crate::scheduler::current_tid();
        crate::serial_println!("[LOCK_WAIT] lock={} tid={}", name, tid);
    }
}

fn lock_acquire(name: &str) {
    if diag_enabled() {
        let tid = crate::scheduler::current_tid();
        crate::serial_println!("[LOCK_ACQUIRE] lock={} tid={}", name, tid);
    }
}

fn lock_release(name: &str) {
    if diag_enabled() {
        let tid = crate::scheduler::current_tid();
        crate::serial_println!("[LOCK_RELEASE] lock={} tid={}", name, tid);
    }
}

pub fn with_vfs<F, R>(f: F) -> R
where
    F: FnOnce(&mut crate::fs::vfs::Vfs) -> R
{
    with_vfs_site(crate::scheduler::diag::VFS_SITE_OTHER, f)
}

/// Like [`with_vfs`] but tags the caller site for #345 Phase 2B diagnostics.
pub fn with_vfs_site<F, R>(site: u64, f: F) -> R
where
    F: FnOnce(&mut crate::fs::vfs::Vfs) -> R
{
    // #376: a thread holding VFS must not be descheduled by the timer; a
    // Ready Ring-0 frame is rejected by the Ring-3 selection paths and the
    // lock would be held forever.
    crate::scheduler::preempt_disable();
    // Canonical order VFS -> PAGE_CACHE -> BLOCK_DEVICES (#343).
    let _order = crate::lock_order::Guard::new(crate::lock_order::VFS_NAMESPACE);
    let res = if diag_enabled() {
        let tid = crate::scheduler::current_tid();
        let _ = tid;
        if let Some(mut lock) = VFS_NAMESPACE.try_lock() {
            crate::scheduler::diag::vfs_owner_acquired(site);
            let res = f(&mut lock);
            crate::scheduler::diag::vfs_owner_released();
            res
        } else {
            lock_wait("VFS");
            // #345 Phase 2B: record the waiter + a bounded snapshot of the owner.
            let start = crate::scheduler::diag::vfs_waiter_begin(site);
            let mut lock = VFS_NAMESPACE.lock();
            crate::scheduler::diag::vfs_wait_end(start, site);
            crate::scheduler::diag::vfs_owner_acquired(site);
            lock_acquire("VFS");
            let res = f(&mut lock);
            lock_release("VFS");
            crate::scheduler::diag::vfs_owner_released();
            res
        }
    } else {
        let mut lock = VFS_NAMESPACE.lock();
        crate::scheduler::diag::vfs_owner_acquired(site);
        let res = f(&mut lock);
        crate::scheduler::diag::vfs_owner_released();
        res
    };
    crate::scheduler::preempt_enable();
    res
}

/// Run `f` against one drive without holding the global VFS lock (#83 phase 1).
///
/// The `Arc<DriveHandle>` is cloned under a short `VFS` critical section and
/// the filesystem is then locked independently. This is the building block for
/// the phased lookup/read paths; callers must still revalidate the namespace
/// generation when the result depends on the drive table (phase 2).
pub fn with_drive<F, R>(drive: char, f: F) -> Result<R, crate::fs::vfs::VfsError>
where
    F: FnOnce(&mut dyn crate::fs::vfs::FileSystem) -> R,
{
    let idx = crate::fs::vfs::Vfs::drive_index(drive)
        .ok_or(crate::fs::vfs::VfsError::InvalidPath)?;
    let handle = with_vfs(|vfs| {
        let idx = vfs
            .physical_drive(idx)
            .ok_or(crate::fs::vfs::VfsError::NotFound)?;
        vfs.drive_handle(idx)
            .cloned()
            .ok_or(crate::fs::vfs::VfsError::NotFound)
    })?;
    let mut guard = handle.lock();
    if handle.is_retired() {
        return Err(crate::fs::vfs::VfsError::Busy);
    }
    Ok(f(&mut *guard))
}

/// Phased path resolution (#83 phase 2): the drive is walked without the
/// global VFS lock. Exposed through `globals` so layers that may not depend on
/// `fs::vfs` directly (e.g. `object`) can use it.
pub fn resolve_path(
    path: &str,
) -> Result<(usize, crate::fs::vfs::VfsNode), crate::fs::vfs::VfsError> {
    crate::fs::vfs::resolve_path(path)
}

pub fn drive_handle_for(
    drive_idx: usize,
) -> Result<(usize, alloc::sync::Arc<crate::fs::vfs::DriveHandle>), crate::fs::vfs::VfsError> {
    with_vfs(|vfs| {
        let idx = vfs
            .physical_drive(drive_idx)
            .ok_or(crate::fs::vfs::VfsError::NotFound)?;
        let handle = vfs
            .drive_handle(idx)
            .cloned()
            .ok_or(crate::fs::vfs::VfsError::NotFound)?;
        Ok((idx, handle))
    })
}

/// Read with the per-drive lock and a shared inode lock (#83 phase 3). The
/// global VFS lock is only used to clone the drive handle.
pub fn read(
    drive_idx: usize,
    inode: u32,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize, crate::fs::vfs::VfsError> {
    let (_, handle) = drive_handle_for(drive_idx)?;
    let fs = handle.lock_read();
    if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
    let _inode = handle.inode_read(inode);
    fs.read(inode, offset, buf)
}

/// Write with the per-drive lock and an exclusive inode lock. Cache
/// invalidation happens after both locks are dropped.
pub fn write(
    drive_idx: usize,
    inode: u32,
    offset: u64,
    buf: &[u8],
) -> Result<usize, crate::fs::vfs::VfsError> {
    let (idx, handle) = drive_handle_for(drive_idx)?;
    let result = {
        let mut fs = handle.lock();
        if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
        let _inode = handle.inode_write(inode);
        fs.write(inode, offset, buf)
    };
    if result.is_ok() {
        with_vfs(|vfs| {
            vfs.invalidate_lookup_drive(idx);
            vfs.invalidate_path_cache();
        });
    }
    result
}

pub fn stat(
    drive_idx: usize,
    inode: u32,
) -> Result<crate::fs::vfs::VfsNode, crate::fs::vfs::VfsError> {
    let (_, handle) = drive_handle_for(drive_idx)?;
    let fs = handle.lock_read();
    if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
    let _inode = handle.inode_read(inode);
    fs.stat(inode)
}

pub fn readdir(
    drive_idx: usize,
    inode: u32,
    index: usize,
) -> Result<Option<crate::fs::vfs::DirEntry>, crate::fs::vfs::VfsError> {
    let (_, handle) = drive_handle_for(drive_idx)?;
    let mut fs = handle.lock();
    if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
    let _inode = handle.inode_read(inode);
    fs.readdir(inode, index)
}

pub fn get_xattr(
    drive_idx: usize,
    inode: u32,
    name: &str,
    buf: &mut [u8],
) -> Result<usize, crate::fs::vfs::VfsError> {
    let (_, handle) = drive_handle_for(drive_idx)?;
    let fs = handle.lock_read();
    if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
    let _inode = handle.inode_read(inode);
    fs.get_xattr(inode, name, buf)
}

pub fn list_xattr(
    drive_idx: usize,
    inode: u32,
    buf: &mut [u8],
) -> Result<usize, crate::fs::vfs::VfsError> {
    let (_, handle) = drive_handle_for(drive_idx)?;
    let fs = handle.lock_read();
    if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
    let _inode = handle.inode_read(inode);
    fs.list_xattr(inode, buf)
}

pub fn set_xattr(
    drive_idx: usize,
    inode: u32,
    name: &str,
    value: &[u8],
) -> Result<(), crate::fs::vfs::VfsError> {
    let (idx, handle) = drive_handle_for(drive_idx)?;
    let result = {
        let mut fs = handle.lock();
        if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
        let _inode = handle.inode_write(inode);
        fs.set_xattr(inode, name, value)
    };
    if result.is_ok() {
        with_vfs(|vfs| {
            vfs.invalidate_lookup_drive(idx);
            vfs.invalidate_path_cache();
        });
    }
    result
}

pub fn remove_xattr(
    drive_idx: usize,
    inode: u32,
    name: &str,
) -> Result<(), crate::fs::vfs::VfsError> {
    let (idx, handle) = drive_handle_for(drive_idx)?;
    let result = {
        let mut fs = handle.lock();
        if handle.is_retired() { return Err(crate::fs::vfs::VfsError::Busy); }
        let _inode = handle.inode_write(inode);
        fs.remove_xattr(inode, name)
    };
    if result.is_ok() {
        with_vfs(|vfs| {
            vfs.invalidate_lookup_drive(idx);
            vfs.invalidate_path_cache();
        });
    }
    result
}

pub fn mkdir_path(path: &str) -> Result<crate::fs::vfs::VfsNode, crate::fs::vfs::VfsError> {
    crate::fs::vfs::mkdir_path(path)
}

pub fn create_path(path: &str) -> Result<crate::fs::vfs::VfsNode, crate::fs::vfs::VfsError> {
    crate::fs::vfs::create_path(path)
}

pub fn remove_file_path(path: &str) -> Result<(), crate::fs::vfs::VfsError> {
    crate::fs::vfs::remove_file_path(path)
}

pub fn remove_dir_path(path: &str) -> Result<(), crate::fs::vfs::VfsError> {
    crate::fs::vfs::remove_dir_path(path)
}

pub fn rename_path(path: &str, new_name: &str) -> Result<(), crate::fs::vfs::VfsError> {
    crate::fs::vfs::rename_path(path, new_name)
}

pub fn sync_inode(drive_idx: usize, inode: u32) -> Result<(), crate::fs::vfs::VfsError> {
    crate::fs::vfs::sync_inode(drive_idx, inode)
}

pub fn set_volume_label_path(
    drive: char,
    label: &str,
) -> Result<(), crate::fs::vfs::VfsError> {
    crate::fs::vfs::set_volume_label_path(drive, label)
}

/// Non-blocking, best-effort VFS access for IRQ / terminal paths
/// (INV-3, Rule 3.5.1). Returns `Err(())` immediately when the lock is held
/// elsewhere, instead of spinning forever on the interrupted CPU.
pub fn try_with_vfs<F, R>(f: F) -> Result<R, ()>
where
    F: FnOnce(&mut crate::fs::vfs::Vfs) -> R,
{
    crate::scheduler::preempt_disable();
    let _order = crate::lock_order::Guard::new(crate::lock_order::VFS_NAMESPACE);
    let res = match VFS_NAMESPACE.try_lock() {
        Some(mut lock) => {
            crate::scheduler::diag::vfs_owner_acquired(crate::scheduler::diag::VFS_SITE_OTHER);
            let r = f(&mut lock);
            crate::scheduler::diag::vfs_owner_released();
            Ok(r)
        }
        None => Err(()),
    };
    crate::scheduler::preempt_enable();
    res
}


/// Best-effort non-blocking crash-dump write used by the watchdog IRQ path
/// (no watchdog -> fs dependency; VFS comes from globals).
pub fn try_write_crash_dump(
    timestamp: u64,
    header_bytes: &[u8],
) -> Result<Result<(), &'static str>, ()> {
    try_with_vfs(|vfs| {
        crate::fs::crash_dump::write_crash_dump_to_vfs(vfs, timestamp, header_bytes)
    })
}

pub fn with_page_cache<F, R>(f: F) -> R
where
    F: FnOnce(&mut PageCache) -> R
{
    crate::scheduler::preempt_disable();
    let _order = crate::lock_order::Guard::new(crate::lock_order::PAGE_CACHE);
    let res = if diag_enabled() {
        let tid = crate::scheduler::current_tid();
        let _ = tid;
        if let Some(mut lock) = PAGE_CACHE.try_lock() {
            f(&mut lock)
        } else {
            lock_wait("PAGE_CACHE");
            let mut lock = PAGE_CACHE.lock();
            lock_acquire("PAGE_CACHE");
            let res = f(&mut lock);
            lock_release("PAGE_CACHE");
            res
        }
    } else {
        let mut lock = PAGE_CACHE.lock();
        f(&mut lock)
    };
    crate::scheduler::preempt_enable();
    res
}

pub fn with_block_devices<F, R>(f: F) -> R
where
    F: FnOnce(&mut crate::drivers::block::BlockDeviceManager) -> R
{
    crate::scheduler::preempt_disable();
    let _order = crate::lock_order::Guard::new(crate::lock_order::BLOCK_DEVICES);
    let res = if diag_enabled() {
        let tid = crate::scheduler::current_tid();
        let _ = tid;
        if let Some(mut lock) = BLOCK_DEVICES.try_lock() {
            f(&mut lock)
        } else {
            lock_wait("BLOCK_DEVICES");
            let mut lock = BLOCK_DEVICES.lock();
            lock_acquire("BLOCK_DEVICES");
            let res = f(&mut lock);
            lock_release("BLOCK_DEVICES");
            res
        }
    } else {
        let mut lock = BLOCK_DEVICES.lock();
        f(&mut lock)
    };
    crate::scheduler::preempt_enable();
    res
}

/// Maximum number of dirty pages written back per `flush_cache_if_needed`
/// call. Bounds the time `PAGE_CACHE` + `BLOCK_DEVICES` can be held when the
/// flush is triggered from the syscall-return path.
const MAX_FLUSHES_PER_CALL: usize = 16;

pub fn flush_cache_if_needed() {
    if !NEED_CACHE_FLUSH.swap(false, Ordering::Relaxed) {
        return;
    }

    // Bounded writeback: flush one cached page per `PAGE_CACHE` +
    // `BLOCK_DEVICES` acquisition instead of holding both locks across a whole
    // multi-page burst. This keeps the critical section to a single 4 KB
    // device write, shrinking the window that made the #343/#376 SMP boot
    // deadlocks possible. If pages remain dirty when the per-call budget is
    // exhausted, re-arm the flag so the next call continues the writeback.
    let mut budget = MAX_FLUSHES_PER_CALL;
    loop {
        let flushed = with_page_cache(|pc_lock| {
            with_block_devices(|bdev_lock| {
                let mut flushed = 0usize;
                bdev_lock.for_each_present(|i, dev| {
                    if flushed > 0 { return; }
                    // Flush only this device's dirty pages (per-device tag).
                    flushed += pc_lock.flush_oldest_batch(i as u64, dev, 1);
                });
                flushed
            })
        });
        if flushed == 0 {
            break;
        }
        budget -= 1;
        if budget == 0 {
            if with_page_cache(|pc| pc.dirty_count()) > 0 {
                NEED_CACHE_FLUSH.store(true, Ordering::Relaxed);
            }
            break;
        }
    }
    let current = crate::hal::get_ticks();
    LAST_FLUSH_TICK.store(current, Ordering::Relaxed);
}

/// Write back up to `budget` of the oldest dirty pages across all devices.
/// Returns the number of pages flushed.
pub fn flush_some_pages(budget: usize) -> usize {
    let mut total = 0usize;
    while total < budget {
        let want = budget - total;
        let flushed = with_page_cache(|pc| {
            with_block_devices(|bdev| {
                let mut n = 0usize;
                bdev.for_each_present(|i, dev| {
                    if n < want {
                        n += pc.flush_oldest_batch(i as u64, dev, want - n);
                    }
                });
                n
            })
        });
        if flushed == 0 {
            break;
        }
        total += flushed;
    }
    total
}

/// Force every dirty page out. Used before unmount and on shutdown/reboot
/// even when the periodic flush flag is not armed (#78).
pub fn flush_all_pages() {
    let mut rounds = 0usize;
    while with_page_cache(|pc| pc.dirty_count()) > 0 && rounds < 64 {
        if flush_some_pages(32) == 0 {
            break;
        }
        rounds += 1;
    }
    LAST_FLUSH_TICK.store(crate::hal::get_ticks(), Ordering::Relaxed);
}
