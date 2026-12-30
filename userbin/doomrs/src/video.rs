use alloc::vec;
use alloc::vec::Vec;
use libneodos::display::{blit_indexed8, Display, Surface};
use libneodos::keyboard::{self, KeyEvent};
use libneodos::mouse::{Mouse, MouseEvent};

use crate::math::Rng;
use crate::wad::Patch;

pub const SCREEN_WIDTH: usize = 320;
pub const SCREEN_HEIGHT: usize = 200;

#[derive(Clone, Debug)]
pub struct Framebuffer {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Framebuffer {
    pub fn new() -> Self {
        Self {
            width: SCREEN_WIDTH,
            height: SCREEN_HEIGHT,
            pixels: vec![0; SCREEN_WIDTH * SCREEN_HEIGHT],
        }
    }

    pub fn clear(&mut self, color: u8) {
        self.pixels.fill(color);
    }

    #[inline]
    pub fn set_pixel(&mut self, x: usize, y: usize, color: u8) {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x] = color;
        }
    }

    #[inline]
    pub fn pixel(&self, x: usize, y: usize) -> u8 {
        self.pixels[y * self.width + x]
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: u8) {
        let x_end = x.saturating_add(w).min(self.width);
        let y_end = y.saturating_add(h).min(self.height);
        for row in y..y_end {
            let base = row * self.width;
            self.pixels[base + x..base + x_end].fill(color);
        }
    }

    pub fn draw_line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, color: u8) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;

        loop {
            if x0 >= 0 && y0 >= 0 && (x0 as usize) < self.width && (y0 as usize) < self.height {
                self.pixels[y0 as usize * self.width + x0 as usize] = color;
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }

    pub fn draw_patch(&mut self, x: i32, y: i32, patch: &Patch) {
        self.draw_patch_impl(
            x - patch.left_offset as i32,
            y - patch.top_offset as i32,
            patch,
        );
    }

    pub fn draw_patch_direct(&mut self, x: i32, y: i32, patch: &Patch) {
        self.draw_patch_impl(x, y, patch);
    }

    fn draw_patch_impl(&mut self, origin_x: i32, origin_y: i32, patch: &Patch) {
        for (px, col) in patch.columns.iter().enumerate() {
            let sx = origin_x + px as i32;
            if sx < 0 || sx >= self.width as i32 {
                continue;
            }
            let sx_u = sx as usize;
            for post in col {
                let top = origin_y + post.top_delta as i32;
                for (row, &pixel) in post.pixels.iter().enumerate() {
                    let sy = top + row as i32;
                    if sy >= 0 && sy < self.height as i32 {
                        self.pixels[sy as usize * self.width + sx_u] = pixel;
                    }
                }
            }
        }
    }

    pub fn present_to_rgb(&self, palette: &[u32; 256], out: &mut [u32], scale: usize) {
        let scale = scale.max(1);
        let out_w = self.width * scale;
        if out.len() < out_w * self.height * scale {
            return;
        }
        if scale == 1 {
            for (dst, &idx) in out.iter_mut().zip(self.pixels.iter()) {
                *dst = palette[idx as usize];
            }
            return;
        }
        for y in 0..self.height {
            let src_row = &self.pixels[y * self.width..(y + 1) * self.width];
            for sy in 0..scale {
                let dst_row = &mut out[(y * scale + sy) * out_w..(y * scale + sy + 1) * out_w];
                for (x, &idx) in src_row.iter().enumerate() {
                    let rgb = palette[idx as usize];
                    dst_row[x * scale..(x + 1) * scale].fill(rgb);
                }
            }
        }
    }
}

/// Vertical column-melt transition matching DOOM's `f_wipe.c`.
pub struct ScreenWipe {
    start: Vec<u8>,
    end: Vec<u8>,
    col_y: [i32; SCREEN_WIDTH / 2],
    done: bool,
}

