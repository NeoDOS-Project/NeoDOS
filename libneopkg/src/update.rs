//! NeoDOS Update status persisted alongside package state.
//!
//! The status is written by `neoupdate` under
//! `\Registry\Machine\Software\NeoDOS\Security\Packages\.Config` using the
//! `PackageStore` config API, and read by NeoCfg for read-only visibility.

use alloc::string::{String, ToString};

use crate::error::Error;
use crate::store::PackageStore;

pub const UPDATE_LAST_CHECK: &str = "UpdateLastCheck";
pub const UPDATE_RESULT: &str = "UpdateResult";
pub const UPDATE_AVAILABLE: &str = "UpdateAvailable";
pub const UPDATE_LAST_TRANSACTION: &str = "UpdateLastTransaction";
pub const UPDATE_LAST_UPGRADED: &str = "UpdateLastUpgraded";
pub const UPDATE_REBOOT_REQUIRED: &str = "UpdateRebootRequired";
pub const UPDATE_DETAILS: &str = "UpdateDetails";
pub const UPDATE_INSTALLED: &str = "UpdateInstalled";
pub const UPDATE_REPOSITORIES: &str = "UpdateRepositories";

/// Last update operation outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateResult {
    UpToDate,
    UpdatesAvailable,
    Updated,
    RolledBack,
    Failed,
}

impl UpdateResult {
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateResult::UpToDate => "UpToDate",
            UpdateResult::UpdatesAvailable => "UpdatesAvailable",
            UpdateResult::Updated => "Updated",
            UpdateResult::RolledBack => "RolledBack",
            UpdateResult::Failed => "Failed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "UpToDate" => Some(UpdateResult::UpToDate),
            "UpdatesAvailable" => Some(UpdateResult::UpdatesAvailable),
            "Updated" => Some(UpdateResult::Updated),
            "RolledBack" => Some(UpdateResult::RolledBack),
            "Failed" => Some(UpdateResult::Failed),
            _ => None,
        }
    }
}

/// Persisted summary of the last NeoDOS Update check/install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateStatus {
    pub last_check: u64,
    pub result: Option<UpdateResult>,
    pub available: u32,
    pub last_transaction: u64,
    pub last_upgraded: u32,
    pub reboot_required: bool,
    pub details: String,
    pub installed_packages: u32,
    pub repositories: u32,
}

fn parse_u64(text: Option<String>) -> u64 {
    text.as_deref()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn parse_u32(text: Option<String>) -> u32 {
    parse_u64(text).min(u32::MAX as u64) as u32
}

fn parse_bool(text: Option<String>) -> bool {
    matches!(
        text.as_deref().map(str::trim),
        Some("1") | Some("true") | Some("TRUE") | Some("yes")
    )
}

impl UpdateStatus {
    /// Load the persisted status (defaults when no update has run yet).
    pub fn load(store: &dyn PackageStore) -> Result<Self, Error> {
        Ok(UpdateStatus {
            last_check: parse_u64(store.get_config(UPDATE_LAST_CHECK)?),
            result: store
                .get_config(UPDATE_RESULT)?
                .as_deref()
                .and_then(UpdateResult::parse),
            available: parse_u32(store.get_config(UPDATE_AVAILABLE)?),
            last_transaction: parse_u64(store.get_config(UPDATE_LAST_TRANSACTION)?),
            last_upgraded: parse_u32(store.get_config(UPDATE_LAST_UPGRADED)?),
            reboot_required: parse_bool(store.get_config(UPDATE_REBOOT_REQUIRED)?),
            details: store.get_config(UPDATE_DETAILS)?.unwrap_or_default(),
            installed_packages: parse_u32(store.get_config(UPDATE_INSTALLED)?),
            repositories: parse_u32(store.get_config(UPDATE_REPOSITORIES)?),
        })
    }

    /// Persist the status and flush the package store.
    pub fn save(&self, store: &mut dyn PackageStore) -> Result<(), Error> {
        store.set_config(UPDATE_LAST_CHECK, &self.last_check.to_string())?;
        store.set_config(
            UPDATE_RESULT,
            self.result.map(UpdateResult::as_str).unwrap_or(""),
        )?;
        store.set_config(UPDATE_AVAILABLE, &self.available.to_string())?;
        store.set_config(
            UPDATE_LAST_TRANSACTION,
            &self.last_transaction.to_string(),
        )?;
        store.set_config(UPDATE_LAST_UPGRADED, &self.last_upgraded.to_string())?;
        store.set_config(
            UPDATE_REBOOT_REQUIRED,
            if self.reboot_required { "1" } else { "0" },
        )?;
        store.set_config(UPDATE_DETAILS, &self.details)?;
        store.set_config(UPDATE_INSTALLED, &self.installed_packages.to_string())?;
        store.set_config(UPDATE_REPOSITORIES, &self.repositories.to_string())?;
        store.flush()
    }
}
