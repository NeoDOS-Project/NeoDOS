//! FSCK for FAT32.
//!
//! Validates the BPB geometry, walks the FAT chains reachable from the root
//! directory, and reports corrupt links, cross-linked clusters and orphaned
//! (allocated but unreachable) clusters. Repair frees orphaned clusters, which
//! is the only class of damage that can be fixed without risking live data.

use alloc::vec::Vec;

use crate::fs::fat32::Fat32Driver;
use crate::vfs::io::IoStack;
use super::{FsckStats, FsckTrait};

/// Free FAT entry.
const FAT_FREE: u32 = 0x0000_0000;
/// Bad-cluster marker.
const FAT_BAD: u32 = 0x0FFF_FFF7;
/// First end-of-chain value.
const FAT_EOC_MIN: u32 = 0x0FFF_FFF8;

/// Upper bound on clusters we build per-cluster state for (8 MiB of state).
const MAX_TRACKED_CLUSTERS: u64 = 8_000_000;

impl FsckTrait for Fat32Driver {
    fn check(&self) -> FsckStats {
        fat32_fsck(self, false)
    }

    fn repair(&self) -> FsckStats {
        fat32_fsck(self, true)
    }
}

struct Analysis {
    stats: FsckStats,
    orphans: Vec<u32>,
    /// False when the walk could not enumerate the whole volume (I/O error,
    /// cycle/cross-link, invalid link). Freeing "orphans" then risks deleting
    /// live data, so repair is skipped (#1047).
    can_repair: bool,
}

fn fat32_fsck(fs: &Fat32Driver, repair: bool) -> FsckStats {
    let first = analyze(fs);
    if !repair || !first.can_repair || first.orphans.is_empty() {
        let mut stats = first.stats;
        if repair && !first.can_repair && !first.orphans.is_empty() {
            // The analysis was incomplete: report that repair was skipped.
            stats.warnings += 1;
        }
        stats.total_nodes = stats.total_dirs + stats.total_files;
        return stats;
    }

    let mut fixed = 0u32;
    for &cluster in &first.orphans {
        if fs.write_fat_entry(cluster, FAT_FREE).is_ok() {
            fixed += 1;
        }
    }

    let second = analyze(fs);
    let mut stats = second.stats;
    stats.repaired = fixed;
    stats.total_nodes = stats.total_dirs + stats.total_files;

    // #1046: reflect the post-repair free count in FSInfo and point the hint
    // at the first cluster we just freed.
    let next_free = first.orphans.iter().copied().min().unwrap_or(2);
    fs.update_fsinfo(stats.free_blocks.min(u32::MAX as u64) as u32, next_free);
    stats
}

