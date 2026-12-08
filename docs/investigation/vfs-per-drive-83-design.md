# VFS per-drive locking (#83) — v0.52 design

**Status:** phases 1-4b implemented: `DriveHandle`, `with_drive`, phased
`resolve_path`, per-inode locks, a shareable read path (`FileSystem:
Send + Sync`, reads use `&self`, drives use an `RwLock`) and phased mutation
paths. The global VFS mutex now only guards in-memory metadata/caches;
splitting those into the namespace lock is phase 4c.
**Issue:** #83.
**Companion:** [`vfs-lock-contention-83-report.md`](vfs-lock-contention-83-report.md)
and [`vfs-lock-contention-83-baseline.md`](vfs-lock-contention-83-baseline.md).

The v0.51 stabilization kept the single global `VFS` mutex on purpose: the
`FileSystem` trait is `&mut self`, `Vfs` owns the drive objects, and compound
operations (resolve, read, write) rely on whole-VFS exclusion. Removing the
lock is therefore an ownership/API change, not a local patch.

This document is the missing implementation design for that change. It is
deliberately split into phases so each phase is independently testable and
revertible.

## 1. Current constraints

- `Vfs` owns `drives: [Option<Box<dyn FileSystem>>; 26]`, the path/lookup
  caches, the subdirectory mount table and the drive aliases.
- Every production access goes through `with_vfs`, which disables preemption,
  takes the global `VFS` mutex and enforces the lock-order rank.
- Path resolution (`resolve_path` → `walk_components` → `FileSystem::lookup`)
  performs device I/O while holding `VFS`.
- Mount/unmount publish a drive in `Vfs.drives[]` and `MountManager` under one
  `VFS` critical section (invariant I6 in the v0.51 report).
- `FileSystem` is `Send` but not `Sync`; a drive can only be used through a
  mutable borrow, so it must be owned by a lock.

## 2. Target model

```text
VfsNamespace (global lock, short critical sections)
  ├── drive table: [Option<Arc<DriveHandle>>; 26]
  ├── aliases, subdir mounts, generations
  ├── path cache
  └── counters

DriveHandle
  ├── fs: spin::Mutex<Box<dyn FileSystem>>
  ├── lookup cache (per-drive, generation-tagged)
  ├── inode table: [Option<InodeLock>; N]
  └── lease count / generation for unmount safety
```

`DriveHandle` is `Arc`-cloned under the namespace lock and used after the
namespace lock is released. Holding the `Arc` keeps the filesystem object alive
even if the drive is unmounted concurrently; a generation check after the
operation decides whether the result is still visible.

### Lock hierarchy

```text
VFS_NAMESPACE -> DRIVE -> INODE -> PAGE_CACHE -> BLOCK_DEVICES
```

- `VFS_NAMESPACE` replaces the old `VFS` lock but protects only metadata and
  caches, never device I/O.
- `DRIVE` serializes one filesystem instance.
- `INODE` is a read-write lock for concurrent reads of the same file; writes
  take it exclusively. It is introduced after the drive split (phase 3).
- The existing `PAGE_CACHE`/`BLOCK_DEVICES` order is unchanged.

## 3. API

```rust
pub struct DriveHandle { /* fs + per-drive cache + lease state */ }

/// Clone the handle under the namespace lock, then operate without it.
pub fn with_drive<R>(
    drive: char,
    f: impl FnOnce(&mut dyn FileSystem) -> R,
) -> Result<R, VfsError>;

/// Phased lookup: namespace snapshot -> drive walk -> namespace publish.
pub fn resolve_path(path: &str) -> Result<(usize, VfsNode), VfsError>;
```

`with_vfs` remains available for metadata-only operations and for tests. Drive
operations must not call `with_vfs` while holding a `DRIVE` lock beyond the
documented snapshot/publish steps.

## 4. Lookup algorithm

1. Under `VFS_NAMESPACE`: resolve the alias, take the path-cache snapshot and
   clone the `Arc<DriveHandle>`. If the path cache hits, return immediately
   without touching the drive.
