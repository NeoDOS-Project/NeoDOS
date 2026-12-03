//! Regional formats: dates, numbers and currencies (`I18N-P10`).
//!
//! A regional-format block in NLTv3 is v1 (flat) or v2 (TLV):
//!
//! v2 adds Number/Currency/Date/Time blocks with CRC32 and month/weekday
//! names; v1 remains readable for older images.
//!
//! ```text
//! u8  version = 1
//! u8  flags   (bit0 = 24h clock, bit1 = currency symbol before value,
//!              bit2 = group thousands with the thousands separator)
//! NUL-terminated UTF-8 strings, in order:
//!   decimal_separator
//!   thousands_separator
//!   currency_symbol
//!   date_short_pattern
//!   date_long_pattern
//!   time_pattern
//! ```
//!
//! Pattern tokens: `yyyy yy y`, `MM M`, `dd d`, `HH H`, `hh h`, `mm`, `ss`,
//! `A`/`a` (AM/PM). Anything else is copied literally.

/// A parsed regional-format block, borrowing from the NLT payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region<'a> {
    pub decimal_separator: &'a str,
    pub thousands_separator: &'a str,
    pub currency_symbol: &'a str,
    pub date_short: &'a str,
    pub date_long: &'a str,
    pub time_pattern: &'a str,
    pub time_24h: bool,
    pub currency_before: bool,
    pub group_thousands: bool,
    /// Long/short month names (v2 profiles; empty in v1).
    pub months_long: [&'a str; 12],
    pub months_short: [&'a str; 12],
    /// Long/short weekday names, Monday first (v2 profiles).
    pub weekdays_long: [&'a str; 7],
    pub weekdays_short: [&'a str; 7],
    /// v2 Plural block payload (compact RPN rules), when present.
    pub plural_raw: Option<&'a [u8]>,
}

/// Field order used by [`encode`].
const FIELDS: usize = 6;

fn empty_region() -> Region<'static> {
    Region {
        decimal_separator: "",
        thousands_separator: "",
        currency_symbol: "",
        date_short: "",
        date_long: "",
        time_pattern: "",
        time_24h: false,
        currency_before: false,
        group_thousands: false,
        months_long: [""; 12],
        months_short: [""; 12],
        weekdays_long: [""; 7],
        weekdays_short: [""; 7],
        plural_raw: None,
    }
}

/// Parse a regional-format block (v1 flat fields or v2 TLV).
pub fn parse(data: &[u8]) -> Option<Region<'_>> {
    if data.len() < 2 {
        return None;
    }
    match data[0] {
        1 => parse_v1(data),
        2 => parse_v2(data),
        _ => None,
    }
}

fn parse_v1(data: &[u8]) -> Option<Region<'_>> {
    let flags = data[1];
    let mut fields: [&str; FIELDS] = [""; FIELDS];
    let mut i = 2usize;
    for f in fields.iter_mut() {
        let end = data[i..].iter().position(|&b| b == 0)?;
        *f = core::str::from_utf8(&data[i..i + end]).ok()?;
        i += end + 1;
    }
    Some(Region {
        decimal_separator: fields[0],
        thousands_separator: fields[1],
        currency_symbol: fields[2],
        date_short: fields[3],
        date_long: fields[4],
        time_pattern: fields[5],
        time_24h: flags & 0x01 != 0,
        currency_before: flags & 0x02 != 0,
        group_thousands: flags & 0x04 != 0,
        ..empty_region()
    })
}

fn read_cstr<'a>(data: &'a [u8], i: &mut usize) -> Option<&'a str> {
    let end = data[*i..].iter().position(|&b| b == 0)?;
    let s = core::str::from_utf8(&data[*i..*i + end]).ok()?;
    *i += end + 1;
    Some(s)
}

