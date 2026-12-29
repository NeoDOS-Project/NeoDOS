//! Timezone / DST support for the system clock (#357).
//!
//! The RTC is authoritative **UTC**. Local time is derived by applying a
//! configurable standard offset and an optional DST window. Configuration is
//! read from the Registry under
//! `CurrentControlSet\Control\TimeZoneInformation`:
//!
//! | Value | Type | Meaning |
//! | ----- | ---- | ------- |
//! | `UtcOffsetMinutes` | DWORD | Standard offset, local = UTC + offset (signed) |
//! | `DaylightOffsetMinutes` | DWORD | Additional offset applied during DST |
//! | `DaylightEnabled` | DWORD | 0/1 |
//! | `DaylightStartMonth` / `DaylightStartDay` | DWORD | DST start (inclusive) |
//! | `DaylightStartHour` | DWORD | DST start hour, local standard time |
//! | `DaylightEndMonth` / `DaylightEndDay` | DWORD | DST end (exclusive) |
//! | `DaylightEndHour` | DWORD | DST end hour, local standard time |
//! | `TimeZoneKeyName` | SZ | IANA zone id (e.g. `Europe/Madrid`), may be empty |
//!
//! This is the kernel's coarse fallback model; precise IANA/TZif conversion
//! (including transition gaps/folds) lives in userland `libtimezone`.

use crate::hal::DateTime;

pub const TZ_KEY: &str = "CurrentControlSet\\Control\\TimeZoneInformation";
pub const KEY_NAME_LEN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeZone {
    /// Standard offset in minutes: `local = UTC + utc_offset_minutes`.
    pub utc_offset_minutes: i32,
    /// Extra minutes added while DST is active.
    pub dst_offset_minutes: i32,
    pub dst_enabled: bool,
    pub dst_start_month: u8,
    pub dst_start_day: u8,
    pub dst_start_hour: u8,
    pub dst_end_month: u8,
    pub dst_end_day: u8,
    pub dst_end_hour: u8,
    /// IANA identifier (NUL-terminated), empty when unset.
    pub key_name: [u8; KEY_NAME_LEN],
}

impl TimeZone {
    /// UTC, no DST.
    pub const UTC: TimeZone = TimeZone {
        utc_offset_minutes: 0,
        dst_offset_minutes: 0,
        dst_enabled: false,
        dst_start_month: 3,
        dst_start_day: 1,
        dst_start_hour: 2,
        dst_end_month: 10,
        dst_end_day: 1,
        dst_end_hour: 3,
        key_name: [0u8; KEY_NAME_LEN],
    };

    /// Whether DST is active at the given local **standard** date and hour.
    /// The window is `[start, end)`; if `start > end` it wraps the year
    /// boundary (southern hemisphere).
    pub fn in_dst_at(&self, month: u8, day: u8, hour: u8) -> bool {
        if !self.dst_enabled {
            return false;
        }
        let key = |m: u8, d: u8, h: u8| (m as u32) * 32 * 24 + (d as u32) * 24 + h as u32;
        let cur = key(month, day, hour);
        let start = key(self.dst_start_month, self.dst_start_day, self.dst_start_hour);
        let end = key(self.dst_end_month, self.dst_end_day, self.dst_end_hour);
        if start <= end {
            cur >= start && cur < end
        } else {
            cur >= start || cur < end
        }
    }

    /// Day-granular compatibility helper (evaluates at local noon).
    pub fn in_dst(&self, month: u8, day: u8) -> bool {
        self.in_dst_at(month, day, 12)
    }

    /// Active offset in minutes at a local standard date/hour.
    pub fn offset_for_at(&self, month: u8, day: u8, hour: u8) -> i32 {
        if self.in_dst_at(month, day, hour) {
            self.utc_offset_minutes + self.dst_offset_minutes
        } else {
            self.utc_offset_minutes
        }
    }

    /// Day-granular compatibility helper (evaluates at local noon).
    pub fn offset_for(&self, month: u8, day: u8) -> i32 {
        self.offset_for_at(month, day, 12)
    }

    /// Active offset in minutes for a UTC instant.
    pub fn offset_for_datetime(&self, utc: &DateTime) -> i32 {
        let std_local = add_minutes(utc, self.utc_offset_minutes);
        self.offset_for_at(std_local.month, std_local.day, std_local.hour)
    }

    /// Whether DST is active at a UTC instant.
    pub fn dst_active_at(&self, utc: &DateTime) -> bool {
        let std_local = add_minutes(utc, self.utc_offset_minutes);
        self.in_dst_at(std_local.month, std_local.day, std_local.hour)
    }

