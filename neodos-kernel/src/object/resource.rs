//! `\Resource\<app>\<path>` virtual namespace (NXE-ECO-13 / #87).
//!
//! Installed applications keep their read-only payload (locale tables,
//! configuration, icons, ...) under their package root. This module exposes
//! that tree through the Object Manager instead of teaching userland how the
//! filesystem is laid out:
//!
//! ```text
//! \Resource\<app>\<path>  →  C:\Programs\<app>\resources\<path>
//!                         →  C:\Programs\<app>\res\<path>
//!                         →  C:\Programs\<app>\<path>
//! ```
//!
//! `NEM_RES_DIR` (NXE metadata, tag `0x000C`) names the directory a package
//! declares for its resources. The kernel does not parse NXE metadata, so the
//! resolver probes the two documented values (`resources`, then `res`) and
//! finally the package root. The last candidate covers package-level
//! `config/`, `icons/` and any custom `NEM_RES_DIR` directory installed at the
//! package root, as described by the package layout.
//!
//! The namespace is **read-only**: `AccessWrite`/`AccessDelete` requests are
//! rejected before touching the VFS, and reads are still subject to the file's
//! DACL. Traversal is rejected at parse time: no `..`, `.`, drive letters or
//! absolute paths survive, so a resource path can never escape the app root.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::object::table::{ob_create_object, ob_reference, FILE_HANDLE_OPS};
use crate::object::types::{ObError, ObId, ObType};
use crate::security::acl::{ACCESS_DELETE, ACCESS_READ, ACCESS_WRITE};
use crate::security::token::Token;

/// Virtual namespace root.
pub const RESOURCE_ROOT: &str = "\\Resource";
/// On-disk root of installed applications.
pub const APP_ROOT: &str = "C:\\Programs";
/// Resource directory candidates, most specific first. These are the
/// documented `NEM_RES_DIR` values.
pub const RESOURCE_DIRS: [&str; 2] = ["resources", "res"];
/// Maximum length accepted by `ObObject::name` (128-byte zero-terminated
/// buffer); longer paths are rejected instead of truncated.
pub const MAX_OBJECT_NAME: usize = crate::object::OB_NAME_LEN - 1;

/// `MODE_FILE` and `NAME_MAX` from the VFS, duplicated locally to keep the
/// `object -> fs` dependency edge out of this module (the Object Manager only
/// consumes `globals::with_vfs`, like `object/security.rs`).
const MODE_FILE: u16 = 0x80;
const NAME_MAX: usize = 48;

/// Split `\Resource\<app>\<path>` into `(app, relative path)`.
///
/// The relative path is rebuilt with `\` separators. Components are validated
/// so the result can be appended to a fixed package root without escaping it.
pub fn parse_resource_path(path: &str) -> Result<(&str, String), ObError> {
    let rest = strip_root(path).ok_or(ObError::InvalidParam)?;

    let mut components: Vec<&str> = Vec::new();
    for component in rest.split(['\\', '/']) {
        if component.is_empty() || component == "." || component == ".." {
            return Err(ObError::InvalidParam);
        }
        if component.contains(':') || component.contains('\0') {
            return Err(ObError::InvalidParam);
        }
        if component.len() > NAME_MAX {
            return Err(ObError::InvalidParam);
        }
        components.push(component);
    }

    // The app name is mandatory and at least one resource component must follow.
    if components.len() < 2 {
        return Err(ObError::NotFound);
    }

    let app = components[0];
    let mut relative = String::new();
    for (i, component) in components[1..].iter().enumerate() {
        if i > 0 {
            relative.push('\\');
        }
        relative.push_str(component);
    }
    Ok((app, relative))
}

/// Does `path` name a resource below `\Resource\`? The root itself is not a
/// resource path: it is a regular namespace directory.
pub fn is_resource_path(path: &str) -> bool {
    strip_root(path).is_some()
}

