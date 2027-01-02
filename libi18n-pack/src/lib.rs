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
    /// A signature is required but the manifest is unsigned.
    MissingSignature,
    /// The Ed25519 signature does not match the manifest fields.
    BadSignature,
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
    /// Optional Ed25519 signature over [`canonical_manifest`].
    pub signature: Option<[u8; 64]>,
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

fn parse_hex_byte(value: &[u8]) -> Option<u8> {
    if value.len() != 2 {
        return None;
    }
    let hi = (value[0] as char).to_digit(16)? as u8;
    let lo = (value[1] as char).to_digit(16)? as u8;
    Some((hi << 4) | lo)
}

fn hex_crc(value: u32) -> [u8; 8] {
    let mut hex = [0u8; 8];
    for (i, slot) in hex.iter_mut().enumerate() {
        let nibble = (value >> (28 - i * 4)) & 0xF;
        *slot = if nibble < 10 {
            b'0' + nibble as u8
        } else {
            b'a' + (nibble - 10) as u8
        };
    }
    hex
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
    let language = tag.split('-').next().unwrap_or(tag);
    let mut parts = path.split('/');
    // The runtime resolves both `<locale>/` and `<lang>/` (design §7.7).
    match parts.next() {
        Some(dir) if dir.eq_ignore_ascii_case(tag) || dir.eq_ignore_ascii_case(language) => {}
        _ => return false,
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
    let mut signature = None;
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
                b"signature" => {
                    let text = parse_quoted(value).ok_or(Error::BadSyntax)?;
                    if text.len() != 128 {
                        return Err(Error::BadSignature);
                    }
                    let mut sig = [0u8; 64];
                    for (i, slot) in sig.iter_mut().enumerate() {
                        *slot = parse_hex_byte(&text.as_bytes()[i * 2..i * 2 + 2])
                            .ok_or(Error::BadSignature)?;
                    }
                    if signature.is_some() {
                        return Err(Error::Duplicate);
                    }
                    signature = Some(sig);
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
        signature,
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
    write_manifest_inner(tag, version, files, None, out)
}

/// Write a manifest signed with an Ed25519 seed (64-byte signature).
#[cfg(feature = "signatures")]
pub fn write_manifest_signed(
    tag: &str,
    version: &str,
    files: &[(&str, &[u8])],
    seed: &[u8; 32],
    out: &mut [u8],
) -> Result<usize, Error> {
    write_manifest_inner(tag, version, files, Some(seed), out)
}

fn push(out: &mut [u8], pos: &mut usize, bytes: &[u8]) -> Result<(), Error> {
    if *pos + bytes.len() > out.len() {
        return Err(Error::BadSyntax);
    }
    out[*pos..*pos + bytes.len()].copy_from_slice(bytes);
    *pos += bytes.len();
    Ok(())
}

#[cfg(feature = "signatures")]
fn push_u32(out: &mut [u8], pos: &mut usize, value: u32) -> Result<(), Error> {
    push(out, pos, &value.to_le_bytes())
}

#[cfg(feature = "signatures")]
fn canonical_manifest(
    tag: &str,
    version: &str,
    min_i18n_abi: u32,
    files: &[(&str, u32, u32)],
    out: &mut [u8],
) -> Result<usize, Error> {
    let mut pos = 0usize;
    push(out, &mut pos, b"NeoDOS-LP1\0")?;
    push(out, &mut pos, tag.as_bytes())?;
    push(out, &mut pos, b"\0")?;
    push(out, &mut pos, version.as_bytes())?;
    push(out, &mut pos, b"\0")?;
    push_u32(out, &mut pos, min_i18n_abi)?;
    for (path, size, crc) in files {
        push(out, &mut pos, path.as_bytes())?;
        push(out, &mut pos, b"\0")?;
        push_u32(out, &mut pos, *size)?;
        push_u32(out, &mut pos, *crc)?;
    }
    Ok(pos)
}

fn write_manifest_inner(
    tag: &str,
    version: &str,
    files: &[(&str, &[u8])],
    seed: Option<&[u8; 32]>,
    out: &mut [u8],
) -> Result<usize, Error> {
    if !valid_tag(tag) || files.is_empty() || files.len() > MAX_FILES {
        return Err(Error::BadTag);
    }
    let mut pos = 0usize;
    push(out, &mut pos, b"[pack]\ntag = \"")?;
    push(out, &mut pos, tag.as_bytes())?;
    push(out, &mut pos, b"\"\nversion = \"")?;
    push(out, &mut pos, version.as_bytes())?;
    push(out, &mut pos, b"\"\nmin_i18n_abi = 1\n")?;

    if let Some(seed) = seed {
        #[cfg(not(feature = "signatures"))]
        {
            let _ = seed;
            return Err(Error::BadSignature);
        }
        #[cfg(feature = "signatures")]
        {
            let mut triplets = [("", 0u32, 0u32); MAX_FILES];
            for (slot, (path, data)) in triplets.iter_mut().zip(files.iter()) {
                if !valid_path(path, tag) {
                    return Err(Error::BadPath);
                }
                *slot = (*path, data.len() as u32, libnlt::crc32(data));
            }
            let mut message = [0u8; 4096];
            let n = canonical_manifest(tag, version, 1, &triplets[..files.len()], &mut message)?;
            let mut sig = [0u8; 64];
            if !libnlt::signature::sign(seed, &message[..n], &mut sig) {
                return Err(Error::BadSignature);
            }
            push(out, &mut pos, b"signature = \"")?;
            let mut hex = [0u8; 128];
            for (i, byte) in sig.iter().enumerate() {
                hex[i * 2] = if byte >> 4 < 10 {
                    b'0' + (byte >> 4)
                } else {
                    b'a' + (byte >> 4) - 10
                };
                let lo = byte & 0xF;
                hex[i * 2 + 1] = if lo < 10 { b'0' + lo } else { b'a' + lo - 10 };
            }
            push(out, &mut pos, &hex)?;
            push(out, &mut pos, b"\"\n")?;
        }
    }

    for (path, data) in files {
        if !valid_path(path, tag) {
            return Err(Error::BadPath);
        }
        push(out, &mut pos, b"\n[[files]]\npath = \"")?;
        push(out, &mut pos, path.as_bytes())?;
        push(out, &mut pos, b"\"\ncrc32 = \"")?;
        let crc = libnlt::crc32(data);
        push(out, &mut pos, &hex_crc(crc))?;
        push(out, &mut pos, b"\"\nsize = ")?;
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
            push(out, &mut pos, &[digits[i]])?;
        }
        push(out, &mut pos, b"\n")?;
    }
    Ok(pos)
}

/// Verify the manifest's Ed25519 signature against `public_key`.
#[cfg(feature = "signatures")]
pub fn verify_signature(manifest: &Manifest<'_>, public_key: &[u8; 32]) -> Result<(), Error> {
    let sig = manifest.signature.ok_or(Error::MissingSignature)?;
    let mut triplets = [("", 0u32, 0u32); MAX_FILES];
    if manifest.files.len() > MAX_FILES {
        return Err(Error::TooManyFiles);
    }
    for (slot, entry) in triplets.iter_mut().zip(manifest.files.iter()) {
        *slot = (entry.path, entry.size, entry.crc32);
    }
    let mut message = [0u8; 4096];
    let n = canonical_manifest(
        manifest.tag,
        manifest.version,
        manifest.min_i18n_abi,
        &triplets[..manifest.files.len()],
        &mut message,
    )?;
    if libnlt::signature::verify(public_key, &message[..n], &sig) {
        Ok(())
    } else {
        Err(Error::BadSignature)
    }
}

/// Public key for a signing seed (host tools and probes).
#[cfg(feature = "signatures")]
pub fn public_key_for_seed(seed: &[u8; 32]) -> Option<[u8; 32]> {
    libnlt::signature::public_from_seed(seed)
}

/// Development signing seed (never for production packs).
#[cfg(feature = "signatures")]
pub const DEV_SEED: [u8; 32] = libnlt::signature::DEV_SEED;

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
    #[cfg(feature = "signatures")]
    fn signed_manifest_verifies_and_detects_tampering() {
        let data = nlt_fixture();
        let mut text = [0u8; 1024];
        let n = write_manifest_signed(
            "es-ES",
            "1.0.0",
            &[("es-ES/a.nlt", &data)],
            &DEV_SEED,
            &mut text,
        )
        .unwrap();
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let manifest = parse(&text[..n], &mut storage).unwrap();
        let pk = public_key_for_seed(&DEV_SEED).unwrap();
        assert_eq!(verify_signature(&manifest, &pk), Ok(()));

        // A changed CRC invalidates the signature over the manifest fields.
        let mut tampered = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let mut text2 = [0u8; 1024];
        text2[..n].copy_from_slice(&text[..n]);
        let pos = text2[..n].windows(5).position(|w| w == b"crc32").unwrap();
        let hex_at = pos + 9;
        text2[hex_at] = if text2[hex_at] == b'0' { b'1' } else { b'0' };
        let manifest2 = parse(&text2[..n], &mut tampered).unwrap();
        assert_eq!(verify_signature(&manifest2, &pk), Err(Error::BadSignature));
    }

    #[test]
    #[cfg(feature = "signatures")]
    fn unsigned_manifest_reports_missing_signature() {
        let data = nlt_fixture();
        let mut text = [0u8; 1024];
        let n = write_manifest("es-ES", "1", &[("es-ES/a.nlt", &data)], &mut text).unwrap();
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let manifest = parse(&text[..n], &mut storage).unwrap();
        let pk = public_key_for_seed(&DEV_SEED).unwrap();
        assert_eq!(
            verify_signature(&manifest, &pk),
            Err(Error::MissingSignature)
        );
    }

    #[test]
    fn language_directory_is_accepted_for_split_locales() {
        let data = nlt_fixture();
        let mut text = [0u8; 1024];
        let n = write_manifest("es-ES", "1", &[("es/a.nlt", &data)], &mut text).unwrap();
        let mut storage = [FileEntry {
            path: "",
            crc32: 0,
            size: 0,
        }; MAX_FILES];
        let manifest = parse(&text[..n], &mut storage).unwrap();
        assert_eq!(manifest.files[0].path, "es/a.nlt");
        assert_eq!(verify_file(&manifest.files[0], &data), Ok(()));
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
