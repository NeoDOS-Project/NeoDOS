//! NeoDOS boot ABI — single source of truth shared by the UEFI bootloader and
//! the kernel.
//!
//! This crate is `no_std` and has no dependencies. It defines:
//!
//! * [`BootHeader`] / [`BootInfo`] / [`FramebufferInfo`] and their constants,
//!   with compile-time layout assertions.
//! * Header-first ABI validation used by the kernel entrypoint before it reads
//!   any remaining `BootInfo` field.
//! * The embedded kernel boot ABI marker (`.neodos.boot`) and an ELF section
//!   table parser used by the bootloader to reject incompatible kernels before
//!   jumping to them.
//! * Pure GOP framebuffer validation (used by the bootloader before touching
//!   `GraphicsOutput::frame_buffer()`).
//! * The bounded, host-tested `boot.cfg` parser.
//!
//! Boot ABI versioning is independent from the project/release version. The
//! release version in [`BootHeader::release_version`] is informational only
//! (the kernel logs a warning on mismatch); compatibility is decided solely by
//! [`BOOT_ABI_VERSION`] and [`BOOTINFO_STRUCT_SIZE`].

#![no_std]

#[cfg(test)]
extern crate std;

use core::mem::{align_of, offset_of, size_of};

/// BootInfo magic: `"NDOS"` in ASCII.
pub const BOOTINFO_MAGIC: u32 = 0x4E44_4F53;

/// Explicit binary layout revision of [`BootInfo`] and [`FramebufferInfo`].
///
/// Bump this whenever a field is added, removed, reordered or resized in an
/// incompatible way. It is intentionally separate from the project release
/// version.
pub const BOOT_ABI_VERSION: u32 = 2;

/// `size_of::<BootInfo>()` for [`BOOT_ABI_VERSION`].
pub const BOOTINFO_STRUCT_SIZE: u32 = 120;

/// `size_of::<FramebufferInfo>()` for [`BOOT_ABI_VERSION`].
pub const FRAMEBUFFER_INFO_SIZE: u32 = 48;

/// `size_of::<BootHeader>()`.
pub const BOOT_HEADER_SIZE: u32 = 16;

/// `FramebufferInfo.format`: Rgb / Rgbx (GOP `PixelFormat::Rgb`).
pub const FB_FORMAT_RGB: u8 = 0;
/// `FramebufferInfo.format`: Bgr / Bgrx (GOP `PixelFormat::Bgr`).
pub const FB_FORMAT_BGR: u8 = 1;
/// `FramebufferInfo.flags` bit: the bootloader drew the splash and the kernel
/// must preserve it until the interactive UI dismisses it.
pub const FB_FLAG_SPLASH_ACTIVE: u8 = 1 << 0;

/// Maximum accepted size of `\EFI\NeoDOS\boot.cfg` in bytes.
pub const BOOT_CFG_MAX_SIZE: usize = 4096;

/// First 16 bytes of [`BootInfo`]: stable header validated before anything
/// else is read.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootHeader {
    /// Must be [`BOOTINFO_MAGIC`].
    pub magic: u32,
    /// Must be [`BOOT_ABI_VERSION`].
    pub abi_version: u32,
    /// Must be [`BOOTINFO_STRUCT_SIZE`].
    pub struct_size: u32,
    /// Project release version (`0x00MMmmPP`), informational only.
    pub release_version: u32,
}

impl BootHeader {
    /// Build a header for the current ABI with the given product release code.
    pub const fn current(release_version: u32) -> Self {
        Self {
            magic: BOOTINFO_MAGIC,
            abi_version: BOOT_ABI_VERSION,
            struct_size: BOOTINFO_STRUCT_SIZE,
            release_version,
        }
    }
}

/// Framebuffer hand-off description (48 bytes, align 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramebufferInfo {
    pub base_address: u64,
    pub size: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// Bits per pixel; the renderer supports 32-bpp GOP Rgb/Bgr modes.
    pub bpp: u8,
    /// 0 = Rgb, 1 = Bgr ([`FB_FORMAT_RGB`] / [`FB_FORMAT_BGR`]).
    pub format: u8,
    /// Boot hand-off flags (bit0 = splash active).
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

/// Framebuffer hand-off used when no usable GOP is available.
pub const NO_GOP_FALLBACK: FramebufferInfo = FramebufferInfo {
    base_address: 0,
    size: 0,
    width: 800,
    height: 600,
    stride: 800,
    bpp: 0,
    format: 0,
    flags: 0,
    _reserved: [0; 5],
};

