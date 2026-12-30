use crate::math::{point_to_angle, Angle, Fixed};
use crate::video::{Framebuffer, SCREEN_WIDTH};
use crate::wad::Patch;

use super::{
    point_on_seg_side, segs, PlayerSprite, RenderAssets, RenderMap, RenderSprite, Renderer,
    ViewParams, LIGHT_SCALE_SHIFT, MAX_LIGHT_SCALE,
};

const MIN_Z: Fixed = Fixed::from_raw(Fixed::FRACUNIT * 4);
const BASE_Y_CENTER: i32 = 100;

const FUZZ_OFFSET: [i32; 50] = [
    320, -320, 320, -320, 320, 320, -320, 320, 320, -320, 320, 320, 320, -320, 320, 320, 320, -320,
    -320, -320, -320, 320, -320, -320, 320, 320, 320, 320, -320, 320, -320, 320, 320, -320, -320,
    320, 320, -320, -320, -320, -320, 320, 320, 320, 320, -320, 320, 320, -320, 320,
];

#[derive(Copy, Clone, Debug)]
pub(crate) struct VisSprite {
    pub x1: i32,
    pub x2: i32,
    pub gx: Fixed,
    pub gy: Fixed,
    pub gz: Fixed,
    pub gzt: Fixed,
    pub start_frac: Fixed,
    pub scale: Fixed,
    pub x_iscale: Fixed,
    pub texture_mid: Fixed,
    pub patch_lump: usize,
    pub colormap_idx: Option<usize>,
}

pub(crate) fn project_sprite(
    r: &mut Renderer,
    _map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    sprite: &RenderSprite,
    sector_light: i16,
) {
    let tr_x = sprite.x - view.x;
    let tr_y = sprite.y - view.y;
    let view_cos = view.angle.cos();
    let view_sin = view.angle.sin();

    let tz = (tr_x * view_cos) - (-tr_y * view_sin);
    if tz < MIN_Z {
        return;
    }

    let x_scale = r.projection / tz;
    let gxt = -(tr_x * view_sin);
    let gyt = tr_y * view_cos;
    let mut tx = -(gyt + gxt);

    if tx.abs() > Fixed::from_raw(tz.raw().saturating_mul(4)) {
        return;
    }

    let Some(def) = assets.sprites.def_by_name(&sprite.sprite_name) else {
        return;
    };
    let Some(spr_frame) = def.frames.get(sprite.frame) else {
        return;
    };

    let (lump_idx, flip) = if spr_frame.rotate {
        let ang = point_to_angle(sprite.x - view.x, sprite.y - view.y);
        let rot = (ang
            .0
            .wrapping_sub(sprite.angle.0)
            .wrapping_add((Angle::ANG45.0 / 2) * 9)
            >> 29) as usize;
        (spr_frame.lump[rot], spr_frame.flip[rot])
    } else {
        (spr_frame.lump[0], spr_frame.flip[0])
    };

    let Some(patch_lump) = lump_idx else {
        return;
    };
    let Some(patch) = assets.sprites.patch(patch_lump) else {
        return;
    };

    let spr_width = Fixed::from_int(patch.width as i32);
    let spr_left_off = Fixed::from_int(patch.left_offset as i32);
    let spr_top_off = Fixed::from_int(patch.top_offset as i32);

    tx -= spr_left_off;
    let x1 = (r.center_x_frac + tx * x_scale).to_int();
    if x1 > r.view_width as i32 {
        return;
    }
    tx += spr_width;
    let x2 = (r.center_x_frac + tx * x_scale).to_int() - 1;
    if x2 < 0 {
        return;
    }

    let clamped_x1 = x1.max(0);
    let clamped_x2 = x2.min(r.view_width as i32 - 1);
    if clamped_x1 > clamped_x2 {
        return;
    }

    let iscale = Fixed::ONE / x_scale;
    let (mut start_frac, x_iscale) = if flip {
        (Fixed::from_raw(spr_width.raw() - 1), -iscale)
    } else {
        (Fixed::ZERO, iscale)
    };
    if clamped_x1 > x1 {
        start_frac += Fixed::from_raw(x_iscale.raw().saturating_mul(clamped_x1 - x1));
    }

    let gzt = sprite.z + spr_top_off;
    let colormap_idx = if sprite.fuzz {
        None
    } else if let Some(fixed_idx) = view.fixed_colormap {
        Some(fixed_idx)
    } else if sprite.fullbright {
        Some(0)
    } else {
        let band = r.light_band(sector_light, view.extra_light);
        let l_idx = ((x_scale.raw() >> LIGHT_SCALE_SHIFT).max(0) as usize).min(MAX_LIGHT_SCALE - 1);
        Some(r.scale_light[band][l_idx])
    };

    r.vis_sprites.push(VisSprite {
        x1: clamped_x1,
        x2: clamped_x2,
        gx: sprite.x,
        gy: sprite.y,
        gz: sprite.z,
        gzt,
        start_frac,
        scale: x_scale,
        x_iscale,
        texture_mid: gzt - view.z,
        patch_lump,
        colormap_idx,
    });
}

