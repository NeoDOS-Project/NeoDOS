//! NXE image validation (#88, NXE-ECO-14).
//!
//! An `.nxe` is an ELF64 executable (see `docs/userland/nxe-format.md`). Before
//! the ELF loader maps it, this module validates the two layers that make an
//! NXE well-formed:
//!
//! 1. **ELF header** — magic, class, endianness, version, machine, type and the
//!    program-header table itself.
//! 2. **Image structure** — at least one `PT_LOAD`, every segment inside the
//!    file, and an entry point contained in one of them (`e_entry == 0` is the
//!    normal link-time value for an image linked at 0).
//! 3. **`.note.neodos` metadata** (only when present) — note header, name and
//!    type plus every TLV entry, including fixed-width tag lengths and the
//!    required identity tags.
//!
//! Backwards compatibility: metadata is optional. An image without a
//! `PT_NOTE`/`.note.neodos` note is accepted (all current user binaries are in
//! this case), so validation never rejects a previously valid image just for
//! lacking metadata.
//!
//! Validation itself is pure (it never mutates the buffer and never maps
//! memory). [`validate_nxe_and_report`] is the production entry point: it adds
//! the rate-limited `kwarn!` diagnostics, so a hostile or broken binary in a
//! spawn loop cannot flood the serial log.

use core::sync::atomic::{AtomicU64, Ordering};
use alloc::vec::Vec;
use crate::log::LogSubsys;

// ── ELF64 constants ──

const ELF64_HDR_SIZE: usize = 64;
const ELF64_PHDR_SIZE: usize = 56;

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u32 = 1;
const EM_X86_64: u16 = 62;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;

const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;

/// `NT_NEODOS_META` — type of the NeoDOS metadata note.
pub const NT_NEODOS_META: u32 = 1;

/// Note owner name. ELF stores `namesz` including the terminating NUL, so
/// spec-correct producers emit 7 (`"NeoDOS\0"`) and pad to 8; older images
/// emitted 8. Both are accepted, with any bytes after the name NUL.
const NEODOS_NOTE_NAME: &[u8] = b"NeoDOS";

fn is_neodos_note_name(name: &[u8]) -> bool {
    (name.len() == 7 || name.len() == 8)
        && name.starts_with(NEODOS_NOTE_NAME)
        && name[NEODOS_NOTE_NAME.len()..].iter().all(|&b| b == 0)
}

// ── Metadata tags (see docs/userland/nxe-format.md) ──

pub const NEM_PRODUCT_NAME: u16 = 0x0001;
pub const NEM_PRODUCT_VER: u16 = 0x0002;
pub const NEM_SUBSYSTEM: u16 = 0x0008;
pub const NEM_MANIFEST_FLAGS: u16 = 0x000D;
pub const NEM_BUILD_TIMESTAMP: u16 = 0x000F;

// ── Error type ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NxeValidationError {
    /// The buffer is shorter than the 64-byte ELF header.
    TooSmall,
    InvalidMagic,
    InvalidClass,
    InvalidEndian,
    /// `e_version` is not `EV_CURRENT` (1).
    InvalidVersion,
    InvalidMachine,
    InvalidType,
    /// `e_ehsize` / `e_phentsize` do not match the ELF64 layout.
    InvalidHeaderSize,
    /// The program-header table does not fit in the file.
    ProgramHeadersOutOfBounds,
    /// A `PT_LOAD` segment overflows or extends past EOF.
    LoadSegmentOutOfBounds,
    /// A `PT_LOAD` declares `p_filesz > p_memsz`.
    LoadSegmentSizeMismatch,
    /// The image has no `PT_LOAD` segment.
    NoLoadSegments,
    /// `e_entry` is not contained in any `PT_LOAD` segment.
    EntryOutsideLoadSegments,
    /// `PT_NOTE` extends past EOF.
    NoteOutOfBounds,
    /// A note header/name/descriptor does not fit in the note segment.
    NoteTruncated,
    /// A `NeoDOS` note carries a type other than `NT_NEODOS_META`.
    NoteBadType,
    /// The descriptor ends in the middle of a TLV header.
    TagTruncated,
    /// A TLV length runs past the end of the descriptor.
    TagLengthOverflow,
    /// A fixed-width tag has the wrong length.
    BadTagLength(u16),
    /// A required tag is absent or empty.
    MissingRequiredTag(u16),
}

