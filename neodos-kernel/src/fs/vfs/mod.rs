#![allow(dead_code)]

pub mod io;
pub mod gpt;
pub mod mmap;
pub mod mount;
pub mod partition;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use core::ops::{Deref, DerefMut};
use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsError {
    NotFound,
    NotADirectory,
    NotAFile,
    AlreadyExists,
    IOError,
    /// The device has no free blocks left (ENOSPC).
    NoSpace,
    InvalidPath,
    PermissionDenied,
    NotImplemented,
    MountTableFull,
    AlreadyMounted,
    NotMounted,
    DirectoryNotEmpty,
    /// The name does not fit in a directory entry (`NAME_MAX` bytes).
    NameTooLong,
    /// The namespace/device changed while an operation was in flight.
    Busy,
}

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl From<()> for VfsError {
    fn from(_: ()) -> Self {
        VfsError::IOError
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VfsNode {
    pub inode: u32,
    pub mode: u16,
    pub size: u32,
}

pub const MODE_DIR: u16 = 0x40;
pub const MODE_FILE: u16 = 0x80;

/// Maximum length in bytes of a single path component (file/directory name).
///
/// `DirEntryV2` stores the name inline in a fixed 128-byte record, so the
/// on-disk limit is part of the VFS contract: entry points reject longer
/// names with [`VfsError::NameTooLong`] instead of truncating the B-tree key.
pub const NAME_MAX: usize = 48;

pub struct DirEntry {
    pub name: String,
    pub node: VfsNode,
}

pub trait FileSystem: Send + Sync {
    fn read(&self, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError>;
    fn write(&mut self, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError>;
    /// Commit any buffered data for `inode` to the device (fsync).
    fn flush(&mut self, _inode: u32) -> Result<(), VfsError> {
        Ok(())
    }
    fn lookup(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn readdir(&mut self, dir_inode: u32, index: usize) -> Result<Option<DirEntry>, VfsError>;
    fn mkdir(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn create(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn stat(&self, inode: u32) -> Result<VfsNode, VfsError>;

    /// Serialized NT security descriptor for `inode`, if the filesystem
    /// supports persistence. `None` means "use the default descriptor".
    fn security_bytes(&mut self, _inode: u32) -> Option<alloc::vec::Vec<u8>> {
        None
    }

    fn security_id(&mut self, _inode: u32) -> u32 {
        0
    }

    fn set_security_bytes(&mut self, _inode: u32, _bytes: &[u8]) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }

    /// Extended attributes (#80). Names are namespaced (`user.`, `system.`,
    /// `security.`, `trusted.`). Implementations may return `NotImplemented`.
    fn get_xattr(&self, _inode: u32, _name: &str, _buf: &mut [u8]) -> Result<usize, VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn list_xattr(&self, _inode: u32, _buf: &mut [u8]) -> Result<usize, VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn set_xattr(&mut self, _inode: u32, _name: &str, _value: &[u8]) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn remove_xattr(&mut self, _inode: u32, _name: &str) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }
    fn remove_file(&mut self, _dir_inode: u32, _name: &str) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }
    fn remove_dir(&mut self, _dir_inode: u32, _name: &str) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }
    fn rename(&mut self, _dir_inode: u32, _old_name: &str, _new_name: &str) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }
    fn volume_label(&self) -> Result<String, VfsError> {
        Err(VfsError::NotImplemented)
    }
    fn set_volume_label(&mut self, _label: &str) -> Result<(), VfsError> {
        Err(VfsError::PermissionDenied)
    }
    fn fs_type(&self) -> &'static str {
        "Unknown"
    }
    fn total_sectors(&self) -> u64 {
        0
    }
    fn fsck(&mut self, _repair: bool, _deep: bool, _stats: &mut crate::fs::fsck::FsckStatsRaw) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn snapshot_create(&mut self) -> Result<u64, VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn snapshot_restore(&mut self, _id: u64) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn snapshot_list(&mut self, _buf: &mut [u8]) -> Result<usize, VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn snapshot_delete(&mut self, _id: u64) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }

    /// Copiar un fichero tal como estaba en el snapshot `id` a `dst` (árbol
    /// actual). Devuelve los bytes copiados.
    fn snapshot_extract(&mut self, _id: u64, _src: &str, _dst: &str) -> Result<u64, VfsError> {
        Err(VfsError::NotImplemented)
    }

    fn snapshot_purge(&mut self) -> Result<(), VfsError> {
        Err(VfsError::NotImplemented)
    }
}

const MAX_SUBDIR_MOUNTS: usize = 8;

/// Maximum number of path components handled without heap allocation.
/// Path resolution runs while the VFS spinlock is held, so it must not
/// allocate (allocation under the lock is a documented deadlock risk and
/// lengthens the global critical section). Paths deeper than this are rejected
/// with `InvalidPath`; NeoDOS paths are short (Windows-style MAX_PATH).
const MAX_PATH_COMPONENTS: usize = 32;

/// Split a volume-relative path (`\A\B` or `A\B`) into components on the stack.
fn split_components(path: &str) -> Result<([&str; MAX_PATH_COMPONENTS], usize), VfsError> {
    let mut arr: [&str; MAX_PATH_COMPONENTS] = [""; MAX_PATH_COMPONENTS];
    let mut n = 0usize;
    for c in path.split(['\\', '/']) {
        if n >= MAX_PATH_COMPONENTS {
            return Err(VfsError::InvalidPath);
        }
        arr[n] = c;
        n += 1;
    }
    Ok((arr, n))
}

#[derive(Debug, Clone, Copy)]
struct Mount {
    parent_drive: usize,
    parent_inode: u32,
    mounted_drive: usize,
}

struct NamespaceSnapshot {
    generation: u32,
    handles: [Option<Arc<DriveHandle>>; 26],
    physical: [u8; 26],
    mounts: [(u8, u32, u8); MAX_SUBDIR_MOUNTS],
    mount_count: usize,
}

/// Deterministic test hook for the mount/unmount race (#83 phase 2): 0 = off,
/// 1 = invalidate the namespace, 2 = unmount the scratch `Y:` drive. It is
/// consumed once by the next phased lookup.
pub static PHASED_RESOLVE_RACE: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(0);

/// Test probe: 0 = unset, 1 = the last phased mutation observed a free VFS
/// lock, 2 = the global VFS lock was still held (#83 phase 4b).
pub static PHASED_MUTATION_PROBE: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(0);

/// Test hook for the phased-mutation race: 1 = invalidate the namespace once
/// before the mutation's generation check.
pub static PHASED_MUTATION_RACE: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(0);

fn phased_race_hook() {
    use core::sync::atomic::Ordering;
    let action = PHASED_RESOLVE_RACE.swap(0, Ordering::SeqCst);
    match action {
        1 => {
            PATH_CACHE.lock().invalidate();
        }
        2 => {
            let _ = crate::globals::with_vfs(|vfs| vfs.unmount('Y'));
        }
        _ => {}
    }
}

/// Fixed capacity of the lookup cache. Entries are inline (no heap) because
/// resolution runs under the VFS spinlock.
const LOOKUP_CACHE_CAPACITY: usize = 256;

#[derive(Clone, Copy)]
struct LookupEntry {
    drive: u8,
    parent: u32,
    name_len: u8,
    name: [u8; NAME_MAX],
    node: VfsNode,
    generation: u32,
    tick: u32,
    valid: bool,
}

const EMPTY_LOOKUP: LookupEntry = LookupEntry {
    drive: 0,
    parent: 0,
    name_len: 0,
    name: [0; NAME_MAX],
    node: VfsNode { inode: 0, mode: 0, size: 0 },
    generation: 0,
    tick: 0,
    valid: false,
};

/// Fixed capacity of the full-path cache (#85); inline because resolution runs
/// under the VFS spinlock and must not allocate.
const PATH_CACHE_CAPACITY: usize = 64;
const PATH_CACHE_MAX: usize = 260;

#[derive(Clone, Copy)]
enum PathCacheHit {
    Found(usize, VfsNode),
    NotFound,
}

#[derive(Clone, Copy)]
struct PathEntry {
    drive: u8,
    len: u16,
    path: [u8; PATH_CACHE_MAX],
    node: VfsNode,
    found: bool,
    generation: u32,
    tick: u32,
    expires: u32,
    valid: bool,
}

const EMPTY_PATH: PathEntry = PathEntry {
    drive: 0,
    len: 0,
    path: [0; PATH_CACHE_MAX],
    node: VfsNode { inode: 0, mode: 0, size: 0 },
    found: false,
    generation: 0,
    tick: 0,
    expires: 0,
    valid: false,
};

/// Full-path cache, kept outside the namespace lock (#83 phase 4c).
struct PathCacheState {
    paths: [PathEntry; PATH_CACHE_CAPACITY],
    generation: u32,
    clock: u32,
    limit: usize,
    ttl: u32,
    hits: u64,
    misses: u64,
}

impl PathCacheState {
    const fn new() -> Self {
        Self {
            paths: [EMPTY_PATH; PATH_CACHE_CAPACITY],
            generation: 0,
            clock: 0,
            limit: PATH_CACHE_CAPACITY,
            ttl: 0,
            hits: 0,
            misses: 0,
        }
    }

    fn next_tick(&mut self) -> u32 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn invalidate_inode(&mut self, drive_idx: usize, inode: u32) {
        for e in self.paths.iter_mut().take(self.limit) {
            if e.valid && e.drive as usize == drive_idx && e.node.inode == inode {
                e.valid = false;
            }
        }
    }

    fn entry_matches(e: &PathEntry, path: &[u8], gen: u32) -> bool {
        e.valid
            && e.generation == gen
            && e.len as usize == path.len()
            && &e.path[..path.len()] == path
    }

