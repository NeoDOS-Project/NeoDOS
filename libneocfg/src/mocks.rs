//! Test doubles for the three seams, usable from host tests.
//!
//! These are compiled into the library (not `#[cfg(test)]`-gated) so both unit
//! tests inside the crate and integration tests under `tests/` can use them.

use alloc::{borrow::ToOwned, collections::BTreeMap, string::String, vec, vec::Vec};
use core::cell::{Cell, RefCell};

use crate::i18n::Translator;
use crate::model::{Intent, View};
use crate::platform::{
    AboutInfo, CertEntry, CertImport, CertOps, CfgError, CfgPlatform, CpuInfo, DriveInfo,
    LocaleOps, LocaleScope, LocaleSource, MemInfo, NtpStatus, PowerOps, PowerPlan, ServiceInfo,
    TimeZoneOps, TimeZoneStatus, UpdateOps, UpdateStatus, VersionInfo,
};
use crate::ui::CfgUi;

/// A [`Translator`] backed by an explicit id → text table.
#[derive(Default)]
pub struct MockTranslator {
    table: BTreeMap<u32, String>,
}

impl MockTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a message.
    pub fn with(mut self, id: u32, text: &str) -> Self {
        self.table.insert(id, text.to_owned());
        self
    }

    pub fn set(&mut self, id: u32, text: &str) {
        self.table.insert(id, text.to_owned());
    }
}

impl Translator for MockTranslator {
    fn tr(&self, id: u32) -> &str {
        self.table.get(&id).map(|s| s.as_str()).unwrap_or("?")
    }
}

/// Trust-store double: an in-memory list plus a scripted import result.
#[derive(Default)]
pub struct MockCerts {
    pub entries: RefCell<Vec<CertEntry>>,
    pub import_result: RefCell<Vec<CertImport>>,
    /// Fingerprints passed to `remove`, in order.
    pub removed: RefCell<Vec<String>>,
}

impl MockCerts {
    pub fn new(entries: Vec<CertEntry>) -> Self {
        MockCerts {
            entries: RefCell::new(entries),
            import_result: RefCell::new(Vec::new()),
            removed: RefCell::new(Vec::new()),
        }
    }
}

impl CertOps for MockCerts {
    fn entries(&self) -> Vec<CertEntry> {
        self.entries.borrow().clone()
    }

    fn import_file(&self, _path: &str) -> Vec<CertImport> {
        let outcomes = self.import_result.borrow().clone();
        for outcome in &outcomes {
            if let CertImport::Installed(fp) = outcome {
                let mut entries = self.entries.borrow_mut();
                entries.push(CertEntry {
                    fingerprint: fp.clone(),
                    subject: "CN=mock-imported".to_owned(),
                    issuer: "CN=mock-imported".to_owned(),
                    not_before: 0,
                    not_after: 0,
                    system: false,
                });
            }
        }
        outcomes
    }

    fn remove(&self, fingerprint: &str) -> Result<(), CfgError> {
        self.removed.borrow_mut().push(fingerprint.to_owned());
        self.entries
            .borrow_mut()
            .retain(|e| e.system || e.fingerprint != fingerprint);
        Ok(())
    }
}

/// Power-op recorder.
#[derive(Default)]
pub struct MockPower {
    plan: Cell<PowerPlanCell>,
    pub shutdown_called: Cell<bool>,
    pub reboot_called: Cell<bool>,
    /// When set, `active_plan()` returns this error.
    pub active_error: RefCell<Option<CfgError>>,
    /// When set, `set_active_plan()` returns this error (and keeps the plan).
    pub set_error: RefCell<Option<CfgError>>,
    pub shutdown_error: RefCell<Option<CfgError>>,
    pub reboot_error: RefCell<Option<CfgError>>,
}

// `Cell<PowerPlan>` would need `PowerPlan: Copy + Default`; keep a tiny wrapper
// so `MockPower: Default` works without deriving Default on the enum.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PowerPlanCell(u32);

impl Default for PowerPlanCell {
    fn default() -> Self {
        PowerPlanCell(PowerPlan::Balanced.index())
    }
}

impl MockPower {
    pub fn new(plan: PowerPlan) -> Self {
        MockPower {
            plan: Cell::new(PowerPlanCell(plan.index())),
            shutdown_called: Cell::new(false),
            reboot_called: Cell::new(false),
            active_error: RefCell::new(None),
            set_error: RefCell::new(None),
            shutdown_error: RefCell::new(None),
            reboot_error: RefCell::new(None),
        }
    }

