#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

// `datetime` links `libntp` (which uses `alloc`), so it needs a global
// allocator like the other time/net tools.
extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = libneodos::mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

use alloc::string::String;
use alloc::vec::Vec;
use libneodos::fs::File;
use libneodos::i18n;
use libneodos::syscall;
use libneodos::syscall::DateTime;
use libneodos::syscall::ObInfoClass;
use libneodos::syscall::SysTimeZoneConfig;
use libneodos::tr_id;
use libtimezone::{
    parse_tzdata_version, parse_zone_catalog, zone_file_path, Civil, Instant, TzError, Tzif,
    ZoneSource, AVAILABLE_ZONES, INSTALLED_ZONE_ROOT, SYSTEM_ZONE_ROOT, TZDATA_VERSION,
    TZDATA_VERSION_FILE, ZONE_CATALOG_FILE,
};

const APP_NAME: &str = "datetime";
const IDS_CUR_DATE: u32 = libneodos::i18n::key_id("datetime.cur.date");
const IDS_CUR_TIME: u32 = libneodos::i18n::key_id("datetime.cur.time");
const IDS_RTC_UNAVAIL: u32 = libneodos::i18n::key_id("datetime.rtc.unavail");
const IDS_SET_OK: u32 = libneodos::i18n::key_id("datetime.set.ok");
const IDS_ERR_INVALID: u32 = libneodos::i18n::key_id("datetime.err.invalid");
const IDS_ERR_PERM: u32 = libneodos::i18n::key_id("datetime.err.perm");
const IDS_USAGE_LINE6: u32 = libneodos::i18n::key_id("datetime.usage.line6");
const IDS_USAGE_LINE7: u32 = libneodos::i18n::key_id("datetime.usage.line7");
const IDS_ERR_SET_FAIL: u32 = libneodos::i18n::key_id("datetime.err.set.fail");
const IDS_USAGE_LINE8: u32 = libneodos::i18n::key_id("datetime.usage.line8");
const IDS_UTC_SUFFIX: u32 = libneodos::i18n::key_id("datetime.utc.suffix");
const IDS_USAGE_LINE9: u32 = libneodos::i18n::key_id("datetime.usage.line9");
const IDS_USAGE_LINE10: u32 = libneodos::i18n::key_id("datetime.usage.line10");
const IDS_TZ_LABEL: u32 = libneodos::i18n::key_id("datetime.tz.label");
const IDS_TZ_OFFSET: u32 = libneodos::i18n::key_id("datetime.tz.offset");
const IDS_TZ_DST: u32 = libneodos::i18n::key_id("datetime.tz.dst");
const IDS_TZ_SET_OK: u32 = libneodos::i18n::key_id("datetime.tz.set.ok");
const IDS_TZ_SET_FAIL: u32 = libneodos::i18n::key_id("datetime.tz.set.fail");
const IDS_TZ_NOT_FOUND: u32 = libneodos::i18n::key_id("datetime.tz.not.found");
const IDS_TZ_ZONES_HEADER: u32 = libneodos::i18n::key_id("datetime.tz.zones.header");
const IDS_TZ_DATA: u32 = libneodos::i18n::key_id("datetime.tz.data");

/// `SyscallError::Perm` maps to `-16` at the syscall boundary.
const EPERM: i64 = -16;

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

const ZONE_ROOTS: [&str; 2] = [INSTALLED_ZONE_ROOT, SYSTEM_ZONE_ROOT];

fn read_zone_info_file(root: &str, name: &str) -> Option<Vec<u8>> {
    let mut path = String::from(root);
    path.push('\\');
    path.push_str(name);
    let mut file = File::open(&path).ok()?;
    let mut buf = [0u8; 8192];
    let n = file.read(&mut buf).ok()?;
    Some(buf[..n].to_vec())
}

/// Guest zone source. An installed `org.neodos/tzdata` package
/// (`C:\ProgramData\tzdata\Zoneinfo`) overrides individual zones and the
/// catalog, falling back to the image copy in `C:\NeoDOS\System\Zoneinfo`.
struct GuestZoneSource;

