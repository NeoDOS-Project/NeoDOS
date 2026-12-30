//! NXP1 container: strict parser, verifier and deterministic builder.
//! v1.1 adds a footer, SHA-256 per file/payload, formal manifest tags and an
//! optional Ed25519 signature block; v1.0 packages remain readable.

use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::{
    crc32, ed25519_sign, ed25519_verify, key_id, public_from_seed, sha256, SHA256_LEN,
    SIGNATURE_LEN,
};
use crate::error::Error;
use crate::meta::{self, PackageKind, PackageMeta};
use crate::tlv;
use crate::trust::TrustStore;
use crate::version::Version;

/// Magic `"NXP1"` as a little-endian `u32`.
pub const MAGIC: u32 = 0x3150_584E;
pub const HEADER_SIZE: usize = 32;
pub const ENTRY_SIZE: usize = 32;
pub const MAX_ENTRIES: usize = 2048;
pub const MAX_PATH: usize = 128;
pub const MAX_COMPONENT: usize = 48;
pub const MAX_DEPTH: usize = 8;
pub const MAX_FILE_SIZE: usize = 64 * 1024 * 1024;
pub const MAX_TOTAL_SIZE: usize = 256 * 1024 * 1024;
pub const MAX_MANIFEST: usize = 64 * 1024;
pub const FOOTER_SIZE: usize = 12;
pub const SIGNATURE_BLOCK_SIZE: usize = 78;

pub const FLAG_SIGNED: u32 = 1;
pub const FLAG_COMPRESSED: u32 = 2;

pub const FILE_EXEC: u32 = 1;
pub const FILE_CONFIG: u32 = 2;
pub const FILE_LOCALE: u32 = 4;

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

/// Parsed header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub version_major: u16,
    pub version_minor: u16,
    pub flags: u32,
    pub manifest_offset: u32,
    pub manifest_size: u32,
    pub entry_count: u32,
    pub signature_offset: u32,
}

/// Parsed signature block metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignatureBlock<'a> {
    pub key_algorithm: u16,
    pub key_id: u32,
    pub signature: &'a [u8; SIGNATURE_LEN],
}

/// One file inside the container.
#[derive(Clone, Copy, Debug)]
pub struct File<'a> {
    pub path: &'a str,
    pub data: &'a [u8],
    pub crc32: u32,
    pub flags: u32,
}

impl<'a> File<'a> {
    pub fn sha256(&self) -> [u8; SHA256_LEN] {
        sha256(self.data)
    }
}

/// Parsed NXP view over the raw bytes.
#[derive(Clone, Copy, Debug)]
pub struct Nxp<'a> {
    data: &'a [u8],
    pub header: Header,
    manifest: &'a [u8],
    entries: &'a [u8],
    string_pool_start: usize,
    data_start: usize,
    data_end: usize,
    footer_offset: usize,
}

