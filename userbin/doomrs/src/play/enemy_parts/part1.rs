const MELEE_RANGE: Fixed = Fixed::from_int(64);
const MISSILE_RANGE: Fixed = Fixed::from_int(2048);

const X_SPEED: [Fixed; 8] = [
    Fixed::ONE,
    Fixed::from_raw(47000),
    Fixed::ZERO,
    Fixed::from_raw(-47000),
    Fixed::from_raw(-Fixed::FRACUNIT),
    Fixed::from_raw(-47000),
    Fixed::ZERO,
    Fixed::from_raw(47000),
];

const Y_SPEED: [Fixed; 8] = [
    Fixed::ZERO,
    Fixed::from_raw(47000),
    Fixed::ONE,
    Fixed::from_raw(47000),
    Fixed::ZERO,
    Fixed::from_raw(-47000),
    Fixed::from_raw(-Fixed::FRACUNIT),
    Fixed::from_raw(-47000),
];

const OPPOSITE: [u8; 9] = [4, 5, 6, 7, 0, 1, 2, 3, 8];
const DIAGS: [u8; 4] = [3, 1, 5, 7];

pub fn tick_level(
    level: &mut Level,
    player: &mut Player,
    cmd: TicCmd,
    skill: Skill,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) -> SpecialEffect {
    let mut exit_effect = player::player_think(level, player, cmd, skill, rng, sound);
    let ids = level.mobjs.active_ids();
    let player_moving = cmd.forward_move != 0 || cmd.side_move != 0;

    for id in ids {
        if level.mobjs.get(id).is_none() {
            continue;
        }

        let xy = mobj::xy_movement(level, id, player_moving, rng);
        for pickup_id in xy.pickups {
            if level.mobjs.get(id).is_some_and(|m| m.is_player) {
                player::touch_special_thing(level, player, pickup_id, sound);
            }
        }
        for (line_idx, side) in xy.crossed_lines {
            let eff = spec::activate_cross_line(level, id, line_idx, side, sound);
            if matches!(eff, SpecialEffect::ExitNormal | SpecialEffect::ExitSecret) {
                exit_effect = eff;
            } else if eff == SpecialEffect::Teleported
                && level.mobjs.get(id).is_some_and(|m| m.is_player)
            {
                player.view_z = level
                    .mobjs
                    .get(id)
                    .map(|m| m.z + player.view_height)
                    .unwrap_or(player.view_z);
            }
        }

        if let Some(hit_id) = xy.hit_thing {
            if xy.missile_exploded {
                let (dmg, target_ref) = level
                    .mobjs
                    .get(id)
                    .map(|m| {
                        (
                            ((rng.p_random() as i32 % 8) + 1) * MOBJ_INFO[m.kind].damage,
                            m.target,
                        )
                    })
                    .unwrap_or((0, None));
                if dmg > 0 {
                    damage_mobj(level, player, hit_id, Some(id), target_ref, dmg, rng, sound);
                }
            }
        }

        if level.mobjs.get(id).is_none() {
            continue;
        }

        let pre_mom_z = level.mobjs.get(id).map(|m| m.mom_z).unwrap_or(Fixed::ZERO);
        let is_player = level.mobjs.get(id).is_some_and(|m| m.is_player);
        if is_player {
            if let Some(mo) = level.mobjs.get(id) {
                if mo.z < mo.floor_z {
                    player.view_height -= mo.floor_z - mo.z;
                    player.delta_view_height =
                        Fixed::from_raw((mobj::VIEW_HEIGHT - player.view_height).raw() >> 3);
                }
            }
        }
        let z_hit = mobj::z_movement(level, id, rng);
        if is_player && pre_mom_z < Fixed::from_int(-8) {
            if let Some(mo) = level.mobjs.get(id) {
                if mo.z <= mo.floor_z && mo.mom_z == Fixed::ZERO {
                    player.delta_view_height = Fixed::from_raw(pre_mom_z.raw() >> 3);
                    sound.play_sfx(SfxId::Oof, 127, 128);
                }
            }
        }
        if z_hit || level.mobjs.get(id).is_none() {
            continue;
        }

        let next_state = {
            let Some(mo) = level.mobjs.get_mut(id) else {
                continue;
            };
            if mo.tics == -1 {
                continue;
            }
            mo.tics -= 1;
            if mo.tics > 0 {
                continue;
            }
            STATES[mo.state].next_state
        };

        let actions = mobj::set_mobj_state(level, id, next_state);
        for act in actions {
            execute_mobj_action(level, player, id, act, rng, sound);
        }
    }

    spec::tick_specials(level, rng, sound);
    exit_effect
}

