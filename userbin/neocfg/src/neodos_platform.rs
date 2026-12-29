//! `CfgPlatform` seam over `libneodos::syscall`.
//!
//! This is the only place in the binary that talks to the kernel. Every call
//! goes through the public `libneodos` wrappers — no raw `int 0x80`.

use alloc::{format, string::String, vec::Vec};
use core::mem::size_of;

use libneocfg::{
    AboutInfo, CertEntry, CertImport, CertOps, CertRejection, CfgError, CfgPlatform, CpuInfo,
    DriveInfo, LocaleOps, LocaleScope, LocaleSource, MemInfo, NtpStatus, PowerOps, PowerPlan,
    ServiceInfo, TimeZoneOps, TimeZoneStatus, UpdateOps, UpdateStatus, VersionInfo,
};
use libneodos::i18n;
use libneodos::keyboard;
use libneodos::registry::RegistryKey;
use libneodos::syscall::{
    self, ob_access, MemInfo as SysMemInfo, ObEnumEntry, ObInfoClass, ObSetInfoClass,
    SysTimeZoneConfig,
};
use libneodos::sysinfo;
use libtimezone::{
    parse_tzdata_version, parse_zone_catalog, zone_file_path, TzError, Tzif, ZoneSource,
    AVAILABLE_ZONES, INSTALLED_ZONE_ROOT, SYSTEM_ZONE_ROOT, TZDATA_VERSION, TZDATA_VERSION_FILE,
    ZONE_CATALOG_FILE,
};

/// Syscall ABI revision (`docs/kernel/syscalls.md`).
const SYSCALL_ABI: u32 = 8;
/// Target architecture.
const ARCH: &str = "x86_64";
/// On-disk filesystem format (`docs/filesystem/neofs-v2.md`).
const NEOFS_VERSION: &str = "NE2 v2";

/// An 8-byte-aligned byte buffer for structured `ob_query_info` results.
#[repr(C, align(8))]
struct Aligned<const N: usize>([u8; N]);

/// NeoDOS-backed [`CfgPlatform`].
pub struct NeodosPlatform {
    locale: Option<NeodosLocale>,
    certs: NeodosCerts,
    power: NeodosPower,
    timezone: Option<NeodosTimeZone>,
    updates: NeodosUpdate,
}

impl NeodosPlatform {
    pub fn new() -> Self {
        // The i18n runtime (libneodos::i18n) and the Power Manager plan API
        // (`ob_power_plan_info`/`ob_power_set_plan`) are both available.
        NeodosPlatform {
            locale: Some(NeodosLocale),
            certs: NeodosCerts,
            power: NeodosPower,
            timezone: Some(NeodosTimeZone),
            updates: NeodosUpdate,
        }
    }
}

impl Default for NeodosPlatform {
    fn default() -> Self {
        Self::new()
    }
}

fn empty_entries() -> [ObEnumEntry; 64] {
    core::array::from_fn(|_| ObEnumEntry {
        id: 0,
        obj_type: 0,
        name: [0; 32],
        mode: 0,
        _pad: [0; 2],
        size: 0,
    })
}

