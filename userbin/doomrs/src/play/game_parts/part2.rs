
fn render_level_and_hud(
    renderer: &mut Renderer,
    fb: &mut Framebuffer,
    assets: &EngineAssets,
    level: &Level,
    player: &Player,
    automap: bool,
    tic_count: u32,
) {
    if automap {
        draw_automap(fb, level);
    } else if let Some(pm) = level.player_mobj.and_then(|pid| level.mobjs.get(pid)) {
        let view = ViewParams {
            x: pm.x,
            y: pm.y,
            z: player.view_z,
            angle: pm.angle,
            extra_light: player.extra_light,
            fixed_colormap: player.fixed_colormap,
        };
        let render_assets = RenderAssets {
            textures: &assets.textures,
            flats: &assets.flats,
            sprites: &assets.sprites,
            colormaps: &assets.colormaps,
        };
        let sprites = level.collect_render_sprites();
        let psprites = player.collect_psprites();
        renderer.set_view_height(168);
        renderer.render_view(fb, &level.map, &render_assets, &view, &sprites, &psprites);
    }
    draw_status_bar(fb, &assets.ui, player, tic_count);
    if let Some((msg, _)) = player.message {
        draw_text(fb, &assets.ui, 0, 0, msg);
    }
}

fn draw_automap(fb: &mut Framebuffer, level: &Level) {
    fb.fill_rect(0, 0, SCREEN_WIDTH, 168, 0);
    let Some(pm) = level.player_mobj.and_then(|pid| level.mobjs.get(pid)) else {
        return;
    };
    let scale_shift = 20;
    let cx = 160i32;
    let cy = 84i32;

    for ld in &level.map.linedefs {
        let v1 = level.map.vertexes[ld.v1];
        let v2 = level.map.vertexes[ld.v2];
        let x1 = cx + ((v1.x - pm.x).raw() >> scale_shift);
        let y1 = cy - ((v1.y - pm.y).raw() >> scale_shift);
        let x2 = cx + ((v2.x - pm.x).raw() >> scale_shift);
        let y2 = cy - ((v2.y - pm.y).raw() >> scale_shift);
        if y1.max(y2) < 0 || y1.min(y2) >= 168 {
            continue;
        }
        let color = if ld.back_sector.is_none() { 176 } else { 164 };
        fb.draw_line(x1, y1.clamp(0, 167), x2, y2.clamp(0, 167), color);
    }

    let tip_x = cx + ((Fixed::from_int(48) * pm.angle.cos()).raw() >> 19);
    let tip_y = cy - ((Fixed::from_int(48) * pm.angle.sin()).raw() >> 19);
    fb.draw_line(cx, cy, tip_x, tip_y.clamp(0, 167), 4);
}

fn draw_status_bar(fb: &mut Framebuffer, ui: &UiPatches, player: &Player, tic_count: u32) {
    if let Some(stbar) = &ui.stbar {
        fb.draw_patch_direct(0, 168, stbar);
    } else {
        fb.fill_rect(0, 168, SCREEN_WIDTH, 32, 96);
    }

    let ammo_kind = WEAPON_INFO[player.ready_weapon as usize].ammo;
    if !matches!(ammo_kind, AmmoType::NoAmmo) {
        draw_tall_number(fb, ui, 44, 171, player.ammo[ammo_kind as usize]);
    }

    draw_tall_number(fb, ui, 90, 171, player.health);
    if let Some(pct) = &ui.sttpercent {
        fb.draw_patch(90, 171, pct);
    }

    draw_tall_number(fb, ui, 221, 171, player.armor_points);
    if let Some(pct) = &ui.sttpercent {
        fb.draw_patch(221, 171, pct);
    }

    let arms = [
        (WeaponType::Pistol, 2, 111, 172),
        (WeaponType::Shotgun, 3, 123, 172),
        (WeaponType::Chaingun, 4, 135, 172),
        (WeaponType::Missile, 5, 111, 182),
        (WeaponType::Plasma, 6, 123, 182),
        (WeaponType::Bfg, 7, 135, 182),
    ];
    for (w, digit, x, y) in arms {
        let patch = if player.weapon_owned[w as usize] {
            ui.stysnum[digit].as_ref()
        } else {
            ui.stgnum[digit].as_ref()
        };
        if let Some(p) = patch {
            fb.draw_patch(x, y, p);
        }
    }

    if !player.alive {
        if let Some(dead) = &ui.face_dead {
            fb.draw_patch(143, 168, dead);
        }
    } else if !ui.faces.is_empty() {
        let pain = ((100 - player.health).clamp(0, 99) / 20) as usize;
        let turn = ((tic_count / 17) % 3) as usize;
        let idx = (pain * 3 + turn).min(ui.faces.len() - 1);
        fb.draw_patch(143, 168, &ui.faces[idx]);
    }

    if player.cards.blue_skull {
        if let Some(p) = &ui.stkeys[3] {
            fb.draw_patch(239, 171, p);
        }
    } else if player.cards.blue_card {
        if let Some(p) = &ui.stkeys[0] {
            fb.draw_patch(239, 171, p);
        }
    }
    if player.cards.yellow_skull {
        if let Some(p) = &ui.stkeys[4] {
            fb.draw_patch(239, 181, p);
        }
    } else if player.cards.yellow_card {
        if let Some(p) = &ui.stkeys[1] {
            fb.draw_patch(239, 181, p);
        }
    }
    if player.cards.red_skull {
        if let Some(p) = &ui.stkeys[5] {
            fb.draw_patch(239, 191, p);
        }
    } else if player.cards.red_card {
        if let Some(p) = &ui.stkeys[2] {
            fb.draw_patch(239, 191, p);
        }
    }

    let ammo_rows = [(0usize, 173), (1, 179), (3, 185), (2, 191)];
    for (idx, y) in ammo_rows {
        draw_small_number(fb, ui, 288, y, player.ammo[idx]);
        draw_small_number(fb, ui, 314, y, player.max_ammo[idx]);
    }
}