#[allow(clippy::too_many_arguments)]
pub fn damage_mobj(
    level: &mut Level,
    player: &mut Player,
    target_id: MobjId,
    inflictor: Option<MobjId>,
    source: Option<MobjId>,
    mut damage: i32,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let Some((flags, health, kind, tx, ty, is_player)) = level
        .mobjs
        .get(target_id)
        .map(|m| (m.flags, m.health, m.kind, m.x, m.y, m.is_player))
    else {
        return;
    };
    if (flags & flags::MF_SHOOTABLE) == 0 || health <= 0 {
        return;
    }

    if (flags & flags::MF_SKULLFLY) != 0 {
        if let Some(m) = level.mobjs.get_mut(target_id) {
            m.mom_x = Fixed::ZERO;
            m.mom_y = Fixed::ZERO;
            m.mom_z = Fixed::ZERO;
        }
    }

    if is_player {
        if player.powers[PW_INVULNERABILITY] > 0 && damage < 1000 {
            return;
        }
        if player.armor_type > 0 {
            let mut saved = if player.armor_type == 1 {
                damage / 3
            } else {
                damage / 2
            };
            if player.armor_points <= saved {
                saved = player.armor_points;
                player.armor_type = 0;
            }
            player.armor_points -= saved;
            damage -= saved;
        }
        player.health = (player.health - damage).max(0);
        player.damage_count = (player.damage_count + damage).min(100);
    }

    // Apply knockback thrust
    if let Some(inf_id) = inflictor {
        let mass = MOBJ_INFO[kind].mass.max(1);
        if (flags & flags::MF_NOCLIP) == 0 {
            if let Some((ix, iy)) = level.mobjs.get(inf_id).map(|i| (i.x, i.y)) {
                let ang = point_to_angle(tx - ix, ty - iy);
                let thrust = Fixed::from_raw((damage * (Fixed::FRACUNIT >> 3) * 100) / mass);
                if let Some(m) = level.mobjs.get_mut(target_id) {
                    m.mom_x += thrust * ang.cos();
                    m.mom_y += thrust * ang.sin();
                }
            }
        }
    }

    let new_health = {
        let Some(m) = level.mobjs.get_mut(target_id) else {
            return;
        };
        m.health -= damage;
        m.health
    };

    if new_health <= 0 {
        kill_mobj(level, player, target_id, source, rng, sound);
        return;
    }

    let pain_chance = MOBJ_INFO[kind].pain_chance;
    if (rng.p_random() as i32) < pain_chance && (flags & flags::MF_SKULLFLY) == 0 {
        if let Some(m) = level.mobjs.get_mut(target_id) {
            m.flags |= flags::MF_JUSTHIT;
        }
        let pain_st = MOBJ_INFO[kind].pain_state;
        if pain_st != st::S_NULL {
            let acts = mobj::set_mobj_state(level, target_id, pain_st);
            for a in acts {
                execute_mobj_action(level, player, target_id, a, rng, sound);
            }
        }
    }

    if let Some(src_id) = source {
        if src_id != target_id && kind != mt::MT_VILE {
            if let Some(m) = level.mobjs.get_mut(target_id) {
                m.reaction_time = 0;
                if m.threshold == 0 || m.kind == mt::MT_VILE {
                    m.target = Some(src_id);
                    m.threshold = 100;
                    if m.state == MOBJ_INFO[kind].spawn_state
                        && MOBJ_INFO[kind].see_state != st::S_NULL
                    {
                        mobj::set_mobj_state(level, target_id, MOBJ_INFO[kind].see_state);
                    }
                }
            }
        }
    }
}