pub(crate) fn draw_masked(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    psprites: &[PlayerSprite],
) {
    r.vis_sprites.sort_by_key(|s| s.scale);

    for i in 0..r.vis_sprites.len() {
        let spr = r.vis_sprites[i];
        draw_sprite(r, fb, map, assets, view, &spr);
    }

    for ds_idx in (0..r.draw_segs.len()).rev() {
        if r.draw_segs[ds_idx].masked.is_some() {
            let x1 = r.draw_segs[ds_idx].x1;
            let x2 = r.draw_segs[ds_idx].x2;
            render_masked_drawseg(r, fb, map, assets, view, ds_idx, x1, x2);
        }
    }

    draw_player_sprites(r, fb, map, assets, view, psprites);
}

#[allow(clippy::too_many_arguments)]
fn render_masked_drawseg(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    ds_idx: usize,
    x1: i32,
    x2: i32,
) {
    let mut ds = core::mem::replace(
        &mut r.draw_segs[ds_idx],
        segs::DrawSeg {
            seg_idx: 0,
            x1: 0,
            x2: -1,
            scale1: Fixed::ZERO,
            scale2: Fixed::ZERO,
            scale_step: Fixed::ZERO,
            sil_top: false,
            sil_bot: false,
            b_sil_height: Fixed::ZERO,
            t_sil_height: Fixed::ZERO,
            top_clip: segs::SpriteClip::None,
            bot_clip: segs::SpriteClip::None,
            masked: None,
        },
    );
    segs::render_masked_seg_range(r, fb, map, assets, view, &mut ds, x1..=x2);
    r.draw_segs[ds_idx] = ds;
}