fn parse_v2(data: &[u8]) -> Option<Region<'_>> {
    let flags = data[1];
    let count = u16::from_le_bytes([data[2], data[3]]) as usize;
    let mut region = Region {
        time_24h: flags & 0x01 != 0,
        currency_before: flags & 0x02 != 0,
        group_thousands: flags & 0x04 != 0,
        ..empty_region()
    };
    let mut pos = 4usize;
    for _ in 0..count {
        if pos + 12 > data.len() {
            return None;
        }
        let block_type = u16::from_le_bytes([data[pos], data[pos + 1]]);
        let len = u16::from_le_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if data[pos + 4] != 1 {
            return None;
        }
        let crc =
            u32::from_le_bytes([data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11]]);
        let payload = data.get(pos + 12..pos + 12 + len)?;
        if crate::crc32(payload) != crc {
            return None;
        }
        let mut i = 0usize;
        match block_type {
            1 => {
                region.decimal_separator = read_cstr(payload, &mut i)?;
                region.thousands_separator = read_cstr(payload, &mut i)?;
            }
            2 => region.currency_symbol = read_cstr(payload, &mut i)?,
            3 => {
                region.date_short = read_cstr(payload, &mut i)?;
                region.date_long = read_cstr(payload, &mut i)?;
                for name in region.months_long.iter_mut() {
                    *name = read_cstr(payload, &mut i)?;
                }
                for name in region.months_short.iter_mut() {
                    *name = read_cstr(payload, &mut i)?;
                }
                for name in region.weekdays_long.iter_mut() {
                    *name = read_cstr(payload, &mut i)?;
                }
                for name in region.weekdays_short.iter_mut() {
                    *name = read_cstr(payload, &mut i)?;
                }
            }
            4 => region.time_pattern = read_cstr(payload, &mut i)?,
            6 => region.plural_raw = Some(payload),
            _ => {}
        }
        pos += 12 + len;
    }
    Some(region)
}

/// Encode a regional-format block into `out`; returns bytes written.
#[allow(clippy::too_many_arguments)]
pub fn encode(
    decimal_separator: &str,
    thousands_separator: &str,
    currency_symbol: &str,
    date_short: &str,
    date_long: &str,
    time_pattern: &str,
    time_24h: bool,
    currency_before: bool,
    group_thousands: bool,
    out: &mut [u8],
) -> Option<usize> {
    let mut flags = 0u8;
    if time_24h {
        flags |= 0x01;
    }
    if currency_before {
        flags |= 0x02;
    }
    if group_thousands {
        flags |= 0x04;
    }
    let mut pos = 0usize;
    pos = put(out, pos, &[1, flags]);
    for f in [
        decimal_separator,
        thousands_separator,
        currency_symbol,
        date_short,
        date_long,
        time_pattern,
    ] {
        pos = put(out, pos, f.as_bytes());
        pos = put(out, pos, &[0]);
    }
    Some(pos)
}

impl<'a> Region<'a> {
    /// CLDR category index selected by this profile's Plural block, or `None`
    /// when the profile has no rules (callers fall back to the language id).
    pub fn plural_index(&self, n: u64) -> Option<usize> {
        let raw = self.plural_raw?;
        let count = *raw.first()? as usize;
        let mut pos = 1usize;
        for _ in 0..count {
            let category = *raw.get(pos)? as usize;
            let len = *raw.get(pos + 1)? as usize;
            let program = raw.get(pos + 2..pos + 2 + len)?;
            pos += 2 + len;
            if eval_plural(program, n)? {
                return Some(category.min(5));
            }
        }
        Some(5)
    }
}

