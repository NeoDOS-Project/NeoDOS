
pub fn execute_mobj_action(
    level: &mut Level,
    player: &mut Player,
    id: MobjId,
    action: Action,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    match action {
        Action::Look => {
            if let Some(pid) = level.player_mobj {
                if player.alive && map::check_sight(level, id, pid) {
                    if let Some(mo) = level.mobjs.get_mut(id) {
                        mo.target = Some(pid);
                        let see_st = MOBJ_INFO[mo.kind].see_state;
                        if see_st != st::S_NULL {
                            mobj::set_mobj_state(level, id, see_st);
                        }
                    }
                }
            }
        }
        Action::Chase => action_chase(level, player, id, rng, sound),
        Action::FaceTarget => face_target(level, id, rng),
        Action::PosAttack => {
            face_target(level, id, rng);
            sound.play_sfx(SfxId::PosAttack, 127, 128);
            let mut ang = level.mobjs.get(id).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let slope = level
                .mobjs
                .get(id)
                .and_then(|m| m.target)
                .and_then(|_| map::aim_line_attack(level, id, ang, MISSILE_RANGE))
                .map(|(s, _)| s)
                .unwrap_or(Fixed::ZERO);
            let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 20;
            ang += Angle(spread);
            let dmg = ((rng.p_random() as i32 % 5) + 1) * 3;
            fire_hitscan(
                level,
                player,
                id,
                ang,
                MISSILE_RANGE,
                slope,
                dmg,
                rng,
                sound,
            );
        }
        Action::SPosAttack => {
            face_target(level, id, rng);
            sound.play_sfx(SfxId::Shotgun, 127, 128);
            let base_ang = level.mobjs.get(id).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let slope = map::aim_line_attack(level, id, base_ang, MISSILE_RANGE)
                .map(|(s, _)| s)
                .unwrap_or(Fixed::ZERO);
            for _ in 0..3 {
                let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 20;
                let dmg = ((rng.p_random() as i32 % 5) + 1) * 3;
                fire_hitscan(
                    level,
                    player,
                    id,
                    base_ang + Angle(spread),
                    MISSILE_RANGE,
                    slope,
                    dmg,
                    rng,
                    sound,
                );
            }
        }
        Action::CPosAttack => {
            face_target(level, id, rng);
            sound.play_sfx(SfxId::Shotgun, 127, 128);
            let mut ang = level.mobjs.get(id).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let slope = map::aim_line_attack(level, id, ang, MISSILE_RANGE)
                .map(|(s, _)| s)
                .unwrap_or(Fixed::ZERO);
            let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 20;
            ang += Angle(spread);
            let dmg = ((rng.p_random() as i32 % 5) + 1) * 3;
            fire_hitscan(
                level,
                player,
                id,
                ang,
                MISSILE_RANGE,
                slope,
                dmg,
                rng,
                sound,
            );
        }
        Action::CPosRefire | Action::SpidRefire => {
            face_target(level, id, rng);
            if rng.p_random() < 40 {
                return;
            }
            let can_see = level.mobjs.get(id).and_then(|m| m.target).is_some_and(|t| {
                level.mobjs.get(t).is_some_and(|tm| tm.health > 0) && map::check_sight(level, id, t)
            });
            if !can_see {
                if let Some(kind) = level.mobjs.get(id).map(|m| m.kind) {
                    mobj::set_mobj_state(level, id, MOBJ_INFO[kind].see_state);
                }
            }
        }
        Action::TroopAttack => {
            face_target(level, id, rng);
            if check_melee_range(level, id) {
                if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                    let dmg = ((rng.p_random() as i32 % 8) + 1) * 3;
                    damage_mobj(level, player, target, Some(id), Some(id), dmg, rng, sound);
                }
            } else if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                sound.play_sfx(SfxId::ImpAttack, 127, 128);
                spawn_missile(level, id, target, mt::MT_TROOPSHOT, rng, sound);
            }
        }
        Action::SargAttack => {
            face_target(level, id, rng);
            if check_melee_range(level, id) {
                if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                    let dmg = ((rng.p_random() as i32 % 10) + 1) * 4;
                    damage_mobj(level, player, target, Some(id), Some(id), dmg, rng, sound);
                }
            }
        }
        Action::HeadAttack => {
            face_target(level, id, rng);
            if check_melee_range(level, id) {
                if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                    let dmg = ((rng.p_random() as i32 % 6) + 1) * 10;
                    damage_mobj(level, player, target, Some(id), Some(id), dmg, rng, sound);
                }
            } else if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                spawn_missile(level, id, target, mt::MT_HEADSHOT, rng, sound);
            }
        }
        Action::BruisAttack => {
            face_target(level, id, rng);
            if check_melee_range(level, id) {
                if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                    let dmg = ((rng.p_random() as i32 % 8) + 1) * 10;
                    damage_mobj(level, player, target, Some(id), Some(id), dmg, rng, sound);
                }
            } else if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                spawn_missile(level, id, target, mt::MT_BRUISERSHOT, rng, sound);
            }
        }
        Action::CyberAttack => {
            face_target(level, id, rng);
            if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                spawn_missile(level, id, target, mt::MT_ROCKET, rng, sound);
            }
        }
        Action::BspiAttack => {
            face_target(level, id, rng);
            if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                spawn_missile(level, id, target, mt::MT_ARACHPLAZ, rng, sound);
            }
        }
        Action::FatAttack1 | Action::FatAttack2 | Action::FatAttack3 => {
            face_target(level, id, rng);
            if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                spawn_missile(level, id, target, mt::MT_FATSHOT, rng, sound);
            }
        }
        Action::SkelFist => {
            face_target(level, id, rng);
            if check_melee_range(level, id) {
                if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                    let dmg = ((rng.p_random() as i32 % 10) + 1) * 6;
                    damage_mobj(level, player, target, Some(id), Some(id), dmg, rng, sound);
                }
            }
        }
        Action::SkelMissile => {
            face_target(level, id, rng);
            if let Some(target) = level.mobjs.get(id).and_then(|m| m.target) {
                spawn_missile(level, id, target, mt::MT_TRACER, rng, sound);
            }
        }
        Action::SkullAttack => {
            let Some((sx, sy, sz, target_id, kind)) = level
                .mobjs
                .get(id)
                .map(|m| (m.x, m.y, m.z, m.target, m.kind))
            else {
                return;
            };
            let Some(tid) = target_id else {
                return;
            };
            let Some((tx, ty, tz, th)) = level.mobjs.get(tid).map(|t| (t.x, t.y, t.z, t.height))
            else {
                return;
            };
            let ang = point_to_angle(tx - sx, ty - sy);
            let speed = Fixed::from_int(20);
            let dist = (aprox_distance(tx - sx, ty - sy) / speed).to_int().max(1);
            let mz = Fixed::from_raw((tz + Fixed::from_raw(th.raw() >> 1) - sz).raw() / dist);
            if let Some(m) = level.mobjs.get_mut(id) {
                m.flags |= flags::MF_SKULLFLY;
                m.angle = ang;
                m.mom_x = speed * ang.cos();
                m.mom_y = speed * ang.sin();
                m.mom_z = mz;
            }
            let _ = kind;
        }
        Action::Pain => {
            let is_imp = level.mobjs.get(id).is_some_and(|m| m.kind == mt::MT_TROOP);
            sound.play_sfx(
                if is_imp {
                    SfxId::ImpPain
                } else {
                    SfxId::PosPain
                },
                127,
                128,
            );
        }
        Action::Scream | Action::XScream => {
            let is_imp = level.mobjs.get(id).is_some_and(|m| m.kind == mt::MT_TROOP);
            sound.play_sfx(
                if is_imp {
                    SfxId::ImpDeath
                } else {
                    SfxId::PosDeath
                },
                127,
                128,
            );
        }
        Action::PlayerScream => {
            sound.play_sfx(SfxId::PlayerDie, 127, 128);
        }
        Action::Fall => {
            if let Some(m) = level.mobjs.get_mut(id) {
                m.flags &= !flags::MF_SOLID;
            }
        }
        Action::Explode => {
            sound.play_sfx(SfxId::RocketExplode, 127, 128);
            let src = level.mobjs.get(id).and_then(|m| m.target);
            radius_attack(level, player, id, src, 128, rng, sound);
        }
        _ => {}
    }
}

