//! NXE digital signatures (`NXE-ECO-15`, #89).
//!
//! NXE binaries may carry an Ed25519 signature in the `.note.neodos` metadata
//! note (tag `NEM_SIGNATURE` = `0x0011`, 64 bytes). The loader verifies it
//! **before** mapping the image; the policy decides what happens when the
//! signature is absent or does not verify.
//!
//! ## Signed bytes
//!
//! The signed message is the concatenation of:
//!
//! 1. the domain separator [`SIGNATURE_DOMAIN`],
//! 2. every byte of the file *before* the 64 signature bytes, and
//! 3. every byte of the file *after* the 64 signature bytes.
//!
//! In other words, the signature covers the whole file with the signature
//! value removed. That binds the ELF headers, the program headers, every
//! section (including the metadata note length fields) and the section-header
//! table, so the signature cannot be moved to another tag or another file.
//!
//! ## Policy
//!
//! `\Registry\Machine\Software\NeoDOS\Security\NxeSignaturePolicy` (`REG_SZ`):
//!
//! | Value | Behaviour |
//! |-------|-----------|
//! | `off` (default) | Unsigned images load; failures are debug-logged |
//! | `warn` | Unsigned/invalid images load; one warning per image |
//! | `enforce` | Unsigned/invalid images are rejected |
//!
//! A *structurally malformed* signature (wrong tag length, duplicate tag,
//! broken note) is always rejected, regardless of policy: it is a malformed
//! image, not merely an unsigned one.
//!
//! ## Trusted keys
//!
//! Verification tries the embedded key ([`NXE_PUBLIC_KEY`], overridable at
//! build time with `NXE_PUBLIC_KEY=<64 hex chars>`) and every 32-byte
//! `REG_BINARY` value under
//! `\Registry\Machine\Software\NeoDOS\Security\NxeKeys`. A key value name is
//! the key's SHA-256 hex fingerprint by convention; it is not interpreted.
//!
//! Format reference: `docs/userland/nxe-format.md`. Policy and provisioning:
//! `docs/security/nxe-signatures.md`.

use alloc::vec::Vec;

use crate::log::LogSubsys;

// ── Format constants ───────────────────────────────────────────────────

/// TLV tag carrying the signature (`NEM_SIGNATURE`, previously reserved).
pub const SIGNATURE_TAG: u16 = 0x0011;
/// An Ed25519 signature is always exactly 64 bytes.
pub const SIGNATURE_LEN: usize = 64;
/// Domain separator prepended to the signed file bytes.
pub const SIGNATURE_DOMAIN: &[u8] = b"NeoDOS-NXE-Signature-v1\0";

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const SHT_NOTE: u32 = 7;
const NOTE_TYPE_META: u32 = 1;
const NOTE_NAME: &[u8] = b"NeoDOS";

/// ELF `namesz` includes the NUL terminator: `"NeoDOS\0"` is 7 bytes and is
/// padded to 8; older images wrote 8. Accept both with trailing NUL padding.
fn is_note_name(name: &[u8]) -> bool {
    (name.len() == 7 || name.len() == 8)
        && name.starts_with(NOTE_NAME)
        && name[NOTE_NAME.len()..].iter().all(|&b| b == 0)
}
const NOTE_SECTION_NAME: &[u8] = b".note.neodos";

const ELF_SHDR_SIZE: usize = 64;
const ELF_HEADER_SIZE: usize = 64;

/// Development seed used by `tools/nxesig` when no key is supplied.
///
/// Kept here as documentation; the kernel only embeds the public half.
/// `NeoDOS-NXE-dev-seed-000000000001` (exactly 32 bytes).
pub const NXE_DEV_SEED: &[u8; 32] = b"NeoDOS-NXE-dev-seed-000000000001";

/// Public key corresponding to [`NXE_DEV_SEED`].
pub const NXE_DEV_PUBLIC_KEY: [u8; 32] = [
    0xAD, 0xA5, 0x3E, 0x67, 0x24, 0x3E, 0x94, 0x6B, 0x44, 0x26, 0x3D, 0xAD, 0xF6, 0x53, 0x58, 0xFE,
    0xBC, 0xB1, 0x91, 0x3F, 0x43, 0x52, 0xAD, 0x28, 0xE5, 0x37, 0xD7, 0x86, 0x82, 0x29, 0xB0, 0xFC,
];