/// Evaluate a compact RPN plural program, returning `None` on bad bytecode.
fn eval_plural(program: &[u8], n: u64) -> Option<bool> {
    let mut stack = [0u64; 8];
    let mut sp = 0usize;
    let mut i = 0usize;
    let mut push = |v: u64, stack: &mut [u64; 8], sp: &mut usize| -> Option<()> {
        if *sp >= stack.len() {
            return None;
        }
        stack[*sp] = v;
        *sp += 1;
        Some(())
    };
    while i < program.len() {
        let op = program[i];
        i += 1;
        match op {
            0 => push(n, &mut stack, &mut sp)?,
            1 => {
                let k = *program.get(i)? as u64;
                i += 1;
                let v = *stack.get(sp.checked_sub(1)?)?;
                stack[sp - 1] = v.checked_rem(k.max(1))?;
            }
            2 | 3 | 4 => {
                let a = *program.get(i)? as u64;
                i += 1;
                let v = *stack.get(sp.checked_sub(1)?)?;
                let value = if op == 2 {
                    v == a
                } else if op == 3 {
                    v != a
                } else {
                    let b = *program.get(i)? as u64;
                    i += 1;
                    v >= a && v <= b
                };
                stack[sp - 1] = value as u64;
            }
            5 | 6 => {
                if sp < 2 {
                    return None;
                }
                let b = stack[sp - 1] != 0;
                let a = stack[sp - 2] != 0;
                sp -= 1;
                stack[sp - 1] = (if op == 5 { a && b } else { a || b }) as u64;
            }
            7 => {
                let v = *stack.get(sp.checked_sub(1)?)?;
                stack[sp - 1] = (v == 0) as u64;
            }
            8 => push(1, &mut stack, &mut sp)?,
            _ => return None,
        }
    }
    if sp != 1 {
        return None;
    }
    Some(stack[0] != 0)
}

fn put_cstr(buf: &mut [u8], pos: &mut usize, text: &str) -> Option<()> {
    if *pos + text.len() + 1 > buf.len() {
        return None;
    }
    buf[*pos..*pos + text.len()].copy_from_slice(text.as_bytes());
    *pos += text.len();
    buf[*pos] = 0;
    *pos += 1;
    Some(())
}

fn write_block(out: &mut [u8], pos: &mut usize, block_type: u16, payload: &[u8]) -> Option<()> {
    let len = payload.len();
    if len > u16::MAX as usize || *pos + 12 + len > out.len() {
        return None;
    }
    out[*pos..*pos + 2].copy_from_slice(&block_type.to_le_bytes());
    out[*pos + 2..*pos + 4].copy_from_slice(&(len as u16).to_le_bytes());
    out[*pos + 4] = 1;
    out[*pos + 5..*pos + 8].fill(0);
    out[*pos + 8..*pos + 12].copy_from_slice(&crate::crc32(payload).to_le_bytes());
    out[*pos + 12..*pos + 12 + len].copy_from_slice(payload);
    *pos += 12 + len;
    Some(())
}

/// Encode a v2 regional profile (Number, Currency, Date, Time TLV blocks).
#[allow(clippy::too_many_arguments)]
pub fn encode_v2(
    decimal_separator: &str,
    thousands_separator: &str,
    currency_symbol: &str,
    date_short: &str,
    date_long: &str,
    time_pattern: &str,
    time_24h: bool,
    currency_before: bool,
    group_thousands: bool,
    months_long: &[&str; 12],
    months_short: &[&str; 12],
    weekdays_long: &[&str; 7],
    weekdays_short: &[&str; 7],
    plural_rules: Option<&[u8]>,
    out: &mut [u8],
) -> Option<usize> {
    let mut flags = 0u8;
    if time_24h {
        flags |= 0x01;
    }
    if currency_before {
        flags |= 0x02;
    }
    if group_thousands {
        flags |= 0x04;
    }
    let mut pos = 0usize;
    if out.len() < 4 {
        return None;
    }
    out[0] = 2;
    out[1] = flags;
    let block_count = if plural_rules.is_some() { 5u16 } else { 4 };
    out[2..4].copy_from_slice(&block_count.to_le_bytes());
    pos += 4;

    let mut number = [0u8; 256];
    let mut n = 0usize;
    put_cstr(&mut number, &mut n, decimal_separator)?;
    put_cstr(&mut number, &mut n, thousands_separator)?;
    write_block(out, &mut pos, 1, &number[..n])?;

    let mut currency = [0u8; 128];
    let mut n = 0usize;
    put_cstr(&mut currency, &mut n, currency_symbol)?;
    write_block(out, &mut pos, 2, &currency[..n])?;

    let mut date = [0u8; 1024];
    let mut n = 0usize;
    put_cstr(&mut date, &mut n, date_short)?;
    put_cstr(&mut date, &mut n, date_long)?;
    for name in months_long {
        put_cstr(&mut date, &mut n, name)?;
    }
    for name in months_short {
        put_cstr(&mut date, &mut n, name)?;
    }
    for name in weekdays_long {
        put_cstr(&mut date, &mut n, name)?;
    }
    for name in weekdays_short {
        put_cstr(&mut date, &mut n, name)?;
    }
    write_block(out, &mut pos, 3, &date[..n])?;

    let mut time = [0u8; 128];
    let mut n = 0usize;
    put_cstr(&mut time, &mut n, time_pattern)?;
    write_block(out, &mut pos, 4, &time[..n])?;
    if let Some(rules) = plural_rules {
        write_block(out, &mut pos, 6, rules)?;
    }
    Some(pos)
}