    fn get(&mut self, path: &str) -> Option<PathCacheHit> {
        if self.limit == 0 {
            return None;
        }
        let bytes = path.as_bytes();
        if bytes.len() > PATH_CACHE_MAX {
            return None;
        }
        let gen = self.generation;
        let clock = self.clock;
        let mut hit = None;
        for (i, e) in self.paths.iter().take(self.limit).enumerate() {
            if Self::entry_matches(e, bytes, gen) {
                if self.ttl != 0 && clock >= e.expires {
                    self.paths[i].valid = false;
                    hit = None;
                } else {
                    hit = Some((i, e.drive as usize, e.node, e.found));
                }
                break;
            }
        }
        match hit {
            Some((i, drive, node, found)) => {
                self.hits += 1;
                let tick = self.next_tick();
                self.paths[i].tick = tick;
                if found {
                    Some(PathCacheHit::Found(drive, node))
                } else {
                    Some(PathCacheHit::NotFound)
                }
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    fn put(&mut self, drive_idx: usize, path: &str, node: Option<VfsNode>) {
        if self.limit == 0 {
            return;
        }
        let bytes = path.as_bytes();
        if bytes.len() > PATH_CACHE_MAX {
            return;
        }
        let gen = self.generation;
        let mut existing = None;
        let mut invalid = None;
        let mut lru_idx = 0usize;
        let mut lru_tick = u32::MAX;
        for (i, e) in self.paths.iter().take(self.limit).enumerate() {
            if !e.valid || e.generation != gen {
                if invalid.is_none() {
                    invalid = Some(i);
                }
                continue;
            }
            if Self::entry_matches(e, bytes, gen) {
                existing = Some(i);
                break;
            }
            if e.tick < lru_tick {
                lru_tick = e.tick;
                lru_idx = i;
            }
        }
        let idx = existing.or(invalid).unwrap_or(lru_idx);
        let mut path_buf = [0u8; PATH_CACHE_MAX];
        path_buf[..bytes.len()].copy_from_slice(bytes);
        let tick = self.next_tick();
        self.paths[idx] = PathEntry {
            drive: drive_idx as u8,
            len: bytes.len() as u16,
            path: path_buf,
            node: node.unwrap_or(VfsNode { inode: 0, mode: 0, size: 0 }),
            found: node.is_some(),
            generation: gen,
            tick,
            expires: tick.wrapping_add(self.ttl),
            valid: true,
        };
    }
}

pub static PATH_CACHE: spin::Mutex<PathCacheState> = spin::Mutex::new(PathCacheState::new());

/// Lookup cache, kept outside the namespace lock (#83 phase 4c).
struct LookupCacheState {
    entries: [LookupEntry; LOOKUP_CACHE_CAPACITY],
    generations: [u32; 26],
    clock: u32,
    limit: usize,
    hits: u64,
    misses: u64,
}

impl LookupCacheState {
    const fn new() -> Self {
        Self {
            entries: [EMPTY_LOOKUP; LOOKUP_CACHE_CAPACITY],
            generations: [0; 26],
            clock: 0,
            limit: LOOKUP_CACHE_CAPACITY,
            hits: 0,
            misses: 0,
        }
    }

    fn next_tick(&mut self) -> u32 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn invalidate_drive(&mut self, drive_idx: usize) {
        if let Some(gen) = self.generations.get_mut(drive_idx) {
            *gen = gen.wrapping_add(1);
        }
    }

    fn invalidate_all(&mut self) {
        for gen in &mut self.generations {
            *gen = gen.wrapping_add(1);
        }
    }

    fn invalidate_inode(&mut self, drive_idx: usize, inode: u32) {
        let gen = match self.generations.get(drive_idx) {
            Some(g) => *g,
            None => return,
        };
        for e in self.entries.iter_mut().take(self.limit) {
            if e.valid
                && e.generation == gen
                && e.drive as usize == drive_idx
                && e.node.inode == inode
            {
                e.valid = false;
            }
        }
    }

    fn entry_matches(e: &LookupEntry, drive_idx: usize, parent: u32, name: &[u8], gen: u32) -> bool {
        e.valid
            && e.generation == gen
            && e.drive as usize == drive_idx
            && e.parent == parent
            && e.name_len as usize == name.len()
            && &e.name[..name.len()] == name
    }

    fn get(&mut self, drive_idx: usize, parent: u32, name: &str) -> Option<VfsNode> {
        if self.limit == 0 {
            return None;
        }
        let bytes = name.as_bytes();
        if bytes.len() > NAME_MAX {
            return None;
        }
        let gen = match self.generations.get(drive_idx) {
            Some(g) => *g,
            None => return None,
        };
        let mut found = None;
        for i in 0..self.limit {
            if Self::entry_matches(&self.entries[i], drive_idx, parent, bytes, gen) {
                found = Some((i, self.entries[i].node));
                break;
            }
        }
        if let Some((i, node)) = found {
            self.hits += 1;
            let tick = self.next_tick();
            self.entries[i].tick = tick;
            return Some(node);
        }
        self.misses += 1;
        None
    }

    fn put(&mut self, drive_idx: usize, parent: u32, name: &str, node: VfsNode) {
        if self.limit == 0 {
            return;
        }
        let bytes = name.as_bytes();
        if bytes.len() > NAME_MAX {
            return;
        }
        let gen = match self.generations.get(drive_idx) {
            Some(g) => *g,
            None => return,
        };
        let mut existing = None;
        let mut invalid = None;
        let mut lru_idx = 0usize;
        let mut lru_tick = u32::MAX;
        for (i, e) in self.entries.iter().take(self.limit).enumerate() {
            if !e.valid || e.generation != gen {
                if invalid.is_none() {
                    invalid = Some(i);
                }
                continue;
            }
            if Self::entry_matches(e, drive_idx, parent, bytes, gen) {
                existing = Some(i);
                break;
            }
            if e.tick < lru_tick {
                lru_tick = e.tick;
                lru_idx = i;
            }
        }
        let idx = existing.or(invalid).unwrap_or(lru_idx);
        let mut name_buf = [0u8; NAME_MAX];
        name_buf[..bytes.len()].copy_from_slice(bytes);
        let tick = self.next_tick();
        self.entries[idx] = LookupEntry {
            drive: drive_idx as u8,
            parent,
            name_len: bytes.len() as u8,
            name: name_buf,
            node,
            generation: gen,
            tick,
            valid: true,
        };
    }
}

pub static LOOKUP_CACHE: spin::Mutex<LookupCacheState> =
    spin::Mutex::new(LookupCacheState::new());

/// Phased-lookup retries (kept outside the namespace lock).
pub static PHASED_RETRIES: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

/// One mounted drive. The filesystem object is owned by a spin mutex so a
/// caller can clone the `Arc` under `VFS` and operate on the drive without the
/// global VFS lock (#83 phase 1). The per-drive cache/inode locks land in the
/// later phases described in `docs/investigation/vfs-per-drive-83-design.md`.
const INODE_LOCK_STRIPES: usize = 64;

/// Striped inode locks: inodes with the same stripe share a lock, so the
/// table stays bounded while independent inodes (and all reads of one inode)
/// do not serialize on each other.
struct InodeLocks {
    stripes: [spin::RwLock<()>; INODE_LOCK_STRIPES],
}

impl InodeLocks {
    const fn new() -> Self {
        Self { stripes: [const { spin::RwLock::new(()) }; INODE_LOCK_STRIPES] }
    }
}

pub struct InodeReadGuard<'a> {
    _guard: spin::RwLockReadGuard<'a, ()>,
    _order: crate::lock_order::Guard,
}

pub struct InodeWriteGuard<'a> {
    _guard: spin::RwLockWriteGuard<'a, ()>,
    _order: crate::lock_order::Guard,
}

pub struct DriveHandle {
    fs: spin::RwLock<Box<dyn FileSystem>>,
    inodes: InodeLocks,
    retired: core::sync::atomic::AtomicBool,
}

impl DriveHandle {
    pub fn new(fs: Box<dyn FileSystem>) -> Self {
        Self {
            fs: spin::RwLock::new(fs),
            inodes: InodeLocks::new(),
            retired: core::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Mark the handle as no longer published by the namespace. The caller
    /// must hold the drive write lock so no in-flight mutation can race the
    /// retirement.
    pub fn retire(&self) {
        self.retired.store(true, core::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_retired(&self) -> bool {
        self.retired.load(core::sync::atomic::Ordering::SeqCst)
    }

    /// Lock this drive and tag the acquisition in the lock-order graph. The
    /// guard derefs to `dyn FileSystem`, so callers do not depend on `spin`.
    pub fn lock(&self) -> DriveGuard<'_> {
        let preempt = PreemptGuard::new();
        let fs = self.fs.write();
        DriveGuard {
            fs,
            _order: crate::lock_order::Guard::new(crate::lock_order::DRIVE),
            _preempt: preempt,
        }
    }

    /// Shared drive lock: read/stat/xattr-get can run concurrently with other
    /// readers (#83 phase 4).
    pub fn lock_read(&self) -> DriveReadGuard<'_> {
        let preempt = PreemptGuard::new();
        let fs = self.fs.read();
        DriveReadGuard {
            fs,
            _order: crate::lock_order::Guard::new(crate::lock_order::DRIVE),
            _preempt: preempt,
        }
    }

    /// Non-blocking writer probe (concurrency tests).
    pub fn try_lock_write(&self) -> bool {
        self.fs.try_write().is_some()
    }

    /// Shared lock for one inode: concurrent reads of the same file are
    /// allowed, a writer excludes them (#83 phase 3).
    pub fn inode_read(&self, inode: u32) -> InodeReadGuard<'_> {
        let stripe = &self.inodes.stripes[inode as usize % INODE_LOCK_STRIPES];
        InodeReadGuard {
            _order: crate::lock_order::Guard::new(crate::lock_order::INODE),
            _guard: stripe.read(),
        }
    }

    /// Exclusive lock for one inode.
    pub fn inode_write(&self, inode: u32) -> InodeWriteGuard<'_> {
        let stripe = &self.inodes.stripes[inode as usize % INODE_LOCK_STRIPES];
        InodeWriteGuard {
            _order: crate::lock_order::Guard::new(crate::lock_order::INODE),
            _guard: stripe.write(),
        }
    }

