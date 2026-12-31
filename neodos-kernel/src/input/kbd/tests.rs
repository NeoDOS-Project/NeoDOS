// ── Tests ──────────────────────────────────────────────────────────

use super::*;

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

    // Layout switching: lookup is case-insensitive, switching updates the
    // active index and canonicalises the persisted config name.
    test_case!("kbd_switch_layout_by_name", {
        let saved_config = config::kbd_load_config();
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
        // set_layout_by_name persists; restore the boot defaults for later tests.
        test_true!(config::kbd_save_config(&saved_config).is_ok());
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
        let saved = config::kbd_load_config();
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
        // Setters persist; restore the boot values for later tests.
        test_true!(config::kbd_save_config(&saved).is_ok());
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
        let vt = crate::input::active_vt();
        while crate::input::pop_byte_from_vt(vt).is_some() {}
        if let Some(ring) = crate::input::manager::key_ring_for(vt) {
            ring.clear();
        }
    });

    // #391: E0 extended keys must emit their legacy VT sequences on make
    // (Up/Down/Home/End/Del used by NeoShell and libconsole readline) while
    // the structured KeyEvent path still carries the extended flag and VK.
    test_case!("kbd_extended_keys_emit_vt_and_events", {
        let vt = crate::input::active_vt();
        let drain = || {
            let mut out = Vec::new();
            while let Some(b) = crate::input::pop_byte_from_vt(vt) {
                out.push(b);
            }
            out
        };
        let ring = crate::input::manager::key_ring_for(vt)
            .ok_or("active VT key ring missing")?;
        ring.clear();
        let _ = drain();

        let mut kbd = NeoKbd::new();
        let cases: [(u8, u16, &[u8]); 7] = [
            (0x48, ring::VK_UP, b"\x1b[A"),
            (0x50, ring::VK_DOWN, b"\x1b[B"),
            (0x4B, ring::VK_LEFT, b"\x1b[D"),
            (0x4D, ring::VK_RIGHT, b"\x1b[C"),
            (0x47, ring::VK_HOME, b"\x1b[H"),
            (0x4F, ring::VK_END, b"\x1b[F"),
            (0x53, ring::VK_DELETE, b"\x1b[3~"),
        ];
        for (code, vk, seq) in cases {
            kbd.process_scancode(0xE0, false);
            kbd.process_scancode(code, true);
            test_eq!(drain().as_slice(), seq);

            let ev = ring.pop().ok_or("missing extended make KeyEvent")?;
            test_eq!(ev.vk, vk);
            test_eq!(ev.scancode, code as u16);
            test_eq!(ev.pressed, 1);
            test_true!(ev.flags & ring::KBD_EV_EXTENDED != 0);

            // Extended break: raw event only, no cooked VT bytes.
            kbd.process_scancode(0xE0, false);
            kbd.process_scancode(code | 0x80, false);
            test_true!(drain().is_empty());
            let up = ring.pop().ok_or("missing extended break KeyEvent")?;
            test_eq!(up.vk, vk);
            test_eq!(up.pressed, 0);
            test_true!(up.flags & ring::KBD_EV_EXTENDED != 0);
        }
        test_true!(ring.is_empty());
    });

    // Ctrl+C with no foreground process must deliver ETX (0x03), not fall
    // through to layout decoding (which used to type a literal 'c').
    test_case!("kbd_ctrl_c_without_foreground_emits_etx", {
        use crate::input::manager::{foreground_pid, set_foreground_pid};
        let vt = crate::input::active_vt();
        let saved = foreground_pid();
        set_foreground_pid(0);
        while crate::input::pop_byte_from_vt(vt).is_some() {}
        let mut kbd = NeoKbd::new();
        kbd.process_scancode(0x1D, true); // Ctrl make
        kbd.process_scancode(0x2E, true); // C make
        kbd.process_scancode(0x2E, false);
        kbd.process_scancode(0x1D, false);
        test_eq!(crate::input::pop_byte_from_vt(vt), Some(0x03));
        test_eq!(crate::input::pop_byte_from_vt(vt), None);
        set_foreground_pid(saved);
    });

    // #388: NeoKBD config must round-trip through the mounted SYSTEM hive
    // via Cm key paths (not the Ob namespace) and survive hive serialization.
    test_case!("kbd_config_registry_roundtrip", {
        use crate::cm::hive::Hive;

        let original = config::kbd_load_config();
        let custom = KbdConfig {
            layout_name: "es-ES".to_string(),
            repeat_delay: 777,
            repeat_rate: 42,
            numlock_on_boot: false,
            capslock_on_boot: true,
            scrolllock_on_boot: true,
        };
        test_true!(config::kbd_save_config(&custom).is_ok());
        let loaded = config::kbd_load_config();
        test_eq!(loaded.layout_name.as_str(), "es-ES");
        test_eq!(loaded.repeat_delay, 777);
        test_eq!(loaded.repeat_rate, 42);
        test_eq!(loaded.numlock_on_boot, false);
        test_eq!(loaded.capslock_on_boot, true);
        test_eq!(loaded.scrolllock_on_boot, true);

        let root = crate::cm::cm_hive_root_native_id("\\Registry\\Machine\\System")
            .ok_or("SYSTEM hive not mounted")?;
        let key = crate::cm::cm_open_key(root, "Keyboard")
            .map_err(|_| "Keyboard key missing")?;
        let layout = crate::cm::cm_query_value(key, "Layout")
            .map_err(|_| "Layout missing")?;
        test_eq!(layout.as_str(), Some("es-ES"));
        let scroll = crate::cm::cm_query_value(key, "ScrollLockOnBoot")
            .map_err(|_| "ScrollLockOnBoot missing")?;
        test_eq!(scroll.as_dword(), Some(1));

        let snapshot = {
            let cm = crate::cm::CM_MANAGER.lock();
            cm.find_hive_by_path("\\Registry\\Machine\\System")
                .ok_or("SYSTEM hive missing")?
                .hive
                .clone()
        };
        let bytes = snapshot.serialize();
        let restored = Hive::deserialize(&bytes).map_err(|_| "hive deserialize failed")?;
        let restored_root = restored.root_cell();
        let kbd_key = restored
            .find_key(restored_root, "Keyboard")
            .ok_or("Keyboard key lost after hive reload")?;
        let value = |name: &str| {
            restored
                .query_value(kbd_key, name)
                .ok_or("keyboard value missing after hive reload")
        };
        test_eq!(value("Layout")?.as_str(), Some("es-ES"));
        test_eq!(value("RepeatDelay")?.as_dword(), Some(777));
        test_eq!(value("RepeatRate")?.as_dword(), Some(42));
        test_eq!(value("NumLockOnBoot")?.as_dword(), Some(0));
        test_eq!(value("CapsLockOnBoot")?.as_dword(), Some(1));
        test_eq!(value("ScrollLockOnBoot")?.as_dword(), Some(1));

        test_true!(config::kbd_save_config(&original).is_ok());
    });
}