const fn hex_nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0xFF,
    }
}

/// Parse a 64-hex-character public key, falling back to the development key.
const fn key_from_hex(s: &str) -> [u8; 32] {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return NXE_DEV_PUBLIC_KEY;
    }
    let mut out = [0u8; 32];
    let mut i = 0usize;
    while i < 32 {
        let hi = hex_nibble(bytes[i * 2]);
        let lo = hex_nibble(bytes[i * 2 + 1]);
        if hi == 0xFF || lo == 0xFF {
            return NXE_DEV_PUBLIC_KEY;
        }
        out[i] = (hi << 4) | lo;
        i += 1;
    }
    out
}

/// Embedded trust anchor: `NXE_PUBLIC_KEY` when the image sets it, otherwise
/// the deterministic development key.
pub const NXE_PUBLIC_KEY: [u8; 32] = match option_env!("NXE_PUBLIC_KEY") {
    Some(hex) => key_from_hex(hex),
    None => NXE_DEV_PUBLIC_KEY,
};

// ── Errors and policy ──────────────────────────────────────────────────

/// Why an image failed (or could not be) verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NxeSigError {
    /// `.note.neodos` is not a valid NeoDOS metadata note.
    MalformedMetadata,
    /// `NEM_SIGNATURE` has a length other than 64 bytes.
    MalformedSignature,
    /// More than one `NEM_SIGNATURE` tag in the note.
    DuplicateSignature,
    /// The 64 signature bytes lie inside a `PT_LOAD` file range, so the
    /// unsigned hole would be mapped/executed (#1041).
    SignatureInsideLoad,
    /// The image has no signature tag.
    Unsigned,
    /// The signature is well formed but no trusted key verifies it (tampered
    /// image or a key that is not in the trust store).
    UntrustedKey,
}

impl NxeSigError {
    /// Short human-readable description used in load errors and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            NxeSigError::MalformedMetadata => "malformed .note.neodos metadata",
            NxeSigError::MalformedSignature => "malformed NXE signature tag (expected 64 bytes)",
            NxeSigError::DuplicateSignature => "duplicate NXE signature tag",
            NxeSigError::SignatureInsideLoad => "NXE signature overlaps a PT_LOAD segment",
            NxeSigError::Unsigned => "NXE image is not signed",
            NxeSigError::UntrustedKey => "NXE signature does not match any trusted key",
        }
    }

    /// Structural errors are rejected under every policy.
    pub fn is_structural(self) -> bool {
        matches!(
            self,
            NxeSigError::MalformedMetadata
                | NxeSigError::MalformedSignature
                | NxeSigError::DuplicateSignature
                | NxeSigError::SignatureInsideLoad
        )
    }
}

/// Registry-controlled verification policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignaturePolicy {
    /// Never reject; debug-log failures (default).
    Off,
    /// Load, but warn once per image when the signature is absent/invalid.
    Warn,
    /// Reject unsigned or invalid images.
    Enforce,
}

impl SignaturePolicy {
    /// Parse the Registry string value (case-insensitive, surrounding spaces
    /// ignored). Unknown values fall back to [`SignaturePolicy::Off`].
    pub fn parse(value: &str) -> Self {
        let value = value.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
        if value.eq_ignore_ascii_case("enforce") {
            SignaturePolicy::Enforce
        } else if value.eq_ignore_ascii_case("warn") {
            SignaturePolicy::Warn
        } else {
            SignaturePolicy::Off
        }
    }

    /// Registry spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            SignaturePolicy::Off => "off",
            SignaturePolicy::Warn => "warn",
            SignaturePolicy::Enforce => "enforce",
        }
    }
}

// ── Byte helpers ───────────────────────────────────────────────────────

