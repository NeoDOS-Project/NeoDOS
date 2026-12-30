use alloc::vec::Vec;
use crate::audio::{SfxId, SoundBackend};
use crate::info::{
    flags, mt, spr, st, Action, AmmoType, WeaponType, SPRITE_NAMES, STATES, WEAPON_INFO,
};
use crate::math::{point_to_angle, Angle, Fixed, Rng};
use crate::render::PlayerSprite;
use crate::video::InputState;

use super::enemy;
use super::map::{self, UseAttempt};
use super::mobj::{self, MobjId, VIEW_HEIGHT};
use super::spec::{self, KeyCards, SpecialEffect};
use super::{Level, Skill};


include!("player_parts/part1.rs");
include!("player_parts/part2.rs");
include!("player_parts/part3.rs");