fn put(out: &mut [u8], pos: usize, bytes: &[u8]) -> usize {
    let mut p = pos;
    for &b in bytes {
        if p < out.len() {
            out[p] = b;
            p += 1;
        }
    }
    p
}

/// Format an integer with thousands grouping.
pub fn format_number(value: i64, region: &Region<'_>, out: &mut [u8]) -> usize {
    let mut digits = [0u8; 24];
    let neg = value < 0;
    let mut mag = if neg {
        (value as i128).unsigned_abs() as u64
    } else {
        value as u64
    };
    let mut n = 0usize;
    if mag == 0 {
        digits[0] = b'0';
        n = 1;
    } else {
        while mag > 0 {
            digits[n] = b'0' + (mag % 10) as u8;
            mag /= 10;
            n += 1;
        }
    }
    // digits are little-endian
    let mut pos = 0usize;
    if neg {
        pos = put(out, pos, b"-");
    }
    for idx in (0..n).rev() {
        pos = put(out, pos, &[digits[idx]]);
        let remaining = idx;
        if region.group_thousands
            && remaining > 0
            && remaining % 3 == 0
            && !region.thousands_separator.is_empty()
        {
            pos = put(out, pos, region.thousands_separator.as_bytes());
        }
    }
    pos
}

/// Format a currency amount. `value` is in minor units scaled by `10^decimals`.
pub fn format_currency(value: i64, decimals: u8, region: &Region<'_>, out: &mut [u8]) -> usize {
    let mut pos = 0usize;
    if region.currency_before {
        // Symbol-first locales (en-US) write `$1,234.56` without a space.
        pos = put(out, pos, region.currency_symbol.as_bytes());
    }
    pos = put_scaled(value, decimals, region, out, pos);
    if !region.currency_before {
        // Symbol-after locales (es-ES, ca-ES) separate with a space.
        pos = put(out, pos, b" ");
        pos = put(out, pos, region.currency_symbol.as_bytes());
    }
    pos
}

fn put_scaled(value: i64, decimals: u8, region: &Region<'_>, out: &mut [u8], pos: usize) -> usize {
    if decimals == 0 {
        return format_number(value, region, &mut out[pos..]) + pos;
    }
    let neg = value < 0;
    let mut mag = if neg {
        (value as i128).unsigned_abs() as u64
    } else {
        value as u64
    };
    let scale = 10u64.pow(decimals as u32);
    let int_part = mag / scale;
    mag %= scale;
    let mut p = pos;
    if neg {
        p = put(out, p, b"-");
    }
    p = format_number(int_part as i64, region, &mut out[p..]) + p;
    p = put(out, p, region.decimal_separator.as_bytes());
    // fractional part, zero padded to `decimals`
    let mut frac = [b'0'; 6];
    let mut i = decimals as usize;
    while i > 0 {
        frac[i - 1] = b'0' + (mag % 10) as u8;
        mag /= 10;
        i -= 1;
    }
    put(out, p, &frac[..decimals as usize])
}

