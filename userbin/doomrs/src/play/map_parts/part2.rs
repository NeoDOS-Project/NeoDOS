
pub fn path_traverse(
    level: &mut Level,
    mut x1: Fixed,
    mut y1: Fixed,
    x2: Fixed,
    y2: Fixed,
    add_lines: bool,
    add_things: bool,
) -> Vec<Intercept> {
    let mut intercepts = Vec::new();
    let org_x = Fixed::from_int(level.blockmap.origin_x as i32);
    let org_y = Fixed::from_int(level.blockmap.origin_y as i32);

    if ((x1 - org_x).to_int() & (MAP_BLOCK_SIZE - 1)) == 0 {
        x1 += Fixed::ONE;
    }
    if ((y1 - org_y).to_int() & (MAP_BLOCK_SIZE - 1)) == 0 {
        y1 += Fixed::ONE;
    }

    let trace_x = x1;
    let trace_y = y1;
    let trace_dx = x2 - x1;
    let trace_dy = y2 - y1;

    let rx1 = x1 - org_x;
    let ry1 = y1 - org_y;
    let xt1 = rx1.raw() >> MAP_BLOCK_SHIFT;
    let yt1 = ry1.raw() >> MAP_BLOCK_SHIFT;
    let xt2 = (x2 - org_x).raw() >> MAP_BLOCK_SHIFT;
    let yt2 = (y2 - org_y).raw() >> MAP_BLOCK_SHIFT;

    let (map_x_step, partial_y, y_step) = if xt2 > xt1 {
        let p = Fixed::ONE - Fixed::from_raw((rx1.raw() >> 7) & (Fixed::FRACUNIT - 1));
        (1, p, (y2 - y1) / (x2 - x1).abs())
    } else if xt2 < xt1 {
        let p = Fixed::from_raw((rx1.raw() >> 7) & (Fixed::FRACUNIT - 1));
        (-1, p, (y2 - y1) / (x2 - x1).abs())
    } else {
        (0, Fixed::ONE, Fixed::from_int(256))
    };
    let mut y_intercept = Fixed::from_raw(ry1.raw() >> 7) + partial_y * y_step;

    let (map_y_step, partial_x, x_step) = if yt2 > yt1 {
        let p = Fixed::ONE - Fixed::from_raw((ry1.raw() >> 7) & (Fixed::FRACUNIT - 1));
        (1, p, (x2 - x1) / (y2 - y1).abs())
    } else if yt2 < yt1 {
        let p = Fixed::from_raw((ry1.raw() >> 7) & (Fixed::FRACUNIT - 1));
        (-1, p, (x2 - x1) / (y2 - y1).abs())
    } else {
        (0, Fixed::ONE, Fixed::from_int(256))
    };
    let mut x_intercept = Fixed::from_raw(rx1.raw() >> 7) + partial_x * x_step;

    level.valid_count = level.valid_count.wrapping_add(1);
    let vc = level.valid_count;
    let mut map_x = xt1;
    let mut map_y = yt1;

    for _ in 0..64 {
        if add_lines
            && map_x >= 0
            && map_y >= 0
            && (map_x as usize) < level.blockmap.width
            && (map_y as usize) < level.blockmap.height
        {
            let cell =
                &level.blockmap.cells[map_y as usize * level.blockmap.width + map_x as usize];
            for &line_idx_u16 in cell {
                let line_idx = line_idx_u16 as usize;
                if level.map.linedefs[line_idx].valid_count == vc {
                    continue;
                }
                level.map.linedefs[line_idx].valid_count = vc;

                let ld = &level.map.linedefs[line_idx];
                let v1 = level.map.vertexes[ld.v1];
                let v2 = level.map.vertexes[ld.v2];
                let s1 = point_on_divline_side(v1.x, v1.y, trace_x, trace_y, trace_dx, trace_dy);
                let s2 = point_on_divline_side(v2.x, v2.y, trace_x, trace_y, trace_dx, trace_dy);
                if s1 == s2 {
                    continue;
                }
                let l1 = point_on_divline_side(trace_x, trace_y, v1.x, v1.y, ld.dx, ld.dy);
                let l2 = point_on_divline_side(x2, y2, v1.x, v1.y, ld.dx, ld.dy);
                if l1 == l2 {
                    continue;
                }

                let frac = intercept_vector(
                    DivLine {
                        x: trace_x,
                        y: trace_y,
                        dx: trace_dx,
                        dy: trace_dy,
                    },
                    DivLine {
                        x: v1.x,
                        y: v1.y,
                        dx: ld.dx,
                        dy: ld.dy,
                    },
                );
                if frac >= Fixed::ZERO {
                    intercepts.push(Intercept {
                        frac,
                        is_line: true,
                        line_idx,
                        mobj_id: None,
                    });
                }
            }
        }

        if map_x == xt2 && map_y == yt2 {
            break;
        }
        if y_intercept.to_int() == map_y {
            y_intercept += y_step;
            map_x += map_x_step;
        } else if x_intercept.to_int() == map_x {
            x_intercept += x_step;
            map_y += map_y_step;
        } else {
            break;
        }
    }

    if add_things {
        let trace_positive = (trace_dx.raw() ^ trace_dy.raw()) > 0;
        let min_x = trace_x.min(x2) - Fixed::from_int(64);
        let max_x = trace_x.max(x2) + Fixed::from_int(64);
        let min_y = trace_y.min(y2) - Fixed::from_int(64);
        let max_y = trace_y.max(y2) + Fixed::from_int(64);

        for (tid, th) in level.mobjs.iter() {
            if th.x < min_x || th.x > max_x || th.y < min_y || th.y > max_y {
                continue;
            }
            let (tx1, ty1, tx2, ty2) = if trace_positive {
                (
                    th.x - th.radius,
                    th.y + th.radius,
                    th.x + th.radius,
                    th.y - th.radius,
                )
            } else {
                (
                    th.x - th.radius,
                    th.y - th.radius,
                    th.x + th.radius,
                    th.y + th.radius,
                )
            };
            let s1 = point_on_divline_side(tx1, ty1, trace_x, trace_y, trace_dx, trace_dy);
            let s2 = point_on_divline_side(tx2, ty2, trace_x, trace_y, trace_dx, trace_dy);
            if s1 == s2 {
                continue;
            }
            let frac = intercept_vector(
                DivLine {
                    x: trace_x,
                    y: trace_y,
                    dx: trace_dx,
                    dy: trace_dy,
                },
                DivLine {
                    x: tx1,
                    y: ty1,
                    dx: tx2 - tx1,
                    dy: ty2 - ty1,
                },
            );
            if frac >= Fixed::ZERO {
                intercepts.push(Intercept {
                    frac,
                    is_line: false,
                    line_idx: 0,
                    mobj_id: Some(tid),
                });
            }
        }
    }

    intercepts.retain(|inc| inc.frac <= Fixed::ONE);
    intercepts.sort_by_key(|inc| inc.frac);
    intercepts
}

