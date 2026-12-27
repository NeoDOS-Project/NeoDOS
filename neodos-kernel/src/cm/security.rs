//! Per-key authorization for the Configuration Manager.
//!
//! Cm keys are persisted in hives, not represented by long-lived Ob objects,
//! so an `ObObject` DACL cannot protect them: every open creates a fresh,
//! ephemeral `ObType::Key`. The mutation paths in [`super::api`] therefore
//! check a real ACL here, against the full key path, before touching the hive.
//!
//! The protected subtree is the system trust store. Reads stay open (public
//! certificates are public); create/delete/write require an administrator or a
//! token whose groups contain the administrator SID.

use alloc::string::{String, ToString};

use lazy_static::lazy_static;

use crate::security::access::se_access_check;
use crate::security::acl::{
    Acl, Ace, SecurityDescriptor, ACCESS_ALL, ACCESS_DELETE, ACCESS_READ,
};
use crate::security::sid::{sid_builtin_administrators, sid_builtin_system, sid_world};
use crate::security::token::Token;

use super::hive::Hive;

/// Registry subtree that owns the system trust store.
pub const TRUST_STORE_KEY: &str = "\\Registry\\Machine\\Software\\NeoDOS\\Trust";

/// Registry subtree that owns the NXE signing policy and public keys (#89).
pub const NXE_SIGNING_KEY: &str = "\\Registry\\Machine\\Software\\NeoDOS\\Security";

/// Per-user preferences root (#92).
pub const USER_ROOT: &str = "\\Registry\\User";

/// Registry key that owns the machine-wide locale (#883).
pub const LOCALE_KEY: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Locale";

/// Service definitions are executable boot configuration: a user write here
/// would run arbitrary code as SYSTEM (#937).
pub const SERVICES_KEY: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Services";

/// Executable configuration that maps library names to NXL paths.
pub const LIBRARY_KEY: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Library";

lazy_static! {
    /// DACL of [`TRUST_STORE_KEY`]:
    /// * `Everyone` can read public anchors.
    /// * Administrators/SYSTEM can do everything (the token admin flag also
    ///   grants access through `se_access_check`).
    static ref TRUST_SD: SecurityDescriptor = {
        let mut dacl = Acl::new();
        dacl.insert_ace_canonical(Ace::allow(sid_world(), ACCESS_READ));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_system(), ACCESS_ALL));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_administrators(), ACCESS_ALL));
        SecurityDescriptor::new().with_dacl(dacl)
    };

    /// DACL of [`LOCALE_KEY`]: everyone reads the current locale; only
    /// administrators/SYSTEM may change it.
    static ref LOCALE_SD: SecurityDescriptor = {
        let mut dacl = Acl::new();
        dacl.insert_ace_canonical(Ace::allow(sid_world(), ACCESS_READ));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_system(), ACCESS_ALL));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_administrators(), ACCESS_ALL));
        SecurityDescriptor::new().with_dacl(dacl)
    };

    /// DACL of [`NXE_SIGNING_KEY`]: the policy and the trusted public keys are
    /// public to read (the loader reads them) but only administrators/SYSTEM
    /// may change them. A writable key store would let any user sign malware.
    static ref NXE_SIGNING_SD: SecurityDescriptor = {
        let mut dacl = Acl::new();
        dacl.insert_ace_canonical(Ace::allow(sid_world(), ACCESS_READ));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_system(), ACCESS_ALL));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_administrators(), ACCESS_ALL));
        SecurityDescriptor::new().with_dacl(dacl)
    };

    /// Executable system configuration (services + NXL library paths):
    /// readable for diagnostics, writable only by administrators/SYSTEM (#937).
    static ref SYSTEM_CONFIG_SD: SecurityDescriptor = {
        let mut dacl = Acl::new();
        dacl.insert_ace_canonical(Ace::allow(sid_world(), ACCESS_READ));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_system(), ACCESS_ALL));
        dacl.insert_ace_canonical(Ace::allow(sid_builtin_administrators(), ACCESS_ALL));
        SecurityDescriptor::new().with_dacl(dacl)
    };
}