impl NxeValidationError {
    /// Stable diagnostic text (used by tests and `kwarn!`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TooSmall => "image shorter than the ELF64 header",
            Self::InvalidMagic => "bad ELF magic (not an NXE)",
            Self::InvalidClass => "not an ELF64 image",
            Self::InvalidEndian => "not a little-endian image",
            Self::InvalidVersion => "unsupported ELF version",
            Self::InvalidMachine => "wrong machine (expected x86_64)",
            Self::InvalidType => "unsupported ELF type (expected ET_EXEC/ET_DYN)",
            Self::InvalidHeaderSize => "unexpected ELF/program header size",
            Self::ProgramHeadersOutOfBounds => "program-header table out of bounds",
            Self::LoadSegmentOutOfBounds => "PT_LOAD segment out of bounds",
            Self::LoadSegmentSizeMismatch => "PT_LOAD p_filesz exceeds p_memsz",
            Self::NoLoadSegments => "image has no PT_LOAD segment",
            Self::EntryOutsideLoadSegments => "entry point outside PT_LOAD segments",
            Self::NoteOutOfBounds => "PT_NOTE segment out of bounds",
            Self::NoteTruncated => "truncated NeoDOS note",
            Self::NoteBadType => "NeoDOS note has an unexpected type",
            Self::TagTruncated => "truncated metadata TLV header",
            Self::TagLengthOverflow => "metadata TLV length overflows the descriptor",
            Self::BadTagLength(_) => "metadata tag has an invalid length",
            Self::MissingRequiredTag(_) => "missing required metadata tag",
        }
    }
}

impl core::fmt::Display for NxeValidationError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadTagLength(tag) => write!(f, "{} (tag 0x{:04x})", self.as_str(), tag),
            Self::MissingRequiredTag(tag) => {
                write!(f, "{} (tag 0x{:04x})", self.as_str(), tag)
            }
            _ => f.write_str(self.as_str()),
        }
    }
}

// ── Validation result ──

/// Facts extracted from a validated image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NxeInfo {
    /// `e_entry` as linked (before the loader's `load_offset`).
    pub entry: u64,
    /// Number of `PT_LOAD` segments.
    pub load_segments: u16,
    /// True when a valid `.note.neodos` metadata note was found.
    pub note_present: bool,
}

// ── Byte readers (bounds-safe) ──

fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let bytes = data.get(off..end)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let bytes = data.get(off..end)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(data: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let bytes = data.get(off..end)?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    Some(u64::from_le_bytes(raw))
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|v| v & !3)
}

