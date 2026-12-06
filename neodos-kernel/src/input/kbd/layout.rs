use alloc::vec::Vec;
// VFS mode bit (kept local to avoid input -> fs).
const MODE_FILE: u16 = 0x80;
use crate::kbd::{KbdLayoutInfo, KBD_SHIFT, KBD_CTRL, KBD_ALTGR};

/// Sentinel for "no mapping" in the in-memory tables and in `.kbd` v2.
pub const NONE: u32 = u32::MAX;
/// Sentinel used by `.kbd` v1 files (the old 16-bit format).
const NONE_V1: u16 = 0xFFFF;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KeyEntry {
    pub normal: u32,
    pub shift: u32,
    pub altgr: u32,
    pub ctrl: u32,
    pub flags: u8,
    _pad: [u8; 3],
}

impl KeyEntry {
    pub const fn empty() -> Self {
        KeyEntry {
            normal: NONE,
            shift: NONE,
            altgr: NONE,
            ctrl: NONE,
            flags: 0,
            _pad: [0u8; 3],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ComposeEntry {
    pub dead: u32,
    pub base: u32,
    pub result: u32,
}

#[derive(Clone, Debug)]
pub struct KbdLayout {
    pub name: [u8; 32],
    pub lang_tag: [u8; 16],
    pub entries: [KeyEntry; 256],
    pub compose: Vec<ComposeEntry>,
}

impl KbdLayout {
    pub fn name_str(&self) -> &str {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(32);
        core::str::from_utf8(&self.name[..end]).unwrap_or("?")
    }

    pub fn lang_tag_str(&self) -> &str {
        let end = self.lang_tag.iter().position(|&b| b == 0).unwrap_or(16);
        core::str::from_utf8(&self.lang_tag[..end]).unwrap_or("?")
    }

    pub fn to_info(&self, index: u32) -> KbdLayoutInfo {
        let mut info = KbdLayoutInfo {
            index,
            name: [0u8; 32],
            lang_tag: [0u8; 16],
            scancode_count: 256,
            compose_count: self.compose.len() as u32,
        };
        let name_bytes = self.name_str().as_bytes();
        let len = name_bytes.len().min(31);
        info.name[..len].copy_from_slice(&name_bytes[..len]);
        let tag_bytes = self.lang_tag_str().as_bytes();
        let tlen = tag_bytes.len().min(15);
        info.lang_tag[..tlen].copy_from_slice(&tag_bytes[..tlen]);
        info
    }
}

const KBD_MAGIC: [u8; 4] = [b'K', b'B', b'D', 0];
const KBD_VERSION_V1: u32 = 1;
const KBD_VERSION_V2: u32 = 2;
const KBD_HEADER_LEN: usize = 60;
const V1_KEY_ENTRY_LEN: usize = 16;
const V2_KEY_ENTRY_LEN: usize = 20;
const V1_COMPOSE_ENTRY_LEN: usize = 6;
const V2_COMPOSE_ENTRY_LEN: usize = 12;

fn v1_codepoint(value: u16) -> u32 {
    if value == NONE_V1 {
        NONE
    } else {
        value as u32
    }
}

/// Parse a `.kbd` image. Version 1 stores 16-bit codepoints (`0xFFFF` = none);
/// version 2 stores 32-bit codepoints (`u32::MAX` = none) and is required for
/// characters outside the BMP.
pub fn parse_kbd(buf: &[u8]) -> Result<KbdLayout, ()> {
    if buf.len() < KBD_HEADER_LEN {
        return Err(());
    }
    if buf[..4] != KBD_MAGIC {
        return Err(());
    }

    let version = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    if version != KBD_VERSION_V1 && version != KBD_VERSION_V2 {
        return Err(());
    }

    let mut layout = KbdLayout {
        name: [0u8; 32],
        lang_tag: [0u8; 16],
        entries: [KeyEntry::empty(); 256],
        compose: Vec::new(),
    };

    // Name (bytes 8-40)
    let name_end = buf[8..40].iter().position(|&b| b == 0).unwrap_or(32);
    layout.name[..name_end].copy_from_slice(&buf[8..8+name_end]);

    // Lang tag (bytes 40-56)
    let tag_end = buf[40..56].iter().position(|&b| b == 0).unwrap_or(16);
    layout.lang_tag[..tag_end].copy_from_slice(&buf[40..40+tag_end]);

    // Scancode count (bytes 56-60)
    let sc_count = u32::from_le_bytes(buf[56..60].try_into().unwrap()) as usize;
    let sc_count = sc_count.min(256);

    // Key table starts at byte 60; the entry width depends on the version.
    let mut offset = KBD_HEADER_LEN;
    for i in 0..sc_count {
        if version == KBD_VERSION_V1 {
            if offset + V1_KEY_ENTRY_LEN > buf.len() { break; }
            let normal = v1_codepoint(u16::from_le_bytes(buf[offset..offset+2].try_into().unwrap()));
            let shift = v1_codepoint(u16::from_le_bytes(buf[offset+2..offset+4].try_into().unwrap()));
            let altgr = v1_codepoint(u16::from_le_bytes(buf[offset+4..offset+6].try_into().unwrap()));
            let ctrl = v1_codepoint(u16::from_le_bytes(buf[offset+6..offset+8].try_into().unwrap()));
            let flags = buf[offset+8];
            layout.entries[i] = KeyEntry {
                normal, shift, altgr, ctrl,
                flags,
                _pad: [0u8; 3],
            };
            offset += V1_KEY_ENTRY_LEN;
        } else {
            if offset + V2_KEY_ENTRY_LEN > buf.len() { break; }
            let normal = u32::from_le_bytes(buf[offset..offset+4].try_into().unwrap());
            let shift = u32::from_le_bytes(buf[offset+4..offset+8].try_into().unwrap());
            let altgr = u32::from_le_bytes(buf[offset+8..offset+12].try_into().unwrap());
            let ctrl = u32::from_le_bytes(buf[offset+12..offset+16].try_into().unwrap());
            let flags = buf[offset+16];
            layout.entries[i] = KeyEntry {
                normal, shift, altgr, ctrl,
                flags,
                _pad: [0u8; 3],
            };
            offset += V2_KEY_ENTRY_LEN;
        }
    }

    // Compose count
    if offset + 4 > buf.len() { return Ok(layout); }
    let compose_count = u32::from_le_bytes(buf[offset..offset+4].try_into().unwrap()) as usize;
    offset += 4;

    for _ in 0..compose_count {
        if version == KBD_VERSION_V1 {
            if offset + V1_COMPOSE_ENTRY_LEN > buf.len() { break; }
            let dead = v1_codepoint(u16::from_le_bytes(buf[offset..offset+2].try_into().unwrap()));
            let base = v1_codepoint(u16::from_le_bytes(buf[offset+2..offset+4].try_into().unwrap()));
            let result = v1_codepoint(u16::from_le_bytes(buf[offset+4..offset+6].try_into().unwrap()));
            layout.compose.push(ComposeEntry { dead, base, result });
            offset += V1_COMPOSE_ENTRY_LEN;
        } else {
            if offset + V2_COMPOSE_ENTRY_LEN > buf.len() { break; }
            let dead = u32::from_le_bytes(buf[offset..offset+4].try_into().unwrap());
            let base = u32::from_le_bytes(buf[offset+4..offset+8].try_into().unwrap());
            let result = u32::from_le_bytes(buf[offset+8..offset+12].try_into().unwrap());
            layout.compose.push(ComposeEntry { dead, base, result });
            offset += V2_COMPOSE_ENTRY_LEN;
        }
    }

    Ok(layout)
}

pub fn load_kbd(path: &str) -> Result<KbdLayout, ()> {
    let data: Vec<u8> = crate::globals::with_vfs(|vfs| -> Result<Vec<u8>, ()> {
        let (drive_idx, node) = vfs.resolve_path(path).map_err(|_| ())?;
        if node.mode & MODE_FILE == 0 {
            return Err(());
        }
        // Size the buffer from the inode: layout files grow with their compose
        // table, so a fixed cap would silently truncate them.
        let mut buf = Vec::new();
        buf.resize((node.size as usize).max(4096), 0u8);
        let n = vfs.read(drive_idx, node.inode, 0, &mut buf).map_err(|_| ())?;
        buf.truncate(n);
        Ok(buf)
    }).map_err(|_| ())?;

    parse_kbd(&data)
}

pub fn load_layouts() -> usize {
    let mut layouts = Vec::new();

    // First try built-in fallback layout
    let builtin = builtin_us_layout();
    let fallback = KbdLayout {
        name: {
            let mut n = [0u8; 32];
            n[..5].copy_from_slice(b"en-US");
            n
        },
        lang_tag: {
            let mut t = [0u8; 16];
            t[..5].copy_from_slice(b"en-US");
            t
        },
        entries: builtin,
        compose: Vec::new(),
    };
    layouts.push(fallback);

    // Disk layouts (locale-tagged) override the built-in fallback when present.
    // Generate/verify all locales with scripts/gen-keyboard-layouts.sh; only
    // these are enabled because loading many layouts at boot stresses the page
    // cache and triggers #709, so more are enabled once that is fixed.
    const LAYOUT_TAGS: &[&str] = &["en-US", "es-ES"];
    for tag in LAYOUT_TAGS {
        let path = alloc::format!("{}\\{tag}.kbd", crate::paths::KEYBOARD_DIR);
        if let Ok(mut layout) = load_kbd(&path) {
            // XKB-derived layouts only carry printable keysyms; Enter,
            // Backspace, Tab, Escape and sometimes Space are left at the
            // 0xFFFF sentinel. A layout file may override printable keys, but
            // it must never leave the console without its control keys.
            merge_missing_entries(&mut layout, &builtin);
            match layouts.iter().position(|l| l.name_str() == layout.name_str()) {
                Some(i) => layouts[i] = layout,
                None => layouts.push(layout),
            }
        }
    }

    let count = layouts.len();
    let mut kbd = crate::kbd::KBD.lock();
    kbd.layouts = layouts;
    count
}

/// Fill every entry a disk layout leaves unmapped with the built-in US entry.
///
/// `data/keyboard/*.kbd` is generated from XKB, which only exposes printable
/// keysyms: standard control keys (Enter, Backspace, Tab, Escape) and on some
/// layouts Space end up as the `0xFFFF` sentinel. Merging keeps a loaded
/// layout usable for line input without dropping any locale-specific key.
pub(crate) fn merge_missing_entries(layout: &mut KbdLayout, builtin: &[KeyEntry; 256]) {
    for (entry, fallback) in layout.entries.iter_mut().zip(builtin.iter()) {
        if entry.normal == NONE
            && entry.shift == NONE
            && entry.altgr == NONE
            && entry.ctrl == NONE
        {
            *entry = *fallback;
        }
    }
}

pub fn lookup_codepoint(layout: &KbdLayout, scancode: u8, modifiers: u8) -> Option<u32> {
    let idx = scancode as usize;
    if idx >= 256 { return None; }
    let entry = &layout.entries[idx];
    let use_altgr = (modifiers & KBD_ALTGR) != 0;
    let use_shift = (modifiers & KBD_SHIFT) != 0;
    let use_ctrl = (modifiers & KBD_CTRL) != 0;

    let cp = if use_ctrl && entry.ctrl != NONE {
        entry.ctrl
    } else if use_altgr && entry.altgr != NONE {
        entry.altgr
    } else if use_shift && entry.shift != NONE {
        entry.shift
    } else if entry.normal != NONE {
        entry.normal
    } else {
        return None;
    };

    // Apply CapsLock for letters
    let cp = if (modifiers & crate::kbd::KBD_CAPS) != 0 {
        if cp >= b'a' as u32 && cp <= b'z' as u32 {
            cp - 32
        } else if cp >= b'A' as u32 && cp <= b'Z' as u32 {
            cp + 32
        } else {
            cp
        }
    } else {
        cp
    };

    Some(cp)
}

pub fn is_dead_key(layout: &KbdLayout, scancode: u8, modifiers: u8) -> bool {
    let idx = scancode as usize;
    if idx >= 256 { return false; }
    let entry = &layout.entries[idx];
    let use_altgr = (modifiers & KBD_ALTGR) != 0;
    let use_shift = (modifiers & KBD_SHIFT) != 0;

    let flags = if use_altgr { (entry.flags >> 2) & 1 }
               else if use_shift { (entry.flags >> 1) & 1 }
               else { entry.flags & 1 };
    flags == 1
}

/// Compose `base` with a pending `dead` key using `layout`'s compose table.
pub fn compose_in(layout: &KbdLayout, dead: u32, base: u32) -> u32 {
    for entry in &layout.compose {
        if entry.dead == dead && entry.base == base {
            return entry.result;
        }
    }
    // No compose match found; return the base character (or itself).
    if dead == base { dead } else { b'?' as u32 }
}

pub fn compose(dead: u32, base: u32) -> u32 {
    let kbd = crate::kbd::KBD.lock();
    match kbd.active_layout() {
        Some(layout) => compose_in(layout, dead, base),
        None => if dead == base { dead } else { b'?' as u32 },
    }
}

fn builtin_us_layout() -> [KeyEntry; 256] {
    let mut entries = [KeyEntry::empty(); 256];
    // Basic US keyboard layout (scancode set 1)
    let us_map: [(u8, u32, u32); 66] = [
        (0x01, 0x1B, 0x1B), // Escape
        (0x02, b'1' as u32, b'!' as u32),
        (0x03, b'2' as u32, b'@' as u32),
        (0x04, b'3' as u32, b'#' as u32),
        (0x05, b'4' as u32, b'$' as u32),
        (0x06, b'5' as u32, b'%' as u32),
        (0x07, b'6' as u32, b'^' as u32),
        (0x08, b'7' as u32, b'&' as u32),
        (0x09, b'8' as u32, b'*' as u32),
        (0x0A, b'9' as u32, b'(' as u32),
        (0x0B, b'0' as u32, b')' as u32),
        (0x0C, b'-' as u32, b'_' as u32),
        (0x0D, b'=' as u32, b'+' as u32),
        (0x0E, 0x08, 0x08), // Backspace
        (0x0F, b'\t' as u32, b'\t' as u32), // Tab
        (0x10, b'q' as u32, b'Q' as u32),
        (0x11, b'w' as u32, b'W' as u32),
        (0x12, b'e' as u32, b'E' as u32),
        (0x13, b'r' as u32, b'R' as u32),
        (0x14, b't' as u32, b'T' as u32),
        (0x15, b'y' as u32, b'Y' as u32),
        (0x16, b'u' as u32, b'U' as u32),
        (0x17, b'i' as u32, b'I' as u32),
        (0x18, b'o' as u32, b'O' as u32),
        (0x19, b'p' as u32, b'P' as u32),
        (0x1A, b'[' as u32, b'{' as u32),
        (0x1B, b']' as u32, b'}' as u32),
        (0x1C, b'\n' as u32, b'\n' as u32), // Enter
        (0x1E, b'a' as u32, b'A' as u32),
        (0x1F, b's' as u32, b'S' as u32),
        (0x20, b'd' as u32, b'D' as u32),
        (0x21, b'f' as u32, b'F' as u32),
        (0x22, b'g' as u32, b'G' as u32),
        (0x23, b'h' as u32, b'H' as u32),
        (0x24, b'j' as u32, b'J' as u32),
        (0x25, b'k' as u32, b'K' as u32),
        (0x26, b'l' as u32, b'L' as u32),
        (0x27, b';' as u32, b':' as u32),
        (0x28, b'\'' as u32, b'"' as u32),
        (0x29, b'`' as u32, b'~' as u32),
        (0x2B, b'\\' as u32, b'|' as u32),
        (0x2C, b'z' as u32, b'Z' as u32),
        (0x2D, b'x' as u32, b'X' as u32),
        (0x2E, b'c' as u32, b'C' as u32),
        (0x2F, b'v' as u32, b'V' as u32),
        (0x30, b'b' as u32, b'B' as u32),
        (0x31, b'n' as u32, b'N' as u32),
        (0x32, b'm' as u32, b'M' as u32),
        (0x33, b',' as u32, b'<' as u32),
        (0x34, b'.' as u32, b'>' as u32),
        (0x35, b'/' as u32, b'?' as u32),
        (0x39, b' ' as u32, b' ' as u32), // Space
        (0x37, b'*' as u32, b'*' as u32), // Numpad *
        (0x4A, b'-' as u32, b'-' as u32), // Numpad -
        (0x4E, b'+' as u32, b'+' as u32), // Numpad +
        (0x47, b'7' as u32, b'7' as u32), // Numpad 7
        (0x48, b'8' as u32, b'8' as u32),
        (0x49, b'9' as u32, b'9' as u32),
        (0x4B, b'4' as u32, b'4' as u32),
        (0x4C, b'5' as u32, b'5' as u32),
        (0x4D, b'6' as u32, b'6' as u32),
        (0x4F, b'1' as u32, b'1' as u32),
        (0x50, b'2' as u32, b'2' as u32),
        (0x51, b'3' as u32, b'3' as u32),
        (0x52, b'0' as u32, b'0' as u32),
        (0x53, b'.' as u32, b'.' as u32), // Numpad .
    ];
    for (sc, normal, shift) in &us_map {
        let idx = *sc as usize;
        entries[idx].normal = *normal;
        entries[idx].shift = *shift;
    }
    entries
}
