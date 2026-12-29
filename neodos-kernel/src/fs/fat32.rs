#![allow(dead_code)]

use crate::vfs::io::IoStack;
use crate::log::LogSubsys;

#[derive(Debug)]
pub enum Fat32Error {
    NotFat32,
    InvalidBootSector,
    NotFound,
    IsDirectory,
    NotDirectory,
}

#[derive(Clone, Copy)]
pub struct BootSector {
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u32,
    pub num_fats: u8,
    pub sectors_per_fat: u32,
    pub root_cluster: u32,
    pub volume_label: [u8; 11],
    pub total_sectors_32: u32,
    pub fs_info_sector: u16,
}

impl BootSector {
    pub fn from_bytes(data: &[u8; 512]) -> Option<Self> {
        if data[510] != 0x55 || data[511] != 0xAA {
            return None;
        }

        let fs_type = &data[82..90];
        if fs_type != b"FAT32   " {
            return None;
        }

        let bytes_per_sector = u16::from_le_bytes([data[11], data[12]]) as u32;
        if bytes_per_sector != 512 {
            return None;
        }

        Some(BootSector {
            bytes_per_sector,
            sectors_per_cluster: data[13],
            reserved_sectors: u16::from_le_bytes([data[14], data[15]]) as u32,
            num_fats: data[16],
            sectors_per_fat: u32::from_le_bytes([data[36], data[37], data[38], data[39]]),
            root_cluster: u32::from_le_bytes([data[44], data[45], data[46], data[47]]),
            volume_label: data[71..82].try_into().ok()?,
            total_sectors_32: u32::from_le_bytes([data[32], data[33], data[34], data[35]]),
            fs_info_sector: u16::from_le_bytes([data[48], data[49]]),
        })
    }

    pub fn data_start(&self) -> u32 {
        self.reserved_sectors + (self.num_fats as u32 * self.sectors_per_fat)
    }
}

pub struct DirEntry {
    pub name: [u8; 11],
    pub name_len: usize,
    pub is_directory: bool,
    pub cluster: u32,
    pub size: u32,
}

/// Direct-mapped inode metadata cache: `(inode, mode, size)`.
///
/// FAT32 inodes are the entry's start cluster and carry no size of their own;
/// `stat` used to answer 0 for every file (#974). `lookup`/`readdir` fill this
/// cache (FAT32 is read-only in this driver, so the metadata is immutable) and
/// `stat`/`read` consult it. Inode 0 is the root directory and is never cached.
const META_CACHE_LEN: usize = 512;

pub struct Fat32Driver {
    pub boot_sector: BootSector,
    pub(crate) io_stack: IoStack,
    pub(crate) meta_cache: [Option<(u32, u16, u32)>; META_CACHE_LEN],
}

impl Fat32Driver {
    pub fn new(io_stack: IoStack) -> Result<Self, Fat32Error> {
        let probe_lbas: &[u64] = if io_stack.partition.is_some() {
            &[0]
        } else {
            &[0, 2048]
        };

        for &probe_lba in probe_lbas {
            let sector = io_stack.read_sector(probe_lba).map_err(|_| Fat32Error::NotFound)?;
            if let Some(bs) = BootSector::from_bytes(&sector) {
                kinfo!(LogSubsys::Fat32, "Boot partition ready at LBA base={}", probe_lba);
                kdebug!(LogSubsys::Fat32, "  Clusters: {} sectors, FAT: {} sectors",
                    bs.sectors_per_cluster, bs.sectors_per_fat);
                kdebug!(LogSubsys::Fat32, "  Root cluster: {}", bs.root_cluster);
                return Ok(Fat32Driver {
                    boot_sector: bs,
                    io_stack,
                    meta_cache: [None; META_CACHE_LEN],
                });
            }
        }

        Err(Fat32Error::NotFat32)
    }

    pub(crate) fn cache_meta(&mut self, inode: u32, mode: u16, size: u32) {
        if inode == 0 {
            return;
        }
        self.meta_cache[inode as usize % META_CACHE_LEN] = Some((inode, mode, size));
    }

    fn cached_meta(&self, inode: u32) -> Option<(u16, u32)> {
        if inode == 0 {
            return None;
        }
        self.meta_cache[inode as usize % META_CACHE_LEN]
            .filter(|e| e.0 == inode)
            .map(|e| (e.1, e.2))
    }

