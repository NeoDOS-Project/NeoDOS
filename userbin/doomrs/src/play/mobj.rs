use alloc::vec::Vec;
use crate::info::{flags, st, Action, MOBJ_INFO, STATES};
use crate::math::{Angle, Fixed, Rng};

use super::map;
use super::Level;

pub const MAX_MOVE: Fixed = Fixed::from_int(30);
pub const GRAVITY: Fixed = Fixed::ONE;
pub const FRICTION: Fixed = Fixed::from_raw(0xE800);
pub const STOP_SPEED: Fixed = Fixed::from_raw(0x1000);
pub const FLOAT_SPEED: Fixed = Fixed::from_int(4);
pub const VIEW_HEIGHT: Fixed = Fixed::from_int(41);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct MobjId(pub usize);

#[derive(Clone, Debug)]
pub struct Mobj {
    pub x: Fixed,
    pub y: Fixed,
    pub z: Fixed,
    pub angle: Angle,
    pub sprite: usize,
    pub frame: u32,
    pub floor_z: Fixed,
    pub ceiling_z: Fixed,
    pub radius: Fixed,
    pub height: Fixed,
    pub mom_x: Fixed,
    pub mom_y: Fixed,
    pub mom_z: Fixed,
    pub kind: usize,
    pub state: usize,
    pub tics: i32,
    pub flags: u32,
    pub health: i32,
    pub move_dir: u8,
    pub move_count: i32,
    pub target: Option<MobjId>,
    pub tracer: Option<MobjId>,
    pub reaction_time: i32,
    pub threshold: i32,
    pub is_player: bool,
    pub subsector: usize,
    pub sector: usize,
    pub valid_count: usize,
}

#[derive(Default)]
pub struct MobjArena {
    slots: Vec<Option<Mobj>>,
    free: Vec<usize>,
    active_count: usize,
}

impl MobjArena {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn(&mut self, mobj: Mobj) -> MobjId {
        self.active_count += 1;
        if let Some(idx) = self.free.pop() {
            self.slots[idx] = Some(mobj);
            MobjId(idx)
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(mobj));
            MobjId(idx)
        }
    }

    pub fn remove(&mut self, id: MobjId) -> Option<Mobj> {
        let slot = self.slots.get_mut(id.0)?;
        let prev = slot.take()?;
        self.active_count -= 1;
        self.free.push(id.0);
        Some(prev)
    }

    #[inline]
    pub fn get(&self, id: MobjId) -> Option<&Mobj> {
        self.slots.get(id.0).and_then(|s| s.as_ref())
    }

    #[inline]
    pub fn get_mut(&mut self, id: MobjId) -> Option<&mut Mobj> {
        self.slots.get_mut(id.0).and_then(|s| s.as_mut())
    }

    pub fn active_ids(&self) -> Vec<MobjId> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|_| MobjId(i)))
            .collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (MobjId, &Mobj)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|m| (MobjId(i), m)))
    }

    pub fn len(&self) -> usize {
        self.active_count
    }

    pub fn is_empty(&self) -> bool {
        self.active_count == 0
    }
}

#[derive(Copy, Clone, Debug)]
pub enum SpawnZ {
    OnFloor,
    OnCeiling,
    At(Fixed),
}

#[derive(Default, Debug)]
pub struct MoveEvents {
    pub crossed_lines: Vec<(usize, usize)>,
    pub pickups: Vec<MobjId>,
    pub hit_thing: Option<MobjId>,
    pub missile_exploded: bool,
    pub missile_removed_on_sky: bool,
}

pub fn spawn_mobj(
    level: &mut Level,
    x: Fixed,
    y: Fixed,
    z_mode: SpawnZ,
    kind: usize,
    angle: Angle,
    _rng: &mut Rng,
) -> MobjId {
    let info = MOBJ_INFO[kind];
    let radius = Fixed::from_raw(info.radius);
    let height = Fixed::from_raw(info.height);
    let subsector = level.map.point_in_subsector(x, y);
    let sector = level
        .map
        .subsectors
        .get(subsector)
        .map(|ss| ss.sector)
        .unwrap_or(0);
    let (floor_z, ceiling_z) = level
        .map
        .sectors
        .get(sector)
        .map(|s| (s.floor_height, s.ceiling_height))
        .unwrap_or((Fixed::ZERO, Fixed::ZERO));

    let z = match z_mode {
        SpawnZ::OnFloor => floor_z,
        SpawnZ::OnCeiling => ceiling_z - height,
        SpawnZ::At(explicit) => explicit,
    };

    let state_idx = info.spawn_state;
    let state = STATES[state_idx];

    level.mobjs.spawn(Mobj {
        x,
        y,
        z,
        angle,
        sprite: state.sprite,
        frame: state.frame,
        floor_z,
        ceiling_z,
        radius,
        height,
        mom_x: Fixed::ZERO,
        mom_y: Fixed::ZERO,
        mom_z: Fixed::ZERO,
        kind,
        state: state_idx,
        tics: state.tics,
        flags: info.flags,
        health: info.spawn_health,
        move_dir: 0,
        move_count: 0,
        target: None,
        tracer: None,
        reaction_time: info.reaction_time,
        threshold: 0,
        is_player: false,
        subsector,
        sector,
        valid_count: 0,
    })
}