impl<'a> Nxp<'a> {
    pub fn manifest(&self) -> &'a [u8] {
        self.manifest
    }

    pub fn entries(&self) -> &'a [u8] {
        self.entries
    }

    pub fn data_start(&self) -> usize {
        self.data_start
    }

    pub fn data_end(&self) -> usize {
        self.data_end
    }

    pub fn footer_offset(&self) -> usize {
        self.footer_offset
    }

    /// True when the container carries a signature block.
    pub fn is_signed(&self) -> bool {
        self.header.flags & FLAG_SIGNED != 0
    }

    /// True for v1.1+ containers carrying hashes and a footer.
    pub fn has_hashes(&self) -> bool {
        self.header.version_minor >= 1
    }

    /// First value for a TLV tag (`NAME`, `VER `, ...).
    pub fn manifest_value(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        for item in tlv::TlvIter::new(self.manifest) {
            let Ok(record) = item else { return None };
            if &record.tag == tag {
                return Some(record.value);
            }
        }
        None
    }

    pub fn manifest_str(&self, tag: &[u8; 4]) -> Option<&'a str> {
        core::str::from_utf8(self.manifest_value(tag)?).ok()
    }

    /// Parse and validate the complete manifest metadata.
    pub fn meta(&self) -> Result<PackageMeta, Error> {
        meta::parse(self.manifest)
    }

    /// Iterate over the file table (structure already validated by `parse`).
    pub fn files(&self) -> Files<'a> {
        Files {
            nxp: *self,
            index: 0,
        }
    }

    pub fn find_file(&self, path: &str) -> Option<File<'a>> {
        self.files().find(|f| f.path == path)
    }

    /// Parse the signature block, if present.
    pub fn signature_block(&self) -> Result<Option<SignatureBlock<'a>>, Error> {
        if !self.is_signed() {
            return Ok(None);
        }
        let off = self.header.signature_offset as usize;
        let block = self
            .data
            .get(
                off..off
                    .checked_add(SIGNATURE_BLOCK_SIZE)
                    .ok_or(Error::BadBounds)?,
            )
            .ok_or(Error::BadSignatureBlock)?;
        let size = rd_u32(block, 0).ok_or(Error::BadSignatureBlock)? as usize;
        let algo = rd_u16(block, 4).ok_or(Error::BadSignatureBlock)?;
        let kid = rd_u32(block, 6).ok_or(Error::BadSignatureBlock)?;
        let sig_off = rd_u32(block, 10).ok_or(Error::BadSignatureBlock)? as usize;
        if size != SIGNATURE_BLOCK_SIZE || algo != 0 {
            return Err(Error::BadSignatureBlock);
        }
        if sig_off != 14 || sig_off + SIGNATURE_LEN != size {
            return Err(Error::BadSignatureBlock);
        }
        let sig: &[u8; SIGNATURE_LEN] = block[14..78]
            .try_into()
            .map_err(|_| Error::BadSignatureBlock)?;
        Ok(Some(SignatureBlock {
            key_algorithm: algo,
            key_id: kid,
            signature: sig,
        }))
    }

    /// Verify per-file CRCs, SHA-256 hashes, payload hash and footer.
    pub fn verify(&self) -> Result<(), Error> {
        let meta = self.meta()?;
        if self.has_hashes() {
            if meta.payload_sha256.is_none() {
                return Err(Error::MissingHash);
            }
            // Hash incrementally so multi-MB packages do not double peak heap.
            let mut payload_hasher = libcrypto::Sha256::new();
            let mut total_len = 0usize;
            for file in self.files() {
                if crc32(file.data) != file.crc32 {
                    return Err(Error::BadCrc);
                }
                let Some((_, expected)) = meta.hashes.iter().find(|(p, _)| p == file.path) else {
                    return Err(Error::MissingHash);
                };
                if &sha256(file.data) != expected {
                    return Err(Error::BadHash);
                }
                total_len = total_len.saturating_add(file.data.len());
                if total_len > MAX_TOTAL_SIZE {
                    return Err(Error::TooLarge);
                }
                payload_hasher.update(file.data);
            }
            if Some(payload_hasher.finalize()) != meta.payload_sha256 {
                return Err(Error::PayloadHashMismatch);
            }
        } else {
            for file in self.files() {
                if crc32(file.data) != file.crc32 {
                    return Err(Error::BadCrc);
                }
            }
        }
        Ok(())
    }

    /// Verify signature against `trust`. Unsigned packages are rejected unless
    /// `trust.allow_unsigned` is set (developer policy).
    pub fn verify_trusted(&self, trust: &TrustStore) -> Result<Option<u32>, Error> {
        self.verify()?;
        if !self.is_signed() {
            return if trust.allow_unsigned {
                Ok(None)
            } else {
                Err(Error::UnsignedPackage)
            };
        }
        if !self.has_hashes() {
            return Err(Error::UnsupportedVersion);
        }
        let block = self.signature_block()?.ok_or(Error::BadSignatureBlock)?;
        let signed_bytes = &self.data[..self.header.signature_offset as usize];
        if !ed25519_verify(
            // The trust store resolves the key id to the public key.
            &trust
                .keys()
                .iter()
                .find(|(id, _)| *id == block.key_id && !trust.is_revoked(*id))
                .map(|(_, key)| *key)
                .ok_or_else(|| {
                    if trust.is_revoked(block.key_id) {
                        Error::RevokedKey
                    } else {
                        Error::UntrustedKey
                    }
                })?,
            signed_bytes,
            block.signature,
        ) {
            return Err(Error::BadSignature);
        }
        trust.verify(block.key_id, signed_bytes, block.signature)?;
        Ok(Some(block.key_id))
    }
}