/// Boot-time hand-off structure passed by the bootloader to the kernel entry
/// point (120 bytes, align 8 for ABI v2).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootInfo {
    /// Stable validated header (magic, ABI version, struct size, release).
    pub header: BootHeader,
    pub fb_info: FramebufferInfo,
    /// Physical address of the UEFI memory map (leaked by bootloader).
    pub memory_map_addr: u64,
    /// Total memory map size in bytes.
    pub memory_map_size: u64,
    /// Size of each memory descriptor.
    pub memory_map_desc_size: u64,
    /// UEFI memory descriptor format version.
    pub memory_map_desc_version: u32,
    pub _reserved0: u32,
    /// Physical address of the NeoDOS FS image (RAM disk), 0 if absent.
    pub fs_image_addr: u64,
    /// RAM disk size in bytes.
    pub fs_image_size: u64,
    /// ACPI RSDP physical address, 0 if not found.
    pub acpi_rsdp_addr: u64,
}

// Compile-time layout assertions: any change to BootInfo or FramebufferInfo
// must deliberately update BOOT_ABI_VERSION and BOOTINFO_STRUCT_SIZE.
const _: () = {
    assert!(BOOT_HEADER_SIZE as usize == size_of::<BootHeader>());
    assert!(align_of::<BootHeader>() == 4);
    assert!(offset_of!(BootHeader, magic) == 0);
    assert!(offset_of!(BootHeader, abi_version) == 4);
    assert!(offset_of!(BootHeader, struct_size) == 8);
    assert!(offset_of!(BootHeader, release_version) == 12);

    assert!(FRAMEBUFFER_INFO_SIZE as usize == size_of::<FramebufferInfo>());
    assert!(align_of::<FramebufferInfo>() == 8);
    assert!(offset_of!(FramebufferInfo, base_address) == 0);
    assert!(offset_of!(FramebufferInfo, size) == 8);
    assert!(offset_of!(FramebufferInfo, width) == 16);
    assert!(offset_of!(FramebufferInfo, height) == 24);
    assert!(offset_of!(FramebufferInfo, stride) == 32);
    assert!(offset_of!(FramebufferInfo, bpp) == 40);
    assert!(offset_of!(FramebufferInfo, format) == 41);
    assert!(offset_of!(FramebufferInfo, flags) == 42);
    assert!(offset_of!(FramebufferInfo, _reserved) == 43);

    assert!(BOOTINFO_STRUCT_SIZE as usize == size_of::<BootInfo>());
    assert!(align_of::<BootInfo>() == 8);
    assert!(offset_of!(BootInfo, header) == 0);
    assert!(offset_of!(BootInfo, fb_info) == 16);
    assert!(offset_of!(BootInfo, memory_map_addr) == 64);
    assert!(offset_of!(BootInfo, memory_map_size) == 72);
    assert!(offset_of!(BootInfo, memory_map_desc_size) == 80);
    assert!(offset_of!(BootInfo, memory_map_desc_version) == 88);
    assert!(offset_of!(BootInfo, _reserved0) == 92);
    assert!(offset_of!(BootInfo, fs_image_addr) == 96);
    assert!(offset_of!(BootInfo, fs_image_size) == 104);
    assert!(offset_of!(BootInfo, acpi_rsdp_addr) == 112);
};

/// Reason a [`BootInfo`] header was rejected by the kernel entry validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootAbiError {
    NullPointer,
    BadMagic { found: u32 },
    UnsupportedAbiVersion { found: u32, expected: u32 },
    UnexpectedStructSize { found: u32, expected: u32 },
}

impl BootAbiError {
    /// Distinct PS/2 keyboard LED pattern used before serial is available.
    pub const fn led_pattern(self) -> u8 {
        match self {
            BootAbiError::NullPointer => 0b001,
            BootAbiError::BadMagic { .. } => 0b001,
            BootAbiError::UnsupportedAbiVersion { .. } => 0b010,
            BootAbiError::UnexpectedStructSize { .. } => 0b011,
        }
    }
}

/// Validate the stable header fields in order: magic, ABI version, size.
pub const fn validate_boot_header(header: &BootHeader) -> Result<(), BootAbiError> {
    if header.magic != BOOTINFO_MAGIC {
        return Err(BootAbiError::BadMagic {
            found: header.magic,
        });
    }
    if header.abi_version != BOOT_ABI_VERSION {
        return Err(BootAbiError::UnsupportedAbiVersion {
            found: header.abi_version,
            expected: BOOT_ABI_VERSION,
        });
    }
    if header.struct_size != BOOTINFO_STRUCT_SIZE {
        return Err(BootAbiError::UnexpectedStructSize {
            found: header.struct_size,
            expected: BOOTINFO_STRUCT_SIZE,
        });
    }
    Ok(())
}

/// Read only the 16-byte stable header from `ptr`, after a null check.
///
/// No reference is formed and no field past the header is read. The caller is
/// responsible for the pointer being readable for at least
/// [`BOOT_HEADER_SIZE`] bytes when non-null.
///
/// # Safety
///
/// `ptr` must either be null or point to readable memory of at least
/// [`BOOT_HEADER_SIZE`] bytes, aligned or not.
pub unsafe fn read_boot_header(ptr: *const BootInfo) -> Result<BootHeader, BootAbiError> {
    if ptr.is_null() {
        return Err(BootAbiError::NullPointer);
    }
    Ok(core::ptr::read_unaligned(ptr.cast::<BootHeader>()))
}

