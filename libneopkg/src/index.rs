//! Signed repository index (`.nxi`, magic `NXI1`).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::crypto::{crc32, SHA256_LEN};
use crate::error::Error;
use crate::meta::{DepEntry, PackageKind};
use crate::sig;
use crate::tlv::{self, TlvIter};
use crate::trust::TrustStore;
use crate::version::{Version, VersionReq};

pub const MAGIC: u32 = 0x3149_584E; // "NXI1"
pub const HEADER_SIZE: usize = 32;
pub const FLAG_SIGNED: u32 = 1;
pub const MAX_ENTRIES: usize = 4096;
pub const MAX_ENTRY_BYTES: usize = 64 * 1024;
pub const MAX_INDEX_BYTES: usize = 4 * 1024 * 1024;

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

fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    let mut out = [0u8; 8];
    for i in 0..8 {
        out[i] = *b.get(off + i)?;
    }
    Some(u64::from_le_bytes(out))
}

fn wr_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// One package version available in a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub name: String,
    pub version: Version,
    pub kind: PackageKind,
    /// Relative path of the `.nxp` inside the repository.
    pub path: String,
    pub size: u32,
    pub crc32: u32,
    pub sha256: [u8; SHA256_LEN],
    pub release_counter: u64,
    pub min_os: Option<Version>,
    pub arch: String,
    pub deps: Vec<DepEntry>,
    pub conflicts: Vec<DepEntry>,
    pub replaces: Vec<DepEntry>,
    pub provides: Vec<String>,
    /// Repository name when loaded by the engine (not serialized).
    pub repo: String,
}

impl IndexEntry {
    pub fn artifact_url(&self, repo_url: &str) -> String {
        let base = repo_url.trim_end_matches('/');
        let path = self.path.trim_start_matches('/');
        let mut out = String::with_capacity(base.len() + 1 + path.len());
        out.push_str(base);
        out.push('/');
        out.push_str(path);
        out
    }
}

/// Parsed repository index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryIndex {
    pub timestamp: u64,
    pub entries: Vec<IndexEntry>,
    pub signed: bool,
}

fn parse_entry(rec: &[u8]) -> Result<IndexEntry, Error> {
    let mut name = None;
    let mut version = None;
    let mut kind = None;
    let mut path = None;
    let mut size = None;
    let mut crc = None;
    let mut sha = None;
    let mut rel = 0u64;
    let mut min_os = None;
    let mut arch = String::new();
    let mut deps = Vec::new();
    let mut conflicts = Vec::new();
    let mut replaces = Vec::new();
    let mut provides = Vec::new();
    for item in TlvIter::new(rec) {
        let record = item.map_err(|_| Error::RepoIndexInvalid)?;
        let v = record.value;
        let text = || core::str::from_utf8(v).map_err(|_| Error::RepoIndexInvalid);
        match &record.tag {
            b"NAME" => {
                let s = text()?.to_string();
                if s.is_empty() || s.len() > 128 {
                    return Err(Error::RepoIndexInvalid);
                }
                name = Some(s);
            }
            b"VER " => {
                let v = text()?;
                version = Some(Version::parse(v).ok_or(Error::RepoIndexInvalid)?);
            }
            b"KIND" => kind = Some(PackageKind::parse(text()?).ok_or(Error::RepoIndexInvalid)?),
            b"PATH" => {
                let s = text()?.to_string();
                if s.is_empty() || s.len() > 256 || s.starts_with('/') || s.contains("..") {
                    return Err(Error::RepoIndexInvalid);
                }
                path = Some(s);
            }
            b"SIZE" => {
                if v.len() != 4 {
                    return Err(Error::RepoIndexInvalid);
                }
                size = Some(rd_u32(v, 0).ok_or(Error::RepoIndexInvalid)?);
            }
            b"CRC " => {
                if v.len() != 4 {
                    return Err(Error::RepoIndexInvalid);
                }
                crc = Some(rd_u32(v, 0).ok_or(Error::RepoIndexInvalid)?);
            }
            b"SHA2" => {
                if v.len() != SHA256_LEN {
                    return Err(Error::RepoIndexInvalid);
                }
                let mut d = [0u8; SHA256_LEN];
                d.copy_from_slice(v);
                sha = Some(d);
            }
            b"REL " => {
                if v.len() != 8 {
                    return Err(Error::RepoIndexInvalid);
                }
                rel = rd_u64(v, 0).ok_or(Error::RepoIndexInvalid)?;
            }
            b"MINO" => min_os = Some(Version::parse(text()?).ok_or(Error::RepoIndexInvalid)?),
            b"ARCH" => arch = text()?.to_string(),
            b"DEP " => {
                deps.push(DepEntry::parse(text()?, false).map_err(|_| Error::RepoIndexInvalid)?)
            }
            b"DEPO" => {
                deps.push(DepEntry::parse(text()?, true).map_err(|_| Error::RepoIndexInvalid)?)
            }
            b"CONF" => conflicts
                .push(DepEntry::parse(text()?, false).map_err(|_| Error::RepoIndexInvalid)?),
            b"REPL" => {
                replaces.push(DepEntry::parse(text()?, false).map_err(|_| Error::RepoIndexInvalid)?)
            }
            b"PROV" => provides.push(text()?.to_string()),
            _ => {}
        }
    }
    let name = name.ok_or(Error::RepoIndexInvalid)?;
    let version = version.ok_or(Error::RepoIndexInvalid)?;
    let path = path.ok_or(Error::RepoIndexInvalid)?;
    let sha256 = sha.ok_or(Error::RepoIndexInvalid)?;
    let size = size.ok_or(Error::RepoIndexInvalid)?;
    let crc32 = crc.ok_or(Error::RepoIndexInvalid)?;
    let kind = kind.unwrap_or_else(|| PackageKind::from_legacy_name(&name));
    if arch.is_empty() {
        arch.push_str("x86_64");
    }
    Ok(IndexEntry {
        name,
        version,
        kind,
        path,
        size,
        crc32,
        sha256,
        release_counter: rel,
        min_os,
        arch,
        deps,
        conflicts,
        replaces,
        provides,
        repo: String::new(),
    })
}