/// Validate an NXE image before it is handed to the ELF loader.
///
/// Pure and side-effect free: it never logs and never touches memory outside
/// `data`. Callers that want diagnostics use [`validate_nxe_and_report`].
pub fn validate_nxe(data: &[u8]) -> Result<NxeInfo, NxeValidationError> {
    if data.len() < ELF64_HDR_SIZE {
        return Err(NxeValidationError::TooSmall);
    }

    // ── ELF identity ──
    if data[..4] != ELF_MAGIC {
        return Err(NxeValidationError::InvalidMagic);
    }
    if data[4] != ELFCLASS64 {
        return Err(NxeValidationError::InvalidClass);
    }
    if data[5] != ELFDATA2LSB {
        return Err(NxeValidationError::InvalidEndian);
    }
    if read_u32(data, 20) != Some(EV_CURRENT) {
        return Err(NxeValidationError::InvalidVersion);
    }
    match read_u16(data, 18) {
        Some(EM_X86_64) => {}
        _ => return Err(NxeValidationError::InvalidMachine),
    }
    match read_u16(data, 16) {
        Some(ET_EXEC) | Some(ET_DYN) => {}
        _ => return Err(NxeValidationError::InvalidType),
    }

    let entry = read_u64(data, 24).ok_or(NxeValidationError::TooSmall)?;
    let phoff = read_u64(data, 32).ok_or(NxeValidationError::TooSmall)?;
    let ehsize = read_u16(data, 52).ok_or(NxeValidationError::TooSmall)? as usize;
    let phentsize = read_u16(data, 54).ok_or(NxeValidationError::TooSmall)? as usize;
    let phnum = read_u16(data, 56).ok_or(NxeValidationError::TooSmall)?;

    if ehsize != ELF64_HDR_SIZE || phentsize != ELF64_PHDR_SIZE {
        return Err(NxeValidationError::InvalidHeaderSize);
    }

    let ph_size = (phnum as usize)
        .checked_mul(ELF64_PHDR_SIZE)
        .ok_or(NxeValidationError::ProgramHeadersOutOfBounds)?;
    let ph_end = (phoff as usize)
        .checked_add(ph_size)
        .ok_or(NxeValidationError::ProgramHeadersOutOfBounds)?;
    if ph_end > data.len() {
        return Err(NxeValidationError::ProgramHeadersOutOfBounds);
    }

    // ── Program headers: PT_LOAD + PT_NOTE ──
    let mut load_segments = 0u16;
    let mut entry_in_segment = false;
    let mut note_desc: Option<&[u8]> = None;

    for i in 0..phnum as usize {
        let off = (phoff as usize)
            .checked_add(i * ELF64_PHDR_SIZE)
            .ok_or(NxeValidationError::ProgramHeadersOutOfBounds)?;
        let p_type = read_u32(data, off).ok_or(NxeValidationError::ProgramHeadersOutOfBounds)?;

        match p_type {
            PT_LOAD => {
                let p_offset =
                    read_u64(data, off + 8).ok_or(NxeValidationError::LoadSegmentOutOfBounds)?;
                let p_vaddr =
                    read_u64(data, off + 16).ok_or(NxeValidationError::LoadSegmentOutOfBounds)?;
                let p_filesz =
                    read_u64(data, off + 32).ok_or(NxeValidationError::LoadSegmentOutOfBounds)?;
                let p_memsz =
                    read_u64(data, off + 40).ok_or(NxeValidationError::LoadSegmentOutOfBounds)?;

                if p_filesz > p_memsz {
                    return Err(NxeValidationError::LoadSegmentSizeMismatch);
                }
                // Link address 0 is valid for PIE: the loader adds the slot's
                // `load_offset` before mapping, so only the post-offset address
                // must be non-zero (checked by `elf::load_elf`).
                let file_end = p_offset
                    .checked_add(p_filesz)
                    .ok_or(NxeValidationError::LoadSegmentOutOfBounds)?;
                if file_end > data.len() as u64 {
                    return Err(NxeValidationError::LoadSegmentOutOfBounds);
                }
                let virt_end = p_vaddr
                    .checked_add(p_memsz)
                    .ok_or(NxeValidationError::LoadSegmentOutOfBounds)?;

                if entry >= p_vaddr && entry < virt_end {
                    entry_in_segment = true;
                }
                load_segments += 1;
            }
            PT_NOTE if note_desc.is_none() => {
                let p_offset =
                    read_u64(data, off + 8).ok_or(NxeValidationError::NoteOutOfBounds)?;
                let p_filesz =
                    read_u64(data, off + 32).ok_or(NxeValidationError::NoteOutOfBounds)?;
                let note_end = p_offset
                    .checked_add(p_filesz)
                    .ok_or(NxeValidationError::NoteOutOfBounds)?;
                if note_end > data.len() as u64 {
                    return Err(NxeValidationError::NoteOutOfBounds);
                }
                let segment = &data[p_offset as usize..note_end as usize];
                note_desc = scan_neodos_note(segment)?;
            }
            _ => {}
        }
    }

    // ── Required structure: entry point + loadable sections ──
    if load_segments == 0 {
        return Err(NxeValidationError::NoLoadSegments);
    }
    // `e_entry == 0` is valid: NXE images are linked at 0, so entry 0 means
    // `_start` at the beginning of the first loadable segment. What matters is
    // that the link-time entry point is inside some `PT_LOAD`.
    if !entry_in_segment {
        return Err(NxeValidationError::EntryOutsideLoadSegments);
    }

    // ── Optional metadata note ──
    let note_present = match note_desc {
        Some(desc) => {
            validate_metadata_tlv(desc)?;
            true
        }
        None => false,
    };

    Ok(NxeInfo {
        entry,
        load_segments,
        note_present,
    })
}