fn face_target(level: &mut Level, id: MobjId, rng: &mut Rng) {
    let Some((sx, sy, target_id)) = level.mobjs.get(id).map(|m| (m.x, m.y, m.target)) else {
        return;
    };
    let Some(tid) = target_id else {
        return;
    };
    let Some((tx, ty, t_shadow)) = level
        .mobjs
        .get(tid)
        .map(|t| (t.x, t.y, (t.flags & flags::MF_SHADOW) != 0))
    else {
        return;
    };
    let mut ang = point_to_angle(tx - sx, ty - sy);
    if t_shadow {
        let fuzz = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 21;
        ang += Angle(fuzz);
    }
    if let Some(m) = level.mobjs.get_mut(id) {
        m.flags &= !flags::MF_AMBUSH;
        m.angle = ang;
    }
}

fn check_melee_range(level: &mut Level, id: MobjId) -> bool {
    let Some((sx, sy, s_rad, target_id)) =
        level.mobjs.get(id).map(|m| (m.x, m.y, m.radius, m.target))
    else {
        return false;
    };
    let Some(tid) = target_id else {
        return false;
    };
    let Some((tx, ty, t_rad)) = level.mobjs.get(tid).map(|t| (t.x, t.y, t.radius)) else {
        return false;
    };
    let dist = aprox_distance(tx - sx, ty - sy);
    if dist >= MELEE_RANGE - Fixed::from_int(20) + t_rad + s_rad * Fixed::ZERO {
        return false;
    }
    map::check_sight(level, id, tid)
}