#[derive(Copy, Clone, Debug)]
pub enum UseAttempt {
    Activated(usize, usize),
    BlockedWall,
    None,
}

pub fn use_lines(level: &mut Level, user_id: MobjId) -> UseAttempt {
    let Some(user) = level.mobjs.get(user_id) else {
        return UseAttempt::None;
    };
    let x1 = user.x;
    let y1 = user.y;
    let x2 = x1 + USERANGE * user.angle.cos();
    let y2 = y1 + USERANGE * user.angle.sin();

    let intercepts = path_traverse(level, x1, y1, x2, y2, true, false);
    for inc in intercepts {
        if !inc.is_line {
            continue;
        }
        let ld = &level.map.linedefs[inc.line_idx];
        if ld.special == 0 {
            let op = line_opening(&level.map, inc.line_idx);
            if op.open_range <= Fixed::ZERO {
                return UseAttempt::BlockedWall;
            }
            continue;
        }
        let side = point_on_line_side(x1, y1, &level.map, inc.line_idx);
        return UseAttempt::Activated(inc.line_idx, side);
    }
    UseAttempt::None
}

pub fn aim_line_attack(
    level: &mut Level,
    shooter: MobjId,
    angle: Angle,
    distance: Fixed,
) -> Option<(Fixed, MobjId)> {
    let src = level.mobjs.get(shooter)?;
    let shoot_z = src.z + Fixed::from_raw(src.height.raw() >> 1) + Fixed::from_int(8);
    let x1 = src.x;
    let y1 = src.y;
    let x2 = x1 + Fixed::from_int(distance.to_int()) * angle.cos();
    let y2 = y1 + Fixed::from_int(distance.to_int()) * angle.sin();

    let mut top_slope = Fixed::from_raw(100 * Fixed::FRACUNIT / 160);
    let mut bottom_slope = Fixed::from_raw(-100 * Fixed::FRACUNIT / 160);

    let intercepts = path_traverse(level, x1, y1, x2, y2, true, true);
    for inc in intercepts {
        let dist = distance * inc.frac;
        if dist == Fixed::ZERO {
            continue;
        }
        if inc.is_line {
            let ld = &level.map.linedefs[inc.line_idx];
            if (ld.flags & ML_TWOSIDED) == 0 {
                return None;
            }
            let op = line_opening(&level.map, inc.line_idx);
            if op.open_bottom >= op.open_top {
                return None;
            }
            let front = &level.map.sectors[ld.front_sector.unwrap_or(0)];
            let back = &level.map.sectors[ld.back_sector.unwrap_or(0)];
            if front.floor_height != back.floor_height {
                let slope = (op.open_bottom - shoot_z) / dist;
                if slope > bottom_slope {
                    bottom_slope = slope;
                }
            }
            if front.ceiling_height != back.ceiling_height {
                let slope = (op.open_top - shoot_z) / dist;
                if slope < top_slope {
                    top_slope = slope;
                }
            }
            if top_slope <= bottom_slope {
                return None;
            }
        } else if let Some(tid) = inc.mobj_id {
            if tid == shooter {
                continue;
            }
            let Some(th) = level.mobjs.get(tid) else {
                continue;
            };
            if (th.flags & flags::MF_SHOOTABLE) == 0 {
                continue;
            }
            let mut t_top = (th.z + th.height - shoot_z) / dist;
            if t_top < bottom_slope {
                continue;
            }
            let mut t_bot = (th.z - shoot_z) / dist;
            if t_bot > top_slope {
                continue;
            }
            if t_top > top_slope {
                t_top = top_slope;
            }
            if t_bot < bottom_slope {
                t_bot = bottom_slope;
            }
            let aim_slope = Fixed::from_raw((t_top.raw() + t_bot.raw()) / 2);
            return Some((aim_slope, tid));
        }
    }
    None
}

