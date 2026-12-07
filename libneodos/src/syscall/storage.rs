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

// Wire layout guards (#500): the kernel writes `version`/`size` in every
// entry, exactly like `ProcessSnapshot`, so a mismatch is rejected instead of
// being reinterpreted as a newer/older struct.
const _: () = {
    assert!(core::mem::size_of::<StorageDisk>() == 64);
    assert!(core::mem::size_of::<StoragePartition>() == 144);
    assert!(core::mem::size_of::<StorageVolume>() == 80);
    assert!(core::mem::size_of::<StorageMount>() == 88);
};

fn entry_ok(version: u32, size: u32, expected: usize) -> bool {
    version == STORAGE_VERSION && size as usize == expected
}

pub fn storage_list_disks(fd: u8, out: &mut [StorageDisk]) -> Result<usize, i64> {
    let n = sys_ob_query_info(fd, ObInfoClass::StorageDisks, as_bytes(out))?;
    let n = count::<StorageDisk>(n);
    for d in &out[..n] {
        if !entry_ok(d.version, d.size, core::mem::size_of::<StorageDisk>()) {
            return Err(EINVAL);
        }
    }
    Ok(n)
}

pub fn storage_list_partitions(fd: u8, disk: u32, out: &mut [StoragePartition]) -> Result<usize, i64> {
    let bytes = as_bytes(out);
    if bytes.len() < 4 {
        return Err(EINVAL);
    }
    bytes[0..4].copy_from_slice(&disk.to_le_bytes());
    let n = sys_ob_query_info(fd, ObInfoClass::StoragePartitions, bytes)?;
    let n = count::<StoragePartition>(n);
    for p in &out[..n] {
        if !entry_ok(p.version, p.size, core::mem::size_of::<StoragePartition>()) {
            return Err(EINVAL);
        }
    }
    Ok(n)
}

pub fn storage_list_volumes(fd: u8, out: &mut [StorageVolume]) -> Result<usize, i64> {
    let n = sys_ob_query_info(fd, ObInfoClass::StorageVolumes, as_bytes(out))?;
    let n = count::<StorageVolume>(n);
    for v in &out[..n] {
        if !entry_ok(v.version, v.size, core::mem::size_of::<StorageVolume>()) {
            return Err(EINVAL);
        }
    }
    Ok(n)
}

pub fn storage_list_mounts(fd: u8, out: &mut [StorageMount]) -> Result<usize, i64> {
    let n = sys_ob_query_info(fd, ObInfoClass::StorageMounts, as_bytes(out))?;
    let n = count::<StorageMount>(n);
    for m in &out[..n] {
        if !entry_ok(m.version, m.size, core::mem::size_of::<StorageMount>()) {
            return Err(EINVAL);
        }
    }
    Ok(n)
}

/// Helpers to turn the fixed arrays into `&str` (trimmed at NUL).
pub fn storage_str(buf: &[u8]) -> &str {
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    core::str::from_utf8(&buf[..end]).unwrap_or("")
}

fn mount_op(op: u8, letter: u8, target: u8, disk: u32, partition: u32) -> Result<u64, i64> {
    let mut buf = [0u8; 11];
    buf[0] = op;
    buf[1] = letter;
    buf[2] = target;
    buf[3..7].copy_from_slice(&disk.to_le_bytes());
    buf[7..11].copy_from_slice(&partition.to_le_bytes());
    let r = unsafe {
        ob_syscall_4!(43, 1u64, super::ObSetInfoClass::StorageMount as u32 as u64,
            buf.as_ptr() as u64, buf.len() as u64)
    };
    if r < 0 { Err(r) } else { Ok(r as u64) }
}

/// Mount partition `partition` of `disk`; `letter = 0` asks for auto-assign.
/// Returns the assigned drive letter.
pub fn storage_mount_partition(disk: u32, partition: u32, letter: u8) -> Result<u8, i64> {
    mount_op(0, letter, 0, disk, partition).map(|v| v as u8)
}

/// Unmount drive `letter` (`b'D'`).
pub fn storage_unmount(letter: u8) -> Result<(), i64> {
    mount_op(1, letter.to_ascii_uppercase(), 0, 0, 0).map(|_| ())
}

/// Move a mount from `from` to `to`.
pub fn storage_assign(from: u8, to: u8) -> Result<(), i64> {
    mount_op(2, from.to_ascii_uppercase(), to.to_ascii_uppercase(), 0, 0).map(|_| ())
}

/// Format a partition (#498). `fs`: 0 = NeoFS v2, 1 = FAT32 (unsupported).
/// Destructive: callers must confirm (`/YES`) before invoking.
pub fn storage_format(
    disk: u32,
    partition: u32,
    fs: u8,
    label: &str,
    force: bool,
    dry_run: bool,
) -> Result<(), i64> {
    let label = label.as_bytes();
    if label.len() > 32 {
        return Err(EINVAL);
    }
    let mut buf = [0u8; 43];
    buf[0..4].copy_from_slice(&disk.to_le_bytes());
    buf[4..8].copy_from_slice(&partition.to_le_bytes());
    buf[8] = fs;
    buf[9] = label.len() as u8;
    buf[10..10 + label.len()].copy_from_slice(label);
    buf[42] = (force as u8) | ((dry_run as u8) << 1);
    let r = unsafe {
        ob_syscall_4!(43, 1u64, super::ObSetInfoClass::StorageFormat as u32 as u64,
            buf.as_ptr() as u64, buf.len() as u64)
    };
    if r < 0 { Err(r) } else { Ok(()) }
}

/// Create a GPT partition (#499). `type`: 0 ESP, 1 NeoFS, 2 MSR,
/// 3 Recovery, 4 Basic data. Returns the partition number.
pub fn storage_create_partition(
    disk: u32,
    type_code: u8,
    size_sectors: u64,
    force: bool,
    dry_run: bool,
) -> Result<u32, i64> {
    let mut buf = [0u8; 20];
    buf[0] = 0;
    buf[1] = type_code;
    buf[2] = (force as u8) | ((dry_run as u8) << 1);
    buf[4..8].copy_from_slice(&disk.to_le_bytes());
    buf[12..20].copy_from_slice(&size_sectors.to_le_bytes());
    let r = unsafe {
        ob_syscall_4!(43, 1u64, super::ObSetInfoClass::StoragePartition as u32 as u64,
            buf.as_ptr() as u64, buf.len() as u64)
    };
    if r < 0 { Err(r) } else { Ok(r as u32) }
}

/// Delete a GPT partition (#499). ESP/system partitions need `force`.
pub fn storage_delete_partition(
    disk: u32,
    partition: u32,
    force: bool,
    dry_run: bool,
) -> Result<(), i64> {
    let mut buf = [0u8; 20];
    buf[0] = 1;
    buf[2] = (force as u8) | ((dry_run as u8) << 1);
    buf[4..8].copy_from_slice(&disk.to_le_bytes());
    buf[8..12].copy_from_slice(&partition.to_le_bytes());
    let r = unsafe {
        ob_syscall_4!(43, 1u64, super::ObSetInfoClass::StoragePartition as u32 as u64,
            buf.as_ptr() as u64, buf.len() as u64)
    };
    if r < 0 { Err(r) } else { Ok(()) }
}
