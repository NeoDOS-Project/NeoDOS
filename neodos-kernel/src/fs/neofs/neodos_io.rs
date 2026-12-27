//! Extent read/write + inline data para NeoFS v2.
//! Cada archivo tiene extents (start_lba, length) almacenados en un B-tree
//! de tipo extent_list (node_type=2), o datos inline si caben en
//! `INLINE_MAX` bytes (16; ver `neodos_dir.rs`).

use crate::drivers::block::BlockDevice;
use crate::globals::PageCache;
use super::neodos_dir::{DirEntryV2, INLINE_MAX};
use super::freelist::FreeList;

pub const BLOCK_SIZE: usize = 4096;

/// Leer datos de un archivo.
/// Intenta inline first, luego extents.
pub fn file_read(
    entry: &DirEntryV2,
    offset: u64,
    buf: &mut [u8],
    cache: &mut PageCache,
    dev_tag: u64,
    dev: &mut dyn BlockDevice,
) -> Result<usize, ()> {
    if entry.inline_len > 0 {
        // Inline data. Clamp the length read from disk: a corrupt entry must
        // not slice past the fixed buffer.
        let data = &entry.inline_data[..(entry.inline_len as usize).min(INLINE_MAX)];
        if offset as usize >= data.len() {
            return Ok(0);
        }
        let to_copy = core::cmp::min(buf.len(), data.len() - offset as usize);
        buf[..to_copy].copy_from_slice(&data[offset as usize..offset as usize + to_copy]);
        return Ok(to_copy);
    }

    if entry.extent_lba == 0 {
        return Ok(0); // archivo vacío
    }

    // An empty file has no inline data and no extents: reading it is EOF, not
    // a corrupt-entry error.
    if entry.size == 0 {
        return Ok(0);
    }

    // Extent-based read: el primer extent está en entry.extent_lba
    // (formato: [start_lba: u64, length: u32] repetido)
    // Por simplicidad: un solo extent directo
    //
    // A `size` larger than the extent would make the loop read blocks that
    // belong to another file. Reject the entry instead of leaking them (#759).
    if entry.extent_count == 0 {
        return Err(());
    }
    let extent_bytes = entry.extent_count as u64 * BLOCK_SIZE as u64;
    if entry.size > extent_bytes {
        return Err(());
    }
    let start_lba = entry.extent_lba;
    let total_blocks = ((entry.size + BLOCK_SIZE as u64 - 1) / BLOCK_SIZE as u64) as u32;

    let start_block = (offset / BLOCK_SIZE as u64) as u32;
    let block_offset = (offset % BLOCK_SIZE as u64) as usize;
    let mut bytes_read = 0usize;
    let mut block = start_block;

    while bytes_read < buf.len() && block < total_blocks {
        let lba = start_lba + block as u64 * 8;
        let data = cache.read_page(0, 0, block, lba, dev_tag, dev)?;
        // Only the first block starts at `offset % BLOCK_SIZE`; every later
        // block is copied from byte 0. Reusing `block_offset` skipped the
        // first bytes of each subsequent block and returned shifted data on
        // any unaligned multi-block read (#946).
        let off_in_block = if block == start_block { block_offset } else { 0 };
        let remaining = (entry.size - offset - bytes_read as u64) as usize;
        let to_copy = (BLOCK_SIZE - off_in_block)
            .min(buf.len() - bytes_read)
            .min(remaining);
        buf[bytes_read..bytes_read + to_copy]
            .copy_from_slice(&data[off_in_block..off_in_block + to_copy]);
        bytes_read += to_copy;
        block += 1;
    }
    Ok(bytes_read)
}