/// Strip the case-insensitive `\Resource\` prefix.
fn strip_root(path: &str) -> Option<&str> {
    let root = RESOURCE_ROOT.as_bytes();
    let bytes = path.as_bytes();
    if bytes.len() <= root.len() {
        return None;
    }
    // Accept both NT (`\\Resource\\`) and slash (`/Resource/`) roots, and any
    // case for the namespace name.
    if bytes[0] != b'\\' && bytes[0] != b'/' {
        return None;
    }
    if !bytes[1..root.len()].eq_ignore_ascii_case(&root[1..]) {
        return None;
    }
    let separator = bytes[root.len()];
    if separator != b'\\' && separator != b'/' {
        return None;
    }
    let rest = &path[root.len() + 1..];
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

/// Map a resource path to `(drive, inode)` of the backing file.
///
/// Missing apps, missing files and directories all report [`ObError::NotFound`];
/// the namespace does not enumerate app or resource existence.
pub fn resolve_resource_file(path: &str) -> Result<(usize, u32), ObError> {
    let (app, relative) = parse_resource_path(path)?;

    for dir in RESOURCE_DIRS {
        let candidate = format!("{}\\{}\\{}\\{}", APP_ROOT, app, dir, relative);
        if let Ok((drive, node)) = crate::globals::with_vfs(|vfs| vfs.resolve_path(&candidate)) {
            if node.mode & MODE_FILE != 0 {
                return Ok((drive, node.inode));
            }
        }
    }

    // Package-level layout (config/, icons/) and custom `NEM_RES_DIR` values
    // appear directly below the app root.
    let candidate = format!("{}\\{}\\{}", APP_ROOT, app, relative);
    if let Ok((drive, node)) = crate::globals::with_vfs(|vfs| vfs.resolve_path(&candidate)) {
        if node.mode & MODE_FILE != 0 {
            return Ok((drive, node.inode));
        }
    }

    Err(ObError::NotFound)
}

/// Resolve and open a resource, returning a referenced Ob object.
///
/// Read-only by construction: write/delete requests fail with
/// [`ObError::AccessDenied`] even for administrators. Read access is checked
/// against the backing file's DACL, exactly like a normal VFS open.
pub fn open_resource(path: &str, token: &Token, desired_access: u32) -> Result<ObId, ObError> {
    // The namespace is a read-only view; never let a handle carry mutation
    // rights that a later `ObSetInfo` could use.
    if desired_access & (ACCESS_WRITE | ACCESS_DELETE) != 0 {
        return Err(ObError::AccessDenied);
    }
    if desired_access & ACCESS_READ == 0 {
        return Err(ObError::AccessDenied);
    }
    if path.len() > MAX_OBJECT_NAME {
        return Err(ObError::InvalidParam);
    }

    let (drive_idx, inode) = resolve_resource_file(path)?;
    let descriptor = crate::globals::with_vfs(|vfs| vfs.security_bytes(drive_idx, inode));
    if !crate::security::access::vfs_access_check(token, descriptor.as_deref(), ACCESS_READ) {
        crate::security::access::audit_vfs_denied(token, ACCESS_READ, path);
        return Err(ObError::AccessDenied);
    }

    // Same shape as the VFS branch of `ob_open_path`: a fresh ephemeral
    // Filesystem object whose `flags` is the drive index and whose `native_id`
    // is the inode, so `ObQueryInfo(ReadContent/File)` works unchanged.
    let obj_id = ob_create_object(
        ObType::Filesystem,
        path,
        inode as u64,
        drive_idx as u32,
        Some(&FILE_HANDLE_OPS),
    )?;
    ob_reference(obj_id)?;
    Ok(obj_id)
}

// ── Tests ──

use crate::{test_case, test_eq, test_true};

/// Create `C:\Programs\<app>\<components...>` and optionally a file with data.
fn install_test_resource(app: &str, relative: &str, data: Option<&[u8]>) -> bool {
    let mut base = String::from(APP_ROOT);
    base.push('\\');
    base.push_str(app);

    let mut full = base.clone();
    for component in relative.split(['\\', '/']) {
        full.push('\\');
        full.push_str(component);
    }

    // mkdir -p on the parent path, then create the leaf file if requested.
    let leaf_len = relative
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(relative)
        .len();
    let parent_len = full.len().saturating_sub(leaf_len + 1);
    let parent = &full[..parent_len];

    let mut current = String::from("C:");
    for component in parent[2..].split('\\').filter(|c| !c.is_empty()) {
        current.push('\\');
        current.push_str(component);
        // AlreadyExists (a reused test path) is fine; anything else means the
        // test layout could not be created.
        if crate::globals::with_vfs(|vfs| vfs.mkdir(&current)).is_err()
            && crate::globals::with_vfs(|vfs| vfs.resolve_path(&current)).is_err()
        {
            return false;
        }
    }

    if data.is_none() {
        return true;
    }

    // `create` also reports `AlreadyExists` for a reused test path; resolving
    // afterwards covers both cases.
    let _ = crate::globals::with_vfs(|vfs| vfs.create(&full));
    let (drive, node) = match crate::globals::with_vfs(|vfs| vfs.resolve_path(&full)) {
        Ok((drive, node)) => (drive, node),
        Err(_) => return false,
    };
    crate::globals::with_vfs(|vfs| vfs.write(drive, node.inode, 0, data.unwrap())).is_ok()
}

/// Remove the test app directory recursively (files first, then directories).
fn uninstall_test_resource(app: &str, relative: &str) {
    let mut base = String::from(APP_ROOT);
    base.push('\\');
    base.push_str(app);

    let mut full = base.clone();
    for component in relative.split(['\\', '/']) {
        full.push('\\');
        full.push_str(component);
    }
    let _ = crate::globals::with_vfs(|vfs| vfs.remove_file(&full));

    // Remove directories deepest first, including the app root.
    let mut current = full.clone();
    while current.len() > APP_ROOT.len() {
        if let Some(pos) = current.rfind('\\') {
            current.truncate(pos);
        } else {
            break;
        }
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_dir(&current));
        if current.eq_ignore_ascii_case(&base) {
            break;
        }
    }
}

