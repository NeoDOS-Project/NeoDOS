
fn move_plane(
    level: &mut Level,
    sector: usize,
    speed: Fixed,
    dest: Fixed,
    crush: bool,
    is_ceiling: bool,
    direction: i32,
) -> PlaneMoveResult {
    if !is_ceiling {
        let cur = level.map.sectors[sector].floor_height;
        match direction {
            -1 => {
                if cur - speed < dest {
                    level.map.sectors[sector].floor_height = dest;
                    let (blocked, _) = map::change_sector(level, sector, crush);
                    if blocked {
                        level.map.sectors[sector].floor_height = cur;
                        map::change_sector(level, sector, crush);
                    }
                    return PlaneMoveResult::PastDest;
                }
                level.map.sectors[sector].floor_height = cur - speed;
                let (blocked, _) = map::change_sector(level, sector, crush);
                if blocked {
                    level.map.sectors[sector].floor_height = cur;
                    map::change_sector(level, sector, crush);
                    return PlaneMoveResult::Crushed;
                }
            }
            1 => {
                if cur + speed > dest {
                    level.map.sectors[sector].floor_height = dest;
                    let (blocked, _) = map::change_sector(level, sector, crush);
                    if blocked {
                        level.map.sectors[sector].floor_height = cur;
                        map::change_sector(level, sector, crush);
                    }
                    return PlaneMoveResult::PastDest;
                }
                level.map.sectors[sector].floor_height = cur + speed;
                let (blocked, victims) = map::change_sector(level, sector, crush);
                if blocked {
                    if crush {
                        apply_crush_damage(level, &victims);
                        return PlaneMoveResult::Crushed;
                    }
                    level.map.sectors[sector].floor_height = cur;
                    map::change_sector(level, sector, crush);
                    return PlaneMoveResult::Crushed;
                }
            }
            _ => {}
        }
    } else {
        let cur = level.map.sectors[sector].ceiling_height;
        match direction {
            -1 => {
                if cur - speed < dest {
                    level.map.sectors[sector].ceiling_height = dest;
                    let (blocked, _) = map::change_sector(level, sector, crush);
                    if blocked {
                        level.map.sectors[sector].ceiling_height = cur;
                        map::change_sector(level, sector, crush);
                    }
                    return PlaneMoveResult::PastDest;
                }
                level.map.sectors[sector].ceiling_height = cur - speed;
                let (blocked, victims) = map::change_sector(level, sector, crush);
                if blocked {
                    if crush {
                        apply_crush_damage(level, &victims);
                        return PlaneMoveResult::Crushed;
                    }
                    level.map.sectors[sector].ceiling_height = cur;
                    map::change_sector(level, sector, crush);
                    return PlaneMoveResult::Crushed;
                }
            }
            1 => {
                if cur + speed > dest {
                    level.map.sectors[sector].ceiling_height = dest;
                    let (blocked, _) = map::change_sector(level, sector, crush);
                    if blocked {
                        level.map.sectors[sector].ceiling_height = cur;
                        map::change_sector(level, sector, crush);
                    }
                    return PlaneMoveResult::PastDest;
                }
                level.map.sectors[sector].ceiling_height = cur + speed;
                map::change_sector(level, sector, crush);
            }
            _ => {}
        }
    }
    PlaneMoveResult::Ok
}

fn apply_crush_damage(level: &mut Level, victims: &[MobjId]) {
    if (level.level_time & 3) != 0 {
        return;
    }
    for &id in victims {
        if let Some(m) = level.mobjs.get_mut(id) {
            m.health -= 10;
        }
    }
}

