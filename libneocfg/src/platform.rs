//! Data/effects seam: **all** system access goes through [`CfgPlatform`].
//!
//! The types here are pure (owned `String`s, plain integers) so the core can be
//! host-tested. The NeoDOS target implements the trait in
//! `userbin/neocfg/src/neodos_platform.rs` over `libneodos::syscall`.

use alloc::{string::String, vec::Vec};

/// Error returned by any [`CfgPlatform`] operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CfgError {
    /// The required subsystem (Power Manager, i18n runtime) is not present.
    ModuleUnavailable,
    /// Access was denied by the security subsystem.
    PermissionDenied,
    /// Raw syscall error code.
    Io(i64),
    /// The user cancelled the operation.
    Cancelled,
}

impl From<i64> for CfgError {
    fn from(code: i64) -> Self {
        CfgError::Io(code)
    }
}

/// Kernel version string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    pub version: String,
}

/// Physical memory usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemInfo {
    pub total_kib: u64,
    pub used_kib: u64,
    pub free_kib: u64,
}

/// CPU summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuInfo {
    pub vendor: String,
    pub brand: String,
    pub family: u32,
    pub model: u32,
    pub cores: u32,
}

/// A mounted volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    pub letter: u8,
    pub fs_type: String,
    pub label: String,
    pub total_kib: u64,
}

/// A registered service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    pub name: String,
    pub running: bool,
}

/// Static identity/version data for the About screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AboutInfo {
    /// NeoDOS / kernel version string (from `\Global\Info\Version`).
    pub neodos_version: String,
    /// Syscall ABI revision (e.g. 8).
    pub syscall_abi: u32,
    /// Target architecture (e.g. `"x86_64"`).
    pub arch: String,
    /// On-disk filesystem format (e.g. `"NE2 v2"`).
    pub neofs: String,
    /// `libneodos` NXL ABI revision (e.g. 7).
    pub libneodos_abi: u32,
    /// Build date, when the platform exposes one.
    pub build_date: Option<String>,
    /// NeoCfg application version (to verify package updates).
    pub neocfg_version: String,
}

/// Power plan (mirrors the Power Manager's plan index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerPlan {
    Balanced,
    Performance,
    PowerSaver,
}

impl PowerPlan {
    /// Plan index as used by the Power Manager ABI.
    pub fn index(self) -> u32 {
        match self {
            PowerPlan::Balanced => 0,
            PowerPlan::Performance => 1,
            PowerPlan::PowerSaver => 2,
        }
    }

    /// Parse a plan index; unknown values fall back to `Balanced`.
    pub fn from_index(index: u32) -> Self {
        match index {
            1 => PowerPlan::Performance,
            2 => PowerPlan::PowerSaver,
            _ => PowerPlan::Balanced,
        }
    }
}

/// Optional Power Manager operations. `None` while the subsystem is absent.
pub trait PowerOps {
    fn active_plan(&self) -> Result<PowerPlan, CfgError>;
    fn set_active_plan(&self, plan: PowerPlan) -> Result<(), CfgError>;
    fn shutdown(&self) -> Result<(), CfgError>;
    fn reboot(&self) -> Result<(), CfgError>;
}

/// Locale preference scope (design §9.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocaleScope {
    System,
    User,
}

/// Where the effective locale comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocaleSource {
    Default,
    System,
    User,
    App,
}

/// Optional locale/i18n operations. `None` while the runtime is absent.
pub trait LocaleOps {
    fn active_locale(&self) -> Result<String, CfgError>;
    fn available_locales(&self) -> Result<Vec<String>, CfgError>;
    fn set_locale(&self, tag: &str) -> Result<(), CfgError>;

    /// Active locale for `scope`. Defaults to the system value for existing
    /// implementations that predate per-user preferences.
    fn active_locale_for(&self, _scope: LocaleScope) -> Result<String, CfgError> {
        self.active_locale()
    }

    /// Apply a locale in `scope`. Defaults to the system setter.
    fn set_locale_for(&self, _scope: LocaleScope, tag: &str) -> Result<(), CfgError> {
        self.set_locale(tag)
    }

    /// Remove the current user's preference (fall back to the system locale).
    fn clear_user_locale(&self) -> Result<(), CfgError> {
        Err(CfgError::ModuleUnavailable)
    }

    /// Origin of the effective locale.
    fn locale_source(&self) -> Result<LocaleSource, CfgError> {
        Ok(LocaleSource::System)
    }
}

/// Current timezone state exposed to the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeZoneStatus {
    /// IANA id (e.g. `Europe/Madrid`) or `UTC`.
    pub name: String,
    /// Effective UTC offset in minutes for the current instant.
    pub offset_minutes: i32,
    pub dst_active: bool,
}

/// Last published status of the `ntpd` service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtpStatus {
    /// `Synced`, `WaitingNetwork`, `Error`, `Disabled`, `Stopped` or `Unknown`.
    pub state: String,
    /// Server that produced the status, when known.
    pub server: Option<String>,
    /// Unix timestamp (UTC) of the last successful synchronization.
    pub last_sync: Option<i64>,
    /// Last error reported by `ntpd`, when present.
    pub last_error: Option<String>,
}

