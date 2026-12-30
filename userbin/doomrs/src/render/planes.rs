use crate::math::{Angle, Fixed};
use crate::video::{Framebuffer, SCREEN_HEIGHT, SCREEN_WIDTH};

use super::{RenderAssets, RenderMap, Renderer, ViewParams, LIGHT_Z_SHIFT, MAX_LIGHT_Z};

const EMPTY_TOP: u16 = u16::MAX;
const ANGLE_TO_SKY_SHIFT: u32 = 22;

#[derive(Clone, Debug)]
pub(crate) struct Visplane {
    pub height: Fixed,
    pub pic_num: usize,
    pub light_level: i16,
    pub min_x: i32,
    pub max_x: i32,
    // Index `x + 1` holds screen column `x` so `min_x - 1` and `max_x + 1` stay in bounds.
    pub top: [u16; SCREEN_WIDTH + 2],
    pub bottom: [u16; SCREEN_WIDTH + 2],
}

impl Visplane {
    fn new(height: Fixed, pic_num: usize, light_level: i16, min_x: i32, max_x: i32) -> Self {
        Self {
            height,
            pic_num,
            light_level,
            min_x,
            max_x,
            top: [EMPTY_TOP; SCREEN_WIDTH + 2],
            bottom: [0; SCREEN_WIDTH + 2],
        }
    }

    #[inline]
    pub fn set_span(&mut self, x: i32, top: i32, bottom: i32) {
        let idx = (x + 1) as usize;
        self.top[idx] = top as u16;
        self.bottom[idx] = bottom as u16;
    }
}

pub(crate) fn find_plane(
    r: &mut Renderer,
    map: &RenderMap,
    mut height: Fixed,
    pic_num: usize,
    mut light_level: i16,
) -> usize {
    if Some(pic_num) == map.sky_flat {
        height = Fixed::ZERO;
        light_level = 0;
    }

    for (idx, vp) in r.visplanes.iter().enumerate() {
        if vp.height == height && vp.pic_num == pic_num && vp.light_level == light_level {
            return idx;
        }
    }

    let idx = r.visplanes.len();
    r.visplanes.push(Visplane::new(
        height,
        pic_num,
        light_level,
        SCREEN_WIDTH as i32,
        -1,
    ));
    idx
}

pub(crate) fn check_plane(r: &mut Renderer, plane_idx: usize, start: i32, stop: i32) -> usize {
    let (intrl, unionl) = {
        let pl = &r.visplanes[plane_idx];
        if start < pl.min_x {
            (pl.min_x, start)
        } else {
            (start, pl.min_x)
        }
    };
    let (intrh, unionh) = {
        let pl = &r.visplanes[plane_idx];
        if stop > pl.max_x {
            (pl.max_x, stop)
        } else {
            (stop, pl.max_x)
        }
    };

    let overlaps =
        (intrl..=intrh).any(|x| r.visplanes[plane_idx].top[(x + 1) as usize] != EMPTY_TOP);
    if !overlaps {
        let pl = &mut r.visplanes[plane_idx];
        pl.min_x = unionl;
        pl.max_x = unionh;
        return plane_idx;
    }

    let (height, pic_num, light_level) = {
        let pl = &r.visplanes[plane_idx];
        (pl.height, pl.pic_num, pl.light_level)
    };
    let new_idx = r.visplanes.len();
    r.visplanes
        .push(Visplane::new(height, pic_num, light_level, start, stop));
    new_idx
}

pub(crate) fn draw_planes(
    r: &Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
) {
    let map_angle = view.angle - Angle::ANG90;
    let base_x_scale = map_angle.cos() / r.center_x_frac;
    let base_y_scale = -(map_angle.sin() / r.center_x_frac);

    let mut span_start = [0i32; SCREEN_HEIGHT];
    let mut cached_height = [Fixed::ZERO; SCREEN_HEIGHT];
    let mut cached_dist = [Fixed::ZERO; SCREEN_HEIGHT];
    let mut cached_x_step = [Fixed::ZERO; SCREEN_HEIGHT];
    let mut cached_y_step = [Fixed::ZERO; SCREEN_HEIGHT];

    for pl in &r.visplanes {
        if pl.min_x > pl.max_x {
            continue;
        }

        if Some(pl.pic_num) == map.sky_flat {
            draw_sky_plane(r, fb, map, assets, view, pl);
            continue;
        }

        let flat_idx = map
            .flat_translation
            .get(pl.pic_num)
            .copied()
            .unwrap_or(pl.pic_num);
        let Some(flat) = assets.flats.get(flat_idx) else {
            continue;
        };

        let plane_height = (pl.height - view.z).abs();
        let light_band = r.light_band(pl.light_level, view.extra_light);
        let plane_z_light = &r.z_light[light_band];

        cached_height.fill(Fixed::ZERO);

        let mut make_spans = |x: i32, mut t1: i32, mut b1: i32, mut t2: i32, mut b2: i32| {
            while t1 < t2 && t1 <= b1 {
                map_plane(
                    r,
                    fb,
                    assets,
                    view,
                    &flat.pixels,
                    plane_height,
                    plane_z_light,
                    base_x_scale,
                    base_y_scale,
                    &mut cached_height,
                    &mut cached_dist,
                    &mut cached_x_step,
                    &mut cached_y_step,
                    t1,
                    span_start[t1 as usize],
                    x - 1,
                );
                t1 += 1;
            }
            while b1 > b2 && b1 >= t1 {
                map_plane(
                    r,
                    fb,
                    assets,
                    view,
                    &flat.pixels,
                    plane_height,
                    plane_z_light,
                    base_x_scale,
                    base_y_scale,
                    &mut cached_height,
                    &mut cached_dist,
                    &mut cached_x_step,
                    &mut cached_y_step,
                    b1,
                    span_start[b1 as usize],
                    x - 1,
                );
                b1 -= 1;
            }
            while t2 < t1 && t2 <= b2 {
                span_start[t2 as usize] = x;
                t2 += 1;
            }
            while b2 > b1 && b2 >= t2 {
                span_start[b2 as usize] = x;
                b2 -= 1;
            }
        };

        for x in pl.min_x..=pl.max_x + 1 {
            let prev = x as usize;
            let curr = (x + 1) as usize;
            make_spans(
                x,
                pl.top[prev] as i32,
                pl.bottom[prev] as i32,
                pl.top[curr] as i32,
                pl.bottom[curr] as i32,
            );
        }
    }
}