/// Walk a `PT_NOTE` segment and return the descriptor of the `NeoDOS` note.
///
/// Other notes (e.g. GNU build-id) are skipped; a malformed note before the
/// NeoDOS one is still an error because the segment cannot be walked safely.
fn scan_neodos_note(segment: &[u8]) -> Result<Option<&[u8]>, NxeValidationError> {
    let mut pos = 0usize;
    while pos < segment.len() {
        let remaining = segment.len() - pos;
        if remaining < 12 {
            // Trailing zero padding is tolerated; a partial non-zero header is
            // a truncated note.
            if segment[pos..].iter().all(|&b| b == 0) {
                return Ok(None);
            }
            return Err(NxeValidationError::NoteTruncated);
        }

        let namesz = read_u32(segment, pos).ok_or(NxeValidationError::NoteTruncated)? as usize;
        let descsz =
            read_u32(segment, pos + 4).ok_or(NxeValidationError::NoteTruncated)? as usize;
        let ntype = read_u32(segment, pos + 8).ok_or(NxeValidationError::NoteTruncated)?;

        let name_start = pos + 12;
        let name_padded = align4(namesz).ok_or(NxeValidationError::NoteTruncated)?;
        let desc_start = name_start
            .checked_add(name_padded)
            .ok_or(NxeValidationError::NoteTruncated)?;
        let desc_end = desc_start
            .checked_add(descsz)
            .ok_or(NxeValidationError::NoteTruncated)?;
        if desc_start > segment.len() || desc_end > segment.len() {
            return Err(NxeValidationError::NoteTruncated);
        }

        let is_neodos = segment
            .get(name_start..name_start + namesz)
            .map(is_neodos_note_name)
            .unwrap_or(false);

        if is_neodos {
            if ntype != NT_NEODOS_META {
                return Err(NxeValidationError::NoteBadType);
            }
            return Ok(Some(&segment[desc_start..desc_end]));
        }

        // Advance past this note (descriptor is 4-byte aligned in ELF notes).
        let desc_padded = align4(descsz).ok_or(NxeValidationError::NoteTruncated)?;
        let next = desc_start
            .checked_add(desc_padded)
            .ok_or(NxeValidationError::NoteTruncated)?;
        if next <= pos {
            return Err(NxeValidationError::NoteTruncated);
        }
        pos = next;
    }

    Ok(None)
}