    pub(crate) fn read_sector(&self, lba: u32) -> Result<[u8; 512], Fat32Error> {
        self.io_stack.read_sector(lba as u64).map_err(|_| Fat32Error::NotFound)
    }

    /// Number of addressable data clusters (cluster numbers start at 2).
    pub(crate) fn data_clusters(&self) -> u32 {
        let data_start = self.boot_sector.data_start();
        let sectors = self.boot_sector.total_sectors_32.saturating_sub(data_start);
        let spc = self.boot_sector.sectors_per_cluster as u32;
        if spc == 0 { 0 } else { sectors / spc }
    }

    /// Data cluster numbers are `2..2+data_clusters()`.
    pub(crate) fn is_valid_cluster(&self, cluster: u32) -> bool {
        cluster >= 2 && (cluster - 2) < self.data_clusters()
    }

    /// Inode 0 is the VFS root; map it to the FAT32 `root_cluster`.
    pub(crate) fn inode_to_cluster(&self, inode: u32) -> u32 {
        if inode == 0 { self.boot_sector.root_cluster } else { inode }
    }

    fn read_sectors(&self, lba: u32, count: u32, buf: &mut [u8]) -> Result<(), Fat32Error> {
        self.io_stack.read_sectors(lba as u64, count as u64, buf).map_err(|_| Fat32Error::NotFound)
    }

    pub(crate) fn read_fat_entry(&self, cluster: u32) -> Result<u32, Fat32Error> {
        self.read_fat_entry_from(0, cluster)
    }

    /// Read an entry from a specific FAT copy (`0..num_fats`).
    pub(crate) fn read_fat_entry_from(&self, fat: u8, cluster: u32) -> Result<u32, Fat32Error> {
        if fat >= self.boot_sector.num_fats {
            return Err(Fat32Error::NotFound);
        }
        let fat_start = self.boot_sector.reserved_sectors
            + fat as u32 * self.boot_sector.sectors_per_fat;
        let entry_offset = cluster * 4;
        let sector_idx = entry_offset / 512;
        let offset_in_sector = (entry_offset % 512) as usize;

        let sector = self.read_sector(fat_start + sector_idx)?;

        let val = u32::from_le_bytes([
            sector[offset_in_sector],
            sector[offset_in_sector + 1],
            sector[offset_in_sector + 2],
            sector[offset_in_sector + 3],
        ]);

        Ok(val & 0x0FFFFFFF)
    }

    /// Write a FAT entry to every FAT copy, preserving each copy's top four
    /// reserved bits (FAT32). Mirrored FATs must stay identical (#1046).
    pub(crate) fn write_fat_entry(&self, cluster: u32, value: u32) -> Result<(), Fat32Error> {
        let entry_offset = cluster * 4;
        let sector_idx = entry_offset / 512;
        let offset_in_sector = (entry_offset % 512) as usize;

        for fat in 0..self.boot_sector.num_fats {
            let fat_start = self.boot_sector.reserved_sectors
                + fat as u32 * self.boot_sector.sectors_per_fat;
            let mut sector = self.read_sector(fat_start + sector_idx)?;
            let existing = u32::from_le_bytes([
                sector[offset_in_sector],
                sector[offset_in_sector + 1],
                sector[offset_in_sector + 2],
                sector[offset_in_sector + 3],
            ]);
            let merged = (existing & 0xF000_0000) | (value & 0x0FFF_FFFF);
            sector[offset_in_sector..offset_in_sector + 4].copy_from_slice(&merged.to_le_bytes());
            self.io_stack
                .write_sector((fat_start + sector_idx) as u64, &sector)
                .map_err(|_| Fat32Error::NotFound)?;
        }
        Ok(())
    }

