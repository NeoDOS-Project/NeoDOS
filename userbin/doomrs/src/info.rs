// State, mobj, and weapon tables ported from linuxdoom-1.10 (`info.h`, `info.c`, `d_items.c`, `p_mobj.h`).

pub mod flags {
    pub const MF_SPECIAL: u32 = 0x00000001;
    pub const MF_SOLID: u32 = 0x00000002;
    pub const MF_SHOOTABLE: u32 = 0x00000004;
    pub const MF_NOSECTOR: u32 = 0x00000008;
    pub const MF_NOBLOCKMAP: u32 = 0x00000010;
    pub const MF_AMBUSH: u32 = 0x00000020;
    pub const MF_JUSTHIT: u32 = 0x00000040;
    pub const MF_JUSTATTACKED: u32 = 0x00000080;
    pub const MF_SPAWNCEILING: u32 = 0x00000100;
    pub const MF_NOGRAVITY: u32 = 0x00000200;
    pub const MF_DROPOFF: u32 = 0x00000400;
    pub const MF_PICKUP: u32 = 0x00000800;
    pub const MF_NOCLIP: u32 = 0x00001000;
    pub const MF_SLIDE: u32 = 0x00002000;
    pub const MF_FLOAT: u32 = 0x00004000;
    pub const MF_TELEPORT: u32 = 0x00008000;
    pub const MF_MISSILE: u32 = 0x00010000;
    pub const MF_DROPPED: u32 = 0x00020000;
    pub const MF_SHADOW: u32 = 0x00040000;
    pub const MF_NOBLOOD: u32 = 0x00080000;
    pub const MF_CORPSE: u32 = 0x00100000;
    pub const MF_INFLOAT: u32 = 0x00200000;
    pub const MF_COUNTKILL: u32 = 0x00400000;
    pub const MF_COUNTITEM: u32 = 0x00800000;
    pub const MF_SKULLFLY: u32 = 0x01000000;
    pub const MF_NOTDMATCH: u32 = 0x02000000;
    pub const MF_TRANSLATION: u32 = 0x0c000000;
    pub const FF_FULLBRIGHT: u32 = 0x8000;
    pub const FF_FRAMEMASK: u32 = 0x7fff;
}

