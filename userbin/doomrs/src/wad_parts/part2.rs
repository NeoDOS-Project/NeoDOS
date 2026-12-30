
impl SpriteSet {
    pub fn load(wad: &Wad) -> Result<Self, WadError> {
        let range = wad.lumps_between("S_START", "S_END")?;
        let mut defs: Vec<SpriteDef> = Vec::new();
        let mut by_name: BTreeMap<[u8; 4], usize> = BTreeMap::new();
        let mut patches: BTreeMap<usize, Patch> = BTreeMap::new();

        for lump_idx in range {
            let data = wad.lump_by_index(lump_idx)?;
            if data.is_empty() {
                continue;
            }
            let info = wad
                .lump_info(lump_idx)
                .ok_or_else(|| WadError::MissingLump(format!("sprite {lump_idx}")))?;
            let raw = &info.name;
            let name_len = raw.iter().position(|&b| b == 0).unwrap_or(8);
            if name_len != 6 && name_len != 8 {
                continue;
            }

            let prefix = [raw[0], raw[1], raw[2], raw[3]];
            let def_idx = if let Some(&idx) = by_name.get(&prefix) {
                idx
            } else {
                let idx = defs.len();
                by_name.insert(prefix, idx);
                defs.push(SpriteDef {
                    name: prefix,
                    frames: Vec::new(),
                });
                idx
            };

            install_sprite_rotation(&mut defs[def_idx], lump_idx, raw[4], raw[5], false)?;
            if name_len == 8 {
                install_sprite_rotation(&mut defs[def_idx], lump_idx, raw[6], raw[7], true)?;
            }

            patches.insert(lump_idx, Patch::parse(&data)?);
        }

        Ok(Self {
            defs,
            by_name,
            patches,
        })
    }

    pub fn def_by_name(&self, name: &[u8; 4]) -> Option<&SpriteDef> {
        let upper = name.map(|b| b.to_ascii_uppercase());
        self.by_name.get(&upper).and_then(|&idx| self.defs.get(idx))
    }

    pub fn patch(&self, lump_idx: usize) -> Option<&Patch> {
        self.patches.get(&lump_idx)
    }
}

fn install_sprite_rotation(
    def: &mut SpriteDef,
    lump_idx: usize,
    frame_ch: u8,
    rot_ch: u8,
    flip: bool,
) -> Result<(), WadError> {
    // DOOM allows frames 'A'..=']' (29 frames, covering Archvile's '[', '\', ']').
    if !(b'A'..=b']').contains(&frame_ch) || !(b'0'..=b'8').contains(&rot_ch) {
        return Err(WadError::InvalidFormat(format!(
            "invalid sprite frame/rotation {:?} {:?}",
            frame_ch as char, rot_ch as char
        )));
    }
    let frame = (frame_ch - b'A') as usize;
    let rot = (rot_ch - b'0') as usize;

    if def.frames.len() <= frame {
        def.frames.resize(frame + 1, SpriteFrame::default());
    }
    let slot = &mut def.frames[frame];
    if rot == 0 {
        slot.rotate = false;
        slot.lump = [Some(lump_idx); 8];
        slot.flip = [flip; 8];
    } else {
        slot.rotate = true;
        slot.lump[rot - 1] = Some(lump_idx);
        slot.flip[rot - 1] = flip;
    }
    Ok(())
}

#[derive(Copy, Clone, Debug)]
pub struct RawThing {
    pub x: i16,
    pub y: i16,
    pub angle: i16,
    pub kind: i16,
    pub options: u16,
}

#[derive(Copy, Clone, Debug)]
pub struct RawLinedef {
    pub v1: u16,
    pub v2: u16,
    pub flags: u16,
    pub special: i16,
    pub tag: i16,
    pub right_sidedef: u16,
    pub left_sidedef: u16,
}

#[derive(Clone, Debug)]
pub struct RawSidedef {
    pub x_offset: i16,
    pub y_offset: i16,
    pub top_texture: String,
    pub bottom_texture: String,
    pub mid_texture: String,
    pub sector: u16,
}

#[derive(Copy, Clone, Debug)]
pub struct RawVertex {
    pub x: i16,
    pub y: i16,
}

