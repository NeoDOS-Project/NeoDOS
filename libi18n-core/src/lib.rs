//! Pure, allocation-free NLT operations shared by `i18n.nxl` and its tests.
//!
//! The engine stays a thin ABI wrapper: catalog decoding and validation use
//! `libnlt`, while plural selection, message formatting and buffer accounting
//! live here so they can be unit-tested on the host.

#![no_std]

use libi18n_abi::{I18nArg, I18N_ARG_I64, I18N_ARG_STR, I18N_ARG_U64};
use libnlt::{ENTRY_FLAG_PLURAL, PLURAL_CATEGORIES};

/// Operation result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The id is not in the catalog.
    NotFound,
    /// Output buffer too small; `needed` bytes are required.
    BufferSmall { needed: usize },
    /// Malformed template, argument or catalog payload.
    Malformed,
}

struct Sink<'a> {
    out: &'a mut [u8],
    len: usize,
    overflow: bool,
}

impl<'a> Sink<'a> {
    fn new(out: &'a mut [u8]) -> Self {
        Self {
            out,
            len: 0,
            overflow: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.len + bytes.len() <= self.out.len() {
            self.out[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        } else {
            self.overflow = true;
        }
        self.len += bytes.len();
    }

    fn finish(self) -> Result<usize, Error> {
        if self.overflow {
            Err(Error::BufferSmall { needed: self.len })
        } else {
            Ok(self.len)
        }
    }
}

fn copy_str(s: &str, out: &mut [u8]) -> Result<usize, Error> {
    let mut sink = Sink::new(out);
    sink.push(s.as_bytes());
    sink.finish()
}

/// Look up a plain message and copy it into `out`.
pub fn lookup(
    payload: &[u8],
    version: u16,
    entry_count: u32,
    id: u32,
    out: &mut [u8],
) -> Result<usize, Error> {
    let value = libnlt::lookup(payload, version, entry_count, id).ok_or(Error::NotFound)?;
    copy_str(value, out)
}

/// Select the CLDR plural form for `id`/`n` and copy it into `out`.
///
/// Non-plural entries behave like [`lookup`], so callers may use one id space.
pub fn plural(
    payload: &[u8],
    version: u16,
    entry_count: u32,
    language_id: u32,
    id: u32,
    n: u64,
    out: &mut [u8],
) -> Result<usize, Error> {
    let (offset, flags) =
        libnlt::find_entry(payload, version, entry_count, id).ok_or(Error::NotFound)?;
    if flags & ENTRY_FLAG_PLURAL == 0 {
        let value = libnlt::str_at(payload, offset).ok_or(Error::Malformed)?;
        return copy_str(value, out);
    }
    let value = libnlt::plural::select(payload, offset, language_id, n).ok_or(Error::Malformed)?;
    copy_str(value, out)
}

/// Format a message by id with typed arguments (`{0}`, `{1:d}`, `{2:x}`).
pub fn format(
    payload: &[u8],
    version: u16,
    entry_count: u32,
    id: u32,
    args: &[I18nArg],
    out: &mut [u8],
) -> Result<usize, Error> {
    let template = libnlt::lookup(payload, version, entry_count, id).ok_or(Error::NotFound)?;
    format_template(template, args, out)
}

/// Format `template` with `args`, copying the result into `out`.
///
/// Supported placeholders are `{N}`, `{N:d}`, `{N:x}` and `{N:X}`; `{{` and
/// `}}` are literal braces. String arguments are copied, never retained.
pub fn format_template(template: &str, args: &[I18nArg], out: &mut [u8]) -> Result<usize, Error> {
    let bytes = template.as_bytes();
    let mut sink = Sink::new(out);
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if bytes.get(i + 1) == Some(&b'{') {
                    sink.push(b"{");
                    i += 2;
                    continue;
                }
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return Err(Error::Malformed);
                }
                let mut index = 0u32;
                for &digit in &bytes[start..i] {
                    index = index
                        .checked_mul(10)
                        .and_then(|n| n.checked_add((digit - b'0') as u32))
                        .ok_or(Error::Malformed)?;
                }
                let modifier = match bytes.get(i) {
                    Some(b':') => {
                        i += 1;
                        match bytes.get(i) {
                            Some(&m @ (b'd' | b'x' | b'X')) => {
                                i += 1;
                                Some(m)
                            }
                            _ => return Err(Error::Malformed),
                        }
                    }
                    _ => None,
                };
                if bytes.get(i) != Some(&b'}') {
                    return Err(Error::Malformed);
                }
                i += 1;
                let arg = args.get(index as usize).ok_or(Error::Malformed)?;
                push_arg(&mut sink, arg, modifier)?;
            }
            b'}' => {
                if bytes.get(i + 1) == Some(&b'}') {
                    sink.push(b"}");
                    i += 2;
                } else {
                    return Err(Error::Malformed);
                }
            }
            byte => {
                sink.push(&[byte]);
                i += 1;
            }
        }
    }
    sink.finish()
}

