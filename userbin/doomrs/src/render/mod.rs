use alloc::vec::Vec;
pub mod bsp;
pub mod planes;
pub mod segs;
pub mod things;

use crate::math::{Angle, BBox, Fixed};
use crate::tables::{FINESINE, FINETANGENT, TANTOANGLE};
use crate::video::{Framebuffer, SCREEN_HEIGHT, SCREEN_WIDTH};
use crate::wad::{Colormap, FlatSet, MapLumps, SpriteSet, TextureSet, NF_SUBSECTOR, NO_SIDEDEF};

use bsp::ClipRange;
use planes::Visplane;
use segs::DrawSeg;
use things::VisSprite;

pub const FIELDOFVIEW: usize = 2048;
pub const LIGHT_LEVELS: usize = 16;
pub const LIGHT_SEG_SHIFT: i16 = 4;
pub const MAX_LIGHT_SCALE: usize = 48;
pub const LIGHT_SCALE_SHIFT: u32 = 12;
pub const MAX_LIGHT_Z: usize = 128;
pub const LIGHT_Z_SHIFT: u32 = 20;
const DIST_MAP: i32 = 2;

#[derive(Copy, Clone, Debug)]
pub struct Vertex {
    pub x: Fixed,
    pub y: Fixed,
}

#[derive(Clone, Debug)]
pub struct Sector {
    pub floor_height: Fixed,
    pub ceiling_height: Fixed,
    pub floor_pic: usize,
    pub ceiling_pic: usize,
    pub light_level: i16,
    pub special: i16,
    pub tag: i16,
    pub sound_traversed: u8,
    pub lines: Vec<usize>,
    /// Bounding box of all lines of the sector.
    pub bbox: BBox,
}

#[derive(Copy, Clone, Debug)]
pub struct Sidedef {
    pub x_offset: Fixed,
    pub y_offset: Fixed,
    pub top_texture: Option<usize>,
    pub bottom_texture: Option<usize>,
    pub mid_texture: Option<usize>,
    pub sector: usize,
}

#[derive(Copy, Clone, Debug)]
pub struct Linedef {
    pub v1: usize,
    pub v2: usize,
    pub dx: Fixed,
    pub dy: Fixed,
    pub flags: u16,
    pub special: i16,
    pub tag: i16,
    pub front_sidedef: Option<usize>,
    pub back_sidedef: Option<usize>,
    pub front_sector: Option<usize>,
    pub back_sector: Option<usize>,
    pub bbox: BBox,
    pub valid_count: usize,
}

#[derive(Copy, Clone, Debug)]
pub struct Seg {
    pub v1: usize,
    pub v2: usize,
    pub offset: Fixed,
    pub angle: Angle,
    pub sidedef: usize,
    pub linedef: usize,
    pub front_sector: usize,
    pub back_sector: Option<usize>,
}

#[derive(Copy, Clone, Debug)]
pub struct Subsector {
    pub sector: usize,
    pub num_segs: usize,
    pub first_seg: usize,
}

#[derive(Copy, Clone, Debug)]
pub struct Node {
    pub x: Fixed,
    pub y: Fixed,
    pub dx: Fixed,
    pub dy: Fixed,
    // [child][BOXTOP, BOXBOTTOM, BOXLEFT, BOXRIGHT]
    pub bbox: [[Fixed; 4]; 2],
    pub children: [u16; 2],
}

pub struct RenderMap {
    pub vertexes: Vec<Vertex>,
    pub sectors: Vec<Sector>,
    pub sidedefs: Vec<Sidedef>,
    pub linedefs: Vec<Linedef>,
    pub segs: Vec<Seg>,
    pub subsectors: Vec<Subsector>,
    pub nodes: Vec<Node>,
    pub sky_flat: Option<usize>,
    pub sky_texture: usize,
    pub texture_translation: Vec<usize>,
    pub flat_translation: Vec<usize>,
}