impl ScreenWipe {
    pub fn new(start: &[u8], end: &[u8], rng: &mut Rng) -> Self {
        let mut col_y = [0i32; SCREEN_WIDTH / 2];
        col_y[0] = -((rng.m_random() % 16) as i32);
        for i in 1..col_y.len() {
            let r = (rng.m_random() % 3) as i32 - 1;
            let next = (col_y[i - 1] + r).min(0);
            col_y[i] = if next == -16 { -15 } else { next };
        }
        Self {
            start: start.to_vec(),
            end: end.to_vec(),
            col_y,
            done: false,
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn tick(&mut self, fb: &mut Framebuffer) -> bool {
        if self.done {
            return true;
        }
        let mut all_done = true;
        let h = fb.height as i32;

        for (col_idx, cy) in self.col_y.iter_mut().enumerate() {
            let x = col_idx * 2;
            if *cy < 0 {
                *cy += 1;
                all_done = false;
            } else if *cy < h {
                let dy = if *cy < 16 { *cy + 1 } else { 8 }.min(h - *cy);
                let top = *cy as usize;
                let next_cy = (*cy + dy) as usize;

                for row in top..next_cy {
                    let off = row * SCREEN_WIDTH + x;
                    fb.pixels[off..off + 2].copy_from_slice(&self.end[off..off + 2]);
                }
                *cy = next_cy as i32;

                for row in next_cy..fb.height {
                    let dst_off = row * SCREEN_WIDTH + x;
                    let src_off = (row - next_cy) * SCREEN_WIDTH + x;
                    fb.pixels[dst_off..dst_off + 2]
                        .copy_from_slice(&self.start[src_off..src_off + 2]);
                }
                all_done = false;
            }
        }

        self.done = all_done;
        all_done
    }
}

#[derive(Default, Clone, Debug)]
pub struct InputState {
    pub forward: bool,
    pub backward: bool,
    pub turn_left: bool,
    pub turn_right: bool,
    pub strafe_left: bool,
    pub strafe_right: bool,
    pub run: bool,
    pub fire: bool,
    pub use_key: bool,
    pub strafe_mod: bool,
    pub mouse_turn: i32,

    pub escape_pressed: bool,
    pub enter_pressed: bool,
    pub space_pressed: bool,
    pub up_pressed: bool,
    pub down_pressed: bool,
    pub left_pressed: bool,
    pub right_pressed: bool,
    pub tab_pressed: bool,
    pub y_pressed: bool,
    pub n_pressed: bool,
    pub any_key_pressed: bool,
    pub weapon_pressed: Option<u8>,
    pub weapon_cycle: i8,
}

impl InputState {
    pub fn clear_edges(&mut self) {
        self.mouse_turn = 0;
        self.escape_pressed = false;
        self.enter_pressed = false;
        self.space_pressed = false;
        self.up_pressed = false;
        self.down_pressed = false;
        self.left_pressed = false;
        self.right_pressed = false;
        self.tab_pressed = false;
        self.y_pressed = false;
        self.n_pressed = false;
        self.any_key_pressed = false;
        self.weapon_pressed = None;
        self.weapon_cycle = 0;
    }
}

/// Mouse-look scale: angle units (65536 = full turn) per raw mouse count.
const MOUSE_TURN_PER_COUNT: f64 = 40.0;


pub struct DisplayWindow {
    display: Display,
    surface: Surface,
    mouse: Option<Mouse>,
    down_norm: [bool; 128],
    down_ext: [bool; 128],
    just_norm: [bool; 128],
    just_ext: [bool; 128],
    mouse_left: bool,
    mouse_right: bool,
    mouse_left_pressed: bool,
    mouse_right_pressed: bool,
    mouse_dx: i32,
    closed: bool,
    raw_enabled: bool,
}

impl DisplayWindow {
    pub fn open() -> Result<Self, i64> {
        let _ = libneodos::console::try_dismiss_boot_splash();
        let display = Display::open()?;
        let surface = display.map(SCREEN_WIDTH as u32, SCREEN_HEIGHT as u32)?;
        let mouse = Mouse::open().ok();
        let raw_enabled = keyboard::kbd_set_raw(true).is_ok();
        Ok(Self {
            display,
            surface,
            mouse,
            down_norm: [false; 128],
            down_ext: [false; 128],
            just_norm: [false; 128],
            just_ext: [false; 128],
            mouse_left: false,
            mouse_right: false,
            mouse_left_pressed: false,
            mouse_right_pressed: false,
            mouse_dx: 0,
            closed: false,
            raw_enabled,
        })
    }

    pub fn is_open(&self) -> bool {
        !self.closed
    }

    pub fn poll_input(&mut self, input: &mut InputState, in_gameplay: bool) {
        input.clear_edges();
        if self.raw_enabled {
            let mut evs = [KeyEvent::NONE; 32];
            loop {
                let n = match keyboard::kbd_poll_event(&mut evs) {
                    Ok(n) if n > 0 => n,
                    _ => break,
                };
                for ev in &evs[..n] {
                    let code = (ev.scancode & 0x7F) as usize;
                    if code >= 128 {
                        continue;
                    }
                    let ext = ev.is_extended();
                    let down = ev.is_pressed();
                    let arr_down = if ext { &mut self.down_ext } else { &mut self.down_norm };
                    let arr_just = if ext { &mut self.just_ext } else { &mut self.just_norm };
                    if down {
                        if !arr_down[code] {
                            arr_just[code] = true;
                        }
                        arr_down[code] = true;
                    } else {
                        arr_down[code] = false;
                    }
                }
                if n < evs.len() {
                    break;
                }
            }
        }
        if let Some(mouse) = &self.mouse {
            let mut evs = [MouseEvent::NONE; 32];
            loop {
                let n = match mouse.poll(&mut evs) {
                    Ok(n) if n > 0 => n,
                    _ => break,
                };
                for ev in &evs[..n] {
                    self.mouse_dx = self.mouse_dx.saturating_add(ev.dx);
                    let left = ev.left();
                    if left && !self.mouse_left {
                        self.mouse_left_pressed = true;
                    }
                    self.mouse_left = left;
                    let right = ev.right();
                    if right && !self.mouse_right {
                        self.mouse_right_pressed = true;
                    }
                    self.mouse_right = right;
                }
                if n < evs.len() {
                    break;
                }
            }
        }

        let norm = |c: u8| self.down_norm[c as usize];
        let ext = |c: u8| self.down_ext[c as usize];
        let just_n = |c: u8| self.just_norm[c as usize];
        let just_e = |c: u8| self.just_ext[c as usize];

        input.forward = norm(0x11) || ext(0x48);
        input.backward = norm(0x1F) || ext(0x50);
        input.strafe_left = norm(0x1E) || norm(0x33);
        input.strafe_right = norm(0x20) || norm(0x34);
        input.turn_left = ext(0x4B);
        input.turn_right = ext(0x4D);
        input.run = norm(0x2A) || norm(0x36);
        input.fire = self.mouse_left || norm(0x1D) || norm(0x21);
        input.use_key = self.mouse_right || norm(0x12) || norm(0x39);
        input.strafe_mod = norm(0x38);

        input.escape_pressed = just_n(0x01);
        input.enter_pressed = just_n(0x1C) || just_e(0x1C);
        input.space_pressed = just_n(0x39);
        input.up_pressed = just_e(0x48) || just_n(0x11);
        input.down_pressed = just_e(0x50) || just_n(0x1F);
        input.left_pressed = just_e(0x4B) || just_n(0x1E);
        input.right_pressed = just_e(0x4D) || just_n(0x20);
        input.tab_pressed = just_n(0x0F);
        input.y_pressed = just_n(0x15);
        input.n_pressed = just_n(0x31);
        let any_key = self.just_norm.iter().any(|&v| v)
            || self.just_ext.iter().any(|&v| v);
        input.any_key_pressed = any_key || (!in_gameplay && self.mouse_left_pressed);

        if just_n(0x10) {
            input.weapon_cycle = 1;
        }

        let weapon_keys = [
            (0x02u8, 1u8),
            (0x03, 2),
            (0x04, 3),
            (0x05, 4),
            (0x06, 5),
            (0x07, 6),
            (0x08, 7),
        ];
        for (code, num) in weapon_keys {
            if just_n(code) {
                input.weapon_pressed = Some(num);
                break;
            }
        }
        input.mouse_turn = if in_gameplay {
            -(self.mouse_dx.saturating_mul(MOUSE_TURN_PER_COUNT as i32))
        } else {
            0
        };

        self.just_norm = [false; 128];
        self.just_ext = [false; 128];
        self.mouse_left_pressed = false;
        self.mouse_right_pressed = false;
        self.mouse_dx = 0;
    }

    pub fn present(&mut self, fb: &Framebuffer, palette: &[u32; 256]) -> Result<(), i64> {
        let count = (self.surface.width as usize)
            .saturating_mul(self.surface.height as usize)
            .min(fb.pixels.len());
        let dst = unsafe {
            core::slice::from_raw_parts_mut(self.surface.base, count)
        };
        blit_indexed8(palette, &fb.pixels, dst, count);
        self.display.present(None)
    }
}

impl Drop for DisplayWindow {
    fn drop(&mut self) {
        let _ = self.display.free_buffer();
        if self.raw_enabled {
            let _ = keyboard::kbd_set_raw(false);
        }
    }
}