    /// Derive local time from authoritative UTC.
    pub fn to_local(&self, utc: &DateTime) -> DateTime {
        add_minutes(utc, self.offset_for_datetime(utc))
    }

    /// The configured IANA id (up to the first NUL) as UTF-8.
    pub fn key_name_str(&self) -> &str {
        let end = self
            .key_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(KEY_NAME_LEN);
        core::str::from_utf8(&self.key_name[..end]).unwrap_or("")
    }

    /// Validate all configuration fields (atomic set contract).
    pub fn validate(&self) -> bool {
        if !(-1440..=1440).contains(&self.utc_offset_minutes) {
            return false;
        }
        if !(0..=1440).contains(&self.dst_offset_minutes) {
            return false;
        }
        if !(1..=12).contains(&self.dst_start_month) || !(1..=12).contains(&self.dst_end_month) {
            return false;
        }
        if self.dst_start_day < 1
            || self.dst_start_day > days_in_month(24, self.dst_start_month)
            || self.dst_end_day < 1
            || self.dst_end_day > days_in_month(24, self.dst_end_month)
        {
            return false;
        }
        if self.dst_start_hour > 23 || self.dst_end_hour > 23 {
            return false;
        }
        let Some(nul) = self.key_name.iter().position(|&b| b == 0) else {
            return false;
        };
        if self.key_name[..nul]
            .iter()
            .any(|&b| !(0x20..=0x7E).contains(&b))
        {
            return false;
        }
        if self.key_name[nul..].iter().any(|&b| b != 0) {
            return false;
        }
        true
    }
}

pub fn days_in_month(year: u8, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            // 2000..=2099: every year divisible by 4 is a leap year.
            if year % 4 == 0 { 29 } else { 28 }
        }
        _ => 30,
    }
}

/// Add `delta` minutes to a UTC timestamp, normalizing day/month/year.
fn add_minutes(dt: &DateTime, delta: i32) -> DateTime {
    let mut total = dt.hour as i32 * 60 + dt.minute as i32 + delta;
    let mut day = dt.day as i32;
    let mut month = dt.month as i32;
    let mut year = dt.year as i32;

    while total < 0 {
        total += 1440;
        day -= 1;
    }
    while total >= 1440 {
        total -= 1440;
        day += 1;
    }

    loop {
        let dim = days_in_month(year as u8, month as u8) as i32;
        if day < 1 {
            month -= 1;
            if month < 1 {
                month = 12;
                year = if year == 0 { 99 } else { year - 1 };
            }
            day += days_in_month(year as u8, month as u8) as i32;
        } else if day > dim {
            day -= dim;
            month += 1;
            if month > 12 {
                month = 1;
                year = if year >= 99 { 0 } else { year + 1 };
            }
        } else {
            break;
        }
    }

    DateTime {
        second: dt.second,
        minute: (total % 60) as u8,
        hour: (total / 60) as u8,
        day: day as u8,
        month: month as u8,
        year: year as u8,
    }
}

fn dword(key: u64, name: &str) -> Option<i32> {
    let v = crate::cm::cm_query_value(key, name).ok()?;
    if v.data.len() < 4 {
        return None;
    }
    Some(i32::from_le_bytes([v.data[0], v.data[1], v.data[2], v.data[3]]))
}

/// Load the timezone configuration from the Registry. Falls back to UTC when
/// the key or a value is absent, so an empty hive is safe.
pub fn load() -> TimeZone {
    let mut tz = TimeZone::UTC;
    let key = match crate::cm::cm_open_key(0, TZ_KEY) {
        Ok(k) => k,
        Err(_) => return tz,
    };
    if let Some(v) = dword(key, "UtcOffsetMinutes") {
        tz.utc_offset_minutes = v;
    }
    if let Some(v) = dword(key, "DaylightOffsetMinutes") {
        tz.dst_offset_minutes = v;
    }
    if let Some(v) = dword(key, "DaylightEnabled") {
        tz.dst_enabled = v != 0;
    }
    if let Some(v) = dword(key, "DaylightStartMonth") {
        tz.dst_start_month = v.clamp(1, 12) as u8;
    }
    if let Some(v) = dword(key, "DaylightStartDay") {
        tz.dst_start_day = v.clamp(1, 31) as u8;
    }
    if let Some(v) = dword(key, "DaylightStartHour") {
        tz.dst_start_hour = v.clamp(0, 23) as u8;
    }
    if let Some(v) = dword(key, "DaylightEndMonth") {
        tz.dst_end_month = v.clamp(1, 12) as u8;
    }
    if let Some(v) = dword(key, "DaylightEndDay") {
        tz.dst_end_day = v.clamp(1, 31) as u8;
    }
    if let Some(v) = dword(key, "DaylightEndHour") {
        tz.dst_end_hour = v.clamp(0, 23) as u8;
    }
    if let Ok(v) = crate::cm::cm_query_value(key, "TimeZoneKeyName") {
        let n = v.data.len().min(KEY_NAME_LEN - 1);
        tz.key_name[..n].copy_from_slice(&v.data[..n]);
        tz.key_name[n] = 0;
    }
    tz
}