pub fn set_mobj_state(level: &mut Level, id: MobjId, mut state_idx: usize) -> Vec<Action> {
    let mut actions = Vec::new();
    for _ in 0..64 {
        if state_idx == st::S_NULL {
            level.mobjs.remove(id);
            break;
        }
        let st_def = STATES[state_idx];
        let Some(mo) = level.mobjs.get_mut(id) else {
            break;
        };
        mo.state = state_idx;
        mo.tics = st_def.tics;
        mo.sprite = st_def.sprite;
        mo.frame = st_def.frame;

        if st_def.action != Action::None {
            actions.push(st_def.action);
        }
        if mo.tics != 0 {
            break;
        }
        state_idx = st_def.next_state;
    }
    actions
}

pub fn explode_missile(level: &mut Level, id: MobjId, rng: &mut Rng) {
    let death_state = {
        let Some(mo) = level.mobjs.get_mut(id) else {
            return;
        };
        mo.mom_x = Fixed::ZERO;
        mo.mom_y = Fixed::ZERO;
        mo.mom_z = Fixed::ZERO;
        mo.flags &= !flags::MF_MISSILE;
        MOBJ_INFO[mo.kind].death_state
    };
    set_mobj_state(level, id, death_state);
    if let Some(mo) = level.mobjs.get_mut(id) {
        mo.tics -= (rng.p_random() & 3) as i32;
        if mo.tics < 1 {
            mo.tics = 1;
        }
    }
}

pub fn xy_movement(
    level: &mut Level,
    id: MobjId,
    player_moving: bool,
    rng: &mut Rng,
) -> MoveEvents {
    let mut events = MoveEvents::default();
    let Some((mut mx, mut my, flags, is_player)) = level
        .mobjs
        .get(id)
        .map(|m| (m.mom_x, m.mom_y, m.flags, m.is_player))
    else {
        return events;
    };

    if mx == Fixed::ZERO && my == Fixed::ZERO {
        return events;
    }

    mx = mx.clamp(-MAX_MOVE, MAX_MOVE);
    my = my.clamp(-MAX_MOVE, MAX_MOVE);
    if let Some(mo) = level.mobjs.get_mut(id) {
        mo.mom_x = mx;
        mo.mom_y = my;
    }

    let mut xmove = mx;
    let mut ymove = my;
    let half_max = Fixed::from_raw(MAX_MOVE.raw() / 2);

    while xmove != Fixed::ZERO || ymove != Fixed::ZERO {
        let (ptry_x, ptry_y) = if xmove > half_max || ymove > half_max {
            let cur = level
                .mobjs
                .get(id)
                .map(|m| (m.x, m.y))
                .unwrap_or((Fixed::ZERO, Fixed::ZERO));
            let px = cur.0 + Fixed::from_raw(xmove.raw() / 2);
            let py = cur.1 + Fixed::from_raw(ymove.raw() / 2);
            xmove = Fixed::from_raw(xmove.raw() >> 1);
            ymove = Fixed::from_raw(ymove.raw() >> 1);
            (px, py)
        } else {
            let cur = level
                .mobjs
                .get(id)
                .map(|m| (m.x, m.y))
                .unwrap_or((Fixed::ZERO, Fixed::ZERO));
            let px = cur.0 + xmove;
            let py = cur.1 + ymove;
            xmove = Fixed::ZERO;
            ymove = Fixed::ZERO;
            (px, py)
        };

        let res = map::try_move(level, id, ptry_x, ptry_y);
        events.crossed_lines.extend(res.crossed_lines);
        events.pickups.extend(res.pickups);
        if res.hit_thing.is_some() && events.hit_thing.is_none() {
            events.hit_thing = res.hit_thing;
        }

        if !res.moved {
            if is_player {
                let slide = map::slide_move(level, id);
                events.crossed_lines.extend(slide.crossed_lines);
                events.pickups.extend(slide.pickups);
            } else if (flags & flags::MF_MISSILE) != 0 {
                let hit_sky = res.hit_thing.is_none()
                    && map::check_missile_hit_sky(level, id, ptry_x, ptry_y);
                if hit_sky {
                    level.mobjs.remove(id);
                    events.missile_removed_on_sky = true;
                    return events;
                }
                explode_missile(level, id, rng);
                events.missile_exploded = true;
                return events;
            } else if let Some(mo) = level.mobjs.get_mut(id) {
                mo.mom_x = Fixed::ZERO;
                mo.mom_y = Fixed::ZERO;
            }
        }
    }

    if (flags & (flags::MF_MISSILE | flags::MF_SKULLFLY)) != 0 {
        return events;
    }

    let Some(mo) = level.mobjs.get_mut(id) else {
        return events;
    };
    if mo.z > mo.floor_z {
        return events;
    }

    if (mo.flags & flags::MF_CORPSE) != 0
        && (mo.mom_x.abs() > Fixed::from_raw(Fixed::FRACUNIT / 4)
            || mo.mom_y.abs() > Fixed::from_raw(Fixed::FRACUNIT / 4))
    {
        let sec_floor = level
            .map
            .sectors
            .get(mo.sector)
            .map(|s| s.floor_height)
            .unwrap_or(mo.floor_z);
        if mo.floor_z != sec_floor {
            return events;
        }
    }

    if mo.mom_x > -STOP_SPEED
        && mo.mom_x < STOP_SPEED
        && mo.mom_y > -STOP_SPEED
        && mo.mom_y < STOP_SPEED
        && (!is_player || !player_moving)
    {
        if is_player && (mo.state >= st::S_PLAY_RUN1 && mo.state < st::S_PLAY_RUN1 + 4) {
            set_mobj_state(level, id, st::S_PLAY);
        }
        if let Some(m) = level.mobjs.get_mut(id) {
            m.mom_x = Fixed::ZERO;
            m.mom_y = Fixed::ZERO;
        }
    } else {
        mo.mom_x = mo.mom_x * FRICTION;
        mo.mom_y = mo.mom_y * FRICTION;
    }

    events
}