/// Validate a raw `BootInfo` pointer without forming a reference until the
/// header has been checked.
///
/// The returned reference is only created after magic, ABI version and
/// `struct_size` all match the current ABI.
///
/// # Safety
///
/// `ptr` must either be null or point to a readable `BootInfo` for the
/// current ABI. When the header is valid, the caller guarantees the full
/// [`BOOTINFO_STRUCT_SIZE`] bytes are readable.
pub unsafe fn validate_boot_ptr<'a>(ptr: *const BootInfo) -> Result<&'a BootInfo, BootAbiError> {
    let header = read_boot_header(ptr)?;
    validate_boot_header(&header)?;
    Ok(&*ptr)
}

// ---------------------------------------------------------------------------
// GOP framebuffer validation (bootloader)
// ---------------------------------------------------------------------------

/// Bootloader-side classification of the UEFI GOP pixel format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GopPixelFormat {
    Rgb,
    Bgr,
    Bitmask,
    BltOnly,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramebufferError {
    UnsupportedFormat,
    BltOnly,
    ZeroDimension,
    StrideTooSmall,
    SizeOverflow,
    NullBase,
    BufferTooSmall { needed: usize, available: usize },
}

/// Raw GOP mode description used for pure validation/tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GopModeInput {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub pixel_format: GopPixelFormat,
}

/// A GOP mode that passed format/dimension/stride/overflow validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidatedGopMode {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// [`FB_FORMAT_RGB`] or [`FB_FORMAT_BGR`].
    pub format: u8,
    /// `stride * height * 4`, computed with checked arithmetic.
    pub needed_bytes: usize,
}

impl ValidatedGopMode {
    /// Build the kernel [`FramebufferInfo`] once the base/size were validated.
    pub const fn framebuffer_info(self, base_address: u64, size: usize) -> FramebufferInfo {
        FramebufferInfo {
            base_address,
            size,
            width: self.width,
            height: self.height,
            stride: self.stride,
            bpp: 32,
            format: self.format,
            flags: 0,
            _reserved: [0; 5],
        }
    }
}

/// Validate a GOP mode without touching the framebuffer.
pub fn validate_gop_mode(
    width: usize,
    height: usize,
    stride: usize,
    pixel_format: GopPixelFormat,
) -> Result<ValidatedGopMode, FramebufferError> {
    let format = match pixel_format {
        GopPixelFormat::Rgb => FB_FORMAT_RGB,
        GopPixelFormat::Bgr => FB_FORMAT_BGR,
        GopPixelFormat::Bitmask | GopPixelFormat::Unsupported => {
            return Err(FramebufferError::UnsupportedFormat)
        }
        GopPixelFormat::BltOnly => return Err(FramebufferError::BltOnly),
    };
    if width == 0 || height == 0 {
        return Err(FramebufferError::ZeroDimension);
    }
    if stride < width {
        return Err(FramebufferError::StrideTooSmall);
    }
    let needed_bytes = match stride
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    {
        Some(bytes) => bytes,
        None => return Err(FramebufferError::SizeOverflow),
    };
    Ok(ValidatedGopMode {
        width,
        height,
        stride,
        format,
        needed_bytes,
    })
}

/// Validate the frame buffer base/size for a previously validated mode.
pub fn validate_gop_buffer(
    base_address: u64,
    capacity: usize,
    mode: ValidatedGopMode,
) -> Result<(), FramebufferError> {
    if base_address == 0 {
        return Err(FramebufferError::NullBase);
    }
    if capacity < mode.needed_bytes {
        return Err(FramebufferError::BufferTooSmall {
            needed: mode.needed_bytes,
            available: capacity,
        });
    }
    Ok(())
}

/// Pick the first supported GOP mode (used to model handle enumeration and
/// the absent-GOP fallback in host tests).
pub fn first_supported_mode(modes: &[GopModeInput]) -> Option<ValidatedGopMode> {
    modes
        .iter()
        .find_map(|m| validate_gop_mode(m.width, m.height, m.stride, m.pixel_format).ok())
}

// ---------------------------------------------------------------------------
// Kernel ELF boot ABI marker
// ---------------------------------------------------------------------------

/// ELF section carrying the kernel's required boot ABI marker.
pub const KERNEL_BOOT_MARKER_SECTION: &str = ".neodos.boot";
/// Magic bytes at the start of the `.neodos.boot` section.
pub const KERNEL_BOOT_MARKER_MAGIC: [u8; 8] = *b"NDOSABI\0";
/// Size in bytes of [`BootAbiMarker`].
pub const KERNEL_BOOT_MARKER_SIZE: usize = 16;

/// Marker embedded in the kernel image so the bootloader can reject an
/// incompatible kernel before jumping to it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootAbiMarker {
    pub magic: [u8; 8],
    pub abi_version: u32,
    pub struct_size: u32,
}

