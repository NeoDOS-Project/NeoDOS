
#[allow(clippy::too_many_arguments)]
fn execute_psprite_action(
    level: &mut Level,
    player: &mut Player,
    pid: MobjId,
    slot: usize,
    action: Action,
    cmd: TicCmd,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    match action {
        Action::WeaponReady => {
            if let Some(mo) = level.mobjs.get_mut(pid) {
                if mo.state == st::S_PLAY_ATK1 || mo.state == st::S_PLAY_ATK2 {
                    mobj::set_mobj_state(level, pid, st::S_PLAY);
                }
            }
            if player.ready_weapon == WeaponType::Chainsaw
                && player.psprites[slot].state == st::S_SAW
            {
                sound.play_sfx(SfxId::SawIdle, 127, 128);
            }
            if player.pending_weapon.is_some() || !player.alive {
                let down_st = WEAPON_INFO[player.ready_weapon as usize].down_state;
                player.set_psprite(slot, down_st);
                return;
            }
            if (cmd.buttons & BT_ATTACK) != 0 {
                let auto_fire =
                    !matches!(player.ready_weapon, WeaponType::Missile | WeaponType::Bfg);
                if !player.attack_down || auto_fire {
                    player.attack_down = true;
                    fire_weapon(level, player, pid, rng, sound);
                    return;
                }
            } else {
                player.attack_down = false;
            }
            let angle_idx = (128 * level.level_time as usize) & Angle::FINEMASK;
            let ang = Angle((angle_idx as u32) << Angle::ANGLETOFINESHIFT);
            player.psprites[slot].sx = Fixed::ONE + player.bob * ang.cos();
            let sin_idx = (angle_idx & (Angle::FINEANGLES / 2 - 1)) as u32;
            let sin_ang = Angle(sin_idx << Angle::ANGLETOFINESHIFT);
            player.psprites[slot].sy = WEAPON_TOP + player.bob * sin_ang.sin();
        }
        Action::Lower => {
            player.psprites[slot].sy += LOWER_SPEED;
            if player.psprites[slot].sy < WEAPON_BOTTOM {
                return;
            }
            if !player.alive {
                player.psprites[slot].sy = WEAPON_BOTTOM;
                return;
            }
            player.bring_up_weapon();
        }
        Action::Raise => {
            player.psprites[slot].sy -= RAISE_SPEED;
            if player.psprites[slot].sy > WEAPON_TOP {
                return;
            }
            player.psprites[slot].sy = WEAPON_TOP;
            let ready = WEAPON_INFO[player.ready_weapon as usize].ready_state;
            player.set_psprite(slot, ready);
        }
        Action::ReFire => {
            if (cmd.buttons & BT_ATTACK) != 0 && player.pending_weapon.is_none() && player.alive {
                player.refire += 1;
                fire_weapon(level, player, pid, rng, sound);
            } else {
                player.refire = 0;
                check_ammo_and_switch(player);
            }
        }
        Action::CheckReload => {
            check_ammo_and_switch(player);
        }
        Action::Light0 => player.extra_light = 0,
        Action::Light1 => player.extra_light = 1,
        Action::Light2 => player.extra_light = 2,
        Action::Punch => {
            let mut dmg = ((rng.p_random() as i32 % 10) + 1) * 2;
            if player.powers[PW_STRENGTH] > 0 {
                dmg *= 10;
            }
            let mut ang = level.mobjs.get(pid).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 18;
            ang += Angle(spread);
            let aim = map::aim_line_attack(level, pid, ang, MELEE_RANGE);
            let slope = aim.map(|(s, _)| s).unwrap_or(Fixed::ZERO);
            enemy::fire_hitscan(level, player, pid, ang, MELEE_RANGE, slope, dmg, rng, sound);
            if let Some((_, target)) = aim {
                sound.play_sfx(SfxId::Punch, 127, 128);
                if let (Some(src), Some(dst)) = (level.mobjs.get(pid), level.mobjs.get(target)) {
                    let face = point_to_angle(dst.x - src.x, dst.y - src.y);
                    if let Some(m) = level.mobjs.get_mut(pid) {
                        m.angle = face;
                    }
                }
            }
        }
        Action::Saw => {
            let dmg = 2 * ((rng.p_random() as i32 % 10) + 1);
            let mut ang = level.mobjs.get(pid).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 18;
            ang += Angle(spread);
            let aim = map::aim_line_attack(level, pid, ang, MELEE_RANGE + Fixed::ONE);
            let slope = aim.map(|(s, _)| s).unwrap_or(Fixed::ZERO);
            enemy::fire_hitscan(
                level,
                player,
                pid,
                ang,
                MELEE_RANGE + Fixed::ONE,
                slope,
                dmg,
                rng,
                sound,
            );
            if aim.is_none() {
                sound.play_sfx(SfxId::SawFull, 127, 128);
            } else {
                sound.play_sfx(SfxId::SawHit, 127, 128);
                if let Some((_, target)) = aim {
                    if let (Some(src), Some(dst)) = (level.mobjs.get(pid), level.mobjs.get(target))
                    {
                        let face = point_to_angle(dst.x - src.x, dst.y - src.y);
                        if let Some(m) = level.mobjs.get_mut(pid) {
                            m.angle = face;
                        }
                    }
                }
            }
        }
        Action::FirePistol => {
            sound.play_sfx(SfxId::Pistol, 127, 128);
            mobj::set_mobj_state(level, pid, st::S_PLAY_ATK2);
            consume_ammo(player, 1);
            let flash = WEAPON_INFO[WeaponType::Pistol as usize].flash_state;
            player.psprites[1].sx = player.psprites[0].sx;
            player.psprites[1].sy = player.psprites[0].sy;
            let flash_acts = player.set_psprite(1, flash);
            for a in flash_acts {
                if matches!(a, Action::Light1 | Action::Light2 | Action::Light0) {
                    execute_psprite_action(level, player, pid, 1, a, cmd, rng, sound);
                }
            }
            fire_bullet(level, player, pid, player.refire == 0, rng, sound);
        }
        Action::FireShotgun => {
            sound.play_sfx(SfxId::Shotgun, 127, 128);
            mobj::set_mobj_state(level, pid, st::S_PLAY_ATK2);
            consume_ammo(player, 1);
            let flash = WEAPON_INFO[WeaponType::Shotgun as usize].flash_state;
            let flash_acts = player.set_psprite(1, flash);
            for a in flash_acts {
                if matches!(a, Action::Light1 | Action::Light2 | Action::Light0) {
                    execute_psprite_action(level, player, pid, 1, a, cmd, rng, sound);
                }
            }
            let base_ang = level.mobjs.get(pid).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let slope = map::aim_line_attack(level, pid, base_ang, MISSILE_RANGE)
                .map(|(s, _)| s)
                .unwrap_or(Fixed::ZERO);
            for _ in 0..7 {
                fire_pellet(level, player, pid, base_ang, slope, false, rng, sound);
            }
        }
        Action::FireShotgun2 => {
            sound.play_sfx(SfxId::Shotgun, 127, 128);
            mobj::set_mobj_state(level, pid, st::S_PLAY_ATK2);
            consume_ammo(player, 2);
            let flash = WEAPON_INFO[WeaponType::SuperShotgun as usize].flash_state;
            player.set_psprite(1, flash);
            let base_ang = level.mobjs.get(pid).map(|m| m.angle).unwrap_or(Angle::ZERO);
            let slope = map::aim_line_attack(level, pid, base_ang, MISSILE_RANGE)
                .map(|(s, _)| s)
                .unwrap_or(Fixed::ZERO);
            for _ in 0..20 {
                fire_pellet(level, player, pid, base_ang, slope, true, rng, sound);
            }
        }
        Action::FireCGun => {
            if !player.has_ammo_for(WeaponType::Chaingun) {
                return;
            }
            sound.play_sfx(SfxId::Pistol, 127, 128);
            mobj::set_mobj_state(level, pid, st::S_PLAY_ATK2);
            consume_ammo(player, 1);
            let offset = player.psprites[slot].state.saturating_sub(st::S_CHAIN1);
            let flash = WEAPON_INFO[WeaponType::Chaingun as usize].flash_state + offset;
            player.set_psprite(1, flash);
            fire_bullet(level, player, pid, player.refire == 0, rng, sound);
        }
        Action::FireMissile => {
            consume_ammo(player, 1);
            enemy::spawn_player_missile(level, pid, mt::MT_ROCKET, rng, sound);
        }
        Action::FirePlasma => {
            consume_ammo(player, 1);
            let flash = WEAPON_INFO[WeaponType::Plasma as usize].flash_state
                + (rng.p_random() as usize & 1);
            player.set_psprite(1, flash);
            enemy::spawn_player_missile(level, pid, mt::MT_PLASMA, rng, sound);
        }
        Action::FireBFG => {
            consume_ammo(player, 40);
            enemy::spawn_player_missile(level, pid, mt::MT_BFG, rng, sound);
        }
        Action::BFGsound => {
            sound.play_sfx(SfxId::Bfg, 127, 128);
        }
        _ => {}
    }
}