impl ZoneSource for GuestZoneSource {
    fn by_name(&self, iana: &str) -> Result<Tzif, TzError> {
        for root in ZONE_ROOTS {
            let Some(path) = zone_file_path(root, iana) else {
                return Err(TzError::NotFound);
            };
            let Ok(mut file) = File::open(&path) else {
                continue;
            };
            let mut buf = [0u8; 8192];
            let Ok(n) = file.read(&mut buf) else {
                continue;
            };
            if let Ok(tz) = Tzif::parse_named(&buf[..n], iana) {
                return Ok(tz);
            }
        }
        Err(TzError::NotFound)
    }

    fn available(&self) -> &[&str] {
        AVAILABLE_ZONES
    }

    fn version(&self) -> Option<&str> {
        Some(TZDATA_VERSION)
    }

    fn zone_names(&self) -> Vec<String> {
        for root in ZONE_ROOTS {
            if let Some(bytes) = read_zone_info_file(root, ZONE_CATALOG_FILE) {
                let zones = parse_zone_catalog(&bytes);
                if !zones.is_empty() {
                    return zones;
                }
            }
        }
        AVAILABLE_ZONES.iter().map(|z| String::from(*z)).collect()
    }

    fn tzdata_version(&self) -> Option<String> {
        for root in ZONE_ROOTS {
            if let Some(bytes) = read_zone_info_file(root, TZDATA_VERSION_FILE) {
                if let Some(version) = parse_tzdata_version(&bytes) {
                    return Some(version);
                }
            }
        }
        Some(String::from(TZDATA_VERSION))
    }
}

fn write_offset_minutes(minutes: i32) {
    let sign = if minutes < 0 { b'-' } else { b'+' };
    let abs = minutes.unsigned_abs();
    let h = (abs / 60) as u8;
    let m = (abs % 60) as u8;
    let out = [
        sign,
        b'0' + (h / 10) % 10,
        b'0' + h % 10,
        b':',
        b'0' + (m / 10) % 10,
        b'0' + m % 10,
    ];
    write_str(&out);
}

fn print_timezone_info() {
    let info = match syscall::ob_get_timezone_info() {
        Ok(i) => i,
        Err(_) => {
            write_str(tr_id!(IDS_RTC_UNAVAIL).as_bytes());
            write_str(b"\r\n");
            return;
        }
    };
    let end = info.key_name.iter().position(|&b| b == 0).unwrap_or(info.key_name.len());
    let name = core::str::from_utf8(&info.key_name[..end]).unwrap_or("");
    write_str(tr_id!(IDS_TZ_LABEL).as_bytes());
    write_str(if name.is_empty() { b"UTC" } else { name.as_bytes() });
    write_str(b"\r\n");
    if info.valid != 0 {
        write_str(tr_id!(IDS_TZ_OFFSET).as_bytes());
        write_offset_minutes(info.effective_offset_minutes);
        if info.dst_active != 0 {
            write_str(tr_id!(IDS_TZ_DST).as_bytes());
        }
        write_str(b"\r\n");
    }
    if let Some(version) = GuestZoneSource.tzdata_version() {
        write_str(tr_id!(IDS_TZ_DATA).as_bytes());
        write_str(version.as_bytes());
        write_str(b"\r\n");
    }
}

fn print_zone_error(msg: u32, name: &str) -> ! {
    write_str(b"\r\n");
    write_str(tr_id!(msg).as_bytes());
    if !name.is_empty() {
        write_str(name.as_bytes());
    }
    write_str(b"\r\n");
    syscall::sys_exit(1);
}

