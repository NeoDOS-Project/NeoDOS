//! Package database model, backend trait and in-memory reference store.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::crypto::SHA256_LEN;
use crate::error::Error;
use crate::meta::PackageKind;
use crate::version::Version;

/// Registry root for the package database. Lives under the existing protected
/// `NeoDOS\Security` subtree, so no kernel changes are required.
pub const REGISTRY_ROOT: &str = "\\Registry\\Machine\\Software\\NeoDOS\\Security\\Packages";
pub const DEFAULT_PRIORITY: u32 = 100;

/// One file owned by an installed package (relative path inside its root).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRecord {
    pub path: String,
    pub crc32: u32,
    pub sha256: [u8; SHA256_LEN],
    pub flags: u32,
}

/// Installed package record (Registry `\Registry\Machine\Packages\<ns>\<name>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageRecord {
    pub name: String,
    pub version: Version,
    pub kind: PackageKind,
    pub description: String,
    pub author: String,
    pub license: String,
    pub arch: String,
    pub install_path: String,
    /// 0 downloaded, 1 verified, 2 installed, 3 current, 4 upgrading, 5 failed
    pub state: u8,
    pub signature_key_id: u32,
    pub release_counter: u64,
    pub installed_at: u64,
    pub core: bool,
    pub boot: bool,
    pub files: Vec<FileRecord>,
    pub deps: Vec<(String, String)>,
    pub conflicts: Vec<crate::meta::DepEntry>,
    pub provides: Vec<String>,
}

/// Configured repository (`\Registry\Machine\Packages\.Repositories\<name>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoRecord {
    pub name: String,
    pub url: String,
    pub priority: u32,
    pub enabled: bool,
    pub fingerprint: Option<[u8; 32]>,
    pub last_sync: u64,
    pub index_crc: u32,
    pub index_timestamp: u64,
}

/// Append-only transaction history (`\.History\<id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRecord {
    pub id: u64,
    pub action: String,
    pub name: String,
    pub version: String,
    pub status: String,
    pub timestamp: u64,
    pub backup_path: String,
}

/// Persistence backend for packages, repositories, keys, config and history.
pub trait PackageStore {
    fn list_packages(&self) -> Result<Vec<PackageRecord>, Error>;
    fn get_package(&self, name: &str) -> Result<Option<PackageRecord>, Error>;
    fn put_package(&mut self, record: &PackageRecord) -> Result<(), Error>;
    fn delete_package(&mut self, name: &str) -> Result<(), Error>;

    fn list_repos(&self) -> Result<Vec<RepoRecord>, Error>;
    fn get_repo(&self, name: &str) -> Result<Option<RepoRecord>, Error>;
    fn put_repo(&mut self, record: &RepoRecord) -> Result<(), Error>;
    fn delete_repo(&mut self, name: &str) -> Result<(), Error>;

    fn list_keys(&self) -> Result<Vec<(u32, [u8; 32])>, Error>;
    fn put_key(&mut self, public_key: [u8; 32]) -> Result<u32, Error>;
    fn delete_key(&mut self, key_id: u32) -> Result<(), Error>;
    fn list_revoked(&self) -> Result<Vec<u32>, Error>;
    fn revoke_key(&mut self, key_id: u32) -> Result<(), Error>;
    fn unrevoke_key(&mut self, key_id: u32) -> Result<(), Error>;

    fn get_repo_index(&self, name: &str) -> Result<Option<Vec<u8>>, Error>;
    fn put_repo_index(&mut self, name: &str, data: &[u8]) -> Result<(), Error>;

    fn get_config(&self, name: &str) -> Result<Option<String>, Error>;
    fn set_config(&mut self, name: &str, value: &str) -> Result<(), Error>;

    fn list_history(&self, limit: usize) -> Result<Vec<HistoryRecord>, Error>;
    fn add_history(&mut self, record: &HistoryRecord) -> Result<u64, Error>;
    fn update_history_status(&mut self, id: u64, status: &str) -> Result<(), Error>;

    /// Persist pending changes (kernel `cm_flush_key` on the guest).
    fn flush(&mut self) -> Result<(), Error>;
}

