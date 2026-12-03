//! Locale packs: a directed tree of NLT catalogs with a `locale-pack.toml`
//! manifest (design §7.7, phase 5).
//!
//! The manifest is a strict TOML subset so the same parser works on the host
//! tool and in Ring 3 without a TOML dependency:
//!
//! ```toml
//! [pack]
//! tag = "es-ES"
//! version = "1.0.0"
//! min_i18n_abi = 1
//!
//! [[files]]
//! path = "es-ES/ver.nlt"
//! crc32 = "be1866d8"
//! size = 189
//! ```
//!
//! Paths are relative, must stay under `<tag>/`, and must end in `.nlt`.
//! CRC32 (not SHA-256) is used because it is already implemented in `libnlt`
//! and available to Ring 3; the manifest version leaves room to add digests.

#![no_std]

#[cfg(test)]
extern crate std;

/// Maximum files accepted in one pack.
pub const MAX_FILES: usize = 64;
/// Maximum manifest size accepted by [`parse`].
pub const MAX_MANIFEST: usize = 16 * 1024;

/// Manifest/verification error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Manifest larger than [`MAX_MANIFEST`] or malformed TOML subset.
    BadSyntax,
    /// Required field missing.
    MissingField,
    /// More than [`MAX_FILES`] entries.
    TooManyFiles,
    /// `tag` is empty or too long.
    BadTag,
    /// Path escapes the tag directory, is absolute, or is not an `.nlt`.
    BadPath,
    /// Two entries with the same path (or a duplicate tag).
    Duplicate,
    /// `crc32` is not eight hexadecimal digits.
    BadCrc,
    /// `size` is zero or does not fit in `u32`.
    BadSize,
    /// The pack needs a newer i18n ABI than this client.
    UnsupportedAbi,
    /// File bytes do not match size/CRC, or are not a valid NLT.
    BadFile,
}

/// One catalog entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileEntry<'a> {
    pub path: &'a str,
    pub crc32: u32,
    pub size: u32,
}

/// Parsed manifest header plus its entries.
#[derive(Clone, Copy, Debug)]
pub struct Manifest<'a> {
    pub tag: &'a str,
    pub version: &'a str,
    pub min_i18n_abi: u32,
    pub files: &'a [FileEntry<'a>],
}