fn set_timezone(name: &str) -> ! {
    let tz = match GuestZoneSource.by_name(name) {
        Ok(t) => t,
        Err(_) => print_zone_error(IDS_TZ_NOT_FOUND, name),
    };
    if name.len() > 63 {
        print_zone_error(IDS_TZ_NOT_FOUND, name);
    }
    let year = match syscall::ob_datetime() {
        Ok(dt) if dt.valid != 0 => 2000 + dt.year as i32,
        _ => 2026,
    };
    let fb = tz.fallback_config(year);
    let mut cfg = SysTimeZoneConfig::default();
    cfg.utc_offset_minutes = fb.utc_offset_minutes;
    cfg.dst_offset_minutes = fb.dst_offset_minutes;
    cfg.dst_enabled = if fb.dst_enabled { 1 } else { 0 };
    cfg.dst_start_month = fb.dst_start_month;
    cfg.dst_start_day = fb.dst_start_day;
    cfg.dst_start_hour = fb.dst_start_hour;
    cfg.dst_end_month = fb.dst_end_month;
    cfg.dst_end_day = fb.dst_end_day;
    cfg.dst_end_hour = fb.dst_end_hour;
    cfg.key_name[..name.len()].copy_from_slice(name.as_bytes());
    match syscall::ob_set_timezone(&cfg) {
        Ok(()) => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_TZ_SET_OK).as_bytes());
            write_str(name.as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(0);
        }
        Err(e) if e == EPERM || e == syscall::EACCES => print_zone_error(IDS_ERR_PERM, ""),
        Err(_) => print_zone_error(IDS_TZ_SET_FAIL, ""),
    }
}

fn list_zones() -> ! {
    write_str(b"\r\n");
    write_str(tr_id!(IDS_TZ_ZONES_HEADER).as_bytes());
    write_str(b"\r\n");
    for zone in GuestZoneSource.zone_names() {
        write_str(zone.as_bytes());
        write_str(b"\r\n");
    }
    syscall::sys_exit(0);
}

fn datetime_to_unix(dt: &DateTime) -> Option<i64> {
    Civil::new(
        2000 + dt.year as i32,
        dt.month,
        dt.day,
        dt.hour,
        dt.minute,
        dt.second,
    )
    .to_unix_utc()
}

fn civil_to_datetime(c: Civil) -> Option<DateTime> {
    if !(2000..=2099).contains(&c.year) || c.month > 12 || c.day > 31 {
        return None;
    }
    Some(DateTime {
        second: c.second,
        minute: c.minute,
        hour: c.hour,
        day: c.day,
        month: c.month,
        year: (c.year - 2000) as u8,
        valid: 1,
    })
}

/// Resolve local time through the configured TZif zone, falling back to the
/// kernel's fixed-offset LocalDateTime when no zone file is available.
fn get_local_datetime(utc: &DateTime) -> Result<DateTime, i64> {
    if utc.valid != 0 {
        if let Ok(info) = syscall::ob_get_timezone_info() {
            let end = info
                .key_name
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(info.key_name.len());
            if let Ok(name) = core::str::from_utf8(&info.key_name[..end]) {
                if !name.is_empty() {
                    if let Ok(tz) = GuestZoneSource.by_name(name) {
                        if let Some(secs) = datetime_to_unix(utc) {
                            let local = tz.to_local(Instant(secs));
                            if let Some(dt) = civil_to_datetime(local) {
                                return Ok(dt);
                            }
                        }
                    }
                }
            }
        }
    }
    let mut dt = DateTime {
        second: 0, minute: 0, hour: 0, day: 0, month: 0, year: 0, valid: 0,
    };
    get_datetime_via_ob(&mut dt, ObInfoClass::LocalDateTime)?;
    Ok(dt)
}

fn show_date(dt: &DateTime) {
    // #886: the catalog's regional profile decides the date pattern; without
    // a region block this falls back to ISO `YYYY-MM-DD`.
    let mut buf = [0u8; 32];
    let text = i18n::i18n_format_date(2000 + dt.year as i32, dt.month, dt.day, false, &mut buf);
    write_str(tr_id!(IDS_CUR_DATE).as_bytes());
    write_str(text.as_bytes());
}