/// Iterator over [`Nxp::files`].
pub struct Files<'a> {
    nxp: Nxp<'a>,
    index: usize,
}

impl<'a> Iterator for Files<'a> {
    type Item = File<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.nxp.header.entry_count as usize {
            return None;
        }
        let off = self.index * ENTRY_SIZE;
        self.index += 1;
        let e = self.nxp.entries.get(off..off + ENTRY_SIZE)?;
        let path_off = rd_u32(e, 0)? as usize;
        let data_off = rd_u32(e, 4)? as usize;
        let data_len = rd_u32(e, 8)? as usize;
        let crc = rd_u32(e, 12)?;
        let flags = rd_u32(e, 16)?;
        if path_off < self.nxp.string_pool_start || path_off >= self.nxp.data_start {
            return None;
        }
        let path_bytes = self.nxp.data.get(path_off..self.nxp.data_start)?;
        let end = path_bytes.iter().position(|&b| b == 0)?;
        let path = core::str::from_utf8(&path_bytes[..end]).ok()?;
        let data = self
            .nxp
            .data
            .get(data_off..data_off.checked_add(data_len)?)?;
        Some(File {
            path,
            data,
            crc32: crc,
            flags,
        })
    }
}

/// Deterministic relative package path validation.
pub fn valid_path(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_PATH || !path.is_ascii() {
        return false;
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') || path.contains(':') {
        return false;
    }
    if path.contains("//") {
        return false;
    }
    let mut depth = 0usize;
    for part in path.split('/') {
        depth += 1;
        if depth > MAX_DEPTH || part.is_empty() || part.len() > MAX_COMPONENT {
            return false;
        }
        if part == "." || part == ".." {
            return false;
        }
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return false;
        }
    }
    true
}