    /// Non-blocking writer probe (used by the concurrency tests).
    pub fn inode_try_write(&self, inode: u32) -> bool {
        let stripe = &self.inodes.stripes[inode as usize % INODE_LOCK_STRIPES];
        stripe.try_write().is_some()
    }
}

struct PreemptGuard;

impl PreemptGuard {
    fn new() -> Self {
        crate::scheduler::preempt_disable();
        Self
    }
}

impl Drop for PreemptGuard {
    fn drop(&mut self) {
        crate::scheduler::preempt_enable();
    }
}

/// A write-locked drive. Fields drop in declaration order: release the
/// filesystem lock, then the order tag, then re-enable preemption.
pub struct DriveGuard<'a> {
    fs: spin::RwLockWriteGuard<'a, Box<dyn FileSystem>>,
    _order: crate::lock_order::Guard,
    _preempt: PreemptGuard,
}

/// A read-locked drive for the shared read path.
pub struct DriveReadGuard<'a> {
    fs: spin::RwLockReadGuard<'a, Box<dyn FileSystem>>,
    _order: crate::lock_order::Guard,
    _preempt: PreemptGuard,
}

impl Deref for DriveReadGuard<'_> {
    type Target = dyn FileSystem;
    fn deref(&self) -> &Self::Target {
        &**self.fs
    }
}

impl Deref for DriveGuard<'_> {
    type Target = dyn FileSystem;
    fn deref(&self) -> &Self::Target {
        &**self.fs
    }
}

impl DerefMut for DriveGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut **self.fs
    }
}

pub struct Vfs {
    pub drives: [Option<Arc<DriveHandle>>; 26],
    mounts: [Option<Mount>; MAX_SUBDIR_MOUNTS],
    mount_count: usize,
    /// Drive aliases (subst): source letter -> physical target drive (#77).
    aliases: [Option<u8>; 26],
    /// Per-drive mount generation. File/dir Ob handles capture it so a handle
    /// that survives unmount/remount cannot address the new volume (#1105).
    mount_ids: [u32; 26],
}

impl Vfs {
    fn find_mount(mounts: &[Option<Mount>], mount_count: usize, drive_idx: usize, inode: u32) -> Option<usize> {
        for m in mounts.iter().take(mount_count).flatten() {
            if m.parent_drive == drive_idx && m.parent_inode == inode {
                return Some(m.mounted_drive);
            }
        }
        None
    }

    /// Fresh VFS with isolated cache state. Test-only: with the caches moved
    /// out of the namespace lock (#83 phase 4c) local test instances would
    /// otherwise share limits/stats with the kernel instance.
    pub fn new_test() -> Self {
        *PATH_CACHE.lock() = PathCacheState::new();
        *LOOKUP_CACHE.lock() = LookupCacheState::new();
        Self::new()
    }

    pub const fn new() -> Self {
        const NONE_DRIVE: Option<Arc<DriveHandle>> = None;
        const NONE_MOUNT: Option<Mount> = None;
        Vfs {
            drives: [NONE_DRIVE; 26],
            mounts: [NONE_MOUNT; MAX_SUBDIR_MOUNTS],
            mount_count: 0,
            aliases: [None; 26],
            mount_ids: [0; 26],
        }
    }

    /// Borrow the drive handle without locking the filesystem.
    pub fn drive_handle(&self, idx: usize) -> Option<&Arc<DriveHandle>> {
        self.drives.get(idx)?.as_ref()
    }

