//! Package engine: verification, install/remove/repair, history and doctor.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::{crc32, sha256};
use crate::error::Error;
use crate::fsio::*;
use crate::index::IndexEntry;
use crate::meta::{PackageKind, PackageMeta};
use crate::nxp::{self, Nxp};
use crate::resolve::{resolve, InstalledPkg, ResolveRequest};
use crate::store::{FileRecord, PackageRecord, PackageStore};
use crate::transaction::{self, TxFile, TxRequest};
use crate::trust::TrustStore;
use crate::version::{Version, VersionReq};

pub const CONFIG_ALLOW_UNSIGNED: &str = "AllowUnsigned";

/// Installation options.
#[derive(Clone, Copy, Debug, Default)]
pub struct InstallOptions {
    pub allow_reinstall: bool,
    pub allow_downgrade: bool,
}

/// Inspection result for one `.nxp` buffer.
#[derive(Clone, Debug)]
pub struct PackageInspection {
    pub meta: PackageMeta,
    pub signed: bool,
    pub key_id: Option<u32>,
    pub file_count: usize,
    pub total_size: u64,
    pub sha256: [u8; 32],
}

/// Result of an install/upgrade transaction.
#[derive(Clone, Debug, Default)]
pub struct InstallReport {
    pub packages: Vec<(String, Version)>,
    pub removed: Vec<String>,
    pub files_written: usize,
    pub files_removed: usize,
    pub transaction: u64,
}

/// Result of a remove transaction.
#[derive(Clone, Debug)]
pub struct RemoveReport {
    pub name: String,
    pub version: Version,
    pub files_removed: usize,
    pub transaction: u64,
}

/// File verification state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Ok,
    Missing,
    Modified,
}

#[derive(Clone, Debug)]
pub struct FileCheck {
    pub path: String,
    pub status: FileStatus,
}

#[derive(Clone, Debug)]
pub struct PackageVerifyReport {
    pub name: String,
    pub version: Version,
    pub files: Vec<FileCheck>,
    pub ok: bool,
}

/// Diagnostic entry for `neoget /DOCTOR`.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: u8, // 0 info, 1 warning, 2 error
    pub message: String,
}

/// Result of an upgrade pass.
#[derive(Clone, Debug, Default)]
pub struct UpgradeReport {
    pub upgraded: Vec<(String, Version, Version)>,
    pub transaction: u64,
    pub files_written: usize,
    pub files_removed: usize,
}

/// Core package engine over an injectable store, filesystem and downloader.
pub struct Engine<'a> {
    pub store: &'a mut dyn PackageStore,
    pub fs: &'a mut dyn FileSystem,
    pub dl: &'a mut dyn Downloader,
    pub os_version: Version,
}

pub fn join_dest(base: &str, rel: &str) -> String {
    let rel = rel.replace('/', "\\");
    let base = base.trim_end_matches(['\\', '/']);
    format!("{base}\\{rel}")
}

pub fn cache_path_for(name: &str, version: &Version) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{}\\{}-{}.nxp", CACHE_DIR, safe, version)
}

pub fn cache_package_path(meta: &PackageMeta) -> String {
    cache_path_for(&meta.name, &meta.version)
}

impl<'a> Engine<'a> {
    pub fn new(
        store: &'a mut dyn PackageStore,
        fs: &'a mut dyn FileSystem,
        dl: &'a mut dyn Downloader,
        os_version: Version,
    ) -> Self {
        Engine {
            store,
            fs,
            dl,
            os_version,
        }
    }

    pub fn trust_store(&self) -> Result<TrustStore, Error> {
        let mut trust = TrustStore::new();
        for (_, key) in self.store.list_keys()? {
            trust.add_key(key);
        }
        for id in self.store.list_revoked()? {
            trust.revoke(id);
        }
        trust.allow_unsigned = self.allow_unsigned()?;
        Ok(trust)
    }

