use crate::math::{point_to_angle, Angle, Fixed};
use crate::video::Framebuffer;
use crate::wad::NF_SUBSECTOR;

use super::{
    planes, point_on_node_side, segs, things, RenderAssets, RenderMap, RenderSprite, Renderer,
    ViewParams,
};

#[derive(Copy, Clone, Debug)]
pub(crate) struct ClipRange {
    pub first: i32,
    pub last: i32,
}

// Corner indices into [BOXTOP=0, BOXBOTTOM=1, BOXLEFT=2, BOXRIGHT=3] per 3x3 view zone.
const CHECK_COORD: [[usize; 4]; 11] = [
    [3, 0, 2, 1],
    [3, 0, 2, 0],
    [3, 1, 2, 0],
    [0, 0, 0, 0],
    [2, 0, 2, 1],
    [0, 0, 0, 0],
    [3, 1, 3, 0],
    [0, 0, 0, 0],
    [2, 0, 3, 1],
    [2, 1, 3, 1],
    [2, 1, 3, 0],
];

pub(crate) fn render_bsp_node(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    sprites: &[RenderSprite],
    bsp_num: u16,
) {
    if (bsp_num & NF_SUBSECTOR) != 0 {
        let ss = (bsp_num & !NF_SUBSECTOR) as usize;
        render_subsector(r, fb, map, assets, view, sprites, ss);
        return;
    }

    let node = map.nodes[bsp_num as usize];
    let side = point_on_node_side(view.x, view.y, &node);

    render_bsp_node(r, fb, map, assets, view, sprites, node.children[side]);

    if check_bbox(r, view, &node.bbox[side ^ 1]) {
        render_bsp_node(r, fb, map, assets, view, sprites, node.children[side ^ 1]);
    }
}

pub(crate) fn render_subsector(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    sprites: &[RenderSprite],
    subsector_idx: usize,
) {
    let ss = map.subsectors[subsector_idx];
    let front = &map.sectors[ss.sector];

    let floor_plane = if front.floor_height < view.z {
        Some(planes::find_plane(
            r,
            map,
            front.floor_height,
            front.floor_pic,
            front.light_level,
        ))
    } else {
        None
    };

    let ceiling_plane = if front.ceiling_height > view.z || Some(front.ceiling_pic) == map.sky_flat
    {
        Some(planes::find_plane(
            r,
            map,
            front.ceiling_height,
            front.ceiling_pic,
            front.light_level,
        ))
    } else {
        None
    };

    // Project sprites belonging to this subsector before traversing its segs.
    if let Some(indices) = r.subsector_sprites.get(subsector_idx) {
        let count = indices.len();
        for i in 0..count {
            let spr_idx = r.subsector_sprites[subsector_idx][i];
            things::project_sprite(r, map, assets, view, &sprites[spr_idx], front.light_level);
        }
    }

    for seg_idx in ss.first_seg..ss.first_seg + ss.num_segs {
        add_line(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            floor_plane,
            ceiling_plane,
        );
    }
}

fn check_bbox(r: &Renderer, view: &ViewParams, bbox: &[Fixed; 4]) -> bool {
    let box_x = if view.x <= bbox[2] {
        0
    } else if view.x < bbox[3] {
        1
    } else {
        2
    };
    let box_y = if view.y >= bbox[0] {
        0
    } else if view.y > bbox[1] {
        1
    } else {
        2
    };
    let box_pos = (box_y << 2) + box_x;
    if box_pos == 5 {
        return true;
    }

    let cc = CHECK_COORD[box_pos];
    let x1 = bbox[cc[0]];
    let y1 = bbox[cc[1]];
    let x2 = bbox[cc[2]];
    let y2 = bbox[cc[3]];

    let mut angle1 = point_to_angle(x1 - view.x, y1 - view.y) - view.angle;
    let mut angle2 = point_to_angle(x2 - view.x, y2 - view.y) - view.angle;

    let span = angle1 - angle2;
    if span >= Angle::ANG180 {
        return true;
    }

    let two_clip = r.clip_angle + r.clip_angle;
    let mut tspan = angle1 + r.clip_angle;
    if tspan > two_clip {
        tspan -= two_clip;
        if tspan >= span {
            return false;
        }
        angle1 = r.clip_angle;
    }

    tspan = r.clip_angle - angle2;
    if tspan > two_clip {
        tspan -= two_clip;
        if tspan >= span {
            return false;
        }
        angle2 = -r.clip_angle;
    }

    let fine1 = ((angle1 + Angle::ANG90).0 >> Angle::ANGLETOFINESHIFT) as usize;
    let fine2 = ((angle2 + Angle::ANG90).0 >> Angle::ANGLETOFINESHIFT) as usize;
    let sx1 = r.view_angle_to_x[fine1];
    let sx2 = r.view_angle_to_x[fine2];
    if sx1 == sx2 {
        return false;
    }
    let sx2 = sx2 - 1;

    let mut idx = 0;
    while r.solid_segs[idx].last < sx2 {
        idx += 1;
    }
    !(sx1 >= r.solid_segs[idx].first && sx2 <= r.solid_segs[idx].last)
}