fn push_arg(sink: &mut Sink<'_>, arg: &I18nArg, modifier: Option<u8>) -> Result<(), Error> {
    match arg.kind {
        I18N_ARG_STR => {
            if modifier.is_some() {
                return Err(Error::Malformed);
            }
            if arg.text_len == 0 {
                return Ok(());
            }
            if arg.text.is_null() {
                return Err(Error::Malformed);
            }
            let bytes = unsafe { core::slice::from_raw_parts(arg.text, arg.text_len) };
            if core::str::from_utf8(bytes).is_err() {
                return Err(Error::Malformed);
            }
            sink.push(bytes);
            Ok(())
        }
        I18N_ARG_I64 | I18N_ARG_U64 => {
            let value = arg.i64_value as u64;
            let mut buf = [0u8; 24];
            let len = match modifier {
                Some(b'x') => write_hex(&mut buf, value, false),
                Some(b'X') => write_hex(&mut buf, value, true),
                Some(b'd') | None => {
                    if arg.kind == I18N_ARG_I64 && arg.i64_value < 0 {
                        buf[0] = b'-';
                        1 + write_dec(&mut buf[1..], (arg.i64_value as i128).unsigned_abs() as u64)
                    } else {
                        write_dec(&mut buf, arg.i64_value as u64)
                    }
                }
                _ => return Err(Error::Malformed),
            };
            sink.push(&buf[..len]);
            Ok(())
        }
        _ => Err(Error::Malformed),
    }
}

fn write_dec(out: &mut [u8], mut value: u64) -> usize {
    if value == 0 {
        out[0] = b'0';
        return 1;
    }
    let mut tmp = [0u8; 20];
    let mut len = 0usize;
    while value > 0 {
        tmp[len] = b'0' + (value % 10) as u8;
        value /= 10;
        len += 1;
    }
    for i in 0..len {
        out[i] = tmp[len - 1 - i];
    }
    len
}

