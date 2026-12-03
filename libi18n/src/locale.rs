//! Canonical locale model (design §12.2).
//!
//! A [`Tag`] is a canonicalized BCP 47 subset stored inline; a [`Locale`]
//! keeps the **language** used for messages apart from the **format** locale
//! used for dates, numbers and currency. Both are `Copy`, allocation-free and
//! host-testable.

use crate::tag::{canonicalize, TagError};
use libi18n_abi::I18N_TAG_MAX;

/// Maximum candidates in a fallback chain (design §12.2).
pub const MAX_CHAIN: usize = 6;

/// Canonical tag, at most [`I18N_TAG_MAX`] ASCII bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Tag {
    bytes: [u8; I18N_TAG_MAX],
    len: u8,
}

impl Tag {
    /// Parse and canonicalize `input`.
    pub fn parse(input: &str) -> Result<Self, TagError> {
        let mut bytes = [0u8; I18N_TAG_MAX];
        let len = canonicalize(input, &mut bytes)?;
        Ok(Self {
            bytes,
            len: len as u8,
        })
    }

    /// Canonical bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    /// Canonical text (always valid UTF-8/ASCII).
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }

    /// `und` means "undetermined" (design §12.2).
    pub fn is_undetermined(&self) -> bool {
        self.as_str().eq_ignore_ascii_case("und")
    }

    /// Language subtag.
    pub fn language(&self) -> &str {
        let bytes = self.as_bytes();
        let end = bytes.iter().position(|&b| b == b'-').unwrap_or(bytes.len());
        core::str::from_utf8(&bytes[..end]).unwrap_or("")
    }

    /// Script subtag, when present.
    pub fn script(&self) -> Option<&str> {
        let parts = self.parts();
        parts.script.map(|(s, e)| self.slice(s, e))
    }

    /// Region subtag, when present.
    pub fn region(&self) -> Option<&str> {
        let parts = self.parts();
        parts.region.map(|(s, e)| self.slice(s, e))
    }

    fn slice(&self, start: usize, end: usize) -> &str {
        core::str::from_utf8(&self.bytes[start..end]).unwrap_or("")
    }

    /// Subtag offsets used by the fallback chain.
    fn parts(&self) -> Parts {
        let bytes = self.as_bytes();
        let mut parts = Parts {
            script: None,
            region: None,
            variant_start: bytes.len(),
            extension_start: bytes.len(),
        };
        let mut start = 0usize;
        let mut index = 0usize;
        let mut in_extension = false;
        loop {
            let end = bytes[start..]
                .iter()
                .position(|&b| b == b'-')
                .map(|p| start + p)
                .unwrap_or(bytes.len());
            let len = end - start;
            let alpha = bytes[start..end].iter().all(|b| b.is_ascii_alphabetic());
            let digit = bytes[start..end].iter().all(|b| b.is_ascii_digit());
            if index == 0 {
                // language
            } else if len == 1 {
                if parts.extension_start == bytes.len() {
                    parts.extension_start = start;
                }
                in_extension = true;
            } else if in_extension {
                // Extensions keep their spelling and never become region/script.
            } else if parts.script.is_none() && len == 4 && alpha {
                parts.script = Some((start, end));
            } else if parts.region.is_none() && ((len == 2 && alpha) || (len == 3 && digit)) {
                parts.region = Some((start, end));
            } else if parts.extension_start == bytes.len() && parts.variant_start == bytes.len() {
                parts.variant_start = start;
            }
            if end == bytes.len() {
                break;
            }
            start = end + 1;
            index += 1;
        }
        parts
    }
}

impl core::fmt::Debug for Tag {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::fmt::Display for Tag {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

struct Parts {
    script: Option<(usize, usize)>,
    region: Option<(usize, usize)>,
    /// Byte offset where variants begin (or the end of the tag).
    variant_start: usize,
    /// Byte offset where extensions begin (or the end of the tag).
    extension_start: usize,
}

/// Language used for messages plus the (possibly different) format locale.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Locale {
    language: Tag,
    format: Tag,
}

impl Locale {
    /// Build a locale; `format` defaults to `language`.
    pub fn new(language: &str, format: Option<&str>) -> Result<Self, TagError> {
        let language = Tag::parse(language)?;
        let format = match format {
            Some(tag) => Tag::parse(tag)?,
            None => language,
        };
        Ok(Self { language, format })
    }

    /// Build from already-validated tags.
    pub const fn from_tags(language: Tag, format: Tag) -> Self {
        Self { language, format }
    }

    /// Language tag used to pick message catalogs.
    pub fn language(&self) -> &Tag {
        &self.language
    }

