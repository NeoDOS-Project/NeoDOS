//! BCP 47 canonicalization (design §12.2).
//!
//! Both `i18n.nxl` and this client implement the same rules so the client can
//! keep working (with a local parser) when the engine is absent. The subset is
//! language, script, region and alphanumeric variants/extensions; the engine
//! stays the authority when it is loaded.

use libi18n_abi::I18N_TAG_MAX;

/// Reason a tag was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagError {
    /// Empty input or an empty subtag (`en--US`, trailing `-`).
    Empty,
    /// Not `[A-Za-z0-9-]`.
    Charset,
    /// A subtag violates the language/script/region/variant grammar.
    Shape,
    /// The canonical form does not fit [`I18N_TAG_MAX`] bytes.
    TooLong,
}

fn is_alpha(b: u8) -> bool {
    b.is_ascii_alphabetic()
}
fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

/// Canonicalize `input` into `out`, returning the byte length.
///
/// `language` is lowercased, a 4-letter `script` is Titlecased, a 2-letter or
/// 3-digit `region` is uppercased, and variants are preserved.
pub fn canonicalize(input: &str, out: &mut [u8; I18N_TAG_MAX]) -> Result<usize, TagError> {
    if input.is_empty() {
        return Err(TagError::Empty);
    }
    if !input
        .as_bytes()
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(TagError::Charset);
    }

    let mut w = 0usize;
    let mut singleton = false;
    for (index, part) in input.as_bytes().split(|&b| b == b'-').enumerate() {
        if part.is_empty() {
            return Err(TagError::Empty);
        }
        let script =
            !singleton && index > 0 && part.len() == 4 && part.iter().all(|&b| is_alpha(b));
        let region = !singleton
            && index > 0
            && ((part.len() == 2 && part.iter().all(|&b| is_alpha(b)))
                || (part.len() == 3 && part.iter().all(|&b| is_digit(b))));

        if index == 0 {
            if !(2..=8).contains(&part.len()) || !part.iter().all(|&b| is_alpha(b)) {
                return Err(TagError::Shape);
            }
        } else if !script
            && !region
            && !((1..=8).contains(&part.len()) && part.iter().all(|&b| b.is_ascii_alphanumeric()))
        {
            return Err(TagError::Shape);
        }

        if w + part.len() + 1 > I18N_TAG_MAX {
            return Err(TagError::TooLong);
        }
        for (i, &b) in part.iter().enumerate() {
            let c = if index == 0 || region {
                b.to_ascii_uppercase()
            } else if script {
                if i == 0 {
                    b.to_ascii_uppercase()
                } else {
                    b.to_ascii_lowercase()
                }
            } else {
                b
            };
            out[w] = if index == 0 {
                c.to_ascii_lowercase()
            } else {
                c
            };
            w += 1;
        }
        if index + 1 < input.split('-').count() {
            out[w] = b'-';
            w += 1;
        }
        if part.len() == 1 {
            // Extension singleton: later subtags keep their spelling.
            singleton = true;
        }
    }
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(s: &str) -> Result<(&str, usize), TagError> {
        static mut BUF: [u8; I18N_TAG_MAX] = [0; I18N_TAG_MAX];
        // Safety: tests run single-threaded and read the buffer before reuse.
        let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
        canonicalize(s, buf).map(|n| (core::str::from_utf8(&buf[..n]).unwrap(), n))
    }

    #[test]
    fn language_is_lowercase() {
        assert_eq!(canon("EN").unwrap().0, "en");
        assert_eq!(canon("eN-uS").unwrap().0, "en-US");
    }

    #[test]
    fn script_is_titlecase_and_region_uppercase() {
        assert_eq!(canon("zh-hant-tw").unwrap().0, "zh-Hant-TW");
        assert_eq!(canon("es-419").unwrap().0, "es-419");
        assert_eq!(canon("ca-ES-valencia").unwrap().0, "ca-ES-valencia");
        // Extensions keep their spelling: `u`/`ca` are not re-cased.
        assert_eq!(
            canon("en-US-u-ca-buddhist").unwrap().0,
            "en-US-u-ca-buddhist"
        );
    }

    #[test]
    fn rejects_malformed_tags() {
        assert_eq!(canon(""), Err(TagError::Empty));
        assert_eq!(canon("en-"), Err(TagError::Empty));
        assert_eq!(canon("en--us"), Err(TagError::Empty));
        assert_eq!(canon("e"), Err(TagError::Shape));
        assert_eq!(canon("123"), Err(TagError::Shape));
        assert_eq!(canon("en_US"), Err(TagError::Charset));
    }

    #[test]
    fn rejects_overlong_tag() {
        let long = "en-abcdefgh-abcdefgh-abcdefgh-abcdefgh-abcdefgh-abcdefgh-abcdefgh-abcdefgh";
        assert!(long.len() > I18N_TAG_MAX);
        assert_eq!(canon(long), Err(TagError::TooLong));
    }
}
