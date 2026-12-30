use alloc::vec::Vec;
use crate::info::flags;
use crate::math::{aprox_distance, point_to_angle, Angle, BBox, Fixed};
use crate::render::RenderMap;
use crate::wad::NF_SUBSECTOR;

use super::mobj::MobjId;
use super::Level;


include!("map_parts/part1.rs");
include!("map_parts/part2.rs");
include!("map_parts/part3.rs");
