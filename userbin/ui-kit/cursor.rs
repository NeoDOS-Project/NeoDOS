//! Software mouse pointer: saves/restores the background under the cursor and
//! repaints only the affected damage rectangle.

use crate::gfx::Canvas;

pub const CURSOR_W: i32 = 14;
pub const CURSOR_H: i32 = 22;

/// Classic arrow cursor. `X` = outline, `W` = fill, `.` = transparent.
/// The extra row/column in CURSOR_W/H is reserved for the drop shadow.
const SPRITE: [&[u8]; 21] = [
    b"X............",
    b"XX...........",
    b"XWX..........",
    b"XWWX.........",
    b"XWWWX........",
    b"XWWWWX.......",
    b"XWWWWWX......",
    b"XWWWWWWX.....",
    b"XWWWWWWWX....",
    b"XWWWWWWWWX...",
    b"XWWWWWWWWWX..",
    b"XWWWWWWWWWWX.",
    b"XWWWWWWWWWWWX",
    b"XWWWWWWXXXXXX",
    b"XWWWWXWWX....",
    b"XWWWX.XWWX...",
    b"XWWX...XWWX..",
    b"XWX.....XWWX.",
    b"XX.......XWWX",
    b"..........XWX",
    b"...........XX",
];

pub struct Cursor {
    pub x: i32,
    pub y: i32,
    pub buttons: u32,
    acc_x: i32,
    acc_y: i32,
    backing: [u32; (CURSOR_W * CURSOR_H) as usize],
}

impl Cursor {
    pub fn spawn(canvas: &mut Canvas, x: i32, y: i32) -> Self {
        let x = x.clamp(0, (canvas.w - CURSOR_W).max(0));
        let y = y.clamp(0, (canvas.h - CURSOR_H).max(0));
        let mut cursor = Cursor {
            x,
            y,
            buttons: 0,
            acc_x: 0,
            acc_y: 0,
            backing: [0; (CURSOR_W * CURSOR_H) as usize],
        };
        cursor.save_background(canvas);
        cursor.draw(canvas);
        cursor
    }

    /// Re-save the background and repaint after the scene beneath the cursor
    /// was redrawn (for example after changing the selected desktop icon).
    pub fn redraw_after_background_change(&mut self, canvas: &mut Canvas) {
        self.save_background(canvas);
        self.draw(canvas);
    }

    fn save_background(&mut self, canvas: &mut Canvas) {
        for row in 0..CURSOR_H {
            let py = self.y + row;
            for col in 0..CURSOR_W {
                let px = self.x + col;
                let idx = (row * CURSOR_W + col) as usize;
                self.backing[idx] = if px >= 0 && py >= 0 && px < canvas.w && py < canvas.h {
                    canvas.pixels[(py * canvas.w + px) as usize]
                } else {
                    0
                };
            }
        }
    }

    fn restore_background(&self, canvas: &mut Canvas) {
        for row in 0..CURSOR_H {
            let py = self.y + row;
            for col in 0..CURSOR_W {
                let px = self.x + col;
                if px >= 0 && py >= 0 && px < canvas.w && py < canvas.h {
                    let idx = (row * CURSOR_W + col) as usize;
                    canvas.put(px, py, self.backing[idx]);
                }
            }
        }
    }

    fn draw(&self, canvas: &mut Canvas) {
        let fill = if self.buttons & 1 != 0 { 0xFDE68A } else { 0xFFFFFF };
        // Soft drop shadow first, then the crisp arrow over it.
        for (row, line) in SPRITE.iter().enumerate() {
            for (col, &pixel) in line.iter().enumerate() {
                if pixel == b'.' {
                    continue;
                }
                canvas.blend(
                    self.x + col as i32 + 1,
                    self.y + row as i32 + 1,
                    0x000000,
                    118,
                );
            }
        }
        for (row, line) in SPRITE.iter().enumerate() {
            for (col, &pixel) in line.iter().enumerate() {
                let color = match pixel {
                    b'X' => 0x050A14,
                    b'W' => fill,
                    _ => continue,
                };
                canvas.put(self.x + col as i32, self.y + row as i32, color);
            }
        }
    }

    fn scale_axis(v: i32, acc: &mut i32) -> i32 {
        if v == 0 {
            return 0;
        }
        let a = v.unsigned_abs() as i32;
        let gain = if a <= 4 {
            4
        } else if a <= 8 {
            5
        } else if a <= 14 {
            6
        } else {
            8
        };
        let scaled = v.saturating_mul(gain).saturating_add(*acc);
        let out = scaled / 4;
        *acc = scaled - out * 4;
        out
    }

    /// Apply coalesced relative motion and button state. One restore/repaint
    /// is performed per frame. Returns the changed surface rectangle.
    pub fn apply_delta(
        &mut self,
        canvas: &mut Canvas,
        dx: i32,
        dy: i32,
        buttons: u32,
    ) -> Option<(i32, i32, i32, i32)> {
        let old_x = self.x;
        let old_y = self.y;
        let old_buttons = self.buttons;
        let sdx = Self::scale_axis(dx, &mut self.acc_x);
        let sdy = Self::scale_axis(dy, &mut self.acc_y);
        let nx = self.x.saturating_add(sdx).clamp(0, (canvas.w - CURSOR_W).max(0));
        let ny = self.y.saturating_add(sdy).clamp(0, (canvas.h - CURSOR_H).max(0));
        if nx == old_x && ny == old_y && buttons == old_buttons {
            return None;
        }

        self.restore_background(canvas);
        self.x = nx;
        self.y = ny;
        self.buttons = buttons;
        self.save_background(canvas);
        self.draw(canvas);

        let min_x = old_x.min(nx);
        let min_y = old_y.min(ny);
        let max_x = (old_x + CURSOR_W).max(nx + CURSOR_W);
        let max_y = (old_y + CURSOR_H).max(ny + CURSOR_H);
        Some((min_x, min_y, max_x - min_x, max_y - min_y))
    }
}