/// Parse an NXP container with strict bounds and path validation.
pub fn parse(data: &[u8]) -> Result<Nxp<'_>, Error> {
    if data.len() < HEADER_SIZE {
        return Err(Error::TooSmall);
    }
    if rd_u32(data, 0) != Some(MAGIC) {
        return Err(Error::BadMagic);
    }
    let stored_crc = rd_u32(data, 4).ok_or(Error::BadHeaderCrc)?;
    if stored_crc != crc32(&data[8..HEADER_SIZE]) {
        return Err(Error::BadHeaderCrc);
    }
    let header = Header {
        version_major: rd_u16(data, 8).ok_or(Error::BadBounds)?,
        version_minor: rd_u16(data, 10).ok_or(Error::BadBounds)?,
        flags: rd_u32(data, 12).ok_or(Error::BadBounds)?,
        manifest_offset: rd_u32(data, 16).ok_or(Error::BadBounds)?,
        manifest_size: rd_u32(data, 20).ok_or(Error::BadBounds)?,
        entry_count: rd_u32(data, 24).ok_or(Error::BadBounds)?,
        signature_offset: rd_u32(data, 28).ok_or(Error::BadBounds)?,
    };
    if header.version_major != 1 || header.version_minor > 1 {
        return Err(Error::UnsupportedVersion);
    }
    if header.flags & FLAG_COMPRESSED != 0 {
        return Err(Error::UnsupportedCompression);
    }
    if header.flags & !(FLAG_SIGNED | FLAG_COMPRESSED) != 0 {
        return Err(Error::UnsupportedVersion);
    }
    if header.entry_count as usize > MAX_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    let m_off = header.manifest_offset as usize;
    let m_len = header.manifest_size as usize;
    if m_off != HEADER_SIZE || m_len > MAX_MANIFEST {
        return Err(Error::BadBounds);
    }
    let manifest = data
        .get(m_off..m_off.checked_add(m_len).ok_or(Error::BadBounds)?)
        .ok_or(Error::BadBounds)?;
    meta::parse(manifest)?;

    let entries_start = m_off.checked_add(m_len).ok_or(Error::BadBounds)?;
    let entries_len = (header.entry_count as usize)
        .checked_mul(ENTRY_SIZE)
        .ok_or(Error::BadEntryTable)?;
    let entries = data
        .get(
            entries_start
                ..entries_start
                    .checked_add(entries_len)
                    .ok_or(Error::BadEntryTable)?,
        )
        .ok_or(Error::BadEntryTable)?;
    let string_pool_start = entries_start + entries_len;

    let mut data_start = if header.entry_count == 0 {
        string_pool_start
    } else {
        let first = rd_u32(entries, 4).ok_or(Error::BadEntryTable)? as usize;
        first
    };
    if data_start < string_pool_start || data_start > data.len() {
        return Err(Error::BadStringPool);
    }

    let signed = header.flags & FLAG_SIGNED != 0;
    let footer_offset;
    let body_end;
    if header.version_minor == 0 {
        if header.signature_offset != 0 || signed {
            return Err(Error::UnsupportedVersion);
        }
        footer_offset = data.len();
        body_end = data.len();
        data_start = if header.entry_count == 0 {
            string_pool_start
        } else {
            let first = rd_u32(entries, 4).ok_or(Error::BadEntryTable)? as usize;
            first
        };
        if data_start < string_pool_start || data_start > data.len() {
            return Err(Error::BadStringPool);
        }
    } else {
        if signed {
            let sig_off = header.signature_offset as usize;
            if sig_off < FOOTER_SIZE || sig_off > data.len() {
                return Err(Error::BadSignatureBlock);
            }
            if sig_off.checked_add(SIGNATURE_BLOCK_SIZE) != Some(data.len()) {
                return Err(Error::BadSignatureBlock);
            }
            footer_offset = sig_off - FOOTER_SIZE;
            body_end = footer_offset;
        } else {
            if header.signature_offset != 0 {
                return Err(Error::BadSignatureBlock);
            }
            footer_offset = data
                .len()
                .checked_sub(FOOTER_SIZE)
                .ok_or(Error::BadFooter)?;
            body_end = footer_offset;
        }
        if footer_offset < data_start {
            return Err(Error::BadFooter);
        }
        let footer = &data[footer_offset..footer_offset + FOOTER_SIZE];
        let manifest_crc = rd_u32(footer, 0).ok_or(Error::BadFooter)?;
        let table_crc = rd_u32(footer, 4).ok_or(Error::BadFooter)?;
        let footer_crc = rd_u32(footer, 8).ok_or(Error::BadFooter)?;
        if footer_crc != crc32(&footer[..8])
            || manifest_crc != crc32(manifest)
            || table_crc != crc32(entries)
        {
            return Err(Error::BadFooter);
        }
    }

    // Validate entries, paths and duplicate/case collisions.
    let mut paths: Vec<&str> = Vec::with_capacity(header.entry_count as usize);
    let mut max_data_end = data_start;
    for i in 0..header.entry_count as usize {
        let e = &entries[i * ENTRY_SIZE..(i + 1) * ENTRY_SIZE];
        let path_off = rd_u32(e, 0).ok_or(Error::BadEntryTable)? as usize;
        let data_off = rd_u32(e, 4).ok_or(Error::BadEntryTable)? as usize;
        let data_len = rd_u32(e, 8).ok_or(Error::BadEntryTable)? as usize;
        if data_len > MAX_FILE_SIZE {
            return Err(Error::TooLarge);
        }
        if path_off < string_pool_start || path_off >= data_start {
            return Err(Error::BadStringPool);
        }
        let pool = data.get(path_off..data_start).ok_or(Error::BadStringPool)?;
        let nul = pool
            .iter()
            .position(|&b| b == 0)
            .ok_or(Error::BadStringPool)?;
        let path = core::str::from_utf8(&pool[..nul]).map_err(|_| Error::BadPath)?;
        if !valid_path(path) {
            return Err(Error::BadPath);
        }
        if paths.iter().any(|p| *p == path) {
            return Err(Error::DuplicatePath);
        }
        if paths.iter().any(|p| p.eq_ignore_ascii_case(path)) {
            return Err(Error::CaseCollision);
        }
        paths.push(path);
        let end = data_off.checked_add(data_len).ok_or(Error::BadBounds)?;
        if data_off < data_start || end > body_end || data_off > data.len() {
            return Err(Error::BadBounds);
        }
        if end > max_data_end {
            max_data_end = end;
        }
    }
    if header.entry_count > 0 {
        let first = rd_u32(entries, 4).ok_or(Error::BadEntryTable)? as usize;
        data_start = if first < data_start {
            first
        } else {
            data_start
        };
        // data_start was already validated against the string pool above.
        let _ = first;
    }
    let _ = max_data_end;
    Ok(Nxp {
        data,
        header,
        manifest,
        entries,
        string_pool_start,
        data_start,
        data_end: body_end,
        footer_offset,
    })
}

