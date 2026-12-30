//! Registry-backed package store (APT-style userland state, no kernel changes).
//!
//! Layout under `\Registry\Machine\Software\NeoDOS\Security\Packages`:
//! * `Packages\<ns>\<name>\...` — installed package records + `Files\...`
//! * `Repositories\<repo>\...` — repo config + chunked `IndexChunk*` values
//! * `.Keyring\<id>\Key`, `Revoked\<id>` — Ed25519 trust store
//! * `.Config\<name>` — policy settings (`AllowUnsigned`, `HistoryNext`)
//! * `.History\<id>\...` — append-only transaction history

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use libneodos::registry::RegistryKey;
use libneodos::syscall::{REG_BINARY, REG_DWORD, REG_SZ};

use crate::crypto::{hex_decode, hex_encode, key_id, sha256};
use crate::error::Error;
use crate::meta::{DepEntry, PackageKind};
use crate::store::{
    FileRecord, HistoryRecord, PackageRecord, PackageStore, RepoRecord, REGISTRY_ROOT,
};
use crate::version::{Version, VersionReq};

const INDEX_CHUNK: usize = 24 * 1024;
const HISTORY_NEXT: &str = "HistoryNext";
const CONFIG_PATH: &str = ".Config";

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn open_opt(path: &str) -> Option<RegistryKey> {
    RegistryKey::open(path).ok()
}

fn has_value(key: &RegistryKey, name: &str) -> bool {
    let mut buf = [0u8; 128];
    let mut idx = 0u32;
    while let Some(len) = key.enum_value(idx, &mut buf) {
        if len == name.len() && buf[..len].eq_ignore_ascii_case(name.as_bytes()) {
            return true;
        }
        idx += 1;
    }
    false
}

fn read_bytes(key: &RegistryKey, name: &str) -> Option<Vec<u8>> {
    let mut probe = [0u8; 8];
    let first = key.query_value_info(name, &mut probe)?;
    if first.data_len > 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; 8 + first.data_len];
    let info = key.query_value_info(name, &mut buf)?;
    if !info.complete || info.data_len != first.data_len {
        return None;
    }
    Some(buf[8..8 + info.data_len].to_vec())
}

fn read_str(key: &RegistryKey, name: &str) -> Option<String> {
    if !has_value(key, name) {
        return None;
    }
    let bytes = read_bytes(key, name)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end])
        .ok()
        .map(|s| s.to_string())
}

fn read_dword(key: &RegistryKey, name: &str) -> Option<u32> {
    key.query_dword(name)
}

fn read_u64(key: &RegistryKey, name: &str) -> Option<u64> {
    let bytes = read_bytes(key, name)?;
    if bytes.len() != 8 {
        return None;
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes);
    Some(u64::from_le_bytes(b))
}

fn write_u64(key: &RegistryKey, name: &str, value: u64) -> Result<(), Error> {
    key.set_binary(name, &value.to_le_bytes())
        .map_err(|_| Error::Io)
}

fn write_str(key: &RegistryKey, name: &str, value: &str) -> Result<(), Error> {
    key.set_string(name, value.as_bytes())
        .map_err(|_| Error::Io)
}

fn enum_keys(key: &RegistryKey) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    let mut idx = 0u32;
    while let Some(len) = key.enum_key(idx, &mut buf) {
        if let Ok(name) = core::str::from_utf8(&buf[..len]) {
            out.push(name.to_string());
        }
        idx += 1;
    }
    out
}

fn package_path(name: &str) -> String {
    if let Some((ns, n)) = name.split_once('/') {
        format!(
            "{}\\Packages\\{}\\{}",
            REGISTRY_ROOT,
            sanitize(ns),
            sanitize(n)
        )
    } else {
        format!("{}\\Packages\\{}", REGISTRY_ROOT, sanitize(name))
    }
}

fn repo_path(name: &str) -> String {
    format!("{}\\Repositories\\{}", REGISTRY_ROOT, sanitize(name))
}

fn keyring_path(id: u32) -> String {
    format!("{}\\.Keyring\\{:08x}", REGISTRY_ROOT, id)
}

