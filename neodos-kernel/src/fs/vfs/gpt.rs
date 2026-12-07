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

pub const MAX_NEODOS_PARTITIONS: usize = 4;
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

fn parse_gpt<F>(mut read_sector: F) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS]
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let mut result = [None; MAX_NEODOS_PARTITIONS];

    let gpt_header = match read_sector(1) {
        Ok(h) => h,
        Err(_) => return result,
    };
    if gpt_header[0..8] != GPT_SIGNATURE {
        return result;
    }

    let part_entry_lba = match read_u64_le(&gpt_header, 72) {
        Some(lba) => lba,
        None => return result,
    };
    let num_entries = match read_u32_le(&gpt_header, 80) {
        Some(n) => n.min(128),
        None => return result,
    };
    let entry_size = match read_u32_le(&gpt_header, 84).and_then(valid_entry_size) {
        Some(s) => s,
        None => return result,
    };

    let entries_per_sector = 512 / entry_size;
    let mut found = 0usize;

    for i in 0..num_entries {
        if found >= MAX_NEODOS_PARTITIONS {
            break;
        }
        let sector_idx = i as u64 / entries_per_sector;
        let offset_in_sector = (i as u64 % entries_per_sector) * entry_size;
        let lba = match part_entry_lba.checked_add(sector_idx) {
            Some(lba) if lba <= u32::MAX as u64 => lba,
            _ => return result,
        };

        let sector = match read_sector(lba as u32) {
            Ok(s) => s,
            Err(_) => return result,
        };
        let entry_offset = offset_in_sector as usize;

        if sector[entry_offset..entry_offset + 16] == PART_TYPE_NEODOS {
            let start_lba = match read_u64_le(&sector, entry_offset + 32) {
                Some(v) => v,
                None => return result,
            };
            let end_lba = match read_u64_le(&sector, entry_offset + 40) {
                Some(v) => v,
                None => return result,
            };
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

/// Enumerate every non-empty GPT entry (not just NeoDOS/ESP, no 4-entry cap).
pub(crate) fn parse_gpt_entries<F>(mut read_sector: F) -> Vec<GptEntry>
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let mut out = Vec::new();
    let header = match read_sector(1) {
        Ok(h) => h,
        Err(_) => return out,
    };
    if &header[0..8] != b"EFI PART" {
        return out;
    }
    let Some(part_entry_lba) = read_u64_le(&header, 72) else { return out; };
    let Some(num_entries) = read_u32_le(&header, 80) else { return out; };
    let num_entries = num_entries.min(MAX_GPT_ENTRIES as u32);
    let Some(entry_size) = read_u32_le(&header, 84).and_then(valid_entry_size) else { return out; };

    for i in 0..num_entries {
        let sector_idx = i as u64 * entry_size / 512;
        let offset_in_sector = (i as u64 * entry_size % 512) as usize;
        let Some(lba) = part_entry_lba.checked_add(sector_idx) else { continue; };
        if lba > u32::MAX as u64 { continue; }
        let Ok(sector) = read_sector(lba as u32) else { continue; };
        if offset_in_sector + 56 > 512 { continue; }
        let type_guid: [u8; 16] = match sector[offset_in_sector..offset_in_sector + 16].try_into() {
            Ok(g) => g,
            Err(_) => continue,
        };
        if type_guid == [0u8; 16] {
            continue;
        }
        let Some(start_lba) = read_u64_le(&sector, offset_in_sector + 32) else { continue; };
        let Some(end_lba) = read_u64_le(&sector, offset_in_sector + 40) else { continue; };
        if end_lba < start_lba {
            continue;
        }
        let Some(attributes) = read_u64_le(&sector, offset_in_sector + 48) else { continue; };
        let unique_guid: [u8; 16] = match sector[offset_in_sector + 16..offset_in_sector + 32].try_into() {
            Ok(g) => g,
            Err(_) => continue,
        };
        let mut name = [0u8; 72];
        name.copy_from_slice(&sector[offset_in_sector + 56..offset_in_sector + 128]);
        out.push(GptEntry {
            number: i,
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
    parse_gpt_entries(|lba| read_sector_from_dev(dev, lba))
}

pub fn find_all_neodos_partitions(dev: &mut dyn BlockDevice) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS] {
    parse_gpt(|lba| read_sector_from_dev(dev, lba))
}

/// Find all ESP (EFI System Partition) partitions matching the ESP GUID.
pub fn find_all_esp_partitions(dev: &mut dyn BlockDevice) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS] {
    parse_gpt_filter(|lba| read_sector_from_dev(dev, lba), &PART_TYPE_ESP)
}

/// Generic GPT parser that filters by any partition type GUID.
pub(crate) fn parse_gpt_filter<F>(mut read_sector: F, target_type: &[u8; 16]) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS]
where
    F: FnMut(u32) -> Result<[u8; 512], ()>,
{
    let mut result = [None; MAX_NEODOS_PARTITIONS];

    let gpt_header = match read_sector(1) {
        Ok(h) => h,
        Err(_) => return result,
    };
    if &gpt_header[0..8] != b"EFI PART" {
        return result;
    }

    let part_entry_lba = match read_u64_le(&gpt_header, 72) {
        Some(lba) => lba,
        None => return result,
    };
    let num_entries = match read_u32_le(&gpt_header, 80) {
        Some(n) => n.min(128),
        None => return result,
    };
    let entry_size = match read_u32_le(&gpt_header, 84).and_then(valid_entry_size) {
        Some(s) => s,
        None => return result,
    };

    let entries_per_sector = 512 / entry_size;
    let mut found = 0usize;

    for i in 0..num_entries {
        if found >= MAX_NEODOS_PARTITIONS {
            break;
        }
        let sector_idx = i as u64 / entries_per_sector;
        let offset_in_sector = (i as u64 % entries_per_sector) * entry_size;
        let lba = match part_entry_lba.checked_add(sector_idx) {
            Some(lba) if lba <= u32::MAX as u64 => lba,
            _ => return result,
        };

        let sector = match read_sector(lba as u32) {
            Ok(s) => s,
            Err(_) => return result,
        };
        let entry_offset = offset_in_sector as usize;

        if &sector[entry_offset..entry_offset + 16] == target_type {
            let start_lba = match read_u64_le(&sector, entry_offset + 32) {
                Some(v) => v,
                None => return result,
            };
            let end_lba = match read_u64_le(&sector, entry_offset + 40) {
                Some(v) => v,
                None => return result,
            };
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

// ── Tests ──────────────────────────────────────────────────────────

fn gpt_sector(entry_size: u32, start_lba: u64, end_lba: u64, part_type: &[u8; 16]) -> ([u8; 512], [u8; 512]) {
    let mut header = [0u8; 512];
    header[0..8].copy_from_slice(b"EFI PART");
    header[72..80].copy_from_slice(&2u64.to_le_bytes()); // partition entries LBA
    header[80..84].copy_from_slice(&1u32.to_le_bytes()); // one entry
    header[84..88].copy_from_slice(&entry_size.to_le_bytes());

    let mut entry = [0u8; 512];
    entry[0..16].copy_from_slice(part_type);
    entry[32..40].copy_from_slice(&start_lba.to_le_bytes());
    entry[40..48].copy_from_slice(&end_lba.to_le_bytes());
    (header, entry)
}

fn parse_with(header: [u8; 512], entry: [u8; 512]) -> [Option<GptPartition>; MAX_NEODOS_PARTITIONS] {
    parse_gpt_filter(
        |lba| match lba {
            1 => Ok(header),
            2 => Ok(entry),
            _ => Err(()),
        },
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
        let parts = parse_with(h, e);
        crate::test_true!(parts[0].is_none());
    });
}
