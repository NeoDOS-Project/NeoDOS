use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;
use crate::object::{self, ObType};
use crate::log::LogSubsys;

mod layout;
mod tests;
mod unicode;
pub use tests::register_tests;
pub(crate) mod config;
pub(crate) mod event;
mod hotkey;
pub mod ring;

pub use layout::KbdLayout;

pub const KBD_SHIFT: u8      = 0x01;
pub const KBD_CTRL: u8       = 0x02;
pub const KBD_ALT: u8        = 0x04;
pub const KBD_ALTGR: u8      = 0x08;
pub const KBD_CAPS: u8       = 0x10;
pub const KBD_NUMLOCK: u8    = 0x20;
pub const KBD_SCROLLLOCK: u8 = 0x40;

pub const KBD_LED_CAPS: u8    = 0x04;
pub const KBD_LED_NUM: u8     = 0x02;
pub const KBD_LED_SCROLL: u8  = 0x01;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KbdState {
    pub modifiers: u8,
    pub leds: u8,
    pub active_layout_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KbdCaps {
    pub max_layouts: u32,
    pub supports_repeat_config: bool,
    pub supports_led_control: bool,
    pub supports_hotkeys: bool,
    pub num_layouts: u32,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Debug)]
pub struct KbdLayoutInfo {
    pub index: u32,
    pub name: [u8; 32],
    pub lang_tag: [u8; 16],
    pub scancode_count: u32,
    pub compose_count: u32,
}

#[derive(Clone, Debug)]
pub struct KbdConfig {
    pub layout_name: String,
    pub repeat_delay: u32,
    pub repeat_rate: u32,
    pub numlock_on_boot: bool,
    pub capslock_on_boot: bool,
    pub scrolllock_on_boot: bool,
}

impl Default for KbdConfig {
    fn default() -> Self {
        KbdConfig {
            layout_name: "en-US".to_string(),
            repeat_delay: 500,
            repeat_rate: 30,
            numlock_on_boot: true,
            capslock_on_boot: false,
            scrolllock_on_boot: false,
        }
    }
}

pub struct NeoKbd {
    pub state: KbdState,
    pub config: KbdConfig,
    pub layouts: Vec<KbdLayout>,
    pub dead_key: Option<u32>,
    pub ob_id: u64,
    pub e0_pending: bool,
}

impl NeoKbd {
    pub fn new() -> Self {
        NeoKbd {
            state: KbdState {
                modifiers: 0,
                leds: 0,
                active_layout_index: 0,
            },
            config: KbdConfig::default(),
            layouts: Vec::new(),
            dead_key: None,
            ob_id: 0,
            e0_pending: false,
        }
    }

    pub fn active_layout(&self) -> Option<&KbdLayout> {
        let idx = self.state.active_layout_index as usize;
        self.layouts.get(idx)
    }

    pub fn active_layout_mut(&mut self) -> Option<&mut KbdLayout> {
        let idx = self.state.active_layout_index as usize;
        self.layouts.get_mut(idx)
    }

    pub fn find_layout_index(&self, name: &str) -> Option<u32> {
        self.layouts.iter().position(|l| {
            let layout_name = l.name_str();
            layout_name.eq_ignore_ascii_case(name)
        }).map(|i| i as u32)
    }

    /// Resolve a configured layout name against the loaded layouts: by name,
    /// then by language tag, then mapping pre-locale-tag names (`US`,
    /// `Spanish`). Kept dynamic so it tracks whatever is actually loaded.
    pub fn resolve_layout_index(&self, name: &str) -> Option<u32> {
        if let Some(i) = self.find_layout_index(name) {
            return Some(i);
        }
        if let Some(i) = self
            .layouts
            .iter()
            .position(|l| l.lang_tag_str().eq_ignore_ascii_case(name))
        {
            return Some(i as u32);
        }
        legacy_layout_alias(name).and_then(|alias| self.find_layout_index(alias))
    }

