use alloc::vec::Vec;
use alloc::format;
use alloc::boxed::Box;
use crate::audio::{SfxId, SoundBackend};
use crate::info::{AmmoType, WeaponType, WEAPON_INFO};
use crate::math::{Fixed, Rng};
use crate::render::{RenderAssets, Renderer, ViewParams};
use crate::video::{Framebuffer, InputState, ScreenWipe, SCREEN_WIDTH};
use crate::wad::{Colormap, FlatSet, PaletteSet, Patch, SpriteSet, TextureSet, Wad, WadError};

use super::enemy;
use super::player::{Player, TicCmd};
use super::spec::SpecialEffect;
use super::{Level, Skill};


include!("game_parts/part1.rs");
include!("game_parts/part2.rs");