fn show_time(dt: &DateTime) {
    let mut buf = [0u8; 32];
    let text = i18n::i18n_format_time(dt.hour, dt.minute, dt.second, &mut buf);
    write_str(tr_id!(IDS_CUR_TIME).as_bytes());
    write_str(text.as_bytes());
}

fn get_datetime_via_ob(dt: &mut DateTime, class: ObInfoClass) -> Result<(), i64> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\DateTime", libneodos::syscall::ob_access::READ)?;
    let sz = core::mem::size_of::<DateTime>();
    let buf = unsafe { core::slice::from_raw_parts_mut(dt as *mut DateTime as *mut u8, sz) };
    let n = syscall::sys_ob_query_info(fd, class, buf)?;
    let _ = syscall::sys_close(fd);
    if n >= sz { Ok(()) } else { Err(-1) }
}

/// Parse a decimal field (all digits, 1..=4 chars) into an integer.
fn parse_uint(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 4 {
        return None;
    }
    let mut n = 0u32;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (b - b'0') as u32;
    }
    Some(n)
}

/// Parse `DD/MM/YY` (also `-` or `.` separators, and a 4-digit 2000-2099 year)
/// into `(day, month, two_digit_year)`. Range validation is left to the kernel,
/// which is the single authority; this only rejects malformed input.
fn parse_date(s: &str) -> Option<(u8, u8, u8)> {
    let mut it = s.split(|c| c == '/' || c == '-' || c == '.');
    let ds = it.next()?;
    let ms = it.next()?;
    let ys = it.next()?;
    if it.next().is_some() {
        return None;
    }
    let day = parse_uint(ds)?;
    let month = parse_uint(ms)?;
    let year = if ys.len() == 4 {
        let y4 = parse_uint(ys)?;
        if !(2000..=2099).contains(&y4) {
            return None;
        }
        y4 - 2000
    } else {
        parse_uint(ys)?
    };
    if day > 31 || month > 12 || year > 99 {
        return None;
    }
    Some((day as u8, month as u8, year as u8))
}

/// Parse `HH:MM` or `HH:MM:SS` into `(hour, minute, second)`.
fn parse_time(s: &str) -> Option<(u8, u8, u8)> {
    let mut it = s.split(':');
    let hs = it.next()?;
    let ms = it.next()?;
    let ss = it.next().unwrap_or("0");
    if it.next().is_some() {
        return None;
    }
    let hour = parse_uint(hs)?;
    let minute = parse_uint(ms)?;
    let second = parse_uint(ss)?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour as u8, minute as u8, second as u8))
}

fn print_usage() {
    write_str(b"\r\n");
    write_str(tr_id!(1001).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(1002).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(1003).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(1004).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(1005).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE6).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE7).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE8).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE9).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE10).as_bytes());
    write_str(b"\r\n");
}