fn draw_sky_plane(
    r: &Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    pl: &Visplane,
) {
    let tex_idx = map
        .texture_translation
        .get(map.sky_texture)
        .copied()
        .unwrap_or(map.sky_texture);
    let Some(tex) = assets.textures.get(tex_idx) else {
        return;
    };
    if tex.width == 0 || tex.height == 0 {
        return;
    }

    let colormap = r.colormap_slice(assets, 0);
    let iscale = Fixed::ONE.raw() as i64;
    let texture_mid = Fixed::from_int(100).raw() as i64;

    for x in pl.min_x..=pl.max_x {
        let idx = (x + 1) as usize;
        let top = pl.top[idx];
        let bot = pl.bottom[idx];
        if top == EMPTY_TOP || top > bot {
            continue;
        }
        let yl = (top as i32).max(0);
        let yh = (bot as i32).min(r.view_height as i32 - 1);
        if yl > yh {
            continue;
        }

        let angle_col =
            ((view.angle + r.x_to_view_angle[x as usize]).0 >> ANGLE_TO_SKY_SHIFT) as i32;
        let tex_x = angle_col.rem_euclid(tex.width as i32) as usize;
        let col_base = tex_x * tex.height;

        let mut frac = texture_mid + ((yl - r.center_y) as i64) * iscale;
        for y in yl..=yh {
            let tex_y = ((frac >> 16) as i32).rem_euclid(tex.height as i32) as usize;
            let color = colormap[tex.pixels[col_base + tex_y] as usize];
            fb.pixels[y as usize * SCREEN_WIDTH + x as usize] = color;
            frac += iscale;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn map_plane(
    r: &Renderer,
    fb: &mut Framebuffer,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    flat_pixels: &[u8; 4096],
    plane_height: Fixed,
    plane_z_light: &[usize; MAX_LIGHT_Z],
    base_x_scale: Fixed,
    base_y_scale: Fixed,
    cached_height: &mut [Fixed; SCREEN_HEIGHT],
    cached_dist: &mut [Fixed; SCREEN_HEIGHT],
    cached_x_step: &mut [Fixed; SCREEN_HEIGHT],
    cached_y_step: &mut [Fixed; SCREEN_HEIGHT],
    y: i32,
    x1: i32,
    x2: i32,
) {
    if y < 0 || y >= r.view_height as i32 || x1 > x2 || x1 < 0 || x2 >= r.view_width as i32 {
        return;
    }
    let yu = y as usize;
    let x1u = x1 as usize;
    let x2u = x2 as usize;

    let (distance, x_step, y_step) = if cached_height[yu] != plane_height {
        cached_height[yu] = plane_height;
        let dist = plane_height * r.y_slope[yu];
        let xs = dist * base_x_scale;
        let ys = dist * base_y_scale;
        cached_dist[yu] = dist;
        cached_x_step[yu] = xs;
        cached_y_step[yu] = ys;
        (dist, xs, ys)
    } else {
        (cached_dist[yu], cached_x_step[yu], cached_y_step[yu])
    };

    let length = distance * r.dist_scale[x1u];
    let angle = view.angle + r.x_to_view_angle[x1u];
    let mut x_frac = (view.x + angle.cos() * length).raw();
    let mut y_frac = (-view.y - angle.sin() * length).raw();

    let cmap_idx = match view.fixed_colormap {
        Some(fixed_idx) => fixed_idx,
        None => {
            let z_idx = ((distance.raw() >> LIGHT_Z_SHIFT).max(0) as usize).min(MAX_LIGHT_Z - 1);
            plane_z_light[z_idx]
        }
    };
    let colormap = r.colormap_slice(assets, cmap_idx);

    let row_base = yu * SCREEN_WIDTH;
    let xs = x_step.raw();
    let ys = y_step.raw();
    for x in x1u..=x2u {
        let spot = (((y_frac >> 10) & 0x0FC0) | ((x_frac >> 16) & 0x003F)) as usize;
        fb.pixels[row_base + x] = colormap[flat_pixels[spot] as usize];
        x_frac = x_frac.wrapping_add(xs);
        y_frac = y_frac.wrapping_add(ys);
    }
}
