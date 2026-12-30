use alloc::vec::Vec;
use alloc::vec;
use crate::math::{Angle, Fixed};
use crate::tables::FINETANGENT;
use crate::video::{Framebuffer, SCREEN_WIDTH};

use super::{
    planes, RenderAssets, RenderMap, Renderer, ViewParams, LIGHT_SCALE_SHIFT, MAX_LIGHT_SCALE,
};

const HEIGHT_BITS: i64 = 12;
const HEIGHT_UNIT: i64 = 1 << HEIGHT_BITS;
const ML_DONTPEGTOP: u16 = 8;
const ML_DONTPEGBOTTOM: u16 = 16;
const ML_MAPPED: u16 = 256;

#[derive(Clone, Debug)]
pub(crate) enum SpriteClip {
    None,
    Closed,
    Slice(Vec<i16>),
}

#[derive(Clone, Debug)]
pub(crate) struct MaskedSegData {
    pub tex_idx: usize,
    pub cols: Vec<i16>,
}

#[derive(Clone, Debug)]
pub(crate) struct DrawSeg {
    pub seg_idx: usize,
    pub x1: i32,
    pub x2: i32,
    pub scale1: Fixed,
    pub scale2: Fixed,
    pub scale_step: Fixed,
    pub sil_top: bool,
    pub sil_bot: bool,
    pub b_sil_height: Fixed,
    pub t_sil_height: Fixed,
    pub top_clip: SpriteClip,
    pub bot_clip: SpriteClip,
    pub masked: Option<MaskedSegData>,
}

impl DrawSeg {
    #[inline]
    pub fn clip_top_at(&self, x: i32, view_height: i16) -> Option<i16> {
        match &self.top_clip {
            SpriteClip::None => None,
            SpriteClip::Closed => Some(view_height),
            SpriteClip::Slice(v) => Some(v[(x - self.x1) as usize]),
        }
    }

