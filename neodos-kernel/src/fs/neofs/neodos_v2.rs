//! NeoFS v2 (NE2) — implementación completa del FileSystem trait.

#![allow(dead_code)]

use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use alloc::string::{String, ToString};
use crate::vfs::io::IoStack;
use crate::fs::vfs::{FileSystem, VfsNode, DirEntry, VfsError, MODE_DIR, MODE_FILE};
use crate::fs::btree::{BTree, BTreeNode, BTreeIO, NodeType, NODE_SIZE};
use crate::fs::freelist::{FreeList, FreeRegion};
use crate::fs::neodos_dir::{DirEntryV2, dir_lookup, dir_readdir, dir_count, DIRENTRY_SIZE, NAME_MAX, PERM_R, PERM_W, PERM_X, PERM_D};
use crate::fs::neodos_io::{file_read, file_write, crc32};
use crate::fs::snapshot::{SnapshotTable, SnapshotEntryRaw};

const SUPERBLOCK_MAGIC: u32 = 0x0032454E; // "NE2\0"
/// Límite defensivo del encadenado de nodos de free list (ciclos/corrupción).
const MAX_FREELIST_NODES: usize = 1 << 20;
/// Offset dentro del superblock donde se guarda su propio CRC32.
const SB_CHECKSUM_OFFSET: usize = 109;

#[repr(C, packed)]
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct SuperblockNE2 {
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
    /// Security-table root LBA, stored in the reserved area after the CRC.
    fn security_lba(&self) -> u64 {
        u64::from_le_bytes([
            self.reserved[4], self.reserved[5], self.reserved[6], self.reserved[7],
            self.reserved[8], self.reserved[9], self.reserved[10], self.reserved[11],
        ])
    }

    fn set_security_lba(&mut self, lba: u64) {
        self.reserved[4..12].copy_from_slice(&lba.to_le_bytes());
    }

    fn next_security_id(&self) -> u32 {
        u32::from_le_bytes([
            self.reserved[12], self.reserved[13], self.reserved[14], self.reserved[15],
        ])
    }

    fn set_next_security_id(&mut self, id: u32) {
        self.reserved[12..16].copy_from_slice(&id.to_le_bytes());
    }

    /// Security id of the volume root. The root has no parent `DirEntry` to
    /// hold it field, so it lives in the superblock reserved area (#792).
    fn root_security_id(&self) -> u32 {
        u32::from_le_bytes([
            self.reserved[16], self.reserved[17], self.reserved[18], self.reserved[19],
        ])
    }

    fn set_root_security_id(&mut self, id: u32) {
        self.reserved[16..20].copy_from_slice(&id.to_le_bytes());
    }
}

/// Entrada del inode cache: raíz del B-tree del directorio (o del directorio
/// padre para un fichero), su `DirEntry` tal como vive en el padre, y el inode
/// del directorio padre (para propagar cambios de raíz hacia arriba).
#[derive(Clone)]
struct CachedInode {
    root: u64,
    entry: DirEntryV2,
    parent: Option<u32>,
}

pub struct NeoDosFsV2 {
    sb: SuperblockNE2,
    freelist: FreeList,
    pub io_stack: IoStack,
    inode_cache: Vec<Option<CachedInode>>,
    next_inode: u32,
    pub snapshot_table: SnapshotTable,
    /// LBAs de los nodos de free list actualmente persistidos (cabeza en
    /// `sb.freelist_lba`). Se liberan antes de reescribir la free list.
    freelist_chain: Vec<u64>,
    /// Bloques de B-tree y extents de datos reemplazados por COW y aún no
    /// reclamados. Solo pueden liberarse cuando no hay snapshots (que podrían
    /// referenciar árboles/datos antiguos); si los hay, se retienen hasta
    /// `snapshot_purge`.
    cow_garbage: Vec<(u64, u32)>,
    /// `true` si la tabla de snapshots cambió desde la última persistencia.
    snapshot_dirty: bool,
    /// Bloques de tablas de snapshots reemplazadas por COW y pendientes de
    /// liberar. Solo se devuelven a la free list después de publicar el
    /// superbloque; si el commit falla, el superbloque sigue apuntando a la
    /// tabla anterior (#1044).
    pending_snapshot_free: Vec<u64>,
}

impl BTreeIO for NeoDosFsV2 {
    fn read_node(&self, block_lba: u64) -> Option<BTreeNode> {
        let sector_lba = block_lba * 8;
        let abs_sector = self.io_stack.translate_lba(sector_lba);
        let dev_id = self.io_stack.device_id;
        crate::globals::with_block_devices(|bdevs| {
            let dev = bdevs.get(dev_id)?;
            let mut buf = [0u8; NODE_SIZE];
            for i in 0..8usize {
                let s = dev.read_sector(abs_sector + i as u64).ok()?;
                buf[i * 512..(i + 1) * 512].copy_from_slice(&s);
            }
            BTreeNode::deserialize(&buf)
        })
    }

    fn write_node(&mut self, node: &BTreeNode) -> Option<u64> {
        let block_lba = self.freelist.alloc_blocks(1)?;
        let sector_lba = block_lba * 8;
        let abs_sector = self.io_stack.translate_lba(sector_lba);
        let dev_id = self.io_stack.device_id;
        // Lock order: PAGE_CACHE before BLOCK_DEVICES. This matches
        // `IoStack::read_sectors`/`write_sectors` and
        // `globals::flush_cache_if_needed`. Taking BLOCK_DEVICES first here
        // (as the code used to) is the inverse order and deadlocks against
        // those paths under SMP (#343). The `with_*` helpers also disable
        // preemption and instrument the acquisition order.
        let ok = crate::globals::with_page_cache(|pc| {
            crate::globals::with_block_devices(|bdevs| {
                let dev = match bdevs.get(dev_id) { Some(d) => d, None => return false };
                let mut buf = [0u8; NODE_SIZE];
                if node.serialize(&mut buf).is_err() { return false; }
                for i in 0..8usize {
                    let mut sec = [0u8; 512];
                    sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
                    if dev.write_sector(abs_sector + i as u64, &sec).is_err() { return false; }
                }
                // Invalidate page cache for these sectors — a freed data block
                // may have dirty pages left over from file_write, which would
                // overwrite B-tree metadata on flush.
                pc.invalidate_range(dev_id as u64, abs_sector, abs_sector + 8);
                true
            })
        });
        if ok { Some(block_lba) } else { None }
    }
}

/// Whether the set of directory roots cannot fit in the volume (#987).
///
/// Replaces the old silent `65536` cutoff: the real bound is the number of
/// blocks, so a volume never treats its own live directories as free.
fn roots_exceed_volume(roots: usize, num_blocks: u64) -> bool {
    roots as u64 > num_blocks
}

impl NeoDosFsV2 {
    /// Serialized security descriptor for an inode, if it has one.
    pub fn security_bytes(&mut self, inode: u32) -> Option<Vec<u8>> {
        let id = self
            .inode_cache
            .get(inode as usize)
            .and_then(|x| x.as_ref())
            .map(|c| c.entry.security_id)?;
        self.security_bytes_by_id(id)
    }

    /// Serialized security descriptor by id (used by snapshot paths, whose
    /// entries are not in `inode_cache`).
    fn security_bytes_by_id(&mut self, id: u32) -> Option<Vec<u8>> {
        if id == 0 {
            return None;
        }
        let root = self.sb.security_lba();
        if root == 0 || root >= self.sb.num_blocks {
            return None;
        }
        BTree::lookup(self, root, &id.to_le_bytes())
    }

    /// Attach (or replace) the serialized security descriptor of an inode.
    pub fn set_security_bytes(&mut self, inode: u32, bytes: &[u8]) -> Result<(), VfsError> {
        if bytes.len() > crate::security::acl::MAX_SECURITY_DESCRIPTOR_BYTES {
            return Err(VfsError::InvalidPath);
        }
        let (mut entry, parent) = self
            .inode_cache
            .get(inode as usize)
            .and_then(|x| x.as_ref())
            .map(|c| (c.entry.clone(), c.parent))
            .ok_or(VfsError::NotFound)?;

        let mut id = entry.security_id;
        if id == 0 {
            id = self.sb.next_security_id().max(1);
            self.sb.set_next_security_id(id.saturating_add(1));
        }

        let mut table_root = self.sb.security_lba();
        if table_root == 0 {
            let empty = BTreeNode::new(NodeType::Leaf);
            table_root = self.write_node(&empty).ok_or(VfsError::NoSpace)?;
            self.sb.set_security_lba(table_root);
        }

        let mut garbage = Vec::new();
        let new_root = BTree::insert_tracked(
            self,
            table_root,
            &id.to_le_bytes(),
            bytes,
            &mut garbage,
        )
        .ok_or_else(|| self.cow_error())?;
        self.sb.set_security_lba(new_root);

        // Publish security_id in the parent directory entry. The root has no
        // parent entry: keep its id in the superblock instead of inserting a
        // bogus "\\" child into the root tree (#792).
        let Some(parent) = parent else {
            self.sb.set_root_security_id(id);
            for lba in garbage {
                self.cow_garbage.push((lba, 1));
            }
            if let Some(c) = self.inode_cache.get_mut(inode as usize).and_then(|x| x.as_mut()) {
                c.entry.security_id = id;
            }
            return self.save_sb().map_err(|_| VfsError::IOError);
        };
        // Resolve the parent's live root: another handle may have COW'd it
        // since this inode was cached (#756). Refresh the entry too, so the
        // insert does not resurrect an obsolete DirEntry.
        let current_dir_root = self.live_dir_root(parent).ok_or(VfsError::IOError)?;
        let name_str = core::str::from_utf8(&entry.name).map_err(|_| VfsError::InvalidPath)?;
        let mut live = dir_lookup(self, current_dir_root, name_str).unwrap_or(entry);
        live.security_id = id;
        let mut tmp = [0u8; DIRENTRY_SIZE];
        live.serialize(&mut tmp).map_err(|_| VfsError::IOError)?;
        let mut dir_garbage = Vec::new();
        let new_dir_root = BTree::insert_tracked(
            self,
            current_dir_root,
            &live.name,
            &tmp,
            &mut dir_garbage,
        )
        .ok_or_else(|| self.cow_error())?;
        // Only free the replaced nodes once the new root is published all the
        // way to the volume root; otherwise the parent still references them.
        if !self.propagate_dir_root(parent, new_dir_root) {
            return Err(VfsError::IOError);
        }
        for lba in garbage.into_iter().chain(dir_garbage) {
            self.cow_garbage.push((lba, 1));
        }
        if let Some(c) = self.inode_cache.get_mut(inode as usize).and_then(|x| x.as_mut()) {
            // A directory's cached root is its own tree; only a file stores
            // the parent directory's root. Repointing a directory at its
            // parent's tree made later mkdir/create insert entries into the
            // wrong directory and produced B-tree cycles (#792).
            if !c.entry.is_dir() {
                c.root = new_dir_root;
            }
            c.entry = live;
        }
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    pub fn new(io_stack: IoStack) -> Result<Self, ()> {
        // Leer el superblock directamente del dispositivo (sin page cache):
        // un remontaje tras escrituras COW no debe observar sectores cacheados.
        let raw = read_superblock_raw(&io_stack)?;
        // Manually parse to avoid transmute layout issues
        let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        if magic != SUPERBLOCK_MAGIC { return Err(()); }
        let root_btree_lba = u64::from_le_bytes([raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]]);
        let version = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let root_version = u64::from_le_bytes([raw[16], raw[17], raw[18], raw[19], raw[20], raw[21], raw[22], raw[23]]);
        let root_timestamp = u64::from_le_bytes([raw[24], raw[25], raw[26], raw[27], raw[28], raw[29], raw[30], raw[31]]);
        let num_blocks = u64::from_le_bytes([raw[32], raw[33], raw[34], raw[35], raw[36], raw[37], raw[38], raw[39]]);
        let num_used = u64::from_le_bytes([raw[40], raw[41], raw[42], raw[43], raw[44], raw[45], raw[46], raw[47]]);
        let num_free = u64::from_le_bytes([raw[48], raw[49], raw[50], raw[51], raw[52], raw[53], raw[54], raw[55]]);
        let label_len = raw[56];
        let mut label = [0u8; 32];
        label.copy_from_slice(&raw[57..89]);
        let flags = u32::from_le_bytes([raw[89], raw[90], raw[91], raw[92]]);
        let freelist_lba = u64::from_le_bytes([raw[93], raw[94], raw[95], raw[96], raw[97], raw[98], raw[99], raw[100]]);
        let snapshot_table_lba = u64::from_le_bytes([raw[101], raw[102], raw[103], raw[104], raw[105], raw[106], raw[107], raw[108]]);
        let reserved = {
            let mut r = [0u8; 403];
            let len = r.len().min(512 - 109);
            r[..len].copy_from_slice(&raw[109..109 + len]);
            r
        };
        let sb = SuperblockNE2 { magic, version, root_btree_lba, root_version, root_timestamp,
            num_blocks, num_used, num_free, label_len, label, flags, freelist_lba, snapshot_table_lba, reserved };

        // #1002: fail closed on a corrupt superblock instead of rebuilding the
        // free list from an invalid root and handing live blocks to new files.
        let stored_crc = u32::from_le_bytes([
            sb.reserved[0], sb.reserved[1], sb.reserved[2], sb.reserved[3],
        ]);
        let expected_crc = superblock_crc(&sb);
        if stored_crc != expected_crc {
            kerror!(crate::log::LogSubsys::Fs,
                "superblock CRC mismatch (stored 0x{:08x}, expected 0x{:08x})",
                stored_crc, expected_crc);
            return Err(());
        }
        let num_blocks = sb.num_blocks;
        if num_blocks < 3 {
            kerror!(crate::log::LogSubsys::Fs, "superblock num_blocks={} is too small", num_blocks);
            return Err(());
        }
        let device_blocks = io_stack
            .partition
            .as_ref()
            .map(|part| part.sector_count.div_ceil(8))
            .or_else(|| {
                crate::globals::with_block_devices(|bdevs| {
                    bdevs.get(io_stack.device_id).and_then(|dev| dev.num_sectors()).map(|s| s.div_ceil(8))
                })
            });
        if let Some(limit) = device_blocks {
            if num_blocks > limit {
                kerror!(crate::log::LogSubsys::Fs,
                    "superblock num_blocks={} exceeds the volume ({} blocks)", num_blocks, limit);
                return Err(());
            }
        }
        let root_lba = sb.root_btree_lba;
        if root_lba < 1 || root_lba >= num_blocks {
            kerror!(crate::log::LogSubsys::Fs,
                "superblock root_btree_lba={} is out of range", root_lba);
            return Err(());
        }
        let freelist_lba = sb.freelist_lba;
        let snapshot_lba = sb.snapshot_table_lba;
        let security_lba = sb.security_lba();
        for (name, lba) in [
            ("freelist", freelist_lba),
            ("snapshot_table", snapshot_lba),
            ("security", security_lba),
        ] {
            if lba != 0 && (lba < 1 || lba >= num_blocks) {
                kerror!(crate::log::LogSubsys::Fs,
                    "superblock {} lba={} is out of range", name, lba);
                return Err(());
            }
        }

        let mut inode_cache = Vec::new();
        let mut root_entry = DirEntryV2::new_dir("\\");
        root_entry.security_id = sb.root_security_id();
        inode_cache.push(Some(CachedInode { root: sb.root_btree_lba, entry: root_entry, parent: None }));
        let snapshot_table = if sb.snapshot_table_lba > 0 {
            let mut node_buf = [0u8; NODE_SIZE];
            let sector_lba = sb.snapshot_table_lba * 8;
            let abs_sector = io_stack.translate_lba(sector_lba);
            let dev_id = io_stack.device_id;
            crate::globals::with_block_devices(|bdevs| {
                if let Some(dev) = bdevs.get(dev_id) {
                    for i in 0..8usize {
                        if let Ok(s) = dev.read_sector(abs_sector + i as u64) {
                            node_buf[i * 512..(i + 1) * 512].copy_from_slice(&s);
                        }
                    }
                }
            });
            match SnapshotTable::deserialize(&node_buf) {
                Some(table) => table,
                None => {
                    // #1044: never replace a corrupt table with an empty one;
                    // that would silently lose every snapshot and free blocks
                    // still referenced by their trees. Fail the mount instead.
                    let corrupt_lba = sb.snapshot_table_lba;
                    kerror!(crate::log::LogSubsys::Fs,
                        "snapshot table at block {} is corrupt; refusing to mount",
                        corrupt_lba);
                    return Err(());
                }
            }
        } else {
            SnapshotTable::new()
        };

        let mut fs = NeoDosFsV2 {
            sb,
            freelist: FreeList::new(),
            io_stack,
            inode_cache,
            next_inode: 1,
            snapshot_table,
            freelist_chain: Vec::new(),
            cow_garbage: Vec::new(),
            snapshot_dirty: false,
            pending_snapshot_free: Vec::new(),
        };

        // Recuperar la free list: si el superblock apunta a una cadena
        // persistida y es válida, se carga; en caso contrario se reconstruye
        // recorriendo el árbol de directorios.
        let head = fs.sb.freelist_lba;
        let mut loaded = head != 0 && fs.load_freelist(head);
        if loaded {
            // La lista persistida puede ser de un volumen que se quedó a medias
            // (o de una versión anterior con corrupción): si da por libre un
            // bloque que el árbol referencia, el siguiente `alloc` lo
            // reasignaría y rompería un fichero. Reconstruir es barato y deja
            // el volumen en un estado seguro (#753).
            match fs.first_inconsistent_free_block() {
                Ok(Some(b)) => {
                    kwarn!(
                        crate::log::LogSubsys::Fs,
                        "ne2: bloque {} vivo y marcado libre; reconstruyendo la free list",
                        b
                    );
                    loaded = false;
                }
                Ok(None) => {}
                Err(()) => {
                    kerror!(
                        crate::log::LogSubsys::Fs,
                        "ne2: volumen corrupto (ciclo/profundidad); se rechaza el montaje"
                    );
                    return Err(());
                }
            }
        }
        if !loaded {
            if fs.recover_freelist().is_err() {
                kerror!(
                    crate::log::LogSubsys::Fs,
                    "ne2: volumen corrupto; free list no reconstruible, se rechaza el montaje"
                );
                return Err(());
            }
        }

        Ok(fs)
    }

    /// Leer un bloque de 4KB directamente del dispositivo (sin page cache),
    /// coherente con `BTreeIO::read_node`.
    fn read_block_raw(&self, block_lba: u64, buf: &mut [u8; NODE_SIZE]) -> bool {
        let sector_lba = self.io_stack.translate_lba(block_lba * 8);
        let dev_id = self.io_stack.device_id;
        crate::globals::with_block_devices(|bdevs| {
            let dev = match bdevs.get(dev_id) { Some(d) => d, None => return false };
            for i in 0..8usize {
                match dev.read_sector(sector_lba + i as u64) {
                    Ok(s) => buf[i * 512..(i + 1) * 512].copy_from_slice(&s),
                    Err(_) => return false,
                }
            }
            true
        })
    }

