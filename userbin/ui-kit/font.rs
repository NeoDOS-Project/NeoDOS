//! PSF1/PSF2 bitmap font manager for NeoDOS userland UI.
//!
//! Fonts are compiled from the system PSF assets in `data/fonts/` and parsed
//! at runtime with the same PSF1/PSF2 contract used by the kernel font manager.
//! The default face is read from the Registry
//! (`\Registry\Machine\System\CurrentControlSet\Services\FontManager\DefaultFont`),
//! falling back to the embedded 8x16 face.

use core::sync::atomic::{AtomicU8, Ordering};

pub const EMBEDDED_SMALL: &[u8] = include_bytes!("../../data/fonts/vga8x8.psf");
pub const EMBEDDED_NORMAL: &[u8] = include_bytes!("../../data/fonts/vga8x16.psf");
pub const EMBEDDED_LARGE: &[u8] = include_bytes!("../../data/fonts/vga16x32.psf");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontError {
    InvalidFormat,
    UnsupportedVersion,
    CorruptData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontFace {
    Small,
    Normal,
    Large,
}

#[derive(Clone, Copy)]
pub struct Font {
    data: &'static [u8],
    width: usize,
    height: usize,
    glyph_count: usize,
    bytes_per_glyph: usize,
    data_offset: usize,
    unicode_offset: Option<usize>,
    psf1_unicode: bool,
}

impl Font {
    pub fn parse(data: &'static [u8]) -> Result<Self, FontError> {
        if data.len() >= 4 && data[0] == 0x36 && data[1] == 0x04 {
            let mode = data[2];
            let charsize = data[3] as usize;
            if charsize == 0 {
                return Err(FontError::CorruptData);
            }
            let glyph_count: usize = if mode & 1 != 0 { 512 } else { 256 };
            let data_offset = 4usize;
            let end = data_offset
                .checked_add(glyph_count.checked_mul(charsize).ok_or(FontError::CorruptData)?)
                .ok_or(FontError::CorruptData)?;
            if end > data.len() {
                return Err(FontError::CorruptData);
            }
            let unicode_offset = if mode & 2 != 0 && end + 2 <= data.len() {
                Some(end)
            } else {
                None
            };
            return Ok(Font {
                data,
                width: 8,
                height: charsize,
                glyph_count,
                bytes_per_glyph: charsize,
                data_offset,
                unicode_offset,
                psf1_unicode: true,
            });
        }
        if data.len() < 32 || &data[0..4] != &[0x72, 0xB5, 0x4A, 0x86] {
            return Err(FontError::InvalidFormat);
        }
        let rd = |o: usize| -> u32 {
            u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]])
        };
        let version = rd(4);
        if version != 0 {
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
        let unicode_offset = if flags & 1 != 0 && data_end < data.len() {
            Some(data_end)
        } else {
            None
        };
        Ok(Font {
            data,
            width,
            height,
            glyph_count,
            bytes_per_glyph,
            data_offset: header_size,
            unicode_offset,
            psf1_unicode: false,
        })
    }

    pub fn width(&self) -> usize { self.width }
    pub fn height(&self) -> usize { self.height }
    pub fn glyph_count(&self) -> usize { self.glyph_count }
    pub fn bytes_per_row(&self) -> usize { (self.width + 7) / 8 }

    pub fn glyph_index(&self, cp: u32) -> Option<usize> {
        if let Some(off) = self.unicode_offset {
            if self.psf1_unicode {
                let mut pos = off;
                let mut idx = 0usize;
                while pos + 2 <= self.data.len() {
                    let value = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]);
                    pos += 2;
                    if value == 0xFFFF {
                        break;
                    }
                    if value == 0xFFFE {
                        idx += 1;
                        continue;
                    }
                    if value as u32 == cp && idx < self.glyph_count {
                        return Some(idx);
                    }
                    if idx >= self.glyph_count {
                        break;
                    }
                    idx += 1;
                }
                return None;
            }
            // PSF2 unicode table: UTF-8 codepoint list terminated by 0xFF,
            // followed by a u16 LE glyph index.
            let mut pos = off;
            while pos < self.data.len() {
                let mut found = false;
                loop {
                    if pos >= self.data.len() {
                        return None;
                    }
                    let b = self.data[pos];
                    if b == 0xFF {
                        pos += 1;
                        break;
                    }
                    let (cp_val, len) = decode_utf8(&self.data[pos..])?;
                    if cp_val == cp {
                        found = true;
                    }
                    pos += len;
                }
                if pos + 2 > self.data.len() {
                    return None;
                }
                let idx = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]) as usize;
                pos += 2;
                if found && idx < self.glyph_count {
                    return Some(idx);
                }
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
    if b0 < 0x80 {
        return Some((b0 as u32, 1));
    }
    let (need, mut val) = if b0 & 0xE0 == 0xC0 {
        (2usize, (b0 & 0x1F) as u32)
    } else if b0 & 0xF0 == 0xE0 {
        (3, (b0 & 0x0F) as u32)
    } else if b0 & 0xF8 == 0xF0 {
        (4, (b0 & 0x07) as u32)
    } else {
        return None;
    };
    if bytes.len() < need {
        return None;
    }
    for &b in &bytes[1..need] {
        if b & 0xC0 != 0x80 {
            return None;
        }
        val = (val << 6) | (b & 0x3F) as u32;
    }
    Some((val, need))
}

