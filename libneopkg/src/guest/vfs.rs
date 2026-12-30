//! VFS backend for the package engine using only existing Ob/VFS syscalls.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use libneodos::syscall;
use libneoutil::to_ob_path;

use crate::error::Error;
use crate::fsio::FileSystem;

const CHUNK: usize = 32 * 1024;

/// Ring 3 filesystem access over the existing Object Manager.
pub struct GuestFs {
    counter: u64,
}

impl Default for GuestFs {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestFs {
    pub fn new() -> Self {
        GuestFs { counter: 0 }
    }

    fn ob_path<'a>(path: &'a str, buf: &'a mut [u8; 512]) -> Option<&'a str> {
        let full = to_ob_path(path, buf);
        if full == path && !path.starts_with("\\Global\\FileSystem\\") {
            None
        } else {
            Some(full)
        }
    }

    fn open_rw(path: &str, access: u32) -> Result<u8, i64> {
        let mut buf = [0u8; 512];
        let ob = Self::ob_path(path, &mut buf).ok_or(syscall::EINVAL)?;
        syscall::sys_ob_open(ob, access)
    }

    fn parent(path: &str) -> &str {
        match path.rfind(['\\', '/']) {
            Some(i) if i > 2 => &path[..i],
            _ => "C:\\",
        }
    }

    fn leaf(path: &str) -> &str {
        path.rsplit(['\\', '/']).next().unwrap_or(path)
    }

    fn enum_entries(path: &str) -> Result<Vec<(String, bool)>, Error> {
        let fd = Self::open_rw(path, syscall::ob_access::READ).map_err(|_| Error::Io)?;
        let mut entries: [syscall::ObEnumEntry; 256] =
            core::array::from_fn(|_| syscall::ObEnumEntry {
                id: 0,
                obj_type: 0,
                name: [0u8; 32],
                mode: 0,
                _pad: [0u8; 2],
                size: 0,
            });
        let n = syscall::sys_ob_enum(fd, &mut entries).map_err(|_| Error::Io)?;
        let mut out = Vec::with_capacity(n);
        for e in entries.iter().take(n) {
            let name = e.name_str();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let is_dir = e.obj_type == syscall::ob_type::DIRECTORY || (e.mode & 0x40) != 0;
            out.push((name.to_string(), is_dir));
        }
        let _ = syscall::sys_close(fd);
        Ok(out)
    }