pub fn tick_specials(level: &mut Level, rng: &mut Rng, sound: &mut dyn SoundBackend) {
    level.level_time = level.level_time.wrapping_add(1);

    // Animate textures and flats every 8 tics.
    if !level.anims.is_empty() {
        let frame_step = (level.level_time / 8) as usize;
        for anim in &level.anims {
            let pic = anim.base_pic + (frame_step % anim.num_pics);
            for offset in 0..anim.num_pics {
                let target = if anim.is_texture {
                    &mut level.map.texture_translation[anim.base_pic + offset]
                } else {
                    &mut level.map.flat_translation[anim.base_pic + offset]
                };
                *target = pic;
            }
        }
    }

    for &line_idx in &level.scroll_lines {
        if let Some(sd) = level.map.linedefs[line_idx].front_sidedef {
            level.map.sidedefs[sd].x_offset += Fixed::ONE;
        }
    }

    let buttons = core::mem::take(&mut level.buttons);
    for mut btn in buttons {
        btn.timer -= 1;
        if btn.timer <= 0 {
            if let Some(sd_idx) = level.map.linedefs[btn.line_idx].front_sidedef {
                let sd = &mut level.map.sidedefs[sd_idx];
                match btn.where_pos {
                    SwitchWhere::Top => sd.top_texture = Some(btn.orig_tex),
                    SwitchWhere::Middle => sd.mid_texture = Some(btn.orig_tex),
                    SwitchWhere::Bottom => sd.bottom_texture = Some(btn.orig_tex),
                }
                sound.play_sfx(SfxId::SwitchOn, 127, 128);
            }
        } else {
            level.buttons.push(btn);
        }
    }

    let thinkers = core::mem::take(&mut level.thinkers);
    let mut keep = Vec::with_capacity(thinkers.len());
    for mut th in thinkers {
        if tick_one_thinker(level, &mut th, rng, sound) {
            keep.push(th);
        } else if th.is_moving_data() {
            level.active_sector_thinker[th.sector_index()] = false;
        }
    }
    level.thinkers = keep;
}