impl RenderMap {
    pub fn from_lumps(
        lumps: &MapLumps,
        textures: &TextureSet,
        flats: &FlatSet,
        episode: u8,
    ) -> Self {
        let vertexes: Vec<Vertex> = lumps
            .vertexes
            .iter()
            .map(|v| Vertex {
                x: Fixed::from_int(v.x as i32),
                y: Fixed::from_int(v.y as i32),
            })
            .collect();

        let mut sectors: Vec<Sector> = lumps
            .sectors
            .iter()
            .map(|s| Sector {
                floor_height: Fixed::from_int(s.floor_height as i32),
                ceiling_height: Fixed::from_int(s.ceiling_height as i32),
                floor_pic: flats.index_by_name(&s.floor_pic).unwrap_or(0),
                ceiling_pic: flats.index_by_name(&s.ceiling_pic).unwrap_or(0),
                light_level: s.light_level,
                special: s.special,
                tag: s.tag,
                sound_traversed: 0,
                lines: Vec::new(),
                bbox: BBox::empty(),
            })
            .collect();

        let sidedefs: Vec<Sidedef> = lumps
            .sidedefs
            .iter()
            .map(|sd| Sidedef {
                x_offset: Fixed::from_int(sd.x_offset as i32),
                y_offset: Fixed::from_int(sd.y_offset as i32),
                top_texture: textures.index_by_name(&sd.top_texture),
                bottom_texture: textures.index_by_name(&sd.bottom_texture),
                mid_texture: textures.index_by_name(&sd.mid_texture),
                sector: sd.sector as usize,
            })
            .collect();

        let mut linedefs = Vec::with_capacity(lumps.linedefs.len());
        for (line_idx, ld) in lumps.linedefs.iter().enumerate() {
            let v1 = ld.v1 as usize;
            let v2 = ld.v2 as usize;
            let p1 = vertexes[v1];
            let p2 = vertexes[v2];
            let front_sidedef =
                (ld.right_sidedef != NO_SIDEDEF).then_some(ld.right_sidedef as usize);
            let back_sidedef = (ld.left_sidedef != NO_SIDEDEF).then_some(ld.left_sidedef as usize);
            let front_sector = front_sidedef.map(|sd| sidedefs[sd].sector);
            let back_sector = back_sidedef.map(|sd| sidedefs[sd].sector);

            if let Some(sec) = front_sector {
                sectors[sec].lines.push(line_idx);
                sectors[sec].bbox.add_point(p1.x, p1.y);
                sectors[sec].bbox.add_point(p2.x, p2.y);
            }
            if let Some(sec) = back_sector {
                if Some(sec) != front_sector {
                    sectors[sec].lines.push(line_idx);
                    sectors[sec].bbox.add_point(p1.x, p1.y);
                    sectors[sec].bbox.add_point(p2.x, p2.y);
                }
            }

            linedefs.push(Linedef {
                v1,
                v2,
                dx: p2.x - p1.x,
                dy: p2.y - p1.y,
                flags: ld.flags,
                special: ld.special,
                tag: ld.tag,
                front_sidedef,
                back_sidedef,
                front_sector,
                back_sector,
                bbox: BBox::from_segment(p1.x, p1.y, p2.x, p2.y),
                valid_count: 0,
            });
        }

        let segs: Vec<Seg> = lumps
            .segs
            .iter()
            .map(|seg| {
                let ld = &linedefs[seg.linedef as usize];
                let (sidedef, front_sector, back_sector) = if seg.side == 0 {
                    (
                        ld.front_sidedef.unwrap_or(0),
                        ld.front_sector.unwrap_or(0),
                        ld.back_sector,
                    )
                } else {
                    (
                        ld.back_sidedef.unwrap_or(0),
                        ld.back_sector.unwrap_or(0),
                        ld.front_sector,
                    )
                };
                Seg {
                    v1: seg.v1 as usize,
                    v2: seg.v2 as usize,
                    offset: Fixed::from_int(seg.offset as i32),
                    angle: Angle((seg.angle as i32 as u32) << 16),
                    sidedef,
                    linedef: seg.linedef as usize,
                    front_sector,
                    back_sector,
                }
            })
            .collect();

        let subsectors: Vec<Subsector> = lumps
            .subsectors
            .iter()
            .map(|ss| {
                let first_seg = ss.first_seg as usize;
                let sector = segs.get(first_seg).map(|s| s.front_sector).unwrap_or(0);
                Subsector {
                    sector,
                    num_segs: ss.num_segs as usize,
                    first_seg,
                }
            })
            .collect();

        let nodes: Vec<Node> = lumps
            .nodes
            .iter()
            .map(|n| Node {
                x: Fixed::from_int(n.x as i32),
                y: Fixed::from_int(n.y as i32),
                dx: Fixed::from_int(n.dx as i32),
                dy: Fixed::from_int(n.dy as i32),
                bbox: [
                    n.bbox[0].map(|c| Fixed::from_int(c as i32)),
                    n.bbox[1].map(|c| Fixed::from_int(c as i32)),
                ],
                children: n.children,
            })
            .collect();

        let sky_flat = flats.index_by_name("F_SKY1");
        let sky_name = match episode {
            2 => "SKY2",
            3 => "SKY3",
            4 => "SKY4",
            _ => "SKY1",
        };
        let sky_texture = textures
            .index_by_name(sky_name)
            .or_else(|| textures.index_by_name("SKY1"))
            .unwrap_or(0);

        let texture_translation = (0..textures.textures.len()).collect();
        let flat_translation = (0..flats.flats.len()).collect();

        Self {
            vertexes,
            sectors,
            sidedefs,
            linedefs,
            segs,
            subsectors,
            nodes,
            sky_flat,
            sky_texture,
            texture_translation,
            flat_translation,
        }
    }

