//! NXP manifest (TLV) parsing into an owned package metadata record.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::crypto::SHA256_LEN;
use crate::error::Error;
use crate::tlv::TlvIter;
use crate::version::{Version, VersionReq};

pub const MAX_NAME: usize = 128;
pub const MAX_TEXT: usize = 256;
pub const MAX_DEPS: usize = 64;

/// Formal install kind (replaces the `app.*` / `locale.*` name convention).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    App,
    Locale,
    Library,
    Data,
    TrustBundle,
    Base,
}

impl PackageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PackageKind::App => "app",
            PackageKind::Locale => "locale",
            PackageKind::Library => "lib",
            PackageKind::Data => "data",
            PackageKind::TrustBundle => "trust.bundle",
            PackageKind::Base => "base",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "app" => Some(PackageKind::App),
            "locale" => Some(PackageKind::Locale),
            "lib" => Some(PackageKind::Library),
            "data" => Some(PackageKind::Data),
            "trust.bundle" => Some(PackageKind::TrustBundle),
            "base" => Some(PackageKind::Base),
            _ => None,
        }
    }

    /// Legacy fallback for v1.0 packages without a `KIND` tag.
    pub fn from_legacy_name(name: &str) -> Self {
        let base = name.rsplit('/').next().unwrap_or(name);
        if base.starts_with("locale.") {
            PackageKind::Locale
        } else if base.starts_with("lib.") {
            PackageKind::Library
        } else if base.starts_with("data.") {
            PackageKind::Data
        } else {
            PackageKind::App
        }
    }
}

/// One dependency/conflict/replace requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepEntry {
    pub name: String,
    pub req: VersionReq,
    pub optional: bool,
}

impl DepEntry {
    pub fn parse(text: &str, optional: bool) -> Result<Self, Error> {
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_NAME + 64 {
            return Err(Error::BadManifest);
        }
        let (name, req) = match text.rsplit_once(':') {
            Some((n, r)) => (n.trim(), VersionReq::parse(r).ok_or(Error::BadVersion)?),
            None => (text, VersionReq::any()),
        };
        if name.is_empty() || name.len() > MAX_NAME {
            return Err(Error::BadManifest);
        }
        Ok(DepEntry {
            name: name.to_string(),
            req,
            optional,
        })
    }
}

/// Package lifecycle script paths (metadata only; never auto-executed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scripts {
    pub pre_install: Option<String>,
    pub post_install: Option<String>,
    pub pre_remove: Option<String>,
    pub post_remove: Option<String>,
}

/// Manifest metadata for one package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageMeta {
    pub name: String,
    pub version: Version,
    pub description: String,
    pub author: String,
    pub license: String,
    pub arch: String,
    pub kind: PackageKind,
    pub core: bool,
    pub boot: bool,
    pub no_kernel: bool,
    pub min_os: Option<Version>,
    pub release_counter: u64,
    pub deps: Vec<DepEntry>,
    pub conflicts: Vec<DepEntry>,
    pub replaces: Vec<DepEntry>,
    pub provides: Vec<String>,
    pub scripts: Scripts,
    pub hashes: Vec<(String, [u8; SHA256_LEN])>,
    pub payload_sha256: Option<[u8; SHA256_LEN]>,
    /// True when the manifest explicitly carries `KIND` (formal metadata).
    pub explicit_kind: bool,
}

impl PackageMeta {
    pub fn short_name(&self) -> &str {
        let base = self.name.rsplit('/').next().unwrap_or(&self.name);
        if let Some(rest) = base.strip_prefix("app.") {
            rest
        } else if let Some(rest) = base.strip_prefix("locale.") {
            rest
        } else if let Some(rest) = base.strip_prefix("lib.") {
            rest
        } else if let Some(rest) = base.strip_prefix("data.") {
            rest
        } else {
            base
        }
    }