fn kill_mobj(
    level: &mut Level,
    player: &mut Player,
    target_id: MobjId,
    _source: Option<MobjId>,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let Some((kind, flags, health, x, y, is_player)) = level
        .mobjs
        .get(target_id)
        .map(|m| (m.kind, m.flags, m.health, m.x, m.y, m.is_player))
    else {
        return;
    };

    if (flags & flags::MF_COUNTKILL) != 0 {
        player.kill_count += 1;
    }

    if let Some(m) = level.mobjs.get_mut(target_id) {
        m.flags &= !(flags::MF_SHOOTABLE | flags::MF_FLOAT | flags::MF_SKULLFLY);
        if m.kind != mt::MT_SKULL {
            m.flags &= !flags::MF_NOGRAVITY;
        }
        m.flags |= flags::MF_CORPSE | flags::MF_DROPOFF;
        m.height = Fixed::from_raw(m.height.raw() >> 2);
    }

    if is_player {
        player.alive = false;
        player.health = 0;
        if let Some(m) = level.mobjs.get_mut(target_id) {
            m.flags &= !flags::MF_SOLID;
        }
    }

    let info = MOBJ_INFO[kind];
    let death_st = if health < -info.spawn_health && info.xdeath_state != st::S_NULL {
        info.xdeath_state
    } else {
        info.death_state
    };
    let acts = mobj::set_mobj_state(level, target_id, death_st);
    for a in acts {
        execute_mobj_action(level, player, target_id, a, rng, sound);
    }

    if let Some(m) = level.mobjs.get_mut(target_id) {
        m.tics -= (rng.p_random() & 3) as i32;
        if m.tics < 1 {
            m.tics = 1;
        }
    }

    let drop_kind = match kind {
        mt::MT_WOLFSS | mt::MT_POSSESSED => Some(mt::MT_CLIP),
        mt::MT_SHOTGUY => Some(mt::MT_SHOTGUN),
        mt::MT_CHAINGUY => Some(mt::MT_CHAINGUN),
        _ => None,
    };
    if let Some(dk) = drop_kind {
        let drop_id = mobj::spawn_mobj(level, x, y, SpawnZ::OnFloor, dk, Angle::ZERO, rng);
        if let Some(dm) = level.mobjs.get_mut(drop_id) {
            dm.flags |= flags::MF_DROPPED;
        }
    }
}

pub fn spawn_puff(level: &mut Level, x: Fixed, y: Fixed, mut z: Fixed, melee: bool, rng: &mut Rng) {
    let jitter = (rng.p_random() as i32 - rng.p_random() as i32) << 10;
    z += Fixed::from_raw(jitter);
    let pid = mobj::spawn_mobj(level, x, y, SpawnZ::At(z), mt::MT_PUFF, Angle::ZERO, rng);
    if let Some(m) = level.mobjs.get_mut(pid) {
        m.mom_z = Fixed::ONE;
        m.tics -= (rng.p_random() & 3) as i32;
        if m.tics < 1 {
            m.tics = 1;
        }
    }
    if melee {
        mobj::set_mobj_state(level, pid, st::S_PUFF3);
    }
}