    #[inline]
    pub fn clip_bot_at(&self, x: i32) -> Option<i16> {
        match &self.bot_clip {
            SpriteClip::None => None,
            SpriteClip::Closed => Some(-1),
            SpriteClip::Slice(v) => Some(v[(x - self.x1) as usize]),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_wall_range(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    seg_idx: usize,
    rw_angle1: Angle,
    start: i32,
    stop: i32,
    mut floor_plane: Option<usize>,
    mut ceiling_plane: Option<usize>,
) {
    if start > stop || start < 0 || stop >= r.view_width as i32 {
        return;
    }

    let seg = map.segs[seg_idx];
    let sidedef = map.sidedefs[seg.sidedef];
    let linedef = map.linedefs[seg.linedef];
    let front = &map.sectors[seg.front_sector];
    let back = seg.back_sector.map(|idx| &map.sectors[idx]);

    let rw_normal_angle = seg.angle + Angle::ANG90;
    let offset_mag = ((rw_normal_angle - rw_angle1).0 as i32)
        .unsigned_abs()
        .min(Angle::ANG90.0);
    let dist_angle = Angle(Angle::ANG90.0 - offset_mag);
    let v1 = map.vertexes[seg.v1];
    let v2 = map.vertexes[seg.v2];
    let hyp = r.point_to_dist(v1.x, v1.y, view);
    let rw_distance = hyp * dist_angle.sin();

    let scale1 = r.scale_from_global_angle(
        view.angle + r.x_to_view_angle[start as usize],
        view.angle,
        rw_normal_angle,
        rw_distance,
    );
    let (scale2, scale_step) = if stop > start {
        let s2 = r.scale_from_global_angle(
            view.angle + r.x_to_view_angle[stop as usize],
            view.angle,
            rw_normal_angle,
            rw_distance,
        );
        (
            s2,
            Fixed::from_raw((s2.raw() - scale1.raw()) / (stop - start)),
        )
    } else {
        (scale1, Fixed::ZERO)
    };

    let mut world_top = front.ceiling_height - view.z;
    let world_bottom = front.floor_height - view.z;

    let mut mid_tex: Option<usize> = None;
    let mut top_tex: Option<usize> = None;
    let mut bot_tex: Option<usize> = None;
    let mut masked_tex_idx: Option<usize> = None;

    let mut rw_mid_tex_mid = Fixed::ZERO;
    let mut rw_top_tex_mid = Fixed::ZERO;
    let mut rw_bot_tex_mid = Fixed::ZERO;
    let mut world_high = Fixed::ZERO;
    let mut world_low = Fixed::ZERO;

    let mut mark_floor: bool;
    let mut mark_ceiling: bool;

    let mut sil_top = false;
    let mut sil_bot = false;
    let mut t_sil_height = Fixed::ZERO;
    let mut b_sil_height = Fixed::ZERO;
    let mut top_clip = SpriteClip::None;
    let mut bot_clip = SpriteClip::None;

    let tex_height_fixed = |tex_idx: usize| -> Fixed {
        assets
            .textures
            .get(tex_idx)
            .map(|t| Fixed::from_int(t.height as i32))
            .unwrap_or(Fixed::from_int(128))
    };

    let translate_tex = |raw_idx: usize| -> usize {
        map.texture_translation
            .get(raw_idx)
            .copied()
            .unwrap_or(raw_idx)
    };

    if let Some(back) = back {
        if front.floor_height > back.floor_height {
            sil_bot = true;
            b_sil_height = front.floor_height;
        } else if back.floor_height > view.z {
            sil_bot = true;
            b_sil_height = Fixed::MAX;
        }

        if front.ceiling_height < back.ceiling_height {
            sil_top = true;
            t_sil_height = front.ceiling_height;
        } else if back.ceiling_height < view.z {
            sil_top = true;
            t_sil_height = Fixed::MIN;
        }

        if back.ceiling_height <= front.floor_height {
            bot_clip = SpriteClip::Closed;
            b_sil_height = Fixed::MAX;
            sil_bot = true;
        }
        if back.floor_height >= front.ceiling_height {
            top_clip = SpriteClip::Closed;
            t_sil_height = Fixed::MIN;
            sil_top = true;
        }

        world_high = back.ceiling_height - view.z;
        world_low = back.floor_height - view.z;

        // Outdoor sky ceilings omit the upper wall so adjacent sky sectors stay seamless.
        if Some(front.ceiling_pic) == map.sky_flat && Some(back.ceiling_pic) == map.sky_flat {
            world_top = world_high;
        }

        mark_floor = world_low != world_bottom
            || back.floor_pic != front.floor_pic
            || back.light_level != front.light_level;

        mark_ceiling = world_high != world_top
            || back.ceiling_pic != front.ceiling_pic
            || back.light_level != front.light_level;

        if back.ceiling_height <= front.floor_height || back.floor_height >= front.ceiling_height {
            mark_floor = true;
            mark_ceiling = true;
        }

        if world_high < world_top {
            if let Some(raw_top) = sidedef.top_texture {
                let tid = translate_tex(raw_top);
                top_tex = Some(tid);
                rw_top_tex_mid = if (linedef.flags & ML_DONTPEGTOP) != 0 {
                    world_top
                } else {
                    back.ceiling_height + tex_height_fixed(raw_top) - view.z
                } + sidedef.y_offset;
            }
        }

        if world_low > world_bottom {
            if let Some(raw_bot) = sidedef.bottom_texture {
                let tid = translate_tex(raw_bot);
                bot_tex = Some(tid);
                rw_bot_tex_mid = if (linedef.flags & ML_DONTPEGBOTTOM) != 0 {
                    world_top
                } else {
                    world_low
                } + sidedef.y_offset;
            }
        }

        if let Some(raw_mid) = sidedef.mid_texture {
            masked_tex_idx = Some(translate_tex(raw_mid));
        }
    } else {
        mark_floor = true;
        mark_ceiling = true;
        if let Some(raw_mid) = sidedef.mid_texture {
            let tid = translate_tex(raw_mid);
            mid_tex = Some(tid);
            rw_mid_tex_mid = if (linedef.flags & ML_DONTPEGBOTTOM) != 0 {
                front.floor_height + tex_height_fixed(raw_mid) - view.z
            } else {
                world_top
            } + sidedef.y_offset;
        }
        sil_top = true;
        sil_bot = true;
        t_sil_height = Fixed::MIN;
        b_sil_height = Fixed::MAX;
        top_clip = SpriteClip::Closed;
        bot_clip = SpriteClip::Closed;
    }

    let seg_textured =
        mid_tex.is_some() || top_tex.is_some() || bot_tex.is_some() || masked_tex_idx.is_some();

    let mut rw_offset = Fixed::ZERO;
    let mut rw_center_angle = Angle::ZERO;
    let mut wall_light_band = 0usize;

    if seg_textured {
        let mut off_ang = rw_normal_angle - rw_angle1;
        if off_ang > Angle::ANG180 {
            off_ang = -off_ang;
        }
        if off_ang > Angle::ANG90 {
            off_ang = Angle::ANG90;
        }
        let sine_val = off_ang.sin();
        rw_offset = hyp * sine_val;
        if rw_normal_angle - rw_angle1 < Angle::ANG180 {
            rw_offset = -rw_offset;
        }
        rw_offset += sidedef.x_offset + seg.offset;
        // FINETANGENT already shifts by +90 deg in the lookup below; don't add ANG90 twice.
        rw_center_angle = view.angle - rw_normal_angle;

        let mut light_num = (front.light_level >> super::LIGHT_SEG_SHIFT) as i32 + view.extra_light;
        if v1.y == v2.y {
            light_num -= 1;
        } else if v1.x == v2.x {
            light_num += 1;
        }
        wall_light_band = light_num.clamp(0, super::LIGHT_LEVELS as i32 - 1) as usize;
    }

    if front.floor_height >= view.z {
        mark_floor = false;
    }
    if front.ceiling_height <= view.z && Some(front.ceiling_pic) != map.sky_flat {
        mark_ceiling = false;
    }

    let w_top = (world_top.raw() as i64) >> 4;
    let w_bot = (world_bottom.raw() as i64) >> 4;
    let cy_frac = (r.center_y_frac.raw() as i64) >> 4;

    let top_step = -((scale_step.raw() as i64 * w_top) >> 16);
    let mut top_frac = cy_frac - ((w_top * scale1.raw() as i64) >> 16);
    let bot_step = -((scale_step.raw() as i64 * w_bot) >> 16);
    let mut bot_frac = cy_frac - ((w_bot * scale1.raw() as i64) >> 16);

    let mut pix_high = 0i64;
    let mut pix_high_step = 0i64;
    let mut pix_low = 0i64;
    let mut pix_low_step = 0i64;
    let w_high = (world_high.raw() as i64) >> 4;
    let w_low = (world_low.raw() as i64) >> 4;
    if back.is_some() {
        if w_high < w_top {
            pix_high = cy_frac - ((w_high * scale1.raw() as i64) >> 16);
            pix_high_step = -((scale_step.raw() as i64 * w_high) >> 16);
        }
        if w_low > w_bot {
            pix_low = cy_frac - ((w_low * scale1.raw() as i64) >> 16);
            pix_low_step = -((scale_step.raw() as i64 * w_low) >> 16);
        }
    }

    if mark_ceiling {
        if let Some(cp) = ceiling_plane {
            ceiling_plane = Some(planes::check_plane(r, cp, start, stop));
        }
    }
    if mark_floor {
        if let Some(fp) = floor_plane {
            floor_plane = Some(planes::check_plane(r, fp, start, stop));
        }
    }

    let span_len = (stop - start + 1) as usize;
    let mut masked_cols = masked_tex_idx.map(|_| vec![i16::MAX; span_len]);

    let mut rw_scale = scale1;
    let vh = r.view_height as i32;

    for x in start..=stop {
        let xu = x as usize;
        let mut yl = ((top_frac + HEIGHT_UNIT - 1) >> HEIGHT_BITS) as i32;
        if yl < r.ceiling_clip[xu] as i32 + 1 {
            yl = r.ceiling_clip[xu] as i32 + 1;
        }

        if mark_ceiling {
            if let Some(cp) = ceiling_plane {
                let top = r.ceiling_clip[xu] as i32 + 1;
                let mut bottom = yl - 1;
                if bottom >= r.floor_clip[xu] as i32 {
                    bottom = r.floor_clip[xu] as i32 - 1;
                }
                if top <= bottom {
                    r.visplanes[cp].set_span(x, top, bottom);
                }
            }
        }

        let mut yh = (bot_frac >> HEIGHT_BITS) as i32;
        if yh >= r.floor_clip[xu] as i32 {
            yh = r.floor_clip[xu] as i32 - 1;
        }

        if mark_floor {
            if let Some(fp) = floor_plane {
                let mut top = yh + 1;
                let bottom = r.floor_clip[xu] as i32 - 1;
                if top <= r.ceiling_clip[xu] as i32 {
                    top = r.ceiling_clip[xu] as i32 + 1;
                }
                if top <= bottom {
                    r.visplanes[fp].set_span(x, top, bottom);
                }
            }
        }

        let mut tex_col = 0i32;
        let mut iscale = 0i64;
        let mut cmap_idx = 0usize;

        if seg_textured {
            let rel_angle = rw_center_angle + r.x_to_view_angle[xu];
            let fine = (((rel_angle.0 as i32).clamp(-0x3FFF_FFFF, 0x3FFF_FFFF) as u32)
                .wrapping_add(Angle::ANG90.0)
                >> Angle::ANGLETOFINESHIFT) as usize;
            let tan_val = Fixed(FINETANGENT[fine.min(4095)]);
            tex_col = (rw_offset - tan_val * rw_distance).to_int();

            cmap_idx = match view.fixed_colormap {
                Some(fixed_idx) => fixed_idx,
                None => {
                    let l_idx = ((rw_scale.raw() >> LIGHT_SCALE_SHIFT).max(0) as usize)
                        .min(MAX_LIGHT_SCALE - 1);
                    r.scale_light[wall_light_band][l_idx]
                }
            };
            iscale = (0xFFFF_FFFFu32 / (rw_scale.raw().max(1) as u32)) as i64;
        }

        if let Some(tid) = mid_tex {
            draw_wall_column(
                r,
                fb,
                assets,
                xu,
                yl,
                yh,
                tid,
                tex_col,
                rw_mid_tex_mid,
                iscale,
                cmap_idx,
            );
            r.ceiling_clip[xu] = vh as i16;
            r.floor_clip[xu] = -1;
        } else {
            if let Some(tid) = top_tex {
                let mut mid = (pix_high >> HEIGHT_BITS) as i32;
                pix_high += pix_high_step;
                if mid >= r.floor_clip[xu] as i32 {
                    mid = r.floor_clip[xu] as i32 - 1;
                }
                if mid >= yl {
                    draw_wall_column(
                        r,
                        fb,
                        assets,
                        xu,
                        yl,
                        mid,
                        tid,
                        tex_col,
                        rw_top_tex_mid,
                        iscale,
                        cmap_idx,
                    );
                    r.ceiling_clip[xu] = mid as i16;
                } else {
                    r.ceiling_clip[xu] = (yl - 1) as i16;
                }
            } else if mark_ceiling {
                r.ceiling_clip[xu] = (yl - 1) as i16;
            }

            if let Some(tid) = bot_tex {
                let mut mid = ((pix_low + HEIGHT_UNIT - 1) >> HEIGHT_BITS) as i32;
                pix_low += pix_low_step;
                if mid <= r.ceiling_clip[xu] as i32 {
                    mid = r.ceiling_clip[xu] as i32 + 1;
                }
                if mid <= yh {
                    draw_wall_column(
                        r,
                        fb,
                        assets,
                        xu,
                        mid,
                        yh,
                        tid,
                        tex_col,
                        rw_bot_tex_mid,
                        iscale,
                        cmap_idx,
                    );
                    r.floor_clip[xu] = mid as i16;
                } else {
                    r.floor_clip[xu] = (yh + 1) as i16;
                }
            } else if mark_floor {
                r.floor_clip[xu] = (yh + 1) as i16;
            }

            if let Some(cols) = masked_cols.as_mut() {
                cols[(x - start) as usize] = tex_col as i16;
            }
        }

        rw_scale += scale_step;
        top_frac += top_step;
        bot_frac += bot_step;
    }

    if (sil_top || masked_tex_idx.is_some()) && matches!(top_clip, SpriteClip::None) {
        top_clip = SpriteClip::Slice(r.ceiling_clip[start as usize..=stop as usize].to_vec());
    }
    if (sil_bot || masked_tex_idx.is_some()) && matches!(bot_clip, SpriteClip::None) {
        bot_clip = SpriteClip::Slice(r.floor_clip[start as usize..=stop as usize].to_vec());
    }
    if masked_tex_idx.is_some() && !sil_top {
        sil_top = true;
        t_sil_height = Fixed::MIN;
    }
    if masked_tex_idx.is_some() && !sil_bot {
        sil_bot = true;
        b_sil_height = Fixed::MAX;
    }

    let masked =
        masked_tex_idx.and_then(|tex_idx| masked_cols.map(|cols| MaskedSegData { tex_idx, cols }));

    r.draw_segs.push(DrawSeg {
        seg_idx,
        x1: start,
        x2: stop,
        scale1,
        scale2,
        scale_step,
        sil_top,
        sil_bot,
        b_sil_height,
        t_sil_height,
        top_clip,
        bot_clip,
        masked,
    });
    let _ = ML_MAPPED;
}

#[allow(clippy::too_many_arguments)]
fn draw_wall_column(
    r: &Renderer,
    fb: &mut Framebuffer,
    assets: &RenderAssets<'_>,
    x: usize,
    yl: i32,
    yh: i32,
    tex_idx: usize,
    tex_col: i32,
    texture_mid: Fixed,
    iscale: i64,
    cmap_idx: usize,
) {
    if yl > yh {
        return;
    }
    let yl = yl.max(0);
    let yh = yh.min(r.view_height as i32 - 1);
    if yl > yh {
        return;
    }
    let Some(tex) = assets.textures.get(tex_idx) else {
        return;
    };
    if tex.width == 0 || tex.height == 0 {
        return;
    }

    let colormap = r.colormap_slice(assets, cmap_idx);
    let tx = tex_col.rem_euclid(tex.width as i32) as usize;
    let col_base = tx * tex.height;
    let mut frac = texture_mid.raw() as i64 + ((yl - r.center_y) as i64) * iscale;

    for y in yl..=yh {
        let ty = ((frac >> 16) as i32).rem_euclid(tex.height as i32) as usize;
        fb.pixels[y as usize * SCREEN_WIDTH + x] = colormap[tex.pixels[col_base + ty] as usize];
        frac += iscale;
    }
}

pub(crate) fn render_masked_seg_range(
    r: &Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    ds: &mut DrawSeg,
    x_range: core::ops::RangeInclusive<i32>,
) {
    let (x1, x2) = (*x_range.start(), *x_range.end());
    if x1 > x2 || ds.masked.is_none() {
        return;
    }
    let seg = map.segs[ds.seg_idx];
    let sidedef = map.sidedefs[seg.sidedef];
    let linedef = map.linedefs[seg.linedef];
    let front = &map.sectors[seg.front_sector];
    let Some(back_idx) = seg.back_sector else {
        return;
    };
    let back = &map.sectors[back_idx];

    let v1 = map.vertexes[seg.v1];
    let v2 = map.vertexes[seg.v2];
    let mut light_num = (front.light_level >> super::LIGHT_SEG_SHIFT) as i32 + view.extra_light;
    if v1.y == v2.y {
        light_num -= 1;
    } else if v1.x == v2.x {
        light_num += 1;
    }
    let light_band = light_num.clamp(0, super::LIGHT_LEVELS as i32 - 1) as usize;

    let tex_idx = ds.masked.as_ref().map(|m| m.tex_idx).unwrap_or(0);
    let Some(tex) = assets.textures.get(tex_idx) else {
        return;
    };
    if tex.width == 0 || tex.height == 0 {
        return;
    }

    let texture_mid = if (linedef.flags & ML_DONTPEGBOTTOM) != 0 {
        front.floor_height.max(back.floor_height) + Fixed::from_int(tex.height as i32) - view.z
    } else {
        front.ceiling_height.min(back.ceiling_height) - view.z
    } + sidedef.y_offset;

    let mut spr_yscale = Fixed::from_raw(ds.scale1.raw() + (x1 - ds.x1) * ds.scale_step.raw());
    let vh = r.view_height as i16;

    for x in x1..=x2 {
        let local_x = (x - ds.x1) as usize;
        let tex_col = ds
            .masked
            .as_ref()
            .map(|m| m.cols[local_x])
            .unwrap_or(i16::MAX);
        if tex_col != i16::MAX {
            let cmap_idx = match view.fixed_colormap {
                Some(idx) => idx,
                None => {
                    let l_idx = ((spr_yscale.raw() >> LIGHT_SCALE_SHIFT).max(0) as usize)
                        .min(MAX_LIGHT_SCALE - 1);
                    r.scale_light[light_band][l_idx]
                }
            };
            let colormap = r.colormap_slice(assets, cmap_idx);
            let iscale = (0xFFFF_FFFFu32 / (spr_yscale.raw().max(1) as u32)) as i64;
            let spr_top_screen =
                r.center_y_frac.raw() as i64 - (texture_mid * spr_yscale).raw() as i64;

            let m_ceil = ds.clip_top_at(x, vh).unwrap_or(-1) as i32;
            let m_floor = ds.clip_bot_at(x).unwrap_or(vh) as i32;

            let tx = (tex_col as i32).rem_euclid(tex.width as i32) as usize;
            let col_base = tx * tex.height;

            // Draw contiguous opaque runs in the texture column without wrapping.
            let mut ty = 0usize;
            while ty < tex.height {
                if !tex.opaque[col_base + ty] {
                    ty += 1;
                    continue;
                }
                let run_start = ty;
                while ty < tex.height && tex.opaque[col_base + ty] {
                    ty += 1;
                }
                let run_len = (ty - run_start) as i64;
                let top_screen = spr_top_screen + (spr_yscale.raw() as i64) * (run_start as i64);
                let bot_screen = top_screen + (spr_yscale.raw() as i64) * run_len;

                let mut yl = ((top_screen + Fixed::FRACUNIT as i64 - 1) >> 16) as i32;
                let mut yh = ((bot_screen - 1) >> 16) as i32;
                if yl <= m_ceil {
                    yl = m_ceil + 1;
                }
                if yh >= m_floor {
                    yh = m_floor - 1;
                }
                yl = yl.max(0);
                yh = yh.min(r.view_height as i32 - 1);

                if yl <= yh {
                    let run_mid = texture_mid.raw() as i64 - ((run_start as i64) << 16);
                    let mut frac = run_mid + ((yl - r.center_y) as i64) * iscale;
                    for y in yl..=yh {
                        let off = ((frac >> 16) as i32).clamp(0, run_len as i32 - 1) as usize;
                        fb.pixels[y as usize * SCREEN_WIDTH + x as usize] =
                            colormap[tex.pixels[col_base + run_start + off] as usize];
                        frac += iscale;
                    }
                }
            }

            if let Some(m) = ds.masked.as_mut() {
                m.cols[local_x] = i16::MAX;
            }
        }
        spr_yscale += ds.scale_step;
    }
}