/// Validate the TLV metadata descriptor.
///
/// Required identity tags: [`NEM_PRODUCT_NAME`] and [`NEM_PRODUCT_VER`]. They
/// are only required when the note exists; images without metadata stay valid.
fn validate_metadata_tlv(desc: &[u8]) -> Result<(), NxeValidationError> {
    let mut pos = 0usize;
    let mut has_name = false;
    let mut has_version = false;

    while pos < desc.len() {
        let remaining = desc.len() - pos;
        if remaining < 4 {
            if desc[pos..].iter().all(|&b| b == 0) {
                break;
            }
            return Err(NxeValidationError::TagTruncated);
        }

        let tag = read_u16(desc, pos).ok_or(NxeValidationError::TagTruncated)?;
        let length = read_u16(desc, pos + 2).ok_or(NxeValidationError::TagTruncated)? as usize;
        let value_start = pos + 4;
        let value_end = value_start
            .checked_add(length)
            .ok_or(NxeValidationError::TagLengthOverflow)?;
        if value_end > desc.len() {
            return Err(NxeValidationError::TagLengthOverflow);
        }

        // Fixed-width tags must match their declared type.
        let expected = match tag {
            NEM_SUBSYSTEM | NEM_MANIFEST_FLAGS => Some(4),
            NEM_BUILD_TIMESTAMP => Some(8),
            _ => None,
        };
        if let Some(expected) = expected {
            if length != expected {
                return Err(NxeValidationError::BadTagLength(tag));
            }
        }

        let value = &desc[value_start..value_end];
        match tag {
            NEM_PRODUCT_NAME => has_name = !value.is_empty(),
            NEM_PRODUCT_VER => has_version = !value.is_empty(),
            _ => {}
        }

        pos = value_end;
    }

    if !has_name {
        return Err(NxeValidationError::MissingRequiredTag(NEM_PRODUCT_NAME));
    }
    if !has_version {
        return Err(NxeValidationError::MissingRequiredTag(NEM_PRODUCT_VER));
    }
    Ok(())
}

// ── Rate-limited diagnostics ──

/// Minimum interval between two `kwarn!` reports of validation failures.
const REPORT_INTERVAL_MS: u64 = 5_000;

static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);
static SUPPRESSED_REPORTS: AtomicU64 = AtomicU64::new(0);