fn path_is_descendant_of(path: &str, root: &str) -> bool {
    let prefix = root.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return false;
    }
    bytes.len() == prefix.len() || bytes[prefix.len()] == b'\\'
}

/// True when `path` is the root, an ancestor, or a descendant of `root`
/// (case-insensitive, component-boundary aware).
fn path_contains_root(path: &str, root: &str) -> bool {
    let root_b = root.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() <= root_b.len() {
        return bytes.eq_ignore_ascii_case(&root_b[..bytes.len()])
            && (bytes.len() == root_b.len() || root_b[bytes.len()] == b'\\');
    }
    path_is_descendant_of(path, root)
}

pub fn path_is_services(path: &str) -> bool {
    path_is_descendant_of(path, SERVICES_KEY)
}

pub fn path_contains_services(path: &str) -> bool {
    path_contains_root(path, SERVICES_KEY)
}

pub fn path_is_library(path: &str) -> bool {
    path_is_descendant_of(path, LIBRARY_KEY)
}

pub fn path_contains_library(path: &str) -> bool {
    path_contains_root(path, LIBRARY_KEY)
}

/// True when `path` is exactly the trust root or a descendant of it.
///
/// Comparison is ASCII case-insensitive (the registry is case-insensitive)
/// and requires a component boundary, so `...\TrustEvil` is not protected.
pub fn path_is_protected(path: &str) -> bool {
    let prefix = TRUST_STORE_KEY.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return false;
    }
    bytes.len() == prefix.len() || bytes[prefix.len()] == b'\\'
}

/// True when `path` is the trust root, one of its ancestors, or a descendant.
///
/// Deleting an ancestor (e.g. `...\Software\NeoDOS`) would recursively destroy
/// the protected subtree, so it needs the same authorization as the subtree
/// itself.
pub fn path_contains_trust(path: &str) -> bool {
    let trust = TRUST_STORE_KEY.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() <= trust.len() {
        return bytes.eq_ignore_ascii_case(&trust[..bytes.len()])
            && (bytes.len() == trust.len() || trust[bytes.len()] == b'\\');
    }
    path_is_protected(path)
}

/// True when `path` is the NXE signing key store or a descendant of it.
pub fn path_is_nxe_signing(path: &str) -> bool {
    let prefix = NXE_SIGNING_KEY.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return false;
    }
    bytes.len() == prefix.len() || bytes[prefix.len()] == b'\\'
}

/// True when `path` is the NXE signing subtree, one of its ancestors, or a
/// descendant. Deleting `Software\NeoDOS` would delete the key store, so the
/// ancestor check matters as much as for the TLS trust store.
pub fn path_contains_nxe_signing(path: &str) -> bool {
    let root = NXE_SIGNING_KEY.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() <= root.len() {
        return bytes.eq_ignore_ascii_case(&root[..bytes.len()])
            && (bytes.len() == root.len() || root[bytes.len()] == b'\\');
    }
    path_is_nxe_signing(path)
}

/// True when `path` is the locale key or a descendant of it.
pub fn path_is_locale(path: &str) -> bool {
    let prefix = LOCALE_KEY.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() < prefix.len() || !bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return false;
    }
    bytes.len() == prefix.len() || bytes[prefix.len()] == b'\\'
}

/// True when `path` is the locale key, one of its ancestors, or a descendant.
pub fn path_contains_locale(path: &str) -> bool {
    let locale = LOCALE_KEY.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() <= locale.len() {
        return bytes.eq_ignore_ascii_case(&locale[..bytes.len()])
            && (bytes.len() == locale.len() || locale[bytes.len()] == b'\\');
    }
    path_is_locale(path)
}