    /// Lock one drive's filesystem. The caller must already hold `VFS` (the
    /// canonical order is `VFS -> DRIVE`).
    pub fn drive_guard(&self, idx: usize) -> Option<DriveGuard<'_>> {
        let handle = self.drive_handle(idx)?;
        if handle.is_retired() { return None; }
        Some(handle.lock())
    }

    pub fn drive_read_guard(&self, idx: usize) -> Option<DriveReadGuard<'_>> {
        let handle = self.drive_handle(idx)?;
        if handle.is_retired() { return None; }
        Some(handle.lock_read())
    }

    // ── Path cache (#85, separate lock since #83 phase 4c) ─────────

    pub fn path_cache_limit(&self) -> usize {
        PATH_CACHE.lock().limit
    }

    pub fn set_path_cache_limit(&mut self, max: usize) {
        let mut cache = PATH_CACHE.lock();
        let max = max.min(PATH_CACHE_CAPACITY);
        if max != cache.limit {
            cache.limit = max;
            cache.invalidate();
        }
    }

    pub fn set_path_cache_ttl(&mut self, ticks: u32) {
        let mut cache = PATH_CACHE.lock();
        cache.ttl = ticks;
        cache.invalidate();
    }

    pub fn path_cache_ttl(&self) -> u32 {
        PATH_CACHE.lock().ttl
    }

    pub fn path_cache_stats(&self) -> (u64, u64) {
        let cache = PATH_CACHE.lock();
        (cache.hits, cache.misses)
    }

    pub fn reset_path_cache_stats(&mut self) {
        let mut cache = PATH_CACHE.lock();
        cache.hits = 0;
        cache.misses = 0;
    }

    /// Drop every cached path after a namespace change.
    pub fn invalidate_path_cache(&mut self) {
        PATH_CACHE.lock().invalidate();
    }

    /// Current namespace generation (mount/unmount/alias/cache invalidations).
    pub fn namespace_generation(&self) -> u32 {
        PATH_CACHE.lock().generation
    }

    /// Number of phased lookups restarted because the namespace changed while
    /// the drive was walked outside the VFS lock (#83 phase 2).
    pub fn phased_retries(&self) -> u32 {
        PHASED_RETRIES.load(core::sync::atomic::Ordering::Relaxed)
    }

    fn note_phased_retry(&mut self) {
        PHASED_RETRIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }

    /// Copy the drive handles, aliases and subdirectory mounts so a phased
    /// lookup can walk a consistent namespace without holding `VFS`.
    fn namespace_snapshot(&self) -> NamespaceSnapshot {
        let mut handles: [Option<Arc<DriveHandle>>; 26] = [const { None }; 26];
        let mut physical = [u8::MAX; 26];
        for i in 0..26 {
            handles[i] = self.drives[i].clone();
            if let Some(p) = self.physical_drive(i) {
                physical[i] = p as u8;
            }
        }
        let mut mounts = [(0u8, 0u32, 0u8); MAX_SUBDIR_MOUNTS];
        let mut mount_count = 0usize;
        for i in 0..self.mount_count {
            if let Some(m) = self.mounts[i] {
                mounts[mount_count] =
                    (m.parent_drive as u8, m.parent_inode, m.mounted_drive as u8);
                mount_count += 1;
            }
        }
        NamespaceSnapshot {
            generation: PATH_CACHE.lock().generation,
            handles,
            physical,
            mounts,
            mount_count,
        }
    }

    fn invalidate_path_inode(&mut self, drive_idx: usize, inode: u32) {
        PATH_CACHE.lock().invalidate_inode(drive_idx, inode);
    }

    fn path_cache_get(&mut self, path: &str) -> Option<PathCacheHit> {
        PATH_CACHE.lock().get(path)
    }

    fn path_cache_put(&mut self, drive_idx: usize, path: &str, node: Option<VfsNode>) {
        PATH_CACHE.lock().put(drive_idx, path, node);
    }

    // ── Lookup cache (#84, separate lock since #83 phase 4c) ───────

    /// Maximum number of cache entries (0 disables the cache).
    pub fn lookup_cache_limit(&self) -> usize {
        LOOKUP_CACHE.lock().limit
    }

    /// Resize the cache. Any change drops all entries so a smaller limit can
    /// never leave stale hits behind.
    pub fn set_lookup_cache_limit(&mut self, max: usize) {
        let mut cache = LOOKUP_CACHE.lock();
        let max = max.min(LOOKUP_CACHE_CAPACITY);
        if max != cache.limit {
            cache.limit = max;
            cache.invalidate_all();
        }
    }

    /// `(hits, misses)` since boot (or the last reset).
    pub fn lookup_cache_stats(&self) -> (u64, u64) {
        let cache = LOOKUP_CACHE.lock();
        (cache.hits, cache.misses)
    }

    pub fn reset_lookup_cache_stats(&mut self) {
        let mut cache = LOOKUP_CACHE.lock();
        cache.hits = 0;
        cache.misses = 0;
    }

    /// Drop every cached lookup for one drive (mount/unmount, rename, ...).
    pub fn invalidate_lookup_drive(&mut self, drive_idx: usize) {
        LOOKUP_CACHE.lock().invalidate_drive(drive_idx);
    }

    fn invalidate_all_lookup(&mut self) {
        LOOKUP_CACHE.lock().invalidate_all();
    }

    fn lookup_cache_get(&mut self, drive_idx: usize, parent: u32, name: &str) -> Option<VfsNode> {
        LOOKUP_CACHE.lock().get(drive_idx, parent, name)
    }

    fn lookup_cache_put(&mut self, drive_idx: usize, parent: u32, name: &str, node: VfsNode) {
        LOOKUP_CACHE.lock().put(drive_idx, parent, name, node);
    }

    /// Physical drive behind `idx`: a subst alias points at a mounted drive.
    /// Returns `None` for a dangling alias (target unmounted).
    pub(crate) fn physical_drive(&self, idx: usize) -> Option<usize> {
        match self.aliases.get(idx).copied().flatten() {
            Some(target) => {
                let target = target as usize;
                if target < self.drives.len() && self.drives[target].is_some() {
                    Some(target)
                } else {
                    None
                }
            }
            None => Some(idx),
        }
    }

    /// Create/update a subst alias `letter -> target` (#77).
    ///
    /// The source letter must be free (no mounted filesystem) and the target
    /// must be a mounted drive, which becomes its physical drive. Aliases are
    /// one hop: pointing at another alias resolves to its physical drive.
    pub fn alias_drive(&mut self, letter: char, target: char) -> Result<(), VfsError> {
        let idx = Self::drive_index(letter).ok_or(VfsError::InvalidPath)?;
        let target_idx = Self::drive_index(target).ok_or(VfsError::InvalidPath)?;
        if idx == target_idx {
            return Err(VfsError::InvalidPath);
        }
        if self.drives[idx].is_some() {
            return Err(VfsError::AlreadyMounted);
        }
        let physical = self.physical_drive(target_idx).ok_or(VfsError::NotFound)?;
        if self.drives[physical].is_none() {
            return Err(VfsError::NotFound);
        }
        self.aliases[idx] = Some(physical as u8);
        self.invalidate_lookup_drive(idx);
        self.invalidate_lookup_drive(physical);
        self.invalidate_path_cache();
        Ok(())
    }

    /// Remove a subst alias. Returns `NotFound` when the letter has none.
    pub fn remove_drive_alias(&mut self, letter: char) -> Result<(), VfsError> {
        let idx = Self::drive_index(letter).ok_or(VfsError::InvalidPath)?;
        if self.aliases[idx].take().is_none() {
            return Err(VfsError::NotFound);
        }
        self.invalidate_lookup_drive(idx);
        self.invalidate_path_cache();
        Ok(())
    }

    /// Move a mounted filesystem from one drive index to another without
    /// dropping it (used by `assign`). Both indices are physical letters.
    pub fn move_mount(&mut self, from: usize, to: usize) -> Result<(), VfsError> {
        if from == to {
            return Ok(());
        }
        if from >= self.drives.len() || to >= self.drives.len() {
            return Err(VfsError::InvalidPath);
        }
        if self.drives[from].is_none() {
            return Err(VfsError::NotFound);
        }
        if self.drives[to].is_some() || self.aliases[to].is_some() {
            return Err(VfsError::AlreadyMounted);
        }
        let fs = self.drives[from].take();
        self.drives[to] = fs;
        self.aliases[to] = None;
        self.invalidate_lookup_drive(from);
        self.invalidate_lookup_drive(to);
        self.invalidate_path_cache();
        Ok(())
    }

    /// Target letter of a subst alias, if any.
    pub fn drive_alias(&self, letter: char) -> Option<char> {
        let idx = Self::drive_index(letter)?;
        let target = self.aliases[idx]? as usize;
        Some((b'A' + target as u8) as char)
    }

    /// Drop entries for one inode (a write changes its cached size).
    fn invalidate_lookup_inode(&mut self, drive_idx: usize, inode: u32) {
        LOOKUP_CACHE.lock().invalidate_inode(drive_idx, inode);
    }

    pub fn drive_index(letter: char) -> Option<usize> {
        let l = letter.to_ascii_uppercase();
        if l.is_ascii_uppercase() {
            Some((l as u8 - b'A') as usize)
        } else {
            None
        }
    }

    /// Current mount generation for `idx`; 0 when the drive was never mounted.
    pub fn mount_id(&self, idx: usize) -> u32 {
        self.mount_ids.get(idx).copied().unwrap_or(0)
    }

    pub fn mount(&mut self, letter: char, fs: Box<dyn FileSystem>) -> Result<(), VfsError> {
        let idx = Self::drive_index(letter).ok_or(VfsError::InvalidPath)?;
        self.mount_ids[idx] = self.mount_ids[idx].wrapping_add(1);
        self.drives[idx] = Some(Arc::new(DriveHandle::new(fs)));
        self.aliases[idx] = None;
        self.invalidate_lookup_drive(idx);
        self.invalidate_path_cache();
        Ok(())
    }

    /// Unpublish a drive. Returns the removed handle so the caller can drop
    /// it (and release its block-device reference) outside the VFS lock.
    pub fn unmount(&mut self, letter: char) -> Result<Option<alloc::sync::Arc<DriveHandle>>, VfsError> {
        let idx = Self::drive_index(letter).ok_or(VfsError::InvalidPath)?;
        if let Some(handle) = self.drives[idx].as_ref() {
            // Wait for any in-flight reader/writer, then mark it retired so a
            // snapshot/guard that already owns the Arc cannot mutate it after
            // the namespace removal.
            let _guard = handle.lock();
            handle.retire();
        }
        // Invalidate handles opened against this mount even if the letter is
        // immediately reused by another volume (#1105).
        self.mount_ids[idx] = self.mount_ids[idx].wrapping_add(1);
        let removed = self.drives[idx].take();
        self.invalidate_lookup_drive(idx);
        self.invalidate_path_cache();
        // Drop aliases that pointed at the unmounted drive.
        let mut dangling = [false; 26];
        for (i, alias) in self.aliases.iter().enumerate() {
            if *alias == Some(idx as u8) {
                dangling[i] = true;
            }
        }
        for (i, is_dangling) in dangling.iter().enumerate() {
            if *is_dangling {
                self.aliases[i] = None;
                self.invalidate_lookup_drive(i);
            }
        }
        let mut kept = 0;
        for i in 0..self.mount_count {
            if let Some(ref m) = self.mounts[i] {
                if m.mounted_drive == idx || m.parent_drive == idx {
                    continue;
                }
                self.mounts[kept] = self.mounts[i];
                kept += 1;
            }
        }
        self.mount_count = kept;
        Ok(removed)
    }

    /// Resolve `components` from `(drive_idx, inode)`.
    ///
    /// Also returns the [`VfsNode`] produced by the last real `lookup`, when
    /// the final component was one. `resolve_path` uses it instead of
    /// re-querying `stat(inode)`, which cannot tell an empty FAT32 file
    /// (start cluster 0) from the root directory (#1067).
    fn walk_components(&mut self, mut drive_idx: usize, mut inode: u32, components: &[&str]) -> Result<(usize, u32, Option<VfsNode>), VfsError> {
        drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        // Fixed-size stack: path resolution must not allocate under the VFS
        // lock. Depth is bounded by MAX_PATH_COMPONENTS (+1 root, +1 per mount
        // crossing); we check before every push.
        let mut stack: [(usize, u32); MAX_PATH_COMPONENTS + 2] = [(0, 0); MAX_PATH_COMPONENTS + 2];
        let mut depth = 0usize;
        let mut last: Option<VfsNode> = None;

        if let Some(mounted) = Self::find_mount(&self.mounts, self.mount_count, drive_idx, inode) {
            drive_idx = mounted;
        }
        stack[depth] = (drive_idx, inode);
        depth += 1;

        for &comp in components {
            match comp {
                "" | "." => continue,
                ".." => {
                    if depth > 1 {
                        depth -= 1;
                        let (d, i) = stack[depth - 1];
                        drive_idx = d;
                        inode = i;
                    }
                    last = None;
                    continue;
                }
                _ => {}
            }

            let node = match self.lookup_cache_get(drive_idx, inode, comp) {
                Some(node) => node,
                None => {
                    let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
                    let node = fs.lookup(inode, comp)?;
                    drop(fs);
                    self.lookup_cache_put(drive_idx, inode, comp, node);
                    node
                }
            };
            last = Some(node);
            inode = node.inode;
            if depth >= stack.len() { return Err(VfsError::InvalidPath); }
            stack[depth] = (drive_idx, inode);
            depth += 1;

            if let Some(mounted) = Self::find_mount(&self.mounts, self.mount_count, drive_idx, inode) {
                drive_idx = mounted;
                inode = 0;
                // The result is the mounted root, not the lookup node.
                last = None;
                if depth >= stack.len() { return Err(VfsError::InvalidPath); }
                stack[depth] = (drive_idx, inode);
                depth += 1;
            }
        }

        Ok((drive_idx, inode, last))
    }

    /// Resolve `path`, trying the canonical spelling of a legacy (#398) path
    /// first. A miss on the canonical path falls back to the literal one, so an
    /// image with the new tree and call sites still using the old spelling both
    /// work during the migration.
    pub fn resolve_path(&mut self, path: &str) -> Result<(usize, VfsNode), VfsError> {
        if let Some(canonical) = crate::paths::canonicalize(path) {
            if let Ok(node) = self.resolve_path_exact(&canonical) {
                return Ok(node);
            }
        }
        self.resolve_path_exact(path)
    }

    fn resolve_path_exact(&mut self, path: &str) -> Result<(usize, VfsNode), VfsError> {
        match self.path_cache_get(path) {
            Some(PathCacheHit::Found(drive, node)) => return Ok((drive, node)),
            Some(PathCacheHit::NotFound) => return Err(VfsError::NotFound),
            None => {}
        }
        match self.resolve_path_uncached(path) {
            Ok((drive, node)) => {
                self.path_cache_put(drive, path, Some(node));
                Ok((drive, node))
            }
            Err(VfsError::NotFound) => {
                self.path_cache_put(0, path, None);
                Err(VfsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    fn resolve_path_uncached(&mut self, path: &str) -> Result<(usize, VfsNode), VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (components, n) = split_components(rest)?;

        let (drive_idx, inode, node) = self.walk_components(drive_idx, 0, &components[..n])?;

        // Prefer the node from the final lookup: `stat(inode)` alone cannot
        // distinguish an empty file (inode 0) from the root directory.
        let resolved = if let Some(node) = node {
            if node.inode == inode {
                node
            } else {
                let fs = self.drive_read_guard(drive_idx).ok_or(VfsError::NotFound)?;
                fs.stat(inode)?
            }
        } else {
            let fs = self.drive_read_guard(drive_idx).ok_or(VfsError::NotFound)?;
            fs.stat(inode)?
        };
        Ok((drive_idx, resolved))
    }

    pub fn split_drive(path: &str) -> Result<(char, &str), VfsError> {
        if path.len() >= 2 && path.as_bytes()[1] == b':' {
            let drive = path.as_bytes()[0] as char;
            Ok((drive, &path[2..]))
        } else {
            Err(VfsError::InvalidPath)
        }
    }

    pub fn read(&mut self, drive_idx: usize, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let fs = self.drive_read_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.read(inode, offset, buf)
    }

    pub fn stat(&mut self, drive_idx: usize, inode: u32) -> Result<VfsNode, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let fs = self.drive_read_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.stat(inode)
    }

    pub fn security_id(&mut self, drive_idx: usize, inode: u32) -> u32 {
        let Some(drive_idx) = self.physical_drive(drive_idx) else { return 0; };
        match self.drive_guard(drive_idx) {
            Some(mut fs) => fs.security_id(inode),
            None => 0,
        }
    }

    pub fn security_bytes(&mut self, drive_idx: usize, inode: u32) -> Option<alloc::vec::Vec<u8>> {
        let drive_idx = self.physical_drive(drive_idx)?;
        let mut fs = self.drive_guard(drive_idx)?;
        fs.security_bytes(inode)
    }

    pub fn get_xattr(&mut self, drive_idx: usize, inode: u32, name: &str, buf: &mut [u8]) -> Result<usize, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let fs = self.drive_read_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.get_xattr(inode, name, buf)
    }

    pub fn list_xattr(&mut self, drive_idx: usize, inode: u32, buf: &mut [u8]) -> Result<usize, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let fs = self.drive_read_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.list_xattr(inode, buf)
    }

    pub fn set_xattr(&mut self, drive_idx: usize, inode: u32, name: &str, value: &[u8]) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.set_xattr(inode, name, value)
    }

    pub fn remove_xattr(&mut self, drive_idx: usize, inode: u32, name: &str) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.remove_xattr(inode, name)
    }

    pub fn set_security_bytes(
        &mut self,
        drive_idx: usize,
        inode: u32,
        bytes: &[u8],
    ) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.set_security_bytes(inode, bytes)
    }

    pub fn write(&mut self, drive_idx: usize, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.write(inode, offset, buf);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_inode(drive_idx, inode);
            self.invalidate_path_inode(drive_idx, inode);
        }
        result
    }

    /// Commit a file's dirty data to the device (NT `FlushFileBuffers`).
    pub fn sync(&mut self, drive_idx: usize, inode: u32) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.flush(inode)
    }

    pub fn readdir(&mut self, drive_idx: usize, inode: u32, index: usize) -> Result<Option<DirEntry>, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.readdir(inode, index)
    }

    pub fn volume_label(&mut self, drive: char) -> Result<String, VfsError> {
        let idx = Self::drive_index(drive).ok_or(VfsError::InvalidPath)?;
        let idx = self.physical_drive(idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(idx).ok_or(VfsError::NotFound)?;
        fs.volume_label()
    }

    pub fn set_volume_label(&mut self, drive: char, label: &str) -> Result<(), VfsError> {
        let idx = Self::drive_index(drive).ok_or(VfsError::InvalidPath)?;
        let idx = self.physical_drive(idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(idx).ok_or(VfsError::NotFound)?;
        fs.set_volume_label(label)
    }

    pub fn mount_at_path(&mut self, path: &str, mounted_drive: char) -> Result<(), VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;
        let mounted_idx = Self::drive_index(mounted_drive).ok_or(VfsError::InvalidPath)?;

        let (components, n) = split_components(rest)?;

        let (resolved_drive, resolved_inode, _) = self.walk_components(drive_idx, 0, &components[..n])?;

        {
            let mut fs = self.drive_guard(resolved_drive).ok_or(VfsError::NotFound)?;
            let node = fs.stat(resolved_inode)?;
            if node.mode & MODE_DIR == 0 {
                return Err(VfsError::NotADirectory);
            }
        }

        if self.drives[mounted_idx].is_none() {
            return Err(VfsError::NotFound);
        }

        for i in 0..self.mount_count {
            if let Some(ref m) = self.mounts[i] {
                if m.parent_drive == resolved_drive && m.parent_inode == resolved_inode {
                    return Err(VfsError::AlreadyMounted);
                }
            }
        }

        if self.mount_count >= MAX_SUBDIR_MOUNTS {
            return Err(VfsError::MountTableFull);
        }

        self.mounts[self.mount_count] = Some(Mount {
            parent_drive: resolved_drive,
            parent_inode: resolved_inode,
            mounted_drive: mounted_idx,
        });
        self.mount_count += 1;
        self.invalidate_all_lookup();
        self.invalidate_path_cache();
        Ok(())
    }

    pub fn unmount_path(&mut self, path: &str) -> Result<(), VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (components, n) = split_components(rest)?;

        let (resolved_drive, resolved_inode, _) = self.walk_components(drive_idx, 0, &components[..n])?;

        for i in 0..self.mount_count {
            if let Some(ref m) = self.mounts[i] {
                if m.parent_drive == resolved_drive && m.parent_inode == resolved_inode {
                    self.mounts[i] = None;
                    for j in i + 1..self.mount_count {
                        self.mounts[j - 1] = self.mounts[j];
                    }
                    self.mount_count -= 1;
                    self.invalidate_all_lookup();
                    self.invalidate_path_cache();
                    return Ok(());
                }
            }
        }
        Err(VfsError::NotMounted)
    }

    fn split_parent_leaf(rest: &str) -> (&str, &str) {
        match rest.rfind(['\\', '/']) {
            Some(idx) => (&rest[..idx], &rest[idx + 1..]),
            None => ("", rest),
        }
    }

    /// Reject a single path component that does not fit a directory entry.
    /// Never truncate: the B-tree key and the serialized name must match.
    fn validate_name(name: &str) -> Result<(), VfsError> {
        if name.len() > NAME_MAX {
            return Err(VfsError::NameTooLong);
        }
        Ok(())
    }

    pub fn mkdir(&mut self, path: &str) -> Result<VfsNode, VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (parent_path, leaf) = Self::split_parent_leaf(rest);
        Self::validate_name(leaf)?;

        let (parent_components, n) = split_components(parent_path)?;

        let (drive_idx, parent_inode, _) = self.walk_components(drive_idx, 0, &parent_components[..n])?;

        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.mkdir(parent_inode, leaf);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
            crate::fs::notify::created(path);
            crate::fs::notify::dir_changed(path);
        }
        result
    }

    pub fn create(&mut self, path: &str) -> Result<VfsNode, VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (parent_path, leaf) = Self::split_parent_leaf(rest);
        Self::validate_name(leaf)?;

        let (parent_components, n) = split_components(parent_path)?;

        let (drive_idx, parent_inode, _) = self.walk_components(drive_idx, 0, &parent_components[..n])?;

        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.create(parent_inode, leaf);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
            crate::fs::notify::created(path);
        }
        result
    }

    pub fn remove_file(&mut self, path: &str) -> Result<(), VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (parent_path, leaf) = Self::split_parent_leaf(rest);

        let (parent_components, n) = split_components(parent_path)?;

        let (drive_idx, parent_inode, _) = self.walk_components(drive_idx, 0, &parent_components[..n])?;

        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.remove_file(parent_inode, leaf);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
            crate::fs::notify::deleted(path);
        }
        result
    }

    pub fn remove_dir(&mut self, path: &str) -> Result<(), VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (parent_path, leaf) = Self::split_parent_leaf(rest);

        let (parent_components, n) = split_components(parent_path)?;

        let (drive_idx, parent_inode, _) = self.walk_components(drive_idx, 0, &parent_components[..n])?;

        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.remove_dir(parent_inode, leaf);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
            crate::fs::notify::deleted(path);
        }
        result
    }

    pub fn rename(&mut self, path: &str, new_name: &str) -> Result<(), VfsError> {
        let (drive_letter, rest) = Self::split_drive(path)?;
        let drive_idx = Self::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;

        let (parent_path, leaf) = Self::split_parent_leaf(rest);

        // Extract just the leaf name from new_name (user may pass full path)
        // and validate it before resolving anything: an oversized name must
        // report NameTooLong, not NoEnt or IOError (#759).
        let new_leaf = new_name.rsplit(['\\', '/']).next().unwrap_or(new_name);
        Self::validate_name(new_leaf)?;

        let (parent_components, n) = split_components(parent_path)?;

        let (drive_idx, parent_inode, _) = self.walk_components(drive_idx, 0, &parent_components[..n])?;

        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.rename(parent_inode, leaf, new_leaf);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
            let parent_len = path.rfind(['\\', '/']).map(|i| i + 1).unwrap_or(0);
            let new_path = alloc::format!("{}{}", &path[..parent_len], new_leaf);
            crate::fs::notify::renamed(path, &new_path);
        }
        result
    }

    pub fn snapshot_create(&mut self, drive_idx: usize) -> Result<u64, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.snapshot_create()
    }

    pub fn snapshot_restore(&mut self, drive_idx: usize, id: u64) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.snapshot_restore(id);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
        }
        result
    }

    pub fn snapshot_list(&mut self, drive_idx: usize, buf: &mut [u8]) -> Result<usize, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.snapshot_list(buf)
    }

    pub fn snapshot_delete(&mut self, drive_idx: usize, id: u64) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.snapshot_delete(id)
    }

    pub fn snapshot_extract(&mut self, drive_idx: usize, id: u64, src: &str, dst: &str) -> Result<u64, VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        let result = fs.snapshot_extract(id, src, dst);
        drop(fs);
        if result.is_ok() {
            self.invalidate_lookup_drive(drive_idx);
            self.invalidate_path_cache();
        }
        result
    }

    pub fn snapshot_purge(&mut self, drive_idx: usize) -> Result<(), VfsError> {
        let drive_idx = self.physical_drive(drive_idx).ok_or(VfsError::NotFound)?;
        let mut fs = self.drive_guard(drive_idx).ok_or(VfsError::NotFound)?;
        fs.snapshot_purge()
    }
}