    pub fn with_active_error(mut self, err: CfgError) -> Self {
        self.active_error = RefCell::new(Some(err));
        self
    }

    pub fn with_set_error(mut self, err: CfgError) -> Self {
        self.set_error = RefCell::new(Some(err));
        self
    }

    pub fn with_shutdown_error(mut self, err: CfgError) -> Self {
        self.shutdown_error = RefCell::new(Some(err));
        self
    }

    pub fn with_reboot_error(mut self, err: CfgError) -> Self {
        self.reboot_error = RefCell::new(Some(err));
        self
    }
}

impl PowerOps for MockPower {
    fn active_plan(&self) -> Result<PowerPlan, CfgError> {
        if let Some(err) = self.active_error.borrow().clone() {
            return Err(err);
        }
        Ok(PowerPlan::from_index(self.plan.get().0))
    }

    fn set_active_plan(&self, plan: PowerPlan) -> Result<(), CfgError> {
        if let Some(err) = self.set_error.borrow().clone() {
            return Err(err);
        }
        self.plan.set(PowerPlanCell(plan.index()));
        Ok(())
    }

    fn shutdown(&self) -> Result<(), CfgError> {
        if let Some(err) = self.shutdown_error.borrow().clone() {
            return Err(err);
        }
        self.shutdown_called.set(true);
        Ok(())
    }

    fn reboot(&self) -> Result<(), CfgError> {
        if let Some(err) = self.reboot_error.borrow().clone() {
            return Err(err);
        }
        self.reboot_called.set(true);
        Ok(())
    }
}

/// Locale-op recorder.
pub struct MockLocale {
    active: RefCell<String>,
    available: Vec<String>,
    pub writes: RefCell<Vec<String>>,
    user_active: RefCell<Option<String>>,
    pub user_writes: RefCell<Vec<String>>,
    pub user_clears: core::cell::Cell<u32>,
}

impl MockLocale {
    pub fn new(active: &str, available: &[&str]) -> Self {
        MockLocale {
            active: RefCell::new(active.to_owned()),
            available: available.iter().map(|s| String::from(*s)).collect(),
            writes: RefCell::new(Vec::new()),
            user_active: RefCell::new(None),
            user_writes: RefCell::new(Vec::new()),
            user_clears: core::cell::Cell::new(0),
        }
    }
}

impl LocaleOps for MockLocale {
    fn active_locale(&self) -> Result<String, CfgError> {
        Ok(self.active.borrow().clone())
    }

    fn available_locales(&self) -> Result<Vec<String>, CfgError> {
        Ok(self.available.clone())
    }

    fn set_locale(&self, tag: &str) -> Result<(), CfgError> {
        *self.active.borrow_mut() = tag.to_owned();
        self.writes.borrow_mut().push(tag.to_owned());
        Ok(())
    }

    fn active_locale_for(&self, scope: LocaleScope) -> Result<String, CfgError> {
        match scope {
            LocaleScope::System => self.active_locale(),
            LocaleScope::User => Ok(self
                .user_active
                .borrow()
                .clone()
                .unwrap_or_else(|| self.active.borrow().clone())),
        }
    }

    fn set_locale_for(&self, scope: LocaleScope, tag: &str) -> Result<(), CfgError> {
        match scope {
            LocaleScope::System => self.set_locale(tag),
            LocaleScope::User => {
                *self.user_active.borrow_mut() = Some(tag.to_owned());
                self.user_writes.borrow_mut().push(tag.to_owned());
                Ok(())
            }
        }
    }

    fn clear_user_locale(&self) -> Result<(), CfgError> {
        *self.user_active.borrow_mut() = None;
        self.user_clears.set(self.user_clears.get() + 1);
        Ok(())
    }

    fn locale_source(&self) -> Result<LocaleSource, CfgError> {
        Ok(if self.user_active.borrow().is_some() {
            LocaleSource::User
        } else {
            LocaleSource::System
        })
    }
}

/// Timezone-op recorder.
pub struct MockTimeZone {
    pub active: RefCell<String>,
    available: Vec<String>,
    pub writes: RefCell<Vec<String>>,
    pub ntp: RefCell<NtpStatus>,
    pub sync_calls: Cell<u32>,
    pub sync_error: RefCell<Option<CfgError>>,
    pub tzdata_version: Option<String>,
}