    pub fn allow_unsigned(&self) -> Result<bool, Error> {
        Ok(match self.store.get_config(CONFIG_ALLOW_UNSIGNED)? {
            Some(v) => v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"),
            None => false,
        })
    }

    pub fn set_allow_unsigned(&mut self, allow: bool) -> Result<(), Error> {
        if !self.fs.is_admin() {
            return Err(Error::NotAdmin);
        }
        self.store
            .set_config(CONFIG_ALLOW_UNSIGNED, if allow { "1" } else { "0" })?;
        self.store.flush()
    }

    pub(crate) fn ensure_admin(&mut self) -> Result<(), Error> {
        if self.fs.is_admin() {
            Ok(())
        } else {
            Err(Error::NotAdmin)
        }
    }

    fn check_compat(&self, meta: &PackageMeta) -> Result<(), Error> {
        if !meta.arch.is_empty()
            && !meta.arch.eq_ignore_ascii_case("x86_64")
            && !meta.arch.eq_ignore_ascii_case("any")
        {
            return Err(Error::Incompatible);
        }
        if let Some(min) = &meta.min_os {
            if &self.os_version < min {
                return Err(Error::Incompatible);
            }
        }
        Ok(())
    }

    /// Parse, verify integrity/signature and compatibility of a package.
    pub fn inspect(&mut self, data: &[u8]) -> Result<PackageInspection, Error> {
        let nxp = nxp::parse(data)?;
        let meta = nxp.meta()?;
        let trust = self.trust_store()?;
        let key_id = nxp.verify_trusted(&trust)?;
        self.check_compat(&meta)?;
        let mut total = 0u64;
        let mut count = 0usize;
        for f in nxp.files() {
            total = total.saturating_add(f.data.len() as u64);
            count += 1;
        }
        Ok(PackageInspection {
            meta,
            signed: nxp.is_signed(),
            key_id,
            file_count: count,
            total_size: total,
            sha256: sha256(data),
        })
    }

    pub fn dest_base(&self, meta: &PackageMeta) -> Result<String, Error> {
        match meta.kind {
            PackageKind::App => Ok(format!("{}\\{}", PROGRAMS_ROOT, meta.short_name())),
            PackageKind::Locale => Ok(GLOBALIZATION_DIR.to_string()),
            PackageKind::Library => Ok(LIBRARIES_DIR.to_string()),
            PackageKind::Data => Ok(format!("{}\\{}", PROGRAM_DATA, meta.short_name())),
            PackageKind::TrustBundle => Ok("C:\\NeoDOS\\System\\config".to_string()),
            PackageKind::Base => Err(Error::Unsupported),
        }
    }

    pub(crate) fn check_policy(
        &mut self,
        meta: &PackageMeta,
        old: Option<&PackageRecord>,
        opts: &InstallOptions,
    ) -> Result<Vec<String>, Error> {
        if let Some(old) = old {
            if meta.version == old.version && !opts.allow_reinstall {
                if meta.release_counter <= old.release_counter {
                    return Err(Error::AlreadyInstalled);
                }
            }
            if meta.version < old.version && !opts.allow_downgrade {
                return Err(Error::RollbackRejected);
            }
            if meta.release_counter < old.release_counter {
                return Err(Error::RollbackRejected);
            }
            if meta.version > old.version
                && old.release_counter > 0
                && meta.release_counter <= old.release_counter
            {
                return Err(Error::RollbackRejected);
            }
        }
        let installed = self.store.list_packages()?;
        let mut replaced: Vec<String> = Vec::new();
        for rec in &installed {
            if rec.name == meta.name {
                continue;
            }
            let matches =
                |target: &str| rec.name == target || rec.provides.iter().any(|p| p == target);
            for conflict in &meta.conflicts {
                if matches(&conflict.name) && conflict.req.matches(&rec.version) {
                    return Err(Error::Conflict);
                }
            }
            for repl in &meta.replaces {
                if matches(&repl.name)
                    && repl.req.matches(&rec.version)
                    && !replaced.contains(&rec.name)
                {
                    replaced.push(rec.name.clone());
                }
            }
        }
        Ok(replaced)
    }

