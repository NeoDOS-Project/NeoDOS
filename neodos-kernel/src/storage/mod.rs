//! Storage Management read model (NEODISK #493/#494).
//!
//! First layer of the Storage Management API: a versionable, allocation-free
//! view of disks and GPT partitions for Ring 0 consumers and future Ob info
//! classes. Volumes/mounts and mutations (format, GPT edit, mount/unmount)
//! land on top of it.

use crate::fs::vfs::gpt::{self, MAX_GPT_ENTRIES};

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
    pub letter: u8,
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

/// Mounted volumes (letter, fs type, label, total sectors). Unmounted
/// partitions are not probed yet (#494).
pub fn list_volumes(out: &mut [VolumeInfo]) -> usize {
    let mut n = 0usize;
    crate::globals::with_vfs(|vfs| {
        crate::fs::vfs::mount::with_mount_manager(|mgr| {
            for m in mgr.iter() {
                if n >= out.len() { break; }
                let Some(idx) = crate::fs::vfs::Vfs::drive_index(
                    m.name.chars().next().unwrap_or('?')
                ) else { continue; };
                let Some(fs) = vfs.drives[idx].as_mut() else { continue; };
                let label = fs.volume_label().unwrap_or_default();
                let label_bytes = label.as_bytes();
                let label_len = label_bytes.len().min(31);
                let fs_name = fs.fs_type().as_bytes();
                let fs_len = fs_name.len().min(8);
                let mut info = VolumeInfo {
                    letter: (b'A' + idx as u8),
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

/// Maximum entries a caller-sized buffer can receive.
pub const MAX_PARTITIONS: usize = MAX_GPT_ENTRIES;

pub fn register_tests() {
    use crate::fs::vfs::gpt::PART_TYPE_NEODOS;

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
            letter: 0, fs_type: [0; 8], label_len: 0, label: [0; 31], total_sectors: 0,
        }; 4];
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
}
