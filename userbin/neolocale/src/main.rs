//! neolocale — NLT file validator and inspector (host tool).
//!
//! Operates directly on `.nlt` files on the host filesystem. It shares the
//! `libnlt` format library with the runtime and the compiler, so what it
//! validates is exactly what the kernel/userland will accept.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use libnlt::lang::id_to_lang;
use libnlt::{self, ENTRY_FLAG_PLURAL, MAGIC_V2, MAGIC_V3};

fn usage() {
    eprintln!("neolocale — NLT file validator/inspector");
    eprintln!();
    eprintln!("Usage:");
    eprintln!("  neolocale validate <file.nlt>      Validate a single NLT file");
    eprintln!("  neolocale stats <file.nlt>         Show entry statistics");
    eprintln!("  neolocale diff <a.nlt> <b.nlt>     Compare two NLT files");
    eprintln!("  neolocale check <dir> [base]       Check translation coverage across locales");
    eprintln!("  neolocale create <app> <language>  Print a starter TOML source");
    eprintln!("  neolocale info <file.nlt>          Alias of stats
  neolocale pack <dir> <tag> [seed]  Write <dir>/locale-pack.toml (<tag> and <lang>)
  neolocale verify <pack-dir> [key]  Verify CRCs and a signed manifest
  neolocale install <pack-dir> <root> [key]
  neolocale uninstall <pack-dir> <root>");
}

fn read(path: &Path) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(d) => Some(d),
        Err(e) => {
            eprintln!("ERROR: cannot read '{}': {e}", path.display());
            None
        }
    }
}

type EntryMap = Vec<(u32, String)>;

fn decoded_entries(data: &[u8]) -> Option<(libnlt::Header, EntryMap)> {
    let header = libnlt::parse_header(data)?;
    let mut scratch = vec![0u8; header.payload_size as usize + 16];
    let mut out = vec![0u8; header.payload_size as usize + header.region_size as usize + 16];
    let decoded = libnlt::decode(data, &mut scratch, &mut out)?;

    let mut map = EntryMap::new();
    for i in 0..header.entry_count as usize {
        let (id, off, flags) = libnlt::read_index(decoded.payload, header.version, i)?;
        let text = if flags & ENTRY_FLAG_PLURAL != 0 {
            let base = off as usize;
            let count = *decoded.payload.get(base)? as usize;
            let mut forms = Vec::new();
            for c in 0..count {
                let rel = *decoded.payload.get(base + 1 + c)? as usize;
                let s = libnlt::str_at(decoded.payload, (base + rel) as u32).unwrap_or("");
                if !s.is_empty() {
                    forms.push(s.to_string());
                }
            }
            format!("<plural: {}>", forms.join(" | "))
        } else {
            libnlt::str_at(decoded.payload, off).unwrap_or("").to_string()
        };
        map.push((id, text));
    }
    Some((header, map))
}

fn cmd_validate(path: &Path) -> i32 {
    let data = match read(path) {
        Some(d) => d,
        None => return 1,
    };

    let mut errors = Vec::new();
    let magic = &data[..data.len().min(4)];
    if magic != MAGIC_V2 && magic != MAGIC_V3 {
        errors.push("bad magic (expected NLT2 or NLT3)".to_string());
    }

    match libnlt::parse_header(&data) {
        Some(header) => {
            if header.entry_count == 0 {
                errors.push("table has no entries".to_string());
            }
            if header.is_signed() && header.signature_size != 64 {
                errors.push("signature flag set but size != 64".to_string());
            }
            if header.is_v3() {
                let mut scratch = vec![0u8; header.payload_size as usize + 16];
                let mut out =
                    vec![0u8; header.payload_size as usize + header.region_size as usize + 16];
                match libnlt::decode(&data, &mut scratch, &mut out) {
                    Some(decoded) => {
                        // Monotonic ID order (required for binary search).
                        let mut prev: Option<u32> = None;
                        for i in 0..header.entry_count as usize {
                            if let Some((id, _off, _fl)) =
                                libnlt::read_index(decoded.payload, header.version, i)
                            {
                                if let Some(p) = prev {
                                    if id <= p {
                                        errors.push(format!("IDs not strictly ascending at #{i}"));
                                    }
                                }
                                prev = Some(id);
                            }
                        }
                    }
                    None => errors.push("payload failed to decode (crc/compression/utf16)".to_string()),
                }
            }
        }
        None => errors.push("header validation failed".to_string()),
    }

    if errors.is_empty() {
        println!("OK  {} is valid", path.display());
        0
    } else {
        println!("FAILED {}:", path.display());
        for e in &errors {
            println!("  - {e}");
        }
        1
    }
}

