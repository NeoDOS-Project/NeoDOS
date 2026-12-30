//! Kernel Font Manager: PSF1/PSF2 fonts, `\Font` objects and rendering.
//!
//! Embedded PSF assets in `data/fonts/` are derived from the DOS System Font
//! (CC-BY-SA 3.0, krystman); see `data/fonts/README.md`.
//!
//! The embedded 8x16 PSF2 font is the early-boot fallback. After VFS and Cm
//! are mounted, the system fonts configured under
//! `\Registry\Machine\System\CurrentControlSet\Services\FontManager`
//! (`FontPath`, `DefaultFont`) are registered as ObType::Font objects under
//! `\Font\` and can be queried/switched through Ob info classes.

use crate::hal::x64::irql::IfMutex;
use super::{with_renderer, Renderer};

pub const FALLBACK_CELL_WIDTH: usize = 8;
pub const FALLBACK_CELL_HEIGHT: usize = 16;
pub const FONT_DEFAULT_ID: u32 = u32::MAX;
pub const MAX_FONTS: usize = 8;
const EMBEDDED_FONT: &[u8] = include_bytes!("../../../data/fonts/vga8x16.psf");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontError {
    InvalidFormat,
    UnsupportedVersion,
    CorruptData,
    NotFound,
    AlreadyExists,
    IoError,
    NoMem,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontMetricsInfo {
    pub height: u32,
    pub width: u32,
    pub ascent: u32,
    pub descent: u32,
    pub num_glyphs: u32,
    pub is_fixed_width: u8,
    pub _pad: [u8; 3],
}

#[derive(Clone, Copy)]
pub struct FontHandle {
    data: &'static [u8],
    width: usize,
    height: usize,
    glyph_count: usize,
    bytes_per_glyph: usize,
    data_offset: usize,
    unicode_offset: Option<usize>,
    psf1_unicode: bool,
}

impl FontHandle {
    pub fn parse(data: &'static [u8]) -> Result<Self, FontError> {
        if data.len() >= 4 && data[0] == 0x36 && data[1] == 0x04 {
            let mode = data[2];
            let charsize = data[3] as usize;
            if charsize == 0 {
                return Err(FontError::CorruptData);
            }
            let glyph_count: usize = if mode & 1 != 0 { 512 } else { 256 };
            let end = 4usize
                .checked_add(glyph_count.checked_mul(charsize).ok_or(FontError::CorruptData)?)
                .ok_or(FontError::CorruptData)?;
            if end > data.len() {
                return Err(FontError::CorruptData);
            }
            return Ok(FontHandle {
                data,
                width: 8,
                height: charsize,
                glyph_count,
                bytes_per_glyph: charsize,
                data_offset: 4,
                unicode_offset: if mode & 2 != 0 && end + 2 <= data.len() { Some(end) } else { None },
                psf1_unicode: true,
            });
        }
        if data.len() < 32 || &data[0..4] != &[0x72, 0xB5, 0x4A, 0x86] {
            return Err(FontError::InvalidFormat);
        }
        let rd = |o: usize| -> u32 {
            u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]])
        };
        if rd(4) != 0 {
            return Err(FontError::UnsupportedVersion);
        }
        let header_size = rd(8) as usize;
        let flags = rd(12);
        let glyph_count = rd(16) as usize;
        let bytes_per_glyph = rd(20) as usize;
        let height = rd(24) as usize;
        let width = rd(28) as usize;
        if header_size < 32 || width == 0 || height == 0 || glyph_count == 0 || glyph_count > 4096 {
            return Err(FontError::CorruptData);
        }
        let row_bytes = (width + 7) / 8;
        if bytes_per_glyph != row_bytes * height {
            return Err(FontError::CorruptData);
        }
        let data_end = header_size
            .checked_add(glyph_count.checked_mul(bytes_per_glyph).ok_or(FontError::CorruptData)?)
            .ok_or(FontError::CorruptData)?;
        if data_end > data.len() {
            return Err(FontError::CorruptData);
        }
        Ok(FontHandle {
            data,
            width,
            height,
            glyph_count,
            bytes_per_glyph,
            data_offset: header_size,
            unicode_offset: if flags & 1 != 0 && data_end < data.len() { Some(data_end) } else { None },
            psf1_unicode: false,
        })
    }

    pub fn width(&self) -> usize { self.width }
    pub fn height(&self) -> usize { self.height }
    pub fn glyph_count(&self) -> usize { self.glyph_count }
    pub fn bytes_per_row(&self) -> usize { (self.width + 7) / 8 }

    pub fn metrics(&self) -> FontMetricsInfo {
        let ascent = (self.height * 4 / 5).max(1) as u32;
        FontMetricsInfo {
            height: self.height as u32,
            width: self.width as u32,
            ascent,
            descent: self.height as u32 - ascent,
            num_glyphs: self.glyph_count as u32,
            is_fixed_width: 1,
            _pad: [0; 3],
        }
    }

    pub fn glyph_index(&self, cp: u32) -> Option<usize> {
        if let Some(off) = self.unicode_offset {
            let mut pos = off;
            if self.psf1_unicode {
                let mut idx = 0usize;
                while pos + 2 <= self.data.len() {
                    let value = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]);
                    pos += 2;
                    if value == 0xFFFF { break; }
                    if value == 0xFFFE { idx += 1; continue; }
                    if value as u32 == cp && idx < self.glyph_count { return Some(idx); }
                    if idx >= self.glyph_count { break; }
                    idx += 1;
                }
                return None;
            }
            while pos < self.data.len() {
                let mut found = false;
                loop {
                    if pos >= self.data.len() { return None; }
                    let b = self.data[pos];
                    if b == 0xFF { pos += 1; break; }
                    let (val, len) = decode_utf8(&self.data[pos..])?;
                    if val == cp { found = true; }
                    pos += len;
                }
                if pos + 2 > self.data.len() { return None; }
                let idx = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]) as usize;
                pos += 2;
                if found && idx < self.glyph_count { return Some(idx); }
            }
            return None;
        }
        if (cp as usize) < self.glyph_count {
            Some(cp as usize)
        } else {
            None
        }
    }

    pub fn glyph(&self, cp: u32) -> Option<&'static [u8]> {
        let idx = self.glyph_index(cp)?;
        let start = self.data_offset + idx * self.bytes_per_glyph;
        let end = start + self.bytes_per_glyph;
        self.data.get(start..end)
    }
}