    pub fn installed_views(&self) -> Result<Vec<InstalledPkg>, Error> {
        Ok(self
            .store
            .list_packages()?
            .into_iter()
            .map(|p| InstalledPkg {
                name: p.name,
                version: p.version,
                provides: p.provides,
                conflicts: p.conflicts,
            })
            .collect())
    }

    /// Install a local `.nxp` (resolving dependencies from cached repo
    /// indexes when needed).
    pub fn install_local(
        &mut self,
        data: &[u8],
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        self.install_local_owned(data.to_vec(), opts)
    }

    /// Like `install_local`, but takes ownership of the package bytes to avoid
    /// duplicating multi-megabyte packages in the 12 MiB guest heap.
    pub fn install_local_owned(
        &mut self,
        data: Vec<u8>,
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        self.ensure_admin()?;
        let insp = self.inspect(&data)?;
        let meta = insp.meta.clone();
        let old = self.store.get_package(&meta.name)?;
        let mut replaced = self.check_policy(&meta, old.as_ref(), &opts)?;

        if meta.deps.is_empty() && meta.replaces.is_empty() {
            return self.apply_packages(&[data], &replaced, &opts, "install");
        }

        // Dependency resolution over cached repository indexes plus this local
        // package.
        let mut available = self.available_entries()?;
        let mut local_entry = self.entry_from_meta(&meta, &data)?;
        local_entry.repo = "__local".to_string();
        // Ensure the local candidate is considered first for equal versions.
        available.insert(0, local_entry);
        let installed = self.installed_views()?;
        let req = VersionReq::parse(&format!("={}", meta.version)).ok_or(Error::BadVersion)?;
        let plan = resolve(
            &[ResolveRequest::new(&meta.name, req)],
            &installed,
            &available,
        )?;
        for name in &plan.remove {
            if !replaced.contains(name) {
                replaced.push(name.clone());
            }
        }
        let mut packages = Vec::new();
        let mut local = Some(data);
        for entry in &plan.install {
            if entry.name == meta.name && entry.version == meta.version {
                if let Some(data) = local.take() {
                    packages.push(data);
                } else {
                    packages.push(self.fetch_verified_entry(entry)?);
                }
            } else {
                packages.push(self.fetch_verified_entry(entry)?);
            }
        }
        if packages.is_empty() {
            if let Some(data) = local.take() {
                packages.push(data);
            }
        }
        self.apply_packages(&packages, &replaced, &opts, "install")
    }

    /// Install by repository package name (`neoget /INSTALL <name>`).
    pub fn install_from_repo(
        &mut self,
        name: &str,
        req: &VersionReq,
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        self.ensure_admin()?;
        let available = self.available_entries()?;
        let installed = self.installed_views()?;
        let plan = resolve(
            &[ResolveRequest::new(name, req.clone())],
            &installed,
            &available,
        )?;
        if plan.install.is_empty() {
            return Err(Error::AlreadyInstalled);
        }
        let mut packages = Vec::new();
        for entry in &plan.install {
            packages.push(self.fetch_verified_entry(entry)?);
        }
        self.apply_packages(&packages, &plan.remove, &opts, "install")
    }

    /// Install from a local path or URL, or a repository name.
    pub fn install_target(
        &mut self,
        target: &str,
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        let max = nxp::MAX_TOTAL_SIZE + nxp::MAX_MANIFEST + 1024 * 1024;
        if target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("file://")
        {
            let data = self.dl.fetch(target, max)?;
            if target.ends_with(".nxb") {
                return self.install_bundle(&data, opts);
            }
            return self.install_local_owned(data, opts);
        }
        if target.ends_with(".nxp")
            || target.ends_with(".nxb")
            || target.contains('\\')
            || target.contains(':')
        {
            let data = self.fs.read(target)?;
            if target.ends_with(".nxb") {
                return self.install_bundle(&data, opts);
            }
            return self.install_local_owned(data, opts);
        }
        let req = VersionReq::any();
        self.install_from_repo(target, &req, opts)
    }