fn check_missile_range(level: &mut Level, id: MobjId, rng: &mut Rng) -> bool {
    let Some((sx, sy, flags, kind, target_id)) = level
        .mobjs
        .get(id)
        .map(|m| (m.x, m.y, m.flags, m.kind, m.target))
    else {
        return false;
    };
    let Some(tid) = target_id else {
        return false;
    };
    if !map::check_sight(level, id, tid) {
        return false;
    }
    if (flags & flags::MF_JUSTHIT) != 0 {
        if let Some(m) = level.mobjs.get_mut(id) {
            m.flags &= !flags::MF_JUSTHIT;
        }
        return true;
    }
    if level.mobjs.get(id).is_some_and(|m| m.reaction_time > 0) {
        return false;
    }
    let Some((tx, ty)) = level.mobjs.get(tid).map(|t| (t.x, t.y)) else {
        return false;
    };
    let mut dist = aprox_distance(sx - tx, sy - ty).to_int() - 64;
    if MOBJ_INFO[kind].melee_state == st::S_NULL {
        dist -= 128;
    }
    if matches!(kind, mt::MT_CYBORG | mt::MT_SPIDER | mt::MT_SKULL) {
        dist >>= 1;
    }
    dist = dist.clamp(0, 200);
    (rng.p_random() as i32) >= dist
}