    /// Escribir un bloque de 4KB directamente al dispositivo e invalidar el
    /// page cache de sus sectores (igual que `BTreeIO::write_node`).
    fn write_block_raw(&self, block_lba: u64, buf: &[u8; NODE_SIZE]) -> bool {
        let sector_lba = self.io_stack.translate_lba(block_lba * 8);
        let dev_id = self.io_stack.device_id;
        crate::globals::with_page_cache(|pc| {
            crate::globals::with_block_devices(|bdevs| {
                let dev = match bdevs.get(dev_id) { Some(d) => d, None => return false };
                for i in 0..8usize {
                    let mut sec = [0u8; 512];
                    sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
                    if dev.write_sector(sector_lba + i as u64, &sec).is_err() { return false; }
                }
                pc.invalidate_range(dev_id as u64, sector_lba, sector_lba + 8);
                true
            })
        })
    }

    /// Cargar la cadena de nodos de free list a partir de su cabeza.
    /// Devuelve `false` si algún nodo es ilegible, la cadena tiene un ciclo o
    /// las regiones resultantes no son válidas.
    fn load_freelist(&mut self, head: u64) -> bool {
        let mut regions: Vec<FreeRegion> = Vec::new();
        let mut chain: Vec<u64> = Vec::new();
        let mut lba = head;
        while lba != 0 {
            if chain.len() >= MAX_FREELIST_NODES || chain.contains(&lba) {
                return false;
            }
            let mut buf = [0u8; NODE_SIZE];
            if !self.read_block_raw(lba, &mut buf) {
                return false;
            }
            let (mut node_list, next) = match FreeList::deserialize(&buf) {
                Some(v) => v,
                None => return false,
            };
            regions.append(&mut node_list.regions);
            chain.push(lba);
            lba = next;
        }

        let fl = FreeList { regions, dirty: false };
        if !fl.is_valid(self.sb.num_blocks) {
            return false;
        }
        self.freelist = fl;
        self.freelist_chain = chain;
        true
    }

    /// Persistencia **perezosa** de la free list.
    ///
    /// En vez de reescribir la lista en cada guardado, se **invalida** el puntero
    /// (`freelist_lba = 0`) y se reconstruye al montar recorriendo el árbol
    /// (snapshot-aware). Los bloques de la cadena anterior se devuelven a la
    /// lista. La free list solo se persiste en disco al formatear (mkfs/imagen),
    /// que da un arranque rápido en volúmenes intactos.
    /// Drop the persistent free-list pointer and return the old chain so the
    /// caller can release it *after* the superblock is durable (#1108).
    fn take_freelist_chain(&mut self) -> Vec<u64> {
        if !self.freelist.dirty && self.sb.freelist_lba == 0 {
            return Vec::new();
        }
        self.sb.freelist_lba = 0;
        self.freelist.dirty = false;
        core::mem::take(&mut self.freelist_chain)
    }

    /// Persistir la tabla de snapshots (nodo tipo 4, una sola página) y
    /// actualizar `sb.snapshot_table_lba`. La tabla vacía se representa con
    /// `snapshot_table_lba = 0` (no ocupa bloque).
    ///
    /// #1044: la tabla se escribe siempre en un bloque **nuevo** (COW). El
    /// bloque anterior solo se libera después de que `save_sb` publique el
    /// superbloque; así un corte a mitad nunca deja el superbloque apuntando a
    /// una tabla a medio escribir.
    fn save_snapshot_table(&mut self) -> Result<(), ()> {
        // Sin cambios desde la última persistencia → nada que hacer.
        if !self.snapshot_dirty {
            return Ok(());
        }
        if self.snapshot_table.snapshot_count() == 0 {
            if self.sb.snapshot_table_lba != 0 {
                self.pending_snapshot_free.push(self.sb.snapshot_table_lba);
                self.sb.snapshot_table_lba = 0;
            }
            self.snapshot_dirty = false;
            return Ok(());
        }

        // COW: nunca reutilizar el bloque actual.
        let new_lba = match self.freelist.alloc(1) {
            Some((lba, _)) => lba,
            // Keep the dirty flag: the table is retried by the next save.
            None => return Err(()),
        };
        let mut buf = [0u8; NODE_SIZE];
        self.snapshot_table.serialize(&mut buf);
        if !self.write_block_raw(new_lba, &buf) {
            self.freelist.free(new_lba, 1);
            return Err(());
        }
        let old_lba = self.sb.snapshot_table_lba;
        self.sb.snapshot_table_lba = new_lba;
        if old_lba != 0 {
            self.pending_snapshot_free.push(old_lba);
        }
        self.snapshot_dirty = false;
        Ok(())
    }


    /// Reclamar la basura COW. Solo es seguro con la tabla de snapshots vacía:
    /// con snapshots presentes un nodo reemplazado puede seguir siendo
    /// alcanzable desde una raíz antigua, así que se retiene hasta PURGE.
    ///
    /// Es seguro ahora que `propagate_dir_root` actualiza el `DirEntry` del
    /// padre al cambiar la raíz de un subdirectorio (#563).
    /// Take the COW garbage without handing it to the free list yet.
    ///
    /// #1108: freeing is only safe once the new superblock is durable. Until
    /// then the old on-disk superblock still references these blocks, and a
    /// failed commit followed by an allocation would overwrite live metadata.
    fn take_cow_garbage(&mut self) -> Vec<(u64, u32)> {
        if self.snapshot_table.snapshot_count() > 0 {
            return Vec::new();
        }
        core::mem::take(&mut self.cow_garbage)
    }

    /// Return the deferred COW garbage to the free list after the superblock
    /// that made it unreachable has been flushed.
    fn free_cow_garbage(&mut self, garbage: Vec<(u64, u32)>) {
        // Never hand the same range to the free list twice: duplicate entries
        // in `cow_garbage` would create overlapping free regions and `alloc`
        // could return one block to two files (#753). `FreeList::free` also
        // ignores a range that is already free.
        let mut seen: alloc::vec::Vec<(u64, u32)> = alloc::vec::Vec::new();
        for (lba, len) in garbage {
            // Los bloques 0 (superblock) y 1 (raíz inicial) están reservados:
            // no se reintroducen en la free list.
            if lba < 2 || len == 0 || seen.contains(&(lba, len)) {
                continue;
            }
            seen.push((lba, len));
            self.freelist.free(lba, len);
            // Una página *sucia* cacheada para un bloque que acaba de
            // liberarse puede volcarse más tarde —después de que la free list
            // lo entregue a otro fichero— y sobrescribir sus datos. Al liberar,
            // el contenido del bloque ya no importa: se descarta.
            invalidate_cache(&self.io_stack, lba * 8, len as u64 * 8);
        }
    }

    /// Todos los bloques alcanzables desde las raíces vivas (directorios,
    /// extents de datos y árboles de snapshots), ordenados y sin duplicados.
    ///
    /// Devuelve `None` si el volumen está corrupto (ciclo en el B-tree,
    /// profundidad anómala o más raíces de directorio que bloques): en ese
    /// caso el llamante no debe reconstruir la free list, porque los bloques
    /// no visitados se marcarían libres y se reutilizarían (#986/#987).
    fn live_blocks(&self) -> Option<Vec<u64>> {
        let mut used: Vec<u64> = alloc::vec![0, 1];
        let mut pending: Vec<u64> = Vec::new();
        // Un árbol corrupto puede encadenar directorios en ciclo (`.`/`..` o
        // una entrada que apunta a su propia raíz): sin este conjunto el
        // recorrido no termina.
        let mut visited: BTreeSet<u64> = BTreeSet::new();
        if self.sb.root_btree_lba != 0 {
            pending.push(self.sb.root_btree_lba);
        }
        // Las raíces de los snapshots referencian árboles/datos que siguen vivos.
        for (_, snap) in self.snapshot_table.list() {
            if snap.root_lba != 0 {
                pending.push(snap.root_lba);
            }
        }
        while let Some(dir_root) = pending.pop() {
            if dir_root == 0 || !visited.insert(dir_root) {
                continue;
            }
            // Cada raíz de directorio ocupa un bloque del volumen; más raíces
            // distintas que bloques solo puede venir de una imagen corrupta.
            if roots_exceed_volume(visited.len(), self.sb.num_blocks) {
                kerror!(
                    crate::log::LogSubsys::Fs,
                    "ne2: más raíces de directorio que bloques; free list no reconstruible"
                );
                return None;
            }
            if !self.collect_directory_blocks(dir_root, &mut used, &mut pending) {
                return None;
            }
        }
        // El nodo de la tabla de snapshots también está en uso.
        if self.sb.snapshot_table_lba != 0 {
            used.push(self.sb.snapshot_table_lba);
        }
        // La tabla de descriptores de seguridad tiene su propio B-tree y no es
        // alcanzable desde la raíz de directorios. Si se omite aquí,
        // `recover_freelist` la marca libre tras cualquier mutación (que deja
        // `freelist_lba = 0`) y la primera asignación del siguiente montaje
        // reutiliza sus bloques: los perfiles pierden su DACL.
        let security_root = self.sb.security_lba();
        if security_root != 0
            && BTree::walk_lbas(self, security_root, &mut |lba| used.push(lba)).is_err()
        {
            kerror!(
                crate::log::LogSubsys::Fs,
                "ne2: árbol de seguridad corrupto; free list no reconstruible"
            );
            return None;
        }
        used.sort_unstable();
        used.dedup();
        Some(used)
    }

    /// Primer bloque que el árbol referencia y la free list da por libre.
    ///
    /// `Ok(None)` means the trees are consistent; `Err(())` means the volume
    /// itself is corrupt (cycle/overflow) and must not be mounted (#986).
    fn first_inconsistent_free_block(&self) -> Result<Option<u64>, ()> {
        for lba in self.live_blocks().ok_or(())? {
            if lba >= 2 && self.freelist.contains(lba) {
                return Ok(Some(lba));
            }
        }
        Ok(None)
    }

    /// Reconstruir la free list como complemento de los bloques vivos.
    ///
    /// Marca como usados los nodos B-tree de **todos** los directorios, sus
    /// extents de datos, los bloques 0/1, el nodo de la tabla de snapshots y
    /// los árboles de los snapshots. Necesario porque la free list no se
    /// persiste en cada guardado (lazy).
    fn recover_freelist(&mut self) -> Result<(), ()> {
        let total = self.sb.num_blocks;
        let used = self.live_blocks().ok_or(())?;
        self.freelist = FreeList::from_used(&used, total);
        self.freelist_chain.clear();
        // Reconstruida: no hace falta persistirla (se reconstruirá al montar).
        self.freelist.dirty = false;
        Ok(())
    }

    /// Marcar los bloques usados por el B-tree de `dir_root` y encolar los
    /// subdirectorios encontrados para su propio recorrido.
    fn collect_directory_blocks(&self, dir_root: u64, used: &mut Vec<u64>, pending: &mut Vec<u64>) -> bool {
        if BTree::walk_lbas(self, dir_root, &mut |lba| used.push(lba)).is_err() {
            kerror!(
                crate::log::LogSubsys::Fs,
                "ne2: B-tree de directorio corrupto (ciclo/profundidad)"
            );
            return false;
        }
        BTree::walk(self, dir_root, &mut |entry| {
            let e = DirEntryV2::from_btree_entry(entry);
            if e.extent_lba != 0 && e.extent_count > 0 {
                let end = e.extent_lba.saturating_add(e.extent_count as u64);
                for b in e.extent_lba..end {
                    used.push(b);
                }
            }
            if e.is_dir() && e.extent_lba != 0 && e.extent_lba != dir_root {
                pending.push(e.extent_lba);
            }
        }).is_ok()
    }

    fn alloc_inum(&mut self) -> u32 {
        // #1110: never reuse an inode slot while the volume is mounted.
        // Handles and the Ob layer reference `(drive,inode)` without a
        // generation; reusing a slot after delete would make an old handle
        // read/write the newly created file. A remount rebuilds the cache.
        // This trades bounded memory for correctness until inode generations
        // are part of the handle ABI.
        let i = self.next_inode; self.next_inode += 1; i
    }

    /// Live B-tree root of a directory inode (#756).
    ///
    /// The cached `root` can be stale after another handle COWs the directory.
    /// Resolve the directory entry through the live tree of its parent,
    /// recursively up to the volume root. Returns `None` for a deleted/
    /// inconsistent inode.
    fn live_dir_root(&self, inode: u32) -> Option<u64> {
        self.live_dir_root_at(inode, 0)
    }

    fn live_dir_root_at(&self, inode: u32, depth: usize) -> Option<u64> {
        if inode == 0 {
            return Some(self.sb.root_btree_lba);
        }
        if depth > 64 {
            return None;
        }
        let cached = self.inode_cache.get(inode as usize).and_then(|x| x.as_ref())?;
        let parent = cached.parent?;
        let parent_root = self.live_dir_root_at(parent, depth + 1)?;
        let name = core::str::from_utf8(&cached.entry.name).ok()?;
        let entry = dir_lookup(self, parent_root, name)?;
        if !entry.is_dir() {
            return None;
        }
        Some(entry.extent_lba)
    }

    /// Current on-disk entry for a file/directory inode (#756). File writes
    /// must start from the live size/extent, not from the cached snapshot.
    fn live_entry(&self, inode: u32) -> Option<DirEntryV2> {
        if inode == 0 {
            return None;
        }
        let cached = self.inode_cache.get(inode as usize).and_then(|x| x.as_ref())?;
        let parent = cached.parent?;
        let parent_root = self.live_dir_root(parent)?;
        let name = core::str::from_utf8(&cached.entry.name).ok()?;
        dir_lookup(self, parent_root, name)
    }

    /// Invalidate every cached inode for `(parent, name, is_dir)` after a
    /// delete, so an old handle cannot resurrect the entry (#756).
    // ── Extended attributes (#80) ─────────────────────────────────

    fn xattr_valid_name(name: &str) -> bool {
        if name.is_empty() || name.len() > 64 || name.bytes().any(|b| b == 0) {
            return false;
        }
        ["user.", "system.", "security.", "trusted."]
            .iter()
            .any(|p| name.starts_with(p))
    }

    fn xattr_decode(buf: &[u8; NODE_SIZE]) -> Result<Vec<(String, Vec<u8>)>, VfsError> {
        let count = u16::from_le_bytes([buf[0], buf[1]]) as usize;
        let mut out = Vec::with_capacity(count);
        let mut off = 2usize;
        for _ in 0..count {
            if off >= NODE_SIZE { return Err(VfsError::IOError); }
            let nl = buf[off] as usize;
            off += 1;
            if nl == 0 || nl > 64 || off + nl + 2 > NODE_SIZE {
                return Err(VfsError::IOError);
            }
            let name = core::str::from_utf8(&buf[off..off + nl])
                .map_err(|_| VfsError::IOError)?
                .to_string();
            off += nl;
            let vl = u16::from_le_bytes([buf[off], buf[off + 1]]) as usize;
            off += 2;
            if vl > 1024 || off + vl > NODE_SIZE {
                return Err(VfsError::IOError);
            }
            out.push((name, buf[off..off + vl].to_vec()));
            off += vl;
        }
        Ok(out)
    }

    fn xattr_encode(attrs: &[(String, Vec<u8>)]) -> Option<[u8; NODE_SIZE]> {
        if attrs.len() > u16::MAX as usize { return None; }
        let mut buf = [0u8; NODE_SIZE];
        buf[0..2].copy_from_slice(&(attrs.len() as u16).to_le_bytes());
        let mut off = 2usize;
        for (name, value) in attrs {
            let n = name.as_bytes();
            if n.len() > 64 || value.len() > 1024 || off + 1 + n.len() + 2 + value.len() > NODE_SIZE {
                return None;
            }
            buf[off] = n.len() as u8;
            off += 1;
            buf[off..off + n.len()].copy_from_slice(n);
            off += n.len();
            buf[off..off + 2].copy_from_slice(&(value.len() as u16).to_le_bytes());
            off += 2;
            buf[off..off + value.len()].copy_from_slice(value);
            off += value.len();
        }
        Some(buf)
    }

    fn read_xattrs(&self, lba: u32) -> Result<Vec<(String, Vec<u8>)>, VfsError> {
        if lba == 0 {
            return Ok(Vec::new());
        }
        let mut buf = [0u8; NODE_SIZE];
        if !self.read_block_raw(lba as u64, &mut buf) {
            return Err(VfsError::IOError);
        }
        Self::xattr_decode(&buf)
    }

    /// Publish a new xattr block pointer in the inode's directory entry.
    fn publish_xattr_lba(&mut self, inode: u32, new_lba: u32) -> Result<(), VfsError> {
        let (mut entry, parent) = self
            .inode_cache
            .get(inode as usize)
            .and_then(|x| x.as_ref())
            .map(|c| (c.entry.clone(), c.parent))
            .ok_or(VfsError::NotFound)?;
        let parent = parent.ok_or(VfsError::NotImplemented)?; // root has no entry
        let current_dir_root = self.live_dir_root(parent).ok_or(VfsError::IOError)?;
        let name = core::str::from_utf8(&entry.name)
            .map_err(|_| VfsError::InvalidPath)?
            .to_string();
        entry = dir_lookup(self, current_dir_root, &name).unwrap_or(entry);
        entry.xattr_lba = new_lba;
        let mut tmp = [0u8; DIRENTRY_SIZE];
        entry.serialize(&mut tmp).map_err(|_| VfsError::IOError)?;
        let mut garbage = Vec::new();
        let new_root = BTree::insert_tracked(self, current_dir_root, entry.name.as_slice(), &tmp, &mut garbage)
            .ok_or_else(|| self.cow_error())?;
        if !self.propagate_dir_root(parent, new_root) {
            return Err(VfsError::IOError);
        }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }
        if let Some(c) = self.inode_cache.get_mut(inode as usize).and_then(|x| x.as_mut()) {
            c.entry.xattr_lba = new_lba;
            if !c.entry.is_dir() { c.root = new_root; }
        }
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    fn xattr_write_block(&mut self, attrs: &[(String, Vec<u8>)]) -> Result<u32, VfsError> {
        let buf = Self::xattr_encode(attrs).ok_or(VfsError::NoSpace)?;
        let lba = self.freelist.alloc_blocks(1).ok_or(VfsError::NoSpace)?;
        if !self.write_block_raw(lba, &buf) {
            self.cow_garbage.push((lba, 1));
            return Err(VfsError::IOError);
        }
        Ok(lba as u32)
    }

