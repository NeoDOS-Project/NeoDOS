// src/graphics/mod.rs

pub mod font;

pub const FB_FORMAT_RGB: u8 = 0;
pub const FB_FORMAT_BGR: u8 = 1;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct FramebufferInfo {
    pub base_address: u64,
    pub size: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// Bits per pixel; the renderer supports 32-bpp GOP Rgb/Bgr modes.
    pub bpp: u8,
    /// 0 = Rgb, 1 = Bgr.
    pub format: u8,
    pub _reserved: [u8; 6],
}

impl FramebufferInfo {
    /// True when the surface is a supported 32-bpp layout whose complete
    /// stride × height × 4-byte buffer fits inside `size` (#1024).
    pub fn is_valid(&self) -> bool {
        if self.base_address == 0 || self.width == 0 || self.height == 0 {
            return false;
        }
        if self.bpp != 32 || (self.format != FB_FORMAT_RGB && self.format != FB_FORMAT_BGR) {
            return false;
        }
        if self.stride < self.width {
            return false;
        }
        match self
            .stride
            .checked_mul(self.height)
            .and_then(|pixels| pixels.checked_mul(4))
        {
            Some(bytes) => bytes <= self.size,
            None => false,
        }
    }
}

pub struct Renderer {
    pub fb: FramebufferInfo,
}

impl Renderer {
    pub fn new(fb: FramebufferInfo) -> Self {
        Renderer { fb }
    }

    pub fn put_pixel(&self, x: usize, y: usize, color: u32) {
        if !self.fb.is_valid() || x >= self.fb.width || y >= self.fb.height { return; }
        unsafe {
            let pixel_ptr = (self.fb.base_address as *mut u32)
                .add(y * self.fb.stride + x);
            core::ptr::write_volatile(pixel_ptr, color);
        }
    }

    pub fn clear(&self, color: u32) {
        if !self.fb.is_valid() { return; }
        let count = self.fb.stride.checked_mul(self.fb.height).unwrap_or(0);
        if count == 0 { return; }
        unsafe {
            crate::hal::raw::raw_rep_stosd(
                self.fb.base_address as *mut u32, count, color
            );
        }
    }
}

use spin::Mutex;

pub static RENDERER: Mutex<Option<Renderer>> = Mutex::new(None);

/// Run `f` with exclusive access to the renderer and interrupts disabled for the
/// duration, restoring the caller's interrupt state on return.
///
/// Every renderer user runs through this (or `RENDERER.try_lock()`), so the lock
/// is *never* held with interrupts enabled. That is what makes the IRQ paths
/// that render — the BSP timer cursor blink and the keyboard VT switch
/// (`Alt+F1..F8`) — safe: the timer/keyboard IRQ cannot interrupt a thread while
/// it holds `RENDERER`, so the handler can never spin forever on the interrupted
/// CPU (INV-3, Rule 3.5.1).
#[inline]
pub fn with_renderer<R>(f: impl FnOnce(Option<&Renderer>) -> R) -> R {
    crate::hal::without_interrupts(|| f(RENDERER.lock().as_ref()))
}

pub fn init(fb: FramebufferInfo) {
    if !fb.is_valid() {
        // No valid framebuffer (or unsupported 24/16-bpp layout): don't
        // initialise the renderer. Serial output still works.
        return;
    }
    let renderer = Renderer::new(fb);
    renderer.clear(0x000000); // Black
    crate::hal::without_interrupts(|| *RENDERER.lock() = Some(renderer));
}

/// Disable the graphical renderer (used when paging cannot map the FB range,
/// e.g. a physical aperture beyond the supported identity-map window).
pub fn disable() {
    crate::hal::without_interrupts(|| *RENDERER.lock() = None);
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("framebuffer_layout_validation_rejects_24_16_bpp", {
        let mut fb = FramebufferInfo {
            base_address: 0x1000, size: 8 * 2 * 4, width: 8, height: 2,
            stride: 8, bpp: 32, format: FB_FORMAT_BGR, _reserved: [0; 6],
        };
        test_true!(fb.is_valid());
        fb.bpp = 24;
        fb.size = 8 * 2 * 3;
        test_true!(!fb.is_valid());
        fb.bpp = 16;
        fb.size = 8 * 2 * 2;
        test_true!(!fb.is_valid());
        fb.bpp = 32;
        fb.size = 8 * 2 * 3; // 32bpp needs 64 bytes, only 48 available
        test_true!(!fb.is_valid());
        fb.size = 64;
        fb.stride = 7;
        test_true!(!fb.is_valid());
        fb.stride = 8;
        fb.format = 2;
        test_true!(!fb.is_valid());
        fb.format = FB_FORMAT_RGB;
        test_true!(fb.is_valid());
    });

    #[repr(align(64))]
    struct TestFb([u32; 32]);
    static mut TEST_FB: TestFb = TestFb([0; 32]);

    test_case!("framebuffer_put_pixel_edge_and_invalid_no_oob", {
        let frame = unsafe { core::ptr::addr_of_mut!(TEST_FB.0) as u64 };
        unsafe { core::ptr::write_bytes(frame as *mut u8, 0, 128); }
        // Valid 32-bpp surface: pixel (7,1) is the last u32 of 64 bytes.
        let fb = FramebufferInfo {
            base_address: frame, size: 64, width: 8, height: 2, stride: 8,
            bpp: 32, format: FB_FORMAT_BGR, _reserved: [0; 6],
        };
        let r = Renderer::new(fb);
        r.put_pixel(7, 1, 0x11223344);
        let last = unsafe { *((frame as *const u8).add(60) as *const u32) };
        test_eq!(last, 0x11223344);
        // Out-of-range coordinates are ignored.
        r.put_pixel(8, 1, 0xFFFFFFFF);
        r.put_pixel(7, 2, 0xFFFFFFFF);

        // Unsupported 24-bpp layout: put_pixel must not touch the canary.
        let canary_addr = (frame + 60) as *mut u32;
        unsafe { core::ptr::write_volatile(canary_addr, 0xDEADBEEF); }
        let bad = FramebufferInfo {
            base_address: frame, size: 48, width: 8, height: 2, stride: 8,
            bpp: 24, format: FB_FORMAT_RGB, _reserved: [0; 6],
        };
        let bad_r = Renderer::new(bad);
        bad_r.put_pixel(7, 1, 0x55555555);
        let after = unsafe { core::ptr::read_volatile(canary_addr) };
        test_eq!(after, 0xDEADBEEF);
        // clear() also refuses an invalid layout.
        bad_r.clear(0x12345678);
        let after_clear = unsafe { core::ptr::read_volatile(canary_addr) };
        test_eq!(after_clear, 0xDEADBEEF);
    });
}

/// Framebuffer physical range for the paging layer (avoids arch -> graphics).
pub fn framebuffer_range() -> Option<(u64, u64)> {
    crate::hal::without_interrupts(|| {
        RENDERER.lock().as_ref().map(|r| (r.fb.base_address, r.fb.size as u64))
    })
}
