
pub fn activate_shoot_line(
    level: &mut Level,
    shooter: MobjId,
    line_idx: usize,
    sound: &mut dyn SoundBackend,
) {
    let is_player = level.mobjs.get(shooter).is_some_and(|m| m.is_player);
    let special = level.map.linedefs[line_idx].special;
    if !is_player && special != 46 {
        return;
    }
    match special {
        24 => {
            do_floor(level, line_idx, FloorKind::RaiseToLowestCeiling, sound);
            change_switch_texture(level, line_idx, false, sound);
        }
        46 => {
            do_door(level, line_idx, DoorKind::Open, sound);
            change_switch_texture(level, line_idx, true, sound);
        }
        47 => {
            do_plat(level, line_idx, PlatKind::RaiseToNearestAndChange, 0, sound);
            change_switch_texture(level, line_idx, false, sound);
        }
        _ => {}
    }
}

fn do_door(
    level: &mut Level,
    line_idx: usize,
    kind: DoorKind,
    sound: &mut dyn SoundBackend,
) -> bool {
    let tag = level.map.linedefs[line_idx].tag;
    let mut started = false;

    for sec in sectors_by_tag(&level.map, tag) {
        if level.active_sector_thinker[sec] {
            continue;
        }
        started = true;
        level.active_sector_thinker[sec] = true;

        let (speed, direction, sfx) = match kind {
            DoorKind::BlazeClose => (VDOOR_SPEED * Fixed::from_int(4), -1, SfxId::BlazeClose),
            DoorKind::Close => (VDOOR_SPEED, -1, SfxId::DoorClose),
            DoorKind::Close30ThenOpen => (VDOOR_SPEED, -1, SfxId::DoorClose),
            DoorKind::BlazeRaise | DoorKind::BlazeOpen => {
                (VDOOR_SPEED * Fixed::from_int(4), 1, SfxId::BlazeOpen)
            }
            DoorKind::Normal | DoorKind::Open | DoorKind::RaiseIn5Mins => {
                (VDOOR_SPEED, 1, SfxId::DoorOpen)
            }
        };
        sound.play_sfx(sfx, 127, 128);
        let top_height = find_lowest_ceiling_surrounding(&level.map, sec) - Fixed::from_int(4);
        level.thinkers.push(SectorThinker::Door {
            sector: sec,
            kind,
            top_height,
            speed,
            direction,
            top_wait: VDOOR_WAIT,
            top_countdown: 0,
        });
    }
    started
}

fn do_plat(
    level: &mut Level,
    line_idx: usize,
    kind: PlatKind,
    amount: i32,
    sound: &mut dyn SoundBackend,
) -> bool {
    let tag = level.map.linedefs[line_idx].tag;
    if kind == PlatKind::PerpetualRaise {
        for th in &mut level.thinkers {
            if let SectorThinker::Plat {
                tag: p_tag,
                status,
                old_status,
                ..
            } = th
            {
                if *p_tag == tag && *status == PlatStatus::InStasis {
                    *status = *old_status;
                }
            }
        }
    }

    let front_floor_pic = level.map.linedefs[line_idx]
        .front_sector
        .map(|s| level.map.sectors[s].floor_pic)
        .unwrap_or(0);
    let mut started = false;

    for sec in sectors_by_tag(&level.map, tag) {
        if level.active_sector_thinker[sec] {
            continue;
        }
        started = true;
        level.active_sector_thinker[sec] = true;
        let cur_floor = level.map.sectors[sec].floor_height;

        let (speed, low, high, wait, status) = match kind {
            PlatKind::RaiseToNearestAndChange => {
                level.map.sectors[sec].floor_pic = front_floor_pic;
                level.map.sectors[sec].special = 0;
                sound.play_sfx(SfxId::FloorMove, 127, 128);
                (
                    PLAT_SPEED / Fixed::from_int(2),
                    cur_floor,
                    find_next_highest_floor(&level.map, sec, cur_floor),
                    0,
                    PlatStatus::Up,
                )
            }
            PlatKind::RaiseAndChange => {
                level.map.sectors[sec].floor_pic = front_floor_pic;
                sound.play_sfx(SfxId::FloorMove, 127, 128);
                (
                    PLAT_SPEED / Fixed::from_int(2),
                    cur_floor,
                    cur_floor + Fixed::from_int(amount),
                    0,
                    PlatStatus::Up,
                )
            }
            PlatKind::DownWaitUpStay | PlatKind::BlazeDWUS => {
                let spd = if kind == PlatKind::BlazeDWUS {
                    PLAT_SPEED * Fixed::from_int(8)
                } else {
                    PLAT_SPEED * Fixed::from_int(4)
                };
                let lo = find_lowest_floor_surrounding(&level.map, sec).min(cur_floor);
                sound.play_sfx(SfxId::PlatformStart, 127, 128);
                (spd, lo, cur_floor, 35 * PLAT_WAIT, PlatStatus::Down)
            }
            PlatKind::PerpetualRaise => {
                let lo = find_lowest_floor_surrounding(&level.map, sec).min(cur_floor);
                let hi = find_highest_floor_surrounding(&level.map, sec).max(cur_floor);
                sound.play_sfx(SfxId::PlatformStart, 127, 128);
                (PLAT_SPEED, lo, hi, 35 * PLAT_WAIT, PlatStatus::Down)
            }
        };

        level.thinkers.push(SectorThinker::Plat {
            sector: sec,
            tag,
            kind,
            speed,
            low,
            high,
            wait,
            count: 0,
            status,
            old_status: status,
            crush: false,
        });
    }

    started
}