impl BootAbiMarker {
    pub const fn current() -> Self {
        Self {
            magic: KERNEL_BOOT_MARKER_MAGIC,
            abi_version: BOOT_ABI_VERSION,
            struct_size: BOOTINFO_STRUCT_SIZE,
        }
    }

    pub fn validate(&self) -> Result<(), MarkerError> {
        if self.magic != KERNEL_BOOT_MARKER_MAGIC {
            return Err(MarkerError::BadMagic);
        }
        if self.abi_version != BOOT_ABI_VERSION {
            return Err(MarkerError::UnsupportedAbiVersion {
                found: self.abi_version,
                expected: BOOT_ABI_VERSION,
            });
        }
        if self.struct_size != BOOTINFO_STRUCT_SIZE {
            return Err(MarkerError::UnexpectedStructSize {
                found: self.struct_size,
                expected: BOOTINFO_STRUCT_SIZE,
            });
        }
        Ok(())
    }
}

/// Kernel-side constant placed in the `.neodos.boot` ELF section.
pub const KERNEL_BOOT_MARKER: BootAbiMarker = BootAbiMarker::current();

const _: () = {
    assert!(size_of::<BootAbiMarker>() == KERNEL_BOOT_MARKER_SIZE);
    assert!(align_of::<BootAbiMarker>() == 4);
    assert!(offset_of!(BootAbiMarker, magic) == 0);
    assert!(offset_of!(BootAbiMarker, abi_version) == 8);
    assert!(offset_of!(BootAbiMarker, struct_size) == 12);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerError {
    InvalidElf,
    MissingMarker,
    InvalidMarkerSize { found: usize },
    BadMagic,
    UnsupportedAbiVersion { found: u32, expected: u32 },
    UnexpectedStructSize { found: u32, expected: u32 },
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let bytes: [u8; 2] = data.get(off..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let bytes: [u8; 4] = data.get(off..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let bytes: [u8; 8] = data.get(off..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn section_bytes<'a>(
    elf: &'a [u8],
    shoff: u64,
    shentsize: usize,
    index: usize,
) -> Option<&'a [u8]> {
    let header_off = usize::try_from(shoff)
        .ok()?
        .checked_add(index.checked_mul(shentsize)?)?;
    let header_end = header_off.checked_add(64)?;
    let header = elf.get(header_off..header_end)?;
    let offset = usize::try_from(read_u64_le(header, 24)?).ok()?;
    let size = usize::try_from(read_u64_le(header, 32)?).ok()?;
    let end = offset.checked_add(size)?;
    elf.get(offset..end)
}

/// Parse the ELF64 section header table and validate the `.neodos.boot`
/// section marker required from every kernel image.
pub fn validate_kernel_elf_marker(elf: &[u8]) -> Result<BootAbiMarker, MarkerError> {
    if elf.len() < 64 || &elf[0..4] != b"\x7fELF" || elf[4] != 2 || elf[5] != 1 {
        return Err(MarkerError::InvalidElf);
    }
    let shoff = read_u64_le(elf, 40).ok_or(MarkerError::InvalidElf)?;
    let shentsize = read_u16_le(elf, 58).ok_or(MarkerError::InvalidElf)? as usize;
    let shnum = read_u16_le(elf, 60).ok_or(MarkerError::InvalidElf)? as usize;
    let shstrndx = read_u16_le(elf, 62).ok_or(MarkerError::InvalidElf)? as usize;
    if shentsize < 64 || shnum == 0 || shstrndx >= shnum {
        return Err(MarkerError::InvalidElf);
    }
    let strtab = section_bytes(elf, shoff, shentsize, shstrndx).ok_or(MarkerError::InvalidElf)?;
    for index in 0..shnum {
        let header_off = usize::try_from(shoff)
            .ok()
            .and_then(|base| base.checked_add(index.checked_mul(shentsize)?))
            .ok_or(MarkerError::InvalidElf)?;
        let header_end = header_off.checked_add(64).ok_or(MarkerError::InvalidElf)?;
        let header = elf
            .get(header_off..header_end)
            .ok_or(MarkerError::InvalidElf)?;
        let name_off = read_u32_le(header, 0).ok_or(MarkerError::InvalidElf)? as usize;
        let name_tail = strtab.get(name_off..).ok_or(MarkerError::InvalidElf)?;
        let name_end = match name_tail.iter().position(|&b| b == 0) {
            Some(pos) => pos,
            None => return Err(MarkerError::InvalidElf),
        };
        let name = &name_tail[..name_end];
        if name != KERNEL_BOOT_MARKER_SECTION.as_bytes() {
            continue;
        }
        let marker_bytes =
            section_bytes(elf, shoff, shentsize, index).ok_or(MarkerError::InvalidElf)?;
        if marker_bytes.len() < KERNEL_BOOT_MARKER_SIZE {
            return Err(MarkerError::InvalidMarkerSize {
                found: marker_bytes.len(),
            });
        }
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&marker_bytes[0..8]);
        let marker = BootAbiMarker {
            magic,
            abi_version: read_u32_le(marker_bytes, 8).ok_or(MarkerError::InvalidElf)?,
            struct_size: read_u32_le(marker_bytes, 12).ok_or(MarkerError::InvalidElf)?,
        };
        marker.validate()?;
        return Ok(marker);
    }
    Err(MarkerError::MissingMarker)
}

// ---------------------------------------------------------------------------
// boot.cfg parser
// ---------------------------------------------------------------------------

/// Parsed `\EFI\NeoDOS\boot.cfg` switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootConfig {
    /// Show the graphical boot splash (default: true).
    pub splash: bool,
    /// Verbose graphical boot output (default: false).
    pub verbose: bool,
}

impl Default for BootConfig {
    fn default() -> Self {
        BootConfig {
            splash: true,
            verbose: false,
        }
    }
}

impl BootConfig {
    /// Splash is actually eligible only in normal (non-verbose) mode.
    pub fn splash_enabled(self) -> bool {
        self.splash && !self.verbose
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootConfigError {
    TooLarge { size: usize, max: usize },
    InvalidUtf8,
}

/// Result of parsing `boot.cfg`, including the number of ignored malformed or
/// unknown lines so the bootloader can emit a warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedBootConfig {
    pub config: BootConfig,
    pub warnings: u16,
}

fn parse_bool(value: &str) -> Option<bool> {
    let v = value.trim().trim_matches('"').trim_matches('\'');
    if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
        || v.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
        || v.eq_ignore_ascii_case("off")
    {
        Some(false)
    } else {
        None
    }
}

/// Parse a `boot.cfg` payload with checked limits and UTF-8 validation.
///
/// Unknown keys, malformed lines and invalid values are ignored and counted in
/// [`ParsedBootConfig::warnings`]; they never prevent booting. An empty file,
/// comments and blank lines yield defaults.
pub fn parse_boot_config(bytes: &[u8]) -> Result<ParsedBootConfig, BootConfigError> {
    if bytes.len() > BOOT_CFG_MAX_SIZE {
        return Err(BootConfigError::TooLarge {
            size: bytes.len(),
            max: BOOT_CFG_MAX_SIZE,
        });
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = core::str::from_utf8(bytes).map_err(|_| BootConfigError::InvalidUtf8)?;

    let mut config = BootConfig::default();
    let mut warnings: u16 = 0;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warnings = warnings.saturating_add(1);
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            warnings = warnings.saturating_add(1);
            continue;
        }
        let Some(flag) = parse_bool(value) else {
            warnings = warnings.saturating_add(1);
            continue;
        };
        if key.eq_ignore_ascii_case("VERBOSE") || key.eq_ignore_ascii_case("VERBOSEBOOT") {
            config.verbose = flag;
        } else if key.eq_ignore_ascii_case("SPLASH")
            || key.eq_ignore_ascii_case("BOOTSPLASH")
            || key.eq_ignore_ascii_case("SPLASHSCREEN")
        {
            config.splash = flag;
        } else {
            warnings = warnings.saturating_add(1);
        }
    }
    Ok(ParsedBootConfig { config, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn layout_sizes_and_offsets_are_fixed() {
        assert_eq!(size_of::<BootHeader>(), 16);
        assert_eq!(align_of::<BootHeader>(), 4);
        assert_eq!(size_of::<FramebufferInfo>(), 48);
        assert_eq!(align_of::<FramebufferInfo>(), 8);
        assert_eq!(size_of::<BootInfo>(), 120);
        assert_eq!(align_of::<BootInfo>(), 8);
        assert_eq!(size_of::<BootInfo>(), BOOTINFO_STRUCT_SIZE as usize);
        assert_eq!(size_of::<FramebufferInfo>(), FRAMEBUFFER_INFO_SIZE as usize);

        assert_eq!(offset_of!(BootInfo, header), 0);
        assert_eq!(offset_of!(BootInfo, fb_info), 16);
        assert_eq!(offset_of!(BootInfo, memory_map_addr), 64);
        assert_eq!(offset_of!(BootInfo, memory_map_size), 72);
        assert_eq!(offset_of!(BootInfo, memory_map_desc_size), 80);
        assert_eq!(offset_of!(BootInfo, memory_map_desc_version), 88);
        assert_eq!(offset_of!(BootInfo, fs_image_addr), 96);
        assert_eq!(offset_of!(BootInfo, fs_image_size), 104);
        assert_eq!(offset_of!(BootInfo, acpi_rsdp_addr), 112);

        assert_eq!(offset_of!(FramebufferInfo, base_address), 0);
        assert_eq!(offset_of!(FramebufferInfo, size), 8);
        assert_eq!(offset_of!(FramebufferInfo, width), 16);
        assert_eq!(offset_of!(FramebufferInfo, height), 24);
        assert_eq!(offset_of!(FramebufferInfo, stride), 32);
        assert_eq!(offset_of!(FramebufferInfo, bpp), 40);
        assert_eq!(offset_of!(FramebufferInfo, format), 41);
        assert_eq!(offset_of!(FramebufferInfo, flags), 42);
        assert_eq!(offset_of!(FramebufferInfo, _reserved), 43);
    }

    #[test]
    fn valid_header_is_accepted() {
        let header = BootHeader::current(0x3900);
        assert_eq!(validate_boot_header(&header), Ok(()));
    }

    #[test]
    fn header_rejects_bad_magic_version_and_size() {
        let mut h = BootHeader::current(0);
        h.magic = 0xDEAD_BEEF;
        assert!(matches!(
            validate_boot_header(&h),
            Err(BootAbiError::BadMagic { .. })
        ));
        let mut h = BootHeader::current(0);
        h.abi_version = BOOT_ABI_VERSION - 1;
        assert!(matches!(
            validate_boot_header(&h),
            Err(BootAbiError::UnsupportedAbiVersion { .. })
        ));
        let mut h = BootHeader::current(0);
        h.struct_size += 8;
        assert!(matches!(
            validate_boot_header(&h),
            Err(BootAbiError::UnexpectedStructSize { .. })
        ));
        // Magic is checked before ABI version and size.
        let mut h = BootHeader::current(0);
        h.magic = 0;
        h.abi_version = 99;
        h.struct_size = 0;
        assert!(matches!(
            validate_boot_header(&h),
            Err(BootAbiError::BadMagic { .. })
        ));
    }

    fn valid_boot_info() -> BootInfo {
        BootInfo {
            header: BootHeader::current(0x3900),
            fb_info: FramebufferInfo {
                base_address: 0x1000,
                size: 8 * 2 * 4,
                width: 8,
                height: 2,
                stride: 8,
                bpp: 32,
                format: FB_FORMAT_BGR,
                flags: 0,
                _reserved: [0; 5],
            },
            memory_map_addr: 0x2000,
            memory_map_size: 64,
            memory_map_desc_size: 16,
            memory_map_desc_version: 1,
            _reserved0: 0,
            fs_image_addr: 0x3000,
            fs_image_size: 0x1000,
            acpi_rsdp_addr: 0x4000,
        }
    }

    #[test]
    fn boot_ptr_validation_accepts_valid_and_rejects_incompatible() {
        let info = valid_boot_info();
        let ptr: *const BootInfo = &info;
        unsafe {
            let ok = validate_boot_ptr(ptr).unwrap();
            assert_eq!(ok.header.release_version, 0x3900);
            assert_eq!(ok.fb_info.width, 8);
        }
        assert_eq!(
            unsafe { validate_boot_ptr(core::ptr::null()) },
            Err(BootAbiError::NullPointer)
        );

        let mut bad = info;
        bad.header.abi_version = BOOT_ABI_VERSION + 1;
        assert!(matches!(
            unsafe { validate_boot_ptr(&bad as *const BootInfo) },
            Err(BootAbiError::UnsupportedAbiVersion { .. })
        ));
        let mut bad = info;
        bad.header.struct_size = 104;
        assert!(matches!(
            unsafe { validate_boot_ptr(&bad as *const BootInfo) },
            Err(BootAbiError::UnexpectedStructSize { .. })
        ));
    }

    #[test]
    fn release_version_mismatch_is_not_an_abi_error() {
        let mut info = valid_boot_info();
        info.header.release_version = 0x1234;
        assert!(unsafe { validate_boot_ptr(&info as *const BootInfo) }.is_ok());
    }

    #[test]
    fn framebuffer_validation_accepts_rgb_and_bgr() {
        for (fmt, code) in [
            (GopPixelFormat::Rgb, FB_FORMAT_RGB),
            (GopPixelFormat::Bgr, FB_FORMAT_BGR),
        ] {
            let mode = validate_gop_mode(640, 480, 640, fmt).unwrap();
            assert_eq!(mode.format, code);
            assert_eq!(mode.needed_bytes, 640 * 480 * 4);
            assert_eq!(validate_gop_buffer(0x1000, 640 * 480 * 4, mode), Ok(()));
            let fb = mode.framebuffer_info(0x1000, 640 * 480 * 4);
            assert!(fb.is_valid());
            assert_eq!(fb.bpp, 32);
            assert_eq!(fb.format, code);
        }
    }

    #[test]
    fn framebuffer_validation_rejects_unsupported_formats() {
        assert_eq!(
            validate_gop_mode(800, 600, 800, GopPixelFormat::Bitmask),
            Err(FramebufferError::UnsupportedFormat)
        );
        assert_eq!(
            validate_gop_mode(800, 600, 800, GopPixelFormat::BltOnly),
            Err(FramebufferError::BltOnly)
        );
        assert_eq!(
            validate_gop_mode(800, 600, 800, GopPixelFormat::Unsupported),
            Err(FramebufferError::UnsupportedFormat)
        );
    }

    #[test]
    fn framebuffer_validation_rejects_bad_geometry_and_overflow() {
        assert_eq!(
            validate_gop_mode(0, 600, 800, GopPixelFormat::Rgb),
            Err(FramebufferError::ZeroDimension)
        );
        assert_eq!(
            validate_gop_mode(800, 0, 800, GopPixelFormat::Rgb),
            Err(FramebufferError::ZeroDimension)
        );
        assert_eq!(
            validate_gop_mode(800, 600, 799, GopPixelFormat::Rgb),
            Err(FramebufferError::StrideTooSmall)
        );
        assert_eq!(
            validate_gop_mode(usize::MAX, 2, usize::MAX, GopPixelFormat::Rgb),
            Err(FramebufferError::SizeOverflow)
        );
        assert_eq!(
            validate_gop_mode(1 << 32, 1 << 32, 1 << 32, GopPixelFormat::Rgb),
            Err(FramebufferError::SizeOverflow)
        );
    }

    #[test]
    fn framebuffer_validation_rejects_null_base_and_small_buffer() {
        let mode = validate_gop_mode(8, 2, 8, GopPixelFormat::Rgb).unwrap();
        assert_eq!(
            validate_gop_buffer(0, 64, mode),
            Err(FramebufferError::NullBase)
        );
        assert_eq!(
            validate_gop_buffer(0x1000, 63, mode),
            Err(FramebufferError::BufferTooSmall {
                needed: 64,
                available: 63
            })
        );
        assert_eq!(validate_gop_buffer(0x1000, 64, mode), Ok(()));
    }

    #[test]
    fn gop_mode_selection_handles_absent_and_invalid_handles() {
        let none: [GopModeInput; 0] = [];
        assert_eq!(first_supported_mode(&none), None);
        assert!(!NO_GOP_FALLBACK.is_valid());
        let modes = [
            GopModeInput {
                width: 800,
                height: 600,
                stride: 800,
                pixel_format: GopPixelFormat::BltOnly,
            },
            GopModeInput {
                width: 800,
                height: 600,
                stride: 800,
                pixel_format: GopPixelFormat::Bitmask,
            },
            GopModeInput {
                width: 800,
                height: 600,
                stride: 800,
                pixel_format: GopPixelFormat::Bgr,
            },
        ];
        let chosen = first_supported_mode(&modes).unwrap();
        assert_eq!(chosen.format, FB_FORMAT_BGR);
    }

    #[test]
    fn framebuffer_info_validity_edges() {
        let mut fb = NO_GOP_FALLBACK;
        assert!(!fb.is_valid());
        fb = valid_boot_info().fb_info;
        assert!(fb.is_valid());
        fb.base_address = 0;
        assert!(!fb.is_valid());
        fb.base_address = 0x1000;
        fb.size = 0;
        assert!(!fb.is_valid());
        fb.size = usize::MAX;
        fb.format = 2;
        assert!(!fb.is_valid());
        fb.format = FB_FORMAT_RGB;
        assert!(fb.is_valid());
        fb.stride = usize::MAX;
        assert!(!fb.is_valid());
    }

    fn build_elf_with_section(section_name: &str, section_data: &[u8]) -> std::vec::Vec<u8> {
        // Minimal ELF64 little-endian with section header table at 64 and
        // sections: null, .shstrtab, requested section.
        let mut shstrtab = std::vec::Vec::new();
        shstrtab.push(0);
        shstrtab.extend_from_slice(b".shstrtab\0");
        let name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(section_name.as_bytes());
        shstrtab.push(0);
        let shoff = 64usize;
        let shentsize = 64usize;
        let shnum = 3usize;
        let strtab_off = shoff + shentsize * shnum;
        let data_off = (strtab_off + shstrtab.len() + 15) & !15;
        let total = data_off + section_data.len();
        let mut elf = std::vec![0u8; total];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; // ELFCLASS64
        elf[5] = 1; // ELFDATA2LSB
        elf[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
        elf[58..60].copy_from_slice(&(shentsize as u16).to_le_bytes());
        elf[60..62].copy_from_slice(&(shnum as u16).to_le_bytes());
        elf[62..64].copy_from_slice(&1u16.to_le_bytes());

        // Section 1: .shstrtab (offset into shstrtab: 1).
        let s1 = shoff + shentsize;
        elf[s1..s1 + 4].copy_from_slice(&1u32.to_le_bytes());
        elf[s1 + 24..s1 + 32].copy_from_slice(&(strtab_off as u64).to_le_bytes());
        elf[s1 + 32..s1 + 40].copy_from_slice(&(shstrtab.len() as u64).to_le_bytes());
        // Section 2: requested section name.
        let s2 = shoff + shentsize * 2;
        elf[s2..s2 + 4].copy_from_slice(&name_off.to_le_bytes());
        elf[s2 + 24..s2 + 32].copy_from_slice(&(data_off as u64).to_le_bytes());
        elf[s2 + 32..s2 + 40].copy_from_slice(&(section_data.len() as u64).to_le_bytes());

        elf[strtab_off..strtab_off + shstrtab.len()].copy_from_slice(&shstrtab);
        elf[data_off..data_off + section_data.len()].copy_from_slice(section_data);
        elf
    }

    fn marker_bytes(marker: BootAbiMarker) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&marker.magic);
        out[8..12].copy_from_slice(&marker.abi_version.to_le_bytes());
        out[12..16].copy_from_slice(&marker.struct_size.to_le_bytes());
        out
    }

    #[test]
    fn elf_marker_validation_accepts_current_kernel_marker() {
        let elf = build_elf_with_section(".neodos.boot", &marker_bytes(KERNEL_BOOT_MARKER));
        assert_eq!(validate_kernel_elf_marker(&elf), Ok(KERNEL_BOOT_MARKER));
        assert_eq!(KERNEL_BOOT_MARKER.validate(), Ok(()));
    }

    #[test]
    fn elf_marker_validation_rejects_old_or_missing_kernel() {
        let old = BootAbiMarker {
            abi_version: BOOT_ABI_VERSION - 1,
            ..BootAbiMarker::current()
        };
        let elf = build_elf_with_section(".neodos.boot", &marker_bytes(old));
        assert!(matches!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::UnsupportedAbiVersion { .. })
        ));
        let elf = build_elf_with_section(".other", &marker_bytes(KERNEL_BOOT_MARKER));
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::MissingMarker)
        );
        let mut bad_size = BootAbiMarker::current();
        bad_size.struct_size = 104;
        let elf = build_elf_with_section(".neodos.boot", &marker_bytes(bad_size));
        assert!(matches!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::UnexpectedStructSize { .. })
        ));
        let elf = build_elf_with_section(".neodos.boot", &[0u8; 8]);
        assert!(matches!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::InvalidMarkerSize { .. })
        ));
        assert_eq!(
            validate_kernel_elf_marker(b"not an elf"),
            Err(MarkerError::InvalidElf)
        );
        assert_eq!(
            validate_kernel_elf_marker(&[0u8; 64]),
            Err(MarkerError::InvalidElf)
        );
    }

    #[test]
    fn boot_config_defaults_and_comments() {
        let parsed = parse_boot_config(b"").unwrap();
        assert_eq!(parsed.config, BootConfig::default());
        assert!(parsed.config.splash_enabled());
        let parsed = parse_boot_config(b"\n# comment\n; other\n   \n").unwrap();
        assert_eq!(parsed.config, BootConfig::default());
        assert_eq!(parsed.warnings, 0);
    }

    #[test]
    fn boot_config_keys_bools_quotes_case_and_crlf() {
        let parsed = parse_boot_config(b"verbose = \"YeS\"\r\nSplash='OFF'\r\n").unwrap();
        assert!(parsed.config.verbose);
        assert!(!parsed.config.splash);
        assert!(!parsed.config.splash_enabled());
        assert_eq!(parsed.warnings, 0);
        let parsed = parse_boot_config(b"VERBOSEBOOT=on\nBOOTSPLASH=no\n").unwrap();
        assert!(parsed.config.verbose);
        assert!(!parsed.config.splash);
        let parsed = parse_boot_config(b"SPLASHSCREEN=0\nVERBOSE=1\n").unwrap();
        assert_eq!(
            parsed.config,
            BootConfig {
                splash: false,
                verbose: true
            }
        );
    }

    #[test]
    fn boot_config_bom_crlf_and_duplicates() {
        let parsed =
            parse_boot_config(b"\xEF\xBB\xBFVERBOSE=1\r\nVERBOSE=0\r\nSPLASH=0\r\nSPLASH=1\r\n")
                .unwrap();
        assert_eq!(parsed.config, BootConfig::default());
        assert_eq!(parsed.warnings, 0);
    }

    #[test]
    fn boot_config_malformed_unknown_and_invalid_values_warn() {
        let parsed =
            parse_boot_config(b"NO_EQUALS\n=1\nUNKNOWN=1\nVERBOSE=maybe\nSPLASH=1\n").unwrap();
        assert_eq!(parsed.config.splash, true);
        assert_eq!(parsed.config.verbose, false);
        assert_eq!(parsed.warnings, 4);
    }

    #[test]
    fn boot_config_rejects_invalid_utf8() {
        assert_eq!(
            parse_boot_config(b"VERBOSE=1\n\xFF\xFE"),
            Err(BootConfigError::InvalidUtf8)
        );
    }

    #[test]
    fn boot_config_enforces_exact_max_and_rejects_oversize() {
        let mut exact = std::vec![b'#'; BOOT_CFG_MAX_SIZE];
        exact[BOOT_CFG_MAX_SIZE - 1] = b'\n';
        let parsed = parse_boot_config(&exact).unwrap();
        assert_eq!(parsed.config, BootConfig::default());

        let over = std::vec![b'#'; BOOT_CFG_MAX_SIZE + 1];
        assert_eq!(
            parse_boot_config(&over),
            Err(BootConfigError::TooLarge {
                size: BOOT_CFG_MAX_SIZE + 1,
                max: BOOT_CFG_MAX_SIZE
            })
        );
    }
}
