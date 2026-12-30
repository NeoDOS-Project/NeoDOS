pub const NO_SIDEDEF: u16 = 0xFFFF;
pub const NF_SUBSECTOR: u16 = 0x8000;

#[derive(Debug)]
pub enum WadError {
    InvalidHeader(String),
    TruncatedLump(&'static str),
    MissingLump(String),
    InvalidFormat(String),
}

impl fmt::Display for WadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader(msg) => write!(f, "invalid WAD header: {msg}"),
            Self::TruncatedLump(ctx) => write!(f, "truncated lump: {ctx}"),
            Self::MissingLump(name) => write!(f, "missing lump: {name}"),
            Self::InvalidFormat(msg) => write!(f, "invalid WAD data: {msg}"),
        }
    }
}

#[inline]
fn read_bytes<'a>(
    data: &'a [u8],
    offset: usize,
    len: usize,
    ctx: &'static str,
) -> Result<&'a [u8], WadError> {
    let end = offset
        .checked_add(len)
        .ok_or(WadError::TruncatedLump(ctx))?;
    data.get(offset..end).ok_or(WadError::TruncatedLump(ctx))
}

#[inline]
fn read_u16(data: &[u8], offset: usize, ctx: &'static str) -> Result<u16, WadError> {
    let bytes: [u8; 2] = read_bytes(data, offset, 2, ctx)?
        .try_into()
        .map_err(|_| WadError::TruncatedLump(ctx))?;
    Ok(u16::from_le_bytes(bytes))
}

#[inline]
fn read_i16(data: &[u8], offset: usize, ctx: &'static str) -> Result<i16, WadError> {
    Ok(read_u16(data, offset, ctx)? as i16)
}

#[inline]
fn read_i32(data: &[u8], offset: usize, ctx: &'static str) -> Result<i32, WadError> {
    let bytes: [u8; 4] = read_bytes(data, offset, 4, ctx)?
        .try_into()
        .map_err(|_| WadError::TruncatedLump(ctx))?;
    Ok(i32::from_le_bytes(bytes))
}

#[inline]
fn read_name8(data: &[u8], offset: usize, ctx: &'static str) -> Result<[u8; 8], WadError> {
    let slice = read_bytes(data, offset, 8, ctx)?;
    let mut out = [0u8; 8];
    for (dst, &b) in out.iter_mut().zip(slice.iter()) {
        if b == 0 {
            break;
        }
        *dst = b.to_ascii_uppercase();
    }
    Ok(out)
}

fn encode_name(name: &str) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (dst, b) in out.iter_mut().zip(name.bytes()) {
        if b == 0 {
            break;
        }
        *dst = b.to_ascii_uppercase();
    }
    out
}