    pub fn set_layout_by_name(&mut self, name: &str) -> Result<(), ()> {
        let idx = self.find_layout_index(name).ok_or(())?;
        self.state.active_layout_index = idx;
        // Canonicalise to the layout's own name (e.g. "es-ES", not "spanish").
        self.config.layout_name = self.layouts[idx as usize].name_str().to_string();
        let _ = config::kbd_save_config(&self.config);
        let _ = crate::eventbus::EVENT_BUS.push_event(
            crate::eventbus::EVENT_KEYB_LAYOUT,
            crate::eventbus::SOURCE_KERNEL,
            3, idx as u64, 0, 0,
        );
        Ok(())
    }

    pub fn set_repeat_delay(&mut self, delay_ms: u32) -> Result<(), ()> {
        if delay_ms < 100 || delay_ms > 2000 {
            return Err(());
        }
        self.config.repeat_delay = delay_ms;
        let _ = config::kbd_save_config(&self.config);
        Ok(())
    }

    pub fn set_repeat_rate(&mut self, rate_cps: u32) -> Result<(), ()> {
        if rate_cps < 2 || rate_cps > 60 {
            return Err(());
        }
        self.config.repeat_rate = rate_cps;
        let _ = config::kbd_save_config(&self.config);
        Ok(())
    }

    pub fn set_leds(&mut self, leds: u8) {
        self.state.leds = leds & 0x07;
        crate::drivers::ps2::set_leds(leds);
    }

    pub fn set_modifiers(&mut self, mods: u8) {
        let old = self.state.modifiers;
        self.state.modifiers = mods;
        let _ = crate::eventbus::EVENT_BUS.push_event(
            crate::eventbus::EVENT_KBD_MODIFIER,
            crate::eventbus::SOURCE_KERNEL,
            3, mods as u64, old as u64, 0,
        );
    }