    /// Install a package from the local cache (`/INSTALL <name> /OFFLINE`).
    pub fn install_offline(
        &mut self,
        name: &str,
        opts: InstallOptions,
    ) -> Result<InstallReport, Error> {
        let entries = self.fs.list_dir(CACHE_DIR).unwrap_or_default();
        let mut best: Option<(Version, Vec<u8>)> = None;
        for entry in entries {
            if !entry.to_ascii_lowercase().ends_with(".nxp") {
                continue;
            }
            let path = format!("{}\\{}", CACHE_DIR, entry);
            let Ok(data) = self.fs.read(&path) else {
                continue;
            };
            let Ok(parsed) = nxp::parse(&data) else {
                continue;
            };
            let Ok(meta) = parsed.meta() else {
                continue;
            };
            let short = meta.short_name();
            if meta.name.eq_ignore_ascii_case(name) || short.eq_ignore_ascii_case(name) {
                let take = best.as_ref().map_or(true, |(v, _)| meta.version > *v);
                if take {
                    best = Some((meta.version.clone(), data));
                }
            }
        }
        let (_, data) = best.ok_or(Error::PackageNotFound)?;
        self.install_local(&data, opts)
    }

    /// Inspect a local `.nxp` path or URL without installing it.
    pub fn inspect_target(&mut self, target: &str) -> Result<PackageInspection, Error> {
        let max = nxp::MAX_TOTAL_SIZE + nxp::MAX_MANIFEST + 1024 * 1024;
        let data = if target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("file://")
        {
            self.dl.fetch(target, max)?
        } else {
            self.fs.read(target)?
        };
        self.inspect(&data)
    }

    /// Fetch an index entry's artifact and verify its hashes and metadata.
    pub fn fetch_verified_entry(&mut self, entry: &IndexEntry) -> Result<Vec<u8>, Error> {
        if entry.repo.is_empty() {
            return Err(Error::RepoNotFound);
        }
        let repo = self
            .store
            .get_repo(&entry.repo)?
            .ok_or(Error::RepoNotFound)?;
        let url = entry.artifact_url(&repo.url);
        let max = nxp::MAX_TOTAL_SIZE + nxp::MAX_MANIFEST + 1024 * 1024;
        let data = self.dl.fetch(&url, max)?;
        if data.len() as u32 != entry.size {
            return Err(Error::TooLarge);
        }
        if crc32(&data) != entry.crc32 {
            return Err(Error::BadCrc);
        }
        if sha256(&data) != entry.sha256 {
            return Err(Error::BadHash);
        }
        let insp = self.inspect(&data)?;
        if insp.meta.name != entry.name || insp.meta.version != entry.version {
            return Err(Error::RepoIndexInvalid);
        }
        Ok(data)
    }

    fn entry_from_meta(&self, meta: &PackageMeta, data: &[u8]) -> Result<IndexEntry, Error> {
        Ok(IndexEntry {
            name: meta.name.clone(),
            version: meta.version.clone(),
            kind: meta.kind,
            path: String::new(),
            size: data.len() as u32,
            crc32: crc32(data),
            sha256: sha256(data),
            release_counter: meta.release_counter,
            min_os: meta.min_os.clone(),
            arch: meta.arch.clone(),
            deps: meta.deps.clone(),
            conflicts: meta.conflicts.clone(),
            replaces: meta.replaces.clone(),
            provides: meta.provides.clone(),
            repo: String::new(),
        })
    }