fn trim(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

impl CfgPlatform for NeodosPlatform {
    fn version(&self) -> Result<VersionInfo, CfgError> {
        let buf = sysinfo::sys_version().map_err(CfgError::from)?;
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Ok(VersionInfo {
            version: String::from_utf8_lossy(trim(&buf[..n])).into_owned(),
        })
    }

    fn about(&self) -> Result<AboutInfo, CfgError> {
        Ok(AboutInfo {
            neodos_version: self.version()?.version,
            syscall_abi: SYSCALL_ABI,
            arch: String::from(ARCH),
            neofs: String::from(NEOFS_VERSION),
            libneodos_abi: libneodos::export::ABI_VERSION,
            // The kernel does not expose a build date through the Ob namespace;
            // the row is omitted until one exists.
            build_date: None,
            neocfg_version: String::from(env!("CARGO_PKG_VERSION")),
        })
    }

    fn memory(&self) -> Result<MemInfo, CfgError> {
        let m = sysinfo::sys_mem_info().map_err(CfgError::from)?;
        Ok(MemInfo {
            total_kib: m.total_kib,
            used_kib: m.used_kib,
            free_kib: m.free_kib,
        })
    }

    fn cpu(&self) -> Result<CpuInfo, CfgError> {
        let c = sysinfo::sys_cpu_info().map_err(CfgError::from)?;
        Ok(CpuInfo {
            vendor: String::from(c.vendor_str()),
            brand: String::from(c.brand_str()),
            family: c.family,
            model: c.model,
            cores: c.cpu_count,
        })
    }

    fn drives(&self) -> Result<Vec<DriveInfo>, CfgError> {
        let drives = sysinfo::sys_drive_list().map_err(CfgError::from)?;
        let mut out = Vec::new();
        for d in drives {
            if d.present == 0 {
                continue;
            }
            out.push(DriveInfo {
                letter: d.letter,
                fs_type: String::from(d.fs_type_str()),
                label: String::from(d.label_str()),
                total_kib: d.total_sectors.saturating_mul(512) / 1024,
            });
        }
        Ok(out)
    }

    fn process_count(&self) -> Result<u32, CfgError> {
        let fd = syscall::sys_ob_open("\\Process", ob_access::READ)?;
        let mut entries = empty_entries();
        let n = match syscall::sys_ob_enum(fd, &mut entries) {
            Ok(n) => n,
            Err(e) => {
                let _ = syscall::sys_close(fd);
                return Err(CfgError::from(e));
            }
        };
        let _ = syscall::sys_close(fd);
        Ok(n as u32)
    }

    fn services(&self) -> Result<Vec<ServiceInfo>, CfgError> {
        let fd = syscall::sys_ob_open("\\Service", ob_access::READ)
            .map_err(|_| CfgError::ModuleUnavailable)?;
        let mut entries = empty_entries();
        let n = syscall::sys_ob_enum(fd, &mut entries).unwrap_or(0);
        let _ = syscall::sys_close(fd);

        let mut out = Vec::new();
        for e in entries.iter().take(n.min(entries.len())) {
            if e.obj_type == syscall::ob_type::SERVICE {
                let name = e.name_str();
                let mut running = false;
                let path = format!("\\Service\\{}", name);
                if let Ok(sfd) = syscall::sys_ob_open(&path, ob_access::READ) {
                    if let Ok(status) = sysinfo::sys_service_status(sfd) {
                        // ServiceState::Running == 2 (services/manager.rs).
                        running = status.state == 2;
                    }
                    let _ = syscall::sys_close(sfd);
                }
                out.push(ServiceInfo {
                    name: String::from(name),
                    running,
                });
            }
        }
        Ok(out)
    }

    fn uptime_ms(&self) -> Result<u64, CfgError> {
        libneodos::syscall::ob_uptime_ms().map_err(CfgError::from)
    }

    fn keyboard_layout(&self) -> Result<String, CfgError> {
        let name = keyboard::kbd_get_layout().map_err(CfgError::from)?;
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        Ok(String::from_utf8_lossy(&name[..end]).into_owned())
    }

    fn set_keyboard_layout(&self, layout: &str) -> Result<(), CfgError> {
        keyboard::kbd_set_layout(layout).map_err(CfgError::from)
    }

    fn power(&self) -> Option<&dyn PowerOps> {
        Some(&self.power)
    }

    fn locale(&self) -> Option<&dyn LocaleOps> {
        self.locale.as_ref().map(|l| l as &dyn LocaleOps)
    }

    fn timezone(&self) -> Option<&dyn TimeZoneOps> {
        self.timezone.as_ref().map(|t| t as &dyn TimeZoneOps)
    }

    fn certificates(&self) -> Option<&dyn CertOps> {
        Some(&self.certs)
    }

    fn update(&self) -> Option<&dyn UpdateOps> {
        Some(&self.updates)
    }
}

/// Power Manager operations over the Ob power-plan ABI (#62).
struct NeodosPower;

/// Object path of the Power Manager singleton.
const POWER_MANAGER: &str = "\\System\\PowerManager";

/// Map a syscall error to the seam's error taxonomy.
///
/// A missing object means the subsystem is absent; a denied handle is a
/// security failure. Everything else is surfaced as a raw I/O code.
fn power_error(code: i64) -> CfgError {
    match code {
        syscall::ENOENT | syscall::ENODEV => CfgError::ModuleUnavailable,
        syscall::EACCES | syscall::EPERM => CfgError::PermissionDenied,
        other => CfgError::Io(other),
    }
}

impl NeodosPower {
    /// Send a payload-less action (`PowerShutdown`/`PowerReboot`).
    ///
    /// On success the kernel does not return. Any return value is therefore an
    /// error, which the module reports instead of exiting the panel.
    fn action(&self, class: ObSetInfoClass) -> Result<(), CfgError> {
        let fd = syscall::sys_ob_open(POWER_MANAGER, ob_access::WRITE).map_err(power_error)?;
        let result = syscall::sys_ob_set_info(fd, class, &[]);
        let _ = syscall::sys_close(fd);
        result.map_err(power_error)
    }
}

impl PowerOps for NeodosPower {
    fn active_plan(&self) -> Result<PowerPlan, CfgError> {
        let info = syscall::ob_power_plan_info().map_err(power_error)?;
        Ok(PowerPlan::from_index(info.active_index))
    }

    fn set_active_plan(&self, plan: PowerPlan) -> Result<(), CfgError> {
        syscall::ob_power_set_plan(plan.index()).map_err(power_error)
    }

    fn shutdown(&self) -> Result<(), CfgError> {
        self.action(ObSetInfoClass::PowerShutdown)
    }

    fn reboot(&self) -> Result<(), CfgError> {
        self.action(ObSetInfoClass::PowerReboot)
    }
}

/// Trust store operations over `libtrust` (image bundle + user registry store).
struct NeodosCerts;

fn entry(e: libtrust::Entry, system: bool) -> CertEntry {
    CertEntry {
        fingerprint: e.fingerprint,
        subject: e.subject,
        issuer: e.issuer,
        not_before: e.not_before,
        not_after: e.not_after,
        system,
    }
}

fn rejection(e: libtrust::validate::TrustError) -> CertRejection {
    use libtrust::validate::TrustError as T;
    match e {
        T::Empty => CertRejection::Empty,
        T::Malformed | T::TooLarge => CertRejection::Malformed,
        T::NotACa => CertRejection::NotCa,
        T::KeyUsageNotCertSign => CertRejection::KeyUsage,
        T::Expired => CertRejection::Expired,
        T::NotYetValid => CertRejection::NotYetValid,
        T::Unsupported => CertRejection::Unsupported,
    }
}

/// Read a whole file through the object manager (`ReadContent`).
fn read_file(path: &str) -> Option<alloc::vec::Vec<u8>> {
    let mut ob = [0u8; 256];
    let prefix = b"\\Global\\FileSystem\\";
    if ob.len() < prefix.len() {
        return None;
    }
    ob[..prefix.len()].copy_from_slice(prefix);
    let bytes = path.as_bytes();
    if prefix.len() + bytes.len() > ob.len() {
        return None;
    }
    ob[prefix.len()..prefix.len() + bytes.len()].copy_from_slice(bytes);
    let len = prefix.len() + bytes.len();
    let p = core::str::from_utf8(&ob[..len]).ok()?;
    let fd = syscall::sys_ob_open(p, ob_access::READ).ok()?;
    let mut buf = alloc::vec![0u8; 128 * 1024];
    let n = match syscall::sys_ob_query_info(fd, ObInfoClass::ReadContent, &mut buf) {
        Ok(n) => n,
        Err(_) => {
            let _ = syscall::sys_close(fd);
            return None;
        }
    };
    let _ = syscall::sys_close(fd);
    buf.truncate(n);
    Some(buf)
}

impl CertOps for NeodosCerts {
    fn entries(&self) -> Vec<CertEntry> {
        let mut out: Vec<CertEntry> = Vec::new();
        for e in libtrust::store::system_entries() {
            out.push(entry(e, true));
        }
        for e in libtrust::store::user_entries() {
            out.push(entry(e, false));
        }
        out
    }

    fn import_file(&self, path: &str) -> Vec<CertImport> {
        let Some(bytes) = read_file(path) else {
            return alloc::vec![CertImport::Rejected(CertRejection::Io)];
        };
        let Ok(now) = libclock::system::unix_seconds() else {
            // Without a trusted clock the validity window cannot be judged.
            return alloc::vec![CertImport::Rejected(CertRejection::Unsupported)];
        };
        libtrust::store::import_all(&bytes, now)
            .into_iter()
            .map(|r| match r {
                Ok(libtrust::store::Imported::Installed(fp)) => CertImport::Installed(fp),
                Ok(libtrust::store::Imported::AlreadyUser(fp)) => CertImport::AlreadyUser(fp),
                Ok(libtrust::store::Imported::AlreadySystem(fp)) => CertImport::AlreadySystem(fp),
                Err(e) => CertImport::Rejected(rejection(e)),
            })
            .collect()
    }

    fn remove(&self, fingerprint: &str) -> Result<(), CfgError> {
        libtrust::store::remove(fingerprint).map_err(|_| CfgError::ModuleUnavailable)
    }
}

const ZONE_ROOTS: [&str; 2] = [INSTALLED_ZONE_ROOT, SYSTEM_ZONE_ROOT];

fn read_zone_info(root: &str, name: &str) -> Option<Vec<u8>> {
    let mut path = String::from(root);
    path.push('\\');
    path.push_str(name);
    read_file(&path)
}

/// Timezone operations over `libtimezone`, Zoneinfo files (installed tzdata
/// package first, image copy as fallback) and the kernel's
/// `TimeZoneInfo`/`TimeZone` ABI.
struct NeodosTimeZone;

impl ZoneSource for NeodosTimeZone {
    fn by_name(&self, iana: &str) -> Result<Tzif, TzError> {
        for root in ZONE_ROOTS {
            let Some(path) = zone_file_path(root, iana) else {
                return Err(TzError::NotFound);
            };
            let Some(bytes) = read_file(&path) else {
                continue;
            };
            if let Ok(tz) = Tzif::parse_named(&bytes, iana) {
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
            if let Some(bytes) = read_zone_info(root, ZONE_CATALOG_FILE) {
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
            if let Some(bytes) = read_zone_info(root, TZDATA_VERSION_FILE) {
                if let Some(version) = parse_tzdata_version(&bytes) {
                    return Some(version);
                }
            }
        }
        Some(String::from(TZDATA_VERSION))
    }
}

impl TimeZoneOps for NeodosTimeZone {
    fn current(&self) -> Result<TimeZoneStatus, CfgError> {
        let info = syscall::ob_get_timezone_info().map_err(power_error)?;
        let end = info
            .key_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(info.key_name.len());
        let raw = core::str::from_utf8(&info.key_name[..end]).unwrap_or("");
        Ok(TimeZoneStatus {
            name: if raw.is_empty() { String::from("UTC") } else { String::from(raw) },
            offset_minutes: info.effective_offset_minutes,
            dst_active: info.dst_active != 0,
        })
    }

    fn available(&self) -> Result<Vec<String>, CfgError> {
        Ok(NeodosTimeZone.zone_names())
    }

    fn set_zone(&self, iana: &str) -> Result<(), CfgError> {
        if iana.len() > 63 {
            return Err(CfgError::ModuleUnavailable);
        }
        let tz = self.by_name(iana).map_err(|_| CfgError::ModuleUnavailable)?;
        let year = syscall::ob_datetime()
            .ok()
            .filter(|d| d.valid != 0)
            .map(|d| 2000 + d.year as i32)
            .unwrap_or(2026);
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
        cfg.key_name[..iana.len()].copy_from_slice(iana.as_bytes());
        syscall::ob_set_timezone(&cfg).map_err(power_error)
    }

    fn ntp_status(&self) -> Result<NtpStatus, CfgError> {
        const STATUS_KEY: &str =
            "\\Registry\\Machine\\System\\CurrentControlSet\\Services\\Ntpd\\Status";
        let key = RegistryKey::open(STATUS_KEY).map_err(|_| CfgError::ModuleUnavailable)?;
        let state = reg_string(&key, "State").unwrap_or_else(|| String::from("Unknown"));
        let server = reg_string(&key, "Server").filter(|s| !s.is_empty());
        let last_sync = key.query_dword("LastSync").filter(|v| *v != 0).map(|v| v as i64);
        let last_error = reg_string(&key, "LastError").filter(|s| !s.is_empty());
        Ok(NtpStatus {
            state,
            server,
            last_sync,
            last_error,
        })
    }

    fn sync_now(&self) -> Result<(), CfgError> {
        const NTPD_PROCESS: &str =
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\Tools\\ntpd.nxe";
        libneodos::args::write_args(b"/ONCE");
        let attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
        let fd = syscall::sys_ob_create(
            NTPD_PROCESS,
            syscall::ob_type::PROCESS,
            None,
            attrs,
        )
        .map_err(power_error)?;
        let wait = syscall::sys_ob_wait(fd);
        let _ = syscall::sys_close(fd);
        wait.map_err(power_error)?;
        match self.ntp_status() {
            Ok(status) if status.state.eq_ignore_ascii_case("Synced") => Ok(()),
            Ok(_) => Err(CfgError::Io(-1)),
            Err(err) => Err(err),
        }
    }

    fn tzdata_version(&self) -> Option<String> {
        ZoneSource::tzdata_version(&NeodosTimeZone)
    }
}

fn reg_string(key: &RegistryKey, name: &str) -> Option<String> {
    let mut buf = [0u8; 128];
    let n = key.query_string(name, &mut buf);
    if n == 0 {
        return None;
    }
    core::str::from_utf8(&buf[..n]).ok().map(String::from)
}

/// Locale operations over the runtime i18n subsystem.
struct NeodosLocale;

impl LocaleOps for NeodosLocale {
    fn active_locale(&self) -> Result<String, CfgError> {
        Ok(String::from(i18n::system::locale().language().as_str()))
    }

    fn available_locales(&self) -> Result<Vec<String>, CfgError> {
        let raw = i18n::i18n_available_locales();
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        Ok(raw.split(';').map(String::from).collect())
    }

    fn set_locale(&self, tag: &str) -> Result<(), CfgError> {
        let tag = i18n::Tag::parse(tag).map_err(|_| CfgError::Io(-1))?;
        i18n::system::write_system(&tag, None).map_err(CfgError::Io)?;
        i18n::i18n_reload_all();
        Ok(())
    }

    fn active_locale_for(&self, scope: LocaleScope) -> Result<String, CfgError> {
        let locale = match scope {
            LocaleScope::System => i18n::system::locale(),
            LocaleScope::User => i18n::effective_locale(None).0,
        };
        Ok(String::from(locale.language().as_str()))
    }

    fn set_locale_for(&self, scope: LocaleScope, tag: &str) -> Result<(), CfgError> {
        match scope {
            LocaleScope::System => self.set_locale(tag),
            LocaleScope::User => {
                i18n::set_user_locale(tag).map_err(CfgError::Io)?;
                Ok(())
            }
        }
    }

    fn clear_user_locale(&self) -> Result<(), CfgError> {
        i18n::clear_user_locale().map_err(CfgError::Io)
    }

    fn locale_source(&self) -> Result<LocaleSource, CfgError> {
        Ok(match i18n::effective_locale(None).1 {
            i18n::LocaleSource::App => LocaleSource::App,
            i18n::LocaleSource::User => LocaleSource::User,
            i18n::LocaleSource::System => LocaleSource::System,
        })
    }
}

const UPDATE_CONFIG_KEY: &str =
    "\\Registry\\Machine\\Software\\NeoDOS\\Security\\Packages\\.Config";

fn parse_u64_reg(key: &RegistryKey, name: &str) -> u64 {
    reg_string(key, name)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// NeoDOS Update status persisted by `neoupdate` under the package config.
struct NeodosUpdate;

impl UpdateOps for NeodosUpdate {
    fn status(&self) -> Result<UpdateStatus, CfgError> {
        let key = RegistryKey::open(UPDATE_CONFIG_KEY).map_err(|_| CfgError::ModuleUnavailable)?;
        let last_check = parse_u64_reg(&key, "UpdateLastCheck");
        Ok(UpdateStatus {
            last_check: if last_check > 0 {
                Some(last_check as i64)
            } else {
                None
            },
            result: reg_string(&key, "UpdateResult").unwrap_or_default(),
            available: parse_u64_reg(&key, "UpdateAvailable") as u32,
            last_upgraded: parse_u64_reg(&key, "UpdateLastUpgraded") as u32,
            last_transaction: parse_u64_reg(&key, "UpdateLastTransaction"),
            reboot_required: reg_string(&key, "UpdateRebootRequired").as_deref() == Some("1"),
            installed_packages: parse_u64_reg(&key, "UpdateInstalled") as u32,
            repositories: parse_u64_reg(&key, "UpdateRepositories") as u32,
            details: reg_string(&key, "UpdateDetails").unwrap_or_default(),
        })
    }

    fn check_now(&self) -> Result<(), CfgError> {
        const NEUPDATE_PROCESS: &str =
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\Tools\\neoupdate.nxe";
        libneodos::args::write_args(b"/CHECK");
        let attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
        let fd = syscall::sys_ob_create(
            NEUPDATE_PROCESS,
            syscall::ob_type::PROCESS,
            None,
            attrs,
        )
        .map_err(power_error)?;
        let wait = syscall::sys_ob_wait(fd);
        let _ = syscall::sys_close(fd);
        wait.map_err(power_error)?;
        match self.status() {
            Ok(status) if status.result != "Failed" && !status.result.is_empty() => Ok(()),
            Ok(_) => Err(CfgError::Io(-1)),
            Err(err) => Err(err),
        }
    }
}