fn write_hex(out: &mut [u8], value: u64, upper: bool) -> usize {
    let digits = if upper {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut started = false;
    let mut len = 0usize;
    for shift in (0..16).rev() {
        let nibble = ((value >> (shift * 4)) & 0xF) as usize;
        if nibble != 0 {
            started = true;
        }
        if started || shift == 0 {
            out[len] = digits[nibble];
            len += 1;
        }
    }
    len
}

/// Number of plural categories in an NLTv3 group (contract constant).
pub const CATEGORIES: usize = PLURAL_CATEGORIES;

#[cfg(test)]
mod tests {
    use super::*;

    fn single_payload(id: u32, text: &str) -> [u8; 64] {
        let mut payload = [0u8; 64];
        payload[0..4].copy_from_slice(&id.to_le_bytes());
        payload[4..8].copy_from_slice(&12u32.to_le_bytes());
        payload[8..12].copy_from_slice(&0u32.to_le_bytes());
        payload[12..12 + text.len()].copy_from_slice(text.as_bytes());
        payload[12 + text.len()] = 0;
        payload
    }

    fn plural_payload() -> [u8; 64] {
        let mut payload = [0u8; 64];
        payload[0..4].copy_from_slice(&1u32.to_le_bytes());
        payload[4..8].copy_from_slice(&12u32.to_le_bytes());
        payload[8..12].copy_from_slice(&1u32.to_le_bytes()); // plural
        payload[12] = 6; // category count
                         // Relative offsets from byte 12: empty, one, empty, empty, empty, many.
        payload[13..19].copy_from_slice(&[7, 8, 7, 7, 7, 12]);
        payload[19] = 0;
        payload[20..24].copy_from_slice(b"one\0");
        payload[24..29].copy_from_slice(b"many\0");
        payload
    }

    fn str_arg(text: &str) -> I18nArg {
        I18nArg {
            kind: I18N_ARG_STR,
            flags: 0,
            i64_value: 0,
            text: text.as_ptr(),
            text_len: text.len(),
        }
    }

    fn int_arg(kind: u32, value: i64) -> I18nArg {
        I18nArg {
            kind,
            flags: 0,
            i64_value: value,
            text: core::ptr::null(),
            text_len: 0,
        }
    }

    #[test]
    fn lookup_copies_and_reports_small_buffers() {
        let payload = single_payload(7, "hello");
        let mut out = [0u8; 16];
        assert_eq!(lookup(&payload, 3, 1, 7, &mut out), Ok(5));
        assert_eq!(&out[..5], b"hello");
        assert_eq!(
            lookup(&payload, 3, 1, 7, &mut out[..2]),
            Err(Error::BufferSmall { needed: 5 })
        );
        assert_eq!(lookup(&payload, 3, 1, 8, &mut out), Err(Error::NotFound));
    }

    #[test]
    fn plural_uses_cldr_categories_and_other_fallback() {
        let payload = plural_payload();
        let mut out = [0u8; 16];
        // English: one vs other.
        assert_eq!(plural(&payload, 3, 1, 1, 1, 1, &mut out), Ok(3));
        assert_eq!(&out[..3], b"one");
        assert_eq!(plural(&payload, 3, 1, 1, 1, 5, &mut out), Ok(4));
        assert_eq!(&out[..4], b"many");
        // French treats 0 as singular.
        assert_eq!(plural(&payload, 3, 1, 3, 1, 0, &mut out), Ok(3));
        // A plain entry still works through the plural API.
        let single = single_payload(1, "plain");
        assert_eq!(plural(&single, 3, 1, 1, 1, 9, &mut out), Ok(5));
    }

    #[test]
    fn format_replaces_typed_placeholders() {
        let payload = single_payload(2, "Hi {0}, {1:d} / {2:X} {{ok}}");
        let args = [
            str_arg("Ada"),
            int_arg(I18N_ARG_I64, 42),
            int_arg(I18N_ARG_U64, 255),
        ];
        let mut out = [0u8; 64];
        let n = format(&payload, 3, 1, 2, &args, &mut out).unwrap();
        assert_eq!(&out[..n], b"Hi Ada, 42 / FF {ok}");
    }

    #[test]
    fn format_handles_negative_and_hex() {
        let args = [int_arg(I18N_ARG_I64, -12), int_arg(I18N_ARG_U64, 0xbeef)];
        let mut out = [0u8; 32];
        let n = format_template("{0:d}/{1:x}", &args, &mut out).unwrap();
        assert_eq!(&out[..n], b"-12/beef");
    }

    #[test]
    fn format_rejects_malformed_templates() {
        let args = [str_arg("x")];
        let mut out = [0u8; 16];
        for bad in ["{", "{x}", "{1}", "}", "{0:q}"] {
            assert_eq!(
                format_template(bad, &args, &mut out),
                Err(Error::Malformed),
                "{}",
                bad
            );
        }
    }
}