fn cmd_stats(path: &Path) -> i32 {
    let data = match read(path) {
        Some(d) => d,
        None => return 1,
    };
    let (header, entries) = match decoded_entries(&data) {
        Some(v) => v,
        None => {
            eprintln!("ERROR: cannot decode '{}'", path.display());
            return 1;
        }
    };

    println!("=== {} ===", path.display());
    println!("  Format:      NLTv{}", header.version);
    println!("  Language:    {} (ID={})", id_to_lang(header.language_id), header.language_id);
    println!("  AppID:       {}", header.application_id);
    println!("  Entries:     {}", header.entry_count);
    println!("  Payload:     {} bytes (stored {})", header.payload_size, header.payload_stored);
    println!(
        "  Flags:       compressed={} utf16={} rtl={} signed={} region={}",
        header.is_compressed(),
        header.is_utf16(),
        header.is_rtl(),
        header.is_signed(),
        header.has_region()
    );
    println!();
    let show = entries.len().min(24);
    for (id, text) in entries.iter().take(show) {
        println!("    {id:6}: {text}");
    }
    if entries.len() > show {
        println!("    ... and {} more", entries.len() - show);
    }
    0
}

fn cmd_diff(a: &Path, b: &Path) -> i32 {
    let da = match read(a) {
        Some(d) => d,
        None => return 1,
    };
    let db = match read(b) {
        Some(d) => d,
        None => return 1,
    };
    let (_, ea) = match decoded_entries(&da) {
        Some(v) => v,
        None => {
            eprintln!("ERROR: cannot decode '{}'", a.display());
            return 1;
        }
    };
    let (_, eb) = match decoded_entries(&db) {
        Some(v) => v,
        None => {
            eprintln!("ERROR: cannot decode '{}'", b.display());
            return 1;
        }
    };

    let map_a: BTreeMap<u32, &str> = ea.iter().map(|(id, s)| (*id, s.as_str())).collect();
    let map_b: BTreeMap<u32, &str> = eb.iter().map(|(id, s)| (*id, s.as_str())).collect();

    let mut only_a = 0;
    let mut only_b = 0;
    let mut different = 0;

    println!("=== diff {} <-> {} ===", a.display(), b.display());
    for (id, sa) in &map_a {
        match map_b.get(id) {
            Some(sb) if sb == sa => {}
            Some(sb) => {
                different += 1;
                println!("  ~ {id}: {sa:?} != {sb:?}");
            }
            None => {
                only_a += 1;
                println!("  - {id}: only in {}", a.display());
            }
        }
    }
    for (id, _) in &map_b {
        if !map_a.contains_key(id) {
            only_b += 1;
            println!("  + {id}: only in {}", b.display());
        }
    }
    println!();
    println!("  {only_a} only in A, {only_b} only in B, {different} different");
    0
}

fn cmd_check(dir: &Path, base_lang: &str) -> i32 {
    let mut locales: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                locales.push(e.path());
            }
        }
    }
    locales.sort();
    if locales.is_empty() {
        eprintln!("ERROR: no locale subdirectories in '{}'", dir.display());
        return 1;
    }

    let base_dir = dir.join(base_lang);
    let mut missing = 0usize;

    for loc in &locales {
        let tag = loc.file_name().unwrap().to_string_lossy().to_string();
        if tag == base_lang {
            continue;
        }
        let mut app_names: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&base_dir) {
            for e in rd.flatten() {
                if e.path().extension().and_then(|x| x.to_str()) == Some("nlt") {
                    app_names.push(e.path().file_stem().unwrap().to_string_lossy().to_string());
                }
            }
        }
        app_names.sort();

        for app in &app_names {
            let target = loc.join(format!("{app}.nlt"));
            if !target.exists() {
                println!("  MISSING  {tag}/{app}.nlt");
                missing += 1;
                continue;
            }
            let base = base_dir.join(format!("{app}.nlt"));
            let data_base = std::fs::read(&base).ok();
            let data_tgt = std::fs::read(&target).ok();
            if let (Some(dbb), Some(dbt)) = (data_base, data_tgt) {
                if let (Some((_, eb)), Some((_, et))) = (decoded_entries(&dbb), decoded_entries(&dbt))
                {
                    let ids_b: BTreeSet<u32> = eb.iter().map(|(id, _)| *id).collect();
                    let ids_t: BTreeSet<u32> = et.iter().map(|(id, _)| *id).collect();
                    for id in ids_b.difference(&ids_t) {
                        println!("  UNTRANSLATED {tag}/{app}.nlt id={id}");
                        missing += 1;
                    }
                }
            }
        }
    }

    if missing == 0 {
        println!("OK  all locales complete relative to {base_lang}");
        0
    } else {
        println!();
        println!("{missing} issue(s) found");
        1
    }
}