/// Optional timezone/clock operations. `None` while the subsystem is absent.
pub trait TimeZoneOps {
    fn current(&self) -> Result<TimeZoneStatus, CfgError>;
    fn available(&self) -> Result<Vec<String>, CfgError>;
    fn set_zone(&self, iana: &str) -> Result<(), CfgError>;

    /// Published NTP daemon status. Default: unavailable.
    fn ntp_status(&self) -> Result<NtpStatus, CfgError> {
        Err(CfgError::ModuleUnavailable)
    }

    /// Run one immediate NTP synchronization. Default: unavailable.
    fn sync_now(&self) -> Result<(), CfgError> {
        Err(CfgError::ModuleUnavailable)
    }

    /// Active tzdata release, when the source exposes one.
    fn tzdata_version(&self) -> Option<String> {
        None
    }
}

/// One trust anchor as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertEntry {
    /// SHA-256 of the DER, lowercase hex (64 chars).
    pub fingerprint: String,
    pub subject: String,
    pub issuer: String,
    pub not_before: i64,
    pub not_after: i64,
    /// `true` for the read-only image bundle, `false` for an imported CA.
    pub system: bool,
}

/// Why a certificate was rejected on import (mirrors the trust store rules).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertRejection {
    /// Nothing usable in the file.
    Empty,
    /// DER/ASN.1 parse failure.
    Malformed,
    /// `basicConstraints.cA` is false or missing: a server certificate.
    NotCa,
    /// `keyUsage` is present but does not allow `keyCertSign`.
    KeyUsage,
    /// Outside its validity window.
    Expired,
    NotYetValid,
    /// Unsupported algorithm or critical extension.
    Unsupported,
    /// The file could not be read.
    Io,
}

/// Outcome of importing one certificate from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertImport {
    /// Stored now, with this fingerprint.
    Installed(String),
    /// Already imported by the user.
    AlreadyUser(String),
    /// Already shipped in the image bundle.
    AlreadySystem(String),
    /// Rejected; the reason says why.
    Rejected(CertRejection),
}

/// Trust store operations (image bundle + imported CAs).
pub trait CertOps {
    /// Every anchor, system first then user (both sorted by subject).
    fn entries(&self) -> Vec<CertEntry>;

    /// Import every certificate in `path` (PEM with one or more, or DER).
    fn import_file(&self, path: &str) -> Vec<CertImport>;

    /// Remove an imported CA. System anchors are never touched.
    fn remove(&self, fingerprint: &str) -> Result<(), CfgError>;
}

/// Published summary of the last NeoDOS Update check/install.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateStatus {
    /// Unix timestamp of the last check, when it ran.
    pub last_check: Option<i64>,
    /// `UpToDate`, `UpdatesAvailable`, `Updated`, `RolledBack`, `Failed` or empty.
    pub result: String,
    pub available: u32,
    pub last_upgraded: u32,
    pub last_transaction: u64,
    pub reboot_required: bool,
    pub installed_packages: u32,
    pub repositories: u32,
    pub details: String,
}

/// Optional NeoDOS Update operations. `None` while the updater is absent.
pub trait UpdateOps {
    fn status(&self) -> Result<UpdateStatus, CfgError>;

    /// Run `neoupdate /CHECK` and refresh the published status.
    fn check_now(&self) -> Result<(), CfgError> {
        Err(CfgError::ModuleUnavailable)
    }
}

/// Everything NeoCfg needs from the host system.
pub trait CfgPlatform {
    fn version(&self) -> Result<VersionInfo, CfgError>;
    /// Static identity/version data for the About screen.
    fn about(&self) -> Result<AboutInfo, CfgError>;
    fn memory(&self) -> Result<MemInfo, CfgError>;
    fn cpu(&self) -> Result<CpuInfo, CfgError>;
    fn drives(&self) -> Result<Vec<DriveInfo>, CfgError>;
    fn process_count(&self) -> Result<u32, CfgError>;
    fn services(&self) -> Result<Vec<ServiceInfo>, CfgError>;
    /// Monotonic uptime in milliseconds, when the platform exposes it.
    fn uptime_ms(&self) -> Result<u64, CfgError> {
        Err(CfgError::ModuleUnavailable)
    }

    fn keyboard_layout(&self) -> Result<String, CfgError>;
    fn set_keyboard_layout(&self, layout: &str) -> Result<(), CfgError>;

    /// Power Manager operations, or `None` when the subsystem is not present.
    fn power(&self) -> Option<&dyn PowerOps>;
    /// Locale/i18n operations, or `None` when the runtime is not present.
    fn locale(&self) -> Option<&dyn LocaleOps>;
    /// Timezone operations, or `None` when the timezone subsystem is absent.
    fn timezone(&self) -> Option<&dyn TimeZoneOps> {
        None
    }
    /// Trust store operations, or `None` when the trust store is absent.
    fn certificates(&self) -> Option<&dyn CertOps> {
        None
    }
    /// NeoDOS Update status operations, or `None` when unavailable.
    fn update(&self) -> Option<&dyn UpdateOps> {
        None
    }
}