    pub fn get_xattr(&self, inode: u32, name: &str, buf: &mut [u8]) -> Result<usize, VfsError> {
        if !Self::xattr_valid_name(name) {
            return Err(VfsError::InvalidPath);
        }
        let entry = self.live_entry(inode).ok_or(VfsError::NotFound)?;
        let attrs = self.read_xattrs(entry.xattr_lba)?;
        let value = attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v)
            .ok_or(VfsError::NotFound)?;
        if buf.len() < value.len() {
            return Err(VfsError::NoSpace);
        }
        buf[..value.len()].copy_from_slice(value);
        Ok(value.len())
    }

    pub fn list_xattr(&self, inode: u32, buf: &mut [u8]) -> Result<usize, VfsError> {
        let entry = self.live_entry(inode).ok_or(VfsError::NotFound)?;
        let attrs = self.read_xattrs(entry.xattr_lba)?;
        let mut out = 0usize;
        for (name, _) in &attrs {
            if out + name.len() + 1 > buf.len() {
                return Err(VfsError::NoSpace);
            }
            buf[out..out + name.len()].copy_from_slice(name.as_bytes());
            out += name.len();
            buf[out] = 0;
            out += 1;
        }
        Ok(out)
    }

    pub fn set_xattr(&mut self, inode: u32, name: &str, value: &[u8]) -> Result<(), VfsError> {
        if !Self::xattr_valid_name(name) {
            return Err(VfsError::InvalidPath);
        }
        if value.len() > 1024 {
            return Err(VfsError::NoSpace);
        }
        let entry = self.live_entry(inode).ok_or(VfsError::NotFound)?;
        let mut attrs = self.read_xattrs(entry.xattr_lba)?;
        let old_lba = entry.xattr_lba;
        match attrs.iter_mut().find(|(n, _)| n == name) {
            Some((_, v)) => *v = value.to_vec(),
            None => attrs.push((name.to_string(), value.to_vec())),
        }
        let new_lba = self.xattr_write_block(&attrs)?;
        if let Err(e) = self.publish_xattr_lba(inode, new_lba) {
            self.cow_garbage.push((new_lba as u64, 1));
            return Err(e);
        }
        if old_lba != 0 {
            self.cow_garbage.push((old_lba as u64, 1));
        }
        Ok(())
    }

    pub fn remove_xattr(&mut self, inode: u32, name: &str) -> Result<(), VfsError> {
        if !Self::xattr_valid_name(name) {
            return Err(VfsError::InvalidPath);
        }
        let entry = self.live_entry(inode).ok_or(VfsError::NotFound)?;
        let mut attrs = self.read_xattrs(entry.xattr_lba)?;
        let before = attrs.len();
        attrs.retain(|(n, _)| n != name);
        if attrs.len() == before {
            return Err(VfsError::NotFound);
        }
        let old_lba = entry.xattr_lba;
        let new_lba = if attrs.is_empty() {
            0
        } else {
            self.xattr_write_block(&attrs)?
        };
        if let Err(e) = self.publish_xattr_lba(inode, new_lba) {
            if new_lba != 0 { self.cow_garbage.push((new_lba as u64, 1)); }
            return Err(e);
        }
        if old_lba != 0 {
            self.cow_garbage.push((old_lba as u64, 1));
        }
        Ok(())
    }

    fn invalidate_cached_child(&mut self, parent: u32, name: &[u8], is_dir: bool) {
        let mut freed = Vec::new();
        for (idx, slot) in self.inode_cache.iter().enumerate() {
            if let Some(cached) = slot {
                if cached.parent == Some(parent)
                    && cached.entry.is_dir() == is_dir
                    && cached.entry.name == name
                {
                    freed.push(idx as u32);
                }
            }
        }
        for idx in freed {
            self.inode_cache[idx as usize] = None;
            // #1110: keep the slot pinned until remount; see alloc_inum().
        }
    }

    /// Update cached entries after a rename (the inode keeps its identity).
    fn rename_cached_child(&mut self, parent: u32, old: &[u8], new: &[u8], is_dir: bool) {
        for slot in self.inode_cache.iter_mut() {
            if let Some(cached) = slot {
                if cached.parent == Some(parent)
                    && cached.entry.is_dir() == is_dir
                    && cached.entry.name == old
                {
                    cached.entry.name = new.to_vec();
                }
            }
        }
    }

    /// Cachear una entrada. Para directorios, `root` es la raíz de su B-tree
    /// (`entry.extent_lba`); para ficheros, `fallback_root` (raíz del directorio
    /// padre). `parent` es el inode del directorio que la contiene.
    fn cache(&mut self, parent: u32, entry: DirEntryV2, fallback_root: u64) -> u32 {
        // Un directorio sin árbol propio (`extent_lba == 0`, habitual en las
        // imágenes para directorios vacíos como `\Users` o `\Program Files`)
        // tiene una raíz **vacía**, no la del padre. Heredar `fallback_root`
        // hacía que crear `\Users\algo` insertase la entrada en el árbol de
        // la raíz del volumen y dejase `\Users` apuntando a una copia de ese
        // árbol: dos directorios compartían raíz, cualquier liberación de un
        // bloque rompía al otro y, en cascada, los datos de un fichero podían
        // acabar siendo un nodo del árbol (#753).
        let root = if entry.is_dir() { entry.extent_lba } else { fallback_root };
        let is_dir = entry.is_dir();
        // La identidad es (padre, nombre, tipo), no la raíz: el LBA cambia en
        // cada COW y se reutiliza tras liberar. Esto vale también para
        // ficheros: dos lookups del mismo nombre deben compartir inodo para
        // que dos handles no diverjan tamaño/extent (#756).
        for i in 0..self.inode_cache.len() {
            if let Some(c) = &self.inode_cache[i] {
                if c.parent == Some(parent)
                    && c.entry.is_dir() == is_dir
                    && c.entry.name == entry.name
                {
                    let i = i as u32;
                    if let Some(c) = self.inode_cache[i as usize].as_mut() {
                        c.root = root;
                        c.entry = entry;
                    }
                    return i;
                }
            }
        }
        let i = self.alloc_inum();
        if i as usize >= self.inode_cache.len() { self.inode_cache.resize(i as usize + 1, None); }
        self.inode_cache[i as usize] = Some(CachedInode { root, entry, parent: Some(parent) });
        i
    }

    /// Propagar un cambio de raíz de B-tree del directorio `inode` hacia arriba:
    /// actualiza su `DirEntry.extent_lba` en el directorio padre, reinserta esa
    /// entrada en el árbol del padre (COW) y continúa con el abuelo. Para la
    /// raíz (inode 0) actualiza `sb.root_btree_lba`.
    ///
    /// Devuelve `false` si algún eslabón no se pudo publicar. En ese caso el
    /// llamante **no debe** liberar los nodos viejos: el padre sigue
    /// apuntando a la raíz anterior. Se acumula toda la basura y solo se
    /// entrega a `cow_garbage` si la cadena completa tuvo éxito.
    fn propagate_dir_root(&mut self, inode: u32, new_root: u64) -> bool {
        let mut garbage = Vec::new();
        let ok = self.propagate_dir_root_inner(inode, new_root, &mut garbage);
        if ok {
            for lba in garbage {
                self.cow_garbage.push((lba, 1));
            }
        }
        ok
    }

    fn propagate_dir_root_inner(
        &mut self,
        inode: u32,
        new_root: u64,
        garbage: &mut Vec<u64>,
    ) -> bool {
        if inode == 0 {
            self.sb.root_btree_lba = new_root;
            if let Some(c) = self.inode_cache.get_mut(0).and_then(|x| x.as_mut()) {
                c.root = new_root;
            }
            return true;
        }
        let (name, mut entry, parent) = match self.inode_cache.get(inode as usize).and_then(|x| x.as_ref()) {
            Some(c) => (c.entry.name.clone(), c.entry.clone(), c.parent),
            None => return false,
        };
        entry.extent_lba = new_root;
        if let Some(c) = self.inode_cache.get_mut(inode as usize).and_then(|x| x.as_mut()) {
            c.root = new_root;
            c.entry.extent_lba = new_root;
        }
        let parent = match parent { Some(p) => p, None => return false };
        // The parent's cached root can be stale if another handle COW'd it;
        // always insert against its live tree (#756). Never fall back to
        // `c.root`: it may point at an already-freed node.
        let parent_root = match self.live_dir_root(parent) {
            Some(root) => root,
            None => return false,
        };
        let mut tmp = [0u8; DIRENTRY_SIZE];
        if entry.serialize(&mut tmp).is_err() { return false; }
        let new_parent_root = match BTree::insert_tracked(self, parent_root, &name, &tmp.to_vec(), garbage) {
            Some(r) => r,
            None => return false,
        };
        // Keep sibling caches coherent: files store the parent's root as their
        // fallback, and duplicate directory inodes for this entry must point at
        // the same live tree.
        for slot in self.inode_cache.iter_mut() {
            if let Some(c) = slot {
                if c.entry.is_dir() {
                    if c.parent == Some(parent) && c.entry.name == name {
                        c.root = new_root;
                        c.entry.extent_lba = new_root;
                    }
                } else if c.parent == Some(parent) {
                    c.root = new_parent_root;
                }
            }
        }
        self.propagate_dir_root_inner(parent, new_parent_root, garbage)
    }

    /// Classify a failed COW B-tree operation (#760): a full volume is
    /// `NoSpace`; anything else is an I/O or corruption error.
    fn cow_error(&self) -> VfsError {
        if self.freelist.total_free() == 0 { VfsError::NoSpace } else { VfsError::IOError }
    }

    /// Publish the root returned by a delete: `None` means the directory became
    /// empty. Update the cached root and the parent entry (0 = empty dir) so a
    /// later insert does not use the freed node (#844). The volume root keeps
    /// an empty leaf instead of a null root.
    fn publish_dir_root(&mut self, dir_inode: u32, new_root: Option<u64>) -> Result<(), VfsError> {
        let root = match new_root {
            Some(root) => root,
            None if dir_inode == 0 => {
                let empty = BTreeNode::new(NodeType::Leaf);
                self.write_node(&empty).ok_or(VfsError::NoSpace)?
            }
            None => 0,
        };
        if !self.propagate_dir_root(dir_inode, root) {
            return Err(VfsError::IOError);
        }
        Ok(())
    }

    /// Leer bytes de un `DirEntry` (inline o extents). Usado por `read` y por la
    /// extracción desde snapshots.
    fn read_entry_bytes(&self, entry: &DirEntryV2, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        let abs_lba = self.io_stack.translate_lba(entry.extent_lba * 8);
        let dev_id = self.io_stack.device_id;
        let mut adj_entry = entry.clone();
        adj_entry.extent_lba = abs_lba;
        // Lock order: PAGE_CACHE before BLOCK_DEVICES (#343). The `with_*`
        // helpers add preempt-disable + lock-order instrumentation.
        crate::globals::with_page_cache(|pc| {
            crate::globals::with_block_devices(|bdevs| {
                let dev = bdevs.get(dev_id).ok_or(VfsError::IOError)?;
                file_read(&adj_entry, offset, buf, &mut *pc, dev_id as u64, dev).map_err(|_| VfsError::IOError)
            })
        })
    }

    /// Resolver `path` (relativo al volumen, con o sin `X:` inicial) dentro del
    /// árbol cuya raíz es `root`. Devuelve el `DirEntry` final.
    fn resolve_entry_in(&mut self, root: u64, path: &str) -> Option<DirEntryV2> {
        let comps = path_components(path);
        if comps.is_empty() { return None; }
        let mut cur = root;
        for (i, c) in comps.iter().enumerate() {
            let e = dir_lookup(self, cur, c)?;
            if i + 1 == comps.len() { return Some(e); }
            if !e.is_dir() || e.extent_lba == 0 { return None; }
            cur = e.extent_lba;
        }
        None
    }

    /// Resolver el directorio padre de `path` en el árbol actual, devolviendo
    /// (inode del padre, nombre final).
    fn resolve_parent_inode(&mut self, path: &str) -> Option<(u32, alloc::string::String)> {
        let comps = path_components(path);
        if comps.is_empty() { return None; }
        let mut inode = 0u32;
        for c in &comps[..comps.len() - 1] {
            let n = self.lookup(inode, c).ok()?;
            inode = n.inode;
        }
        Some((inode, comps[comps.len() - 1].clone()))
    }

    fn save_sb(&mut self) -> Result<(), ()> {
        // #1108: every block freed by this commit is still referenced by the
        // old on-disk superblock until the new one is durable. Defer the frees
        // and roll the in-memory state back if the commit fails.
        let old_version = self.sb.root_version;
        let old_timestamp = self.sb.root_timestamp;
        let old_freelist_lba = self.sb.freelist_lba;
        let old_freelist_dirty = self.freelist.dirty;
        let old_chain = self.freelist_chain.clone();

        let rollback = |fs: &mut Self, chain: Vec<u64>, garbage: Vec<(u64, u32)>| {
            fs.sb.root_version = old_version;
            fs.sb.root_timestamp = old_timestamp;
            fs.sb.freelist_lba = old_freelist_lba;
            fs.freelist.dirty = old_freelist_dirty;
            fs.freelist_chain = chain;
            fs.cow_garbage.extend(garbage);
        };

        self.sb.root_version = self.sb.root_version.wrapping_add(1);
        self.sb.root_timestamp = crate::hal::get_ticks();
        // La tabla de snapshots se persiste antes que la free list: así el
        // bloque que ocupa queda excluido de la lista serializada.
        if self.save_snapshot_table().is_err() {
            rollback(self, old_chain, Vec::new());
            return Err(());
        }
        // Take the reclaimed nodes but free them only after the publish.
        let garbage = self.take_cow_garbage();
        // Persistir la free list: actualiza `sb.freelist_lba`.
        let chain = self.take_freelist_chain();
        // #1115: data/B-tree/freelist writes must reach the medium before the
        // superblock is published. Without this barrier a reset can persist
        // sector 0 while the metadata it references is still in the device
        // cache (the final flush below then comes too late).
        if self.io_stack.flush().is_err() {
            rollback(self, chain, garbage);
            return Err(());
        }
        self.sb.num_used = self.sb.num_blocks.saturating_sub(self.freelist.total_free());
        self.sb.num_free = self.freelist.total_free();
        let cksum = superblock_crc(&self.sb).to_le_bytes();
        self.sb.reserved[..4].copy_from_slice(&cksum);
        let raw = unsafe { core::slice::from_raw_parts(&self.sb as *const _ as *const u8, 512) };
        let mut sector = [0u8; 512];
        sector.copy_from_slice(raw);
        // A failed superblock write must reach the caller: reporting success
        // would claim a commit that never hit the device (#757).
        if self.io_stack.write_sector(0, &sector).is_err() {
            rollback(self, chain, garbage);
            return Err(());
        }
        invalidate_cache(&self.io_stack, 0, 1);
        // #975: publish only after the device cache is flushed; a successful
        // commit must survive a power cut. If this fails the on-disk
        // superblock may still be the old one, so keep the frees deferred.
        if self.io_stack.flush().is_err() {
            rollback(self, chain, garbage);
            return Err(());
        }
        // #1044/#1108: the new superblock is durable and no longer references
        // the old snapshot table, free-list chain or COW garbage.
        for lba in core::mem::take(&mut self.pending_snapshot_free) {
            if lba >= 2 {
                self.freelist.free(lba, 1);
            }
        }
        for lba in chain {
            // Blocks 0/1 are reserved: the superblock and the initial root (or
            // the image builder's free-list head). Releasing block 1 handed it
            // to the next allocation and made an empty directory point at
            // metadata (#1100).
            if lba >= 2 {
                self.freelist.free(lba, 1);
            }
        }
        self.free_cow_garbage(garbage);
        Ok(())
    }
}

/// Componentes de un path de volumen (`C:\A\B` o `\A\B`), sin el prefijo de
/// unidad ni separadores vacíos.
fn path_components(path: &str) -> Vec<alloc::string::String> {
    let p = if path.len() >= 2 && path.as_bytes()[1] == b':' { &path[2..] } else { path };
    p.split(['\\', '/']).filter(|s| !s.is_empty()).map(alloc::string::String::from).collect()
}

/// CRC32 de integridad del superblock. Cubre los 512 bytes con el propio
/// campo de checksum (`reserved[0..4]`) puesto a cero. Debe coincidir con
/// `SuperblockNE2::checksum` en `fs/fsck/ne2.rs`.
fn superblock_crc(sb: &SuperblockNE2) -> u32 {
    let raw = unsafe { core::slice::from_raw_parts(sb as *const _ as *const u8, 512) };
    let mut buf = [0u8; 512];
    buf.copy_from_slice(raw);
    buf[SB_CHECKSUM_OFFSET..SB_CHECKSUM_OFFSET + 4].fill(0);
    crc32(&buf)
}

/// Leer el sector 0 directamente del dispositivo, sin pasar por el page cache.
fn read_superblock_raw(io_stack: &IoStack) -> Result<[u8; 512], ()> {
    let abs_sector = io_stack.translate_lba(0);
    let dev_id = io_stack.device_id;
    crate::globals::with_block_devices(|bdevs| {
        let dev = bdevs.get(dev_id).ok_or(())?;
        dev.read_sector(abs_sector)
    })
}

/// Invalidar en el page cache un rango de sectores absolutos.
fn invalidate_cache(io_stack: &IoStack, start_sector: u64, count: u64) {
    let abs = io_stack.translate_lba(start_sector);
    crate::globals::with_page_cache(|pc| {
        pc.invalidate_range(io_stack.device_id as u64, abs, abs + count);
    });
}

impl FileSystem for NeoDosFsV2 {
    fn read(&self, inode: u32, offset: u64, buf: &mut [u8]) -> Result<usize, VfsError> {
        let entry = self
            .live_entry(inode)
            .or_else(|| self.inode_cache.get(inode as usize).and_then(|x| x.as_ref()).map(|c| c.entry.clone()))
            .ok_or(VfsError::NotFound)?;
        self.read_entry_bytes(&entry, offset, buf)
    }

