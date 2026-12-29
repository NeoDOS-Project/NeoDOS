//! Filesystem and download abstractions used by the engine.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::Error;

/// Logical paths used by the package manager.
pub const PROGRAMS_ROOT: &str = "C:\\Programs";
pub const GLOBALIZATION_DIR: &str = "C:\\NeoDOS\\System\\Globalization";
pub const LIBRARIES_DIR: &str = "C:\\NeoDOS\\Libraries";
pub const PROGRAM_DATA: &str = "C:\\ProgramData";
pub const PACKAGES_ROOT: &str = "C:\\Packages";
pub const CACHE_DIR: &str = "C:\\Packages\\cache";
pub const RECOVERY_DIR: &str = "C:\\System\\Recovery";
pub const TRUST_BUNDLE: &str = "C:\\NeoDOS\\System\\config\\roots.der";

/// VFS operations needed by transactions (implemented over Ob syscalls on the
/// guest and over an in-memory tree in host tests).
pub trait FileSystem {
    fn read(&mut self, path: &str) -> Result<Vec<u8>, Error>;
    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), Error>;
    fn exists(&mut self, path: &str) -> bool;
    fn remove_file(&mut self, path: &str) -> Result<(), Error>;
    fn remove_dir_all(&mut self, path: &str) -> Result<(), Error>;
    fn mkdir_all(&mut self, path: &str) -> Result<(), Error>;
    fn list_dir(&mut self, path: &str) -> Result<Vec<String>, Error>;
    /// Flush file data (FileSync / FlushFileBuffers).
    fn sync_file(&mut self, path: &str) -> Result<(), Error>;
    /// Atomically replace `dst` with the contents of `src`.
    fn replace_file(&mut self, src: &str, dst: &str) -> Result<(), Error>;
    fn now_unix(&mut self) -> u64;
    fn is_admin(&mut self) -> bool;
    /// Generate a fresh positive transaction id.
    fn next_tx_id(&mut self) -> u64;

    /// Apply a signed `trust.bundle` payload specially (privileged path).
    fn apply_trust_bundle(&mut self, _data: &[u8], _release: u64) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

/// Network/local artifact fetch.
pub trait Downloader {
    fn fetch(&mut self, url: &str, max_bytes: usize) -> Result<Vec<u8>, Error>;
}

/// In-memory filesystem for host tests and dry tooling.
#[derive(Clone, Debug)]
pub struct MemoryFs {
    pub files: alloc::collections::BTreeMap<String, Vec<u8>>,
    pub dirs: alloc::collections::BTreeSet<String>,
    pub now: u64,
    pub admin: bool,
    pub tx_counter: u64,
    pub synced: alloc::vec::Vec<String>,
    pub fail_replace_for: Option<String>,
}

impl Default for MemoryFs {
    fn default() -> Self {
        let mut fs = MemoryFs {
            files: alloc::collections::BTreeMap::new(),
            dirs: alloc::collections::BTreeSet::new(),
            now: 1_700_000_000,
            admin: true,
            tx_counter: 0,
            synced: Vec::new(),
            fail_replace_for: None,
        };
        let _ = fs.mkdir_all(RECOVERY_DIR);
        let _ = fs.mkdir_all(PACKAGES_ROOT);
        fs
    }
}

impl MemoryFs {
    pub fn new() -> Self {
        Self::default()
    }

    fn parent_of(path: &str) -> Option<&str> {
        path.rfind(['\\', '/']).map(|i| &path[..i])
    }
}

impl FileSystem for MemoryFs {
    fn read(&mut self, path: &str) -> Result<Vec<u8>, Error> {
        self.files.get(path).cloned().ok_or(Error::Io)
    }

    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        if let Some(parent) = Self::parent_of(path) {
            self.mkdir_all(parent)?;
        }
        self.files.insert(path.to_string(), data.to_vec());
        Ok(())
    }

    fn exists(&mut self, path: &str) -> bool {
        self.files.contains_key(path) || self.dirs.contains(path)
    }

    fn remove_file(&mut self, path: &str) -> Result<(), Error> {
        if self.files.remove(path).is_some() {
            Ok(())
        } else {
            Err(Error::Io)
        }
    }

    fn remove_dir_all(&mut self, path: &str) -> Result<(), Error> {
        let prefix = alloc::format!("{path}\\");
        self.files
            .retain(|k, _| !k.starts_with(&prefix) && k != path);
        self.dirs.retain(|k| !k.starts_with(&prefix) && k != path);
        Ok(())
    }

    fn mkdir_all(&mut self, path: &str) -> Result<(), Error> {
        let mut cur = String::new();
        for (i, part) in path.split(['\\', '/']).enumerate() {
            if part.is_empty() {
                continue;
            }
            if i > 0 {
                cur.push('\\');
            }
            cur.push_str(part);
            self.dirs.insert(cur.clone());
        }
        Ok(())
    }

    fn list_dir(&mut self, path: &str) -> Result<Vec<String>, Error> {
        let prefix = alloc::format!("{}\\", path.trim_end_matches('\\'));
        let mut out: Vec<String> = Vec::new();
        for key in self.files.keys().chain(self.dirs.iter()) {
            if let Some(rest) = key.strip_prefix(&prefix) {
                let name = rest.split('\\').next().unwrap_or("");
                if !name.is_empty() && !out.iter().any(|x| x == name) {
                    out.push(name.to_string());
                }
            }
        }
        out.sort();
        Ok(out)
    }

    fn sync_file(&mut self, path: &str) -> Result<(), Error> {
        if self.files.contains_key(path) {
            self.synced.push(path.to_string());
            Ok(())
        } else {
            Err(Error::Io)
        }
    }

    fn replace_file(&mut self, src: &str, dst: &str) -> Result<(), Error> {
        if self.fail_replace_for.as_deref() == Some(dst) {
            return Err(Error::Io);
        }
        let data = self.files.remove(src).ok_or(Error::Io)?;
        if let Some(parent) = Self::parent_of(dst) {
            self.mkdir_all(parent)?;
        }
        self.files.insert(dst.to_string(), data);
        self.synced.push(dst.to_string());
        Ok(())
    }

    fn now_unix(&mut self) -> u64 {
        self.now
    }

    fn is_admin(&mut self) -> bool {
        self.admin
    }

    fn next_tx_id(&mut self) -> u64 {
        self.tx_counter += 1;
        self.tx_counter
    }

    fn apply_trust_bundle(&mut self, data: &[u8], _release: u64) -> Result<(), Error> {
        self.write(TRUST_BUNDLE, data)
    }
}

/// In-memory downloader used by host tests.
#[derive(Default)]
pub struct MemoryDownloader {
    pub responses: alloc::collections::BTreeMap<String, Vec<u8>>,
}

impl Downloader for MemoryDownloader {
    fn fetch(&mut self, url: &str, max_bytes: usize) -> Result<Vec<u8>, Error> {
        let data = self.responses.get(url).ok_or(Error::Io)?;
        if data.len() > max_bytes {
            return Err(Error::TooLarge);
        }
        Ok(data.clone())
    }
}