    pub(crate) fn package_record(
        &mut self,
        meta: &PackageMeta,
        insp: &PackageInspection,
        base: &str,
        nxp: &Nxp<'_>,
    ) -> PackageRecord {
        let mut files = Vec::new();
        for file in nxp.files() {
            files.push(FileRecord {
                path: file.path.to_string(),
                crc32: file.crc32,
                sha256: sha256(file.data),
                flags: file.flags,
            });
        }
        PackageRecord {
            name: meta.name.clone(),
            version: meta.version.clone(),
            kind: meta.kind,
            description: meta.description.clone(),
            author: meta.author.clone(),
            license: meta.license.clone(),
            arch: meta.arch.clone(),
            install_path: base.to_string(),
            state: 3,
            signature_key_id: insp.key_id.unwrap_or(0),
            release_counter: meta.release_counter,
            installed_at: self.fs.now_unix(),
            core: meta.core,
            boot: meta.boot,
            files,
            deps: meta
                .deps
                .iter()
                .map(|d| (d.name.clone(), d.req.to_string()))
                .collect(),
            conflicts: meta.conflicts.clone(),
            provides: meta.provides.clone(),
        }
    }

    pub(crate) fn apply_packages(
        &mut self,
        packages: &[Vec<u8>],
        extra_removed: &[String],
        opts: &InstallOptions,
        action: &str,
    ) -> Result<InstallReport, Error> {
        self.ensure_admin()?;
        let mut tx_files: Vec<TxFile> = Vec::new();
        let mut dest_set: Vec<String> = Vec::new();
        let mut record_puts: Vec<PackageRecord> = Vec::new();
        let mut record_deletes: Vec<String> = Vec::new();
        let mut cache_targets: Vec<(String, usize)> = Vec::new();
        let mut new_names: Vec<String> = Vec::new();
        let mut removed_names: Vec<String> = extra_removed.to_vec();
        let mut report_pkgs: Vec<(String, Version)> = Vec::new();
        let mut versions: Vec<String> = Vec::new();

        for (pkg_idx, data) in packages.iter().enumerate() {
            let insp = self.inspect(data)?;
            let meta = insp.meta.clone();
            if new_names.contains(&meta.name) {
                return Err(Error::SameNameConflict);
            }
            let old = self.store.get_package(&meta.name)?;
            let replaced = self.check_policy(&meta, old.as_ref(), opts)?;
            for name in replaced {
                if !removed_names.contains(&name) {
                    removed_names.push(name);
                }
            }
            if meta.kind == PackageKind::TrustBundle {
                // Handled by install_trust_bundle (needs a privileged apply).
                return Err(Error::Unsupported);
            }
            let parsed = nxp::parse(data)?;
            let base = self.dest_base(&meta)?;
            let mut new_dests: Vec<String> = Vec::new();
            for file in parsed.files() {
                let dest = join_dest(&base, file.path);
                if dest_set.iter().any(|d| d.eq_ignore_ascii_case(&dest)) {
                    return Err(Error::CaseCollision);
                }
                dest_set.push(dest.clone());
                new_dests.push(dest.clone());
                tx_files.push(TxFile {
                    dest,
                    new_data: Some(file.data.to_vec()),
                });
            }
            if let Some(old) = self.store.get_package(&meta.name)? {
                for oldf in &old.files {
                    let old_dest = join_dest(&old.install_path, &oldf.path);
                    if !new_dests.iter().any(|d| d.eq_ignore_ascii_case(&old_dest))
                        && !dest_set.iter().any(|d| d.eq_ignore_ascii_case(&old_dest))
                    {
                        dest_set.push(old_dest.clone());
                        tx_files.push(TxFile {
                            dest: old_dest,
                            new_data: None,
                        });
                    }
                }
            }
            let rec = self.package_record(&meta, &insp, &base, &parsed);
            record_puts.push(rec);
            new_names.push(meta.name.clone());
            report_pkgs.push((meta.name.clone(), meta.version.clone()));
            versions.push(meta.version.to_string());
            let cache = cache_package_path(&meta);
            if !self.fs.exists(&cache) {
                cache_targets.push((cache, pkg_idx));
            }
        }

        // Remove packages replaced by the new ones (and resolver removals).
        for name in removed_names {
            if new_names.contains(&name) || record_deletes.contains(&name) {
                continue;
            }
            if let Some(old) = self.store.get_package(&name)? {
                for oldf in &old.files {
                    let old_dest = join_dest(&old.install_path, &oldf.path);
                    if !dest_set.iter().any(|d| d.eq_ignore_ascii_case(&old_dest)) {
                        dest_set.push(old_dest.clone());
                        tx_files.push(TxFile {
                            dest: old_dest,
                            new_data: None,
                        });
                    }
                }
                record_deletes.push(name);
            }
        }

        let req = TxRequest {
            files: tx_files,
            record_puts,
            record_deletes: record_deletes.clone(),
            cache_writes: Vec::new(),
            action: action.to_string(),
            name: new_names.join(","),
            version: versions.join(","),
            retain_backup: action == "upgrade",
        };
        let outcome = transaction::apply(self.store, self.fs, &req)?;
        // Populate the package cache from the original buffers (no clone).
        for (cache, pkg_idx) in cache_targets {
            if !self.fs.exists(&cache) {
                if let Some(parent) = cache.rsplit_once('\\').map(|(p, _)| p) {
                    let _ = self.fs.mkdir_all(parent);
                }
                let _ = self.fs.write(&cache, &packages[pkg_idx]);
                let _ = self.fs.sync_file(&cache);
            }
        }
        Ok(InstallReport {
            packages: report_pkgs,
            removed: record_deletes,
            files_written: outcome.written,
            files_removed: outcome.removed,
            transaction: outcome.transaction,
        })
    }