    fn write(&mut self, inode: u32, offset: u64, buf: &[u8]) -> Result<usize, VfsError> {
        let (parent, cached_entry) = self
            .inode_cache
            .get(inode as usize)
            .and_then(|x| x.as_ref())
            .map(|c| (c.parent, c.entry.clone()))
            .ok_or(VfsError::NotFound)?;
        // Resolve both the parent directory's live root and the file's live
        // entry. Two handles (or a handle and a create) must never publish an
        // obsolete branch (#756).
        let insert_root = match parent {
            Some(p) => self.live_dir_root(p).ok_or(VfsError::NotFound)?,
            None => self.sb.root_btree_lba,
        };
        let entry = match self.live_entry(inode) {
            Some(entry) => entry,
            None if parent.is_none() => cached_entry,
            None => return Err(VfsError::NotFound),
        };
        let dev_id = self.io_stack.device_id;
        let part_base = self.io_stack.translate_lba(0);
        // Lock order: PAGE_CACHE before BLOCK_DEVICES (#343); the `with_*`
        // helpers also disable preemption and instrument the acquisition.
        let new_entry = crate::globals::with_page_cache(|pc| {
            crate::globals::with_block_devices(|bdevs| {
                let dev = bdevs.get(dev_id).ok_or(VfsError::IOError)?;
                file_write(&entry, offset, buf, &mut self.freelist, &mut *pc, dev_id as u64, dev, part_base)
                    .map_err(|_| VfsError::IOError)
            })
        })?;

        // Los extents antiguos del archivo quedan reemplazados por los nuevos
        // bloques COW; se reclamarán cuando no haya snapshots. No se encolan
        // hasta que la entrada nueva esté publicada (si la propagación falla,
        // el fichero sigue apuntando a ellos).
        let mut garbage = Vec::new();
        let new_root = BTree::insert_tracked(self, insert_root, &new_entry.name, &{
            let mut tmp = [0u8; DIRENTRY_SIZE];
            new_entry.serialize(&mut tmp).map_err(|_| VfsError::IOError)?;
            tmp.to_vec()
        }, &mut garbage).ok_or_else(|| self.cow_error())?;

        if let Some(p) = parent {
            if !self.propagate_dir_root(p, new_root) {
                return Err(VfsError::IOError);
            }
        }
        if entry.extent_lba != 0 && entry.extent_count > 0 {
            self.cow_garbage.push((entry.extent_lba, entry.extent_count));
        }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }
        if let Some(c) = self.inode_cache.get_mut(inode as usize).and_then(|x| x.as_mut()) {
            c.root = new_root;
            c.entry = new_entry;
        }
        // Commit the new root + freelist + snapshot table so the write survives a
        // crash or remount. Without this the on-disk superblock keeps pointing at
        // the pre-write root: file writes were lost and `cm_flush_key` was not
        // durable (the hive file is written in place).
        self.save_sb().map_err(|_| VfsError::IOError)?;
        Ok(buf.len())
    }

    fn flush(&mut self, inode: u32) -> Result<(), VfsError> {
        let entry = self
            .live_entry(inode)
            .or_else(|| self.inode_cache.get(inode as usize).and_then(|c| c.as_ref()).map(|c| c.entry.clone()))
            .ok_or(VfsError::NotFound)?;
        if entry.extent_lba == 0 || entry.extent_count == 0 {
            // Inline files have no extents to drain, but FlushFile must still
            // reach the device cache (#975).
            return self.io_stack.flush().map_err(|_| VfsError::IOError);
        }
        let start = self.io_stack.translate_lba(entry.extent_lba * 8);
        let end = start + entry.extent_count as u64 * 8;
        let dev_id = self.io_stack.device_id;
        crate::globals::with_page_cache(|pc| {
            crate::globals::with_block_devices(|bdevs| {
                let dev = bdevs.get(dev_id).ok_or(VfsError::IOError)?;
                pc.flush_range(dev_id as u64, start, end, dev)
                    .map_err(|_| VfsError::IOError)?;
                // #975: the page cache is on the medium only after the device's
                // volatile write cache is flushed.
                dev.flush().map_err(|_| VfsError::IOError)
            })
        })
    }

    fn lookup(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        let entry = dir_lookup(self, btree_root, name).ok_or(VfsError::NotFound)?;
        let size = if entry.inline_len > 0 { entry.inline_len as u32 } else { entry.size as u32 };
        let mode = entry.mode;
        let inum = self.cache(dir_inode, entry, btree_root);
        Ok(VfsNode { inode: inum, mode, size })
    }

    fn readdir(&mut self, dir_inode: u32, index: usize) -> Result<Option<DirEntry>, VfsError> {
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        match dir_readdir(self, btree_root, index) {
            Some(e) => {
                let inum = self.cache(dir_inode, e, btree_root);
                let cached = self.inode_cache[inum as usize].as_ref().ok_or(VfsError::NotFound)?;
                let dname = core::str::from_utf8(&cached.entry.name).unwrap_or("?");
                let size = if cached.entry.inline_len > 0 { cached.entry.inline_len as u32 } else { cached.entry.size as u32 };
                Ok(Some(DirEntry { name: dname.into(), node: VfsNode { inode: inum, mode: cached.entry.mode, size } }))
            }
            None => Ok(None),
        }
    }

    fn mkdir(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        if name.len() > NAME_MAX {
            return Err(VfsError::NameTooLong);
        }
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        // An existing name is an error: replacing it would leak the previous
        // entry's directory tree (and, if it was a file, its extents).
        if dir_lookup(self, btree_root, name).is_some() {
            return Err(VfsError::AlreadyExists);
        }
        let empty = BTreeNode::new(NodeType::Leaf);
        let subdir_root = self.write_node(&empty).ok_or(VfsError::NoSpace)?;

        let mut entry = DirEntryV2::new_dir(name);
        entry.extent_lba = subdir_root;
        entry.created = crate::hal::get_ticks(); entry.modified = entry.created;

        let mut garbage = Vec::new();
        let new_root = BTree::insert_tracked(self, btree_root, name.as_bytes(), &{
            let mut tmp = [0u8; DIRENTRY_SIZE];
            entry.serialize(&mut tmp).map_err(|_| VfsError::NameTooLong)?;
            tmp.to_vec()
        }, &mut garbage).ok_or_else(|| self.cow_error())?;
        if !self.propagate_dir_root(dir_inode, new_root) {
            return Err(VfsError::IOError);
        }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }

        self.save_sb().map_err(|_| VfsError::IOError)?;
        let inum = self.cache(dir_inode, entry, new_root);
        Ok(VfsNode { inode: inum, mode: MODE_DIR | PERM_R | PERM_W | PERM_X | PERM_D, size: 0 })
    }

    fn create(&mut self, dir_inode: u32, name: &str) -> Result<VfsNode, VfsError> {
        if name.len() > NAME_MAX {
            return Err(VfsError::NameTooLong);
        }
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        // Recreating an existing file truncates it (`create`/`>` semantics in
        // userland). Its old extents are queued after the new entry is
        // published, never leaked (#759). Recreating a directory is an error.
        let existing = dir_lookup(self, btree_root, name);
        if existing.as_ref().map(|e| e.is_dir()).unwrap_or(false) {
            return Err(VfsError::AlreadyExists);
        }
        let old_extent = existing
            .as_ref()
            .filter(|e| e.extent_lba != 0 && e.extent_count > 0)
            .map(|e| (e.extent_lba, e.extent_count));
        let old_security_id = existing.as_ref().map(|e| e.security_id).unwrap_or(0);

        let mut entry = DirEntryV2::new_file(name);
        // Keep the DACL attached to this name; the caller may still replace it.
        entry.security_id = old_security_id;
        let mut garbage = Vec::new();
        let new_root = BTree::insert_tracked(self, btree_root, name.as_bytes(), &{
            let mut tmp = [0u8; DIRENTRY_SIZE];
            entry.serialize(&mut tmp).map_err(|_| VfsError::NameTooLong)?;
            tmp.to_vec()
        }, &mut garbage).ok_or_else(|| self.cow_error())?;
        if !self.propagate_dir_root(dir_inode, new_root) {
            return Err(VfsError::IOError);
        }
        if let Some(extent) = old_extent { self.cow_garbage.push(extent); }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }
        self.save_sb().map_err(|_| VfsError::IOError)?;
        let inum = self.cache(dir_inode, entry, new_root);
        Ok(VfsNode { inode: inum, mode: MODE_FILE | PERM_R | PERM_W | PERM_X | PERM_D, size: 0 })
    }

    fn stat(&self, inode: u32) -> Result<VfsNode, VfsError> {
        let entry = self
            .live_entry(inode)
            .or_else(|| self.inode_cache.get(inode as usize).and_then(|x| x.as_ref()).map(|c| c.entry.clone()))
            .ok_or(VfsError::NotFound)?;
        let size = if entry.inline_len > 0 { entry.inline_len as u32 } else { entry.size as u32 };
        Ok(VfsNode { inode, mode: entry.mode, size })
    }

    fn security_bytes(&mut self, inode: u32) -> Option<Vec<u8>> {
        NeoDosFsV2::security_bytes(self, inode)
    }

    fn security_id(&mut self, inode: u32) -> u32 {
        self.inode_cache
            .get(inode as usize)
            .and_then(|x| x.as_ref())
            .map(|c| c.entry.security_id)
            .unwrap_or(0)
    }

    fn set_security_bytes(&mut self, inode: u32, bytes: &[u8]) -> Result<(), VfsError> {
        NeoDosFsV2::set_security_bytes(self, inode, bytes)
    }

    fn get_xattr(&self, inode: u32, name: &str, buf: &mut [u8]) -> Result<usize, VfsError> {
        NeoDosFsV2::get_xattr(self, inode, name, buf)
    }

    fn list_xattr(&self, inode: u32, buf: &mut [u8]) -> Result<usize, VfsError> {
        NeoDosFsV2::list_xattr(self, inode, buf)
    }

    fn set_xattr(&mut self, inode: u32, name: &str, value: &[u8]) -> Result<(), VfsError> {
        NeoDosFsV2::set_xattr(self, inode, name, value)
    }

    fn remove_xattr(&mut self, inode: u32, name: &str) -> Result<(), VfsError> {
        NeoDosFsV2::remove_xattr(self, inode, name)
    }

    fn remove_file(&mut self, dir_inode: u32, name: &str) -> Result<(), VfsError> {
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        let entry = dir_lookup(self, btree_root, name).ok_or(VfsError::NotFound)?;
        // Delete a directory through remove_file used to drop its entry and
        // orphan the whole subtree (#973).
        if entry.is_dir() {
            return Err(VfsError::NotAFile);
        }
        // Los extents se enrutan por la basura COW: si hay snapshots que
        // los referencian, se retienen hasta PURGE (#569). Se encolan solo
        // después de publicar el borrado.
        let removed_extent = if entry.extent_lba != 0 && entry.extent_count > 0 {
            Some((entry.extent_lba, entry.extent_count))
        } else {
            None
        };
        let mut garbage = Vec::new();
        let nr = BTree::delete_tracked(self, btree_root, name.as_bytes(), &mut garbage).ok_or_else(|| self.cow_error())?;
        self.publish_dir_root(dir_inode, nr)?;
        if let Some(extent) = removed_extent { self.cow_garbage.push(extent); }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }
        self.invalidate_cached_child(dir_inode, name.as_bytes(), false);
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    fn remove_dir(&mut self, dir_inode: u32, name: &str) -> Result<(), VfsError> {
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        let e = dir_lookup(self, btree_root, name).ok_or(VfsError::NotFound)?;
        // remove_dir used to delete files through the non-directory branch.
        if !e.is_dir() {
            return Err(VfsError::NotAFile);
        }
        let count = dir_count(self, e.extent_lba);
        if count > 0 {
            return Err(VfsError::DirectoryNotEmpty);
        }
        // El directorio vacío conserva su hoja raíz: también se libera.
        let mut removed_extent = None;
        if e.extent_lba != 0 { removed_extent = Some((e.extent_lba, 1)); }
        let mut garbage = Vec::new();
        let nr = BTree::delete_tracked(self, btree_root, name.as_bytes(), &mut garbage).ok_or_else(|| self.cow_error())?;
        self.publish_dir_root(dir_inode, nr)?;
        if let Some(extent) = removed_extent { self.cow_garbage.push(extent); }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }
        self.invalidate_cached_child(dir_inode, name.as_bytes(), true);
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    /// Publish the root returned by a delete: `None` means the directory became
    /// empty. See `NeoDosFsV2::publish_dir_root`.
    fn rename(&mut self, dir_inode: u32, old: &str, new: &str) -> Result<(), VfsError> {
        if new.len() > NAME_MAX {
            return Err(VfsError::NameTooLong);
        }
        if old == new {
            return Ok(());
        }
        let btree_root = self.live_dir_root(dir_inode).ok_or(VfsError::NotFound)?;
        let entry = dir_lookup(self, btree_root, old).ok_or(VfsError::NotFound)?;
        let entry_clone = entry.clone();
        let is_dir = entry_clone.is_dir();

        // Replacing an existing destination must not leak its extents or
        // orphan its subtree (#973). Type mismatches are rejected, and a
        // directory destination must be empty (same rule as POSIX/NT).
        let mut replaced_extent = None;
        if let Some(target) = dir_lookup(self, btree_root, new) {
            if target.is_dir() != is_dir {
                return Err(VfsError::NotAFile);
            }
            if target.is_dir() {
                if dir_count(self, target.extent_lba) > 0 {
                    return Err(VfsError::DirectoryNotEmpty);
                }
                if target.extent_lba != 0 {
                    replaced_extent = Some((target.extent_lba, 1));
                }
            } else if target.extent_lba != 0 && target.extent_count > 0 {
                replaced_extent = Some((target.extent_lba, target.extent_count));
            }
            // Drop the stale cache slot for the replaced name before the
            // source slot is renamed onto it.
            self.invalidate_cached_child(dir_inode, new.as_bytes(), is_dir);
        }

        let mut garbage = Vec::new();
        let ad = BTree::delete_tracked(self, btree_root, old.as_bytes(), &mut garbage).ok_or_else(|| self.cow_error())?;
        let ad = ad.unwrap_or(0);
        let mut renamed = entry_clone; renamed.name = new.as_bytes().to_vec();
        let nr = BTree::insert_tracked(self, ad, new.as_bytes(), &{
            let mut tmp = [0u8; DIRENTRY_SIZE];
            renamed.serialize(&mut tmp).map_err(|_| VfsError::NameTooLong)?;
            tmp.to_vec()
        }, &mut garbage).ok_or_else(|| self.cow_error())?;
        if !self.propagate_dir_root(dir_inode, nr) {
            return Err(VfsError::IOError);
        }
        if let Some(extent) = replaced_extent { self.cow_garbage.push(extent); }
        for lba in garbage { self.cow_garbage.push((lba, 1)); }
        self.rename_cached_child(dir_inode, old.as_bytes(), new.as_bytes(), is_dir);
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    fn volume_label(&self) -> Result<String, VfsError> {
        let len = self.sb.label_len as usize;
        Ok(core::str::from_utf8(&self.sb.label[..len]).unwrap_or("").into())
    }

    fn set_volume_label(&mut self, label: &str) -> Result<(), VfsError> {
        let len = label.len().min(32);
        self.sb.label_len = len as u8;
        self.sb.label[..len].copy_from_slice(&label.as_bytes()[..len]);
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    fn fs_type(&self) -> &'static str { "NE2" }
    fn total_sectors(&self) -> u64 { self.sb.num_blocks * 8 }

    fn snapshot_create(&mut self) -> Result<u64, VfsError> {
        let root_lba = self.sb.root_btree_lba;
        let timestamp = crate::hal::get_ticks();
        let id = self.snapshot_table.create(root_lba, timestamp);
        self.snapshot_dirty = true;
        self.save_sb().map_err(|_| VfsError::IOError)?;
        Ok(id)
    }

    fn snapshot_restore(&mut self, id: u64) -> Result<(), VfsError> {
        let root_lba = self.snapshot_table.restore(id).ok_or(VfsError::NotFound)?;
        // #970: blocks reachable from the snapshot root may have been queued
        // as COW garbage by writes made after the snapshot. They become live
        // again with the restore; never free them on purge/reclaim.
        let live = self.live_blocks().ok_or(VfsError::IOError)?;
        self.cow_garbage.retain(|(lba, len)| {
            !(*lba..lba.saturating_add(*len as u64))
                .any(|block| live.binary_search(&block).is_ok())
        });
        self.sb.root_btree_lba = root_lba;
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    fn snapshot_list(&mut self, buf: &mut [u8]) -> Result<usize, VfsError> {
        let entries = self.snapshot_table.list();
        let entry_size = core::mem::size_of::<SnapshotEntryRaw>();
        let max_entries = buf.len() / entry_size;
        let count = entries.len().min(max_entries);
        for i in 0..count {
            let (id, snap) = &entries[i];
            let raw = SnapshotEntryRaw {
                id: *id,
                root_lba: snap.root_lba,
                timestamp: snap.timestamp,
            };
            let offset = i * entry_size;
            if offset + entry_size <= buf.len() {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        &raw as *const SnapshotEntryRaw as *const u8,
                        buf.as_mut_ptr().add(offset),
                        entry_size,
                    );
                }
            }
        }
        Ok(entries.len())
    }

    fn snapshot_delete(&mut self, id: u64) -> Result<(), VfsError> {
        if !self.snapshot_table.delete(id) {
            return Err(VfsError::NotFound);
        }
        self.snapshot_dirty = true;
        self.save_sb().map_err(|_| VfsError::IOError)
    }

    fn snapshot_extract(&mut self, id: u64, src: &str, dst: &str) -> Result<u64, VfsError> {
        let root = self.snapshot_table.restore(id).ok_or(VfsError::NotFound)?;
        let entry = self.resolve_entry_in(root, src).ok_or(VfsError::NotFound)?;
        if entry.is_dir() { return Err(VfsError::NotAFile); }
        let size = if entry.inline_len > 0 { entry.inline_len as u64 } else { entry.size };
        const MAX_EXTRACT: u64 = 64 * 1024 * 1024;
        if size > MAX_EXTRACT { return Err(VfsError::IOError); }
        let mut data = alloc::vec![0u8; size as usize];
        if size > 0 {
            // A short read would leave the tail zeroed and silently extract a
            // truncated file. Report it instead (#709).
            let n = self.read_entry_bytes(&entry, 0, &mut data)?;
            if n as u64 != size {
                return Err(VfsError::IOError);
            }
        }
        let (parent, name) = self.resolve_parent_inode(dst).ok_or(VfsError::NotFound)?;
        if let Ok(node) = self.lookup(parent, &name) {
            // #973: extracting over a directory used to delete it through
            // remove_file. Refuse instead of destroying a subtree.
            if node.mode & MODE_DIR != 0 {
                return Err(VfsError::NotAFile);
            }
            self.remove_file(parent, &name)?;
        }
        let node = self.create(parent, &name)?;
        if size > 0 { self.write(node.inode, 0, &data)?; }
        // #1043: carry the source DACL to the restored file. `security_id`
        // lives in the snapshot's DirEntry but the descriptor is shared with
        // the live security table; a missing descriptor must fail the extract,
        // never silently produce a public copy.
        if entry.security_id != 0 {
            let bytes = self
                .security_bytes_by_id(entry.security_id)
                .ok_or(VfsError::IOError)?;
            self.set_security_bytes(node.inode, &bytes)?;
        }
        self.save_sb().map_err(|_| VfsError::IOError)?;
        Ok(size)
    }

    fn snapshot_purge(&mut self) -> Result<(), VfsError> {
        self.snapshot_table.purge();
        self.snapshot_dirty = true;
        self.save_sb().map_err(|_| VfsError::IOError)
    }
    fn fsck(&mut self, repair: bool, deep: bool, stats: &mut crate::fs::fsck::FsckStatsRaw) -> Result<(), VfsError> {
        let s = crate::fs::fsck::ne2::fsck_ne2(&self.io_stack, repair, deep);
        *stats = s.to_raw();
        Ok(())
    }
}

