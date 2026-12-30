use crate::audio::{SfxId, SoundBackend};
use crate::info::{flags, mt, st, Action, MOBJ_INFO, STATES};
use crate::math::{aprox_distance, point_to_angle, Angle, Fixed, Rng};

use super::map;
use super::mobj::{self, MobjId, SpawnZ};
use super::player::{self, Player, TicCmd, PW_INVULNERABILITY};
use super::spec::{self, KeyCards, SpecialEffect};
use super::{Level, Skill};


include!("enemy_parts/part1.rs");
include!("enemy_parts/part2.rs");