    fn remove_dir(path: &str) -> Result<(), Error> {
        let fd = Self::open_rw(path, syscall::ob_access::READ | syscall::ob_access::DELETE)
            .map_err(|_| Error::Io)?;
        let r = syscall::sys_ob_destroy(fd);
        if r.is_err() {
            let _ = syscall::sys_close(fd);
            return Err(Error::Io);
        }
        Ok(())
    }
}

impl FileSystem for GuestFs {
    fn read(&mut self, path: &str) -> Result<Vec<u8>, Error> {
        let fd = Self::open_rw(path, syscall::ob_access::READ).map_err(|_| Error::Io)?;
        // Reserve the exact file size up front: growing a 4+ MiB package by
        // doubling while the previous buffer is still alive exhausts the
        // 12 MiB process heap mid-install.
        let mut info = [0u8; 32];
        let size = match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::File, &mut info) {
            Ok(n) if n >= 8 => u64::from_le_bytes([
                info[0], info[1], info[2], info[3], info[4], info[5], info[6], info[7],
            ]) as usize,
            _ => 0,
        };
        let mut out = if size > 0 && size <= 256 * 1024 * 1024 {
            Vec::with_capacity(size)
        } else {
            Vec::new()
        };
        let mut buf = vec![0u8; CHUNK];
        loop {
            match syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut buf) {
                Ok(0) => break,
                Ok(n) if n <= buf.len() => out.extend_from_slice(&buf[..n]),
                Ok(_) => {
                    let _ = syscall::sys_close(fd);
                    return Err(Error::Io);
                }
                Err(_) => {
                    let _ = syscall::sys_close(fd);
                    return Err(Error::Io);
                }
            }
            if out.len() > 256 * 1024 * 1024 {
                let _ = syscall::sys_close(fd);
                return Err(Error::TooLarge);
            }
        }
        let _ = syscall::sys_close(fd);
        Ok(out)
    }

    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        if let Some(parent) = path.rsplit_once('\\').map(|(p, _)| p) {
            self.mkdir_all(parent)?;
        }
        let fd = syscall::ob_file_create(path).map_err(|_| Error::Io)?;
        let mut off = 0usize;
        while off < data.len() {
            let end = (off + CHUNK).min(data.len());
            if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, &data[off..end])
                .is_err()
            {
                let _ = syscall::sys_close(fd);
                return Err(Error::Io);
            }
            off = end;
        }
        if syscall::ob_flush_file(fd).is_err() {
            let _ = syscall::sys_close(fd);
            return Err(Error::Io);
        }
        let _ = syscall::sys_close(fd);
        Ok(())
    }

    fn exists(&mut self, path: &str) -> bool {
        match Self::open_rw(path, syscall::ob_access::READ) {
            Ok(fd) => {
                let _ = syscall::sys_close(fd);
                true
            }
            Err(_) => false,
        }
    }

    fn remove_file(&mut self, path: &str) -> Result<(), Error> {
        let fd = Self::open_rw(path, syscall::ob_access::READ | syscall::ob_access::DELETE)
            .map_err(|_| Error::Io)?;
        syscall::ob_file_delete(fd).map_err(|_| Error::Io)
    }

    fn remove_dir_all(&mut self, path: &str) -> Result<(), Error> {
        let entries = match Self::enum_entries(path) {
            Ok(e) => e,
            Err(_) => return Ok(()),
        };
        for (name, is_dir) in entries {
            let child = format!("{}\\{}", path.trim_end_matches('\\'), name);
            if is_dir {
                self.remove_dir_all(&child)?;
            } else if self.remove_file(&child).is_err() {
                let _ = Self::remove_dir(&child);
            }
        }
        Self::remove_dir(path)
    }

    fn mkdir_all(&mut self, path: &str) -> Result<(), Error> {
        let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Ok(());
        }
        let mut cur = String::new();
        for (i, part) in parts.iter().enumerate() {
            if i == 0 {
                cur.push_str(part);
                continue;
            }
            cur.push('\\');
            cur.push_str(part);
            let ob = format!("\\Global\\FileSystem\\{}", cur);
            let _ = syscall::sys_ob_create(&ob, syscall::ob_type::DIRECTORY, None, 0);
        }
        Ok(())
    }

    fn list_dir(&mut self, path: &str) -> Result<Vec<String>, Error> {
        let entries = Self::enum_entries(path)?;
        Ok(entries.into_iter().map(|(n, _)| n).collect())
    }

    fn sync_file(&mut self, path: &str) -> Result<(), Error> {
        let fd = Self::open_rw(path, syscall::ob_access::READ | syscall::ob_access::WRITE)
            .map_err(|_| Error::Io)?;
        let r = syscall::ob_flush_file(fd);
        let _ = syscall::sys_close(fd);
        r.map_err(|_| Error::Io)
    }

    fn replace_file(&mut self, src: &str, dst: &str) -> Result<(), Error> {
        let same_parent = Self::parent(src).eq_ignore_ascii_case(Self::parent(dst));
        if !same_parent {
            let data = self.read(src)?;
            let tmp = format!("{}\\ngxfer.tmp", Self::parent(dst));
            self.write(&tmp, &data)?;
            self.sync_file(&tmp)?;
            let _ = self.remove_file(src);
            return self.replace_file(&tmp, dst);
        }
        let fd = Self::open_rw(src, syscall::ob_access::READ | syscall::ob_access::DELETE)
            .map_err(|_| Error::Io)?;
        let leaf = Self::leaf(dst).as_bytes();
        let r = syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::VfsRename, leaf);
        let _ = syscall::sys_close(fd);
        r.map_err(|_| Error::Io)
    }

    fn now_unix(&mut self) -> u64 {
        libclock::system::unix_seconds()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(0) as u64
    }

    fn is_admin(&mut self) -> bool {
        syscall::ob_query_token_info()
            .map(|t| t.is_admin != 0)
            .unwrap_or(false)
    }

    fn next_tx_id(&mut self) -> u64 {
        self.counter += 1;
        let uptime = syscall::ob_uptime_ms().unwrap_or(0);
        let mut rnd = [0u8; 8];
        let _ = libneodos::syscall::ob_random(&mut rnd);
        let r = u64::from_le_bytes(rnd);
        (self.counter ^ (uptime << 8) ^ r).max(1)
    }
}