#[allow(dead_code)]
pub mod spr {
    pub const SPR_TROO: usize = 0;
    pub const SPR_SHTG: usize = 1;
    pub const SPR_PUNG: usize = 2;
    pub const SPR_PISG: usize = 3;
    pub const SPR_PISF: usize = 4;
    pub const SPR_SHTF: usize = 5;
    pub const SPR_SHT2: usize = 6;
    pub const SPR_CHGG: usize = 7;
    pub const SPR_CHGF: usize = 8;
    pub const SPR_MISG: usize = 9;
    pub const SPR_MISF: usize = 10;
    pub const SPR_SAWG: usize = 11;
    pub const SPR_PLSG: usize = 12;
    pub const SPR_PLSF: usize = 13;
    pub const SPR_BFGG: usize = 14;
    pub const SPR_BFGF: usize = 15;
    pub const SPR_BLUD: usize = 16;
    pub const SPR_PUFF: usize = 17;
    pub const SPR_BAL1: usize = 18;
    pub const SPR_BAL2: usize = 19;
    pub const SPR_PLSS: usize = 20;
    pub const SPR_PLSE: usize = 21;
    pub const SPR_MISL: usize = 22;
    pub const SPR_BFS1: usize = 23;
    pub const SPR_BFE1: usize = 24;
    pub const SPR_BFE2: usize = 25;
    pub const SPR_TFOG: usize = 26;
    pub const SPR_IFOG: usize = 27;
    pub const SPR_PLAY: usize = 28;
    pub const SPR_POSS: usize = 29;
    pub const SPR_SPOS: usize = 30;
    pub const SPR_VILE: usize = 31;
    pub const SPR_FIRE: usize = 32;
    pub const SPR_FATB: usize = 33;
    pub const SPR_FBXP: usize = 34;
    pub const SPR_SKEL: usize = 35;
    pub const SPR_MANF: usize = 36;
    pub const SPR_FATT: usize = 37;
    pub const SPR_CPOS: usize = 38;
    pub const SPR_SARG: usize = 39;
    pub const SPR_HEAD: usize = 40;
    pub const SPR_BAL7: usize = 41;
    pub const SPR_BOSS: usize = 42;
    pub const SPR_BOS2: usize = 43;
    pub const SPR_SKUL: usize = 44;
    pub const SPR_SPID: usize = 45;
    pub const SPR_BSPI: usize = 46;
    pub const SPR_APLS: usize = 47;
    pub const SPR_APBX: usize = 48;
    pub const SPR_CYBR: usize = 49;
    pub const SPR_PAIN: usize = 50;
    pub const SPR_SSWV: usize = 51;
    pub const SPR_KEEN: usize = 52;
    pub const SPR_BBRN: usize = 53;
    pub const SPR_BOSF: usize = 54;
    pub const SPR_ARM1: usize = 55;
    pub const SPR_ARM2: usize = 56;
    pub const SPR_BAR1: usize = 57;
    pub const SPR_BEXP: usize = 58;
    pub const SPR_FCAN: usize = 59;
    pub const SPR_BON1: usize = 60;
    pub const SPR_BON2: usize = 61;
    pub const SPR_BKEY: usize = 62;
    pub const SPR_RKEY: usize = 63;
    pub const SPR_YKEY: usize = 64;
    pub const SPR_BSKU: usize = 65;
    pub const SPR_RSKU: usize = 66;
    pub const SPR_YSKU: usize = 67;
    pub const SPR_STIM: usize = 68;
    pub const SPR_MEDI: usize = 69;
    pub const SPR_SOUL: usize = 70;
    pub const SPR_PINV: usize = 71;
    pub const SPR_PSTR: usize = 72;
    pub const SPR_PINS: usize = 73;
    pub const SPR_MEGA: usize = 74;
    pub const SPR_SUIT: usize = 75;
    pub const SPR_PMAP: usize = 76;
    pub const SPR_PVIS: usize = 77;
    pub const SPR_CLIP: usize = 78;
    pub const SPR_AMMO: usize = 79;
    pub const SPR_ROCK: usize = 80;
    pub const SPR_BROK: usize = 81;
    pub const SPR_CELL: usize = 82;
    pub const SPR_CELP: usize = 83;
    pub const SPR_SHEL: usize = 84;
    pub const SPR_SBOX: usize = 85;
    pub const SPR_BPAK: usize = 86;
    pub const SPR_BFUG: usize = 87;
    pub const SPR_MGUN: usize = 88;
    pub const SPR_CSAW: usize = 89;
    pub const SPR_LAUN: usize = 90;
    pub const SPR_PLAS: usize = 91;
    pub const SPR_SHOT: usize = 92;
    pub const SPR_SGN2: usize = 93;
    pub const SPR_COLU: usize = 94;
    pub const SPR_SMT2: usize = 95;
    pub const SPR_GOR1: usize = 96;
    pub const SPR_POL2: usize = 97;
    pub const SPR_POL5: usize = 98;
    pub const SPR_POL4: usize = 99;
    pub const SPR_POL3: usize = 100;
    pub const SPR_POL1: usize = 101;
    pub const SPR_POL6: usize = 102;
    pub const SPR_GOR2: usize = 103;
    pub const SPR_GOR3: usize = 104;
    pub const SPR_GOR4: usize = 105;
    pub const SPR_GOR5: usize = 106;
    pub const SPR_SMIT: usize = 107;
    pub const SPR_COL1: usize = 108;
    pub const SPR_COL2: usize = 109;
    pub const SPR_COL3: usize = 110;
    pub const SPR_COL4: usize = 111;
    pub const SPR_CAND: usize = 112;
    pub const SPR_CBRA: usize = 113;
    pub const SPR_COL6: usize = 114;
    pub const SPR_TRE1: usize = 115;
    pub const SPR_TRE2: usize = 116;
    pub const SPR_ELEC: usize = 117;
    pub const SPR_CEYE: usize = 118;
    pub const SPR_FSKU: usize = 119;
    pub const SPR_COL5: usize = 120;
    pub const SPR_TBLU: usize = 121;
    pub const SPR_TGRN: usize = 122;
    pub const SPR_TRED: usize = 123;
    pub const SPR_SMBT: usize = 124;
    pub const SPR_SMGT: usize = 125;
    pub const SPR_SMRT: usize = 126;
    pub const SPR_HDB1: usize = 127;
    pub const SPR_HDB2: usize = 128;
    pub const SPR_HDB3: usize = 129;
    pub const SPR_HDB4: usize = 130;
    pub const SPR_HDB5: usize = 131;
    pub const SPR_HDB6: usize = 132;
    pub const SPR_POB1: usize = 133;
    pub const SPR_POB2: usize = 134;
    pub const SPR_BRS1: usize = 135;
    pub const SPR_TLMP: usize = 136;
    pub const SPR_TLP2: usize = 137;
}

