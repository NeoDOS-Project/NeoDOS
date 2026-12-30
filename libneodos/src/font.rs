//! User-mode font API for `\Font\<name>` (PSF metrics + glyph bitmaps).

use crate::syscall::{self, ObInfoClass, ob_access};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontMetrics {
    pub height: u32,
    pub width: u32,
    pub ascent: u32,
    pub descent: u32,
    pub num_glyphs: u32,
    pub is_fixed_width: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontGlyphQuery {
    pub codepoint: u32,
    pub buf_size: u32,
    pub _pad: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontGlyphResult {
    pub width: u32,
    pub height: u32,
    pub row_stride: u32,
    pub data_size: u32,
}

pub struct Font {
    fd: u8,
}

impl Font {
    pub fn open(name: &str) -> Result<Self, i64> {
        let mut path = [0u8; 64];
        let prefix = b"\\Font\\";
        let nb = name.as_bytes();
        if prefix.len() + nb.len() >= path.len() {
            return Err(syscall::EINVAL);
        }
        path[..prefix.len()].copy_from_slice(prefix);
        path[prefix.len()..prefix.len() + nb.len()].copy_from_slice(nb);
        let s = core::str::from_utf8(&path[..prefix.len() + nb.len()]).map_err(|_| syscall::EINVAL)?;
        let fd = syscall::sys_ob_open(s, ob_access::READ)?;
        Ok(Font { fd })
    }

    pub fn fd(&self) -> u8 { self.fd }

    pub fn metrics(&self) -> Result<FontMetrics, i64> {
        let mut m = FontMetrics::default();
        let buf = unsafe {
            core::slice::from_raw_parts_mut(&mut m as *mut FontMetrics as *mut u8, core::mem::size_of::<FontMetrics>())
        };
        syscall::sys_ob_query_info(self.fd, ObInfoClass::FontMetrics, buf)?;
        Ok(m)
    }

    pub fn glyph(&self, codepoint: u32, out: &mut [u8]) -> Result<FontGlyphResult, i64> {
        if out.len() < 16 {
            return Err(syscall::EINVAL);
        }
        let q = FontGlyphQuery { codepoint, buf_size: out.len() as u32, _pad: [0; 8] };
        let qb = unsafe {
            core::slice::from_raw_parts(&q as *const FontGlyphQuery as *const u8, 16)
        };
        out[..16].copy_from_slice(qb);
        let n = syscall::sys_ob_query_info(self.fd, ObInfoClass::FontGlyph, out)?;
        if n < 16 { return Err(syscall::EINVAL); }
        let r = unsafe { core::ptr::read_unaligned(out.as_ptr() as *const FontGlyphResult) };
        if 16 + r.data_size as usize > n { return Err(syscall::EINVAL); }
        Ok(r)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        let _ = syscall::sys_close(self.fd);
    }
}

pub fn load_font(path: &str, name: &str, set_default: bool) -> Result<(), i64> {
    let dir = syscall::sys_ob_open("\\Font", ob_access::READ | ob_access::WRITE)?;
    let mut payload = [0u8; 256 + 64 + 4];
    let pb = path.as_bytes();
    let nb = name.as_bytes();
    if pb.len() >= 256 || nb.len() >= 64 {
        let _ = syscall::sys_close(dir);
        return Err(syscall::EINVAL);
    }
    payload[..pb.len()].copy_from_slice(pb);
    payload[256..256 + nb.len()].copy_from_slice(nb);
    payload[320..324].copy_from_slice(&(if set_default { 1u32 } else { 0u32 }).to_le_bytes());
    let r = syscall::sys_ob_set_info(dir, crate::syscall::ObSetInfoClass::FontLoad, &payload);
    let _ = syscall::sys_close(dir);
    r
}

pub fn set_default(name: &str) -> Result<(), i64> {
    let dir = syscall::sys_ob_open("\\Font", ob_access::READ | ob_access::WRITE)?;
    let mut payload = [0u8; 64];
    let nb = name.as_bytes();
    if nb.len() >= 64 {
        let _ = syscall::sys_close(dir);
        return Err(syscall::EINVAL);
    }
    payload[..nb.len()].copy_from_slice(nb);
    let r = syscall::sys_ob_set_info(dir, crate::syscall::ObSetInfoClass::FontSetDefault, &payload);
    let _ = syscall::sys_close(dir);
    r
}