fn stop_plat(level: &mut Level, tag: i16) {
    for th in &mut level.thinkers {
        if let SectorThinker::Plat {
            tag: p_tag,
            status,
            old_status,
            ..
        } = th
        {
            if *p_tag == tag && *status != PlatStatus::InStasis {
                *old_status = *status;
                *status = PlatStatus::InStasis;
            }
        }
    }
}

fn do_floor(
    level: &mut Level,
    line_idx: usize,
    kind: FloorKind,
    sound: &mut dyn SoundBackend,
) -> bool {
    let tag = level.map.linedefs[line_idx].tag;
    let front_sec_idx = level.map.linedefs[line_idx].front_sector;
    let mut started = false;

    for sec in sectors_by_tag(&level.map, tag) {
        if level.active_sector_thinker[sec] {
            continue;
        }
        started = true;
        level.active_sector_thinker[sec] = true;
        let cur_floor = level.map.sectors[sec].floor_height;
        let mut crush = false;
        let mut new_special = level.map.sectors[sec].special;
        let mut texture = level.map.sectors[sec].floor_pic;

        let (direction, speed, dest_height) = match kind {
            FloorKind::LowerToHighest => (
                -1,
                FLOOR_SPEED,
                find_highest_floor_surrounding(&level.map, sec),
            ),
            FloorKind::LowerToLowest => (
                -1,
                FLOOR_SPEED,
                find_lowest_floor_surrounding(&level.map, sec),
            ),
            FloorKind::TurboLower => {
                let mut h = find_highest_floor_surrounding(&level.map, sec);
                if h != cur_floor {
                    h += Fixed::from_int(8);
                }
                (-1, FLOOR_SPEED * Fixed::from_int(4), h)
            }
            FloorKind::RaiseToLowestCeiling => {
                let c = find_lowest_ceiling_surrounding(&level.map, sec);
                (1, FLOOR_SPEED, c.min(level.map.sectors[sec].ceiling_height))
            }
            FloorKind::RaiseCrush => {
                crush = true;
                let c = find_lowest_ceiling_surrounding(&level.map, sec) - Fixed::from_int(8);
                (1, FLOOR_SPEED, c.min(level.map.sectors[sec].ceiling_height))
            }
            FloorKind::RaiseToNearest => (
                1,
                FLOOR_SPEED,
                find_next_highest_floor(&level.map, sec, cur_floor)
                    .min(level.map.sectors[sec].ceiling_height),
            ),
            FloorKind::RaiseTurbo => (
                1,
                FLOOR_SPEED * Fixed::from_int(4),
                find_next_highest_floor(&level.map, sec, cur_floor),
            ),
            FloorKind::Raise24 => (1, FLOOR_SPEED, cur_floor + Fixed::from_int(24)),
            FloorKind::Raise24AndChange => {
                if let Some(fs) = front_sec_idx {
                    texture = level.map.sectors[fs].floor_pic;
                    new_special = level.map.sectors[fs].special;
                }
                level.map.sectors[sec].floor_pic = texture;
                level.map.sectors[sec].special = new_special;
                (1, FLOOR_SPEED, cur_floor + Fixed::from_int(24))
            }
            FloorKind::Raise512 => (1, FLOOR_SPEED, cur_floor + Fixed::from_int(512)),
            FloorKind::RaiseByTexture => (1, FLOOR_SPEED, cur_floor + Fixed::from_int(24)),
            FloorKind::LowerAndChange => {
                let dest = find_lowest_floor_surrounding(&level.map, sec);
                for adj in adjacent_sectors(&level.map, sec) {
                    if level.map.sectors[adj].floor_height == dest {
                        texture = level.map.sectors[adj].floor_pic;
                        new_special = level.map.sectors[adj].special;
                        break;
                    }
                }
                (-1, FLOOR_SPEED, dest)
            }
        };

        sound.play_sfx(SfxId::FloorMove, 127, 128);
        level.thinkers.push(SectorThinker::Floor {
            sector: sec,
            kind,
            crush,
            direction,
            new_special,
            texture,
            dest_height,
            speed,
        });
    }

    started
}

