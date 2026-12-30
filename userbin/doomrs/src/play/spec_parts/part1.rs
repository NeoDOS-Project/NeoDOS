pub const VDOOR_SPEED: Fixed = Fixed::from_int(2);
pub const VDOOR_WAIT: i32 = 150;
pub const PLAT_SPEED: Fixed = Fixed::ONE;
pub const PLAT_WAIT: i32 = 3;
pub const FLOOR_SPEED: Fixed = Fixed::ONE;
pub const CEIL_SPEED: Fixed = Fixed::ONE;
const BUTTON_TIME: i32 = 35;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DoorKind {
    Normal,
    Close30ThenOpen,
    Close,
    Open,
    RaiseIn5Mins,
    BlazeRaise,
    BlazeOpen,
    BlazeClose,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PlatKind {
    DownWaitUpStay,
    BlazeDWUS,
    PerpetualRaise,
    RaiseAndChange,
    RaiseToNearestAndChange,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PlatStatus {
    Up,
    Down,
    Waiting,
    InStasis,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FloorKind {
    LowerToLowest,
    LowerToHighest,
    TurboLower,
    RaiseToLowestCeiling,
    RaiseToNearest,
    Raise24,
    Raise24AndChange,
    RaiseByTexture,
    RaiseCrush,
    Raise512,
    RaiseTurbo,
    LowerAndChange,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CeilingKind {
    LowerToFloor,
    RaiseToHighest,
    LowerAndCrush,
    CrushAndRaise,
    FastCrushAndRaise,
    SilentCrushAndRaise,
}

#[derive(Clone, Debug)]
pub enum SectorThinker {
    Door {
        sector: usize,
        kind: DoorKind,
        top_height: Fixed,
        speed: Fixed,
        direction: i32,
        top_wait: i32,
        top_countdown: i32,
    },
    Plat {
        sector: usize,
        tag: i16,
        kind: PlatKind,
        speed: Fixed,
        low: Fixed,
        high: Fixed,
        wait: i32,
        count: i32,
        status: PlatStatus,
        old_status: PlatStatus,
        crush: bool,
    },
    Floor {
        sector: usize,
        kind: FloorKind,
        crush: bool,
        direction: i32,
        new_special: i16,
        texture: usize,
        dest_height: Fixed,
        speed: Fixed,
    },
    Ceiling {
        sector: usize,
        tag: i16,
        kind: CeilingKind,
        bottom_height: Fixed,
        top_height: Fixed,
        speed: Fixed,
        crush: bool,
        direction: i32,
        old_direction: i32,
        silent: bool,
    },
    LightFlash {
        sector: usize,
        count: i32,
        max_light: i16,
        min_light: i16,
        max_time: i32,
        min_time: i32,
    },
    Strobe {
        sector: usize,
        count: i32,
        min_light: i16,
        max_light: i16,
        dark_time: i32,
        bright_time: i32,
    },
    Glow {
        sector: usize,
        min_light: i16,
        max_light: i16,
        direction: i16,
    },
    FireFlicker {
        sector: usize,
        count: i32,
        max_light: i16,
        min_light: i16,
    },
}

impl SectorThinker {
    pub fn sector_index(&self) -> usize {
        match *self {
            Self::Door { sector, .. }
            | Self::Plat { sector, .. }
            | Self::Floor { sector, .. }
            | Self::Ceiling { sector, .. }
            | Self::LightFlash { sector, .. }
            | Self::Strobe { sector, .. }
            | Self::Glow { sector, .. }
            | Self::FireFlicker { sector, .. } => sector,
        }
    }

    pub fn is_moving_data(&self) -> bool {
        matches!(
            self,
            Self::Door { .. } | Self::Plat { .. } | Self::Floor { .. } | Self::Ceiling { .. }
        )
    }
}

#[derive(Copy, Clone, Debug)]
pub enum SwitchWhere {
    Top,
    Middle,
    Bottom,
}

#[derive(Copy, Clone, Debug)]
pub struct SwitchButton {
    pub line_idx: usize,
    pub where_pos: SwitchWhere,
    pub orig_tex: usize,
    pub timer: i32,
}

#[derive(Copy, Clone, Debug)]
pub struct PicAnim {
    pub is_texture: bool,
    pub base_pic: usize,
    pub num_pics: usize,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct KeyCards {
    pub blue_card: bool,
    pub yellow_card: bool,
    pub red_card: bool,
    pub blue_skull: bool,
    pub yellow_skull: bool,
    pub red_skull: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SpecialEffect {
    None,
    Message(&'static str),
    ExitNormal,
    ExitSecret,
    Teleported,
}

const SWITCH_NAMES: [(&str, &str); 40] = [
    ("SW1BRCOM", "SW2BRCOM"),
    ("SW1BRN1", "SW2BRN1"),
    ("SW1BRN2", "SW2BRN2"),
    ("SW1BRNGN", "SW2BRNGN"),
    ("SW1BROWN", "SW2BROWN"),
    ("SW1COMM", "SW2COMM"),
    ("SW1COMP", "SW2COMP"),
    ("SW1DIRT", "SW2DIRT"),
    ("SW1EXIT", "SW2EXIT"),
    ("SW1GRAY", "SW2GRAY"),
    ("SW1GRAY1", "SW2GRAY1"),
    ("SW1METAL", "SW2METAL"),
    ("SW1PIPE", "SW2PIPE"),
    ("SW1SLAD", "SW2SLAD"),
    ("SW1STARG", "SW2STARG"),
    ("SW1STON1", "SW2STON1"),
    ("SW1STON2", "SW2STON2"),
    ("SW1STONE", "SW2STONE"),
    ("SW1STRTN", "SW2STRTN"),
    ("SW1BLUE", "SW2BLUE"),
    ("SW1CMT", "SW2CMT"),
    ("SW1GARG", "SW2GARG"),
    ("SW1GSTON", "SW2GSTON"),
    ("SW1HOT", "SW2HOT"),
    ("SW1LION", "SW2LION"),
    ("SW1SATYR", "SW2SATYR"),
    ("SW1SKIN", "SW2SKIN"),
    ("SW1VINE", "SW2VINE"),
    ("SW1WOOD", "SW2WOOD"),
    ("SW1PANEL", "SW2PANEL"),
    ("SW1ROCK", "SW2ROCK"),
    ("SW1MET2", "SW2MET2"),
    ("SW1WDMET", "SW2WDMET"),
    ("SW1BRIK", "SW2BRIK"),
    ("SW1MOD1", "SW2MOD1"),
    ("SW1ZIM", "SW2ZIM"),
    ("SW1STON6", "SW2STON6"),
    ("SW1TEK", "SW2TEK"),
    ("SW1MARB", "SW2MARB"),
    ("SW1SKULL", "SW2SKULL"),
];

pub fn init_switch_pairs(textures: &TextureSet) -> Vec<(usize, usize)> {
    SWITCH_NAMES
        .iter()
        .filter_map(|&(a, b)| {
            let ia = textures.index_by_name(a)?;
            let ib = textures.index_by_name(b)?;
            Some((ia, ib))
        })
        .collect()
}

const ANIM_DEFS: [(bool, &str, &str); 22] = [
    (false, "NUKAGE3", "NUKAGE1"),
    (false, "FWATER4", "FWATER1"),
    (false, "SWATER4", "SWATER1"),
    (false, "LAVA4", "LAVA1"),
    (false, "BLOOD3", "BLOOD1"),
    (false, "RROCK08", "RROCK05"),
    (false, "SLIME04", "SLIME01"),
    (false, "SLIME08", "SLIME05"),
    (false, "SLIME12", "SLIME09"),
    (true, "BLODGR4", "BLODGR1"),
    (true, "SLADRIP3", "SLADRIP1"),
    (true, "BLODRIP4", "BLODRIP1"),
    (true, "FIREWALL", "FIREWALA"),
    (true, "GSTFONT3", "GSTFONT1"),
    (true, "FIRELAVA", "FIRELAV3"),
    (true, "FIREMAG3", "FIREMAG1"),
    (true, "FIREBLU2", "FIREBLU1"),
    (true, "ROCKRED3", "ROCKRED1"),
    (true, "BFALL4", "BFALL1"),
    (true, "SFALL4", "SFALL1"),
    (true, "WFALL4", "WFALL1"),
    (true, "DBRAIN4", "DBRAIN1"),
];

pub fn init_pic_anims(textures: &TextureSet, flats: &FlatSet) -> Vec<PicAnim> {
    let mut anims = Vec::new();
    for &(is_tex, end_name, start_name) in &ANIM_DEFS {
        let pair = if is_tex {
            textures
                .index_by_name(start_name)
                .zip(textures.index_by_name(end_name))
        } else {
            flats
                .index_by_name(start_name)
                .zip(flats.index_by_name(end_name))
        };
        if let Some((start, end)) = pair {
            if end > start {
                anims.push(PicAnim {
                    is_texture: is_tex,
                    base_pic: start,
                    num_pics: end - start + 1,
                });
            }
        }
    }
    anims
}

pub fn spawn_sector_specials(level: &mut Level, rng: &mut Rng) {
    let num_sectors = level.map.sectors.len();
    for sec in 0..num_sectors {
        let special = level.map.sectors[sec].special;
        if special == 0 {
            continue;
        }
        let max_light = level.map.sectors[sec].light_level;
        let min_light = find_min_surrounding_light(&level.map, sec, max_light);

        match special {
            1 => {
                level.thinkers.push(SectorThinker::LightFlash {
                    sector: sec,
                    count: (rng.p_random() as i32 & 64) + 1,
                    max_light,
                    min_light,
                    max_time: 64,
                    min_time: 7,
                });
            }
            2 => spawn_strobe(level, sec, max_light, min_light, 15, false, rng),
            3 => spawn_strobe(level, sec, max_light, min_light, 35, false, rng),
            4 => {
                spawn_strobe(level, sec, max_light, min_light, 15, false, rng);
                level.map.sectors[sec].special = 4;
            }
            8 => {
                level.thinkers.push(SectorThinker::Glow {
                    sector: sec,
                    min_light,
                    max_light,
                    direction: -1,
                });
            }
            9 => level.total_secrets += 1,
            10 => {
                level.thinkers.push(SectorThinker::Door {
                    sector: sec,
                    kind: DoorKind::Close30ThenOpen,
                    top_height: Fixed::ZERO,
                    speed: VDOOR_SPEED,
                    direction: 0,
                    top_wait: VDOOR_WAIT,
                    top_countdown: 30 * 35,
                });
            }
            12 => spawn_strobe(level, sec, max_light, min_light, 35, true, rng),
            13 => spawn_strobe(level, sec, max_light, min_light, 15, true, rng),
            14 => {
                let top_height =
                    find_lowest_ceiling_surrounding(&level.map, sec) - Fixed::from_int(4);
                level.thinkers.push(SectorThinker::Door {
                    sector: sec,
                    kind: DoorKind::RaiseIn5Mins,
                    top_height,
                    speed: VDOOR_SPEED,
                    direction: 2,
                    top_wait: VDOOR_WAIT,
                    top_countdown: 5 * 60 * 35,
                });
            }
            17 => {
                level.thinkers.push(SectorThinker::FireFlicker {
                    sector: sec,
                    count: 4,
                    max_light,
                    min_light: min_light + 16,
                });
            }
            _ => {}
        }
    }

    for (line_idx, ld) in level.map.linedefs.iter().enumerate() {
        if ld.special == 48 {
            level.scroll_lines.push(line_idx);
        }
    }
}

fn spawn_strobe(
    level: &mut Level,
    sector: usize,
    max_light: i16,
    mut min_light: i16,
    dark_time: i32,
    in_sync: bool,
    rng: &mut Rng,
) {
    if min_light == max_light {
        min_light = 0;
    }
    let count = if in_sync {
        1
    } else {
        (rng.p_random() as i32 & 7) + 1
    };
    level.thinkers.push(SectorThinker::Strobe {
        sector,
        count,
        min_light,
        max_light,
        dark_time,
        bright_time: 5,
    });
}

fn adjacent_sectors(map: &RenderMap, sec: usize) -> impl Iterator<Item = usize> + '_ {
    map.sectors[sec].lines.iter().filter_map(move |&line_idx| {
        let ld = &map.linedefs[line_idx];
        if (ld.flags & ML_TWOSIDED) == 0 {
            return None;
        }
        let s0 = ld.front_sector?;
        let s1 = ld.back_sector?;
        if s0 == sec {
            Some(s1)
        } else {
            Some(s0)
        }
    })
}

fn find_lowest_floor_surrounding(map: &RenderMap, sec: usize) -> Fixed {
    let mut floor = map.sectors[sec].floor_height;
    for other in adjacent_sectors(map, sec) {
        if map.sectors[other].floor_height < floor {
            floor = map.sectors[other].floor_height;
        }
    }
    floor
}

fn find_highest_floor_surrounding(map: &RenderMap, sec: usize) -> Fixed {
    let mut floor = Fixed::from_int(-500);
    for other in adjacent_sectors(map, sec) {
        if map.sectors[other].floor_height > floor {
            floor = map.sectors[other].floor_height;
        }
    }
    floor
}

fn find_next_highest_floor(map: &RenderMap, sec: usize, current_height: Fixed) -> Fixed {
    let mut best: Option<Fixed> = None;
    for other in adjacent_sectors(map, sec) {
        let h = map.sectors[other].floor_height;
        if h > current_height && best.is_none_or(|b| h < b) {
            best = Some(h);
        }
    }
    best.unwrap_or(current_height)
}

fn find_lowest_ceiling_surrounding(map: &RenderMap, sec: usize) -> Fixed {
    let mut height = Fixed::MAX;
    for other in adjacent_sectors(map, sec) {
        if map.sectors[other].ceiling_height < height {
            height = map.sectors[other].ceiling_height;
        }
    }
    height
}

fn find_highest_ceiling_surrounding(map: &RenderMap, sec: usize) -> Fixed {
    let mut height = Fixed::ZERO;
    for other in adjacent_sectors(map, sec) {
        if map.sectors[other].ceiling_height > height {
            height = map.sectors[other].ceiling_height;
        }
    }
    height
}

fn find_min_surrounding_light(map: &RenderMap, sec: usize, max: i16) -> i16 {
    let mut min = max;
    for other in adjacent_sectors(map, sec) {
        if map.sectors[other].light_level < min {
            min = map.sectors[other].light_level;
        }
    }
    min
}

fn sectors_by_tag(map: &RenderMap, tag: i16) -> Vec<usize> {
    map.sectors
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s.tag == tag).then_some(i))
        .collect()
}

fn switch_partner(pairs: &[(usize, usize)], tex: usize) -> Option<usize> {
    for &(a, b) in pairs {
        if tex == a {
            return Some(b);
        }
        if tex == b {
            return Some(a);
        }
    }
    None
}

fn change_switch_texture(
    level: &mut Level,
    line_idx: usize,
    use_again: bool,
    sound: &mut dyn SoundBackend,
) {
    let special = level.map.linedefs[line_idx].special;
    if !use_again {
        level.map.linedefs[line_idx].special = 0;
    }
    let Some(sd_idx) = level.map.linedefs[line_idx].front_sidedef else {
        return;
    };
    let sfx = if special == 11 {
        SfxId::SwitchOff
    } else {
        SfxId::SwitchOn
    };

    let sd = level.map.sidedefs[sd_idx];
    let slots = [
        (SwitchWhere::Top, sd.top_texture),
        (SwitchWhere::Middle, sd.mid_texture),
        (SwitchWhere::Bottom, sd.bottom_texture),
    ];

    for (where_pos, maybe_tex) in slots {
        let Some(orig_tex) = maybe_tex else {
            continue;
        };
        let Some(partner) = switch_partner(&level.switch_pairs, orig_tex) else {
            continue;
        };
        sound.play_sfx(sfx, 127, 128);
        let sd_mut = &mut level.map.sidedefs[sd_idx];
        match where_pos {
            SwitchWhere::Top => sd_mut.top_texture = Some(partner),
            SwitchWhere::Middle => sd_mut.mid_texture = Some(partner),
            SwitchWhere::Bottom => sd_mut.bottom_texture = Some(partner),
        }
        if use_again {
            level.buttons.push(SwitchButton {
                line_idx,
                where_pos,
                orig_tex,
                timer: BUTTON_TIME,
            });
        }
        return;
    }
}