fn revoked_path(id: u32) -> String {
    format!("{}\\Revoked\\{:08x}", REGISTRY_ROOT, id)
}

fn history_path(id: u64) -> String {
    format!("{}\\.History\\{}", REGISTRY_ROOT, id)
}

fn config_path() -> String {
    format!("{}\\{}", REGISTRY_ROOT, CONFIG_PATH)
}

/// Package store persisted in the Registry (Software hive).
pub struct RegistryStore;

impl RegistryStore {
    pub fn new() -> Self {
        RegistryStore
    }

    fn delete_subtree(path: &str) {
        if let Some((parent, leaf)) = path.rsplit_once('\\') {
            if let Some(key) = open_opt(parent) {
                let _ = key.delete_key(leaf);
            }
        }
    }
}

impl Default for RegistryStore {
    fn default() -> Self {
        Self::new()
    }
}

fn read_dep(key: &RegistryKey) -> Option<DepEntry> {
    let name = read_str(key, "Name")?;
    let req_text = read_str(key, "Req").unwrap_or_else(|| "*".to_string());
    let req = VersionReq::parse(&req_text)?;
    let optional = read_dword(key, "Optional").unwrap_or(0) != 0;
    Some(DepEntry {
        name,
        req,
        optional,
    })
}

fn write_dep_list(base_path: &str, subkey: &str, items: &[DepEntry]) -> Result<(), Error> {
    let path = format!("{}\\{}", base_path, subkey);
    RegistryStore::delete_subtree(&path);
    let dir = RegistryKey::create_tree(&path).map_err(|_| Error::Io)?;
    let _ = dir;
    for (i, dep) in items.iter().enumerate() {
        let child = RegistryKey::create_tree(&format!("{}\\{}", path, i)).map_err(|_| Error::Io)?;
        write_str(&child, "Name", &dep.name)?;
        write_str(&child, "Req", &dep.req.to_string())?;
        child
            .set_dword("Optional", if dep.optional { 1 } else { 0 })
            .map_err(|_| Error::Io)?;
    }
    Ok(())
}

