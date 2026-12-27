//! Minimal bootloader configuration read from `\EFI\NeoDOS\boot.cfg`.
//!
//! The UEFI bootloader runs before the NeoDOS registry is mounted, so the
//! few pre-kernel switches live in a tiny `KEY=VALUE` text file on the ESP:
//!
//! ```text
//! # Normal boot: centred splash + quiet graphical boot
//! VERBOSE=0
//! SPLASH=1
//! ```
//!
//! `VERBOSE=1` (or `SPLASH=0`) disables the splash screen and lets the kernel
//! draw its normal verbose graphical console. Serial diagnostics are always
//! emitted regardless of these flags.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootConfig {
    /// Show the graphical boot splash (default: true).
    pub splash: bool,
    /// Verbose graphical boot output (default: false).
    pub verbose: bool,
}

impl Default for BootConfig {
    fn default() -> Self {
        BootConfig { splash: true, verbose: false }
    }
}

impl BootConfig {
    /// Splash is actually eligible only in normal (non-verbose) mode.
    pub fn splash_enabled(self) -> bool {
        self.splash && !self.verbose
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    let v = value.trim().trim_matches('"').trim_matches('\'');
    if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
        || v.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
        || v.eq_ignore_ascii_case("off")
    {
        Some(false)
    } else {
        None
    }
}

/// Parse a `boot.cfg` payload. Unknown keys and invalid values are ignored so
/// a malformed optional file can never prevent booting.
pub fn parse(bytes: &[u8]) -> BootConfig {
    let mut cfg = BootConfig::default();
    let text = match core::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => return cfg,
    };
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        let Some(flag) = parse_bool(value) else { continue };
        if key.eq_ignore_ascii_case("VERBOSE") || key.eq_ignore_ascii_case("VERBOSEBOOT") {
            cfg.verbose = flag;
        } else if key.eq_ignore_ascii_case("SPLASH")
            || key.eq_ignore_ascii_case("BOOTSPLASH")
            || key.eq_ignore_ascii_case("SPLASHSCREEN")
        {
            cfg.splash = flag;
        }
    }
    cfg
}