impl MockTimeZone {
    pub fn new(active: &str, available: &[&str]) -> Self {
        MockTimeZone {
            active: RefCell::new(active.to_owned()),
            available: available.iter().map(|s| String::from(*s)).collect(),
            writes: RefCell::new(Vec::new()),
            ntp: RefCell::new(NtpStatus {
                state: String::from("Synced"),
                server: None,
                last_sync: None,
                last_error: None,
            }),
            sync_calls: Cell::new(0),
            sync_error: RefCell::new(None),
            tzdata_version: None,
        }
    }
}

impl TimeZoneOps for MockTimeZone {
    fn current(&self) -> Result<TimeZoneStatus, CfgError> {
        let name = self.active.borrow().clone();
        Ok(TimeZoneStatus {
            name: name.clone(),
            offset_minutes: if name == "Europe/Madrid" { 60 } else { 0 },
            dst_active: false,
        })
    }

    fn available(&self) -> Result<Vec<String>, CfgError> {
        Ok(self.available.clone())
    }

    fn set_zone(&self, iana: &str) -> Result<(), CfgError> {
        *self.active.borrow_mut() = iana.to_owned();
        self.writes.borrow_mut().push(iana.to_owned());
        Ok(())
    }

    fn ntp_status(&self) -> Result<NtpStatus, CfgError> {
        Ok(self.ntp.borrow().clone())
    }

    fn sync_now(&self) -> Result<(), CfgError> {
        self.sync_calls.set(self.sync_calls.get() + 1);
        if let Some(err) = self.sync_error.borrow().clone() {
            return Err(err);
        }
        self.ntp.borrow_mut().state = String::from("Synced");
        Ok(())
    }

    fn tzdata_version(&self) -> Option<String> {
        self.tzdata_version.clone()
    }
}

/// Update-status double with scripted check result.
pub struct MockUpdate {
    pub status: RefCell<UpdateStatus>,
    pub check_calls: Cell<u32>,
    pub check_error: RefCell<Option<CfgError>>,
}

impl Default for MockUpdate {
    fn default() -> Self {
        MockUpdate {
            status: RefCell::new(UpdateStatus::default()),
            check_calls: Cell::new(0),
            check_error: RefCell::new(None),
        }
    }
}

impl UpdateOps for MockUpdate {
    fn status(&self) -> Result<UpdateStatus, CfgError> {
        Ok(self.status.borrow().clone())
    }

    fn check_now(&self) -> Result<(), CfgError> {
        self.check_calls.set(self.check_calls.get() + 1);
        if let Some(err) = self.check_error.borrow().clone() {
            return Err(err);
        }
        let mut s = self.status.borrow_mut();
        s.result = String::from("UpToDate");
        s.available = 0;
        s.last_check = Some(1_767_000_000);
        Ok(())
    }
}

/// In-memory [`CfgPlatform`] with sensible defaults.
pub struct MockPlatform {
    pub version: String,
    pub about_info: AboutInfo,
    pub mem: MemInfo,
    pub cpu: CpuInfo,
    pub drives: Vec<DriveInfo>,
    pub processes: u32,
    pub services: Vec<ServiceInfo>,
    pub uptime_ms: Option<u64>,
    pub keyboard: RefCell<String>,
    pub power: Option<MockPower>,
    pub locale: Option<MockLocale>,
    pub timezone: Option<MockTimeZone>,
    pub certs: Option<MockCerts>,
    pub updates: Option<MockUpdate>,
    /// When set, `version()` fails with this error (to exercise error paths).
    pub version_error: Option<CfgError>,
}

impl Default for MockPlatform {
    fn default() -> Self {
        MockPlatform {
            version: "NeoDOS v0.0.0".to_owned(),
            about_info: AboutInfo {
                neodos_version: "NeoDOS Kernel v0.0.0 (mock)".to_owned(),
                syscall_abi: 8,
                arch: "x86_64".to_owned(),
                neofs: "NE2 v2".to_owned(),
                libneodos_abi: 7,
                build_date: None,
                neocfg_version: "0.0.0-mock".to_owned(),
            },
            mem: MemInfo {
                total_kib: 1024 * 1024,
                used_kib: 256 * 1024,
                free_kib: 768 * 1024,
            },
            cpu: CpuInfo {
                vendor: "MockVendor".to_owned(),
                brand: "MockCPU".to_owned(),
                family: 6,
                model: 42,
                cores: 2,
            },
            drives: vec![DriveInfo {
                letter: b'C',
                fs_type: "NE2".to_owned(),
                label: "NeoDOS".to_owned(),
                total_kib: 256 * 1024,
            }],
            processes: 7,
            uptime_ms: Some(3_600_000),
            services: vec![ServiceInfo {
                name: "mock-svc".to_owned(),
                running: true,
            }],
            keyboard: RefCell::new("us".to_owned()),
            power: None,
            locale: None,
            timezone: None,
            certs: None,
            updates: None,
            version_error: None,
        }
    }
}

