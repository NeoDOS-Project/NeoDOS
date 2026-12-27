#![allow(dead_code)]

use alloc::vec::Vec;
use crate::drivers::block::BlockDevice;

const GPT_SIGNATURE: [u8; 8] = *b"EFI PART";
pub const PART_TYPE_NEODOS: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44,
    0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

/// GUID for EFI System Partition (ESP / FAT32)
pub const PART_TYPE_ESP: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11,
    0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

pub const PART_TYPE_MSR: [u8; 16] = [
    0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D,
    0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE,
];
pub const PART_TYPE_RECOVERY: [u8; 16] = [
    0xA4, 0xBB, 0x94, 0xDE, 0xD1, 0x06, 0x40, 0x4D,
    0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC,
];
pub const PART_TYPE_BASIC_DATA: [u8; 16] = [
    0xEB, 0xD0, 0xA0, 0xA2, 0xB9, 0xE5, 0x44, 0x33,
    0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

pub const MAX_NEODOS_PARTITIONS: usize = 4;
pub const GPT_ENTRY_SIZE: u32 = 128;
const GPT_ALIGN_SECTORS: u64 = 2048; // 1 MiB

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GptError {
    Invalid,
    NotFound,
    NoSpace,
    Busy,
    Io,
}

#[derive(Clone, Copy)]
pub struct GptHeader {
    pub revision: u32,
    pub header_size: u32,
    pub current_lba: u64,
    pub backup_lba: u64,
    pub first_usable: u64,
    pub last_usable: u64,
    pub disk_guid: [u8; 16],
    pub entries_lba: u64,
    pub num_entries: u32,
    pub entry_size: u32,
    pub entries_crc: u32,
}
pub const MAX_GPT_ENTRIES: usize = 128;

/// Full GPT entry (read model for NEODISK, #493/#494).
#[derive(Clone, Copy)]
pub struct GptEntry {
    pub number: u32,
    pub start_lba: u64,
    pub end_lba: u64,
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub attributes: u64,
    /// Raw UTF-16LE partition name (72 bytes).
    pub name: [u8; 72],
}

#[derive(Clone, Copy)]
pub struct GptPartition {
    pub start_lba: u64,
    pub end_lba: u64,
}

pub(crate) fn read_u64_le(buf: &[u8], offset: usize) -> Option<u64> {
    let arr: [u8; 8] = buf[offset..offset + 8].try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

pub(crate) fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let arr: [u8; 4] = buf[offset..offset + 4].try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

/// Validate the GPT partition-entry size from the header.
///
/// UEFI requires a power-of-two entry size that divides a 512-byte sector.
/// Anything else (0, 129, 513, 1024, ...) would make `512 / entry_size` zero
/// or leave a partial entry, so the whole table is rejected (#988).
fn valid_entry_size(size: u32) -> Option<u64> {
    let size = size as u64;
    if (128..=512).contains(&size) && 512 % size == 0 {
        Some(size)
    } else {
        None
    }
}

pub fn find_neodos_partition(dev: &mut dyn BlockDevice) -> Option<GptPartition> {
    let mut partitions = find_all_neodos_partitions(dev);
    partitions[0].take()
}

pub(crate) fn read_sector_from_dev(dev: &mut dyn BlockDevice, lba: u32) -> Result<[u8; 512], ()> {
    let saved_base = dev.base_lba();
    dev.set_base_lba(0);
    let result = dev.read_sector(lba as u64);
    dev.set_base_lba(saved_base);
    result
}

fn parse_header_sector(sector: &[u8; 512], expected_lba: u64) -> Option<GptHeader> {
    if &sector[0..8] != b"EFI PART" {
        return None;
    }
    let revision = read_u32_le(sector, 8)?;
    let header_size = read_u32_le(sector, 12)?;
    if !(92..=512).contains(&header_size) {
        return None;
    }
    let stored_crc = read_u32_le(sector, 16)?;
    let mut hdr = *sector;
    hdr[16..20].fill(0);
    if crate::fs::crc32::crc32(&hdr[..header_size as usize]) != stored_crc {
        return None;
    }
    let current_lba = read_u64_le(&hdr, 24)?;
    if current_lba != expected_lba {
        return None;
    }
    let entry_size = read_u32_le(&hdr, 84)?;
    valid_entry_size(entry_size)?;
    let num_entries = read_u32_le(&hdr, 80)?;
    if num_entries == 0
        || num_entries as usize * entry_size as usize > MAX_GPT_ENTRIES * 512
    {
        return None;
    }
    Some(GptHeader {
        revision,
        header_size,
        current_lba,
        backup_lba: read_u64_le(&hdr, 32)?,
        first_usable: read_u64_le(&hdr, 40)?,
        last_usable: read_u64_le(&hdr, 48)?,
        disk_guid: hdr[56..72].try_into().ok()?,
        entries_lba: read_u64_le(&hdr, 72)?,
        num_entries,
        entry_size,
        entries_crc: read_u32_le(&hdr, 88)?,
    })
}

/// Read and validate the GPT, preferring the primary header and falling back
/// to the backup copy. Both the header CRC and the entry-array CRC must match;
/// a torn primary (header published before/after entries, #1107) is then
/// recovered from the backup instead of parsed as valid (#1119).
fn read_valid_gpt<F>(mut read_sector: F, last_lba: u64) -> Option<(GptHeader, Vec<u8>)>
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let primary = read_sector(1).ok();

    if let Some(header_sector) = &primary {
        if let Some(header) = parse_header_sector(header_sector, 1) {
            if let Some(entries) = read_entries(|lba| read_sector(lba), &header) {
                return Some((header, entries));
            }
        }
    }

    // Backup header location: the primary header still names it even when its
    // CRC (or the primary entry table) is bad; otherwise use the last LBA.
    let mut candidates = [0u64; 2];
    let mut count = 0usize;
    if let Some(header_sector) = &primary {
        if let Some(lba) = read_u64_le(header_sector, 32) {
            candidates[count] = lba;
            count += 1;
        }
    }
    let last = last_lba.saturating_sub(1);
    if last > 1 && (count == 0 || candidates[0] != last) {
        candidates[count] = last;
        count += 1;
    }

    for &lba in candidates[..count].iter() {
        if lba < 2 || lba > u32::MAX as u64 {
            continue;
        }
        let Ok(sector) = read_sector(lba as u32) else { continue; };
        let Some(header) = parse_header_sector(&sector, lba) else { continue; };
        if let Some(entries) = read_entries(|l| read_sector(l), &header) {
            return Some((header, entries));
        }
    }
    None
}

/// Generic GPT parser that filters by any partition type GUID.
pub(crate) fn parse_gpt_filter<F>(
    mut read_sector: F,
    last_lba: u64,
    target_type: &[u8; 16],
) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS]
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let mut result = [None; MAX_NEODOS_PARTITIONS];
    let Some((header, entries)) = read_valid_gpt(&mut read_sector, last_lba) else {
        return result;
    };
    let entry_size = header.entry_size as usize;
    let num_entries = (header.num_entries as usize).min(MAX_GPT_ENTRIES);
    let mut found = 0usize;

    for i in 0..num_entries {
        if found >= MAX_NEODOS_PARTITIONS {
            break;
        }
        let offset = i * entry_size;
        if offset + 48 > entries.len() {
            break;
        }
        if &entries[offset..offset + 16] == target_type {
            let Some(start_lba) = read_u64_le(&entries, offset + 32) else { continue; };
            let Some(end_lba) = read_u64_le(&entries, offset + 40) else { continue; };
            // An inverted range is corrupt; skip it instead of letting
            // `end_lba - start_lba` underflow later (#988).
            if end_lba < start_lba {
                continue;
            }
            result[found] = Some(GptPartition { start_lba, end_lba });
            found += 1;
        }
    }
    result
}

