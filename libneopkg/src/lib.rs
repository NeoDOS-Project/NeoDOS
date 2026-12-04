//! NXP package container v1.
//!
//! The pilot implements the documented `NXP1` layout: a 32-byte header, a TLV
//! manifest (`NAME`, `VER`, `DESC`, `ARCH`), a 32-byte entry table, a
//! null-terminated string pool, raw file data and no signature block yet
//! (`flags`/`signature_offset` are reserved). The locale pack keeps its own
//! Ed25519-signed `locale-pack.toml` inside the container, so authenticity is
//! checked by [`libi18n_pack`] until the generic NXP signature lands.
//!
//! Format reference: `docs/userland/nxp-format.md`.

#![no_std]

/// Magic `"NXP1"` as a little-endian `u32`.
pub const MAGIC: u32 = 0x3150_584E;
/// Header size in bytes.
pub const HEADER_SIZE: usize = 32;
/// Entry size in bytes.
pub const ENTRY_SIZE: usize = 32;
/// Maximum accepted file count (bounded by the 32-bit table arithmetic).
pub const MAX_ENTRIES: usize = 4096;
/// Maximum accepted path length.
pub const MAX_PATH: usize = 128;

/// Parse/verify/build error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TooSmall,
    BadMagic,
    BadHeaderCrc,
    BadBounds,
    BadEntryTable,
    BadStringPool,
    BadPath,
    DuplicatePath,
    TooManyEntries,
    BadManifest,
    BadCrc,
    BufferTooSmall,
}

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

/// One file inside the container.
#[derive(Clone, Copy, Debug)]
pub struct File<'a> {
    pub path: &'a str,
    pub data: &'a [u8],
    pub crc32: u32,
    pub flags: u32,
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
}

impl<'a> Nxp<'a> {
    pub fn manifest(&self) -> &'a [u8] {
        self.manifest
    }

    /// First value for a TLV tag (`NAME`, `VER`, ...).
    pub fn manifest_value(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        let mut p = 0usize;
        while p + 8 <= self.manifest.len() {
            let t = &self.manifest[p..p + 4];
            let len = rd_u32(self.manifest, p + 4)? as usize;
            let start = p + 8;
            let end = start.checked_add(len)?;
            if end > self.manifest.len() {
                return None;
            }
            if t == tag {
                return Some(&self.manifest[start..end]);
            }
            p = end;
        }
        None
    }

    pub fn manifest_str(&self, tag: &[u8; 4]) -> Option<&'a str> {
        core::str::from_utf8(self.manifest_value(tag)?).ok()
    }

    /// Iterate over the file table.
    pub fn files(&self) -> Files<'a> {
        Files {
            nxp: *self,
            index: 0,
        }
    }

    /// Verify per-file CRC32 values.
    pub fn verify(&self) -> Result<(), Error> {
        for file in self.files() {
            if libnlt::crc32(file.data) != file.crc32 {
                return Err(Error::BadCrc);
            }
        }
        Ok(())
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

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains("..")
        && !path.contains("//")
        && !path.ends_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

/// Parse an NXP container.
pub fn parse(data: &[u8]) -> Result<Nxp<'_>, Error> {
    if data.len() < HEADER_SIZE {
        return Err(Error::TooSmall);
    }
    if rd_u32(data, 0) != Some(MAGIC) {
        return Err(Error::BadMagic);
    }
    let stored_crc = rd_u32(data, 4).ok_or(Error::BadHeaderCrc)?;
    let calc = libnlt::crc32(&data[8..HEADER_SIZE]);
    if stored_crc != calc {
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
    if header.entry_count as usize > MAX_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    let m_off = header.manifest_offset as usize;
    let m_len = header.manifest_size as usize;
    let manifest = data
        .get(m_off..m_off.checked_add(m_len).ok_or(Error::BadBounds)?)
        .ok_or(Error::BadBounds)?;
    // Validate the TLV stream up front.
    let mut p = 0usize;
    while p < manifest.len() {
        if p + 8 > manifest.len() {
            return Err(Error::BadManifest);
        }
        let len = rd_u32(manifest, p + 4).ok_or(Error::BadManifest)? as usize;
        p = p.checked_add(8 + len).ok_or(Error::BadManifest)?;
        if p > manifest.len() {
            return Err(Error::BadManifest);
        }
    }
    let entries_start = m_off.checked_add(m_len).ok_or(Error::BadBounds)?;
    let entries_len = (header.entry_count as usize)
        .checked_mul(ENTRY_SIZE)
        .ok_or(Error::BadEntryTable)?;
    let entries = data
        .get(entries_start..entries_start.checked_add(entries_len).ok_or(Error::BadEntryTable)?)
        .ok_or(Error::BadEntryTable)?;
    let string_pool_start = entries_start + entries_len;
    // The data section starts after the string pool. The builder stores the
    // first file data offset there; an empty package has no data.
    let data_start = if header.entry_count == 0 {
        string_pool_start
    } else {
        let first = entries.get(4..8).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        first.ok_or(Error::BadEntryTable)?
    };
    if data_start < string_pool_start || data_start > data.len() {
        return Err(Error::BadStringPool);
    }
    let nxp = Nxp {
        data,
        header,
        manifest,
        entries,
        string_pool_start,
        data_start,
    };
    // Validate paths and duplicates eagerly: the iterator cannot report errors.
    for (i, file) in nxp.files().enumerate() {
        if !valid_path(file.path) {
            return Err(Error::BadPath);
        }
        for other in nxp.files().skip(i + 1) {
            if other.path == file.path {
                return Err(Error::DuplicatePath);
            }
        }
    }
    Ok(nxp)
}

/// One file to place in a new package.
pub struct BuildFile<'a> {
    pub path: &'a str,
    pub data: &'a [u8],
    pub flags: u32,
}