fn cmd_create(app: &str, language: &str) -> i32 {
    println!(
        r#"[meta]
app = "{app}"
language = "{language}"

[ids]

[strings]
"#
    );
    0
}

struct PackFile {
    path: String,
    crc32: u32,
    size: u32,
}

struct PackInfo {
    tag: String,
    version: String,
    min_i18n_abi: u32,
    signature: Option<[u8; 64]>,
    files: Vec<PackFile>,
}

fn hex_to_bytes(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16)? as u8;
        let lo = (b[i + 1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn parse_key(text: Option<&String>, label: &str) -> Option<Option<[u8; 32]>> {
    match text {
        None => Some(None),
        Some(text) => match hex_to_bytes(text) {
            Some(bytes) if bytes.len() == 32 => {
                let mut key = [0u8; 32];
                key.copy_from_slice(&bytes);
                Some(Some(key))
            }
            _ => {
                eprintln!("ERROR: {} must be 32 hex bytes", label);
                None
            }
        },
    }
}

fn read_pack_manifest(dir: &Path) -> Option<PackInfo> {
    let text = read(&dir.join("locale-pack.toml"))?;
    let text: &'static [u8] = Box::leak(text.into_boxed_slice());
    let storage: &'static mut [libi18n_pack::FileEntry<'static>] = Box::leak(
        vec![libi18n_pack::FileEntry { path: "", crc32: 0, size: 0 }; libi18n_pack::MAX_FILES]
            .into_boxed_slice(),
    );
    let manifest = match libi18n_pack::parse(text, storage) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("ERROR: bad manifest: {e:?}");
            std::process::exit(1);
        }
    };
    Some(PackInfo {
        tag: manifest.tag.to_string(),
        version: manifest.version.to_string(),
        min_i18n_abi: manifest.min_i18n_abi,
        signature: manifest.signature,
        files: manifest
            .files
            .iter()
            .map(|f| PackFile {
                path: f.path.to_string(),
                crc32: f.crc32,
                size: f.size,
            })
            .collect(),
    })
}

fn check_pack(dir: &Path, info: &PackInfo, key: Option<[u8; 32]>) -> bool {
    for entry in &info.files {
        let data = match read(&dir.join(&entry.path)) {
            Some(d) => d,
            None => return false,
        };
        let file = libi18n_pack::FileEntry {
            path: &entry.path,
            crc32: entry.crc32,
            size: entry.size,
        };
        if let Err(e) = libi18n_pack::verify_file(&file, &data) {
            eprintln!("FAIL {}: {e:?}", entry.path);
            return false;
        }
    }
    let entries: Vec<libi18n_pack::FileEntry> = info
        .files
        .iter()
        .map(|f| libi18n_pack::FileEntry {
            path: &f.path,
            crc32: f.crc32,
            size: f.size,
        })
        .collect();
    let manifest = libi18n_pack::Manifest {
        tag: &info.tag,
        version: &info.version,
        min_i18n_abi: info.min_i18n_abi,
        files: &entries,
        signature: info.signature,
    };
    match (info.signature, key) {
        (Some(_), Some(key)) => {
            if let Err(e) = libi18n_pack::verify_signature(&manifest, &key) {
                eprintln!("FAIL signature: {e:?}");
                return false;
            }
            println!("signature ok");
        }
        (Some(_), None) => {
            eprintln!("ERROR: signed pack requires a public key (64 hex chars)");
            return false;
        }
        (None, Some(_)) => {
            eprintln!("FAIL signature: MissingSignature");
            return false;
        }
        (None, None) => println!("unsigned pack"),
    }
    for entry in &info.files {
        println!("ok {} ({} bytes, crc32 {:08x})", entry.path, entry.size, entry.crc32);
    }
    true
}