    pub fn find_installed(&self, name: &str) -> Result<Option<PackageRecord>, Error> {
        if let Some(rec) = self.store.get_package(name)? {
            return Ok(Some(rec));
        }
        let short = |full: &str| -> String {
            let base = full.rsplit('/').next().unwrap_or(full);
            base.strip_prefix("app.")
                .or_else(|| base.strip_prefix("locale."))
                .or_else(|| base.strip_prefix("lib."))
                .or_else(|| base.strip_prefix("data."))
                .unwrap_or(base)
                .to_string()
        };
        for rec in self.store.list_packages()? {
            if rec.name.eq_ignore_ascii_case(name) || short(&rec.name).eq_ignore_ascii_case(name) {
                return Ok(Some(rec));
            }
        }
        Ok(None)
    }

    pub fn remove_package(&mut self, name: &str, force: bool) -> Result<RemoveReport, Error> {
        self.ensure_admin()?;
        let rec = self.find_installed(name)?.ok_or(Error::NotInstalled)?;
        if rec.core && !force {
            return Err(Error::ReadOnly);
        }
        let mut tx_files = Vec::new();
        for f in &rec.files {
            tx_files.push(TxFile {
                dest: join_dest(&rec.install_path, &f.path),
                new_data: None,
            });
        }
        let req = TxRequest {
            files: tx_files,
            record_puts: Vec::new(),
            record_deletes: vec![rec.name.clone()],
            cache_writes: Vec::new(),
            action: "remove".to_string(),
            name: rec.name.clone(),
            version: rec.version.to_string(),
            retain_backup: false,
        };
        let outcome = transaction::apply(self.store, self.fs, &req)?;
        Ok(RemoveReport {
            name: rec.name,
            version: rec.version,
            files_removed: outcome.removed,
            transaction: outcome.transaction,
        })
    }

    pub fn repair(&mut self, name: &str) -> Result<InstallReport, Error> {
        self.ensure_admin()?;
        let rec = self.find_installed(name)?.ok_or(Error::NotInstalled)?;
        let cache_path = cache_path_for(&rec.name, &rec.version);
        let data = self.fs.read(&cache_path)?;
        let insp = self.inspect(&data)?;
        if insp.meta.name != rec.name || insp.meta.version != rec.version {
            return Err(Error::InvalidState);
        }
        let opts = InstallOptions {
            allow_reinstall: true,
            allow_downgrade: true,
        };
        self.apply_packages(&[data], &[], &opts, "repair")
    }
}