fn user_relative(path: &str) -> Option<&str> {
    let bytes = path.as_bytes();
    let root = USER_ROOT.as_bytes();
    if bytes.len() < root.len() || !bytes[..root.len()].eq_ignore_ascii_case(root) {
        return None;
    }
    if bytes.len() == root.len() {
        return Some("");
    }
    if bytes[root.len()] != b'\\' {
        return None;
    }
    Some(&path[root.len() + 1..])
}

/// True when `path` is the user root, an ancestor, or a descendant.
pub fn path_contains_user(path: &str) -> bool {
    let bytes = path.as_bytes();
    let root = USER_ROOT.as_bytes();
    if bytes.len() <= root.len() {
        return bytes.eq_ignore_ascii_case(&root[..bytes.len()])
            && (bytes.len() == root.len() || root[bytes.len()] == b'\\');
    }
    user_relative(path).is_some()
}

fn user_key_allowed(token: &Token, path: &str) -> bool {
    let Some(rest) = user_relative(path) else {
        return token.is_admin;
    };
    let first = rest.split('\\').next().unwrap_or("");
    if first.is_empty() {
        return token.is_admin;
    }
    token.is_admin || first.eq_ignore_ascii_case(&token.sid.format_string())
}

/// Check an open/write against the protected DACLs (trust store and locale).
/// Paths outside both subtrees are unprotected (as before).
pub fn authorize_token(token: &Token, path: &str, access: u32) -> bool {
    if let Some(rest) = user_relative(path) {
        if rest.is_empty() {
            // Listing the per-user root is public; mutations stay admin-only.
            return token.is_admin || access == ACCESS_READ;
        }
        return user_key_allowed(token, path);
    }
    if path_is_protected(path) {
        return se_access_check(token, Some(&TRUST_SD), access);
    }
    if path_is_nxe_signing(path) {
        return se_access_check(token, Some(&NXE_SIGNING_SD), access);
    }
    if path_is_locale(path) {
        return se_access_check(token, Some(&LOCALE_SD), access);
    }
    if path_is_services(path) || path_is_library(path) {
        return se_access_check(token, Some(&SYSTEM_CONFIG_SD), access);
    }
    true
}

/// Reject key names that could inject path components or control bytes.
pub fn valid_key_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('\\')
        && !name.contains('/')
        && name.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

/// Check a key deletion. Ancestors of the trust root are protected too,
/// because deleting them deletes the store.
pub fn authorize_delete_token(token: &Token, path: &str) -> bool {
    if path_contains_user(path) {
        return user_key_allowed(token, path);
    }
    if path_contains_trust(path) {
        return se_access_check(token, Some(&TRUST_SD), ACCESS_DELETE);
    }
    if path_contains_nxe_signing(path) {
        return se_access_check(token, Some(&NXE_SIGNING_SD), ACCESS_DELETE);
    }
    if path_contains_locale(path) {
        return se_access_check(token, Some(&LOCALE_SD), ACCESS_DELETE);
    }
    if path_contains_services(path) || path_contains_library(path) {
        return se_access_check(token, Some(&SYSTEM_CONFIG_SD), ACCESS_DELETE);
    }
    true
}

/// Full Ob path of a key relative to the hive root. Pure: the caller holds
/// `CM_MANAGER`, so authorization and mutation share one critical section.
pub(crate) fn full_path(mount_path: &str, hive: &Hive, cell: u32) -> Option<String> {
    let relative = hive.key_path(cell)?;
    if relative.is_empty() {
        Some(mount_path.to_string())
    } else {
        Some(alloc::format!("{}\\{}", mount_path, relative))
    }
}

/// Path of a subkey that is about to be created.
pub(crate) fn new_key_path(
    mount_path: &str,
    hive: &Hive,
    parent_cell: u32,
    name: &str,
) -> Option<String> {
    let parent = full_path(mount_path, hive, parent_cell)?;
    Some(alloc::format!("{}\\{}", parent, name))
}

pub(crate) fn deny(path: &str, access: u32) {
    kwarn!(
        crate::log::LogSubsys::Security,
        "cm: access denied path='{}' access={:#x}",
        path,
        access
    );
}
