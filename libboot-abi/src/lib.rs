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

pub mod slot;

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
        if self.base_address == 0
            || self.base_address & 3 != 0
            || self.width == 0
            || self.height == 0
        {
            return false;
        }
        if self.bpp != 32 || (self.format != FB_FORMAT_RGB && self.format != FB_FORMAT_BGR) {
            return false;
        }
        let Some(size_u64) = u64::try_from(self.size).ok() else {
            return false;
        };
        if self.base_address.checked_add(size_u64).is_none() {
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
    MisalignedPointer { address: usize, align: usize },
    TruncatedHeader { found: usize, expected: usize },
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
            BootAbiError::MisalignedPointer { .. } => 0b100,
            BootAbiError::TruncatedHeader { .. } => 0b101,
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

/// Validate a raw header byte slice without forming any typed reference.
///
/// Rejects truncated buffers instead of reading past the slice. Useful for
/// host tests and defensive callers that already have a length-bounded view.
pub fn validate_boot_header_bytes(bytes: &[u8]) -> Result<BootHeader, BootAbiError> {
    let raw = bytes
        .get(..BOOT_HEADER_SIZE as usize)
        .ok_or(BootAbiError::TruncatedHeader {
            found: bytes.len(),
            expected: BOOT_HEADER_SIZE as usize,
        })?;
    let truncated = || BootAbiError::TruncatedHeader {
        found: bytes.len(),
        expected: BOOT_HEADER_SIZE as usize,
    };
    let header = BootHeader {
        magic: read_u32_le(raw, 0).ok_or_else(truncated)?,
        abi_version: read_u32_le(raw, 4).ok_or_else(truncated)?,
        struct_size: read_u32_le(raw, 8).ok_or_else(truncated)?,
        release_version: read_u32_le(raw, 12).ok_or_else(truncated)?,
    };
    validate_boot_header(&header)?;
    Ok(header)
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
/// header has been checked and the pointer alignment verified.
///
/// The returned reference is only created after magic, ABI version and
/// `struct_size` all match the current ABI and `ptr` is aligned for
/// [`BootInfo`]. A misaligned pointer is rejected before any dereference.
///
/// # Safety
///
/// `ptr` must either be null or point to readable memory of at least
/// [`BOOT_HEADER_SIZE`] bytes. When the header is valid, the caller guarantees
/// the full [`BOOTINFO_STRUCT_SIZE`] bytes are readable. The pointer does not
/// need to be aligned to be rejected safely; a misaligned pointer never forms
/// a typed reference.
pub unsafe fn validate_boot_ptr<'a>(ptr: *const BootInfo) -> Result<&'a BootInfo, BootAbiError> {
    if ptr.is_null() {
        return Err(BootAbiError::NullPointer);
    }
    let align = align_of::<BootInfo>();
    if (ptr as usize) % align != 0 {
        return Err(BootAbiError::MisalignedPointer {
            address: ptr as usize,
            align,
        });
    }
    let header = read_boot_header(ptr)?;
    validate_boot_header(&header)?;
    Ok(&*ptr)
}

// ---------------------------------------------------------------------------
// GOP framebuffer validation (bootloader)
// ---------------------------------------------------------------------------

/// Raw UEFI GOP `PixelFormat` discriminants (`PIXEL_*`).
pub const GOP_PIXEL_FORMAT_RGB: u32 = 0;
pub const GOP_PIXEL_FORMAT_BGR: u32 = 1;
pub const GOP_PIXEL_FORMAT_BITMASK: u32 = 2;
pub const GOP_PIXEL_FORMAT_BLT_ONLY: u32 = 3;

/// Bootloader-side classification of the UEFI GOP pixel format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GopPixelFormat {
    Rgb,
    Bgr,
    Bitmask,
    BltOnly,
    Unsupported,
}

/// Safely classify the raw 32-bit GOP pixel-format field.
///
/// `uefi` 0.37's `ModeInfo::pixel_format()` is a Rust enum conversion that
/// panics (`invalid pixel format`) when firmware supplies an out-of-range
/// discriminant. The bootloader reads the raw u32 from the GOP mode structure
/// and classifies it here instead, so corrupt/unknown firmware data becomes
/// [`GopPixelFormat::Unsupported`] and is rejected without panicking.
pub fn gop_pixel_format_from_raw(raw: u32) -> GopPixelFormat {
    match raw {
        GOP_PIXEL_FORMAT_RGB => GopPixelFormat::Rgb,
        GOP_PIXEL_FORMAT_BGR => GopPixelFormat::Bgr,
        GOP_PIXEL_FORMAT_BITMASK => GopPixelFormat::Bitmask,
        GOP_PIXEL_FORMAT_BLT_ONLY => GopPixelFormat::BltOnly,
        _ => GopPixelFormat::Unsupported,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramebufferError {
    UnsupportedFormat,
    BltOnly,
    ZeroDimension,
    StrideTooSmall,
    SizeOverflow,
    AddressOverflow,
    NullBase,
    MisalignedBase,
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
    // Check both the visible pixels and the full stride row count so neither
    // width * height * 4 nor stride * height * 4 can overflow.
    if width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .is_none()
    {
        return Err(FramebufferError::SizeOverflow);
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
///
/// Rejects a null base, a buffer smaller than the validated mode and any
/// address arithmetic overflow (`base + needed_bytes` or `base + capacity`).
pub fn validate_gop_buffer(
    base_address: u64,
    capacity: usize,
    mode: ValidatedGopMode,
) -> Result<(), FramebufferError> {
    if base_address == 0 {
        return Err(FramebufferError::NullBase);
    }
    if base_address & 3 != 0 {
        return Err(FramebufferError::MisalignedBase);
    }
    let needed_u64 =
        u64::try_from(mode.needed_bytes).map_err(|_| FramebufferError::SizeOverflow)?;
    if base_address.checked_add(needed_u64).is_none() {
        return Err(FramebufferError::AddressOverflow);
    }
    if capacity < mode.needed_bytes {
        return Err(FramebufferError::BufferTooSmall {
            needed: mode.needed_bytes,
            available: capacity,
        });
    }
    let capacity_u64 = u64::try_from(capacity).map_err(|_| FramebufferError::SizeOverflow)?;
    if base_address.checked_add(capacity_u64).is_none() {
        return Err(FramebufferError::AddressOverflow);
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
    UnsupportedClass { found: u8 },
    UnsupportedData { found: u8 },
    UnsupportedMachine { found: u16 },
    InvalidProgramHeaderTable,
    InvalidProgramHeaderSize { found: u16 },
    SegmentOutOfBounds { index: usize },
    SegmentOverflow { index: usize },
    SegmentMisaligned { index: usize },
    EntryOutOfBounds,
    EntryNotExecutable,
    EntryNotFileBacked,
    SegmentsOverlap { first: usize, second: usize },
    SegmentNotIdentity { index: usize },
    InvalidSegment { index: usize },
    InvalidSegmentFlags { index: usize, flags: u32 },
    InvalidElfType { found: u16 },
    LoadRangeOutOfBounds,
    TooManyProgramHeaders { found: u16 },
    MissingMarker,
    InvalidMarkerSize { found: usize },
    BadMagic,
    UnsupportedAbiVersion { found: u32, expected: u32 },
    UnexpectedStructSize { found: u32, expected: u32 },
}

/// ELF header constants used to validate the kernel image architecture and
/// program headers before loading it.
pub const ELF_MAGIC: [u8; 4] = *b"\x7fELF";
pub const ELF_CLASS_64: u8 = 2;
pub const ELF_DATA_LSB: u8 = 1;
pub const ELF_MACHINE_X86_64: u16 = 0x3e;
/// `size_of::<Elf64_Ehdr>()`.
pub const ELF64_EHDR_SIZE: usize = 64;
/// `size_of::<Elf64_Phdr>()`.
pub const ELF64_PHDR_SIZE: usize = 56;
/// ELF program header type for loadable segments.
pub const PT_LOAD: u32 = 1;
/// ELF executable image type (`ET_EXEC`).
pub const ELF_TYPE_EXEC: u16 = 2;
/// Kernel load-range bounds enforced before UEFI allocation.
pub const KERNEL_LOAD_MIN: u64 = 0x10_0000;
pub const KERNEL_LOAD_MAX: u64 = 0x1_0000_0000;
const ELF64_MAX_PROGRAM_HEADERS: u16 = 256;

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

#[derive(Clone, Copy, Debug)]
struct ElfHeaderInfo {
    entry: u64,
    ph_offset: u64,
    ph_entry_size: u16,
    ph_count: u16,
    sh_offset: u64,
    sh_entry_size: u16,
    sh_count: u16,
    sh_str_index: u16,
}

fn parse_elf_header(elf: &[u8]) -> Result<ElfHeaderInfo, MarkerError> {
    if elf.len() < ELF64_EHDR_SIZE || elf.get(0..4) != Some(&ELF_MAGIC[..]) {
        return Err(MarkerError::InvalidElf);
    }
    let class = *elf.get(4).ok_or(MarkerError::InvalidElf)?;
    if class != ELF_CLASS_64 {
        return Err(MarkerError::UnsupportedClass { found: class });
    }
    let data = *elf.get(5).ok_or(MarkerError::InvalidElf)?;
    if data != ELF_DATA_LSB {
        return Err(MarkerError::UnsupportedData { found: data });
    }
    let machine = read_u16_le(elf, 18).ok_or(MarkerError::InvalidElf)?;
    if machine != ELF_MACHINE_X86_64 {
        return Err(MarkerError::UnsupportedMachine { found: machine });
    }
    let elf_type = read_u16_le(elf, 16).ok_or(MarkerError::InvalidElf)?;
    if elf_type != ELF_TYPE_EXEC {
        return Err(MarkerError::InvalidElfType { found: elf_type });
    }
    Ok(ElfHeaderInfo {
        entry: read_u64_le(elf, 24).ok_or(MarkerError::InvalidElf)?,
        ph_offset: read_u64_le(elf, 32).ok_or(MarkerError::InvalidElf)?,
        sh_offset: read_u64_le(elf, 40).ok_or(MarkerError::InvalidElf)?,
        ph_entry_size: read_u16_le(elf, 54).ok_or(MarkerError::InvalidElf)?,
        ph_count: read_u16_le(elf, 56).ok_or(MarkerError::InvalidElf)?,
        sh_entry_size: read_u16_le(elf, 58).ok_or(MarkerError::InvalidElf)?,
        sh_count: read_u16_le(elf, 60).ok_or(MarkerError::InvalidElf)?,
        sh_str_index: read_u16_le(elf, 62).ok_or(MarkerError::InvalidElf)?,
    })
}

/// One validated `PT_LOAD` segment of a [`KernelElf`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElfLoadSegment {
    pub vaddr: u64,
    pub paddr: u64,
    pub memsz: u64,
    pub offset: u64,
    pub filesz: u64,
    pub flags: u32,
}

fn read_load_segment(
    data: &[u8],
    ph_offset: usize,
    ph_size: usize,
    index: usize,
) -> Result<Option<ElfLoadSegment>, MarkerError> {
    let header_off = index
        .checked_mul(ph_size)
        .and_then(|off| ph_offset.checked_add(off))
        .ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let header_end = header_off
        .checked_add(ELF64_PHDR_SIZE)
        .ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let ph = data
        .get(header_off..header_end)
        .ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let p_type = read_u32_le(ph, 0).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    if p_type != PT_LOAD {
        return Ok(None);
    }
    let flags = read_u32_le(ph, 4).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let offset = read_u64_le(ph, 8).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let vaddr = read_u64_le(ph, 16).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let paddr = read_u64_le(ph, 24).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let filesz = read_u64_le(ph, 32).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let memsz = read_u64_le(ph, 40).ok_or(MarkerError::InvalidProgramHeaderTable)?;
    let align = read_u64_le(ph, 48).ok_or(MarkerError::InvalidProgramHeaderTable)?;

    if memsz == 0 {
        return Err(MarkerError::InvalidSegment { index });
    }
    if flags & !0x7 != 0 {
        return Err(MarkerError::InvalidSegmentFlags { index, flags });
    }
    if flags & 0x3 == 0x3 {
        // No writable+executable kernel segment (W^X).
        return Err(MarkerError::InvalidSegmentFlags { index, flags });
    }
    if filesz > memsz {
        return Err(MarkerError::SegmentOutOfBounds { index });
    }
    let file_end = offset
        .checked_add(filesz)
        .ok_or(MarkerError::SegmentOverflow { index })?;
    let data_len = u64::try_from(data.len()).map_err(|_| MarkerError::InvalidElf)?;
    if file_end > data_len {
        return Err(MarkerError::SegmentOutOfBounds { index });
    }
    if vaddr.checked_add(memsz).is_none() {
        return Err(MarkerError::SegmentOverflow { index });
    }
    if paddr != vaddr {
        return Err(MarkerError::SegmentNotIdentity { index });
    }
    if align > 1 {
        if !align.is_power_of_two() {
            return Err(MarkerError::SegmentMisaligned { index });
        }
        if vaddr % align != offset % align {
            return Err(MarkerError::SegmentMisaligned { index });
        }
    }
    Ok(Some(ElfLoadSegment {
        vaddr,
        paddr,
        memsz,
        offset,
        filesz,
        flags,
    }))
}

/// Validated ELF64 x86_64 kernel image view.
///
/// Construction verifies the ELF magic, 64-bit little-endian encoding,
/// `e_machine == EM_X86_64`, program header table bounds/entry size, every
/// `PT_LOAD` segment (`filesz <= memsz`, file bounds, address overflow and
/// alignment congruence) and that the entry point lies within a `PT_LOAD`
/// segment.
#[derive(Clone, Copy, Debug)]
pub struct KernelElf<'a> {
    data: &'a [u8],
    entry: u64,
    ph_offset: usize,
    ph_size: usize,
    ph_count: usize,
}

impl<'a> KernelElf<'a> {
    /// Parse and validate a kernel ELF64 x86_64 image.
    pub fn parse(data: &'a [u8]) -> Result<Self, MarkerError> {
        let header = parse_elf_header(data)?;
        if header.ph_count == 0 {
            return Err(MarkerError::InvalidProgramHeaderTable);
        }
        let ph_size = header.ph_entry_size as usize;
        if ph_size < ELF64_PHDR_SIZE {
            return Err(MarkerError::InvalidProgramHeaderSize {
                found: header.ph_entry_size,
            });
        }
        let ph_offset = usize::try_from(header.ph_offset)
            .map_err(|_| MarkerError::InvalidProgramHeaderTable)?;
        let table_size = (header.ph_count as usize)
            .checked_mul(ph_size)
            .ok_or(MarkerError::InvalidProgramHeaderTable)?;
        let table_end = ph_offset
            .checked_add(table_size)
            .ok_or(MarkerError::InvalidProgramHeaderTable)?;
        if table_end > data.len() {
            return Err(MarkerError::InvalidProgramHeaderTable);
        }
        if header.ph_count > ELF64_MAX_PROGRAM_HEADERS {
            return Err(MarkerError::TooManyProgramHeaders { found: header.ph_count });
        }
        let ph_count = header.ph_count as usize;
        let mut entry_in_load = false;
        for index in 0..ph_count {
            if let Some(segment) = read_load_segment(data, ph_offset, ph_size, index)? {
                let end = segment
                    .vaddr
                    .checked_add(segment.memsz)
                    .ok_or(MarkerError::SegmentOverflow { index })?;
                let file_backed_end = segment
                    .vaddr
                    .checked_add(segment.filesz)
                    .ok_or(MarkerError::SegmentOverflow { index })?;
                // Reject overlapping PT_LOAD segments (pairwise against all
                // earlier segments, bounded by the ph_count cap above).
                for prev_index in 0..index {
                    if let Some(prev) = read_load_segment(data, ph_offset, ph_size, prev_index)? {
                        let prev_end = prev
                            .vaddr
                            .checked_add(prev.memsz)
                            .ok_or(MarkerError::SegmentOverflow { index: prev_index })?;
                        if segment.vaddr < prev_end && prev.vaddr < end {
                            return Err(MarkerError::SegmentsOverlap {
                                first: prev_index,
                                second: index,
                            });
                        }
                    }
                }
                if header.entry >= segment.vaddr && header.entry < end {
                    if segment.flags & 0x1 == 0 {
                        return Err(MarkerError::EntryNotExecutable);
                    }
                    if header.entry >= file_backed_end {
                        return Err(MarkerError::EntryNotFileBacked);
                    }
                    entry_in_load = true;
                }
            }
        }
        if !entry_in_load {
            return Err(MarkerError::EntryOutOfBounds);
        }
        Ok(Self {
            data,
            entry: header.entry,
            ph_offset,
            ph_size,
            ph_count,
        })
    }

    /// Validated ELF entry point.
    pub const fn entry(&self) -> u64 {
        self.entry
    }

    /// Iterate over the validated `PT_LOAD` segments.
    pub fn pt_load_segments(&self) -> KernelElfSegments<'a> {
        KernelElfSegments {
            data: self.data,
            ph_offset: self.ph_offset,
            ph_size: self.ph_size,
            next_index: 0,
            count: self.ph_count,
        }
    }
}

/// Validate the fixed kernel load window before the bootloader allocates UEFI
/// pages. Rejects zero-size, overflowing/out-of-range and kernel-image outside
/// the identity map that the kernel establishes during boot.
pub fn validate_kernel_load_range(min_vaddr: u64, max_end: u64) -> Result<(), MarkerError> {
    if min_vaddr >= max_end
        || min_vaddr < KERNEL_LOAD_MIN
        || max_end > KERNEL_LOAD_MAX
        || min_vaddr.checked_add(0xFFF).is_none()
        || max_end.checked_add(0xFFF).is_none()
    {
        return Err(MarkerError::LoadRangeOutOfBounds);
    }
    Ok(())
}

/// Iterator over the validated `PT_LOAD` segments of a [`KernelElf`].
#[derive(Clone, Copy, Debug)]
pub struct KernelElfSegments<'a> {
    data: &'a [u8],
    ph_offset: usize,
    ph_size: usize,
    next_index: usize,
    count: usize,
}

impl Iterator for KernelElfSegments<'_> {
    type Item = ElfLoadSegment;

    fn next(&mut self) -> Option<Self::Item> {
        while self.next_index < self.count {
            let index = self.next_index;
            self.next_index += 1;
            if let Ok(Some(segment)) =
                read_load_segment(self.data, self.ph_offset, self.ph_size, index)
            {
                return Some(segment);
            }
        }
        None
    }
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

/// Parse the ELF64 section header table and return the `.neodos.boot` marker
/// without comparing it to this crate's compiled ABI constants.
///
/// Used by updaters that compare the candidate marker against the running
/// bootloader's ABI (read from runtime state) instead of their own build.
pub fn read_kernel_elf_marker(elf: &[u8]) -> Result<BootAbiMarker, MarkerError> {
    let header = parse_elf_header(elf)?;
    let shoff = header.sh_offset;
    let shentsize = header.sh_entry_size as usize;
    let shnum = header.sh_count as usize;
    let shstrndx = header.sh_str_index as usize;
    if shentsize < 64 || shnum == 0 || shstrndx == 0 || shstrndx >= shnum {
        return Err(MarkerError::InvalidElf);
    }
    let shoff_usize = usize::try_from(shoff).map_err(|_| MarkerError::InvalidElf)?;
    let table_size = shnum
        .checked_mul(shentsize)
        .ok_or(MarkerError::InvalidElf)?;
    let table_end = shoff_usize
        .checked_add(table_size)
        .ok_or(MarkerError::InvalidElf)?;
    if table_end > elf.len() {
        return Err(MarkerError::InvalidElf);
    }
    let strtab = section_bytes(elf, shoff, shentsize, shstrndx).ok_or(MarkerError::InvalidElf)?;
    for index in 0..shnum {
        let header_off = shoff_usize
            .checked_add(
                index
                    .checked_mul(shentsize)
                    .ok_or(MarkerError::InvalidElf)?,
            )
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
        return Ok(BootAbiMarker {
            magic,
            abi_version: read_u32_le(marker_bytes, 8).ok_or(MarkerError::InvalidElf)?,
            struct_size: read_u32_le(marker_bytes, 12).ok_or(MarkerError::InvalidElf)?,
        });
    }
    Err(MarkerError::MissingMarker)
}

/// Parse the ELF64 section header table and validate the `.neodos.boot`
/// section marker against this crate's compiled boot ABI.
///
/// Also validates the ELF64 class/data/x86_64 machine before touching the
/// section table, rejecting wrong-architecture or truncated images.
pub fn validate_kernel_elf_marker(elf: &[u8]) -> Result<BootAbiMarker, MarkerError> {
    let marker = read_kernel_elf_marker(elf)?;
    marker.validate()?;
    Ok(marker)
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
    fn boot_ptr_rejects_misaligned_pointer_with_distinct_error() {
        #[repr(align(16))]
        struct AlignedBuffer([u8; 256]);
        let info = valid_boot_info();
        let mut buffer = AlignedBuffer([0u8; 256]);
        unsafe {
            core::ptr::copy_nonoverlapping(
                &info as *const BootInfo as *const u8,
                buffer.0.as_mut_ptr().add(4),
                size_of::<BootInfo>(),
            );
            let misaligned = buffer.0.as_ptr().add(4) as *const BootInfo;
            assert!(!misaligned.is_aligned());
            let err = validate_boot_ptr(misaligned).unwrap_err();
            assert!(matches!(err, BootAbiError::MisalignedPointer { .. }));
            assert_eq!(err.led_pattern(), 0b100);
            assert_ne!(err.led_pattern(), BootAbiError::NullPointer.led_pattern());
            assert_ne!(
                err.led_pattern(),
                BootAbiError::BadMagic { found: 0 }.led_pattern()
            );
        }
    }

    #[test]
    fn boot_header_bytes_rejects_truncated_and_incompatible() {
        assert!(matches!(
            validate_boot_header_bytes(&[]),
            Err(BootAbiError::TruncatedHeader {
                found: 0,
                expected: 16
            })
        ));
        let valid = BootHeader::current(0x3900);
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&valid.magic.to_le_bytes());
        bytes[4..8].copy_from_slice(&valid.abi_version.to_le_bytes());
        bytes[8..12].copy_from_slice(&valid.struct_size.to_le_bytes());
        bytes[12..16].copy_from_slice(&valid.release_version.to_le_bytes());
        for len in 0..16 {
            assert!(matches!(
                validate_boot_header_bytes(&bytes[..len]),
                Err(BootAbiError::TruncatedHeader { .. })
            ));
        }
        assert_eq!(validate_boot_header_bytes(&bytes), Ok(valid));
        // Truncated/incompatible struct_size in a full header.
        bytes[8..12].copy_from_slice(&104u32.to_le_bytes());
        assert!(matches!(
            validate_boot_header_bytes(&bytes),
            Err(BootAbiError::UnexpectedStructSize { found: 104, .. })
        ));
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
    fn raw_gop_pixel_format_classification_never_panics() {
        assert_eq!(gop_pixel_format_from_raw(0), GopPixelFormat::Rgb);
        assert_eq!(gop_pixel_format_from_raw(1), GopPixelFormat::Bgr);
        assert_eq!(gop_pixel_format_from_raw(2), GopPixelFormat::Bitmask);
        assert_eq!(gop_pixel_format_from_raw(3), GopPixelFormat::BltOnly);
        for raw in [4u32, 5, 0xDEAD_BEEF, u32::MAX] {
            let fmt = gop_pixel_format_from_raw(raw);
            assert_eq!(fmt, GopPixelFormat::Unsupported);
            assert_eq!(
                validate_gop_mode(800, 600, 800, fmt),
                Err(FramebufferError::UnsupportedFormat)
            );
        }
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
        // Stride * height fits but stride * height * 4 overflows.
        assert_eq!(
            validate_gop_mode(4, 1 << 62, 4, GopPixelFormat::Rgb),
            Err(FramebufferError::SizeOverflow)
        );
        // Width * height matches stride; either way overflow is rejected.
        assert_eq!(
            validate_gop_mode(usize::MAX / 4 + 1, 1, usize::MAX, GopPixelFormat::Rgb),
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
    fn framebuffer_validation_rejects_address_overflow() {
        let mode = validate_gop_mode(8, 2, 8, GopPixelFormat::Rgb).unwrap();
        assert_eq!(mode.needed_bytes, 64);
        // Alignment is validated before arithmetic; use aligned overflow bases.
        let max_aligned = u64::MAX & !3;
        assert_eq!(
            validate_gop_buffer(max_aligned, 64, mode),
            Err(FramebufferError::AddressOverflow)
        );
        assert_eq!(
            validate_gop_buffer(max_aligned, usize::MAX, mode),
            Err(FramebufferError::AddressOverflow)
        );
        assert_eq!(
            validate_gop_buffer(0xffff_ffff_ffff_ff00, 64, mode),
            Ok(())
        );
        // Unaligned base is rejected fail-closed.
        assert_eq!(
            validate_gop_buffer(0x1001, 64, mode),
            Err(FramebufferError::MisalignedBase)
        );
        let mut fb = mode.framebuffer_info(max_aligned, 64);
        assert!(!fb.is_valid());
        fb.base_address = 0xffff_ffff_ffff_ff00;
        assert!(fb.is_valid());
        fb.base_address = 0x1001;
        assert!(!fb.is_valid());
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
        fb.size = 64;
        fb.format = FB_FORMAT_RGB;
        assert!(fb.is_valid());
        fb.stride = usize::MAX;
        assert!(!fb.is_valid());
        // Base + size overflow invalidates the framebuffer even if geometry fits.
        fb.stride = fb.width;
        fb.base_address = u64::MAX - 2;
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
        elf[0..4].copy_from_slice(&ELF_MAGIC);
        elf[4] = ELF_CLASS_64;
        elf[5] = ELF_DATA_LSB;
        elf[6] = 1; // EV_CURRENT
        elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        elf[18..20].copy_from_slice(&ELF_MACHINE_X86_64.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
        elf[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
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
    fn read_marker_returns_fields_without_compat_check() {
        let mut marker = BootAbiMarker::current();
        marker.abi_version = BOOT_ABI_VERSION + 7;
        marker.struct_size = 999;
        let elf = build_elf_with_section(".neodos.boot", &marker_bytes(marker));
        assert_eq!(read_kernel_elf_marker(&elf), Ok(marker));
        assert!(matches!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::UnsupportedAbiVersion { .. })
        ));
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
    fn elf_marker_validation_rejects_wrong_arch_and_bad_section_tables() {
        let valid = build_elf_with_section(".neodos.boot", &marker_bytes(KERNEL_BOOT_MARKER));
        let mut elf = valid.clone();
        elf[18..20].copy_from_slice(&0x28u16.to_le_bytes()); // EM_ARM
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::UnsupportedMachine { found: 0x28 })
        );
        let mut elf = valid.clone();
        elf[4] = 1; // ELFCLASS32
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::UnsupportedClass { found: 1 })
        );
        let mut elf = valid.clone();
        elf[5] = 2; // ELFDATA2MSB
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::UnsupportedData { found: 2 })
        );
        for len in [0usize, 4, 15, 63] {
            assert_eq!(
                validate_kernel_elf_marker(&valid[..len]),
                Err(MarkerError::InvalidElf)
            );
        }
        // Section header table pointer/size overflow or out-of-bounds.
        let mut elf = valid.clone();
        elf[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::InvalidElf)
        );
        let mut elf = valid.clone();
        elf[58..60].copy_from_slice(&0u16.to_le_bytes()); // shentsize < 64
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::InvalidElf)
        );
        let mut elf = valid.clone();
        elf[60..62].copy_from_slice(&u16::MAX.to_le_bytes()); // huge shnum
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::InvalidElf)
        );
        let mut elf = valid.clone();
        elf[62..64].copy_from_slice(&0u16.to_le_bytes()); // shstrndx = SHN_UNDEF
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::InvalidElf)
        );
        let mut elf = valid;
        elf[62..64].copy_from_slice(&3u16.to_le_bytes()); // >= shnum
        assert_eq!(
            validate_kernel_elf_marker(&elf),
            Err(MarkerError::InvalidElf)
        );
    }

    fn build_valid_kernel_elf() -> std::vec::Vec<u8> {
        // ELF64 little-endian x86_64 with one PT_LOAD at 0x4000000.
        let phoff = 64usize;
        let phentsize = 56usize;
        let phnum = 1usize;
        let data_off = 0x1000usize;
        let filesz = 32usize;
        let memsz = 64usize;
        let mut elf = std::vec![0u8; data_off + filesz];
        elf[0..4].copy_from_slice(&ELF_MAGIC);
        elf[4] = ELF_CLASS_64;
        elf[5] = ELF_DATA_LSB;
        elf[6] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&ELF_MACHINE_X86_64.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        elf[24..32].copy_from_slice(&0x400_0000u64.to_le_bytes()); // entry
        elf[32..40].copy_from_slice(&(phoff as u64).to_le_bytes());
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&(phentsize as u16).to_le_bytes());
        elf[56..58].copy_from_slice(&(phnum as u16).to_le_bytes());
        let ph = phoff;
        elf[ph..ph + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        elf[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // R+X
        elf[ph + 8..ph + 16].copy_from_slice(&(data_off as u64).to_le_bytes());
        elf[ph + 16..ph + 24].copy_from_slice(&0x400_0000u64.to_le_bytes());
        elf[ph + 24..ph + 32].copy_from_slice(&0x400_0000u64.to_le_bytes());
        elf[ph + 32..ph + 40].copy_from_slice(&(filesz as u64).to_le_bytes());
        elf[ph + 40..ph + 48].copy_from_slice(&(memsz as u64).to_le_bytes());
        elf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        elf
    }

    #[test]
    fn kernel_elf_parser_accepts_valid_image() {
        let elf = build_valid_kernel_elf();
        let parsed = KernelElf::parse(&elf).unwrap();
        assert_eq!(parsed.entry(), 0x400_0000);
        let segments: std::vec::Vec<_> = parsed.pt_load_segments().collect();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].vaddr, 0x400_0000);
        assert_eq!(segments[0].memsz, 64);
        assert_eq!(segments[0].filesz, 32);
        assert_eq!(segments[0].offset, 0x1000);
        assert_eq!(segments[0].flags, 5);
    }

    #[test]
    fn kernel_elf_parser_rejects_malformed_headers_and_wrong_arch() {
        let valid = build_valid_kernel_elf();
        for len in [0usize, 4, 63] {
            assert_eq!(
                KernelElf::parse(&valid[..len]).err(),
                Some(MarkerError::InvalidElf)
            );
        }
        let mut elf = valid.clone();
        elf[0] = 0;
        assert_eq!(KernelElf::parse(&elf).err(), Some(MarkerError::InvalidElf));
        let mut elf = valid.clone();
        elf[4] = 1;
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::UnsupportedClass { found: 1 })
        );
        let mut elf = valid.clone();
        elf[5] = 2;
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::UnsupportedData { found: 2 })
        );
        let mut elf = valid.clone();
        elf[18..20].copy_from_slice(&0x3eu16.swap_bytes().to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::UnsupportedMachine { found: 0x3e00 })
        );
        // Truncated program header table.
        let mut elf = valid.clone();
        elf[54..56].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::InvalidProgramHeaderSize { found: 0 })
        );
        let mut elf = valid.clone();
        elf[56..58].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::InvalidProgramHeaderTable)
        );
        let mut elf = valid.clone();
        elf[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::InvalidProgramHeaderTable)
        );
        let mut elf = valid.clone();
        elf[56..58].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::InvalidProgramHeaderTable)
        );
    }

    #[test]
    fn kernel_elf_parser_rejects_out_of_bounds_segments_and_entry() {
        let valid = build_valid_kernel_elf();
        let ph = 64usize;
        // p_offset + p_filesz past EOF.
        let mut elf = valid.clone();
        elf[ph + 8..ph + 16].copy_from_slice(&0x2000u64.to_le_bytes());
        assert!(matches!(
            KernelElf::parse(&elf),
            Err(MarkerError::SegmentOutOfBounds { index: 0 })
        ));
        // p_offset + p_filesz overflow.
        let mut elf = valid.clone();
        elf[ph + 8..ph + 16].copy_from_slice(&u64::MAX.to_le_bytes());
        elf[ph + 32..ph + 40].copy_from_slice(&1u64.to_le_bytes());
        assert!(matches!(
            KernelElf::parse(&elf),
            Err(MarkerError::SegmentOverflow { index: 0 })
        ));
        // p_filesz > p_memsz.
        let mut elf = valid.clone();
        elf[ph + 32..ph + 40].copy_from_slice(&65u64.to_le_bytes());
        assert!(matches!(
            KernelElf::parse(&elf),
            Err(MarkerError::SegmentOutOfBounds { index: 0 })
        ));
        // p_vaddr + p_memsz overflow.
        let mut elf = valid.clone();
        elf[ph + 16..ph + 24].copy_from_slice(&u64::MAX.to_le_bytes());
        elf[ph + 32..ph + 40].copy_from_slice(&1u64.to_le_bytes());
        elf[ph + 40..ph + 48].copy_from_slice(&2u64.to_le_bytes());
        assert!(matches!(
            KernelElf::parse(&elf),
            Err(MarkerError::SegmentOverflow { index: 0 })
        ));
        // Non power-of-two alignment.
        let mut elf = valid.clone();
        elf[ph + 48..ph + 56].copy_from_slice(&3u64.to_le_bytes());
        assert!(matches!(
            KernelElf::parse(&elf),
            Err(MarkerError::SegmentMisaligned { index: 0 })
        ));
        // vaddr/offset congruence mismatch.
        let mut elf = valid.clone();
        elf[ph + 8..ph + 16].copy_from_slice(&0x101u64.to_le_bytes());
        assert!(matches!(
            KernelElf::parse(&elf),
            Err(MarkerError::SegmentMisaligned { index: 0 })
        ));
        // Entry outside PT_LOAD.
        let mut elf = valid.clone();
        elf[24..32].copy_from_slice(&0x400_1000u64.to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::EntryOutOfBounds)
        );
        // Entry exactly at segment end is out of bounds.
        let mut elf = valid.clone();
        elf[24..32].copy_from_slice(&(0x400_0000u64 + 64).to_le_bytes());
        assert_eq!(
            KernelElf::parse(&elf).err(),
            Some(MarkerError::EntryOutOfBounds)
        );
    }

    #[test]
    fn kernel_elf_rejects_non_executable_and_bss_entry() {
        let valid = build_valid_kernel_elf();
        let ph = 64usize;
        // Entry in a non-executable PT_LOAD.
        let mut elf = valid.clone();
        elf[ph + 4..ph + 8].copy_from_slice(&4u32.to_le_bytes()); // R only
        assert_eq!(KernelElf::parse(&elf).err(), Some(MarkerError::EntryNotExecutable));
        // Entry in BSS (memsz > filesz and entry == vaddr + filesz).
        let mut elf = valid.clone();
        elf[ph + 40..ph + 48].copy_from_slice(&64u64.to_le_bytes());
        elf[24..32].copy_from_slice(&(0x400_0000u64 + 32).to_le_bytes());
        assert_eq!(KernelElf::parse(&elf).err(), Some(MarkerError::EntryNotFileBacked));
        // Entry within file-backed executable bytes remains valid.
        let mut elf = valid.clone();
        elf[24..32].copy_from_slice(&(0x400_0000u64 + 31).to_le_bytes());
        assert!(KernelElf::parse(&elf).is_ok());
    }

    #[test]
    fn kernel_elf_rejects_overlap_invalid_flags_identity_and_type() {
        let valid = build_valid_kernel_elf();
        let ph = 64usize;
        // Second PT_LOAD overlapping the first.
        let mut elf = valid.clone();
        elf[56..58].copy_from_slice(&2u16.to_le_bytes());
        let ph2 = ph + 56;
        let first_ph: [u8; 56] = elf[ph..ph + 56].try_into().unwrap();
        elf[ph2..ph2 + 56].copy_from_slice(&first_ph);
        elf[ph2 + 8..ph2 + 16].copy_from_slice(&0x1000u64.to_le_bytes());
        elf[ph2 + 16..ph2 + 24].copy_from_slice(&0x400_0020u64.to_le_bytes());
        elf[ph2 + 24..ph2 + 32].copy_from_slice(&0x400_0020u64.to_le_bytes());
        elf[ph2 + 32..ph2 + 40].copy_from_slice(&16u64.to_le_bytes());
        elf[ph2 + 40..ph2 + 48].copy_from_slice(&16u64.to_le_bytes());
        elf[ph2 + 48..ph2 + 56].copy_from_slice(&1u64.to_le_bytes());
        assert!(matches!(KernelElf::parse(&elf), Err(MarkerError::SegmentsOverlap { .. })));

        let mut elf = valid.clone();
        elf[ph + 24..ph + 32].copy_from_slice(&0x400_1000u64.to_le_bytes());
        assert!(matches!(KernelElf::parse(&elf), Err(MarkerError::SegmentNotIdentity { index: 0 })));
        let mut elf = valid.clone();
        elf[ph + 4..ph + 8].copy_from_slice(&7u32.to_le_bytes()); // W+X
        assert!(matches!(KernelElf::parse(&elf), Err(MarkerError::InvalidSegmentFlags { index: 0, .. })));
        let mut elf = valid.clone();
        elf[ph + 40..ph + 48].copy_from_slice(&0u64.to_le_bytes());
        assert!(matches!(KernelElf::parse(&elf), Err(MarkerError::InvalidSegment { index: 0 })));
        let mut elf = valid.clone();
        elf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        assert_eq!(KernelElf::parse(&elf).err(), Some(MarkerError::InvalidElfType { found: 3 }));
        assert!(validate_kernel_load_range(0x400_0000, 0x440_0000).is_ok());
        assert_eq!(validate_kernel_load_range(0, 0x40_0000), Err(MarkerError::LoadRangeOutOfBounds));
        assert_eq!(validate_kernel_load_range(0x400_0000, 0x1_0000_1000), Err(MarkerError::LoadRangeOutOfBounds));
        assert_eq!(validate_kernel_load_range(0x400_0000, 0x400_0000), Err(MarkerError::LoadRangeOutOfBounds));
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