    pub fn point_in_subsector(&self, x: Fixed, y: Fixed) -> usize {
        if self.nodes.is_empty() {
            return 0;
        }
        let mut node_num = (self.nodes.len() - 1) as u16;
        loop {
            if (node_num & NF_SUBSECTOR) != 0 {
                return (node_num & !NF_SUBSECTOR) as usize;
            }
            let node = &self.nodes[node_num as usize];
            let side = point_on_node_side(x, y, node);
            node_num = node.children[side];
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct RenderSprite {
    pub x: Fixed,
    pub y: Fixed,
    pub z: Fixed,
    pub angle: Angle,
    pub sprite_name: [u8; 4],
    pub frame: usize,
    pub subsector: usize,
    pub fullbright: bool,
    pub fuzz: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct PlayerSprite {
    pub sprite_name: [u8; 4],
    pub frame: usize,
    pub sx: Fixed,
    pub sy: Fixed,
    pub fullbright: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct ViewParams {
    pub x: Fixed,
    pub y: Fixed,
    pub z: Fixed,
    pub angle: Angle,
    pub extra_light: i32,
    pub fixed_colormap: Option<usize>,
}

pub struct RenderAssets<'a> {
    pub textures: &'a TextureSet,
    pub flats: &'a FlatSet,
    pub sprites: &'a SpriteSet,
    pub colormaps: &'a Colormap,
}

pub struct Renderer {
    pub view_width: usize,
    pub view_height: usize,
    pub center_x: i32,
    pub center_y: i32,
    pub center_x_frac: Fixed,
    pub center_y_frac: Fixed,
    pub projection: Fixed,
    pub clip_angle: Angle,

    pub view_angle_to_x: [i32; 4096],
    pub x_to_view_angle: [Angle; SCREEN_WIDTH + 1],
    pub y_slope: [Fixed; SCREEN_HEIGHT],
    pub dist_scale: [Fixed; SCREEN_WIDTH],
    pub scale_light: [[usize; MAX_LIGHT_SCALE]; LIGHT_LEVELS],
    pub z_light: [[usize; MAX_LIGHT_Z]; LIGHT_LEVELS],

    pub(crate) solid_segs: Vec<ClipRange>,
    pub(crate) floor_clip: [i16; SCREEN_WIDTH],
    pub(crate) ceiling_clip: [i16; SCREEN_WIDTH],
    pub(crate) visplanes: Vec<Visplane>,
    pub(crate) draw_segs: Vec<DrawSeg>,
    pub(crate) vis_sprites: Vec<VisSprite>,
    pub(crate) subsector_sprites: Vec<Vec<usize>>,
    pub(crate) fuzz_pos: usize,
}

impl Renderer {
    pub fn new(view_height: usize) -> Self {
        let mut r = Self {
            view_width: SCREEN_WIDTH,
            view_height: view_height.clamp(32, SCREEN_HEIGHT),
            center_x: (SCREEN_WIDTH / 2) as i32,
            center_y: (view_height / 2) as i32,
            center_x_frac: Fixed::from_int((SCREEN_WIDTH / 2) as i32),
            center_y_frac: Fixed::from_int((view_height / 2) as i32),
            projection: Fixed::from_int((SCREEN_WIDTH / 2) as i32),
            clip_angle: Angle::ANG45,
            view_angle_to_x: [0; 4096],
            x_to_view_angle: [Angle::ZERO; SCREEN_WIDTH + 1],
            y_slope: [Fixed::ZERO; SCREEN_HEIGHT],
            dist_scale: [Fixed::ONE; SCREEN_WIDTH],
            scale_light: [[0; MAX_LIGHT_SCALE]; LIGHT_LEVELS],
            z_light: [[0; MAX_LIGHT_Z]; LIGHT_LEVELS],
            solid_segs: Vec::with_capacity(64),
            floor_clip: [0; SCREEN_WIDTH],
            ceiling_clip: [-1; SCREEN_WIDTH],
            visplanes: Vec::with_capacity(128),
            draw_segs: Vec::with_capacity(256),
            vis_sprites: Vec::with_capacity(128),
            subsector_sprites: Vec::new(),
            fuzz_pos: 0,
        };
        r.init_texture_mapping();
        r.init_light_tables();
        r.recompute_view_tables();
        r
    }

    pub fn set_view_height(&mut self, view_height: usize) {
        let vh = view_height.clamp(32, SCREEN_HEIGHT);
        if self.view_height != vh {
            self.view_height = vh;
            self.recompute_view_tables();
        }
    }

    fn init_texture_mapping(&mut self) {
        let focal_length =
            self.center_x_frac / Fixed(FINETANGENT[Angle::FINEANGLES / 4 + FIELDOFVIEW / 2]);
        let vw = self.view_width as i32;

        for (i, slot) in self.view_angle_to_x.iter_mut().enumerate() {
            let ft = FINETANGENT[i];
            let t = if ft > Fixed::FRACUNIT * 2 {
                -1
            } else if ft < -Fixed::FRACUNIT * 2 {
                vw + 1
            } else {
                let scaled = Fixed(ft) * focal_length;
                let x = (self.center_x_frac.raw() - scaled.raw() + Fixed::FRACUNIT - 1) >> 16;
                x.clamp(-1, vw + 1)
            };
            *slot = t;
        }

        for (x, slot) in self.x_to_view_angle.iter_mut().enumerate() {
            let mut i = 0;
            while i < 4095 && self.view_angle_to_x[i] > x as i32 {
                i += 1;
            }
            *slot = Angle(((i as u32) << Angle::ANGLETOFINESHIFT).wrapping_sub(Angle::ANG90.0));
        }

        for slot in &mut self.view_angle_to_x {
            if *slot == -1 {
                *slot = 0;
            } else if *slot == vw + 1 {
                *slot = vw;
            }
        }

        self.clip_angle = self.x_to_view_angle[0];

        for i in 0..self.view_width {
            let cos_adj = self.x_to_view_angle[i].cos().abs();
            self.dist_scale[i] = Fixed::ONE / cos_adj;
        }
    }

    fn init_light_tables(&mut self) {
        for (i, row) in self.z_light.iter_mut().enumerate() {
            let start_map = ((LIGHT_LEVELS as i32 - 1 - i as i32) * 2) * 32 / LIGHT_LEVELS as i32;
            for (j, slot) in row.iter_mut().enumerate() {
                let scale = Fixed::from_int(SCREEN_WIDTH as i32 / 2)
                    / Fixed::from_raw(((j as i32) + 1) << LIGHT_Z_SHIFT);
                let level =
                    (start_map - (scale.raw() >> LIGHT_SCALE_SHIFT) / DIST_MAP).clamp(0, 31);
                *slot = level as usize;
            }
        }
    }

    fn recompute_view_tables(&mut self) {
        self.center_x = (self.view_width / 2) as i32;
        self.center_y = (self.view_height / 2) as i32;
        self.center_x_frac = Fixed::from_int(self.center_x);
        self.center_y_frac = Fixed::from_int(self.center_y);
        self.projection = self.center_x_frac;

        for (i, slot) in self.y_slope.iter_mut().enumerate().take(self.view_height) {
            let dy = (((i as i32 - self.center_y) << 16) + Fixed::FRACUNIT / 2).abs();
            *slot = Fixed::from_int(self.view_width as i32 / 2) / Fixed::from_raw(dy);
        }

        for (i, row) in self.scale_light.iter_mut().enumerate() {
            let start_map = ((LIGHT_LEVELS as i32 - 1 - i as i32) * 2) * 32 / LIGHT_LEVELS as i32;
            for (j, slot) in row.iter_mut().enumerate() {
                let level = (start_map - (j as i32) / DIST_MAP).clamp(0, 31);
                *slot = level as usize;
            }
        }
    }

    pub fn render_view(
        &mut self,
        fb: &mut Framebuffer,
        map: &RenderMap,
        assets: &RenderAssets<'_>,
        view: &ViewParams,
        sprites: &[RenderSprite],
        psprites: &[PlayerSprite],
    ) {
        self.solid_segs.clear();
        self.solid_segs.push(ClipRange {
            first: -0x3FFF_FFFF,
            last: -1,
        });
        self.solid_segs.push(ClipRange {
            first: self.view_width as i32,
            last: 0x3FFF_FFFF,
        });

        self.floor_clip.fill(self.view_height as i16);
        self.ceiling_clip.fill(-1);
        self.visplanes.clear();
        self.draw_segs.clear();
        self.vis_sprites.clear();

        if self.subsector_sprites.len() < map.subsectors.len() {
            self.subsector_sprites
                .resize_with(map.subsectors.len(), Vec::new);
        }
        for bucket in self.subsector_sprites.iter_mut().take(map.subsectors.len()) {
            bucket.clear();
        }
        for (idx, spr) in sprites.iter().enumerate() {
            if let Some(bucket) = self.subsector_sprites.get_mut(spr.subsector) {
                bucket.push(idx);
            }
        }

        if !map.subsectors.is_empty() {
            if map.nodes.is_empty() {
                bsp::render_subsector(self, fb, map, assets, view, sprites, 0);
            } else {
                bsp::render_bsp_node(
                    self,
                    fb,
                    map,
                    assets,
                    view,
                    sprites,
                    (map.nodes.len() - 1) as u16,
                );
            }
        }

        planes::draw_planes(self, fb, map, assets, view);
        things::draw_masked(self, fb, map, assets, view, psprites);
    }

    pub(crate) fn scale_from_global_angle(
        &self,
        vis_angle: Angle,
        view_angle: Angle,
        rw_normal_angle: Angle,
        rw_distance: Fixed,
    ) -> Fixed {
        let angle_a = Angle::ANG90 + (vis_angle - view_angle);
        let angle_b = Angle::ANG90 + (vis_angle - rw_normal_angle);
        let sin_a = angle_a.sin();
        let sin_b = angle_b.sin();
        let num = self.projection * sin_b;
        let den = rw_distance * sin_a;

        if den.raw() > 0 && den.raw() > (num.raw() >> 16) {
            (num / den).clamp(Fixed::from_raw(256), Fixed::from_int(64))
        } else {
            Fixed::from_int(64)
        }
    }

    pub(crate) fn point_to_dist(&self, vx: Fixed, vy: Fixed, view: &ViewParams) -> Fixed {
        let mut dx = (vx - view.x).abs();
        let mut dy = (vy - view.y).abs();
        if dx == Fixed::ZERO && dy == Fixed::ZERO {
            return Fixed::ZERO;
        }
        if dy > dx {
            core::mem::swap(&mut dx, &mut dy);
        }
        let ratio_idx = ((dy / dx).raw() >> 5).clamp(0, 2048) as usize;
        let fine = ((TANTOANGLE[ratio_idx].wrapping_add(Angle::ANG90.0)) >> Angle::ANGLETOFINESHIFT)
            as usize;
        dx / Fixed(FINESINE[fine])
    }

    #[inline]
    pub(crate) fn light_band(&self, light_level: i16, extra_light: i32) -> usize {
        ((light_level >> LIGHT_SEG_SHIFT) as i32 + extra_light).clamp(0, LIGHT_LEVELS as i32 - 1)
            as usize
    }

    #[inline]
    pub(crate) fn colormap_slice<'a>(
        &self,
        assets: &'a RenderAssets<'_>,
        idx: usize,
    ) -> &'a [u8; 256] {
        let clamped = idx.min(assets.colormaps.maps.len().saturating_sub(1));
        &assets.colormaps.maps[clamped]
    }
}

#[inline]
pub fn point_on_node_side(x: Fixed, y: Fixed, node: &Node) -> usize {
    if node.dx == Fixed::ZERO {
        return usize::from(if x <= node.x {
            node.dy > Fixed::ZERO
        } else {
            node.dy < Fixed::ZERO
        });
    }
    if node.dy == Fixed::ZERO {
        return usize::from(if y <= node.y {
            node.dx < Fixed::ZERO
        } else {
            node.dx > Fixed::ZERO
        });
    }
    let dx = (x - node.x).raw() as i64;
    let dy = (y - node.y).raw() as i64;
    let left = (node.dy.raw() as i64) * dx;
    let right = dy * (node.dx.raw() as i64);
    usize::from(right >= left)
}

#[inline]
pub fn point_on_seg_side(x: Fixed, y: Fixed, map: &RenderMap, seg_idx: usize) -> usize {
    let seg = &map.segs[seg_idx];
    let v1 = map.vertexes[seg.v1];
    let v2 = map.vertexes[seg.v2];
    let sdx = v2.x - v1.x;
    let sdy = v2.y - v1.y;
    if sdx == Fixed::ZERO {
        return usize::from(if x <= v1.x {
            sdy > Fixed::ZERO
        } else {
            sdy < Fixed::ZERO
        });
    }
    if sdy == Fixed::ZERO {
        return usize::from(if y <= v1.y {
            sdx < Fixed::ZERO
        } else {
            sdx > Fixed::ZERO
        });
    }
    let left = (sdy.raw() as i64) * ((x - v1.x).raw() as i64);
    let right = ((y - v1.y).raw() as i64) * (sdx.raw() as i64);
    usize::from(right >= left)
}