// ── Phased lookup (#83 phase 2) ────────────────────────────────────

fn find_mount_snap(snap: &NamespaceSnapshot, drive: usize, inode: u32) -> Option<usize> {
    for i in 0..snap.mount_count {
        let (parent_drive, parent_inode, mounted) = snap.mounts[i];
        if parent_drive as usize == drive && parent_inode == inode {
            return Some(mounted as usize);
        }
    }
    None
}

fn walk_components_phased(
    snap: &NamespaceSnapshot,
    mut drive_idx: usize,
    mut inode: u32,
    components: &[&str],
) -> Result<(usize, u32, Option<VfsNode>), VfsError> {
    let mut stack: [(usize, u32); MAX_PATH_COMPONENTS + 2] =
        [(0, 0); MAX_PATH_COMPONENTS + 2];
    let mut depth = 0usize;
    let mut last: Option<VfsNode> = None;

    if let Some(mounted) = find_mount_snap(snap, drive_idx, inode) {
        drive_idx = mounted;
    }
    stack[depth] = (drive_idx, inode);
    depth += 1;

    for &comp in components {
        match comp {
            "" | "." => continue,
            ".." => {
                if depth > 1 {
                    depth -= 1;
                    let (d, i) = stack[depth - 1];
                    drive_idx = d;
                    inode = i;
                }
                last = None;
                continue;
            }
            _ => {}
        }

        let cached = { LOOKUP_CACHE.lock().get(drive_idx, inode, comp) };
        let node = match cached {
            Some(node) => node,
            None => {
                let handle = snap
                    .handles
                    .get(drive_idx)
                    .and_then(|h| h.as_ref())
                    .ok_or(VfsError::NotFound)?;
                let mut fs = handle.lock();
                let node = fs.lookup(inode, comp)?;
                drop(fs);
                // Do not publish a result produced by a drive that was
                // unmounted/remounted while the lookup was in flight (#1109).
                if PATH_CACHE.lock().generation == snap.generation {
                    LOOKUP_CACHE.lock().put(drive_idx, inode, comp, node);
                }
                node
            }
        };
        last = Some(node);
        inode = node.inode;
        if depth >= stack.len() {
            return Err(VfsError::InvalidPath);
        }
        stack[depth] = (drive_idx, inode);
        depth += 1;

        if let Some(mounted) = find_mount_snap(snap, drive_idx, inode) {
            drive_idx = mounted;
            inode = 0;
            last = None;
            if depth >= stack.len() {
                return Err(VfsError::InvalidPath);
            }
            stack[depth] = (drive_idx, inode);
            depth += 1;
        }
    }

    Ok((drive_idx, inode, last))
}

