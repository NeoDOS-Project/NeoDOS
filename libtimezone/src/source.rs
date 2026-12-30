//! Zone-source abstraction, catalog parsing and the baseline zone list.

use alloc::string::String;
use alloc::vec::Vec;

use crate::tzif::{TzError, Tzif};

/// tzdata release used to build the image's baseline `Zoneinfo` tree.
pub const TZDATA_VERSION: &str = "2026f";

/// Installed tzdata package root (`org.neodos/tzdata`, kind `data`).
pub const INSTALLED_ZONE_ROOT: &str = "C:\\ProgramData\\tzdata\\Zoneinfo";

/// Image fallback zone tree.
pub const SYSTEM_ZONE_ROOT: &str = "C:\\NeoDOS\\System\\Zoneinfo";

/// Newline-separated zone catalog inside each Zoneinfo root.
pub const ZONE_CATALOG_FILE: &str = "zones.txt";

/// Text file containing the IANA tzdata release (e.g. `2026f`).
pub const TZDATA_VERSION_FILE: &str = "tzdata.version";

/// IANA zone IDs shipped in the image baseline.
pub const AVAILABLE_ZONES: &[&str] = &[
    "UTC",
    "Africa/Cairo",
    "Africa/Johannesburg",
    "Africa/Lagos",
    "Africa/Nairobi",
    "America/Argentina/Buenos_Aires",
    "America/Bogota",
    "America/Chicago",
    "America/Denver",
    "America/Lima",
    "America/Los_Angeles",
    "America/Mexico_City",
    "America/New_York",
    "America/Phoenix",
    "America/Santiago",
    "America/Sao_Paulo",
    "America/Toronto",
    "America/Vancouver",
    "Asia/Bangkok",
    "Asia/Dubai",
    "Asia/Hong_Kong",
    "Asia/Jakarta",
    "Asia/Jerusalem",
    "Asia/Kolkata",
    "Asia/Manila",
    "Asia/Seoul",
    "Asia/Shanghai",
    "Asia/Singapore",
    "Asia/Tokyo",
    "Atlantic/Canary",
    "Australia/Melbourne",
    "Australia/Perth",
    "Australia/Sydney",
    "Europe/Amsterdam",
    "Europe/Athens",
    "Europe/Berlin",
    "Europe/Brussels",
    "Europe/Helsinki",
    "Europe/Istanbul",
    "Europe/Kyiv",
    "Europe/Lisbon",
    "Europe/London",
    "Europe/Madrid",
    "Europe/Moscow",
    "Europe/Paris",
    "Europe/Prague",
    "Europe/Rome",
    "Europe/Stockholm",
    "Europe/Vienna",
    "Europe/Warsaw",
    "Pacific/Auckland",
    "Pacific/Honolulu",
];

/// A source of parsed TZif zones.
pub trait ZoneSource {
    fn by_name(&self, iana: &str) -> Result<Tzif, TzError>;
    fn available(&self) -> &[&str];
    fn version(&self) -> Option<&str>;

    /// Zone IDs currently available. Sources backed by an installed tzdata
    /// package override this with the package catalog.
    fn zone_names(&self) -> Vec<String> {
        self.available().iter().map(|z| String::from(*z)).collect()
    }

    /// Active tzdata release. Sources backed by an installed tzdata package
    /// override this with the package's `tzdata.version`.
    fn tzdata_version(&self) -> Option<String> {
        self.version().map(String::from)
    }
}

/// Build the Windows/VFS path of `iana` under `root`.
pub fn zone_file_path(root: &str, iana: &str) -> Option<String> {
    let rel = zone_rel_path(iana)?;
    let mut path = String::with_capacity(root.len() + 1 + rel.len());
    path.push_str(root);
    path.push('\\');
    path.extend(rel.chars().map(|c| if c == '/' { '\\' } else { c }));
    Some(path)
}

/// Parse a newline-separated zone catalog. Empty lines, `#` comments and
/// invalid identifiers are ignored; duplicates are collapsed.
pub fn parse_zone_catalog(bytes: &[u8]) -> Vec<String> {
    let Ok(text) = core::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(normalized) = zone_rel_path(line) else {
            continue;
        };
        if !out.iter().any(|z| z == &normalized) {
            out.push(normalized);
            if out.len() >= 1024 {
                break;
            }
        }
    }
    out
}

/// Parse and validate a `tzdata.version` file (OS-style release token).
pub fn parse_tzdata_version(bytes: &[u8]) -> Option<String> {
    let text = core::str::from_utf8(bytes).ok()?.trim();
    if text.is_empty() || text.len() > 32 {
        return None;
    }
    if !text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    Some(String::from(text))
}

/// Validate an IANA zone id and turn it into a relative path component list.
///
/// Rejects empty segments, leading/trailing slashes, `.`/`..`, backslashes and
/// control characters. The returned path uses `/` separators.
pub fn zone_rel_path(iana: &str) -> Option<String> {
    if iana.is_empty() || iana.len() > 128 {
        return None;
    }
    let mut parts: Vec<&str> = iana.split('/').collect();
    if parts.iter().any(|p| {
        p.is_empty()
            || *p == "."
            || *p == ".."
            || p.bytes()
                .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+')))
    }) {
        return None;
    }
    // Rebuild to guarantee a normalized `/`-separated string.
    let mut out = String::with_capacity(iana.len());
    for (i, p) in parts.drain(..).enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(p);
    }
    Some(out)
}
