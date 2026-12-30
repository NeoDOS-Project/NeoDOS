//! Kernel Font Manager integration: Registry/VFS loading and `\Font\` objects.
//!
//! The pure PSF parser/registry/rendering lives in `graphics::font`; this
//! module is the higher layer that reads `FontManager\FontPath` and
//! `DefaultFont` from the Registry, enumerates `.psf` files through VFS and
//! registers them as `ObType::Font` objects.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use crate::fs::vfs::{MODE_DIR, MODE_FILE};
use crate::graphics::font::{self, FontError};
use crate::object::{ob_create_object_path, namespace, ObType};

const MAX_FONT_FILE: usize = 256 * 1024;
const FONTMGR_REG_KEY: &str = "CurrentControlSet\\Services\\FontManager";
const DEFAULT_FONT_NAME: &str = "Vga8x16";

pub fn init_objects() {
    let _ = namespace::ob_create_directory("\\Font");
    let _ = namespace::ob_create_directory("\\Font\\Cascade");
    let _ = ob_create_object_path("\\Font\\Default", ObType::Font, font::FONT_DEFAULT_ID, None);
    let _ = ob_create_object_path("\\Font\\Vga8x16", ObType::Font, 0, None);
}

fn read_font_file(path: &str) -> Result<Vec<u8>, FontError> {
    crate::globals::with_vfs(|vfs| {
        let (drive, node) = vfs.resolve_path(path).map_err(|_| FontError::NotFound)?;
        if (node.mode & MODE_FILE) == 0 || node.size == 0 || node.size as usize > MAX_FONT_FILE {
            return Err(FontError::IoError);
        }
        let mut buf = alloc::vec![0u8; node.size as usize];
        let n = vfs.read(drive, node.inode, 0, &mut buf).map_err(|_| FontError::IoError)?;
        buf.truncate(n);
        Ok(buf)
    })
}

pub fn load_from_vfs(path: &str, name: &str, make_default: bool) -> Result<u32, FontError> {
    if name.is_empty() || name.len() >= 31 {
        return Err(FontError::InvalidFormat);
    }
    let buf = read_font_file(path)?;
    let leaked: &'static [u8] = Box::leak(buf.into_boxed_slice());
    let idx = font::register_font(name, leaked, make_default)?;
    let obj_path = alloc::format!("\\Font\\{}", name);
    let _ = ob_create_object_path(&obj_path, ObType::Font, idx, None);
    Ok(idx)
}

fn font_name_from_file(file: &str) -> Option<&str> {
    if file.len() <= 4 || file.len() >= 31 {
        return None;
    }
    let (stem, ext) = file.split_at(file.len() - 4);
    if stem.is_empty() || !ext.eq_ignore_ascii_case(".psf") {
        return None;
    }
    Some(stem)
}

/// `(FontPath, DefaultFont)` from `CurrentControlSet\Services\FontManager`.
/// Falls back to the compiled-in layout and font when the key is absent.
fn registry_config() -> (String, String) {
    let mut font_path = String::from(crate::paths::FONTS_DIR);
    let mut default_font = String::from(DEFAULT_FONT_NAME);
    if let Ok(key) = crate::cm::cm_open_key(0, FONTMGR_REG_KEY) {
        if let Ok(v) = crate::cm::cm_query_value(key, "FontPath") {
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    font_path = String::from(s);
                }
            }
        }
        if let Ok(v) = crate::cm::cm_query_value(key, "DefaultFont") {
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    default_font = String::from(s);
                }
            }
        }
    }
    (font_path, default_font)
}

fn list_font_files(dir: &str) -> Vec<String> {
    crate::globals::with_vfs(|vfs| {
        let mut out = Vec::new();
        let Ok((drive, node)) = vfs.resolve_path(dir) else { return out; };
        if (node.mode & MODE_DIR) == 0 {
            return out;
        }
        let mut index = 0usize;
        while let Ok(Some(entry)) = vfs.readdir(drive, node.inode, index) {
            index += 1;
            if (entry.node.mode & MODE_FILE) != 0
                && font_name_from_file(&entry.name).is_some()
            {
                out.push(entry.name);
            }
        }
        out
    })
}

pub fn load_system_fonts() {
    let (font_path, default_font) = registry_config();
    for file in list_font_files(&font_path) {
        let Some(name) = font_name_from_file(&file) else { continue };
        if font::find_id(name).is_some() {
            continue;
        }
        let path = alloc::format!("{}\\{}", font_path, file);
        match load_from_vfs(&path, name, false) {
            Ok(idx) => kinfo!(crate::log::LogSubsys::Kernel, "Font loaded: {} (id={}) from {}", name, idx, path),
            Err(e) => kwarn!(crate::log::LogSubsys::Kernel, "Font load failed {}: {:?}", path, e),
        }
    }
    if let Err(e) = font::set_default_name(&default_font) {
        kwarn!(crate::log::LogSubsys::Kernel, "Default font '{}' not loaded: {:?}", default_font, e);
    }
}

pub fn register_tests() {
    use crate::{test_case, test_eq};

    test_case!("font_name_from_file_parse", {
        test_eq!(font_name_from_file("vga8x8.psf"), Some("vga8x8"));
        test_eq!(font_name_from_file("vga8x8.txt"), None);
    });
    test_case!("font_registry_defaults", {
        let key = crate::cm::cm_open_key(0, FONTMGR_REG_KEY).expect("FontManager key");
        let path = String::from(crate::cm::cm_query_value(key, "FontPath").expect("FontPath").as_str().unwrap_or(""));
        test_eq!(path, String::from(crate::paths::FONTS_DIR));
        let def = String::from(crate::cm::cm_query_value(key, "DefaultFont").expect("DefaultFont").as_str().unwrap_or(""));
        test_eq!(def, String::from(DEFAULT_FONT_NAME));
    });
    test_case!("font_load_system_fonts_from_registry", {
        load_system_fonts();
        let small = font::find_id("vga8x8").expect("Vga8x8 loaded from FontPath");
        let m = font::metrics(small).expect("Vga8x8 metrics");
        test_eq!(m.width, 8);
        test_eq!(m.height, 8);
        let large = font::find_id("Vga16x32").expect("Vga16x32 loaded from FontPath");
        let m = font::metrics(large).expect("Vga16x32 metrics");
        test_eq!(m.width, 16);
        test_eq!(m.height, 32);
    });
}