    pub fn namespace(&self) -> &str {
        self.name
            .rsplit_once('/')
            .map(|(ns, _)| ns)
            .unwrap_or("org.neodos")
    }
}

fn tag_is(tag: &[u8; 4], name: &[u8; 4]) -> bool {
    tag == name
}

fn is_singleton(tag: &[u8; 4]) -> bool {
    matches!(
        tag,
        b"NAME"
            | b"VER "
            | b"DESC"
            | b"AUTH"
            | b"LICE"
            | b"ARCH"
            | b"KIND"
            | b"CORE"
            | b"BOOT"
            | b"NOKR"
            | b"MINO"
            | b"REL "
            | b"PREI"
            | b"POIN"
            | b"PRER"
            | b"PORE"
            | b"PSHA"
    )
}

fn text_value(value: &[u8], max: usize) -> Result<String, Error> {
    if value.len() > max {
        return Err(Error::TooLarge);
    }
    let s = core::str::from_utf8(value).map_err(|_| Error::BadManifest)?;
    if !s.is_ascii() {
        return Err(Error::BadManifest);
    }
    Ok(s.to_string())
}

fn bool_value(value: &[u8]) -> Result<bool, Error> {
    match value {
        b"1" | b"true" | b"TRUE" => Ok(true),
        b"0" | b"false" | b"FALSE" => Ok(false),
        _ => Err(Error::BadManifest),
    }
}