#[allow(clippy::too_many_arguments)]
fn add_line(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    seg_idx: usize,
    floor_plane: Option<usize>,
    ceiling_plane: Option<usize>,
) {
    let seg = map.segs[seg_idx];
    let v1 = map.vertexes[seg.v1];
    let v2 = map.vertexes[seg.v2];

    let mut angle1 = point_to_angle(v1.x - view.x, v1.y - view.y);
    let mut angle2 = point_to_angle(v2.x - view.x, v2.y - view.y);
    let span = angle1 - angle2;
    if span >= Angle::ANG180 {
        return;
    }

    let rw_angle1 = angle1;
    angle1 -= view.angle;
    angle2 -= view.angle;

    let two_clip = r.clip_angle + r.clip_angle;
    let mut tspan = angle1 + r.clip_angle;
    if tspan > two_clip {
        tspan -= two_clip;
        if tspan >= span {
            return;
        }
        angle1 = r.clip_angle;
    }

    tspan = r.clip_angle - angle2;
    if tspan > two_clip {
        tspan -= two_clip;
        if tspan >= span {
            return;
        }
        angle2 = -r.clip_angle;
    }

    let fine1 = ((angle1 + Angle::ANG90).0 >> Angle::ANGLETOFINESHIFT) as usize;
    let fine2 = ((angle2 + Angle::ANG90).0 >> Angle::ANGLETOFINESHIFT) as usize;
    let x1 = r.view_angle_to_x[fine1];
    let x2 = r.view_angle_to_x[fine2];
    if x1 == x2 {
        return;
    }

    let front = &map.sectors[seg.front_sector];
    let is_solid = match seg.back_sector {
        None => true,
        Some(back_idx) => {
            let back = &map.sectors[back_idx];
            if back.ceiling_height <= front.floor_height
                || back.floor_height >= front.ceiling_height
            {
                true
            } else if back.ceiling_height == front.ceiling_height
                && back.floor_height == front.floor_height
                && back.ceiling_pic == front.ceiling_pic
                && back.floor_pic == front.floor_pic
                && back.light_level == front.light_level
                && map.sidedefs[seg.sidedef].mid_texture.is_none()
            {
                return;
            } else {
                false
            }
        }
    };

    if is_solid {
        clip_solid_wall_segment(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            rw_angle1,
            x1,
            x2 - 1,
            floor_plane,
            ceiling_plane,
        );
    } else {
        clip_pass_wall_segment(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            rw_angle1,
            x1,
            x2 - 1,
            floor_plane,
            ceiling_plane,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn clip_solid_wall_segment(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    seg_idx: usize,
    rw_angle1: Angle,
    first: i32,
    last: i32,
    floor_plane: Option<usize>,
    ceiling_plane: Option<usize>,
) {
    let mut start = 0;
    while r.solid_segs[start].last < first - 1 {
        start += 1;
    }

    if first < r.solid_segs[start].first {
        if last < r.solid_segs[start].first - 1 {
            segs::store_wall_range(
                r,
                fb,
                map,
                assets,
                view,
                seg_idx,
                rw_angle1,
                first,
                last,
                floor_plane,
                ceiling_plane,
            );
            r.solid_segs.insert(start, ClipRange { first, last });
            return;
        }
        let s_first = r.solid_segs[start].first;
        segs::store_wall_range(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            rw_angle1,
            first,
            s_first - 1,
            floor_plane,
            ceiling_plane,
        );
        r.solid_segs[start].first = first;
    }

    if last <= r.solid_segs[start].last {
        return;
    }

    let mut next = start;
    while last >= r.solid_segs[next + 1].first - 1 {
        let gap_start = r.solid_segs[next].last + 1;
        let gap_end = r.solid_segs[next + 1].first - 1;
        segs::store_wall_range(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            rw_angle1,
            gap_start,
            gap_end,
            floor_plane,
            ceiling_plane,
        );
        next += 1;
        if last <= r.solid_segs[next].last {
            r.solid_segs[start].last = r.solid_segs[next].last;
            if next != start {
                r.solid_segs.drain(start + 1..=next);
            }
            return;
        }
    }

    let tail_start = r.solid_segs[next].last + 1;
    segs::store_wall_range(
        r,
        fb,
        map,
        assets,
        view,
        seg_idx,
        rw_angle1,
        tail_start,
        last,
        floor_plane,
        ceiling_plane,
    );
    r.solid_segs[start].last = last;
    if next != start {
        r.solid_segs.drain(start + 1..=next);
    }
}

#[allow(clippy::too_many_arguments)]
fn clip_pass_wall_segment(
    r: &mut Renderer,
    fb: &mut Framebuffer,
    map: &RenderMap,
    assets: &RenderAssets<'_>,
    view: &ViewParams,
    seg_idx: usize,
    rw_angle1: Angle,
    first: i32,
    last: i32,
    floor_plane: Option<usize>,
    ceiling_plane: Option<usize>,
) {
    let mut start = 0;
    while r.solid_segs[start].last < first - 1 {
        start += 1;
    }

    if first < r.solid_segs[start].first {
        if last < r.solid_segs[start].first - 1 {
            segs::store_wall_range(
                r,
                fb,
                map,
                assets,
                view,
                seg_idx,
                rw_angle1,
                first,
                last,
                floor_plane,
                ceiling_plane,
            );
            return;
        }
        let s_first = r.solid_segs[start].first;
        segs::store_wall_range(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            rw_angle1,
            first,
            s_first - 1,
            floor_plane,
            ceiling_plane,
        );
    }

    if last <= r.solid_segs[start].last {
        return;
    }

    while last >= r.solid_segs[start + 1].first - 1 {
        let gap_start = r.solid_segs[start].last + 1;
        let gap_end = r.solid_segs[start + 1].first - 1;
        segs::store_wall_range(
            r,
            fb,
            map,
            assets,
            view,
            seg_idx,
            rw_angle1,
            gap_start,
            gap_end,
            floor_plane,
            ceiling_plane,
        );
        start += 1;
        if last <= r.solid_segs[start].last {
            return;
        }
    }

    let tail_start = r.solid_segs[start].last + 1;
    segs::store_wall_range(
        r,
        fb,
        map,
        assets,
        view,
        seg_idx,
        rw_angle1,
        tail_start,
        last,
        floor_plane,
        ceiling_plane,
    );
}