pub fn decode_name(raw: &[u8; 8]) -> String {
    let len = raw.iter().position(|&b| b == 0).unwrap_or(8);
    String::from_utf8_lossy(&raw[..len]).to_ascii_uppercase()
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WadType {
    Iwad,
    Pwad,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LumpInfo {
    pub name: [u8; 8],
    pub offset: usize,
    pub size: usize,
}

pub struct Wad {
    wad_type: WadType,
    file_len: usize,
    chunks: [(usize, usize); MAX_CHUNKS],
    chunk_count: usize,
    lumps: Vec<LumpInfo>,
    by_name: BTreeMap<[u8; 8], usize>,
}

const CHUNK_SIZE: usize = 0x10_0000; // 1 MiB (kernel mmap per-region cap)
const MAX_CHUNKS: usize = 64;         // up to 64 MiB WADs
const READ_CHUNK: usize = 64 * 1024;  // ObInfoClass buffer cap

impl Drop for Wad {
    fn drop(&mut self) {
        for i in 0..self.chunk_count {
            let (base, len) = self.chunks[i];
            if base != 0 {
                let _ = mem::munmap(base as u64, len as u64);
            }
        }
    }
}

impl Wad {
    pub fn load(path: &str) -> Result<Self, WadError> {
        let mut file = File::open(path)
            .map_err(|e| WadError::InvalidFormat(format!("cannot open {path}: {e}")))?;
        let fd = file.fd();
        let file_len = libneodos::res::res_size(fd)
            .map_err(|_| WadError::InvalidFormat("cannot stat WAD".into()))? as usize;
        if file_len < 12 {
            return Err(WadError::InvalidHeader("file shorter than 12 bytes".into()));
        }
        let mut chunks = [(0usize, 0usize); MAX_CHUNKS];
        let mut chunk_count = 0usize;
        let mut offset = 0usize;
        while offset < file_len {
            if chunk_count >= MAX_CHUNKS {
                for i in 0..chunk_count {
                    let _ = mem::munmap(chunks[i].0 as u64, chunks[i].1 as u64);
                }
                return Err(WadError::InvalidFormat("WAD exceeds 64 MiB".into()));
            }
            let chunk_len = (file_len - offset).min(CHUNK_SIZE);
            let base = match mem::mmap(chunk_len as u64, mem::PROT_READ | mem::PROT_WRITE, mem::MAP_ANONYMOUS) {
                Ok(b) => b as usize,
                Err(_) => {
                    for i in 0..chunk_count {
                        let _ = mem::munmap(chunks[i].0 as u64, chunks[i].1 as u64);
                    }
                    return Err(WadError::InvalidFormat("WAD mmap failed".into()));
                }
            };
            let buf = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, chunk_len) };
            // Populate the demand-paged anonymous mapping before the kernel
            // copies into it (copy_to_user validates present PTEs).
            let mut touch = 0usize;
            while touch < chunk_len {
                buf[touch] = 0;
                touch += 4096;
            }
            let mut filled = 0usize;
            while filled < chunk_len {
                let take = (chunk_len - filled).min(READ_CHUNK);
                match syscall::sys_ob_query_info(fd, ObInfoClass::ReadContent, &mut buf[filled..filled + take]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(_) => break,
                }
            }
            if filled != chunk_len {
                let _ = mem::munmap(base as u64, chunk_len as u64);
                for i in 0..chunk_count {
                    let _ = mem::munmap(chunks[i].0 as u64, chunks[i].1 as u64);
                }
                return Err(WadError::TruncatedLump("short WAD read"));
            }
            chunks[chunk_count] = (base, chunk_len);
            chunk_count += 1;
            offset += chunk_len;
        }
        let mut wad = Self {
            wad_type: WadType::Iwad,
            file_len,
            chunks,
            chunk_count,
            lumps: Vec::new(),
            by_name: BTreeMap::new(),
        };
        let header = wad.copy_range(0, 12)?;
        wad.wad_type = match &header[0..4] {
            b"IWAD" => WadType::Iwad,
            b"PWAD" => WadType::Pwad,
            _ => return Err(WadError::InvalidHeader("expected IWAD or PWAD magic".into())),
        };
        let raw_num_lumps = read_i32(&header, 4, "wad header")?;
        let raw_dir_offset = read_i32(&header, 8, "wad header")?;
        if raw_num_lumps < 0 {
            return Err(WadError::InvalidHeader("negative lump count".into()));
        }
        let num_lumps = raw_num_lumps as usize;
        if raw_dir_offset < 12 && num_lumps > 0 {
            return Err(WadError::InvalidHeader("directory offset overlaps header".into()));
        }
        let dir_offset = usize::try_from(raw_dir_offset)
            .map_err(|_| WadError::InvalidHeader("negative directory offset".into()))?;
        let dir_bytes = num_lumps
            .checked_mul(16)
            .ok_or_else(|| WadError::InvalidHeader("lump directory size overflow".into()))?;
        let dir_end = dir_offset
            .checked_add(dir_bytes)
            .ok_or_else(|| WadError::InvalidHeader("directory end overflow".into()))?;
        if dir_end > file_len {
            return Err(WadError::InvalidHeader("lump directory extends past EOF".into()));
        }
        let dir = wad.copy_range(dir_offset, dir_bytes)?;
        let mut lumps = Vec::with_capacity(num_lumps);
        let mut by_name = BTreeMap::new();
        for i in 0..num_lumps {
            let entry = i * 16;
            let raw_pos = read_i32(&dir, entry, "wad directory")?;
            let raw_size = read_i32(&dir, entry + 4, "wad directory")?;
            let name = read_name8(&dir, entry + 8, "wad directory")?;
            let offset = usize::try_from(raw_pos)
                .map_err(|_| WadError::InvalidFormat(format!("negative offset for lump {i}")))?;
            let size = usize::try_from(raw_size)
                .map_err(|_| WadError::InvalidFormat(format!("negative size for lump {i}")))?;
            let end = offset
                .checked_add(size)
                .ok_or_else(|| WadError::InvalidFormat(format!("size overflow for lump {i}")))?;
            if end > file_len {
                return Err(WadError::InvalidFormat(format!(
                    "lump {} ({}) extends past EOF",
                    i,
                    decode_name(&name)
                )));
            }
            lumps.push(LumpInfo { name, offset, size });
            by_name.insert(name, i);
        }
        wad.lumps = lumps;
        wad.by_name = by_name;
        Ok(wad)
    }

    fn copy_range(&self, offset: usize, len: usize) -> Result<Vec<u8>, WadError> {
        let end = offset.checked_add(len).ok_or(WadError::TruncatedLump("range overflow"))?;
        if end > self.file_len {
            return Err(WadError::TruncatedLump("range past EOF"));
        }
        let mut out = vec![0u8; len];
        let mut done = 0usize;
        while done < len {
            let pos = offset + done;
            let ci = pos / CHUNK_SIZE;
            let coff = pos % CHUNK_SIZE;
            if ci >= self.chunk_count {
                return Err(WadError::TruncatedLump("chunk missing"));
            }
            let (base, clen) = self.chunks[ci];
            let avail = clen.saturating_sub(coff);
            let n = (len - done).min(avail);
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (base + coff) as *const u8,
                    out.as_mut_ptr().add(done),
                    n,
                );
            }
            done += n;
        }
        Ok(out)
    }

    pub fn wad_type(&self) -> WadType {
        self.wad_type
    }

    pub fn lump_count(&self) -> usize {
        self.lumps.len()
    }

    pub fn lump_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(&encode_name(name)).copied()
    }

    pub fn lump_data(&self, name: &str) -> Result<Vec<u8>, WadError> {
        let idx = self
            .lump_index(name)
            .ok_or_else(|| WadError::MissingLump(name.to_ascii_uppercase()))?;
        self.lump_by_index(idx)
    }

    pub fn lump_by_index(&self, idx: usize) -> Result<Vec<u8>, WadError> {
        let (offset, size) = {
            let info = self
                .lumps
                .get(idx)
                .ok_or_else(|| WadError::MissingLump(format!("index {idx}")))?;
            (info.offset, info.size)
        };
        self.copy_range(offset, size)
    }

    pub fn lump_info(&self, idx: usize) -> Option<&LumpInfo> {
        self.lumps.get(idx)
    }

    pub fn lump_name(&self, idx: usize) -> Option<String> {
        self.lumps.get(idx).map(|info| decode_name(&info.name))
    }

    pub fn lumps_between(
        &self,
        start_marker: &str,
        end_marker: &str,
    ) -> Result<Range<usize>, WadError> {
        let start = self
            .lump_index(start_marker)
            .ok_or_else(|| WadError::MissingLump(start_marker.to_ascii_uppercase()))?;
        let end = self
            .lump_index(end_marker)
            .ok_or_else(|| WadError::MissingLump(end_marker.to_ascii_uppercase()))?;
        if start >= end {
            return Err(WadError::InvalidFormat(format!(
                "marker {start_marker} ({start}) does not precede {end_marker} ({end})"
            )));
        }
        Ok((start + 1)..end)
    }
}

