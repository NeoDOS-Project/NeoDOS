#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SfxId {
    Pistol,
    Shotgun,
    Punch,
    SawUp,
    SawIdle,
    SawFull,
    SawHit,
    RocketLaunch,
    RocketExplode,
    Plasma,
    Bfg,
    DoorOpen,
    DoorClose,
    BlazeOpen,
    BlazeClose,
    PlatformStart,
    PlatformStop,
    FloorMove,
    SwitchOn,
    SwitchOff,
    ItemUp,
    WeaponUp,
    PowerUp,
    PlayerPain,
    PlayerDie,
    Oof,
    Teleport,
    PosSight,
    PosAttack,
    PosPain,
    PosDeath,
    ImpSight,
    ImpAttack,
    ImpPain,
    ImpDeath,
    MenuOpen,
    MenuClose,
    MenuSelect,
    MenuMove,
}

pub trait SoundBackend {
    fn play_sfx(&mut self, sfx: SfxId, volume: u8, sep: u8);
    fn play_music(&mut self, lump_name: &str, looping: bool);
    fn stop_music(&mut self);
}

#[derive(Default, Debug)]
pub struct NullSound;

impl SoundBackend for NullSound {
    fn play_sfx(&mut self, _sfx: SfxId, _volume: u8, _sep: u8) {}

    fn play_music(&mut self, _lump_name: &str, _looping: bool) {}

    fn stop_music(&mut self) {}
}