impl MockPlatform {
    pub fn with_power(plan: PowerPlan) -> Self {
        let mut p = Self::default();
        p.power = Some(MockPower::new(plan));
        p
    }

    pub fn with_locale(active: &str, available: &[&str]) -> Self {
        let mut p = Self::default();
        p.locale = Some(MockLocale::new(active, available));
        p
    }

    pub fn with_certs(certs: MockCerts) -> Self {
        let mut p = Self::default();
        p.certs = Some(certs);
        p
    }

    pub fn with_updates(updates: MockUpdate) -> Self {
        let mut p = Self::default();
        p.updates = Some(updates);
        p
    }
}

impl CfgPlatform for MockPlatform {
    fn version(&self) -> Result<VersionInfo, CfgError> {
        if let Some(err) = &self.version_error {
            return Err(err.clone());
        }
        Ok(VersionInfo {
            version: self.version.clone(),
        })
    }

    fn memory(&self) -> Result<MemInfo, CfgError> {
        Ok(self.mem.clone())
    }

    fn about(&self) -> Result<AboutInfo, CfgError> {
        Ok(self.about_info.clone())
    }

    fn cpu(&self) -> Result<CpuInfo, CfgError> {
        Ok(self.cpu.clone())
    }

    fn drives(&self) -> Result<Vec<DriveInfo>, CfgError> {
        Ok(self.drives.clone())
    }

    fn process_count(&self) -> Result<u32, CfgError> {
        Ok(self.processes)
    }

    fn services(&self) -> Result<Vec<ServiceInfo>, CfgError> {
        Ok(self.services.clone())
    }

    fn uptime_ms(&self) -> Result<u64, CfgError> {
        self.uptime_ms.ok_or(CfgError::ModuleUnavailable)
    }

    fn keyboard_layout(&self) -> Result<String, CfgError> {
        Ok(self.keyboard.borrow().clone())
    }

    fn set_keyboard_layout(&self, layout: &str) -> Result<(), CfgError> {
        *self.keyboard.borrow_mut() = layout.to_owned();
        Ok(())
    }

    fn power(&self) -> Option<&dyn PowerOps> {
        self.power.as_ref().map(|p| p as &dyn PowerOps)
    }

    fn locale(&self) -> Option<&dyn LocaleOps> {
        self.locale.as_ref().map(|l| l as &dyn LocaleOps)
    }

    fn timezone(&self) -> Option<&dyn TimeZoneOps> {
        self.timezone.as_ref().map(|t| t as &dyn TimeZoneOps)
    }

    fn certificates(&self) -> Option<&dyn CertOps> {
        self.certs.as_ref().map(|c| c as &dyn CertOps)
    }

    fn update(&self) -> Option<&dyn UpdateOps> {
        self.updates.as_ref().map(|u| u as &dyn UpdateOps)
    }
}

/// A [`CfgUi`] that plays back a scripted list of [`Intent`]s and records every
/// [`View`] it is given.
pub struct MockUi {
    script: Vec<Intent>,
    next: usize,
    pub views: Vec<View>,
}

impl MockUi {
    pub fn new(script: Vec<Intent>) -> Self {
        MockUi {
            script,
            next: 0,
            views: Vec::new(),
        }
    }

    /// Intent returned once the script is exhausted.
    pub const FALLBACK: Intent = Intent::Quit;

    pub fn recorded(&self) -> &[View] {
        &self.views
    }
}

impl CfgUi for MockUi {
    fn present(&mut self, view: &View) -> Intent {
        self.views.push(view.clone());
        let intent = self.script.get(self.next).cloned().unwrap_or(Self::FALLBACK);
        self.next += 1;
        intent
    }
}