fn tlv_len(_tag: &[u8; 4], value_len: usize) -> usize {
    8 + value_len
}

fn put_tlv(out: &mut [u8], pos: &mut usize, tag: &[u8; 4], value: &[u8]) {
    out[*pos..*pos + 4].copy_from_slice(tag);
    wr_u32(out, *pos + 4, value.len() as u32);
    out[*pos + 8..*pos + 8 + value.len()].copy_from_slice(value);
    *pos += 8 + value.len();
}

/// Build an NXP1 container into `out`; returns its length.
pub fn build_into(
    out: &mut [u8],
    name: &str,
    version: &str,
    description: &str,
    arch: &str,
    files: &[BuildFile<'_>],
) -> Result<usize, Error> {
    if files.len() > MAX_ENTRIES {
        return Err(Error::TooManyEntries);
    }
    for (i, f) in files.iter().enumerate() {
        if !valid_path(f.path) {
            return Err(Error::BadPath);
        }
        for other in &files[..i] {
            if other.path == f.path {
                return Err(Error::DuplicatePath);
            }
        }
    }
    let manifest_len = tlv_len(b"NAME", name.len())
        + tlv_len(b"VER ", version.len())
        + tlv_len(b"DESC", description.len())
        + tlv_len(b"ARCH", arch.len());
    let entries_len = files.len() * ENTRY_SIZE;
    let strings_len: usize = files.iter().map(|f| f.path.len() + 1).sum();
    let data_len: usize = files.iter().map(|f| f.data.len()).sum();
    let total = HEADER_SIZE
        .checked_add(manifest_len)
        .and_then(|v| v.checked_add(entries_len))
        .and_then(|v| v.checked_add(strings_len))
        .and_then(|v| v.checked_add(data_len))
        .ok_or(Error::BadBounds)?;
    if total > out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[..total].fill(0);
    wr_u32(out, 0, MAGIC);
    wr_u16(out, 8, 1);
    wr_u16(out, 10, 0);
    wr_u32(out, 12, 0);
    wr_u32(out, 16, HEADER_SIZE as u32);
    wr_u32(out, 20, manifest_len as u32);
    wr_u32(out, 24, files.len() as u32);
    wr_u32(out, 28, 0);
    let mut pos = HEADER_SIZE;
    put_tlv(out, &mut pos, b"NAME", name.as_bytes());
    put_tlv(out, &mut pos, b"VER ", version.as_bytes());
    put_tlv(out, &mut pos, b"DESC", description.as_bytes());
    put_tlv(out, &mut pos, b"ARCH", arch.as_bytes());
    let entries_start = pos;
    let strings_start = entries_start + entries_len;
    let data_start = strings_start + strings_len;
    let mut str_pos = strings_start;
    let mut data_pos = data_start;
    for (i, f) in files.iter().enumerate() {
        let e = entries_start + i * ENTRY_SIZE;
        wr_u32(out, e, str_pos as u32);
        wr_u32(out, e + 4, data_pos as u32);
        wr_u32(out, e + 8, f.data.len() as u32);
        wr_u32(out, e + 12, libnlt::crc32(f.data));
        wr_u32(out, e + 16, f.flags);
        wr_u32(out, e + 20, 0);
        out[str_pos..str_pos + f.path.len()].copy_from_slice(f.path.as_bytes());
        str_pos += f.path.len() + 1;
        out[data_pos..data_pos + f.data.len()].copy_from_slice(f.data);
        data_pos += f.data.len();
    }
    let hcrc = libnlt::crc32(&out[8..HEADER_SIZE]);
    wr_u32(out, 4, hcrc);
    Ok(total)
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn sample() -> ([u8; 4096], usize) {
        let mut buf = [0u8; 4096];
        let files = [
            BuildFile { path: "es-ES/a.nlt", data: b"hello", flags: 4 },
            BuildFile { path: "es-ES/b.nlt", data: b"world!", flags: 4 },
        ];
        let n = build_into(&mut buf, "locale.es-ES", "1.0.0", "Spanish", "x86_64", &files).unwrap();
        (buf, n)
    }

    #[test]
    fn roundtrip_and_verify() {
        let (buf, n) = sample();
        let nxp = parse(&buf[..n]).unwrap();
        assert_eq!(nxp.manifest_str(b"NAME"), Some("locale.es-ES"));
        assert_eq!(nxp.header.entry_count, 2);
        let files: Vec<_> = nxp.files().collect();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "es-ES/a.nlt");
        assert_eq!(files[1].data, b"world!");
        nxp.verify().unwrap();
    }

    #[test]
    fn rejects_bad_magic_and_crc() {
        let (mut buf, n) = sample();
        buf[0] ^= 0xFF;
        assert_eq!(parse(&buf[..n]).unwrap_err(), Error::BadMagic);
        let (mut buf, n) = sample();
        let pos = n - 1;
        buf[pos] ^= 0xFF;
        let nxp = parse(&buf[..n]).unwrap();
        assert_eq!(nxp.verify().unwrap_err(), Error::BadCrc);
    }

    #[test]
    fn rejects_unsafe_paths() {
        let mut buf = [0u8; 512];
        let files = [BuildFile { path: "../evil.nlt", data: b"x", flags: 4 }];
        assert_eq!(
            build_into(&mut buf, "x", "1", "", "x86_64", &files).unwrap_err(),
            Error::BadPath
        );
    }
}
