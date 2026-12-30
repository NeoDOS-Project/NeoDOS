//! Shared damage-rectangle presentation for fixed 1024x768 GUI surfaces.

use libneodos::display::{Display, DisplayInfo};

pub const SCREEN_W: i32 = 1024;
pub const SCREEN_H: i32 = 768;

/// Present a surface damage rectangle, converting it to framebuffer pixels.
pub fn present_damage(
    display: &Display,
    info: &DisplayInfo,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let sw = SCREEN_W as i64;
    let sh = SCREEN_H as i64;
    let fb_w = info.fb_width as i64;
    let fb_h = info.fb_height as i64;
    if w <= 0 || h <= 0 {
        return;
    }
    if fb_w <= 0 || fb_h <= 0 {
        let _ = display.present(None);
        return;
    }
    let x0 = ((x.max(0) as i64 * fb_w) / sw).clamp(0, fb_w);
    let y0 = ((y.max(0) as i64 * fb_h) / sh).clamp(0, fb_h);
    let x1 = ((((x + w).min(SCREEN_W)) as i64 * fb_w + sw - 1) / sw).min(fb_w);
    let y1 = ((((y + h).min(SCREEN_H)) as i64 * fb_h + sh - 1) / sh).min(fb_h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let _ = display.present(Some((
        x0 as i32,
        y0 as i32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    )));
}