fn action_chase(
    level: &mut Level,
    player: &mut Player,
    id: MobjId,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let Some((kind, move_dir, angle, target_id, flags, reaction_time, threshold)) =
        level.mobjs.get(id).map(|m| {
            (
                m.kind,
                m.move_dir,
                m.angle,
                m.target,
                m.flags,
                m.reaction_time,
                m.threshold,
            )
        })
    else {
        return;
    };

    let target_dead = target_id.is_none_or(|t| level.mobjs.get(t).is_none_or(|tm| tm.health <= 0));
    if let Some(m) = level.mobjs.get_mut(id) {
        if reaction_time > 0 {
            m.reaction_time -= 1;
        }
        if threshold > 0 {
            if target_dead {
                m.threshold = 0;
            } else {
                m.threshold -= 1;
            }
        }
        if move_dir < 8 {
            let masked = angle.0 & (7u32 << 29);
            let delta = masked.wrapping_sub((move_dir as u32) << 29) as i32;
            if delta > 0 {
                m.angle = Angle(masked.wrapping_sub(Angle::ANG90.0 / 2));
            } else if delta < 0 {
                m.angle = Angle(masked.wrapping_add(Angle::ANG90.0 / 2));
            }
        }
    }

    let valid_target = target_id.is_some_and(|t| {
        level
            .mobjs
            .get(t)
            .is_some_and(|tm| (tm.flags & flags::MF_SHOOTABLE) != 0 && tm.health > 0)
    });
    if !valid_target {
        if let Some(pid) = level.player_mobj {
            if player.alive && map::check_sight(level, id, pid) {
                if let Some(m) = level.mobjs.get_mut(id) {
                    m.target = Some(pid);
                }
                return;
            }
        }
        mobj::set_mobj_state(level, id, MOBJ_INFO[kind].spawn_state);
        return;
    }

    if (flags & flags::MF_JUSTATTACKED) != 0 {
        if let Some(m) = level.mobjs.get_mut(id) {
            m.flags &= !flags::MF_JUSTATTACKED;
        }
        new_chase_dir(level, id, rng, sound);
        return;
    }

    if MOBJ_INFO[kind].melee_state != st::S_NULL && check_melee_range(level, id) {
        let acts = mobj::set_mobj_state(level, id, MOBJ_INFO[kind].melee_state);
        for a in acts {
            execute_mobj_action(level, player, id, a, rng, sound);
        }
        return;
    }

    if MOBJ_INFO[kind].missile_state != st::S_NULL
        && level.mobjs.get(id).is_some_and(|m| m.move_count <= 0)
        && check_missile_range(level, id, rng)
    {
        let acts = mobj::set_mobj_state(level, id, MOBJ_INFO[kind].missile_state);
        for a in acts {
            execute_mobj_action(level, player, id, a, rng, sound);
        }
        if let Some(m) = level.mobjs.get_mut(id) {
            m.flags |= flags::MF_JUSTATTACKED;
        }
        return;
    }

    let should_pick = if let Some(m) = level.mobjs.get_mut(id) {
        m.move_count -= 1;
        m.move_count < 0 || !try_walk(level, id, sound)
    } else {
        false
    };
    if should_pick {
        new_chase_dir(level, id, rng, sound);
    }
}

fn try_walk(level: &mut Level, id: MobjId, sound: &mut dyn SoundBackend) -> bool {
    let Some((x, y, dir, speed, flags, z)) = level
        .mobjs
        .get(id)
        .map(|m| (m.x, m.y, m.move_dir, MOBJ_INFO[m.kind].speed, m.flags, m.z))
    else {
        return false;
    };
    if dir >= 8 {
        return false;
    }
    let try_x = x + Fixed::from_raw(speed * X_SPEED[dir as usize].raw());
    let try_y = y + Fixed::from_raw(speed * Y_SPEED[dir as usize].raw());
    let res = map::try_move(level, id, try_x, try_y);
    if !res.moved {
        if (flags & flags::MF_FLOAT) != 0 && res.float_ok {
            if let Some(m) = level.mobjs.get_mut(id) {
                if z < m.floor_z {
                    m.z += mobj::FLOAT_SPEED;
                } else {
                    m.z -= mobj::FLOAT_SPEED;
                }
                m.flags |= flags::MF_INFLOAT;
            }
            return true;
        }
        if res.spec_hit.is_empty() {
            return false;
        }
        if let Some(m) = level.mobjs.get_mut(id) {
            m.move_dir = 8;
        }
        let mut opened = false;
        for line_idx in res.spec_hit.into_iter().rev() {
            let eff = spec::activate_use_line(level, id, line_idx, 0, &KeyCards::default(), sound);
            if eff == SpecialEffect::None && level.map.linedefs[line_idx].special != 0 {
                opened = true;
            }
        }
        return opened;
    } else if let Some(m) = level.mobjs.get_mut(id) {
        m.flags &= !flags::MF_INFLOAT;
    }
    true
}

