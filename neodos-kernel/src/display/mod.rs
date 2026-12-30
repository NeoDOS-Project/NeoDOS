//! User-mode display / framebuffer API (#465).
//!
//! A singleton `\Device\Display` object exposes a back buffered XRGB8888
//! surface to Ring 3. The caller maps the surface into its mmap window, draws
//! into it directly, and calls `DisplayPresent` to scale/convert it into the
//! GOP framebuffer. A graphics surface claims the caller's VT and suppresses
//! text console rendering until the buffer is freed or the process exits.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use crate::hal::x64::irql::IfMutex;
use crate::object::types::{ObId, ObType};
use crate::object::{ObOperations, ob_create_object_path};

mod present;
mod surface;
mod tests;

pub use tests::register_display_tests;

/// ESP/Ob namespace path for the singleton display device.
pub const DISPLAY_PATH: &str = "\\Device\\Display";
/// Canonical surface format: little-endian `0x00RRGGBB`.
pub const DISPLAY_FORMAT_XRGB8888: u32 = 1;
/// Maximum surface pixels accepted by v1 (4 MiB at 32 bpp).
pub const DISPLAY_MAX_PIXELS: u32 = 1024 * 768;
/// Maximum width/height accepted per dimension.
pub const DISPLAY_MAX_DIM: u32 = 4096;
/// Display object type value (ABI v8 extension, #465).
pub const OB_TYPE_DISPLAY: u32 = ObType::Display as u32;
/// Info class values (ABI v8 extension, #465).
pub const OB_INFO_DISPLAY: u32 = 65;
pub const OB_SET_DISPLAY_MAP: u32 = 74;
pub const OB_SET_DISPLAY_PRESENT: u32 = 75;
pub const OB_SET_DISPLAY_FREE: u32 = 76;

const MAX_SURFACES: usize = 8;
const PAGE_SIZE: u64 = 4096;

/// `ObInfoClass::DisplayInfo` (32-byte fixed payload).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayInfo {
    pub fb_width: u32,
    pub fb_height: u32,
    pub fb_stride: u32,
    pub fb_format: u32,
    pub surface_width: u32,
    pub surface_height: u32,
    pub flags: u32,
    pub _pad: u32,
}

/// `ObSetInfoClass::DisplayMapBuffer` payload (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMap {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub _pad: u32,
}

/// `ObSetInfoClass::DisplayPresent` payload (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayPresent {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
    pub _pad: u32,
}

/// Optional destination damage rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Kernel-internal display errors; the syscall layer maps them to `SyscallError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayError {
    InvalidParam,
    NoMem,
    Busy,
    NoDev,
    Permission,
}

pub(crate) struct Surface {
    pub owner_pid: u32,
    pub root: u64,
    pub vt: u8,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub va: u64,
    pub len: u64,
    /// Physical frames backing the surface (also owned by the process root).
    pub pages: Vec<u64>,
}

struct DisplayState {
    surfaces: Vec<Surface>,
}

impl DisplayState {
    const fn new() -> Self {
        DisplayState { surfaces: Vec::new() }
    }
}

/// Global surface registry. Lock order: never take SCHEDULER or RENDERER while
/// holding `DISPLAY_STATE` except through `present()` (display -> renderer);
/// process teardown takes SCHEDULER then `DISPLAY_STATE`.
static DISPLAY_STATE: IfMutex<DisplayState> = IfMutex::new(DisplayState::new());
/// Serializes map/free transitions (not present).
static MAP_LOCK: IfMutex<()> = IfMutex::new(());

pub struct DisplayObOps;

impl ObOperations for DisplayObOps {
    fn on_destroy(&self, _id: ObId, _native_id: u64) {
        // Idempotent singleton teardown: drop any remaining surfaces/claims.
        release_all();
    }
}

pub static DISPLAY_OPS: DisplayObOps = DisplayObOps;

/// Create `\Device\Display` at boot (or in tests). Idempotent.
pub fn init(_fb: crate::graphics::FramebufferInfo) {
    let _ = crate::object::namespace::ob_create_directory("\\Device");
    if crate::object::namespace::ob_lookup_path(DISPLAY_PATH).is_ok() {
        return;
    }
    match ob_create_object_path(DISPLAY_PATH, ObType::Display, 0, Some(&DISPLAY_OPS)) {
        Ok(id) => kinfo!(crate::log::LogSubsys::Object,
            "Display device created at {} (ob_id={})", DISPLAY_PATH, id),
        Err(e) => kwarn!(crate::log::LogSubsys::Object,
            "Display device creation failed at {}: {:?}", DISPLAY_PATH, e),
    }
}

/// Query display/framebuffer geometry and the caller's current surface size.
pub fn info(owner_pid: u32) -> Result<DisplayInfo, DisplayError> {
    let fb = crate::graphics::framebuffer_info();
    let (fb_w, fb_h, fb_stride, fb_format) = match fb {
        Some(fb) if fb.is_valid() => (
            fb.width as u32,
            fb.height as u32,
            fb.stride as u32,
            DISPLAY_FORMAT_XRGB8888,
        ),
        _ => (0, 0, 0, DISPLAY_FORMAT_XRGB8888),
    };
    let st = DISPLAY_STATE.lock();
    let (sw, sh, flags) = match st.surfaces.iter().find(|s| s.owner_pid == owner_pid) {
        Some(s) => {
            let front = matches!(
                crate::input::manager::vt_mode(s.vt as usize),
                crate::input::vt::VtMode::Graphics { owner_pid: p } if p == owner_pid
            ) && crate::input::active_vt() == s.vt as usize;
            (s.width, s.height, if front { 2 } else { 0 })
        }
        None => (0, 0, 0),
    };
    Ok(DisplayInfo {
        fb_width: fb_w,
        fb_height: fb_h,
        fb_stride,
        fb_format,
        surface_width: sw,
        surface_height: sh,
        flags,
        _pad: 0,
    })
}