/// Collect the `.nlt` files for `tag` (and its language directory).
fn collect_nlt(dir: &Path, tag: &str) -> Option<Vec<(String, Vec<u8>)>> {
    let language = tag.split('-').next().unwrap_or(tag);
    let mut names: Vec<(String, String)> = Vec::new();
    for sub in [tag, language] {
        let locale_dir = dir.join(sub);
        if !locale_dir.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&locale_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(".nlt") && !names.iter().any(|(_, n)| n == &name) {
                    names.push((sub.to_string(), name));
                }
            }
        }
    }
    names.sort();
    let mut owned = Vec::new();
    for (sub, name) in names {
        let data = read(&dir.join(&sub).join(&name))?;
        owned.push((format!("{}/{}", sub, name), data));
    }
    Some(owned)
}

/// `nxp-pack <dir> <tag> <out.nxp> [seed]`: build an NXP1 locale package.
fn cmd_nxp_pack(dir: &Path, tag: &str, out_path: &Path, seed: Option<[u8; 32]>) -> i32 {
    let Some(nlts) = collect_nlt(dir, tag) else {
        eprintln!("ERROR: no .nlt files under '{}'", dir.display());
        return 1;
    };
    if nlts.is_empty() {
        eprintln!("ERROR: no .nlt files under '{}'", dir.display());
        return 1;
    }
    let refs: Vec<(&str, &[u8])> = nlts.iter().map(|(p, d)| (p.as_str(), d.as_slice())).collect();
    let mut manifest = vec![0u8; 16 * 1024];
    let n = match seed {
        Some(seed) => libi18n_pack::write_manifest_signed(tag, "1.0.0", &refs, &seed, &mut manifest),
        None => libi18n_pack::write_manifest(tag, "1.0.0", &refs, &mut manifest),
    };
    let n = match n {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: cannot build manifest: {e:?}");
            return 1;
        }
    };
    let mut files: Vec<libneopkg::BuildFile> = Vec::with_capacity(nlts.len() + 1);
    files.push(libneopkg::BuildFile {
        path: "locale-pack.toml",
        data: &manifest[..n],
        flags: 2,
    });
    for (path, data) in &nlts {
        files.push(libneopkg::BuildFile {
            path,
            data,
            flags: 4,
        });
    }
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    let total = match libneopkg::build_into(
        &mut buf,
        &format!("locale.{}", tag),
        "1.0.0",
        &format!("Locale pack {}", tag),
        "x86_64",
        &files,
    ) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: cannot build NXP: {e:?}");
            return 1;
        }
    };
    if let Err(e) = std::fs::write(out_path, &buf[..total]) {
        eprintln!("ERROR: cannot write '{}': {e}", out_path.display());
        return 1;
    }
    println!(
        "nxp: {} catalog(s){} -> {} ({} bytes)",
        nlts.len(),
        if seed.is_some() { " signed manifest" } else { "" },
        out_path.display(),
        total
    );
    0
}

fn nxp_read(path: &Path) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(d) => Some(d),
        Err(e) => {
            eprintln!("ERROR: cannot read '{}': {e}", path.display());
            None
        }
    }
}

fn nxp_find<'a>(nxp: &libneopkg::Nxp<'a>, path: &str) -> Option<&'a [u8]> {
    nxp.files().find(|f| f.path == path).map(|f| f.data)
}

/// Verify the locale manifest and every catalog inside an NXP.
fn nxp_check(nxp: &libneopkg::Nxp<'_>, key: Option<[u8; 32]>) -> bool {
    if let Err(e) = nxp.verify() {
        eprintln!("FAIL nxp crc: {e:?}");
        return false;
    }
    let Some(manifest_bytes) = nxp_find(nxp, "locale-pack.toml") else {
        eprintln!("FAIL locale-pack.toml missing");
        return false;
    };
    let text: &'static [u8] = Box::leak(manifest_bytes.to_vec().into_boxed_slice());
    let storage: &'static mut [libi18n_pack::FileEntry<'static>] = Box::leak(
        vec![libi18n_pack::FileEntry { path: "", crc32: 0, size: 0 }; libi18n_pack::MAX_FILES]
            .into_boxed_slice(),
    );
    let manifest = match libi18n_pack::parse(text, storage) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("FAIL manifest: {e:?}");
            return false;
        }
    };
    if key.is_some() && manifest.signature.is_none() {
        eprintln!("FAIL manifest is unsigned");
        return false;
    }
    if let Some(key) = key {
        if libi18n_pack::verify_signature(&manifest, &key).is_err() {
            eprintln!("FAIL manifest signature");
            return false;
        }
    }
    for entry in manifest.files {
        let Some(data) = nxp_find(nxp, entry.path) else {
            eprintln!("FAIL missing file {}", entry.path);
            return false;
        };
        if let Err(e) = libi18n_pack::verify_file(entry, data) {
            eprintln!("FAIL {}: {e:?}", entry.path);
            return false;
        }
    }
    true
}

