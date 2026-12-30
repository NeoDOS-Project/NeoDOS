//! Verification, upgrade, repair, bundle and doctor operations for the engine.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::bundle;
use crate::crypto::{crc32, sha256};
use crate::engine::{
    join_dest, Diagnostic, Engine, FileCheck, FileStatus, InstallOptions, InstallReport,
    PackageVerifyReport, UpgradeReport,
};
use crate::error::Error;
use crate::fsio::*;
use crate::meta::PackageKind;
use crate::nxp;
use crate::resolve::{resolve, ResolveRequest};
use crate::store::{HistoryRecord, PackageRecord};
use crate::transaction;
use crate::version::{Version, VersionReq};

/// One installed package with a newer repository candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingUpgrade {
    pub name: String,
    pub installed: Version,
    pub available: Version,
    pub release_counter: u64,
    pub kind: PackageKind,
}

/// Result of rolling back the last retained upgrade transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackReport {
    pub transaction: u64,
    pub files_restored: usize,
    pub packages_restored: usize,
}

fn pending_upgrades(
    available: &[crate::index::IndexEntry],
    records: &[PackageRecord],
) -> Vec<PendingUpgrade> {
    let mut out = Vec::new();
    for rec in records {
        let Some(entry) = available
            .iter()
            .filter(|e| e.name == rec.name)
            .max_by(|a, b| {
                a.version
                    .cmp(&b.version)
                    .then(a.release_counter.cmp(&b.release_counter))
            })
        else {
            continue;
        };
        let newer = entry.version > rec.version
            || (entry.version == rec.version && entry.release_counter > rec.release_counter);
        if newer {
            out.push(PendingUpgrade {
                name: rec.name.clone(),
                installed: rec.version.clone(),
                available: entry.version.clone(),
                release_counter: entry.release_counter,
                kind: entry.kind,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

impl<'a> Engine<'a> {
    /// Installed packages that have a newer candidate in cached indexes.
    /// Does not access the network and does not modify the system.
    pub fn check_upgrades(&mut self) -> Result<Vec<PendingUpgrade>, Error> {
        let available = self.available_entries()?;
        let records = self.store.list_packages()?;
        Ok(pending_upgrades(&available, &records))
    }

    pub fn upgrade_all(&mut self, opts: InstallOptions) -> Result<UpgradeReport, Error> {
        self.ensure_admin()?;
        let available = self.available_entries()?;
        let records = self.store.list_packages()?;
        let installed = self.installed_views()?;
        let mut requests = Vec::new();
        let mut expected: Vec<(String, Version)> = Vec::new();
        for pending in pending_upgrades(&available, &records) {
            let req = VersionReq::parse(&format!("={}", pending.available))
                .ok_or(Error::BadVersion)?;
            requests.push(ResolveRequest::new(&pending.name, req));
            expected.push((pending.name, pending.installed));
        }
        if requests.is_empty() {
            return Ok(UpgradeReport::default());
        }
        let plan = resolve(&requests, &installed, &available)?;
        if plan.install.is_empty() {
            return Ok(UpgradeReport::default());
        }
        let mut packages = Vec::new();
        for entry in &plan.install {
            packages.push(self.fetch_verified_entry(entry)?);
        }
        let report = self.apply_packages(&packages, &plan.remove, &opts, "upgrade")?;
        let mut upgraded = Vec::new();
        for (name, old_version) in expected {
            if let Some((_, new_version)) = report.packages.iter().find(|(n, _)| *n == name) {
                upgraded.push((name, old_version, new_version.clone()));
            }
        }
        Ok(UpgradeReport {
            upgraded,
            transaction: report.transaction,
            files_written: report.files_written,
            files_removed: report.files_removed,
        })
    }

    /// Restore files and package records from the most recent upgrade backup.
    pub fn rollback_last_upgrade(&mut self) -> Result<RollbackReport, Error> {
        self.ensure_admin()?;
        let history = self.store.list_history(1000)?;
        for rec in history {
            if rec.action != "upgrade" || rec.status != "completed" || rec.backup_path.is_empty() {
                continue;
            }
            let committed = format!("{}\\committed", rec.backup_path);
            let records = format!("{}\\records.bin", rec.backup_path);
            if !self.fs.exists(&committed) || !self.fs.exists(&records) {
                continue;
            }
            let (files_restored, packages_restored) =
                transaction::rollback_committed(self.store, self.fs, &rec.backup_path)?;
            return Ok(RollbackReport {
                transaction: rec.id,
                files_restored,
                packages_restored,
            });
        }
        Err(Error::InvalidState)
    }

    pub fn verify_package(&mut self, name: &str) -> Result<PackageVerifyReport, Error> {
        let rec = self.find_installed(name)?.ok_or(Error::NotInstalled)?;
        let mut checks = Vec::new();
        let mut ok = true;
        for f in &rec.files {
            let dest = join_dest(&rec.install_path, &f.path);
            let status = match self.fs.read(&dest) {
                Ok(data) => {
                    if crc32(&data) == f.crc32 && sha256(&data) == f.sha256 {
                        FileStatus::Ok
                    } else {
                        ok = false;
                        FileStatus::Modified
                    }
                }
                Err(_) => {
                    ok = false;
                    FileStatus::Missing
                }
            };
            checks.push(FileCheck {
                path: f.path.clone(),
                status,
            });
        }
        Ok(PackageVerifyReport {
            name: rec.name,
            version: rec.version,
            files: checks,
            ok,
        })
    }

    pub fn verify_all(&mut self) -> Result<Vec<PackageVerifyReport>, Error> {
        let records = self.store.list_packages()?;
        let mut out = Vec::new();
        for rec in records {
            out.push(self.verify_package(&rec.name)?);
        }
        Ok(out)
    }

    pub fn list_packages(&self) -> Result<Vec<PackageRecord>, Error> {
        self.store.list_packages()
    }

    pub fn get_history(&self, limit: usize) -> Result<Vec<HistoryRecord>, Error> {
        self.store.list_history(limit)
    }

    pub fn recover(&mut self) -> Result<usize, Error> {
        transaction::recover_pending(self.store, self.fs)
    }

    pub fn clean_cache(&mut self) -> Result<usize, Error> {
        self.ensure_admin()?;
        let mut removed = 0usize;
        for dir in [CACHE_DIR] {
            if let Ok(entries) = self.fs.list_dir(dir) {
                for name in entries {
                    let path = format!("{dir}\\{name}");
                    if self.fs.remove_file(&path).is_ok() {
                        removed += 1;
                    } else if self.fs.remove_dir_all(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }

    pub fn doctor(&mut self) -> Result<Vec<Diagnostic>, Error> {
        let mut diags = Vec::new();
        if let Ok(entries) = self.fs.list_dir(RECOVERY_DIR) {
            for name in entries {
                let path = format!("{}\\{}", RECOVERY_DIR, name);
                if self.fs.exists(&path) {
                    diags.push(Diagnostic {
                        code: "recovery-pending",
                        severity: 2,
                        message: format!("pending transaction recovery: {path}"),
                    });
                }
            }
        }
        match self.verify_all() {
            Ok(reports) => {
                for report in reports {
                    for f in &report.files {
                        if f.status != FileStatus::Ok {
                            let state = if f.status == FileStatus::Missing {
                                "missing"
                            } else {
                                "modified"
                            };
                            diags.push(Diagnostic {
                                code: "file-integrity",
                                severity: 2,
                                message: format!(
                                    "{}/{}: {} ({})",
                                    report.name, f.path, state, report.version
                                ),
                            });
                        }
                    }
                }
            }
            Err(e) => diags.push(Diagnostic {
                code: "database",
                severity: 2,
                message: format!("cannot enumerate packages: {}", e.as_str()),
            }),
        }
        match self.store.list_repos() {
            Ok(repos) => {
                for repo in repos {
                    if repo.enabled && self.store.get_repo_index(&repo.name)?.is_none() {
                        diags.push(Diagnostic {
                            code: "repo-not-synced",
                            severity: 1,
                            message: format!("repository '{}' has no cached index", repo.name),
                        });
                    }
                }
            }
            Err(_) => diags.push(Diagnostic {
                code: "database",
                severity: 2,
                message: "cannot enumerate repositories".to_string(),
            }),
        }
        if let Ok(true) = self.allow_unsigned() {
            diags.push(Diagnostic {
                code: "policy-unsigned",
                severity: 1,
                message: "unsigned packages are allowed (developer policy)".to_string(),
            });
        }
        Ok(diags)
    }

    /// Install a signed `trust.bundle` package (payload: NDTB roots.der).
    pub fn install_trust_bundle(
        &mut self,
        data: &[u8],
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        self.ensure_admin()?;
        let insp = self.inspect(data)?;
        if insp.meta.kind != PackageKind::TrustBundle {
            return Err(Error::BadKind);
        }
        if !insp.signed {
            return Err(Error::UnsignedPackage);
        }
        let meta = insp.meta.clone();
        let old = self.store.get_package(&meta.name)?;
        let replaced = self.check_policy(&meta, old.as_ref(), &opts)?;
        let parsed = nxp::parse(data)?;
        let file = parsed
            .files()
            .find(|f| f.path == "roots.der")
            .ok_or(Error::MissingField)?;
        if !file.data.starts_with(b"NDTB") {
            return Err(Error::BadFormat);
        }
        let previous = self.fs.read(TRUST_BUNDLE).unwrap_or_default();
        let recovery = format!(
            concat!("C:\\System\\Recovery\\trust-{}.bak"),
            meta.release_counter
        );
        let _ = self.fs.write(&recovery, &previous);
        if let Err(e) = self.fs.apply_trust_bundle(file.data, meta.release_counter) {
            let _ = self.fs.write(TRUST_BUNDLE, &previous);
            return Err(e);
        }
        let rec = self.package_record(&meta, &insp, "C:\\NeoDOS\\System\\config", &parsed);
        if let Err(e) = self.store.put_package(&rec) {
            let _ = self.fs.write(TRUST_BUNDLE, &previous);
            return Err(e);
        }
        let _ = self.store.flush();
        let mut removed = replaced;
        removed.retain(|n| n != &meta.name);
        Ok(InstallReport {
            packages: vec![(meta.name, meta.version)],
            removed,
            files_written: 1,
            files_removed: 0,
            transaction: self.fs.next_tx_id(),
        })
    }

    /// Install an `.nxb` bundle (ordered embedded `.nxp` artifacts).
    pub fn install_bundle(
        &mut self,
        data: &[u8],
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        self.ensure_admin()?;
        let bundle = bundle::parse(data)?;
        let trust = self.trust_store()?;
        bundle.verify_signature(&trust)?;
        if let Some(min) = &bundle.meta().min_os {
            if &self.os_version < min {
                return Err(Error::Incompatible);
            }
        }
        let mut all_packages = Vec::new();
        let mut all_removed = Vec::new();
        let mut report = InstallReport::default();
        for artifact in bundle.artifacts() {
            let insp = self.inspect(artifact.data)?;
            let old = self.store.get_package(&insp.meta.name)?;
            let replaced = self.check_policy(&insp.meta, old.as_ref(), &opts)?;
            all_removed.extend(replaced);
            all_packages.push(artifact.data.to_vec());
        }
        let sub = self.apply_packages(&all_packages, &all_removed, &opts, "install");
        if let Ok(r) = &sub {
            report.packages = r.packages.clone();
            report.removed = r.removed.clone();
            report.files_written = r.files_written;
            report.files_removed = r.files_removed;
            report.transaction = r.transaction;
        }
        sub
    }
}