fn build_stairs(level: &mut Level, line_idx: usize, step_size: Fixed, speed: Fixed) -> bool {
    let tag = level.map.linedefs[line_idx].tag;
    let mut started = false;

    for mut sec in sectors_by_tag(&level.map, tag) {
        if level.active_sector_thinker[sec] {
            continue;
        }
        started = true;
        let tex = level.map.sectors[sec].floor_pic;
        let mut height = level.map.sectors[sec].floor_height + step_size;
        level.active_sector_thinker[sec] = true;
        level.thinkers.push(SectorThinker::Floor {
            sector: sec,
            kind: FloorKind::RaiseToNearest,
            crush: false,
            direction: 1,
            new_special: level.map.sectors[sec].special,
            texture: tex,
            dest_height: height,
            speed,
        });

        loop {
            let mut next_sec = None;
            for &line in &level.map.sectors[sec].lines {
                let ld = &level.map.linedefs[line];
                if (ld.flags & ML_TWOSIDED) == 0 || ld.front_sector != Some(sec) {
                    continue;
                }
                let Some(back) = ld.back_sector else {
                    continue;
                };
                if level.map.sectors[back].floor_pic == tex && !level.active_sector_thinker[back] {
                    next_sec = Some(back);
                    break;
                }
            }
            let Some(ns) = next_sec else {
                break;
            };
            sec = ns;
            height += step_size;
            level.active_sector_thinker[sec] = true;
            level.thinkers.push(SectorThinker::Floor {
                sector: sec,
                kind: FloorKind::RaiseToNearest,
                crush: false,
                direction: 1,
                new_special: level.map.sectors[sec].special,
                texture: tex,
                dest_height: height,
                speed,
            });
        }
    }

    started
}

fn do_donut(level: &mut Level, line_idx: usize) -> bool {
    let tag = level.map.linedefs[line_idx].tag;
    let mut started = false;
    for sec in sectors_by_tag(&level.map, tag) {
        if level.active_sector_thinker[sec] {
            continue;
        }
        let Some(ring_sec) = adjacent_sectors(&level.map, sec).next() else {
            continue;
        };
        let Some(outer_sec) = adjacent_sectors(&level.map, ring_sec).find(|&s| s != sec) else {
            continue;
        };
        started = true;
        let dest = level.map.sectors[outer_sec].floor_height;
        let tex = level.map.sectors[outer_sec].floor_pic;

        level.active_sector_thinker[ring_sec] = true;
        level.thinkers.push(SectorThinker::Floor {
            sector: ring_sec,
            kind: FloorKind::LowerAndChange,
            crush: false,
            direction: 1,
            new_special: 0,
            texture: tex,
            dest_height: dest,
            speed: FLOOR_SPEED / Fixed::from_int(2),
        });
        level.active_sector_thinker[sec] = true;
        level.thinkers.push(SectorThinker::Floor {
            sector: sec,
            kind: FloorKind::LowerToLowest,
            crush: false,
            direction: -1,
            new_special: 0,
            texture: tex,
            dest_height: dest,
            speed: FLOOR_SPEED / Fixed::from_int(2),
        });
    }
    started
}

fn do_ceiling(level: &mut Level, line_idx: usize, kind: CeilingKind) -> bool {
    let tag = level.map.linedefs[line_idx].tag;
    let mut started = false;

    for th in &mut level.thinkers {
        if let SectorThinker::Ceiling {
            tag: c_tag,
            direction,
            old_direction,
            ..
        } = th
        {
            if *c_tag == tag && *direction == 0 {
                *direction = *old_direction;
            }
        }
    }

    for sec in sectors_by_tag(&level.map, tag) {
        if level.active_sector_thinker[sec] {
            continue;
        }
        started = true;
        level.active_sector_thinker[sec] = true;
        let cur_ceil = level.map.sectors[sec].ceiling_height;
        let cur_floor = level.map.sectors[sec].floor_height;

        let (bottom_height, top_height, speed, crush, direction, silent) = match kind {
            CeilingKind::LowerToFloor => (cur_floor, cur_ceil, CEIL_SPEED, false, -1, false),
            CeilingKind::RaiseToHighest => (
                cur_floor,
                find_highest_ceiling_surrounding(&level.map, sec),
                CEIL_SPEED,
                false,
                1,
                false,
            ),
            CeilingKind::LowerAndCrush => (
                cur_floor + Fixed::from_int(8),
                cur_ceil,
                CEIL_SPEED,
                true,
                -1,
                false,
            ),
            CeilingKind::CrushAndRaise => (
                cur_floor + Fixed::from_int(8),
                cur_ceil,
                CEIL_SPEED,
                true,
                -1,
                false,
            ),
            CeilingKind::FastCrushAndRaise => (
                cur_floor + Fixed::from_int(8),
                cur_ceil,
                CEIL_SPEED * Fixed::from_int(2),
                true,
                -1,
                false,
            ),
            CeilingKind::SilentCrushAndRaise => (
                cur_floor + Fixed::from_int(8),
                cur_ceil,
                CEIL_SPEED,
                true,
                -1,
                true,
            ),
        };

        level.thinkers.push(SectorThinker::Ceiling {
            sector: sec,
            tag,
            kind,
            bottom_height,
            top_height,
            speed,
            crush,
            direction,
            old_direction: direction,
            silent,
        });
    }
    started
}