fn walk_path_phased(
    snap: &NamespaceSnapshot,
    path: &str,
) -> Result<(usize, VfsNode), VfsError> {
    let (drive_letter, rest) = Vfs::split_drive(path)?;
    let letter_idx = Vfs::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;
    let drive_idx = snap.physical[letter_idx] as usize;
    if drive_idx >= 26 || snap.handles[drive_idx].is_none() {
        return Err(VfsError::NotFound);
    }

    let (components, n) = split_components(rest)?;
    let (drive_idx, inode, node) =
        walk_components_phased(snap, drive_idx, 0, &components[..n])?;

    let handle = snap
        .handles
        .get(drive_idx)
        .and_then(|h| h.as_ref())
        .ok_or(VfsError::NotFound)?;
    let resolved = if let Some(node) = node {
        if node.inode == inode {
            node
        } else {
            handle.lock_read().stat(inode)?
        }
    } else {
        handle.lock_read().stat(inode)?
    };
    Ok((drive_idx, resolved))
}

fn resolve_path_exact_phased(path: &str) -> Result<(usize, VfsNode), VfsError> {
    let path_hit = { PATH_CACHE.lock().get(path) };
    if let Some(hit) = path_hit {
        match hit {
            PathCacheHit::Found(drive, node) => return Ok((drive, node)),
            PathCacheHit::NotFound => return Err(VfsError::NotFound),
        }
    }

    for _ in 0..2 {
        let snap = crate::globals::with_vfs(|vfs| vfs.namespace_snapshot());
        let result = walk_path_phased(&snap, path);
        phased_race_hook();
        let published = {
            let mut cache = PATH_CACHE.lock();
            if cache.generation != snap.generation {
                PHASED_RETRIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                false
            } else {
                match &result {
                    Ok((drive, node)) => cache.put(*drive, path, Some(*node)),
                    Err(VfsError::NotFound) => cache.put(0, path, None),
                    _ => {}
                }
                true
            }
        };
        if published {
            return result;
        }
    }

    // The namespace changed twice; fall back to the whole-VFS path, which is
    // always consistent.
    crate::globals::with_vfs(|vfs| vfs.resolve_path(path))
}

/// Resolve `path` without holding the global VFS lock while walking the
/// filesystem (#83 phase 2). The namespace is snapshotted, the drive is locked
/// independently and the result is published only if the generation did not
/// change; a concurrent mount/unmount retries and then falls back.
pub fn resolve_path(path: &str) -> Result<(usize, VfsNode), VfsError> {
    if let Some(canonical) = crate::paths::canonicalize(path) {
        if let Ok(node) = resolve_path_exact_phased(&canonical) {
            return Ok(node);
        }
    }
    resolve_path_exact_phased(path)
}

// ── Phased mutation paths (#83 phase 4b) ─────────────────────────

/// Resolve the parent directory of `path` with the phased walk, returning the
/// namespace snapshot, the physical drive, the parent inode and the leaf.
fn phased_parent<'a>(
    path: &'a str,
) -> Result<(NamespaceSnapshot, usize, u32, &'a str), VfsError> {
    let snap = crate::globals::with_vfs(|vfs| vfs.namespace_snapshot());
    let (drive_letter, rest) = Vfs::split_drive(path)?;
    let letter_idx = Vfs::drive_index(drive_letter).ok_or(VfsError::InvalidPath)?;
    let drive_idx = snap.physical[letter_idx] as usize;
    if drive_idx >= 26 || snap.handles[drive_idx].is_none() {
        return Err(VfsError::NotFound);
    }
    let (parent_path, leaf) = Vfs::split_parent_leaf(rest);
    Vfs::validate_name(leaf)?;
    let (components, n) = split_components(parent_path)?;
    let (drive_idx, parent_inode, _) =
        walk_components_phased(&snap, drive_idx, 0, &components[..n])?;
    Ok((snap, drive_idx, parent_inode, leaf))
}

fn phased_check(snap: &NamespaceSnapshot) -> Result<(), VfsError> {
    use core::sync::atomic::Ordering;
    if PHASED_MUTATION_RACE.swap(0, Ordering::SeqCst) == 1 {
        PATH_CACHE.lock().invalidate();
    }
    if PATH_CACHE.lock().generation != snap.generation {
        return Err(VfsError::Busy);
    }
    Ok(())
}

fn phased_invalidate(drive_idx: usize) {
    LOOKUP_CACHE.lock().invalidate_drive(drive_idx);
    PATH_CACHE.lock().invalidate();
}

pub fn mkdir_path(path: &str) -> Result<VfsNode, VfsError> {
    let (snap, drive_idx, parent_inode, leaf) = phased_parent(path)?;
    phased_check(&snap)?;
    let handle = snap.handles[drive_idx].as_ref().ok_or(VfsError::NotFound)?;
    if handle.is_retired() { return Err(VfsError::Busy); }
    let free = crate::globals::try_with_vfs(|_| ()).is_ok();
    let _ = PHASED_MUTATION_PROBE.compare_exchange(
        0,
        if free { 1 } else { 2 },
        core::sync::atomic::Ordering::SeqCst,
        core::sync::atomic::Ordering::SeqCst,
    );
    let result = {
        let mut fs = handle.lock();
        let _inode = handle.inode_write(parent_inode);
        fs.mkdir(parent_inode, leaf)
    };
    if result.is_ok() {
        phased_invalidate(drive_idx);
        crate::fs::notify::created(path);
        crate::fs::notify::dir_changed(path);
    }
    result
}

pub fn create_path(path: &str) -> Result<VfsNode, VfsError> {
    let (snap, drive_idx, parent_inode, leaf) = phased_parent(path)?;
    phased_check(&snap)?;
    let handle = snap.handles[drive_idx].as_ref().ok_or(VfsError::NotFound)?;
    if handle.is_retired() { return Err(VfsError::Busy); }
    let result = {
        let mut fs = handle.lock();
        let _inode = handle.inode_write(parent_inode);
        fs.create(parent_inode, leaf)
    };
    if result.is_ok() {
        phased_invalidate(drive_idx);
        crate::fs::notify::created(path);
    }
    result
}

pub fn remove_file_path(path: &str) -> Result<(), VfsError> {
    let (snap, drive_idx, parent_inode, leaf) = phased_parent(path)?;
    phased_check(&snap)?;
    let handle = snap.handles[drive_idx].as_ref().ok_or(VfsError::NotFound)?;
    if handle.is_retired() { return Err(VfsError::Busy); }
    let result = {
        let mut fs = handle.lock();
        let _inode = handle.inode_write(parent_inode);
        fs.remove_file(parent_inode, leaf)
    };
    if result.is_ok() {
        phased_invalidate(drive_idx);
        crate::fs::notify::deleted(path);
    }
    result
}

