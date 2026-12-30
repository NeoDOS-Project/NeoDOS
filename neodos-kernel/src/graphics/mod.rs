// src/graphics/mod.rs

pub mod font;

// FramebufferInfo and its format/flags constants are shared with the UEFI
// bootloader through `libboot-abi` (single source of truth). Keep the
// historical `crate::graphics::{FramebufferInfo, FB_FORMAT_*, FB_FLAG_*}` paths.
pub use libboot_abi::{
    FramebufferInfo, FB_FLAG_SPLASH_ACTIVE, FB_FORMAT_BGR, FB_FORMAT_RGB,
};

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
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

pub static RENDERER: Mutex<Option<Renderer>> = Mutex::new(None);

/// Explicit display lifecycle. The splash is never a bare boolean: every
/// transition is an atomic state change, and normal console rendering is only
/// allowed in `ConsoleReady` (or best-effort via the panic path in `Emergency`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplashState {
    /// No framebuffer / mapping not yet validated and published.
    Inactive = 0,
    /// Bootloader splash is visible; console rendering is suppressed.
    Active = 1,
    /// Hand-off in progress: only the winning dismisser may touch the frame.
    Dismissing = 2,
    /// Framebuffer mapped and console owns the display.
    ConsoleReady = 3,
    /// Panic path owns the display; normal output is suppressed.
    Emergency = 4,
}

pub fn state_from_u8(v: u8) -> SplashState {
    match v {
        1 => SplashState::Active,
        2 => SplashState::Dismissing,
        3 => SplashState::ConsoleReady,
        4 => SplashState::Emergency,
        _ => SplashState::Inactive,
    }
}

static DISPLAY_STATE: AtomicU8 = AtomicU8::new(SplashState::Inactive as u8);
/// True only after `commit_mapping()` validated the page-table mapping and
/// published the renderer. The panic path must never touch an uncommitted FB.
static RENDERER_READY: AtomicBool = AtomicBool::new(false);
/// Saved boot flag between `early_init` and `commit_mapping`.
static PENDING_COMMIT: AtomicBool = AtomicBool::new(false);
static PENDING_SPLASH: AtomicBool = AtomicBool::new(false);

// Emergency framebuffer cursor. Only the panic owner renders, so plain atomics
// are enough; no console/VT shadow state is touched.
static EMERGENCY_ROW: AtomicUsize = AtomicUsize::new(0);
static EMERGENCY_COL: AtomicUsize = AtomicUsize::new(0);

pub fn display_state() -> SplashState {
    state_from_u8(DISPLAY_STATE.load(Ordering::Acquire))
}

fn set_state(state: SplashState) {
    DISPLAY_STATE.store(state as u8, Ordering::Release);
}

/// True while the boot splash owns the framebuffer (including the hand-off
/// transition until it completes).
pub fn splash_active() -> bool {
    matches!(display_state(), SplashState::Active | SplashState::Dismissing)
}

/// True once the splash hand-off has completed and the console owns the frame.
pub fn console_ready() -> bool {
    display_state() == SplashState::ConsoleReady
}

/// True while the panic handler owns display output.
pub fn emergency_active() -> bool {
    display_state() == SplashState::Emergency
}