2. Release the namespace lock.
3. Lock `DRIVE` and walk the remaining components. Use the per-drive lookup
   cache; on a miss call `FileSystem::lookup`. Record the mount-crossing
   entries from the namespace snapshot.
4. Re-lock `VFS_NAMESPACE` only to publish the path-cache entry and to
   revalidate the namespace generation. If the generation changed (mount,
   unmount or alias change), retry once; on a second change fall back to the
   current whole-VFS path.
5. Return the node. The `Arc` lease is dropped at the end of the call.

Reads and writes use the same lease: resolve, then operate on the drive under
`DRIVE` (and later `INODE`) without holding `VFS_NAMESPACE`.

## 5. Mount and unmount

Mount:

1. Construct the filesystem outside every lock.
2. Under `VFS_NAMESPACE`, insert the `Arc<DriveHandle>` and bump the namespace
   generation.
3. Register the `MountManager` entry under `MOUNT_MANAGER`; on failure re-lock
   the namespace and roll back the drive slot.
4. Persist the letter outside all filesystem locks.

Lookup can observe the drive after step 2 but before step 3; it will not find
the subdirectory mount until the mount table is published. That is the same
visibility order the current code has for `\DosDevices` creation, and it never
exposes a half-initialized `Box<dyn FileSystem>` because construction happened
before publication.

Unmount:

1. Bump the generation and remove the drive from the namespace (new lookups
   fail).
2. Wait for in-flight leases to drain (bounded; they only do filesystem I/O,
   not blocking waits).
3. Flush and drop the filesystem, then remove the mount entry and persisted
   letter.

If the drain bound is exceeded, return `BUSY` instead of freeing the object;
the drive remains unmounted but the handle is kept alive until the last lease
drops.

## 6. Migration phases

| Phase | Change | Tests |
| ----- | ------ | ----- |
| 0 | This design + lock-order rank `VFS_NAMESPACE`/`DRIVE` | markdownlint, lock-order unit test |
| 1 | **Implemented:** `DriveHandle`, `Arc` drive table, `with_drive`; `Vfs` still takes the namespace lock for compatibility | existing suite, new per-drive access test |
| 2 | **Implemented:** phased `resolve_path` with namespace snapshot, generation revalidation, one retry and whole-VFS fallback | path cache, negative cache, mount crossing, alias, unmount race |
| 3 | **Implemented:** read/write/stat/readdir/xattr through `globals` with the per-drive lock plus striped inode read/write locks | concurrent reads same inode, independent inodes, mixed read/write, fsck |
| 4a | **Implemented:** `FileSystem: Send + Sync`; read/stat/get/list-xattr use `&self`; `DriveHandle` uses `RwLock`; readers run concurrently, writers exclude them | parallel read/write locks, inode + drive concurrency tests |

Each phase keeps the previous public behaviour. A phase is merged only when
`neodev test` passes at 1, 2 and 4 vCPU and `lock_order::violations() == 0`.

## 7. Test plan

- **Unit:** alias + drive table publication, path-cache generation, unmount
  vs in-flight lease, per-inode read concurrency, lock-order inversion.
- **E2E kernel:** mount scratch NE2/FAT32, create/write/read/rename/unmount
  while a second thread resolves paths on another drive.
- **Stress:** the existing `stress_spawn` harness with two drives and a
  read/write mix; record `vfs_wait_count()`, owner/waiter ticks and
  `lock_order::violations()`.
- **Regression:** a failed mount must leave no drive slot; a failed unmount
  must not free a leased handle.

## 8. Risks and rollback

- The main risk is a stale namespace snapshot (mount/unmount during a lookup).
  The generation revalidation plus one retry bounds it; after the retry the
  code falls back to the current whole-VFS path.
- Unmount must never free a filesystem with an active lease. `Arc` plus the
  lease drain is the safety net; `BUSY` is preferable to use-after-free.
- Every phase is behind small commits; reverting phase 2 restores the current
  `resolve_path` without touching the drive table.

## 9. Non-goals

- No on-disk format or filesystem-semantics change.
- No new syscalls or ABI classes.
- No lock-free page cache; `PAGE_CACHE`/`BLOCK_DEVICES` remain the device
  serialization point until the async-IRP work (#519).
