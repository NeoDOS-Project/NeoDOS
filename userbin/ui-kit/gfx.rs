//! Minimal software drawing primitives for the NeoDOS desktop demo.

use crate::font;

fn isqrt(n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

pub fn lerp_color(a: u32, b: u32, t_num: i32, t_den: i32) -> u32 {
    let den = if t_den <= 0 { 1 } else { t_den };
    let t = ((t_num.max(0).min(den) as i64) * 256 / den as i64) as u32;
    let inv = 256 - t;
    let blend = |shift: u32| -> u32 {
        let ca = (a >> shift) & 0xFF;
        let cb = (b >> shift) & 0xFF;
        ((ca * inv + cb * t) >> 8) & 0xFF
    };
    (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub w: i32,
    pub h: i32,
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], w: u32, h: u32) -> Self {
        Canvas { pixels, w: w as i32, h: h as i32 }
    }

    #[inline]
    pub fn put(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            self.pixels[(y * self.w + x) as usize] = color & 0x00FF_FFFF;
        }
    }

    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, color: u32, alpha: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let idx = (y * self.w + x) as usize;
        let dst = self.pixels[idx];
        let inv = 256 - alpha.min(256);
        let a = alpha.min(256);
        let mix = |shift: u32| -> u32 {
            (((dst >> shift) & 0xFF) * inv + ((color >> shift) & 0xFF) * a) >> 8
        };
        self.pixels[idx] = ((mix(16) << 16) | (mix(8) << 8) | mix(0)) & 0x00FF_FFFF;
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let c = color & 0x00FF_FFFF;
        for yy in y0..y1 {
            let base = (yy * self.w) as usize;
            for xx in x0..x1 {
                self.pixels[base + xx as usize] = c;
            }
        }
    }

    pub fn fill_vgrad(&mut self, x: i32, y: i32, w: i32, h: i32, top: u32, bottom: u32) {
        if h <= 0 || w <= 0 {
            return;
        }
        for row in 0..h {
            let c = lerp_color(top, bottom, row, h - 1);
            self.fill(x, y + row, w, 1, c);
        }
    }

    pub fn fill_hgrad(&mut self, x: i32, y: i32, w: i32, h: i32, left: u32, right: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        for col in 0..w {
            let c = lerp_color(left, right, col, w - 1);
            self.fill(x + col, y, 1, h, c);
        }
    }

    fn row_inset(row: i32, h: i32, r: i32) -> i32 {
        if r <= 0 {
            return 0;
        }
        let dy = if row < r {
            r - row
        } else if row >= h - r {
            row - (h - r) + 1
        } else {
            0
        };
        if dy <= 0 {
            0
        } else if dy >= r {
            r
        } else {
            r - isqrt((r * r - dy * dy) as u32) as i32
        }
    }

    pub fn fill_rounded(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = r.min(w / 2).min(h / 2);
        for row in 0..h {
            let inset = Self::row_inset(row, h, r);
            self.fill(x + inset, y + row, w - inset * 2, 1, color);
        }
    }

    pub fn fill_rounded_grad(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        r: i32,
        top: u32,
        bottom: u32,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = r.min(w / 2).min(h / 2);
        for row in 0..h {
            let inset = Self::row_inset(row, h, r);
            let c = lerp_color(top, bottom, row, h - 1);
            self.fill(x + inset, y + row, w - inset * 2, 1, c);
        }
    }

    pub fn fill_rounded_blend(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        r: i32,
        color: u32,
        alpha: u32,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = r.min(w / 2).min(h / 2);
        for row in 0..h {
            let inset = Self::row_inset(row, h, r);
            let x0 = (x + inset).max(0);
            let x1 = (x + w - inset).min(self.w);
            for xx in x0..x1 {
                self.blend(xx, y + row, color, alpha);
            }
        }
    }

    pub fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, color: u32) {
        for dy in -r..=r {
            let dx = isqrt((r * r - dy * dy) as u32) as i32;
            self.fill(cx - dx, cy + dy, dx * 2 + 1, 1, color);
        }
    }

    pub fn fill_circle_blend(&mut self, cx: i32, cy: i32, r: i32, color: u32, alpha: u32) {
        if r <= 0 {
            return;
        }
        for dy in -r..=r {
            let dx = isqrt((r * r - dy * dy) as u32) as i32;
            let y = cy + dy;
            if y < 0 || y >= self.h {
                continue;
            }
            let x0 = (cx - dx).max(0);
            let x1 = (cx + dx).min(self.w - 1);
            for x in x0..=x1 {
                self.blend(x, y, color, alpha);
            }
        }
    }

    pub fn stroke_circle(&mut self, cx: i32, cy: i32, r: i32, thickness: i32, color: u32) {
        let inner = (r - thickness).max(0);
        for dy in -r..=r {
            let xo = isqrt((r * r - dy * dy) as u32) as i32;
            let xi = if dy.abs() <= inner {
                isqrt((inner * inner - dy * dy) as u32) as i32
            } else {
                -1
            };
            let y = cy + dy;
            if xi < 0 {
                self.fill(cx - xo, y, xo * 2 + 1, 1, color);
            } else {
                self.fill(cx - xo, y, xo - xi, 1, color);
                self.fill(cx + xi + 1, y, xo - xi, 1, color);
            }
        }
    }

    pub fn hline(&mut self, x: i32, y: i32, w: i32, color: u32) {
        self.fill(x, y, w, 1, color);
    }

    pub fn vline(&mut self, x: i32, y: i32, h: i32, color: u32) {
        self.fill(x, y, 1, h, color);
    }

    fn draw_glyph(&mut self, x: i32, y: i32, ch: u8, color: u32, scale: i32) {
        let face = font::face_for_scale(scale);
        self.draw_glyph_face(x, y, ch, color, face);
    }

    fn blit_glyph(&mut self, f: &font::Font, x: i32, y: i32, ch: u8, color: u32) {
        if ch < 32 {
            return;
        }
        let Some(glyph) = f.glyph(ch as u32) else { return };
        let w = f.width() as i32;
        let h = f.height() as i32;
        let stride = f.bytes_per_row();
        for row in 0..h {
            for col in 0..w {
                let byte = glyph[(row as usize) * stride + (col as usize) / 8];
                if byte & (0x80 >> ((col as usize) % 8)) != 0 {
                    self.put(x + col, y + row, color);
                }
            }
        }
    }

    pub fn draw_glyph_face(&mut self, x: i32, y: i32, ch: u8, color: u32, face: font::FontFace) {
        let f = font::font(face);
        self.blit_glyph(&f, x, y, ch, color);
    }

    pub fn draw_text_face(&mut self, x: i32, y: i32, text: &[u8], color: u32, face: font::FontFace, shadow: bool) {
        let f = font::font(face);
        let adv = f.width() as i32;
        if shadow {
            let mut sx = x + 1;
            for &ch in text {
                if ch != b' ' {
                    self.blit_glyph(&f, sx, y + 1, ch, 0x050914);
                }
                sx += adv;
            }
        }
        let mut cx = x;
        for &ch in text {
            if ch != b' ' {
                self.blit_glyph(&f, cx, y, ch, color);
            }
            cx += adv;
        }
    }

    pub fn draw_text(
        &mut self,
        x: i32,
        y: i32,
        text: &[u8],
        color: u32,
        scale: i32,
        shadow: bool,
    ) {
        let face = font::face_for_scale(scale);
        self.draw_text_face(x, y, text, color, face, shadow);
    }

    pub fn draw_text_centered(
        &mut self,
        cx: i32,
        y: i32,
        text: &[u8],
        color: u32,
        scale: i32,
        shadow: bool,
    ) {
        let face = font::face_for_scale(scale);
        let adv = font::font(face).width() as i32;
        let x = cx - (text.len() as i32 * adv) / 2;
        self.draw_text_face(x, y, text, color, face, shadow);
    }

    /// Draw a decoded 48x48 ARGB icon (`0xAARRGGBB`), nearest-neighbour
    /// scaled to `size` square at `(x, y)`.
    pub fn draw_argb_icon(&mut self, x: i32, y: i32, size: i32, pixels: &[u32]) {
        const SRC: i32 = 48;
        if size <= 0 || pixels.len() < (SRC * SRC) as usize {
            return;
        }
        for dy in 0..size {
            let sy = dy * SRC / size;
            for dx in 0..size {
                let sx = dx * SRC / size;
                let p = pixels[(sy * SRC + sx) as usize];
                let a = (p >> 24) & 0xFF;
                if a == 0 {
                    continue;
                }
                let rgb = p & 0x00FF_FFFF;
                if a == 255 {
                    self.put(x + dx, y + dy, rgb);
                } else {
                    self.blend(x + dx, y + dy, rgb, (a * 256 + 127) / 255);
                }
            }
        }
    }

    pub fn draw_icon(&mut self, x: i32, y: i32, s: i32, kind: u8) {
        match kind {
            0 => {
                // CRT monitor / My Computer
                let mx = x + s * 10 / 100;
                let my = y + s * 14 / 100;
                let mw = s * 80 / 100;
                let mh = s * 54 / 100;
                self.fill_rounded(mx, my, mw, mh, 3, 0x808080);
                self.fill_rounded(mx + 2, my + 2, mw - 4, mh - 4, 2, 0xC0C0C0);
                let sx = mx + 5;
                let sy = my + 5;
                let sw = (mw - 10).max(2);
                let sh = (mh - 12).max(2);
                self.fill(sx, sy, sw, sh, 0x008080);
                self.fill(sx + 2, sy + 2, (sw / 4).max(1), 2, 0x40C0C0);
                self.fill(x + s / 2 - s / 8, my + mh, s / 4, s / 10, 0x808080);
                self.fill_rounded(x + s / 4, my + mh + s * 9 / 100, s / 2, s / 10, 2, 0xC0C0C0);
                self.hline(x + s / 4, my + mh + s * 9 / 100, s / 2, 0xFFFFFF);
            }
            1 => {
                // Yellow folder
                self.fill_rounded(x + s * 12 / 100, y + s * 22 / 100, s * 38 / 100, s * 16 / 100, 2, 0xC08000);
                self.fill_rounded(x + s * 10 / 100, y + s * 28 / 100, s * 80 / 100, s * 48 / 100, 2, 0x806000);
                self.fill_rounded_grad(
                    x + s * 12 / 100,
                    y + s * 31 / 100,
                    s * 76 / 100,
                    s * 42 / 100,
                    1,
                    0xFFE066,
                    0xE6A800,
                );
                self.hline(x + s * 16 / 100, y + s * 31 / 100, s * 68 / 100, 0xFFF3A8);
            }
            2 => {
                // MS-DOS / terminal window
                self.fill_rounded(x + s * 10 / 100, y + s * 16 / 100, s * 80 / 100, s * 68 / 100, 2, 0x808080);
                self.fill(x + s * 12 / 100 + 1, y + s * 16 / 100 + 3, s * 76 / 100 - 2, s * 68 / 100 - 6, 0x000000);
                if s >= 36 {
                    let gx = x + (s - 24) / 2;
                    let gy = y + (s - 16) / 2;
                    self.draw_text(gx, gy, b"C:_", 0xC0C0C0, 1, false);
                } else {
                    self.fill(x + s / 4, y + s / 2, s / 3, 2, 0xC0C0C0);
                }
            }
            3 => {
                // Paint palette
                let cx = x + s / 2;
                let cy = y + s / 2;
                self.fill_circle(cx, cy, s * 31 / 100, 0x804000);
                self.fill_circle(cx - 1, cy - 1, s * 28 / 100, 0xF0D0A0);
                let dot = (s / 13).max(2);
                self.fill_circle(cx - s / 7, cy - s / 9, dot, 0xFF0000);
                self.fill_circle(cx, cy - s / 6, dot, 0x00A000);
                self.fill_circle(cx + s / 7, cy - s / 9, dot, 0x0000C0);
                self.fill_circle(cx - s / 10, cy + s / 8, dot, 0xE0C000);
                self.fill_circle(cx + s / 8, cy + s / 7, dot, 0xFFFFFF);
            }
            4 => {
                // Recycle Bin
                let bx = x + s * 20 / 100;
                let bw = s * 60 / 100;
                self.fill_rounded(bx, y + s * 18 / 100, bw, s * 11 / 100, 2, 0x808080);
                self.fill_rounded(bx + 2, y + s * 20 / 100, bw - 4, s * 8 / 100, 1, 0xC0C0C0);
                self.fill_rounded(x + s * 23 / 100, y + s * 31 / 100, s * 54 / 100, s * 51 / 100, 2, 0x808080);
                self.fill_rounded_grad(
                    x + s * 25 / 100,
                    y + s * 33 / 100,
                    s * 50 / 100,
                    s * 47 / 100,
                    1,
                    0xFFFFFF,
                    0xB0B0B0,
                );
                let slit = (s / 18).max(1);
                self.fill(x + s * 37 / 100, y + s * 39 / 100, slit, s * 34 / 100, 0x808080);
                self.fill(x + s * 51 / 100, y + s * 39 / 100, slit, s * 34 / 100, 0x808080);
                self.fill(x + s * 62 / 100, y + s * 39 / 100, slit, s * 34 / 100, 0x808080);
                if s >= 36 {
                    self.draw_text(x + s / 2 - 4, y + s * 42 / 100, b"R", 0x000080, 1, false);
                }
            }
            5 => {
                // Hard disk drive
                self.fill_rounded(x + s * 8 / 100, y + s * 32 / 100, s * 84 / 100, s * 30 / 100, 3, 0x808080);
                self.fill_rounded_grad(
                    x + s * 10 / 100,
                    y + s * 34 / 100,
                    s * 80 / 100,
                    s * 26 / 100,
                    2,
                    0xE0E0E0,
                    0xA0A0A0,
                );
                self.hline(x + s * 14 / 100, y + s * 46 / 100, s * 60 / 100, 0x404040);
                self.fill_circle(x + s * 80 / 100, y + s * 47 / 100, (s / 18).max(1), 0x00C000);
            }
            _ => {
                // NeoTop monitor with green bars
                self.fill_rounded(x + s * 10 / 100, y + s * 14 / 100, s * 80 / 100, s * 54 / 100, 3, 0x808080);
                self.fill_rounded(x + s * 12 / 100, y + s * 18 / 100, s * 76 / 100, s * 46 / 100, 2, 0x000080);
                let bar_w = (s / 10).max(2);
                let base_y = y + s * 60 / 100;
                let heights = [s * 12 / 100, s * 24 / 100, s * 18 / 100, s * 30 / 100];
                for (i, hh) in heights.iter().enumerate() {
                    let bx = x + s * (20 + i as i32 * 15) / 100;
                    self.fill(bx, base_y - hh, bar_w, *hh, if i == 3 { 0x00FF00 } else { 0x00C0C0 });
                }
                self.fill(x + s / 2 - s / 8, y + s * 68 / 100, s / 4, s / 10, 0x808080);
                self.fill_rounded(x + s / 4, y + s * 76 / 100, s / 2, s / 10, 2, 0xC0C0C0);
            }
        }
    }
}
