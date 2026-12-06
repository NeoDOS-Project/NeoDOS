//! FSCK for NeoFS v2 (NE2).
//!
//! The checker validates magic + superblock checksum, walks every reachable
//! B-tree (the current volume root, every snapshot root and the security
//! table), verifies each node CRC32, validates the directory entries and
//! reconstructs the freelist from the set of reachable blocks.
//!
//! Repair rewrites the superblock with corrected counters and a lazy
//! freelist pointer (`freelist_lba = 0`, rebuilt on mount) while preserving
//! the snapshot table pointer, the security table pointer and every other
//! reserved field. If a snapshot/security tree cannot be enumerated the
//! repair pass aborts without touching the volume, so blocks reachable only
//! from a snapshot are never handed back to the allocator.
//!
//! Deep mode (`deep = true`) also reads file content and compares the stored
//! CRC32 (`fsck --deep`).
//!
//! [`NeoDosFsV2`] and [`Ne2Fsck`] both implement [`FsckTrait`].

use alloc::vec::Vec;

use crate::fs::btree::MAX_ENTRIES;
use crate::fs::crc32::{crc32, crc32_update};
use crate::fs::freelist::{FreeList, FreeRegion};
use crate::fs::neodos_dir::{DirEntryV2, DIRENTRY_SIZE, INLINE_MAX, NAME_MAX};
use crate::fs::neodos_v2::NeoDosFsV2;
use crate::fs::snapshot::MAX_SNAPSHOTS;
use crate::vfs::io::IoStack;

use super::{FsckStats, FsckTrait};

pub const BLOCK_SIZE: usize = 4096;
pub const SECTORS_PER_BLOCK: u64 = 8;
/// Defensive bound for the persisted freelist chain (cycles/corruption).
const MAX_FREELIST_NODES: usize = 1 << 20;

#[derive(Clone)]
pub struct BlockSet {
    blocks: Vec<u64>,
}

impl BlockSet {
    pub fn new() -> Self {
        BlockSet { blocks: Vec::new() }
    }

    /// Insert `lba`; returns `true` when it was not present. The return value
    /// is the double-reference detector: a `false` means the same block is
    /// claimed twice inside the same ownership domain (overlapping extents,
    /// a B-tree cycle or a doubly-referenced node).
    pub fn insert(&mut self, lba: u64) -> bool {
        match self.blocks.binary_search(&lba) {
            Ok(_) => false,
            Err(pos) => {
                self.blocks.insert(pos, lba);
                true
            }
        }
    }

    pub fn contains(&self, lba: u64) -> bool {
        self.blocks.binary_search(&lba).is_ok()
    }

    pub fn remove(&mut self, lba: u64) -> bool {
        match self.blocks.binary_search(&lba) {
            Ok(pos) => {
                self.blocks.remove(pos);
                true
            }
            Err(_) => false,
        }
    }

    pub fn len(&self) -> u64 {
        self.blocks.len() as u64
    }

    pub fn iter(&self) -> core::slice::Iter<'_, u64> {
        self.blocks.iter()
    }
}

/// Reconstruct the free list from the set of reachable blocks.
pub fn verify_freelist(used: &BlockSet, total_blocks: u64, stats: &mut FsckStats) -> FreeList {
    let mut free_regions = Vec::new();
    let mut i = 0u64;
    while i < total_blocks {
        if used.contains(i) {
            i += 1;
        } else {
            let start = i;
            while i < total_blocks && !used.contains(i) {
                i += 1;
            }
            free_regions.push(FreeRegion {
                start_lba: start,
                length: (i - start) as u32,
            });
        }
    }

    let mut free_count = 0u64;
    for r in &free_regions {
        free_count += r.length as u64;
    }

    stats.used_blocks = used.len();
    stats.free_blocks = free_count;
    stats.total_blocks = total_blocks;

    if used.len() + free_count != total_blocks {
        stats.warnings += 1;
    }

    FreeList { regions: free_regions, dirty: false }
}

// ── NE2 on-disk format ──────────────────────────────────────────────

const SUPERBLOCK_MAGIC: u32 = 0x0032454E; // "NE2\0"

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct SuperblockNE2 {
    magic: u32,
    version: u32,
    root_btree_lba: u64,
    root_version: u64,
    root_timestamp: u64,
    num_blocks: u64,
    num_used: u64,
    num_free: u64,
    label_len: u8,
    label: [u8; 32],
    flags: u32,
    freelist_lba: u64,
    snapshot_table_lba: u64,
    reserved: [u8; 403],
}

impl SuperblockNE2 {
    fn checksum(&self) -> u32 {
        // CRC32 de los 512 bytes del superblock con el propio campo de
        // checksum (`reserved[0..4]`) a cero. Debe coincidir con
        // `superblock_crc` en `fs/neofs/neodos_v2.rs`.
        let raw = unsafe { core::slice::from_raw_parts(self as *const _ as *const u8, 512) };
        let mut buf = [0u8; 512];
        buf.copy_from_slice(raw);
        buf[109..113].fill(0);
        crc32(&buf)
    }