fn trim(mut s: &[u8]) -> &[u8] {
    while let Some((&b, rest)) = s.split_first() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((&b, rest)) = s.split_last() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn parse_quoted(value: &[u8]) -> Option<&str> {
    if value.len() < 2 || value[0] != b'"' || value[value.len() - 1] != b'"' {
        return None;
    }
    let inner = &value[1..value.len() - 1];
    if inner.contains(&b'"') {
        return None;
    }
    core::str::from_utf8(inner).ok()
}

fn parse_u32(value: &[u8]) -> Option<u32> {
    if value.is_empty() {
        return None;
    }
    let mut n = 0u32;
    for &b in value {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(n)
}

fn parse_hex_crc(value: &[u8]) -> Option<u32> {
    let text = parse_quoted(value)?;
    if text.len() != 8 {
        return None;
    }
    let mut n = 0u32;
    for b in text.bytes() {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        n = (n << 4) | digit as u32;
    }
    Some(n)
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 35
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn valid_path(path: &str, tag: &str) -> bool {
    if path.is_empty() || path.len() > 128 || path.starts_with('/') {
        return false;
    }
    if path.contains('\\') || path.contains("//") || !path.is_ascii() {
        return false;
    }
    let mut parts = path.split('/');
    if parts.next() != Some(tag) {
        return false;
    }
    let rest: heapless_rest::Components = heapless_rest::Components::new(parts);
    if rest.count() == 0 {
        return false;
    }
    if rest.has_dot() {
        return false;
    }
    path.ends_with(".nlt")
}

/// Tiny helper so `valid_path` stays allocation-free without pulling a crate.
mod heapless_rest {
    pub struct Components<'a> {
        inner: core::str::Split<'a, char>,
        count: usize,
        dot: bool,
    }

    impl<'a> Components<'a> {
        pub fn new(mut inner: core::str::Split<'a, char>) -> Self {
            let count = inner.clone().count();
            let dot = inner.any(|part| part == "." || part == ".." || part.is_empty());
            Self { inner, count, dot }
        }
        pub fn count(&self) -> usize {
            self.count
        }
        pub fn has_dot(&self) -> bool {
            self.dot || self.inner.clone().any(|p| p.is_empty())
        }
    }
}

/// Parse a `locale-pack.toml` manifest into `storage`.
pub fn parse<'a>(text: &'a [u8], storage: &'a mut [FileEntry<'a>]) -> Result<Manifest<'a>, Error> {
    if text.len() > MAX_MANIFEST {
        return Err(Error::BadSyntax);
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Section {
        None,
        Pack,
        File,
    }
    let mut section = Section::None;
    let mut tag: Option<&str> = None;
    let mut version: Option<&str> = None;
    let mut min_abi = 0u32;
    let mut count = 0usize;
    let mut current = FileEntry {
        path: "",
        crc32: 0,
        size: 0,
    };
    let mut current_has_crc = false;
    let mut current_has_size = false;

    let finish = |entry: &mut FileEntry<'a>,
                  has_crc: &mut bool,
                  has_size: &mut bool,
                  count: &mut usize,
                  storage: &mut [FileEntry<'a>]|
     -> Result<(), Error> {
        if entry.path.is_empty() {
            return Ok(());
        }
        if !*has_crc || !*has_size {
            return Err(Error::MissingField);
        }
        if *count >= storage.len() {
            return Err(Error::TooManyFiles);
        }
        storage[*count] = *entry;
        *count += 1;
        *entry = FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        };
        *has_crc = false;
        *has_size = false;
        Ok(())
    };

    for raw in text.split(|&b| b == b'\n') {
        let line = trim(raw);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if line == b"[pack]" {
            finish(
                &mut current,
                &mut current_has_crc,
                &mut current_has_size,
                &mut count,
                storage,
            )?;
            section = Section::Pack;
            continue;
        }
        if line == b"[[files]]" {
            finish(
                &mut current,
                &mut current_has_crc,
                &mut current_has_size,
                &mut count,
                storage,
            )?;
            section = Section::File;
            continue;
        }
        let Some(eq) = line.iter().position(|&b| b == b'=') else {
            return Err(Error::BadSyntax);
        };
        let key = trim(&line[..eq]);
        let value = trim(&line[eq + 1..]);
        match section {
            Section::Pack => match key {
                b"tag" => {
                    let parsed = parse_quoted(value).ok_or(Error::BadSyntax)?;
                    if !valid_tag(parsed) {
                        return Err(Error::BadTag);
                    }
                    if tag.is_some() {
                        return Err(Error::Duplicate);
                    }
                    tag = Some(parsed);
                }
                b"version" => {
                    version = Some(parse_quoted(value).ok_or(Error::BadSyntax)?);
                    if version == Some("") {
                        return Err(Error::BadSyntax);
                    }
                }
                b"min_i18n_abi" => {
                    min_abi = parse_u32(value).ok_or(Error::BadSyntax)?;
                }
                _ => {}
            },
            Section::File => match key {
                b"path" => {
                    let parsed = parse_quoted(value).ok_or(Error::BadSyntax)?;
                    if !valid_path(parsed, tag.unwrap_or("")) {
                        return Err(Error::BadPath);
                    }
                    current.path = parsed;
                }
                b"crc32" => {
                    current.crc32 = parse_hex_crc(value).ok_or(Error::BadCrc)?;
                    current_has_crc = true;
                }
                b"size" => {
                    let size = parse_u32(value).ok_or(Error::BadSize)?;
                    if size == 0 {
                        return Err(Error::BadSize);
                    }
                    current.size = size;
                    current_has_size = true;
                }
                _ => {}
            },
            Section::None => {
                if !key.is_empty() {
                    return Err(Error::BadSyntax);
                }
            }
        }
    }
    finish(
        &mut current,
        &mut current_has_crc,
        &mut current_has_size,
        &mut count,
        storage,
    )?;

    let tag = tag.ok_or(Error::MissingField)?;
    let version = version.ok_or(Error::MissingField)?;
    if min_abi > 1 {
        return Err(Error::UnsupportedAbi);
    }
    if count == 0 {
        return Err(Error::MissingField);
    }
    // Unique paths.
    for i in 0..count {
        for j in i + 1..count {
            if storage[i].path == storage[j].path {
                return Err(Error::Duplicate);
            }
        }
    }
    Ok(Manifest {
        tag,
        version,
        min_i18n_abi: min_abi,
        files: &storage[..count],
    })
}

