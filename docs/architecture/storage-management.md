# Storage Management API (NEODISK #493)

## Model

```text
Disk N (\Device\Harddisk<N>)
  └── GPT
       ├── Partition M (number, type GUID, unique GUID, LBA range, name, attrs)
       │     └── Volume (fs_type, label, size, used/free, read-only, flags)
       │           └── Mount (drive letter or path) → \DosDevices\<L>:
       └── ...
```

| Object | Session identity | Stable identity |
| ------ | ---------------- | --------------- |
| Disk | `BLOCK_DEVICES` index | `device_name` |
| Partition | disk + entry number | GPT **unique GUID** |
| Volume | partition + FS probe | FS label/UUID |
| Mount | drive letter/path | volume + mount point |

Numeric indices are session-scoped and may change after rescan/reboot. Scripts
must accept stable identities (GUID/name/letter) as well as indices.

## Layers

```text
userbin/neodisk (Ring 3, #495)
      │ libneodos::syscall::storage
      ▼
Ob query/set info (no new syscalls; classes on \Global\Info\...)
      ▼
src/storage/ (Storage Management API)
      ├── read model: DiskInfo / PartitionInfo (#494)
      ├── PartitionManager: GPT enumerate/edit (#499)
      ├── VolumeManager: partition + FS identity (#494)
      ├── FormatService: mkfs NE2 (#498)
      └── MountService: mount/unmount/assign (#497)
```

## Implemented slice (first step of #493)

`src/storage/mod.rs` exposes the allocation-free read model:

- `DiskInfo { index, sector_size, num_sectors, name }` from
  `globals::BLOCK_DEVICES`.
- `PartitionInfo { disk, number, base_lba, sector_count, type_guid,
  unique_guid, attributes, name }` from a new GPT enumerator.
- `list_disks(&mut [DiskInfo])` and `list_partitions(disk, &mut
  [PartitionInfo])`.

`fs::vfs::gpt::read_gpt_entries` parses **all** GPT entries (up to 128), not
only NeoDOS/ESP and without the old 4-entry cap: it returns the type and unique
GUIDs, attributes, UTF-16 name and LBA range. The fixed-size
`parse_gpt_filter` paths (boot partition discovery) keep their existing
contract.

The Ob/ABI surface is also in place: `\Global\Info\Storage` (Key
`native_id = 14`) answers `StorageDisks = 58`, `StoragePartitions = 59`,
`StorageVolumes = 60` and `StorageMounts = 61`. Every emitted struct starts
with `{version, size}` (`#[repr(C)]`, mirrored by
`libneodos::syscall::storage`), and the kernel truncates to the caller buffer
instead of failing. Mounted volumes/mounts come from `Vfs.drives` +
`MountManager`. Unmounted GPT partitions are probed read-only from their first
sector: NE2 (`NE2\0` magic, block count/label from the packed superblock) and
FAT32 (`0x55AA` + `FAT32` boot-sector string, total sectors/label). They appear in
`StorageVolumes` with `letter = 0`, `disk`/`partition`, and are skipped when a
mounted volume with the same fs type + label + size is already listed. The
Ring 3 `STORAGETEST` probe opens the object and lists all four collections.

Tests: disks enumeration, six-entry GPT (more than the old cap), unique GUID /
attributes / name decoding, small output buffer truncation, disk without GPT,
an out-of-range disk index, and mounted volume/mount projection (C:).

## CLI (#495, read-only slice)

`userbin/neodisk` is the Ring 3 CLI over `\Global\Info\Storage`:

- One-shot: `neodisk list disk|partition|volume|filesystem|mount`,
  `/DISK:n` for partitions, `/JSON` (or `--json`) for the versioned envelope
  `{"schema":"neodisk/1","ok":true,"command":"list.disk","data":[...]}`.
- Session: no arguments enters `NEODISK>`, with `select disk N`,
  `detail disk|partition`, `help` and `exit` (0).