/// Escribir datos a un archivo (COW: nuevos bloques, nuevos extents).
/// Devuelve un nuevo DirEntry con los extents actualizados.
/// `partition_base_sector` es el offset de partición en sectores (translate_lba(0)).
pub fn file_write(
    entry: &DirEntryV2,
    offset: u64,
    data: &[u8],
    freelist: &mut FreeList,
    cache: &mut PageCache,
    dev_tag: u64,
    dev: &mut dyn BlockDevice,
    partition_base_sector: u64,
) -> Result<DirEntryV2, ()> {
    let mut new_entry = entry.clone();

    // A caller-supplied offset near `u64::MAX` used to wrap in `usize` and
    // resize the file to a bogus (small) value. Reject it instead of writing at
    // the wrong place.
    let write_end_abs = offset.checked_add(data.len() as u64).ok_or(())?;
    let new_size_u64 = core::cmp::max(write_end_abs, new_entry.size);
    let new_size = usize::try_from(new_size_u64).map_err(|_| ())?;
    // A file larger than the addressable block count cannot be represented by
    // the u32 extent_count; fail with a controlled error instead of wrapping
    // and panicking in the block loop (#947).
    let blocks_needed = new_size_u64
        .checked_add(BLOCK_SIZE as u64 - 1)
        .ok_or(())?
        / BLOCK_SIZE as u64;
    if blocks_needed > u32::MAX as u64 {
        return Err(());
    }

    // Si cabe inline
    if new_size <= INLINE_MAX {
        let mut inline_data = [0u8; INLINE_MAX];

        // Seed with the previous content: a write that does not cover the
        // whole file keeps the prefix (and any byte it does not overwrite).
        // Extent-backed files never shrink back to inline here, because
        // `new_size` is the maximum of the old size and the write end.
        let old_len = (entry.inline_len as usize).min(INLINE_MAX);
        if old_len > 0 {
            inline_data[..old_len].copy_from_slice(&entry.inline_data[..old_len]);
        }

        // Apply the new bytes at `offset`. The array starts zeroed, so a hole
        // between the old EOF and `offset` reads back as zeros, matching the
        // extent path. `new_size <= INLINE_MAX` guarantees the range fits, so
        // source and destination always have the same length (#755 used to
        // slice `new_size` against `data.len()` and panicked in Ring 0).
        let write_end = (write_end_abs as usize).min(INLINE_MAX);
        let write_start = (offset as usize).min(write_end);
        let n = write_end - write_start;
        if n > 0 {
            inline_data[write_start..write_end].copy_from_slice(&data[..n]);
        }

        new_entry.inline_len = new_size as u32;
        new_entry.inline_data = inline_data;
        new_entry.extent_lba = 0;
        new_entry.extent_count = 0;
        new_entry.size = new_size as u64;
        new_entry.modified = crate::hal::get_ticks();
        new_entry.checksum = crc32(&inline_data[..new_size]);
        return Ok(new_entry);
    }

    // Necesitamos extents. Alocar bloques.
    let total_blocks = blocks_needed as u32;
    let start_block = freelist.alloc_blocks(total_blocks).ok_or(())?;
    let start_sector = partition_base_sector + start_block * 8;

    // Preserve bytes outside the written range (write semantics: the file
    // keeps its previous content where this write does not reach). COW
    // allocates fresh blocks, so the old content must be merged explicitly.
    // Read the old file one block at a time into a fixed BLOCK_SIZE scratch
    // buffer instead of copying the whole file to the heap: a 4 KiB append to
    // a large file used to allocate file_size bytes and could trigger a
    // Ring-3-triggerable heap OOM panic (#947).
    let old_size = new_entry.size as usize;
    let need_preserve = old_size > 0
        && (offset > 0 || (write_end_abs as usize) < new_size);
    let old_src = {
        let mut src = entry.clone();
        // `file_read` expects the extent start in sectors; `extent_lba` is in
        // 4096-byte blocks (#748).
        if src.inline_len == 0 {
            src.extent_lba = partition_base_sector + src.extent_lba * 8;
        }
        src
    };
    let mut old_block = alloc::vec![0u8; BLOCK_SIZE];

    // Escribir datos bloque por bloque
    for block_idx in 0..total_blocks {
        let sector_lba = start_sector + block_idx as u64 * 8;
        let block_start = block_idx as usize * BLOCK_SIZE;
        let to_write = core::cmp::min(BLOCK_SIZE, new_size - block_start);
        if to_write == 0 {
            continue;
        }

        // 1. Seed the block with the previous content (bytes not overwritten),
        // bounded by both the requested new bytes and the old EOF. Read the
        // old block before borrowing the destination page from the cache.
        let mut preserved = 0usize;
        if need_preserve {
            let n = to_write.min(old_size.saturating_sub(block_start));
            if n > 0 {
                old_block[..n].fill(0);
                let got = file_read(
                    &old_src,
                    block_start as u64,
                    &mut old_block[..n],
                    cache,
                    dev_tag,
                    dev,
                )?;
                if got < n {
                    // Bytes past the old extents read as zeros (sparse hole).
                    old_block[got..n].fill(0);
                }
                preserved = n;
            }
        }

        let page = cache.get_page_mut(0, 0, block_idx, sector_lba, dev_tag, dev)?;
        // #1042: the block comes from the free list, so its on-disk content is
        // whatever a deleted file left there. Clear it before seeding the old
        // content and the new bytes; otherwise a hole between the old EOF and
        // `offset` would expose data from freed blocks.
        page.fill(0);
        if preserved > 0 {
            page[..preserved].copy_from_slice(&old_block[..preserved]);
        }

        // 2. Apply the new data over the overlapping byte range.
        if block_start >= offset as usize {
            let src_start = block_start - offset as usize;
            let n = to_write.min(data.len().saturating_sub(src_start));
            if n > 0 {
                page[..n].copy_from_slice(&data[src_start..src_start + n]);
            }
        } else {
            let overlap = (offset as usize - block_start).min(to_write);
            let n = (to_write - overlap).min(data.len());
            if n > 0 {
                page[overlap..overlap + n].copy_from_slice(&data[..n]);
            }
        }

        // Write-through (#753, #757): commit the data pages before the caller
        // publishes the new root + directory entry + superblock. Data must be
        // on the device before metadata points at it; leaving the pages dirty
        // made an unordered reset expose zeroed/stale extents.
        cache
            .flush_range(
                dev_tag,
                start_sector,
                start_sector + total_blocks as u64 * 8,
                dev,
            )
            .map_err(|_| ())?;
    }

    new_entry.extent_lba = start_block;
    new_entry.extent_count = total_blocks;
    new_entry.inline_len = 0;
    new_entry.size = new_size as u64;
    new_entry.modified = crate::hal::get_ticks();

    // Checksum del contenido completo. Se calcula para cualquier tamaño
    // leyendo el fichero recién escrito por bloques (sin asignar un buffer
    // del tamaño del fichero): antes solo se actualizaba hasta 64 KiB y los
    // ficheros grandes conservaban el CRC anterior (#759).
    let mut crc = 0u32;
    let mut ck_entry = new_entry.clone();
    ck_entry.extent_lba = start_sector;
    let mut chunk = alloc::vec![0u8; BLOCK_SIZE];
    let mut done = 0usize;
    while done < new_size {
        let want = core::cmp::min(BLOCK_SIZE, new_size - done);
        let n = file_read(&ck_entry, done as u64, &mut chunk[..want], cache, dev_tag, dev)?;
        if n == 0 {
            return Err(());
        }
        crc = crc32_update(crc, &chunk[..n]);
        done += n;
    }
    new_entry.checksum = crc;

    Ok(new_entry)
}

/// Liberar los extents de un archivo a la freelist.
pub fn file_free_extents(entry: &DirEntryV2, freelist: &mut FreeList) {
    if entry.extent_lba != 0 && entry.extent_count > 0 {
        freelist.free(entry.extent_lba, entry.extent_count);
    }
}

pub use crate::fs::crc32::{crc32, crc32_update};

pub fn register_io_tests() {
    // NeoFS v2 I/O tests
}
