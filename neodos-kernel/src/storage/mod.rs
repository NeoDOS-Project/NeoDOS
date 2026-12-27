//! Storage Management read model (NEODISK #493/#494).
//!
//! First layer of the Storage Management API: a versionable, allocation-free
//! view of disks and GPT partitions for Ring 0 consumers and future Ob info
//! classes. Volumes/mounts and mutations (format, GPT edit, mount/unmount)
//! land on top of it.

use crate::fs::vfs::gpt::{self, MAX_GPT_ENTRIES};
use core::sync::atomic::{AtomicU64, Ordering};

/// Stable identity of the disk the kernel booted from. The registry index is
/// a session slot (reused after hot-plug); destructive operations compare
/// this identity instead of trusting `disk == 0` (#1118).
static SYSTEM_DISK_ID: AtomicU64 = AtomicU64::new(0);

pub fn set_system_disk_id(id: u64) {
    if id != 0 {
        SYSTEM_DISK_ID.store(id, Ordering::Release);
    }
}

/// True when `disk` currently names the boot disk, whatever its slot is.
pub fn disk_is_system(disk: u32) -> bool {
    let system = SYSTEM_DISK_ID.load(Ordering::Acquire);
    if system == 0 {
        return false;
    }
    crate::globals::with_block_devices(|devs| {
        devs.get(disk as usize)
            .map(|dev| dev.stable_id() == system)
            .unwrap_or(false)
    })
}

/// System-disk guard used by format/delete/create. Slot 0 is kept as an
/// additional conservative rule for devices without a stable identity.
fn is_system_disk_slot(disk: u32) -> bool {
    disk == 0 || disk_is_system(disk)
}

/// Read-model descriptor for one registered `BlockDevice`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiskInfo {
    /// Session index in `BLOCK_DEVICES` (not a stable identity).
    pub index: u32,
    pub sector_size: u32,
    pub num_sectors: u64,
    pub name_len: u8,
    pub name: [u8; 31],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PartitionInfo {
    pub disk: u32,
    pub number: u32,
    pub base_lba: u64,
    pub sector_count: u64,
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub attributes: u64,
    /// Raw UTF-16LE GPT partition name.
    pub name: [u8; 72],
}

/// Fill `out` with every present block device. Returns the number written
/// (bounded by `out.len()`).
pub fn list_disks(out: &mut [DiskInfo]) -> usize {
    let mut n = 0usize;
    crate::globals::with_block_devices(|devs| {
        devs.for_each_present(|index, dev| {
            if n >= out.len() {
                return;
            }
            let name = dev.device_name().as_bytes();
            let len = name.len().min(31);
            let mut info = DiskInfo {
                index: index as u32,
                sector_size: dev.sector_size(),
                num_sectors: dev.num_sectors().unwrap_or(0),
                name_len: len as u8,
                name: [0u8; 31],
            };
            info.name[..len].copy_from_slice(&name[..len]);
            out[n] = info;
            n += 1;
        });
    });
    n
}