pub fn register_resource_tests() {
    // ── Path parsing ──

    test_case!("resource_path_parse", {
        let (app, relative) =
            parse_resource_path("\\Resource\\neoshell\\locale\\en-US\\strings.nlt").unwrap();
        test_eq!(app, "neoshell");
        test_eq!(
            relative,
            alloc::string::String::from("locale\\en-US\\strings.nlt")
        );

        let (app2, relative2) =
            parse_resource_path("/resource/neoinit/config/defaults.ini").unwrap();
        test_eq!(app2, "neoinit");
        test_eq!(
            relative2,
            alloc::string::String::from("config\\defaults.ini")
        );
    });

    test_case!("resource_path_rejects_traversal", {
        for path in [
            "\\Resource\\app\\..\\secret.txt",
            "\\Resource\\app\\sub\\..\\..\\secret.txt",
            "\\Resource\\..\\app\\secret.txt",
            "\\Resource\\app\\.\\secret.txt",
            "\\Resource\\app\\secret.txt\\..",
        ] {
            test_eq!(parse_resource_path(path), Err(ObError::InvalidParam));
        }
    });

    test_case!("resource_path_rejects_absolute_escape", {
        for path in [
            "\\Resource\\app\\C:\\Windows\\secret.txt",
            "\\Resource\\app\\\\secret.txt",
            "\\Resource\\app\\sub\\\\secret.txt",
            "\\Resource\\C:app\\secret.txt",
        ] {
            test_eq!(parse_resource_path(path), Err(ObError::InvalidParam));
        }
    });

    test_case!("resource_path_requires_app_and_file", {
        test_true!(!is_resource_path("\\Resource"));
        test_true!(!is_resource_path("\\Resource\\"));
        test_true!(is_resource_path("\\Resource\\app"));
        test_eq!(
            parse_resource_path("\\Resource\\app"),
            Err(ObError::NotFound)
        );
        test_true!(!is_resource_path("\\Resources\\app\\x"));
        test_true!(!is_resource_path("\\Global\\FileSystem\\Resource\\app\\x"));
    });

    test_case!("resource_path_component_limits", {
        let long_app = "a".repeat(NAME_MAX + 1);
        let path = format!("\\Resource\\{}\\x", long_app);
        test_eq!(parse_resource_path(&path), Err(ObError::InvalidParam));
    });

    // ── Namespace wiring ──

    test_case!("resource_namespace_root_registered", {
        use crate::object::namespace;
        test_true!(namespace::ob_is_directory("\\Resource"));
        test_true!(namespace::is_protected_path("\\Resource\\app\\x"));
        test_true!(namespace::is_protected_path("\\resource"));

        let token = Token::new_user();
        let id = crate::object::ob_open_path("\\Resource", &token, ACCESS_READ)
            .expect("resource root opens");
        let obj = crate::object::ob_lookup(id).expect("root object exists");
        test_eq!(obj.obj_type, ObType::Directory);
        crate::object::ob_close_object(id).unwrap();
    });

    test_case!("resource_open_via_ob_path", {
        // The standard Ob open path must route `\Resource\...` to the resolver.
        let app = "__res87app0";
        let rel = "locale\\en-US\\strings.nlt";
        test_true!(install_test_resource(app, rel, Some(b"via ob")));

        let path = alloc::format!("\\Resource\\{}\\{}", app, rel);
        let token = Token::new_user();
        let id = crate::object::ob_open_path(&path, &token, ACCESS_READ)
            .expect("ObOpen resolves the resource");
        let obj = crate::object::ob_lookup(id).expect("object exists");
        test_eq!(obj.obj_type, ObType::Filesystem);
        crate::object::ob_close_object(id).unwrap();

        test_eq!(
            crate::object::ob_open_path(&path, &token, ACCESS_WRITE),
            Err(ObError::AccessDenied)
        );
        test_eq!(
            crate::object::ob_open_path(&path, &token, ACCESS_DELETE),
            Err(ObError::AccessDenied)
        );
        // Traversal is rejected before the namespace lookup, so it cannot be
        // normalized into an unrelated object (e.g. \Device\Keyboard).
        test_eq!(
            crate::object::ob_open_path(
                "\\Resource\\__res87app\\..\\Device\\Keyboard",
                &token,
                ACCESS_READ,
            ),
            Err(ObError::InvalidParam)
        );
        uninstall_test_resource(app, rel);
    });

    // ── Open through the Ob path ──

    test_case!("resource_open_installed_file", {
        let app = "__res87app";
        let rel = "locale\\en-US\\strings.nlt";
        let payload = b"hello resource";
        test_true!(install_test_resource(app, rel, Some(payload)));

        let path = alloc::format!("\\Resource\\{}\\{}", app, rel);
        let token = Token::new_user();
        let id = open_resource(&path, &token, ACCESS_READ).expect("resource opens");
        let obj = crate::object::ob_lookup(id).expect("object exists");
        test_eq!(obj.obj_type, ObType::Filesystem);
        test_eq!(obj.name_str(), path.as_str());

        let mut buf = [0u8; 32];
        let read = crate::globals::with_vfs(|vfs| {
            vfs.read(obj.flags as usize, obj.native_id as u32, 0, &mut buf)
        })
        .expect("backing file readable");
        test_eq!(read, payload.len());
        test_eq!(&buf[..read], payload);

        crate::object::ob_close_object(id).unwrap();
        uninstall_test_resource(app, rel);
    });

    test_case!("resource_open_falls_back_to_res_dir", {
        let app = "__res87app2";
        let rel = "strings.nlt";
        let payload = b"short dir";
        test_true!(install_test_resource(
            app,
            "res\\strings.nlt",
            Some(payload)
        ));

        let path = alloc::format!("\\Resource\\{}\\{}", app, rel);
        let token = Token::new_user();
        let id = open_resource(&path, &token, ACCESS_READ).expect("res/ fallback works");
        crate::object::ob_close_object(id).unwrap();
        uninstall_test_resource(app, "res\\strings.nlt");
    });

    test_case!("resource_open_package_root_layout", {
        // Package-level files (config/, icons/) and custom NEM_RES_DIR values
        // live directly under the app root.
        let app = "__res87app3";
        let rel = "config\\defaults.ini";
        test_true!(install_test_resource(app, rel, Some(b"k=v")));

        let path = alloc::format!("\\Resource\\{}\\{}", app, rel);
        let token = Token::new_user();
        let id = open_resource(&path, &token, ACCESS_READ).expect("package root layout works");
        crate::object::ob_close_object(id).unwrap();
        uninstall_test_resource(app, rel);
    });

    test_case!("resource_open_missing_app", {
        let token = Token::new_user();
        let result = open_resource("\\Resource\\__res87missing\\x.txt", &token, ACCESS_READ);
        test_eq!(result, Err(ObError::NotFound));
    });

    test_case!("resource_open_missing_resource", {
        let app = "__res87app4";
        test_true!(install_test_resource(
            app,
            "resources\\present.txt",
            Some(b"x")
        ));
        let token = Token::new_user();
        let result = open_resource(
            &alloc::format!("\\Resource\\{}\\absent.txt", app),
            &token,
            ACCESS_READ,
        );
        test_eq!(result, Err(ObError::NotFound));
        uninstall_test_resource(app, "resources\\present.txt");
    });

    test_case!("resource_open_read_only", {
        let app = "__res87app5";
        let rel = "resources\\config.ini";
        test_true!(install_test_resource(app, rel, Some(b"x")));
        let path = alloc::format!("\\Resource\\{}\\{}", app, rel);

        for token in [Token::new_user(), Token::new_admin()] {
            test_eq!(
                open_resource(&path, &token, ACCESS_WRITE),
                Err(ObError::AccessDenied)
            );
            test_eq!(
                open_resource(&path, &token, ACCESS_DELETE),
                Err(ObError::AccessDenied)
            );
            test_eq!(
                open_resource(&path, &token, ACCESS_READ | ACCESS_WRITE),
                Err(ObError::AccessDenied)
            );
        }
        // Read-only handles work.
        let id = open_resource(&path, &Token::new_admin(), ACCESS_READ).unwrap();
        crate::object::ob_close_object(id).unwrap();
        uninstall_test_resource(app, rel);
    });

    test_case!("resource_open_requires_read_access", {
        let token = Token::new_user();
        test_eq!(
            open_resource("\\Resource\\__res87app\\x.txt", &token, 0),
            Err(ObError::AccessDenied)
        );
    });

    test_case!("resource_open_traversal_rejected", {
        let token = Token::new_user();
        for path in [
            "\\Resource\\__res87app\\..\\..\\NeoDOS\\System\\config\\SYSTEM.hiv",
            "\\Resource\\__res87app\\sub\\..\\..\\secret",
        ] {
            test_eq!(
                open_resource(path, &token, ACCESS_READ),
                Err(ObError::InvalidParam)
            );
        }
    });

    test_case!("resource_open_directory_is_not_a_resource", {
        let app = "__res87app6";
        test_true!(install_test_resource(
            app,
            "resources\\dir\\placeholder.txt",
            Some(b"x")
        ));
        let token = Token::new_user();
        let result = open_resource(
            &alloc::format!("\\Resource\\{}\\dir", app),
            &token,
            ACCESS_READ,
        );
        test_eq!(result, Err(ObError::NotFound));
        uninstall_test_resource(app, "resources\\dir\\placeholder.txt");
    });
}
