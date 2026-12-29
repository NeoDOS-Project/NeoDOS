//! Repository management, index sync and trust-store operations.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::crypto::{crc32, decode_key_hex, key_id, sha256};
use crate::engine::Engine;
use crate::error::Error;
use crate::index::{self, IndexEntry, RepositoryIndex};
use crate::store::{RepoRecord, DEFAULT_PRIORITY};
use crate::version::VersionReq;

fn valid_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

impl<'a> Engine<'a> {
    fn ensure_admin_repo(&mut self) -> Result<(), Error> {
        if self.fs.is_admin() {
            Ok(())
        } else {
            Err(Error::NotAdmin)
        }
    }

    pub fn list_repos(&self) -> Result<Vec<RepoRecord>, Error> {
        let mut repos = self.store.list_repos()?;
        repos.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.name.cmp(&b.name)));
        Ok(repos)
    }

    /// Add or replace a repository configuration.
    pub fn add_repo(
        &mut self,
        name: &str,
        url: &str,
        fingerprint_hex: Option<&str>,
        priority: Option<u32>,
    ) -> Result<RepoRecord, Error> {
        self.ensure_admin_repo()?;
        let name = name.trim();
        let url = url.trim().trim_end_matches('/').to_string();
        if !valid_repo_name(name) {
            return Err(Error::BadManifest);
        }
        if url.is_empty() || url.len() > 256 || !url.is_ascii() {
            return Err(Error::BadManifest);
        }
        let allowed_scheme =
            url.starts_with("https://") || url.starts_with("http://") || url.starts_with("file://");
        if !allowed_scheme {
            return Err(Error::Unsupported);
        }
        let fingerprint = match fingerprint_hex {
            Some(text) => {
                let key = decode_key_hex(text.trim()).ok_or(Error::BadManifest)?;
                self.store.put_key(key)?;
                Some(key)
            }
            None => None,
        };
        let record = RepoRecord {
            name: name.to_string(),
            url,
            priority: priority.unwrap_or(DEFAULT_PRIORITY),
            enabled: true,
            fingerprint,
            last_sync: 0,
            index_crc: 0,
            index_timestamp: 0,
        };
        self.store.put_repo(&record)?;
        self.store.flush()?;
        Ok(record)
    }

    pub fn remove_repo(&mut self, name: &str) -> Result<(), Error> {
        self.ensure_admin_repo()?;
        if self.store.get_repo(name)?.is_none() {
            return Err(Error::RepoNotFound);
        }
        self.store.delete_repo(name)?;
        self.store.flush()
    }

    pub fn set_repo_priority(&mut self, name: &str, priority: u32) -> Result<(), Error> {
        self.ensure_admin_repo()?;
        let mut repo = self.store.get_repo(name)?.ok_or(Error::RepoNotFound)?;
        repo.priority = priority;
        self.store.put_repo(&repo)?;
        self.store.flush()
    }

    pub fn load_repo_index(&self, name: &str) -> Result<Option<RepositoryIndex>, Error> {
        let Some(raw) = self.store.get_repo_index(name)? else {
            return Ok(None);
        };
        let mut parsed = index::parse(&raw).map_err(|_| Error::RepoIndexInvalid)?;
        for entry in &mut parsed.entries {
            entry.repo = name.to_string();
        }
        Ok(Some(parsed))
    }

    /// Sync one repository index into the Registry.
    pub fn sync_repo(&mut self, name: &str) -> Result<usize, Error> {
        self.ensure_admin_repo()?;
        let mut repo = self.store.get_repo(name)?.ok_or(Error::RepoNotFound)?;
        let index_url = format!("{}/index.nxi", repo.url.trim_end_matches('/'));
        let raw = self.dl.fetch(&index_url, index::MAX_INDEX_BYTES)?;
        let parsed = index::parse(&raw).map_err(|_| Error::RepoIndexInvalid)?;
        let trust = self.trust_store()?;
        let verified_key = parsed.verify_signature(&raw, &trust)?;
        if let Some(pk) = repo.fingerprint {
            let pinned = key_id(&pk);
            match verified_key {
                Some(kid) if kid == pinned => {}
                Some(_) => return Err(Error::BadSignature),
                None => return Err(Error::UnsignedPackage),
            }
        }
        let count = parsed.entries.len();
        self.store.put_repo_index(name, &raw)?;
        repo.last_sync = self.fs.now_unix();
        repo.index_crc = crc32(&raw);
        repo.index_timestamp = parsed.timestamp;
        self.store.put_repo(&repo)?;
        self.store.flush()?;
        Ok(count)
    }

    /// Sync every enabled repository; returns `(name, entry_count)`.
    pub fn update_all(&mut self) -> Result<Vec<(String, usize)>, Error> {
        let repos: Vec<RepoRecord> = self
            .store
            .list_repos()?
            .into_iter()
            .filter(|r| r.enabled)
            .collect();
        let mut out = Vec::new();
        for repo in repos {
            let count = self.sync_repo(&repo.name)?;
            out.push((repo.name, count));
        }
        Ok(out)
    }

    /// All package entries from cached Registry indexes.
    pub fn available_entries(&mut self) -> Result<Vec<IndexEntry>, Error> {
        let repos = self.list_repos()?;
        let mut out = Vec::new();
        for repo in repos {
            if !repo.enabled {
                continue;
            }
            let Some(raw) = self.store.get_repo_index(&repo.name)? else {
                continue;
            };
            let mut parsed = index::parse(&raw).map_err(|_| Error::RepoIndexInvalid)?;
            for entry in &mut parsed.entries {
                entry.repo = repo.name.clone();
                out.push(entry.clone());
            }
        }
        Ok(out)
    }

    /// Search cached repository indexes (name, path or virtual provides).
    pub fn search(&mut self, query: &str) -> Result<Vec<IndexEntry>, Error> {
        let needle = query.trim().to_ascii_lowercase();
        let mut out = Vec::new();
        for entry in self.available_entries()? {
            let hit = entry.name.to_ascii_lowercase().contains(&needle)
                || entry.path.to_ascii_lowercase().contains(&needle)
                || entry
                    .provides
                    .iter()
                    .any(|p| p.to_ascii_lowercase().contains(&needle));
            if hit {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// Latest matching repository entry for a package name.
    pub fn repo_find(&mut self, name: &str, req: &VersionReq) -> Result<Option<IndexEntry>, Error> {
        let available = self.available_entries()?;
        let mut matches: Vec<IndexEntry> = available
            .into_iter()
            .filter(|e| {
                (e.name == name || e.provides.iter().any(|p| p == name)) && req.matches(&e.version)
            })
            .collect();
        matches.sort_by(|a, b| a.version.cmp(&b.version));
        Ok(matches.pop())
    }

    /// Import a raw 32-byte Ed25519 public key into the keyring.
    pub fn trust_add_key(&mut self, public_key_hex: &str) -> Result<u32, Error> {
        self.ensure_admin_repo()?;
        let key = decode_key_hex(public_key_hex.trim()).ok_or(Error::BadManifest)?;
        let id = self.store.put_key(key)?;
        self.store.flush()?;
        Ok(id)
    }

    pub fn trust_remove_key(&mut self, key_id: u32) -> Result<(), Error> {
        self.ensure_admin_repo()?;
        self.store.delete_key(key_id)?;
        self.store.flush()
    }

    pub fn trust_revoke(&mut self, key_id: u32) -> Result<(), Error> {
        self.ensure_admin_repo()?;
        self.store.revoke_key(key_id)?;
        self.store.flush()
    }

    pub fn trust_unrevoke(&mut self, key_id: u32) -> Result<(), Error> {
        self.ensure_admin_repo()?;
        self.store.unrevoke_key(key_id)?;
        self.store.flush()
    }

    /// SHA-256 fingerprint hex of a cached artifact (diagnostics).
    pub fn artifact_fingerprint(data: &[u8]) -> String {
        crate::crypto::hex_encode(&sha256(data))
    }
}