/// Formatear una partición con NE2 (mkfs).
/// Escribe superblock, raíz B-tree vacía y nodo de free list inicial.
pub fn mkfs_ne2(io_stack: &IoStack, num_blocks: u64, label: &str) -> Result<(), ()> {
    // Layout inicial:
    //   block 0 = superblock
    //   block 1 = raíz B-tree vacía
    //   block 2 = nodo de free list inicial
    //   blocks 3.. = bloques libres
    if num_blocks < 4 {
        return Err(());
    }

    let mut label_arr = [0u8; 32];
    let len = label.len().min(32);
    label_arr[..len].copy_from_slice(&label.as_bytes()[..len]);

    // 1. Raíz B-tree vacía (block_lba = 1 → sector 8)
    let root_node = BTreeNode::new(NodeType::Leaf);
    let mut buf = [0u8; NODE_SIZE];
    root_node.serialize(&mut buf)?;

    // 2. Nodo de free list inicial (block_lba = 2 → sector 16)
    let freelist = FreeList::with_range(3, num_blocks - 3);
    let mut flbuf = [0u8; NODE_SIZE];
    freelist.serialize(&mut flbuf, 0);

    // 3. Superblock con checksum
    let mut sb = SuperblockNE2 {
        magic: SUPERBLOCK_MAGIC,
        version: 2,
        root_btree_lba: 1,
        root_version: 1,
        root_timestamp: crate::hal::get_ticks(),
        num_blocks,
        num_used: 3,
        num_free: num_blocks - 3,
        label_len: len as u8,
        label: label_arr,
        flags: 0,
        freelist_lba: 2,
        snapshot_table_lba: 0,
        reserved: [0u8; 403],
    };
    let crc = superblock_crc(&sb).to_le_bytes();
    sb.reserved[..4].copy_from_slice(&crc);

    for i in 0..8usize {
        let mut sec = [0u8; 512];
        sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
        io_stack.write_sector(8 + i as u64, &sec)?;

        let mut fsec = [0u8; 512];
        fsec.copy_from_slice(&flbuf[i * 512..(i + 1) * 512]);
        io_stack.write_sector(16 + i as u64, &fsec)?;
    }

    let raw = unsafe { core::slice::from_raw_parts(&sb as *const _ as *const u8, 512) };
    let mut sector = [0u8; 512];
    sector.copy_from_slice(raw);
    io_stack.write_sector(0, &sector)?;

    // Evitar que un superblock/metadatos cacheados de un montaje previo
    // enmascaren el volumen recién formateado.
    invalidate_cache(io_stack, 0, 24);

    Ok(())
}

// ── Tests ──────────────────────────────────────────────────────────────

