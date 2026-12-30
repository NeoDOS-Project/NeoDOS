//! Software present: scale/convert a display surface into the GOP framebuffer.

use super::{DamageRect, DisplayError, Surface};
use crate::graphics::{FB_FORMAT_RGB, FramebufferInfo, Renderer};

fn damage_rect(
    fb: &FramebufferInfo,
    rect: Option<DamageRect>,
) -> Result<(i32, i32, u32, u32), DisplayError> {
    let fb_w = fb.width as i32;
    let fb_h = fb.height as i32;
    match rect {
        None => Ok((0, 0, fb.width as u32, fb.height as u32)),
        Some(r) => {
            if r.x < 0 || r.y < 0 || r.width == 0 || r.height == 0 {
                return Err(DisplayError::InvalidParam);
            }
            let x2 = r.x as i64 + r.width as i64;
            let y2 = r.y as i64 + r.height as i64;
            if x2 > fb_w as i64 || y2 > fb_h as i64 {
                return Err(DisplayError::InvalidParam);
            }
            Ok((r.x, r.y, r.width, r.height))
        }
    }
}

/// Blit a caller-supplied pixel source into a framebuffer using nearest
/// neighbour scaling and XRGB8888 -> FB format conversion. Used by tests with
/// a host buffer and by `present_surface` with physical surface pages.
pub(super) fn blit_pixels<P: Fn(u32, u32) -> u32>(
    fb: &FramebufferInfo,
    sw: u32,
    sh: u32,
    pixel: P,
    rect: Option<DamageRect>,
) -> Result<(), DisplayError> {
    if !fb.is_valid() || sw == 0 || sh == 0 {
        return Err(DisplayError::NoDev);
    }
    let (rx, ry, rw, rh) = damage_rect(fb, rect)?;
    let fb_w = fb.width as u64;
    let fb_h = fb.height as u64;
    let sw_u = sw as u64;
    let sh_u = sh as u64;
    let step_x = (sw_u << 32) / fb_w;
    let out_ptr = fb.base_address as *mut u32;
    let swap = fb.format == FB_FORMAT_RGB;

    for dy in 0..rh {
        let dst_y = ry as u32 + dy;
        // floor(dst_y * sh / fb_h), computed once per scanline.
        let src_y = ((dst_y as u64 * sh_u) / fb_h).min(sh_u - 1) as u32;
        let mut acc_x = ((rx as u64 * sw_u) << 32) / fb_w;
        let row_base = src_y * sw;
        for dx in 0..rw {
            let src_x = ((acc_x >> 32) as u32).min(sw - 1);
            acc_x = acc_x.saturating_add(step_x);
            let c = pixel(row_base.wrapping_add(src_x), src_y);
            let packed = if swap {
                (c & 0xFF00_0000)
                    | ((c & 0x0000_00FF) << 16)
                    | (c & 0x0000_FF00)
                    | ((c >> 16) & 0x0000_00FF)
            } else {
                c
            };
            let dst_x = rx as u32 + dx;
            let idx = (dst_y as usize) * fb.stride + dst_x as usize;
            unsafe {
                core::ptr::write_volatile(out_ptr.add(idx), packed);
            }
        }
    }
    Ok(())
}

pub(super) fn present_surface(
    surface: &Surface,
    renderer: &Renderer,
    rect: Option<DamageRect>,
) -> Result<(), DisplayError> {
    let pages = &surface.pages;
    let sw = surface.width;
    let pixel = |flat: u32, _row: u32| -> u32 {
        let byte_off = (flat as usize) * 4;
        let page = byte_off >> 12;
        let off = byte_off & 0xFFF;
        let phys = pages[page];
        unsafe { core::ptr::read_volatile((phys + off as u64) as *const u32) }
    };
    blit_pixels(&renderer.fb, sw, surface.height, pixel, rect)
}
