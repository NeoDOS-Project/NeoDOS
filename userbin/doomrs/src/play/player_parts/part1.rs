pub const BT_ATTACK: u8 = 1;
pub const BT_USE: u8 = 2;
pub const BT_CHANGE: u8 = 4;
pub const BT_WEAPON_MASK: u8 = 7 << 3;
pub const BT_WEAPON_SHIFT: u8 = 3;

const MAX_BOB: Fixed = Fixed::from_int(16);
const WEAPON_TOP: Fixed = Fixed::from_int(32);
const WEAPON_BOTTOM: Fixed = Fixed::from_int(128);
const LOWER_SPEED: Fixed = Fixed::from_int(6);
const RAISE_SPEED: Fixed = Fixed::from_int(6);
const MELEE_RANGE: Fixed = Fixed::from_int(64);
const MISSILE_RANGE: Fixed = Fixed::from_int(2048);

pub const PW_INVULNERABILITY: usize = 0;
pub const PW_STRENGTH: usize = 1;
pub const PW_INVISIBILITY: usize = 2;
pub const PW_IRONFEET: usize = 3;
pub const PW_ALLMAP: usize = 4;
pub const PW_INFRARED: usize = 5;

const CLIP_AMMO: [i32; 4] = [10, 4, 20, 1];

#[derive(Copy, Clone, Debug, Default)]
pub struct TicCmd {
    pub forward_move: i8,
    pub side_move: i8,
    pub angle_turn: i16,
    pub buttons: u8,
}

