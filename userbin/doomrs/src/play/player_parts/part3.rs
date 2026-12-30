
fn give_ammo(player: &mut Player, ammo: AmmoType, clips: i32) -> bool {
    let (AmmoType::Clip | AmmoType::Shell | AmmoType::Cell | AmmoType::Missile) = ammo else {
        return false;
    };
    let idx = ammo as usize;
    if player.ammo[idx] == player.max_ammo[idx] {
        return false;
    }
    let add = if clips == 0 {
        CLIP_AMMO[idx] / 2
    } else {
        clips * CLIP_AMMO[idx]
    };
    let was_zero = player.ammo[idx] == 0;
    player.ammo[idx] = (player.ammo[idx] + add).min(player.max_ammo[idx]);

    if was_zero {
        match ammo {
            AmmoType::Clip if player.ready_weapon == WeaponType::Fist => {
                if player.weapon_owned[WeaponType::Chaingun as usize] {
                    player.pending_weapon = Some(WeaponType::Chaingun);
                } else {
                    player.pending_weapon = Some(WeaponType::Pistol);
                }
            }
            AmmoType::Shell
                if matches!(player.ready_weapon, WeaponType::Fist | WeaponType::Pistol)
                    && player.weapon_owned[WeaponType::Shotgun as usize] =>
            {
                player.pending_weapon = Some(WeaponType::Shotgun);
            }
            AmmoType::Cell
                if matches!(player.ready_weapon, WeaponType::Fist | WeaponType::Pistol)
                    && player.weapon_owned[WeaponType::Plasma as usize] =>
            {
                player.pending_weapon = Some(WeaponType::Plasma);
            }
            _ => {}
        }
    }
    true
}

fn give_weapon(player: &mut Player, weapon: WeaponType, dropped: bool) -> bool {
    let ammo_kind = WEAPON_INFO[weapon as usize].ammo;
    let gave_ammo = match ammo_kind {
        AmmoType::NoAmmo => false,
        _ => give_ammo(player, ammo_kind, if dropped { 1 } else { 2 }),
    };
    let gave_weapon = if !player.weapon_owned[weapon as usize] {
        player.weapon_owned[weapon as usize] = true;
        player.pending_weapon = Some(weapon);
        true
    } else {
        false
    };
    gave_weapon || gave_ammo
}