fn consume_ammo(player: &mut Player, amount: i32) {
    let ammo_kind = WEAPON_INFO[player.ready_weapon as usize].ammo;
    if let AmmoType::NoAmmo = ammo_kind {
        return;
    }
    let idx = ammo_kind as usize;
    player.ammo[idx] = (player.ammo[idx] - amount).max(0);
}

fn check_ammo_and_switch(player: &mut Player) -> bool {
    if player.has_ammo_for(player.ready_weapon) {
        return true;
    }
    let next = player.best_available_weapon();
    player.pending_weapon = Some(next);
    let down = WEAPON_INFO[player.ready_weapon as usize].down_state;
    player.set_psprite(0, down);
    false
}

fn fire_weapon(
    level: &mut Level,
    player: &mut Player,
    pid: MobjId,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    if !check_ammo_and_switch(player) {
        return;
    }
    mobj::set_mobj_state(level, pid, st::S_PLAY_ATK1);
    let atk = WEAPON_INFO[player.ready_weapon as usize].atk_state;
    let actions = player.set_psprite(0, atk);
    for act in actions {
        execute_psprite_action(level, player, pid, 0, act, TicCmd::default(), rng, sound);
    }
}

fn fire_bullet(
    level: &mut Level,
    player: &mut Player,
    pid: MobjId,
    accurate: bool,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let mut ang = level.mobjs.get(pid).map(|m| m.angle).unwrap_or(Angle::ZERO);
    let slope = map::aim_line_attack(level, pid, ang, MISSILE_RANGE)
        .map(|(s, _)| s)
        .unwrap_or(Fixed::ZERO);
    if !accurate {
        let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << 18;
        ang += Angle(spread);
    }
    let dmg = 5 * ((rng.p_random() as i32 % 3) + 1);
    enemy::fire_hitscan(
        level,
        player,
        pid,
        ang,
        MISSILE_RANGE,
        slope,
        dmg,
        rng,
        sound,
    );
}