pub fn remove_dir_path(path: &str) -> Result<(), VfsError> {
    let (snap, drive_idx, parent_inode, leaf) = phased_parent(path)?;
    phased_check(&snap)?;
    let handle = snap.handles[drive_idx].as_ref().ok_or(VfsError::NotFound)?;
    if handle.is_retired() { return Err(VfsError::Busy); }
    let result = {
        let mut fs = handle.lock();
        let _inode = handle.inode_write(parent_inode);
        fs.remove_dir(parent_inode, leaf)
    };
    if result.is_ok() {
        phased_invalidate(drive_idx);
        crate::fs::notify::deleted(path);
    }
    result
}

pub fn rename_path(path: &str, new_name: &str) -> Result<(), VfsError> {
    let (snap, drive_idx, parent_inode, leaf) = phased_parent(path)?;
    let new_leaf = new_name.rsplit(['\\', '/']).next().unwrap_or(new_name);
    Vfs::validate_name(new_leaf)?;
    let handle = snap.handles[drive_idx].as_ref().ok_or(VfsError::NotFound)?;
    let result = {
        let mut fs = handle.lock();
        let _inode = handle.inode_write(parent_inode);
        fs.rename(parent_inode, leaf, new_leaf)
    };
    if result.is_ok() {
        phased_invalidate(drive_idx);
        let parent_len = path.rfind(['\\', '/']).map(|i| i + 1).unwrap_or(0);
        let new_path = alloc::format!("{}{}", &path[..parent_len], new_leaf);
        crate::fs::notify::renamed(path, &new_path);
    }
    result
}

pub fn sync_inode(drive_idx: usize, inode: u32) -> Result<(), VfsError> {
    let (_, handle) = crate::globals::drive_handle_for(drive_idx)?;
    let mut fs = handle.lock();
    if handle.is_retired() { return Err(VfsError::Busy); }
    let _inode = handle.inode_write(inode);
    fs.flush(inode)
}

pub fn set_volume_label_path(drive: char, label: &str) -> Result<(), VfsError> {
    let idx = Vfs::drive_index(drive).ok_or(VfsError::InvalidPath)?;
    let (_, handle) = crate::globals::drive_handle_for(idx)?;
    let result = {
        let mut fs = handle.lock();
        if handle.is_retired() { return Err(VfsError::Busy); }
        fs.set_volume_label(label)
    };
    if result.is_ok() {
        phased_invalidate(idx);
    }
    result
}

// ── Lookup cache tests (#84) ───────────────────────────────────────