/// Run `f` with exclusive access to the renderer and interrupts disabled for the
/// duration, restoring the caller's interrupt state on return.
///
/// Normal rendering is only allowed in `ConsoleReady`. While the splash is
/// active, while a dismiss transition is in flight, while the page-table
/// mapping is still pending (`Inactive`) and during an emergency (`Emergency`),
/// callers observe `None` (same contract as no framebuffer) so serial logging
/// and console state tracking keep working without touching the frame.
///
/// Every renderer user runs through this (or `RENDERER.try_lock()`), so the lock
/// is *never* held with interrupts enabled. That is what makes the IRQ paths
/// that render — the BSP timer cursor blink and the keyboard VT switch
/// (`Alt+F1..F8`) — safe: the timer/keyboard IRQ cannot interrupt a thread while
/// it holds `RENDERER`, so the handler can never spin forever on the interrupted
/// CPU (INV-3, Rule 3.5.1).
#[inline]
pub fn with_renderer<R>(f: impl FnOnce(Option<&Renderer>) -> R) -> R {
    // Fast reject while splash/emergency/uncommitted; revalidated under the
    // renderer lock below so a transition (dismiss/emergency/disable) that
    // raced the fast check can never draw with stale permission.
    if !console_ready() {
        return f(None);
    }
    crate::hal::without_interrupts(|| {
        let guard = RENDERER.lock();
        if !RENDERER_READY.load(Ordering::Acquire)
            || DISPLAY_STATE.load(Ordering::Acquire) != SplashState::ConsoleReady as u8
        {
            return f(None);
        }
        f(guard.as_ref())
    })
}

/// Best-effort renderer access for the panic path: never blocks on `RENDERER`
/// and refuses to touch an unmapped/uncommitted framebuffer.
pub(crate) fn with_renderer_try<R>(f: impl FnOnce(Option<&Renderer>) -> R) -> R {
    if !RENDERER_READY.load(Ordering::Acquire) {
        return f(None);
    }
    crate::hal::without_interrupts(|| {
        let guard = RENDERER.try_lock();
        if !RENDERER_READY.load(Ordering::Acquire) {
            return f(None);
        }
        f(guard.as_ref().and_then(|g| g.as_ref()))
    })
}

/// Record the bootloader framebuffer without touching it yet. The renderer is
/// stored but remains unreachable until `commit_mapping()` runs after the
/// paging layer validated and installed the UC- mapping for the range.
pub fn early_init(fb: FramebufferInfo) {
    let _ = PENDING_COMMIT.swap(false, Ordering::AcqRel);
    RENDERER_READY.store(false, Ordering::Release);
    set_state(SplashState::Inactive);
    crate::hal::without_interrupts(|| {
        let mut guard = RENDERER.lock();
        *guard = None;
        if !fb.is_valid() {
            // No valid framebuffer (or unsupported 24/16-bpp layout): don't
            // publish a renderer. Serial output still works.
            return;
        }
        let splash = (fb.flags & FB_FLAG_SPLASH_ACTIVE) != 0;
        PENDING_SPLASH.store(splash, Ordering::Release);
        *guard = Some(Renderer::new(fb));
        PENDING_COMMIT.store(true, Ordering::Release);
    });
}

/// Publish the framebuffer after its paging mapping was validated. Keeps the
/// bootloader splash untouched when requested; otherwise clears to black.
pub fn commit_mapping() -> bool {
    crate::hal::without_interrupts(|| {
        if !PENDING_COMMIT.swap(false, Ordering::AcqRel) {
            return false;
        }
        let splash = PENDING_SPLASH.load(Ordering::Acquire);
        let guard = RENDERER.lock();
        // Emergency is terminal: never publish a normal renderer over it.
        if DISPLAY_STATE.load(Ordering::Acquire) != SplashState::Inactive as u8 {
            return false;
        }
        let Some(r) = guard.as_ref() else {
            set_state(SplashState::Inactive);
            return false;
        };
        if !splash {
            r.clear(0x000000);
        }
        let target = if splash { SplashState::Active } else { SplashState::ConsoleReady };
        RENDERER_READY.store(true, Ordering::Release);
        if DISPLAY_STATE
            .compare_exchange(
                SplashState::Inactive as u8,
                target as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            // A concurrent emergency won the state race: roll back readiness.
            RENDERER_READY.store(false, Ordering::Release);
            return false;
        }
        true
    })
}

