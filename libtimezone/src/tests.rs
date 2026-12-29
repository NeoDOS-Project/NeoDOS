use super::*;
use crate::convert::{civil_to_unix_utc, Civil};

const MADRID: &[u8] = include_bytes!("../../packages/tzdata/Zoneinfo/Europe/Madrid");
const NEW_YORK: &[u8] = include_bytes!("../../packages/tzdata/Zoneinfo/America/New_York");
const UTC: &[u8] = include_bytes!("../../packages/tzdata/Zoneinfo/UTC");
const SYDNEY: &[u8] = include_bytes!("../../packages/tzdata/Zoneinfo/Australia/Sydney");

fn utc(y: i32, m: u8, d: u8, hh: u8, mm: u8, ss: u8) -> Instant {
    Instant(civil_to_unix_utc(Civil::new(y, m, d, hh, mm, ss)).unwrap())
}

#[test]
fn tzif_parse_madrid() {
    let tz = Tzif::parse_named(MADRID, "Europe/Madrid").unwrap();
    assert_eq!(tz.identifier(), "Europe/Madrid");
    assert_eq!(tz.offset_at(utc(2026, 1, 15, 12, 0, 0)), 3600);
    assert_eq!(tz.offset_at(utc(2026, 7, 15, 12, 0, 0)), 7200);
    assert_eq!(tz.abbreviation_at(utc(2026, 1, 15, 12, 0, 0)), "CET");
    assert_eq!(tz.abbreviation_at(utc(2026, 7, 15, 12, 0, 0)), "CEST");
    assert_eq!(
        tz.to_local(utc(2026, 1, 15, 12, 0, 0)),
        Civil::new(2026, 1, 15, 13, 0, 0)
    );
    assert_eq!(
        tz.to_local(utc(2026, 7, 15, 12, 0, 0)),
        Civil::new(2026, 7, 15, 14, 0, 0)
    );
}

#[test]
fn madrid_spring_forward_gap_is_none() {
    let tz = Tzif::parse_named(MADRID, "Europe/Madrid").unwrap();
    let local = Civil::new(2026, 3, 29, 2, 30, 0);
    assert_eq!(tz.to_instant(local, Fold::Earlier), LocalResult::None);
    assert_eq!(tz.to_instant(local, Fold::Later), LocalResult::None);
}

#[test]
fn madrid_fall_back_is_ambiguous() {
    let tz = Tzif::parse_named(MADRID, "Europe/Madrid").unwrap();
    let local = Civil::new(2026, 10, 25, 2, 30, 0);
    let r = tz.to_instant(local, Fold::Earlier);
    assert_eq!(
        r,
        LocalResult::Ambiguous(
            utc(2026, 10, 25, 0, 30, 0),
            utc(2026, 10, 25, 1, 30, 0)
        )
    );
    assert_eq!(r.resolve(Fold::Earlier), Some(utc(2026, 10, 25, 0, 30, 0)));
    assert_eq!(r.resolve(Fold::Later), Some(utc(2026, 10, 25, 1, 30, 0)));
}

#[test]
fn madrid_offset_summer_winter() {
    let tz = Tzif::parse_named(MADRID, "Europe/Madrid").unwrap();
    let winter = tz.to_instant(Civil::new(2026, 1, 15, 13, 0, 0), Fold::Earlier);
    assert_eq!(winter, LocalResult::Unique(utc(2026, 1, 15, 12, 0, 0)));
    let summer = tz.to_instant(Civil::new(2026, 7, 15, 14, 0, 0), Fold::Earlier);
    assert_eq!(summer, LocalResult::Unique(utc(2026, 7, 15, 12, 0, 0)));
}

#[test]
fn tzif_footer_handles_years_after_last_transition() {
    let tz = Tzif::parse_named(MADRID, "Europe/Madrid").unwrap();
    assert_eq!(tz.offset_at(utc(2040, 1, 15, 12, 0, 0)), 3600);
    assert_eq!(tz.offset_at(utc(2040, 7, 15, 12, 0, 0)), 7200);
    assert_eq!(tz.to_local(utc(2040, 7, 15, 12, 0, 0)).hour, 14);
}

#[test]
fn madrid_fallback_config_matches_kernel_model() {
    let tz = Tzif::parse_named(MADRID, "Europe/Madrid").unwrap();
    let fb = tz.fallback_config(2026);
    assert_eq!(fb.utc_offset_minutes, 60);
    assert_eq!(fb.dst_offset_minutes, 60);
    assert!(fb.dst_enabled);
    assert_eq!((fb.dst_start_month, fb.dst_start_day, fb.dst_start_hour), (3, 29, 2));
    assert_eq!((fb.dst_end_month, fb.dst_end_day, fb.dst_end_hour), (10, 25, 2));
}

