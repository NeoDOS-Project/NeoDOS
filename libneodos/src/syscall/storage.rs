//! Storage Management read model (#493/#494).
//!
//! All entries start with `{version, size}`, so consumers can grow the structs
//! without breaking older callers. The kernel fills as many entries as fit in
//! the caller buffer and returns the number of bytes written.

use super::{sys_ob_query_info, ObInfoClass, EINVAL};

pub const STORAGE_VERSION: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StorageDisk {
    pub version: u32,
    pub size: u32,
    pub index: u32,
    pub sector_size: u32,
    pub num_sectors: u64,
    pub name_len: u8,
    pub name: [u8; 31],
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StoragePartition {
    pub version: u32,
    pub size: u32,
    pub disk: u32,
    pub number: u32,
    pub base_lba: u64,
    pub sector_count: u64,
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub attributes: u64,
    pub name: [u8; 72],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StorageVolume {
    pub version: u32,
    pub size: u32,
    pub disk: u32,
    pub partition: u32,
    pub letter: u8,
    pub _pad0: [u8; 3],
    pub fs_type: [u8; 8],
    pub label_len: u8,
    pub label: [u8; 31],
    pub total_sectors: u64,
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StorageMount {
    pub version: u32,
    pub size: u32,
    pub letter: u8,
    pub _pad0: [u8; 3],
    pub fs_type: [u8; 8],
    pub device_len: u8,
    pub device: [u8; 63],
    pub _pad1: [u8; 4],
}

fn as_bytes<T>(out: &mut [T]) -> &mut [u8] {
    unsafe {
        core::slice::from_raw_parts_mut(
            out.as_mut_ptr() as *mut u8,
            core::mem::size_of::<T>() * out.len(),
        )
    }
}

fn count<T>(bytes: usize) -> usize {
    let size = core::mem::size_of::<T>();
    if size == 0 { 0 } else { bytes / size }
}

pub fn storage_list_disks(fd: u8, out: &mut [StorageDisk]) -> Result<usize, i64> {
    let n = sys_ob_query_info(fd, ObInfoClass::StorageDisks, as_bytes(out))?;
    Ok(count::<StorageDisk>(n))
}

pub fn storage_list_partitions(fd: u8, disk: u32, out: &mut [StoragePartition]) -> Result<usize, i64> {
    let bytes = as_bytes(out);
    if bytes.len() < 4 {
        return Err(EINVAL);
    }
    bytes[0..4].copy_from_slice(&disk.to_le_bytes());
    let n = sys_ob_query_info(fd, ObInfoClass::StoragePartitions, bytes)?;
    Ok(count::<StoragePartition>(n))
}

pub fn storage_list_volumes(fd: u8, out: &mut [StorageVolume]) -> Result<usize, i64> {
    let n = sys_ob_query_info(fd, ObInfoClass::StorageVolumes, as_bytes(out))?;
    Ok(count::<StorageVolume>(n))
}

pub fn storage_list_mounts(fd: u8, out: &mut [StorageMount]) -> Result<usize, i64> {
    let n = sys_ob_query_info(fd, ObInfoClass::StorageMounts, as_bytes(out))?;
    Ok(count::<StorageMount>(n))
}

/// Helpers to turn the fixed arrays into `&str` (trimmed at NUL).
pub fn storage_str(buf: &[u8]) -> &str {
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    core::str::from_utf8(&buf[..end]).unwrap_or("")
}