    /// Update the FAT32 FSInfo free-cluster count and next-free hint (#1046).
    /// Silently does nothing when the volume has no valid FSInfo sector.
    pub(crate) fn update_fsinfo(&self, free_count: u32, next_free: u32) {
        const FSINFO_LEAD: u32 = 0x4161_5252;
        const FSINFO_STRUCT: u32 = 0x6141_7272;
        const FSINFO_TRAIL: u32 = 0xAA55_0000;
        let sector_idx = self.boot_sector.fs_info_sector;
        if sector_idx == 0 || sector_idx as u32 >= self.boot_sector.reserved_sectors {
            return;
        }
        let mut write = |idx: u32| {
            let mut sector = match self.read_sector(idx) {
                Ok(s) => s,
                Err(_) => return,
            };
            if u32::from_le_bytes([sector[0], sector[1], sector[2], sector[3]]) != FSINFO_LEAD
                || u32::from_le_bytes([sector[484], sector[485], sector[486], sector[487]]) != FSINFO_STRUCT
                || u32::from_le_bytes([sector[508], sector[509], sector[510], sector[511]]) != FSINFO_TRAIL
            {
                return;
            }
            sector[488..492].copy_from_slice(&free_count.to_le_bytes());
            sector[492..496].copy_from_slice(&next_free.to_le_bytes());
            let _ = self.io_stack.write_sector(idx as u64, &sector);
        };
        write(sector_idx as u32);
        // Standard backup FSInfo sector (7) when it is inside the reserved area.
        if self.boot_sector.reserved_sectors > 7 && sector_idx != 7 {
            write(7);
        }
    }

    fn name_to_11byte(name: &[u8]) -> [u8; 11] {
        let mut raw = [0x20u8; 11];
        if let Some(dot) = name.iter().position(|&b| b == b'.') {
            let base = &name[..dot];
            let ext = &name[dot + 1..];
            let n = base.len().min(8);
            raw[..n].copy_from_slice(&base[..n]);
            let e = ext.len().min(3);
            raw[8..8 + e].copy_from_slice(&ext[..e]);
        } else {
            let n = name.len().min(8);
            raw[..n].copy_from_slice(&name[..n]);
        }
        for b in &mut raw {
            *b = b.to_ascii_uppercase();
        }
        raw
    }

    pub(crate) fn parse_entry(entry: &[u8; 32]) -> Option<DirEntry> {
        if entry[0] == 0x00 || entry[0] == 0xE5 {
            return None;
        }
        let attrs = entry[11];
        if attrs == 0x0F {
            return None;
        }

        let mut name = [0x20u8; 11];
        name.copy_from_slice(&entry[..11]);

        if name[0] == 0x20 {
            return None;
        }

        let cluster_high = u16::from_le_bytes([entry[20], entry[21]]) as u32;
        let cluster_low = u16::from_le_bytes([entry[26], entry[27]]) as u32;
        let cluster = (cluster_high << 16) | cluster_low;
        let size = u32::from_le_bytes([entry[28], entry[29], entry[30], entry[31]]);

        Some(DirEntry {
            name,
            name_len: 11,
            is_directory: (attrs & 0x10) != 0,
            cluster,
            size,
        })
    }

    fn find_entry_in_directory(
        &self,
        dir_cluster: u32,
        name_11: &[u8; 11],
    ) -> Result<DirEntry, Fat32Error> {
        let data_start = self.boot_sector.data_start();
        let sectors_per_cluster = self.boot_sector.sectors_per_cluster as u32;
        let mut cluster = self.inode_to_cluster(dir_cluster);
        let max_clusters = self.data_clusters().max(1);
        let mut visited = 0u32;

        loop {
            if !self.is_valid_cluster(cluster) {
                return Err(Fat32Error::NotFound);
            }
            visited += 1;
            if visited > max_clusters {
                // Corrupt/cyclic FAT chain: stop instead of spinning with the
                // VFS lock held (#1003).
                return Err(Fat32Error::NotFound);
            }
            let lba = data_start + (cluster - 2) * sectors_per_cluster;

            for i in 0..sectors_per_cluster {
                let sector = self.read_sector(lba + i)?;

                for entry_off in (0..512).step_by(32) {
                    let array: &[u8; 32] = match sector[entry_off..entry_off + 32].try_into() {
                        Ok(a) => a,
                        Err(_) => continue,
                    };
                    let Some(parsed) = Self::parse_entry(array) else {
                        if sector[entry_off] == 0x00 {
                            return Err(Fat32Error::NotFound);
                        }
                        continue;
                    };

                    if &parsed.name[..] == name_11 {
                        return Ok(parsed);
                    }
                }
            }

            let next = self.read_fat_entry(cluster)?;
            if next >= 0x0FFFFFF8 {
                break;
            }
            cluster = next;
        }

        Err(Fat32Error::NotFound)
    }