fn parse_gpt<F>(read_sector: F, last_lba: u64) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS]
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    parse_gpt_filter(read_sector, last_lba, &PART_TYPE_NEODOS)
}

/// Enumerate every non-empty GPT entry (not just NeoDOS/ESP, no 4-entry cap).
pub(crate) fn parse_gpt_entries<F>(mut read_sector: F, last_lba: u64) -> Vec<GptEntry>
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let mut out = Vec::new();
    let Some((header, entries)) = read_valid_gpt(&mut read_sector, last_lba) else {
        return out;
    };
    let entry_size = header.entry_size as usize;
    let num_entries = (header.num_entries as usize).min(MAX_GPT_ENTRIES);

    for i in 0..num_entries {
        let offset = i * entry_size;
        if offset + 128 > entries.len() {
            break;
        }
        let type_guid: [u8; 16] = match entries[offset..offset + 16].try_into() {
            Ok(g) => g,
            Err(_) => continue,
        };
        if type_guid == [0u8; 16] {
            continue;
        }
        let Some(start_lba) = read_u64_le(&entries, offset + 32) else { continue; };
        let Some(end_lba) = read_u64_le(&entries, offset + 40) else { continue; };
        if end_lba < start_lba {
            continue;
        }
        let Some(attributes) = read_u64_le(&entries, offset + 48) else { continue; };
        let unique_guid: [u8; 16] = match entries[offset + 16..offset + 32].try_into() {
            Ok(g) => g,
            Err(_) => continue,
        };
        let mut name = [0u8; 72];
        name.copy_from_slice(&entries[offset + 56..offset + 128]);
        out.push(GptEntry {
            number: i as u32,
            start_lba,
            end_lba,
            type_guid,
            unique_guid,
            attributes,
            name,
        });
    }
    out
}

