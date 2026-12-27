//! Graphical boot splash rendered through UEFI GOP BLT.
//!
//! The embedded asset is a raw BGRX8888, top-down, 320x212 image (271360
//! bytes). It is converted to GOP `BltPixel` values and submitted with
//! `BLT_BUFFER_TO_VIDEO`, so the firmware performs the conversion to whatever
//! framebuffer pixel format is active (BGR, RGB, bitmask, etc.). No image
//! decoder and no direct framebuffer format assumptions are needed.

use alloc::vec::Vec;
use uefi::proto::console::gop::{BltOp, BltPixel, BltRegion, GraphicsOutput};

use libboot_abi::{FramebufferInfo, FB_FLAG_SPLASH_ACTIVE};

pub const LOGO_WIDTH: usize = 320;
pub const LOGO_HEIGHT: usize = 212;
pub const LOGO_BYTES: usize = 271360;

static LOGO_BGRX: &[u8] = include_bytes!("../assets/neodos-boot-logo.bgrx");

const _: () = assert!(LOGO_WIDTH * LOGO_HEIGHT * 4 == LOGO_BYTES);

/// Centre the fixed-size logo on a screen at least as large as the artwork.
/// Returns `None` when the resolution is too small (fallback to normal boot).
pub fn centered_origin(screen_w: usize, screen_h: usize) -> Option<(usize, usize)> {
    if screen_w < LOGO_WIDTH || screen_h < LOGO_HEIGHT {
        return None;
    }
    Some(((screen_w - LOGO_WIDTH) / 2, (screen_h - LOGO_HEIGHT) / 2))
}

/// Render the splash and mark `fb_info` as splash-active on success.
///
/// Clears the visible screen to pure black, then BLT-copies the logo at its
/// centred position. Returns `false` (leaving the splash flag clear) when the
/// GOP is unusable or the screen cannot fit the artwork, so the kernel falls
/// back to its normal graphical console.
pub fn render(gop: &mut GraphicsOutput, fb_info: &mut FramebufferInfo) -> bool {
    if LOGO_BGRX.len() != LOGO_BYTES {
        return false;
    }
    let mode = gop.current_mode_info();
    let (screen_w, screen_h) = mode.resolution();
    let Some((dest_x, dest_y)) = centered_origin(screen_w, screen_h) else {
        log::warn!(
            "[!] Screen {}x{} cannot fit {}x{} splash; using console boot",
            screen_w, screen_h, LOGO_WIDTH, LOGO_HEIGHT
        );
        return false;
    };

    // Fallible allocation: the splash is optional, so OOM must degrade to the
    // normal graphical console instead of aborting the bootloader.
    let mut pixels: Vec<BltPixel> = Vec::new();
    if pixels
        .try_reserve_exact(LOGO_WIDTH * LOGO_HEIGHT)
        .is_err()
    {
        log::warn!("[!] Boot splash: cannot allocate logo buffer; using console boot");
        return false;
    }
    for px in LOGO_BGRX.chunks_exact(4) {
        // Asset layout: B, G, R, X. BltPixel::new takes (r, g, b).
        pixels.push(BltPixel::new(px[2], px[1], px[0]));
    }

    // Log before painting: any UEFI ConOut write after the BLT would appear
    // on top of the logo (the main bootloader silences logging afterwards).
    log::info!(
        "[+] Boot splash: {}x{} logo -> ({}, {}) on {}x{}",
        LOGO_WIDTH, LOGO_HEIGHT, dest_x, dest_y, screen_w, screen_h
    );

    if gop
        .blt(BltOp::VideoFill {
            color: BltPixel::new(0, 0, 0),
            dest: (0, 0),
            dims: (screen_w, screen_h),
        })
        .is_err()
    {
        log::warn!("[!] GOP splash clear (VideoFill) failed");
        return false;
    }

    if gop
        .blt(BltOp::BufferToVideo {
            buffer: &pixels,
            src: BltRegion::Full,
            dest: (dest_x, dest_y),
            dims: (LOGO_WIDTH, LOGO_HEIGHT),
        })
        .is_err()
    {
        log::warn!("[!] GOP splash draw (BufferToVideo) failed");
        return false;
    }

    fb_info.flags |= FB_FLAG_SPLASH_ACTIVE;
    true
}
