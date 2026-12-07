# Filesystem Subsystem

The filesystem stack comprises NeoFS (native format), VFS (virtual filesystem
layer), FAT32 (ESP compat), IoStack (unified block I/O), and cache layers.

## NeoFS

**NeoFS v1 (NEOD) is obsolete and has been removed.**

NeoFS v2 (NE2) is the only native filesystem format supported by NeoDOS.

Source: `src/fs/neofs/neodos_v2.rs`. Native on-disk format for NeoDOS partitions.
All multi-byte integers are little-endian.

### Superblock v2

Located at LBA 0, exactly 512 bytes. Magic value: `0x0032454E` ("NE2\0").

| Offset | Size | Field              | Description                      |
|--------|------|--------------------|----------------------------------|
| 0      | 4    | magic              | "NE2\0" magic                    |
| 4      | 4    | version            | Format version                   |
| 8      | 8    | root_btree_lba     | Root B-tree block address        |
| 16     | 8    | root_version       | Root version counter             |
| 24     | 8    | root_timestamp     | Last root update timestamp       |
| 32     | 8    | num_blocks         | Total blocks in partition        |
| 40     | 8    | num_used           | Used blocks                      |
| 48     | 8    | num_free           | Free blocks                      |
| 56     | 1    | label_len          | Volume label length (0-32)       |
| 57     | 32   | label              | Volume label                     |
| 89     | 4    | flags              | Feature flags (reserved)         |
| 93     | 8    | freelist_lba       | Freelist root block              |
| 101    | 8    | snapshot_table_lba | Snapshot table block             |
| 109    | 403  | reserved           | CRC32 + security ids + padding  |

### Architecture

- **B-tree directories**: Each directory is a persistent B-tree indexed by entry name.
- **Extent-based files**: Files use extent lists (stored in B-trees) for data block tracking.
- **Inline data**: Small files (≤16 bytes) store data directly in the directory entry.
- **Copy-on-Write**: B-tree updates use COW semantics for crash safety.
- **Freelist**: A dedicated free block allocator replaces the old bitmap approach.
- **Snapshots**: Up to 64 snapshot entries in a circular table.
- **FSCK**: Trait-based integrity checking (`FsckTrait`) shared by NeoFS v2 and FAT32.
- **Feature flags**: The superblock `flags` field enables forward-compatible format evolution.

### Files

| File | Purpose |
| ------ | --------- |
| `src/fs/neofs/neodos_v2.rs` | NeoFS v2 implementation (`FileSystem` trait) |
| `src/fs/neofs/neodos_dir.rs` | B-tree directory operations (`DirEntryV2`) |
| `src/fs/neofs/neodos_io.rs` | Extent-based read/write + inline data |
| `src/fs/neofs/btree/` | Generic persistent B-tree with COW |
| `src/fs/neofs/freelist.rs` | Free block allocator |
| `src/fs/neofs/snapshot.rs` | Snapshot table |
| `src/fs/fsck/` | Trait-based integrity checkers (`FsckTrait`) |

### Permission Flags

Permission flags stored in directory entry mode bits:

| Flag | Bit | Meaning   |
|------|-----|-----------|
| PERM_R | 0 | Read      |
| PERM_W | 1 | Write     |
| PERM_X | 2 | Execute   |
| PERM_S | 3 | System    |
| PERM_D | 4 | Delete    |

## Default File Permissions

Applied at VFS level based on file extension:

| Extension  | Permissions | Notes                            |
|------------|-------------|----------------------------------|
| .NXE       | R-X         | Ring 3 executables               |
| .COM       | R-X         | Legacy COM executables           |
| .EXE       | R-X         | Legacy EXE executables           |
| .NEM       | R           | Kernel driver (read-only, crit.) |
| .NXL       | R-X         | User-mode loadable library       |
| .BAT/.CMD  | R-X         | Script execution                 |
| .SYS       | R           | Critical config (read-only)      |
| .CFG/.INI  | RW          | Configuration files              |
| .TXT/.MD   | RW          | Text documents                   |
| .LOG       | RW          | Log files                        |
| (other)    | RW          | Default                          |
| Directory  | RWXD        | Full control                     |

Kernel-created files (boot config) use SYSTEM owner, read-only+system.
User-created files inherit the current token's default permissions.

## VFS Layer

Source: `src/fs/vfs.rs`. Abstract filesystem interface.

### FileSystem Trait