fn report_failure(err: NxeValidationError, image: &str) {
    let now = crate::hal::uptime_ms().0;
    let last = LAST_REPORT_MS.load(Ordering::Relaxed);

    if last != 0 && now < last.saturating_add(REPORT_INTERVAL_MS) {
        SUPPRESSED_REPORTS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    if LAST_REPORT_MS
        .compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        let suppressed = SUPPRESSED_REPORTS.swap(0, Ordering::Relaxed);
        if suppressed == 0 {
            kwarn!(LogSubsys::Elf, "NXE rejected '{}': {}", image, err);
        } else {
            kwarn!(
                LogSubsys::Elf,
                "NXE rejected '{}': {} ({} similar errors suppressed)",
                image,
                err,
                suppressed
            );
        }
    } else {
        // Another CPU won the report slot.
        SUPPRESSED_REPORTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Validate an NXE and report failures through the kernel log (rate-limited).
///
/// Success is logged at `kdebug!` so the default log level stays quiet.
pub fn validate_nxe_and_report(
    data: &[u8],
    image: &str,
) -> Result<NxeInfo, NxeValidationError> {
    match validate_nxe(data) {
        Ok(info) => {
            kdebug!(
                LogSubsys::Elf,
                "NXE '{}' validated: entry=0x{:x} load_segments={} note={}",
                image,
                info.entry,
                info.load_segments,
                info.note_present
            );
            Ok(info)
        }
        Err(err) => {
            report_failure(err, image);
            Err(err)
        }
    }
}

// ── Tests ──

fn tlv(tag: u16, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&(value.len() as u16).to_le_bytes());
    out.extend_from_slice(value);
    out
}

fn metadata_note(desc: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // namesz includes the NUL terminator: `"NeoDOS\0"` is 7 bytes.
    out.extend_from_slice(&7u32.to_le_bytes());
    out.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    out.extend_from_slice(&NT_NEODOS_META.to_le_bytes());
    out.extend_from_slice(NEODOS_NOTE_NAME);
    // namesz=7 covers "NeoDOS\0"; one extra zero pads the name to 8 bytes
    // (align4(7)), which is where the descriptor starts.
    out.push(0);
    out.push(0);
    out.extend_from_slice(desc);
    out
}

/// Build an ELF64 NXE with one `PT_LOAD` and an optional `PT_NOTE`.
///
/// The image is linked at `0x1000` (`entry == 0x1000`) so the same buffer can
/// be fed to [`validate_nxe`] without touching memory.
fn build_nxe(entry: u64, note: Option<&[u8]>) -> Vec<u8> {
    let phnum: u16 = if note.is_some() { 2 } else { 1 };
    let phdr_end = ELF64_HDR_SIZE + phnum as usize * ELF64_PHDR_SIZE;
    let code = [0x90u8; 16];
    let code_off = phdr_end;
    let note_off = code_off + code.len();

    let mut buf = Vec::new();
    // ELF header.
    buf.extend_from_slice(&ELF_MAGIC);
    buf.push(ELFCLASS64);
    buf.push(ELFDATA2LSB);
    buf.push(1); // e_ident version
    buf.push(0); // osabi
    buf.push(0); // abiversion
    buf.extend_from_slice(&[0u8; 7]);
    buf.extend_from_slice(&ET_DYN.to_le_bytes());
    buf.extend_from_slice(&EM_X86_64.to_le_bytes());
    buf.extend_from_slice(&EV_CURRENT.to_le_bytes());
    buf.extend_from_slice(&entry.to_le_bytes());
    buf.extend_from_slice(&(ELF64_HDR_SIZE as u64).to_le_bytes()); // e_phoff
    buf.extend_from_slice(&0u64.to_le_bytes()); // e_shoff
    buf.extend_from_slice(&0u32.to_le_bytes()); // e_flags
    buf.extend_from_slice(&(ELF64_HDR_SIZE as u16).to_le_bytes()); // e_ehsize
    buf.extend_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes()); // e_phentsize
    buf.extend_from_slice(&phnum.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // e_shentsize
    buf.extend_from_slice(&0u16.to_le_bytes()); // e_shnum
    buf.extend_from_slice(&0u16.to_le_bytes()); // e_shstrndx

    // PT_LOAD (linked at 0x1000).
    buf.extend_from_slice(&PT_LOAD.to_le_bytes());
    buf.extend_from_slice(&7u32.to_le_bytes()); // R+W+X
    buf.extend_from_slice(&(code_off as u64).to_le_bytes());
    buf.extend_from_slice(&0x1000u64.to_le_bytes()); // p_vaddr
    buf.extend_from_slice(&0x1000u64.to_le_bytes()); // p_paddr
    buf.extend_from_slice(&(code.len() as u64).to_le_bytes());
    buf.extend_from_slice(&(code.len() as u64).to_le_bytes());
    buf.extend_from_slice(&1u64.to_le_bytes());

    // PT_NOTE (optional).
    if let Some(note) = note {
        buf.extend_from_slice(&PT_NOTE.to_le_bytes());
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&(note_off as u64).to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&(note.len() as u64).to_le_bytes());
        buf.extend_from_slice(&(note.len() as u64).to_le_bytes());
        buf.extend_from_slice(&4u64.to_le_bytes());
    }

    debug_assert_eq!(buf.len(), code_off);
    buf.extend_from_slice(&code);
    if let Some(note) = note {
        debug_assert_eq!(buf.len(), note_off);
        buf.extend_from_slice(note);
    }
    buf
}

fn valid_desc() -> Vec<u8> {
    let mut desc = Vec::new();
    desc.extend_from_slice(&tlv(NEM_PRODUCT_NAME, b"testnxe"));
    desc.extend_from_slice(&tlv(NEM_PRODUCT_VER, b"1.0.0"));
    desc.extend_from_slice(&tlv(NEM_SUBSYSTEM, &1u32.to_le_bytes()));
    desc
}