pub fn register_neodos_v2_tests() {
    use crate::fs::vfs::FileSystem;

    crate::test_case!("neofs_v2_mount_loads_persisted_freelist", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let fs = NeoDosFsV2::new(io).unwrap();
        // mkfs persiste la free list en el bloque 2 y reserva [0..=2].
        crate::test_eq!(fs.sb.freelist_lba, 2);
        crate::test_eq!(fs.freelist.region_count(), 1);
        crate::test_eq!(fs.freelist.total_free(), 253);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_freelist_survives_remount", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        // Persistencia lazy: tras una mutación la free list queda invalidada.
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        crate::test_eq!(fs.sb.freelist_lba, 0);
        drop(fs);

        // Al remontar se reconstruye y el fichero sigue accesible.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs2.sb.freelist_lba, 0);
        crate::test_true!(fs2.freelist.is_valid(256));
        crate::test_true!(fs2.freelist.total_free() > 0);
        crate::test_true!(fs2.lookup(0, "A.TXT").is_ok());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_freelist_recovers_without_persisted_list", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let num_blocks = 256u64;
        mkfs_ne2(&io, num_blocks, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        drop(fs);

        // Borrar el puntero a la free list persistida para forzar la recuperación.
        let io2 = IoStack::new(dev_id);
        let mut sb = read_superblock_raw(&io2).unwrap();
        sb[93..101].copy_from_slice(&0u64.to_le_bytes());
        io2.write_sector(0, &sb).unwrap();
        invalidate_cache(&io2, 0, 1);
        drop(io2);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs2.sb.freelist_lba, 0);
        crate::test_true!(fs2.freelist.total_free() > 0);
        crate::test_true!(fs2.freelist.is_valid(num_blocks));
        crate::test_true!(fs2.lookup(0, "A.TXT").is_ok());

        // Mutar y remontar de nuevo: se reconstruye y ambos ficheros siguen.
        fs2.create(0, "B.TXT").unwrap();
        drop(fs2);
        let mut fs3 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs3.sb.freelist_lba, 0);
        crate::test_true!(fs3.freelist.is_valid(num_blocks));
        crate::test_true!(fs3.lookup(0, "A.TXT").is_ok());
        crate::test_true!(fs3.lookup(0, "B.TXT").is_ok());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1002: a corrupt superblock must fail the mount instead of rebuilding
    // the free list from an invalid root.
    crate::test_case!("neofs_v2_mount_rejects_superblock_crc_mismatch", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut raw = read_superblock_raw(&IoStack::new(dev_id)).unwrap();
        raw[16] ^= 0xFF; // root_version; magic stays valid, CRC does not.
        crate::globals::with_block_devices(|bdevs| {
            if let Some(dev) = bdevs.get(dev_id) {
                let _ = dev.write_blocks(0, 1, &raw);
            }
        });
        crate::test_true!(NeoDosFsV2::new(IoStack::new(dev_id)).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1002: an out-of-range root must be rejected even when the CRC matches.
    crate::test_case!("neofs_v2_mount_rejects_out_of_range_root", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut raw = read_superblock_raw(&IoStack::new(dev_id)).unwrap();
        raw[8..16].copy_from_slice(&0xFFFF_FFFFu64.to_le_bytes()); // root_btree_lba
        raw[SB_CHECKSUM_OFFSET..SB_CHECKSUM_OFFSET + 4].fill(0);
        let crc = crc32(&raw);
        raw[SB_CHECKSUM_OFFSET..SB_CHECKSUM_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
        crate::globals::with_block_devices(|bdevs| {
            if let Some(dev) = bdevs.get(dev_id) {
                let _ = dev.write_blocks(0, 1, &raw);
            }
        });
        crate::test_true!(NeoDosFsV2::new(IoStack::new(dev_id)).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_snapshot_survives_remount", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        let num_blocks = 256u64;
        mkfs_ne2(&io, num_blocks, "TEST").unwrap();

        // Sin snapshots la tabla no ocupa bloque.
        let mut fs = NeoDosFsV2::new(io).unwrap();
        crate::test_eq!(fs.sb.snapshot_table_lba, 0);
        fs.create(0, "A.TXT").unwrap();

        // Crear un snapshot lo persiste (nodo tipo 4) en un bloque propio.
        let id = fs.snapshot_create().unwrap();
        let snap_lba = fs.sb.snapshot_table_lba;
        crate::test_true!(snap_lba > 0);
        crate::test_true!(fs.freelist.is_valid(num_blocks));
        drop(fs);

        // Remontar: la tabla se recupera del disco.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs2.sb.snapshot_table_lba, snap_lba);
        crate::test_eq!(fs2.snapshot_table.snapshot_count(), 1);
        let entries = fs2.snapshot_table.list();
        crate::test_eq!(entries.len(), 1);
        crate::test_eq!(entries[0].0, id);
        crate::test_true!(fs2.snapshot_restore(id).is_ok());

        // PURGE vacía la tabla y libera su bloque.
        fs2.snapshot_purge().unwrap();
        crate::test_eq!(fs2.sb.snapshot_table_lba, 0);
        crate::test_true!(fs2.freelist.is_valid(num_blocks));
        drop(fs2);

        let fs3 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs3.sb.snapshot_table_lba, 0);
        crate::test_eq!(fs3.snapshot_table.snapshot_count(), 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1044: each snapshot-table update writes a new block and only frees the
    // previous one after the superblock publishes the new location.
    crate::test_case!("neofs_v2_snapshot_table_is_cow", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let id0 = fs.snapshot_create().unwrap();
        let lba0 = fs.sb.snapshot_table_lba;
        crate::test_true!(lba0 > 0);

        let id1 = fs.snapshot_create().unwrap();
        let lba1 = fs.sb.snapshot_table_lba;
        crate::test_ne!(lba0, lba1);
        // The replaced table is only released after the new superblock hits
        // the device, so it is free now and still valid on disk.
        crate::test_true!(fs.freelist.contains(lba0));
        drop(fs);

        let fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs2.sb.snapshot_table_lba, lba1);
        crate::test_eq!(fs2.snapshot_table.snapshot_count(), 2);
        crate::test_true!(fs2.snapshot_table.restore(id0).is_some());
        crate::test_true!(fs2.snapshot_table.restore(id1).is_some());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1044: a corrupt/zeroed table must fail the mount instead of silently
    // becoming an empty table (which would lose the snapshots and reuse their
    // blocks).
    crate::test_case!("neofs_v2_corrupt_snapshot_table_refuses_mount", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.snapshot_create().unwrap();
        let lba = fs.sb.snapshot_table_lba;
        crate::test_true!(lba > 0);
        drop(fs);

        // Simulate a torn write: the table block is zeroed.
        let zero = [0u8; 512];
        crate::globals::with_block_devices(|bdevs| {
            if let Some(dev) = bdevs.get(dev_id) {
                for i in 0..8u64 {
                    let _ = dev.write_blocks(lba * 8 + i, 1, &zero);
                }
            }
        });
        crate::globals::with_page_cache(|pc| pc.invalidate_device(dev_id as u64));

        crate::test_true!(NeoDosFsV2::new(IoStack::new(dev_id)).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_subdir_persists_across_remount", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        // Crear D/, D/F.TXT, D/E/ y D/E/G.TXT (dos niveles de anidamiento).
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "D").unwrap();
        let d = fs.lookup(0, "D").unwrap().inode;
        fs.create(d, "F.TXT").unwrap();
        fs.mkdir(d, "E").unwrap();
        let e = fs.lookup(d, "E").unwrap().inode;
        fs.create(e, "G.TXT").unwrap();
        drop(fs);

        // Remontar: cada nivel debe resolver a su raíz actual (no la obsoleta).
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let d2 = fs2.lookup(0, "D").unwrap().inode;
        crate::test_true!(fs2.lookup(d2, "F.TXT").is_ok());
        let e2 = fs2.lookup(d2, "E").unwrap().inode;
        crate::test_true!(fs2.lookup(e2, "G.TXT").is_ok());

        // Modificar un subdirectorio y remontar de nuevo.
        fs2.create(d2, "H.TXT").unwrap();
        drop(fs2);
        let mut fs3 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let d3 = fs3.lookup(0, "D").unwrap().inode;
        crate::test_true!(fs3.lookup(d3, "H.TXT").is_ok());
        crate::test_true!(fs3.lookup(d3, "F.TXT").is_ok());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_file_write_persists_across_remount", {
        // Regression: NeoDosFsV2::write() must commit the superblock root, or
        // the write is lost on remount/crash (and cm_flush_key is not durable,
        // since the hive file is written in place).
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "W.TXT").unwrap();
        let ino = fs.lookup(0, "W.TXT").unwrap().inode;
        let payload = b"hello-durable";
        crate::test_eq!(fs.write(ino, 0, payload).unwrap(), payload.len());
        drop(fs);

        // Remount: the payload must survive.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let ino2 = fs2.lookup(0, "W.TXT").unwrap().inode;
        let mut buf = [0u8; 32];
        let n = fs2.read(ino2, 0, &mut buf).unwrap();
        crate::test_eq!(&buf[..n], &payload[..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_chunked_write_preserves_prefix", {
        // #748: `libhttp` hands a body over in several `sys_write` calls (the
        // syscall caps at 4 KiB). Every call after the first must preserve the
        // bytes it does not overwrite; the preserve read used the raw block LBA
        // instead of the sector LBA and kept garbage.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "C.BIN").unwrap();
        let ino = fs.lookup(0, "C.BIN").unwrap().inode;

        let head = [0xAAu8; 1024];
        let tail = [0xBBu8; 367];
        crate::test_eq!(fs.write(ino, 0, &head).unwrap(), head.len());
        crate::test_eq!(fs.write(ino, 1024, &tail).unwrap(), tail.len());

        let mut buf = [0u8; 1391];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 1391);
        crate::test_true!(buf[..1024].iter().all(|b| *b == 0xAA));
        crate::test_true!(buf[1024..].iter().all(|b| *b == 0xBB));

        // A third chunk at the end grows it again.
        let extra = [0xCCu8; 100];
        crate::test_eq!(fs.write(ino, 1391, &extra).unwrap(), extra.len());
        let mut buf2 = [0u8; 1491];
        let n2 = fs.read(ino, 0, &mut buf2).unwrap();
        crate::test_eq!(n2, 1491);
        crate::test_true!(buf2[..1024].iter().all(|b| *b == 0xAA));
        crate::test_true!(buf2[1024..1391].iter().all(|b| *b == 0xBB));
        crate::test_true!(buf2[1391..].iter().all(|b| *b == 0xCC));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_inline_append_preserves_prefix", {
        // #755: appending to an inline file (<= 16 B) panicked in Ring 0
        // because `copy_from_slice` sliced `new_size` bytes from `data.len()`.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "I.TXT").unwrap();
        let ino = fs.lookup(0, "I.TXT").unwrap().inode;

        crate::test_eq!(fs.write(ino, 0, b"ab").unwrap(), 2);
        crate::test_eq!(fs.write(ino, 2, b"cd").unwrap(), 2);

        let mut buf = [0u8; 16];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 4);
        crate::test_eq!(&buf[..n], &b"abcd"[..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_inline_partial_overwrite_keeps_rest", {
        // Overwriting the middle of an inline file must keep both sides.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "I.TXT").unwrap();
        let ino = fs.lookup(0, "I.TXT").unwrap().inode;

        crate::test_eq!(fs.write(ino, 0, b"abcdef").unwrap(), 6);
        crate::test_eq!(fs.write(ino, 2, b"XY").unwrap(), 2);

        let mut buf = [0u8; 16];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 6);
        crate::test_eq!(&buf[..n], &b"abXYef"[..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_inline_shorter_write_at_zero_keeps_rest", {
        // A write shorter than the file, at offset 0: the exact shape that used
        // to panic (`new_size == size`, `data.len() < new_size`).
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "I.TXT").unwrap();
        let ino = fs.lookup(0, "I.TXT").unwrap().inode;

        crate::test_eq!(fs.write(ino, 0, b"abcdefgh").unwrap(), 8);
        crate::test_eq!(fs.write(ino, 0, b"XY").unwrap(), 2);

        let mut buf = [0u8; 16];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 8);
        crate::test_eq!(&buf[..n], &b"XYcdefgh"[..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_inline_hole_reads_as_zero", {
        // Writing past the current EOF leaves a zero-filled hole.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "I.TXT").unwrap();
        let ino = fs.lookup(0, "I.TXT").unwrap().inode;

        crate::test_eq!(fs.write(ino, 0, b"ab").unwrap(), 2);
        crate::test_eq!(fs.write(ino, 6, b"gh").unwrap(), 2);

        let mut buf = [0xFFu8; 16];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 8);
        crate::test_eq!(&buf[..n], &[b'a', b'b', 0, 0, 0, 0, b'g', b'h'][..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1042: a hole created by writing past the old EOF in the extent path
    // must read as zeros, not as data left in a freed block.
    crate::test_case!("neofs_v2_extent_hole_reads_as_zero", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        // Poison the free blocks (data starts at block 3) before the FS hands
        // them out; a missing zero-fill would copy 0xAA into the hole.
        let pattern = [0xAAu8; 512];
        crate::globals::with_block_devices(|bdevs| {
            if let Some(dev) = bdevs.get(dev_id) {
                for lba in (3 * 8)..(16 * 8) {
                    let _ = dev.write_blocks(lba, 1, &pattern);
                }
            }
        });
        crate::globals::with_page_cache(|pc| pc.invalidate_device(dev_id as u64));

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "H.BIN").unwrap();
        let ino = fs.lookup(0, "H.BIN").unwrap().inode;

        // Inline prefix, then a write at offset 100 forces the extent path.
        crate::test_eq!(fs.write(ino, 0, b"AAAA").unwrap(), 4);
        crate::test_eq!(fs.write(ino, 100, b"BB").unwrap(), 2);

        let mut buf = [0xFFu8; 102];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 102);
        crate::test_eq!(&buf[..4], b"AAAA");
        crate::test_eq!(&buf[100..102], b"BB");
        crate::test_true!(buf[4..100].iter().all(|&b| b == 0));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1042: a new file whose first write starts above block 0 must leave the
    // whole preceding block zeroed, not expose the freed block content.
    crate::test_case!("neofs_v2_extent_hole_offset_above_block", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let pattern = [0xAAu8; 512];
        crate::globals::with_block_devices(|bdevs| {
            if let Some(dev) = bdevs.get(dev_id) {
                for lba in (3 * 8)..(16 * 8) {
                    let _ = dev.write_blocks(lba, 1, &pattern);
                }
            }
        });
        crate::globals::with_page_cache(|pc| pc.invalidate_device(dev_id as u64));

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "J.BIN").unwrap();
        let ino = fs.lookup(0, "J.BIN").unwrap().inode;

        crate::test_eq!(fs.write(ino, 4096, b"WXYZ").unwrap(), 4);

        let mut buf = [0xFFu8; 4100];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 4100);
        crate::test_true!(buf[..4096].iter().all(|&b| b == 0));
        crate::test_eq!(&buf[4096..], b"WXYZ");

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_inline_to_extents_preserves_content", {
        // Crossing INLINE_MAX switches to extents; the inline prefix and the
        // new bytes must both survive.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "G.BIN").unwrap();
        let ino = fs.lookup(0, "G.BIN").unwrap().inode;

        crate::test_eq!(fs.write(ino, 0, b"0123456789").unwrap(), 10);
        let tail = [0xEEu8; 20];
        crate::test_eq!(fs.write(ino, 10, &tail).unwrap(), tail.len());

        let mut buf = [0u8; 30];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 30);
        crate::test_eq!(&buf[..10], &b"0123456789"[..]);
        crate::test_true!(buf[10..].iter().all(|b| *b == 0xEE));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_write_rejects_offset_overflow", {
        // A write offset near u64::MAX must fail, not wrap and resize the file.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "O.TXT").unwrap();
        let ino = fs.lookup(0, "O.TXT").unwrap().inode;

        crate::test_eq!(fs.write(ino, 0, b"ab").unwrap(), 2);
        crate::test_true!(fs.write(ino, u64::MAX, b"abcdefghij").is_err());

        let mut buf = [0u8; 16];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 2);
        crate::test_eq!(&buf[..n], &b"ab"[..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_chunked_writes_many_files", {
        // #753: the 1391-byte case is intermittent in the guest. Keep the exact
        // shape (1024 + 367, offset 0 then 1024) but repeat it over several files
        // so block reuse and the page cache are exercised, not just the first
        // allocation.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        let mut names = alloc::vec::Vec::new();
        for i in 0..8u8 {
            let name = alloc::format!("F{}.BIN", i);
            fs.create(0, &name).unwrap();
            names.push(name);
        }
        for (i, name) in names.iter().enumerate() {
            let ino = fs.lookup(0, name).unwrap().inode;
            let head = [0xA0u8 + i as u8; 1024];
            let tail = [0x10u8 + i as u8; 367];
            crate::test_eq!(fs.write(ino, 0, &head).unwrap(), 1024);
            crate::test_eq!(fs.write(ino, 1024, &tail).unwrap(), 367);
        }
        for (i, name) in names.iter().enumerate() {
            let ino = fs.lookup(0, name).unwrap().inode;
            let mut buf = [0u8; 1391];
            let n = fs.read(ino, 0, &mut buf).unwrap();
            crate::test_eq!(n, 1391);
            crate::test_true!(buf[..1024].iter().all(|b| *b == 0xA0u8 + i as u8));
            crate::test_true!(buf[1024..].iter().all(|b| *b == 0x10u8 + i as u8));
        }

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_reused_blocks_do_not_leak_old_data", {
        // #753: freeing a COW extent used to leave its cached pages around; a
        // dirty one could be written back after the block had been handed to
        // another file. Delete -> recreate -> flush -> read must return only the
        // new file's bytes.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        for round in 0..4u8 {
            let name = alloc::format!("R{}.BIN", round);
            fs.create(0, &name).unwrap();
            let ino = fs.lookup(0, &name).unwrap().inode;
            let head = [0xEEu8; 1024];
            let tail = [0xEEu8; 367];
            fs.write(ino, 0, &head).unwrap();
            fs.write(ino, 1024, &tail).unwrap();
            let mut buf = [0u8; 1391];
            let n = fs.read(ino, 0, &mut buf).unwrap();
            crate::test_eq!(n, 1391);
            crate::test_true!(buf.iter().all(|b| *b == 0xEE));

            // Drop it so its blocks go back to the free list.
            fs.remove_file(0, &name).unwrap();
        }

        // After the churn, a brand-new file must still read back cleanly.
        fs.create(0, "LAST.BIN").unwrap();
        let ino = fs.lookup(0, "LAST.BIN").unwrap().inode;
        let head = [0x77u8; 1024];
        let tail = [0x77u8; 367];
        fs.write(ino, 0, &head).unwrap();
        fs.write(ino, 1024, &tail).unwrap();
        let mut buf = [0u8; 1391];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_eq!(n, 1391);
        crate::test_true!(buf.iter().all(|b| *b == 0x77));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_cow_reclaims_garbage", {
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let inode = fs.lookup(0, "A.TXT").unwrap().inode;
        let data = alloc::vec![0xABu8; 4096 * 10];

        fs.write(inode, 0, &data).unwrap();
        fs.set_volume_label("T").unwrap();
        let f1 = fs.freelist.total_free();

        // Reescribir el mismo tamaño debe ser neto cero: se allocan nuevos
        // bloques/extents y se reclaman los antiguos.
        for _ in 0..5 {
            fs.write(inode, 0, &data).unwrap();
            fs.set_volume_label("T").unwrap();
        }
        let f2 = fs.freelist.total_free();
        crate::test_eq!(f1, f2);
        crate::test_true!(fs.freelist.is_valid(512));
        crate::test_eq!(fs.snapshot_table.snapshot_count(), 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_cow_garbage_gated_by_snapshots", {
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let inode = fs.lookup(0, "A.TXT").unwrap().inode;
        let data = alloc::vec![0xCDu8; 4096 * 10];
        fs.write(inode, 0, &data).unwrap();
        let _snap = fs.snapshot_create().unwrap();

        // Con un snapshot presente los bloques reemplazados NO se liberan.
        let f_before = fs.freelist.total_free();
        for _ in 0..3 {
            fs.write(inode, 0, &data).unwrap();
            fs.set_volume_label("T").unwrap();
        }
        let f_after = fs.freelist.total_free();
        crate::test_true!(f_after < f_before);

        // PURGE vacía la tabla y permite reclamar lo retenido.
        fs.snapshot_purge().unwrap();
        let f_purged = fs.freelist.total_free();
        crate::test_true!(f_purged > f_after);
        crate::test_true!(fs.freelist.is_valid(512));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1110: a deleted inode slot must not be reused while a stale handle can
    // still reference `(drive,inode)`. Slots stay pinned until remount.
    crate::test_case!("neofs_v2_inode_slots_are_not_reused_while_mounted", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        let first = fs.create(0, "X.TXT").unwrap().inode;
        fs.remove_file(0, "X.TXT").unwrap();
        let second = fs.create(0, "X.TXT").unwrap().inode;
        crate::test_ne!(second, first);
        // The old inode no longer resolves.
        crate::test_true!(fs.write(first, 0, b"x").is_err());
        crate::test_true!(fs.read(first, 0, &mut [0u8; 1]).is_err());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1108: a failed superblock write must not hand the blocks referenced by
    // the old on-disk superblock (free-list chain, COW garbage) to the free
    // list; a retry would otherwise overwrite live metadata.
    crate::test_case!("neofs_v2_failed_superblock_write_keeps_freelist", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        // Mount loaded the persistent chain (block 2); it is not free.
        crate::test_eq!(fs.sb.freelist_lba, 2);
        crate::test_eq!(fs.freelist_chain, alloc::vec![2]);
        crate::test_true!(!fs.freelist.contains(2));
        let old_sb = read_superblock_raw(&fs.io_stack).unwrap();
        fs.cow_garbage.push((100, 1));

        crate::fs::fsck::set_test_write_failure(dev_id, Some(0));
        crate::test_true!(fs.create(0, "FAIL.TXT").is_err());
        crate::fs::fsck::set_test_write_failure(dev_id, None);

        // Rolled back: the old chain is still reserved and the pending COW
        // garbage was not lost.
        crate::test_eq!(fs.sb.freelist_lba, 2);
        crate::test_eq!(fs.freelist_chain, alloc::vec![2]);
        crate::test_true!(!fs.freelist.contains(2));
        crate::test_true!(fs.cow_garbage.iter().any(|(lba, _)| *lba == 100));
        crate::test_true!(read_superblock_raw(&fs.io_stack).unwrap() == old_sb);

        // A successful retry publishes the new superblock first and only then
        // releases the chain.
        crate::test_true!(fs.save_sb().is_ok());
        crate::test_eq!(fs.sb.freelist_lba, 0);
        crate::test_true!(fs.freelist_chain.is_empty());
        crate::test_true!(fs.freelist.contains(2));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #975: every commit and FlushFile must reach the device cache.
    crate::test_case!("neofs_v2_commit_flushes_device", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        crate::fs::fsck::reset_test_flush_count();
        fs.create(0, "A.TXT").unwrap();
        let after_create = crate::fs::fsck::test_flush_count();
        crate::test_true!(after_create > 0);

        let ino = fs.lookup(0, "A.TXT").unwrap().inode;
        fs.write(ino, 0, b"x").unwrap();
        let after_write = crate::fs::fsck::test_flush_count();
        crate::test_true!(after_write > after_create);

        fs.flush(ino).unwrap();
        crate::test_true!(crate::fs::fsck::test_flush_count() > after_write);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_survives_simulated_power_loss", {
        // #975: with a volatile device cache, a committed file must survive a
        // reset only because FileSystem::flush/save_sb issue dev.flush().
        let dev_id = crate::fs::fsck::register_volatile_test_device(
            alloc::vec![[0u8; 512]; 4096],
        );
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "PWR").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let node = fs.create(0, "D.TXT").unwrap();
        // `write` commits the superblock and flushes; no explicit FlushFile
        // here, so this test covers the commit path.
        fs.write(node.inode, 0, b"durable").unwrap();
        drop(fs);

        crate::fs::fsck::simulate_power_loss(dev_id);

        let io2 = IoStack::new(dev_id);
        let mut fs2 = NeoDosFsV2::new(io2).unwrap();
        let n = fs2.lookup(0, "D.TXT").unwrap();
        let mut buf = [0u8; 8];
        crate::test_eq!(fs2.read(n.inode, 0, &mut buf).unwrap(), 7);
        crate::test_eq!(&buf[..7], b"durable");
        drop(fs2);

        let io3 = IoStack::new(dev_id);
        let stats = crate::fs::fsck::ne2::fsck_ne2(&io3, false, true);
        crate::test_eq!(stats.errors, 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("test_device_volatile_cache_needs_flush", {
        let dev_id = crate::fs::fsck::register_volatile_test_device(
            alloc::vec![[0u8; 512]; 8],
        );
        let data = [0xAAu8; 512];
        crate::globals::with_block_devices(|bdevs| {
            bdevs.get(dev_id).unwrap().write_sector(0, &data).unwrap();
        });
        crate::test_eq!(
            crate::globals::with_block_devices(|bdevs| bdevs.get(dev_id).unwrap().read_sector(0).unwrap()),
            data
        );
        crate::fs::fsck::simulate_power_loss(dev_id);
        crate::test_eq!(
            crate::globals::with_block_devices(|bdevs| bdevs.get(dev_id).unwrap().read_sector(0).unwrap()),
            [0u8; 512]
        );

        // With a flush the same write is durable.
        crate::globals::with_block_devices(|bdevs| {
            let dev = bdevs.get(dev_id).unwrap();
            dev.write_sector(0, &data).unwrap();
            dev.flush().unwrap();
        });
        crate::fs::fsck::simulate_power_loss(dev_id);
        crate::test_eq!(
            crate::globals::with_block_devices(|bdevs| bdevs.get(dev_id).unwrap().read_sector(0).unwrap()),
            data
        );

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_dir_60_entries_multileaf", {
        // 60 entradas de directorio (128 B c/u) no caben en una hoja de 4 KB:
        // fuerza árbol de directorio multi-hoja y su persistencia.
        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        for i in 0..60u32 {
            fs.create(0, &alloc::format!("F{:03}.TXT", i)).unwrap();
        }
        for i in 0..60u32 {
            crate::test_true!(fs.lookup(0, &alloc::format!("F{:03}.TXT", i)).is_ok());
        }
        let mut n = 0usize;
        while fs.readdir(0, n).unwrap().is_some() { n += 1; }
        crate::test_eq!(n, 60);
        drop(fs);

        // Remontar: el árbol multi-hoja debe persistir.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        for i in 0..60u32 {
            crate::test_true!(fs2.lookup(0, &alloc::format!("F{:03}.TXT", i)).is_ok());
        }
        let mut n = 0usize;
        while fs2.readdir(0, n).unwrap().is_some() { n += 1; }
        crate::test_eq!(n, 60);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #970: restoring a snapshot can make queued COW garbage live again; a
    // later purge must not free the restored root or its extents.
    crate::test_case!("neofs_v2_snapshot_restore_purge_preserves_live_tree", {
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let ino = fs.lookup(0, "A.TXT").unwrap().inode;
        let first = alloc::vec![0x11u8; 5000];
        let second = alloc::vec![0x22u8; 5000];
        crate::test_eq!(fs.write(ino, 0, &first).unwrap(), first.len());

        let generation = fs.snapshot_create().unwrap();
        // COW replaces the root and the data extent; both land in cow_garbage.
        crate::test_eq!(fs.write(ino, 0, &second).unwrap(), second.len());

        fs.snapshot_restore(generation).unwrap();
        let restored_root = fs.sb.root_btree_lba;
        fs.snapshot_purge().unwrap();

        crate::test_true!(!fs.freelist.contains(restored_root));
        let ino = fs.lookup(0, "A.TXT").unwrap().inode;
        let mut buf = alloc::vec![0u8; first.len()];
        crate::test_eq!(fs.read(ino, 0, &mut buf).unwrap(), first.len());
        crate::test_true!(buf.iter().all(|&b| b == 0x11));

        // Force new allocations and read the restored file again: reusing the
        // freed root/extents would corrupt it.
        fs.create(0, "B.TXT").unwrap();
        let bino = fs.lookup(0, "B.TXT").unwrap().inode;
        crate::test_eq!(fs.write(bino, 0, &second).unwrap(), second.len());
        crate::test_eq!(fs.read(ino, 0, &mut buf).unwrap(), first.len());
        crate::test_true!(buf.iter().all(|&b| b == 0x11));

        use crate::fs::fsck::FsckTrait;
        let stats = fs.check();
        crate::test_eq!(stats.errors, 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_snapshot_delete_persists", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        let id0 = fs.snapshot_create().unwrap();
        let id1 = fs.snapshot_create().unwrap();
        let id2 = fs.snapshot_create().unwrap();
        crate::test_eq!(fs.snapshot_table.snapshot_count(), 3);

        // Borrar el intermedio; los demás siguen.
        crate::test_true!(fs.snapshot_delete(id1).is_ok());
        crate::test_true!(fs.snapshot_delete(id1).is_err());
        crate::test_eq!(fs.snapshot_table.snapshot_count(), 2);
        drop(fs);

        // Remontar: el borrado persiste y las generaciones no se reutilizan.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_eq!(fs2.snapshot_table.snapshot_count(), 2);
        crate::test_true!(fs2.snapshot_restore(id1).is_err());
        crate::test_true!(fs2.snapshot_restore(id0).is_ok());
        crate::test_true!(fs2.snapshot_restore(id2).is_ok());
        let id3 = fs2.snapshot_create().unwrap();
        crate::test_true!(id3 > id2);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_snapshot_extract_file", {
        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        // A.TXT inline (8 B) y B.TXT con extents (5000 B).
        fs.create(0, "A.TXT").unwrap();
        let a = fs.lookup(0, "A.TXT").unwrap().inode;
        fs.write(a, 0, b"hello v1").unwrap();
        fs.create(0, "B.TXT").unwrap();
        let b = fs.lookup(0, "B.TXT").unwrap().inode;
        let big = alloc::vec![0xABu8; 5000];
        fs.write(b, 0, &big).unwrap();

        let id = fs.snapshot_create().unwrap();

        // Modificar A y borrar B en el árbol actual.
        fs.write(a, 0, b"hello v2").unwrap();
        fs.remove_file(0, "B.TXT").unwrap();
        crate::test_true!(fs.lookup(0, "B.TXT").is_err());

        // Extraer las versiones del snapshot a ficheros nuevos.
        crate::test_eq!(fs.snapshot_extract(id, "\\A.TXT", "\\A_OLD.TXT").unwrap(), 8);
        crate::test_eq!(fs.snapshot_extract(id, "\\B.TXT", "\\B_REC.TXT").unwrap(), 5000);

        // A_OLD = "hello v1"; B_REC = 5000 bytes 0xAB; A.TXT actual = "hello v2".
        let a_old = fs.lookup(0, "A_OLD.TXT").unwrap().inode;
        let mut buf = [0u8; 16];
        let r = fs.read(a_old, 0, &mut buf).unwrap();
        crate::test_eq!(&buf[..r], b"hello v1");
        let b_rec = fs.lookup(0, "B_REC.TXT").unwrap().inode;
        let mut buf2 = alloc::vec![0u8; 5000];
        crate::test_eq!(fs.read(b_rec, 0, &mut buf2).unwrap(), 5000);
        crate::test_true!(buf2.iter().all(|&x| x == 0xAB));
        let a_cur = fs.lookup(0, "A.TXT").unwrap().inode;
        let mut buf = [0u8; 16];
        let r = fs.read(a_cur, 0, &mut buf).unwrap();
        crate::test_eq!(&buf[..r], b"hello v2");

        // Extraer con id inexistente o fichero inexistente falla.
        crate::test_true!(fs.snapshot_extract(9999, "\\A.TXT", "\\X.TXT").is_err());
        crate::test_true!(fs.snapshot_extract(id, "\\NOPE.TXT", "\\X.TXT").is_err());

        // Persistencia: tras remontar siguen los extraídos y el borrado.
        drop(fs);
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let a2 = fs2.lookup(0, "A_OLD.TXT").unwrap().inode;
        let mut buf = [0u8; 16];
        let r = fs2.read(a2, 0, &mut buf).unwrap();
        crate::test_eq!(&buf[..r], b"hello v1");
        crate::test_true!(fs2.lookup(0, "B.TXT").is_err());
        crate::test_true!(fs2.lookup(0, "B_REC.TXT").is_ok());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    // #1043: the restored file must keep the source DACL, not fall back to
    // security_id 0 (Everyone).
    crate::test_case!("neofs_v2_snapshot_extract_preserves_dacl", {
        use crate::security::acl::serialize_security_descriptor;
        use crate::security::access::descriptor_for_token;
        use crate::security::token::Token;

        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "P.TXT").unwrap();
        let p = fs.lookup(0, "P.TXT").unwrap().inode;
        fs.write(p, 0, b"private").unwrap();
        fs.create(0, "Q.TXT").unwrap();
        let q = fs.lookup(0, "Q.TXT").unwrap().inode;
        fs.write(q, 0, b"public").unwrap();

        let sd = descriptor_for_token(&Token::new_admin());
        let dacl = serialize_security_descriptor(&sd).unwrap();
        fs.set_security_bytes(p, &dacl).unwrap();
        let id = fs.snapshot_create().unwrap();

        crate::test_eq!(fs.snapshot_extract(id, "\\P.TXT", "\\R.TXT").unwrap(), 7);
        let r = fs.lookup(0, "R.TXT").unwrap().inode;
        crate::test_eq!(fs.security_bytes(r).unwrap(), dacl);

        // A source without a DACL stays without one (no synthetic default).
        crate::test_eq!(fs.snapshot_extract(id, "\\Q.TXT", "\\S.TXT").unwrap(), 6);
        let s = fs.lookup(0, "S.TXT").unwrap().inode;
        crate::test_true!(fs.security_bytes(s).is_none());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_snapshot_extract_file_full_cache", {
        // #709: the same flow as `neofs_v2_snapshot_extract_file`, but with the
        // global page cache already full of pages from another device (the
        // situation created at boot by loading many keyboard layouts). Every
        // cache miss must evict a foreign page, and the extracted bytes must
        // still come from this device.
        let filler_id = crate::fs::fsck::register_test_device(alloc::vec![[0u8; 512]; 2048]);
        let filled = crate::globals::with_page_cache(|pc| {
            crate::globals::with_block_devices(|bdevs| {
                let Some(dev) = bdevs.get(filler_id) else { return 0usize };
                let mut ok = 0usize;
                for i in 0..pc.capacity() as u64 {
                    if pc.read_page(0, 0, 0, i * 8, filler_id as u64, dev).is_ok() {
                        ok += 1;
                    }
                }
                ok
            })
        });
        let entries = crate::globals::with_page_cache(|pc| pc.entry_count());
        crate::test_true!(filled > 0);
        crate::test_true!(entries > 0);

        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let a = fs.lookup(0, "A.TXT").unwrap().inode;
        fs.write(a, 0, b"hello v1").unwrap();
        fs.create(0, "B.TXT").unwrap();
        let b = fs.lookup(0, "B.TXT").unwrap().inode;
        let big = alloc::vec![0xABu8; 5000];
        fs.write(b, 0, &big).unwrap();

        let id = fs.snapshot_create().unwrap();
        fs.write(a, 0, b"hello v2").unwrap();
        fs.remove_file(0, "B.TXT").unwrap();
        crate::test_eq!(fs.snapshot_extract(id, "\\B.TXT", "\\B_REC.TXT").unwrap(), 5000);

        let b_rec = fs.lookup(0, "B_REC.TXT").unwrap().inode;
        let mut buf = alloc::vec![0u8; 5000];
        crate::test_eq!(fs.read(b_rec, 0, &mut buf).unwrap(), 5000);
        crate::test_true!(buf.iter().all(|&x| x == 0xAB));

        drop(fs);
        crate::globals::with_page_cache(|pc| pc.invalidate_device(filler_id as u64));
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(filler_id);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_metadata_bench", {
        // Benchmark de metadatos: mide ticks de N ciclos create+write+remove.
        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        const N: u32 = 200;
        let mut best = u64::MAX;
        for _round in 0..5 {
            let t0 = unsafe { crate::hal::raw::raw_read_tsc() };
            for i in 0..N {
                let name = alloc::format!("B{:04}.TXT", i);
                fs.create(0, &name).unwrap();
                let ino = fs.lookup(0, &name).unwrap().inode;
                fs.write(ino, 0, b"hello world benchmark payload").unwrap();
                fs.remove_file(0, &name).unwrap();
            }
            let t1 = unsafe { crate::hal::raw::raw_read_tsc() };
            best = best.min(t1.wrapping_sub(t0));
        }
        crate::serial_println!("[BENCH] metadata {} create+write+remove = {} tsc (best of 5)", N, best);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });


    crate::test_case!("neofs_v2_fragmented_write_survives_remount", {
        // #753: a body delivered in two sys_write calls must survive a reboot
        // byte for byte, not only in the in-memory page cache.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "FRAG.BIN").unwrap();
        let ino = fs.lookup(0, "FRAG.BIN").unwrap().inode;
        let head = [0xA5u8; 1024];
        let tail = [0x5Au8; 367];
        crate::test_eq!(fs.write(ino, 0, &head).unwrap(), head.len());
        crate::test_eq!(fs.write(ino, 1024, &tail).unwrap(), tail.len());
        drop(fs);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let ino2 = fs2.lookup(0, "FRAG.BIN").unwrap().inode;
        let mut buf = [0u8; 1391];
        let n = fs2.read(ino2, 0, &mut buf).unwrap();
        crate::test_eq!(n, 1391);
        crate::test_true!(buf[..1024].iter().all(|b| *b == 0xA5));
        crate::test_true!(buf[1024..].iter().all(|b| *b == 0x5A));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_repeated_chunked_writes_same_file", {
        // Repeated partial overwrites on the same file, including the middle
        // and a later append. The final bytes must survive a remount.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "REPEAT.BIN").unwrap();
        let ino = fs.lookup(0, "REPEAT.BIN").unwrap().inode;

        for round in 0..5u8 {
            let first = [0x10u8 + round; 1024];
            let second = [0x80u8 + round; 512];
            crate::test_eq!(fs.write(ino, round as u64 * 64, &first).unwrap(), 1024);
            crate::test_eq!(fs.write(ino, 1000, &second).unwrap(), 512);
        }

        let mut buf = [0u8; 2048];
        let n = fs.read(ino, 0, &mut buf).unwrap();
        crate::test_true!(n > 0);
        // The last write at offset 1000 is the authoritative tail.
        crate::test_true!(buf[1000..1512].iter().all(|b| *b == 0x84));
        drop(fs);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let ino2 = fs2.lookup(0, "REPEAT.BIN").unwrap().inode;
        let mut buf2 = [0u8; 2048];
        let n2 = fs2.read(ino2, 0, &mut buf2).unwrap();
        crate::test_true!(n2 > 0);
        crate::test_true!(buf2[1000..1512].iter().all(|b| *b == 0x84));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_chunked_write_in_multi_entry_dir", {
        // Several entries in one directory: a fragmented write to one file
        // must not disturb its neighbours, before or after a remount.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").map_err(|_| "MKFS")?;
        let mut fs = NeoDosFsV2::new(io).map_err(|_| "MOUNT1")?;
        fs.mkdir(0, "DIR").map_err(|_| "MKDIR")?;
        let dir = fs.lookup(0, "DIR").map_err(|_| "LOOKUP_DIR")?.inode;
        let names = ["A.BIN", "B.BIN", "C.BIN", "D.BIN", "E.BIN"];
        for name in names {
            fs.create(dir, name).map_err(|_| "CREATE")?;
        }
        let ino_a = fs.lookup(dir, "A.BIN").map_err(|_| "LOOKUP_A")?.inode;
        let ino_c = fs.lookup(dir, "C.BIN").map_err(|_| "LOOKUP_C")?.inode;
        let head = [0x11u8; 1024];
        let tail = [0x22u8; 367];
        crate::test_eq!(fs.write(ino_a, 0, &head).map_err(|_| "WRITE_A1")?, 1024);
        crate::test_eq!(fs.write(ino_a, 1024, &tail).map_err(|_| "WRITE_A2")?, 367);
        crate::test_eq!(fs.write(ino_c, 0, b"neighbour").map_err(|_| "WRITE_C")?, 9);
        drop(fs);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).map_err(|_| "MOUNT2")?;
        let dir2 = fs2.lookup(0, "DIR").map_err(|_| "LOOKUP_DIR2")?.inode;
        let a2 = fs2.lookup(dir2, "A.BIN").map_err(|_| "LOOKUP_A2")?.inode;
        let c2 = fs2.lookup(dir2, "C.BIN").map_err(|_| "LOOKUP_C2")?.inode;
        let mut buf = [0u8; 1391];
        let n = fs2.read(a2, 0, &mut buf).map_err(|_| "READ_A2")?;
        crate::test_eq!(n, 1391);
        crate::test_true!(buf[..1024].iter().all(|b| *b == 0x11));
        crate::test_true!(buf[1024..].iter().all(|b| *b == 0x22));
        let mut neighbour = [0u8; 16];
        let nn = fs2.read(c2, 0, &mut neighbour).map_err(|_| "READ_C2")?;
        crate::test_eq!(nn, 9);
        crate::test_eq!(&neighbour[..9], &b"neighbour"[..]);
        for name in ["B.BIN", "D.BIN", "E.BIN"] {
            crate::test_eq!(fs2.lookup(dir2, name).map_err(|_| "LOOKUP_EMPTY")?.size, 0);
        }

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_no_shared_blocks_between_files", {
        // #753: two files must never reference overlapping block ranges, and
        // the allocator must not consider a live block free.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").map_err(|_| "NS_MKFS")?;

        let mut fs = NeoDosFsV2::new(io).map_err(|_| "NS_MOUNT1")?;
        fs.create(0, "ONE.BIN").map_err(|_| "NS_CREATE1")?;
        fs.create(0, "TWO.BIN").map_err(|_| "NS_CREATE2")?;
        let one = fs.lookup(0, "ONE.BIN").map_err(|_| "NS_LOOKUP1")?.inode;
        let two = fs.lookup(0, "TWO.BIN").map_err(|_| "NS_LOOKUP2")?.inode;
        let data = alloc::vec![0x3Cu8; 4096];
        crate::test_eq!(fs.write(one, 0, &data).map_err(|_| "NS_WRITE1")?, data.len());
        crate::test_eq!(fs.write(two, 0, &data).map_err(|_| "NS_WRITE2")?, data.len());

        let range = |fs: &NeoDosFsV2, ino: u32| -> (u64, u64) {
            let entry = &fs.inode_cache[ino as usize].as_ref().unwrap().entry;
            (entry.extent_lba, entry.extent_count as u64)
        };
        let (a_lba, a_len) = range(&fs, one);
        let (b_lba, b_len) = range(&fs, two);
        crate::test_true!(a_len > 0 && b_len > 0);
        let a_end = a_lba + a_len;
        let b_end = b_lba + b_len;
        crate::test_true!(a_end <= b_lba || b_end <= a_lba);
        crate::test_true!(fs.freelist.is_valid(512));
        drop(fs);

        // Remount and repeat the invariant: the on-disk tree must keep them
        // disjoint too.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).map_err(|_| "NS_MOUNT2")?;
        let one2 = fs2.lookup(0, "ONE.BIN").map_err(|_| "NS_LOOKUP1B")?.inode;
        let two2 = fs2.lookup(0, "TWO.BIN").map_err(|_| "NS_LOOKUP2B")?.inode;
        let (a_lba2, a_len2) = range(&fs2, one2);
        let (b_lba2, b_len2) = range(&fs2, two2);
        let a_end2 = a_lba2 + a_len2;
        let b_end2 = b_lba2 + b_len2;
        crate::test_true!(a_end2 <= b_lba2 || b_end2 <= a_lba2);
        crate::test_true!(fs2.freelist.is_valid(512));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_security_descriptor_persists", {
        use crate::security::acl::serialize_security_descriptor;
        use crate::security::access::descriptor_for_token;
        use crate::security::token::Token;

        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "SEC.TXT").unwrap();
        let ino = fs.lookup(0, "SEC.TXT").unwrap().inode;
        crate::test_true!(fs.security_bytes(ino).is_none());

        let sd = descriptor_for_token(&Token::new_admin());
        let bytes = serialize_security_descriptor(&sd).unwrap();
        fs.set_security_bytes(ino, &bytes).unwrap();
        crate::test_eq!(fs.security_bytes(ino).unwrap(), bytes);
        drop(fs);

        // The security table and the entry's security_id must survive a remount.
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let ino2 = fs2.lookup(0, "SEC.TXT").unwrap().inode;
        crate::test_eq!(fs2.security_bytes(ino2).unwrap(), bytes);

        // `save_sb` invalidates the persisted free list (`freelist_lba = 0`), so
        // the next mount rebuilds it by walking live blocks. The security table
        // is not reachable from the directory tree and used to be marked free:
        // force reuse with a batch of files/writes before reading it again.
        for i in 0..48u32 {
            let name = alloc::format!("FILL{}.BIN", i);
            let node = fs2.create(0, &name).unwrap();
            fs2.write(node.inode, 0, &[0xA5u8; 4096]).unwrap();
        }
        let ino3 = fs2.lookup(0, "SEC.TXT").unwrap().inode;
        crate::test_eq!(fs2.security_bytes(ino3).unwrap(), bytes);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_security_keeps_directory_root", {
        use crate::security::acl::serialize_security_descriptor;
        use crate::security::access::descriptor_for_token;
        use crate::security::token::Token;

        // #792: publishing a DACL on a directory rewrote its cached root with
        // the parent's tree, so later mkdir/create inserted entries into the
        // wrong directory (e.g. `Desktop` appearing at the volume root).
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "USERS").unwrap();
        let users = fs.lookup(0, "USERS").unwrap().inode;
        fs.mkdir(users, "BOB").unwrap();
        let bob = fs.lookup(users, "BOB").unwrap().inode;
        fs.create(bob, "A.TXT").unwrap();

        let bob_root_before = fs.inode_cache[bob as usize].as_ref().unwrap().root;
        let sd = descriptor_for_token(&Token::new_admin());
        let bytes = serialize_security_descriptor(&sd).unwrap();
        fs.set_security_bytes(bob, &bytes).unwrap();
        let bob_root_after = fs.inode_cache[bob as usize].as_ref().unwrap().root;
        crate::test_eq!(bob_root_before, bob_root_after);
        crate::test_true!(fs.lookup(bob, "A.TXT").is_ok());

        // A new entry must land in BOB's tree, never in the volume root.
        fs.create(bob, "B.TXT").unwrap();
        crate::test_true!(fs.lookup(bob, "B.TXT").is_ok());
        crate::test_true!(fs.lookup(0, "B.TXT").is_err());
        crate::test_true!(fs.lookup(users, "B.TXT").is_err());

        // Same for the directory created after the DACL was published.
        fs.mkdir(bob, "SUB").unwrap();
        crate::test_true!(fs.lookup(bob, "SUB").is_ok());
        crate::test_true!(fs.lookup(0, "SUB").is_err());

        // A root DACL is persisted in the superblock, not as a fake child.
        fs.set_security_bytes(0, &bytes).unwrap();
        crate::test_true!(fs.lookup(0, "\\").is_err());
        drop(fs);
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        crate::test_true!(fs2.security_bytes(0).is_some());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_write_survives_unordered_reset", {
        // #757: data must reach the device before the superblock publishes the
        // extents. Simulate a reset by dropping every cached page without a
        // flush, then remount from the same device.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();

        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "CRASH.BIN").unwrap();
        let ino = fs.lookup(0, "CRASH.BIN").unwrap().inode;
        let data = [0xA5u8; 5000];
        crate::test_eq!(fs.write(ino, 0, &data).unwrap(), data.len());

        crate::globals::with_page_cache(|pc| pc.invalidate_device(dev_id as u64));
        drop(fs);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let ino2 = fs2.lookup(0, "CRASH.BIN").unwrap().inode;
        let mut buf = [0u8; 5000];
        let n = fs2.read(ino2, 0, &mut buf).unwrap();
        crate::test_eq!(n, data.len());
        crate::test_true!(buf.iter().all(|b| *b == 0xA5));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_remove_one_of_many_keeps_dir", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "D").unwrap();
        let d = fs.lookup(0, "D").unwrap().inode;
        fs.create(d, "A.TXT").unwrap();
        fs.create(d, "B.TXT").unwrap();
        fs.remove_file(d, "A.TXT").unwrap();
        let root = fs.inode_cache[d as usize].as_ref().unwrap().root;
        crate::test_true!(root != 0);
        crate::test_true!(fs.lookup(d, "B.TXT").is_ok());
        fs.create(d, "C.TXT").unwrap();
        crate::test_true!(fs.lookup(d, "C.TXT").is_ok());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_write_after_sibling_create_survives", {
        // #756: A's inode was cached before B existed. Writing through it must
        // use the live directory root, not the old branch.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let a = fs.lookup(0, "A.TXT").unwrap().inode;
        fs.create(0, "B.TXT").unwrap();
        let data = b"after B was created";
        crate::test_eq!(fs.write(a, 0, data).unwrap(), data.len());
        drop(fs);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let a2 = fs2.lookup(0, "A.TXT").unwrap().inode;
        crate::test_true!(fs2.lookup(0, "B.TXT").is_ok());
        let mut buf = [0u8; 32];
        let n = fs2.read(a2, 0, &mut buf).unwrap();
        crate::test_eq!(&buf[..n], data);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_two_handles_share_file_inode", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "A.TXT").unwrap();
        let first = fs.lookup(0, "A.TXT").unwrap().inode;
        fs.create(0, "B.TXT").unwrap();
        let second = fs.lookup(0, "A.TXT").unwrap().inode;
        crate::test_eq!(first, second);
        crate::test_eq!(fs.write(first, 0, b"hello").unwrap(), 5);
        crate::test_eq!(fs.write(second, 5, b" world").unwrap(), 6);
        let mut buf = [0u8; 16];
        let n = fs.read(second, 0, &mut buf).unwrap();
        crate::test_eq!(&buf[..n], b"hello world");
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_interleaved_create_write_delete", {
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let mut live = alloc::vec::Vec::new();
        for i in 0..100usize {
            let name = alloc::format!("F{:03}.TXT", i);
            fs.create(0, &name).unwrap();
            let ino = fs.lookup(0, &name).unwrap().inode;
            crate::test_eq!(fs.write(ino, 0, &[i as u8; 32]).unwrap(), 32);
            live.push(i);
            if i >= 3 && i % 3 == 0 {
                let old = alloc::format!("F{:03}.TXT", i - 3);
                fs.remove_file(0, &old).unwrap();
                live.retain(|x| *x != i - 3);
            }
        }
        drop(fs);
        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        for i in 0..100usize {
            let name = alloc::format!("F{:03}.TXT", i);
            let found = fs2.lookup(0, &name);
            crate::test_eq!(found.is_ok(), live.contains(&i));
        }
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_profiles_on_empty_users_container", {
        use crate::security::access::descriptor_for_token;
        use crate::security::acl::serialize_security_descriptor;
        use crate::security::token::Token;

        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        // The builder leaves \Users as an empty directory (root lba 0).
        fs.mkdir(0, "Users").unwrap();
        let users = fs.lookup(0, "Users").unwrap().inode;
        fs.create(users, ".empty").unwrap();
        fs.remove_file(users, ".empty").unwrap();
        crate::test_eq!(fs.inode_cache[users as usize].as_ref().unwrap().root, 0);

        let sd = descriptor_for_token(&Token::new_admin());
        let bytes = serialize_security_descriptor(&sd).unwrap();
        for user in ["NeoDOS", "Guest"] {
            fs.mkdir(users, user).unwrap();
            let u = fs.lookup(users, user).unwrap().inode;
            for sub in ["Desktop", "Documents", "AppData"] {
                fs.mkdir(u, sub).unwrap();
            }
            fs.set_security_bytes(u, &bytes).unwrap();
        }
        for user in ["NeoDOS", "Guest"] {
            let u = fs.lookup(users, user).expect("profile resolves").inode;
            crate::test_true!(fs.security_bytes(u).is_some());
        }
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_empty_dir_root_does_not_alias_parent", {
        // #760: an empty directory has extent_lba = 0. Creating inside it must
        // build its own tree, never insert into (or copy) the parent's.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "Empty").unwrap();
        let empty = fs.lookup(0, "Empty").unwrap().inode;
        fs.create(empty, "tmp").unwrap();
        fs.remove_file(empty, "tmp").unwrap();
        crate::test_eq!(fs.inode_cache[empty as usize].as_ref().unwrap().root, 0);

        fs.create(empty, "child").unwrap();
        crate::test_true!(fs.lookup(empty, "child").is_ok());
        crate::test_true!(fs.lookup(0, "child").is_err());
        crate::test_true!(fs.lookup(0, "Empty").is_ok());
        // The parent's own tree is intact and independent.
        fs.create(0, "sibling").unwrap();
        crate::test_true!(fs.lookup(0, "sibling").is_ok());
        crate::test_true!(fs.lookup(empty, "sibling").is_err());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_full_volume_reports_no_space", {
        // #760: exhausting the volume must surface NoSpace and never publish
        // root 0 (which looked like an empty filesystem).
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 24, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let mut last_ok = None;
        let mut saw_nospace = false;
        for i in 0..400usize {
            let name = alloc::format!("F{:03}", i);
            match fs.create(0, &name) {
                Ok(node) => last_ok = Some(node.inode),
                Err(crate::fs::vfs::VfsError::NoSpace) => { saw_nospace = true; break }
                Err(_) => break,
            }
        }
        crate::test_true!(saw_nospace);
        crate::test_ne!(fs.sb.root_btree_lba, 0);
        if let Some(ino) = last_ok {
            crate::test_true!(fs.stat(ino).is_ok());
        }
        crate::test_true!(fs.lookup(0, "F000").is_ok());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_directory_becomes_empty_then_grows", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "D").unwrap();
        let d = fs.lookup(0, "D").unwrap().inode;
        fs.create(d, "ONLY.TXT").unwrap();
        fs.remove_file(d, "ONLY.TXT").unwrap();
        crate::test_eq!(fs.inode_cache[d as usize].as_ref().unwrap().root, 0);
        // The next insert must allocate a fresh leaf, not reuse a freed root.
        fs.create(d, "AGAIN.TXT").unwrap();
        crate::test_true!(fs.lookup(d, "AGAIN.TXT").is_ok());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_rejects_names_longer_than_48_bytes", {
        // #759: `DirEntryV2` stores at most NAME_MAX (48) name bytes, while
        // the B-tree key was the full name. Creating/mkdir/renaming with a
        // 60-byte name must return ENAMETOOLONG, never truncate.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        let long = "L".repeat(60);
        crate::test_eq!(fs.create(0, &long).unwrap_err(), VfsError::NameTooLong);
        crate::test_eq!(fs.mkdir(0, &long).unwrap_err(), VfsError::NameTooLong);

        fs.create(0, "SHORT.TXT").unwrap();
        crate::test_eq!(
            fs.rename(0, "SHORT.TXT", &long).unwrap_err(),
            VfsError::NameTooLong
        );
        // The rejected rename left the original entry intact.
        crate::test_true!(fs.lookup(0, "SHORT.TXT").is_ok());

        // 49 bytes is already too long; exactly 48 is accepted and stored
        // byte-for-byte, so `readdir` returns the same name as the key.
        let over = "N".repeat(49);
        crate::test_eq!(fs.create(0, &over).unwrap_err(), VfsError::NameTooLong);
        let max = "M".repeat(48);
        fs.create(0, &max).unwrap();
        let entry = dir_lookup(&fs, fs.sb.root_btree_lba, &max).unwrap();
        crate::test_eq!(entry.name.as_slice(), max.as_bytes());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_read_empty_file_returns_eof", {
        // An empty file (no inline data, no extents, size 0) must read as EOF;
        // the extent validation must not turn it into an I/O error.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        fs.create(0, "EMPTY.TXT").unwrap();
        let ino = fs.lookup(0, "EMPTY.TXT").unwrap().inode;
        let mut buf = [0u8; 64];
        crate::test_eq!(fs.read(ino, 0, &mut buf), Ok(0));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_read_rejects_size_beyond_extents", {
        // #759: a DirEntry whose `size` is larger than its extents must fail
        // with an I/O error instead of reading blocks owned by another file.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        fs.create(0, "BIG.BIN").unwrap();
        let ino = fs.lookup(0, "BIG.BIN").unwrap().inode;
        let payload = [0x5Au8; 8192];
        crate::test_eq!(fs.write(ino, 0, &payload).unwrap(), payload.len());

        let entry = dir_lookup(&fs, fs.sb.root_btree_lba, "BIG.BIN").unwrap();
        crate::test_true!(entry.extent_count >= 2);
        let mut inflated = entry.clone();
        inflated.size = entry.extent_count as u64 * 4096 + 512;
        let mut buf = [0u8; 64];
        crate::test_eq!(
            fs.read_entry_bytes(&inflated, 0, &mut buf).unwrap_err(),
            VfsError::IOError
        );

        // The real entry still reads.
        crate::test_eq!(fs.read_entry_bytes(&entry, 0, &mut buf).unwrap(), 64);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_checksum_updated_for_large_file", {
        // #759: the CRC was only refreshed for files <= 64 KiB. A larger file
        // must publish the checksum of its whole current content.
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        fs.create(0, "LARGE.BIN").unwrap();
        let ino = fs.lookup(0, "LARGE.BIN").unwrap().inode;
        let payload = alloc::vec![0x5Au8; 70 * 1024 + 123];
        crate::test_eq!(fs.write(ino, 0, &payload).unwrap(), payload.len());

        let entry = dir_lookup(&fs, fs.sb.root_btree_lba, "LARGE.BIN").unwrap();
        let mut back = alloc::vec![0u8; payload.len()];
        let n = fs.read(ino, 0, &mut back).unwrap();
        crate::test_eq!(n, payload.len());
        crate::test_true!(back == payload);
        crate::test_eq!(entry.checksum, crc32(&payload));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_recreate_releases_extents", {
        // #759: recreating an existing file used to insert a zero-size entry
        // and leak the old extents. Truncate semantics must return them and the
        // free count must stay stable across 100 recreations.
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        fs.create(0, "R.BIN").unwrap();
        let ino = fs.lookup(0, "R.BIN").unwrap().inode;
        let payload = [0xC3u8; 8192];
        crate::test_eq!(fs.write(ino, 0, &payload).unwrap(), payload.len());
        let free_with_data = fs.freelist.total_free();

        fs.create(0, "R.BIN").unwrap();
        let after_first = fs.freelist.total_free();
        crate::test_true!(after_first > free_with_data);
        crate::test_eq!(fs.lookup(0, "R.BIN").unwrap().size, 0);
        let entry = dir_lookup(&fs, fs.sb.root_btree_lba, "R.BIN").unwrap();
        crate::test_eq!(entry.extent_count, 0);
        crate::test_eq!(entry.inline_len, 0);

        for _ in 0..100 {
            fs.create(0, "R.BIN").unwrap();
        }
        crate::test_eq!(fs.freelist.total_free(), after_first);
        crate::test_true!(fs.lookup(0, "R.BIN").is_ok());

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_mount_rejects_btree_cycle", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "CYCLE").unwrap();

        // Root internal node at block 1 whose only child is block 1 itself.
        let mut node = BTreeNode::new(NodeType::Internal);
        node.entries.push(crate::fs::btree::BTreeEntry {
            key: Vec::new(),
            value: 1u64.to_le_bytes().to_vec(),
        });
        let mut buf = [0u8; NODE_SIZE];
        node.serialize(&mut buf).unwrap();
        for i in 0..8usize {
            let mut sec = [0u8; 512];
            sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
            io.write_sector(8 + i as u64, &sec).unwrap();
        }
        // Drop the persisted free list so the mount has to walk the tree.
        let mut sb_sec = io.read_sector(0).unwrap();
        sb_sec[88..96].copy_from_slice(&0u64.to_le_bytes()); // freelist_lba
        // Rewrite the superblock with a fresh CRC.
        let mut sb: SuperblockNE2 = unsafe { core::ptr::read_unaligned(sb_sec.as_ptr() as *const _) };
        let crc = superblock_crc(&sb).to_le_bytes();
        sb.reserved[..4].copy_from_slice(&crc);
        let raw = unsafe { core::slice::from_raw_parts(&sb as *const _ as *const u8, 512) };
        let mut sector = [0u8; 512];
        sector.copy_from_slice(raw);
        io.write_sector(0, &sector).unwrap();
        invalidate_cache(&io, 0, 24);

        crate::test_true!(NeoDosFsV2::new(io).is_err());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_mount_rejects_more_roots_than_blocks", {
        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "ROOTS").unwrap();

        // Root leaf with 8 directory entries pointing at fake roots. With a
        // volume of 4 blocks the traversal sees more distinct roots than
        // blocks and must refuse to rebuild the free list (#987).
        let mut root = BTreeNode::new(NodeType::Leaf);
        for i in 0..8u64 {
            let name = alloc::format!("D{}", i);
            let mut entry = DirEntryV2::new_dir(&name);
            entry.extent_lba = 100 + i;
            entry.extent_count = 1;
            let mut ebuf = [0u8; DIRENTRY_SIZE];
            entry.serialize(&mut ebuf).unwrap();
            root.entries.push(crate::fs::btree::BTreeEntry {
                key: name.into_bytes(),
                value: ebuf.to_vec(),
            });
        }
        let mut buf = [0u8; NODE_SIZE];
        root.serialize(&mut buf).unwrap();
        for i in 0..8usize {
            let mut sec = [0u8; 512];
            sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
            io.write_sector(8 + i as u64, &sec).unwrap();
        }

        let mut sb_sec = io.read_sector(0).unwrap();
        let mut sb: SuperblockNE2 = unsafe { core::ptr::read_unaligned(sb_sec.as_ptr() as *const _) };
        sb.num_blocks = 4;
        sb.freelist_lba = 0;
        let crc = superblock_crc(&sb).to_le_bytes();
        sb.reserved[..4].copy_from_slice(&crc);
        sb_sec = [0u8; 512];
        let raw = unsafe { core::slice::from_raw_parts(&sb as *const _ as *const u8, 512) };
        sb_sec.copy_from_slice(raw);
        io.write_sector(0, &sb_sec).unwrap();
        invalidate_cache(&io, 0, 24);

        crate::test_true!(NeoDosFsV2::new(io).is_err());
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_root_bound_covers_65537", {
        // #987: the old constant cap was 65536 roots. The geometric bound
        // accepts exactly 65536 on a 65536-block volume and rejects 65537.
        crate::test_false!(roots_exceed_volume(65536, 65536));
        crate::test_true!(roots_exceed_volume(65537, 65536));
        crate::test_true!(roots_exceed_volume(65537, 65535));
    });

    crate::test_case!("neofs_v2_read_unaligned_multiblock", {
        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        // 3 blocks + 123 bytes with a position-dependent pattern.
        let size = 3 * 4096 + 123;
        let data: Vec<u8> = (0..size).map(|i| (i & 0xFF) as u8).collect();
        let ino = fs.create(0, "R.TXT").unwrap().inode;
        crate::test_eq!(fs.write(ino, 0, &data).unwrap(), size);

        for (off, len) in [(1usize, 1usize), (511, 4096), (4095, 8192), (4097, 9000), (4090, 20)] {
            let end = core::cmp::min(off + len, size);
            let mut buf = alloc::vec![0u8; len];
            let n = fs.read(ino, off as u64, &mut buf).unwrap();
            crate::test_eq!(n, end - off);
            crate::test_eq!(&buf[..n], &data[off..end]);
        }

        // EOF: a read that starts before the end returns only the tail.
        let mut tail = [0u8; 64];
        let n = fs.read(ino, (size - 10) as u64, &mut tail).unwrap();
        crate::test_eq!(n, 10);
        crate::test_eq!(&tail[..n], &data[size - 10..]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_read_aligned_not_regressed", {
        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        let data: Vec<u8> = (0..9000).map(|i| (i & 0xFF) as u8).collect();
        let ino = fs.create(0, "A.TXT").unwrap().inode;
        fs.write(ino, 0, &data).unwrap();

        let mut buf = alloc::vec![0u8; 9000];
        crate::test_eq!(fs.read(ino, 0, &mut buf).unwrap(), 9000);
        crate::test_eq!(buf, data);

        let mut block = alloc::vec![0u8; 4096];
        crate::test_eq!(fs.read(ino, 4096, &mut block).unwrap(), 4096);
        crate::test_eq!(block, data[4096..8192]);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_read_zero_length_and_beyond_eof", {
        let sectors = alloc::vec![[0u8; 512]; 8192];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 1024, "TEST").unwrap();
        let mut fs = NeoDosFsV2::new(io).unwrap();

        let data = alloc::vec![0x5Au8; 5000];
        let ino = fs.create(0, "Z.TXT").unwrap().inode;
        fs.write(ino, 0, &data).unwrap();

        let mut buf = [0u8; 8];
        crate::test_eq!(fs.read(ino, 0, &mut buf[..0]).unwrap(), 0);
        crate::test_eq!(fs.read(ino, 5000, &mut buf).unwrap(), 0);
        crate::test_eq!(fs.read(ino, 9000, &mut buf).unwrap(), 0);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    fn mkfs_test_volume() -> (usize, IoStack) {
        let sectors = alloc::vec![[0u8; 512]; 4096];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 512, "TEST").unwrap();
        (dev_id, io)
    }

    crate::test_case!("neofs_v2_remove_file_rejects_directory", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "D").unwrap();
        let d = fs.lookup(0, "D").unwrap().inode;
        fs.create(d, "X.TXT").unwrap();

        crate::test_eq!(fs.remove_file(0, "D"), Err(VfsError::NotAFile));
        // The directory and its child are intact.
        crate::test_true!(fs.lookup(0, "D").is_ok());
        let d = fs.lookup(0, "D").unwrap().inode;
        crate::test_true!(fs.lookup(d, "X.TXT").is_ok());

        crate::test_eq!(
            crate::fs::fsck::ne2::fsck_ne2(&fs.io_stack, false, false).errors,
            0
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_remove_dir_rejects_file_and_nonempty_dir", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.create(0, "F.TXT").unwrap();
        fs.mkdir(0, "D").unwrap();
        let d = fs.lookup(0, "D").unwrap().inode;
        fs.create(d, "Y.TXT").unwrap();

        crate::test_eq!(fs.remove_dir(0, "F.TXT"), Err(VfsError::NotAFile));
        crate::test_true!(fs.lookup(0, "F.TXT").is_ok());

        crate::test_eq!(fs.remove_dir(0, "D"), Err(VfsError::DirectoryNotEmpty));
        crate::test_true!(fs.lookup(0, "D").is_ok());
        let d = fs.lookup(0, "D").unwrap().inode;
        crate::test_true!(fs.lookup(d, "Y.TXT").is_ok());

        crate::test_eq!(
            crate::fs::fsck::ne2::fsck_ne2(&fs.io_stack, false, false).errors,
            0
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_rename_over_file_reclaims_target_extents", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let a = fs.create(0, "A.TXT").unwrap().inode;
        fs.write(a, 0, b"source").unwrap();
        let b = fs.create(0, "B.TXT").unwrap().inode;
        let payload = alloc::vec![0x77u8; 5000];
        fs.write(b, 0, &payload).unwrap();

        let root = fs.sb.root_btree_lba;
        let target = dir_lookup(&fs, root, "B.TXT").unwrap();
        let target_extent = target.extent_lba;
        let target_count = target.extent_count;

        fs.rename(0, "A.TXT", "B.TXT").unwrap();

        // The replaced file's data blocks are queued for reclamation, not
        // leaked (#973).
        // save_sb reclaims garbage when there are no snapshots; either the
        // blocks are back in the free list or queued for PURGE.
        crate::test_true!(fs.freelist.contains(target_extent)
            || fs.cow_garbage.iter().any(|(lba, len)| {
                *lba == target_extent && *len == target_count
            }));
        crate::test_true!(fs.lookup(0, "A.TXT").is_err());
        let bn = fs.lookup(0, "B.TXT").unwrap().inode;
        let mut buf = [0u8; 6];
        crate::test_eq!(fs.read(bn, 0, &mut buf).unwrap(), 6);
        crate::test_eq!(&buf, b"source");

        crate::test_eq!(
            crate::fs::fsck::ne2::fsck_ne2(&fs.io_stack, false, false).errors,
            0
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_rename_dir_over_empty_dir", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "S").unwrap();
        let s = fs.lookup(0, "S").unwrap().inode;
        fs.create(s, "K.TXT").unwrap();
        fs.mkdir(0, "T").unwrap();
        fs.mkdir(0, "N").unwrap();
        let n = fs.lookup(0, "N").unwrap().inode;
        fs.create(n, "Y.TXT").unwrap();

        // A non-empty destination is never replaced: both subtrees stay.
        crate::test_eq!(fs.rename(0, "S", "N"), Err(VfsError::DirectoryNotEmpty));
        crate::test_true!(fs.lookup(0, "S").is_ok());
        crate::test_true!(fs.lookup(0, "N").is_ok());

        // An empty destination is replaced and the source subtree moves.
        fs.rename(0, "S", "T").unwrap();
        crate::test_true!(fs.lookup(0, "S").is_err());
        let t = fs.lookup(0, "T").unwrap().inode;
        crate::test_true!(fs.lookup(t, "K.TXT").is_ok());

        crate::test_eq!(
            crate::fs::fsck::ne2::fsck_ne2(&fs.io_stack, false, false).errors,
            0
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_v2_snapshot_extract_rejects_directory_destination", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        fs.mkdir(0, "D").unwrap();
        let d = fs.lookup(0, "D").unwrap().inode;
        fs.create(d, "X.TXT").unwrap();
        let s = fs.create(0, "S.TXT").unwrap().inode;
        fs.write(s, 0, b"payload").unwrap();
        let id = fs.snapshot_create().unwrap();

        crate::test_eq!(
            fs.snapshot_extract(id, "\\S.TXT", "\\D"),
            Err(VfsError::NotAFile)
        );
        crate::test_true!(fs.lookup(0, "D").is_ok());
        let d = fs.lookup(0, "D").unwrap().inode;
        crate::test_true!(fs.lookup(d, "X.TXT").is_ok());

        crate::test_eq!(
            crate::fs::fsck::ne2::fsck_ne2(&fs.io_stack, false, false).errors,
            0
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_xattr_set_get_list_remove", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let ino = fs.create(0, "X.TXT").unwrap().inode;

        fs.set_xattr(ino, "user.a", b"one").unwrap();
        fs.set_xattr(ino, "user.b", b"two").unwrap();
        let mut buf = [0u8; 16];
        crate::test_eq!(fs.get_xattr(ino, "user.a", &mut buf).unwrap(), 3);
        crate::test_eq!(&buf[..3], b"one");

        let mut list = [0u8; 64];
        let n = fs.list_xattr(ino, &mut list).unwrap();
        crate::test_true!(&list[..n].windows(6).any(|w| w == b"user.a"));
        crate::test_true!(&list[..n].windows(6).any(|w| w == b"user.b"));

        fs.set_xattr(ino, "user.a", b"three").unwrap();
        crate::test_eq!(fs.get_xattr(ino, "user.a", &mut buf).unwrap(), 5);
        crate::test_eq!(&buf[..5], b"three");

        fs.remove_xattr(ino, "user.b").unwrap();
        crate::test_eq!(fs.get_xattr(ino, "user.b", &mut buf), Err(VfsError::NotFound));
        let n = fs.list_xattr(ino, &mut list).unwrap();
        crate::test_eq!(&list[..n], b"user.a\0");
        fs.remove_xattr(ino, "user.a").unwrap();
        crate::test_eq!(fs.list_xattr(ino, &mut list).unwrap(), 0);

        crate::test_eq!(
            crate::fs::fsck::ne2::fsck_ne2(&fs.io_stack, false, false).errors,
            0
        );
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_xattr_persists_across_remount", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let ino = fs.create(0, "P.TXT").unwrap().inode;
        fs.set_xattr(ino, "user.persist", b"value42").unwrap();
        drop(fs);

        let mut fs2 = NeoDosFsV2::new(IoStack::new(dev_id)).unwrap();
        let ino = fs2.lookup(0, "P.TXT").unwrap().inode;
        let mut buf = [0u8; 16];
        crate::test_eq!(fs2.get_xattr(ino, "user.persist", &mut buf).unwrap(), 7);
        crate::test_eq!(&buf[..7], b"value42");

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("neofs_xattr_namespace_and_limits", {
        let (dev_id, io) = mkfs_test_volume();
        let mut fs = NeoDosFsV2::new(io).unwrap();
        let ino = fs.create(0, "L.TXT").unwrap().inode;

        crate::test_eq!(
            fs.set_xattr(ino, "bad.name", b"x"),
            Err(VfsError::InvalidPath)
        );
        crate::test_eq!(
            fs.set_xattr(ino, "user.large", &[0xAAu8; 1025]),
            Err(VfsError::NoSpace)
        );
        let mut buf = [0u8; 4];
        crate::test_eq!(
            fs.get_xattr(ino, "user.missing", &mut buf),
            Err(VfsError::NotFound)
        );
        fs.set_xattr(ino, "user.value", b"long-value").unwrap();
        crate::test_eq!(
            fs.get_xattr(ino, "user.value", &mut buf),
            Err(VfsError::NoSpace)
        );
        crate::test_eq!(fs.list_xattr(ino, &mut [0u8; 2]), Err(VfsError::NoSpace));

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
