//! Ring 3 backend for NeoGet: Registry store, VFS and HTTP(S) downloader.

pub mod download;
pub mod registry;
pub mod vfs;

pub use download::GuestDownloader;
pub use registry::RegistryStore;
pub use vfs::GuestFs;

use alloc::string::{String, ToString};

use crate::version::Version;
use libneodos::syscall;

/// Read the running OS version from `\Global\Info\Version` (e.g. `v0.58.0`).
pub fn os_version() -> Version {
    let buf = match libneodos::sysinfo::sys_version() {
        Ok(b) => b,
        Err(_) => return Version::parse("0.0.0").unwrap(),
    };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let text = core::str::from_utf8(&buf[..end]).unwrap_or("");
    for token in text.split_ascii_whitespace() {
        let t = token.trim_start_matches('v');
        if t.chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
            && Version::parse(t).is_some()
        {
            return Version::parse(t).unwrap();
        }
    }
    Version::parse("0.0.0").unwrap()
}

/// Default text helper used by CLIs.
pub fn version_string() -> String {
    os_version().to_string()
}

/// Best-effort admin check for CLI diagnostics.
pub fn is_admin() -> bool {
    syscall::ob_query_token_info()
        .map(|t| t.is_admin != 0)
        .unwrap_or(false)
}
