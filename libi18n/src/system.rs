//! System locale preferences (phase 2a).
//!
//! The machine-wide locale lives in
//! `\Registry\Machine\System\CurrentControlSet\Control\Locale`:
//! `Language` selects message catalogs and `Format` selects regional data.
//! Both are optional; a missing `Format` inherits `Language`, and malformed or
//! missing values fall back to `en-US` rather than propagating garbage.

use crate::locale::{Locale, Tag};
use libneodos::registry::RegistryKey;
use libneodos::syscall;

/// Registry key that owns the system locale.
pub const LOCALE_KEY: &str = "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Locale";
/// Message-language value.
pub const LANGUAGE_VALUE: &str = "Language";
/// Regional-format value.
pub const FORMAT_VALUE: &str = "Format";

fn default_tag() -> Tag {
    Tag::parse("en-US").expect("en-US is a valid tag")
}

fn read_tag(key: &RegistryKey, name: &str) -> Option<Tag> {
    let mut buf = [0u8; libi18n_abi::I18N_TAG_MAX];
    let len = key.query_string(name, &mut buf);
    if len == 0 || len > buf.len() {
        return None;
    }
    let text = core::str::from_utf8(&buf[..len]).ok()?;
    Tag::parse(text).ok()
}

/// Current system locale. Never fails: invalid values fall back to `en-US`.
pub fn locale() -> Locale {
    let key = RegistryKey::open(LOCALE_KEY).ok();
    let language = key
        .as_ref()
        .and_then(|k| read_tag(k, LANGUAGE_VALUE))
        .unwrap_or_else(default_tag);
    let format = key
        .as_ref()
        .and_then(|k| read_tag(k, FORMAT_VALUE))
        .unwrap_or(language);
    Locale::from_tags(language, format)
}

/// Write the system locale. Requires administrator rights (Cm ACL).
///
/// `format` defaults to `language`; passing `None` leaves the existing
/// `Format` value untouched unless it is missing.
pub fn write_system(language: &Tag, format: Option<&Tag>) -> Result<(), i64> {
    let fd = syscall::sys_cm_open_key(LOCALE_KEY)?;
    let result =
        syscall::sys_cm_set_value(fd, LANGUAGE_VALUE, syscall::REG_SZ, language.as_bytes())
            .and_then(|()| match format {
                Some(tag) => {
                    syscall::sys_cm_set_value(fd, FORMAT_VALUE, syscall::REG_SZ, tag.as_bytes())
                }
                None => Ok(()),
            });
    let _ = syscall::sys_close(fd);
    result
}