/// One file to place in a new package.
pub struct BuildFile<'a> {
    pub path: &'a str,
    pub data: &'a [u8],
    pub flags: u32,
}

/// Complete package build description.
pub struct BuildSpec<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub description: &'a str,
    pub author: &'a str,
    pub license: &'a str,
    pub arch: &'a str,
    pub kind: PackageKind,
    pub core: bool,
    pub boot: bool,
    pub no_kernel: bool,
    pub min_os: &'a str,
    pub release_counter: u64,
    pub deps: &'a [&'a str],
    pub optional_deps: &'a [&'a str],
    pub conflicts: &'a [&'a str],
    pub replaces: &'a [&'a str],
    pub provides: &'a [&'a str],
    pub scripts: [&'a str; 4],
    pub files: &'a [BuildFile<'a>],
    pub sign_seed: Option<[u8; 32]>,
}

fn check_build(spec: &BuildSpec<'_>) -> Result<Vec<[u8; SHA256_LEN]>, Error> {
    if spec.name.is_empty() || spec.name.len() > meta::MAX_NAME || !spec.name.is_ascii() {
        return Err(Error::BadManifest);
    }
    Version::parse(spec.version).ok_or(Error::BadVersion)?;
    if spec.arch.is_empty() || spec.arch.len() > 32 {
        return Err(Error::MissingField);
    }
    if !spec.min_os.is_empty() && Version::parse(spec.min_os).is_none() {
        return Err(Error::BadVersion);
    }
    if spec.files.len() > MAX_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    let mut total = 0usize;
    for (i, f) in spec.files.iter().enumerate() {
        if !valid_path(f.path) {
            return Err(Error::BadPath);
        }
        if f.data.len() > MAX_FILE_SIZE {
            return Err(Error::TooLarge);
        }
        total = total.checked_add(f.data.len()).ok_or(Error::TooLarge)?;
        if total > MAX_TOTAL_SIZE {
            return Err(Error::TooLarge);
        }
        for other in &spec.files[..i] {
            if other.path == f.path {
                return Err(Error::DuplicatePath);
            }
            if other.path.eq_ignore_ascii_case(f.path) {
                return Err(Error::CaseCollision);
            }
        }
    }
    for dep in spec
        .deps
        .iter()
        .chain(spec.optional_deps.iter())
        .chain(spec.conflicts.iter())
        .chain(spec.replaces.iter())
    {
        crate::meta::DepEntry::parse(dep, false)?;
    }
    for prov in spec.provides {
        if prov.is_empty() || prov.len() > meta::MAX_NAME || !prov.is_ascii() {
            return Err(Error::BadManifest);
        }
    }
    Ok(spec.files.iter().map(|f| sha256(f.data)).collect())
}