impl TicCmd {
    pub fn from_input(input: &InputState) -> Self {
        let fwd_speed = if input.run { 50i32 } else { 25i32 };
        let side_speed = if input.run { 40i32 } else { 24i32 };
        let turn_speed = if input.run { 1280i32 } else { 640i32 };

        let mut forward = 0i32;
        let mut side = 0i32;
        let mut turn = 0i32;

        if input.forward {
            forward += fwd_speed;
        }
        if input.backward {
            forward -= fwd_speed;
        }
        if input.strafe_left {
            side -= side_speed;
        }
        if input.strafe_right {
            side += side_speed;
        }
        if input.strafe_mod {
            if input.turn_left {
                side -= side_speed;
            }
            if input.turn_right {
                side += side_speed;
            }
        } else {
            if input.turn_left {
                turn += turn_speed;
            }
            if input.turn_right {
                turn -= turn_speed;
            }
        }

        let mut buttons = 0u8;
        turn += input.mouse_turn;
        if input.fire {
            buttons |= BT_ATTACK;
        }
        if input.use_key {
            buttons |= BT_USE;
        }
        if let Some(slot) = input.weapon_pressed {
            if (1..=7).contains(&slot) {
                buttons |= BT_CHANGE | ((slot - 1) << BT_WEAPON_SHIFT);
            }
        }

        Self {
            forward_move: forward.clamp(-50, 50) as i8,
            side_move: side.clamp(-50, 50) as i8,
            angle_turn: turn.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            buttons,
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct PspDef {
    pub state: usize,
    pub tics: i32,
    pub sx: Fixed,
    pub sy: Fixed,
}

#[derive(Clone, Debug)]
pub struct Player {
    pub alive: bool,
    pub reborn_pending: bool,
    pub health: i32,
    pub armor_points: i32,
    pub armor_type: i32,
    pub ammo: [i32; 4],
    pub max_ammo: [i32; 4],
    pub weapon_owned: [bool; 9],
    pub ready_weapon: WeaponType,
    pub pending_weapon: Option<WeaponType>,
    pub cards: KeyCards,
    pub backpack: bool,
    pub powers: [i32; 6],
    pub damage_count: i32,
    pub bonus_count: i32,
    pub extra_light: i32,
    pub fixed_colormap: Option<usize>,
    pub view_z: Fixed,
    pub view_height: Fixed,
    pub delta_view_height: Fixed,
    pub bob: Fixed,
    pub attack_down: bool,
    pub use_down: bool,
    pub refire: i32,
    pub psprites: [PspDef; 2],
    pub message: Option<(&'static str, i32)>,
    pub kill_count: i32,
    pub item_count: i32,
    pub secret_count: i32,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    pub fn new() -> Self {
        let mut owned = [false; 9];
        owned[WeaponType::Fist as usize] = true;
        owned[WeaponType::Pistol as usize] = true;

        let mut p = Self {
            alive: true,
            reborn_pending: false,
            health: 100,
            armor_points: 0,
            armor_type: 0,
            ammo: [50, 0, 0, 0],
            max_ammo: [200, 50, 300, 50],
            weapon_owned: owned,
            ready_weapon: WeaponType::Pistol,
            pending_weapon: None,
            cards: KeyCards::default(),
            backpack: false,
            powers: [0; 6],
            damage_count: 0,
            bonus_count: 0,
            extra_light: 0,
            fixed_colormap: None,
            view_z: VIEW_HEIGHT,
            view_height: VIEW_HEIGHT,
            delta_view_height: Fixed::ZERO,
            bob: Fixed::ZERO,
            attack_down: false,
            use_down: false,
            refire: 0,
            psprites: [PspDef::default(); 2],
            message: None,
            kill_count: 0,
            item_count: 0,
            secret_count: 0,
        };
        p.setup_psprites();
        p
    }

    pub fn setup_psprites(&mut self) {
        self.psprites = [PspDef::default(); 2];
        self.pending_weapon = Some(self.ready_weapon);
        self.bring_up_weapon();
    }

    pub fn reset_for_next_level(&mut self) {
        if !self.alive {
            *self = Self::new();
            return;
        }
        self.cards = KeyCards::default();
        self.powers = [0; 6];
        self.damage_count = 0;
        self.bonus_count = 0;
        self.extra_light = 0;
        self.fixed_colormap = None;
        self.kill_count = 0;
        self.item_count = 0;
        self.secret_count = 0;
        self.message = None;
        self.setup_psprites();
    }

    pub fn set_message(&mut self, msg: &'static str) {
        self.message = Some((msg, 140));
    }

    pub fn active_palette(&self) -> usize {
        let mut cnt = self.damage_count;
        if self.powers[PW_STRENGTH] > 0 {
            let bzc = 12 - (self.powers[PW_STRENGTH] >> 6);
            if bzc > cnt {
                cnt = bzc;
            }
        }
        if cnt > 0 {
            return ((cnt + 7) >> 3).clamp(1, 8) as usize;
        }
        if self.bonus_count > 0 {
            return (9 + ((self.bonus_count + 7) >> 3).min(3)) as usize;
        }
        if self.powers[PW_IRONFEET] > 4 * 32 || (self.powers[PW_IRONFEET] & 8) != 0 {
            return 13;
        }
        0
    }

    pub fn has_ammo_for(&self, weapon: WeaponType) -> bool {
        let info = WEAPON_INFO[weapon as usize];
        match info.ammo {
            AmmoType::NoAmmo => true,
            _ => {
                let need = match weapon {
                    WeaponType::Bfg => 40,
                    WeaponType::SuperShotgun => 2,
                    _ => 1,
                };
                self.ammo[info.ammo as usize] >= need
            }
        }
    }

    pub fn best_available_weapon(&self) -> WeaponType {
        let priority = [
            WeaponType::Plasma,
            WeaponType::SuperShotgun,
            WeaponType::Chaingun,
            WeaponType::Shotgun,
            WeaponType::Pistol,
            WeaponType::Chainsaw,
            WeaponType::Missile,
            WeaponType::Fist,
        ];
        for w in priority {
            if self.weapon_owned[w as usize] && self.has_ammo_for(w) {
                return w;
            }
        }
        WeaponType::Fist
    }

    fn bring_up_weapon(&mut self) {
        let w = self.pending_weapon.take().unwrap_or(self.ready_weapon);
        self.ready_weapon = w;
        self.psprites[0] = PspDef {
            state: WEAPON_INFO[w as usize].up_state,
            tics: STATES[WEAPON_INFO[w as usize].up_state].tics,
            sx: Fixed::ZERO,
            sy: WEAPON_BOTTOM,
        };
    }

    fn set_psprite(&mut self, slot: usize, mut state_idx: usize) -> Vec<Action> {
        let mut actions = Vec::new();
        loop {
            if state_idx == st::S_NULL {
                self.psprites[slot].state = st::S_NULL;
                self.psprites[slot].tics = -1;
                break;
            }
            let s = STATES[state_idx];
            self.psprites[slot].state = state_idx;
            self.psprites[slot].tics = s.tics;
            if s.action != Action::None {
                actions.push(s.action);
            }
            if self.psprites[slot].state != state_idx || self.psprites[slot].tics != 0 {
                break;
            }
            state_idx = s.next_state;
        }
        actions
    }

    pub fn collect_psprites(&self) -> Vec<PlayerSprite> {
        let mut out = Vec::new();
        for psp in &self.psprites {
            if psp.state == st::S_NULL {
                continue;
            }
            let st_def = STATES[psp.state];
            let Some(&sprite_name) = SPRITE_NAMES.get(st_def.sprite) else {
                continue;
            };
            out.push(PlayerSprite {
                sprite_name,
                frame: (st_def.frame & flags::FF_FRAMEMASK) as usize,
                sx: psp.sx,
                sy: psp.sy,
                fullbright: (st_def.frame & flags::FF_FULLBRIGHT) != 0,
            });
        }
        out
    }

    pub fn sync_spawn_view(&mut self, level: &Level) {
        if let Some(pid) = level.player_mobj {
            if let Some(mo) = level.mobjs.get(pid) {
                self.view_height = VIEW_HEIGHT;
                self.delta_view_height = Fixed::ZERO;
                self.view_z = mo.z + self.view_height;
            }
        }
    }
}

pub fn player_think(
    level: &mut Level,
    player: &mut Player,
    cmd: TicCmd,
    skill: Skill,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) -> SpecialEffect {
    let Some(pid) = level.player_mobj else {
        return SpecialEffect::None;
    };

    if player.damage_count > 0 {
        player.damage_count -= 1;
    }
    if player.bonus_count > 0 {
        player.bonus_count -= 1;
    }
    if let Some((_, ref mut timer)) = player.message {
        *timer -= 1;
        if *timer <= 0 {
            player.message = None;
        }
    }
    for (i, p) in player.powers.iter_mut().enumerate() {
        if i == PW_STRENGTH {
            if *p > 0 {
                *p += 1;
            }
        } else if *p > 0 {
            *p -= 1;
        }
    }

    if !player.alive {
        death_think(level, player, pid, cmd);
        return SpecialEffect::None;
    }

    // Move player mobj
    if let Some(mo) = level.mobjs.get_mut(pid) {
        if mo.reaction_time > 0 {
            mo.reaction_time -= 1;
        } else {
            mo.angle += Angle((cmd.angle_turn as i32 as u32) << 16);
            let on_ground = mo.z <= mo.floor_z;
            if on_ground {
                let ang = mo.angle;
                if cmd.forward_move != 0 {
                    let thrust = Fixed::from_raw(cmd.forward_move as i32 * 2048);
                    mo.mom_x += thrust * ang.cos();
                    mo.mom_y += thrust * ang.sin();
                }
                if cmd.side_move != 0 {
                    let side_ang = ang - Angle::ANG90;
                    let thrust = Fixed::from_raw(cmd.side_move as i32 * 2048);
                    mo.mom_x += thrust * side_ang.cos();
                    mo.mom_y += thrust * side_ang.sin();
                }
                if (cmd.forward_move != 0 || cmd.side_move != 0) && mo.state == st::S_PLAY {
                    mobj::set_mobj_state(level, pid, st::S_PLAY_RUN1);
                }
            }
        }
    }

    calc_height(level, player, pid);

    let sec_idx = level.mobjs.get(pid).map(|m| m.sector).unwrap_or(0);
    if level
        .map
        .sectors
        .get(sec_idx)
        .is_some_and(|s| s.special != 0)
    {
        player_in_special_sector(level, player, pid, sec_idx, skill, rng, sound);
    }

    if (cmd.buttons & BT_CHANGE) != 0 {
        let slot = ((cmd.buttons & BT_WEAPON_MASK) >> BT_WEAPON_SHIFT) as usize;
        if let Some(new_w) = select_weapon_slot(player, slot) {
            player.pending_weapon = Some(new_w);
        }
    }

    let mut effect = SpecialEffect::None;
    if (cmd.buttons & BT_USE) != 0 {
        if !player.use_down {
            player.use_down = true;
            match map::use_lines(level, pid) {
                UseAttempt::Activated(line_idx, side) => {
                    effect =
                        spec::activate_use_line(level, pid, line_idx, side, &player.cards, sound);
                    if let SpecialEffect::Message(msg) = effect {
                        player.set_message(msg);
                    }
                }
                UseAttempt::BlockedWall => {
                    sound.play_sfx(SfxId::Oof, 127, 128);
                }
                UseAttempt::None => {}
            }
        }
    } else {
        player.use_down = false;
    }

    move_psprites(level, player, pid, cmd, rng, sound);

    player.fixed_colormap = if player.powers[PW_INVULNERABILITY] > 4 * 32
        || (player.powers[PW_INVULNERABILITY] & 8) != 0
    {
        Some(32)
    } else if player.powers[PW_INFRARED] > 4 * 32 || (player.powers[PW_INFRARED] & 8) != 0 {
        Some(1)
    } else {
        None
    };

    effect
}

fn death_think(level: &mut Level, player: &mut Player, pid: MobjId, cmd: TicCmd) {
    player.view_height -= Fixed::ONE;
    if player.view_height < Fixed::from_int(6) {
        player.view_height = Fixed::from_int(6);
    }
    player.delta_view_height = Fixed::ZERO;
    if let Some(mo) = level.mobjs.get(pid) {
        player.view_z = mo.z + player.view_height;
        if player.view_z > mo.ceiling_z - Fixed::from_int(4) {
            player.view_z = mo.ceiling_z - Fixed::from_int(4);
        }
    }
    if player.psprites[0].sy < WEAPON_BOTTOM {
        player.psprites[0].sy += LOWER_SPEED;
    }
    if (cmd.buttons & (BT_USE | BT_ATTACK)) != 0 {
        player.reborn_pending = true;
    }
}

fn calc_height(level: &Level, player: &mut Player, pid: MobjId) {
    let Some(mo) = level.mobjs.get(pid) else {
        return;
    };
    let on_ground = mo.z <= mo.floor_z;
    let bob_sq = (mo.mom_x * mo.mom_x) + (mo.mom_y * mo.mom_y);
    player.bob = Fixed::from_raw(bob_sq.raw() >> 2).min(MAX_BOB);

    if !on_ground {
        player.view_z = (mo.z + player.view_height).min(mo.ceiling_z - Fixed::from_int(4));
        return;
    }

    let angle = Angle(
        ((((Angle::FINEANGLES / 20) * level.level_time as usize) & Angle::FINEMASK) as u32)
            << Angle::ANGLETOFINESHIFT,
    );
    let bob_offset = Fixed::from_raw(player.bob.raw() >> 1) * angle.sin();

    player.view_height += player.delta_view_height;
    if player.view_height > VIEW_HEIGHT {
        player.view_height = VIEW_HEIGHT;
        player.delta_view_height = Fixed::ZERO;
    }
    if player.view_height < Fixed::from_raw(VIEW_HEIGHT.raw() >> 1) {
        player.view_height = Fixed::from_raw(VIEW_HEIGHT.raw() >> 1);
        if player.delta_view_height <= Fixed::ZERO {
            player.delta_view_height = Fixed::from_raw(1);
        }
    }
    if player.delta_view_height != Fixed::ZERO {
        player.delta_view_height += Fixed::from_raw(Fixed::FRACUNIT / 4);
        if player.delta_view_height == Fixed::ZERO {
            player.delta_view_height = Fixed::from_raw(1);
        }
    }

    let mut vz = mo.z + player.view_height + bob_offset;
    if vz > mo.ceiling_z - Fixed::from_int(4) {
        vz = mo.ceiling_z - Fixed::from_int(4);
    }
    player.view_z = vz;
}

fn player_in_special_sector(
    level: &mut Level,
    player: &mut Player,
    pid: MobjId,
    sec_idx: usize,
    _skill: Skill,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    let Some(mo) = level.mobjs.get(pid) else {
        return;
    };
    if mo.z != level.map.sectors[sec_idx].floor_height {
        return;
    }
    let special = level.map.sectors[sec_idx].special;
    match special {
        5 if player.powers[PW_IRONFEET] == 0 && (level.level_time & 31) == 0 => {
            enemy::damage_mobj(level, player, pid, None, None, 10, rng, sound);
        }
        7 if player.powers[PW_IRONFEET] == 0 && (level.level_time & 31) == 0 => {
            enemy::damage_mobj(level, player, pid, None, None, 5, rng, sound);
        }
        4 | 16
            if (player.powers[PW_IRONFEET] == 0 || (rng.p_random() < 5))
                && (level.level_time & 31) == 0 =>
        {
            enemy::damage_mobj(level, player, pid, None, None, 20, rng, sound);
        }
        9 => {
            player.secret_count += 1;
            level.map.sectors[sec_idx].special = 0;
        }
        11 if (level.level_time & 31) == 0 => {
            enemy::damage_mobj(level, player, pid, None, None, 20, rng, sound);
        }
        _ => {}
    }
}

fn select_weapon_slot(player: &Player, slot: usize) -> Option<WeaponType> {
    let w = match slot {
        0 => {
            if player.weapon_owned[WeaponType::Chainsaw as usize]
                && !(player.ready_weapon == WeaponType::Chainsaw && player.powers[PW_STRENGTH] > 0)
            {
                WeaponType::Chainsaw
            } else {
                WeaponType::Fist
            }
        }
        1 => WeaponType::Pistol,
        2 => {
            if player.weapon_owned[WeaponType::SuperShotgun as usize]
                && player.ready_weapon != WeaponType::SuperShotgun
            {
                WeaponType::SuperShotgun
            } else {
                WeaponType::Shotgun
            }
        }
        3 => WeaponType::Chaingun,
        4 => WeaponType::Missile,
        5 => WeaponType::Plasma,
        6 => WeaponType::Bfg,
        _ => return None,
    };
    if player.weapon_owned[w as usize] && w != player.ready_weapon {
        Some(w)
    } else {
        None
    }
}

pub fn cycle_weapon(player: &mut Player, dir: i8) {
    const ORDER: [WeaponType; 9] = [
        WeaponType::Fist,
        WeaponType::Chainsaw,
        WeaponType::Pistol,
        WeaponType::Shotgun,
        WeaponType::SuperShotgun,
        WeaponType::Chaingun,
        WeaponType::Missile,
        WeaponType::Plasma,
        WeaponType::Bfg,
    ];
    let current = player.pending_weapon.unwrap_or(player.ready_weapon);
    let start = ORDER.iter().position(|&w| w == current).unwrap_or(0);
    let step = if dir >= 0 { 1 } else { ORDER.len() - 1 };
    for offset in 1..ORDER.len() {
        let idx = (start + offset * step) % ORDER.len();
        let w = ORDER[idx];
        if player.weapon_owned[w as usize] && player.has_ammo_for(w) && w != player.ready_weapon {
            player.pending_weapon = Some(w);
            return;
        }
    }
}

fn move_psprites(
    level: &mut Level,
    player: &mut Player,
    pid: MobjId,
    cmd: TicCmd,
    rng: &mut Rng,
    sound: &mut dyn SoundBackend,
) {
    for slot in 0..2 {
        if player.psprites[slot].state == st::S_NULL {
            continue;
        }
        if player.psprites[slot].tics != -1 {
            player.psprites[slot].tics -= 1;
            if player.psprites[slot].tics == 0 {
                let next = STATES[player.psprites[slot].state].next_state;
                let actions = player.set_psprite(slot, next);
                for act in actions {
                    execute_psprite_action(level, player, pid, slot, act, cmd, rng, sound);
                }
            }
        }
    }
    if player.psprites[0].state != st::S_NULL {
        player.psprites[1].sx = player.psprites[0].sx;
        player.psprites[1].sy = player.psprites[0].sy;
    }
}