fn set_datetime(date_tok: &str, time_tok: &str) -> ! {
    let (day, month, year) = match parse_date(date_tok) {
        Some(v) => v,
        None => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_ERR_INVALID).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
    };
    let (hour, minute, second) = match parse_time(time_tok) {
        Some(v) => v,
        None => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_ERR_INVALID).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
    };

    let dt = DateTime { second, minute, hour, day, month, year, valid: 1 };
    match syscall::ob_set_datetime(&dt) {
        Ok(_) => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_SET_OK).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(0);
        }
        Err(e) if e == EPERM || e == syscall::EACCES => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_ERR_PERM).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
        // The kernel is the range authority: it returns EINVAL for impossible
        // dates/times (Feb 30, hour 24, ...). Surface that as invalid input.
        Err(e) if e == syscall::EINVAL => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_ERR_INVALID).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
        Err(_) => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_ERR_SET_FAIL).as_bytes());
            write_str(b"\r\n");
            syscall::sys_exit(1);
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("datetime");
    let _ = i18n::i18n_load(APP_NAME);
    let raw = libneodos::args::read_args();
    if libneodos::args::is_help_flag(&raw) {
        print_usage();
        syscall::sys_exit(0);
    }
    let arglen = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let trimmed = core::str::from_utf8(libneodos::args::trim_ascii(&raw[..arglen])).unwrap_or("");

    // #886: prove the regional profile is used without depending on the RTC.
    if trimmed.eq_ignore_ascii_case("/SELFTEST") {
        let mut date_buf = [0u8; 32];
        let date = i18n::i18n_format_date(2026, 12, 3, false, &mut date_buf);
        let mut time_buf = [0u8; 32];
        let time = i18n::i18n_format_time(13, 5, 9, &mut time_buf);
        if date == "2026-12-03" || !time.contains(':') {
            write_str(b"[DATETIME] FAIL regional format not applied\r\n");
            syscall::sys_exit(1);
        }
        write_str(b"[DATETIME] PASS date=");
        write_str(date.as_bytes());
        write_str(b" time=");
        write_str(time.as_bytes());
        write_str(b"\r\n");
        syscall::sys_exit(0);
    }

    let mut show_d = false;
    let mut show_t = false;
    let mut show_utc = false;
    let mut set_mode = false;
    let mut show_tz = false;
    let mut list_zones_flag = false;
    let mut set_tz: Option<&str> = None;
    let mut date_tok = "";
    let mut time_tok = "";
    let mut positional = 0;
    for token in trimmed.split_whitespace() {
        let bytes = token.as_bytes();
        let is_flag = bytes.len() >= 2 && bytes[0] == b'/';
        if is_flag {
            if token.eq_ignore_ascii_case("/ZONES") {
                list_zones_flag = true;
            } else if token.eq_ignore_ascii_case("/TZ") {
                show_tz = true;
            } else if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"/TZ:") {
                if let Some(zone) = token.get(4..) {
                    set_tz = Some(zone);
                }
            } else {
                match bytes[1].to_ascii_uppercase() {
                    b'D' => show_d = true,
                    b'T' => show_t = true,
                    b'U' => show_utc = true,
                    b'S' => set_mode = true,
                    _ => {}
                }
            }
        } else {
            if positional == 0 {
                date_tok = token;
            } else if positional == 1 {
                time_tok = token;
            }
            positional += 1;
        }
    }

    if list_zones_flag {
        list_zones();
    }
    if let Some(zone) = set_tz {
        if zone.is_empty() {
            print_usage();
            syscall::sys_exit(1);
        }
        set_timezone(zone);
    }
    if set_mode {
        if date_tok.is_empty() || time_tok.is_empty() {
            print_usage();
            syscall::sys_exit(1);
        }
        set_datetime(date_tok, time_tok);
    }
    if show_tz {
        print_timezone_info();
        if !show_d && !show_t && !show_utc {
            syscall::sys_exit(0);
        }
    }

    if !show_d && !show_t { show_d = true; show_t = true; }

    let mut utc = DateTime {
        second: 0, minute: 0, hour: 0,
        day: 0, month: 0, year: 0, valid: 0,
    };
    match get_datetime_via_ob(&mut utc, ObInfoClass::DateTime) {
        Ok(_) => {
            if utc.valid == 0 {
                write_str(b"\r\n");
                write_str(tr_id!(IDS_RTC_UNAVAIL).as_bytes());
                write_str(b"\r\n");
                syscall::sys_exit(1);
            }
            let dt = if show_utc {
                utc
            } else {
                get_local_datetime(&utc).unwrap_or(utc)
            };
            write_str(b"\r\n");
            if show_d && show_t {
                show_date(&dt);
                write_str(b"\r\n");
                show_time(&dt);
            } else if show_d {
                show_date(&dt);
            } else if show_t {
                show_time(&dt);
            }
            if show_utc {
                write_str(tr_id!(IDS_UTC_SUFFIX).as_bytes());
            }
            write_str(b"\r\n\r\n");
        }
        Err(_) => {
            write_str(b"\r\n");
            write_str(tr_id!(IDS_RTC_UNAVAIL).as_bytes());
            write_str(b"\r\n\r\n");
        }
    }
    syscall::sys_exit(0)
}