/// Fill `out` with the GPT entries of `disk`. Returns the number written.
pub fn list_partitions(disk: u32, out: &mut [PartitionInfo]) -> usize {
    let entries = crate::globals::with_block_devices(|devs| {
        match devs.get(disk as usize) {
            Some(dev) => gpt::read_gpt_entries(dev),
            None => alloc::vec::Vec::new(),
        }
    });
    let mut n = 0usize;
    for e in entries.into_iter().take(out.len()) {
        out[n] = PartitionInfo {
            disk,
            number: e.number,
            base_lba: e.start_lba,
            sector_count: e.end_lba.saturating_sub(e.start_lba).saturating_add(1),
            type_guid: e.type_guid,
            unique_guid: e.unique_guid,
            attributes: e.attributes,
            name: e.name,
        };
        n += 1;
    }
    n
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VolumeInfo {
    /// Mounted letter, or 0 for an unmounted volume.
    pub letter: u8,
    pub disk: u32,
    pub partition: u32,
    pub fs_type: [u8; 8],
    pub label_len: u8,
    pub label: [u8; 31],
    pub total_sectors: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MountInfo {
    pub letter: u8,
    pub fs_type: [u8; 8],
    pub device_len: u8,
    pub device: [u8; 63],
}

/// Filesystem identity read directly from a partition's first sector.
#[derive(Clone, Copy)]
pub struct ProbedVolume {
    pub fs_type: [u8; 8],
    pub label_len: u8,
    pub label: [u8; 31],
    pub total_sectors: u64,
}

fn copy_name(dst: &mut [u8], src: &[u8]) -> u8 {
    let len = src.len().min(dst.len());
    dst[..len].copy_from_slice(&src[..len]);
    len as u8
}

/// Probe NE2 / FAT32 without mounting. Returns `None` for unknown/blank
/// partitions. Read only the first 512-byte sector (superblock / boot sector).
pub fn probe_partition(disk: u32, start_lba: u64) -> Option<ProbedVolume> {
    crate::globals::with_block_devices(|devs| {
        let dev = devs.get(disk as usize)?;
        let sector = dev.read_sector(start_lba).ok()?;

        // NE2 superblock (packed layout, see SuperblockNE2).
        let magic = u32::from_le_bytes(sector[0..4].try_into().ok()?);
        if magic == 0x0032_454E {
            let num_blocks = u64::from_le_bytes(sector[32..40].try_into().ok()?);
            let label_len = (sector[56] as usize).min(32).min(31);
            let mut label = [0u8; 31];
            label[..label_len].copy_from_slice(&sector[57..57 + label_len]);
            let mut fs_type = [0u8; 8];
            copy_name(&mut fs_type, b"NE2");
            return Some(ProbedVolume {
                fs_type,
                label_len: label_len as u8,
                label,
                total_sectors: num_blocks.saturating_mul(8),
            });
        }

        // FAT32 boot sector.
        if sector[510] == 0x55 && sector[511] == 0xAA && &sector[82..90] == b"FAT32   " {
            let total = u32::from_le_bytes(sector[32..36].try_into().ok()?) as u64;
            let mut label = [0u8; 31];
            let raw_label = &sector[71..82];
            let end = raw_label.iter().rposition(|b| *b != b' ').map(|i| i + 1).unwrap_or(0);
            let label_len = copy_name(&mut label, &raw_label[..end]);
            let mut fs_type = [0u8; 8];
            copy_name(&mut fs_type, b"FAT32");
            return Some(ProbedVolume {
                fs_type,
                label_len,
                label,
                total_sectors: total,
            });
        }
        None
    })
}

fn volume_matches(out: &[VolumeInfo], fs_type: &[u8; 8], label: &[u8], total: u64) -> bool {
    out.iter().any(|v| {
        let len = v.label_len as usize;
        &v.fs_type == fs_type && &v.label[..len] == label && v.total_sectors == total
    })
}

/// Mounted volumes first, then unmounted GPT partitions probed for NE2/FAT32.
pub fn list_volumes(out: &mut [VolumeInfo]) -> usize {
    let mut n = 0usize;
    crate::globals::with_vfs(|vfs| {
        crate::fs::vfs::mount::with_mount_manager(|mgr| {
            for m in mgr.iter() {
                if n >= out.len() { break; }
                let Some(idx) = crate::fs::vfs::Vfs::drive_index(
                    m.name.chars().next().unwrap_or('?')
                ) else { continue; };
                let Some(fs) = vfs.drive_guard(idx) else { continue; };
                let label = fs.volume_label().unwrap_or_default();
                let label_bytes = label.as_bytes();
                let label_len = label_bytes.len().min(31);
                let fs_name = fs.fs_type().as_bytes();
                let fs_len = fs_name.len().min(8);
                let mut info = VolumeInfo {
                    letter: (b'A' + idx as u8),
                    disk: u32::MAX,
                    partition: u32::MAX,
                    fs_type: [0u8; 8],
                    label_len: label_len as u8,
                    label: [0u8; 31],
                    total_sectors: fs.total_sectors(),
                };
                info.fs_type[..fs_len].copy_from_slice(&fs_name[..fs_len]);
                info.label[..label_len].copy_from_slice(&label_bytes[..label_len]);
                out[n] = info;
                n += 1;
            }
        });
    });

    // Unmounted partitions: probe their filesystem identity. Skip a probe
    // that duplicates an already-mounted volume (same FS + label + size).
    let mut disk = 0u32;
    loop {
        let mut parts = alloc::vec![PartitionInfo {
            disk: 0, number: 0, base_lba: 0, sector_count: 0,
            type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
        }; 16];
        let count = list_partitions(disk, &mut parts);
        if count == 0 && disk > 16 {
            // No more devices (bounded probe: indexes are small).
            if crate::globals::with_block_devices(|d| d.get(disk as usize).is_none()) {
                break;
            }
        }
        for p in parts[..count].iter() {
            if n >= out.len() { break; }
            if let Some(probed) = probe_partition(disk, p.base_lba) {
                let label_len = probed.label_len as usize;
                if volume_matches(&out[..n], &probed.fs_type, &probed.label[..label_len], probed.total_sectors) {
                    continue;
                }
                out[n] = VolumeInfo {
                    letter: 0,
                    disk,
                    partition: p.number,
                    fs_type: probed.fs_type,
                    label_len: probed.label_len,
                    label: probed.label,
                    total_sectors: probed.total_sectors,
                };
                n += 1;
            }
        }
        disk += 1;
        if disk > 32 { break; }
        let present = crate::globals::with_block_devices(|d| d.get(disk as usize).is_some());
        if !present { break; }
    }
    n
}

/// Mount table projection (`\DosDevices` + MountManager).
pub fn list_mounts(out: &mut [MountInfo]) -> usize {
    let mut n = 0usize;
    crate::fs::vfs::mount::with_mount_manager(|mgr| {
        for m in mgr.iter() {
            if n >= out.len() { break; }
            let device = m.device_path.as_bytes();
            let device_len = device.len().min(63);
            let fs_name = m.fs_type.to_str().as_bytes();
            let fs_len = fs_name.len().min(8);
            let mut info = MountInfo {
                letter: m.name.chars().next().unwrap_or('?') as u8,
                fs_type: [0u8; 8],
                device_len: device_len as u8,
                device: [0u8; 63],
            };
            info.fs_type[..fs_len].copy_from_slice(&fs_name[..fs_len]);
            info.device[..device_len].copy_from_slice(&device[..device_len]);
            out[n] = info;
            n += 1;
        }
    });
    n
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountError {
    Invalid,
    NotFound,
    Busy,
    Io,
}

fn letter_free(letter: char) -> bool {
    crate::globals::with_vfs(|vfs| {
        let Some(idx) = crate::fs::vfs::Vfs::drive_index(letter) else { return false; };
        vfs.drives[idx].is_none()
            && vfs.drive_alias(letter).is_none()
            && crate::fs::vfs::mount::with_mount_manager(|m| m.find_by_letter(letter).is_none())
    })
}

/// Mount GPT partition `partition` of `disk` on `letter` (or the first free
/// letter from C:). The filesystem is probed read-only first.
pub fn mount_partition(disk: u32, partition: u32, letter: Option<char>) -> Result<char, MountError> {
    let mut parts = alloc::vec![PartitionInfo {
        disk: 0, number: 0, base_lba: 0, sector_count: 0,
        type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
    }; 16];
    let count = list_partitions(disk, &mut parts);
    let part = parts[..count]
        .iter()
        .find(|p| p.number == partition)
        .copied()
        .ok_or(MountError::NotFound)?;
    let probed = probe_partition(disk, part.base_lba).ok_or(MountError::NotFound)?;

    let info = crate::fs::vfs::partition::PartitionInfo::new(
        part.base_lba,
        part.sector_count,
        part.type_guid,
    );
    let mut io = crate::fs::vfs::io::IoStack::with_partition(
        disk as usize,
        info,
        crate::fs::vfs::io::PageCacheLevel::L1,
    );
    // #1111: hold a block-device reference for the whole mount so format/
    // delete/create reject the disk while the volume is live.
    io.acquire();
    let fs_type = if &probed.fs_type[..3] == b"NE2" {
        crate::fs::vfs::mount::FilesystemType::NeoDosFs
    } else if &probed.fs_type[..5] == b"FAT32" {
        crate::fs::vfs::mount::FilesystemType::Fat32
    } else {
        return Err(MountError::Invalid);
    };
    let fs: alloc::boxed::Box<dyn crate::fs::vfs::FileSystem> = match fs_type {
        crate::fs::vfs::mount::FilesystemType::NeoDosFs => alloc::boxed::Box::new(
            crate::fs::neodos_v2::NeoDosFsV2::new(io).map_err(|_| MountError::Io)?,
        ),
        crate::fs::vfs::mount::FilesystemType::Fat32 => alloc::boxed::Box::new(
            crate::fs::fat32::Fat32Driver::new(io).map_err(|_| MountError::Io)?,
        ),
    };
    let device = alloc::format!("\\Device\\Harddisk{disk}\\Partition{partition}");
    match letter.map(|l| l.to_ascii_uppercase()) {
        Some(letter) => {
            if !letter_free(letter) {
                return Err(MountError::Invalid);
            }
            crate::fs::vfs::mount::vfs_mount_filesystem(&device, letter, fs, fs_type)
                .map(|_| letter)
                .map_err(|e| if e.contains("already mounted") { MountError::Busy } else { MountError::Io })
        }
        None => crate::fs::vfs::mount::vfs_mount_filesystem_auto(&device, fs, fs_type)
            .map(|(letter, _)| letter)
            .map_err(|_| MountError::Busy),
    }
}

pub fn unmount_letter(letter: char) -> Result<(), MountError> {
    let letter = letter.to_ascii_uppercase();
    let idx = crate::fs::vfs::Vfs::drive_index(letter).ok_or(MountError::Invalid)?;
    if crate::globals::with_vfs(|vfs| vfs.drives[idx].is_none()) {
        return Err(MountError::NotFound);
    }
    if crate::scheduler::drive_has_open_handles(idx as u8) {
        return Err(MountError::Busy);
    }
    crate::fs::vfs::mount::vfs_unmount_filesystem(letter).map_err(|_| MountError::Io)
}

pub fn assign_letter(from: char, to: char) -> Result<(), MountError> {
    crate::fs::vfs::mount::vfs_assign_filesystem(from, to).map_err(|e| match e {
        "volume in use" => MountError::Busy,
        "source not mounted" | "source missing from MountManager" => MountError::NotFound,
        _ => MountError::Invalid,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatError {
    Invalid,
    NotFound,
    Busy,
    NotSupported,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatFs {
    NeoFs2,
    Fat32,
}

/// Format GPT partition `partition` of `disk` as NE2 (#498).
///
/// Destructive: refuses the boot disk (0, system volumes) and any partition
/// currently mounted through the Storage API. FAT32 formatting is not
/// implemented at runtime and returns `NotSupported`.
pub fn format_partition(
    disk: u32,
    partition: u32,
    label: &str,
    fs: FormatFs,
    force: bool,
    dry_run: bool,
) -> Result<(), FormatError> {
    if fs == FormatFs::Fat32 {
        return Err(FormatError::NotSupported);
    }
    if label.len() > 32 || label.as_bytes().iter().any(|b| *b == 0) {
        return Err(FormatError::Invalid);
    }
    // Disk 0 is the boot/system disk (C:/A: mounted from it); formatting any
    // partition there is rejected until #496 tracks system volumes explicitly.
    if is_system_disk_slot(disk) && !force {
        return Err(FormatError::Busy);
    }
    let device = alloc::format!("\\Device\\Harddisk{disk}\\Partition{partition}");
    if crate::fs::vfs::mount::with_mount_manager(|m| {
        m.iter().any(|mp| mp.device_path == device)
    }) {
        return Err(FormatError::Busy);
    }

    let mut parts = alloc::vec![PartitionInfo {
        disk: 0, number: 0, base_lba: 0, sector_count: 0,
        type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
    }; 16];
    let count = list_partitions(disk, &mut parts);
    let part = parts[..count]
        .iter()
        .find(|p| p.number == partition)
        .copied()
        .ok_or(FormatError::NotFound)?;
    if !force
        && (part.type_guid == crate::fs::vfs::gpt::PART_TYPE_ESP
            || part.type_guid == crate::fs::vfs::gpt::PART_TYPE_RECOVERY
            || (is_system_disk_slot(disk)
                && part.type_guid == crate::fs::vfs::gpt::PART_TYPE_NEODOS))
    {
        return Err(FormatError::Busy);
    }
    let num_blocks = part.sector_count / 8;
    if num_blocks < 4 {
        return Err(FormatError::Invalid);
    }
    let info = crate::fs::vfs::partition::PartitionInfo::new(
        part.base_lba,
        part.sector_count,
        part.type_guid,
    );
    if !dry_run && crate::globals::with_block_devices(|devs| devs.refcount(disk as usize)) > 0 {
        return Err(FormatError::Busy);
    }
    if dry_run {
        return Ok(());
    }
    let io = crate::fs::vfs::io::IoStack::with_partition(
        disk as usize,
        info,
        crate::fs::vfs::io::PageCacheLevel::L1,
    );
    crate::fs::neodos_v2::mkfs_ne2(&io, num_blocks, label).map_err(|_| FormatError::Io)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionOpError {
    Invalid,
    NotFound,
    NoSpace,
    Busy,
    Io,
}

fn partition_device_path(disk: u32, partition: u32) -> alloc::string::String {
    alloc::format!("\\Device\\Harddisk{disk}\\Partition{partition}")
}

fn disk_has_mounted_partition(disk: u32) -> bool {
    let prefix = alloc::format!("\\Device\\Harddisk{disk}\\Partition");
    crate::fs::vfs::mount::with_mount_manager(|m| {
        m.iter().any(|mp| mp.device_path.starts_with(&prefix))
    })
}

fn partition_mounted(disk: u32, partition: u32) -> bool {
    let device = partition_device_path(disk, partition);
    crate::fs::vfs::mount::with_mount_manager(|m| {
        m.iter().any(|mp| mp.device_path == device)
    })
}

/// Create a GPT partition (#499). Disk 0 is reserved for the running system.
/// Returns the partition slot number.
pub fn create_partition(
    disk: u32,
    type_code: u8,
    size_sectors: u64,
    force: bool,
    dry_run: bool,
) -> Result<u32, PartitionOpError> {
    if (is_system_disk_slot(disk) && !force) || size_sectors == 0 {
        return Err(PartitionOpError::Busy);
    }
    if !dry_run {
        if disk_has_mounted_partition(disk) {
            return Err(PartitionOpError::Busy);
        }
        if crate::globals::with_block_devices(|devs| devs.refcount(disk as usize)) > 0 {
            return Err(PartitionOpError::Busy);
        }
    }
    let guid = crate::fs::vfs::gpt::type_guid_for_code(type_code).ok_or(PartitionOpError::Invalid)?;
    crate::globals::with_block_devices(|devs| {
        let dev = devs.get(disk as usize).ok_or(PartitionOpError::NotFound)?;
        crate::fs::vfs::gpt::create_partition(dev, guid, size_sectors, dry_run).map_err(|e| match e {
            crate::fs::vfs::gpt::GptError::Invalid => PartitionOpError::Invalid,
            crate::fs::vfs::gpt::GptError::NotFound => PartitionOpError::NotFound,
            crate::fs::vfs::gpt::GptError::NoSpace => PartitionOpError::NoSpace,
            crate::fs::vfs::gpt::GptError::Busy => PartitionOpError::Busy,
            crate::fs::vfs::gpt::GptError::Io => PartitionOpError::Io,
        })
    })
}

/// Delete a GPT partition (#499). Refuses mounted partitions; ESP and the
/// system disk's NeoDOS partition require `force`.
pub fn delete_partition(
    disk: u32,
    partition: u32,
    force: bool,
    dry_run: bool,
) -> Result<(), PartitionOpError> {
    if partition_mounted(disk, partition) {
        return Err(PartitionOpError::Busy);
    }
    if !dry_run && crate::globals::with_block_devices(|devs| devs.refcount(disk as usize)) > 0 {
        return Err(PartitionOpError::Busy);
    }
    // Resolve the system-disk identity before taking BLOCK_DEVICES: the helper
    // itself reads the registry, and the lock is not re-entrant (#1118).
    let system_disk = is_system_disk_slot(disk);
    crate::globals::with_block_devices(|devs| {
        let dev = devs.get(disk as usize).ok_or(PartitionOpError::NotFound)?;
        crate::fs::vfs::gpt::delete_partition(
            dev,
            partition,
            force,
            system_disk,
            dry_run,
        )
            .map_err(|e| match e {
                crate::fs::vfs::gpt::GptError::Invalid => PartitionOpError::Invalid,
                crate::fs::vfs::gpt::GptError::NotFound => PartitionOpError::NotFound,
                crate::fs::vfs::gpt::GptError::NoSpace => PartitionOpError::NoSpace,
                crate::fs::vfs::gpt::GptError::Busy => PartitionOpError::Busy,
                crate::fs::vfs::gpt::GptError::Io => PartitionOpError::Io,
            })
    })
}

/// Maximum entries a caller-sized buffer can receive.
pub const MAX_PARTITIONS: usize = MAX_GPT_ENTRIES;

pub fn register_tests() {
    use crate::fs::vfs::gpt::PART_TYPE_NEODOS;

    /// Finish a synthetic GPT: valid header CRC and entry-array CRC, as the
    /// reader now requires (#1119).
    fn finalize_gpt(sectors: &mut alloc::vec::Vec<[u8; 512]>, num_entries: u32) {
        let last = (sectors.len() - 1) as u64;
        let bytes = num_entries as usize * 128;
        let mut entries = alloc::vec::Vec::with_capacity(bytes);
        let mut left = bytes;
        let mut lba = 2usize;
        while left > 0 {
            let n = left.min(512);
            entries.extend_from_slice(&sectors[lba][..n]);
            left -= n;
            lba += 1;
        }
        let entries_crc = crate::fs::crc32::crc32(&entries);
        let h = &mut sectors[1];
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&1u64.to_le_bytes());
        h[32..40].copy_from_slice(&last.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(last.saturating_sub(33)).to_le_bytes());
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&num_entries.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        h[16..20].fill(0);
        let crc = crate::fs::crc32::crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
    }

    fn gpt_image(entries: usize) -> alloc::vec::Vec<[u8; 512]> {
        let mut sectors = alloc::vec![[0u8; 512]; 32];
        let h = &mut sectors[1];
        h[0..8].copy_from_slice(b"EFI PART");
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&(entries as u32).to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        for i in 0..entries {
            let sector = 2 + i / 4;
            let off = (i % 4) * 128;
            let e = &mut sectors[sector];
            e[off..off + 16].copy_from_slice(&PART_TYPE_NEODOS);
            e[off + 16..off + 32].copy_from_slice(&[i as u8; 16]);
            e[off + 32..off + 40].copy_from_slice(&(100 + i as u64).to_le_bytes());
            e[off + 40..off + 48].copy_from_slice(&(200 + i as u64).to_le_bytes());
            e[off + 48..off + 56].copy_from_slice(&(i as u64).to_le_bytes());
            let name = ['P' as u16, b'0' as u16 + i as u16];
            for (j, ch) in name.iter().enumerate() {
                e[off + 56 + j * 2..off + 58 + j * 2].copy_from_slice(&ch.to_le_bytes());
            }
        }
        finalize_gpt(&mut sectors, entries as u32);
        sectors
    }

    crate::test_case!("storage_lists_disks_and_all_partitions", {
        crate::test_true!(MAX_PARTITIONS >= 6);
        let dev_id = crate::fs::fsck::register_test_device(gpt_image(6));
        let mut disks = [DiskInfo {
            index: 0, sector_size: 0, num_sectors: 0, name_len: 0, name: [0; 31],
        }; 8];
        let n = list_disks(&mut disks);
        crate::test_true!(n >= 1);
        crate::test_true!(disks[..n].iter().any(|d| d.index == dev_id as u32));

        let mut parts = [PartitionInfo {
            disk: 0, number: 0, base_lba: 0, sector_count: 0,
            type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
        }; 8];
        crate::test_eq!(list_partitions(dev_id as u32, &mut parts), 6);
        for i in 0..6 {
            crate::test_eq!(parts[i].number, i as u32);
            crate::test_eq!(parts[i].base_lba, 100 + i as u64);
            crate::test_eq!(parts[i].sector_count, 101);
            crate::test_eq!(parts[i].unique_guid, [i as u8; 16]);
            crate::test_eq!(parts[i].attributes, i as u64);
            let first = u16::from_le_bytes([parts[i].name[0], parts[i].name[1]]);
            crate::test_eq!(first, 'P' as u16);
            let digit = u16::from_le_bytes([parts[i].name[2], parts[i].name[3]]);
            crate::test_eq!(digit, b'0' as u16 + i as u16);
        }
        crate::test_eq!(list_partitions(dev_id as u32, &mut parts[..3]), 3);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_no_gpt_returns_no_partitions", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 16]);
        let mut parts = [PartitionInfo {
            disk: 0, number: 0, base_lba: 0, sector_count: 0,
            type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
        }; 2];
        crate::test_eq!(list_partitions(dev_id as u32, &mut parts), 0);
        crate::test_eq!(list_partitions(0xFFFF_FFFF, &mut parts), 0);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_lists_mounted_volumes_and_mounts", {
        let mut volumes = [VolumeInfo {
            letter: 0, disk: 0, partition: 0, fs_type: [0; 8], label_len: 0,
            label: [0; 31], total_sectors: 0,
        }; 8];
        let n = list_volumes(&mut volumes);
        crate::test_true!(n >= 1);
        crate::test_true!(volumes[..n].iter().any(|v| v.letter == b'C'));

        let mut mounts = [MountInfo {
            letter: 0, fs_type: [0; 8], device_len: 0, device: [0; 63],
        }; 4];
        let n = list_mounts(&mut mounts);
        crate::test_true!(n >= 1);
        let c = mounts[..n].iter().find(|m| m.letter == b'C').unwrap();
        crate::test_true!(c.device_len > 0);
        crate::test_eq!(&c.fs_type[..2], b"NE");
    });

    crate::test_case!("storage_probes_unmounted_volumes", {
        // GPT with two partitions: NE2 at LBA 8 and FAT32 at LBA 64.
        let mut sectors = alloc::vec![[0u8; 512]; 128];
        sectors[1][0..8].copy_from_slice(b"EFI PART");
        sectors[1][72..80].copy_from_slice(&2u64.to_le_bytes());
        sectors[1][80..84].copy_from_slice(&2u32.to_le_bytes());
        sectors[1][84..88].copy_from_slice(&128u32.to_le_bytes());
        for (i, start) in [8u64, 64u64].iter().enumerate() {
            let off = i * 128;
            let e = &mut sectors[2];
            e[off..off + 16].copy_from_slice(&crate::fs::vfs::gpt::PART_TYPE_NEODOS);
            e[off + 32..off + 40].copy_from_slice(&start.to_le_bytes());
            e[off + 40..off + 48].copy_from_slice(&(start + 7).to_le_bytes());
        }
        // NE2 superblock at LBA 8.
        sectors[8][0..4].copy_from_slice(&0x0032_454Eu32.to_le_bytes());
        sectors[8][32..40].copy_from_slice(&100u64.to_le_bytes());
        sectors[8][56] = 5;
        sectors[8][57..62].copy_from_slice(b"UNMNT");
        // FAT32 boot sector at LBA 64.
        sectors[64][32..36].copy_from_slice(&2000u32.to_le_bytes());
        sectors[64][71..82].copy_from_slice(b"FATVOL     ");
        sectors[64][82..90].copy_from_slice(b"FAT32   ");
        sectors[64][510] = 0x55;
        sectors[64][511] = 0xAA;
        finalize_gpt(&mut sectors, 2);

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let mut volumes = [VolumeInfo {
            letter: 0, disk: 0, partition: 0, fs_type: [0; 8], label_len: 0,
            label: [0; 31], total_sectors: 0,
        }; 32];
        let n = list_volumes(&mut volumes);
        let ne2 = volumes[..n].iter().find(|v| v.disk == dev_id as u32 && v.partition == 0).unwrap();
        crate::test_eq!(&ne2.fs_type[..3], b"NE2");
        crate::test_eq!(&ne2.label[..ne2.label_len as usize], b"UNMNT");
        crate::test_eq!(ne2.total_sectors, 800);
        crate::test_eq!(ne2.letter, 0);

        let fat = volumes[..n].iter().find(|v| v.disk == dev_id as u32 && v.partition == 1).unwrap();
        crate::test_eq!(&fat.fs_type[..5], b"FAT32");
        crate::test_eq!(&fat.label[..fat.label_len as usize], b"FATVOL");
        crate::test_eq!(fat.total_sectors, 2000);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_mount_assign_unmount_partition", {
        // GPT with one FAT32 partition at LBA 8.
        let mut sectors = alloc::vec![[0u8; 512]; 512];
        sectors[1][0..8].copy_from_slice(b"EFI PART");
        sectors[1][72..80].copy_from_slice(&2u64.to_le_bytes());
        sectors[1][80..84].copy_from_slice(&1u32.to_le_bytes());
        sectors[1][84..88].copy_from_slice(&128u32.to_le_bytes());
        sectors[2][0..16].copy_from_slice(&crate::fs::vfs::gpt::PART_TYPE_NEODOS);
        sectors[2][32..40].copy_from_slice(&8u64.to_le_bytes());
        sectors[2][40..48].copy_from_slice(&250u64.to_le_bytes());
        // FAT32 boot sector at LBA 8.
        sectors[8][11..13].copy_from_slice(&512u16.to_le_bytes());
        sectors[8][13] = 1; // sectors/cluster
        sectors[8][14..16].copy_from_slice(&1u16.to_le_bytes());
        sectors[8][16] = 1;
        sectors[8][32..36].copy_from_slice(&200u32.to_le_bytes());
        sectors[8][36..40].copy_from_slice(&1u32.to_le_bytes());
        sectors[8][44..48].copy_from_slice(&2u32.to_le_bytes());
        sectors[8][82..90].copy_from_slice(b"FAT32   ");
        sectors[8][510] = 0x55;
        sectors[8][511] = 0xAA;
        finalize_gpt(&mut sectors, 1);

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let letter = mount_partition(dev_id as u32, 0, Some('D')).unwrap();
        crate::test_eq!(letter, 'D');
        crate::test_true!(crate::globals::with_vfs(|vfs| vfs.drives[3].is_some()));
        crate::test_true!(crate::fs::vfs::mount::with_mount_manager(|m| m.find_by_letter('D').is_some()));
        crate::test_true!(crate::object::namespace::ob_has_symlink("\\DosDevices\\D:"));

        assign_letter('D', 'E').unwrap();
        crate::test_true!(crate::globals::with_vfs(|vfs| vfs.drives[3].is_none()));
        crate::test_true!(crate::globals::with_vfs(|vfs| vfs.drives[4].is_some()));
        crate::test_true!(crate::object::namespace::ob_has_symlink("\\DosDevices\\E:"));

        unmount_letter('E').unwrap();
        crate::test_true!(crate::globals::with_vfs(|vfs| vfs.drives[4].is_none()));
        crate::test_true!(!crate::object::namespace::ob_has_symlink("\\DosDevices\\E:"));

        crate::test_eq!(unmount_letter('E'), Err(MountError::NotFound));
        crate::test_eq!(mount_partition(dev_id as u32, 9, Some('D')), Err(MountError::NotFound));
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_formats_ne2_partition", {
        let mut sectors = alloc::vec![[0u8; 512]; 1024];
        sectors[1][0..8].copy_from_slice(b"EFI PART");
        sectors[1][72..80].copy_from_slice(&2u64.to_le_bytes());
        sectors[1][80..84].copy_from_slice(&1u32.to_le_bytes());
        sectors[1][84..88].copy_from_slice(&128u32.to_le_bytes());
        sectors[2][0..16].copy_from_slice(&crate::fs::vfs::gpt::PART_TYPE_NEODOS);
        sectors[2][32..40].copy_from_slice(&8u64.to_le_bytes());
        sectors[2][40..48].copy_from_slice(&263u64.to_le_bytes());
        finalize_gpt(&mut sectors, 1);

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        crate::test_eq!(
            crate::storage::format_partition(dev_id as u32, 0, "DATA", FormatFs::NeoFs2, false, false),
            Ok(())
        );
        let probed = probe_partition(dev_id as u32, 8).unwrap();
        crate::test_eq!(&probed.fs_type[..3], b"NE2");
        crate::test_eq!(&probed.label[..probed.label_len as usize], b"DATA");
        crate::test_eq!(probed.total_sectors, 256);

        let info = crate::fs::vfs::partition::PartitionInfo::new(
            8, 256, crate::fs::vfs::gpt::PART_TYPE_NEODOS,
        );
        let io = crate::fs::vfs::io::IoStack::with_partition(
            dev_id, info, crate::fs::vfs::io::PageCacheLevel::L1,
        );
        crate::test_eq!(crate::fs::fsck::ne2::fsck_ne2(&io, false, false).errors, 0);

        let letter = mount_partition(dev_id as u32, 0, Some('F')).unwrap();
        crate::test_eq!(letter, 'F');
        // A mounted partition cannot be formatted.
        crate::test_eq!(
            format_partition(dev_id as u32, 0, "OTHER", FormatFs::NeoFs2, false, false),
            Err(FormatError::Busy)
        );
        unmount_letter('F').unwrap();

        crate::test_eq!(
            format_partition(dev_id as u32, 9, "X", FormatFs::NeoFs2, false, false),
            Err(FormatError::NotFound)
        );
        crate::test_eq!(
            format_partition(dev_id as u32, 0, "X", FormatFs::Fat32, false, false),
            Err(FormatError::NotSupported)
        );
        crate::test_eq!(
            format_partition(0, 0, "X", FormatFs::NeoFs2, false, false),
            Err(FormatError::Busy)
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_destructive_force_and_dry_run", {
        // Dry-run validates but must not touch the boot disk.
        crate::test_eq!(
            format_partition(0, 0, "X", FormatFs::NeoFs2, false, true),
            Err(FormatError::Busy)
        );
        crate::test_eq!(
            format_partition(0, 0, "X", FormatFs::NeoFs2, true, true),
            Ok(())
        );
        crate::test_eq!(
            create_partition(0, 1, 64, false, true),
            Err(PartitionOpError::Busy)
        );
        // Force cannot bypass a mounted volume (covered by partition_mounted
        // in the mount test); it only unlocks the system disk guard.
        crate::test_eq!(
            delete_partition(0, 0, false, true),
            Err(PartitionOpError::Busy)
        );
    });

    crate::test_case!("storage_format_blocks_referenced_disk", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            crate::fs::vfs::gpt::initialize_gpt(dev, 8192).unwrap();
            crate::fs::vfs::gpt::create_partition(
                dev,
                crate::fs::vfs::gpt::PART_TYPE_BASIC_DATA,
                64,
                false,
            )
            .unwrap();
            crate::fs::vfs::gpt::create_partition(
                dev,
                crate::fs::vfs::gpt::PART_TYPE_BASIC_DATA,
                64,
                false,
            )
            .unwrap();
        });
        // Simulate a mounted volume holding a device reference (#1111).
        let mut ref_holder = crate::fs::vfs::io::IoStack::new(dev_id);
        ref_holder.acquire();
        crate::test_eq!(
            crate::storage::format_partition(
                dev_id as u32, 1, "REF", FormatFs::NeoFs2, false, false
            ),
            Err(FormatError::Busy)
        );
        drop(ref_holder);
        crate::test_eq!(
            crate::storage::format_partition(
                dev_id as u32, 1, "REF", FormatFs::NeoFs2, false, false
            ),
            Ok(())
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_format_rejects_esp_without_force", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            crate::fs::vfs::gpt::initialize_gpt(dev, 8192).unwrap();
            crate::fs::vfs::gpt::create_partition(
                dev,
                crate::fs::vfs::gpt::PART_TYPE_ESP,
                64,
                false,
            )
            .unwrap();
        });
        crate::test_eq!(
            crate::storage::format_partition(
                dev_id as u32, 0, "ESP", FormatFs::NeoFs2, false, false
            ),
            Err(FormatError::Busy)
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("storage_scratch_disk_end_to_end", {
        // #500: discovery edges + crear -> formatear -> montar -> listar ->
        // desmontar -> borrar on one scratch RAM disk (never the boot disk).
        let dev_id = crate::fs::fsck::register_test_device(
            alloc::vec![[0u8; 512]; 16384],
        );
        let disk = dev_id as u32;
        let mut parts = [PartitionInfo {
            disk: 0, number: 0, base_lba: 0, sector_count: 0,
            type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
        }; 8];
        // Blank disk and a missing device.
        crate::test_eq!(list_partitions(disk, &mut parts), 0);
        crate::test_eq!(list_partitions(999, &mut parts), 0);

        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            crate::fs::vfs::gpt::initialize_gpt(dev, 16384).unwrap();
            // More entries than MAX_NEODOS_PARTITIONS (4).
            for _ in 0..6 {
                crate::fs::vfs::gpt::create_partition(
                    dev,
                    crate::fs::vfs::gpt::PART_TYPE_NEODOS,
                    1024,
                    false,
                )
                .unwrap();
            }
        });
        let mut many = [PartitionInfo {
            disk: 0, number: 0, base_lba: 0, sector_count: 0,
            type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
        }; 8];
        crate::test_eq!(list_partitions(disk, &mut many), 6);
        for (i, p) in many[..6].iter().enumerate() {
            crate::test_eq!(p.number, i as u32);
            crate::test_eq!(p.base_lba % 2048, 0);
        }
        // The caller buffer bounds the result.
        crate::test_eq!(list_partitions(disk, &mut many[..3]), 3);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            for i in 0..6 {
                crate::fs::vfs::gpt::delete_partition(dev, i, true, false, false).unwrap();
            }
        });
        crate::test_eq!(list_partitions(disk, &mut parts), 0);

        // Negative cases.
        crate::test_eq!(
            create_partition(999, 1, 64, true, false),
            Err(PartitionOpError::NotFound)
        );
        crate::test_eq!(
            create_partition(disk, 9, 64, true, false),
            Err(PartitionOpError::Invalid)
        );
        crate::test_eq!(
            delete_partition(disk, 99, true, false),
            Err(PartitionOpError::NotFound)
        );

        // End-to-end lifecycle on a fresh GPT entry.
        crate::test_eq!(create_partition(disk, 1, 4096, true, false), Ok(0));
        crate::test_eq!(list_partitions(disk, &mut parts), 1);
        crate::test_eq!(parts[0].number, 0);
        crate::test_eq!(parts[0].base_lba, 2048);

        crate::test_eq!(
            format_partition(disk, 0, "E2E", FormatFs::NeoFs2, true, false),
            Ok(())
        );
        let probed = probe_partition(disk, parts[0].base_lba).unwrap();
        crate::test_eq!(&probed.fs_type[..3], b"NE2");
        crate::test_eq!(&probed.label[..probed.label_len as usize], b"E2E");

        let mut vols = [VolumeInfo {
            letter: 0, disk: 0, partition: 0, fs_type: [0; 8],
            label_len: 0, label: [0; 31], total_sectors: 0,
        }; 8];
        let n = list_volumes(&mut vols);
        crate::test_true!(vols[..n].iter().any(|v| {
            v.letter == 0
                && v.disk == disk
                && v.partition == 0
                && &v.fs_type[..3] == b"NE2"
                && &v.label[..v.label_len as usize] == b"E2E"
        }));

        let letter = mount_partition(disk, 0, Some('G')).unwrap();
        crate::test_eq!(letter, 'G');
        crate::test_eq!(
            mount_partition(disk, 0, Some('H')),
            Err(MountError::Busy)
        );
        // #83 phase 1: the drive can be used through its own lock without the
        // global VFS lock.
        crate::test_eq!(
            crate::globals::with_drive('G', |fs| fs.fs_type()).unwrap(),
            "NE2"
        );
        crate::test_eq!(
            crate::globals::with_drive('G', |fs| fs.total_sectors()).unwrap(),
            4096
        );
        let mut mounts = [MountInfo {
            letter: 0, fs_type: [0; 8], device_len: 0, device: [0; 63],
        }; 8];
        let n = list_mounts(&mut mounts);
        crate::test_true!(mounts[..n].iter().any(|m| {
            m.letter == b'G'
                && &m.fs_type[..8] == b"NEODOSFS"
                && core::str::from_utf8(&m.device[..m.device_len as usize])
                    .map(|d| d.ends_with("Partition0"))
                    .unwrap_or(false)
        }));
        let mut vols = [VolumeInfo {
            letter: 0, disk: 0, partition: 0, fs_type: [0; 8],
            label_len: 0, label: [0; 31], total_sectors: 0,
        }; 8];
        let n = list_volumes(&mut vols);
        crate::test_true!(vols[..n].iter().any(|v| {
            v.letter == b'G' && &v.fs_type[..3] == b"NE2"
        }));

        crate::test_eq!(unmount_letter('G'), Ok(()));
        crate::test_eq!(delete_partition(disk, 0, true, false), Ok(()));
        crate::test_eq!(list_partitions(disk, &mut parts), 0);
        crate::test_eq!(
            format_partition(disk, 0, "E2E", FormatFs::NeoFs2, true, false),
            Err(FormatError::NotFound)
        );

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
