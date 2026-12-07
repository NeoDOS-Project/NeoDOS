//! Overlay mounts (#79): one writable upper filesystem over a read-only lower.
//!
//! The overlay is itself a [`FileSystem`], so it mounts on a drive letter like
//! any volume. Lookups merge upper and lower; the first write to a lower file
//! copies it up (full content) into the upper layer. Deletions of lower-only
//! entries create a per-directory whiteout under `.overlay-wh/`, which hides
//! the lower name until the entry is recreated.
//!
//! Inode encoding: upper entries set bit 31 (`UPPER_BIT`); lower entries keep
//! their native inode. Overlay inodes are stable for a `(layer, inode, name)`
//! via the mapping table, and a lower entry that has been copied up keeps its
//! original key so open handles keep working.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::fs::vfs::{DirEntry, FileSystem, MODE_DIR, MODE_FILE, VfsError, VfsNode};
use crate::fs::vfs::NAME_MAX;

const UPPER_BIT: u32 = 0x8000_0000;
/// Hidden directory that stores whiteouts inside each upper directory.
const WHITEOUT_DIR: &str = ".overlay-wh";
/// Bounded overlay metadata (inodes are small; this is an overlay, not a FS).
const MAX_MAP: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    Upper,
    Lower,
}

fn encode(layer: Layer, inode: u32) -> u32 {
    match layer {
        Layer::Upper => inode | UPPER_BIT,
        Layer::Lower => inode & !UPPER_BIT,
    }
}

fn decode(inode: u32) -> (Layer, u32) {
    if inode & UPPER_BIT != 0 {
        (Layer::Upper, inode & !UPPER_BIT)
    } else {
        (Layer::Lower, inode)
    }
}

#[derive(Clone)]
struct MapEntry {
    key: u32,
    parent: u32,
    name: Vec<u8>,
    /// Upper inode once the entry exists in the writable layer.
    upper_inode: Option<u32>,
}

pub struct OverlayFs {
    upper: Box<dyn FileSystem>,
    lower: Box<dyn FileSystem>,
    /// Presented inode -> name/parent and (optional) copy-up target.
    entries: Vec<MapEntry>,
    /// Mirrored directories: (upper_inode, lower_inode).
    dirs: Vec<(u32, u32)>,
}

impl OverlayFs {
    pub fn new(upper: Box<dyn FileSystem>, lower: Box<dyn FileSystem>) -> Self {
        OverlayFs {
            upper,
            lower,
            entries: Vec::new(),
            dirs: alloc::vec![(0, 0)],
        }
    }

    fn name_str(name: &[u8]) -> Option<&str> {
        core::str::from_utf8(name).ok()
    }

    fn upper_dir(&self, dir: u32) -> Option<u32> {
        match decode(dir) {
            (Layer::Upper, inode) => Some(inode),
            (Layer::Lower, inode) => self
                .dirs
                .iter()
                .find(|(_, lower)| *lower == inode)
                .map(|(upper, _)| *upper),
        }
    }

    fn lower_dir(&self, dir: u32) -> Option<u32> {
        match decode(dir) {
            (Layer::Lower, inode) => Some(inode),
            (Layer::Upper, inode) => self
                .dirs
                .iter()
                .find(|(upper, _)| *upper == inode)
                .map(|(_, lower)| *lower),
        }
    }

    fn entry_index(&self, key: u32) -> Option<usize> {
        self.entries.iter().position(|e| e.key == key)
    }