fn build_manifest(spec: &BuildSpec<'_>, hashes: &[[u8; SHA256_LEN]]) -> Result<Vec<u8>, Error> {
    let mut m = Vec::new();
    let mut put_s = |tag: &[u8; 4], value: &str| tlv::append(&mut m, tag, value.as_bytes());
    put_s(b"NAME", spec.name);
    put_s(b"VER ", spec.version);
    if !spec.description.is_empty() {
        put_s(b"DESC", spec.description);
    }
    if !spec.author.is_empty() {
        put_s(b"AUTH", spec.author);
    }
    if !spec.license.is_empty() {
        put_s(b"LICE", spec.license);
    }
    put_s(b"ARCH", spec.arch);
    put_s(b"KIND", spec.kind.as_str());
    put_s(b"CORE", if spec.core { "1" } else { "0" });
    put_s(b"BOOT", if spec.boot { "1" } else { "0" });
    put_s(b"NOKR", if spec.no_kernel { "1" } else { "0" });
    if !spec.min_os.is_empty() {
        put_s(b"MINO", spec.min_os);
    }
    let rel = {
        use core::fmt::Write;
        let mut s = String::new();
        let _ = write!(s, "{}", spec.release_counter);
        s
    };
    put_s(b"REL ", &rel);
    for dep in spec.deps {
        put_s(b"DEP ", dep);
    }
    for dep in spec.optional_deps {
        put_s(b"DEPO", dep);
    }
    for dep in spec.conflicts {
        put_s(b"CONF", dep);
    }
    for dep in spec.replaces {
        put_s(b"REPL", dep);
    }
    for prov in spec.provides {
        put_s(b"PROV", prov);
    }
    for (tag, val) in [
        (b"PREI", spec.scripts[0]),
        (b"POIN", spec.scripts[1]),
        (b"PRER", spec.scripts[2]),
        (b"PORE", spec.scripts[3]),
    ] {
        if !val.is_empty() {
            put_s(tag, val);
        }
    }
    for (file, digest) in spec.files.iter().zip(hashes.iter()) {
        let mut value = Vec::with_capacity(2 + file.path.len() + SHA256_LEN);
        value.extend_from_slice(&(file.path.len() as u16).to_le_bytes());
        value.extend_from_slice(file.path.as_bytes());
        value.extend_from_slice(digest);
        tlv::append(&mut m, b"HASH", &value);
    }
    let mut concat = Vec::new();
    for f in spec.files {
        concat.extend_from_slice(f.data);
    }
    tlv::append(&mut m, b"PSHA", &sha256(&concat));
    if m.len() > MAX_MANIFEST {
        return Err(Error::TooLarge);
    }
    Ok(m)
}