/// Parse an NXI1 index; structure and bounds are validated eagerly.
pub fn parse(data: &[u8]) -> Result<RepositoryIndex, Error> {
    if data.len() < HEADER_SIZE || data.len() > MAX_INDEX_BYTES {
        return Err(Error::RepoIndexInvalid);
    }
    if rd_u32(data, 0) != Some(MAGIC) {
        return Err(Error::RepoIndexInvalid);
    }
    let stored = rd_u32(data, 4).ok_or(Error::RepoIndexInvalid)?;
    if stored != crc32(&data[8..HEADER_SIZE]) {
        return Err(Error::BadHeaderCrc);
    }
    let major = rd_u16(data, 8).ok_or(Error::RepoIndexInvalid)?;
    let minor = rd_u16(data, 10).ok_or(Error::RepoIndexInvalid)?;
    if major != 1 || minor > 0 {
        return Err(Error::UnsupportedVersion);
    }
    let flags = rd_u32(data, 12).ok_or(Error::RepoIndexInvalid)?;
    let signed = flags & FLAG_SIGNED != 0;
    let timestamp = rd_u64(data, 16).ok_or(Error::RepoIndexInvalid)?;
    let count = rd_u32(data, 24).ok_or(Error::RepoIndexInvalid)? as usize;
    let sig_off = rd_u32(data, 28).ok_or(Error::RepoIndexInvalid)? as usize;
    if count > MAX_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    let mut pos = HEADER_SIZE;
    let mut entries = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        if pos + 4 > data.len() {
            return Err(Error::RepoIndexInvalid);
        }
        let len = rd_u32(data, pos).ok_or(Error::RepoIndexInvalid)? as usize;
        pos += 4;
        if len == 0 || len > MAX_ENTRY_BYTES || pos + len > data.len() {
            return Err(Error::RepoIndexInvalid);
        }
        entries.push(parse_entry(&data[pos..pos + len])?);
        pos += len;
    }
    if signed {
        if sig_off != pos || sig_off + sig::BLOCK_SIZE != data.len() {
            return Err(Error::BadSignatureBlock);
        }
    } else if sig_off != 0 || pos != data.len() {
        return Err(Error::RepoIndexInvalid);
    }
    Ok(RepositoryIndex {
        timestamp,
        entries,
        signed,
    })
}

impl RepositoryIndex {
    /// Find the highest matching version of `name` (or a provider).
    pub fn find(&self, name: &str, req: &VersionReq) -> Option<&IndexEntry> {
        self.entries
            .iter()
            .filter(|e| {
                (e.name == name || e.provides.iter().any(|p| p == name)) && req.matches(&e.version)
            })
            .max_by(|a, b| a.version.cmp(&b.version))
    }