fn analyze(fs: &Fat32Driver) -> Analysis {
    let mut stats = FsckStats::default();
    let mut orphans = Vec::new();
    let mut can_repair = true;
    let bs = &fs.boot_sector;

    // 1. Geometry sanity.
    let spc = bs.sectors_per_cluster as u64;
    if bs.bytes_per_sector != 512 || spc == 0 || !spc.is_power_of_two() {
        stats.errors += 1;
        return Analysis { stats, orphans, can_repair: false };
    }
    if bs.reserved_sectors == 0 || bs.num_fats == 0 || bs.sectors_per_fat == 0 {
        stats.errors += 1;
        return Analysis { stats, orphans, can_repair: false };
    }
    let data_start = bs.data_start() as u64;
    let total_sectors = bs.total_sectors_32 as u64;
    if total_sectors <= data_start {
        stats.errors += 1;
        return Analysis { stats, orphans, can_repair: false };
    }
    let total_clusters = (total_sectors - data_start) / spc;
    if total_clusters == 0 {
        stats.errors += 1;
        return Analysis { stats, orphans, can_repair: false };
    }
    let max_cluster = total_clusters + 2;
    stats.total_blocks = total_clusters;

    if total_clusters > MAX_TRACKED_CLUSTERS {
        stats.warnings += 1;
        return Analysis { stats, orphans, can_repair: false };
    }

    // FAT must be large enough to address every cluster.
    let fat_capacity = bs.sectors_per_fat as u64 * (512 / 4);
    if max_cluster > fat_capacity {
        stats.errors += 1;
        return Analysis { stats, orphans, can_repair: false };
    }

    let root = bs.root_cluster as u64;
    if root < 2 || root >= max_cluster {
        stats.errors += 1;
        return Analysis { stats, orphans, can_repair: false };
    }

    // Mirrored FATs must be identical. A divergence means one copy is stale
    // or corrupt, so orphan classification (and repair) is not trustworthy
    // (#1046).
    if bs.num_fats > 1 {
        'fats: for fat in 1..bs.num_fats {
            for sec in 0..bs.sectors_per_fat {
                let primary_lba = bs.reserved_sectors + sec;
                let mirror_lba = bs.reserved_sectors + fat as u32 * bs.sectors_per_fat + sec;
                let primary = match fs.read_sector(primary_lba) {
                    Ok(v) => v,
                    Err(_) => {
                        stats.errors += 1;
                        can_repair = false;
                        break 'fats;
                    }
                };
                let mirror = match fs.read_sector(mirror_lba) {
                    Ok(v) => v,
                    Err(_) => {
                        stats.errors += 1;
                        can_repair = false;
                        break 'fats;
                    }
                };
                if primary != mirror {
                    stats.errors += 1;
                    can_repair = false;
                    break 'fats;
                }
            }
        }
    }

    // The root directory itself counts as a directory.
    stats.total_dirs += 1;

    // Reserved FAT entries (informational).
    match fs.read_fat_entry(0) {
        Ok(v) if v & 0x0FFF_FF00 == 0x0FFF_F800 => {}
        Ok(_) => stats.warnings += 1,
        Err(_) => {
            stats.errors += 1;
            can_repair = false;
        }
    }

    // 2. Walk reachable chains. `state`: 0 = free/unseen, 1 = claimed.
    let mut state = alloc::vec![0u8; total_clusters as usize];
    let mut dir_queue: Vec<u32> = Vec::new();
    let mut file_starts: Vec<u32> = Vec::new();

    // Root directory first.
    let (root_chain, root_ok) = claim_chain(fs, &mut state, max_cluster, bs.root_cluster, &mut stats);
    if !root_ok { can_repair = false; }
    if !collect_dir_entries(fs, &root_chain, spc, data_start, &mut dir_queue, &mut file_starts, &mut stats) {
        can_repair = false;
    }

    let mut guard = 0u64;
    while let Some(dir) = dir_queue.pop() {
        guard += 1;
        if guard > max_cluster {
            stats.errors += 1;
            can_repair = false;
            break;
        }
        let (chain, chain_ok) = claim_chain(fs, &mut state, max_cluster, dir, &mut stats);
        if !chain_ok { can_repair = false; }
        if !collect_dir_entries(fs, &chain, spc, data_start, &mut dir_queue, &mut file_starts, &mut stats) {
            can_repair = false;
        }
    }

    for start in file_starts {
        let (_, ok) = claim_chain(fs, &mut state, max_cluster, start, &mut stats);
        if !ok { can_repair = false; }
    }

    // 3. Classify every cluster from the FAT.
    let mut free: u64 = 0;
    let mut c = 2u32;
    while (c as u64) < max_cluster {
        match fs.read_fat_entry(c) {
            Ok(v) => {
                if v == FAT_FREE {
                    free += 1;
                } else if state[(c - 2) as usize] == 0 {
                    orphans.push(c);
                }
            }
            Err(_) => {
                stats.errors += 1;
                can_repair = false;
                break;
            }
        }
        c += 1;
    }

    stats.used_blocks = state.iter().filter(|&&s| s == 1).count() as u64;
    stats.free_blocks = free;
    stats.errors += orphans.len() as u32;

    Analysis { stats, orphans, can_repair }
}