fn draw_sprite(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    spr: &VisSprite,
) {
    let mut clip_bot = [-2i16; SCREEN_WIDTH];
    let mut clip_top = [-2i16; SCREEN_WIDTH];
    let vh = r.view_height as i16;

    for ds_idx in (0..r.draw_segs.len()).rev() {
        let (x1, x2, sil_top, sil_bot, has_masked, scale1, scale2, seg_idx) = {
            let ds = &r.draw_segs[ds_idx];
            (
                ds.x1,
                ds.x2,
                ds.sil_top,
                ds.sil_bot,
                ds.masked.is_some(),
                ds.scale1,
                ds.scale2,
                ds.seg_idx,
            )
        };
        if x1 > spr.x2 || x2 < spr.x1 || (!sil_top && !sil_bot && !has_masked) {
            continue;
        }

        let r1 = x1.max(spr.x1);
        let r2 = x2.min(spr.x2);
        let (low_scale, high_scale) = if scale1 > scale2 {
            (scale2, scale1)
        } else {
            (scale1, scale2)
        };

        if high_scale < spr.scale
            || (low_scale < spr.scale && point_on_seg_side(spr.gx, spr.gy, map, seg_idx) == 0)
        {
            if has_masked {
                render_masked_drawseg(r, fb, map, assets, view, ds_idx, r1, r2);
            }
            continue;
        }

        let ds = &r.draw_segs[ds_idx];
        let do_bot = ds.sil_bot && spr.gz < ds.b_sil_height;
        let do_top = ds.sil_top && spr.gzt > ds.t_sil_height;

        for x in r1..=r2 {
            let xu = x as usize;
            if do_bot && clip_bot[xu] == -2 {
                if let Some(v) = ds.clip_bot_at(x) {
                    clip_bot[xu] = v;
                }
            }
            if do_top && clip_top[xu] == -2 {
                if let Some(v) = ds.clip_top_at(x, vh) {
                    clip_top[xu] = v;
                }
            }
        }
    }

    for x in spr.x1..=spr.x2 {
        let xu = x as usize;
        if clip_bot[xu] == -2 {
            clip_bot[xu] = vh;
        }
        if clip_top[xu] == -2 {
            clip_top[xu] = -1;
        }
    }

    draw_vis_sprite(r, fb, assets, spr, &clip_top, &clip_bot);
}

