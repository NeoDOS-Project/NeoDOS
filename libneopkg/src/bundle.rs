//! NeoDOS deployment bundle (`.nxb`, magic `NXB1`).
//!
//! A bundle embeds an ordered list of `.nxp` artifacts plus identity metadata
//! and an Ed25519 signature over the whole container. The package manager —
//! not the bundle — performs the installation.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::crypto::crc32;
use crate::error::Error;
use crate::sig;
use crate::tlv::{self, TlvIter};
use crate::trust::TrustStore;
use crate::version::Version;

pub const MAGIC: u32 = 0x3142_584E; // "NXB1"
pub const HEADER_SIZE: usize = 32;
pub const FLAG_SIGNED: u32 = 1;
pub const MAX_ARTIFACTS: usize = 64;
pub const MAX_ARTIFACT_SIZE: usize = 64 * 1024 * 1024;
pub const MAX_TOTAL_SIZE: usize = 256 * 1024 * 1024;

fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

fn wr_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Bundle metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleMeta {
    pub name: String,
    pub version: Version,
    pub description: String,
    pub min_os: Option<Version>,
    pub arch: String,
    pub release_counter: u64,
}

/// One embedded artifact.
#[derive(Clone, Copy, Debug)]
pub struct Artifact<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
}

/// Parsed bundle view.
#[derive(Clone, Debug)]
pub struct Bundle<'a> {
    raw: &'a [u8],
    meta: BundleMeta,
    artifacts: Vec<Artifact<'a>>,
    signed: bool,
    sig_off: usize,
}

impl<'a> Bundle<'a> {
    pub fn meta(&self) -> &BundleMeta {
        &self.meta
    }

    pub fn artifacts(&self) -> &[Artifact<'a>] {
        &self.artifacts
    }

    pub fn is_signed(&self) -> bool {
        self.signed
    }

    pub fn verify_signature(&self, trust: &TrustStore) -> Result<Option<u32>, Error> {
        if !self.signed {
            return if trust.allow_unsigned {
                Ok(None)
            } else {
                Err(Error::UnsignedPackage)
            };
        }
        Ok(Some(sig::verify_signature_block(
            self.raw,
            self.sig_off,
            trust,
        )?))
    }
}

fn parse_meta(bytes: &[u8]) -> Result<BundleMeta, Error> {
    let mut name = None;
    let mut version = None;
    let mut description = String::new();
    let mut min_os = None;
    let mut arch = String::new();
    let mut rel = 0u64;
    for item in TlvIter::new(bytes) {
        let record = item.map_err(|_| Error::BadManifest)?;
        let v = record.value;
        let text = || core::str::from_utf8(v).map_err(|_| Error::BadManifest);
        match &record.tag {
            b"NAME" => name = Some(text()?.to_string()),
            b"VER " => version = Some(Version::parse(text()?).ok_or(Error::BadVersion)?),
            b"DESC" => description = text()?.to_string(),
            b"MINO" => min_os = Some(Version::parse(text()?).ok_or(Error::BadVersion)?),
            b"ARCH" => arch = text()?.to_string(),
            b"REL " => {
                if v.len() != 8 {
                    return Err(Error::BadManifest);
                }
                let mut b = [0u8; 8];
                b.copy_from_slice(v);
                rel = u64::from_le_bytes(b);
            }
            _ => {}
        }
    }
    Ok(BundleMeta {
        name: name.ok_or(Error::MissingField)?,
        version: version.ok_or(Error::MissingField)?,
        description,
        min_os,
        arch,
        release_counter: rel,
    })
}

fn valid_artifact_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

/// Parse a bundle with strict structural validation.
pub fn parse(data: &[u8]) -> Result<Bundle<'_>, Error> {
    if data.len() < HEADER_SIZE || data.len() > MAX_TOTAL_SIZE + 64 * 1024 {
        return Err(Error::TooSmall);
    }
    if rd_u32(data, 0) != Some(MAGIC) {
        return Err(Error::BadMagic);
    }
    let stored_crc = rd_u32(data, 4).ok_or(Error::BadHeaderCrc)?;
    if stored_crc != crc32(&data[8..HEADER_SIZE]) {
        return Err(Error::BadHeaderCrc);
    }
    let major = rd_u16(data, 8).ok_or(Error::BadBounds)?;
    let minor = rd_u16(data, 10).ok_or(Error::BadBounds)?;
    if major != 1 || minor > 0 {
        return Err(Error::UnsupportedVersion);
    }
    let flags = rd_u32(data, 12).ok_or(Error::BadBounds)?;
    if flags & !FLAG_SIGNED != 0 {
        return Err(Error::UnsupportedVersion);
    }
    let signed = flags & FLAG_SIGNED != 0;
    let meta_len = rd_u32(data, 16).ok_or(Error::BadBounds)? as usize;
    let count = rd_u32(data, 20).ok_or(Error::BadBounds)? as usize;
    let sig_off = rd_u32(data, 24).ok_or(Error::BadBounds)? as usize;
    if count > MAX_ARTIFACTS || meta_len > 16 * 1024 {
        return Err(Error::TooManyEntries);
    }
    let meta_end = HEADER_SIZE.checked_add(meta_len).ok_or(Error::BadBounds)?;
    if meta_end > data.len() {
        return Err(Error::BadBounds);
    }
    let meta = parse_meta(&data[HEADER_SIZE..meta_end])?;
    let mut pos = meta_end;
    let mut artifacts = Vec::with_capacity(count);
    let mut total = 0usize;
    for _ in 0..count {
        if pos + 2 > data.len() {
            return Err(Error::BadBounds);
        }
        let name_len = rd_u16(data, pos).ok_or(Error::BadBounds)? as usize;
        pos += 2;
        if name_len == 0 || name_len > 128 || pos + name_len + 4 > data.len() {
            return Err(Error::BadBounds);
        }
        let name = core::str::from_utf8(&data[pos..pos + name_len]).map_err(|_| Error::BadPath)?;
        if !valid_artifact_name(name) {
            return Err(Error::BadPath);
        }
        pos += name_len;
        let len = rd_u32(data, pos).ok_or(Error::BadBounds)? as usize;
        pos += 4;
        if len > MAX_ARTIFACT_SIZE {
            return Err(Error::TooLarge);
        }
        total = total.checked_add(len).ok_or(Error::TooLarge)?;
        if total > MAX_TOTAL_SIZE {
            return Err(Error::TooLarge);
        }
        let end = pos.checked_add(len).ok_or(Error::BadBounds)?;
        if end > data.len() {
            return Err(Error::BadBounds);
        }
        artifacts.push(Artifact {
            name,
            data: &data[pos..end],
        });
        pos = end;
    }
    if signed {
        if sig_off != pos || sig_off + sig::BLOCK_SIZE != data.len() {
            return Err(Error::BadSignatureBlock);
        }
    } else if sig_off != 0 || pos != data.len() {
        return Err(Error::BadBounds);
    }
    Ok(Bundle {
        raw: data,
        meta,
        artifacts,
        signed,
        sig_off,
    })
}