pub fn read_gpt_entries(dev: &mut dyn BlockDevice) -> Vec<GptEntry> {
    let last_lba = dev.num_sectors().unwrap_or(0);
    parse_gpt_entries(|lba| read_sector_from_dev(dev, lba), last_lba)
}

pub fn find_all_neodos_partitions(dev: &mut dyn BlockDevice) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS] {
    let last_lba = dev.num_sectors().unwrap_or(0);
    parse_gpt(|lba| read_sector_from_dev(dev, lba), last_lba)
}

/// Find all ESP (EFI System Partition) partitions matching the ESP GUID.
pub fn find_all_esp_partitions(dev: &mut dyn BlockDevice) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS] {
    let last_lba = dev.num_sectors().unwrap_or(0);
    parse_gpt_filter(|lba| read_sector_from_dev(dev, lba), last_lba, &PART_TYPE_ESP)
}

// ── Tests ──────────────────────────────────────────────────────────

fn fix_header_crc(header: &mut [u8; 512]) {
    header[16..20].fill(0);
    let size = read_u32_le(header, 12).unwrap_or(92) as usize;
    let crc = crate::fs::crc32::crc32(&header[..size]);
    header[16..20].copy_from_slice(&crc.to_le_bytes());
}

fn gpt_sector(entry_size: u32, start_lba: u64, end_lba: u64, part_type: &[u8; 16]) -> ([u8; 512], [u8; 512]) {
    let mut header = [0u8; 512];
    header[0..8].copy_from_slice(b"EFI PART");
    header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    header[12..16].copy_from_slice(&92u32.to_le_bytes());
    header[24..32].copy_from_slice(&1u64.to_le_bytes()); // current LBA
    header[32..40].copy_from_slice(&99u64.to_le_bytes()); // backup LBA
    header[72..80].copy_from_slice(&2u64.to_le_bytes()); // partition entries LBA
    header[80..84].copy_from_slice(&1u32.to_le_bytes()); // one entry
    header[84..88].copy_from_slice(&entry_size.to_le_bytes());

    let mut entry = [0u8; 512];
    entry[0..16].copy_from_slice(part_type);
    entry[32..40].copy_from_slice(&start_lba.to_le_bytes());
    entry[40..48].copy_from_slice(&end_lba.to_le_bytes());

    // One 128-byte entry at most; the CRC covers exactly the bytes the reader
    // would validate for the valid (128) case.
    let covered = if entry_size == 128 { 128 } else { 128 };
    let entries_crc = crate::fs::crc32::crc32(&entry[..covered]);
    header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    fix_header_crc(&mut header);
    (header, entry)
}

fn parse_with(header: [u8; 512], entry: [u8; 512]) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS] {
    parse_gpt_filter(
        |lba| match lba {
            1 => Ok(header),
            2 => Ok(entry),
            _ => Err(()),
        },
        100,
        &PART_TYPE_NEODOS,
    )
}

