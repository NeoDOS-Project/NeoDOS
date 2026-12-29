//! Civil-time / Unix-second conversion helpers.

/// A Unix instant in seconds (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Instant(pub i64);

impl Instant {
    pub const fn from_unix(secs: i64) -> Self {
        Instant(secs)
    }

    pub const fn unix_secs(self) -> i64 {
        self.0
    }
}

/// A proleptic-Gregorian calendar date/time without a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl Civil {
    pub const fn new(
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Self {
        Civil {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// Interpret these fields as UTC and return Unix seconds.
    pub fn to_unix_utc(self) -> Option<i64> {
        civil_to_unix_utc(self)
    }

    /// Convert a Unix instant (UTC) to civil fields.
    pub fn from_unix_utc(secs: i64) -> Civil {
        unix_to_civil_utc(secs)
    }
}

/// How to resolve an ambiguous local time (fall-back overlap).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    /// The earlier UTC instant (still on DST before fall-back).
    Earlier,
    /// The later UTC instant (already on standard time after fall-back).
    Later,
}

/// Result of resolving a local civil time to UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalResult {
    /// Exactly one UTC instant.
    Unique(Instant),
    /// The wall time occurs twice; both instants are returned (earlier first).
    Ambiguous(Instant, Instant),
    /// The wall time does not exist (spring-forward gap or invalid date).
    None,
}

impl LocalResult {
    pub fn earliest(self) -> Option<Instant> {
        match self {
            LocalResult::Unique(i) => Some(i),
            LocalResult::Ambiguous(a, _) => Some(a),
            LocalResult::None => None,
        }
    }

    pub fn latest(self) -> Option<Instant> {
        match self {
            LocalResult::Unique(i) => Some(i),
            LocalResult::Ambiguous(_, b) => Some(b),
            LocalResult::None => None,
        }
    }

    /// Pick the instant selected by `fold` (or the unique one).
    pub fn resolve(self, fold: Fold) -> Option<Instant> {
        match (self, fold) {
            (LocalResult::Unique(i), _) => Some(i),
            (LocalResult::Ambiguous(a, _), Fold::Earlier) => Some(a),
            (LocalResult::Ambiguous(_, b), Fold::Later) => Some(b),
            (LocalResult::None, _) => None,
        }
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

pub fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

/// Validate civil fields and convert to Unix seconds treating them as UTC.
pub fn civil_to_unix_utc(c: Civil) -> Option<i64> {
    if c.month < 1 || c.month > 12 {
        return None;
    }
    if c.day < 1 || c.day > days_in_month(c.year, c.month) {
        return None;
    }
    if c.hour > 23 || c.minute > 59 || c.second > 60 {
        return None;
    }
    let days = days_from_civil(c.year as i64, c.month as u32, c.day as u32);
    Some(days * 86_400 + c.hour as i64 * 3600 + c.minute as i64 * 60 + c.second as i64)
}

/// Convert Unix seconds to civil fields treating the instant as UTC.
pub fn unix_to_civil_utc(secs: i64) -> Civil {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year: year as i32,
        month: month as u8,
        day: day as u8,
        hour: (rem / 3600) as u8,
        minute: ((rem / 60) % 60) as u8,
        second: (rem % 60) as u8,
    }
}