    pub fn resolve_path(&self, path: &str) -> Result<DirEntry, Fat32Error> {
        let bytes = path.as_bytes();
        if bytes.is_empty() || bytes == b"/" || bytes == b"\\" {
            return Ok(DirEntry {
                name: [0x20u8; 11],
                name_len: 1,
                is_directory: true,
                cluster: self.boot_sector.root_cluster,
                size: 0,
            });
        }

        let mut part_buf = [""; 32];
        let mut part_count = 0;
        for segment in path.split(['/', '\\']) {
            if !segment.is_empty() && part_count < 32 {
                part_buf[part_count] = segment;
                part_count += 1;
            }
        }

        let mut current_cluster = self.boot_sector.root_cluster;
        for (i, segment) in part_buf.iter().enumerate().take(part_count) {
            let name_11 = Self::name_to_11byte(segment.as_bytes());
            let entry = self.find_entry_in_directory(current_cluster, &name_11)?;
            if !entry.is_directory || i == part_count - 1 {
                return Ok(entry);
            }
            current_cluster = entry.cluster;
        }

        Ok(DirEntry {
            name: [0x20u8; 11],
            name_len: 1,
            is_directory: true,
            cluster: current_cluster,
            size: 0,
        })
    }

    pub fn list_directory(&self, path: &str) -> Result<(), Fat32Error> {
        let dir_entry = self.resolve_path(path)?;
        if !dir_entry.is_directory {
            return Err(Fat32Error::NotDirectory);
        }

        let data_start = self.boot_sector.data_start();
        let sectors_per_cluster = self.boot_sector.sectors_per_cluster as u32;
        let mut cluster = dir_entry.cluster;
        let max_clusters = self.data_clusters().max(1);
        let mut visited = 0u32;

        loop {
            if !self.is_valid_cluster(cluster) {
                return Err(Fat32Error::NotFound);
            }
            visited += 1;
            if visited > max_clusters {
                return Err(Fat32Error::NotFound);
            }
            let lba = data_start + (cluster - 2) * sectors_per_cluster;

            for i in 0..sectors_per_cluster {
                let sector = self.read_sector(lba + i)?;

                for entry_off in (0..512).step_by(32) {
                    let array: &[u8; 32] = match sector[entry_off..entry_off + 32].try_into() {
                        Ok(a) => a,
                        Err(_) => continue,
                    };
                    let Some(entry) = Self::parse_entry(array) else {
                        if sector[entry_off] == 0x00 {
                            return Ok(());
                        }
                        continue;
                    };

                    let mut name_part = [0u8; 8];
                    let mut ext_part = [0u8; 3];
                    let mut name_len = 0;
                    let mut ext_len = 0;
                    for j in 0..8 {
                        if entry.name[j] == 0x20 {
                            break;
                        }
                        name_part[name_len] = entry.name[j];
                        name_len += 1;
                    }
                    for j in 0..3 {
                        if entry.name[8 + j] == 0x20 {
                            break;
                        }
                        ext_part[ext_len] = entry.name[8 + j];
                        ext_len += 1;
                    }

                    if entry.is_directory {
                        let s = core::str::from_utf8(&name_part[..name_len]).unwrap_or("?");
                        crate::println!("  {:<8}   <DIR>", s);
                    } else {
                        let s = core::str::from_utf8(&name_part[..name_len]).unwrap_or("?");
                        let e = core::str::from_utf8(&ext_part[..ext_len]).unwrap_or("?");
                        crate::println!("  {:<8}.{:<3} {:>8}", s, e, entry.size);
                    }
                }
            }

            let next = self.read_fat_entry(cluster)?;
            if next >= 0x0FFFFFF8 {
                break;
            }
            cluster = next;
        }

        Ok(())
    }

