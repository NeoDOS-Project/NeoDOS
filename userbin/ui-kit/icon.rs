//! Minimal 32-bit Windows ICO (BMP/DIB) decoder for 48x48 app icons and
//! extractor for the `NEM_ICON` (0x0012) TLV inside an NXE's `.note.neodos`.

pub const ICON_SIZE: usize = 48;
pub const ICON_PIXELS: usize = ICON_SIZE * ICON_SIZE;

fn rd_u16(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn rd_u32(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Decode a 48x48 32-bpp uncompressed ICO/BMP DIB into ARGB pixels
/// (`0xAARRGGBB`, transparent pixels are `0`). Returns false on malformed or
/// unsupported input without modifying `out`.
pub fn decode_ico_48(data: &[u8], out: &mut [u32; ICON_PIXELS]) -> bool {
    if data.len() < 6 {
        return false;
    }
    if rd_u16(data, 0) != Some(0) || rd_u16(data, 2) != Some(1) {
        return false;
    }
    let count = rd_u16(data, 4).unwrap_or(0) as usize;
    if count == 0 {
        return false;
    }
    let max_entries = (data.len() - 6) / 16;
    let mut entry: Option<(usize, usize)> = None;
    for i in 0..count.min(max_entries) {
        let off = 6 + i * 16;
        let w = data[off] as usize;
        let h = data[off + 1] as usize;
        let bpp = rd_u16(data, off + 6).unwrap_or(0) as usize;
        let bytes = rd_u32(data, off + 8).unwrap_or(0) as usize;
        let img_off = rd_u32(data, off + 12).unwrap_or(usize::MAX as u32) as usize;
        if w == ICON_SIZE && h == ICON_SIZE && bpp == 32 && img_off != usize::MAX {
            entry = Some((img_off, bytes));
            break;
        }
    }
    let (img_off, bytes) = match entry {
        Some(e) => e,
        None => return false,
    };
    let end = match img_off.checked_add(bytes) {
        Some(e) if e <= data.len() => e,
        _ => return false,
    };
    let dib = &data[img_off..end];
    if dib.len() < 40 {
        return false;
    }
    let header_size = rd_u32(dib, 0).unwrap_or(0) as usize;
    let width = rd_u32(dib, 4).unwrap_or(0) as i32;
    let height = rd_u32(dib, 8).unwrap_or(0) as i32;
    let planes = rd_u16(dib, 12).unwrap_or(0);
    let bpp = rd_u16(dib, 14).unwrap_or(0);
    let compression = rd_u32(dib, 16).unwrap_or(u32::MAX);
    if header_size < 40
        || width != ICON_SIZE as i32
        || height != (ICON_SIZE as i32) * 2
        || planes != 1
        || bpp != 32
        || compression != 0
    {
        return false;
    }
    let pixel_bytes = ICON_PIXELS * 4;
    let pixel_end = match header_size.checked_add(pixel_bytes) {
        Some(e) if e <= dib.len() => e,
        _ => return false,
    };
    let mut any_alpha = false;
    let mut tmp = [0u32; ICON_PIXELS];
    for y in 0..ICON_SIZE {
        let src_y = ICON_SIZE - 1 - y; // ICO DIB rows are bottom-up.
        let row = header_size + src_y * ICON_SIZE * 4;
        for x in 0..ICON_SIZE {
            let p = row + x * 4;
            let b = dib[p] as u32;
            let g = dib[p + 1] as u32;
            let r = dib[p + 2] as u32;
            let a = dib[p + 3];
            if a != 0 {
                any_alpha = true;
            }
            tmp[y * ICON_SIZE + x] = ((a as u32) << 24) | (r << 16) | (g << 8) | b;
        }
    }
    if any_alpha {
        for (dst, src) in out.iter_mut().zip(tmp.iter()) {
            *dst = if (*src >> 24) == 0 { 0 } else { *src };
        }
        return true;
    }
    // Legacy 32-bpp icon without alpha: use the 1-bpp AND mask.
    let mask_off = pixel_end;
    let mask_stride = ((ICON_SIZE + 31) / 32) * 4;
    if mask_off + mask_stride * ICON_SIZE > dib.len() {
        return false;
    }
    for y in 0..ICON_SIZE {
        let src_y = ICON_SIZE - 1 - y;
        for x in 0..ICON_SIZE {
            let idx = src_y * mask_stride + x / 8;
            let transparent = dib[mask_off + idx] & (0x80 >> (x % 8)) != 0;
            tmp[y * ICON_SIZE + x] = if transparent {
                0
            } else {
                0xFF00_0000 | (tmp[y * ICON_SIZE + x] & 0x00FF_FFFF)
            };
        }
    }
    *out = tmp;
    true
}

fn rd_u64(buf: &[u8], off: usize) -> Option<u64> {
    let b = buf.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn align4(v: usize) -> Option<usize> {
    v.checked_add(3).map(|n| n & !3)
}

fn find_icon_tlv(note_seg: &[u8]) -> Option<&[u8]> {
    let mut pos = 0usize;
    while pos + 12 <= note_seg.len() {
        let namesz = rd_u32(note_seg, pos)? as usize;
        let descsz = rd_u32(note_seg, pos + 4)? as usize;
        let ntype = rd_u32(note_seg, pos + 8)?;
        let name_start = pos.checked_add(12)?;
        let desc_start = name_start.checked_add(align4(namesz)?)?;
        let desc_end = desc_start.checked_add(descsz)?;
        if desc_start > note_seg.len() || desc_end > note_seg.len() {
            return None;
        }
        let name = note_seg.get(name_start..name_start.checked_add(namesz)?)?;
        let is_neodos = (namesz == 7 || namesz == 8)
            && name.starts_with(b"NeoDOS")
            && name[6..].iter().all(|&b| b == 0);
        if is_neodos {
            if ntype != 1 {
                return None;
            }
            let desc = &note_seg[desc_start..desc_end];
            let mut p = 0usize;
            while p + 4 <= desc.len() {
                let tag = rd_u16(desc, p)?;
                let len = rd_u16(desc, p + 2)? as usize;
                let value_start = p + 4;
                let value_end = value_start.checked_add(len)?;
                if value_end > desc.len() {
                    return None;
                }
                if tag == 0x0012 {
                    return Some(&desc[value_start..value_end]);
                }
                p = value_end;
            }
            return None;
        }
        pos = desc_start.checked_add(align4(descsz)?)?;
        if pos <= name_start {
            return None;
        }
    }
    None
}

/// Decode the `NEM_ICON` TLV from an NXE `.note.neodos` PT_NOTE segment that
/// has already been read from disk.
pub fn extract_nxe_icon_note(note_seg: &[u8], out: &mut [u32; ICON_PIXELS]) -> bool {
    match find_icon_tlv(note_seg) {
        Some(icon) => decode_ico_48(icon, out),
        None => false,
    }
}

/// Extract and decode the 48x48 ICO stored in the NXE `NEM_ICON` metadata
/// tag (`0x0012` inside a `PT_NOTE` `NeoDOS` note).
pub fn extract_nxe_icon(data: &[u8], out: &mut [u32; ICON_PIXELS]) -> bool {
    if data.len() < 64 || &data[0..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return false;
    }
    let phoff = match rd_u64(data, 32) {
        Some(v) => v as usize,
        None => return false,
    };
    let phentsize = match rd_u16(data, 54) {
        Some(v) => v as usize,
        None => return false,
    };
    let phnum = match rd_u16(data, 56) {
        Some(v) => v as usize,
        None => return false,
    };
    if phentsize < 56 || phnum == 0 {
        return false;
    }
    for i in 0..phnum {
        let off = match i.checked_mul(phentsize).and_then(|v| phoff.checked_add(v)) {
            Some(v) if v.checked_add(56).is_some_and(|e| e <= data.len()) => v,
            _ => return false,
        };
        if rd_u32(data, off) != Some(4) {
            continue;
        }
        let p_offset = match rd_u64(data, off + 8) {
            Some(v) => v as usize,
            None => return false,
        };
        let p_filesz = match rd_u64(data, off + 32) {
            Some(v) => v as usize,
            None => return false,
        };
        let end = match p_offset.checked_add(p_filesz) {
            Some(e) if e <= data.len() => e,
            _ => return false,
        };
        if let Some(icon) = find_icon_tlv(&data[p_offset..end]) {
            return decode_ico_48(icon, out);
        }
    }
    false
}