fn stop_ceiling(level: &mut Level, tag: i16) {
    for th in &mut level.thinkers {
        if let SectorThinker::Ceiling {
            tag: c_tag,
            direction,
            old_direction,
            ..
        } = th
        {
            if *c_tag == tag && *direction != 0 {
                *old_direction = *direction;
                *direction = 0;
            }
        }
    }
}

fn light_turn_on(map: &mut RenderMap, tag: i16, mut bright: i16) {
    for sec in sectors_by_tag(map, tag) {
        if bright == 0 {
            for adj in adjacent_sectors(map, sec) {
                if map.sectors[adj].light_level > bright {
                    bright = map.sectors[adj].light_level;
                }
            }
        }
        map.sectors[sec].light_level = bright;
    }
}

fn turn_tag_lights_off(map: &mut RenderMap, tag: i16) {
    for sec in sectors_by_tag(map, tag) {
        let min = find_min_surrounding_light(map, sec, map.sectors[sec].light_level);
        map.sectors[sec].light_level = min;
    }
}

fn start_light_strobing(level: &mut Level, tag: i16) {
    for sec in sectors_by_tag(&level.map, tag) {
        let max = level.map.sectors[sec].light_level;
        let mut min = find_min_surrounding_light(&level.map, sec, max);
        if min == max {
            min = 0;
        }
        level.thinkers.push(SectorThinker::Strobe {
            sector: sec,
            count: 1,
            min_light: min,
            max_light: max,
            dark_time: 35,
            bright_time: 5,
        });
    }
}

fn teleport(
    level: &mut Level,
    line_idx: usize,
    side: usize,
    thing_id: MobjId,
    sound: &mut dyn SoundBackend,
) -> bool {
    if side == 1 {
        return false;
    }
    let tag = level.map.linedefs[line_idx].tag;
    let mut dest: Option<(Fixed, Fixed, Angle)> = None;

    for (_, mo) in level.mobjs.iter() {
        if mo.kind == mt::MT_TELEPORTMAN && level.map.sectors[mo.sector].tag == tag {
            dest = Some((mo.x, mo.y, mo.angle));
            break;
        }
    }
    let Some((dx, dy, dang)) = dest else {
        return false;
    };
    let Some((old_x, old_y, old_z)) = level.mobjs.get(thing_id).map(|m| (m.x, m.y, m.z)) else {
        return false;
    };

    if !map::teleport_move(level, thing_id, dx, dy) {
        return false;
    }
    if let Some(m) = level.mobjs.get_mut(thing_id) {
        m.angle = dang;
        m.mom_x = Fixed::ZERO;
        m.mom_y = Fixed::ZERO;
        m.mom_z = Fixed::ZERO;
        if m.is_player {
            m.reaction_time = 18;
        }
    }

    let mut dummy_rng = Rng::new();
    mobj::spawn_mobj(
        level,
        old_x,
        old_y,
        SpawnZ::At(old_z),
        mt::MT_TFOG,
        Angle::ZERO,
        &mut dummy_rng,
    );
    let fog_x = dx + Fixed::from_int(20) * dang.cos();
    let fog_y = dy + Fixed::from_int(20) * dang.sin();
    let new_z = level
        .mobjs
        .get(thing_id)
        .map(|m| m.z)
        .unwrap_or(Fixed::ZERO);
    mobj::spawn_mobj(
        level,
        fog_x,
        fog_y,
        SpawnZ::At(new_z),
        mt::MT_TFOG,
        Angle::ZERO,
        &mut dummy_rng,
    );
    sound.play_sfx(SfxId::Teleport, 127, 128);
    true
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PlaneMoveResult {
    Ok,
    Crushed,
    PastDest,
}