#[test]
fn tzif_utc_has_zero_offset() {
    let tz = Tzif::parse_named(UTC, "UTC").unwrap();
    let t = utc(2026, 6, 1, 12, 0, 0);
    assert_eq!(tz.offset_at(t), 0);
    assert!(!tz.is_dst_at(t));
    assert_eq!(tz.to_local(t), Civil::new(2026, 6, 1, 12, 0, 0));
    assert_eq!(tz.to_instant(Civil::new(2026, 6, 1, 12, 0, 0), Fold::Earlier), LocalResult::Unique(t));
}

#[test]
fn southern_hemisphere_dst_and_negative_offsets() {
    let ny = Tzif::parse_named(NEW_YORK, "America/New_York").unwrap();
    assert_eq!(ny.offset_at(utc(2026, 1, 15, 12, 0, 0)), -5 * 3600);
    assert_eq!(ny.offset_at(utc(2026, 7, 15, 12, 0, 0)), -4 * 3600);
    assert_eq!(ny.to_local(utc(2026, 1, 15, 12, 0, 0)).hour, 7);
    assert_eq!(ny.offset_at(utc(2040, 7, 15, 12, 0, 0)), -4 * 3600);

    let syd = Tzif::parse_named(SYDNEY, "Australia/Sydney").unwrap();
    assert_eq!(syd.offset_at(utc(2026, 1, 15, 12, 0, 0)), 11 * 3600);
    assert_eq!(syd.offset_at(utc(2026, 7, 15, 12, 0, 0)), 10 * 3600);
    assert_eq!(syd.offset_at(utc(2040, 1, 15, 12, 0, 0)), 11 * 3600);
}

#[test]
fn corrupt_and_missing_zones_are_rejected() {
    assert_eq!(Tzif::parse(b""), Err(TzError::Truncated));
    assert_eq!(Tzif::parse(b"XXXX44-byte-header-but-no-magic-here-00000000"), Err(TzError::BadMagic));
    let mut bad = MADRID.to_vec();
    bad.truncate(60);
    assert_eq!(Tzif::parse(&bad), Err(TzError::Truncated));
    let mut bad_ver = MADRID.to_vec();
    bad_ver[4] = b'9';
    assert_eq!(Tzif::parse(&bad_ver), Err(TzError::BadVersion));
}

#[test]
fn zone_paths_are_validated() {
    assert_eq!(zone_rel_path("Europe/Madrid").as_deref(), Some("Europe/Madrid"));
    assert_eq!(zone_rel_path("UTC").as_deref(), Some("UTC"));
    assert_eq!(zone_rel_path(""), None);
    assert_eq!(zone_rel_path("../etc/passwd"), None);
    assert_eq!(zone_rel_path("/etc/passwd"), None);
    assert_eq!(zone_rel_path("Europe//Madrid"), None);
    assert_eq!(zone_rel_path("Europe\\Madrid"), None);
    assert!(AVAILABLE_ZONES.contains(&"Europe/Madrid"));
    assert_eq!(TZDATA_VERSION, "2026f");
}

#[test]
fn installed_catalog_and_version_are_validated() {
    let catalog = b"# installed by org.neodos/tzdata\r\nUTC\r\nEurope/Madrid\r\nEurope/Madrid\r\n../etc/passwd\r\nEurope//Paris\r\nAsia/Tokyo\r\n";
    let zones = parse_zone_catalog(catalog);
    assert_eq!(zones.len(), 3);
    assert_eq!(zones[0], "UTC");
    assert_eq!(zones[1], "Europe/Madrid");
    assert_eq!(zones[2], "Asia/Tokyo");
    assert!(parse_zone_catalog(b"../escape\n").is_empty());

    assert_eq!(parse_tzdata_version(b"2026f\r\n"), Some(String::from("2026f")));
    assert_eq!(parse_tzdata_version(b" "), None);
    assert_eq!(parse_tzdata_version(b"bad version\n"), None);
    assert_eq!(parse_tzdata_version(b"../../etc/passwd"), None);

    assert_eq!(
        zone_file_path(INSTALLED_ZONE_ROOT, "Europe/Madrid").as_deref(),
        Some("C:\\ProgramData\\tzdata\\Zoneinfo\\Europe\\Madrid")
    );
    assert_eq!(
        zone_file_path(SYSTEM_ZONE_ROOT, "America/New_York").as_deref(),
        Some("C:\\NeoDOS\\System\\Zoneinfo\\America\\New_York")
    );
}

#[test]
fn shipped_catalog_lists_every_zone_file() {
    let catalog = parse_zone_catalog(include_bytes!("../../packages/tzdata/Zoneinfo/zones.txt"));
    assert_eq!(catalog.len(), AVAILABLE_ZONES.len());
    for zone in AVAILABLE_ZONES {
        assert!(catalog.iter().any(|z| z == zone), "missing {zone}");
    }
    assert_eq!(
        parse_tzdata_version(include_bytes!("../../packages/tzdata/Zoneinfo/tzdata.version")),
        Some(String::from(TZDATA_VERSION))
    );
}