pub fn font(face: FontFace) -> Font {
    let data = match face {
        FontFace::Small => EMBEDDED_SMALL,
        FontFace::Normal => EMBEDDED_NORMAL,
        FontFace::Large => EMBEDDED_LARGE,
    };
    Font::parse(data).expect("embedded PSF font is valid")
}

pub fn face_from_name(name: &str) -> Option<FontFace> {
    if name.eq_ignore_ascii_case("Vga8x8") || name.eq_ignore_ascii_case("Small") {
        Some(FontFace::Small)
    } else if name.eq_ignore_ascii_case("Vga8x16") || name.eq_ignore_ascii_case("Normal") {
        Some(FontFace::Normal)
    } else if name.eq_ignore_ascii_case("Vga16x32") || name.eq_ignore_ascii_case("Large") {
        Some(FontFace::Large)
    } else {
        None
    }
}

const FONT_REG_KEY: &str = r"\Registry\Machine\System\CurrentControlSet\Services\FontManager";
static DEFAULT_FACE_CACHE: AtomicU8 = AtomicU8::new(0);

/// Read `FontManager\DefaultFont` from the Registry, if available.
pub fn registry_default_face() -> Option<FontFace> {
    let key = libneodos::registry::RegistryKey::open(FONT_REG_KEY).ok()?;
    let mut buf = [0u8; 32];
    let n = key.query_string("DefaultFont", &mut buf);
    if n == 0 {
        return None;
    }
    let name = core::str::from_utf8(&buf[..n]).ok()?;
    face_from_name(name)
}

/// Default UI face (cached), sourced from the Registry with an embedded
/// 8x16 fallback.
pub fn default_face() -> FontFace {
    match DEFAULT_FACE_CACHE.load(Ordering::Relaxed) {
        1 => return FontFace::Small,
        2 => return FontFace::Normal,
        3 => return FontFace::Large,
        _ => {}
    }
    let face = registry_default_face().unwrap_or(FontFace::Normal);
    let tag = match face {
        FontFace::Small => 1,
        FontFace::Normal => 2,
        FontFace::Large => 3,
    };
    DEFAULT_FACE_CACHE.store(tag, Ordering::Relaxed);
    face
}

/// Face used by the scale-based text helpers: scale >= 2 selects the large
/// 16x32 face, while normal UI text uses the Registry default face.
pub fn face_for_scale(scale: i32) -> FontFace {
    if scale >= 2 {
        FontFace::Large
    } else {
        default_face()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psf2_embedded_fonts_parse() {
        for (face, w, h) in [
            (FontFace::Small, 8, 8),
            (FontFace::Normal, 8, 16),
            (FontFace::Large, 16, 32),
        ] {
            let f = font(face);
            assert_eq!(f.width(), w);
            assert_eq!(f.height(), h);
            assert_eq!(f.glyph_count(), 256);
            assert!(f.glyph(b'A' as u32).is_some());
        }
    }

    #[test]
    fn psf_parser_rejects_bad_data() {
        let bad: &'static [u8] = &[1, 2, 3, 4, 5];
        assert_eq!(Font::parse(bad).err(), Some(FontError::InvalidFormat));
    }
}
