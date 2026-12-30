//! Minimal desktop <-> external GUI app window protocol.
//!
//! An app spawned with stdout connected to a pipe renders its client area
//! (`CLIENT_W x CLIENT_H`, XRGB8888) and streams it as an RLE frame:
//! `[u32 magic][u32 frame_id][u16 width][u16 height]` followed by runs
//! `[u32 color][u16 count]` until exactly `width * height` pixels are emitted.

pub const WIN_W: i32 = 580;
pub const WIN_H: i32 = 400;
pub const CLIENT_W: i32 = WIN_W - 8;
pub const CLIENT_H: i32 = WIN_H - 32;
pub const CLIENT_PIXELS: usize = (CLIENT_W * CLIENT_H) as usize;
pub const HEADER_LEN: usize = 12;
pub const RUN_LEN: usize = 6;
pub const MAGIC: u32 = 0x4E54_5750; // "NTPW"

pub fn pack_header(out: &mut [u8; HEADER_LEN], frame_id: u32, width: u16, height: u16) {
    out[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    out[4..8].copy_from_slice(&frame_id.to_le_bytes());
    out[8..10].copy_from_slice(&width.to_le_bytes());
    out[10..12].copy_from_slice(&height.to_le_bytes());
}

pub fn unpack_header(buf: &[u8; HEADER_LEN]) -> Option<(u32, u16, u16)> {
    let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if magic != MAGIC {
        return None;
    }
    let frame_id = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let width = u16::from_le_bytes([buf[8], buf[9]]);
    let height = u16::from_le_bytes([buf[10], buf[11]]);
    Some((frame_id, width, height))
}

pub fn pack_run(out: &mut [u8; RUN_LEN], color: u32, count: u16) {
    out[0..4].copy_from_slice(&(color & 0x00FF_FFFF).to_le_bytes());
    out[4..6].copy_from_slice(&count.to_le_bytes());
}

pub fn unpack_run(buf: &[u8; RUN_LEN]) -> (u32, u16) {
    let color = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let count = u16::from_le_bytes([buf[4], buf[5]]);
    (color, count)
}