#[derive(Copy, Clone, Debug)]
pub struct RawSeg {
    pub v1: u16,
    pub v2: u16,
    pub angle: i16,
    pub linedef: u16,
    pub side: u16,
    pub offset: i16,
}

#[derive(Copy, Clone, Debug)]
pub struct RawSubsector {
    pub num_segs: u16,
    pub first_seg: u16,
}

#[derive(Copy, Clone, Debug)]
pub struct RawNode {
    pub x: i16,
    pub y: i16,
    pub dx: i16,
    pub dy: i16,
    pub bbox: [[i16; 4]; 2],
    pub children: [u16; 2],
}

#[derive(Clone, Debug)]
pub struct RawSector {
    pub floor_height: i16,
    pub ceiling_height: i16,
    pub floor_pic: String,
    pub ceiling_pic: String,
    pub light_level: i16,
    pub special: i16,
    pub tag: i16,
}

#[derive(Clone, Debug)]
pub struct RawBlockmap {
    pub origin_x: i16,
    pub origin_y: i16,
    pub width: usize,
    pub height: usize,
    pub cells: Vec<Vec<u16>>,
}

pub struct MapLumps {
    pub name: String,
    pub things: Vec<RawThing>,
    pub linedefs: Vec<RawLinedef>,
    pub sidedefs: Vec<RawSidedef>,
    pub vertexes: Vec<RawVertex>,
    pub segs: Vec<RawSeg>,
    pub subsectors: Vec<RawSubsector>,
    pub nodes: Vec<RawNode>,
    pub sectors: Vec<RawSector>,
    pub reject: Vec<u8>,
    pub blockmap: RawBlockmap,
}