/// Verify one catalog against its manifest entry.
pub fn verify_file(entry: &FileEntry<'_>, data: &[u8]) -> Result<(), Error> {
    if data.len() != entry.size as usize {
        return Err(Error::BadFile);
    }
    if libnlt::crc32(data) != entry.crc32 {
        return Err(Error::BadFile);
    }
    match libnlt::parse_header(data) {
        Some(header)
            if header.version == libnlt::VERSION_V2 || header.version == libnlt::VERSION_V3 =>
        {
            Ok(())
        }
        _ => Err(Error::BadFile),
    }
}

/// Write a manifest for `files` into `out`, returning its length.
///
/// `files` are `(path, bytes)` pairs; paths must already be `<tag>/...`.
pub fn write_manifest(
    tag: &str,
    version: &str,
    files: &[(&str, &[u8])],
    out: &mut [u8],
) -> Result<usize, Error> {
    if !valid_tag(tag) || files.is_empty() || files.len() > MAX_FILES {
        return Err(Error::BadTag);
    }
    let mut pos = 0usize;
    let mut push = |out: &mut [u8], bytes: &[u8]| -> Result<(), Error> {
        if pos + bytes.len() > out.len() {
            return Err(Error::BadSyntax);
        }
        out[pos..pos + bytes.len()].copy_from_slice(bytes);
        pos += bytes.len();
        Ok(())
    };
    push(out, b"[pack]\ntag = \"")?;
    push(out, tag.as_bytes())?;
    push(out, b"\"\nversion = \"")?;
    push(out, version.as_bytes())?;
    push(out, b"\"\nmin_i18n_abi = 1\n")?;
    for (path, data) in files {
        if !valid_path(path, tag) {
            return Err(Error::BadPath);
        }
        push(out, b"\n[[files]]\npath = \"")?;
        push(out, path.as_bytes())?;
        push(out, b"\"\ncrc32 = \"")?;
        let crc = libnlt::crc32(data);
        let mut hex = [0u8; 8];
        for (i, slot) in hex.iter_mut().enumerate() {
            let nibble = (crc >> (28 - i * 4)) & 0xF;
            *slot = if nibble < 10 {
                b'0' + nibble as u8
            } else {
                b'a' + (nibble - 10) as u8
            };
        }
        push(out, &hex)?;
        push(out, b"\"\nsize = ")?;
        let mut digits = [0u8; 10];
        let mut value = data.len() as u32;
        let mut len = 0usize;
        loop {
            digits[len] = b'0' + (value % 10) as u8;
            value /= 10;
            len += 1;
            if value == 0 {
                break;
            }
        }
        for i in (0..len).rev() {
            push(out, &[digits[i]])?;
        }
        push(out, b"\n")?;
    }
    Ok(pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nlt_fixture() -> [u8; 84] {
        *include_bytes!("../../libi18n/testdata/hello.nlt")
    }

    #[test]
    fn roundtrip_manifest_and_verify() {
        let data = nlt_fixture();
        let mut text = [0u8; 1024];
        let n = write_manifest("es-ES", "1.0.0", &[("es-ES/hello.nlt", &data)], &mut text).unwrap();
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let manifest = parse(&text[..n], &mut storage).unwrap();
        assert_eq!(manifest.tag, "es-ES");
        assert_eq!(manifest.version, "1.0.0");
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.files[0].size, data.len() as u32);
        assert_eq!(verify_file(&manifest.files[0], &data), Ok(()));
    }

    #[test]
    fn corruption_and_size_changes_are_rejected() {
        let mut data = nlt_fixture();
        let mut text = [0u8; 1024];
        let n = write_manifest("es-ES", "1", &[("es-ES/hello.nlt", &data)], &mut text).unwrap();
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let manifest = parse(&text[..n], &mut storage).unwrap();
        data[20] ^= 0x40;
        assert_eq!(verify_file(&manifest.files[0], &data), Err(Error::BadFile));
        let shorter = nlt_fixture();
        assert_eq!(
            verify_file(&manifest.files[0], &shorter[..shorter.len() - 1]),
            Err(Error::BadFile)
        );
    }

    #[test]
    fn paths_must_stay_inside_the_tag() {
        for path in [
            "es-ES/../evil.nlt",
            "other/hello.nlt",
            "/es-ES/hello.nlt",
            "es-ES\\hello.nlt",
            "es-ES/hello.bin",
            "es-ES/./hello.nlt",
        ] {
            let text = alloc_format("es-ES", path, 1);
            let mut storage = [FileEntry {
                path: "",
                crc32: 0,
                size: 0,
            }; MAX_FILES];
            assert_eq!(
                parse(text.as_bytes(), &mut storage).err(),
                Some(Error::BadPath),
                "{}",
                path
            );
        }
    }

    #[test]
    fn duplicate_paths_and_bad_crc_are_rejected() {
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let dup = "[pack]\ntag = \"es-ES\"\nversion = \"1\"\n\
                   [[files]]\npath = \"es-ES/a.nlt\"\ncrc32 = \"00000000\"\nsize = 1\n\
                   [[files]]\npath = \"es-ES/a.nlt\"\ncrc32 = \"00000000\"\nsize = 1\n";
        assert_eq!(
            parse(dup.as_bytes(), &mut storage).err(),
            Some(Error::Duplicate)
        );
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let bad = "[pack]\ntag = \"es-ES\"\nversion = \"1\"\n\
                   [[files]]\npath = \"es-ES/a.nlt\"\ncrc32 = \"zzzzzzzz\"\nsize = 1\n";
        assert_eq!(
            parse(bad.as_bytes(), &mut storage).err(),
            Some(Error::BadCrc)
        );
    }

    #[test]
    fn unsupported_abi_and_missing_fields() {
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let future = "[pack]\ntag = \"es-ES\"\nversion = \"1\"\nmin_i18n_abi = 2\n\
                      [[files]]\npath = \"es-ES/a.nlt\"\ncrc32 = \"00000000\"\nsize = 1\n";
        assert_eq!(
            parse(future.as_bytes(), &mut storage).err(),
            Some(Error::UnsupportedAbi)
        );
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let no_crc = "[pack]\ntag = \"es-ES\"\nversion = \"1\"\n\
                      [[files]]\npath = \"es-ES/a.nlt\"\nsize = 1\n";
        assert_eq!(
            parse(no_crc.as_bytes(), &mut storage).err(),
            Some(Error::MissingField)
        );
    }

    fn alloc_format(tag: &str, path: &str, crc: u32) -> String {
        std::format!(
            "[pack]\ntag = \"{tag}\"\nversion = \"1\"\n\n[[files]]\npath = \"{path}\"\ncrc32 = \"{crc:08x}\"\nsize = 1\n"
        )
    }

    use std::string::String;
}