/// Format a date using `region.date_short` or `region.date_long`.
pub fn format_date(
    year: i32,
    month: u8,
    day: u8,
    long: bool,
    region: &Region<'_>,
    out: &mut [u8],
) -> usize {
    let pattern = if long {
        region.date_long
    } else {
        region.date_short
    };
    render_pattern(pattern, year, month, day, 0, 0, 0, 0, region, out)
}

/// Format a date with weekday names (`E`/`EEEE` patterns); `weekday` is
/// 1 = Monday … 7 = Sunday, 0 = unknown.
pub fn format_date_weekday(
    year: i32,
    month: u8,
    day: u8,
    weekday: u8,
    long: bool,
    region: &Region<'_>,
    out: &mut [u8],
) -> usize {
    let pattern = if long {
        region.date_long
    } else {
        region.date_short
    };
    render_pattern(pattern, year, month, day, weekday, 0, 0, 0, region, out)
}

/// Format a time using `region.time_pattern`.
pub fn format_time(hour: u8, minute: u8, second: u8, region: &Region<'_>, out: &mut [u8]) -> usize {
    render_pattern(
        region.time_pattern,
        0,
        0,
        0,
        0,
        hour,
        minute,
        second,
        region,
        out,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_pattern(
    pattern: &str,
    year: i32,
    month: u8,
    day: u8,
    weekday: u8,
    hour: u8,
    minute: u8,
    second: u8,
    region: &Region<'_>,
    out: &mut [u8],
) -> usize {
    let p = pattern.as_bytes();
    let mut i = 0usize;
    let mut pos = 0usize;
    while i < p.len() {
        let c = p[i];
        let run = p[i..].iter().take_while(|&&b| b == c).count();
        if c == b'\'' {
            // Quoted literal (`'de'`): copy everything up to the next quote.
            i += 1;
            while i < p.len() && p[i] != b'\'' {
                pos = put(out, pos, &[p[i]]);
                i += 1;
            }
            if i < p.len() {
                i += 1;
            }
            continue;
        }
        match c {
            b'y' => {
                if run >= 4 {
                    pos = put_num(out, pos, year as i64, 4);
                } else if run == 2 {
                    pos = put_num(out, pos, (year.rem_euclid(100)) as i64, 2);
                } else {
                    pos = put_num(out, pos, year as i64, 0);
                }
            }
            b'M' => {
                let idx = (month as usize).saturating_sub(1);
                let name = if run >= 4 {
                    region.months_long.get(idx).copied().unwrap_or("")
                } else if run == 3 {
                    region.months_short.get(idx).copied().unwrap_or("")
                } else {
                    ""
                };
                if !name.is_empty() {
                    pos = put(out, pos, name.as_bytes());
                } else if run >= 2 {
                    pos = put_num(out, pos, month as i64, 2);
                } else {
                    pos = put_num(out, pos, month as i64, 0);
                }
            }
            b'E' => {
                let idx = weekday.saturating_sub(1) as usize % 7;
                let name = if run >= 4 {
                    region.weekdays_long.get(idx).copied().unwrap_or("")
                } else if run == 3 {
                    region.weekdays_short.get(idx).copied().unwrap_or("")
                } else {
                    ""
                };
                if !name.is_empty() {
                    pos = put(out, pos, name.as_bytes());
                } else {
                    pos = put_num(out, pos, weekday as i64, 0);
                }
            }
            b'd' => {
                if run >= 2 {
                    pos = put_num(out, pos, day as i64, 2);
                } else {
                    pos = put_num(out, pos, day as i64, 0);
                }
            }
            b'H' => {
                let h = if region.time_24h { hour } else { hour % 12 };
                pos = if run >= 2 {
                    put_num(out, pos, h as i64, 2)
                } else {
                    put_num(out, pos, h as i64, 0)
                };
            }
            b'h' => {
                let h = {
                    let h12 = hour % 12;
                    if h12 == 0 {
                        12
                    } else {
                        h12
                    }
                };
                pos = if run >= 2 {
                    put_num(out, pos, h as i64, 2)
                } else {
                    put_num(out, pos, h as i64, 0)
                };
            }
            b'm' => {
                pos = if run >= 2 {
                    put_num(out, pos, minute as i64, 2)
                } else {
                    put_num(out, pos, minute as i64, 0)
                };
            }
            b's' => {
                pos = if run >= 2 {
                    put_num(out, pos, second as i64, 2)
                } else {
                    put_num(out, pos, second as i64, 0)
                };
            }
            b'A' | b'a' => {
                let ampm: &[u8] = if hour < 12 { b"AM" } else { b"PM" };
                if c == b'a' {
                    let mut buf = [ampm[0], ampm[1]];
                    buf[0] = buf[0].to_ascii_lowercase();
                    buf[1] = buf[1].to_ascii_lowercase();
                    pos = put(out, pos, &buf);
                } else {
                    pos = put(out, pos, ampm);
                }
            }
            _ => {
                for _ in 0..run {
                    pos = put(out, pos, &[c]);
                }
            }
        }
        i += run;
    }
    pos
}

fn put_num(out: &mut [u8], pos: usize, v: i64, width: usize) -> usize {
    let mut buf = [0u8; 24];
    let neg = v < 0;
    let mut mag = if neg { (-(v as i128)) as u64 } else { v as u64 };
    let mut n = 0usize;
    if mag == 0 {
        buf[0] = b'0';
        n = 1;
    } else {
        while mag > 0 {
            buf[n] = b'0' + (mag % 10) as u8;
            mag /= 10;
            n += 1;
        }
    }
    let mut pos = pos;
    if neg {
        pos = put(out, pos, b"-");
    }
    let mut digits = 0usize;
    while digits < width.saturating_sub(n) {
        pos = put(out, pos, b"0");
        digits += 1;
    }
    for i in (0..n).rev() {
        pos = put(out, pos, &[buf[i]]);
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    fn es_region() -> [u8; 64] {
        let mut buf = [0u8; 64];
        let n = encode(
            ",",
            ".",
            "€",
            "dd/MM/yyyy",
            "d 'de' MMMM 'de' yyyy",
            "HH:mm:ss",
            true,
            false,
            true,
            &mut buf,
        )
        .unwrap();
        let mut out = [0u8; 64];
        out[..n].copy_from_slice(&buf[..n]);
        out
    }

    #[test]
    fn parse_roundtrip() {
        let raw = es_region();
        let r = parse(&raw).unwrap();
        assert_eq!(r.decimal_separator, ",");
        assert_eq!(r.thousands_separator, ".");
        assert_eq!(r.currency_symbol, "€");
        assert!(r.time_24h && r.group_thousands && !r.currency_before);
    }

    #[test]
    fn number_grouping() {
        let raw = es_region();
        let r = parse(&raw).unwrap();
        let mut out = [0u8; 32];
        let n = format_number(1234567, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "1.234.567");
    }

    #[test]
    fn currency_scaled() {
        let raw = es_region();
        let r = parse(&raw).unwrap();
        let mut out = [0u8; 32];
        let n = format_currency(123456, 2, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "1.234,56 €");
    }

    const MONTHS_LONG_EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const MONTHS_SHORT_EN: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const WEEKDAYS_LONG_EN: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    const WEEKDAYS_SHORT_EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

    fn en_v2() -> [u8; 1024] {
        let mut buf = [0u8; 1024];
        let n = encode_v2(
            ".",
            ",",
            "$",
            "MM/dd/yyyy",
            "EEEE, MMMM d, yyyy",
            "hh:mm:ss A",
            false,
            true,
            true,
            &MONTHS_LONG_EN,
            &MONTHS_SHORT_EN,
            &WEEKDAYS_LONG_EN,
            &WEEKDAYS_SHORT_EN,
            None,
            &mut buf,
        )
        .unwrap();
        let mut out = [0u8; 1024];
        out[..n].copy_from_slice(&buf[..n]);
        out
    }

    #[test]
    fn v2_profile_parses_names_and_formats_them() {
        let raw = en_v2();
        let r = parse(&raw).unwrap();
        assert_eq!(r.decimal_separator, ".");
        assert_eq!(r.months_long[11], "December");
        assert_eq!(r.weekdays_long[3], "Thursday");
        let mut out = [0u8; 64];
        let n = format_date(2026, 12, 3, false, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "12/03/2026");
        let n = format_date_weekday(2026, 12, 3, 4, true, &r, &mut out);
        assert_eq!(
            core::str::from_utf8(&out[..n]).unwrap(),
            "Thursday, December 3, 2026"
        );
        let n = format_currency(123456, 2, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "$1,234.56");
    }

    #[test]
    fn v2_plural_rules_are_evaluated_from_data() {
        let mut rules = [0u8; 128];
        let mut pos = 0usize;
        rules[0] = 3;
        pos = 1;
        let programs: [(u8, &[u8]); 3] = [
            (1, &[0, 1, 10, 2, 1, 0, 1, 100, 3, 11, 5]),
            (3, &[0, 1, 10, 4, 2, 4, 0, 1, 100, 4, 12, 14, 7, 5]),
            (
                4,
                &[
                    0, 1, 10, 2, 0, 0, 1, 10, 4, 5, 9, 6, 0, 1, 100, 4, 11, 14, 6,
                ],
            ),
        ];
        for (cat, program) in programs {
            rules[pos] = cat;
            rules[pos + 1] = program.len() as u8;
            rules[pos + 2..pos + 2 + program.len()].copy_from_slice(program);
            pos += 2 + program.len();
        }
        let mut buf = [0u8; 1024];
        let n = encode_v2(
            ".",
            ",",
            "$",
            "MM/dd/yyyy",
            "MMMM d, yyyy",
            "hh:mm:ss A",
            false,
            true,
            true,
            &MONTHS_LONG_EN,
            &MONTHS_SHORT_EN,
            &WEEKDAYS_LONG_EN,
            &WEEKDAYS_SHORT_EN,
            Some(&rules[..pos]),
            &mut buf,
        )
        .unwrap();
        let r = parse(&buf[..n]).unwrap();
        assert_eq!(r.plural_index(1), Some(1));
        assert_eq!(r.plural_index(2), Some(3));
        assert_eq!(r.plural_index(5), Some(4));
        assert_eq!(r.plural_index(21), Some(1));
        assert_eq!(r.plural_index(100), Some(4));
    }

    #[test]
    fn v2_rejects_a_corrupt_block() {
        let mut raw = en_v2();
        // Flip a byte inside the Number payload (after the 4-byte header and
        // the 12-byte block header).
        raw[16] ^= 1;
        assert!(parse(&raw).is_none());
    }

    #[test]
    fn currency_before_has_no_space() {
        let raw = [
            1u8, 0x06, b'.', 0, b',', 0, b'$', 0, b'M', b'M', b'/', b'd', b'd', b'/', b'y', b'y',
            b'y', b'y', 0, b'M', b'M', b'M', b'M', b' ', b'd', b',', b' ', b'y', b'y', b'y', b'y',
            0, b'h', b'h', b':', b'm', b'm', 0,
        ];
        let r = parse(&raw).unwrap();
        let mut out = [0u8; 32];
        let n = format_currency(123456, 2, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "$1,234.56");
    }

    #[test]
    fn date_short() {
        let raw = es_region();
        let r = parse(&raw).unwrap();
        let mut out = [0u8; 32];
        let n = format_date(2026, 3, 7, false, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "07/03/2026");
    }

    #[test]
    fn time_24h() {
        let raw = es_region();
        let r = parse(&raw).unwrap();
        let mut out = [0u8; 32];
        let n = format_time(9, 5, 3, &r, &mut out);
        assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "09:05:03");
    }
}