    pub fn read_file_by_cluster(
        &self,
        start_cluster: u32,
        buf: &mut [u8],
    ) -> Result<usize, Fat32Error> {
        // Inode 0 is the root directory, not a readable file; empty files also
        // carry cluster 0. Neither has file data to copy.
        if start_cluster == 0 {
            return Ok(0);
        }
        let data_start = self.boot_sector.data_start();
        let sectors_per_cluster = self.boot_sector.sectors_per_cluster as u32;
        let mut cluster = start_cluster;
        let mut offset = 0;
        let max_clusters = self.data_clusters().max(1);
        let mut visited = 0u32;
        // Max sectors per AHCI command bounded by DMA_BUF_SIZE (4096 bytes = 8 sectors)
        const MAX_BATCH: u32 = 8;

        loop {
            if !self.is_valid_cluster(cluster) {
                return Err(Fat32Error::NotFound);
            }
            visited += 1;
            if visited > max_clusters {
                return Err(Fat32Error::NotFound);
            }
            let lba = data_start + (cluster - 2) * sectors_per_cluster;

            let mut batch_offset = 0u32;
            while batch_offset < sectors_per_cluster {
                if offset >= buf.len() {
                    return Ok(offset);
                }
                let remaining = sectors_per_cluster - batch_offset;
                let available = buf.len() - offset;
                // #965: only request sectors that fit in the caller's slice.
                let full_sectors = (available / 512) as u32;
                let batch = remaining.min(MAX_BATCH).min(full_sectors);
                if batch == 0 {
                    // Partial tail: bounce one sector and copy only what fits.
                    let mut bounce = [0u8; 512];
                    self.read_sectors(lba + batch_offset, 1, &mut bounce)?;
                    let n = available.min(512);
                    buf[offset..offset + n].copy_from_slice(&bounce[..n]);
                    offset += n;
                    batch_offset += 1;
                } else {
                    let bytes = (batch as usize) * 512;
                    self.read_sectors(lba + batch_offset, batch, &mut buf[offset..offset + bytes])?;
                    offset += bytes;
                    batch_offset += batch;
                }
            }

            let next = self.read_fat_entry(cluster)?;
            if next >= 0x0FFFFFF8 {
                break;
            }
            cluster = next;
        }

        Ok(offset)
    }

    pub fn find_file(&self, filename: &[u8]) -> Result<DirEntry, Fat32Error> {
        let name_11 = Self::name_to_11byte(filename);
        self.find_entry_in_directory(self.boot_sector.root_cluster, &name_11)
    }

    pub fn read_file(&self, filename: &[u8], buf: &mut [u8]) -> Result<usize, Fat32Error> {
        let entry = self.find_file(filename)?;
        if entry.is_directory {
            return Err(Fat32Error::IsDirectory);
        }
        let n = self.read_file_by_cluster(entry.cluster, buf)?;
        Ok(n.min(entry.size as usize))
    }

    pub fn read_file_by_path(&self, path: &str, buf: &mut [u8]) -> Result<usize, Fat32Error> {
        let entry = self.resolve_path(path)?;
        if entry.is_directory {
            return Err(Fat32Error::IsDirectory);
        }
        let n = self.read_file_by_cluster(entry.cluster, buf)?;
        Ok(n.min(entry.size as usize))
    }
}

use crate::fs::vfs::{FileSystem, VfsError, VfsNode, DirEntry as VfsDirEntry, MODE_DIR, MODE_FILE};

impl From<Fat32Error> for VfsError {
    fn from(err: Fat32Error) -> Self {
        match err {
            Fat32Error::NotFound => VfsError::NotFound,
            Fat32Error::IsDirectory => VfsError::NotAFile,
            Fat32Error::NotDirectory => VfsError::NotADirectory,
            _ => VfsError::IOError,
        }
    }
}

impl FileSystem for Fat32Driver {
    fn read(&self, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        crate::serial_println!("[FAT32_READ] alloc {} bytes", buf.len() + offset as usize);
        let mut temp_buf = alloc::vec![0u8; buf.len() + offset as usize];
        crate::serial_println!("[FAT32_READ] alloc OK, read_file_by_cluster inode={}", inode);
        let mut read = self.read_file_by_cluster(inode, &mut temp_buf)?;
        // The cluster chain is rounded up to whole clusters; never report or
        // copy the padding beyond the directory entry's size (#974).
        if let Some((_, size)) = self.cached_meta(inode) {
            read = read.min(size as usize);
        }

        if offset as usize >= read {
            return Ok(0);
        }

        let available = read - offset as usize;
        let to_copy = available.min(buf.len());
        buf[..to_copy].copy_from_slice(&temp_buf[offset as usize..offset as usize + to_copy]);

        Ok(to_copy)
    }