    /// Format tag used for regional data.
    pub fn format(&self) -> &Tag {
        &self.format
    }

    /// True when both tags are identical.
    pub fn shares_format(&self) -> bool {
        self.language == self.format
    }
}

/// Fallback chain for `tag` (design §12.2):
/// exact → without extensions → without variants → `lang-Script` → `lang` →
/// `en-US`, deduplicated and capped at [`MAX_CHAIN`].
///
/// Returns the number of tags written to `out`.
pub fn fallback_chain(tag: &Tag, out: &mut [Tag; MAX_CHAIN]) -> usize {
    let bytes = tag.as_bytes();
    let parts = tag.parts();
    let base_end = parts
        .region
        .map(|(_, e)| e)
        .or(parts.script.map(|(_, e)| e))
        .unwrap_or_else(|| tag.language().len());

    let mut count = 0usize;
    let mut push = |candidate: &str, count: &mut usize| {
        if *count >= MAX_CHAIN || candidate.is_empty() {
            return;
        }
        if let Ok(parsed) = Tag::parse(candidate) {
            if !out[..*count].contains(&parsed) {
                out[*count] = parsed;
                *count += 1;
            }
        }
    };

    push(tag.as_str(), &mut count);
    let no_ext = core::str::from_utf8(&bytes[..parts.extension_start]).unwrap_or("");
    push(no_ext, &mut count);
    let no_variants = core::str::from_utf8(&bytes[..parts.variant_start]).unwrap_or("");
    push(no_variants, &mut count);
    if let Some((_, script_end)) = parts.script {
        let language_script = core::str::from_utf8(&bytes[..script_end]).unwrap_or("");
        push(language_script, &mut count);
    }
    let base = core::str::from_utf8(&bytes[..base_end]).unwrap_or("");
    push(base, &mut count);
    push(tag.language(), &mut count);
    push("en-US", &mut count);
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(tag: &str) -> ([Tag; MAX_CHAIN], usize) {
        let tag = Tag::parse(tag).unwrap();
        let mut out = [tag; MAX_CHAIN];
        let n = fallback_chain(&tag, &mut out);
        (out, n)
    }

    fn assert_chain(tag: &str, expected: &[&str]) {
        let (out, n) = chain(tag);
        assert_eq!(n, expected.len(), "chain length for {}", tag);
        for (i, want) in expected.iter().enumerate() {
            assert_eq!(out[i].as_str(), *want, "candidate {} for {}", i, tag);
        }
    }

    #[test]
    fn tag_components_are_split() {
        let tag = Tag::parse("ZH-hant-tw-1996").unwrap();
        assert_eq!(tag.as_str(), "zh-Hant-TW-1996");
        assert_eq!(tag.language(), "zh");
        assert_eq!(tag.script(), Some("Hant"));
        assert_eq!(tag.region(), Some("TW"));
        assert_eq!(Tag::parse("es-419").unwrap().region(), Some("419"));
        assert_eq!(Tag::parse("en").unwrap().script(), None);
        assert!(Tag::parse("und").unwrap().is_undetermined());
    }

    #[test]
    fn chain_keeps_region_then_language_then_default() {
        assert_chain("en-US", &["en-US", "en"]);
        assert_chain("es-419", &["es-419", "es", "en-US"]);
        assert_chain("pt-br", &["pt-BR", "pt", "en-US"]);
    }

    #[test]
    fn chain_drops_variants_and_extensions() {
        assert_chain("zh-Hant-TW", &["zh-Hant-TW", "zh-Hant", "zh", "en-US"]);
        assert_chain("de-DE-1996", &["de-DE-1996", "de-DE", "de", "en-US"]);
        assert_chain(
            "en-US-u-ca-buddhist",
            &["en-US-u-ca-buddhist", "en-US", "en"],
        );
        assert_chain("sl-rozaj-biske", &["sl-rozaj-biske", "sl", "en-US"]);
    }

    #[test]
    fn chain_is_deduplicated_and_capped() {
        let (_, n) = chain("en-US-x-priv");
        assert!(n <= MAX_CHAIN);
        let (out, n) = chain("und");
        assert_eq!(out[..n].last().unwrap().as_str(), "en-US");
    }

    #[test]
    fn locale_separates_language_and_format() {
        let locale = Locale::new("es-ES", Some("en-US")).unwrap();
        assert_eq!(locale.language().as_str(), "es-ES");
        assert_eq!(locale.format().as_str(), "en-US");
        assert!(!locale.shares_format());

        let same = Locale::new("ca-ES", None).unwrap();
        assert!(same.shares_format());
        assert_eq!(same.format().as_str(), "ca-ES");
        assert!(Locale::new("", None).is_err());
    }
}