pub fn z_movement(level: &mut Level, id: MobjId, rng: &mut Rng) -> bool {
    let (mx, my, target_id, flags, floor_z, ceiling_z, height, z, mom_z) = {
        let Some(mo) = level.mobjs.get_mut(id) else {
            return false;
        };
        mo.z += mo.mom_z;
        (
            mo.x,
            mo.y,
            mo.target,
            mo.flags,
            mo.floor_z,
            mo.ceiling_z,
            mo.height,
            mo.z,
            mo.mom_z,
        )
    };
    let target_pos = target_id.and_then(|tid| level.mobjs.get(tid).map(|t| (t.x, t.y, t.z)));

    if (flags & flags::MF_FLOAT) != 0 && (flags & (flags::MF_SKULLFLY | flags::MF_INFLOAT)) == 0 {
        if let Some((tx, ty, tz)) = target_pos {
            let dist = crate::math::aprox_distance(mx - tx, my - ty);
            let delta = (tz + Fixed::from_raw(height.raw() >> 1)) - z;
            if let Some(mo) = level.mobjs.get_mut(id) {
                if delta < Fixed::ZERO && dist < Fixed::from_raw((-delta).raw().saturating_mul(3)) {
                    mo.z -= FLOAT_SPEED;
                } else if delta > Fixed::ZERO
                    && dist < Fixed::from_raw(delta.raw().saturating_mul(3))
                {
                    mo.z += FLOAT_SPEED;
                }
            }
        }
    }

    let z_now = level.mobjs.get(id).map(|m| m.z).unwrap_or(z);
    if z_now <= floor_z {
        if let Some(mo) = level.mobjs.get_mut(id) {
            if (mo.flags & flags::MF_SKULLFLY) != 0 {
                mo.mom_z = -mom_z;
            }
            if mo.mom_z < Fixed::ZERO {
                mo.mom_z = Fixed::ZERO;
            }
            mo.z = floor_z;
        }
        if (flags & flags::MF_MISSILE) != 0 && (flags & flags::MF_NOCLIP) == 0 {
            explode_missile(level, id, rng);
            return true;
        }
    } else if (flags & flags::MF_NOGRAVITY) == 0 {
        if let Some(mo) = level.mobjs.get_mut(id) {
            if mo.mom_z == Fixed::ZERO {
                mo.mom_z = Fixed::from_raw(-GRAVITY.raw() * 2);
            } else {
                mo.mom_z -= GRAVITY;
            }
        }
    }

    let z_now = level.mobjs.get(id).map(|m| m.z).unwrap_or(z);
    if z_now + height > ceiling_z {
        if let Some(mo) = level.mobjs.get_mut(id) {
            if mo.mom_z > Fixed::ZERO {
                mo.mom_z = Fixed::ZERO;
            }
            mo.z = ceiling_z - height;
            if (mo.flags & flags::MF_SKULLFLY) != 0 {
                mo.mom_z = -mo.mom_z;
            }
        }
        if (flags & flags::MF_MISSILE) != 0 && (flags & flags::MF_NOCLIP) == 0 {
            explode_missile(level, id, rng);
            return true;
        }
    }

    false
}