impl MapLumps {
    pub fn load(wad: &Wad, map_name: &str) -> Result<Self, WadError> {
        let base = wad
            .lump_index(map_name)
            .ok_or_else(|| WadError::MissingLump(map_name.to_ascii_uppercase()))?;

        let expected = [
            "THINGS", "LINEDEFS", "SIDEDEFS", "VERTEXES", "SEGS", "SSECTORS", "NODES", "SECTORS",
            "REJECT", "BLOCKMAP",
        ];
        for (i, want) in expected.iter().enumerate() {
            let got = wad
                .lump_name(base + 1 + i)
                .ok_or_else(|| WadError::MissingLump((*want).to_string()))?;
            if got != *want {
                return Err(WadError::InvalidFormat(format!(
                    "expected {want} after {map_name}, got {got}"
                )));
            }
        }

        let things = parse_records(&wad.lump_by_index(base + 1)?, 10, "THINGS", |d, o| {
            Ok(RawThing {
                x: read_i16(d, o, "thing")?,
                y: read_i16(d, o + 2, "thing")?,
                angle: read_i16(d, o + 4, "thing")?,
                kind: read_i16(d, o + 6, "thing")?,
                options: read_u16(d, o + 8, "thing")?,
            })
        })?;

        let linedefs = parse_records(&wad.lump_by_index(base + 2)?, 14, "LINEDEFS", |d, o| {
            Ok(RawLinedef {
                v1: read_u16(d, o, "linedef")?,
                v2: read_u16(d, o + 2, "linedef")?,
                flags: read_u16(d, o + 4, "linedef")?,
                special: read_i16(d, o + 6, "linedef")?,
                tag: read_i16(d, o + 8, "linedef")?,
                right_sidedef: read_u16(d, o + 10, "linedef")?,
                left_sidedef: read_u16(d, o + 12, "linedef")?,
            })
        })?;

        let sidedefs = parse_records(&wad.lump_by_index(base + 3)?, 30, "SIDEDEFS", |d, o| {
            Ok(RawSidedef {
                x_offset: read_i16(d, o, "sidedef")?,
                y_offset: read_i16(d, o + 2, "sidedef")?,
                top_texture: decode_name(&read_name8(d, o + 4, "sidedef")?),
                bottom_texture: decode_name(&read_name8(d, o + 12, "sidedef")?),
                mid_texture: decode_name(&read_name8(d, o + 20, "sidedef")?),
                sector: read_u16(d, o + 28, "sidedef")?,
            })
        })?;

        let vertexes = parse_records(&wad.lump_by_index(base + 4)?, 4, "VERTEXES", |d, o| {
            Ok(RawVertex {
                x: read_i16(d, o, "vertex")?,
                y: read_i16(d, o + 2, "vertex")?,
            })
        })?;

        let segs = parse_records(&wad.lump_by_index(base + 5)?, 12, "SEGS", |d, o| {
            Ok(RawSeg {
                v1: read_u16(d, o, "seg")?,
                v2: read_u16(d, o + 2, "seg")?,
                angle: read_i16(d, o + 4, "seg")?,
                linedef: read_u16(d, o + 6, "seg")?,
                side: read_u16(d, o + 8, "seg")?,
                offset: read_i16(d, o + 10, "seg")?,
            })
        })?;

        let subsectors = parse_records(&wad.lump_by_index(base + 6)?, 4, "SSECTORS", |d, o| {
            Ok(RawSubsector {
                num_segs: read_u16(d, o, "subsector")?,
                first_seg: read_u16(d, o + 2, "subsector")?,
            })
        })?;

        let nodes = parse_records(&wad.lump_by_index(base + 7)?, 28, "NODES", |d, o| {
            Ok(RawNode {
                x: read_i16(d, o, "node")?,
                y: read_i16(d, o + 2, "node")?,
                dx: read_i16(d, o + 4, "node")?,
                dy: read_i16(d, o + 6, "node")?,
                bbox: [
                    [
                        read_i16(d, o + 8, "node")?,
                        read_i16(d, o + 10, "node")?,
                        read_i16(d, o + 12, "node")?,
                        read_i16(d, o + 14, "node")?,
                    ],
                    [
                        read_i16(d, o + 16, "node")?,
                        read_i16(d, o + 18, "node")?,
                        read_i16(d, o + 20, "node")?,
                        read_i16(d, o + 22, "node")?,
                    ],
                ],
                children: [read_u16(d, o + 24, "node")?, read_u16(d, o + 26, "node")?],
            })
        })?;

        let sectors = parse_records(&wad.lump_by_index(base + 8)?, 26, "SECTORS", |d, o| {
            Ok(RawSector {
                floor_height: read_i16(d, o, "sector")?,
                ceiling_height: read_i16(d, o + 2, "sector")?,
                floor_pic: decode_name(&read_name8(d, o + 4, "sector")?),
                ceiling_pic: decode_name(&read_name8(d, o + 12, "sector")?),
                light_level: read_i16(d, o + 20, "sector")?,
                special: read_i16(d, o + 22, "sector")?,
                tag: read_i16(d, o + 24, "sector")?,
            })
        })?;

        let reject = wad.lump_by_index(base + 9)?;
        let blockmap = parse_blockmap(&wad.lump_by_index(base + 10)?, linedefs.len())?;

        validate_map_indices(
            &linedefs,
            &sidedefs,
            &vertexes,
            &segs,
            &subsectors,
            &nodes,
            &sectors,
        )?;

        Ok(Self {
            name: map_name.to_ascii_uppercase(),
            things,
            linedefs,
            sidedefs,
            vertexes,
            segs,
            subsectors,
            nodes,
            sectors,
            reject,
            blockmap,
        })
    }
}

fn parse_records<T>(
    data: &[u8],
    stride: usize,
    lump_name: &str,
    mut parse_one: impl FnMut(&[u8], usize) -> Result<T, WadError>,
) -> Result<Vec<T>, WadError> {
    if !data.len().is_multiple_of(stride) {
        return Err(WadError::InvalidFormat(format!(
            "{lump_name} size {} is not a multiple of {stride}",
            data.len()
        )));
    }
    let count = data.len() / stride;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(parse_one(data, i * stride)?);
    }
    Ok(out)
}