pub fn register_gpt_tests() {
    crate::test_case!("gpt_valid_table_still_parses", {
        let (h, e) = gpt_sector(128, 2048, 4096, &PART_TYPE_NEODOS);
        let parts = parse_with(h, e);
        let p = parts[0].unwrap();
        crate::test_eq!(p.start_lba, 2048);
        crate::test_eq!(p.end_lba, 4096);
    });

    crate::test_case!("gpt_rejects_bad_entry_size", {
        // 0, 129, 513 and 1024 all used to reach `512 / entry_size == 0`
        // (panic) or an inconsistent offset (#988).
        for size in [0u32, 129, 513, 1024] {
            let (h, e) = gpt_sector(size, 2048, 4096, &PART_TYPE_NEODOS);
            let parts = parse_with(h, e);
            crate::test_true!(parts[0].is_none());
        }
    });

    crate::test_case!("gpt_rejects_inverted_range", {
        let (h, e) = gpt_sector(128, 4096, 2048, &PART_TYPE_NEODOS);
        let parts = parse_with(h, e);
        crate::test_true!(parts[0].is_none());
    });

    crate::test_case!("gpt_entry_lba_overflow_rejected", {
        let (mut h, e) = gpt_sector(128, 2048, 4096, &PART_TYPE_NEODOS);
        h[72..80].copy_from_slice(&u64::MAX.to_le_bytes());
        fix_header_crc(&mut h);
        let parts = parse_with(h, e);
        crate::test_true!(parts[0].is_none());
    });

    crate::test_case!("gpt_read_falls_back_to_backup_header", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            create_partition(dev, PART_TYPE_NEODOS, 512, false).unwrap();
            // Tear the primary header CRC; the backup copy still lists the
            // partition (#1119).
            let mut header = dev.read_sector(1).unwrap();
            header[0] ^= 0xFF;
            dev.write_sector(1, &header).unwrap();
            let parts = find_all_neodos_partitions(dev);
            crate::test_eq!(parts[0].unwrap().start_lba, 2048);
            crate::test_eq!(parts[0].unwrap().end_lba, 2559);
            crate::test_eq!(read_gpt_entries(dev).len(), 1);
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_read_falls_back_to_backup_entries", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            create_partition(dev, PART_TYPE_NEODOS, 512, false).unwrap();
            // Valid primary header with a corrupted entry table: the entries
            // CRC fails and the backup table is used (#1119).
            dev.write_sector(2, &[0u8; 512]).unwrap();
            let parts = find_all_neodos_partitions(dev);
            crate::test_eq!(parts[0].unwrap().start_lba, 2048);
            crate::test_eq!(read_gpt_entries(dev).len(), 1);
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_read_rejects_when_both_copies_are_invalid", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            create_partition(dev, PART_TYPE_NEODOS, 64, false).unwrap();
            dev.write_sector(1, &[0u8; 512]).unwrap();
            dev.write_sector(8191, &[0u8; 512]).unwrap();
            crate::test_eq!(read_gpt_entries(dev).len(), 0);
            crate::test_true!(find_all_neodos_partitions(dev)[0].is_none());
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_write_create_delete_roundtrip", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            let slot = create_partition(dev, PART_TYPE_NEODOS, 512, false).unwrap();
            crate::test_eq!(slot, 0);
            let entries = read_gpt_entries(dev);
            crate::test_eq!(entries.len(), 1);
            crate::test_eq!(entries[0].number, 0);
            crate::test_eq!(entries[0].start_lba, 2048);
            crate::test_eq!(entries[0].end_lba, 2559);
            crate::test_eq!(entries[0].type_guid, PART_TYPE_NEODOS);
            // Backup header is valid and lists the same table.
            let backup = dev.read_sector(8191).unwrap();
            crate::test_eq!(&backup[0..8], b"EFI PART");

            delete_partition(dev, 0, false, false, false).unwrap();
            crate::test_eq!(read_gpt_entries(dev).len(), 0);
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_write_system_delete_requires_force", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            create_partition(dev, PART_TYPE_ESP, 128, false).unwrap();
            crate::test_eq!(delete_partition(dev, 0, false, true, false), Err(GptError::Busy));
            crate::test_true!(delete_partition(dev, 0, true, true, false).is_ok());
            crate::test_eq!(delete_partition(dev, 0, false, false, false), Err(GptError::NotFound));
            crate::test_true!(create_partition(dev, PART_TYPE_NEODOS, 9000, false).is_err());
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_delete_rejects_nonstandard_entry_size", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            let mut header = dev.read_sector(1).unwrap();
            header[84..88].copy_from_slice(&1u32.to_le_bytes());
            header[16..20].fill(0);
            let crc = crate::fs::crc32::crc32(&header[..92]);
            header[16..20].copy_from_slice(&crc.to_le_bytes());
            dev.write_sector(1, &header).unwrap();
            crate::test_eq!(
                delete_partition(dev, 1, true, false, false),
                Err(GptError::Invalid)
            );
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_writes_flush_the_device", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::fs::fsck::reset_test_flush_count();
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            create_partition(dev, PART_TYPE_NEODOS, 64, false).unwrap();
            delete_partition(dev, 0, true, false, false).unwrap();
            Ok::<(), &str>(())
        })
        .unwrap();
        crate::test_true!(crate::fs::fsck::test_flush_count() >= 3);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("gpt_write_dry_run_does_not_modify", {
        let dev_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 8192]);
        crate::globals::with_block_devices(|devs| {
            let dev = devs.get(dev_id).unwrap();
            initialize_gpt(dev, 8192).unwrap();
            crate::test_eq!(create_partition(dev, PART_TYPE_NEODOS, 64, true), Ok(0));
            crate::test_eq!(read_gpt_entries(dev).len(), 0);
            crate::test_eq!(create_partition(dev, PART_TYPE_NEODOS, 64, false), Ok(0));
            crate::test_eq!(read_gpt_entries(dev).len(), 1);
            crate::test_true!(delete_partition(dev, 0, false, false, true).is_ok());
            crate::test_eq!(read_gpt_entries(dev).len(), 1);
            crate::test_true!(delete_partition(dev, 0, false, false, false).is_ok());
            crate::test_eq!(read_gpt_entries(dev).len(), 0);
            Ok::<(), &str>(())
        })
        .unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}