- Exit codes: 0 success, 2 usage, 4 not found, 7 I/O.
- `/SELFTEST` checks the four collections (used by NeoInit at boot).
- The binary contains no storage logic: all queries go through
  `libneodos::syscall::storage`.

Mounting (#497) is implemented: `ObSetInfoClass::StorageMount = 68`
(`op` mount 0 / unmount 1 / assign 2, letter, target, disk, partition;
admin/SYSTEM) uses `storage::mount_partition` to probe the partition FS and
build the `IoStack` + `NeoDosFsV2`/`Fat32Driver`, then the unified
`vfs_mount_filesystem` (MountPoint + `\DosDevices`). Unmount refuses a drive
with open handles (`scheduler::drive_has_open_handles`, BUSY), and assign
moves the `Box<dyn FileSystem>` with `Vfs::move_mount` while updating the
MountManager entry and symlink. `neodisk` exposes
`mount volume D P [/LETTER:X]`, `unmount/remove X:` and `assign X: Y:`.

Formatting (#498): `ObSetInfoClass::StorageFormat = 69` formats a GPT
partition as NE2 via the hardened `mkfs_ne2` (superblock + CRC32, empty root
B-tree, free list), with label/ranges validated; mounted partitions and the
boot disk return BUSY, and FAT32 runtime format is explicitly unsupported
(ENOSYS). `neodisk format volume D P /FS:ne2 /LABEL:X /YES` requires `/YES`
(destructive exit 9) and is verified with `fsck` + a mount in tests.

GPT editing (#499): `StoragePartition = 70` creates (aligned 1 MiB, unique
GUID) or deletes entries, rewriting primary + backup headers/tables, the
protective MBR and both CRC32s. ESP and the system disk's NeoDOS partition
require `force`; mounted partitions are BUSY. `neodisk create partition
/DISK:n /TYPE:esp|neofs|msr|recovery|basic /SIZE:MB` and `delete partition
/DISK:n N [/FORCE]` are available.

### Destructive-operation safety (#496)

`format`, `create partition` and `delete partition` are destructive. In
one-shot mode they require `/YES` (or `--yes`); without it `neodisk` exits 9
before calling the kernel, so nothing is written. `neodisk` with no arguments
prompts `Type YES to confirm:` and accepts only the exact word `YES`.
`/DRYRUN` (or `--dry-run`) validates the operation without writing (the kernel
skips `write_headers`/`mkfs`), and `/FORCE` bypasses the system-disk/ESP guard
(admin gate still applies). Mounted partitions and block devices with a
non-zero refcount are always BUSY; force never bypasses that. Destructive
diagnostics use exit 9 (confirmation required) and 10 (busy).

### Integration harness (#500)

The kernel suite runs a scratch RAM-disk end-to-end scenario without touching
the boot disk: blank disk and missing device, an empty GPT, six partitions
(more than `MAX_NEODOS_PARTITIONS`), bounded output buffers, alignment and
numbering, then `create -> format NE2 -> probe/list -> mount -> list mounts and
volumes -> unmount -> delete`. It also checks `NOT_FOUND` for a missing
partition/device and `INVALID` for an unknown partition type. The Storage
read-model entries are versioned (`version`/`size`, like `ProcessSnapshot`):
`libneodos` asserts the wire sizes at compile time and rejects entries whose
header does not match, and `neodisk /CONTRACTTEST` covers the destructive gate
and every documented exit-code mapping without opening a device.

`rescan` remains and depends on #410.

## Pending

- **#494/#495**: mutating commands (#496-#499) and `rescan` (#410). The
  read-only CLI and JSON contract are implemented.
- **#497**: mount/unmount/assign/remove API.
- **#498**: runtime mkfs NE2/FAT32.
- **#499**: GPT create/delete.
- **#500**: destructive/integration tests.

`rescan` stays blocked on the Device Tree/Resource Manager (#410).