#[allow(dead_code)]
#[allow(dead_code)]
pub mod st {
    include!("info_parts/st_0.rs");
    include!("info_parts/st_1.rs");
}

#[allow(dead_code)]
pub mod mt {
    pub const MT_PLAYER: usize = 0;
    pub const MT_POSSESSED: usize = 1;
    pub const MT_SHOTGUY: usize = 2;
    pub const MT_VILE: usize = 3;
    pub const MT_FIRE: usize = 4;
    pub const MT_UNDEAD: usize = 5;
    pub const MT_TRACER: usize = 6;
    pub const MT_SMOKE: usize = 7;
    pub const MT_FATSO: usize = 8;
    pub const MT_FATSHOT: usize = 9;
    pub const MT_CHAINGUY: usize = 10;
    pub const MT_TROOP: usize = 11;
    pub const MT_SERGEANT: usize = 12;
    pub const MT_SHADOWS: usize = 13;
    pub const MT_HEAD: usize = 14;
    pub const MT_BRUISER: usize = 15;
    pub const MT_BRUISERSHOT: usize = 16;
    pub const MT_KNIGHT: usize = 17;
    pub const MT_SKULL: usize = 18;
    pub const MT_SPIDER: usize = 19;
    pub const MT_BABY: usize = 20;
    pub const MT_CYBORG: usize = 21;
    pub const MT_PAIN: usize = 22;
    pub const MT_WOLFSS: usize = 23;
    pub const MT_KEEN: usize = 24;
    pub const MT_BOSSBRAIN: usize = 25;
    pub const MT_BOSSSPIT: usize = 26;
    pub const MT_BOSSTARGET: usize = 27;
    pub const MT_SPAWNSHOT: usize = 28;
    pub const MT_SPAWNFIRE: usize = 29;
    pub const MT_BARREL: usize = 30;
    pub const MT_TROOPSHOT: usize = 31;
    pub const MT_HEADSHOT: usize = 32;
    pub const MT_ROCKET: usize = 33;
    pub const MT_PLASMA: usize = 34;
    pub const MT_BFG: usize = 35;
    pub const MT_ARACHPLAZ: usize = 36;
    pub const MT_PUFF: usize = 37;
    pub const MT_BLOOD: usize = 38;
    pub const MT_TFOG: usize = 39;
    pub const MT_IFOG: usize = 40;
    pub const MT_TELEPORTMAN: usize = 41;
    pub const MT_EXTRABFG: usize = 42;
    pub const MT_MISC0: usize = 43;
    pub const MT_MISC1: usize = 44;
    pub const MT_MISC2: usize = 45;
    pub const MT_MISC3: usize = 46;
    pub const MT_MISC4: usize = 47;
    pub const MT_MISC5: usize = 48;
    pub const MT_MISC6: usize = 49;
    pub const MT_MISC7: usize = 50;
    pub const MT_MISC8: usize = 51;
    pub const MT_MISC9: usize = 52;
    pub const MT_MISC10: usize = 53;
    pub const MT_MISC11: usize = 54;
    pub const MT_MISC12: usize = 55;
    pub const MT_INV: usize = 56;
    pub const MT_MISC13: usize = 57;
    pub const MT_INS: usize = 58;
    pub const MT_MISC14: usize = 59;
    pub const MT_MISC15: usize = 60;
    pub const MT_MISC16: usize = 61;
    pub const MT_MEGA: usize = 62;
    pub const MT_CLIP: usize = 63;
    pub const MT_MISC17: usize = 64;
    pub const MT_MISC18: usize = 65;
    pub const MT_MISC19: usize = 66;
    pub const MT_MISC20: usize = 67;
    pub const MT_MISC21: usize = 68;
    pub const MT_MISC22: usize = 69;
    pub const MT_MISC23: usize = 70;
    pub const MT_MISC24: usize = 71;
    pub const MT_MISC25: usize = 72;
    pub const MT_CHAINGUN: usize = 73;
    pub const MT_MISC26: usize = 74;
    pub const MT_MISC27: usize = 75;
    pub const MT_MISC28: usize = 76;
    pub const MT_SHOTGUN: usize = 77;
    pub const MT_SUPERSHOTGUN: usize = 78;
    pub const MT_MISC29: usize = 79;
    pub const MT_MISC30: usize = 80;
    pub const MT_MISC31: usize = 81;
    pub const MT_MISC32: usize = 82;
    pub const MT_MISC33: usize = 83;
    pub const MT_MISC34: usize = 84;
    pub const MT_MISC35: usize = 85;
    pub const MT_MISC36: usize = 86;
    pub const MT_MISC37: usize = 87;
    pub const MT_MISC38: usize = 88;
    pub const MT_MISC39: usize = 89;
    pub const MT_MISC40: usize = 90;
    pub const MT_MISC41: usize = 91;
    pub const MT_MISC42: usize = 92;
    pub const MT_MISC43: usize = 93;
    pub const MT_MISC44: usize = 94;
    pub const MT_MISC45: usize = 95;
    pub const MT_MISC46: usize = 96;
    pub const MT_MISC47: usize = 97;
    pub const MT_MISC48: usize = 98;
    pub const MT_MISC49: usize = 99;
    pub const MT_MISC50: usize = 100;
    pub const MT_MISC51: usize = 101;
    pub const MT_MISC52: usize = 102;
    pub const MT_MISC53: usize = 103;
    pub const MT_MISC54: usize = 104;
    pub const MT_MISC55: usize = 105;
    pub const MT_MISC56: usize = 106;
    pub const MT_MISC57: usize = 107;
    pub const MT_MISC58: usize = 108;
    pub const MT_MISC59: usize = 109;
    pub const MT_MISC60: usize = 110;
    pub const MT_MISC61: usize = 111;
    pub const MT_MISC62: usize = 112;
    pub const MT_MISC63: usize = 113;
    pub const MT_MISC64: usize = 114;
    pub const MT_MISC65: usize = 115;
    pub const MT_MISC66: usize = 116;
    pub const MT_MISC67: usize = 117;
    pub const MT_MISC68: usize = 118;
    pub const MT_MISC69: usize = 119;
    pub const MT_MISC70: usize = 120;
    pub const MT_MISC71: usize = 121;
    pub const MT_MISC72: usize = 122;
    pub const MT_MISC73: usize = 123;
    pub const MT_MISC74: usize = 124;
    pub const MT_MISC75: usize = 125;
    pub const MT_MISC76: usize = 126;
    pub const MT_MISC77: usize = 127;
    pub const MT_MISC78: usize = 128;
    pub const MT_MISC79: usize = 129;
    pub const MT_MISC80: usize = 130;
    pub const MT_MISC81: usize = 131;
    pub const MT_MISC82: usize = 132;
    pub const MT_MISC83: usize = 133;
    pub const MT_MISC84: usize = 134;
    pub const MT_MISC85: usize = 135;
    pub const MT_MISC86: usize = 136;
}