fn cmd_nxp_verify(path: &Path, key: Option<[u8; 32]>) -> i32 {
    let Some(data) = nxp_read(path) else { return 1 };
    let nxp = match libneopkg::parse(&data) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("FAIL nxp: {e:?}");
            return 1;
        }
    };
    if nxp_check(&nxp, key) {
        println!("nxp verified: {} file(s)", nxp.header.entry_count);
        0
    } else {
        1
    }
}

fn cmd_nxp_install(path: &Path, root: &Path, key: Option<[u8; 32]>) -> i32 {
    let Some(data) = nxp_read(path) else { return 1 };
    let nxp = match libneopkg::parse(&data) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("FAIL nxp: {e:?}");
            return 1;
        }
    };
    if !nxp_check(&nxp, key) {
        return 1;
    }
    let Some(manifest_bytes) = nxp_find(&nxp, "locale-pack.toml") else {
        return 1;
    };
    let text: &'static [u8] = Box::leak(manifest_bytes.to_vec().into_boxed_slice());
    let storage: &'static mut [libi18n_pack::FileEntry<'static>] = Box::leak(
        vec![libi18n_pack::FileEntry { path: "", crc32: 0, size: 0 }; libi18n_pack::MAX_FILES]
            .into_boxed_slice(),
    );
    let manifest = match libi18n_pack::parse(text, storage) {
        Ok(m) => m,
        Err(_) => return 1,
    };
    let base = root.join("NeoDOS/System/Globalization");
    for entry in manifest.files {
        let Some(data) = nxp_find(&nxp, entry.path) else {
            return 1;
        };
        let dst = base.join(entry.path);
        if let Some(parent) = dst.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("ERROR: cannot create '{}': {e}", parent.display());
                return 1;
            }
        }
        if let Err(e) = std::fs::write(&dst, data) {
            eprintln!("ERROR: cannot write '{}': {e}", dst.display());
            return 1;
        }
        println!("installed {}", entry.path);
    }
    println!("nxp installed: {} file(s) under {}", manifest.files.len(), root.display());
    0
}

fn cmd_pack(dir: &Path, tag: &str, seed: Option<[u8; 32]>) -> i32 {
    let language = tag.split('-').next().unwrap_or(tag);
    let mut names: Vec<(String, String)> = Vec::new();
    for sub in [tag, language] {
        let locale_dir = dir.join(sub);
        if !locale_dir.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&locale_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(".nlt") && !names.iter().any(|(_, n)| n == &name) {
                    names.push((sub.to_string(), name));
                }
            }
        }
    }
    names.sort();
    if names.is_empty() {
        eprintln!("ERROR: no .nlt files under '{}'/{{tag,lang}}", dir.display());
        return 1;
    }
    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
    for (sub, name) in names {
        let data = match read(&dir.join(&sub).join(&name)) {
            Some(d) => d,
            None => return 1,
        };
        owned.push((format!("{}/{}", sub, name), data));
    }
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(p, d)| (p.as_str(), d.as_slice())).collect();
    let mut out = vec![0u8; 16 * 1024];
    let result = match seed {
        Some(seed) => libi18n_pack::write_manifest_signed(tag, "1.0.0", &refs, &seed, &mut out),
        None => libi18n_pack::write_manifest(tag, "1.0.0", &refs, &mut out),
    };
    let n = match result {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: cannot build manifest: {e:?}");
            return 1;
        }
    };
    let path = dir.join("locale-pack.toml");
    if let Err(e) = std::fs::write(&path, &out[..n]) {
        eprintln!("ERROR: cannot write '{}': {e}", path.display());
        return 1;
    }
    println!(
        "packed {} file(s){} -> {}",
        owned.len(),
        if seed.is_some() { " (signed)" } else { "" },
        path.display()
    );
    0
}