/// Parse the manifest TLV stream.
pub fn parse(manifest: &[u8]) -> Result<PackageMeta, Error> {
    let mut name: Option<String> = None;
    let mut version: Option<Version> = None;
    let mut description = String::new();
    let mut author = String::new();
    let mut license = String::new();
    let mut arch = String::new();
    let mut explicit_kind: Option<PackageKind> = None;
    let mut core = false;
    let mut boot = false;
    let mut no_kernel = false;
    let mut min_os = None;
    let mut release_counter = 0u64;
    let mut deps = Vec::new();
    let mut conflicts = Vec::new();
    let mut replaces = Vec::new();
    let mut provides = Vec::new();
    let mut scripts = Scripts::default();
    let mut hashes = Vec::new();
    let mut payload_sha256 = None;
    let mut seen = Vec::new();

    for item in TlvIter::new(manifest) {
        let tlv = item.map_err(|_| Error::BadManifest)?;
        if is_singleton(&tlv.tag) {
            if seen.iter().any(|t: &[u8; 4]| t == &tlv.tag) {
                return Err(Error::DuplicateTag);
            }
            seen.push(tlv.tag);
        }
        let value = tlv.value;
        match &tlv.tag {
            t if tag_is(t, b"NAME") => {
                let v = text_value(value, MAX_NAME)?;
                if v.is_empty() {
                    return Err(Error::BadManifest);
                }
                name = Some(v);
            }
            t if tag_is(t, b"VER ") => {
                let v = text_value(value, 64)?;
                version = Some(Version::parse(&v).ok_or(Error::BadVersion)?);
            }
            t if tag_is(t, b"DESC") => description = text_value(value, MAX_TEXT)?,
            t if tag_is(t, b"AUTH") => author = text_value(value, MAX_TEXT)?,
            t if tag_is(t, b"LICE") => license = text_value(value, 64)?,
            t if tag_is(t, b"ARCH") => arch = text_value(value, 32)?,
            t if tag_is(t, b"KIND") => {
                let v = text_value(value, 32)?;
                explicit_kind = Some(PackageKind::parse(&v).ok_or(Error::BadKind)?);
            }
            t if tag_is(t, b"CORE") => core = bool_value(value)?,
            t if tag_is(t, b"BOOT") => boot = bool_value(value)?,
            t if tag_is(t, b"NOKR") => no_kernel = bool_value(value)?,
            t if tag_is(t, b"MINO") => {
                let v = text_value(value, 64)?;
                min_os = Some(Version::parse(&v).ok_or(Error::BadVersion)?);
            }
            t if tag_is(t, b"REL ") => {
                let v = text_value(value, 32)?;
                release_counter = v.parse::<u64>().map_err(|_| Error::BadManifest)?;
            }
            t if tag_is(t, b"DEP ") => {
                if deps.len() >= MAX_DEPS {
                    return Err(Error::TooManyEntries);
                }
                deps.push(DepEntry::parse(
                    core::str::from_utf8(value).map_err(|_| Error::BadManifest)?,
                    false,
                )?);
            }
            t if tag_is(t, b"DEPO") => {
                if deps.len() >= MAX_DEPS {
                    return Err(Error::TooManyEntries);
                }
                deps.push(DepEntry::parse(
                    core::str::from_utf8(value).map_err(|_| Error::BadManifest)?,
                    true,
                )?);
            }
            t if tag_is(t, b"CONF") => {
                if conflicts.len() >= MAX_DEPS {
                    return Err(Error::TooManyEntries);
                }
                conflicts.push(DepEntry::parse(
                    core::str::from_utf8(value).map_err(|_| Error::BadManifest)?,
                    false,
                )?);
            }
            t if tag_is(t, b"REPL") => {
                if replaces.len() >= MAX_DEPS {
                    return Err(Error::TooManyEntries);
                }
                replaces.push(DepEntry::parse(
                    core::str::from_utf8(value).map_err(|_| Error::BadManifest)?,
                    false,
                )?);
            }
            t if tag_is(t, b"PROV") => {
                if provides.len() >= MAX_DEPS {
                    return Err(Error::TooManyEntries);
                }
                provides.push(text_value(value, MAX_NAME)?);
            }
            t if tag_is(t, b"PREI") => scripts.pre_install = Some(text_value(value, MAX_NAME)?),
            t if tag_is(t, b"POIN") => scripts.post_install = Some(text_value(value, MAX_NAME)?),
            t if tag_is(t, b"PRER") => scripts.pre_remove = Some(text_value(value, MAX_NAME)?),
            t if tag_is(t, b"PORE") => scripts.post_remove = Some(text_value(value, MAX_NAME)?),
            t if tag_is(t, b"PSHA") => {
                if value.len() != SHA256_LEN {
                    return Err(Error::BadHash);
                }
                let mut digest = [0u8; SHA256_LEN];
                digest.copy_from_slice(value);
                payload_sha256 = Some(digest);
            }
            t if tag_is(t, b"HASH") => {
                if value.len() < 2 + SHA256_LEN {
                    return Err(Error::BadHash);
                }
                let path_len = u16::from_le_bytes([value[0], value[1]]) as usize;
                if path_len == 0 || 2 + path_len + SHA256_LEN != value.len() {
                    return Err(Error::BadHash);
                }
                let path = core::str::from_utf8(&value[2..2 + path_len])
                    .map_err(|_| Error::BadPath)?
                    .to_string();
                let mut digest = [0u8; SHA256_LEN];
                digest.copy_from_slice(&value[2 + path_len..]);
                hashes.push((path, digest));
            }
            _ => {
                // Forward-compatible: unknown tags are ignored.
            }
        }
    }

    let name = name.ok_or(Error::MissingField)?;
    let version = version.ok_or(Error::MissingField)?;
    let kind = explicit_kind.unwrap_or_else(|| PackageKind::from_legacy_name(&name));
    if arch.is_empty() && explicit_kind.is_none() {
        // Legacy containers always carried ARCH; new ones require it below.
        return Err(Error::MissingField);
    }
    if explicit_kind.is_some() && arch.is_empty() {
        return Err(Error::MissingField);
    }
    Ok(PackageMeta {
        name,
        version,
        description,
        author,
        license,
        arch,
        kind,
        core,
        boot,
        no_kernel,
        min_os,
        release_counter,
        deps,
        conflicts,
        replaces,
        provides,
        scripts,
        hashes,
        payload_sha256,
        explicit_kind: explicit_kind.is_some(),
    })
}