/// Validate and persist the complete timezone configuration atomically.
///
/// Writes every value and flushes the hive; any Registry failure is reported
/// so a UI never claims persistence it did not get.
pub fn save(tz: &TimeZone) -> Result<(), ()> {
    if !tz.validate() {
        return Err(());
    }
    let key = match crate::cm::cm_open_key(0, TZ_KEY) {
        Ok(k) => k,
        Err(_) => {
            let ctrl = crate::cm::cm_open_key(0, "CurrentControlSet\\Control")?;
            crate::cm::cm_create_key(ctrl, "TimeZoneInformation").map_err(|_| ())?
        }
    };
    let dwords: [(&str, i32); 9] = [
        ("UtcOffsetMinutes", tz.utc_offset_minutes),
        ("DaylightOffsetMinutes", tz.dst_offset_minutes),
        ("DaylightEnabled", if tz.dst_enabled { 1 } else { 0 }),
        ("DaylightStartMonth", tz.dst_start_month as i32),
        ("DaylightStartDay", tz.dst_start_day as i32),
        ("DaylightStartHour", tz.dst_start_hour as i32),
        ("DaylightEndMonth", tz.dst_end_month as i32),
        ("DaylightEndDay", tz.dst_end_day as i32),
        ("DaylightEndHour", tz.dst_end_hour as i32),
    ];
    for (name, value) in dwords {
        crate::cm::cm_set_value(
            key,
            name,
            crate::cm::hive::REG_DWORD,
            &value.to_le_bytes(),
        )?;
    }
    let len = tz.key_name.iter().position(|&b| b == 0).unwrap_or(0);
    crate::cm::cm_set_value(
        key,
        "TimeZoneKeyName",
        crate::cm::hive::REG_SZ,
        &tz.key_name[..len],
    )?;
    crate::cm::cm_flush_key(key)
}

// ── Tests ──────────────────────────────────────────────────────────────

