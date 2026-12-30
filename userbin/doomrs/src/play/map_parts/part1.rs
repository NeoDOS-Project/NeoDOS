pub const ML_BLOCKING: u16 = 1;
pub const ML_BLOCKMONSTERS: u16 = 2;
pub const ML_TWOSIDED: u16 = 4;
const MAP_BLOCK_SHIFT: i32 = 23; // 128 map units * FRACUNIT (1 << 7 << 16)
const MAP_BLOCK_SIZE: i32 = 128;
const USERANGE: Fixed = Fixed::from_int(64);
const MAX_STEP: Fixed = Fixed::from_int(24);

#[derive(Copy, Clone, Debug)]
pub struct LineOpening {
    pub open_top: Fixed,
    pub open_bottom: Fixed,
    pub open_range: Fixed,
    pub low_floor: Fixed,
}

pub fn line_opening(map: &RenderMap, line_idx: usize) -> LineOpening {
    let ld = &map.linedefs[line_idx];
    let (Some(front_idx), Some(back_idx)) = (ld.front_sector, ld.back_sector) else {
        return LineOpening {
            open_top: Fixed::ZERO,
            open_bottom: Fixed::ZERO,
            open_range: Fixed::ZERO,
            low_floor: Fixed::ZERO,
        };
    };
    let front = &map.sectors[front_idx];
    let back = &map.sectors[back_idx];
    let open_top = front.ceiling_height.min(back.ceiling_height);
    let (open_bottom, low_floor) = if front.floor_height > back.floor_height {
        (front.floor_height, back.floor_height)
    } else {
        (back.floor_height, front.floor_height)
    };
    LineOpening {
        open_top,
        open_bottom,
        open_range: open_top - open_bottom,
        low_floor,
    }
}

#[inline]
pub fn point_on_line_side(x: Fixed, y: Fixed, map: &RenderMap, line_idx: usize) -> usize {
    let ld = &map.linedefs[line_idx];
    let v1 = map.vertexes[ld.v1];
    if ld.dx == Fixed::ZERO {
        return usize::from(if x <= v1.x {
            ld.dy > Fixed::ZERO
        } else {
            ld.dy < Fixed::ZERO
        });
    }
    if ld.dy == Fixed::ZERO {
        return usize::from(if y <= v1.y {
            ld.dx < Fixed::ZERO
        } else {
            ld.dx > Fixed::ZERO
        });
    }
    let left = (ld.dy.raw() as i64) * ((x - v1.x).raw() as i64);
    let right = ((y - v1.y).raw() as i64) * (ld.dx.raw() as i64);
    usize::from(right >= left)
}

#[inline]
fn point_on_divline_side(x: Fixed, y: Fixed, lx: Fixed, ly: Fixed, dx: Fixed, dy: Fixed) -> i32 {
    if dx == Fixed::ZERO {
        if x == lx {
            return 2;
        }
        return i32::from(if x <= lx {
            dy > Fixed::ZERO
        } else {
            dy < Fixed::ZERO
        });
    }
    if dy == Fixed::ZERO {
        if y == ly {
            return 2;
        }
        return i32::from(if y <= ly {
            dx < Fixed::ZERO
        } else {
            dx > Fixed::ZERO
        });
    }
    let left = (dy.raw() as i64) * ((x - lx).raw() as i64);
    let right = ((y - ly).raw() as i64) * (dx.raw() as i64);
    if right == left {
        2
    } else if right < left {
        0
    } else {
        1
    }
}

/// Returns 0 (front), 1 (back), or -1 (straddling).
pub fn box_on_line_side(bbox: &BBox, map: &RenderMap, line_idx: usize) -> i32 {
    let ld = &map.linedefs[line_idx];
    let v1 = map.vertexes[ld.v1];
    let (p1, p2) = if ld.dx == Fixed::ZERO {
        (
            usize::from(bbox.right < v1.x) ^ usize::from(ld.dy < Fixed::ZERO),
            usize::from(bbox.left < v1.x) ^ usize::from(ld.dy < Fixed::ZERO),
        )
    } else if ld.dy == Fixed::ZERO {
        (
            usize::from(bbox.top > v1.y) ^ usize::from(ld.dx < Fixed::ZERO),
            usize::from(bbox.bottom > v1.y) ^ usize::from(ld.dx < Fixed::ZERO),
        )
    } else if (ld.dx.raw() ^ ld.dy.raw()) >= 0 {
        (
            point_on_line_side(bbox.left, bbox.top, map, line_idx),
            point_on_line_side(bbox.right, bbox.bottom, map, line_idx),
        )
    } else {
        (
            point_on_line_side(bbox.right, bbox.top, map, line_idx),
            point_on_line_side(bbox.left, bbox.bottom, map, line_idx),
        )
    };
    if p1 == p2 {
        p1 as i32
    } else {
        -1
    }
}