    pub fn process_scancode(&mut self, scancode: u8, is_make: bool) {
        // Handle E0 extended prefix (one byte lookahead)
        if scancode == 0xE0 {
            self.e0_pending = true;
            return;
        }
        let is_extended = self.e0_pending;
        self.e0_pending = false;
        let code = scancode & 0x7F;
        // For extended keys, map to same code but mark extended for hotkey handling
        // (arrows, etc. currently share scancode with numpad; we keep them distinct
        // to avoid misinterpreting extended break as numpad make)
        if is_extended {
            // Extended arrows: 0x48/0x50/0x4B/0x4D — translate to distinct handling
            // For now, only handle hotkeys (Alt+F1-F4 already uses extended? No)
            // To avoid corrupting state, ignore extended keys except for hotkey path
            // (they will still generate KEYDOWN/KEYUP events below)
            // We skip normal character insertion for extended keys unless explicitly mapped
            // This prevents extended 'a' ghost when E0 is lost
            let _ = is_extended;
        }

        // Update modifiers
        match code {
            0x2A | 0x36 => {
                if is_make { self.state.modifiers |= KBD_SHIFT; }
                else { self.state.modifiers &= !KBD_SHIFT; }
            }
            0x1D => {
                if is_make { self.state.modifiers |= KBD_CTRL; }
                else { self.state.modifiers &= !KBD_CTRL; }
            }
            0x38 => {
                if is_make { self.state.modifiers |= KBD_ALT; }
                else { self.state.modifiers &= !KBD_ALT; }
            }
            0x3A => {
                if is_make {
                    self.state.modifiers ^= KBD_CAPS;
                    let leds = if (self.state.modifiers & KBD_CAPS) != 0 { KBD_LED_CAPS } else { 0 };
                    self.set_leds((self.state.leds & !KBD_LED_CAPS) | leds);
                }
            }
            0x45 => {
                if is_make {
                    self.state.modifiers ^= KBD_NUMLOCK;
                    let leds = if (self.state.modifiers & KBD_NUMLOCK) != 0 { KBD_LED_NUM } else { 0 };
                    self.set_leds((self.state.leds & !KBD_LED_NUM) | leds);
                }
            }
            0x46 => {
                if is_make {
                    self.state.modifiers ^= KBD_SCROLLLOCK;
                    let leds = if (self.state.modifiers & KBD_SCROLLLOCK) != 0 { KBD_LED_SCROLL } else { 0 };
                    self.set_leds((self.state.leds & !KBD_LED_SCROLL) | leds);
                }
            }
            _ => {}
        }

        let _ = crate::eventbus::EVENT_BUS.push_event(
            if is_make { crate::eventbus::EVENT_KEYDOWN } else { crate::eventbus::EVENT_KEYUP },
            crate::eventbus::SOURCE_KERNEL,
            3, scancode as u64, self.state.modifiers as u64, 0,
        );

        // Raw event for Ring 3 (#466): every make/break, with vk + modifiers.
        {
            let ev = ring::KeyEvent {
                scancode: code as u16,
                vk: ring::vk_from_scancode(code, is_extended),
                codepoint: 0,
                modifiers: self.state.modifiers,
                pressed: is_make as u8,
                flags: if is_extended { ring::KBD_EV_EXTENDED } else { 0 },
                _pad: 0,
            };
            crate::input::manager::push_key_event(ev);
        }

        if !is_make {
            return;
        }

        if hotkey::dispatch_hotkey(code, self.state.modifiers) {
            return;
        }

        // Extended keys (arrows, etc.) should not generate printable chars via normal table,
        // but they do need their legacy VT sequences (#391).
        if is_extended {
            if crate::input::manager::raw_mode(crate::input::manager::active_vt()) {
                return;
            }
            if let Some(seq) = extended_vt_sequence(code) {
                for &b in seq {
                    if crate::input::push_byte(b).is_err() {
                        crate::serial_println!(
                            "[KBD] VT input queue full (4096), byte 0x{:02x} dropped", b
                        );
                    }
                }
                crate::syscall::wake_blocked_readers();
            }
            return;
        }

        // Raw mode (#466): suppress cooked byte delivery for this VT.
        if crate::input::manager::raw_mode(crate::input::manager::active_vt()) {
            return;
        }

        let mods = self.state.modifiers;

        // Ctrl+C: physical 'C' (scancode 0x2E) with Ctrl held. Handled here,
        // before layout decoding, so it works regardless of the active layout's
        // ctrl column. Interrupts the foreground process if there is one;
        // otherwise deliver ETX to the VT instead of letting layout decoding
        // turn Ctrl+C into a printable 'c' (e.g. at a shell prompt or in the
        // desktop NeoShell window).
        if (mods & KBD_CTRL) != 0 && code == 0x2E {
            if crate::input::manager::request_foreground_interrupt() {
                crate::scheduler::request_resched();
                return;
            }
            if crate::input::push_byte(0x03).is_err() {
                crate::serial_println!("[KBD] VT input queue full (4096), byte 0x03 dropped");
            }
            crate::syscall::wake_blocked_readers();
            return;
        }

        let mapped = self.active_layout().and_then(|layout| {
            layout::lookup_codepoint(layout, code, mods)
                .map(|cp| (cp, layout::is_dead_key(layout, code, mods)))
        });
        if let Some((codepoint, is_dead)) = mapped {
            if is_dead {
                self.dead_key = Some(codepoint);
                return;
            }

            // #967: compose with the layout we already hold. Calling the
            // global-lock helper here re-entered KBD and deadlocked IRQ 33.
            let final_cp = match self.dead_key.take() {
                Some(dk) => match self.active_layout() {
                    Some(layout) => layout::compose_in(layout, dk, codepoint),
                    None => if dk == codepoint { dk } else { b'?' as u32 },
                },
                None => codepoint,
            };

            let utf8 = unicode::unicode_to_utf8(final_cp);
            for &b in utf8.iter() {
                if b == 0 { break; }
                // Ctrl+C: request deferred termination of the foreground
                // process instead of queueing ETX for whoever is reading.
                // Only atomics + the IRQ-safe work queue run here.
                if b == 0x03 && crate::input::manager::request_foreground_interrupt() {
                    crate::scheduler::request_resched();
                    continue;
                }
                if crate::input::push_byte(b).is_err() {
                    crate::serial_println!("[KBD] VT input queue full (4096), byte 0x{:02x} dropped", b);
                }
            }
            crate::syscall::wake_blocked_readers();

            let _ = crate::eventbus::EVENT_BUS.push_event(
                crate::eventbus::EVENT_KEY_CHAR,
                crate::eventbus::SOURCE_KERNEL,
                3, final_cp as u64, code as u64, 0,
            );
        }
    }
}

