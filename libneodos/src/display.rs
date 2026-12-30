//! User-mode display / framebuffer API (#465).
//!
//! Opens `\\Device\\Display`, maps a writable XRGB8888 (`0x00RRGGBB`) surface
//! into the process mmap region, and presents it scaled to the GOP framebuffer.

use crate::syscall::{self, ob_access, ObInfoClass, ObSetInfoClass};

/// Canonical surface format: little-endian `0x00RRGGBB`.
pub const DISPLAY_FORMAT_XRGB8888: u32 = 1;
/// Display path in the Object Manager namespace.
pub const DISPLAY_PATH: &str = "\\Device\\Display";

/// Geometry reported by `ObInfoClass::DisplayInfo` (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

/// `ObSetInfoClass::DisplayMapBuffer` request (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMap {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub _pad: u32,
}

/// `ObSetInfoClass::DisplayPresent` request (24 bytes).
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

/// Mapped software surface. `width == stride`; pixels are `0x00RRGGBB`.
pub struct Surface {
    pub base: *mut u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
}

/// Singleton display device handle.
pub struct Display {
    fd: u8,
}

impl Display {
    /// Open `\\Device\\Display` with read/write access.
    pub fn open() -> Result<Display, i64> {
        let fd = syscall::sys_ob_open(
            DISPLAY_PATH,
            ob_access::READ | ob_access::WRITE,
        )?;
        Ok(Display { fd })
    }

    pub fn fd(&self) -> u8 {
        self.fd
    }

    pub fn info(&self) -> Result<DisplayInfo, i64> {
        let mut info = DisplayInfo::default();
        let size = core::mem::size_of::<DisplayInfo>();
        let buf = unsafe {
            core::slice::from_raw_parts_mut(&mut info as *mut DisplayInfo as *mut u8, size)
        };
        syscall::sys_ob_query_info(self.fd, ObInfoClass::DisplayInfo, buf)?;
        Ok(info)
    }

    /// Map a surface of `width`x`height` (0 = native framebuffer dimension).
    pub fn map(&self, width: u32, height: u32) -> Result<Surface, i64> {
        self.map_format(width, height, DISPLAY_FORMAT_XRGB8888)
    }

    /// Map a surface with an explicit format (v1 accepts XRGB8888 only).
    pub fn map_format(&self, width: u32, height: u32, format: u32) -> Result<Surface, i64> {
        let request = DisplayMap {
            width,
            height,
            format,
            _pad: 0,
        };
        let bytes = unsafe {
            core::slice::from_raw_parts(
                &request as *const DisplayMap as *const u8,
                core::mem::size_of::<DisplayMap>(),
            )
        };
        let va = syscall::sys_ob_set_info_raw(
            self.fd,
            ObSetInfoClass::DisplayMapBuffer,
            bytes,
        )?;
        if va <= 0 {
            return Err(-syscall::EINVAL as i64);
        }
        let info = self.info()?;
        let w = if info.surface_width != 0 { info.surface_width } else { width };
        let h = if info.surface_height != 0 { info.surface_height } else { height };
        Ok(Surface {
            base: va as *mut u32,
            width: w,
            height: h,
            stride: w,
            format,
        })
    }

    /// Present the mapped surface. `rect` is an optional destination damage
    /// rectangle `(x, y, width, height)`.
    pub fn present(&self, rect: Option<(i32, i32, u32, u32)>) -> Result<(), i64> {
        let request = match rect {
            Some((x, y, width, height)) => DisplayPresent {
                x,
                y,
                width,
                height,
                flags: 1,
                _pad: 0,
            },
            None => DisplayPresent {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                flags: 0,
                _pad: 0,
            },
        };
        let bytes = unsafe {
            core::slice::from_raw_parts(
                &request as *const DisplayPresent as *const u8,
                core::mem::size_of::<DisplayPresent>(),
            )
        };
        syscall::sys_ob_set_info_raw(
            self.fd,
            ObSetInfoClass::DisplayPresent,
            bytes,
        )?;
        Ok(())
    }

    /// Release the mapped surface and return the VT to text mode.
    pub fn free_buffer(&self) -> Result<(), i64> {
        syscall::sys_ob_set_info_raw(self.fd, ObSetInfoClass::DisplayFreeBuffer, &[])?;
        Ok(())
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        let _ = syscall::sys_close(self.fd);
    }
}

/// Expand `count` 8-bit indexed pixels to XRGB8888 using a 256-entry palette.
/// Useful for software renderers such as an 8-bit Doom frame buffer.
pub fn blit_indexed8(
    palette: &[u32; 256],
    src: &[u8],
    dst: &mut [u32],
    count: usize,
) {
    let n = count.min(src.len()).min(dst.len());
    for i in 0..n {
        dst[i] = palette[src[i] as usize] & 0x00FF_FFFF;
    }
}