// ── GPT read/write (#499) ───────────────────────────────────────────

fn read_gpt_header<F>(mut read_sector: F) -> Option<GptHeader>
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    parse_header_sector(&read_sector(1).ok()?, 1)
}

fn entries_bytes(header: &GptHeader) -> Option<usize> {
    let bytes = header.num_entries as usize * header.entry_size as usize;
    if bytes == 0 || bytes > 128 * 128 { return None; }
    Some(bytes)
}

fn read_entries<F>(mut read_sector: F, header: &GptHeader) -> Option<Vec<u8>>
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let bytes = entries_bytes(header)?;
    let sectors = (bytes + 511) / 512;
    let mut out = Vec::with_capacity(sectors * 512);
    for i in 0..sectors {
        let lba = header.entries_lba.checked_add(i as u64)?;
        if lba > u32::MAX as u64 { return None; }
        let s = read_sector(lba as u32).ok()?;
        out.extend_from_slice(&s);
    }
    out.truncate(bytes);
    if crate::fs::crc32::crc32(&out) != header.entries_crc {
        return None;
    }
    Some(out)
}

fn write_headers(
    dev: &mut dyn BlockDevice,
    header: &GptHeader,
    entries: &[u8],
) -> Result<(), GptError> {
    let bytes = entries_bytes(header).ok_or(GptError::Invalid)?;
    if entries.len() != bytes {
        return Err(GptError::Invalid);
    }
    let entries_crc = crate::fs::crc32::crc32(entries);
    let entries_sectors = (bytes + 511) / 512;
    let backup_entries_lba = header
        .backup_lba
        .checked_sub(entries_sectors as u64)
        .ok_or(GptError::Invalid)?;

    // Build both header sectors before touching the disk.
    let mut sector = [0u8; 512];
    sector[0..8].copy_from_slice(b"EFI PART");
    sector[8..12].copy_from_slice(&header.revision.to_le_bytes());
    sector[12..16].copy_from_slice(&header.header_size.to_le_bytes());
    sector[24..32].copy_from_slice(&1u64.to_le_bytes());
    sector[32..40].copy_from_slice(&header.backup_lba.to_le_bytes());
    sector[40..48].copy_from_slice(&header.first_usable.to_le_bytes());
    sector[48..56].copy_from_slice(&header.last_usable.to_le_bytes());
    sector[56..72].copy_from_slice(&header.disk_guid);
    sector[72..80].copy_from_slice(&header.entries_lba.to_le_bytes());
    sector[80..84].copy_from_slice(&header.num_entries.to_le_bytes());
    sector[84..88].copy_from_slice(&header.entry_size.to_le_bytes());
    sector[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let crc = crate::fs::crc32::crc32(&sector[..header.header_size as usize]);
    sector[16..20].copy_from_slice(&crc.to_le_bytes());

    let mut backup = sector;
    backup[24..32].copy_from_slice(&header.backup_lba.to_le_bytes());
    backup[32..40].copy_from_slice(&1u64.to_le_bytes());
    backup[72..80].copy_from_slice(&backup_entries_lba.to_le_bytes());
    backup[16..20].fill(0);
    let crc = crate::fs::crc32::crc32(&backup[..header.header_size as usize]);
    backup[16..20].copy_from_slice(&crc.to_le_bytes());

    // Keep at least one complete, valid copy at every point. The primary table
    // is written before its header; the backup remains the old valid copy until
    // the primary is published. The backup is updated only afterwards.
    let write_entries = |dev: &mut dyn BlockDevice, base: u64| -> Result<(), GptError> {
        let mut chunk = [0u8; 512];
        for i in 0..entries_sectors as u64 {
            chunk.fill(0);
            let start = (i as usize) * 512;
            let end = (start + 512).min(entries.len());
            chunk[..end - start].copy_from_slice(&entries[start..end]);
            let lba = base.checked_add(i).ok_or(GptError::Invalid)?;
            dev.write_sector(lba, &chunk).map_err(|_| GptError::Io)?;
        }
        Ok(())
    };

    write_entries(dev, header.entries_lba)?;
    dev.flush().map_err(|_| GptError::Io)?;
    dev.write_sector(1, &sector).map_err(|_| GptError::Io)?;
    dev.flush().map_err(|_| GptError::Io)?;

    write_entries(dev, backup_entries_lba)?;
    dev.flush().map_err(|_| GptError::Io)?;
    dev.write_sector(header.backup_lba, &backup).map_err(|_| GptError::Io)?;
    dev.flush().map_err(|_| GptError::Io)?;

    // Protective MBR.
    let mut mbr = [0u8; 512];
    mbr[446] = 0x00; // not bootable
    mbr[450] = 0xEE; // GPT protective
    mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
    let sectors = header.last_usable.saturating_add(34).min(u32::MAX as u64) as u32;
    mbr[458..462].copy_from_slice(&sectors.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_sector(0, &mbr).map_err(|_| GptError::Io)?;
    dev.flush().map_err(|_| GptError::Io)?;
    Ok(())
}

/// Create an empty GPT (primary + backup + protective MBR) on a blank disk.
/// Used by tests and by the installer before adding partitions (#499).
pub fn initialize_gpt(dev: &mut dyn BlockDevice, num_sectors: u64) -> Result<(), GptError> {
    if num_sectors < 128 { return Err(GptError::Invalid); }
    let entries_bytes = 128 * GPT_ENTRY_SIZE as usize;
    let entries_sectors = (entries_bytes + 511) / 512;
    let backup_lba = num_sectors - 1;
    let last_usable = backup_lba
        .checked_sub(entries_sectors as u64 + 1)
        .ok_or(GptError::Invalid)?;
    let header = GptHeader {
        revision: 0x0001_0000,
        header_size: 92,
        current_lba: 1,
        backup_lba,
        first_usable: 2 + entries_sectors as u64,
        last_usable,
        disk_guid: [0u8; 16],
        entries_lba: 2,
        num_entries: 128,
        entry_size: GPT_ENTRY_SIZE,
        entries_crc: 0,
    };
    let entries = alloc::vec![0u8; entries_bytes];
    write_headers(dev, &header, &entries)
}

pub fn create_partition(
    dev: &mut dyn BlockDevice,
    type_guid: [u8; 16],
    size_sectors: u64,
    dry_run: bool,
) -> Result<u32, GptError> {
    let mut read = |lba: u32| dev.read_sector(lba as u64);
    let header = read_gpt_header(&mut read).ok_or(GptError::Invalid)?;
    let mut entries = read_entries(&mut read, &header).ok_or(GptError::Invalid)?;
    if header.entry_size != GPT_ENTRY_SIZE || size_sectors == 0 {
        return Err(GptError::Invalid);
    }
    if size_sectors > header.last_usable.saturating_sub(header.first_usable) {
        return Err(GptError::NoSpace);
    }

    let mut slot = None;
    let mut last_end = 0u64;
    for i in 0..header.num_entries as usize {
        let off = i * GPT_ENTRY_SIZE as usize;
        let kind = &entries[off..off + 16];
        let start = u64::from_le_bytes(entries[off + 32..off + 40].try_into().unwrap_or([0; 8]));
        let end = u64::from_le_bytes(entries[off + 40..off + 48].try_into().unwrap_or([0; 8]));
        if kind == [0u8; 16] {
            if slot.is_none() { slot = Some(i); }
        } else if end >= start && end > last_end {
            last_end = end;
        }
    }
    let slot = slot.ok_or(GptError::NoSpace)?;
    let aligned = if last_end == 0 {
        header.first_usable.max(GPT_ALIGN_SECTORS)
    } else {
        let next = last_end.saturating_add(1);
        next.div_ceil(GPT_ALIGN_SECTORS) * GPT_ALIGN_SECTORS
    };
    let start = aligned.max(header.first_usable);
    let end = start.checked_add(size_sectors - 1).ok_or(GptError::NoSpace)?;
    if end > header.last_usable { return Err(GptError::NoSpace); }

    let off = slot * GPT_ENTRY_SIZE as usize;
    let mut guid = [0u8; 16];
    if crate::random::fill(&mut guid).is_err() {
        let t = crate::hal::get_ticks();
        guid[..8].copy_from_slice(&t.to_le_bytes());
        guid[8..].copy_from_slice(&(slot as u64 + 1).to_le_bytes());
    }
    guid[6] = (guid[6] & 0x0F) | 0x40; // v4
    guid[8] = (guid[8] & 0x3F) | 0x80;
    entries[off..off + 16].copy_from_slice(&type_guid);
    entries[off + 16..off + 32].copy_from_slice(&guid);
    entries[off + 32..off + 40].copy_from_slice(&start.to_le_bytes());
    entries[off + 40..off + 48].copy_from_slice(&end.to_le_bytes());
    entries[off + 48..off + 56].fill(0);
    entries[off + 56..off + 128].fill(0);

    if !dry_run {
        write_headers(dev, &header, &entries)?;
    }
    Ok(slot as u32)
}

pub fn delete_partition(
    dev: &mut dyn BlockDevice,
    number: u32,
    force: bool,
    system_disk: bool,
    dry_run: bool,
) -> Result<(), GptError> {
    let mut read = |lba: u32| dev.read_sector(lba as u64);
    let header = read_gpt_header(&mut read).ok_or(GptError::Invalid)?;
    if header.entry_size != GPT_ENTRY_SIZE { return Err(GptError::Invalid); }
    let mut entries = read_entries(&mut read, &header).ok_or(GptError::Invalid)?;
    if number >= header.num_entries { return Err(GptError::NotFound); }
    if number as usize * GPT_ENTRY_SIZE as usize + 128 > entries.len() {
        return Err(GptError::Invalid);
    }
    let off = number as usize * GPT_ENTRY_SIZE as usize;
    let kind: [u8; 16] = entries[off..off + 16].try_into().map_err(|_| GptError::Invalid)?;
    if kind == [0u8; 16] { return Err(GptError::NotFound); }
    if !force && (kind == PART_TYPE_ESP || (system_disk && kind == PART_TYPE_NEODOS)) {
        return Err(GptError::Busy);
    }
    entries[off..off + 128].fill(0);
    if dry_run {
        Ok(())
    } else {
        write_headers(dev, &header, &entries)
    }
}

pub fn partition_type_code(guid: &[u8; 16]) -> u8 {
    if guid == &PART_TYPE_ESP { 0 }
    else if guid == &PART_TYPE_NEODOS { 1 }
    else if guid == &PART_TYPE_MSR { 2 }
    else if guid == &PART_TYPE_RECOVERY { 3 }
    else { 4 }
}

pub fn type_guid_for_code(code: u8) -> Option<[u8; 16]> {
    match code {
        0 => Some(PART_TYPE_ESP),
        1 => Some(PART_TYPE_NEODOS),
        2 => Some(PART_TYPE_MSR),
        3 => Some(PART_TYPE_RECOVERY),
        4 => Some(PART_TYPE_BASIC_DATA),
        _ => None,
    }
}