fn new_chase_dir(level: &mut Level, id: MobjId, rng: &mut Rng, sound: &mut dyn SoundBackend) {
    let Some((ax, ay, old_dir, target_id)) = level
        .mobjs
        .get(id)
        .map(|m| (m.x, m.y, m.move_dir, m.target))
    else {
        return;
    };
    let Some(tid) = target_id else {
        return;
    };
    let Some((tx, ty)) = level.mobjs.get(tid).map(|t| (t.x, t.y)) else {
        return;
    };

    let turnaround = OPPOSITE[old_dir.min(8) as usize];
    let deltax = tx - ax;
    let deltay = ty - ay;

    let d1 = if deltax > Fixed::from_int(10) {
        0u8
    } else if deltax < Fixed::from_int(-10) {
        4u8
    } else {
        8u8
    };
    let d2 = if deltay < Fixed::from_int(-10) {
        6u8
    } else if deltay > Fixed::from_int(10) {
        2u8
    } else {
        8u8
    };

    if d1 != 8 && d2 != 8 {
        let diag_idx = (usize::from(deltay < Fixed::ZERO) << 1) + usize::from(deltax > Fixed::ZERO);
        let dir = DIAGS[diag_idx];
        if dir != turnaround {
            if let Some(m) = level.mobjs.get_mut(id) {
                m.move_dir = dir;
            }
            if try_walk(level, id, sound) {
                if let Some(m) = level.mobjs.get_mut(id) {
                    m.move_count = rng.p_random() as i32 & 15;
                }
                return;
            }
        }
    }

    let (primary, secondary) = if rng.p_random() > 200 || deltay.abs() > deltax.abs() {
        (d2, d1)
    } else {
        (d1, d2)
    };

    for cand in [primary, secondary, old_dir] {
        if cand < 8 && cand != turnaround {
            if let Some(m) = level.mobjs.get_mut(id) {
                m.move_dir = cand;
            }
            if try_walk(level, id, sound) {
                if let Some(m) = level.mobjs.get_mut(id) {
                    m.move_count = rng.p_random() as i32 & 15;
                }
                return;
            }
        }
    }

    let dirs: [u8; 8] = if (rng.p_random() & 1) != 0 {
        [0, 1, 2, 3, 4, 5, 6, 7]
    } else {
        [7, 6, 5, 4, 3, 2, 1, 0]
    };
    for cand in dirs {
        if cand != turnaround {
            if let Some(m) = level.mobjs.get_mut(id) {
                m.move_dir = cand;
            }
            if try_walk(level, id, sound) {
                if let Some(m) = level.mobjs.get_mut(id) {
                    m.move_count = rng.p_random() as i32 & 15;
                }
                return;
            }
        }
    }

    if turnaround < 8 {
        if let Some(m) = level.mobjs.get_mut(id) {
            m.move_dir = turnaround;
        }
        if try_walk(level, id, sound) {
            if let Some(m) = level.mobjs.get_mut(id) {
                m.move_count = rng.p_random() as i32 & 15;
            }
            return;
        }
    }

    if let Some(m) = level.mobjs.get_mut(id) {
        m.move_dir = 8;
    }
}