    fn entry_for(&self, parent: u32, name: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.parent == parent && e.name == name)
    }

    fn record(&mut self, parent: u32, name: &[u8], upper_inode: Option<u32>, lower_inode: Option<u32>) -> Result<u32, VfsError> {
        let key = match upper_inode {
            Some(inode) => encode(Layer::Upper, inode),
            None => encode(Layer::Lower, lower_inode.ok_or(VfsError::NotFound)?),
        };
        if let Some(i) = self.entry_for(parent, name) {
            self.entries[i].key = key;
            self.entries[i].upper_inode = upper_inode;
            return Ok(key);
        }
        if self.entries.len() >= MAX_MAP {
            return Err(VfsError::NoSpace);
        }
        self.entries.push(MapEntry {
            key,
            parent,
            name: name.to_vec(),
            upper_inode,
        });
        Ok(key)
    }

    fn whiteout_exists(&mut self, upper_parent: u32, name: &str) -> bool {
        let Ok(wh) = self.upper.lookup(upper_parent, WHITEOUT_DIR) else {
            return false;
        };
        self.upper.lookup(wh.inode, name).is_ok()
    }

    fn clear_whiteout(&mut self, upper_parent: u32, name: &str) {
        if let Ok(wh) = self.upper.lookup(upper_parent, WHITEOUT_DIR) {
            let _ = self.upper.remove_file(wh.inode, name);
        }
    }

    fn add_whiteout(&mut self, upper_parent: u32, name: &str) -> Result<(), VfsError> {
        let wh = match self.upper.lookup(upper_parent, WHITEOUT_DIR) {
            Ok(node) => node.inode,
            Err(VfsError::NotFound) => self.upper.mkdir(upper_parent, WHITEOUT_DIR)?.inode,
            Err(e) => return Err(e),
        };
        match self.upper.create(wh, name) {
            Ok(_) => Ok(()),
            Err(VfsError::AlreadyExists) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Make sure `dir` exists in the upper layer and return its upper inode.
    fn ensure_upper_dir(&mut self, dir: u32) -> Result<u32, VfsError> {
        let (layer, inode) = decode(dir);
        if layer == Layer::Upper {
            return Ok(inode);
        }
        if inode == 0 {
            return Ok(0);
        }
        if let Some(upper) = self.dirs.iter().find(|(_, l)| *l == inode).map(|(u, _)| *u) {
            return Ok(upper);
        }
        let entry = {
            let i = self.entry_index(dir).ok_or(VfsError::NotFound)?;
            (self.entries[i].parent, self.entries[i].name.clone())
        };
        let name = Self::name_str(&entry.1).ok_or(VfsError::InvalidPath)?.to_string();
        let upper_parent = self.ensure_upper_dir(entry.0)?;
        let upper_inode = match self.upper.lookup(upper_parent, &name) {
            Ok(node) => node.inode,
            Err(VfsError::NotFound) => self.upper.mkdir(upper_parent, &name)?.inode,
            Err(VfsError::AlreadyExists) => self.upper.lookup(upper_parent, &name)?.inode,
            Err(e) => return Err(e),
        };
        self.dirs.push((upper_inode, inode));
        Ok(upper_inode)
    }

    /// Copy a lower file into the upper layer before its first write.
    fn copy_up(&mut self, key: u32) -> Result<u32, VfsError> {
        let i = self.entry_index(key).ok_or(VfsError::NotFound)?;
        if let Some(upper) = self.entries[i].upper_inode {
            return Ok(upper);
        }
        let (parent, name_bytes) = (self.entries[i].parent, self.entries[i].name.clone());
        let name = Self::name_str(&name_bytes).ok_or(VfsError::InvalidPath)?.to_string();
        let (layer, lower_inode) = decode(key);
        if layer != Layer::Lower {
            return Err(VfsError::InvalidPath);
        }

        let lower_size = self.lower.stat(lower_inode)?.size as usize;
        let mut data = alloc::vec![0u8; lower_size];
        let mut done = 0usize;
        while done < lower_size {
            let n = self.lower.read(lower_inode, done as u64, &mut data[done..])?;
            if n == 0 { break; }
            done += n;
        }

        let upper_parent = self.ensure_upper_dir(parent)?;
        self.clear_whiteout(upper_parent, &name);
        let upper_inode = match self.upper.lookup(upper_parent, &name) {
            Ok(node) => node.inode,
            Err(VfsError::NotFound) => self.upper.create(upper_parent, &name)?.inode,
            Err(e) => return Err(e),
        };
        if done > 0 {
            self.upper.write(upper_inode, 0, &data[..done])?;
        }
        self.entries[i].upper_inode = Some(upper_inode);
        Ok(upper_inode)
    }

    fn merged_entries(&mut self, dir: u32) -> Result<Vec<DirEntry>, VfsError> {
        let upper_dir = self.upper_dir(dir);
        let lower_dir = self.lower_dir(dir);
        let mut out: Vec<DirEntry> = Vec::new();

        if let Some(upper_dir) = upper_dir {
            let mut idx = 0usize;
            while let Some(entry) = self.upper.readdir(upper_dir, idx)? {
                idx += 1;
                if entry.name == WHITEOUT_DIR {
                    continue;
                }
                if entry.name.len() <= NAME_MAX {
                    let name_bytes = entry.name.as_bytes().to_vec();
                    if self.whiteout_exists(upper_dir, &entry.name) {
                        continue;
                    }
                    let key = self.record(dir, &name_bytes, Some(entry.node.inode), None)?;
                    out.push(DirEntry {
                        name: entry.name,
                        node: VfsNode { inode: key, mode: entry.node.mode, size: entry.node.size },
                    });
                }
            }
        }

        if let Some(lower_dir) = lower_dir {
            let mut idx = 0usize;
            while let Some(entry) = self.lower.readdir(lower_dir, idx)? {
                idx += 1;
                if out.iter().any(|e| e.name == entry.name) {
                    continue;
                }
                if let Some(upper_dir) = upper_dir {
                    if self.whiteout_exists(upper_dir, &entry.name) {
                        continue;
                    }
                }
                if entry.name.len() > NAME_MAX {
                    continue;
                }
                let name_bytes = entry.name.as_bytes().to_vec();
                let key = self.record(dir, &name_bytes, None, Some(entry.node.inode))?;
                out.push(DirEntry {
                    name: entry.name,
                    node: VfsNode { inode: key, mode: entry.node.mode, size: entry.node.size },
                });
            }
        }
        Ok(out)
    }
}

impl FileSystem for OverlayFs {
    fn read(&mut self, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.read(upper, offset, buf);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.read(native, offset, buf),
            Layer::Lower => self.lower.read(native, offset, buf),
        }
    }

    fn write(&mut self, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError> {
        let (layer, native) = decode(inode);
        let target = if layer == Layer::Lower {
            self.copy_up(inode)?
        } else {
            native
        };
        self.upper.write(target, offset, buf)
    }

    fn lookup(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        if name.len() > NAME_MAX {
            return Err(VfsError::NameTooLong);
        }
        let upper_dir = self.upper_dir(dir_inode);
        if let Some(upper_dir) = upper_dir {
            if self.whiteout_exists(upper_dir, name) {
                return Err(VfsError::NotFound);
            }
            if let Ok(node) = self.upper.lookup(upper_dir, name) {
                let key = self.record(dir_inode, name.as_bytes(), Some(node.inode), None)?;
                return Ok(VfsNode { inode: key, mode: node.mode, size: node.size });
            }
        }
        if let Some(lower_dir) = self.lower_dir(dir_inode) {
            if let Ok(node) = self.lower.lookup(lower_dir, name) {
                let key = self.record(dir_inode, name.as_bytes(), None, Some(node.inode))?;
                return Ok(VfsNode { inode: key, mode: node.mode, size: node.size });
            }
        }
        Err(VfsError::NotFound)
    }

    fn readdir(&mut self, dir_inode: u32, index: usize) -> Result<Option<DirEntry>, VfsError> {
        Ok(self.merged_entries(dir_inode)?.into_iter().nth(index))
    }

    fn mkdir(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        if self.lookup(dir_inode, name).is_ok() {
            return Err(VfsError::AlreadyExists);
        }
        let upper_dir = self.ensure_upper_dir(dir_inode)?;
        let node = self.upper.mkdir(upper_dir, name)?;
        let key = self.record(dir_inode, name.as_bytes(), Some(node.inode), None)?;
        Ok(VfsNode { inode: key, mode: MODE_DIR, size: 0 })
    }

    fn create(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        if let Ok(node) = self.lookup(dir_inode, name) {
            if node.mode & MODE_DIR != 0 {
                return Err(VfsError::AlreadyExists);
            }
        }
        let upper_dir = self.ensure_upper_dir(dir_inode)?;
        self.clear_whiteout(upper_dir, name);
        let node = self.upper.create(upper_dir, name)?;
        let key = self.record(dir_inode, name.as_bytes(), Some(node.inode), None)?;
        Ok(VfsNode { inode: key, mode: MODE_FILE, size: 0 })
    }

    fn remove_file(&mut self, dir_inode: u32, name: &str) -> Result<(), VfsError> {
        let node = self.lookup(dir_inode, name)?;
        if node.mode & MODE_DIR != 0 {
            return Err(VfsError::NotAFile);
        }
        let upper_dir = self.ensure_upper_dir(dir_inode)?;
        let lower_exists = self
            .lower_dir(dir_inode)
            .and_then(|d| self.lower.lookup(d, name).ok())
            .is_some();
        let _ = self.upper.remove_file(upper_dir, name);
        if lower_exists {
            self.add_whiteout(upper_dir, name)?;
        }
        if let Some(i) = self.entry_for(dir_inode, name.as_bytes()) {
            self.entries.remove(i);
        }
        Ok(())
    }

    fn remove_dir(&mut self, dir_inode: u32, name: &str) -> Result<(), VfsError> {
        let node = self.lookup(dir_inode, name)?;
        if node.mode & MODE_DIR == 0 {
            return Err(VfsError::NotAFile);
        }
        if self.readdir(node.inode, 0)?.is_some() {
            return Err(VfsError::DirectoryNotEmpty);
        }
        let upper_dir = self.ensure_upper_dir(dir_inode)?;
        let lower_exists = self
            .lower_dir(dir_inode)
            .and_then(|d| self.lower.lookup(d, name).ok())
            .is_some();
        let upper_target = self.upper_dir(node.inode);
        if let Some(upper_target) = upper_target {
            let _ = self.upper.remove_dir(upper_dir, name);
            self.dirs.retain(|(upper, _)| *upper != upper_target);
        }
        if lower_exists {
            self.add_whiteout(upper_dir, name)?;
        }
        if let Some(i) = self.entry_for(dir_inode, name.as_bytes()) {
            self.entries.remove(i);
        }
        Ok(())
    }

    fn rename(&mut self, dir_inode: u32, old: &str, new: &str) -> Result<(), VfsError> {
        let source = self.lookup(dir_inode, old)?;
        let upper_dir = self.ensure_upper_dir(dir_inode)?;
        if decode(source.inode).0 == Layer::Lower && source.mode & MODE_DIR == 0 {
            self.copy_up(source.inode)?;
        }
        // A lower target must be hidden after the rename replaces it.
        let lower_target = self
            .lower_dir(dir_inode)
            .and_then(|d| self.lower.lookup(d, new).ok())
            .is_some();
        self.clear_whiteout(upper_dir, new);
        self.upper.rename(upper_dir, old, new)?;
        if lower_target {
            self.add_whiteout(upper_dir, new)?;
        }
        if let Some(i) = self.entry_for(dir_inode, new.as_bytes()) {
            self.entries.remove(i);
        }
        if let Some(i) = self.entry_for(dir_inode, old.as_bytes()) {
            self.entries[i].name = new.as_bytes().to_vec();
        }
        Ok(())
    }

    fn stat(&mut self, inode: u32) -> Result<VfsNode, VfsError> {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.stat(upper);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.stat(native),
            Layer::Lower => self.lower.stat(native),
        }
    }

    fn security_id(&mut self, inode: u32) -> u32 {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.security_id(upper);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.security_id(native),
            Layer::Lower => self.lower.security_id(native),
        }
    }

    fn security_bytes(&mut self, inode: u32) -> Option<Vec<u8>> {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.security_bytes(upper);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.security_bytes(native),
            Layer::Lower => self.lower.security_bytes(native),
        }
    }

    fn set_security_bytes(&mut self, inode: u32, bytes: &[u8]) -> Result<(), VfsError> {
        let (layer, native) = decode(inode);
        let target = if layer == Layer::Lower {
            self.copy_up(inode)?
        } else {
            native
        };
        self.upper.set_security_bytes(target, bytes)
    }

    fn get_xattr(&mut self, inode: u32, name: &str, buf: &mut [u8]) -> Result<usize, VfsError> {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.get_xattr(upper, name, buf);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.get_xattr(native, name, buf),
            Layer::Lower => self.lower.get_xattr(native, name, buf),
        }
    }

    fn list_xattr(&mut self, inode: u32, buf: &mut [u8]) -> Result<usize, VfsError> {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.list_xattr(upper, buf);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.list_xattr(native, buf),
            Layer::Lower => self.lower.list_xattr(native, buf),
        }
    }

    fn set_xattr(&mut self, inode: u32, name: &str, value: &[u8]) -> Result<(), VfsError> {
        let (layer, native) = decode(inode);
        let target = if layer == Layer::Lower {
            self.copy_up(inode)?
        } else {
            native
        };
        self.upper.set_xattr(target, name, value)
    }

    fn remove_xattr(&mut self, inode: u32, name: &str) -> Result<(), VfsError> {
        let (layer, native) = decode(inode);
        let target = if layer == Layer::Lower {
            self.copy_up(inode)?
        } else {
            native
        };
        self.upper.remove_xattr(target, name)
    }

    fn flush(&mut self, inode: u32) -> Result<(), VfsError> {
        if let Some(i) = self.entry_index(inode) {
            if let Some(upper) = self.entries[i].upper_inode {
                return self.upper.flush(upper);
            }
        }
        let (layer, native) = decode(inode);
        match layer {
            Layer::Upper => self.upper.flush(native),
            Layer::Lower => self.lower.flush(native),
        }
    }

    fn volume_label(&self) -> Result<String, VfsError> {
        self.upper.volume_label()
    }

    fn set_volume_label(&mut self, label: &str) -> Result<(), VfsError> {
        self.upper.set_volume_label(label)
    }

    fn fs_type(&self) -> &'static str {
        "OVERLAY"
    }

    fn total_sectors(&self) -> u64 {
        self.upper.total_sectors()
    }
}