fn draw_tall_number(fb: &mut Framebuffer, ui: &UiPatches, right_x: i32, y: i32, val: i32) {
    let mut x = right_x;
    let mut n = val.max(0);
    let w = ui.sttnum[0].as_ref().map(|p| p.width as i32).unwrap_or(14);
    if n == 0 {
        if let Some(p) = &ui.sttnum[0] {
            fb.draw_patch(x - w, y, p);
        }
        return;
    }
    while n > 0 {
        x -= w;
        let d = (n % 10) as usize;
        if let Some(p) = &ui.sttnum[d] {
            fb.draw_patch(x, y, p);
        }
        n /= 10;
    }
}

fn draw_small_number(fb: &mut Framebuffer, ui: &UiPatches, right_x: i32, y: i32, val: i32) {
    let mut x = right_x;
    let mut n = val.max(0);
    if n == 0 {
        if let Some(p) = &ui.stysnum[0] {
            fb.draw_patch(x - 4, y, p);
        }
        return;
    }
    while n > 0 {
        x -= 4;
        let d = (n % 10) as usize;
        if let Some(p) = &ui.stysnum[d] {
            fb.draw_patch(x, y, p);
        }
        n /= 10;
    }
}

fn draw_text(fb: &mut Framebuffer, ui: &UiPatches, start_x: i32, start_y: i32, text: &str) {
    let mut x = start_x;
    let mut y = start_y;
    for ch in text.bytes() {
        let up = ch.to_ascii_uppercase();
        if up == b'\n' {
            x = start_x;
            y += 10;
            continue;
        }
        if up == b' ' {
            x += 4;
            continue;
        }
        if (33..=95).contains(&up) {
            if let Some(p) = &ui.font[(up - 33) as usize] {
                if x + p.width as i32 > SCREEN_WIDTH as i32 {
                    break;
                }
                fb.draw_patch(x, y, p);
                x += p.width as i32;
                continue;
            }
        }
        x += 4;
    }
}

fn draw_menu(fb: &mut Framebuffer, ui: &UiPatches, menu: MenuState, tic_count: u32) {
    let skull = ui.m_skull[((tic_count / 8) & 1) as usize].as_ref();
    match menu {
        MenuState::Closed => {}
        MenuState::Main { sel } => {
            if let Some(p) = &ui.m_doom {
                fb.draw_patch(94, 2, p);
            }
            if let Some(p) = &ui.m_ngame {
                fb.draw_patch(97, 72, p);
            } else {
                draw_text(fb, ui, 97, 76, "NEW GAME");
            }
            if let Some(p) = &ui.m_quitg {
                fb.draw_patch(97, 92, p);
            } else {
                draw_text(fb, ui, 97, 96, "QUIT GAME");
            }
            if let Some(sk) = skull {
                fb.draw_patch(65, 67 + sel as i32 * 20, sk);
            }
        }
        MenuState::Episode { sel } => {
            if let Some(p) = &ui.m_episod {
                fb.draw_patch(54, 38, p);
            }
            let max_ep = if ui.m_epi[3].is_some() { 4 } else { 3 };
            for (i, slot) in ui.m_epi.iter().enumerate().take(max_ep) {
                if let Some(p) = slot {
                    fb.draw_patch(48, 63 + i as i32 * 16, p);
                }
            }
            if let Some(sk) = skull {
                fb.draw_patch(16, 58 + sel as i32 * 16, sk);
            }
        }
        MenuState::Skill { sel, .. } => {
            if let Some(p) = &ui.m_newg {
                fb.draw_patch(96, 14, p);
            }
            if let Some(p) = &ui.m_skill {
                fb.draw_patch(54, 38, p);
            }
            for (i, slot) in ui.m_skills.iter().enumerate() {
                if let Some(p) = slot {
                    fb.draw_patch(48, 63 + i as i32 * 16, p);
                }
            }
            if let Some(sk) = skull {
                fb.draw_patch(16, 58 + sel as i32 * 16, sk);
            }
        }
        MenuState::QuitConfirm => {
            fb.fill_rect(40, 80, 240, 40, 0);
            draw_text(fb, ui, 64, 92, "QUIT DOOM? (Y/N)");
        }
    }
}