/// Follow and claim a cluster chain starting at `start`, returning the
/// ordered list of clusters and whether the walk was complete. Detects cycles,
/// cross-links and invalid links; `false` means the orphan set is not safe to
/// repair (#1047).
fn claim_chain(
    fs: &Fat32Driver,
    state: &mut [u8],
    max_cluster: u64,
    start: u32,
    stats: &mut FsckStats,
) -> (Vec<u32>, bool) {
    let mut chain = Vec::new();
    let mut cluster = start;
    let mut complete = true;

    loop {
        if (cluster as u64) < 2 || (cluster as u64) >= max_cluster {
            stats.errors += 1;
            complete = false;
            break;
        }
        let idx = (cluster - 2) as usize;
        if state[idx] == 1 {
            // Already owned by another chain: cross-link or cycle.
            stats.errors += 1;
            complete = false;
            break;
        }
        state[idx] = 1;
        chain.push(cluster);

        if chain.len() as u64 > max_cluster {
            stats.errors += 1;
            complete = false;
            break;
        }

        let next = match fs.read_fat_entry(cluster) {
            Ok(v) => v,
            Err(_) => {
                stats.errors += 1;
                complete = false;
                break;
            }
        };
        if next == FAT_FREE {
            stats.errors += 1;
            complete = false;
            break;
        }
        if next >= FAT_EOC_MIN {
            break;
        }
        if next == FAT_BAD {
            stats.errors += 1;
            complete = false;
            break;
        }
        if (next as u64) < 2 || (next as u64) >= max_cluster {
            stats.errors += 1;
            complete = false;
            break;
        }
        cluster = next;
    }

    (chain, complete)
}

/// Parse the directory entries stored in `chain` and queue subdirectories and
/// file data chains for further traversal.
fn collect_dir_entries(
    fs: &Fat32Driver,
    chain: &[u32],
    spc: u64,
    data_start: u64,
    dir_queue: &mut Vec<u32>,
    file_starts: &mut Vec<u32>,
    stats: &mut FsckStats,
) -> bool {
    let mut complete = true;
    'outer: for &cluster in chain {
        let lba = data_start + (cluster as u64 - 2) * spc;
        for s in 0..spc {
            let sector = match fs.read_sector((lba + s) as u32) {
                Ok(x) => x,
                Err(_) => {
                    stats.errors += 1;
                    complete = false;
                    continue;
                }
            };
            for off in (0..512).step_by(32) {
                let array: &[u8; 32] = match sector[off..off + 32].try_into() {
                    Ok(a) => a,
                    Err(_) => continue,
                };
                if array[0] == 0x00 {
                    break 'outer;
                }
                // Skip long-filename and volume-label entries.
                if array[11] & 0x08 != 0 {
                    continue;
                }
                let entry = match Fat32Driver::parse_entry(array) {
                    Some(e) => e,
                    None => continue,
                };
                // Skip the "." and ".." self/parent links.
                if entry.name[0] == b'.' {
                    continue;
                }
                if entry.is_directory {
                    stats.total_dirs += 1;
                    dir_queue.push(entry.cluster);
                } else {
                    stats.total_files += 1;
                    if entry.cluster >= 2 {
                        file_starts.push(entry.cluster);
                    }
                }
            }
        }
    }
    complete
}

// ── FSCK tests ──────────────────────────────────────────────────────