/// In-memory store used by host tests and as a reference implementation.
#[derive(Clone, Debug, Default)]
pub struct MemoryStore {
    pub packages: Vec<PackageRecord>,
    pub repos: Vec<RepoRecord>,
    pub keys: Vec<(u32, [u8; 32])>,
    pub revoked: Vec<u32>,
    pub repo_indexes: Vec<(String, Vec<u8>)>,
    pub config: Vec<(String, String)>,
    pub history: Vec<HistoryRecord>,
    pub next_history: u64,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PackageStore for MemoryStore {
    fn list_packages(&self) -> Result<Vec<PackageRecord>, Error> {
        Ok(self.packages.clone())
    }

    fn get_package(&self, name: &str) -> Result<Option<PackageRecord>, Error> {
        Ok(self.packages.iter().find(|p| p.name == name).cloned())
    }

    fn put_package(&mut self, record: &PackageRecord) -> Result<(), Error> {
        if let Some(slot) = self.packages.iter_mut().find(|p| p.name == record.name) {
            *slot = record.clone();
        } else {
            self.packages.push(record.clone());
        }
        Ok(())
    }

    fn delete_package(&mut self, name: &str) -> Result<(), Error> {
        self.packages.retain(|p| p.name != name);
        Ok(())
    }

    fn list_repos(&self) -> Result<Vec<RepoRecord>, Error> {
        Ok(self.repos.clone())
    }

    fn get_repo(&self, name: &str) -> Result<Option<RepoRecord>, Error> {
        Ok(self.repos.iter().find(|r| r.name == name).cloned())
    }

    fn put_repo(&mut self, record: &RepoRecord) -> Result<(), Error> {
        if let Some(slot) = self.repos.iter_mut().find(|r| r.name == record.name) {
            *slot = record.clone();
        } else {
            self.repos.push(record.clone());
        }
        Ok(())
    }

    fn delete_repo(&mut self, name: &str) -> Result<(), Error> {
        self.repos.retain(|r| r.name != name);
        self.repo_indexes.retain(|(n, _)| n != name);
        Ok(())
    }

    fn get_repo_index(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self
            .repo_indexes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, d)| d.clone()))
    }

    fn put_repo_index(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        if let Some((_, slot)) = self.repo_indexes.iter_mut().find(|(n, _)| n == name) {
            *slot = data.to_vec();
        } else {
            self.repo_indexes.push((name.to_string(), data.to_vec()));
        }
        Ok(())
    }

    fn list_keys(&self) -> Result<Vec<(u32, [u8; 32])>, Error> {
        Ok(self.keys.clone())
    }

    fn put_key(&mut self, public_key: [u8; 32]) -> Result<u32, Error> {
        let id = crate::crypto::key_id(&public_key);
        if let Some(slot) = self.keys.iter_mut().find(|(kid, _)| *kid == id) {
            slot.1 = public_key;
        } else {
            self.keys.push((id, public_key));
        }
        Ok(id)
    }

    fn delete_key(&mut self, key_id: u32) -> Result<(), Error> {
        let before = self.keys.len();
        self.keys.retain(|(id, _)| *id != key_id);
        if self.keys.len() == before {
            return Err(Error::UntrustedKey);
        }
        Ok(())
    }

    fn list_revoked(&self) -> Result<Vec<u32>, Error> {
        Ok(self.revoked.clone())
    }

    fn revoke_key(&mut self, key_id: u32) -> Result<(), Error> {
        if !self.revoked.contains(&key_id) {
            self.revoked.push(key_id);
        }
        Ok(())
    }

    fn unrevoke_key(&mut self, key_id: u32) -> Result<(), Error> {
        self.revoked.retain(|id| *id != key_id);
        Ok(())
    }

    fn get_config(&self, name: &str) -> Result<Option<String>, Error> {
        Ok(self
            .config
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone()))
    }

    fn set_config(&mut self, name: &str, value: &str) -> Result<(), Error> {
        if let Some((_, v)) = self.config.iter_mut().find(|(k, _)| k == name) {
            *v = value.to_string();
        } else {
            self.config.push((name.to_string(), value.to_string()));
        }
        Ok(())
    }

    fn list_history(&self, limit: usize) -> Result<Vec<HistoryRecord>, Error> {
        let mut out: Vec<HistoryRecord> = self.history.clone();
        out.sort_by(|a, b| b.id.cmp(&a.id));
        out.truncate(limit);
        Ok(out)
    }

    fn add_history(&mut self, record: &HistoryRecord) -> Result<u64, Error> {
        self.next_history += 1;
        let mut r = record.clone();
        r.id = self.next_history;
        self.history.push(r);
        Ok(self.next_history)
    }

    fn update_history_status(&mut self, id: u64, status: &str) -> Result<(), Error> {
        if let Some(rec) = self.history.iter_mut().find(|h| h.id == id) {
            rec.status = status.to_string();
            return Ok(());
        }
        Err(Error::InvalidState)
    }

    fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
