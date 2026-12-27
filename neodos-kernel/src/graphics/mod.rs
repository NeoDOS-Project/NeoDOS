// src/graphics/mod.rs

pub mod font;

pub const FB_FORMAT_RGB: u8 = 0;
pub const FB_FORMAT_BGR: u8 = 1;

/// `FramebufferInfo.flags` bit: the bootloader drew the splash and the kernel
/// must preserve it until the interactive UI dismisses it.
pub const FB_FLAG_SPLASH_ACTIVE: u8 = 1 << 0;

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
    /// Boot hand-off flags (bit0 = splash active); layout-compatible with the
    /// former reserved bytes so the BootInfo ABI size is unchanged.
    pub flags: u8,
    pub _reserved: [u8; 5],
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

    /// Convert a logical `0x00RRGGBB` colour into the memory word expected by
    /// the framebuffer's GOP pixel format (BGRX vs RGBX). Keeping this at the
    /// renderer boundary means console/font callers never assume a format.
    pub fn pack_color(&self, color: u32) -> u32 {
        if self.fb.format == FB_FORMAT_RGB {
            (color & 0xFF00_0000)
                | ((color & 0x0000_00FF) << 16)
                | (color & 0x0000_FF00)
                | ((color >> 16) & 0x0000_00FF)
        } else {
            color
        }
    }

    pub fn put_pixel(&self, x: usize, y: usize, color: u32) {
        if !self.fb.is_valid() || x >= self.fb.width || y >= self.fb.height { return; }
        let packed = self.pack_color(color);
        unsafe {
            let pixel_ptr = (self.fb.base_address as *mut u32)
                .add(y * self.fb.stride + x);
            core::ptr::write_volatile(pixel_ptr, packed);
        }
    }

    pub fn clear(&self, color: u32) {
        if !self.fb.is_valid() { return; }
        let count = self.fb.stride.checked_mul(self.fb.height).unwrap_or(0);
        if count == 0 { return; }
        let packed = self.pack_color(color);
        unsafe {
            crate::hal::raw::raw_rep_stosd(
                self.fb.base_address as *mut u32, count, packed
            );
        }
    }
}

use spin::Mutex;
use core::sync::atomic::{AtomicBool, Ordering};

pub static RENDERER: Mutex<Option<Renderer>> = Mutex::new(None);

/// True while the bootloader-rendered splash owns the framebuffer. Console
/// drawing is suppressed (serial logging continues) until userland or a fault
/// path reveals the console.
static SPLASH_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn splash_active() -> bool {
    SPLASH_ACTIVE.load(Ordering::Acquire)
}

fn set_splash_active(active: bool) {
    SPLASH_ACTIVE.store(active, Ordering::Release);
}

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
    // While the splash is visible the console must not draw over it. Callers
    // still observe `None` (the same contract as no framebuffer), so serial
    // logging and console state tracking keep working unchanged.
    if splash_active() {
        return f(None);
    }
    crate::hal::without_interrupts(|| f(RENDERER.lock().as_ref()))
}

pub fn init(fb: FramebufferInfo) {
    if !fb.is_valid() {
        // No valid framebuffer (or unsupported 24/16-bpp layout): don't
        // initialise the renderer. Serial output still works.
        set_splash_active(false);
        return;
    }
    let splash = (fb.flags & FB_FLAG_SPLASH_ACTIVE) != 0;
    let renderer = Renderer::new(fb);
    if !splash {
        renderer.clear(0x000000); // Black
    }
    set_splash_active(splash);
    crate::hal::without_interrupts(|| *RENDERER.lock() = Some(renderer));
}

/// Reveal the console by clearing the boot splash and re-enabling console
/// rendering. IRQ-safe: runs under `without_interrupts` and the renderer lock.
/// Returns true when a splash was actually dismissed.
pub fn dismiss_splash() -> bool {
    crate::hal::without_interrupts(|| {
        let guard = RENDERER.lock();
        if !SPLASH_ACTIVE.load(Ordering::Acquire) {
            return false;
        }
        if let Some(r) = guard.as_ref() {
            r.clear(0x000000);
        }
        SPLASH_ACTIVE.store(false, Ordering::Release);
        true
    })
}

/// Panic-path splash dismissal: never blocks on the renderer lock (the panic
/// may have interrupted a holder on this CPU). Uses `try_lock` and always
/// clears the splash flag so diagnostic output is allowed through.
pub fn reveal_for_panic() {
    if !SPLASH_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Some(guard) = RENDERER.try_lock() {
        if let Some(r) = guard.as_ref() {
            r.clear(0x000000);
        }
    }
}

/// Disable the graphical renderer (used when paging cannot map the FB range,
/// e.g. a physical aperture beyond the supported identity-map window).
pub fn disable() {
    set_splash_active(false);
    crate::hal::without_interrupts(|| *RENDERER.lock() = None);
}

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("framebuffer_layout_validation_rejects_24_16_bpp", {
        let mut fb = FramebufferInfo {
            base_address: 0x1000, size: 8 * 2 * 4, width: 8, height: 2,
            stride: 8, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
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
            bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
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
            bpp: 24, format: FB_FORMAT_RGB, flags: 0, _reserved: [0; 5],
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

    test_case!("framebuffer_pack_color_respects_pixel_format", {
        let make = |format: u8| FramebufferInfo {
            base_address: 0x1000, size: 64, width: 8, height: 2,
            stride: 8, bpp: 32, format, flags: 0, _reserved: [0; 5],
        };
        let bgr = Renderer::new(make(FB_FORMAT_BGR));
        let rgb = Renderer::new(make(FB_FORMAT_RGB));
        test_eq!(bgr.pack_color(0x11223344), 0x11223344);
        test_eq!(rgb.pack_color(0x11223344), 0x11443322);
        // Splash flag does not affect surface validity.
        let mut fb = make(FB_FORMAT_BGR);
        fb.flags = FB_FLAG_SPLASH_ACTIVE;
        test_true!(fb.is_valid());
    });

    test_case!("framebuffer_splash_suppresses_console_renderer", {
        let saved = splash_active();
        set_splash_active(true);
        let hidden = with_renderer(|r| r.is_none());
        set_splash_active(saved);
        test_true!(hidden);
    });
}

/// Framebuffer physical range for the paging layer (avoids arch -> graphics).
pub fn framebuffer_range() -> Option<(u64, u64)> {
    crate::hal::without_interrupts(|| {
        RENDERER.lock().as_ref().map(|r| (r.fb.base_address, r.fb.size as u64))
    })
}