pub fn register_timezone_tests() {
    use crate::{test_case, test_eq, test_true};

    fn dt(hour: u8, minute: u8, day: u8, month: u8, year: u8) -> DateTime {
        DateTime { second: 0, minute, hour, day, month, year }
    }

    test_case!("tz_offset_positive", {
        let tz = TimeZone { utc_offset_minutes: 60, ..TimeZone::UTC };
        let l = tz.to_local(&dt(12, 0, 15, 6, 26));
        test_eq!(l.hour, 13);
        test_eq!(l.minute, 0);
        test_eq!(l.day, 15);
        test_eq!(l.month, 6);
    });

    test_case!("tz_offset_negative", {
        let tz = TimeZone { utc_offset_minutes: -300, ..TimeZone::UTC };
        let l = tz.to_local(&dt(12, 0, 15, 6, 26));
        test_eq!(l.hour, 7);
        test_eq!(l.day, 15);
    });

    test_case!("tz_offset_wraps_next_day", {
        let tz = TimeZone { utc_offset_minutes: 60, ..TimeZone::UTC };
        let l = tz.to_local(&dt(23, 30, 31, 12, 26));
        test_eq!(l.hour, 0);
        test_eq!(l.minute, 30);
        test_eq!(l.day, 1);
        test_eq!(l.month, 1);
        test_eq!(l.year, 27);
    });

    test_case!("tz_offset_wraps_prev_day", {
        let tz = TimeZone { utc_offset_minutes: -60, ..TimeZone::UTC };
        let l = tz.to_local(&dt(0, 30, 1, 3, 26));
        test_eq!(l.hour, 23);
        test_eq!(l.day, 28);
        test_eq!(l.month, 2);
        test_eq!(l.year, 26);
    });

    test_case!("tz_dst_boundary", {
        // Standard +60, DST +60 (so +120 in summer): Mar 30 .. Oct 26.
        let tz = TimeZone {
            utc_offset_minutes: 60,
            dst_offset_minutes: 60,
            dst_enabled: true,
            dst_start_month: 3,
            dst_start_day: 30,
            dst_end_month: 10,
            dst_end_day: 26,
            ..TimeZone::UTC
        };
        test_eq!(tz.offset_for(3, 29), 60);
        test_eq!(tz.offset_for(3, 30), 120);
        test_eq!(tz.offset_for(10, 25), 120);
        test_eq!(tz.offset_for(10, 26), 60);
        test_true!(tz.in_dst(6, 1));
        test_true!(!tz.in_dst(12, 1));
    });

    test_case!("tz_dst_southern_wrap", {
        // DST from Oct 1 to Mar 1 (wraps the year end).
        let tz = TimeZone {
            utc_offset_minutes: 600,
            dst_offset_minutes: 60,
            dst_enabled: true,
            dst_start_month: 10,
            dst_start_day: 1,
            dst_end_month: 3,
            dst_end_day: 1,
            ..TimeZone::UTC
        };
        test_eq!(tz.offset_for(11, 15), 660);
        test_eq!(tz.offset_for(1, 15), 660);
        test_eq!(tz.offset_for(3, 1), 600);
        test_eq!(tz.offset_for(6, 1), 600);
    });

    test_case!("tz_disabled_is_standard", {
        let tz = TimeZone { utc_offset_minutes: -480, dst_enabled: false, ..TimeZone::UTC };
        test_eq!(tz.offset_for(7, 1), -480);
        test_true!(!tz.in_dst(7, 1));
    });

    test_case!("tz_days_in_month", {
        test_eq!(days_in_month(26, 2), 28);
        test_eq!(days_in_month(24, 2), 29);
        test_eq!(days_in_month(26, 4), 30);
        test_eq!(days_in_month(26, 1), 31);
    });

    test_case!("tz_dst_boundary_hour", {
        // Madrid-style: +60 standard, +60 DST, start Mar 29 02:00 std,
        // end Oct 25 03:00 std.
        let tz = TimeZone {
            utc_offset_minutes: 60,
            dst_offset_minutes: 60,
            dst_enabled: true,
            dst_start_month: 3,
            dst_start_day: 29,
            dst_start_hour: 2,
            dst_end_month: 10,
            dst_end_day: 25,
            dst_end_hour: 3,
            ..TimeZone::UTC
        };
        test_true!(!tz.in_dst_at(3, 29, 1));
        test_true!(tz.in_dst_at(3, 29, 2));
        test_eq!(tz.offset_for_at(3, 29, 1), 60);
        test_eq!(tz.offset_for_at(3, 29, 2), 120);
        test_true!(tz.in_dst_at(10, 25, 2));
        test_true!(!tz.in_dst_at(10, 25, 3));
        // UTC 00:59 on Mar 29 is 01:59 std (not DST); 01:00 UTC is 02:00 std
        // (DST starts, local becomes 03:00).
        let before = tz.to_local(&DateTime { second: 0, minute: 59, hour: 0, day: 29, month: 3, year: 26 });
        test_eq!((before.hour, before.minute), (1, 59));
        let at = tz.to_local(&DateTime { second: 0, minute: 0, hour: 1, day: 29, month: 3, year: 26 });
        test_eq!((at.hour, at.minute), (3, 0));
    });

    test_case!("tz_validation_and_key_name", {
        let mut tz = TimeZone {
            utc_offset_minutes: 60,
            dst_offset_minutes: 60,
            dst_enabled: true,
            dst_start_month: 3,
            dst_start_day: 29,
            dst_start_hour: 2,
            dst_end_month: 10,
            dst_end_day: 25,
            dst_end_hour: 3,
            ..TimeZone::UTC
        };
        let name = b"Europe/Madrid";
        tz.key_name[..name.len()].copy_from_slice(name);
        test_true!(tz.validate());
        test_eq!(tz.key_name_str(), "Europe/Madrid");

        let mut bad = tz;
        bad.utc_offset_minutes = 2000;
        test_true!(!bad.validate());
        let mut bad = tz;
        bad.dst_start_month = 13;
        test_true!(!bad.validate());
        let mut bad = tz;
        bad.dst_start_hour = 24;
        test_true!(!bad.validate());
        let mut bad = tz;
        bad.key_name = [b'x'; KEY_NAME_LEN];
        test_true!(!bad.validate());
        let mut bad = tz;
        bad.key_name[15] = 1;
        test_true!(!bad.validate());
    });
}