    pub fn latest(&self, name: &str) -> Option<&IndexEntry> {
        self.find(name, &VersionReq::any())
    }

    pub fn verify_signature(&self, raw: &[u8], trust: &TrustStore) -> Result<Option<u32>, Error> {
        if !self.signed {
            return if trust.allow_unsigned {
                Ok(None)
            } else {
                Err(Error::UnsignedPackage)
            };
        }
        let sig_off = rd_u32(raw, 28).ok_or(Error::RepoIndexInvalid)? as usize;
        Ok(Some(sig::verify_signature_block(raw, sig_off, trust)?))
    }
}

fn append_str_tlv(out: &mut Vec<u8>, tag: &[u8; 4], value: &str) {
    tlv::append(out, tag, value.as_bytes());
}

fn entry_body(entry: &IndexEntry) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    append_str_tlv(&mut body, b"NAME", &entry.name);
    append_str_tlv(&mut body, b"VER ", &entry.version.to_string());
    append_str_tlv(&mut body, b"KIND", entry.kind.as_str());
    append_str_tlv(&mut body, b"PATH", &entry.path);
    tlv::append(&mut body, b"SIZE", &entry.size.to_le_bytes());
    tlv::append(&mut body, b"CRC ", &entry.crc32.to_le_bytes());
    tlv::append(&mut body, b"SHA2", &entry.sha256);
    tlv::append(&mut body, b"REL ", &entry.release_counter.to_le_bytes());
    if let Some(min) = &entry.min_os {
        append_str_tlv(&mut body, b"MINO", &min.to_string());
    }
    if !entry.arch.is_empty() {
        append_str_tlv(&mut body, b"ARCH", &entry.arch);
    }
    for dep in &entry.deps {
        let tag = if dep.optional { b"DEPO" } else { b"DEP " };
        let text = format_dep(dep);
        append_str_tlv(&mut body, tag, &text);
    }
    for dep in &entry.conflicts {
        append_str_tlv(&mut body, b"CONF", &format_dep(dep));
    }
    for dep in &entry.replaces {
        append_str_tlv(&mut body, b"REPL", &format_dep(dep));
    }
    for prov in &entry.provides {
        append_str_tlv(&mut body, b"PROV", prov);
    }
    if body.len() > MAX_ENTRY_BYTES {
        return Err(Error::TooLarge);
    }
    Ok(body)
}

fn format_dep(dep: &DepEntry) -> String {
    let mut out = String::from(dep.name.as_str());
    if !dep.req.any {
        out.push(':');
        use core::fmt::Write;
        let _ = write!(out, "{}", dep.req);
    }
    out
}

/// Build an NXI1 index; sign when `sign_seed` is provided.
pub fn build_into(
    out: &mut [u8],
    timestamp: u64,
    entries: &[IndexEntry],
    sign_seed: Option<[u8; 32]>,
) -> Result<usize, Error> {
    if entries.len() > MAX_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    let mut bodies = Vec::with_capacity(entries.len());
    for entry in entries {
        bodies.push(entry_body(entry)?);
    }
    let mut cursor = HEADER_SIZE;
    for body in &bodies {
        cursor = cursor.checked_add(4 + body.len()).ok_or(Error::TooLarge)?;
    }
    let signed = sign_seed.is_some();
    let sig_off = if signed { cursor } else { 0 };
    let total = cursor + if signed { sig::BLOCK_SIZE } else { 0 };
    if total > out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[..total].fill(0);
    wr_u32(out, 0, MAGIC);
    wr_u16(out, 8, 1);
    wr_u16(out, 10, 0);
    wr_u32(out, 12, if signed { FLAG_SIGNED } else { 0 });
    out[16..24].copy_from_slice(&timestamp.to_le_bytes());
    wr_u32(out, 24, entries.len() as u32);
    wr_u32(out, 28, sig_off as u32);
    let mut pos = HEADER_SIZE;
    for body in &bodies {
        wr_u32(out, pos, body.len() as u32);
        pos += 4;
        out[pos..pos + body.len()].copy_from_slice(body);
        pos += body.len();
    }
    let header_crc = crc32(&out[8..HEADER_SIZE]);
    wr_u32(out, 4, header_crc);
    if let Some(seed) = sign_seed {
        sig::write_signature_block(out, cursor, &seed)?;
    }
    Ok(total)
}