#[allow(clippy::too_many_arguments)]
fn fire_pellet(
    level: &mut Level,
    player: &mut Player,
    pid: MobjId,
    base_ang: Angle,
    base_slope: Fixed,
    super_shotgun: bool,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let shift = if super_shotgun { 19 } else { 18 };
    let spread = ((rng.p_random() as i32 - rng.p_random() as i32) as u32) << shift;
    let ang = base_ang + Angle(spread);
    let slope = if super_shotgun {
        let vspread = (rng.p_random() as i32 - rng.p_random() as i32) << 5;
        base_slope + Fixed::from_raw(vspread)
    } else {
        base_slope
    };
    let dmg = 5 * ((rng.p_random() as i32 % 3) + 1);
    enemy::fire_hitscan(
        level,
        player,
        pid,
        ang,
        MISSILE_RANGE,
        slope,
        dmg,
        rng,
        sound,
    );
}

pub fn touch_special_thing(
    level: &mut Level,
    player: &mut Player,
    special_id: MobjId,
    sound: &mut dyn SoundBackend,
) {
    let Some(pid) = level.player_mobj else {
        return;
    };
    let (Some(sp), Some(pl_mo)) = (level.mobjs.get(special_id), level.mobjs.get(pid)) else {
        return;
    };
    if !player.alive || pl_mo.health <= 0 {
        return;
    }
    let delta = sp.z - pl_mo.z;
    if delta > pl_mo.height || delta < Fixed::from_int(-8) {
        return;
    }

    let sprite = sp.sprite;
    let sp_flags = sp.flags;
    let mut sfx = SfxId::ItemUp;
    let mut picked = true;

    match sprite {
        spr::SPR_ARM1 => {
            picked = give_armor(player, 1);
            if picked {
                player.set_message("Picked up the armor.");
            }
        }
        spr::SPR_ARM2 => {
            picked = give_armor(player, 2);
            if picked {
                player.set_message("Picked up the MegaArmor!");
            }
        }
        spr::SPR_BON1 => {
            player.health = (player.health + 1).min(200);
            sync_health(level, pid, player.health);
            player.set_message("Picked up a health bonus.");
        }
        spr::SPR_BON2 => {
            player.armor_points = (player.armor_points + 1).min(200);
            if player.armor_type == 0 {
                player.armor_type = 1;
            }
            player.set_message("Picked up an armor bonus.");
        }
        spr::SPR_SOUL => {
            player.health = (player.health + 100).min(200);
            sync_health(level, pid, player.health);
            player.set_message("Supercharge!");
            sfx = SfxId::PowerUp;
        }
        spr::SPR_MEGA => {
            player.health = 200;
            sync_health(level, pid, player.health);
            give_armor(player, 2);
            player.set_message("Megasphere!");
            sfx = SfxId::PowerUp;
        }
        spr::SPR_BKEY => {
            if !player.cards.blue_card {
                player.set_message("Picked up a blue keycard.");
            }
            player.cards.blue_card = true;
        }
        spr::SPR_YKEY => {
            if !player.cards.yellow_card {
                player.set_message("Picked up a yellow keycard.");
            }
            player.cards.yellow_card = true;
        }
        spr::SPR_RKEY => {
            if !player.cards.red_card {
                player.set_message("Picked up a red keycard.");
            }
            player.cards.red_card = true;
        }
        spr::SPR_BSKU => {
            if !player.cards.blue_skull {
                player.set_message("Picked up a blue skull key.");
            }
            player.cards.blue_skull = true;
        }
        spr::SPR_YSKU => {
            if !player.cards.yellow_skull {
                player.set_message("Picked up a yellow skull key.");
            }
            player.cards.yellow_skull = true;
        }
        spr::SPR_RSKU => {
            if !player.cards.red_skull {
                player.set_message("Picked up a red skull key.");
            }
            player.cards.red_skull = true;
        }
        spr::SPR_STIM => {
            picked = give_body(level, player, pid, 10);
            if picked {
                player.set_message("Picked up a stimpack.");
            }
        }
        spr::SPR_MEDI => {
            let low = player.health < 25;
            picked = give_body(level, player, pid, 25);
            if picked {
                player.set_message(if low {
                    "Picked up a medikit that you REALLY need!"
                } else {
                    "Picked up a medikit."
                });
            }
        }
        spr::SPR_PINV => {
            picked = give_power(player, PW_INVULNERABILITY, 30 * 35);
            if picked {
                player.set_message("Invulnerability!");
                sfx = SfxId::PowerUp;
            }
        }
        spr::SPR_PSTR => {
            picked = give_power(player, PW_STRENGTH, 1);
            give_body(level, player, pid, 100);
            if player.ready_weapon != WeaponType::Fist {
                player.pending_weapon = Some(WeaponType::Fist);
            }
            player.set_message("Berserk!");
            sfx = SfxId::PowerUp;
        }
        spr::SPR_PINS => {
            picked = give_power(player, PW_INVISIBILITY, 60 * 35);
            if picked {
                player.set_message("Partial Invisibility");
                if let Some(m) = level.mobjs.get_mut(pid) {
                    m.flags |= flags::MF_SHADOW;
                }
                sfx = SfxId::PowerUp;
            }
        }
        spr::SPR_SUIT => {
            picked = give_power(player, PW_IRONFEET, 60 * 35);
            if picked {
                player.set_message("Radiation Shielding Suit");
                sfx = SfxId::PowerUp;
            }
        }
        spr::SPR_PMAP => {
            picked = give_power(player, PW_ALLMAP, 1);
            if picked {
                player.set_message("Computer Area Map");
                sfx = SfxId::PowerUp;
            }
        }
        spr::SPR_PVIS => {
            picked = give_power(player, PW_INFRARED, 120 * 35);
            if picked {
                player.set_message("Light Amplification Visor");
                sfx = SfxId::PowerUp;
            }
        }
        spr::SPR_CLIP => {
            let clips = if (sp_flags & flags::MF_DROPPED) != 0 {
                0
            } else {
                1
            };
            picked = give_ammo(player, AmmoType::Clip, clips);
            if picked {
                player.set_message("Picked up a clip.");
            }
        }
        spr::SPR_AMMO => {
            picked = give_ammo(player, AmmoType::Clip, 5);
            if picked {
                player.set_message("Picked up a box of bullets.");
            }
        }
        spr::SPR_ROCK => {
            picked = give_ammo(player, AmmoType::Missile, 1);
            if picked {
                player.set_message("Picked up a rocket.");
            }
        }
        spr::SPR_BROK => {
            picked = give_ammo(player, AmmoType::Missile, 5);
            if picked {
                player.set_message("Picked up a box of rockets.");
            }
        }
        spr::SPR_CELL => {
            picked = give_ammo(player, AmmoType::Cell, 1);
            if picked {
                player.set_message("Picked up an energy cell.");
            }
        }
        spr::SPR_CELP => {
            picked = give_ammo(player, AmmoType::Cell, 5);
            if picked {
                player.set_message("Picked up an energy cell pack.");
            }
        }
        spr::SPR_SHEL => {
            picked = give_ammo(player, AmmoType::Shell, 1);
            if picked {
                player.set_message("Picked up 4 shotgun shells.");
            }
        }
        spr::SPR_SBOX => {
            picked = give_ammo(player, AmmoType::Shell, 5);
            if picked {
                player.set_message("Picked up a box of shotgun shells.");
            }
        }
        spr::SPR_BPAK => {
            if !player.backpack {
                for m in &mut player.max_ammo {
                    *m *= 2;
                }
                player.backpack = true;
            }
            for ammo in [
                AmmoType::Clip,
                AmmoType::Shell,
                AmmoType::Cell,
                AmmoType::Missile,
            ] {
                give_ammo(player, ammo, 1);
            }
            player.set_message("Picked up a backpack full of ammo!");
        }
        spr::SPR_SHOT => {
            picked = give_weapon(
                player,
                WeaponType::Shotgun,
                (sp_flags & flags::MF_DROPPED) != 0,
            );
            if picked {
                player.set_message("You got the shotgun!");
                sfx = SfxId::WeaponUp;
            }
        }
        spr::SPR_MGUN => {
            picked = give_weapon(
                player,
                WeaponType::Chaingun,
                (sp_flags & flags::MF_DROPPED) != 0,
            );
            if picked {
                player.set_message("You got the chaingun!");
                sfx = SfxId::WeaponUp;
            }
        }
        spr::SPR_LAUN => {
            picked = give_weapon(player, WeaponType::Missile, false);
            if picked {
                player.set_message("You got the rocket launcher!");
                sfx = SfxId::WeaponUp;
            }
        }
        spr::SPR_PLAS => {
            picked = give_weapon(player, WeaponType::Plasma, false);
            if picked {
                player.set_message("You got the plasma gun!");
                sfx = SfxId::WeaponUp;
            }
        }
        spr::SPR_BFUG => {
            picked = give_weapon(player, WeaponType::Bfg, false);
            if picked {
                player.set_message("You got the BFG9000!");
                sfx = SfxId::WeaponUp;
            }
        }
        spr::SPR_CSAW => {
            picked = give_weapon(player, WeaponType::Chainsaw, false);
            if picked {
                player.set_message("A chainsaw! Find some meat!");
                sfx = SfxId::WeaponUp;
            }
        }
        spr::SPR_SGN2 => {
            picked = give_weapon(
                player,
                WeaponType::SuperShotgun,
                (sp_flags & flags::MF_DROPPED) != 0,
            );
            if picked {
                player.set_message("You got the super shotgun!");
                sfx = SfxId::WeaponUp;
            }
        }
        _ => picked = false,
    }

    if !picked {
        return;
    }
    if (sp_flags & flags::MF_COUNTITEM) != 0 {
        player.item_count += 1;
    }
    player.bonus_count += 6;
    sound.play_sfx(sfx, 127, 128);
    level.mobjs.remove(special_id);
}

fn sync_health(level: &mut Level, pid: MobjId, health: i32) {
    if let Some(m) = level.mobjs.get_mut(pid) {
        m.health = health;
    }
}

fn give_body(level: &mut Level, player: &mut Player, pid: MobjId, num: i32) -> bool {
    if player.health >= 100 {
        return false;
    }
    player.health = (player.health + num).min(100);
    sync_health(level, pid, player.health);
    true
}

fn give_armor(player: &mut Player, armor_type: i32) -> bool {
    let hits = armor_type * 100;
    if player.armor_points >= hits {
        return false;
    }
    player.armor_type = armor_type;
    player.armor_points = hits;
    true
}

fn give_power(player: &mut Player, idx: usize, tics: i32) -> bool {
    if (idx == PW_STRENGTH || idx == PW_ALLMAP) && player.powers[idx] > 0 {
        return false;
    }
    player.powers[idx] = tics;
    true
}