/// Build a minimal single-FAT, 1-sector-per-cluster FAT32 volume:
/// cluster 2 = root dir holding HELLO.TXT, cluster 3 = its data.
fn build_fat32_image() -> alloc::vec::Vec<[u8; 512]> {
    let mut sectors = alloc::vec![[0u8; 512]; 40];

    let bs = &mut sectors[0];
    bs[11..13].copy_from_slice(&512u16.to_le_bytes()); // bytes/sector
    bs[13] = 1; // sectors/cluster
    bs[14..16].copy_from_slice(&1u16.to_le_bytes()); // reserved sectors
    bs[16] = 1; // num FATs
    bs[32..36].copy_from_slice(&40u32.to_le_bytes()); // total sectors
    bs[36..40].copy_from_slice(&1u32.to_le_bytes()); // sectors/FAT
    bs[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster
    bs[71..82].copy_from_slice(b"TESTVOL    ");
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xAA;

    set_fat(&mut sectors[1], 0, 0x0FFF_FFF8);
    set_fat(&mut sectors[1], 1, 0x0FFF_FFFF);
    set_fat(&mut sectors[1], 2, 0x0FFF_FFFF); // root dir EOC
    set_fat(&mut sectors[1], 3, 0x0FFF_FFFF); // HELLO.TXT data EOC

    let root = &mut sectors[2];
    root[0..11].copy_from_slice(b"HELLO   TXT");
    root[11] = 0x20; // archive
    root[26..28].copy_from_slice(&3u16.to_le_bytes()); // cluster low
    root[28..32].copy_from_slice(&100u32.to_le_bytes()); // size

    sectors
}

/// FAT32 image with files of 0, 1, 512 and 4097 bytes (#974).
///
/// Layout: 1 reserved sector, 1 FAT, 1 sector/cluster; root at cluster 2,
/// data clusters 3 (ONE), 4 (MID) and 5..=13 (BIG).
fn build_fat32_sizes_image() -> alloc::vec::Vec<[u8; 512]> {
    let mut sectors = alloc::vec![[0u8; 512]; 40];
    let bs = &mut sectors[0];
    bs[11..13].copy_from_slice(&512u16.to_le_bytes());
    bs[13] = 1; // sectors/cluster
    bs[14..16].copy_from_slice(&1u16.to_le_bytes()); // reserved
    bs[16] = 1; // num FATs
    bs[32..36].copy_from_slice(&40u32.to_le_bytes());
    bs[36..40].copy_from_slice(&1u32.to_le_bytes()); // sectors/FAT
    bs[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster
    bs[71..82].copy_from_slice(b"TESTVOL    ");
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xAA;

    set_fat(&mut sectors[1], 0, 0x0FFF_FFF8);
    set_fat(&mut sectors[1], 1, 0x0FFF_FFFF);
    set_fat(&mut sectors[1], 2, 0x0FFF_FFFF); // root
    set_fat(&mut sectors[1], 3, 0x0FFF_FFFF); // ONE
    set_fat(&mut sectors[1], 4, 0x0FFF_FFFF); // MID
    for cluster in 5..13 {
        set_fat(&mut sectors[1], cluster, cluster + 1);
    }
    set_fat(&mut sectors[1], 13, 0x0FFF_FFFF); // BIG tail

    let files: [(&[u8; 11], u32, u32); 4] = [
        (b"EMPTY   TXT", 0, 0),
        (b"ONE     TXT", 3, 1),
        (b"MID     TXT", 4, 512),
        (b"BIG     TXT", 5, 4097),
    ];
    for (i, (name, cluster, size)) in files.iter().enumerate() {
        let off = i * 32;
        let root = &mut sectors[2];
        root[off..off + 11].copy_from_slice(*name);
        root[off + 11] = 0x20; // archive
        root[off + 26..off + 28].copy_from_slice(&(*cluster as u16).to_le_bytes());
        root[off + 28..off + 32].copy_from_slice(&size.to_le_bytes());
    }

    // Data: ONE at LBA 3, MID at LBA 4, BIG in LBAs 5..=13.
    sectors[3][0] = b'A';
    for i in 0..512 {
        sectors[4][i] = (i & 0xFF) as u8;
    }
    for (k, lba) in (5..14).enumerate() {
        for j in 0..512 {
            sectors[lba][j] = ((k * 512 + j) & 0xFF) as u8;
        }
    }
    sectors
}

fn set_fat(sector: &mut [u8; 512], cluster: u32, value: u32) {
    let off = cluster as usize * 4;
    sector[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

/// Build a minimal FAT32 volume with configurable FAT mirroring and FSInfo,
/// used by the #1046 tests.
fn build_fat32_cfg(num_fats: u8, reserved: u16, fs_info: u16) -> alloc::vec::Vec<[u8; 512]> {
    let mut sectors = alloc::vec![[0u8; 512]; 40];
    let bs = &mut sectors[0];
    bs[11..13].copy_from_slice(&512u16.to_le_bytes());
    bs[13] = 1; // sectors/cluster
    bs[14..16].copy_from_slice(&reserved.to_le_bytes());
    bs[16] = num_fats;
    bs[32..36].copy_from_slice(&40u32.to_le_bytes());
    bs[36..40].copy_from_slice(&1u32.to_le_bytes());
    bs[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster
    bs[48..50].copy_from_slice(&fs_info.to_le_bytes());
    bs[71..82].copy_from_slice(b"TESTVOL    ");
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xAA;

    let data_start = reserved as usize + num_fats as usize;
    for fat in 0..num_fats as usize {
        let fat_sec = &mut sectors[reserved as usize + fat];
        set_fat(fat_sec, 0, 0x0FFF_FFF8);
        set_fat(fat_sec, 1, 0x0FFF_FFFF);
        set_fat(fat_sec, 2, 0x0FFF_FFFF); // root
        set_fat(fat_sec, 3, 0x0FFF_FFFF); // HELLO.TXT
    }

    let root = &mut sectors[data_start];
    root[0..11].copy_from_slice(b"HELLO   TXT");
    root[11] = 0x20;
    root[26..28].copy_from_slice(&3u16.to_le_bytes());
    root[28..32].copy_from_slice(&100u32.to_le_bytes());

    if fs_info != 0 && (fs_info as u32) < reserved as u32 {
        let s = &mut sectors[fs_info as usize];
        s[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
        s[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
        s[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        s[492..496].copy_from_slice(&2u32.to_le_bytes());
        s[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());
    }

    sectors
}

fn set_fat_all(
    sectors: &mut [[u8; 512]],
    reserved: u16,
    num_fats: u8,
    cluster: u32,
    value: u32,
) {
    for fat in 0..num_fats as usize {
        set_fat(&mut sectors[reserved as usize + fat], cluster, value);
    }
}

pub fn register_tests() {
    use crate::fs::fsck::FsckTrait;
    use crate::fs::vfs::FileSystem;

    // Clean volume: one root dir + one file, everything reachable.
    crate::test_case!("fat32_fsck_clean", {
        let dev_id = crate::fs::fsck::register_test_device(build_fat32_image());
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let stats = fs.check();
        crate::test_eq!(stats.errors, 0);
        crate::test_eq!(stats.total_blocks, 38);
        crate::test_eq!(stats.used_blocks, 2);
        crate::test_eq!(stats.free_blocks, 36);
        crate::test_eq!(stats.total_dirs, 1);
        crate::test_eq!(stats.total_files, 1);
        crate::test_eq!(stats.total_nodes, 2);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Orphaned cluster: allocated in the FAT but unreachable. Repair frees it.
    crate::test_case!("fat32_fsck_orphan_repair", {
        let mut sectors = build_fat32_image();
        set_fat(&mut sectors[1], 5, 0x0FFF_FFFF);
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let checked = fs.check();
        crate::test_true!(checked.errors >= 1);
        crate::test_eq!(checked.free_blocks, 35);

        let repaired = fs.repair();
        crate::test_eq!(repaired.repaired, 1);
        crate::test_eq!(repaired.errors, 0);
        crate::test_eq!(repaired.free_blocks, 36);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Cross-link: two directory entries reference the same data cluster.
    crate::test_case!("fat32_fsck_crosslink_detect", {
        let mut sectors = build_fat32_image();
        let root = &mut sectors[2];
        root[32..43].copy_from_slice(b"WORLD   TXT");
        root[32 + 11] = 0x20;
        root[32 + 26..32 + 28].copy_from_slice(&3u16.to_le_bytes());
        root[32 + 28..32 + 32].copy_from_slice(&50u32.to_le_bytes());

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let stats = fs.check();
        crate::test_true!(stats.errors >= 1);
        crate::test_eq!(stats.total_files, 2);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // Invalid root cluster must be rejected.
    crate::test_case!("fat32_fsck_bad_root_cluster", {
        let mut sectors = build_fat32_image();
        sectors[0][44..48].copy_from_slice(&0u32.to_le_bytes());

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let stats = fs.check();
        crate::test_true!(stats.errors >= 1);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #965: a short caller buffer must receive only the bytes that fit; the
    // FAT32 read path must not ask the block driver for more sectors.
    crate::test_case!("fat32_read_partial_buffer_no_overcopy", {
        let mut sectors = build_fat32_image();
        // Two sectors per cluster; file cluster 3 -> 4.
        sectors[0][13] = 2;
        set_fat(&mut sectors[1], 3, 4);
        set_fat(&mut sectors[1], 4, 0x0FFF_FFFF);
        // data_start = reserved(1) + FAT(1) = 2; cluster 3 starts at LBA 4.
        sectors[4][..8].copy_from_slice(b"ABCDEFGH");
        sectors[5][0] = b'Z';
        // The file is 513 bytes so the 513-byte read is not clamped by the
        // entry size (#974) and still exercises the partial-tail bounce.
        sectors[2][28..32].copy_from_slice(&513u32.to_le_bytes());

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        // One byte: the old path requested 2 sectors into a 1-byte slice.
        let mut one = [0u8; 1];
        let n = fs.read_file(b"HELLO.TXT", &mut one).unwrap();
        crate::test_eq!(n, 1);
        crate::test_eq!(one[0], b'A');

        // One full sector plus one byte: exercise the partial-tail bounce.
        let mut tail = [0u8; 513];
        let n = fs.read_file(b"HELLO.TXT", &mut tail).unwrap();
        crate::test_eq!(n, 513);
        crate::test_eq!(tail[0], b'A');
        crate::test_eq!(tail[511], 0);
        crate::test_eq!(tail[512], b'Z');

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1003: VFS inode 0 must map to the FAT32 root_cluster, not be used as a
    // cluster number (0 - 2 underflow).
    crate::test_case!("fat32_inode_zero_maps_to_root", {
        let dev_id = crate::fs::fsck::register_test_device(build_fat32_image());
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();

        let node = fs.lookup(0, "HELLO.TXT").unwrap();
        crate::test_eq!(node.inode, 3);
        crate::test_eq!(node.size, 100);

        let entry = fs.readdir(0, 0).unwrap().unwrap();
        crate::test_eq!(entry.name.as_str(), "HELLO.TXT");
        crate::test_eq!(entry.node.inode, 3);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1003: a nested path must resolve from the root and an inner directory.
    crate::test_case!("fat32_subdir_path_from_inode_zero", {
        let mut sectors = build_fat32_image();
        // Root entry SUBDIR -> cluster 4.
        let root = &mut sectors[2];
        root[32..43].copy_from_slice(b"SUBDIR     ");
        root[32 + 11] = 0x10; // directory
        root[32 + 26..32 + 28].copy_from_slice(&4u16.to_le_bytes());
        set_fat(&mut sectors[1], 4, 0x0FFF_FFFF);
        // Cluster 4 (LBA 4) holds INNER.TXT -> cluster 5.
        sectors[4][0..11].copy_from_slice(b"INNER   TXT");
        sectors[4][11] = 0x20;
        sectors[4][26..28].copy_from_slice(&5u16.to_le_bytes());
        sectors[4][28..32].copy_from_slice(&1u32.to_le_bytes());
        set_fat(&mut sectors[1], 5, 0x0FFF_FFFF);
        sectors[5][0] = b'X';

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();

        let sub = fs.lookup(0, "SUBDIR").unwrap();
        crate::test_eq!(sub.inode, 4);
        let inner = fs.lookup(sub.inode, "INNER.TXT").unwrap();
        crate::test_eq!(inner.inode, 5);
        crate::test_eq!(inner.size, 1);

        let mut buf = [0u8; 1];
        crate::test_eq!(fs.read(inner.inode, 0, &mut buf).unwrap(), 1);
        crate::test_eq!(buf[0], b'X');

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1003: out-of-range cluster numbers are rejected before any subtraction.
    crate::test_case!("fat32_rejects_out_of_range_cluster", {
        let dev_id = crate::fs::fsck::register_test_device(build_fat32_image());
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();

        crate::test_true!(fs.lookup(0xFFFF_FFFF, "HELLO.TXT").is_err());
        crate::test_true!(fs.lookup(1, "HELLO.TXT").is_err());
        let mut buf = [0u8; 1];
        crate::test_true!(fs.read(0xFFFF_FFFF, 0, &mut buf).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1003: a cyclic FAT chain must terminate with an error, not hang the
    // kernel with the VFS lock held.
    crate::test_case!("fat32_cyclic_chain_terminates", {
        let mut sectors = build_fat32_image();
        // No 0x00 terminator in the root sector, and FAT[root] -> root.
        sectors[2] = [0xE5; 512];
        set_fat(&mut sectors[1], 2, 2);

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();

        crate::test_true!(fs.lookup(0, "MISSING").is_err());
        crate::test_true!(fs.readdir(0, 10_000).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1047: if the analysis cannot read a subdirectory, the remaining
    // unclaimed clusters are not proven orphans; repair must not free them.
    crate::test_case!("fat32_fsck_skips_repair_on_incomplete_analysis", {
        let mut sectors = build_fat32_image();
        let root = &mut sectors[2];
        root[32..43].copy_from_slice(b"SUBDIR     ");
        root[32 + 11] = 0x10; // directory
        root[32 + 26..32 + 28].copy_from_slice(&4u16.to_le_bytes());
        set_fat(&mut sectors[1], 4, 0x0FFF_FFFF);
        // Cluster 6 is referenced by nothing (looks orphan) but the walk
        // cannot finish because reading cluster 4 fails.
        set_fat(&mut sectors[1], 6, 0x0FFF_FFFF);

        let dev_id = crate::fs::fsck::register_failing_test_device(sectors, 4);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let checked = fs.check();
        crate::test_true!(checked.errors >= 1);

        let repaired = fs.repair();
        crate::test_eq!(repaired.repaired, 0);
        // The orphan-looking cluster must still be allocated.
        crate::test_eq!(fs.read_fat_entry(6).unwrap(), 0x0FFF_FFFF);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1046: repair must update every FAT mirror and the FSInfo counters.
    crate::test_case!("fat32_fsck_repair_mirrors_fats_and_fsinfo", {
        let mut sectors = build_fat32_cfg(2, 2, 1);
        // Orphan cluster 5 in both FAT copies.
        set_fat_all(&mut sectors, 2, 2, 5, 0x0FFF_FFFF);

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let repaired = fs.repair();
        crate::test_eq!(repaired.repaired, 1);
        crate::test_eq!(fs.read_fat_entry_from(0, 5).unwrap(), 0);
        crate::test_eq!(fs.read_fat_entry_from(1, 5).unwrap(), 0);

        // FSInfo: free count must match the repaired stats and the hint must
        // point at the cluster we just released.
        let fsinfo = fs.read_sector(1).unwrap();
        let free_count = u32::from_le_bytes([fsinfo[488], fsinfo[489], fsinfo[490], fsinfo[491]]);
        let next_free = u32::from_le_bytes([fsinfo[492], fsinfo[493], fsinfo[494], fsinfo[495]]);
        crate::test_eq!(free_count as u64, repaired.free_blocks);
        crate::test_eq!(next_free, 5);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1046: divergent FAT copies are reported and block an unsafe repair.
    crate::test_case!("fat32_fsck_detects_divergent_fats", {
        let mut sectors = build_fat32_cfg(2, 1, 0);
        // FAT#0 says cluster 5 is allocated, FAT#1 says free.
        set_fat(&mut sectors[1], 5, 0x0FFF_FFFF);
        set_fat(&mut sectors[2], 5, 0);

        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let fs = Fat32Driver::new(io).unwrap();

        let checked = fs.check();
        crate::test_true!(checked.errors >= 1);
        let repaired = fs.repair();
        crate::test_eq!(repaired.repaired, 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #974: `stat` must return the directory-entry size, not 0.
    crate::test_case!("fat32_stat_matches_lookup_resolve_and_readdir", {
        use crate::fs::vfs::Vfs;

        let dev_id = crate::fs::fsck::register_test_device(build_fat32_sizes_image());
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();

        for (name, size) in [
            ("EMPTY.TXT", 0u32),
            ("ONE.TXT", 1),
            ("MID.TXT", 512),
            ("BIG.TXT", 4097),
        ] {
            let node = fs.lookup(0, name).unwrap();
            crate::test_eq!(node.size, size);
            crate::test_eq!(fs.stat(node.inode).unwrap().size, size);
        }
        for i in 0..4 {
            let entry = fs.readdir(0, i).unwrap().unwrap();
            crate::test_eq!(fs.stat(entry.node.inode).unwrap().size, entry.node.size);
        }

        let mut vfs = Vfs::new_test();
        vfs.mount('A', alloc::boxed::Box::new(fs)).unwrap();
        let (drive, node) = vfs.resolve_path("A:\\BIG.TXT").unwrap();
        crate::test_eq!(node.size, 4097);
        let mut buf = [0u8; 8192];
        let n = vfs.read(drive, node.inode, 0, &mut buf).unwrap();
        crate::test_eq!(n, 4097);
        crate::test_eq!(buf[4096], 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #974: reads must stop at the entry size instead of returning the
    // padding of the last cluster.
    crate::test_case!("fat32_read_never_returns_padding", {
        let dev_id = crate::fs::fsck::register_test_device(build_fat32_sizes_image());
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();

        let big = fs.lookup(0, "BIG.TXT").unwrap().inode;
        let mut full = alloc::vec![0u8; 8192];
        crate::test_eq!(fs.read(big, 0, &mut full).unwrap(), 4097);
        for i in 0..4097 {
            crate::test_eq!(full[i], (i & 0xFF) as u8);
        }

        let mut tail = alloc::vec![0u8; 200];
        crate::test_eq!(fs.read(big, 4000, &mut tail).unwrap(), 97);
        for i in 0..97 {
            crate::test_eq!(tail[i], ((4000 + i) & 0xFF) as u8);
        }
        crate::test_eq!(fs.read(big, 4097, &mut tail).unwrap(), 0);

        let mid = fs.lookup(0, "MID.TXT").unwrap().inode;
        let mut midbuf = alloc::vec![0u8; 1024];
        crate::test_eq!(fs.read(mid, 0, &mut midbuf).unwrap(), 512);

        // Driver-level helper uses the same clamp.
        let mut one = alloc::vec![0u8; 16];
        crate::test_eq!(fs.read_file(b"ONE.TXT", &mut one).unwrap(), 1);
        let mut empty = alloc::vec![0u8; 16];
        crate::test_eq!(fs.read_file(b"EMPTY.TXT", &mut empty).unwrap(), 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1067: an empty FAT32 file has start cluster 0, the same inode as the
    // root directory. resolve_path must use the last lookup node so it still
    // reports MODE_FILE/0 instead of stat(0) = root directory.
    crate::test_case!("fat32_empty_file_resolves_as_file", {
        use crate::fs::vfs::{Vfs, MODE_DIR, MODE_FILE};

        let dev_id = crate::fs::fsck::register_test_device(build_fat32_sizes_image());
        let io = IoStack::new(dev_id);
        let mut fs = Fat32Driver::new(io).unwrap();
        let node = fs.lookup(0, "EMPTY.TXT").unwrap();
        crate::test_eq!(node.inode, 0);
        crate::test_eq!(node.mode, MODE_FILE);

        let mut vfs = Vfs::new_test();
        vfs.mount('A', alloc::boxed::Box::new(fs)).unwrap();
        let (_, empty) = vfs.resolve_path("A:\\EMPTY.TXT").unwrap();
        crate::test_eq!(empty.inode, 0);
        crate::test_eq!(empty.mode, MODE_FILE);
        crate::test_eq!(empty.size, 0);

        // The root still resolves as a directory.
        let (_, root) = vfs.resolve_path("A:\\").unwrap();
        crate::test_eq!(root.mode, MODE_DIR);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