fn tick_one_thinker(
    level: &mut Level,
    th: &mut SectorThinker,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) -> bool {
    match th {
        SectorThinker::Door {
            sector,
            kind,
            top_height,
            speed,
            direction,
            top_wait,
            top_countdown,
        } => {
            let sec = *sector;
            match *direction {
                0 => {
                    *top_countdown -= 1;
                    if *top_countdown <= 0 {
                        match kind {
                            DoorKind::BlazeRaise => {
                                *direction = -1;
                                sound.play_sfx(SfxId::BlazeClose, 127, 128);
                            }
                            DoorKind::Normal => {
                                *direction = -1;
                                sound.play_sfx(SfxId::DoorClose, 127, 128);
                            }
                            DoorKind::Close30ThenOpen => {
                                *direction = 1;
                                sound.play_sfx(SfxId::DoorOpen, 127, 128);
                            }
                            _ => {}
                        }
                    }
                }
                2 => {
                    *top_countdown -= 1;
                    if *top_countdown <= 0 && *kind == DoorKind::RaiseIn5Mins {
                        *direction = 1;
                        *kind = DoorKind::Normal;
                        sound.play_sfx(SfxId::DoorOpen, 127, 128);
                    }
                }
                -1 => {
                    let floor_h = level.map.sectors[sec].floor_height;
                    let res = move_plane(level, sec, *speed, floor_h, false, true, -1);
                    if res == PlaneMoveResult::PastDest {
                        match kind {
                            DoorKind::BlazeRaise
                            | DoorKind::BlazeClose
                            | DoorKind::Normal
                            | DoorKind::Close => return false,
                            DoorKind::Close30ThenOpen => {
                                *direction = 0;
                                *top_countdown = 35 * 30;
                            }
                            _ => {}
                        }
                    } else if res == PlaneMoveResult::Crushed
                        && !matches!(kind, DoorKind::BlazeClose | DoorKind::Close)
                    {
                        *direction = 1;
                        sound.play_sfx(SfxId::DoorOpen, 127, 128);
                    }
                }
                1 => {
                    let res = move_plane(level, sec, *speed, *top_height, false, true, 1);
                    if res == PlaneMoveResult::PastDest {
                        match kind {
                            DoorKind::BlazeRaise | DoorKind::Normal => {
                                *direction = 0;
                                *top_countdown = *top_wait;
                            }
                            DoorKind::Close30ThenOpen | DoorKind::BlazeOpen | DoorKind::Open => {
                                return false;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            true
        }

        SectorThinker::Plat {
            sector,
            kind,
            speed,
            low,
            high,
            wait,
            count,
            status,
            crush,
            ..
        } => {
            let sec = *sector;
            match *status {
                PlatStatus::Up => {
                    let res = move_plane(level, sec, *speed, *high, *crush, false, 1);
                    if res == PlaneMoveResult::Crushed && !*crush {
                        *count = *wait;
                        *status = PlatStatus::Down;
                        sound.play_sfx(SfxId::PlatformStart, 127, 128);
                    } else if res == PlaneMoveResult::PastDest {
                        *count = *wait;
                        *status = PlatStatus::Waiting;
                        sound.play_sfx(SfxId::PlatformStop, 127, 128);
                        if matches!(
                            kind,
                            PlatKind::DownWaitUpStay
                                | PlatKind::BlazeDWUS
                                | PlatKind::RaiseAndChange
                                | PlatKind::RaiseToNearestAndChange
                        ) {
                            return false;
                        }
                    }
                }
                PlatStatus::Down => {
                    if move_plane(level, sec, *speed, *low, false, false, -1)
                        == PlaneMoveResult::PastDest
                    {
                        *count = *wait;
                        *status = PlatStatus::Waiting;
                        sound.play_sfx(SfxId::PlatformStop, 127, 128);
                    }
                }
                PlatStatus::Waiting => {
                    *count -= 1;
                    if *count <= 0 {
                        let cur = level.map.sectors[sec].floor_height;
                        *status = if cur == *low {
                            PlatStatus::Up
                        } else {
                            PlatStatus::Down
                        };
                        sound.play_sfx(SfxId::PlatformStart, 127, 128);
                    }
                }
                PlatStatus::InStasis => {}
            }
            true
        }

        SectorThinker::Floor {
            sector,
            kind,
            crush,
            direction,
            new_special,
            texture,
            dest_height,
            speed,
        } => {
            let sec = *sector;
            let res = move_plane(level, sec, *speed, *dest_height, *crush, false, *direction);
            if res == PlaneMoveResult::PastDest {
                if *kind == FloorKind::LowerAndChange {
                    level.map.sectors[sec].special = *new_special;
                    level.map.sectors[sec].floor_pic = *texture;
                }
                sound.play_sfx(SfxId::PlatformStop, 127, 128);
                return false;
            }
            true
        }

        SectorThinker::Ceiling {
            sector,
            kind,
            bottom_height,
            top_height,
            speed,
            crush,
            direction,
            ..
        } => {
            let sec = *sector;
            match *direction {
                1 => {
                    if move_plane(level, sec, *speed, *top_height, false, true, 1)
                        == PlaneMoveResult::PastDest
                    {
                        match kind {
                            CeilingKind::RaiseToHighest => return false,
                            CeilingKind::CrushAndRaise
                            | CeilingKind::FastCrushAndRaise
                            | CeilingKind::SilentCrushAndRaise => *direction = -1,
                            _ => {}
                        }
                    }
                }
                -1 => {
                    let res = move_plane(level, sec, *speed, *bottom_height, *crush, true, -1);
                    if res == PlaneMoveResult::PastDest {
                        match kind {
                            CeilingKind::LowerToFloor | CeilingKind::LowerAndCrush => return false,
                            CeilingKind::CrushAndRaise
                            | CeilingKind::FastCrushAndRaise
                            | CeilingKind::SilentCrushAndRaise => *direction = 1,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            true
        }

        SectorThinker::LightFlash {
            sector,
            count,
            max_light,
            min_light,
            max_time,
            min_time,
        } => {
            *count -= 1;
            if *count <= 0 {
                let s = &mut level.map.sectors[*sector];
                if s.light_level == *max_light {
                    s.light_level = *min_light;
                    *count = (rng.p_random() as i32 & *min_time) + 1;
                } else {
                    s.light_level = *max_light;
                    *count = (rng.p_random() as i32 & *max_time) + 1;
                }
            }
            true
        }

        SectorThinker::Strobe {
            sector,
            count,
            min_light,
            max_light,
            dark_time,
            bright_time,
        } => {
            *count -= 1;
            if *count <= 0 {
                let s = &mut level.map.sectors[*sector];
                if s.light_level == *min_light {
                    s.light_level = *max_light;
                    *count = *bright_time;
                } else {
                    s.light_level = *min_light;
                    *count = *dark_time;
                }
            }
            true
        }

        SectorThinker::Glow {
            sector,
            min_light,
            max_light,
            direction,
        } => {
            let s = &mut level.map.sectors[*sector];
            s.light_level += *direction * 8;
            if *direction < 0 && s.light_level <= *min_light {
                s.light_level = *min_light;
                *direction = 1;
            } else if *direction > 0 && s.light_level >= *max_light {
                s.light_level = *max_light;
                *direction = -1;
            }
            true
        }

        SectorThinker::FireFlicker {
            sector,
            count,
            max_light,
            min_light,
        } => {
            *count -= 1;
            if *count <= 0 {
                let amount = (rng.p_random() as i16 & 3) * 16;
                let s = &mut level.map.sectors[*sector];
                s.light_level = if s.light_level - amount < *min_light {
                    *min_light
                } else {
                    *max_light - amount
                };
                *count = 4;
            }
            true
        }
    }
}
