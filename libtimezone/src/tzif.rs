//! RFC 8536 TZif parser and conversion engine.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::convert::{
    civil_from_days, civil_to_unix_utc, days_from_civil, days_in_month, unix_to_civil_utc, Civil,
    Fold, Instant, LocalResult,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TzError {
    BadMagic,
    BadVersion,
    Truncated,
    Unsupported,
    Corrupt,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ZoneType {
    offset: i32,
    is_dst: bool,
    abbr: String,
}

#[derive(Debug, Clone)]
struct Counts {
    ttisgmtcnt: usize,
    ttisstdcnt: usize,
    leapcnt: usize,
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RuleDate {
    /// `Jn`: 1..=365, ignoring Feb 29.
    JulianNoLeap(u16),
    /// `n`: 0..=365, including Feb 29.
    JulianZero(u16),
    /// `Mm.w.d`: month (1..=12), week (1..=5), weekday (0=Sunday).
    MonthWeekDay { month: u8, week: u8, day: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PosixRule {
    start: RuleDate,
    start_time: i32,
    end: RuleDate,
    end_time: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PosixTz {
    std_name: String,
    std_offset: i32,
    dst_name: String,
    dst_offset: i32,
    has_dst: bool,
    rule: Option<PosixRule>,
}

/// Coarse kernel-compatible configuration derived from a TZif zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackConfig {
    pub utc_offset_minutes: i32,
    pub dst_offset_minutes: i32,
    pub dst_enabled: bool,
    pub dst_start_month: u8,
    pub dst_start_day: u8,
    pub dst_start_hour: u8,
    pub dst_end_month: u8,
    pub dst_end_day: u8,
    pub dst_end_hour: u8,
}

/// A parsed TZif zone.
#[derive(Debug, Clone, PartialEq)]
pub struct Tzif {
    identifier: String,
    transitions: Vec<i64>,
    transition_types: Vec<u8>,
    types: Vec<ZoneType>,
    footer: Option<PosixTz>,
}

impl Tzif {
    /// Parse a TZif v1/v2/v3/v4 file. The identifier starts empty; use
    /// [`Tzif::with_name`] or [`Tzif::parse_named`] to attach it.
    pub fn parse(data: &[u8]) -> Result<Tzif, TzError> {
        Tzif::parse_named(data, "")
    }

    pub fn parse_named(data: &[u8], identifier: &str) -> Result<Tzif, TzError> {
        let mut tz = parse_tzif(data)?;
        tz.identifier = identifier.to_string();
        Ok(tz)
    }

    pub fn with_name(mut self, identifier: &str) -> Tzif {
        self.identifier = identifier.to_string();
        self
    }

    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    /// UTC offset in seconds at `instant`.
    pub fn offset_at(&self, instant: Instant) -> i32 {
        self.lookup(instant.0).0
    }

    /// True when DST is active at `instant`.
    pub fn is_dst_at(&self, instant: Instant) -> bool {
        self.lookup(instant.0).1
    }

    /// Abbreviation active at `instant` (e.g. `CET`/`CEST`).
    pub fn abbreviation_at(&self, instant: Instant) -> &str {
        self.lookup(instant.0).2
    }

    /// Convert a UTC instant to local civil time.
    pub fn to_local(&self, instant: Instant) -> Civil {
        let (off, _, _) = self.lookup(instant.0);
        unix_to_civil_utc(instant.0 + off as i64)
    }

    /// Resolve a local civil time to UTC.
    ///
    /// `fold` is accepted for caller symmetry; an ambiguous time is reported as
    /// [`LocalResult::Ambiguous`] with both instants (earlier first). Use
    /// [`LocalResult::resolve`] with `fold` to pick one.
    pub fn to_instant(&self, local: Civil, _fold: Fold) -> LocalResult {
        let Some(naive) = civil_to_unix_utc(local) else {
            return LocalResult::None;
        };
        let mut offsets: Vec<i32> = self.types.iter().map(|t| t.offset).collect();
        if let Some(f) = &self.footer {
            offsets.push(f.std_offset);
            if f.has_dst {
                offsets.push(f.dst_offset);
            }
        }
        offsets.sort_unstable();
        offsets.dedup();
        let mut hits: Vec<i64> = Vec::new();
        for off in offsets {
            let candidate = naive - off as i64;
            if self.lookup(candidate).0 == off {
                hits.push(candidate);
            }
        }
        hits.sort_unstable();
        hits.dedup();
        match hits.as_slice() {
            [] => LocalResult::None,
            [one] => LocalResult::Unique(Instant(*one)),
            [first, .., last] => LocalResult::Ambiguous(Instant(*first), Instant(*last)),
        }
    }

    /// Build a coarse kernel fallback configuration for `year`.
    ///
    /// The kernel model stores a fixed month/day/hour DST window; precise
    /// transitions are always resolved by the TZif parser in userland. This
    /// keeps `ObInfoClass::LocalDateTime` reasonable when no TZif is loaded.
    pub fn fallback_config(&self, year: i32) -> FallbackConfig {
        let mut std_off = self.types.first().map(|t| t.offset).unwrap_or(0);
        let mut dst_off = std_off;
        let mut has_dst = false;
        if let Some(f) = &self.footer {
            std_off = f.std_offset;
            if f.has_dst {
                dst_off = f.dst_offset;
                has_dst = f.dst_offset != f.std_offset;
            }
        } else {
            for t in &self.types {
                if !t.is_dst {
                    std_off = t.offset;
                } else {
                    dst_off = t.offset;
                    has_dst = dst_off != std_off;
                }
            }
        }
        let mut cfg = FallbackConfig {
            utc_offset_minutes: std_off / 60,
            dst_offset_minutes: if has_dst { (dst_off - std_off) / 60 } else { 0 },
            dst_enabled: has_dst,
            dst_start_month: 3,
            dst_start_day: 1,
            dst_start_hour: 2,
            dst_end_month: 10,
            dst_end_day: 1,
            dst_end_hour: 3,
        };
        if !has_dst {
            return cfg;
        }
        let bounds = if let Some(f) = &self.footer {
            f.rule.as_ref().map(|r| {
                let start = rule_transition_utc(year, &r.start, r.start_time, f.std_offset);
                let end = rule_transition_utc(year, &r.end, r.end_time, f.dst_offset);
                (start, end)
            })
        } else {
            self.transition_bounds_for_year(year)
        };
        if let Some((start_utc, end_utc)) = bounds {
            let start_local = unix_to_civil_utc(start_utc + std_off as i64);
            let end_local = unix_to_civil_utc(end_utc + std_off as i64);
            cfg.dst_start_month = start_local.month;
            cfg.dst_start_day = start_local.day;
            cfg.dst_start_hour = start_local.hour;
            cfg.dst_end_month = end_local.month;
            cfg.dst_end_day = end_local.day;
            cfg.dst_end_hour = end_local.hour;
        }
        cfg
    }

    fn transition_bounds_for_year(&self, year: i32) -> Option<(i64, i64)> {
        let (lo, _) = {
            let d = days_from_civil(year as i64, 1, 1) * 86_400;
            (d, d + 366 * 86_400)
        };
        let hi = lo + 366 * 86_400;
        let mut start = None;
        let mut end = None;
        for (i, &t) in self.transitions.iter().enumerate() {
            if t < lo || t >= hi {
                continue;
            }
            let new_idx = *self.transition_types.get(i)? as usize;
            let old_idx = if i == 0 {
                0
            } else {
                *self.transition_types.get(i - 1)? as usize
            };
            let old_off = self.types.get(old_idx)?.offset;
            let new_off = self.types.get(new_idx)?.offset;
            if new_off > old_off && start.is_none() {
                start = Some(t);
            } else if new_off < old_off && end.is_none() {
                end = Some(t);
            }
        }
        match (start, end) {
            (Some(s), Some(e)) => Some((s, e)),
            _ => None,
        }
    }

    fn lookup(&self, secs: i64) -> (i32, bool, &str) {
        let after_last = self
            .transitions
            .last()
            .is_none_or(|last| secs > *last);
        if after_last {
            if let Some(f) = &self.footer {
                let (off, dst) = f.offset_and_dst(secs);
                let abbr = if dst { f.dst_name.as_str() } else { f.std_name.as_str() };
                return (off, dst, abbr);
            }
        }
        let idx = if self.transitions.is_empty() || secs < self.transitions[0] {
            0usize
        } else if after_last {
            self.transition_types.last().copied().unwrap_or(0) as usize
        } else {
            // upper_bound: first transition strictly greater than secs.
            let pos = self.transitions.partition_point(|&t| t <= secs);
            if pos == 0 {
                0
            } else {
                self.transition_types[pos - 1] as usize
            }
        };
        let ty = &self.types[idx.min(self.types.len().saturating_sub(1))];
        (ty.offset, ty.is_dst, ty.abbr.as_str())
    }
}

fn be_u32(data: &[u8], off: usize) -> Result<u32, TzError> {
    let end = off.checked_add(4).ok_or(TzError::Truncated)?;
    if end > data.len() {
        return Err(TzError::Truncated);
    }
    Ok(u32::from_be_bytes([
        data[off],
        data[off + 1],
        data[off + 2],
        data[off + 3],
    ]))
}

fn read_counts(data: &[u8], base: usize) -> Result<Counts, TzError> {
    if base.checked_add(44).ok_or(TzError::Truncated)? > data.len() {
        return Err(TzError::Truncated);
    }
    if &data[base..base + 4] != b"TZif" {
        return Err(TzError::BadMagic);
    }
    let c = Counts {
        ttisgmtcnt: be_u32(data, base + 20)? as usize,
        ttisstdcnt: be_u32(data, base + 24)? as usize,
        leapcnt: be_u32(data, base + 28)? as usize,
        timecnt: be_u32(data, base + 32)? as usize,
        typecnt: be_u32(data, base + 36)? as usize,
        charcnt: be_u32(data, base + 40)? as usize,
    };
    if c.typecnt == 0 || c.typecnt > 256 || c.timecnt > 100_000 || c.charcnt > 65536 || c.leapcnt > 4096 {
        return Err(TzError::Corrupt);
    }
    if c.ttisstdcnt != 0 && c.ttisstdcnt != c.typecnt {
        return Err(TzError::Corrupt);
    }
    if c.ttisgmtcnt != 0 && c.ttisgmtcnt != c.typecnt {
        return Err(TzError::Corrupt);
    }
    Ok(c)
}

fn block_len(c: &Counts, time_size: usize) -> Result<usize, TzError> {
    let mut n = 0usize;
    let mut add = |v: usize| -> Result<(), TzError> {
        n = n.checked_add(v).ok_or(TzError::Truncated)?;
        Ok(())
    };
    add(c.timecnt.checked_mul(time_size).ok_or(TzError::Truncated)?)?;
    add(c.timecnt)?;
    add(c.typecnt.checked_mul(6).ok_or(TzError::Truncated)?)?;
    add(c.charcnt)?;
    add(c.leapcnt.checked_mul(time_size + 4).ok_or(TzError::Truncated)?)?;
    add(c.ttisstdcnt)?;
    add(c.ttisgmtcnt)?;
    Ok(n)
}

struct ParsedBlock {
    transitions: Vec<i64>,
    transition_types: Vec<u8>,
    types: Vec<ZoneType>,
    next: usize,
}

fn parse_block(data: &[u8], base: usize, c: &Counts, time_size: usize) -> Result<ParsedBlock, TzError> {
    let mut pos = base.checked_add(44).ok_or(TzError::Truncated)?;
    let need = block_len(c, time_size)?;
    if pos.checked_add(need).ok_or(TzError::Truncated)? > data.len() {
        return Err(TzError::Truncated);
    }
    let mut transitions = Vec::with_capacity(c.timecnt);
    for _ in 0..c.timecnt {
        let v = if time_size == 8 {
            let hi = be_u32(data, pos)? as u64;
            let lo = be_u32(data, pos + 4)? as u64;
            pos += 8;
            ((hi << 32) | lo) as i64
        } else {
            let v = be_u32(data, pos)? as i32 as i64;
            pos += 4;
            v
        };
        transitions.push(v);
    }
    let transition_types = data[pos..pos + c.timecnt].to_vec();
    pos += c.timecnt;
    let mut raw_types = Vec::with_capacity(c.typecnt);
    for _ in 0..c.typecnt {
        let off = be_u32(data, pos)? as i32;
        let is_dst = data[pos + 4] != 0;
        let abbr_idx = data[pos + 5] as usize;
        if abbr_idx >= c.charcnt {
            return Err(TzError::Corrupt);
        }
        raw_types.push((off, is_dst, abbr_idx));
        pos += 6;
    }
    let chars = &data[pos..pos + c.charcnt];
    pos += c.charcnt;
    let types = raw_types
        .into_iter()
        .map(|(offset, is_dst, idx)| {
            let rest = &chars[idx..];
            let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            let abbr = core::str::from_utf8(&rest[..end])
                .map_err(|_| TzError::Corrupt)?
                .to_string();
            Ok(ZoneType { offset, is_dst, abbr })
        })
        .collect::<Result<Vec<_>, TzError>>()?;
    if transition_types.iter().any(|&i| i as usize >= types.len()) {
        return Err(TzError::Corrupt);
    }
    pos = pos
        .checked_add(c.leapcnt.checked_mul(time_size + 4).ok_or(TzError::Truncated)?)
        .ok_or(TzError::Truncated)?;
    pos = pos
        .checked_add(c.ttisstdcnt + c.ttisgmtcnt)
        .ok_or(TzError::Truncated)?;
    if pos > data.len() {
        return Err(TzError::Truncated);
    }
    Ok(ParsedBlock {
        transitions,
        transition_types,
        types,
        next: pos,
    })
}

fn parse_tzif(data: &[u8]) -> Result<Tzif, TzError> {
    if data.len() < 44 {
        return Err(TzError::Truncated);
    }
    let version = data[4];
    if version != 0 && !(b'2'..=b'4').contains(&version) {
        return Err(TzError::BadVersion);
    }
    let c1 = read_counts(data, 0)?;
    let block1 = parse_block(data, 0, &c1, 4)?;
    let mut tz = Tzif {
        identifier: String::new(),
        transitions: block1.transitions,
        transition_types: block1.transition_types,
        types: block1.types,
        footer: None,
    };
    if version != 0 {
        let base2 = block1.next;
        let c2 = read_counts(data, base2)?;
        // The second header must also carry the same magic; read_counts checked it.
        let block2 = parse_block(data, base2, &c2, 8)?;
        tz.transitions = block2.transitions;
        tz.transition_types = block2.transition_types;
        tz.types = block2.types;
        if block2.next < data.len() {
            let footer_bytes = &data[block2.next..];
            let footer = core::str::from_utf8(footer_bytes)
                .map_err(|_| TzError::Corrupt)?
                .trim_matches('\n');
            if !footer.is_empty() {
                tz.footer = Some(PosixTz::parse(footer)?);
            }
        }
    }
    Ok(tz)
}

// ── POSIX TZ footer ─────────────────────────────────────────────────────

struct PosixParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PosixParser<'a> {
    fn new(s: &'a str) -> Self {
        PosixParser { bytes: s.as_bytes(), pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_name(&mut self) -> Result<String, TzError> {
        if self.eat(b'<') {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'>' {
                    let s = core::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| TzError::Corrupt)?;
                    self.pos += 1;
                    if s.is_empty() || s.len() > 16 {
                        return Err(TzError::Corrupt);
                    }
                    return Ok(s.to_string());
                }
                if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-') {
                    return Err(TzError::Corrupt);
                }
                self.pos += 1;
            }
            return Err(TzError::Corrupt);
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphabetic() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start || self.pos - start > 16 {
            return Err(TzError::Corrupt);
        }
        Ok(core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| TzError::Corrupt)?
            .to_string())
    }

    fn parse_u32(&mut self) -> Result<u32, TzError> {
        let start = self.pos;
        let mut v = 0u32;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                v = v.checked_mul(10).and_then(|x| x.checked_add((b - b'0') as u32))
                    .ok_or(TzError::Corrupt)?;
                self.pos += 1;
                if self.pos - start > 6 {
                    return Err(TzError::Corrupt);
                }
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(TzError::Corrupt);
        }
        Ok(v)
    }

    /// Parse `[+-]hh[:mm[:ss]]` into signed seconds.
    fn parse_hms(&mut self) -> Result<i32, TzError> {
        let neg = self.eat(b'-');
        if !neg {
            let _ = self.eat(b'+');
        }
        let h = self.parse_u32()?;
        let mut m = 0u32;
        let mut s = 0u32;
        if self.eat(b':') {
            m = self.parse_u32()?;
            if self.eat(b':') {
                s = self.parse_u32()?;
            }
        }
        if h > 167 || m > 59 || s > 59 {
            return Err(TzError::Corrupt);
        }
        let total = h * 3600 + m * 60 + s;
        let signed = total as i32;
        Ok(if neg { -signed } else { signed })
    }

    fn parse_rule_date(&mut self) -> Result<RuleDate, TzError> {
        let c = self.peek().ok_or(TzError::Corrupt)?;
        self.pos += 1;
        match c {
            b'M' => {
                let month = self.parse_u32()?;
                if !self.eat(b'.') {
                    return Err(TzError::Corrupt);
                }
                let week = self.parse_u32()?;
                if !self.eat(b'.') {
                    return Err(TzError::Corrupt);
                }
                let day = self.parse_u32()?;
                if !(1..=12).contains(&month) || !(1..=5).contains(&week) || day > 6 {
                    return Err(TzError::Corrupt);
                }
                Ok(RuleDate::MonthWeekDay {
                    month: month as u8,
                    week: week as u8,
                    day: day as u8,
                })
            }
            b'J' => {
                let n = self.parse_u32()?;
                if !(1..=365).contains(&n) {
                    return Err(TzError::Corrupt);
                }
                Ok(RuleDate::JulianNoLeap(n as u16))
            }
            b'0'..=b'9' => {
                self.pos -= 1;
                let n = self.parse_u32()?;
                if n > 365 {
                    return Err(TzError::Corrupt);
                }
                Ok(RuleDate::JulianZero(n as u16))
            }
            _ => Err(TzError::Corrupt),
        }
    }

    fn parse_rule(&mut self) -> Result<(RuleDate, i32), TzError> {
        let date = self.parse_rule_date()?;
        let time = if self.eat(b'/') {
            self.parse_hms()?
        } else {
            2 * 3600
        };
        Ok((date, time))
    }
}

impl PosixTz {
    fn parse(s: &str) -> Result<PosixTz, TzError> {
        let mut p = PosixParser::new(s);
        let std_name = p.parse_name()?;
        let std_posix = p.parse_hms()?;
        let std_offset = -std_posix;
        if p.pos == p.bytes.len() {
            return Ok(PosixTz {
                std_name,
                std_offset,
                dst_name: String::new(),
                dst_offset: std_offset,
                has_dst: false,
                rule: None,
            });
        }
        let dst_name = p.parse_name()?;
        let dst_offset = if matches!(p.peek(), Some(b'+' | b'-' | b'0'..=b'9')) {
            -p.parse_hms()?
        } else {
            std_offset + 3600
        };
        let rule = if p.eat(b',') {
            let (start, start_time) = p.parse_rule()?;
            if !p.eat(b',') {
                return Err(TzError::Corrupt);
            }
            let (end, end_time) = p.parse_rule()?;
            Some(PosixRule { start, start_time, end, end_time })
        } else {
            None
        };
        if p.pos != p.bytes.len() {
            return Err(TzError::Corrupt);
        }
        Ok(PosixTz {
            std_name,
            std_offset,
            dst_name,
            dst_offset,
            has_dst: true,
            rule,
        })
    }

    fn offset_and_dst(&self, secs: i64) -> (i32, bool) {
        if !self.has_dst {
            return (self.std_offset, false);
        }
        let Some(rule) = &self.rule else {
            return (self.std_offset, false);
        };
        let year = civil_from_days(secs.div_euclid(86_400)).0 as i32;
        let start = rule_transition_utc(year, &rule.start, rule.start_time, self.std_offset);
        let end = rule_transition_utc(year, &rule.end, rule.end_time, self.dst_offset);
        let in_dst = if start <= end {
            secs >= start && secs < end
        } else {
            secs >= start || secs < end
        };
        if in_dst {
            (self.dst_offset, true)
        } else {
            (self.std_offset, false)
        }
    }
}

fn week_day(year: i32, month: u8, day: u8) -> u8 {
    let days = days_from_civil(year as i64, month as u32, day as u32);
    // 1970-01-01 was Thursday (4 if Sunday=0).
    (days + 4).rem_euclid(7) as u8
}

fn rule_date_days(year: i32, date: &RuleDate) -> i64 {
    match date {
        RuleDate::MonthWeekDay { month, week, day } => {
            let first = week_day(year, *month, 1);
            let mut dom = 1 + ((*day as i32 - first as i32).rem_euclid(7) as u8);
            dom += (week.saturating_sub(1)) * 7;
            let dim = days_in_month(year, *month);
            while dom > dim {
                dom -= 7;
            }
            days_from_civil(year as i64, *month as u32, dom as u32)
        }
        RuleDate::JulianNoLeap(n) => {
            // 1-based day, never counting Feb 29.
            let mut rem = *n as u32;
            for m in 1..=12u8 {
                let mut dim = days_in_month(year, m);
                if m == 2 {
                    dim = 28;
                }
                if rem <= dim as u32 {
                    return days_from_civil(year as i64, m as u32, rem);
                }
                rem -= dim as u32;
            }
            days_from_civil(year as i64, 12, 31)
        }
        RuleDate::JulianZero(n) => days_from_civil(year as i64, 1, 1) + *n as i64,
    }
}

fn rule_transition_utc(year: i32, date: &RuleDate, time_secs: i32, local_offset: i32) -> i64 {
    let days = rule_date_days(year, date);
    days * 86_400 + time_secs as i64 - local_offset as i64
}
