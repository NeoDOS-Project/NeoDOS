//! TZif (RFC 8536) time-zone database support for NeoDOS.
//!
//! The kernel keeps the authoritative RTC in UTC and stores a fixed-offset
//! fallback configuration. This crate provides the precise userland engine:
//! parsing TZif files, converting UTC instants to local civil time, resolving
//! local times (including DST gaps and folds), and a small [`ZoneSource`]
//! trait for locating zone files.
//!
//! It is `no_std` on the target and uses the host `std` test harness.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod convert;
mod source;
mod tzif;

#[cfg(test)]
mod tests;

pub use convert::{Civil, Fold, Instant, LocalResult};
pub use source::{
    parse_tzdata_version, parse_zone_catalog, zone_file_path, zone_rel_path, ZoneSource,
    AVAILABLE_ZONES, INSTALLED_ZONE_ROOT, SYSTEM_ZONE_ROOT, TZDATA_VERSION, TZDATA_VERSION_FILE,
    ZONE_CATALOG_FILE,
};
pub use tzif::{FallbackConfig, TzError, Tzif};
