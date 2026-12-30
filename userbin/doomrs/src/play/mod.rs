use alloc::vec::Vec;
use alloc::vec;
use alloc::format;
use alloc::string::String;
pub mod enemy;
pub mod game;
pub mod map;
pub mod mobj;
pub mod player;
pub mod spec;

use crate::info::{flags, mobj_type_by_ed_num, mt, st, SPRITE_NAMES};
use crate::math::{Angle, Fixed, Rng};
use crate::render::{RenderMap, RenderSprite};
use crate::wad::{FlatSet, MapLumps, RawBlockmap, TextureSet, Wad, WadError};

use mobj::{MobjArena, MobjId, SpawnZ};
use spec::{PicAnim, SectorThinker, SwitchButton};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Skill {
    Baby = 0,
    Easy = 1,
    Medium = 2,
    Hard = 3,
    Nightmare = 4,
}

impl Skill {
    pub fn spawn_mask(self) -> u16 {
        match self {
            Self::Baby | Self::Easy => 1,
            Self::Medium => 2,
            Self::Hard | Self::Nightmare => 4,
        }
    }
}

pub struct Level {
    pub episode: u8,
    pub map_num: u8,
    pub map_name: String,
    pub map: RenderMap,
    pub blockmap: RawBlockmap,
    pub reject: Vec<u8>,
    pub mobjs: MobjArena,
    pub player_mobj: Option<MobjId>,
    pub valid_count: usize,
    pub level_time: u32,
    pub total_kills: i32,
    pub total_items: i32,
    pub total_secrets: i32,
    pub thinkers: Vec<SectorThinker>,
    pub active_sector_thinker: Vec<bool>,
    pub buttons: Vec<SwitchButton>,
    pub switch_pairs: Vec<(usize, usize)>,
    pub anims: Vec<PicAnim>,
    pub scroll_lines: Vec<usize>,
}

impl Level {
    pub fn load(
        wad: &Wad,
        textures: &TextureSet,
        flats: &FlatSet,
        episode: u8,
        map_num: u8,
        skill: Skill,
        rng: &mut Rng,
    ) -> Result<Self, WadError> {
        let ep_name = format!("E{episode}M{map_num}");
        let lumps = match MapLumps::load(wad, &ep_name) {
            Ok(l) => l,
            Err(WadError::MissingLump(_)) => {
                let d2_name = format!("MAP{map_num:02}");
                MapLumps::load(wad, &d2_name)?
            }
            Err(e) => return Err(e),
        };

        let render_map = RenderMap::from_lumps(&lumps, textures, flats, episode);
        let num_sectors = render_map.sectors.len();
        let switch_pairs = spec::init_switch_pairs(textures);
        let anims = spec::init_pic_anims(textures, flats);

        let mut level = Self {
            episode,
            map_num,
            map_name: lumps.name.clone(),
            map: render_map,
            blockmap: lumps.blockmap.clone(),
            reject: lumps.reject.clone(),
            mobjs: MobjArena::new(),
            player_mobj: None,
            valid_count: 1,
            level_time: 0,
            total_kills: 0,
            total_items: 0,
            total_secrets: 0,
            thinkers: Vec::new(),
            active_sector_thinker: vec![false; num_sectors],
            buttons: Vec::new(),
            switch_pairs,
            anims,
            scroll_lines: Vec::new(),
        };

        let skill_bit = skill.spawn_mask();
        let mut p1_spawn: Option<(Fixed, Fixed, Angle)> = None;

        for thing in &lumps.things {
            // Skip multiplayer-only things (bit 4 == 16).
            if (thing.options & 16) != 0 {
                continue;
            }
            let x = Fixed::from_int(thing.x as i32);
            let y = Fixed::from_int(thing.y as i32);
            let ang_steps = (thing.angle as i32 / 45).rem_euclid(8) as u32;
            let angle = Angle(ang_steps.wrapping_mul(Angle::ANG45.0));

            if thing.kind == 1 {
                p1_spawn = Some((x, y, angle));
                continue;
            }
            if (2..=4).contains(&thing.kind) || thing.kind == 11 {
                continue;
            }
            if (thing.options & skill_bit) == 0 {
                continue;
            }
            let Some(kind) = mobj_type_by_ed_num(thing.kind as i32) else {
                continue;
            };
            let z_mode = if (crate::info::MOBJ_INFO[kind].flags & flags::MF_SPAWNCEILING) != 0 {
                SpawnZ::OnCeiling
            } else {
                SpawnZ::OnFloor
            };
            let id = mobj::spawn_mobj(&mut level, x, y, z_mode, kind, angle, rng);
            if let Some(mo) = level.mobjs.get_mut(id) {
                if (thing.options & 8) != 0 {
                    mo.flags |= flags::MF_AMBUSH;
                }
                if (mo.flags & flags::MF_COUNTKILL) != 0 {
                    level.total_kills += 1;
                }
                if (mo.flags & flags::MF_COUNTITEM) != 0 {
                    level.total_items += 1;
                }
            }
        }

        let (px, py, pang) = p1_spawn.unwrap_or((Fixed::ZERO, Fixed::ZERO, Angle::ZERO));
        let player_id = mobj::spawn_mobj(
            &mut level,
            px,
            py,
            SpawnZ::OnFloor,
            mt::MT_PLAYER,
            pang,
            rng,
        );
        if let Some(pm) = level.mobjs.get_mut(player_id) {
            pm.is_player = true;
        }
        level.player_mobj = Some(player_id);

        spec::spawn_sector_specials(&mut level, rng);
        Ok(level)
    }

    pub fn collect_render_sprites(&self) -> Vec<RenderSprite> {
        let mut out = Vec::with_capacity(self.mobjs.len());
        for (id, mo) in self.mobjs.iter() {
            if Some(id) == self.player_mobj || mo.state == st::S_NULL {
                continue;
            }
            let Some(&sprite_name) = SPRITE_NAMES.get(mo.sprite) else {
                continue;
            };
            out.push(RenderSprite {
                x: mo.x,
                y: mo.y,
                z: mo.z,
                angle: mo.angle,
                sprite_name,
                frame: (mo.frame & flags::FF_FRAMEMASK) as usize,
                subsector: mo.subsector,
                fullbright: (mo.frame & flags::FF_FULLBRIGHT) != 0,
                fuzz: (mo.flags & flags::MF_SHADOW) != 0,
            });
        }
        out
    }
}