/// Map (or return the existing) surface for `pid`/`root` on VT `vt`.
pub fn map_surface(
    pid: u32,
    root: u64,
    vt: u8,
    width: u32,
    height: u32,
    format: u32,
) -> Result<u64, DisplayError> {
    surface::map_surface(pid, root, vt, width, height, format)
}

/// Present the caller's surface to the framebuffer. Returns `Ok(())` when the
/// surface's VT is not currently active.
pub fn present(owner_pid: u32, rect: Option<DamageRect>) -> Result<(), DisplayError> {
    let st = DISPLAY_STATE.lock();
    let surface = st
        .surfaces
        .iter()
        .find(|s| s.owner_pid == owner_pid)
        .ok_or(DisplayError::InvalidParam)?;
    match crate::input::manager::vt_mode(surface.vt as usize) {
        crate::input::vt::VtMode::Graphics { owner_pid: p } if p == owner_pid => {}
        _ => return Err(DisplayError::InvalidParam),
    }
    if crate::input::active_vt() != surface.vt as usize {
        return Ok(());
    }
    crate::graphics::with_renderer(|r| {
        let Some(r) = r else { return Err(DisplayError::NoDev) };
        if !r.fb.is_valid() {
            return Err(DisplayError::NoDev);
        }
        present::present_surface(surface, r, rect)
    })
}

/// Free the surface owned by `pid`/`root`, unmap its pages and release the VT.
/// Idempotent: returns `Ok(())` when no surface exists.
pub fn free_buffer(pid: u32, root: u64) -> Result<(), DisplayError> {
    surface::free_surface(pid, root)
}

/// Re-present the stored surface when a graphics VT becomes active.
pub fn on_vt_activated(vt: usize) {
    let owner = match crate::input::manager::vt_mode(vt) {
        crate::input::vt::VtMode::Graphics { owner_pid } => owner_pid,
        crate::input::vt::VtMode::Text => return,
    };
    let _ = present(owner, None);
}

/// Drop every surface/claim bound to `root` on process teardown. Frames are
/// reclaimed by `destroy_address_space`; this releases metadata and VT modes.
pub fn release_for_root(root: u64) -> usize {
    let mut restore: Option<usize> = None;
    let mut removed = 0usize;
    {
        let mut st = DISPLAY_STATE.lock();
        let mut i = 0usize;
        while i < st.surfaces.len() {
            if st.surfaces[i].root == root {
                let s = st.surfaces.remove(i);
                removed += 1;
                if crate::input::manager::release_vt_graphics(s.vt as usize, s.owner_pid)
                    && crate::input::active_vt() == s.vt as usize
                {
                    restore = Some(s.vt as usize);
                }
            } else {
                i += 1;
            }
        }
    }
    if let Some(vt) = restore {
        schedule_text_restore(vt);
    }
    removed
}

/// Drop every surface/claim owned by `pid` (legacy/synthetic teardown path).
pub fn release_for_pid(pid: u32) -> usize {
    let mut restore: Option<usize> = None;
    let mut removed = 0usize;
    {
        let mut st = DISPLAY_STATE.lock();
        let mut i = 0usize;
        while i < st.surfaces.len() {
            if st.surfaces[i].owner_pid == pid {
                let s = st.surfaces.remove(i);
                removed += 1;
                if crate::input::manager::release_vt_graphics(s.vt as usize, s.owner_pid)
                    && crate::input::active_vt() == s.vt as usize
                {
                    restore = Some(s.vt as usize);
                }
            } else {
                i += 1;
            }
        }
    }
    if let Some(vt) = restore {
        schedule_text_restore(vt);
    }
    removed
}

fn schedule_text_restore(vt: usize) {
    let _ = crate::work_queue::WORK_QUEUE.push_high(restore_console_work, (vt + 1) as *mut u8);
}

fn restore_console_work(ctx: *mut u8) {
    let vt = ctx as usize;
    if vt > 0 {
        crate::console::restore_text_after_graphics(vt - 1);
    }
}

fn release_all() {
    let mut restore: Option<usize> = None;
    {
        let mut st = DISPLAY_STATE.lock();
        for s in st.surfaces.drain(..) {
            if crate::input::manager::release_vt_graphics(s.vt as usize, s.owner_pid)
                && crate::input::active_vt() == s.vt as usize
            {
                restore = Some(s.vt as usize);
            }
        }
    }
    if let Some(vt) = restore {
        schedule_text_restore(vt);
    }
}

/// Readiness test helper: true when a display surface is registered for PID.
pub fn has_surface(pid: u32) -> bool {
    DISPLAY_STATE.lock().surfaces.iter().any(|s| s.owner_pid == pid)
}

/// Test hook: current surface base VA for PID (0 when unmapped).
pub fn surface_va(pid: u32) -> u64 {
    DISPLAY_STATE
        .lock()
        .surfaces
        .iter()
        .find(|s| s.owner_pid == pid)
        .map_or(0, |s| s.va)
}

// Keep an internal-use marker to avoid dead-code warnings on AtomicU32 import
// in minimal test builds; the manager owns the per-VT owner atomics.
#[allow(dead_code)]
static _DISPLAY_OWNER_MARKER: AtomicU32 = AtomicU32::new(0);