```rust
pub trait FileSystem: Send {
    fn read(&mut self, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError>;
    fn write(&mut self, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError>;
    fn lookup(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn readdir(&mut self, dir_inode: u32, index: usize) -> Result<Option<DirEntry>, VfsError>;
    fn mkdir(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn create(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError>;
    fn stat(&mut self, inode: u32) -> Result<VfsNode, VfsError>;
    fn remove_file(...) -> ...;  // default = NotImplemented
    fn remove_dir(...) -> ...;
    fn rename(...) -> ...;
    fn volume_label(&self) -> Result<String, VfsError>;
    fn set_volume_label(...) -> ...;
    fn fs_type(&self) -> &'static str;
    fn total_sectors(&self) -> u64;
}
```

Unimplemented methods return `VfsError::NotImplemented`, allowing partial
implementations for read-only or simple filesystems.

### Vfs

```rust
pub struct Vfs {
    pub drives: [Option<Box<dyn FileSystem>>; 26],  // O(1) A:-Z:
    pub mounts: [Option<Mount>; MAX_SUBDIR_MOUNTS],   // MAX_SUBDIR_MOUNTS = 8
    lookup: [LookupEntry; 256],                       // (#84) inline cache
    generations: [u32; 26],                           // per-drive invalidation
}
```

Path resolution via `walk_components()`: parses drive letter (`C:\path` -> C, \path),
then walks each component with `.` and `..` resolution, traversing mount points.