fn decode_utf8(bytes: &[u8]) -> Option<(u32, usize)> {
    let b0 = *bytes.first()?;
    if b0 < 0x80 { return Some((b0 as u32, 1)); }
    let (need, mut val) = if b0 & 0xE0 == 0xC0 {
        (2usize, (b0 & 0x1F) as u32)
    } else if b0 & 0xF0 == 0xE0 {
        (3, (b0 & 0x0F) as u32)
    } else if b0 & 0xF8 == 0xF0 {
        (4, (b0 & 0x07) as u32)
    } else {
        return None;
    };
    if bytes.len() < need { return None; }
    for &b in &bytes[1..need] {
        if b & 0xC0 != 0x80 { return None; }
        val = (val << 6) | (b & 0x3F) as u32;
    }
    Some((val, need))
}

#[derive(Clone, Copy)]
struct FontEntry {
    name: [u8; 32],
    name_len: u8,
    font: FontHandle,
}

impl FontEntry {
    fn new(name: &str, font: FontHandle) -> Self {
        let mut nb = [0u8; 32];
        let bytes = name.as_bytes();
        let n = bytes.len().min(31);
        nb[..n].copy_from_slice(&bytes[..n]);
        FontEntry { name: nb, name_len: n as u8, font }
    }
    fn name_eq(&self, name: &str) -> bool {
        name.as_bytes().eq_ignore_ascii_case(&self.name[..self.name_len as usize])
    }
}

struct FontManager {
    entries: [Option<FontEntry>; MAX_FONTS],
    count: usize,
    default: usize,
}

impl FontManager {
    const fn new() -> Self {
        FontManager { entries: [None; MAX_FONTS], count: 0, default: 0 }
    }
    fn current(&self) -> Option<&FontHandle> {
        self.entries.get(self.default).and_then(|e| e.as_ref()).map(|e| &e.font)
    }
    fn find_name(&self, name: &str) -> Option<usize> {
        for i in 0..self.count {
            if let Some(e) = self.entries[i] {
                if e.name_eq(name) { return Some(i); }
            }
        }
        None
    }
    fn resolve(&self, id: u32) -> Option<&FontHandle> {
        let idx = if id == FONT_DEFAULT_ID { self.default } else { id as usize };
        self.entries.get(idx).and_then(|e| e.as_ref()).map(|e| &e.font)
    }
}

static FONTS: IfMutex<FontManager> = IfMutex::new(FontManager::new());

pub fn init_embedded() {
    let mut m = FONTS.lock();
    if m.count != 0 { return; }
    match FontHandle::parse(EMBEDDED_FONT) {
        Ok(font) => {
            m.entries[0] = Some(FontEntry::new("Vga8x16", font));
            m.count = 1;
            m.default = 0;
        }
        Err(e) => {
            kinfo!(crate::log::LogSubsys::Kernel, "Font embedded parse failed: {:?}", e);
        }
    }
}

pub fn register_font(name: &str, data: &'static [u8], make_default: bool) -> Result<u32, FontError> {
    let font = FontHandle::parse(data)?;
    let mut m = FONTS.lock();
    if m.find_name(name).is_some() { return Err(FontError::AlreadyExists); }
    if m.count >= MAX_FONTS { return Err(FontError::NoMem); }
    let idx = m.count;
    m.entries[idx] = Some(FontEntry::new(name, font));
    m.count += 1;
    if make_default { m.default = idx; }
    Ok(idx as u32)
}