fn draw_vis_sprite(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    assets: &RenderAssets<'_>,
    spr: &VisSprite,
    clip_top: &[i16; SCREEN_WIDTH],
    clip_bot: &[i16; SCREEN_WIDTH],
) {
    let Some(patch) = assets.sprites.patch(spr.patch_lump) else {
        return;
    };
    if patch.width == 0 {
        return;
    }

    let iscale = spr.x_iscale.abs().raw() as i64;
    let spr_top_screen = r.center_y_frac.raw() as i64 - (spr.texture_mid * spr.scale).raw() as i64;
    let mut frac = spr.start_frac;

    for x in spr.x1..=spr.x2 {
        let tex_col = frac.to_int().clamp(0, patch.width as i32 - 1) as usize;
        draw_patch_column(
            r,
            fb,
            assets,
            patch,
            tex_col,
            x as usize,
            spr.scale.raw() as i64,
            iscale,
            spr.texture_mid.raw() as i64,
            spr_top_screen,
            clip_top[x as usize] as i32,
            clip_bot[x as usize] as i32,
            spr.colormap_idx,
        );
        frac += spr.x_iscale;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_patch_column(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    assets: &RenderAssets<'_>,
    patch: &Patch,
    tex_col: usize,
    x: usize,
    spr_yscale: i64,
    iscale: i64,
    base_tex_mid: i64,
    spr_top_screen: i64,
    m_ceil: i32,
    m_floor: i32,
    colormap_idx: Option<usize>,
) {
    let vh = r.view_height as i32;
    for post in &patch.columns[tex_col] {
        if post.pixels.is_empty() {
            continue;
        }
        let top_screen = spr_top_screen + spr_yscale * (post.top_delta as i64);
        let bot_screen = top_screen + spr_yscale * (post.pixels.len() as i64);

        let mut yl = ((top_screen + Fixed::FRACUNIT as i64 - 1) >> 16) as i32;
        let mut yh = ((bot_screen - 1) >> 16) as i32;
        if yh >= m_floor {
            yh = m_floor - 1;
        }
        if yl <= m_ceil {
            yl = m_ceil + 1;
        }

        if let Some(cmap_idx) = colormap_idx {
            yl = yl.max(0);
            yh = yh.min(vh - 1);
            if yl > yh {
                continue;
            }
            let colormap = r.colormap_slice(assets, cmap_idx);
            let tex_mid = base_tex_mid - ((post.top_delta as i64) << 16);
            let mut v_frac = tex_mid + ((yl - r.center_y) as i64) * iscale;
            let max_row = post.pixels.len() as i32 - 1;
            for y in yl..=yh {
                let row = ((v_frac >> 16) as i32).clamp(0, max_row) as usize;
                fb.pixels[y as usize * SCREEN_WIDTH + x] = colormap[post.pixels[row] as usize];
                v_frac += iscale;
            }
        } else {
            // Spectre/invisibility fuzz uses colormap 6 over adjacent framebuffer rows.
            yl = yl.max(1);
            yh = yh.min(vh - 2);
            if yl > yh {
                continue;
            }
            let fuzz_cmap = r.colormap_slice(assets, 6);
            for y in yl..=yh {
                let dst = y as usize * SCREEN_WIDTH + x;
                let src = (dst as i32 + FUZZ_OFFSET[r.fuzz_pos])
                    .clamp(0, (r.view_height * SCREEN_WIDTH - 1) as i32)
                    as usize;
                fb.pixels[dst] = fuzz_cmap[fb.pixels[src] as usize];
                r.fuzz_pos = (r.fuzz_pos + 1) % FUZZ_OFFSET.len();
            }
        }
    }
}

fn draw_player_sprites(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    psprites: &[PlayerSprite],
) {
    if psprites.is_empty() {
        return;
    }
    let ss_idx = map.point_in_subsector(view.x, view.y);
    let sector_light = map
        .subsectors
        .get(ss_idx)
        .and_then(|ss| map.sectors.get(ss.sector))
        .map(|s| s.light_level)
        .unwrap_or(160);
    let band = r.light_band(sector_light, view.extra_light);
    let vh = r.view_height as i16;
    let clip_top = [-1i16; SCREEN_WIDTH];
    let clip_bot = [vh; SCREEN_WIDTH];

    for psp in psprites {
        let Some(def) = assets.sprites.def_by_name(&psp.sprite_name) else {
            continue;
        };
        let Some(frame) = def.frames.get(psp.frame) else {
            continue;
        };
        let Some(patch_lump) = frame.lump[0] else {
            continue;
        };
        let Some(patch) = assets.sprites.patch(patch_lump) else {
            continue;
        };

        let spr_width = Fixed::from_int(patch.width as i32);
        let spr_left = Fixed::from_int(patch.left_offset as i32);
        let spr_top = Fixed::from_int(patch.top_offset as i32);

        let mut tx = psp.sx - Fixed::from_int(160) - spr_left;
        let x1 = (r.center_x_frac + tx).to_int();
        if x1 > r.view_width as i32 {
            continue;
        }
        tx += spr_width;
        let x2 = (r.center_x_frac + tx).to_int() - 1;
        if x2 < 0 {
            continue;
        }

        let clamped_x1 = x1.max(0);
        let clamped_x2 = x2.min(r.view_width as i32 - 1);
        let flip = frame.flip[0];
        let (mut start_frac, x_iscale) = if flip {
            (Fixed::from_raw(spr_width.raw() - 1), -Fixed::ONE)
        } else {
            (Fixed::ZERO, Fixed::ONE)
        };
        if clamped_x1 > x1 {
            start_frac += Fixed::from_raw(x_iscale.raw() * (clamped_x1 - x1));
        }

        let texture_mid = Fixed::from_int(BASE_Y_CENTER) + Fixed::from_raw(Fixed::FRACUNIT / 2)
            - (psp.sy - spr_top);

        let colormap_idx = if let Some(fixed_idx) = view.fixed_colormap {
            Some(fixed_idx)
        } else if psp.fullbright {
            Some(0)
        } else {
            Some(r.scale_light[band][MAX_LIGHT_SCALE - 1])
        };

        let vis = VisSprite {
            x1: clamped_x1,
            x2: clamped_x2,
            gx: view.x,
            gy: view.y,
            gz: view.z,
            gzt: view.z,
            start_frac,
            scale: Fixed::ONE,
            x_iscale,
            texture_mid,
            patch_lump,
            colormap_idx,
        };
        draw_vis_sprite(r, fb, assets, &vis, &clip_top, &clip_bot);
    }
}