#[derive(Copy, Clone, Debug)]
pub struct HitscanHit {
    pub x: Fixed,
    pub y: Fixed,
    pub z: Fixed,
    pub hit_mobj: Option<MobjId>,
    pub hit_line: Option<usize>,
    pub hit_sky: bool,
    pub shoot_special_lines: [Option<usize>; 8],
    pub shoot_special_count: usize,
}

pub fn line_attack(
    level: &mut Level,
    shooter: MobjId,
    angle: Angle,
    distance: Fixed,
    slope: Fixed,
) -> Option<HitscanHit> {
    let src = level.mobjs.get(shooter)?;
    let shoot_z = src.z + Fixed::from_raw(src.height.raw() >> 1) + Fixed::from_int(8);
    let x1 = src.x;
    let y1 = src.y;
    let dx = Fixed::from_int(distance.to_int()) * angle.cos();
    let dy = Fixed::from_int(distance.to_int()) * angle.sin();
    let x2 = x1 + dx;
    let y2 = y1 + dy;

    let intercepts = path_traverse(level, x1, y1, x2, y2, true, true);
    let mut special_lines = [None; 8];
    let mut special_count = 0usize;

    for inc in intercepts {
        if inc.is_line {
            let ld = &level.map.linedefs[inc.line_idx];
            if ld.special != 0 && special_count < special_lines.len() {
                special_lines[special_count] = Some(inc.line_idx);
                special_count += 1;
            }

            let mut hit_wall = (ld.flags & ML_TWOSIDED) == 0;
            if !hit_wall {
                let op = line_opening(&level.map, inc.line_idx);
                let dist = distance * inc.frac;
                if dist > Fixed::ZERO {
                    let front = &level.map.sectors[ld.front_sector.unwrap_or(0)];
                    let back = &level.map.sectors[ld.back_sector.unwrap_or(0)];
                    if front.floor_height != back.floor_height
                        && (op.open_bottom - shoot_z) / dist > slope
                    {
                        hit_wall = true;
                    }
                    if front.ceiling_height != back.ceiling_height
                        && (op.open_top - shoot_z) / dist < slope
                    {
                        hit_wall = true;
                    }
                }
            }

            if hit_wall {
                let frac = inc.frac - (Fixed::from_int(4) / distance);
                let hx = x1 + dx * frac;
                let hy = y1 + dy * frac;
                let hz = shoot_z + slope * (frac * distance);

                let front_sky = ld
                    .front_sector
                    .map(|s| Some(level.map.sectors[s].ceiling_pic) == level.map.sky_flat)
                    .unwrap_or(false);
                let back_sky = ld
                    .back_sector
                    .map(|s| Some(level.map.sectors[s].ceiling_pic) == level.map.sky_flat)
                    .unwrap_or(false);
                let front_ceil = ld
                    .front_sector
                    .map(|s| level.map.sectors[s].ceiling_height)
                    .unwrap_or(Fixed::ZERO);

                let hit_sky = front_sky && (hz > front_ceil || back_sky);
                return Some(HitscanHit {
                    x: hx,
                    y: hy,
                    z: hz,
                    hit_mobj: None,
                    hit_line: Some(inc.line_idx),
                    hit_sky,
                    shoot_special_lines: special_lines,
                    shoot_special_count: special_count,
                });
            }
        } else if let Some(tid) = inc.mobj_id {
            if tid == shooter {
                continue;
            }
            let Some(th) = level.mobjs.get(tid) else {
                continue;
            };
            if (th.flags & flags::MF_SHOOTABLE) == 0 {
                continue;
            }
            let frac = inc.frac - (Fixed::from_int(4) / distance);
            let hz = shoot_z + slope * (frac * distance);
            if hz > th.z + th.height || hz < th.z {
                continue;
            }
            let frac_hit = inc.frac - (Fixed::from_int(10) / distance);
            let hx = x1 + dx * frac_hit;
            let hy = y1 + dy * frac_hit;
            let hz = shoot_z + slope * (frac_hit * distance);
            return Some(HitscanHit {
                x: hx,
                y: hy,
                z: hz,
                hit_mobj: Some(tid),
                hit_line: None,
                hit_sky: false,
                shoot_special_lines: special_lines,
                shoot_special_count: special_count,
            });
        }
    }

    if special_count > 0 {
        Some(HitscanHit {
            x: x2,
            y: y2,
            z: shoot_z,
            hit_mobj: None,
            hit_line: None,
            hit_sky: true,
            shoot_special_lines: special_lines,
            shoot_special_count: special_count,
        })
    } else {
        None
    }
}