pub fn register_lookup_cache_tests() {
    use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
    use crate::fs::vfs::io::IoStack;

    fn test_volume(label: &str) -> (Vfs, usize) {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, label).unwrap();
        let fs = NeoDosFsV2::new(io).unwrap();
        let mut vfs = Vfs::new_test();
        vfs.mount('C', Box::new(fs)).unwrap();
        (vfs, dev_id)
    }

    crate::test_case!("vfs_lookup_cache_hits_and_write_invalidation", {
        let (mut vfs, dev_id) = test_volume("CACHE");
        // Measure the lookup cache in isolation from the path cache (#85).
        vfs.set_path_cache_limit(0);
        vfs.create("C:\\A.TXT").unwrap();
        vfs.reset_lookup_cache_stats();

        let (_, first) = vfs.resolve_path("C:\\A.TXT").unwrap();
        let (hits_first, misses_first) = vfs.lookup_cache_stats();
        let (_, second) = vfs.resolve_path("C:\\A.TXT").unwrap();
        let (hits_second, misses_second) = vfs.lookup_cache_stats();
        crate::test_true!(hits_second > hits_first);
        crate::test_eq!(misses_second, misses_first);
        crate::test_eq!(second.inode, first.inode);
        crate::test_eq!(second.size, 0);

        // A write changes the cached size; the inode's entries are dropped.
        let data = [0xAAu8; 5000];
        crate::test_eq!(vfs.write(2, first.inode, 0, &data).unwrap(), 5000);
        let (_, grown) = vfs.resolve_path("C:\\A.TXT").unwrap();
        crate::test_eq!(grown.size, 5000);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_lookup_cache_invalidated_on_rename_and_remove", {
        let (mut vfs, dev_id) = test_volume("CACHE2");
        vfs.create("C:\\A.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\A.TXT").is_ok());

        vfs.rename("C:\\A.TXT", "B.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\A.TXT").is_err());
        crate::test_true!(vfs.resolve_path("C:\\B.TXT").is_ok());

        vfs.remove_file("C:\\B.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\B.TXT").is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_lookup_cache_invalidated_on_mount", {
        let (mut vfs, dev1) = test_volume("CACHE3");
        vfs.create("C:\\X.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\X.TXT").is_ok());

        // Unmount and mount a different, empty volume on the same letter.
        vfs.unmount('C').unwrap();
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev2 = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev2);
        mkfs_ne2(&io, 256, "CACHE4").unwrap();
        let fs = NeoDosFsV2::new(io).unwrap();
        vfs.mount('C', Box::new(fs)).unwrap();

        // A stale hit would return the old inode and wrongly find X.TXT.
        crate::test_true!(vfs.resolve_path("C:\\X.TXT").is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev1);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev2);
    });

    crate::test_case!("vfs_lookup_cache_limit_and_lru_eviction", {
        let (mut vfs, dev_id) = test_volume("CACHE5");
        vfs.set_path_cache_limit(0);
        vfs.create("C:\\A.TXT").unwrap();
        vfs.create("C:\\B.TXT").unwrap();

        // Disabled cache: resolutions bypass it and never hit.
        vfs.set_lookup_cache_limit(0);
        crate::test_eq!(vfs.lookup_cache_limit(), 0);
        vfs.reset_lookup_cache_stats();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        let (h0, _) = vfs.lookup_cache_stats();
        crate::test_eq!(h0, 0);

        // Limit 1: resolving B evicts A (LRU), so A misses again.
        vfs.set_lookup_cache_limit(1);
        crate::test_eq!(vfs.lookup_cache_limit(), 1);
        vfs.reset_lookup_cache_stats();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        let _ = vfs.resolve_path("C:\\B.TXT").unwrap();
        let before = vfs.lookup_cache_stats().0;
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        // A was the only entry and B evicted it; the next A is a miss.
        crate::test_eq!(vfs.lookup_cache_stats().0, before);
        crate::test_true!(vfs.lookup_cache_stats().1 >= 3);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_alias_resolves_and_shares_drive", {
        let (mut vfs, dev_id) = test_volume("ALIAS1");
        vfs.create("C:\\A.TXT").unwrap();
        vfs.alias_drive('D', 'C').unwrap();
        crate::test_eq!(vfs.drive_alias('D'), Some('C'));

        let (drive, node) = vfs.resolve_path("D:\\A.TXT").unwrap();
        crate::test_eq!(drive, 2); // physical C:
        let data = [0x5Au8; 5];
        crate::test_eq!(vfs.write(3, node.inode, 0, &data).unwrap(), 5); // through D:
        let (_, grown) = vfs.resolve_path("D:\\A.TXT").unwrap();
        crate::test_eq!(grown.size, 5);
        let (_, from_c) = vfs.resolve_path("C:\\A.TXT").unwrap();
        crate::test_eq!(from_c.size, 5);

        vfs.remove_file("D:\\A.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\A.TXT").is_err());
        vfs.remove_drive_alias('D').unwrap();
        crate::test_eq!(vfs.drive_alias('D'), None);
        crate::test_true!(vfs.resolve_path("D:\\A.TXT").is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_alias_dropped_when_target_unmounts", {
        let (mut vfs, dev_id) = test_volume("ALIAS2");
        vfs.alias_drive('E', 'C').unwrap();
        crate::test_true!(vfs.resolve_path("E:\\").is_ok());
        vfs.unmount('C').unwrap();
        crate::test_eq!(vfs.drive_alias('E'), None);
        crate::test_true!(vfs.resolve_path("E:\\").is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_path_cache_hit_and_write_invalidation", {
        let (mut vfs, dev_id) = test_volume("PATH1");
        vfs.create("C:\\A.TXT").unwrap();
        vfs.reset_path_cache_stats();

        let (_, first) = vfs.resolve_path("C:\\A.TXT").unwrap();
        let (hits_first, misses_first) = vfs.path_cache_stats();
        let (_, second) = vfs.resolve_path("C:\\A.TXT").unwrap();
        let (hits_second, misses_second) = vfs.path_cache_stats();
        crate::test_true!(hits_second > hits_first);
        crate::test_eq!(misses_second, misses_first);
        crate::test_eq!(second.inode, first.inode);

        let data = [0x33u8; 5000];
        vfs.write(2, first.inode, 0, &data).unwrap();
        let (_, grown) = vfs.resolve_path("C:\\A.TXT").unwrap();
        crate::test_eq!(grown.size, 5000);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_path_cache_invalidated_on_rename_and_mount", {
        let (mut vfs, dev1) = test_volume("PATH2");
        vfs.create("C:\\A.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\A.TXT").is_ok());
        vfs.rename("C:\\A.TXT", "B.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\A.TXT").is_err());
        crate::test_true!(vfs.resolve_path("C:\\B.TXT").is_ok());

        vfs.unmount('C').unwrap();
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev2 = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev2);
        mkfs_ne2(&io, 256, "PATH3").unwrap();
        vfs.mount('C', Box::new(NeoDosFsV2::new(io).unwrap())).unwrap();
        crate::test_true!(vfs.resolve_path("C:\\B.TXT").is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev1);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev2);
    });

    crate::test_case!("vfs_path_cache_limit_alias_and_lru", {
        let (mut vfs, dev_id) = test_volume("PATH4");
        vfs.create("C:\\A.TXT").unwrap();
        vfs.create("C:\\B.TXT").unwrap();

        vfs.set_path_cache_limit(0);
        crate::test_eq!(vfs.path_cache_limit(), 0);
        vfs.reset_path_cache_stats();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        crate::test_eq!(vfs.path_cache_stats().0, 0);

        vfs.set_path_cache_limit(1);
        vfs.reset_path_cache_stats();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        let _ = vfs.resolve_path("C:\\B.TXT").unwrap();
        let before = vfs.path_cache_stats();
        let _ = vfs.resolve_path("C:\\A.TXT").unwrap();
        crate::test_eq!(vfs.path_cache_stats().0, 0);
        crate::test_true!(vfs.path_cache_stats().1 >= 3);
        crate::test_eq!(before.1, 2);

        // Alias creation/removal invalidates the cached path.
        vfs.set_path_cache_limit(PATH_CACHE_CAPACITY);
        vfs.alias_drive('D', 'C').unwrap();
        crate::test_true!(vfs.resolve_path("D:\\A.TXT").is_ok());
        vfs.remove_drive_alias('D').unwrap();
        crate::test_true!(vfs.resolve_path("D:\\A.TXT").is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_path_cache_negative_and_ttl", {
        let (mut vfs, dev_id) = test_volume("PATH5");
        vfs.set_path_cache_limit(PATH_CACHE_CAPACITY);
        vfs.set_path_cache_ttl(0);
        vfs.reset_path_cache_stats();

        // A missing path is cached as NotFound; creating it invalidates the
        // negative entry through the generation bump.
        crate::test_true!(vfs.resolve_path("C:\\MISSING.TXT").is_err());
        crate::test_true!(vfs.resolve_path("C:\\MISSING.TXT").is_err());
        crate::test_true!(vfs.path_cache_stats().0 >= 1);
        vfs.create("C:\\MISSING.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\MISSING.TXT").is_ok());

        // TTL: an entry expires after `ttl` resolution ticks.
        vfs.set_path_cache_ttl(1);
        vfs.reset_path_cache_stats();
        crate::test_true!(vfs.resolve_path("C:\\MISSING.TXT").is_ok());
        crate::test_true!(vfs.resolve_path("C:\\MISSING.TXT").is_ok());
        crate::test_true!(vfs.resolve_path("C:\\MISSING.TXT").is_ok());
        let (hits, misses) = vfs.path_cache_stats();
        crate::test_true!(hits >= 1);
        crate::test_true!(misses >= 2);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    fn global_volume(label: &str) -> usize {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, label).unwrap();
        let fs = NeoDosFsV2::new(io).unwrap();
        crate::globals::with_vfs(|vfs| vfs.mount('Y', Box::new(fs))).unwrap();
        dev_id
    }

    crate::test_case!("vfs_phased_mutation_rejects_stale_snapshot", {
        let dev_id = global_volume("MUTATE");
        crate::globals::with_vfs(|vfs| vfs.create("Y:\\BASE.TXT")).unwrap();
        PHASED_MUTATION_RACE.store(1, core::sync::atomic::Ordering::SeqCst);
        crate::test_true!(matches!(
            crate::globals::mkdir_path("Y:\\RACE"),
            Err(VfsError::Busy)
        ));
        crate::test_true!(resolve_path("Y:\\RACE").is_err());
        crate::globals::with_vfs(|vfs| vfs.unmount('Y')).unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_drive_is_retired_on_unmount", {
        let (mut vfs, dev_id) = test_volume("RETIRE");
        let handle = vfs.drives[2].as_ref().unwrap().clone();
        vfs.unmount('C').unwrap();
        crate::test_true!(handle.is_retired());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_caches_do_not_require_namespace_lock", {
        // #83 phase 4c: both caches are leaf locks independent of VFS_NAMESPACE.
        let _ns = crate::globals::VFS_NAMESPACE.lock();
        let node = VfsNode { inode: 7, mode: MODE_FILE, size: 3 };
        PATH_CACHE.lock().put(24, "Y:\\X.TXT", Some(node));
        crate::test_true!(matches!(
            PATH_CACHE.lock().get("Y:\\X.TXT"),
            Some(PathCacheHit::Found(24, n)) if n.inode == 7
        ));
        LOOKUP_CACHE.lock().put(24, 1, "A.TXT", node);
        crate::test_eq!(LOOKUP_CACHE.lock().get(24, 1, "A.TXT").unwrap().inode, 7);
        PATH_CACHE.lock().invalidate();
    });

    crate::test_case!("vfs_drive_read_lock_allows_parallel_reads", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "RWLOCK").unwrap();
        let handle = DriveHandle::new(Box::new(NeoDosFsV2::new(io).unwrap()));

        // Two read guards coexist; a writer waits until both are dropped.
        let r1 = handle.lock_read();
        let r2 = handle.lock_read();
        crate::test_true!(!handle.try_lock_write());
        drop(r1);
        crate::test_true!(!handle.try_lock_write());
        drop(r2);
        crate::test_true!(handle.try_lock_write());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_inode_locks_allow_concurrent_reads", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "INODE").unwrap();
        let handle = DriveHandle::new(Box::new(NeoDosFsV2::new(io).unwrap()));

        // Two readers of the same inode coexist; a writer waits.
        let r1 = handle.inode_read(7);
        let r2 = handle.inode_read(7);
        crate::test_true!(!handle.inode_try_write(7));
        // A different inode (different stripe) is independent.
        crate::test_true!(handle.inode_try_write(8));
        drop(r1);
        crate::test_true!(!handle.inode_try_write(7));
        drop(r2);
        crate::test_true!(handle.inode_try_write(7));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_phase3_read_write_stat_readdir_xattr", {
        let dev_id = global_volume("PHASE3");
        crate::globals::with_vfs(|vfs| vfs.create("Y:\\PHASE3.TXT")).unwrap();
        let (drive, node) = resolve_path("Y:\\PHASE3.TXT").unwrap();
        crate::test_eq!(drive, 24);

        crate::test_eq!(
            crate::globals::write(drive, node.inode, 0, b"phase3").unwrap(),
            6
        );
        let mut buf = [0u8; 16];
        crate::test_eq!(
            crate::globals::read(drive, node.inode, 0, &mut buf).unwrap(),
            6
        );
        crate::test_eq!(&buf[..6], b"phase3");
        crate::test_eq!(crate::globals::stat(drive, node.inode).unwrap().size, 6);
        crate::test_true!(crate::globals::readdir(drive, 0, 0).unwrap().is_some());

        crate::test_eq!(
            crate::globals::set_xattr(drive, node.inode, "user.phase3", b"v").unwrap(),
            ()
        );
        let mut xbuf = [0u8; 8];
        let n = crate::globals::get_xattr(drive, node.inode, "user.phase3", &mut xbuf).unwrap();
        crate::test_eq!(&xbuf[..n], b"v");
        let mut lbuf = [0u8; 64];
        crate::test_true!(crate::globals::list_xattr(drive, node.inode, &mut lbuf).unwrap() > 0);
        crate::test_eq!(
            crate::globals::remove_xattr(drive, node.inode, "user.phase3").unwrap(),
            ()
        );

        crate::globals::with_vfs(|vfs| vfs.unmount('Y')).unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_phase4b_mutations_without_global_lock", {
        let dev_id = global_volume("PHASE4B");
        PHASED_MUTATION_PROBE.store(0, core::sync::atomic::Ordering::SeqCst);
        crate::globals::mkdir_path("Y:\\D").unwrap();
        crate::test_eq!(
            PHASED_MUTATION_PROBE.load(core::sync::atomic::Ordering::SeqCst),
            1
        );
        let node = crate::globals::create_path("Y:\\D\\F.TXT").unwrap();
        crate::test_eq!(crate::globals::write(24, node.inode, 0, b"x").unwrap(), 1);
        crate::globals::sync_inode(24, node.inode).unwrap();

        crate::globals::rename_path("Y:\\D\\F.TXT", "G.TXT").unwrap();
        crate::test_true!(resolve_path("Y:\\D\\G.TXT").is_ok());
        crate::test_true!(resolve_path("Y:\\D\\F.TXT").is_err());

        crate::globals::set_volume_label_path('Y', "PHASE4B").unwrap();
        crate::test_eq!(
            crate::globals::with_vfs(|vfs| vfs.volume_label('Y').unwrap()),
            "PHASE4B"
        );

        crate::globals::remove_file_path("Y:\\D\\G.TXT").unwrap();
        crate::globals::remove_dir_path("Y:\\D").unwrap();
        crate::test_true!(resolve_path("Y:\\D").is_err());

        crate::globals::with_vfs(|vfs| vfs.unmount('Y')).unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_phased_resolve_retries_on_namespace_change", {
        use core::sync::atomic::Ordering;
        let dev_id = global_volume("RACE1");
        crate::globals::with_vfs(|vfs| vfs.create("Y:\\RACE.TXT")).unwrap();
        let before = crate::globals::with_vfs(|vfs| vfs.phased_retries());
        PHASED_RESOLVE_RACE.store(1, Ordering::SeqCst);
        let (drive, node) = resolve_path("Y:\\RACE.TXT").unwrap();
        crate::test_eq!(drive, 24); // Y:
        crate::test_eq!(node.size, 0);
        let after = crate::globals::with_vfs(|vfs| vfs.phased_retries());
        crate::test_true!(after > before);
        crate::globals::with_vfs(|vfs| vfs.unmount('Y')).unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_phased_resolve_does_not_return_unmounted_drive", {
        use core::sync::atomic::Ordering;
        let dev_id = global_volume("RACE2");
        crate::globals::with_vfs(|vfs| vfs.create("Y:\\RACE.TXT")).unwrap();
        // Unmount after the first walk: the stale snapshot must not be used.
        PHASED_RESOLVE_RACE.store(2, Ordering::SeqCst);
        crate::test_true!(matches!(
            resolve_path("Y:\\RACE.TXT"),
            Err(VfsError::NotFound)
        ));
        crate::test_true!(crate::globals::with_vfs(|vfs| vfs.drives[24].is_none()));
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