/// Atomically claim the single Active -> Dismissing transition. Returns true
/// only for the caller that wins the race; all others observe false.
pub fn try_begin_splash_dismiss() -> bool {
    let mut current = DISPLAY_STATE.load(Ordering::Acquire);
    loop {
        if current != SplashState::Active as u8 {
            return false;
        }
        match DISPLAY_STATE.compare_exchange_weak(
            current,
            SplashState::Dismissing as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

/// Complete a previously claimed dismiss: clear the framebuffer (if present)
/// and publish `ConsoleReady`. If an emergency preempted the transition the
/// state stays `Emergency` and the frame is left to the panic path.
pub fn finish_splash_dismiss() -> bool {
    crate::hal::without_interrupts(|| {
        let guard = RENDERER.lock();
        if DISPLAY_STATE.load(Ordering::Acquire) != SplashState::Dismissing as u8 {
            return false;
        }
        if RENDERER_READY.load(Ordering::Acquire) {
            if let Some(r) = guard.as_ref() {
                r.clear(0x000000);
            }
        }
        // Compare-exchange instead of an unconditional store: if the panic
        // path switched the display to terminal Emergency while we were
        // clearing, Emergency must win and ConsoleReady must not be published.
        DISPLAY_STATE
            .compare_exchange(
                SplashState::Dismissing as u8,
                SplashState::ConsoleReady as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    })
}

/// Panic-path splash dismissal + emergency state. Never blocks on the renderer
/// lock (the panic may have interrupted a holder on this CPU). The state is
/// switched to `Emergency` first so no other CPU can begin a console/VT write;
/// the frame is cleared only if it was previously committed/mapped and the
/// lock is immediately available.
pub fn reveal_for_panic() {
    let previous = DISPLAY_STATE.swap(SplashState::Emergency as u8, Ordering::AcqRel);
    EMERGENCY_ROW.store(0, Ordering::Relaxed);
    EMERGENCY_COL.store(0, Ordering::Relaxed);
    if !RENDERER_READY.load(Ordering::Acquire) {
        return;
    }
    if previous == SplashState::Inactive as u8 || previous == SplashState::Emergency as u8 {
        return;
    }
    if let Some(guard) = RENDERER.try_lock() {
        if let Some(r) = guard.as_ref() {
            r.clear(0x000000);
        }
    }
}

/// Best-effort panic text output: uses only `try_lock` and the dedicated
/// emergency cursor; never mutates console/VT/ANSI state and never allocates.
pub(crate) fn emergency_write_str(s: &str) {
    if display_state() != SplashState::Emergency
        || !RENDERER_READY.load(Ordering::Acquire)
    {
        return;
    }
    crate::hal::without_interrupts(|| {
        let Some(guard) = RENDERER.try_lock() else { return; };
        if !RENDERER_READY.load(Ordering::Acquire)
            || DISPLAY_STATE.load(Ordering::Acquire) != SplashState::Emergency as u8
        {
            return;
        }
        let Some(r) = guard.as_ref() else { return; };
        if !r.fb.is_valid() {
            return;
        }
        let max_row = (r.fb.height / font::FONT_HEIGHT).max(1);
        let max_col = (r.fb.width / font::FONT_WIDTH).max(1);
        let mut row = EMERGENCY_ROW.load(Ordering::Relaxed).min(max_row - 1);
        let mut col = EMERGENCY_COL.load(Ordering::Relaxed).min(max_col - 1);
        let fg = 0xAAAAAA;
        let bg = 0x000000;
        for byte in s.bytes() {
            match byte {
                b'\r' => col = 0,
                b'\n' => { col = 0; row += 1; }
                0x20..=0x7e => {
                    font::draw_char_on(
                        r, byte, col * font::FONT_WIDTH, row * font::FONT_HEIGHT, fg, bg,
                    );
                    col += 1;
                }
                _ => continue,
            }
            if col >= max_col {
                col = 0;
                row += 1;
            }
            if row >= max_row {
                row = max_row - 1;
                col = 0;
            }
        }
        EMERGENCY_ROW.store(row, Ordering::Relaxed);
        EMERGENCY_COL.store(col, Ordering::Relaxed);
    });
}

/// Disable the graphical renderer (used when paging cannot map the FB range,
/// e.g. a physical aperture beyond the supported identity-map window).
pub fn disable() {
    let _ = PENDING_COMMIT.swap(false, Ordering::AcqRel);
    RENDERER_READY.store(false, Ordering::Release);
    // Emergency is terminal for normal display transitions.
    let mut current = DISPLAY_STATE.load(Ordering::Acquire);
    loop {
        if current == SplashState::Emergency as u8 {
            return;
        }
        match DISPLAY_STATE.compare_exchange_weak(
            current,
            SplashState::Inactive as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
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
        let saved_state = DISPLAY_STATE.load(Ordering::Acquire);
        let saved_ready = RENDERER_READY.load(Ordering::Acquire);
        let saved_renderer = crate::hal::without_interrupts(|| RENDERER.lock().take());
        // Install a test renderer and mark it ready so the state *gating*
        // (not whether the boot had a GOP) is what this test exercises. The
        // no-GOP boot path leaves the renderer absent; `with_renderer` must
        // still allow it in ConsoleReady whenever a committed renderer exists.
        let test_fb = saved_renderer
            .as_ref()
            .map(|r| r.fb)
            .unwrap_or(FramebufferInfo {
                base_address: 0x1000,
                size: 64,
                width: 8,
                height: 2,
                stride: 8,
                bpp: 32,
                format: FB_FORMAT_BGR,
                flags: 0,
                _reserved: [0; 5],
            });
        crate::hal::without_interrupts(|| {
            *RENDERER.lock() = Some(Renderer::new(test_fb));
        });
        RENDERER_READY.store(true, Ordering::Release);
        let mut ok = true;
        for (st, expect_hidden) in [
            (SplashState::Inactive, true),
            (SplashState::Active, true),
            (SplashState::Dismissing, true),
            (SplashState::ConsoleReady, false),
            (SplashState::Emergency, true),
        ] {
            DISPLAY_STATE.store(st as u8, Ordering::Release);
            let hidden = with_renderer(|r| r.is_none());
            if hidden != expect_hidden {
                ok = false;
            }
            // Exercise the panic-path accessor without asserting display gating.
            let _ = with_renderer_try(|r| r.is_none());
        }
        crate::hal::without_interrupts(|| {
            *RENDERER.lock() = saved_renderer;
        });
        RENDERER_READY.store(saved_ready, Ordering::Release);
        DISPLAY_STATE.store(saved_state, Ordering::Release);
        test_true!(ok);
    });

    test_case!("display_state_machine_atomic_idempotent_and_irq_safe", {
        // Temporarily hide the real renderer so state transitions never touch
        // the live framebuffer.
        let saved_state = DISPLAY_STATE.load(Ordering::Acquire);
        let saved_ready = RENDERER_READY.load(Ordering::Acquire);
        let saved_renderer = crate::hal::without_interrupts(|| RENDERER.lock().take());
        let saved_fb = saved_renderer.as_ref().map(|r| r.fb);
        RENDERER_READY.store(false, Ordering::Release);
        DISPLAY_STATE.store(SplashState::Active as u8, Ordering::Release);
        test_true!(splash_active());
        test_true!(!console_ready());
        // The splash is visible: normal rendering is suppressed.
        test_true!(with_renderer(|r| r.is_none()));

        // Only one caller can win the Active -> Dismissing transition.
        test_true!(try_begin_splash_dismiss());
        test_eq!(display_state(), SplashState::Dismissing);
        test_true!(splash_active());
        test_true!(!try_begin_splash_dismiss()); // repeated / concurrent loser
        test_true!(with_renderer(|r| r.is_none()));
        // Attempting to finish from a state that was preempted by Emergency
        // must not revive ConsoleReady.
        DISPLAY_STATE.store(SplashState::Emergency as u8, Ordering::Release);
        test_true!(!finish_splash_dismiss());
        test_eq!(display_state(), SplashState::Emergency);
        test_true!(emergency_active());
        test_true!(with_renderer(|r| r.is_none()));

        // Idempotent normal dismissal: first wins, repeats fail.
        DISPLAY_STATE.store(SplashState::Active as u8, Ordering::Release);
        test_true!(try_begin_splash_dismiss());
        test_true!(finish_splash_dismiss());
        test_eq!(display_state(), SplashState::ConsoleReady);
        test_true!(!try_begin_splash_dismiss());
        test_true!(!finish_splash_dismiss());
        // ConsoleReady allows normal rendering through with_renderer.
        DISPLAY_STATE.store(SplashState::ConsoleReady as u8, Ordering::Release);
        test_true!(with_renderer(|r| r.is_none())); // renderer is detached for the test

        // An IRQ-side render attempt while RENDERER is held must not block.
        crate::hal::without_interrupts(|| {
            RENDERER.lock().replace(Renderer::new(saved_fb.unwrap_or(FramebufferInfo {
                base_address: 0x1000, size: 64, width: 8, height: 2,
                stride: 8, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
            })));
        });
        RENDERER_READY.store(true, Ordering::Release);
        test_true!(with_renderer(|r| r.is_some()));
        {
            let guard = crate::hal::without_interrupts(|| RENDERER.lock());
            let skipped = with_renderer_try(|r| r.is_none());
            drop(guard);
            test_true!(skipped);
        }

        // Restore live state and the real renderer.
        crate::hal::without_interrupts(|| *RENDERER.lock() = saved_renderer);
        RENDERER_READY.store(saved_ready, Ordering::Release);
        DISPLAY_STATE.store(saved_state, Ordering::Release);
        if saved_state == SplashState::ConsoleReady as u8 {
            test_true!(with_renderer(|r| r.is_some()) == saved_fb.is_some());
        }
    });

    test_case!("emergency_reveal_and_output_never_block_on_renderer", {
        let saved_state = DISPLAY_STATE.load(Ordering::Acquire);
        let saved_ready = RENDERER_READY.load(Ordering::Acquire);
        let saved_renderer = crate::hal::without_interrupts(|| RENDERER.lock().take());
        // Simulate a committed frame whose lock is already held by the
        // interrupted CPU: emergency paths must return without blocking.
        crate::hal::without_interrupts(|| {
            RENDERER.lock().replace(Renderer::new(FramebufferInfo {
                base_address: 0x1000, size: 64, width: 8, height: 2,
                stride: 8, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
            }));
        });
        RENDERER_READY.store(true, Ordering::Release);
        DISPLAY_STATE.store(SplashState::Active as u8, Ordering::Release);
        {
            let guard = crate::hal::without_interrupts(|| RENDERER.lock());
            reveal_for_panic();
            test_eq!(display_state(), SplashState::Emergency);
            test_true!(with_renderer(|r| r.is_none()));
            test_true!(with_renderer_try(|r| r.is_none()));
            // Must return immediately even though RENDERER/frame is unavailable.
            emergency_write_str("panic");
            drop(guard);
        }
        // Normal rendering is suppressed while emergency state is active.
        test_true!(with_renderer(|r| r.is_none()));
        // Restore.
        crate::hal::without_interrupts(|| *RENDERER.lock() = saved_renderer);
        RENDERER_READY.store(saved_ready, Ordering::Release);
        DISPLAY_STATE.store(saved_state, Ordering::Release);
    });

    test_case!("display_emergency_is_terminal_for_commit_finish_and_disable", {
        let saved_state = DISPLAY_STATE.load(Ordering::Acquire);
        let saved_ready = RENDERER_READY.load(Ordering::Acquire);
        let saved_pending = PENDING_COMMIT.load(Ordering::Acquire);
        let saved_renderer = crate::hal::without_interrupts(|| RENDERER.lock().take());
        DISPLAY_STATE.store(SplashState::Emergency as u8, Ordering::Release);
        RENDERER_READY.store(false, Ordering::Release);
        PENDING_COMMIT.store(true, Ordering::Release);
        // commit_mapping must refuse to publish over terminal Emergency.
        test_true!(!commit_mapping());
        test_eq!(display_state(), SplashState::Emergency);
        // finish_splash_dismiss must not overwrite Emergency nor claim success.
        test_true!(!finish_splash_dismiss());
        test_eq!(display_state(), SplashState::Emergency);
        // disable() must keep Emergency as the terminal state.
        disable();
        test_eq!(display_state(), SplashState::Emergency);
        test_true!(!RENDERER_READY.load(Ordering::Acquire));
        // Restore live state.
        PENDING_COMMIT.store(saved_pending, Ordering::Release);
        crate::hal::without_interrupts(|| *RENDERER.lock() = saved_renderer);
        RENDERER_READY.store(saved_ready, Ordering::Release);
        DISPLAY_STATE.store(saved_state, Ordering::Release);
    });

    // #1027: redraw_from_shadow_unlocked must honor each cell's stored
    // fg/bg attributes instead of the fixed ANSI_COLORS[7]/[0] pair.
    test_case!("console_redraw_uses_per_cell_shadow_attrs", {
        use crate::input::vt::{VtCellAttr, VtShadowBuffer};
        #[repr(align(64))]
        struct RedrawFb([u32; 16 * 16]);
        static mut REDRAW_FB: RedrawFb = RedrawFb([0; 16 * 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(REDRAW_FB.0) as u64 };
        unsafe { core::ptr::write_bytes(frame as *mut u8, 0, 16 * 16 * 4); }
        let saved_state = DISPLAY_STATE.load(Ordering::Acquire);
        let saved_ready = RENDERER_READY.load(Ordering::Acquire);
        let saved_renderer = crate::hal::without_interrupts(|| RENDERER.lock().take());
        let fb = FramebufferInfo {
            base_address: frame, size: 16 * 16 * 4, width: 16, height: 16,
            stride: 16, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
        };
        crate::hal::without_interrupts(|| {
            *RENDERER.lock() = Some(Renderer::new(fb));
        });
        RENDERER_READY.store(true, Ordering::Release);
        DISPLAY_STATE.store(SplashState::ConsoleReady as u8, Ordering::Release);

        let mut shadow = VtShadowBuffer::new();
        shadow.chars[0][0] = b'A';
        shadow.attrs[0][0] = VtCellAttr { fg: 0xFF0000, bg: 0x0000FF, bold: true };
        shadow.chars[0][1] = b'B';
        shadow.attrs[0][1] = VtCellAttr { fg: 0x00FF00, bg: 0x000001, bold: false };
        crate::console::with_console_lock(|| {
            crate::console::redraw_from_shadow_unlocked(&shadow);
        });

        let mut saw_fg_a = false;
        let mut saw_bg_a = false;
        let mut saw_fg_b = false;
        let mut saw_bg_b = false;
        for y in 0..16 {
            for x in 0..16 {
                let pixel = unsafe { *((frame as *const u32).add(y * 16 + x)) };
                if x < 8 {
                    if pixel == 0xFF0000 { saw_fg_a = true; }
                    if pixel == 0x0000FF { saw_bg_a = true; }
                } else if x < 16 {
                    if pixel == 0x00FF00 { saw_fg_b = true; }
                    if pixel == 0x000001 { saw_bg_b = true; }
                }
            }
        }
        test_true!(saw_fg_a && saw_bg_a && saw_fg_b && saw_bg_b);

        crate::hal::without_interrupts(|| *RENDERER.lock() = saved_renderer);
        RENDERER_READY.store(saved_ready, Ordering::Release);
        DISPLAY_STATE.store(saved_state, Ordering::Release);
    });
}

/// Framebuffer physical range for the paging layer (avoids arch -> graphics).
pub fn framebuffer_range() -> Option<(u64, u64)> {
    crate::hal::without_interrupts(|| {
        RENDERER.lock().as_ref().map(|r| (r.fb.base_address, r.fb.size as u64))
    })
}