pub fn check_sight(level: &mut Level, src: MobjId, dst: MobjId) -> bool {
    let (Some(s1), Some(s2)) = (level.mobjs.get(src), level.mobjs.get(dst)) else {
        return false;
    };
    let num_sectors = level.map.sectors.len();
    if num_sectors > 0 && !level.reject.is_empty() {
        let pnum = s1.sector * num_sectors + s2.sector;
        let byte_idx = pnum >> 3;
        if let Some(&b) = level.reject.get(byte_idx) {
            if (b & (1 << (pnum & 7))) != 0 {
                return false;
            }
        }
    }

    let sight_z_start = s1.z + s1.height - Fixed::from_raw(s1.height.raw() >> 2);
    let mut top_slope = s2.z + s2.height - sight_z_start;
    let mut bottom_slope = s2.z - sight_z_start;
    let sx = s1.x;
    let sy = s1.y;
    let tx = s2.x;
    let ty = s2.y;
    let sdx = tx - sx;
    let sdy = ty - sy;

    level.valid_count = level.valid_count.wrapping_add(1);
    let vc = level.valid_count;

    if level.map.nodes.is_empty() {
        return cross_subsector(
            level,
            0,
            sx,
            sy,
            tx,
            ty,
            sdx,
            sdy,
            sight_z_start,
            &mut top_slope,
            &mut bottom_slope,
            vc,
        );
    }

    let root = (level.map.nodes.len() - 1) as u16;
    cross_bsp_node(
        level,
        root,
        sx,
        sy,
        tx,
        ty,
        sdx,
        sdy,
        sight_z_start,
        &mut top_slope,
        &mut bottom_slope,
        vc,
    )
}