/// Legacy VT byte sequence for an E0-prefixed extended key make (#391).
/// Arrows use ANSI CSI A/B/C/D; Home/End use CSI H/F; editing keys use `~`.
pub fn extended_vt_sequence(code: u8) -> Option<&'static [u8]> {
    match code & 0x7F {
        0x48 => Some(&b"\x1b[A"[..]), // Up
        0x50 => Some(&b"\x1b[B"[..]), // Down
        0x4D => Some(&b"\x1b[C"[..]), // Right
        0x4B => Some(&b"\x1b[D"[..]), // Left
        0x47 => Some(&b"\x1b[H"[..]), // Home
        0x4F => Some(&b"\x1b[F"[..]), // End
        0x52 => Some(&b"\x1b[2~"[..]), // Insert
        0x53 => Some(&b"\x1b[3~"[..]), // Delete
        0x49 => Some(&b"\x1b[5~"[..]), // PageUp
        0x51 => Some(&b"\x1b[6~"[..]), // PageDown
        _ => None,
    }
}

lazy_static! {
    pub static ref KBD: Mutex<NeoKbd> = Mutex::new(NeoKbd::new());
}

/// Map a pre-locale-tag layout name to its current tag (legacy Registry values).
fn legacy_layout_alias(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("us") {
        Some("en-US")
    } else if name.eq_ignore_ascii_case("spanish") || name.eq_ignore_ascii_case("sp") {
        Some("es-ES")
    } else {
        None
    }
}

pub fn kbd_init() {
    kinfo!(LogSubsys::Kbd, "Initializing Keyboard Manager (NeoKBD)...");

    let _ = object::namespace::ob_create_directory("\\Device");
    if let Ok(kbd_id) = object::ob_create_object(ObType::KeyboardDevice, "Keyboard", 0, 0, None) {
        let _ = object::namespace::ob_insert_object("\\Device\\Keyboard", kbd_id);
        let mut kbd = KBD.lock();
        kbd.ob_id = kbd_id;
    }

    let count = layout::load_layouts();
    kinfo!(LogSubsys::Kbd, "Loaded {} keyboard layout(s)", count);

    let config = config::kbd_load_config();
    let mut kbd = KBD.lock();
    kbd.config = config;

    // Resolve the persisted layout against the layouts actually loaded, then
    // persist the canonical name when it changed. This migrates legacy values
    // (`US`/`Spanish`) to `en-US`/`es-ES` and normalises unknown values to the
    // default, so the Registry converges instead of keeping a stale name.
    if !kbd.layouts.is_empty() {
        let requested = kbd.config.layout_name.clone();
        let idx = kbd.resolve_layout_index(&requested).unwrap_or(0);
        kbd.state.active_layout_index = idx;
        let canonical = kbd.layouts[idx as usize].name_str().to_string();
        let changed = canonical != requested;
        kbd.config.layout_name = canonical;
        if changed {
            let _ = config::kbd_save_config(&kbd.config);
        }
    }
    if kbd.config.numlock_on_boot {
        kbd.state.modifiers |= KBD_NUMLOCK;
        kbd.state.leds |= KBD_LED_NUM;
    }
    if kbd.config.capslock_on_boot {
        kbd.state.modifiers |= KBD_CAPS;
        kbd.state.leds |= KBD_LED_CAPS;
    }
    if kbd.config.scrolllock_on_boot {
        kbd.state.modifiers |= KBD_SCROLLLOCK;
        kbd.state.leds |= KBD_LED_SCROLL;
    }
    let leds = kbd.state.leds;
    kbd.set_leds(leds);
    let layout_name = kbd.config.layout_name.clone();
    drop(kbd);

    event::register_kbd_event_handler();

    kinfo!(LogSubsys::Kbd, "Ready (layout: {})", layout_name);
}
