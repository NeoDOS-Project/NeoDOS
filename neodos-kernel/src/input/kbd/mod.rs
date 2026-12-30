use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;
use crate::object::{self, ObType};
use crate::log::LogSubsys;

mod layout;
mod unicode;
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
}

impl Default for KbdConfig {
    fn default() -> Self {
        KbdConfig {
            layout_name: "en-US".to_string(),
            repeat_delay: 500,
            repeat_rate: 30,
            numlock_on_boot: true,
            capslock_on_boot: false,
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

        // Extended keys (arrows, etc.) should not generate printable chars via normal table
        if is_extended {
            return;
        }

        // Raw mode (#466): suppress cooked byte delivery for this VT.
        if crate::input::manager::raw_mode(crate::input::manager::active_vt()) {
            return;
        }

        let mods = self.state.modifiers;

        // Ctrl+C: physical 'C' (scancode 0x2E) with Ctrl held. Handled here,
        // before layout decoding, so it works regardless of the active layout's
        // ctrl column. Interrupts the foreground process if there is one.
        if (mods & KBD_CTRL) != 0 && code == 0x2E {
            if crate::input::manager::request_foreground_interrupt() {
                crate::scheduler::request_resched();
                return;
            }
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
    let leds = kbd.state.leds;
    kbd.set_leds(leds);
    let layout_name = kbd.config.layout_name.clone();
    drop(kbd);

    event::register_kbd_event_handler();

    kinfo!(LogSubsys::Kbd, "Ready (layout: {})", layout_name);
}

// ── Tests ──────────────────────────────────────────────────────────

/// Build a minimal `.kbd` image in memory for parser tests. Only the entries
/// listed in `entries` are mapped; `entries` is `(scancode, normal, shift,
/// flags)`. `compose` rows are `(dead, base, result)`.
fn test_kbd_image(
    version: u32,
    name: &str,
    entries: &[(usize, u32, u32, u8)],
    compose: &[(u32, u32, u32)],
) -> Vec<u8> {
    let mut table = [(layout::NONE, layout::NONE, 0u8); 256];
    for &(sc, normal, shift, flags) in entries {
        table[sc] = (normal, shift, flags);
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"KBD\0");
    out.extend_from_slice(&version.to_le_bytes());

    let mut name_bytes = [0u8; 32];
    let nlen = name.len().min(31);
    name_bytes[..nlen].copy_from_slice(&name.as_bytes()[..nlen]);
    out.extend_from_slice(&name_bytes);

    let mut tag_bytes = [0u8; 16];
    tag_bytes[..nlen.min(15)].copy_from_slice(&name.as_bytes()[..nlen.min(15)]);
    out.extend_from_slice(&tag_bytes);
    out.extend_from_slice(&256u32.to_le_bytes());

    for (normal, shift, flags) in table {
        if version == 1 {
            let v1 = |cp: u32| if cp == layout::NONE { 0xFFFFu16 } else { cp as u16 };
            out.extend_from_slice(&v1(normal).to_le_bytes());
            out.extend_from_slice(&v1(shift).to_le_bytes());
            out.extend_from_slice(&0xFFFFu16.to_le_bytes());
            out.extend_from_slice(&0xFFFFu16.to_le_bytes());
            out.push(flags & 0x07);
            out.extend_from_slice(&[0u8; 7]);
        } else {
            out.extend_from_slice(&normal.to_le_bytes());
            out.extend_from_slice(&shift.to_le_bytes());
            out.extend_from_slice(&layout::NONE.to_le_bytes());
            out.extend_from_slice(&layout::NONE.to_le_bytes());
            out.push(flags & 0x07);
            out.extend_from_slice(&[0u8; 3]);
        }
    }

    out.extend_from_slice(&(compose.len() as u32).to_le_bytes());
    for &(dead, base, result) in compose {
        if version == 1 {
            let v1 = |cp: u32| if cp == layout::NONE { 0xFFFFu16 } else { cp as u16 };
            out.extend_from_slice(&v1(dead).to_le_bytes());
            out.extend_from_slice(&v1(base).to_le_bytes());
            out.extend_from_slice(&v1(result).to_le_bytes());
        } else {
            out.extend_from_slice(&dead.to_le_bytes());
            out.extend_from_slice(&base.to_le_bytes());
            out.extend_from_slice(&result.to_le_bytes());
        }
    }
    out
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    hotkey::register_tests();

    // Layout switching: lookup is case-insensitive, switching updates the
    // active index and canonicalises the persisted config name.
    test_case!("kbd_switch_layout_by_name", {
        let mut kbd = NeoKbd::new();
        let mk = |name: &str| {
            let mut lay = KbdLayout {
                name: [0u8; 32],
                lang_tag: [0u8; 16],
                entries: [layout::KeyEntry::empty(); 256],
                compose: Vec::new(),
            };
            lay.name[..name.len()].copy_from_slice(name.as_bytes());
            lay
        };
        kbd.layouts.push(mk("en-US"));
        kbd.layouts.push(mk("es-ES"));

        test_eq!(kbd.find_layout_index("en-US"), Some(0));
        test_eq!(kbd.find_layout_index("EN-us"), Some(0));
        test_eq!(kbd.find_layout_index("es-ES"), Some(1));
        test_eq!(kbd.find_layout_index("de-DE"), None);
        // Dynamic resolution: legacy aliases map onto the loaded layouts.
        test_eq!(kbd.resolve_layout_index("Spanish"), Some(1));
        test_eq!(kbd.resolve_layout_index("SP"), Some(1));
        test_eq!(kbd.resolve_layout_index("US"), Some(0));
        test_eq!(kbd.resolve_layout_index("de-DE"), None);
        test_eq!(kbd.active_layout().map(|l| l.name_str()), Some("en-US"));

        test_true!(kbd.set_layout_by_name("es-ES").is_ok());
        test_eq!(kbd.state.active_layout_index, 1);
        test_eq!(kbd.active_layout().map(|l| l.name_str()), Some("es-ES"));
        test_eq!(kbd.config.layout_name.as_str(), "es-ES");
    });

    // Both locale-tagged layouts must be present (disk image provides them).
    test_case!("kbd_locale_layouts_loaded", {
        let kbd = KBD.lock();
        test_true!(kbd.find_layout_index("en-US").is_some());
        test_true!(kbd.find_layout_index("es-ES").is_some());
    });

    // Regression: XKB-derived layouts on disk leave control keys unmapped
    // (0xFFFF), which broke line input (Enter/Space did nothing). Loading a
    // layout merges the built-in table for every entry it does not define.
    test_case!("kbd_merge_missing_control_keys", {
        let mut lay = KbdLayout {
            name: [0u8; 32],
            lang_tag: [0u8; 16],
            entries: [layout::KeyEntry::empty(); 256],
            compose: Vec::new(),
        };
        // A key defined by the locale must survive the merge untouched.
        lay.entries[0x1E].normal = b'a' as u32;

        let mut builtin = [layout::KeyEntry::empty(); 256];
        builtin[0x01].normal = 0x1B; // Escape
        builtin[0x0E].normal = 0x08; // Backspace
        builtin[0x0F].normal = b'\t' as u32; // Tab
        builtin[0x1C].normal = b'\n' as u32; // Enter
        builtin[0x1C].shift = b'\n' as u32;
        builtin[0x39].normal = b' ' as u32; // Space

        layout::merge_missing_entries(&mut lay, &builtin);

        test_eq!(layout::lookup_codepoint(&lay, 0x1C, 0), Some(b'\n' as u32));
        test_eq!(layout::lookup_codepoint(&lay, 0x1C, KBD_SHIFT), Some(b'\n' as u32));
        test_eq!(layout::lookup_codepoint(&lay, 0x0E, 0), Some(0x08));
        test_eq!(layout::lookup_codepoint(&lay, 0x0F, 0), Some(b'\t' as u32));
        test_eq!(layout::lookup_codepoint(&lay, 0x01, 0), Some(0x1B));
        test_eq!(layout::lookup_codepoint(&lay, 0x39, 0), Some(b' ' as u32));
        test_eq!(layout::lookup_codepoint(&lay, 0x1E, 0), Some(b'a' as u32));
    });

    // #394: typing with the Spanish layout produces Spanish characters.
    test_case!("kbd_spanish_layout_types", {
        let idx = KBD.lock().find_layout_index("es-ES");
        test_true!(idx.is_some());
        let es = KBD.lock().layouts[idx.unwrap_or(0) as usize].clone();

        // ñ / Ñ / ç and the shifted ; on the Spanish table.
        test_eq!(layout::lookup_codepoint(&es, 0x27, 0), Some('ñ' as u32));
        test_eq!(layout::lookup_codepoint(&es, 0x27, KBD_SHIFT), Some('Ñ' as u32));
        test_eq!(layout::lookup_codepoint(&es, 0x2b, 0), Some('ç' as u32));
        test_eq!(layout::lookup_codepoint(&es, 0x33, KBD_SHIFT), Some(';' as u32));

        // Dead keys: ` (grave), ´ (acute) and ~ (AltGr+4, `es(deadtilde)`).
        test_true!(layout::is_dead_key(&es, 0x1a, 0));
        test_true!(layout::is_dead_key(&es, 0x28, 0));
        test_true!(layout::is_dead_key(&es, 0x05, KBD_ALTGR));

        // Composition: acute+a, tilde+n, diaeresis+u.
        test_eq!(layout::compose_in(&es, '´' as u32, 'a' as u32), 'á' as u32);
        test_eq!(layout::compose_in(&es, '~' as u32, 'n' as u32), 'ñ' as u32);
        test_eq!(layout::compose_in(&es, '¨' as u32, 'u' as u32), 'ü' as u32);
    });

    // The English layout keeps its US punctuation.
    test_case!("kbd_us_layout_types", {
        let idx = KBD.lock().find_layout_index("en-US");
        test_true!(idx.is_some());
        let en = KBD.lock().layouts[idx.unwrap_or(0) as usize].clone();
        test_eq!(layout::lookup_codepoint(&en, 0x27, 0), Some(';' as u32));
        test_eq!(layout::lookup_codepoint(&en, 0x27, KBD_SHIFT), Some(':' as u32));
    });

    // A missing / malformed `.kbd` is rejected rather than panicking.
    test_case!("kbd_missing_layout_is_rejected", {
        test_true!(layout::load_kbd("C:\\System\\Keyboard\\does-not-exist.kbd").is_err());
    });

    // `.kbd` v2 keeps full 32-bit codepoints: a BMP character still round-trips
    // and encodes to its usual UTF-8 length.
    test_case!("kbd_format_v2_bmp_roundtrip", {
        let img = test_kbd_image(
            2, "fr-FR",
            &[(0x04, 0x20AC, 0x00F1, 0)], // € / ñ
            &[],
        );
        let lay = layout::parse_kbd(&img).expect("v2 image parses");
        test_eq!(lay.name_str(), "fr-FR");
        test_eq!(lay.lang_tag_str(), "fr-FR");
        test_eq!(layout::lookup_codepoint(&lay, 0x04, 0), Some(0x20AC));
        test_eq!(layout::lookup_codepoint(&lay, 0x04, KBD_SHIFT), Some(0x00F1));
        test_eq!(layout::lookup_codepoint(&lay, 0x05, 0), None);
        test_eq!(unicode::unicode_to_utf8(0x20AC), [0xE2, 0x82, 0xAC, 0]);
        test_eq!(unicode::unicode_to_utf8(0x00F1), [0xC3, 0xB1, 0, 0]);
    });

    // `.kbd` v2 carries non-BMP codepoints (u32) and the encoder emits 4 bytes.
    test_case!("kbd_format_v2_non_bmp", {
        let img = test_kbd_image(2, "emoji", &[(0x1E, 0x1F600, 0x1F601, 0)], &[]);
        let lay = layout::parse_kbd(&img).expect("v2 image parses");
        test_eq!(layout::lookup_codepoint(&lay, 0x1E, 0), Some(0x1F600));
        test_eq!(layout::lookup_codepoint(&lay, 0x1E, KBD_SHIFT), Some(0x1F601));
        test_eq!(unicode::unicode_to_utf8(0x1F600), [0xF0, 0x9F, 0x98, 0x80]);
        // Invalid scalar values fall back to U+FFFD instead of broken UTF-8.
        test_eq!(unicode::unicode_to_utf8(0xD800), [0xEF, 0xBF, 0xBD, 0]);
        test_eq!(unicode::unicode_to_utf8(0x110000), [0xEF, 0xBF, 0xBD, 0]);
    });

    // Version 1 files (u16 codepoints, 0xFFFF sentinel) are still readable.
    test_case!("kbd_format_v1_still_parses", {
        let img = test_kbd_image(
            1, "es-ES",
            &[(0x27, 0x00F1, 0x00D1, 0)],
            &[(0x00B4, b'a' as u32, 0x00E1)],
        );
        let lay = layout::parse_kbd(&img).expect("v1 image parses");
        test_eq!(lay.name_str(), "es-ES");
        test_eq!(layout::lookup_codepoint(&lay, 0x27, 0), Some(0x00F1));
        test_eq!(layout::lookup_codepoint(&lay, 0x27, KBD_SHIFT), Some(0x00D1));
        test_eq!(layout::lookup_codepoint(&lay, 0x1E, 0), None);
        test_eq!(lay.compose.len(), 1);
        test_eq!(layout::compose_in(&lay, 0x00B4, b'a' as u32), 0x00E1);
    });

    // Dead-key composition works end to end on a v2 table and can produce a
    // non-BMP result through the 32-bit pipeline.
    test_case!("kbd_format_v2_dead_key_compose", {
        let img = test_kbd_image(
            2, "dead-test",
            &[
                (0x28, 0x00B4, 0x00A8, 0x01),       // acute (dead) / diaeresis
                (0x1E, b'a' as u32, b'A' as u32, 0), // a / A
            ],
            &[(0x00B4, b'a' as u32, 0x1F600)],
        );
        let lay = layout::parse_kbd(&img).expect("v2 image parses");
        test_true!(layout::is_dead_key(&lay, 0x28, 0));
        test_true!(!layout::is_dead_key(&lay, 0x1E, 0));
        let dead = layout::lookup_codepoint(&lay, 0x28, 0).expect("dead key mapped");
        let base = layout::lookup_codepoint(&lay, 0x1E, 0).expect("base key mapped");
        test_eq!(dead, 0x00B4);
        let composed = layout::compose_in(&lay, dead, base);
        test_eq!(composed, 0x1F600);
        test_eq!(unicode::unicode_to_utf8(composed), [0xF0, 0x9F, 0x98, 0x80]);
    });

    // #967: the IRQ path already holds KBD. Composing a dead key must not
    // re-enter the global lock (that used to spin forever with IF=0).
    test_case!("kbd_dead_key_compose_does_not_reenter_lock", {
        let mut kbd = KBD.try_lock().ok_or("KBD lock busy")?;
        let saved_layout = kbd.state.active_layout_index;
        // Prefer es-ES (it carries the acute dead key); any layout with 'a'
        // exercises the same path.
        if let Some(idx) = kbd.find_layout_index("es-ES") {
            kbd.state.active_layout_index = idx;
        }
        kbd.dead_key = Some(0x00B4); // acute
        kbd.process_scancode(0x1E, true); // 'a'
        test_eq!(kbd.dead_key, None);
        // The composition pushes the resulting bytes into the active VT queue;
        // drain them so later input tests start from a clean state.
        let vt = crate::input::active_vt();
        while crate::input::pop_byte_from_vt(vt).is_some() {}
        kbd.state.active_layout_index = saved_layout;
    });

    // Unknown `.kbd` versions are rejected rather than misparsed.
    test_case!("kbd_format_unknown_version_rejected", {
        let img = test_kbd_image(3, "future", &[], &[]);
        test_true!(layout::parse_kbd(&img).is_err());
        let mut short = test_kbd_image(2, "short", &[], &[]);
        short.truncate(59);
        test_true!(layout::parse_kbd(&short).is_err());
    });

    // Repeat delay/rate bounds are enforced by the manager.
    test_case!("kbd_repeat_bounds", {
        let mut kbd = NeoKbd::new();
        test_true!(kbd.set_repeat_delay(99).is_err());
        test_true!(kbd.set_repeat_delay(100).is_ok());
        test_true!(kbd.set_repeat_delay(2000).is_ok());
        test_true!(kbd.set_repeat_delay(2001).is_err());
        test_true!(kbd.set_repeat_rate(1).is_err());
        test_true!(kbd.set_repeat_rate(2).is_ok());
        test_true!(kbd.set_repeat_rate(60).is_ok());
        test_true!(kbd.set_repeat_rate(61).is_err());
        test_eq!(kbd.config.repeat_delay, 2000);
        test_eq!(kbd.config.repeat_rate, 60);
    });

    // LED state is masked to the three defined bits.
    test_case!("kbd_leds_masked", {
        let mut kbd = NeoKbd::new();
        kbd.set_leds(0xFF);
        test_eq!(kbd.state.leds, 0x07);
        kbd.set_leds(0x02);
        test_eq!(kbd.state.leds, 0x02);
    });

    // Shift make/break updates the modifier state.
    test_case!("kbd_shift_toggles_modifier", {
        let mut kbd = NeoKbd::new();
        test_eq!(kbd.state.modifiers & KBD_SHIFT, 0);
        kbd.process_scancode(0x2A, true);
        test_true!(kbd.state.modifiers & KBD_SHIFT != 0);
        kbd.process_scancode(0x2A, false);
        test_eq!(kbd.state.modifiers & KBD_SHIFT, 0);
    });

    // Make/break decoding: each modifier sets on make and clears on break,
    // for both sides of the keyboard (left/right Shift).
    test_case!("kbd_make_break_modifiers", {
        let mut kbd = NeoKbd::new();
        for (code, bit) in [
            (0x2A, KBD_SHIFT),
            (0x36, KBD_SHIFT),
            (0x1D, KBD_CTRL),
            (0x38, KBD_ALT),
        ] {
            kbd.process_scancode(code, true);
            test_true!(kbd.state.modifiers & bit != 0);
            // Break carries the 0x80 bit; the decoder must pass is_make=false.
            kbd.process_scancode(code | 0x80, false);
            test_eq!(kbd.state.modifiers & bit, 0);
        }
        test_eq!(kbd.state.modifiers, 0);
    });

    // Lock keys toggle on make only: the break must not undo the toggle.
    test_case!("kbd_lock_toggles_on_make_only", {
        let mut kbd = NeoKbd::new();
        kbd.process_scancode(0x3A, true);
        test_true!(kbd.state.modifiers & KBD_CAPS != 0);
        kbd.process_scancode(0xBA, false);
        test_true!(kbd.state.modifiers & KBD_CAPS != 0);
        kbd.process_scancode(0x3A, true);
        test_eq!(kbd.state.modifiers & KBD_CAPS, 0);

        kbd.process_scancode(0x45, true);
        test_true!(kbd.state.modifiers & KBD_NUMLOCK != 0);
        kbd.process_scancode(0xC5, false);
        test_true!(kbd.state.modifiers & KBD_NUMLOCK != 0);

        kbd.process_scancode(0x46, true);
        test_true!(kbd.state.modifiers & KBD_SCROLLLOCK != 0);
        kbd.process_scancode(0xC6, false);
        test_true!(kbd.state.modifiers & KBD_SCROLLLOCK != 0);
    });

    // E0 prefix is a one-byte lookahead: it must be consumed by the next key
    // and must not leak into the modifiers or the following scancode.
    test_case!("kbd_e0_extended_prefix", {
        let mut kbd = NeoKbd::new();
        kbd.process_scancode(0xE0, false);
        test_true!(kbd.e0_pending);
        // Extended Up arrow: no modifier change, prefix consumed.
        kbd.process_scancode(0x48, true);
        test_eq!(kbd.e0_pending, false);
        test_eq!(kbd.state.modifiers, 0);
        // Extended break also consumes the prefix.
        kbd.process_scancode(0xE0, false);
        kbd.process_scancode(0xC8, false);
        test_eq!(kbd.e0_pending, false);
        test_eq!(kbd.state.modifiers, 0);
    });
}
