//! Shared classic Win95 3D bevel widgets.

use crate::gfx::Canvas;

pub fn bevel_raised(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
    c.fill(x, y, w, h, 0xC0C0C0);
    c.hline(x, y, w - 1, 0xFFFFFF);
    c.vline(x, y, h - 1, 0xFFFFFF);
    c.hline(x, y + h - 1, w, 0x404040);
    c.vline(x + w - 1, y, h, 0x404040);
    c.hline(x + 1, y + 1, w - 2, 0xDFDFDF);
    c.vline(x + 1, y + 1, h - 2, 0xDFDFDF);
    c.hline(x + 1, y + h - 2, w - 2, 0x808080);
    c.vline(x + w - 2, y + 1, h - 2, 0x808080);
}

pub fn bevel_sunken(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
    c.fill(x, y, w, h, 0xC0C0C0);
    c.hline(x, y, w, 0x404040);
    c.vline(x, y, h, 0x404040);
    c.hline(x, y + h - 1, w, 0xFFFFFF);
    c.vline(x + w - 1, y, h, 0xFFFFFF);
    c.hline(x + 1, y + 1, w - 2, 0x808080);
    c.vline(x + 1, y + 1, h - 2, 0x808080);
    c.hline(x + 1, y + h - 2, w - 2, 0xDFDFDF);
    c.vline(x + w - 2, y + 1, h - 2, 0xDFDFDF);
}

pub fn dotted_border(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, color: u32) {
    let mut i = 0;
    while i < w {
        c.put(x + i, y, color);
        c.put(x + i, y + h - 1, color);
        i += 2;
    }
    let mut j = 0;
    while j < h {
        c.put(x, y + j, color);
        c.put(x + w - 1, y + j, color);
        j += 2;
    }
}

pub fn caption_button(c: &mut Canvas, x: i32, y: i32, symbol: u8) {
    let w = 18;
    let h = 16;
    bevel_raised(c, x, y, w, h);
    match symbol {
        0 => c.fill(x + 5, y + 10, 8, 2, 0x000000),
        1 => {
            c.fill(x + 5, y + 4, 8, 1, 0x000000);
            c.fill(x + 5, y + 11, 8, 1, 0x000000);
            c.fill(x + 5, y + 4, 1, 8, 0x000000);
            c.fill(x + 12, y + 4, 1, 8, 0x000000);
            c.fill(x + 6, y + 5, 6, 1, 0x000000);
        }
        3 => {
            // restore: two overlapping windows
            c.fill(x + 4, y + 5, 7, 1, 0x000000);
            c.fill(x + 4, y + 5, 1, 6, 0x000000);
            c.fill(x + 10, y + 5, 1, 6, 0x000000);
            c.fill(x + 4, y + 10, 7, 1, 0x000000);
            c.fill(x + 7, y + 8, 7, 1, 0x000000);
            c.fill(x + 7, y + 8, 1, 6, 0x000000);
            c.fill(x + 13, y + 8, 1, 6, 0x000000);
            c.fill(x + 7, y + 13, 7, 1, 0x000000);
        }
        _ => {
            for i in 0..8 {
                c.fill(x + 5 + i, y + 4 + i, 2, 1, 0x000000);
                c.fill(x + 5 + i, y + 11 - i, 2, 1, 0x000000);
            }
        }
    }
}
