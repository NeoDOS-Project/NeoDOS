
pub fn activate_use_line(
    level: &mut Level,
    user_id: MobjId,
    line_idx: usize,
    side: usize,
    cards: &KeyCards,
    sound: &mut dyn SoundBackend,
) -> SpecialEffect {
    if side != 0 {
        return SpecialEffect::None;
    }
    let is_player = level.mobjs.get(user_id).is_some_and(|m| m.is_player);
    let special = level.map.linedefs[line_idx].special;
    let flags = level.map.linedefs[line_idx].flags;
    let tag = level.map.linedefs[line_idx].tag;

    if !is_player {
        // Monsters can only open unlocked manual doors without ML_SECRET.
        if (flags & 32) != 0 || !matches!(special, 1 | 32 | 33 | 34) {
            return SpecialEffect::None;
        }
    }

    match special {
        1 | 26 | 27 | 28 | 31 | 32 | 33 | 34 | 117 | 118 => {
            return vertical_door(level, line_idx, is_player, cards, sound);
        }
        7 => {
            if build_stairs(
                level,
                line_idx,
                Fixed::from_int(8),
                Fixed::from_raw(FLOOR_SPEED.raw() / 4),
            ) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        9 => {
            if do_donut(level, line_idx) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        11 => {
            change_switch_texture(level, line_idx, false, sound);
            return SpecialEffect::ExitNormal;
        }
        14 => {
            if do_plat(level, line_idx, PlatKind::RaiseAndChange, 32, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        15 => {
            if do_plat(level, line_idx, PlatKind::RaiseAndChange, 24, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        18 => {
            if do_floor(level, line_idx, FloorKind::RaiseToNearest, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        20 => {
            if do_plat(level, line_idx, PlatKind::RaiseToNearestAndChange, 0, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        21 => {
            if do_plat(level, line_idx, PlatKind::DownWaitUpStay, 0, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        23 => {
            if do_floor(level, line_idx, FloorKind::LowerToLowest, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        29 => {
            if do_door(level, line_idx, DoorKind::Normal, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        41 => {
            if do_ceiling(level, line_idx, CeilingKind::LowerToFloor) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        49 => {
            if do_ceiling(level, line_idx, CeilingKind::CrushAndRaise) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        50 => {
            if do_door(level, line_idx, DoorKind::Close, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        51 => {
            change_switch_texture(level, line_idx, false, sound);
            return SpecialEffect::ExitSecret;
        }
        55 => {
            if do_floor(level, line_idx, FloorKind::RaiseCrush, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        71 => {
            if do_floor(level, line_idx, FloorKind::TurboLower, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        101 => {
            if do_floor(level, line_idx, FloorKind::RaiseToLowestCeiling, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        102 => {
            if do_floor(level, line_idx, FloorKind::LowerToHighest, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        103 => {
            if do_door(level, line_idx, DoorKind::Open, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        111 => {
            if do_door(level, line_idx, DoorKind::BlazeRaise, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        112 => {
            if do_door(level, line_idx, DoorKind::BlazeOpen, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        113 => {
            if do_door(level, line_idx, DoorKind::BlazeClose, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        122 => {
            if do_plat(level, line_idx, PlatKind::BlazeDWUS, 0, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        127 => {
            if build_stairs(
                level,
                line_idx,
                Fixed::from_int(16),
                FLOOR_SPEED * Fixed::from_int(4),
            ) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        131 => {
            if do_floor(level, line_idx, FloorKind::RaiseTurbo, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }
        133 | 135 | 137 => {
            return locked_switch_door(level, line_idx, special, false, cards, sound);
        }
        140 => {
            if do_floor(level, line_idx, FloorKind::Raise512, sound) {
                change_switch_texture(level, line_idx, false, sound);
            }
        }

        // Repeatable switches
        42 => {
            if do_door(level, line_idx, DoorKind::Close, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        43 => {
            if do_ceiling(level, line_idx, CeilingKind::LowerToFloor) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        45 => {
            if do_floor(level, line_idx, FloorKind::LowerToHighest, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        60 => {
            if do_floor(level, line_idx, FloorKind::LowerToLowest, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        61 => {
            if do_door(level, line_idx, DoorKind::Open, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        62 => {
            if do_plat(level, line_idx, PlatKind::DownWaitUpStay, 0, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        63 => {
            if do_door(level, line_idx, DoorKind::Normal, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        64 => {
            if do_floor(level, line_idx, FloorKind::RaiseToLowestCeiling, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        65 => {
            if do_floor(level, line_idx, FloorKind::RaiseCrush, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        66 => {
            if do_plat(level, line_idx, PlatKind::RaiseAndChange, 24, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        67 => {
            if do_plat(level, line_idx, PlatKind::RaiseAndChange, 32, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        68 => {
            if do_plat(level, line_idx, PlatKind::RaiseToNearestAndChange, 0, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        69 => {
            if do_floor(level, line_idx, FloorKind::RaiseToNearest, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        70 => {
            if do_floor(level, line_idx, FloorKind::TurboLower, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        99 | 134 | 136 => {
            return locked_switch_door(level, line_idx, special, true, cards, sound);
        }
        114 => {
            if do_door(level, line_idx, DoorKind::BlazeRaise, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        115 => {
            if do_door(level, line_idx, DoorKind::BlazeOpen, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        116 => {
            if do_door(level, line_idx, DoorKind::BlazeClose, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        123 => {
            if do_plat(level, line_idx, PlatKind::BlazeDWUS, 0, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        132 => {
            if do_floor(level, line_idx, FloorKind::RaiseTurbo, sound) {
                change_switch_texture(level, line_idx, true, sound);
            }
        }
        138 => {
            light_turn_on(&mut level.map, tag, 255);
            change_switch_texture(level, line_idx, true, sound);
        }
        139 => {
            light_turn_on(&mut level.map, tag, 35);
            change_switch_texture(level, line_idx, true, sound);
        }
        _ => {}
    }

    SpecialEffect::None
}

fn check_lock(special: i16, cards: &KeyCards) -> Option<&'static str> {
    match special {
        26 | 32 | 99 | 133 if !cards.blue_card && !cards.blue_skull => Some(if special >= 99 {
            "You need a blue key to activate this object"
        } else {
            "You need a blue key to open this door"
        }),
        27 | 34 | 136 | 137 if !cards.yellow_card && !cards.yellow_skull => {
            Some(if special >= 136 {
                "You need a yellow key to activate this object"
            } else {
                "You need a yellow key to open this door"
            })
        }
        28 | 33 | 134 | 135 if !cards.red_card && !cards.red_skull => Some(if special >= 134 {
            "You need a red key to activate this object"
        } else {
            "You need a red key to open this door"
        }),
        _ => None,
    }
}

fn locked_switch_door(
    level: &mut Level,
    line_idx: usize,
    special: i16,
    use_again: bool,
    cards: &KeyCards,
    sound: &mut dyn SoundBackend,
) -> SpecialEffect {
    if let Some(msg) = check_lock(special, cards) {
        sound.play_sfx(SfxId::Oof, 127, 128);
        return SpecialEffect::Message(msg);
    }
    if do_door(level, line_idx, DoorKind::BlazeOpen, sound) {
        change_switch_texture(level, line_idx, use_again, sound);
    }
    SpecialEffect::None
}

fn vertical_door(
    level: &mut Level,
    line_idx: usize,
    is_player: bool,
    cards: &KeyCards,
    sound: &mut dyn SoundBackend,
) -> SpecialEffect {
    let special = level.map.linedefs[line_idx].special;
    if is_player {
        if let Some(msg) = check_lock(special, cards) {
            sound.play_sfx(SfxId::Oof, 127, 128);
            return SpecialEffect::Message(msg);
        }
    }

    let Some(sec) = level.map.linedefs[line_idx].back_sector else {
        return SpecialEffect::None;
    };

    if level.active_sector_thinker[sec] {
        for th in &mut level.thinkers {
            if let SectorThinker::Door {
                sector, direction, ..
            } = th
            {
                if *sector == sec {
                    if matches!(special, 1 | 26 | 27 | 28 | 117) {
                        *direction = if *direction == -1 {
                            1
                        } else if !is_player {
                            return SpecialEffect::None;
                        } else {
                            -1
                        };
                    }
                    return SpecialEffect::None;
                }
            }
        }
        return SpecialEffect::None;
    }

    let (kind, speed, sfx) = match special {
        31..=34 => {
            level.map.linedefs[line_idx].special = 0;
            (DoorKind::Open, VDOOR_SPEED, SfxId::DoorOpen)
        }
        117 => (
            DoorKind::BlazeRaise,
            VDOOR_SPEED * Fixed::from_int(4),
            SfxId::BlazeOpen,
        ),
        118 => {
            level.map.linedefs[line_idx].special = 0;
            (
                DoorKind::BlazeOpen,
                VDOOR_SPEED * Fixed::from_int(4),
                SfxId::BlazeOpen,
            )
        }
        _ => (DoorKind::Normal, VDOOR_SPEED, SfxId::DoorOpen),
    };

    sound.play_sfx(sfx, 127, 128);
    let top_height = find_lowest_ceiling_surrounding(&level.map, sec) - Fixed::from_int(4);
    level.active_sector_thinker[sec] = true;
    level.thinkers.push(SectorThinker::Door {
        sector: sec,
        kind,
        top_height,
        speed,
        direction: 1,
        top_wait: VDOOR_WAIT,
        top_countdown: VDOOR_WAIT,
    });
    SpecialEffect::None
}

pub fn activate_cross_line(
    level: &mut Level,
    thing_id: MobjId,
    line_idx: usize,
    side: usize,
    sound: &mut dyn SoundBackend,
) -> SpecialEffect {
    let Some((is_player, is_missile)) = level
        .mobjs
        .get(thing_id)
        .map(|m| (m.is_player, (m.flags & crate::info::flags::MF_MISSILE) != 0))
    else {
        return SpecialEffect::None;
    };
    if is_missile {
        return SpecialEffect::None;
    }
    let special = level.map.linedefs[line_idx].special;
    let tag = level.map.linedefs[line_idx].tag;
    if !is_player && !matches!(special, 39 | 97 | 125 | 126 | 4 | 10 | 88) {
        return SpecialEffect::None;
    }

    let mut clear_special = false;
    let mut effect = SpecialEffect::None;

    match special {
        2 => {
            do_door(level, line_idx, DoorKind::Open, sound);
            clear_special = true;
        }
        3 => {
            do_door(level, line_idx, DoorKind::Close, sound);
            clear_special = true;
        }
        4 => {
            do_door(level, line_idx, DoorKind::Normal, sound);
            clear_special = true;
        }
        5 => {
            do_floor(level, line_idx, FloorKind::RaiseToLowestCeiling, sound);
            clear_special = true;
        }
        6 => {
            do_ceiling(level, line_idx, CeilingKind::FastCrushAndRaise);
            clear_special = true;
        }
        8 => {
            build_stairs(
                level,
                line_idx,
                Fixed::from_int(8),
                Fixed::from_raw(FLOOR_SPEED.raw() / 4),
            );
            clear_special = true;
        }
        10 => {
            do_plat(level, line_idx, PlatKind::DownWaitUpStay, 0, sound);
            clear_special = true;
        }
        12 => {
            light_turn_on(&mut level.map, tag, 0);
            clear_special = true;
        }
        13 => {
            light_turn_on(&mut level.map, tag, 255);
            clear_special = true;
        }
        16 => {
            do_door(level, line_idx, DoorKind::Close30ThenOpen, sound);
            clear_special = true;
        }
        17 => {
            start_light_strobing(level, tag);
            clear_special = true;
        }
        19 => {
            do_floor(level, line_idx, FloorKind::LowerToHighest, sound);
            clear_special = true;
        }
        22 => {
            do_plat(level, line_idx, PlatKind::RaiseToNearestAndChange, 0, sound);
            clear_special = true;
        }
        25 => {
            do_ceiling(level, line_idx, CeilingKind::CrushAndRaise);
            clear_special = true;
        }
        30 => {
            do_floor(level, line_idx, FloorKind::RaiseByTexture, sound);
            clear_special = true;
        }
        35 => {
            light_turn_on(&mut level.map, tag, 35);
            clear_special = true;
        }
        36 => {
            do_floor(level, line_idx, FloorKind::TurboLower, sound);
            clear_special = true;
        }
        37 => {
            do_floor(level, line_idx, FloorKind::LowerAndChange, sound);
            clear_special = true;
        }
        38 => {
            do_floor(level, line_idx, FloorKind::LowerToLowest, sound);
            clear_special = true;
        }
        39 => {
            if teleport(level, line_idx, side, thing_id, sound) {
                effect = SpecialEffect::Teleported;
            }
            clear_special = true;
        }
        40 => {
            do_ceiling(level, line_idx, CeilingKind::RaiseToHighest);
            do_floor(level, line_idx, FloorKind::LowerToLowest, sound);
            clear_special = true;
        }
        44 => {
            do_ceiling(level, line_idx, CeilingKind::LowerAndCrush);
            clear_special = true;
        }
        52 => return SpecialEffect::ExitNormal,
        53 => {
            do_plat(level, line_idx, PlatKind::PerpetualRaise, 0, sound);
            clear_special = true;
        }
        54 => {
            stop_plat(level, level.map.linedefs[line_idx].tag);
            clear_special = true;
        }
        56 => {
            do_floor(level, line_idx, FloorKind::RaiseCrush, sound);
            clear_special = true;
        }
        57 => {
            stop_ceiling(level, level.map.linedefs[line_idx].tag);
            clear_special = true;
        }
        58 => {
            do_floor(level, line_idx, FloorKind::Raise24, sound);
            clear_special = true;
        }
        59 => {
            do_floor(level, line_idx, FloorKind::Raise24AndChange, sound);
            clear_special = true;
        }
        100 => {
            build_stairs(
                level,
                line_idx,
                Fixed::from_int(16),
                FLOOR_SPEED * Fixed::from_int(4),
            );
            clear_special = true;
        }
        104 => {
            turn_tag_lights_off(&mut level.map, tag);
            clear_special = true;
        }
        108 => {
            do_door(level, line_idx, DoorKind::BlazeRaise, sound);
            clear_special = true;
        }
        109 => {
            do_door(level, line_idx, DoorKind::BlazeOpen, sound);
            clear_special = true;
        }
        110 => {
            do_door(level, line_idx, DoorKind::BlazeClose, sound);
            clear_special = true;
        }
        119 => {
            do_floor(level, line_idx, FloorKind::RaiseToNearest, sound);
            clear_special = true;
        }
        121 => {
            do_plat(level, line_idx, PlatKind::BlazeDWUS, 0, sound);
            clear_special = true;
        }
        124 => return SpecialEffect::ExitSecret,
        125 => {
            if !is_player && teleport(level, line_idx, side, thing_id, sound) {
                effect = SpecialEffect::Teleported;
                clear_special = true;
            }
        }
        130 => {
            do_floor(level, line_idx, FloorKind::RaiseTurbo, sound);
            clear_special = true;
        }
        141 => {
            do_ceiling(level, line_idx, CeilingKind::SilentCrushAndRaise);
            clear_special = true;
        }

        // Retriggerable walkovers
        72 => {
            do_ceiling(level, line_idx, CeilingKind::LowerAndCrush);
        }
        73 => {
            do_ceiling(level, line_idx, CeilingKind::CrushAndRaise);
        }
        74 => stop_ceiling(level, level.map.linedefs[line_idx].tag),
        75 => {
            do_door(level, line_idx, DoorKind::Close, sound);
        }
        76 => {
            do_door(level, line_idx, DoorKind::Close30ThenOpen, sound);
        }
        77 => {
            do_ceiling(level, line_idx, CeilingKind::FastCrushAndRaise);
        }
        79 => light_turn_on(&mut level.map, tag, 35),
        80 => light_turn_on(&mut level.map, tag, 0),
        81 => light_turn_on(&mut level.map, tag, 255),
        82 => {
            do_floor(level, line_idx, FloorKind::LowerToLowest, sound);
        }
        83 => {
            do_floor(level, line_idx, FloorKind::LowerToHighest, sound);
        }
        84 => {
            do_floor(level, line_idx, FloorKind::LowerAndChange, sound);
        }
        86 => {
            do_door(level, line_idx, DoorKind::Open, sound);
        }
        87 => {
            do_plat(level, line_idx, PlatKind::PerpetualRaise, 0, sound);
        }
        88 => {
            do_plat(level, line_idx, PlatKind::DownWaitUpStay, 0, sound);
        }
        89 => stop_plat(level, level.map.linedefs[line_idx].tag),
        90 => {
            do_door(level, line_idx, DoorKind::Normal, sound);
        }
        91 => {
            do_floor(level, line_idx, FloorKind::RaiseToLowestCeiling, sound);
        }
        92 => {
            do_floor(level, line_idx, FloorKind::Raise24, sound);
        }
        93 => {
            do_floor(level, line_idx, FloorKind::Raise24AndChange, sound);
        }
        94 => {
            do_floor(level, line_idx, FloorKind::RaiseCrush, sound);
        }
        95 => {
            do_plat(level, line_idx, PlatKind::RaiseToNearestAndChange, 0, sound);
        }
        96 => {
            do_floor(level, line_idx, FloorKind::RaiseByTexture, sound);
        }
        97 => {
            if teleport(level, line_idx, side, thing_id, sound) {
                effect = SpecialEffect::Teleported;
            }
        }
        98 => {
            do_floor(level, line_idx, FloorKind::TurboLower, sound);
        }
        105 => {
            do_door(level, line_idx, DoorKind::BlazeRaise, sound);
        }
        106 => {
            do_door(level, line_idx, DoorKind::BlazeOpen, sound);
        }
        107 => {
            do_door(level, line_idx, DoorKind::BlazeClose, sound);
        }
        120 => {
            do_plat(level, line_idx, PlatKind::BlazeDWUS, 0, sound);
        }
        126 => {
            if !is_player && teleport(level, line_idx, side, thing_id, sound) {
                effect = SpecialEffect::Teleported;
            }
        }
        128 => {
            do_floor(level, line_idx, FloorKind::RaiseToNearest, sound);
        }
        129 => {
            do_floor(level, line_idx, FloorKind::RaiseTurbo, sound);
        }
        _ => {}
    }

    if clear_special {
        level.map.linedefs[line_idx].special = 0;
    }
    effect
}