#[derive(Debug)]
pub struct MoveCheck {
    pub ok: bool,
    pub floor_z: Fixed,
    pub ceiling_z: Fixed,
    pub dropoff_z: Fixed,
    pub float_ok: bool,
    pub spec_hit: Vec<usize>,
    pub pickups: Vec<MobjId>,
    pub hit_thing: Option<MobjId>,
}

pub fn check_position(level: &mut Level, id: MobjId, x: Fixed, y: Fixed) -> MoveCheck {
    let Some(mover) = level.mobjs.get(id).cloned() else {
        return MoveCheck {
            ok: false,
            floor_z: Fixed::ZERO,
            ceiling_z: Fixed::ZERO,
            dropoff_z: Fixed::ZERO,
            float_ok: false,
            spec_hit: Vec::new(),
            pickups: Vec::new(),
            hit_thing: None,
        };
    };

    let ss = level.map.point_in_subsector(x, y);
    let sec_idx = level.map.subsectors.get(ss).map(|s| s.sector).unwrap_or(0);
    let (base_floor, base_ceiling) = level
        .map
        .sectors
        .get(sec_idx)
        .map(|s| (s.floor_height, s.ceiling_height))
        .unwrap_or((Fixed::ZERO, Fixed::ZERO));

    let mut check = MoveCheck {
        ok: true,
        floor_z: base_floor,
        ceiling_z: base_ceiling,
        dropoff_z: base_floor,
        float_ok: false,
        spec_hit: Vec::new(),
        pickups: Vec::new(),
        hit_thing: None,
    };

    if (mover.flags & flags::MF_NOCLIP) != 0 {
        return check;
    }

    let mover_is_missile = (mover.flags & flags::MF_MISSILE) != 0;
    let mover_can_pickup = (mover.flags & flags::MF_PICKUP) != 0;

    for (other_id, other) in level.mobjs.iter() {
        if other_id == id
            || (other.flags & (flags::MF_SOLID | flags::MF_SPECIAL | flags::MF_SHOOTABLE)) == 0
        {
            continue;
        }
        let block_dist = other.radius + mover.radius;
        if (other.x - x).abs() >= block_dist || (other.y - y).abs() >= block_dist {
            continue;
        }

        if mover_is_missile {
            if mover.z > other.z + other.height || mover.z + mover.height < other.z {
                continue;
            }
            if mover.target == Some(other_id) {
                continue;
            }
            if (other.flags & flags::MF_SHOOTABLE) != 0 {
                check.ok = false;
                check.hit_thing = Some(other_id);
                return check;
            }
            continue;
        }

        let solid = (other.flags & flags::MF_SOLID) != 0;
        if mover_can_pickup && (other.flags & flags::MF_SPECIAL) != 0 {
            check.pickups.push(other_id);
        }
        if solid {
            check.ok = false;
            check.hit_thing = Some(other_id);
            return check;
        }
    }

    let bbox = BBox {
        left: x - mover.radius,
        right: x + mover.radius,
        bottom: y - mover.radius,
        top: y + mover.radius,
    };

    level.valid_count = level.valid_count.wrapping_add(1);
    let vc = level.valid_count;
    let org_x = Fixed::from_int(level.blockmap.origin_x as i32);
    let org_y = Fixed::from_int(level.blockmap.origin_y as i32);

    let bx0 = (((bbox.left - org_x).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.width.saturating_sub(1));
    let bx1 = (((bbox.right - org_x).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.width.saturating_sub(1));
    let by0 = (((bbox.bottom - org_y).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.height.saturating_sub(1));
    let by1 = (((bbox.top - org_y).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.height.saturating_sub(1));

    if level.blockmap.width > 0 && level.blockmap.height > 0 {
        for by in by0..=by1 {
            for bx in bx0..=bx1 {
                let cell = &level.blockmap.cells[by * level.blockmap.width + bx];
                for &line_idx_u16 in cell {
                    let line_idx = line_idx_u16 as usize;
                    if level.map.linedefs[line_idx].valid_count == vc {
                        continue;
                    }
                    level.map.linedefs[line_idx].valid_count = vc;

                    let ld = &level.map.linedefs[line_idx];
                    if bbox.right <= ld.bbox.left
                        || bbox.left >= ld.bbox.right
                        || bbox.top <= ld.bbox.bottom
                        || bbox.bottom >= ld.bbox.top
                    {
                        continue;
                    }
                    if box_on_line_side(&bbox, &level.map, line_idx) != -1 {
                        continue;
                    }
                    if ld.back_sector.is_none() {
                        check.ok = false;
                        return check;
                    }
                    if !mover_is_missile {
                        if (ld.flags & ML_BLOCKING) != 0 {
                            check.ok = false;
                            return check;
                        }
                        if !mover.is_player && (ld.flags & ML_BLOCKMONSTERS) != 0 {
                            check.ok = false;
                            return check;
                        }
                    }

                    let opening = line_opening(&level.map, line_idx);
                    if opening.open_top < check.ceiling_z {
                        check.ceiling_z = opening.open_top;
                    }
                    if opening.open_bottom > check.floor_z {
                        check.floor_z = opening.open_bottom;
                    }
                    if opening.low_floor < check.dropoff_z {
                        check.dropoff_z = opening.low_floor;
                    }
                    if ld.special != 0 {
                        check.spec_hit.push(line_idx);
                    }
                }
            }
        }
    }

    check
}

pub fn check_missile_hit_sky(level: &Level, id: MobjId, x: Fixed, y: Fixed) -> bool {
    let Some(mo) = level.mobjs.get(id) else {
        return false;
    };
    let bbox = BBox {
        left: x - mo.radius,
        right: x + mo.radius,
        bottom: y - mo.radius,
        top: y + mo.radius,
    };
    let org_x = Fixed::from_int(level.blockmap.origin_x as i32);
    let org_y = Fixed::from_int(level.blockmap.origin_y as i32);
    if level.blockmap.width == 0 || level.blockmap.height == 0 {
        return false;
    }
    let bx0 = (((bbox.left - org_x).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.width - 1);
    let bx1 = (((bbox.right - org_x).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.width - 1);
    let by0 = (((bbox.bottom - org_y).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.height - 1);
    let by1 = (((bbox.top - org_y).raw() >> MAP_BLOCK_SHIFT).max(0) as usize)
        .min(level.blockmap.height - 1);

    for by in by0..=by1 {
        for bx in bx0..=bx1 {
            for &line_idx_u16 in &level.blockmap.cells[by * level.blockmap.width + bx] {
                let line_idx = line_idx_u16 as usize;
                let ld = &level.map.linedefs[line_idx];
                if box_on_line_side(&bbox, &level.map, line_idx) != -1 {
                    continue;
                }
                if let Some(back_sec) = ld.back_sector {
                    if Some(level.map.sectors[back_sec].ceiling_pic) == level.map.sky_flat
                        && mo.z >= level.map.sectors[back_sec].ceiling_height
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[derive(Default, Debug)]
pub struct TryMoveResult {
    pub moved: bool,
    pub float_ok: bool,
    pub spec_hit: Vec<usize>,
    pub crossed_lines: Vec<(usize, usize)>,
    pub pickups: Vec<MobjId>,
    pub hit_thing: Option<MobjId>,
}

pub fn try_move(level: &mut Level, id: MobjId, x: Fixed, y: Fixed) -> TryMoveResult {
    let Some(mo) = level.mobjs.get(id).cloned() else {
        return TryMoveResult::default();
    };

    let check = check_position(level, id, x, y);
    if !check.ok {
        return TryMoveResult {
            moved: false,
            hit_thing: check.hit_thing,
            spec_hit: check.spec_hit,
            ..Default::default()
        };
    }

    let mut float_ok = false;
    if (mo.flags & flags::MF_NOCLIP) == 0 {
        if check.ceiling_z - check.floor_z < mo.height {
            return TryMoveResult {
                spec_hit: check.spec_hit,
                ..Default::default()
            };
        }
        float_ok = true;
        if (mo.flags & flags::MF_TELEPORT) == 0 && check.ceiling_z - mo.z < mo.height {
            return TryMoveResult {
                float_ok,
                spec_hit: check.spec_hit,
                ..Default::default()
            };
        }
        if (mo.flags & flags::MF_TELEPORT) == 0 && check.floor_z - mo.z > MAX_STEP {
            return TryMoveResult {
                float_ok,
                spec_hit: check.spec_hit,
                ..Default::default()
            };
        }
        if (mo.flags & (flags::MF_DROPOFF | flags::MF_FLOAT)) == 0
            && check.floor_z - check.dropoff_z > MAX_STEP
        {
            return TryMoveResult {
                float_ok,
                spec_hit: check.spec_hit,
                ..Default::default()
            };
        }
    }

    let old_x = mo.x;
    let old_y = mo.y;
    let ss = level.map.point_in_subsector(x, y);
    let sec = level.map.subsectors.get(ss).map(|s| s.sector).unwrap_or(0);

    if let Some(m) = level.mobjs.get_mut(id) {
        m.x = x;
        m.y = y;
        m.floor_z = check.floor_z;
        m.ceiling_z = check.ceiling_z;
        m.subsector = ss;
        m.sector = sec;
    }

    let mut crossed_lines = Vec::new();
    if (mo.flags & (flags::MF_TELEPORT | flags::MF_NOCLIP)) == 0 {
        for &line_idx in check.spec_hit.iter().rev() {
            let side = point_on_line_side(x, y, &level.map, line_idx);
            let old_side = point_on_line_side(old_x, old_y, &level.map, line_idx);
            if side != old_side {
                crossed_lines.push((line_idx, old_side));
            }
        }
    }

    TryMoveResult {
        moved: true,
        float_ok,
        spec_hit: check.spec_hit,
        crossed_lines,
        pickups: check.pickups,
        hit_thing: None,
    }
}

pub fn teleport_move(level: &mut Level, id: MobjId, x: Fixed, y: Fixed) -> bool {
    let Some(mover) = level.mobjs.get(id).cloned() else {
        return false;
    };
    let is_player = mover.is_player;
    let mut stomps = Vec::new();

    for (other_id, other) in level.mobjs.iter() {
        if other_id == id || (other.flags & flags::MF_SHOOTABLE) == 0 {
            continue;
        }
        let dist = other.radius + mover.radius;
        if (other.x - x).abs() < dist && (other.y - y).abs() < dist {
            if !is_player {
                return false;
            }
            stomps.push(other_id);
        }
    }

    for victim in stomps {
        if let Some(m) = level.mobjs.get_mut(victim) {
            m.health = 0;
        }
    }

    let ss = level.map.point_in_subsector(x, y);
    let sec = level.map.subsectors.get(ss).map(|s| s.sector).unwrap_or(0);
    let (fz, cz) = level
        .map
        .sectors
        .get(sec)
        .map(|s| (s.floor_height, s.ceiling_height))
        .unwrap_or((Fixed::ZERO, Fixed::ZERO));
    if let Some(m) = level.mobjs.get_mut(id) {
        m.x = x;
        m.y = y;
        m.z = fz;
        m.floor_z = fz;
        m.ceiling_z = cz;
        m.subsector = ss;
        m.sector = sec;
    }
    true
}

pub fn slide_move(level: &mut Level, id: MobjId) -> TryMoveResult {
    let mut combined = TryMoveResult::default();
    let Some((start_x, start_y, mom_x, mom_y, radius, height, z)) = level
        .mobjs
        .get(id)
        .map(|m| (m.x, m.y, m.mom_x, m.mom_y, m.radius, m.height, m.z))
    else {
        return combined;
    };

    let mut tx_move = mom_x;
    let mut ty_move = mom_y;

    for _ in 0..2 {
        let Some((cur_x, cur_y)) = level.mobjs.get(id).map(|m| (m.x, m.y)) else {
            return combined;
        };
        let (lead_x, trail_x) = if tx_move > Fixed::ZERO {
            (cur_x + radius, cur_x - radius)
        } else {
            (cur_x - radius, cur_x + radius)
        };
        let (lead_y, trail_y) = if ty_move > Fixed::ZERO {
            (cur_y + radius, cur_y - radius)
        } else {
            (cur_y - radius, cur_y + radius)
        };

        let mut best_frac = Fixed::from_raw(Fixed::FRACUNIT + 1);
        let mut best_line: Option<usize> = None;

        for (sx, sy) in [(lead_x, lead_y), (trail_x, lead_y), (lead_x, trail_y)] {
            let intercepts = path_traverse(level, sx, sy, sx + tx_move, sy + ty_move, true, false);
            for inc in intercepts {
                if !inc.is_line || inc.frac >= best_frac {
                    continue;
                }
                let ld = &level.map.linedefs[inc.line_idx];
                let blocks = if (ld.flags & ML_TWOSIDED) == 0 {
                    point_on_line_side(cur_x, cur_y, &level.map, inc.line_idx) == 0
                } else {
                    let op = line_opening(&level.map, inc.line_idx);
                    op.open_range < height
                        || op.open_top - z < height
                        || op.open_bottom - z > MAX_STEP
                };
                if blocks {
                    best_frac = inc.frac;
                    best_line = Some(inc.line_idx);
                    break;
                }
            }
        }

        let Some(hit_line) = best_line else {
            break;
        };

        let nudged_frac = best_frac - Fixed::from_raw(0x800);
        if nudged_frac > Fixed::ZERO {
            let res = try_move(
                level,
                id,
                cur_x + tx_move * nudged_frac,
                cur_y + ty_move * nudged_frac,
            );
            combined.crossed_lines.extend(res.crossed_lines);
            combined.pickups.extend(res.pickups);
            if res.moved {
                combined.moved = true;
            } else {
                break;
            }
        }

        let rem =
            (Fixed::ONE - (nudged_frac + Fixed::from_raw(0x800))).clamp(Fixed::ZERO, Fixed::ONE);
        if rem == Fixed::ZERO {
            return combined;
        }
        tx_move = tx_move * rem;
        ty_move = ty_move * rem;

        let ld = &level.map.linedefs[hit_line];
        if ld.dy == Fixed::ZERO {
            ty_move = Fixed::ZERO;
        } else if ld.dx == Fixed::ZERO {
            tx_move = Fixed::ZERO;
        } else {
            let side = point_on_line_side(cur_x, cur_y, &level.map, hit_line);
            let mut line_angle = point_to_angle(ld.dx, ld.dy);
            if side == 1 {
                line_angle += Angle::ANG180;
            }
            let move_angle = point_to_angle(tx_move, ty_move);
            let mut delta = move_angle - line_angle;
            if delta > Angle::ANG180 {
                delta += Angle::ANG180;
            }
            let movelen = aprox_distance(tx_move, ty_move);
            let newlen = movelen * delta.cos();
            tx_move = newlen * line_angle.cos();
            ty_move = newlen * line_angle.sin();
        }

        let Some((nx, ny)) = level.mobjs.get(id).map(|m| (m.x, m.y)) else {
            return combined;
        };
        let res = try_move(level, id, nx + tx_move, ny + ty_move);
        combined.crossed_lines.extend(res.crossed_lines);
        combined.pickups.extend(res.pickups);
        if res.moved {
            combined.moved = true;
            return combined;
        }
    }

    // Fallback stairstep along individual axes so corners never snag.
    let (cx, cy) = level
        .mobjs
        .get(id)
        .map(|m| (m.x, m.y))
        .unwrap_or((start_x, start_y));
    let y_res = try_move(level, id, cx, cy + mom_y);
    combined.crossed_lines.extend(y_res.crossed_lines);
    combined.pickups.extend(y_res.pickups);
    if y_res.moved {
        combined.moved = true;
        return combined;
    }
    let x_res = try_move(level, id, cx + mom_x, cy);
    combined.crossed_lines.extend(x_res.crossed_lines);
    combined.pickups.extend(x_res.pickups);
    combined.moved |= x_res.moved;
    combined
}

#[derive(Copy, Clone, Debug)]
pub struct Intercept {
    pub frac: Fixed,
    pub is_line: bool,
    pub line_idx: usize,
    pub mobj_id: Option<MobjId>,
}

#[derive(Copy, Clone, Debug)]
struct DivLine {
    x: Fixed,
    y: Fixed,
    dx: Fixed,
    dy: Fixed,
}

fn intercept_vector(v2: DivLine, v1: DivLine) -> Fixed {
    let den =
        (Fixed::from_raw(v1.dy.raw() >> 8) * v2.dx) - (Fixed::from_raw(v1.dx.raw() >> 8) * v2.dy);
    if den == Fixed::ZERO {
        return Fixed::ZERO;
    }
    let num = (Fixed::from_raw((v1.x - v2.x).raw() >> 8) * v1.dy)
        + (Fixed::from_raw((v2.y - v1.y).raw() >> 8) * v1.dx);
    num / den
}
