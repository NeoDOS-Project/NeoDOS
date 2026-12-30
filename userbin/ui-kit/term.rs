//! Minimal ANSI/VT terminal grid used by the desktop NeoShell window.

use crate::font::FontFace;
use crate::gfx::Canvas;

pub const COLS: usize = 80;
pub const ROWS: usize = 24;
pub const CELL_W: i32 = 8;
pub const CELL_H: i32 = 16;
pub const CLIENT_W: i32 = COLS as i32 * CELL_W;
pub const CLIENT_H: i32 = ROWS as i32 * CELL_H;

const DEFAULT_FG: u32 = 0x00C0C0C0;
const DEFAULT_BG: u32 = 0x00000000;

/// VGA/xterm 16-color palette.
const ANSI: [u32; 16] = [
    0x000000, 0x0000A8, 0x00A800, 0x00A8A8,
    0xA80000, 0xA800A8, 0xA8A800, 0xA8A8A8,
    0x545454, 0x5454FC, 0x54FC54, 0x54FCFC,
    0xFC5454, 0xFC54FC, 0xFCFC54, 0xFCFCFC,
];

#[derive(Clone, Copy)]
struct Cell {
    ch: u8,
    fg: u32,
    bg: u32,
}

const EMPTY_CELL: Cell = Cell { ch: b' ', fg: DEFAULT_FG, bg: DEFAULT_BG };

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Normal,
    Esc,
    Csi,
}

pub struct Terminal {
    cells: [Cell; COLS * ROWS],
    row: usize,
    col: usize,
    fg: u32,
    bg: u32,
    bold: bool,
    reverse: bool,
    state: ParseState,
    csi_params: [u16; 8],
    csi_count: usize,
    csi_ignore: bool,
    utf8_buf: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
}

impl Terminal {
    pub const fn new() -> Self {
        Self {
            cells: [EMPTY_CELL; COLS * ROWS],
            row: 0,
            col: 0,
            fg: DEFAULT_FG,
            bg: DEFAULT_BG,
            bold: false,
            reverse: false,
            state: ParseState::Normal,
            csi_params: [0; 8],
            csi_count: 0,
            csi_ignore: false,
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
        }
    }