fn u16_at(data: &[u8], off: usize) -> Option<u16> {
    let bytes = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], off: usize) -> Option<u32> {
    let bytes = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u64_at(data: &[u8], off: usize) -> Option<u64> {
    let bytes = data.get(off..off + 8)?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    Some(u64::from_le_bytes(raw))
}

fn slice_at(data: &[u8], off: u64, size: u64) -> Option<&[u8]> {
    let start = usize::try_from(off).ok()?;
    let len = usize::try_from(size).ok()?;
    let end = start.checked_add(len)?;
    data.get(start..end)
}

/// A signature found in the file.
struct SignatureRef {
    /// Absolute file offset of the 64 signature bytes.
    offset: usize,
    bytes: [u8; SIGNATURE_LEN],
}

// ── ELF metadata discovery ─────────────────────────────────────────────

/// Locate the `.note.neodos` section.
///
/// Returns `Ok(None)` for images without sections or without the note: those
/// are simply unsigned. Only a note that exists but is unparsable is an error.
fn find_note_section(data: &[u8]) -> Result<Option<(usize, &[u8])>, NxeSigError> {
    if data.len() < ELF_HEADER_SIZE
        || data[0..4] != ELF_MAGIC
        || data[4] != ELFCLASS64
        || data[5] != ELFDATA2LSB
    {
        return Ok(None);
    }

    let shoff = match u64_at(data, 0x28) {
        Some(v) => v,
        None => return Ok(None),
    };
    let shentsize = match u16_at(data, 0x3A) {
        Some(v) => v as usize,
        None => return Ok(None),
    };
    let shnum = match u16_at(data, 0x3C) {
        Some(v) => v as usize,
        None => return Ok(None),
    };
    let shstrndx = match u16_at(data, 0x3E) {
        Some(v) => v as usize,
        None => return Ok(None),
    };

    // Stripped images have no section table; they are unsigned, not malformed.
    if shoff == 0 || shnum == 0 || shentsize != ELF_SHDR_SIZE || shstrndx >= shnum {
        return Ok(None);
    }
    let table_start = match usize::try_from(shoff) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let table_end = match table_start.checked_add(shnum * ELF_SHDR_SIZE) {
        Some(end) => end,
        None => return Ok(None),
    };
    if table_end > data.len() {
        return Ok(None);
    }

    let str_hdr = table_start + shstrndx * ELF_SHDR_SIZE;
    let str_off = u64_at(data, str_hdr + 24).ok_or(NxeSigError::MalformedMetadata)?;
    let str_size = u64_at(data, str_hdr + 32).ok_or(NxeSigError::MalformedMetadata)?;
    let strtab = slice_at(data, str_off, str_size).ok_or(NxeSigError::MalformedMetadata)?;

    for i in 0..shnum {
        let hdr = table_start + i * ELF_SHDR_SIZE;
        let sh_type = u32_at(data, hdr + 4).ok_or(NxeSigError::MalformedMetadata)?;
        if sh_type != SHT_NOTE {
            continue;
        }
        let name_off = u32_at(data, hdr).ok_or(NxeSigError::MalformedMetadata)? as usize;
        let name = match strtab.get(name_off..) {
            Some(rest) => {
                let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
                &rest[..end]
            }
            None => continue,
        };
        if name != NOTE_SECTION_NAME {
            continue;
        }
        let sec_off = u64_at(data, hdr + 24).ok_or(NxeSigError::MalformedMetadata)?;
        let sec_size = u64_at(data, hdr + 32).ok_or(NxeSigError::MalformedMetadata)?;
        let bytes = slice_at(data, sec_off, sec_size).ok_or(NxeSigError::MalformedMetadata)?;
        let off = usize::try_from(sec_off).map_err(|_| NxeSigError::MalformedMetadata)?;
        return Ok(Some((off, bytes)));
    }

    Ok(None)
}

/// Parse the note descriptor and return the signature TLV, if present.
fn parse_signature(note_offset: usize, note: &[u8]) -> Result<Option<SignatureRef>, NxeSigError> {
    if note.len() < 20 {
        return Err(NxeSigError::MalformedMetadata);
    }
    let namesz = u32_at(note, 0).ok_or(NxeSigError::MalformedMetadata)? as usize;
    let descsz = u32_at(note, 4).ok_or(NxeSigError::MalformedMetadata)? as usize;
    let note_type = u32_at(note, 8).ok_or(NxeSigError::MalformedMetadata)?;
    if note_type != NOTE_TYPE_META || !(namesz == 7 || namesz == 8) {
        return Err(NxeSigError::MalformedMetadata);
    }
    let name_start = 12;
    let name_end = name_start + namesz;
    // The descriptor starts at the next 4-byte boundary after the name.
    let desc_start = name_start + ((namesz + 3) & !3);
    let desc_end = desc_start
        .checked_add(descsz)
        .ok_or(NxeSigError::MalformedMetadata)?;
    let name = note
        .get(name_start..name_end)
        .ok_or(NxeSigError::MalformedMetadata)?;
    if !is_note_name(name) {
        return Err(NxeSigError::MalformedMetadata);
    }
    let desc = note
        .get(desc_start..desc_end)
        .ok_or(NxeSigError::MalformedMetadata)?;

    let mut found: Option<SignatureRef> = None;
    let mut pos = 0usize;
    while pos < desc.len() {
        let tag = u16_at(desc, pos).ok_or(NxeSigError::MalformedMetadata)?;
        let len = u16_at(desc, pos + 2).ok_or(NxeSigError::MalformedMetadata)? as usize;
        pos += 4;
        let value = desc
            .get(pos..pos + len)
            .ok_or(NxeSigError::MalformedMetadata)?;
        if tag == SIGNATURE_TAG {
            if len != SIGNATURE_LEN {
                return Err(NxeSigError::MalformedSignature);
            }
            if found.is_some() {
                return Err(NxeSigError::DuplicateSignature);
            }
            let mut bytes = [0u8; SIGNATURE_LEN];
            bytes.copy_from_slice(value);
            let offset = note_offset
                .checked_add(desc_start)
                .and_then(|v| v.checked_add(pos))
                .ok_or(NxeSigError::MalformedMetadata)?;
            found = Some(SignatureRef { offset, bytes });
        }
        pos += len;
    }
    Ok(found)
}

// ── Verification ───────────────────────────────────────────────────────

/// True when the 64-byte signature hole overlaps any `PT_LOAD` file range.
/// Those bytes are excluded from the signed message, so allowing them inside a
/// loadable segment would let an attacker modify mapped/executed code without
/// invalidating the signature (#1041).
fn signature_overlaps_load(data: &[u8], sig_start: usize, sig_end: usize) -> bool {
    if data.len() < 64 || data[0..4] != [0x7f, b'E', b'L', b'F'] {
        return false;
    }
    let phoff = u64_at(data, 32).unwrap_or(0) as usize;
    let phentsize = u16_at(data, 54).unwrap_or(0) as usize;
    let phnum = u16_at(data, 56).unwrap_or(0) as usize;
    if phentsize < 56 || phnum == 0 {
        return false;
    }
    for i in 0..phnum {
        let off = match phoff.checked_add(i.saturating_mul(phentsize)) {
            Some(v) => v,
            None => break,
        };
        if off.checked_add(56).map_or(true, |end| end > data.len()) {
            break;
        }
        if u32_at(data, off) != Some(1) {
            continue;
        }
        let p_offset = u64_at(data, off + 8).unwrap_or(0);
        let p_filesz = u64_at(data, off + 32).unwrap_or(0);
        let start = match usize::try_from(p_offset) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let end = match usize::try_from(p_filesz)
            .ok()
            .and_then(|len| start.checked_add(len))
        {
            Some(v) => v,
            None => continue,
        };
        if sig_start < end && start < sig_end {
            return true;
        }
    }
    false
}

/// Verify `data` against `keys`, returning the matching trusted key.
///
/// The 64 signature bytes are not part of the message; everything else is,
/// prefixed with [`SIGNATURE_DOMAIN`].
pub fn verify_with_keys(data: &[u8], keys: &[[u8; 32]]) -> Result<[u8; 32], NxeSigError> {
    let (note_offset, note) = match find_note_section(data)? {
        Some(found) => found,
        None => return Err(NxeSigError::Unsigned),
    };
    let signature = match parse_signature(note_offset, note)? {
        Some(sig) => sig,
        None => return Err(NxeSigError::Unsigned),
    };

    // Reject impossible offsets before slicing (defence in depth; the note
    // bounds already guarantee them).
    let sig_end = signature
        .offset
        .checked_add(SIGNATURE_LEN)
        .filter(|end| *end <= data.len())
        .ok_or(NxeSigError::MalformedMetadata)?;
    if signature_overlaps_load(data, signature.offset, sig_end) {
        return Err(NxeSigError::SignatureInsideLoad);
    }

    let mut message = Vec::with_capacity(SIGNATURE_DOMAIN.len() + data.len() - SIGNATURE_LEN);
    message.extend_from_slice(SIGNATURE_DOMAIN);
    message.extend_from_slice(&data[..signature.offset]);
    message.extend_from_slice(&data[sig_end..]);

    for key in keys {
        if libcrypto::ed25519::verify(key, &message, &signature.bytes) {
            return Ok(*key);
        }
    }
    Err(NxeSigError::UntrustedKey)
}

// ── Warn-once bookkeeping ──────────────────────────────────────────────

const MAX_WARNED: usize = 64;
static WARNED: spin::Mutex<Vec<u64>> = spin::Mutex::new(Vec::new());

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// True the first time a given image name is seen (bounded cache).
fn first_warning(name: &str) -> bool {
    let hash = fnv1a(name.as_bytes());
    let mut seen = WARNED.lock();
    if seen.contains(&hash) {
        return false;
    }
    if seen.len() >= MAX_WARNED {
        // Keep logging after the cache fills rather than hiding new images.
        return true;
    }
    seen.push(hash);
    true
}

// ── Policy evaluation ──────────────────────────────────────────────────

/// Apply `policy` to an already computed verification result.
///
/// Structural errors are always returned; absence and key mismatches follow
/// the policy. Kept pure (apart from the warn-once log) so tests can drive
/// every combination without a Registry.
pub fn apply_policy(
    policy: SignaturePolicy,
    result: Result<[u8; 32], NxeSigError>,
    name: &str,
) -> Result<(), NxeSigError> {
    match result {
        Ok(_key) => Ok(()),
        Err(error) if error.is_structural() => Err(error),
        Err(error) => match policy {
            SignaturePolicy::Off => {
                kdebug!(
                    LogSubsys::Security,
                    "NXE '{}': {} (policy=off)",
                    name,
                    error.as_str()
                );
                Ok(())
            }
            SignaturePolicy::Warn => {
                if first_warning(name) {
                    kwarn!(
                        LogSubsys::Security,
                        "NXE '{}': {} (policy=warn)",
                        name,
                        error.as_str()
                    );
                }
                Ok(())
            }
            SignaturePolicy::Enforce => Err(error),
        },
    }
}

// ── Registry-backed policy and key store ───────────────────────────────

const SOFTWARE_MOUNT: &str = "\\Registry\\Machine\\Software";
const SECURITY_KEY_PATH: &str = "NeoDOS\\Security";
const POLICY_VALUE: &str = "NxeSignaturePolicy";
const KEY_STORE_KEY: &str = "NxeKeys";
const MAX_TRUSTED_KEYS: usize = 16;

fn security_key() -> Option<u64> {
    let root = crate::cm::cm_hive_root_native_id(SOFTWARE_MOUNT)?;
    crate::cm::cm_open_key(root, SECURITY_KEY_PATH).ok()
}

/// Read the current policy from the Registry. A missing/unreadable value is
/// [`SignaturePolicy::Off`], so a registry that is not initialised yet never
/// blocks a boot.
pub fn current_policy() -> SignaturePolicy {
    let Some(key) = security_key() else {
        return SignaturePolicy::Off;
    };
    let Ok(value) = crate::cm::cm_query_value(key, POLICY_VALUE) else {
        return SignaturePolicy::Off;
    };
    if value.value_type == crate::cm::hive::REG_DWORD {
        return match value.as_dword() {
            Some(1) => SignaturePolicy::Warn,
            Some(2) => SignaturePolicy::Enforce,
            _ => SignaturePolicy::Off,
        };
    }
    SignaturePolicy::parse(value.as_str().unwrap_or("off"))
}

/// Embedded key plus every 32-byte `REG_BINARY` value under `NxeKeys`.
pub fn trusted_keys() -> Vec<[u8; 32]> {
    let mut keys = Vec::new();
    keys.push(NXE_PUBLIC_KEY);
    let Some(key) = security_key() else {
        return keys;
    };
    let Ok(store) = crate::cm::cm_open_key(key, KEY_STORE_KEY) else {
        return keys;
    };
    for index in 0..MAX_TRUSTED_KEYS as u32 {
        let Ok(name) = crate::cm::cm_enum_value(store, index) else {
            break;
        };
        let Ok(value) = crate::cm::cm_query_value(store, &name) else {
            continue;
        };
        if value.value_type != crate::cm::hive::REG_BINARY || value.data.len() != 32 {
            kwarn!(
                LogSubsys::Security,
                "NXE key store: ignoring '{}' (expected REG_BINARY[32])",
                name
            );
            continue;
        }
        let mut public_key = [0u8; 32];
        public_key.copy_from_slice(&value.data);
        if public_key == NXE_DEV_PUBLIC_KEY
            && first_warning("<registry-dev-public-key>")
        {
            kwarn!(
                LogSubsys::Security,
                "NXE key store '{}' contains the public development key; provision a production key before enabling enforce",
                name
            );
        }
        if !keys.contains(&public_key) {
            keys.push(public_key);
        }
    }
    keys
}

/// Verify an NXE image under the current Registry policy.
///
/// Called by the process-creation path before `load_elf`, so an image that
/// `enforce` rejects never touches the user slot.
pub fn check_image(data: &[u8], name: &str) -> Result<(), NxeSigError> {
    let policy = current_policy();
    if policy == SignaturePolicy::Enforce
        && NXE_PUBLIC_KEY == NXE_DEV_PUBLIC_KEY
        && first_warning("<development-key>")
    {
        kwarn!(
            LogSubsys::Security,
            "NXE signature policy is 'enforce' but only the development public key is embedded; set NXE_PUBLIC_KEY for production"
        );
    }
    let keys = trusted_keys();
    apply_policy(policy, verify_with_keys(data, &keys), name)
}

// ── Tests ──────────────────────────────────────────────────────────────

/// Register NXE signature tests with the kernel test framework.
pub fn register_nxe_sign_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    /// Build a minimal ELF64 image with `.note.neodos` + `.shstrtab` sections.
    fn build_image(desc: &[u8]) -> Vec<u8> {
        let note_len = 20 + desc.len();
        let shstrtab: &[u8] = b"\0.note.neodos\0.shstrtab\0";
        let header_len = 64usize;
        let note_off = header_len;
        let shstr_off = note_off + note_len;
        let shoff = shstr_off + shstrtab.len();
        let mut out = alloc::vec![0u8; shoff + 3 * 64];

        // ELF header.
        out[0..4].copy_from_slice(&ELF_MAGIC);
        out[4] = ELFCLASS64;
        out[5] = ELFDATA2LSB;
        out[6] = 1;
        out[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        out[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86_64
        out[0x28..0x30].copy_from_slice(&(shoff as u64).to_le_bytes());
        out[0x3A..0x3C].copy_from_slice(&64u16.to_le_bytes());
        out[0x3C..0x3E].copy_from_slice(&3u16.to_le_bytes());
        out[0x3E..0x40].copy_from_slice(&2u16.to_le_bytes());

        // Note.
        out[note_off..note_off + 4].copy_from_slice(&8u32.to_le_bytes());
        out[note_off + 4..note_off + 8].copy_from_slice(&(desc.len() as u32).to_le_bytes());
        out[note_off + 8..note_off + 12].copy_from_slice(&NOTE_TYPE_META.to_le_bytes());
        out[note_off + 12..note_off + 18].copy_from_slice(NOTE_NAME);
        out[note_off + 18..note_off + 20].fill(0); // NUL + pad (namesz = 8)
        out[note_off + 20..note_off + note_len].copy_from_slice(desc);
        out[shstr_off..shstr_off + shstrtab.len()].copy_from_slice(shstrtab);

        // Section headers: null, .note.neodos, .shstrtab.
        let note_hdr = shoff + 64;
        out[note_hdr..note_hdr + 4].copy_from_slice(&1u32.to_le_bytes());
        out[note_hdr + 4..note_hdr + 8].copy_from_slice(&SHT_NOTE.to_le_bytes());
        out[note_hdr + 24..note_hdr + 32].copy_from_slice(&(note_off as u64).to_le_bytes());
        out[note_hdr + 32..note_hdr + 40].copy_from_slice(&(note_len as u64).to_le_bytes());
        out[note_hdr + 48..note_hdr + 56].copy_from_slice(&4u64.to_le_bytes());

        let str_hdr = shoff + 128;
        out[str_hdr..str_hdr + 4].copy_from_slice(&14u32.to_le_bytes());
        out[str_hdr + 4..str_hdr + 8].copy_from_slice(&3u32.to_le_bytes()); // SHT_STRTAB
        out[str_hdr + 24..str_hdr + 32].copy_from_slice(&(shstr_off as u64).to_le_bytes());
        out[str_hdr + 32..str_hdr + 40].copy_from_slice(&(shstrtab.len() as u64).to_le_bytes());
        out[str_hdr + 48..str_hdr + 56].copy_from_slice(&1u64.to_le_bytes());
        out
    }

    fn signature_offset() -> usize {
        64 + 20 + 4
    }

    fn signed_desc() -> Vec<u8> {
        let mut desc = Vec::new();
        desc.extend_from_slice(&SIGNATURE_TAG.to_le_bytes());
        desc.extend_from_slice(&(SIGNATURE_LEN as u16).to_le_bytes());
        desc.extend_from_slice(&[0u8; SIGNATURE_LEN]);
        desc
    }

    fn sign_image(mut image: Vec<u8>) -> Vec<u8> {
        let off = signature_offset();
        let mut message = Vec::new();
        message.extend_from_slice(SIGNATURE_DOMAIN);
        message.extend_from_slice(&image[..off]);
        message.extend_from_slice(&image[off + SIGNATURE_LEN..]);
        let mut sig = [0u8; SIGNATURE_LEN];
        if !libcrypto::ed25519::sign(NXE_DEV_SEED, &message, &mut sig) {
            panic!("development key signing failed");
        }
        image[off..off + SIGNATURE_LEN].copy_from_slice(&sig);
        image
    }

    test_case!("nxe_sig_embedded_key_matches_dev_seed", {
        let derived = libcrypto::ed25519::public_from_seed(NXE_DEV_SEED).unwrap();
        test_eq!(derived, NXE_DEV_PUBLIC_KEY);
        test_eq!(NXE_PUBLIC_KEY, NXE_DEV_PUBLIC_KEY);
    });

    test_case!("nxe_sig_valid_accepted", {
        let image = sign_image(build_image(&signed_desc()));
        let result = verify_with_keys(&image, &[NXE_DEV_PUBLIC_KEY]);
        test_eq!(result, Ok(NXE_DEV_PUBLIC_KEY));
        test_true!(apply_policy(SignaturePolicy::Enforce, result, "valid.nxe").is_ok());
    });

    test_case!("nxe_sig_tampered_rejected", {
        let mut image = sign_image(build_image(&signed_desc()));
        // e_flags lives in the signed range and does not affect parsing here.
        image[0x30] ^= 0xFF;
        let result = verify_with_keys(&image, &[NXE_DEV_PUBLIC_KEY]);
        test_eq!(result, Err(NxeSigError::UntrustedKey));
        test_eq!(
            apply_policy(SignaturePolicy::Enforce, result, "tampered.nxe"),
            Err(NxeSigError::UntrustedKey)
        );
    });

    test_case!("nxe_sig_mismatched_key_rejected", {
        let image = sign_image(build_image(&signed_desc()));
        let other = [0x42u8; 32];
        test_eq!(
            verify_with_keys(&image, &[other]),
            Err(NxeSigError::UntrustedKey)
        );
    });

    test_case!("nxe_sig_missing_policy", {
        // A note with no signature tag is structurally valid but unsigned.
        let image = build_image(&[]);
        let result = verify_with_keys(&image, &[NXE_DEV_PUBLIC_KEY]);
        test_eq!(result, Err(NxeSigError::Unsigned));
        test_true!(apply_policy(SignaturePolicy::Off, result, "unsigned.nxe").is_ok());
        test_true!(apply_policy(SignaturePolicy::Warn, result, "unsigned.nxe").is_ok());
        test_eq!(
            apply_policy(SignaturePolicy::Enforce, result, "unsigned.nxe"),
            Err(NxeSigError::Unsigned)
        );

        // An image with no metadata note at all behaves the same way.
        let bare = build_image(&[]);
        test_eq!(
            verify_with_keys(&bare[..64], &[NXE_DEV_PUBLIC_KEY]),
            Err(NxeSigError::Unsigned)
        );
    });

    test_case!("nxe_sig_malformed_tag_rejected", {
        let mut desc = Vec::new();
        desc.extend_from_slice(&SIGNATURE_TAG.to_le_bytes());
        desc.extend_from_slice(&63u16.to_le_bytes());
        desc.extend_from_slice(&[0u8; 63]);
        let image = build_image(&desc);
        let result = verify_with_keys(&image, &[NXE_DEV_PUBLIC_KEY]);
        test_eq!(result, Err(NxeSigError::MalformedSignature));
        // Structural damage is rejected even with the permissive policy.
        test_eq!(
            apply_policy(SignaturePolicy::Off, result, "malformed.nxe"),
            Err(NxeSigError::MalformedSignature)
        );

        // A broken note header (wrong note type) is malformed metadata.
        let mut broken = build_image(&[]);
        broken[64 + 8] = 9;
        test_eq!(
            verify_with_keys(&broken, &[NXE_DEV_PUBLIC_KEY]),
            Err(NxeSigError::MalformedMetadata)
        );
    });

    test_case!("nxe_sig_duplicate_tag_rejected", {
        let mut desc = signed_desc();
        desc.extend_from_slice(&signed_desc());
        let image = build_image(&desc);
        test_eq!(
            verify_with_keys(&image, &[NXE_DEV_PUBLIC_KEY]),
            Err(NxeSigError::DuplicateSignature)
        );
    });

    test_case!("nxe_sig_rejects_hole_inside_pt_load", {
        // #1041: take a valid signed image with section headers, then add a
        // PT_LOAD whose file range covers the 64-byte signature hole; signing
        // the modified image must still be rejected before verification.
        let mut image = build_image(&signed_desc());
        let phoff = image.len();
        image.resize(phoff + 56, 0);
        // e_phoff / e_phentsize / e_phnum.
        image[0x20..0x28].copy_from_slice(&(phoff as u64).to_le_bytes());
        image[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        image[0x38..0x3A].copy_from_slice(&1u16.to_le_bytes());
        image[phoff..phoff + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        image[phoff + 8..phoff + 16].copy_from_slice(&0u64.to_le_bytes());
        let total_len = image.len() as u64;
        image[phoff + 32..phoff + 40].copy_from_slice(&total_len.to_le_bytes());
        image[phoff + 40..phoff + 48].copy_from_slice(&total_len.to_le_bytes());
        let image = sign_image(image);
        test_eq!(
            verify_with_keys(&image, &[NXE_DEV_PUBLIC_KEY]),
            Err(NxeSigError::SignatureInsideLoad)
        );
        test_true!(NxeSigError::SignatureInsideLoad.is_structural());
    });

    test_case!("nxe_sig_policy_parsing", {
        test_eq!(SignaturePolicy::parse("off"), SignaturePolicy::Off);
        test_eq!(SignaturePolicy::parse("WARN"), SignaturePolicy::Warn);
        test_eq!(
            SignaturePolicy::parse(" enforce\0"),
            SignaturePolicy::Enforce
        );
        test_eq!(SignaturePolicy::parse("bogus"), SignaturePolicy::Off);
    });
}