pub const SPRITE_NAMES: [[u8; 4]; 138] = [
    *b"TROO", *b"SHTG", *b"PUNG", *b"PISG", *b"PISF", *b"SHTF", *b"SHT2", *b"CHGG", *b"CHGF",
    *b"MISG", *b"MISF", *b"SAWG", *b"PLSG", *b"PLSF", *b"BFGG", *b"BFGF", *b"BLUD", *b"PUFF",
    *b"BAL1", *b"BAL2", *b"PLSS", *b"PLSE", *b"MISL", *b"BFS1", *b"BFE1", *b"BFE2", *b"TFOG",
    *b"IFOG", *b"PLAY", *b"POSS", *b"SPOS", *b"VILE", *b"FIRE", *b"FATB", *b"FBXP", *b"SKEL",
    *b"MANF", *b"FATT", *b"CPOS", *b"SARG", *b"HEAD", *b"BAL7", *b"BOSS", *b"BOS2", *b"SKUL",
    *b"SPID", *b"BSPI", *b"APLS", *b"APBX", *b"CYBR", *b"PAIN", *b"SSWV", *b"KEEN", *b"BBRN",
    *b"BOSF", *b"ARM1", *b"ARM2", *b"BAR1", *b"BEXP", *b"FCAN", *b"BON1", *b"BON2", *b"BKEY",
    *b"RKEY", *b"YKEY", *b"BSKU", *b"RSKU", *b"YSKU", *b"STIM", *b"MEDI", *b"SOUL", *b"PINV",
    *b"PSTR", *b"PINS", *b"MEGA", *b"SUIT", *b"PMAP", *b"PVIS", *b"CLIP", *b"AMMO", *b"ROCK",
    *b"BROK", *b"CELL", *b"CELP", *b"SHEL", *b"SBOX", *b"BPAK", *b"BFUG", *b"MGUN", *b"CSAW",
    *b"LAUN", *b"PLAS", *b"SHOT", *b"SGN2", *b"COLU", *b"SMT2", *b"GOR1", *b"POL2", *b"POL5",
    *b"POL4", *b"POL3", *b"POL1", *b"POL6", *b"GOR2", *b"GOR3", *b"GOR4", *b"GOR5", *b"SMIT",
    *b"COL1", *b"COL2", *b"COL3", *b"COL4", *b"CAND", *b"CBRA", *b"COL6", *b"TRE1", *b"TRE2",
    *b"ELEC", *b"CEYE", *b"FSKU", *b"COL5", *b"TBLU", *b"TGRN", *b"TRED", *b"SMBT", *b"SMGT",
    *b"SMRT", *b"HDB1", *b"HDB2", *b"HDB3", *b"HDB4", *b"HDB5", *b"HDB6", *b"POB1", *b"POB2",
    *b"BRS1", *b"TLMP", *b"TLP2",
];

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    None,
    BFGSpray,
    BFGsound,
    BabyMetal,
    BossDeath,
    BrainAwake,
    BrainDie,
    BrainExplode,
    BrainPain,
    BrainScream,
    BrainSpit,
    BruisAttack,
    BspiAttack,
    CPosAttack,
    CPosRefire,
    Chase,
    CheckReload,
    CloseShotgun2,
    CyberAttack,
    Explode,
    FaceTarget,
    Fall,
    FatAttack1,
    FatAttack2,
    FatAttack3,
    FatRaise,
    Fire,
    FireBFG,
    FireCGun,
    FireCrackle,
    FireMissile,
    FirePistol,
    FirePlasma,
    FireShotgun,
    FireShotgun2,
    GunFlash,
    HeadAttack,
    Hoof,
    KeenDie,
    Light0,
    Light1,
    Light2,
    LoadShotgun2,
    Look,
    Lower,
    Metal,
    OpenShotgun2,
    Pain,
    PainAttack,
    PainDie,
    PlayerScream,
    PosAttack,
    Punch,
    Raise,
    ReFire,
    SPosAttack,
    SargAttack,
    Saw,
    Scream,
    SkelFist,
    SkelMissile,
    SkelWhoosh,
    SkullAttack,
    SpawnFly,
    SpawnSound,
    SpidRefire,
    StartFire,
    Tracer,
    TroopAttack,
    VileAttack,
    VileChase,
    VileStart,
    VileTarget,
    WeaponReady,
    XScream,
}