    pub fn reset(&mut self) {
        self.cells = [EMPTY_CELL; COLS * ROWS];
        self.row = 0;
        self.col = 0;
        self.fg = DEFAULT_FG;
        self.bg = DEFAULT_BG;
        self.bold = false;
        self.reverse = false;
        self.state = ParseState::Normal;
        self.csi_count = 0;
        self.csi_ignore = false;
        self.utf8_len = 0;
        self.utf8_need = 0;
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.feed_byte(b);
        }
    }

    fn feed_byte(&mut self, b: u8) {
        match self.state {
            ParseState::Normal => self.feed_normal(b),
            ParseState::Esc => self.feed_esc(b),
            ParseState::Csi => self.feed_csi(b),
        }
    }

    fn feed_normal(&mut self, b: u8) {
        if self.utf8_need > 0 {
            if b & 0xC0 == 0x80 && self.utf8_len < self.utf8_buf.len() {
                self.utf8_buf[self.utf8_len] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_need {
                    let cp = decode_utf8(&self.utf8_buf[..self.utf8_len]);
                    self.utf8_len = 0;
                    self.utf8_need = 0;
                    self.put_char(if cp <= 0xFF { cp as u8 } else { b'?' });
                }
                return;
            }
            self.utf8_len = 0;
            self.utf8_need = 0;
            self.put_char(b'?');
        }
        match b {
            0x1b => self.state = ParseState::Esc,
            b'\r' => self.col = 0,
            b'\n' => self.line_feed(),
            0x08 => {
                if self.col > 0 {
                    self.col -= 1;
                }
            }
            b'\t' => self.tab(),
            0x00..=0x1f | 0x7f => {}
            0x20..=0x7e => self.put_char(b),
            _ => {
                let need = if b & 0xE0 == 0xC0 {
                    2
                } else if b & 0xF0 == 0xE0 {
                    3
                } else if b & 0xF8 == 0xF0 {
                    4
                } else {
                    0
                };
                if need == 0 {
                    self.put_char(b'?');
                } else {
                    self.utf8_buf[0] = b;
                    self.utf8_len = 1;
                    self.utf8_need = need;
                }
            }
        }
    }

    fn feed_esc(&mut self, b: u8) {
        match b {
            b'[' => {
                self.state = ParseState::Csi;
                self.csi_params = [0; 8];
                self.csi_count = 0;
                self.csi_ignore = false;
            }
            b'c' => self.reset(),
            b'(' | b')' | b'*' | b'+' => {}
            _ => self.state = ParseState::Normal,
        }
    }

    fn feed_csi(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                if self.csi_count == 0 {
                    self.csi_count = 1;
                    self.csi_params[0] = 0;
                }
                let idx = self.csi_count - 1;
                if idx < self.csi_params.len() {
                    let v = self.csi_params[idx] as u32 * 10 + (b - b'0') as u32;
                    self.csi_params[idx] = v.min(65535) as u16;
                }
            }
            b';' => {
                if self.csi_count == 0 {
                    self.csi_count = 1;
                    self.csi_params[0] = 0;
                }
                if self.csi_count < self.csi_params.len() {
                    self.csi_params[self.csi_count] = 0;
                    self.csi_count += 1;
                }
            }
            b'?' | b'>' | b'<' | b'=' | b'!' => self.csi_ignore = true,
            0x20..=0x2f => {}
            0x40..=0x7e => {
                if !self.csi_ignore {
                    self.handle_csi(b);
                }
                self.state = ParseState::Normal;
            }
            _ => self.state = ParseState::Normal,
        }
    }

    fn param(&self, i: usize, default: usize) -> usize {
        if i < self.csi_count {
            self.csi_params[i] as usize
        } else {
            default
        }
    }

    fn param_nz(&self, i: usize) -> usize {
        self.param(i, 1).max(1)
    }

    fn handle_csi(&mut self, final_byte: u8) {
        match final_byte {
            b'A' => self.row = self.row.saturating_sub(self.param_nz(0)),
            b'B' => self.row = (self.row + self.param_nz(0)).min(ROWS - 1),
            b'C' => self.col = (self.col + self.param_nz(0)).min(COLS - 1),
            b'D' => self.col = self.col.saturating_sub(self.param_nz(0)),
            b'E' => {
                self.row = (self.row + self.param_nz(0)).min(ROWS - 1);
                self.col = 0;
            }
            b'F' => {
                self.row = self.row.saturating_sub(self.param_nz(0));
                self.col = 0;
            }
            b'G' => self.col = (self.param_nz(0) - 1).min(COLS - 1),
            b'H' | b'f' => {
                self.row = (self.param_nz(0) - 1).min(ROWS - 1);
                self.col = (self.param_nz(1) - 1).min(COLS - 1);
            }
            b'J' => match self.param(0, 0) {
                0 => {
                    let start = self.row * COLS + self.col;
                    for cell in &mut self.cells[start..] {
                        *cell = EMPTY_CELL;
                    }
                }
                1 => {
                    let end = (self.row * COLS + self.col).min(COLS * ROWS - 1);
                    for cell in &mut self.cells[..=end] {
                        *cell = EMPTY_CELL;
                    }
                }
                _ => self.cells = [EMPTY_CELL; COLS * ROWS],
            },
            b'K' => {
                let base = self.row * COLS;
                match self.param(0, 0) {
                    0 => {
                        for cell in &mut self.cells[base + self.col..base + COLS] {
                            *cell = EMPTY_CELL;
                        }
                    }
                    1 => {
                        for cell in &mut self.cells[base..=base + self.col] {
                            *cell = EMPTY_CELL;
                        }
                    }
                    _ => {
                        for cell in &mut self.cells[base..base + COLS] {
                            *cell = EMPTY_CELL;
                        }
                    }
                }
            }
            b'm' => self.handle_sgr(),
            _ => {}
        }
    }

    fn handle_sgr(&mut self) {
        if self.csi_count == 0 {
            self.fg = DEFAULT_FG;
            self.bg = DEFAULT_BG;
            self.bold = false;
            self.reverse = false;
            return;
        }
        let mut i = 0usize;
        while i < self.csi_count {
            let p = self.csi_params[i] as usize;
            match p {
                0 => {
                    self.fg = DEFAULT_FG;
                    self.bg = DEFAULT_BG;
                    self.bold = false;
                    self.reverse = false;
                }
                1 => self.bold = true,
                22 => self.bold = false,
                7 => self.reverse = true,
                27 => self.reverse = false,
                30..=37 => {
                    let idx = (p - 30) + if self.bold { 8 } else { 0 };
                    self.fg = ANSI[idx.min(15)];
                }
                39 => self.fg = DEFAULT_FG,
                40..=47 => self.bg = ANSI[(p - 40).min(15)],
                49 => self.bg = DEFAULT_BG,
                90..=97 => self.fg = ANSI[8 + (p - 90).min(7)],
                100..=107 => self.bg = ANSI[8 + (p - 100).min(7)],
                38 | 48 => {
                    let is_fg = p == 38;
                    let mode = if i + 1 < self.csi_count { self.csi_params[i + 1] as usize } else { 0 };
                    if mode == 5 && i + 2 < self.csi_count {
                        let color = color_256(self.csi_params[i + 2] as usize);
                        if is_fg { self.fg = color; } else { self.bg = color; }
                        i += 2;
                    } else if mode == 2 && i + 4 < self.csi_count {
                        let r = self.csi_params[i + 2] as u32 & 0xFF;
                        let g = self.csi_params[i + 3] as u32 & 0xFF;
                        let b = self.csi_params[i + 4] as u32 & 0xFF;
                        let color = (r << 16) | (g << 8) | b;
                        if is_fg { self.fg = color; } else { self.bg = color; }
                        i += 4;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn put_char(&mut self, ch: u8) {
        let (fg, bg) = if self.reverse {
            (self.bg, self.fg)
        } else {
            (self.fg, self.bg)
        };
        self.cells[self.row * COLS + self.col] = Cell { ch, fg, bg };
        self.col += 1;
        if self.col >= COLS {
            self.col = 0;
            self.line_feed();
        }
    }

    fn line_feed(&mut self) {
        self.row += 1;
        if self.row >= ROWS {
            self.scroll_up();
            self.row = ROWS - 1;
        }
    }

    fn scroll_up(&mut self) {
        for i in 0..(ROWS - 1) * COLS {
            self.cells[i] = self.cells[i + COLS];
        }
        let base = (ROWS - 1) * COLS;
        for cell in &mut self.cells[base..base + COLS] {
            *cell = EMPTY_CELL;
        }
    }

    fn tab(&mut self) {
        loop {
            self.col += 1;
            if self.col >= COLS {
                self.col = 0;
                self.line_feed();
            }
            if self.col % 8 == 0 {
                break;
            }
        }
    }

    /// Render the fixed grid into `(x, y)`, clipped to the client rectangle.
    pub fn render(&self, c: &mut Canvas, x: i32, y: i32, w: i32, h: i32) {
        c.fill(x, y, w, h, DEFAULT_BG);
        let face = FontFace::Normal;
        for row in 0..ROWS {
            let py = y + row as i32 * CELL_H;
            if py + CELL_H > y + h {
                break;
            }
            for col in 0..COLS {
                let px = x + col as i32 * CELL_W;
                if px + CELL_W > x + w {
                    break;
                }
                let cell = self.cells[row * COLS + col];
                if cell.bg != DEFAULT_BG {
                    c.fill(px, py, CELL_W, CELL_H, cell.bg);
                }
                if cell.ch > b' ' {
                    c.draw_glyph_face(px, py, cell.ch, cell.fg, face);
                }
            }
        }
    }
}

fn decode_utf8(bytes: &[u8]) -> u32 {
    match bytes.len() {
        2 => ((bytes[0] as u32 & 0x1F) << 6) | (bytes[1] as u32 & 0x3F),
        3 => {
            ((bytes[0] as u32 & 0x0F) << 12)
                | ((bytes[1] as u32 & 0x3F) << 6)
                | (bytes[2] as u32 & 0x3F)
        }
        4 => {
            ((bytes[0] as u32 & 0x07) << 18)
                | ((bytes[1] as u32 & 0x3F) << 12)
                | ((bytes[2] as u32 & 0x3F) << 6)
                | (bytes[3] as u32 & 0x3F)
        }
        _ => 0xFFFD,
    }
}

fn color_256(n: usize) -> u32 {
    if n < 16 {
        return ANSI[n];
    }
    if n < 232 {
        let i = n - 16;
        let levels = [0x00u32, 0x5F, 0x87, 0xAF, 0xD7, 0xFF];
        let r = levels[(i / 36) % 6];
        let g = levels[(i / 6) % 6];
        let b = levels[i % 6];
        (r << 16) | (g << 8) | b
    } else {
        let gray = (8 + (n - 232).min(23) * 10) as u32;
        (gray << 16) | (gray << 8) | gray
    }
}
