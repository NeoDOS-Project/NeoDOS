use alloc::vec::Vec;
use crate::audio::{SfxId, SoundBackend};
use crate::info::mt;
use crate::math::{Angle, Fixed, Rng};
use crate::render::RenderMap;
use crate::wad::{FlatSet, TextureSet};

use super::map::{self, ML_TWOSIDED};
use super::mobj::{self, MobjId, SpawnZ};
use super::Level;


include!("spec_parts/part1.rs");
include!("spec_parts/part2.rs");
include!("spec_parts/part3.rs");
include!("spec_parts/part4.rs");