    fn write(&mut self, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError> {
        crate::fs::fat32_write::write_existing(self, inode, offset, buf)
    }

    fn flush(&mut self, _inode: u32) -> Result<(), VfsError> {
        self.io_stack.flush().map_err(|_| VfsError::IOError)
    }

    fn lookup(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        let name_11 = Self::name_to_11byte(name.as_bytes());
        let entry = self.find_entry_in_directory(dir_inode, &name_11)?;
        let mode = if entry.is_directory { MODE_DIR } else { MODE_FILE };
        self.cache_meta(entry.cluster, mode, entry.size);

        Ok(VfsNode {
            inode: entry.cluster,
            mode,
            size: entry.size,
        })
    }

    fn readdir(&mut self, dir_inode: u32, index: usize) -> Result<Option<VfsDirEntry>, VfsError> {
        let data_start = self.boot_sector.data_start();
        let sectors_per_cluster = self.boot_sector.sectors_per_cluster as u32;
        let mut cluster = self.inode_to_cluster(dir_inode);
        let max_clusters = self.data_clusters().max(1);
        let mut visited = 0u32;
        let mut current_idx = 0;

        loop {
            if !self.is_valid_cluster(cluster) {
                return Err(VfsError::NotFound);
            }
            visited += 1;
            if visited > max_clusters {
                return Err(VfsError::NotFound);
            }
            let lba = data_start + (cluster - 2) * sectors_per_cluster;

            for i in 0..sectors_per_cluster {
                let sector = self.read_sector(lba + i)?;

                for entry_off in (0..512).step_by(32) {
                    let array: &[u8; 32] = match sector[entry_off..entry_off + 32].try_into() {
                        Ok(a) => a,
                        Err(_) => continue,
                    };
                    let Some(entry) = Self::parse_entry(array) else {
                        if sector[entry_off] == 0x00 {
                            return Ok(None);
                        }
                        continue;
                    };

                    if current_idx == index {
                        let mut name = alloc::string::String::new();
                        for j in 0..8 {
                            if entry.name[j] == 0x20 { break; }
                            name.push(entry.name[j] as char);
                        }
                        let has_ext = entry.name[8..11].iter().any(|b| *b != 0x20);
                        if !entry.is_directory && has_ext {
                            name.push('.');
                            for j in 0..3 {
                                if entry.name[8 + j] == 0x20 { break; }
                                name.push(entry.name[8 + j] as char);
                            }
                        }

                        let mode = if entry.is_directory { MODE_DIR } else { MODE_FILE };
                        self.cache_meta(entry.cluster, mode, entry.size);
                        return Ok(Some(VfsDirEntry {
                            name,
                            node: VfsNode {
                                inode: entry.cluster,
                                mode,
                                size: entry.size,
                            }
                        }));
                    }
                    current_idx += 1;
                }
            }

            let next = self.read_fat_entry(cluster)?;
            if next >= 0x0FFFFFF8 {
                break;
            }
            cluster = next;
        }

        Ok(None)
    }

    fn mkdir(&mut self, _dir_inode: u32, _name: &str) -> Result<VfsNode, VfsError> {
        Err(VfsError::PermissionDenied)
    }

    fn create(&mut self, _dir_inode: u32, _name: &str) -> Result<VfsNode, VfsError> {
        Err(VfsError::PermissionDenied)
    }

    fn stat(&self, inode: u32) -> Result<VfsNode, VfsError> {
        if inode == 0 || inode == self.boot_sector.root_cluster {
            return Ok(VfsNode {
                inode: self.boot_sector.root_cluster,
                mode: MODE_DIR,
                size: 0,
            });
        }
        // Metadata comes from the directory entry cached by `lookup`/`readdir`.
        // Without it we cannot know the size; report an empty file rather than
        // a fabricated one, but every VFS path resolves through those calls.
        let (mode, size) = self.cached_meta(inode).unwrap_or((MODE_FILE, 0));
        Ok(VfsNode {
            inode,
            mode,
            size,
        })
    }

    fn volume_label(&self) -> Result<alloc::string::String, VfsError> {
        let len = self
            .boot_sector
            .volume_label
            .iter()
            .rposition(|b| *b != b' ')
            .map(|idx| idx + 1)
            .unwrap_or(0);
        let label = core::str::from_utf8(&self.boot_sector.volume_label[..len])
            .unwrap_or("");
        Ok(alloc::string::String::from(label))
    }

    fn fs_type(&self) -> &'static str {
        "FAT32"
    }

    fn total_sectors(&self) -> u64 {
        self.boot_sector.total_sectors_32 as u64
    }

    fn fsck(
        &mut self,
        repair: bool,
        _deep: bool,
        stats: &mut crate::fs::fsck::FsckStatsRaw,
    ) -> Result<(), VfsError> {
        let s = if repair {
            <Self as crate::fs::fsck::FsckTrait>::repair(self)
        } else {
            <Self as crate::fs::fsck::FsckTrait>::check(self)
        };
        *stats = s.to_raw();
        Ok(())
    }
}