pub struct PaletteSet {
    pub palettes: [[u32; 256]; 14],
    pub count: usize,
}

impl PaletteSet {
    pub fn load(wad: &Wad) -> Result<Self, WadError> {
        let data = wad.lump_data("PLAYPAL")?;
        if data.len() < 768 {
            return Err(WadError::InvalidFormat(
                "PLAYPAL smaller than 768 bytes".into(),
            ));
        }
        let count = (data.len() / 768).min(14);
        let mut palettes = [[0u32; 256]; 14];
        for (p_idx, pal) in palettes.iter_mut().take(count).enumerate() {
            let base = p_idx * 768;
            for (c_idx, dst) in pal.iter_mut().enumerate() {
                let off = base + c_idx * 3;
                let r = data[off] as u32;
                let g = data[off + 1] as u32;
                let b = data[off + 2] as u32;
                *dst = (r << 16) | (g << 8) | b;
            }
        }
        for i in count..14 {
            palettes[i] = palettes[0];
        }
        Ok(Self { palettes, count })
    }
}

pub struct Colormap {
    pub maps: Vec<[u8; 256]>,
}

impl Colormap {
    pub fn load(wad: &Wad) -> Result<Self, WadError> {
        let data = wad.lump_data("COLORMAP")?;
        if data.len() < 256 || !data.len().is_multiple_of(256) {
            return Err(WadError::InvalidFormat(format!(
                "invalid COLORMAP length {}",
                data.len()
            )));
        }
        let maps = data.as_chunks::<256>().0.to_vec();
        Ok(Self { maps })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Post {
    pub top_delta: u8,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub width: usize,
    pub height: usize,
    pub left_offset: i16,
    pub top_offset: i16,
    pub columns: Vec<Vec<Post>>,
}

impl Patch {
    pub fn parse(data: &[u8]) -> Result<Self, WadError> {
        let raw_w = read_i16(data, 0, "patch header")?;
        let raw_h = read_i16(data, 2, "patch header")?;
        let left_offset = read_i16(data, 4, "patch header")?;
        let top_offset = read_i16(data, 6, "patch header")?;
        if raw_w <= 0 || raw_h <= 0 {
            return Err(WadError::InvalidFormat(format!(
                "invalid patch dimensions {raw_w}x{raw_h}"
            )));
        }
        let width = raw_w as usize;
        let height = raw_h as usize;

        let dir_end = 8usize
            .checked_add(width * 4)
            .ok_or(WadError::TruncatedLump("patch column table"))?;
        if dir_end > data.len() {
            return Err(WadError::TruncatedLump("patch column table"));
        }

        let mut columns = Vec::with_capacity(width);
        for x in 0..width {
            let raw_ofs = read_i32(data, 8 + x * 4, "patch column offset")?;
            let mut pos = usize::try_from(raw_ofs)
                .map_err(|_| WadError::InvalidFormat("negative patch column offset".into()))?;
            if pos >= data.len() {
                return Err(WadError::TruncatedLump("patch column offset out of bounds"));
            }

            let mut posts = Vec::new();
            loop {
                let top_delta = *data
                    .get(pos)
                    .ok_or(WadError::TruncatedLump("patch post header"))?;
                if top_delta == 0xFF {
                    break;
                }
                let length = *data
                    .get(pos + 1)
                    .ok_or(WadError::TruncatedLump("patch post length"))?
                    as usize;
                // Format per post: top_delta(1), length(1), pad(1), pixels(length), pad(1).
                let pix_start = pos + 3;
                let pix_end = pix_start
                    .checked_add(length)
                    .ok_or(WadError::TruncatedLump("patch post pixels"))?;
                let next_pos = pix_end + 1;
                if next_pos > data.len() {
                    return Err(WadError::TruncatedLump("patch post data"));
                }
                posts.push(Post {
                    top_delta,
                    pixels: data[pix_start..pix_end].to_vec(),
                });
                pos = next_pos;
            }
            columns.push(posts);
        }

        Ok(Self {
            width,
            height,
            left_offset,
            top_offset,
            columns,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Texture {
    pub name: String,
    pub width: usize,
    pub height: usize,
    /// Column-major pixel indices (`x * height + y`) matching DOOM's column renderer.
    pub pixels: Vec<u8>,
    pub opaque: Vec<bool>,
}

pub struct TextureSet {
    pub textures: Vec<Texture>,
    by_name: BTreeMap<String, usize>,
}

impl TextureSet {
    pub fn load(wad: &Wad) -> Result<Self, WadError> {
        let pnames_data = wad.lump_data("PNAMES")?;
        let raw_pnames = read_i32(&pnames_data, 0, "PNAMES count")?;
        if raw_pnames < 0 {
            return Err(WadError::InvalidFormat("negative PNAMES count".into()));
        }
        let num_pnames = raw_pnames as usize;
        let expected_pnames_len = 4 + num_pnames * 8;
        if pnames_data.len() < expected_pnames_len {
            return Err(WadError::TruncatedLump("PNAMES entries"));
        }

        let mut patch_lumps = Vec::with_capacity(num_pnames);
        for i in 0..num_pnames {
            let name = decode_name(&read_name8(&pnames_data, 4 + i * 8, "PNAMES entry")?);
            patch_lumps.push(wad.lump_index(&name));
        }

        let mut parsed_patches: BTreeMap<usize, Patch> = BTreeMap::new();
        let mut textures = Vec::new();
        let mut by_name = BTreeMap::new();

        for tex_lump_name in ["TEXTURE1", "TEXTURE2"] {
            let data = match wad.lump_data(tex_lump_name) {
                Ok(d) => d,
                Err(WadError::MissingLump(_)) if tex_lump_name == "TEXTURE2" => continue,
                Err(e) => return Err(e),
            };
            parse_texture_lump(
                wad,
                &data,
                &patch_lumps,
                &mut parsed_patches,
                &mut textures,
                &mut by_name,
            )?;
        }

        Ok(Self { textures, by_name })
    }

    pub fn get(&self, idx: usize) -> Option<&Texture> {
        self.textures.get(idx)
    }

    pub fn index_by_name(&self, name: &str) -> Option<usize> {
        let upper = name.trim_end_matches('\0').to_ascii_uppercase();
        if upper.is_empty() || upper == "-" {
            return None;
        }
        self.by_name.get(&upper).copied()
    }
}

fn parse_texture_lump(
    wad: &Wad,
    data: &[u8],
    patch_lumps: &[Option<usize>],
    parsed_patches: &mut BTreeMap<usize, Patch>,
    textures: &mut Vec<Texture>,
    by_name: &mut BTreeMap<String, usize>,
) -> Result<(), WadError> {
    let raw_count = read_i32(data, 0, "texture count")?;
    if raw_count < 0 {
        return Err(WadError::InvalidFormat("negative texture count".into()));
    }
    let count = raw_count as usize;
    let dir_end = 4 + count * 4;
    if dir_end > data.len() {
        return Err(WadError::TruncatedLump("texture directory"));
    }

    for i in 0..count {
        let raw_ofs = read_i32(data, 4 + i * 4, "texture offset")?;
        let ofs = usize::try_from(raw_ofs)
            .map_err(|_| WadError::InvalidFormat("negative texture offset".into()))?;
        if ofs + 22 > data.len() {
            return Err(WadError::TruncatedLump("maptexture_t"));
        }

        let name = decode_name(&read_name8(data, ofs, "texture name")?);
        let raw_w = read_i16(data, ofs + 12, "texture width")?;
        let raw_h = read_i16(data, ofs + 14, "texture height")?;
        let raw_patch_count = read_i16(data, ofs + 20, "texture patchcount")?;
        if raw_w <= 0 || raw_h <= 0 || raw_patch_count < 0 {
            return Err(WadError::InvalidFormat(format!(
                "invalid dimensions/patchcount in texture {name}"
            )));
        }
        let width = raw_w as usize;
        let height = raw_h as usize;
        let patch_count = raw_patch_count as usize;
        if ofs + 22 + patch_count * 10 > data.len() {
            return Err(WadError::TruncatedLump("texture patches"));
        }

        let total = width * height;
        let mut pixels = vec![0u8; total];
        let mut opaque = vec![false; total];

        for p in 0..patch_count {
            let p_ofs = ofs + 22 + p * 10;
            let origin_x = read_i16(data, p_ofs, "mappatch originx")? as i32;
            let origin_y = read_i16(data, p_ofs + 2, "mappatch originy")? as i32;
            let raw_patch_idx = read_i16(data, p_ofs + 4, "mappatch patch")?;
            let patch_idx = usize::try_from(raw_patch_idx)
                .map_err(|_| WadError::InvalidFormat(format!("negative patch index in {name}")))?;
            let lump_idx = patch_lumps
                .get(patch_idx)
                .copied()
                .flatten()
                .ok_or_else(|| {
                    WadError::InvalidFormat(format!("missing patch {patch_idx} in {name}"))
                })?;

            if let alloc::collections::btree_map::Entry::Vacant(e) = parsed_patches.entry(lump_idx) {
                let lump_data = wad.lump_by_index(lump_idx)?;
                let patch = Patch::parse(&lump_data)?;
                e.insert(patch);
            }
            let patch = &parsed_patches[&lump_idx];

            for (px, col) in patch.columns.iter().enumerate() {
                let tx = origin_x + px as i32;
                if tx < 0 || tx >= width as i32 {
                    continue;
                }
                let col_base = tx as usize * height;
                for post in col {
                    let top = origin_y + post.top_delta as i32;
                    for (row, &pixel) in post.pixels.iter().enumerate() {
                        let ty = top + row as i32;
                        if ty >= 0 && ty < height as i32 {
                            let idx = col_base + ty as usize;
                            pixels[idx] = pixel;
                            opaque[idx] = true;
                        }
                    }
                }
            }
        }

        let tex_idx = textures.len();
        by_name.entry(name.clone()).or_insert(tex_idx);
        textures.push(Texture {
            name,
            width,
            height,
            pixels,
            opaque,
        });
    }

    Ok(())
}

#[derive(Clone, Debug)]
pub struct Flat {
    pub name: String,
    pub pixels: [u8; 4096],
}

pub struct FlatSet {
    pub flats: Vec<Flat>,
    by_name: BTreeMap<String, usize>,
}

impl FlatSet {
    pub fn load(wad: &Wad) -> Result<Self, WadError> {
        let range = wad.lumps_between("F_START", "F_END")?;
        let mut flats = Vec::new();
        let mut by_name = BTreeMap::new();

        for idx in range {
            let data = wad.lump_by_index(idx)?;
            // F1_START/F1_END/etc. are 0-byte marker lumps inside F_START..F_END.
            if data.len() != 4096 {
                continue;
            }
            let name = wad.lump_name(idx).unwrap_or_default();
            let mut pixels = [0u8; 4096];
            pixels.copy_from_slice(&data);
            let flat_idx = flats.len();
            by_name.insert(name.clone(), flat_idx);
            flats.push(Flat { name, pixels });
        }

        Ok(Self { flats, by_name })
    }

    pub fn get(&self, idx: usize) -> Option<&Flat> {
        self.flats.get(idx)
    }

    pub fn index_by_name(&self, name: &str) -> Option<usize> {
        let upper = name.trim_end_matches('\0').to_ascii_uppercase();
        self.by_name.get(&upper).copied()
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct SpriteFrame {
    pub rotate: bool,
    pub lump: [Option<usize>; 8],
    pub flip: [bool; 8],
}

#[derive(Clone, Debug)]
pub struct SpriteDef {
    pub name: [u8; 4],
    pub frames: Vec<SpriteFrame>,
}

pub struct SpriteSet {
    pub defs: Vec<SpriteDef>,
    by_name: BTreeMap<[u8; 4], usize>,
    patches: BTreeMap<usize, Patch>,
}
