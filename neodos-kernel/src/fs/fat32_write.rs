//! Minimal in-place FAT32 file overwrite support.
//!
//! The ESP is mounted read-only for general package/app files, but the A/B
//! kernel updater needs to overwrite preallocated slot files (`kernel.elf`,
//! `kernelb.elf`) and the fixed 64-byte `slot.cfg`. This module only supports
//! overwriting existing files whose cluster chain is already allocated; it
//! never allocates, frees, creates, renames or removes files. Directory entry
//! sizes are updated so readers see the exact written length.

use alloc::vec::Vec;

use super::fat32::Fat32Driver;
use crate::fs::vfs::{VfsError, MODE_FILE as VFS_MODE_FILE};

const ENTRY_SIZE: usize = 32;
const SECTOR_SIZE: usize = 512;

struct EntryLoc {
    sector_lba: u32,
    offset: usize,
}

fn data_lba(drv: &Fat32Driver, cluster: u32) -> u32 {
    let spc = drv.boot_sector.sectors_per_cluster as u32;
    drv.boot_sector.data_start() + (cluster - 2) * spc
}

fn scan_for_file(drv: &Fat32Driver, target_cluster: u32) -> Option<EntryLoc> {
    let mut queue: Vec<u32> = Vec::new();
    queue.push(drv.boot_sector.root_cluster);
    let max_clusters = drv.data_clusters().max(1);
    let mut visited = 0u32;
    let mut dir_idx = 0usize;
    while dir_idx < queue.len() && queue.len() < 128 {
        let mut cluster = queue[dir_idx];
        dir_idx += 1;
        let mut chain_guard = 0u32;
        loop {
            if !drv.is_valid_cluster(cluster) || chain_guard > max_clusters {
                break;
            }
            chain_guard += 1;
            let lba = data_lba(drv, cluster);
            let spc = drv.boot_sector.sectors_per_cluster as u32;
            for sec_off in 0..spc {
                let Ok(sector) = drv.read_sector(lba + sec_off) else {
                    break;
                };
                for entry_off in (0..SECTOR_SIZE).step_by(ENTRY_SIZE) {
                    if sector[entry_off] == 0x00 {
                        break;
                    }
                    if sector[entry_off] == 0xE5 || sector[entry_off + 11] == 0x0F {
                        continue;
                    }
                    let attrs = sector[entry_off + 11];
                    if attrs & 0x08 != 0 {
                        // Volume label entry.
                        continue;
                    }
                    let array: &[u8; ENTRY_SIZE] = match sector[entry_off..entry_off + ENTRY_SIZE]
                        .try_into()
                    {
                        Ok(a) => a,
                        Err(_) => continue,
                    };
                    let Some(entry) = Fat32Driver::parse_entry(array) else {
                        continue;
                    };
                    if entry.is_directory {
                        let first = entry.name[0];
                        let second = entry.name[1];
                        if first == b'.' && (second == b' ' || second == b'.') {
                            continue;
                        }
                        if drv.is_valid_cluster(entry.cluster)
                            && !queue.iter().any(|c| *c == entry.cluster)
                        {
                            queue.push(entry.cluster);
                        }
                    } else if entry.cluster == target_cluster {
                        return Some(EntryLoc {
                            sector_lba: lba + sec_off,
                            offset: entry_off,
                        });
                    }
                }
            }
            let next = match drv.read_fat_entry(cluster) {
                Ok(v) => v,
                Err(_) => break,
            };
            if next >= 0x0FFF_FFF8 {
                break;
            }
            cluster = next;
        }
        if visited > max_clusters {
            break;
        }
        visited += 1;
    }
    None
}