/// Register NXE validation tests with the kernel test framework.
pub fn register_nxe_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("nxe_valid_image_without_note", {
        let raw = build_nxe(0x1000, None);
        let info = validate_nxe(&raw);
        test_true!(info.is_ok());
        let info = info.unwrap();
        test_eq!(info.entry, 0x1000);
        test_eq!(info.load_segments, 1);
        test_true!(!info.note_present);
    });

    test_case!("nxe_valid_image_with_note", {
        let desc = valid_desc();
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        let info = validate_nxe(&raw);
        test_true!(info.is_ok());
        test_true!(info.unwrap().note_present);
    });

    test_case!("nxe_accept_legacy_eight_byte_note_name", {
        // Older producers wrote namesz=8 ("NeoDOS\0\0"). The bytes after the
        // name NUL are padding, so both 7 and 8 must be accepted.
        let desc = valid_desc();
        let mut note = metadata_note(&desc);
        note[0..4].copy_from_slice(&8u32.to_le_bytes());
        let raw = build_nxe(0x1000, Some(&note));
        test_true!(validate_nxe(&raw).unwrap().note_present);
    });

    test_case!("nxe_reject_bad_magic", {
        let mut raw = build_nxe(0x1000, None);
        raw[..4].copy_from_slice(b"BAD\x00");
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::InvalidMagic));
    });

    test_case!("nxe_reject_unsupported_version", {
        let mut raw = build_nxe(0x1000, None);
        raw[20..24].copy_from_slice(&2u32.to_le_bytes());
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::InvalidVersion));
    });

    test_case!("nxe_reject_truncated_header", {
        let raw = build_nxe(0x1000, None);
        test_eq!(validate_nxe(&raw[..32]), Err(NxeValidationError::TooSmall));
    });

    test_case!("nxe_reject_truncated_program_headers", {
        let mut raw = build_nxe(0x1000, None);
        raw[56..58].copy_from_slice(&3u16.to_le_bytes()); // claims 3 phdrs
        test_eq!(
            validate_nxe(&raw),
            Err(NxeValidationError::ProgramHeadersOutOfBounds)
        );
    });

    test_case!("nxe_reject_missing_load_segment", {
        let mut raw = build_nxe(0x1000, None);
        raw[56..58].copy_from_slice(&0u16.to_le_bytes()); // no phdrs at all
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::NoLoadSegments));
    });

    test_case!("nxe_accept_link_time_entry_zero", {
        // Images linked at 0 (the current user.ld layout) legitimately use
        // e_entry == 0; the loader maps it to the slot's code base.
        let mut raw = build_nxe(0x1000, None);
        raw[24..32].copy_from_slice(&0u64.to_le_bytes());
        // Move the segment to link address 0 so entry 0 is inside it.
        let ph = ELF64_HDR_SIZE;
        raw[ph + 16..ph + 24].copy_from_slice(&0u64.to_le_bytes());
        raw[ph + 24..ph + 32].copy_from_slice(&0u64.to_le_bytes());
        let info = validate_nxe(&raw);
        test_true!(info.is_ok());
        test_eq!(info.unwrap().entry, 0);
    });

    test_case!("nxe_reject_missing_entry_point", {
        let raw = build_nxe(0x9000, None);
        test_eq!(
            validate_nxe(&raw),
            Err(NxeValidationError::EntryOutsideLoadSegments)
        );
    });

    test_case!("nxe_reject_entry_outside_segments", {
        let mut raw = build_nxe(0x1000, None);
        // Point e_entry exactly past the end of the 16-byte segment.
        raw[24..32].copy_from_slice(&0x1010u64.to_le_bytes());
        test_eq!(
            validate_nxe(&raw),
            Err(NxeValidationError::EntryOutsideLoadSegments)
        );
    });

    test_case!("nxe_reject_note_out_of_bounds", {
        let desc = valid_desc();
        let note = metadata_note(&desc);
        let mut raw = build_nxe(0x1000, Some(&note));
        // PT_NOTE is the second program header; make p_filesz overflow EOF.
        let note_ph = ELF64_HDR_SIZE + ELF64_PHDR_SIZE;
        raw[note_ph + 32..note_ph + 40].copy_from_slice(&0xFFFF_u64.to_le_bytes());
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::NoteOutOfBounds));
    });

    test_case!("nxe_reject_truncated_note", {
        let desc = valid_desc();
        let mut note = metadata_note(&desc);
        // Cut the descriptor short while descsz still advertises its full size.
        note.truncate(note.len() - 2);
        let mut raw = build_nxe(0x1000, Some(&note));
        // Keep the PT_NOTE size in sync so the failure is the note structure,
        // not the segment bounds.
        let note_ph = ELF64_HDR_SIZE + ELF64_PHDR_SIZE;
        raw[note_ph + 32..note_ph + 40].copy_from_slice(&(note.len() as u64).to_le_bytes());
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::NoteTruncated));
    });

    test_case!("nxe_reject_bad_note_type", {
        let desc = valid_desc();
        let mut note = metadata_note(&desc);
        note[8..12].copy_from_slice(&2u32.to_le_bytes()); // type != NT_NEODOS_META
        let raw = build_nxe(0x1000, Some(&note));
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::NoteBadType));
    });

    test_case!("nxe_reject_truncated_tlv_header", {
        let desc = [NEM_PRODUCT_NAME as u8, 0x00]; // only 2 bytes
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::TagTruncated));
    });

    test_case!("nxe_reject_tag_length_overflow", {
        let mut desc = Vec::new();
        desc.extend_from_slice(&NEM_PRODUCT_NAME.to_le_bytes());
        desc.extend_from_slice(&8u16.to_le_bytes()); // claims 8 bytes
        desc.extend_from_slice(b"ab"); // only 2 present
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        test_eq!(validate_nxe(&raw), Err(NxeValidationError::TagLengthOverflow));
    });

    test_case!("nxe_reject_missing_required_tag", {
        let mut desc = Vec::new();
        desc.extend_from_slice(&tlv(NEM_PRODUCT_NAME, b"testnxe"));
        // NEM_PRODUCT_VER deliberately absent.
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        test_eq!(
            validate_nxe(&raw),
            Err(NxeValidationError::MissingRequiredTag(NEM_PRODUCT_VER))
        );
    });

    test_case!("nxe_reject_empty_required_tag", {
        let mut desc = Vec::new();
        desc.extend_from_slice(&tlv(NEM_PRODUCT_NAME, b""));
        desc.extend_from_slice(&tlv(NEM_PRODUCT_VER, b"1.0.0"));
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        test_eq!(
            validate_nxe(&raw),
            Err(NxeValidationError::MissingRequiredTag(NEM_PRODUCT_NAME))
        );
    });

    test_case!("nxe_reject_bad_fixed_tag_length", {
        let mut desc = valid_desc();
        desc.extend_from_slice(&tlv(NEM_MANIFEST_FLAGS, &[1, 0])); // must be 4 bytes
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        test_eq!(
            validate_nxe(&raw),
            Err(NxeValidationError::BadTagLength(NEM_MANIFEST_FLAGS))
        );
    });

    test_case!("nxe_accept_unknown_tag", {
        let mut desc = valid_desc();
        desc.extend_from_slice(&tlv(0x1234, b"future"));
        let note = metadata_note(&desc);
        let raw = build_nxe(0x1000, Some(&note));
        test_true!(validate_nxe(&raw).is_ok());
    });

    test_case!("nxe_accept_foreign_note_before_neodos", {
        // A GNU-style note (name "GNU\0") must be skipped, not rejected.
        let mut segment = Vec::new();
        segment.extend_from_slice(&4u32.to_le_bytes()); // namesz
        segment.extend_from_slice(&4u32.to_le_bytes()); // descsz
        segment.extend_from_slice(&3u32.to_le_bytes()); // NT_GNU_BUILD_ID
        segment.extend_from_slice(b"GNU\0");
        segment.extend_from_slice(b"abcd");
        let desc = valid_desc();
        segment.extend_from_slice(&metadata_note(&desc));

        let raw = build_nxe(0x1000, Some(&segment));
        let info = validate_nxe(&raw);
        test_true!(info.is_ok());
        test_true!(info.unwrap().note_present);
    });
}