Component lookups go through an inline lookup cache (#84): key
`(drive, parent inode, name)` → `VfsNode`, LRU eviction by tick, capacity 256
with no heap allocation (resolution runs under the VFS lock). Invalidation is
per drive via a generation counter bumped on mount/unmount, create, mkdir,
remove and rename; a write drops only the entries for that inode (its size
changed); `mount_at_path`/`unmount_path` drop everything. The limit is
configurable from 0 (disabled) to 256 with `set_lookup_cache_limit`, and
`lookup_cache_stats()` exposes hits/misses. Misses are never cached, so a
later create is visible immediately.

`resolve_path` also keeps a full-path cache (#85): up to 64 inline entries
(`drive`, path, final `VfsNode`), LRU-evicted and keyed by the exact path
string. A namespace change (mount/unmount, create/mkdir/remove/rename,
alias add/remove, snapshot restore/extract, FSCK repair) bumps a global
generation; a write drops only entries whose inode changed (size). The limit
is configurable 0..=64 (`set_path_cache_limit`), with `path_cache_stats()`.
`NotFound` results are cached negatively (a create/mount bumps the generation
and clears them), and `set_path_cache_ttl(ticks)` expires entries after N
resolution ticks (0 disables TTL).

### Overlay mounts (#79)

Source: `src/fs/overlay.rs`. `OverlayFs` is a `FileSystem` that stacks a
writable upper volume over a read-only lower one and mounts on one drive letter.

- `lookup`/`readdir` merge both layers (upper wins on duplicate names).
- The first write to a lower file copies its full content into the upper layer;
  the presented inode stays stable, so open handles keep working. Writing inside
  a lower directory mirrors that directory (recursively) in the upper layer.
- Deleting a lower-only entry creates a whiteout file under the upper
  directory's `.overlay-wh/` (filtered from listings). Recreating the name
  clears the whiteout. Upper entries shadow lower ones.
- Upper inodes set bit 31; lower inodes keep their native value. Overlay
  metadata is bounded (`MAX_MAP = 512`).
- `rename` of a file copies it up first and whiteouts a lower target.
  `snapshot*`/FSCK stay on the underlying filesystems (`NotImplemented`).

### Mount Manager

Source: `src/fs/vfs/mount.rs`. Creates ObObject entries for mounted filesystems
and `\DosDevices\` symlinks for drive letters in the Object Manager namespace.
The symlink is created on mount and removed on unmount, so `\DosDevices` is
dynamic.

`vfs_mount_filesystem_auto` assigns the first free letter from `C:` (or the
letter previously persisted for that device when it is still free), so volume
detection does not need a hard-coded letter. Assignments are persisted as
`REG_SZ` values under
`\Registry\Machine\Software\NeoDOS\Storage\DosDevices` (letter → device
path) and removed on unmount. Boot mounts `C:`/`A:` before the Registry
exists, so the boot sequence calls `persist_current_mounts()` right after
`init_cm` and flushes the hives; auto-mounts persist immediately.

`subst X: C:` (`userbin/subst`, `ObSetInfoClass::DosDeviceMap = 64`) creates a
persisted alias: VFS resolves `X:` to the target's filesystem, `\DosDevices\X:`
points at `\Device\C:`, and the Registry value is written. `subst /D X:`
removes all three; `restore_drive_aliases()` re-applies them after boot.

## IoStack

Source: `src/fs/vfs/io.rs`, `src/fs/vfs/partition.rs`. Unified block I/O abstraction.

```rust
pub struct IoStack {
    pub device_id: usize,
    pub partition: Option<PartitionInfo>,
    pub cache_level: PageCacheLevel,
}
```

- `read_sectors()`/`write_sectors()` -- translate partition-relative LBAs by
  adding `partition.base_lba` and reject any range outside
  `[0, sector_count)` (also against the device `num_sectors` when known),
  zero-length transfers and buffers too small for the request (#1004).
- `flush()` -- drains the device's volatile write cache
  (`BlockDevice::flush`); used by the NeoFS commit/FlushFile path (#975).

### Partition Info

```rust
pub struct PartitionInfo {
    pub base_lba: u64,
    pub sector_count: u64,
    pub partition_type: Guid,
}
```

GPT parsing identifies `PART_TYPE_ESP` and `PART_TYPE_NEODOS` GUIDs.
`find_all_esp_partitions()` discovers the ESP partition(s) on a device.

The parser rejects corrupt tables instead of panicking (#988): the entry size
must be 128-512 bytes and divide a sector, partition-entry LBAs are
overflow-checked, and an entry whose `end_lba` precedes its `start_lba` is
skipped (the sector count uses `checked_sub`).

## FAT32

Source: `src/fs/fat32.rs`. ESP partition mounted on `A:` for UEFI boot
compatibility. Uses the same IoStack layer for block I/O. Supports long filenames.

The VFS root inode (`0`) maps to `root_cluster` in `lookup`/`readdir`; every
chain walk validates `2 <= cluster < 2 + data_clusters` and bounds the number of
hops to the cluster count, so a corrupt or cyclic FAT chain returns `NotFound`
instead of underflowing or spinning with the VFS lock held (#1003).

`lookup`/`readdir` cache the directory-entry metadata (mode and size) for the
inode, since a FAT32 inode is just its start cluster. `stat` answers with that
real size instead of 0, and `read`/`read_file` clamp to it so the padding of the
last cluster is never returned (#974). An empty file still shares inode `0`
with the root directory, so `resolve_path` returns the node produced by the
final `lookup` (which knows it is a file) instead of calling `stat(0)`;
`stat(0)` itself remains the root directory (#1067).

FAT32 repairs write every FAT copy (`num_fats`) and update the FSInfo free
count/next-free hint; `check` compares the mirrored FATs and reports a
divergence (#1046). Repair is skipped when the walk was incomplete or the
mirrors disagree, so an orphan-looking cluster is never freed on bad metadata.

## FSCK

Source: `src/fs/fsck/`. Filesystem integrity checking is pluggable through the
`FsckTrait` interface:

```rust
pub trait FsckTrait {
    fn check(&self) -> FsckStats;   // read-only
    fn repair(&self) -> FsckStats;  // fixes what can be fixed safely
}
```

| Module | Filesystem | Checks |
| -------- | ----------- | -------- |
| `fsck/ne2.rs` | NeoFS v2 (NE2) | superblock magic + checksum, B-tree node CRC32, every snapshot/security tree, DirEntry bounds, duplicate/out-of-order keys, overlapping extents, freelist coherency; `--deep` verifies file content CRCs. Repair rebuilds the superblock counters/freelist while preserving snapshot/security roots, and aborts if a snapshot tree cannot be enumerated |
| `fsck/fat32.rs` | FAT32 | BPB geometry, FAT chain validity, cross-linked clusters, orphaned clusters; repair frees orphans only when the whole walk completed (no I/O or cycle errors, #1047) |

Each filesystem hooks into the VFS `FileSystem::fsck()` method, which the
Object Manager exposes through `ObInfoClass::FsckStatus` (read-only check) and
`ObSetInfoClass::FsckRepair` (repair) and `ObInfoClass::FsckStatusDeep`
(content CRC verification). The Ring 3 `fsck.nxe` binary drives them
(`/F`, `/DEEP`).
`FsckStats` reports total/used/free blocks, node/dir/file counts, errors,
warnings and the number of repaired issues.

## Cache Layers

### Page Cache

Source: `src/buffer/page_cache.rs`. 128 entries, 4 KB pages, LRU eviction.
Dirty tracking with pending-write accounting. Checked by file-backed mmap before
issuing a VFS read.

The page cache is global:

```rust
pub static PAGE_CACHE: Mutex<PageCache>;
```

Pages are keyed by `(dev_tag, lba)` so two block devices never alias on the same
LBA. File data is written through (`file_write` flushes its new extent before the
metadata is published); other dirty pages are written back on eviction or on
explicit sync.

Eviction is device-safe (#709): it first picks a clean page, then a dirty page
that belongs to the device being accessed (written to that device), and
otherwise returns an error. A dirty page is never discarded silently and never
written to another device. Invalidations triggered by a raw device write are
scoped to that device as well; dropping a dirty page there is intentional (the
raw write is authoritative), counted in `CacheStats::dirty_discards`.

Ordered write-back (#78): `flush_oldest_batch` writes dirty pages in
dirty-LRU order. Above `dirty_limit` (a percentage of the 128 pages), new
writes flush the oldest batch first and fail with `Err(())` if the device
cannot drain them, instead of growing dirty state without bound. A Ring-0
`writeback` kernel thread started after the boot test suite flushes a bounded
batch every `WRITEBACK_INTERVAL_TICKS`; the timer/syscall-return path and
`flush_all_pages()` (unmount, shutdown, reboot) use the same ordered flush.
`DirtyRatio` and `IntervalTicks` are read from
`\Registry\Machine\Software\NeoDOS\Storage\WriteBack` (defaults 75 and
180 ticks).

### Extended attributes (#80)

NeoFS stores a file's xattrs in one 4 KB block referenced by `xattr_lba`
(bytes 116..120 of the directory entry, previously padding). The block is a
`u16` count followed by `u8 name_len, name, u16 value_len, value` records;
names are namespaced (`user.`, `system.`, `security.`, `trusted.`), values are
capped at 1024 bytes and the total must fit one block. Updates write a fresh
block and publish the new pointer through the COW directory entry, queueing the
old block for reclaim; removing the last attribute publishes `0`. The VFS
exposes `get_xattr`/`list_xattr`/`set_xattr`/`remove_xattr`; FAT32 and other
filesystems return `NotImplemented`. Overlays route reads to the copied-up
upper entry and copy up on the first xattr write.

### Async VFS / IOCP core (#82)

`src/fs/async_io.rs` implements the completion-port core: `enqueue_read` and
`enqueue_write` copy the payload and return a request id immediately; a
bounded table (16 entries) allows multiple outstanding overlapped requests per
descriptor. The Ring-0 `asyncio` worker (started after the boot test suite)
picks the highest-priority queued request, performs the VFS read/write, stores
`{status, bytes, data}` and publishes `EVENT_ASYNC_IO_COMPLETE` (id + bytes).
`take_completion(id)` returns `Pending` until done and removes the request
after delivery; a too-small caller buffer requeues it. Kernel tests drive
`process_pending()` synchronously; Ring 3 uses `ObSetInfoClass::AsyncRead/
AsyncWrite` and `ObInfoClass::IoCompletion`.

### File notifications (#81)

`src/fs/notify.rs` publishes namespace changes on the Event Bus. Watchers are
bounded kernel subscriptions with a path prefix and a mask
(`FILE_CREATED`, `FILE_MODIFIED`, `FILE_DELETED`, `FILE_RENAMED`,
`DIR_CHANGED`); events are only pushed when a subscription prefix matches.
`Vfs::create`/`mkdir`/`remove_file`/`remove_dir`/`rename` emit the namespace
events, and the `WriteContent` syscall emits `FILE_MODIFIED` for the object
path. Payloads carry FNV-1a hashes (new path in `data0`, old path in `data1`
for renames) because `Event` has no dynamic path field. Rapid repeats of the
same `(kind, path)` are coalesced within `COALESCE_TICKS` (default 2, 0
disables) so a write burst produces one notification. Event types are 34-38
in `docs/kernel/ipc.md`.

## Registry & Mount Layering (NEODOS-07 / #637)

Two structures are involved in mounting, and they are **different resources**,
not duplicate sources of truth:

| Structure | Owns | Keyed by |
|-----------|------|----------|
| `MountManager` (`fs/vfs/mount.rs`, `MOUNT_MANAGER`) | volume/letter registry: Ob `MountPoint` + `\DosDevices\X:` symlink | drive letter |
| `Vfs.drives[]` / `Vfs.mounts[]` (`fs/vfs/mod.rs`) | the mounted `FileSystem` instance and subdirectory mounts | drive index / (drive, inode) |

The **transition is centralized**: `vfs_mount_filesystem` /
`vfs_unmount_filesystem` (`fs/vfs/mount.rs`) update both while the VFS lock is
held, so no caller performs a manual two-table rollback, and a lookup can never
observe a half-mounted drive. `verify_mount_consistency()` runs after the boot
mounts and returns the first drive letter where the two tables disagree.
Driver registries (`DRIVER_RUNTIME`,
`LOADED_DRIVERS`, `ISOLATED_REGIONS`) are all lock-protected — there is no
`static mut` registry (the driver-id context is an `AtomicU32`).