#[derive(Copy, Clone, Debug)]
pub struct State {
    pub sprite: usize,
    pub frame: u32,
    pub tics: i32,
    pub action: Action,
    pub next_state: usize,
}

mod states_0 {
    use super::*;
    include!("info_parts/states_0.rs");
}
mod states_1 {
    use super::*;
    include!("info_parts/states_1.rs");
}
mod states_2 {
    use super::*;
    include!("info_parts/states_2.rs");
}
mod states_3 {
    use super::*;
    include!("info_parts/states_3.rs");
}
mod states_4 {
    use super::*;
    include!("info_parts/states_4.rs");
}
mod states_5 {
    use super::*;
    include!("info_parts/states_5.rs");
}
mod states_6 {
    use super::*;
    include!("info_parts/states_6.rs");
}
mod states_7 {
    use super::*;
    include!("info_parts/states_7.rs");
}
mod states_8 {
    use super::*;
    include!("info_parts/states_8.rs");
}
mod states_9 {
    use super::*;
    include!("info_parts/states_9.rs");
}
pub static STATES: [State; 967] = {
    const fn build() -> [State; 967] {
        let mut out = [states_0::PART_0[0]; 967];
        let mut i = 0;
        while i < 100 {
            out[0 + i] = states_0::PART_0[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[100 + i] = states_1::PART_1[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[200 + i] = states_2::PART_2[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[300 + i] = states_3::PART_3[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[400 + i] = states_4::PART_4[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[500 + i] = states_5::PART_5[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[600 + i] = states_6::PART_6[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[700 + i] = states_7::PART_7[i];
            i += 1;
        }
        let mut i = 0;
        while i < 100 {
            out[800 + i] = states_8::PART_8[i];
            i += 1;
        }
        let mut i = 0;
        while i < 67 {
            out[900 + i] = states_9::PART_9[i];
            i += 1;
        }
        out
    }
    build()
};

#[derive(Copy, Clone, Debug)]
pub struct MobjInfo {
    pub doom_ed_num: i32,
    pub spawn_state: usize,
    pub spawn_health: i32,
    pub see_state: usize,
    pub reaction_time: i32,
    pub pain_state: usize,
    pub pain_chance: i32,
    pub melee_state: usize,
    pub missile_state: usize,
    pub death_state: usize,
    pub xdeath_state: usize,
    pub speed: i32,
    pub radius: i32,
    pub height: i32,
    pub mass: i32,
    pub damage: i32,
    pub flags: u32,
    pub raise_state: usize,
}

mod mobj_0 {
    use super::*;
    include!("info_parts/mobj_0.rs");
}
mod mobj_1 {
    use super::*;
    include!("info_parts/mobj_1.rs");
}
mod mobj_2 {
    use super::*;
    include!("info_parts/mobj_2.rs");
}
mod mobj_3 {
    use super::*;
    include!("info_parts/mobj_3.rs");
}
mod mobj_4 {
    use super::*;
    include!("info_parts/mobj_4.rs");
}
pub static MOBJ_INFO: [MobjInfo; 137] = {
    const fn build() -> [MobjInfo; 137] {
        let mut out = [mobj_0::PART_0[0]; 137];
        let mut i = 0;
        while i < 30 {
            out[0 + i] = mobj_0::PART_0[i];
            i += 1;
        }
        let mut i = 0;
        while i < 30 {
            out[30 + i] = mobj_1::PART_1[i];
            i += 1;
        }
        let mut i = 0;
        while i < 30 {
            out[60 + i] = mobj_2::PART_2[i];
            i += 1;
        }
        let mut i = 0;
        while i < 30 {
            out[90 + i] = mobj_3::PART_3[i];
            i += 1;
        }
        let mut i = 0;
        while i < 17 {
            out[120 + i] = mobj_4::PART_4[i];
            i += 1;
        }
        out
    }
    build()
};

pub fn mobj_type_by_ed_num(ed_num: i32) -> Option<usize> {
    if ed_num < 0 {
        return None;
    }
    MOBJ_INFO.iter().position(|info| info.doom_ed_num == ed_num)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AmmoType {
    Clip = 0,
    Shell = 1,
    Cell = 2,
    Missile = 3,
    NoAmmo = 5,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum WeaponType {
    Fist = 0,
    Pistol = 1,
    Shotgun = 2,
    Chaingun = 3,
    Missile = 4,
    Plasma = 5,
    Bfg = 6,
    Chainsaw = 7,
    SuperShotgun = 8,
}

#[derive(Copy, Clone, Debug)]
pub struct WeaponInfo {
    pub ammo: AmmoType,
    pub up_state: usize,
    pub down_state: usize,
    pub ready_state: usize,
    pub atk_state: usize,
    pub flash_state: usize,
}

pub static WEAPON_INFO: [WeaponInfo; 9] = [
    WeaponInfo {
        ammo: AmmoType::NoAmmo,
        up_state: st::S_PUNCHUP,
        down_state: st::S_PUNCHDOWN,
        ready_state: st::S_PUNCH,
        atk_state: st::S_PUNCH1,
        flash_state: st::S_NULL,
    },
    WeaponInfo {
        ammo: AmmoType::Clip,
        up_state: st::S_PISTOLUP,
        down_state: st::S_PISTOLDOWN,
        ready_state: st::S_PISTOL,
        atk_state: st::S_PISTOL1,
        flash_state: st::S_PISTOLFLASH,
    },
    WeaponInfo {
        ammo: AmmoType::Shell,
        up_state: st::S_SGUNUP,
        down_state: st::S_SGUNDOWN,
        ready_state: st::S_SGUN,
        atk_state: st::S_SGUN1,
        flash_state: st::S_SGUNFLASH1,
    },
    WeaponInfo {
        ammo: AmmoType::Clip,
        up_state: st::S_CHAINUP,
        down_state: st::S_CHAINDOWN,
        ready_state: st::S_CHAIN,
        atk_state: st::S_CHAIN1,
        flash_state: st::S_CHAINFLASH1,
    },
    WeaponInfo {
        ammo: AmmoType::Missile,
        up_state: st::S_MISSILEUP,
        down_state: st::S_MISSILEDOWN,
        ready_state: st::S_MISSILE,
        atk_state: st::S_MISSILE1,
        flash_state: st::S_MISSILEFLASH1,
    },
    WeaponInfo {
        ammo: AmmoType::Cell,
        up_state: st::S_PLASMAUP,
        down_state: st::S_PLASMADOWN,
        ready_state: st::S_PLASMA,
        atk_state: st::S_PLASMA1,
        flash_state: st::S_PLASMAFLASH1,
    },
    WeaponInfo {
        ammo: AmmoType::Cell,
        up_state: st::S_BFGUP,
        down_state: st::S_BFGDOWN,
        ready_state: st::S_BFG,
        atk_state: st::S_BFG1,
        flash_state: st::S_BFGFLASH1,
    },
    WeaponInfo {
        ammo: AmmoType::NoAmmo,
        up_state: st::S_SAWUP,
        down_state: st::S_SAWDOWN,
        ready_state: st::S_SAW,
        atk_state: st::S_SAW1,
        flash_state: st::S_NULL,
    },
    WeaponInfo {
        ammo: AmmoType::Shell,
        up_state: st::S_DSGUNUP,
        down_state: st::S_DSGUNDOWN,
        ready_state: st::S_DSGUN,
        atk_state: st::S_DSGUN1,
        flash_state: st::S_DSGUNFLASH1,
    },
];