fn parse_blockmap(data: &[u8], num_linedefs: usize) -> Result<RawBlockmap, WadError> {
    if data.len() < 8 {
        return Err(WadError::TruncatedLump("BLOCKMAP header"));
    }
    let origin_x = read_i16(data, 0, "BLOCKMAP")?;
    let origin_y = read_i16(data, 2, "BLOCKMAP")?;
    let raw_w = read_i16(data, 4, "BLOCKMAP")?;
    let raw_h = read_i16(data, 6, "BLOCKMAP")?;
    if raw_w < 0 || raw_h < 0 {
        return Err(WadError::InvalidFormat(
            "negative BLOCKMAP dimensions".into(),
        ));
    }
    let width = raw_w as usize;
    let height = raw_h as usize;
    let cell_count = width
        .checked_mul(height)
        .ok_or_else(|| WadError::InvalidFormat("BLOCKMAP dimension overflow".into()))?;
    let table_end = 8 + cell_count * 2;
    if table_end > data.len() {
        return Err(WadError::TruncatedLump("BLOCKMAP offset table"));
    }

    let mut cells = Vec::with_capacity(cell_count);
    for i in 0..cell_count {
        let word_ofs = read_u16(data, 8 + i * 2, "BLOCKMAP offset")? as usize;
        let mut pos = word_ofs * 2;
        if pos + 2 > data.len() {
            return Err(WadError::TruncatedLump("BLOCKMAP cell list"));
        }
        // Standard DOOM blocklists begin with a dummy 0x0000 sentinel before linedef indices.
        if read_u16(data, pos, "BLOCKMAP sentinel")? == 0 {
            pos += 2;
        }
        let mut list = Vec::new();
        loop {
            let line_idx = read_u16(data, pos, "BLOCKMAP entry")?;
            pos += 2;
            if line_idx == 0xFFFF {
                break;
            }
            if (line_idx as usize) >= num_linedefs {
                return Err(WadError::InvalidFormat(format!(
                    "BLOCKMAP linedef {line_idx} out of bounds ({num_linedefs})"
                )));
            }
            list.push(line_idx);
        }
        cells.push(list);
    }

    Ok(RawBlockmap {
        origin_x,
        origin_y,
        width,
        height,
        cells,
    })
}

fn validate_map_indices(
    linedefs: &[RawLinedef],
    sidedefs: &[RawSidedef],
    vertexes: &[RawVertex],
    segs: &[RawSeg],
    subsectors: &[RawSubsector],
    nodes: &[RawNode],
    sectors: &[RawSector],
) -> Result<(), WadError> {
    for (i, ld) in linedefs.iter().enumerate() {
        if ld.v1 as usize >= vertexes.len() || ld.v2 as usize >= vertexes.len() {
            return Err(WadError::InvalidFormat(format!(
                "linedef {i} vertex out of bounds"
            )));
        }
        for sd in [ld.right_sidedef, ld.left_sidedef] {
            if sd != NO_SIDEDEF && sd as usize >= sidedefs.len() {
                return Err(WadError::InvalidFormat(format!(
                    "linedef {i} sidedef {sd} out of bounds"
                )));
            }
        }
    }
    for (i, sd) in sidedefs.iter().enumerate() {
        if sd.sector as usize >= sectors.len() {
            return Err(WadError::InvalidFormat(format!(
                "sidedef {i} sector out of bounds"
            )));
        }
    }
    for (i, seg) in segs.iter().enumerate() {
        if seg.v1 as usize >= vertexes.len()
            || seg.v2 as usize >= vertexes.len()
            || seg.linedef as usize >= linedefs.len()
            || seg.side > 1
        {
            return Err(WadError::InvalidFormat(format!(
                "seg {i} index out of bounds"
            )));
        }
    }
    for (i, ss) in subsectors.iter().enumerate() {
        let end = ss.first_seg as usize + ss.num_segs as usize;
        if end > segs.len() {
            return Err(WadError::InvalidFormat(format!(
                "subsector {i} seg range out of bounds"
            )));
        }
    }
    for (i, node) in nodes.iter().enumerate() {
        for &child in &node.children {
            if (child & NF_SUBSECTOR) != 0 {
                let ss = (child & !NF_SUBSECTOR) as usize;
                if ss >= subsectors.len() {
                    return Err(WadError::InvalidFormat(format!(
                        "node {i} child subsector out of bounds"
                    )));
                }
            } else if child as usize >= nodes.len() {
                return Err(WadError::InvalidFormat(format!(
                    "node {i} child node out of bounds"
                )));
            }
        }
    }
    Ok(())
}