fn cmd_verify(dir: &Path, key: Option<[u8; 32]>) -> i32 {
    let Some(info) = read_pack_manifest(dir) else {
        return 1;
    };
    if check_pack(dir, &info, key) {
        println!("verified {} file(s)", info.files.len());
        0
    } else {
        1
    }
}

fn cmd_install(dir: &Path, root: &Path, key: Option<[u8; 32]>) -> i32 {
    let Some(info) = read_pack_manifest(dir) else {
        return 1;
    };
    if !check_pack(dir, &info, key) {
        return 1;
    }
    for entry in &info.files {
        let data = match read(&dir.join(&entry.path)) {
            Some(d) => d,
            None => return 1,
        };
        let dst = root.join("NeoDOS/System/Globalization").join(&entry.path);
        if let Some(parent) = dst.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("ERROR: cannot create '{}': {e}", parent.display());
                return 1;
            }
        }
        if let Err(e) = std::fs::write(&dst, &data) {
            eprintln!("ERROR: cannot write '{}': {e}", dst.display());
            return 1;
        }
        println!("installed {}", entry.path);
    }
    println!("installed {} file(s) under {}", info.files.len(), root.display());
    0
}

fn cmd_uninstall(dir: &Path, root: &Path) -> i32 {
    let Some(info) = read_pack_manifest(dir) else {
        return 1;
    };
    let base = root.join("NeoDOS/System/Globalization");
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in &info.files {
        let dst = base.join(&entry.path);
        match std::fs::remove_file(&dst) {
            Ok(()) => println!("removed {}", entry.path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                println!("missing {}", entry.path)
            }
            Err(e) => {
                eprintln!("ERROR: cannot remove '{}': {e}", dst.display());
                return 1;
            }
        }
        if let Some(parent) = dst.parent() {
            if !dirs.iter().any(|d| d == parent) {
                dirs.push(parent.to_path_buf());
            }
        }
    }
    for dir in dirs {
        let _ = std::fs::remove_dir(&dir);
    }
    println!("uninstalled {} file(s)", info.files.len());
    0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
        std::process::exit(1);
    }
    let code = match args[1].as_str() {
        "validate" if args.len() >= 3 => cmd_validate(Path::new(&args[2])),
        "stats" | "info" if args.len() >= 3 => cmd_stats(Path::new(&args[2])),
        "diff" if args.len() >= 4 => cmd_diff(Path::new(&args[2]), Path::new(&args[3])),
        "check" if args.len() >= 3 => {
            let base = args.get(3).map(|s| s.as_str()).unwrap_or("en-US");
            cmd_check(Path::new(&args[2]), base)
        }
        "create" if args.len() >= 4 => cmd_create(&args[2], &args[3]),
        "pack" if args.len() >= 4 => {
            let seed = match parse_key(args.get(4), "seed") {
                Some(seed) => seed,
                None => return,
            };
            cmd_pack(Path::new(&args[2]), &args[3], seed)
        }
        "verify" if args.len() >= 3 => {
            let key = match parse_key(args.get(3), "public key") {
                Some(key) => key,
                None => return,
            };
            cmd_verify(Path::new(&args[2]), key)
        }
        "nxp-pack" if args.len() >= 5 => {
            let seed = match parse_key(args.get(5), "seed") {
                Some(seed) => seed,
                None => return,
            };
            cmd_nxp_pack(Path::new(&args[2]), &args[3], Path::new(&args[4]), seed)
        }
        "nxp-verify" if args.len() >= 3 => {
            let key = match parse_key(args.get(3), "public key") {
                Some(key) => key,
                None => return,
            };
            cmd_nxp_verify(Path::new(&args[2]), key)
        }
        "nxp-install" if args.len() >= 4 => {
            let key = match parse_key(args.get(4), "public key") {
                Some(key) => key,
                None => return,
            };
            cmd_nxp_install(Path::new(&args[2]), Path::new(&args[3]), key)
        }
        "install" if args.len() >= 4 => {
            let key = match parse_key(args.get(4), "public key") {
                Some(key) => key,
                None => return,
            };
            cmd_install(Path::new(&args[2]), Path::new(&args[3]), key)
        }
        "uninstall" if args.len() >= 4 => {
            cmd_uninstall(Path::new(&args[2]), Path::new(&args[3]))
        }
        _ => {
            usage();
            1
        }
    };
    std::process::exit(code);
}