/// Input artifact for building a bundle.
pub struct BundleArtifact<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
}

/// Build an NXB1 bundle; optionally signed with `sign_seed`.
pub fn build_into(
    out: &mut [u8],
    name: &str,
    version: &str,
    description: &str,
    min_os: &str,
    arch: &str,
    release_counter: u64,
    artifacts: &[BundleArtifact<'_>],
    sign_seed: Option<[u8; 32]>,
) -> Result<usize, Error> {
    if artifacts.is_empty() || artifacts.len() > MAX_ARTIFACTS {
        return Err(Error::TooManyEntries);
    }
    Version::parse(version).ok_or(Error::BadVersion)?;
    if !min_os.is_empty() && Version::parse(min_os).is_none() {
        return Err(Error::BadVersion);
    }
    let mut meta = Vec::new();
    tlv::append(&mut meta, b"NAME", name.as_bytes());
    tlv::append(&mut meta, b"VER ", version.as_bytes());
    if !description.is_empty() {
        tlv::append(&mut meta, b"DESC", description.as_bytes());
    }
    if !min_os.is_empty() {
        tlv::append(&mut meta, b"MINO", min_os.as_bytes());
    }
    tlv::append(&mut meta, b"ARCH", arch.as_bytes());
    tlv::append(&mut meta, b"REL ", &release_counter.to_le_bytes());
    if meta.len() > 16 * 1024 {
        return Err(Error::TooLarge);
    }
    let mut body_len = 0usize;
    let mut total_payload = 0usize;
    for art in artifacts {
        if !valid_artifact_name(art.name) {
            return Err(Error::BadPath);
        }
        if art.data.len() > MAX_ARTIFACT_SIZE {
            return Err(Error::TooLarge);
        }
        total_payload = total_payload
            .checked_add(art.data.len())
            .ok_or(Error::TooLarge)?;
        if total_payload > MAX_TOTAL_SIZE {
            return Err(Error::TooLarge);
        }
        body_len = body_len
            .checked_add(2 + art.name.len() + 4 + art.data.len())
            .ok_or(Error::TooLarge)?;
    }
    let signed = sign_seed.is_some();
    let sig_off = HEADER_SIZE + meta.len() + body_len;
    let total = sig_off + if signed { sig::BLOCK_SIZE } else { 0 };
    if total > out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[..total].fill(0);
    wr_u32(out, 0, MAGIC);
    wr_u16(out, 8, 1);
    wr_u16(out, 10, 0);
    wr_u32(out, 12, if signed { FLAG_SIGNED } else { 0 });
    wr_u32(out, 16, meta.len() as u32);
    wr_u32(out, 20, artifacts.len() as u32);
    wr_u32(out, 24, if signed { sig_off as u32 } else { 0 });
    wr_u32(out, 28, 0);
    out[HEADER_SIZE..HEADER_SIZE + meta.len()].copy_from_slice(&meta);
    let mut pos = HEADER_SIZE + meta.len();
    for art in artifacts {
        wr_u16(out, pos, art.name.len() as u16);
        pos += 2;
        out[pos..pos + art.name.len()].copy_from_slice(art.name.as_bytes());
        pos += art.name.len();
        wr_u32(out, pos, art.data.len() as u32);
        pos += 4;
        out[pos..pos + art.data.len()].copy_from_slice(art.data);
        pos += art.data.len();
    }
    let header_crc = crc32(&out[8..HEADER_SIZE]);
    wr_u32(out, 4, header_crc);
    if let Some(seed) = sign_seed {
        sig::write_signature_block(out, sig_off, &seed)?;
    }
    Ok(total)
}