#[allow(clippy::too_many_arguments)]
fn cross_bsp_node(
    level: &mut Level,
    bsp_num: u16,
    sx: Fixed,
    sy: Fixed,
    tx: Fixed,
    ty: Fixed,
    sdx: Fixed,
    sdy: Fixed,
    sight_z_start: Fixed,
    top_slope: &mut Fixed,
    bottom_slope: &mut Fixed,
    vc: usize,
) -> bool {
    if (bsp_num & NF_SUBSECTOR) != 0 {
        let ss = (bsp_num & !NF_SUBSECTOR) as usize;
        return cross_subsector(
            level,
            ss,
            sx,
            sy,
            tx,
            ty,
            sdx,
            sdy,
            sight_z_start,
            top_slope,
            bottom_slope,
            vc,
        );
    }

    let node = level.map.nodes[bsp_num as usize];
    let mut side = point_on_divline_side(sx, sy, node.x, node.y, node.dx, node.dy);
    if side == 2 {
        side = 0;
    }
    let side_u = side as usize;
    if !cross_bsp_node(
        level,
        node.children[side_u],
        sx,
        sy,
        tx,
        ty,
        sdx,
        sdy,
        sight_z_start,
        top_slope,
        bottom_slope,
        vc,
    ) {
        return false;
    }
    if side == point_on_divline_side(tx, ty, node.x, node.y, node.dx, node.dy) {
        return true;
    }
    cross_bsp_node(
        level,
        node.children[side_u ^ 1],
        sx,
        sy,
        tx,
        ty,
        sdx,
        sdy,
        sight_z_start,
        top_slope,
        bottom_slope,
        vc,
    )
}

#[allow(clippy::too_many_arguments)]
fn cross_subsector(
    level: &mut Level,
    ss_idx: usize,
    sx: Fixed,
    sy: Fixed,
    tx: Fixed,
    ty: Fixed,
    sdx: Fixed,
    sdy: Fixed,
    sight_z_start: Fixed,
    top_slope: &mut Fixed,
    bottom_slope: &mut Fixed,
    vc: usize,
) -> bool {
    let ss = level.map.subsectors[ss_idx];
    for seg_idx in ss.first_seg..ss.first_seg + ss.num_segs {
        let seg = level.map.segs[seg_idx];
        let line_idx = seg.linedef;
        if level.map.linedefs[line_idx].valid_count == vc {
            continue;
        }
        level.map.linedefs[line_idx].valid_count = vc;

        let ld = &level.map.linedefs[line_idx];
        let v1 = level.map.vertexes[ld.v1];
        let v2 = level.map.vertexes[ld.v2];

        let s1 = point_on_divline_side(v1.x, v1.y, sx, sy, sdx, sdy);
        let s2 = point_on_divline_side(v2.x, v2.y, sx, sy, sdx, sdy);
        if s1 == s2 {
            continue;
        }
        let l1 = point_on_divline_side(sx, sy, v1.x, v1.y, ld.dx, ld.dy);
        let l2 = point_on_divline_side(tx, ty, v1.x, v1.y, ld.dx, ld.dy);
        if l1 == l2 {
            continue;
        }
        if (ld.flags & ML_TWOSIDED) == 0 {
            return false;
        }

        let front = &level.map.sectors[seg.front_sector];
        let back = &level.map.sectors[seg.back_sector.unwrap_or(seg.front_sector)];
        if front.floor_height == back.floor_height && front.ceiling_height == back.ceiling_height {
            continue;
        }
        let open_top = front.ceiling_height.min(back.ceiling_height);
        let open_bottom = front.floor_height.max(back.floor_height);
        if open_bottom >= open_top {
            return false;
        }

        let frac = intercept_vector(
            DivLine {
                x: sx,
                y: sy,
                dx: sdx,
                dy: sdy,
            },
            DivLine {
                x: v1.x,
                y: v1.y,
                dx: ld.dx,
                dy: ld.dy,
            },
        );
        if frac == Fixed::ZERO {
            continue;
        }
        if front.floor_height != back.floor_height {
            let slope = (open_bottom - sight_z_start) / frac;
            if slope > *bottom_slope {
                *bottom_slope = slope;
            }
        }
        if front.ceiling_height != back.ceiling_height {
            let slope = (open_top - sight_z_start) / frac;
            if slope < *top_slope {
                *top_slope = slope;
            }
        }
        if *top_slope <= *bottom_slope {
            return false;
        }
    }
    true
}