    /// Security-table root LBA, stored after the superblock CRC in the
    /// reserved area (same layout as `neodos_v2::SuperblockNE2`).
    fn security_lba(&self) -> u64 {
        u64::from_le_bytes([
            self.reserved[4], self.reserved[5], self.reserved[6], self.reserved[7],
            self.reserved[8], self.reserved[9], self.reserved[10], self.reserved[11],
        ])
    }
}

/// One ownership domain: a volume root and all of its subdirectory trees.
///
/// Sharing a block between domains is normal (a snapshot and the current
/// volume keep the same COW node until either side writes); sharing it twice
/// inside one domain is corruption.
struct Domain {
    claimed: BlockSet,
    /// Subdirectory roots already queued for this domain (duplicate-owner
    /// detection before the tree itself is walked).
    queued: BlockSet,
}

impl Domain {
    fn new() -> Self {
        Domain { claimed: BlockSet::new(), queued: BlockSet::new() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeafKind {
    /// Directory B-tree: leaf values are `DirEntryV2`.
    Directory,
    /// Security table B-tree: leaf values are opaque descriptors.
    Opaque,
}

struct Ne2Fsck<'a> {
    io: &'a IoStack,
    sb: SuperblockNE2,
    deep: bool,
}

impl Ne2Fsck<'_> {
    fn read_superblock(io: &IoStack, sb: &mut SuperblockNE2) -> Result<(), ()> {
        let raw = io.read_sector(0)?;
        *sb = unsafe { core::mem::transmute(raw) };
        Ok(())
    }

    fn in_bounds(&self, lba: u64) -> bool {
        lba < self.sb.num_blocks
    }

    fn read_block(&self, block_lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), ()> {
        let sector_lba = block_lba * SECTORS_PER_BLOCK;
        for i in 0..SECTORS_PER_BLOCK as usize {
            let s = self.io.read_sector(sector_lba + i as u64)?;
            buf[i * 512..(i + 1) * 512].copy_from_slice(&s);
        }
        Ok(())
    }

    fn verify_magic(&self) -> bool {
        self.sb.magic == SUPERBLOCK_MAGIC
    }

    fn verify_superblock_checksum(&self) -> bool {
        let stored = u32::from_le_bytes([
            self.sb.reserved[0],
            self.sb.reserved[1],
            self.sb.reserved[2],
            self.sb.reserved[3],
        ]);
        stored == self.sb.checksum()
    }

    /// Walk a root and every subdirectory reachable from it. Returns `false`
    /// when the domain could not be fully enumerated (unknown blocks).
    fn scan_domain(
        &self,
        root: u64,
        kind: LeafKind,
        count_stats: bool,
        used: &mut BlockSet,
        stats: &mut FsckStats,
    ) -> bool {
        if root == 0 || !self.in_bounds(root) {
            stats.errors += 1;
            return false;
        }
        let mut domain = Domain::new();
        let mut pending: Vec<u64> = Vec::new();
        let mut last_key: Option<Vec<u8>> = None;
        let mut complete = self.walk_node(
            root,
            kind,
            count_stats,
            &mut domain,
            used,
            stats,
            &mut pending,
            &mut last_key,
        );
        while let Some(sub) = pending.pop() {
            let mut key = None;
            if !self.walk_node(
                sub,
                kind,
                count_stats,
                &mut domain,
                used,
                stats,
                &mut pending,
                &mut key,
            ) {
                complete = false;
            }
        }
        complete
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_node(
        &self,
        lba: u64,
        kind: LeafKind,
        count_stats: bool,
        domain: &mut Domain,
        used: &mut BlockSet,
        stats: &mut FsckStats,
        pending: &mut Vec<u64>,
        last_key: &mut Option<Vec<u8>>,
    ) -> bool {
        if lba == 0 {
            return true;
        }
        if !self.in_bounds(lba) {
            stats.errors += 1;
            return false;
        }
        // A node claimed twice in the same domain is a cycle or a
        // doubly-referenced block; count it and stop instead of looping.
        if !domain.claimed.insert(lba) {
            stats.errors += 1;
            return false;
        }
        used.insert(lba);
        stats.total_nodes += 1;

        let mut buf = [0u8; BLOCK_SIZE];
        if self.read_block(lba, &mut buf).is_err() {
            stats.errors += 1;
            return false;
        }

        let stored_crc = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let computed_crc = crc32(&buf[8..]);
        if stored_crc != 0 && stored_crc != computed_crc {
            stats.errors += 1;
        }

        let node_type = u16::from_le_bytes([buf[0], buf[1]]);
        let entry_count = u16::from_le_bytes([buf[2], buf[3]]) as usize;

        if node_type > 1 {
            stats.errors += 1;
            return false;
        }
        if entry_count > MAX_ENTRIES {
            stats.errors += 1;
            return false;
        }
        if entry_count == 0 {
            // Empty leaves are valid; an empty internal node cannot be
            // traversed and is corruption.
            if node_type == 0 {
                stats.errors += 1;
                return false;
            }
            return true;
        }

        let mut complete = true;
        let mut offset = 8usize;
        for _ in 0..entry_count {
            if offset + 2 > BLOCK_SIZE {
                stats.errors += 1;
                return false;
            }
            let kl = u16::from_le_bytes([buf[offset], buf[offset + 1]]) as usize;
            offset += 2;
            if offset + kl > BLOCK_SIZE {
                stats.errors += 1;
                return false;
            }
            offset += kl;
            if offset + 2 > BLOCK_SIZE {
                stats.errors += 1;
                return false;
            }
            let vl = u16::from_le_bytes([buf[offset], buf[offset + 1]]) as usize;
            offset += 2;
            if offset + vl > BLOCK_SIZE {
                stats.errors += 1;
                return false;
            }

            if node_type == 0 {
                if vl < 8 {
                    stats.errors += 1;
                    complete = false;
                } else {
                    let child = u64::from_le_bytes(
                        buf[offset..offset + 8].try_into().unwrap(),
                    );
                    if child == 0 {
                        stats.errors += 1;
                        complete = false;
                    } else if !self.walk_node(
                        child, kind, count_stats, domain, used, stats, pending, last_key,
                    ) {
                        complete = false;
                    }
                }
            } else {
                let key = &buf[offset - kl - 2..offset - 2];
                let value = &buf[offset..offset + vl];
                if !self.validate_leaf(
                    key, value, kind, count_stats, domain, used, stats, last_key, pending,
                ) {
                    complete = false;
                }
            }
            offset += vl;
        }
        complete
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_leaf(
        &self,
        key: &[u8],
        value: &[u8],
        kind: LeafKind,
        count_stats: bool,
        domain: &mut Domain,
        used: &mut BlockSet,
        stats: &mut FsckStats,
        last_key: &mut Option<Vec<u8>>,
        pending: &mut Vec<u64>,
    ) -> bool {
        // `ok` tracks semantic validity (used to skip the deep CRC read);
        // `enumerable` says whether every block this entry owns is known, so
        // a repair pass can safely rebuild the freelist. Semantic errors
        // (overlap, bad size, bad order) do not make the tree enumerable.
        let mut ok = true;
        let mut enumerable = true;

        // Keys must be strictly increasing across the whole tree, so a
        // duplicate or an out-of-order key is reported instead of being
        // silently accepted by `lookup`.
        if let Some(prev) = last_key.as_ref() {
            if key <= prev.as_slice() {
                stats.errors += 1;
                ok = false;
            }
        }
        *last_key = Some(key.to_vec());

        if kind == LeafKind::Opaque {
            return true;
        }

        if value.len() < DIRENTRY_SIZE {
            stats.errors += 1;
            return false;
        }
        let mut raw = [0u8; DIRENTRY_SIZE];
        raw.copy_from_slice(&value[..DIRENTRY_SIZE]);
        let entry = DirEntryV2::deserialize(&raw);

        if raw[0] as usize > NAME_MAX || entry.name.is_empty() {
            stats.errors += 1;
            ok = false;
        }
        if entry.name.as_slice() != key {
            stats.errors += 1;
            ok = false;
        }

        let is_file = entry.mode & 0x80 != 0;
        let is_dir = entry.mode & 0x40 != 0;
        if !is_file && !is_dir {
            stats.errors += 1;
            return true;
        }
        if count_stats {
            if is_dir {
                stats.total_dirs += 1;
            } else {
                stats.total_files += 1;
            }
        }

        if is_dir {
            // A directory entry stores its tree root in `extent_lba`; it has
            // no data extents of its own.
            if entry.extent_count != 0 {
                stats.errors += 1;
            }
            if entry.extent_lba != 0 {
                if entry.extent_lba < 2 || !self.in_bounds(entry.extent_lba) {
                    stats.errors += 1;
                    enumerable = false;
                } else if !domain.queued.insert(entry.extent_lba) {
                    // Two entries (or a cycle) own the same directory tree.
                    stats.errors += 1;
                } else {
                    pending.push(entry.extent_lba);
                }
            }
            return enumerable;
        }

        // Inline data must fit the fixed 16-byte field.
        if entry.inline_len > INLINE_MAX as u32 {
            stats.errors += 1;
            ok = false;
        }
        if entry.inline_len > 0 && entry.inline_len <= INLINE_MAX as u32 {
            if entry.size != entry.inline_len as u64 {
                stats.errors += 1;
                ok = false;
            }
            if entry.extent_count != 0 || entry.extent_lba != 0 {
                stats.errors += 1;
                ok = false;
                // The entry also points at extents: keep them reserved.
                if entry.extent_count > 0 {
                    if entry.extent_lba < 2 {
                        enumerable = false;
                    } else {
                        let end = entry.extent_lba
                            .saturating_add(entry.extent_count as u64);
                        if end > self.sb.num_blocks {
                            enumerable = false;
                        } else {
                            for b in entry.extent_lba..end {
                                if !domain.claimed.insert(b) {
                                    stats.errors += 1;
                                }
                                used.insert(b);
                            }
                        }
                    }
                }
            }
            if self.deep && ok {
                let inline_len = entry.inline_len as usize;
                if crc32(&entry.inline_data[..inline_len]) != entry.checksum {
                    stats.errors += 1;
                }
            }
            return enumerable;
        }

        // Extent-backed file: `size` must fit the declared extents.
        if entry.size > entry.extent_count as u64 * BLOCK_SIZE as u64 {
            stats.errors += 1;
            ok = false;
        }
        if entry.size > 0 {
            if entry.extent_count == 0 {
                return enumerable;
            }
            if entry.extent_lba < 2 {
                stats.errors += 1;
                return false;
            }
            let end = entry.extent_lba.saturating_add(entry.extent_count as u64);
            if end > self.sb.num_blocks {
                stats.errors += 1;
                return false;
            }
            for b in entry.extent_lba..end {
                if !domain.claimed.insert(b) {
                    stats.errors += 1;
                    ok = false;
                }
                used.insert(b);
            }
            if self.deep && ok {
                let _ = self.verify_file_crc(&entry, stats);
            }
        } else if entry.extent_count > 0 && entry.extent_lba >= 2 {
            // A zero-size entry with extents is at least a leak: keep the
            // blocks reserved so repair does not hand them to another file.
            let end = entry.extent_lba.saturating_add(entry.extent_count as u64);
            if end <= self.sb.num_blocks {
                for b in entry.extent_lba..end {
                    if !domain.claimed.insert(b) {
                        stats.errors += 1;
                    }
                    used.insert(b);
                }
            }
        }
        enumerable
    }

    /// Read `entry.size` bytes from the file extents and compare the CRC32
    /// with the value stored in the `DirEntry`.
    fn verify_file_crc(&self, entry: &DirEntryV2, stats: &mut FsckStats) -> bool {
        let mut crc = 0u32;
        let mut done = 0u64;
        let mut block = 0u64;
        let mut buf = [0u8; BLOCK_SIZE];
        while done < entry.size {
            let lba = entry.extent_lba + block;
            if !self.in_bounds(lba) || self.read_block(lba, &mut buf).is_err() {
                stats.errors += 1;
                return false;
            }
            let n = core::cmp::min(BLOCK_SIZE as u64, entry.size - done) as usize;
            crc = crc32_update(crc, &buf[..n]);
            done += n as u64;
            block += 1;
        }
        if crc != entry.checksum {
            stats.errors += 1;
            return false;
        }
        true
    }

    /// Parse the snapshot table (`node_type = 4`). Returns the snapshot roots
    /// and whether the table could be fully and safely enumerated.
    fn scan_snapshot_table(&self, stats: &mut FsckStats) -> (Vec<u64>, bool) {
        let lba = self.sb.snapshot_table_lba;
        if lba == 0 {
            return (Vec::new(), true);
        }
        if lba < 2 || !self.in_bounds(lba) {
            stats.errors += 1;
            return (Vec::new(), false);
        }
        let mut buf = [0u8; BLOCK_SIZE];
        if self.read_block(lba, &mut buf).is_err() {
            stats.errors += 1;
            return (Vec::new(), false);
        }
        let stored = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if stored != 0 && stored != crc32(&buf[8..]) {
            stats.errors += 1;
            // Keep parsing the entries: they are still the best knowledge of
            // the roots, but repair is refused because the table is corrupt.
            let (roots, _) = self.snapshot_roots_from(&buf, stats);
            return (roots, false);
        }
        let node_type = u16::from_le_bytes([buf[0], buf[1]]);
        if node_type != 4 {
            stats.errors += 1;
            return (Vec::new(), false);
        }
        self.snapshot_roots_from(&buf, stats)
    }

    fn snapshot_roots_from(
        &self,
        buf: &[u8; BLOCK_SIZE],
        stats: &mut FsckStats,
    ) -> (Vec<u64>, bool) {
        let count = u16::from_le_bytes([buf[2], buf[3]]) as usize;
        let mut complete = count <= MAX_SNAPSHOTS;
        if !complete {
            stats.errors += 1;
        }
        let mut roots = Vec::new();
        for i in 0..count.min(MAX_SNAPSHOTS) {
            let off = 8 + i * 24;
            if off + 24 > BLOCK_SIZE {
                stats.errors += 1;
                complete = false;
                break;
            }
            let root = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
            if root == 0 {
                stats.errors += 1;
                continue;
            }
            if root < 2 || !self.in_bounds(root) {
                stats.errors += 1;
                complete = false;
                continue;
            }
            roots.push(root);
        }
        (roots, complete)
    }

    /// Walk the persisted freelist chain without trusting it. Returns the
    /// blocks that belong to the chain and may be reclaimed by a repair pass.
    fn scan_freelist_chain(&self, used: &BlockSet, stats: &mut FsckStats) -> BlockSet {
        let mut chain = BlockSet::new();
        let mut lba = self.sb.freelist_lba;
        let mut guard = 0usize;
        while lba != 0 {
            guard += 1;
            if guard > MAX_FREELIST_NODES || lba < 2 || !self.in_bounds(lba) {
                stats.warnings += 1;
                break;
            }
            // Block 1 is reserved by convention, but generated images may
            // place the freelist head there (mkfs uses block 1 for the root
            // and the freelist starts at 2). Allow the head only, so a chain
            // that loops back into a live node still stops.
            let reserved_head = guard == 1 && lba == 1;
            if (used.contains(lba) && !reserved_head) || chain.contains(lba) {
                // The chain points at a live block or loops: stop instead of
                // freeing metadata that belongs to a tree.
                stats.warnings += 1;
                break;
            }
            let mut buf = [0u8; BLOCK_SIZE];
            if self.read_block(lba, &mut buf).is_err() {
                stats.warnings += 1;
                break;
            }
            if u16::from_le_bytes([buf[0], buf[1]]) != 3 {
                stats.warnings += 1;
                break;
            }
            match FreeList::deserialize(&buf) {
                Some((_, next)) => {
                    chain.insert(lba);
                    lba = next;
                }
                None => {
                    stats.warnings += 1;
                    break;
                }
            }
        }
        chain
    }

    fn write_repaired_superblock(&self, used: &BlockSet, fl: &FreeList) -> Result<(), ()> {
        let now = crate::hal::get_ticks();
        let mut new_sb = SuperblockNE2 {
            magic: SUPERBLOCK_MAGIC,
            version: self.sb.version,
            root_btree_lba: self.sb.root_btree_lba,
            root_version: self.sb.root_version.wrapping_add(1),
            root_timestamp: now,
            num_blocks: self.sb.num_blocks,
            num_used: used.len(),
            num_free: fl.total_free(),
            label_len: self.sb.label_len,
            label: self.sb.label,
            // Preserve the security table, root security id and every other
            // reserved field. Zeroing them dropped DACLs and the security
            // tree on every repair.
            reserved: self.sb.reserved,
            flags: self.sb.flags,
            // Lazy freelist: rebuilt on the next mount from reachable trees.
            freelist_lba: 0,
            // Never drop the snapshots: their trees were marked used above.
            snapshot_table_lba: self.sb.snapshot_table_lba,
        };
        let cksum = new_sb.checksum();
        new_sb.reserved[..4].copy_from_slice(&cksum.to_le_bytes());

        let raw = unsafe { core::slice::from_raw_parts(&new_sb as *const _ as *const u8, 512) };
        let mut sector = [0u8; 512];
        sector.copy_from_slice(raw);
        self.io.write_sector(0, &sector)
    }

    fn run(&self, repair: bool) -> FsckStats {
        let mut stats = FsckStats::default();

        if !self.verify_magic() {
            stats.errors += 1;
            return stats;
        }
        if !self.verify_superblock_checksum() {
            stats.warnings += 1;
        }

        let total_blocks = self.sb.num_blocks;
        if total_blocks == 0 {
            stats.errors += 1;
            return stats;
        }

        let mut used = BlockSet::new();
        used.insert(0);
        used.insert(1);

        let mut can_repair = true;
        let root_lba = self.sb.root_btree_lba;
        if root_lba == 0 || !self.in_bounds(root_lba) {
            stats.errors += 1;
            can_repair = false;
        } else if !self.scan_domain(root_lba, LeafKind::Directory, true, &mut used, &mut stats) {
            // An incompletely enumerated tree may reference blocks we cannot
            // see. Rebuilding the freelist would free them, so refuse repair.
            can_repair = false;
        }

        let (snapshot_roots, table_ok) = self.scan_snapshot_table(&mut stats);
        if !table_ok {
            // An unreadable snapshot table means some reachable blocks are
            // unknown: repairing would free snapshot data.
            can_repair = false;
        }
        let table_lba = self.sb.snapshot_table_lba;
        if table_lba >= 2 && self.in_bounds(table_lba) {
            if used.contains(table_lba) {
                stats.errors += 1;
            }
            used.insert(table_lba);
        }

        for root in snapshot_roots {
            if !self.scan_domain(root, LeafKind::Directory, false, &mut used, &mut stats) {
                // A partially-enumerated snapshot tree must never be freed.
                can_repair = false;
            }
        }

        let security_lba = self.sb.security_lba();
        if security_lba != 0 {
            if security_lba < 2 || !self.in_bounds(security_lba) {
                stats.errors += 1;
                can_repair = false;
            } else {
                // Unlike a snapshot, the security table never shares a block
                // with the directory tree: a collision is corruption.
                if used.contains(security_lba) {
                    stats.errors += 1;
                    can_repair = false;
                }
                if !self.scan_domain(security_lba, LeafKind::Opaque, false, &mut used, &mut stats)
                {
                    can_repair = false;
                }
            }
        }

        let chain = self.scan_freelist_chain(&used, &mut stats);
        for b in chain.iter() {
            used.insert(*b);
        }

        let _ = verify_freelist(&used, total_blocks, &mut stats);

        if repair && (stats.errors > 0 || stats.warnings > 0) && can_repair {
            // The repaired superblock points at a lazy freelist, so the old
            // chain nodes become free exactly as they would after a remount.
            let mut repair_used = used.clone();
            for b in chain.iter() {
                // Blocks 0/1 stay reserved even if the chain lived at 1.
                if *b >= 2 {
                    repair_used.remove(*b);
                }
            }
            let repair_fl = verify_freelist(&repair_used, total_blocks, &mut stats);
            if self.write_repaired_superblock(&repair_used, &repair_fl).is_ok() {
                stats.repaired = 1;
                stats.used_blocks = repair_used.len();
                stats.free_blocks = repair_fl.total_free();
            }
        }

        stats.total_dirs = stats.total_dirs.max(1);
        stats
    }
}

impl FsckTrait for Ne2Fsck<'_> {
    fn check(&self) -> FsckStats {
        self.run(false)
    }

    fn repair(&self) -> FsckStats {
        self.run(true)
    }
}

impl FsckTrait for NeoDosFsV2 {
    fn check(&self) -> FsckStats {
        fsck_ne2(&self.io_stack, false, false)
    }

    fn repair(&self) -> FsckStats {
        fsck_ne2(&self.io_stack, true, false)
    }
}

/// Run FSCK against a NeoFS v2 volume behind `io`.
///
/// `repair` rewrites the superblock counters/freelist without touching
/// snapshot or security roots. `deep` also verifies file content CRCs.
pub fn fsck_ne2(io: &IoStack, repair: bool, deep: bool) -> FsckStats {
    let mut sb = SuperblockNE2 {
        magic: 0,
        version: 0,
        root_btree_lba: 0,
        root_version: 0,
        root_timestamp: 0,
        num_blocks: 0,
        num_used: 0,
        num_free: 0,
        label_len: 0,
        label: [0u8; 32],
        flags: 0,
        freelist_lba: 0,
        snapshot_table_lba: 0,
        reserved: [0u8; 403],
    };
    if Ne2Fsck::read_superblock(io, &mut sb).is_err() {
        let mut stats = FsckStats::default();
        stats.errors += 1;
        return stats;
    }
    let fsck = Ne2Fsck { io, sb, deep };
    if repair {
        fsck.repair()
    } else {
        fsck.check()
    }
}

// ── Tests ───────────────────────────────────────────────────────────

/// Overwrite one 4 KiB block directly on the test device.
fn write_test_block(io: &IoStack, block_lba: u64, buf: &[u8; BLOCK_SIZE]) {
    io.write_sectors(block_lba * SECTORS_PER_BLOCK, SECTORS_PER_BLOCK, buf)
        .unwrap();
}

/// Replace the volume root (block 1) with a hand-built leaf.
fn write_test_root(io: &IoStack, entries: Vec<(&str, DirEntryV2)>) {
    use crate::fs::btree::{BTreeEntry, BTreeNode, NodeType};
    let mut node = BTreeNode::new(NodeType::Leaf);
    for (key, entry) in entries {
        let mut raw = [0u8; DIRENTRY_SIZE];
        entry.serialize(&mut raw).unwrap();
        node.entries.push(BTreeEntry { key: key.as_bytes().to_vec(), value: raw.to_vec() });
    }
    let mut buf = [0u8; BLOCK_SIZE];
    node.serialize(&mut buf).unwrap();
    write_test_block(io, 1, &buf);
}

fn test_file(name: &str, size: u64, lba: u64, count: u32) -> DirEntryV2 {
    let mut e = DirEntryV2::new_file(name);
    e.size = size;
    e.extent_lba = lba;
    e.extent_count = count;
    e
}

pub fn register_tests() {
    use crate::vfs::io::IoStack;

    // Test 1: clean filesystem
    crate::test_case!("neofs_v2_fsck_clean", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let num_blocks = 128;
        let _ = crate::fs::neodos_v2::mkfs_ne2(&io, num_blocks, "TEST");

        let stats = fsck_ne2(&io, false, false);

        crate::test_eq!(stats.errors, 0);
        crate::test_true!(stats.total_nodes > 0);
        crate::test_eq!(stats.total_blocks, num_blocks);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 2: corrupted B-tree node CRC
    crate::test_case!("neofs_v2_fsck_corrupt_btree", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let num_blocks = 128;
        let _ = crate::fs::neodos_v2::mkfs_ne2(&io, num_blocks, "TEST");

        let mut corrupt = io.read_sector(9).unwrap();
        corrupt[10] ^= 0xFF;
        let _ = io.write_sector(9, &corrupt);
        crate::globals::with_page_cache(|pc| pc.invalidate_range(dev_id as u64, 8, 16));

        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 3: bad superblock magic (via raw device manipulation)
    crate::test_case!("neofs_v2_fsck_bad_magic", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let _ = crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST");
        // Overwrite magic directly on the device
        let mut sector = [0u8; 512];
        sector[0..4].copy_from_slice(&0u32.to_le_bytes());
        io.write_sector(0, &sector).unwrap();

        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 4: fsck on empty (zero-block) superblock
    crate::test_case!("neofs_v2_fsck_zero_blocks", {
        let mut sectors = alloc::vec![[0u8; 512]; 64];
        let sb = SuperblockNE2 {
            magic: SUPERBLOCK_MAGIC,
            version: 2,
            root_btree_lba: 1,
            root_version: 0,
            root_timestamp: 0,
            num_blocks: 0,
            num_used: 0,
            num_free: 0,
            label_len: 0,
            label: [0u8; 32],
            flags: 0,
            freelist_lba: 0,
            snapshot_table_lba: 0,
            reserved: [0u8; 403],
        };
        let raw = unsafe { core::slice::from_raw_parts(&sb as *const _ as *const u8, 512) };
        sectors[0].copy_from_slice(raw);
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 5: fsck detects corrupted B-tree node CRC
    crate::test_case!("neofs_v2_fsck_crc_detect", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let _ = crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST");

        // Corrupt sector 9 (part of root B-tree node) directly via device
        let original = io.read_sector(9).unwrap();
        let mut corrupted = original;
        corrupted[10] ^= 0xFF;
        io.write_sector(9, &corrupted).unwrap();

        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 6: repair mode — corrupt B-tree CRC, repair, verify repaired count
    crate::test_case!("neofs_v2_fsck_repair", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let _ = crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST");

        // Corrupt B-tree node (sector 9) directly on device
        let original = io.read_sector(9).unwrap();
        let mut corrupted = original;
        corrupted[10] ^= 0xFF;
        io.write_sector(9, &corrupted).unwrap();

        let stats = fsck_ne2(&io, true, false);
        crate::test_true!(stats.errors > 0);
        crate::test_true!(stats.repaired > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 7: two entries sharing one extent is an error and repair must not
    // silently delete one of them.
    crate::test_case!("neofs_v2_fsck_detects_shared_extent", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST").unwrap();

        write_test_root(
            &io,
            alloc::vec![
                ("A.TXT", test_file("A.TXT", 4096, 20, 1)),
                ("B.TXT", test_file("B.TXT", 4096, 20, 1)),
            ],
        );

        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);
        crate::test_eq!(stats.total_files, 2);

        // Repair only rebuilds the superblock; both entries must still exist
        // and the overlap must still be reported.
        let repaired = fsck_ne2(&io, true, false);
        crate::test_true!(repaired.errors > 0);
        let after = fsck_ne2(&io, false, false);
        crate::test_true!(after.errors > 0);
        crate::test_eq!(after.total_files, 2);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 8: size larger than the declared extents.
    crate::test_case!("neofs_v2_fsck_rejects_size_beyond_extents", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST").unwrap();

        write_test_root(&io, alloc::vec![("BIG.BIN", test_file("BIG.BIN", 4097, 20, 1))]);

        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 9: inline_len bigger than the 16-byte field.
    crate::test_case!("neofs_v2_fsck_rejects_oversized_inline", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST").unwrap();

        let mut entry = DirEntryV2::new_file("INL.TXT");
        entry.size = 17;
        entry.inline_len = 17;
        entry.inline_data[..16].copy_from_slice(&[0x5A; 16]);
        write_test_root(&io, alloc::vec![("INL.TXT", entry)]);

        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 10: duplicate and out-of-order keys.
    crate::test_case!("neofs_v2_fsck_detects_bad_key_order", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST").unwrap();

        // Out of order: B before A.
        write_test_root(
            &io,
            alloc::vec![
                ("B.TXT", test_file("B.TXT", 0, 0, 0)),
                ("A.TXT", test_file("A.TXT", 0, 0, 0)),
            ],
        );
        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        // Duplicate key: A twice.
        crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST").unwrap();
        write_test_root(
            &io,
            alloc::vec![
                ("A.TXT", test_file("A.TXT", 0, 0, 0)),
                ("A.TXT", test_file("A.TXT", 0, 0, 0)),
            ],
        );
        let stats = fsck_ne2(&io, false, false);
        crate::test_true!(stats.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 11: `deep` reads file content and detects a bad CRC.
    crate::test_case!("neofs_v2_fsck_deep_detects_bad_file_crc", {
        let sectors = alloc::vec![[0u8; 512]; 1024];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        crate::fs::neodos_v2::mkfs_ne2(&io, 128, "TEST").unwrap();

        let data = [0xAAu8; BLOCK_SIZE];
        write_test_block(&io, 20, &data);
        let mut entry = test_file("DATA.BIN", BLOCK_SIZE as u64, 20, 1);
        entry.checksum = crc32(&data).wrapping_add(1);
        write_test_root(&io, alloc::vec![("DATA.BIN", entry)]);

        // Metadata-only check does not read the data blocks.
        let shallow = fsck_ne2(&io, false, false);
        crate::test_eq!(shallow.errors, 0);

        let deep = fsck_ne2(&io, false, true);
        crate::test_true!(deep.errors > 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 12: snapshot + write + repair + remount keeps the snapshot alive
    // and its data blocks reserved.
    crate::test_case!("neofs_v2_fsck_repair_preserves_snapshot", {
        use crate::fs::vfs::FileSystem;

        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let num_blocks = 512u64;
        crate::fs::neodos_v2::mkfs_ne2(&io, num_blocks, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let ino = fs.lookup(0, "A.TXT").unwrap().inode;
        let old = alloc::vec![0xAAu8; 8192];
        fs.write(ino, 0, &old).unwrap();
        let snap_id = fs.snapshot_create().unwrap();
        let new = alloc::vec![0xBBu8; 8192];
        fs.write(ino, 0, &new).unwrap();
        drop(fs);

        // Force a repair pass without damaging the snapshot (only the
        // superblock checksum is wrong).
        let mut sb_sector = io.read_sector(0).unwrap();
        sb_sector[109] ^= 0xFF;
        io.write_sector(0, &sb_sector).unwrap();

        let stats = fsck_ne2(&io, true, false);
        crate::test_true!(stats.repaired > 0);

        // Remount, churn the allocator, then read the snapshot content.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let churn = alloc::vec![0xCCu8; 16384];
        let churn_ino = fs2.create(0, "CHURN.BIN").unwrap().inode;
        fs2.write(churn_ino, 0, &churn).unwrap();

        let mut list = [0u8; 24 * 4];
        crate::test_eq!(fs2.snapshot_list(&mut list).unwrap(), 1);
        crate::test_eq!(fs2.snapshot_extract(snap_id, "A.TXT", "OLD.TXT").unwrap(), 8192);
        let old_ino = fs2.lookup(0, "OLD.TXT").unwrap().inode;
        let mut back = alloc::vec![0u8; 8192];
        crate::test_eq!(fs2.read(old_ino, 0, &mut back).unwrap(), 8192);
        crate::test_true!(back == old);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Test 13: a corrupt snapshot table makes repair abort without writing.
    crate::test_case!("neofs_v2_fsck_repair_aborts_on_corrupt_snapshot_table", {
        use crate::fs::vfs::FileSystem;

        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = super::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        crate::fs::neodos_v2::mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let _ = fs.snapshot_create().unwrap();
        drop(fs);

        let sb_sector = io.read_sector(0).unwrap();
        let snap_lba =
            u64::from_le_bytes(sb_sector[101..109].try_into().unwrap());
        crate::test_true!(snap_lba > 0);

        let mut table = alloc::vec![[0u8; 512]; 8];
        for (i, sector) in table.iter_mut().enumerate() {
            *sector = io.read_sector(snap_lba * 8 + i as u64).unwrap();
        }
        table[0][10] ^= 0xFF; // break the table CRC
        for (i, sector) in table.iter().enumerate() {
            io.write_sector(snap_lba * 8 + i as u64, sector).unwrap();
        }

        let before = io.read_sector(0).unwrap();
        let stats = fsck_ne2(&io, true, false);
        crate::test_true!(stats.errors > 0);
        crate::test_eq!(stats.repaired, 0);

        // The superblock (including snapshot_table_lba) is untouched.
        let after = io.read_sector(0).unwrap();
        crate::test_true!(before == after);
        crate::test_eq!(
            u64::from_le_bytes(after[101..109].try_into().unwrap()),
            snap_lba
        );

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