pub fn spawn_blood(
    level: &mut Level,
    x: Fixed,
    y: Fixed,
    mut z: Fixed,
    damage: i32,
    rng: &mut Rng,
) {
    let jitter = (rng.p_random() as i32 - rng.p_random() as i32) << 10;
    z += Fixed::from_raw(jitter);
    let bid = mobj::spawn_mobj(level, x, y, SpawnZ::At(z), mt::MT_BLOOD, Angle::ZERO, rng);
    if let Some(m) = level.mobjs.get_mut(bid) {
        m.mom_z = Fixed::from_int(2);
        m.tics -= (rng.p_random() & 3) as i32;
        if m.tics < 1 {
            m.tics = 1;
        }
    }
    if (9..=12).contains(&damage) {
        mobj::set_mobj_state(level, bid, st::S_BLOOD2);
    } else if damage < 9 {
        mobj::set_mobj_state(level, bid, st::S_BLOOD3);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn fire_hitscan(
    level: &mut Level,
    player: &mut Player,
    shooter: MobjId,
    angle: Angle,
    distance: Fixed,
    slope: Fixed,
    damage: i32,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let Some(hit) = map::line_attack(level, shooter, angle, distance, slope) else {
        return;
    };
    for &line_opt in hit.shoot_special_lines.iter().take(hit.shoot_special_count) {
        if let Some(line_idx) = line_opt {
            spec::activate_shoot_line(level, shooter, line_idx, sound);
        }
    }
    if let Some(victim) = hit.hit_mobj {
        let noblood = level
            .mobjs
            .get(victim)
            .is_some_and(|m| (m.flags & flags::MF_NOBLOOD) != 0);
        if noblood {
            spawn_puff(level, hit.x, hit.y, hit.z, false, rng);
        } else {
            spawn_blood(level, hit.x, hit.y, hit.z, damage, rng);
        }
        if damage > 0 {
            damage_mobj(
                level,
                player,
                victim,
                Some(shooter),
                Some(shooter),
                damage,
                rng,
                sound,
            );
        }
    } else if !hit.hit_sky {
        spawn_puff(level, hit.x, hit.y, hit.z, distance == MELEE_RANGE, rng);
    }
}

pub fn spawn_player_missile(
    level: &mut Level,
    source: MobjId,
    kind: usize,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) -> Option<MobjId> {
    let (x, y, z, orig_ang) = level.mobjs.get(source).map(|m| (m.x, m.y, m.z, m.angle))?;
    let mut ang = orig_ang;
    let aim = map::aim_line_attack(level, source, ang, Fixed::from_int(1024));
    let slope = if let Some((s, _)) = aim {
        s
    } else {
        ang += Angle(1u32 << 26);
        if let Some((s, _)) = map::aim_line_attack(level, source, ang, Fixed::from_int(1024)) {
            s
        } else {
            ang -= Angle(2u32 << 26);
            if let Some((s, _)) = map::aim_line_attack(level, source, ang, Fixed::from_int(1024)) {
                s
            } else {
                ang = orig_ang;
                Fixed::ZERO
            }
        }
    };

    let z = z + Fixed::from_int(32);
    let mid = mobj::spawn_mobj(level, x, y, SpawnZ::At(z), kind, ang, rng);
    let speed = Fixed::from_raw(MOBJ_INFO[kind].speed);
    if let Some(m) = level.mobjs.get_mut(mid) {
        m.target = Some(source);
        m.mom_x = speed * ang.cos();
        m.mom_y = speed * ang.sin();
        m.mom_z = speed * slope;
    }

    let sfx = match kind {
        mt::MT_ROCKET => SfxId::RocketLaunch,
        mt::MT_PLASMA => SfxId::Plasma,
        _ => SfxId::Pistol,
    };
    sound.play_sfx(sfx, 127, 128);
    Some(mid)
}

pub fn spawn_missile(
    level: &mut Level,
    source: MobjId,
    target: MobjId,
    kind: usize,
    rng: &mut Rng,
    _sound: &mut dyn SoundBackend,
) -> Option<MobjId> {
    let (sx, sy, sz) = level.mobjs.get(source).map(|m| (m.x, m.y, m.z))?;
    let (tx, ty, tz, t_invis) = level
        .mobjs
        .get(target)
        .map(|m| (m.x, m.y, m.z, (m.flags & flags::MF_SHADOW) != 0))?;

    let mut ang = point_to_angle(tx - sx, ty - sy);
    if t_invis {
        let fuzz = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 20;
        ang += Angle(fuzz);
    }

    let z = sz + Fixed::from_int(32);
    let mid = mobj::spawn_mobj(level, sx, sy, SpawnZ::At(z), kind, ang, rng);
    let speed = Fixed::from_raw(MOBJ_INFO[kind].speed);
    let dist = (aprox_distance(tx - sx, ty - sy) / speed).to_int().max(1);
    let mom_z = Fixed::from_raw((tz - sz).raw() / dist);

    if let Some(m) = level.mobjs.get_mut(mid) {
        m.target = Some(source);
        m.mom_x = speed * ang.cos();
        m.mom_y = speed * ang.sin();
        m.mom_z = mom_z;
    }
    Some(mid)
}

pub fn radius_attack(
    level: &mut Level,
    player: &mut Player,
    spot_id: MobjId,
    source_id: Option<MobjId>,
    max_damage: i32,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let Some((sx, sy)) = level.mobjs.get(spot_id).map(|m| (m.x, m.y)) else {
        return;
    };
    let ids = level.mobjs.active_ids();
    for tid in ids {
        if tid == spot_id {
            continue;
        }
        let Some((tx, ty, rad, kind, t_flags)) = level
            .mobjs
            .get(tid)
            .map(|m| (m.x, m.y, m.radius, m.kind, m.flags))
        else {
            continue;
        };
        if (t_flags & flags::MF_SHOOTABLE) == 0 || kind == mt::MT_CYBORG || kind == mt::MT_SPIDER {
            continue;
        }
        let mut dist = (tx - sx).abs().max((ty - sy).abs()) - rad;
        if dist < Fixed::ZERO {
            dist = Fixed::ZERO;
        }
        let dist_int = dist.to_int();
        if dist_int >= max_damage {
            continue;
        }
        if map::check_sight(level, tid, spot_id) {
            damage_mobj(
                level,
                player,
                tid,
                Some(spot_id),
                source_id,
                max_damage - dist_int,
                rng,
                sound,
            );
        }
    }
}