pub fn set_default_name(name: &str) -> Result<(), FontError> {
    let mut m = FONTS.lock();
    let idx = m.find_name(name).ok_or(FontError::NotFound)?;
    m.default = idx;
    Ok(())
}

/// Registered font index for `name` (case-insensitive), if any.
pub fn find_id(name: &str) -> Option<u32> {
    let m = FONTS.lock();
    m.find_name(name).map(|idx| idx as u32)
}

pub fn metrics(font_id: u32) -> Option<FontMetricsInfo> {
    let m = FONTS.lock();
    m.resolve(font_id).map(|f| f.metrics())
}

pub struct GlyphData {
    pub width: u32,
    pub height: u32,
    pub row_stride: u32,
    pub data: &'static [u8],
}

pub fn glyph_data(font_id: u32, codepoint: u32) -> Option<GlyphData> {
    let m = FONTS.lock();
    let f = m.resolve(font_id)?;
    let g = f.glyph(codepoint)?;
    Some(GlyphData {
        width: f.width() as u32,
        height: f.height() as u32,
        row_stride: f.bytes_per_row() as u32,
        data: g,
    })
}

pub fn cell_width() -> usize {
    let m = FONTS.lock();
    m.current().map(|f| f.width()).unwrap_or(FALLBACK_CELL_WIDTH)
}

pub fn cell_height() -> usize {
    let m = FONTS.lock();
    m.current().map(|f| f.height()).unwrap_or(FALLBACK_CELL_HEIGHT)
}

/// Blit one glyph from the current default font at `(x, y)`.
pub fn draw_char_on(r: &Renderer, c: u8, x: usize, y: usize, fg: u32, bg: u32) {
    let m = FONTS.lock();
    let Some(font) = m.current() else { return };
    let width = font.width();
    let height = font.height();
    let row_bytes = font.bytes_per_row();
    let glyph = font.glyph(c as u32).or_else(|| font.glyph(b'?' as u32));
    let Some(glyph) = glyph else { return };
    for row in 0..height {
        for col in 0..width {
            let byte = glyph[row * row_bytes + col / 8];
            let color = if (byte & (0x80 >> (col % 8))) != 0 { fg } else { bg };
            r.put_pixel(x + col, y + row, color);
        }
    }
}

pub fn draw_char(c: u8, x: usize, y: usize, fg: u32, bg: u32) {
    with_renderer(|r| {
        if let Some(r) = r {
            draw_char_on(r, c, x, y, fg, bg);
        }
    });
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("font_psf2_embedded_parse", {
        let f = FontHandle::parse(EMBEDDED_FONT).expect("embedded PSF valid");
        test_eq!(f.width(), 8);
        test_eq!(f.height(), 16);
        test_eq!(f.glyph_count(), 256);
        test_true!(f.glyph(b'A' as u32).is_some());
        test_eq!(f.metrics().width, 8);
    });
    test_case!("font_psf2_rejects_corrupt", {
        let bad: &'static [u8] = &[0u8; 8];
        test_eq!(FontHandle::parse(bad).err(), Some(FontError::InvalidFormat));
        static CORRUPT: [u8; 32] = {
            let mut c = [0u8; 32];
            c[0] = 0x72; c[1] = 0xB5; c[2] = 0x4A; c[3] = 0x86;
            c[24] = 16; c[28] = 8;
            c
        };
        test_eq!(FontHandle::parse(&CORRUPT).err(), Some(FontError::CorruptData));
    });
    test_case!("font_manager_embedded_and_metrics", {
        init_embedded();
        test_true!(metrics(FONT_DEFAULT_ID).is_some());
        let m = metrics(FONT_DEFAULT_ID).unwrap();
        test_eq!(m.width, 8);
        test_eq!(m.height, 16);
        let g = glyph_data(FONT_DEFAULT_ID, b'A' as u32).expect("glyph A");
        test_eq!(g.width, 8);
        test_eq!(g.height, 16);
        test_eq!(g.row_stride, 1);
        test_eq!(g.data.len(), 16);
    });
    test_case!("font_psf1_parse", {
        let mut data = alloc::vec![0u8; 4 + 256 * 8];
        data[0] = 0x36;
        data[1] = 0x04;
        data[2] = 0;
        data[3] = 8;
        data[4 + b'A' as usize * 8] = 0x18;
        let data: &'static [u8] = alloc::boxed::Box::leak(data.into_boxed_slice());
        let f = FontHandle::parse(data).expect("psf1");
        test_eq!(f.width(), 8);
        test_eq!(f.height(), 8);
        test_eq!(f.glyph_count(), 256);
        test_true!(f.glyph(b'A' as u32).is_some());
    });
}