pub(crate) fn write_existing(
    drv: &mut Fat32Driver,
    inode: u32,
    offset: u64,
    buf: &[u8],
) -> Result<usize, VfsError> {
    if buf.is_empty() {
        return Ok(0);
    }
    if !drv.is_valid_cluster(inode) {
        return Err(VfsError::PermissionDenied);
    }
    let Some(loc) = scan_for_file(drv, inode) else {
        return Err(VfsError::PermissionDenied);
    };
    let spc = drv.boot_sector.sectors_per_cluster as u32;
    if spc == 0 {
        return Err(VfsError::IOError);
    }
    let cluster_bytes = spc as u64 * SECTOR_SIZE as u64;
    let max_clusters = drv.data_clusters().max(1);
    let mut cluster = inode;
    let mut skip = offset / cluster_bytes;
    while skip > 0 {
        let next = drv.read_fat_entry(cluster).map_err(|_| VfsError::IOError)?;
        if next >= 0x0FFF_FFF8 {
            return Err(VfsError::NoSpace);
        }
        cluster = next;
        skip -= 1;
    }
    let data_start = drv.boot_sector.data_start();
    let mut pos_in_cluster = (offset % cluster_bytes) as usize;
    let mut written = 0usize;
    let mut clusters_used = 0u32;
    while written < buf.len() {
        if clusters_used > max_clusters {
            return Err(VfsError::IOError);
        }
        let base = data_start + (cluster - 2) * spc;
        while pos_in_cluster < cluster_bytes as usize && written < buf.len() {
            let sector_idx = (pos_in_cluster / SECTOR_SIZE) as u32;
            let in_sector = pos_in_cluster % SECTOR_SIZE;
            let remaining = buf.len() - written;
            // Bulk-write aligned full sectors in batches of up to 8 (the
            // block-layer DMA buffer is 4 KiB). Avoids a read-modify-write and
            // one AHCI command per 512-byte sector on multi-MB kernel slots.
            if in_sector == 0 && remaining >= SECTOR_SIZE {
                let sectors_left_in_cluster =
                    (cluster_bytes as usize - pos_in_cluster) / SECTOR_SIZE;
                let batch = (remaining / SECTOR_SIZE)
                    .min(sectors_left_in_cluster)
                    .min(8);
                if batch >= 1 {
                    let bytes = batch * SECTOR_SIZE;
                    drv.io_stack
                        .write_sectors((base + sector_idx) as u64, batch as u64, &buf[written..written + bytes])
                        .map_err(|_| VfsError::IOError)?;
                    written += bytes;
                    pos_in_cluster += bytes;
                    continue;
                }
            }
            let take = (SECTOR_SIZE - in_sector).min(remaining);
            let lba = base + sector_idx;
            let mut sector = drv.read_sector(lba).map_err(|_| VfsError::IOError)?;
            sector[in_sector..in_sector + take]
                .copy_from_slice(&buf[written..written + take]);
            drv.io_stack
                .write_sector(lba as u64, &sector)
                .map_err(|_| VfsError::IOError)?;
            written += take;
            pos_in_cluster += take;
        }
        if written < buf.len() {
            let next = drv.read_fat_entry(cluster).map_err(|_| VfsError::IOError)?;
            if next >= 0x0FFF_FFF8 {
                return Err(VfsError::NoSpace);
            }
            cluster = next;
            pos_in_cluster = 0;
            clusters_used += 1;
        }
    }
    // Update the directory entry's logical size to the exact file end.
    let mut dir_sector = drv
        .read_sector(loc.sector_lba)
        .map_err(|_| VfsError::IOError)?;
    let size_off = loc.offset + 28;
    let old_size = u32::from_le_bytes([
        dir_sector[size_off],
        dir_sector[size_off + 1],
        dir_sector[size_off + 2],
        dir_sector[size_off + 3],
    ]);
    let end = offset
        .checked_add(written as u64)
        .ok_or(VfsError::IOError)?
        .min(u32::MAX as u64) as u32;
    let new_size = if offset == 0 { end } else { old_size.max(end) };
    dir_sector[size_off..size_off + 4].copy_from_slice(&new_size.to_le_bytes());
    drv.io_stack
        .write_sector(loc.sector_lba as u64, &dir_sector)
        .map_err(|_| VfsError::IOError)?;
    drv.cache_meta(inode, VFS_MODE_FILE, new_size);
    Ok(written)
}

/// Read a byte range without copying the whole file prefix into a temp
/// allocation (the old FAT32 read path allocated `offset + len` per call,
/// making sequential multi-MB verification O(n^2)).
pub(crate) fn read_existing(
    drv: &Fat32Driver,
    inode: u32,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize, VfsError> {
    if inode == 0 || buf.is_empty() {
        return Ok(0);
    }
    let max_read = match drv.cached_meta(inode) {
        Some((_, size)) => {
            if offset >= size as u64 {
                return Ok(0);
            }
            ((size as u64 - offset) as usize).min(buf.len())
        }
        None => buf.len(),
    };
    if !drv.is_valid_cluster(inode) {
        return Err(VfsError::IOError);
    }
    if max_read == 0 {
        return Ok(0);
    }
    let spc = drv.boot_sector.sectors_per_cluster as u32;
    if spc == 0 {
        return Err(VfsError::IOError);
    }
    let cluster_bytes = spc as u64 * SECTOR_SIZE as u64;
    let max_clusters = drv.data_clusters().max(1);
    let mut cluster = inode;
    let mut skip = offset / cluster_bytes;
    while skip > 0 {
        let next = drv.read_fat_entry(cluster).map_err(|_| VfsError::IOError)?;
        if next >= 0x0FFF_FFF8 {
            return Ok(0);
        }
        cluster = next;
        skip -= 1;
    }
    let data_start = drv.boot_sector.data_start();
    let mut pos_in_cluster = (offset % cluster_bytes) as usize;
    let mut done = 0usize;
    let mut clusters_used = 0u32;
    while done < max_read {
        if clusters_used > max_clusters {
            return Err(VfsError::IOError);
        }
        let base = data_start + (cluster - 2) * spc;
        while pos_in_cluster < cluster_bytes as usize && done < max_read {
            let sector_idx = (pos_in_cluster / SECTOR_SIZE) as u32;
            let in_sector = pos_in_cluster % SECTOR_SIZE;
            let remaining = max_read - done;
            if in_sector == 0 && remaining >= SECTOR_SIZE {
                let sectors_left = (cluster_bytes as usize - pos_in_cluster) / SECTOR_SIZE;
                let batch = (remaining / SECTOR_SIZE).min(sectors_left).min(8);
                if batch >= 1 {
                    let bytes = batch * SECTOR_SIZE;
                    let mut bounce = [0u8; 8 * SECTOR_SIZE];
                    drv.read_sectors(base + sector_idx, batch as u32, &mut bounce[..bytes])
                        .map_err(|_| VfsError::IOError)?;
                    buf[done..done + bytes].copy_from_slice(&bounce[..bytes]);
                    done += bytes;
                    pos_in_cluster += bytes;
                    continue;
                }
            }
            let take = (SECTOR_SIZE - in_sector).min(remaining);
            let mut sector = [0u8; SECTOR_SIZE];
            drv.read_sectors(base + sector_idx, 1, &mut sector)
                .map_err(|_| VfsError::IOError)?;
            buf[done..done + take].copy_from_slice(&sector[in_sector..in_sector + take]);
            done += take;
            pos_in_cluster += take;
        }
        if done < max_read {
            let next = drv.read_fat_entry(cluster).map_err(|_| VfsError::IOError)?;
            if next >= 0x0FFF_FFF8 {
                break;
            }
            cluster = next;
            pos_in_cluster = 0;
            clusters_used += 1;
        }
    }
    Ok(done)
}