// ── Tests ─────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
    use crate::fs::vfs::io::IoStack;
    use crate::fs::vfs::Vfs;

    fn volume(label: &str) -> (NeoDosFsV2, usize) {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, label).unwrap();
        (NeoDosFsV2::new(io).unwrap(), dev_id)
    }

    fn mounted(lower: NeoDosFsV2, upper: NeoDosFsV2) -> (Vfs, usize, usize) {
        let overlay = OverlayFs::new(Box::new(upper), Box::new(lower));
        let mut vfs = Vfs::new();
        vfs.mount('C', Box::new(overlay)).unwrap();
        (vfs, 0, 0)
    }

    crate::test_case!("overlay_reads_lower_and_merges_readdir", {
        let (mut lower, ldev) = volume("OVL-L");
        lower.create(0, "L.TXT").unwrap();
        let l = lower.lookup(0, "L.TXT").unwrap().inode;
        lower.write(l, 0, b"lower").unwrap();
        lower.create(0, "SAME.TXT").unwrap();
        let s = lower.lookup(0, "SAME.TXT").unwrap().inode;
        lower.write(s, 0, b"lower").unwrap();

        let (mut upper, udev) = volume("OVL-U");
        upper.create(0, "SAME.TXT").unwrap();
        let s = upper.lookup(0, "SAME.TXT").unwrap().inode;
        upper.write(s, 0, b"upper").unwrap();
        upper.create(0, "U.TXT").unwrap();

        let (mut vfs, _, _) = mounted(lower, upper);
        let (_, node) = vfs.resolve_path("C:\\L.TXT").unwrap();
        let mut buf = [0u8; 5];
        crate::test_eq!(vfs.read(2, node.inode, 0, &mut buf).unwrap(), 5);
        crate::test_eq!(&buf, b"lower");

        let (_, same) = vfs.resolve_path("C:\\SAME.TXT").unwrap();
        let mut sbuf = [0u8; 5];
        crate::test_eq!(vfs.read(2, same.inode, 0, &mut sbuf).unwrap(), 5);
        crate::test_eq!(&sbuf, b"upper");

        let mut names: Vec<alloc::string::String> = Vec::new();
        let mut i = 0;
        while let Some(e) = vfs.readdir(2, 0, i).unwrap() {
            names.push(e.name.clone());
            i += 1;
        }
        crate::test_true!(names.iter().any(|n| n == "L.TXT"));
        crate::test_true!(names.iter().any(|n| n == "U.TXT"));
        crate::test_eq!(names.iter().filter(|n| *n == "SAME.TXT").count(), 1);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(ldev);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(udev);
    });

    crate::test_case!("overlay_copy_up_on_write", {
        let (mut lower, ldev) = volume("OVL-L2");
        lower.create(0, "L.TXT").unwrap();
        let l = lower.lookup(0, "L.TXT").unwrap().inode;
        lower.write(l, 0, b"lower").unwrap();
        let (upper, udev) = volume("OVL-U2");

        let (mut vfs, _, _) = mounted(lower, upper);
        let (_, node) = vfs.resolve_path("C:\\L.TXT").unwrap();
        crate::test_eq!(vfs.write(2, node.inode, 0, b"UPPER").unwrap(), 5);
        let (_, after) = vfs.resolve_path("C:\\L.TXT").unwrap();
        crate::test_eq!(after.size, 5);
        let mut buf = [0u8; 5];
        crate::test_eq!(vfs.read(2, after.inode, 0, &mut buf).unwrap(), 5);
        crate::test_eq!(&buf, b"UPPER");

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(ldev);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(udev);
    });

    crate::test_case!("overlay_whiteout_hides_deleted_lower", {
        let (mut lower, ldev) = volume("OVL-L3");
        lower.create(0, "L.TXT").unwrap();
        let (upper, udev) = volume("OVL-U3");

        let (mut vfs, _, _) = mounted(lower, upper);
        crate::test_true!(vfs.resolve_path("C:\\L.TXT").is_ok());
        vfs.remove_file("C:\\L.TXT").unwrap();
        crate::test_true!(vfs.resolve_path("C:\\L.TXT").is_err());
        let mut i = 0;
        while let Some(e) = vfs.readdir(2, 0, i).unwrap() {
            crate::test_true!(e.name != "L.TXT");
            i += 1;
        }

        // Recreating the name clears the whiteout and shadows the lower entry.
        vfs.create("C:\\L.TXT").unwrap();
        let (_, node) = vfs.resolve_path("C:\\L.TXT").unwrap();
        crate::test_eq!(node.size, 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(ldev);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(udev);
    });

    crate::test_case!("overlay_nested_copy_up_mirrors_directories", {
        let (mut lower, ldev) = volume("OVL-L4");
        lower.mkdir(0, "D").unwrap();
        let d = lower.lookup(0, "D").unwrap().inode;
        lower.create(d, "N.TXT").unwrap();
        let n = lower.lookup(d, "N.TXT").unwrap().inode;
        lower.write(n, 0, b"nested").unwrap();
        let (upper, udev) = volume("OVL-U4");

        let (mut vfs, _, _) = mounted(lower, upper);
        let (_, node) = vfs.resolve_path("C:\\D\\N.TXT").unwrap();
        let mut buf = [0u8; 6];
        crate::test_eq!(vfs.read(2, node.inode, 0, &mut buf).unwrap(), 6);
        crate::test_eq!(&buf, b"nested");

        crate::test_eq!(vfs.write(2, node.inode, 0, b"X").unwrap(), 1);
        let (_, after) = vfs.resolve_path("C:\\D\\N.TXT").unwrap();
        let mut one = [0u8; 1];
        crate::test_eq!(vfs.read(2, after.inode, 0, &mut one).unwrap(), 1);
        crate::test_eq!(&one, b"X");

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(ldev);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(udev);
    });

    crate::test_case!("overlay_copy_up_writes_upper_only", {
        let (mut lower, ldev) = volume("OVL-L5");
        lower.create(0, "L.TXT").unwrap();
        let l = lower.lookup(0, "L.TXT").unwrap().inode;
        lower.write(l, 0, b"lower").unwrap();
        let (upper, udev) = volume("OVL-U5");

        let mut ov = OverlayFs::new(Box::new(upper), Box::new(lower));
        let node = ov.lookup(0, "L.TXT").unwrap();
        ov.write(node.inode, 0, b"UPPER").unwrap();

        // The writable layer now owns the file; the lower copy is untouched.
        let upper_node = ov.upper.lookup(0, "L.TXT").unwrap();
        crate::test_eq!(upper_node.size, 5);
        let lower_node = ov.lower.lookup(0, "L.TXT").unwrap();
        crate::test_eq!(lower_node.size, 5);
        let mut buf = [0u8; 5];
        crate::test_eq!(ov.upper.read(upper_node.inode, 0, &mut buf).unwrap(), 5);
        crate::test_eq!(&buf, b"UPPER");
        crate::test_eq!(ov.lower.read(lower_node.inode, 0, &mut buf).unwrap(), 5);
        crate::test_eq!(&buf, b"lower");

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(ldev);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(udev);
    });
}