/// Build a complete v1.1 package (optionally signed) into `out`.
pub fn build_package_into(out: &mut [u8], spec: &BuildSpec<'_>) -> Result<usize, Error> {
    let hashes = check_build(spec)?;
    let manifest = build_manifest(spec, &hashes)?;
    let entries_len = spec.files.len() * ENTRY_SIZE;
    let strings_len: usize = spec.files.iter().map(|f| f.path.len() + 1).sum();
    let data_len: usize = spec.files.iter().map(|f| f.data.len()).sum();
    let signed = spec.sign_seed.is_some();
    let sig_len = if signed { SIGNATURE_BLOCK_SIZE } else { 0 };
    let body_end = HEADER_SIZE
        .checked_add(manifest.len())
        .and_then(|v| v.checked_add(entries_len))
        .and_then(|v| v.checked_add(strings_len))
        .and_then(|v| v.checked_add(data_len))
        .and_then(|v| v.checked_add(FOOTER_SIZE))
        .ok_or(Error::BadBounds)?;
    let total = body_end.checked_add(sig_len).ok_or(Error::BadBounds)?;
    if total > out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[..total].fill(0);
    wr_u32(out, 0, MAGIC);
    wr_u16(out, 8, 1);
    wr_u16(out, 10, 1);
    wr_u32(out, 12, if signed { FLAG_SIGNED } else { 0 });
    wr_u32(out, 16, HEADER_SIZE as u32);
    wr_u32(out, 20, manifest.len() as u32);
    wr_u32(out, 24, spec.files.len() as u32);
    wr_u32(out, 28, if signed { body_end as u32 } else { 0 });

    let entries_start = HEADER_SIZE + manifest.len();
    let strings_start = entries_start + entries_len;
    let data_start = strings_start + strings_len;
    out[HEADER_SIZE..HEADER_SIZE + manifest.len()].copy_from_slice(&manifest);
    let mut str_pos = strings_start;
    let mut data_pos = data_start;
    for (i, f) in spec.files.iter().enumerate() {
        let e = entries_start + i * ENTRY_SIZE;
        wr_u32(out, e, str_pos as u32);
        wr_u32(out, e + 4, data_pos as u32);
        wr_u32(out, e + 8, f.data.len() as u32);
        wr_u32(out, e + 12, crc32(f.data));
        wr_u32(out, e + 16, f.flags);
        wr_u32(out, e + 20, 0);
        out[str_pos..str_pos + f.path.len()].copy_from_slice(f.path.as_bytes());
        str_pos += f.path.len() + 1;
        out[data_pos..data_pos + f.data.len()].copy_from_slice(f.data);
        data_pos += f.data.len();
    }
    let footer = body_end - FOOTER_SIZE;
    wr_u32(out, footer, crc32(&manifest));
    wr_u32(
        out,
        footer + 4,
        crc32(&out[entries_start..entries_start + entries_len]),
    );
    let footer_crc = crc32(&out[footer..footer + 8]);
    wr_u32(out, footer + 8, footer_crc);
    let header_crc = crc32(&out[8..HEADER_SIZE]);
    wr_u32(out, 4, header_crc);

    if let Some(seed) = spec.sign_seed {
        let pk = public_from_seed(&seed).ok_or(Error::BadSignature)?;
        let kid = key_id(&pk);
        let mut sig = [0u8; SIGNATURE_LEN];
        if !ed25519_sign(&seed, &out[..body_end], &mut sig) {
            return Err(Error::BadSignature);
        }
        wr_u32(out, body_end, SIGNATURE_BLOCK_SIZE as u32);
        wr_u16(out, body_end + 4, 0);
        wr_u32(out, body_end + 6, kid);
        wr_u32(out, body_end + 10, 14);
        out[body_end + 14..body_end + 78].copy_from_slice(&sig);
    }
    Ok(total)
}

/// Backwards-compatible builder for an unsigned v1.1 package.
pub fn build_into(
    out: &mut [u8],
    name: &str,
    version: &str,
    description: &str,
    arch: &str,
    files: &[BuildFile<'_>],
) -> Result<usize, Error> {
    let spec = BuildSpec {
        name,
        version,
        description,
        author: "",
        license: "",
        arch,
        kind: PackageKind::from_legacy_name(name),
        core: false,
        boot: false,
        no_kernel: false,
        min_os: "",
        release_counter: 0,
        deps: &[],
        optional_deps: &[],
        conflicts: &[],
        replaces: &[],
        provides: &[],
        scripts: ["", "", "", ""],
        files,
        sign_seed: None,
    };
    build_package_into(out, &spec)
}