fn read_dep_list(base_path: &str, subkey: &str) -> Vec<DepEntry> {
    let path = format!("{}\\{}", base_path, subkey);
    let Some(dir) = open_opt(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in enum_keys(&dir) {
        if let Some(child) = open_opt(&format!("{}\\{}", path, name)) {
            if let Some(dep) = read_dep(&child) {
                out.push(dep);
            }
        }
    }
    out
}

fn write_provides(base_path: &str, items: &[String]) -> Result<(), Error> {
    let path = format!("{}\\Provides", base_path);
    RegistryStore::delete_subtree(&path);
    let _ = RegistryKey::create_tree(&path).map_err(|_| Error::Io)?;
    for (i, p) in items.iter().enumerate() {
        let child = RegistryKey::create_tree(&format!("{}\\{}", path, i)).map_err(|_| Error::Io)?;
        write_str(&child, "Name", p)?;
    }
    Ok(())
}

fn read_provides(base_path: &str) -> Vec<String> {
    let path = format!("{}\\Provides", base_path);
    let Some(dir) = open_opt(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in enum_keys(&dir) {
        if let Some(child) = open_opt(&format!("{}\\{}", path, name)) {
            if let Some(p) = read_str(&child, "Name") {
                out.push(p);
            }
        }
    }
    out
}

fn write_package(record: &PackageRecord) -> Result<(), Error> {
    let path = package_path(&record.name);
    let key = RegistryKey::create_tree(&path).map_err(|_| Error::Io)?;
    write_str(&key, "Name", &record.name)?;
    write_str(&key, "Version", &record.version.to_string())?;
    write_str(&key, "Kind", record.kind.as_str())?;
    write_str(&key, "Description", &record.description)?;
    write_str(&key, "Author", &record.author)?;
    write_str(&key, "License", &record.license)?;
    write_str(&key, "Arch", &record.arch)?;
    write_str(&key, "InstallPath", &record.install_path)?;
    key.set_dword("State", record.state as u32)
        .map_err(|_| Error::Io)?;
    key.set_dword("SignatureKeyID", record.signature_key_id)
        .map_err(|_| Error::Io)?;
    write_u64(&key, "ReleaseCounter", record.release_counter)?;
    write_u64(&key, "InstalledAt", record.installed_at)?;
    key.set_dword("Core", if record.core { 1 } else { 0 })
        .map_err(|_| Error::Io)?;
    key.set_dword("Boot", if record.boot { 1 } else { 0 })
        .map_err(|_| Error::Io)?;

    // Files subtree: one nested key per path component + 40-byte File value.
    let files_path = format!("{}\\Files", path);
    RegistryStore::delete_subtree(&files_path);
    let _files_root = RegistryKey::create_tree(&files_path).map_err(|_| Error::Io)?;
    for file in &record.files {
        let mut p = files_path.clone();
        for part in file.path.split('/') {
            p.push('\\');
            p.push_str(&sanitize(part));
        }
        let fk = RegistryKey::create_tree(&p).map_err(|_| Error::Io)?;
        let mut blob = [0u8; 40];
        blob[..4].copy_from_slice(&file.crc32.to_le_bytes());
        blob[4..36].copy_from_slice(&file.sha256);
        blob[36..40].copy_from_slice(&file.flags.to_le_bytes());
        fk.set_binary("File", &blob).map_err(|_| Error::Io)?;
    }

    let deps: Vec<DepEntry> = record
        .deps
        .iter()
        .map(|(name, req)| DepEntry {
            name: name.clone(),
            req: VersionReq::parse(req).unwrap_or_else(VersionReq::any),
            optional: false,
        })
        .collect();
    write_dep_list(&path, "Dependencies", &deps)?;
    write_dep_list(&path, "Conflicts", &record.conflicts)?;
    write_provides(&path, &record.provides)?;
    Ok(())
}

fn parse_version(text: Option<String>) -> Option<Version> {
    Version::parse(&text?)
}

fn read_package(key: &RegistryKey, _fallback_path: &str) -> Option<PackageRecord> {
    let name = read_str(key, "Name")?;
    let version = parse_version(read_str(key, "Version"))?;
    let kind = read_str(key, "Kind")
        .and_then(|k| PackageKind::parse(&k))
        .unwrap_or_else(|| PackageKind::from_legacy_name(&name));
    let mut files = Vec::new();
    let files_path = format!("{}\\Files", _fallback_path);
    collect_files(&files_path, "", &mut files);
    let base = _fallback_path.to_string();
    let deps = read_dep_list(&base, "Dependencies")
        .into_iter()
        .map(|d| (d.name, d.req.to_string()))
        .collect();
    let conflicts = read_dep_list(&base, "Conflicts");
    let provides = read_provides(&base);
    Some(PackageRecord {
        name,
        version,
        kind,
        description: read_str(key, "Description").unwrap_or_default(),
        author: read_str(key, "Author").unwrap_or_default(),
        license: read_str(key, "License").unwrap_or_default(),
        arch: read_str(key, "Arch").unwrap_or_else(|| "x86_64".to_string()),
        install_path: read_str(key, "InstallPath").unwrap_or_default(),
        state: read_dword(key, "State").unwrap_or(3) as u8,
        signature_key_id: read_dword(key, "SignatureKeyID").unwrap_or(0),
        release_counter: read_u64(key, "ReleaseCounter").unwrap_or(0),
        installed_at: read_u64(key, "InstalledAt").unwrap_or(0),
        core: read_dword(key, "Core").unwrap_or(0) != 0,
        boot: read_dword(key, "Boot").unwrap_or(0) != 0,
        files,
        deps,
        conflicts,
        provides,
    })
}

fn collect_files(path: &str, rel: &str, out: &mut Vec<FileRecord>) {
    let Some(dir) = open_opt(path) else { return };
    if let Some(blob) = read_bytes(&dir, "File") {
        if blob.len() == 40 && !rel.is_empty() {
            let crc32 = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
            let mut sha = [0u8; 32];
            sha.copy_from_slice(&blob[4..36]);
            let flags = u32::from_le_bytes([blob[36], blob[37], blob[38], blob[39]]);
            out.push(FileRecord {
                path: rel.to_string(),
                crc32,
                sha256: sha,
                flags,
            });
            return;
        }
    }
    for name in enum_keys(&dir) {
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", rel, name)
        };
        collect_files(&format!("{}\\{}", path, name), &child_rel, out);
    }
}

impl PackageStore for RegistryStore {
    fn list_packages(&self) -> Result<Vec<PackageRecord>, Error> {
        let packages_path = format!("{}\\Packages", REGISTRY_ROOT);
        let Some(dir) = open_opt(&packages_path) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for child in enum_keys(&dir) {
            let child_path = format!("{}\\{}", packages_path, child);
            let Some(key) = open_opt(&child_path) else {
                continue;
            };
            if has_value(&key, "Name") {
                if let Some(rec) = read_package(&key, &child_path) {
                    out.push(rec);
                }
            } else {
                for sub in enum_keys(&key) {
                    let path = format!("{}\\{}", child_path, sub);
                    if let Some(pk) = open_opt(&path) {
                        if let Some(rec) = read_package(&pk, &path) {
                            out.push(rec);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn get_package(&self, name: &str) -> Result<Option<PackageRecord>, Error> {
        let path = package_path(name);
        let Some(key) = open_opt(&path) else {
            return Ok(None);
        };
        Ok(read_package(&key, &path))
    }

    fn put_package(&mut self, record: &PackageRecord) -> Result<(), Error> {
        write_package(record)
    }

    fn delete_package(&mut self, name: &str) -> Result<(), Error> {
        let path = package_path(name);
        if open_opt(&path).is_none() {
            return Err(Error::NotInstalled);
        }
        RegistryStore::delete_subtree(&path);
        Ok(())
    }

    fn list_repos(&self) -> Result<Vec<RepoRecord>, Error> {
        let repos_path = format!("{}\\Repositories", REGISTRY_ROOT);
        let Some(dir) = open_opt(&repos_path) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for name in enum_keys(&dir) {
            if let Some(rec) = self.get_repo(&name)? {
                out.push(rec);
            }
        }
        Ok(out)
    }

    fn get_repo(&self, name: &str) -> Result<Option<RepoRecord>, Error> {
        let path = repo_path(name);
        let Some(key) = open_opt(&path) else {
            return Ok(None);
        };
        let Some(url) = read_str(&key, "URL") else {
            return Ok(None);
        };
        let fingerprint = read_bytes(&key, "Fingerprint").and_then(|b| {
            if b.len() == 32 {
                let mut out = [0u8; 32];
                out.copy_from_slice(&b);
                Some(out)
            } else {
                None
            }
        });
        Ok(Some(RepoRecord {
            name: name.to_string(),
            url,
            priority: read_dword(&key, "Priority").unwrap_or(100),
            enabled: read_dword(&key, "Enabled").unwrap_or(1) != 0,
            fingerprint,
            last_sync: read_u64(&key, "LastSync").unwrap_or(0),
            index_crc: read_dword(&key, "IndexCRC").unwrap_or(0),
            index_timestamp: read_u64(&key, "IndexTimestamp").unwrap_or(0),
        }))
    }

    fn put_repo(&mut self, record: &RepoRecord) -> Result<(), Error> {
        let key = RegistryKey::create_tree(&repo_path(&record.name)).map_err(|_| Error::Io)?;
        write_str(&key, "URL", &record.url)?;
        key.set_dword("Priority", record.priority)
            .map_err(|_| Error::Io)?;
        key.set_dword("Enabled", if record.enabled { 1 } else { 0 })
            .map_err(|_| Error::Io)?;
        if let Some(fp) = &record.fingerprint {
            key.set_binary("Fingerprint", fp).map_err(|_| Error::Io)?;
        } else if has_value(&key, "Fingerprint") {
            let _ = key.delete_value("Fingerprint");
        }
        write_u64(&key, "LastSync", record.last_sync)?;
        key.set_dword("IndexCRC", record.index_crc)
            .map_err(|_| Error::Io)?;
        write_u64(&key, "IndexTimestamp", record.index_timestamp)?;
        Ok(())
    }

    fn delete_repo(&mut self, name: &str) -> Result<(), Error> {
        let path = repo_path(name);
        if open_opt(&path).is_none() {
            return Err(Error::RepoNotFound);
        }
        RegistryStore::delete_subtree(&path);
        Ok(())
    }

    fn get_repo_index(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        let path = repo_path(name);
        let Some(key) = open_opt(&path) else {
            return Ok(None);
        };
        let Some(len) = read_dword(&key, "IndexLen") else {
            return Ok(None);
        };
        let len = len as usize;
        if len > 4 * 1024 * 1024 {
            return Err(Error::TooLarge);
        }
        let mut out = Vec::with_capacity(len);
        let mut chunk = 0u32;
        while out.len() < len {
            let name = format!("IndexChunk{}", chunk);
            let Some(part) = read_bytes(&key, &name) else {
                return Err(Error::RepoIndexInvalid);
            };
            out.extend_from_slice(&part);
            chunk += 1;
            if chunk > 200 {
                return Err(Error::RepoIndexInvalid);
            }
        }
        out.truncate(len);
        Ok(Some(out))
    }

    fn put_repo_index(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        if data.len() > 4 * 1024 * 1024 {
            return Err(Error::TooLarge);
        }
        let key = RegistryKey::create_tree(&repo_path(name)).map_err(|_| Error::Io)?;
        // Delete old chunk values before writing new ones.
        let mut buf = [0u8; 128];
        let mut old = Vec::new();
        let mut idx = 0u32;
        while let Some(len) = key.enum_value(idx, &mut buf) {
            if let Ok(n) = core::str::from_utf8(&buf[..len]) {
                if n.starts_with("IndexChunk") {
                    old.push(n.to_string());
                }
            }
            idx += 1;
        }
        for n in old {
            let _ = key.delete_value(&n);
        }
        key.set_dword("IndexLen", data.len() as u32)
            .map_err(|_| Error::Io)?;
        for (i, chunk) in data.chunks(INDEX_CHUNK).enumerate() {
            key.set_binary(&format!("IndexChunk{}", i), chunk)
                .map_err(|_| Error::Io)?;
        }
        Ok(())
    }

    fn list_keys(&self) -> Result<Vec<(u32, [u8; 32])>, Error> {
        let path = format!("{}\\.Keyring", REGISTRY_ROOT);
        let Some(dir) = open_opt(&path) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for name in enum_keys(&dir) {
            let Some(key) = open_opt(&format!("{}\\{}", path, name)) else {
                continue;
            };
            let Some(bytes) = read_bytes(&key, "Key") else {
                continue;
            };
            if bytes.len() != 32 {
                continue;
            }
            let mut pk = [0u8; 32];
            pk.copy_from_slice(&bytes);
            out.push((key_id(&pk), pk));
        }
        Ok(out)
    }

    fn put_key(&mut self, public_key: [u8; 32]) -> Result<u32, Error> {
        let id = key_id(&public_key);
        let key = RegistryKey::create_tree(&keyring_path(id)).map_err(|_| Error::Io)?;
        key.set_binary("Key", &public_key).map_err(|_| Error::Io)?;
        Ok(id)
    }

    fn delete_key(&mut self, key_id: u32) -> Result<(), Error> {
        let path = keyring_path(key_id);
        if open_opt(&path).is_none() {
            return Err(Error::UntrustedKey);
        }
        RegistryStore::delete_subtree(&path);
        Ok(())
    }

    fn list_revoked(&self) -> Result<Vec<u32>, Error> {
        let path = format!("{}\\Revoked", REGISTRY_ROOT);
        let Some(dir) = open_opt(&path) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for name in enum_keys(&dir) {
            if let Some(bytes) = hex_decode(&name) {
                if bytes.len() == 4 {
                    out.push(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
                }
            }
        }
        Ok(out)
    }

    fn revoke_key(&mut self, key_id: u32) -> Result<(), Error> {
        let path = revoked_path(key_id);
        let _ = RegistryKey::create_tree(&path).map_err(|_| Error::Io)?;
        Ok(())
    }

    fn unrevoke_key(&mut self, key_id: u32) -> Result<(), Error> {
        RegistryStore::delete_subtree(&revoked_path(key_id));
        Ok(())
    }

    fn get_config(&self, name: &str) -> Result<Option<String>, Error> {
        let Some(key) = open_opt(&config_path()) else {
            return Ok(None);
        };
        if !has_value(&key, name) {
            return Ok(None);
        }
        // Image-seeded policy values are REG_DWORD (gen-hiv); runtime writes
        // use REG_SZ. Accept both.
        if let Some(v) = key.query_dword(name) {
            return Ok(Some(if v != 0 {
                "1".to_string()
            } else {
                "0".to_string()
            }));
        }
        Ok(read_str(&key, name))
    }

    fn set_config(&mut self, name: &str, value: &str) -> Result<(), Error> {
        let key = RegistryKey::create_tree(&config_path()).map_err(|_| Error::Io)?;
        write_str(&key, name, value)
    }

    fn list_history(&self, limit: usize) -> Result<Vec<HistoryRecord>, Error> {
        let path = format!("{}\\.History", REGISTRY_ROOT);
        let Some(dir) = open_opt(&path) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for name in enum_keys(&dir) {
            let Ok(id) = name.parse::<u64>() else {
                continue;
            };
            let Some(key) = open_opt(&format!("{}\\{}", path, name)) else {
                continue;
            };
            let Some(action) = read_str(&key, "Action") else {
                continue;
            };
            out.push(HistoryRecord {
                id,
                action,
                name: read_str(&key, "Name").unwrap_or_default(),
                version: read_str(&key, "Version").unwrap_or_default(),
                status: read_str(&key, "Status").unwrap_or_default(),
                timestamp: read_u64(&key, "Timestamp").unwrap_or(0),
                backup_path: read_str(&key, "BackupPath").unwrap_or_default(),
            });
        }
        out.sort_by(|a, b| b.id.cmp(&a.id));
        out.truncate(limit);
        Ok(out)
    }

    fn add_history(&mut self, record: &HistoryRecord) -> Result<u64, Error> {
        let cfg = RegistryKey::create_tree(&config_path()).map_err(|_| Error::Io)?;
        let next = read_dword(&cfg, HISTORY_NEXT).unwrap_or(0) as u64 + 1;
        cfg.set_dword(HISTORY_NEXT, next as u32)
            .map_err(|_| Error::Io)?;
        let key = RegistryKey::create_tree(&history_path(next)).map_err(|_| Error::Io)?;
        write_str(&key, "Action", &record.action)?;
        write_str(&key, "Name", &record.name)?;
        write_str(&key, "Version", &record.version)?;
        write_str(&key, "Status", "pending")?;
        write_u64(&key, "Timestamp", record.timestamp)?;
        write_str(&key, "BackupPath", &record.backup_path)?;
        Ok(next)
    }

    fn update_history_status(&mut self, id: u64, status: &str) -> Result<(), Error> {
        let key = RegistryKey::open(&history_path(id)).map_err(|_| Error::InvalidState)?;
        write_str(&key, "Status", status)
    }

    fn flush(&mut self) -> Result<(), Error> {
        if let Some(root) = open_opt(REGISTRY_ROOT) {
            root.flush().map_err(|_| Error::Io)?;
        }
        Ok(())
    }
}

// Retain hex helpers used by diagnostics/tests.
#[allow(dead_code)]
pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256(data))
}

#[allow(dead_code)]
const _: u32 = REG_SZ;
#[allow(dead_code)]
const _: u32 = REG_DWORD;
#[allow(dead_code)]
const _: u32 = REG_BINARY;
