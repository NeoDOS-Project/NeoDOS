//! `nxpbuild` — host tool for NXP1 packages, NXI1 indexes and NXB1 bundles.
//!
//! Compatible with the pilot invocation
//! `nxpbuild <dir> <name> <version> <out.nxp>` and extended with metadata,
//! signing, repository indexes and deployment bundles.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use libneopkg::{bundle, index, nxp, BuildFile, BuildSpec, IndexEntry, PackageKind};

fn usage() {
    eprintln!("usage:");
    eprintln!("  nxpbuild <dir> <name> <version> <out.nxp> [options]");
    eprintln!("  nxpbuild bundle <out.nxb> <name> <version> <artifact.nxp>... [options]");
    eprintln!("  nxpbuild index <out.nxi> <artifact.nxp>... [options]");
    eprintln!("  nxpbuild verify <file.nxp>");
    eprintln!("  nxpbuild info <file.nxp>");
    eprintln!("  nxpbuild list <file.nxp>");
    eprintln!("  nxpbuild extract <file.nxp> <dir>");
    eprintln!();
    eprintln!("Package options:");
    eprintln!("  --kind app|locale|lib|data|trust.bundle|base");
    eprintln!("  --desc <text> --author <text> --license <text>");
    eprintln!("  --release <u64> --min-os <version>");
    eprintln!("  --dep <name:req> --optional-dep <name:req>");
    eprintln!("  --conflict <name:req> --replace <name:req> --provide <name>");
    eprintln!("  --core --boot --no-kernel");
    eprintln!("  --sign-key <64-hex-seed | @file>");
    eprintln!("  --include <relpath> (repeat: package only these files)");
    eprintln!("  --add <dest>=<source> (repeat: extra packaged file)");
    eprintln!("Index/bundle options:");
    eprintln!("  --timestamp <unix> --min-os <version> --release <u64>");
    eprintln!("  --sign-key <64-hex-seed | @file>");
}

fn parse_seed(text: &str) -> Option<[u8; 32]> {
    let raw = if let Some(path) = text.strip_prefix('@') {
        fs::read_to_string(path).ok()?.trim().to_string()
    } else {
        text.trim().to_string()
    };
    let bytes = libneopkg::hex_decode(&raw)?;
    if bytes.len() != 32 {
        return None;
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&bytes);
    Some(seed)
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel == "neopkg.toml" {
                continue;
            }
            out.push((rel, fs::read(&path)?));
        }
    }
    Ok(())
}

fn read_manifest_file(path: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let mut value = v.trim().to_string();
            if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
                value = value[1..value.len() - 1].to_string();
            }
            map.insert(k.trim().to_string(), value);
        }
    }
    map
}

fn read_manifest(dir: &Path) -> BTreeMap<String, String> {
    read_manifest_file(&dir.join("neopkg.toml"))
}

fn take_opt_value(args: &[String], i: &mut usize) -> String {
    *i += 1;
    if *i >= args.len() {
        eprintln!("ERROR: option {} requires a value", args[*i - 1]);
        process::exit(1);
    }
    args[*i].clone()
}

fn build_package(args: &[String]) -> i32 {
    if args.len() < 4 {
        usage();
        return 1;
    }
    let root = PathBuf::from(&args[0]);
    let mut name = args[1].clone();
    let mut version = args[2].clone();
    let out_path = PathBuf::from(&args[3]);
    let mut desc_opt: Option<String> = None;
    let mut author_opt: Option<String> = None;
    let mut license_opt: Option<String> = None;
    let mut kind_opt: Option<PackageKind> = None;
    let mut release_opt: Option<u64> = None;
    let mut min_os_opt: Option<String> = None;
    let mut core_opt: Option<bool> = None;
    let mut boot_opt: Option<bool> = None;
    let mut no_kernel_opt: Option<bool> = None;
    let mut deps: Vec<String> = Vec::new();
    let mut optional_deps: Vec<String> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    let mut replaces: Vec<String> = Vec::new();
    let mut provides: Vec<String> = Vec::new();
    let mut sign_seed: Option<[u8; 32]> = None;
    let mut includes: Vec<String> = Vec::new();
    let mut added: Vec<(String, PathBuf)> = Vec::new();
    let mut manifest_override: Option<PathBuf> = None;
    let mut i = 4usize;
    while i < args.len() {
        match args[i].as_str() {
            "--kind" => {
                let v = take_opt_value(args, &mut i);
                kind_opt = Some(PackageKind::parse(&v).unwrap_or_else(|| {
                    eprintln!("ERROR: invalid kind {v}");
                    process::exit(1);
                }));
            }
            "--desc" => desc_opt = Some(take_opt_value(args, &mut i)),
            "--author" => author_opt = Some(take_opt_value(args, &mut i)),
            "--license" => license_opt = Some(take_opt_value(args, &mut i)),
            "--release" => {
                release_opt = Some(take_opt_value(args, &mut i).parse().unwrap_or_else(|_| {
                    eprintln!("ERROR: invalid --release");
                    process::exit(1);
                }));
            }
            "--min-os" => min_os_opt = Some(take_opt_value(args, &mut i)),
            "--dep" => deps.push(take_opt_value(args, &mut i)),
            "--optional-dep" => optional_deps.push(take_opt_value(args, &mut i)),
            "--conflict" => conflicts.push(take_opt_value(args, &mut i)),
            "--replace" => replaces.push(take_opt_value(args, &mut i)),
            "--provide" => provides.push(take_opt_value(args, &mut i)),
            "--core" => core_opt = Some(true),
            "--boot" => boot_opt = Some(true),
            "--no-kernel" => no_kernel_opt = Some(true),
            "--name" => name = take_opt_value(args, &mut i),
            "--version" => version = take_opt_value(args, &mut i),
            "--sign-key" => {
                let v = take_opt_value(args, &mut i);
                sign_seed = parse_seed(&v);
                if sign_seed.is_none() {
                    eprintln!("ERROR: --sign-key expects 64 hex chars or @file");
                    process::exit(1);
                }
            }
            "--include" => includes.push(take_opt_value(args, &mut i)),
            "--add" => {
                let spec = take_opt_value(args, &mut i);
                let Some((dest, src)) = spec.split_once('=') else {
                    eprintln!("ERROR: --add expects <dest>=<source>");
                    process::exit(1);
                };
                added.push((dest.replace('\\', "/"), PathBuf::from(src)));
            }
            "--manifest" => {
                let p = PathBuf::from(take_opt_value(args, &mut i));
                manifest_override = Some(p);
            }
            other => {
                eprintln!("ERROR: unknown option {other}");
                process::exit(1);
            }
        }
        i += 1;
    }
    let manifest = match &manifest_override {
        Some(path) => read_manifest_file(path),
        None => read_manifest(&root),
    };
    let description = desc_opt
        .or_else(|| manifest.get("description").cloned())
        .unwrap_or_else(|| "NeoDOS package".into());
    let author = author_opt
        .or_else(|| manifest.get("author").cloned())
        .unwrap_or_else(|| "NeoDOS Team".into());
    let license = license_opt
        .or_else(|| manifest.get("license").cloned())
        .unwrap_or_else(|| "MIT".into());
    let kind = kind_opt
        .or_else(|| manifest.get("kind").and_then(|k| PackageKind::parse(k)))
        .unwrap_or_else(|| PackageKind::from_legacy_name(&name));
    let release = release_opt
        .or_else(|| manifest.get("release").and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0u64);
    let min_os = min_os_opt
        .or_else(|| manifest.get("min_os").cloned())
        .unwrap_or_default();
    let core = core_opt.unwrap_or_else(|| {
        manifest
            .get("core")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false)
    });
    let boot = boot_opt.unwrap_or_else(|| {
        manifest
            .get("boot")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false)
    });
    let no_kernel = no_kernel_opt.unwrap_or_else(|| {
        manifest
            .get("no_kernel")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(true)
    });

    let mut files = Vec::new();
    if includes.is_empty() {
        if let Err(e) = collect(&root, &root, &mut files) {
            eprintln!("ERROR: cannot read {}: {e}", root.display());
            return 1;
        }
    } else {
        for rel in &includes {
            let path = root.join(rel);
            match fs::read(&path) {
                Ok(data) => files.push((rel.replace('\\', "/"), data)),
                Err(e) => {
                    eprintln!("ERROR: cannot read {}: {e}", path.display());
                    return 1;
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
    }
    for (dest, src) in &added {
        match fs::read(src) {
            Ok(data) => files.push((dest.clone(), data)),
            Err(e) => {
                eprintln!("ERROR: cannot read {}: {e}", src.display());
                return 1;
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.is_empty() {
        eprintln!("ERROR: no files in {}", root.display());
        return 1;
    }
    let build_files: Vec<BuildFile<'_>> = files
        .iter()
        .map(|(p, d)| BuildFile {
            path: p,
            data: d,
            flags: if p.ends_with(".nxe") || p.ends_with(".nxl") {
                1
            } else if p.ends_with(".nlt") {
                4
            } else {
                0
            },
        })
        .collect();
    let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
    let opt_refs: Vec<&str> = optional_deps.iter().map(String::as_str).collect();
    let conf_refs: Vec<&str> = conflicts.iter().map(String::as_str).collect();
    let repl_refs: Vec<&str> = replaces.iter().map(String::as_str).collect();
    let prov_refs: Vec<&str> = provides.iter().map(String::as_str).collect();
    let spec = BuildSpec {
        name: &name,
        version: &version,
        description: &description,
        author: &author,
        license: &license,
        arch: "x86_64",
        kind,
        core,
        boot,
        no_kernel,
        min_os: &min_os,
        release_counter: release,
        deps: &dep_refs,
        optional_deps: &opt_refs,
        conflicts: &conf_refs,
        replaces: &repl_refs,
        provides: &prov_refs,
        scripts: ["", "", "", ""],
        files: &build_files,
        sign_seed,
    };
    let mut buf = vec![0u8; 64 * 1024 * 1024];
    let n = match libneopkg::build_package_into(&mut buf, &spec) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: build failed: {e:?}");
            return 1;
        }
    };
    if let Err(e) = fs::write(&out_path, &buf[..n]) {
        eprintln!("ERROR: cannot write {}: {e}", out_path.display());
        return 1;
    }
    println!(
        "nxp: {} file(s){} -> {} ({} bytes)",
        files.len(),
        if sign_seed.is_some() { " signed" } else { "" },
        out_path.display(),
        n
    );
    0
}

fn parse_nxp_file(
    path: &Path,
) -> Result<(Vec<u8>, nxp::Nxp<'static>, libneopkg::PackageMeta), String> {
    let data = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    // Lifetime transgression avoided by parsing metadata on a leaked copy for
    // this short-lived host tool.
    let leaked: &'static [u8] = Box::leak(data.clone().into_boxed_slice());
    let parsed = nxp::parse(leaked).map_err(|e| format!("invalid NXP: {e:?}"))?;
    let meta = parsed.meta().map_err(|e| format!("bad manifest: {e:?}"))?;
    Ok((data, parsed, meta))
}

fn build_index(args: &[String]) -> i32 {
    if args.len() < 2 {
        usage();
        return 1;
    }
    let out_path = PathBuf::from(&args[0]);
    let mut timestamp = 0u64;
    let mut sign_seed: Option<[u8; 32]> = None;
    let mut files: Vec<PathBuf> = Vec::new();
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--timestamp" => {
                timestamp = take_opt_value(args, &mut i).parse().unwrap_or(0);
            }
            "--sign-key" => {
                let v = take_opt_value(args, &mut i);
                sign_seed = parse_seed(&v);
                if sign_seed.is_none() {
                    eprintln!("ERROR: invalid --sign-key");
                    return 1;
                }
            }
            other if other.starts_with("--") => {
                eprintln!("ERROR: unknown option {other}");
                return 1;
            }
            other => files.push(PathBuf::from(other)),
        }
        i += 1;
    }
    if timestamp == 0 {
        timestamp = std::env::var("SOURCE_DATE_EPOCH")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
    }
    let mut entries = Vec::new();
    for path in &files {
        let (raw, parsed, meta) = match parse_nxp_file(path) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("ERROR: {e}");
                return 1;
            }
        };
        parsed
            .verify()
            .map_err(|e| eprintln!("warning: {}: {e:?}", path.display()))
            .ok();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        entries.push(IndexEntry {
            name: meta.name.clone(),
            version: meta.version.clone(),
            kind: meta.kind,
            path: file_name,
            size: raw.len() as u32,
            crc32: libneopkg::crc32(&raw),
            sha256: libneopkg::sha256(&raw),
            release_counter: meta.release_counter,
            min_os: meta.min_os.clone(),
            arch: meta.arch.clone(),
            deps: meta.deps.clone(),
            conflicts: meta.conflicts.clone(),
            replaces: meta.replaces.clone(),
            provides: meta.provides.clone(),
            repo: String::new(),
        });
    }
    let mut buf = vec![0u8; index::MAX_INDEX_BYTES];
    let n = match index::build_into(&mut buf, timestamp, &entries, sign_seed) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: index build failed: {e:?}");
            return 1;
        }
    };
    if let Err(e) = fs::write(&out_path, &buf[..n]) {
        eprintln!("ERROR: cannot write {}: {e}", out_path.display());
        return 1;
    }
    println!(
        "nxi: {} package(s) -> {} ({} bytes)",
        entries.len(),
        out_path.display(),
        n
    );
    0
}

fn build_bundle(args: &[String]) -> i32 {
    if args.len() < 4 {
        usage();
        return 1;
    }
    let out_path = PathBuf::from(&args[0]);
    let name = args[1].clone();
    let version = args[2].clone();
    let mut description = "NeoDOS bundle".to_string();
    let mut min_os = String::new();
    let mut release = 0u64;
    let mut sign_seed: Option<[u8; 32]> = None;
    let mut files: Vec<PathBuf> = Vec::new();
    let mut i = 3usize;
    while i < args.len() {
        match args[i].as_str() {
            "--desc" => description = take_opt_value(args, &mut i),
            "--min-os" => min_os = take_opt_value(args, &mut i),
            "--release" => release = take_opt_value(args, &mut i).parse().unwrap_or(0),
            "--sign-key" => {
                let v = take_opt_value(args, &mut i);
                sign_seed = parse_seed(&v);
                if sign_seed.is_none() {
                    eprintln!("ERROR: invalid --sign-key");
                    return 1;
                }
            }
            other if other.starts_with("--") => {
                eprintln!("ERROR: unknown option {other}");
                return 1;
            }
            other => files.push(PathBuf::from(other)),
        }
        i += 1;
    }
    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
    for path in &files {
        let data = match fs::read(path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("ERROR: cannot read {}: {e}", path.display());
                return 1;
            }
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        owned.push((name, data));
    }
    let artifacts: Vec<bundle::BundleArtifact<'_>> = owned
        .iter()
        .map(|(n, d)| bundle::BundleArtifact { name: n, data: d })
        .collect();
    let mut buf = vec![0u8; 256 * 1024 * 1024];
    let n = match bundle::build_into(
        &mut buf,
        &name,
        &version,
        &description,
        &min_os,
        "x86_64",
        release,
        &artifacts,
        sign_seed,
    ) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: bundle build failed: {e:?}");
            return 1;
        }
    };
    if let Err(e) = fs::write(&out_path, &buf[..n]) {
        eprintln!("ERROR: cannot write {}: {e}", out_path.display());
        return 1;
    }
    println!(
        "msi: {} artifact(s) -> {} ({} bytes)",
        artifacts.len(),
        out_path.display(),
        n
    );
    0
}

fn cmd_verify(args: &[String]) -> i32 {
    if args.is_empty() {
        usage();
        return 1;
    }
    let key_seed = args
        .windows(2)
        .find(|w| w[0] == "--key")
        .and_then(|w| parse_seed(&w[1]));
    match parse_nxp_file(Path::new(&args[0])) {
        Ok((_, parsed, meta)) => match parsed.verify() {
            Ok(()) => {
                println!(
                    "OK {} {} ({} files, signed={})",
                    meta.name,
                    meta.version,
                    parsed.header.entry_count,
                    parsed.is_signed()
                );
                if let Some(seed) = key_seed {
                    let mut trust = libneopkg::TrustStore::new();
                    let pk = libneopkg::public_from_seed(&seed).unwrap();
                    let id = trust.add_key(pk);
                    match parsed.verify_trusted(&trust) {
                        Ok(Some(k)) => {
                            println!("  signature verified key_id={:08x} expected={:08x}", k, id)
                        }
                        Ok(None) => println!("  unsigned (allowed)"),
                        Err(e) => {
                            eprintln!("FAIL signature: {e:?}");
                            return 1;
                        }
                    }
                } else if parsed.is_signed() {
                    match parsed.signature_block() {
                        Ok(Some(sig)) => println!("  signature key_id={:08x}", sig.key_id),
                        _ => {}
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("FAIL: {e:?}");
                1
            }
        },
        Err(e) => {
            eprintln!("FAIL: {e}");
            1
        }
    }
}

fn cmd_info(args: &[String]) -> i32 {
    if args.is_empty() {
        usage();
        return 1;
    }
    match parse_nxp_file(Path::new(&args[0])) {
        Ok((_, parsed, meta)) => {
            println!("Name: {}", meta.name);
            println!("Version: {}", meta.version);
            println!("Kind: {}", meta.kind.as_str());
            println!("Arch: {}", meta.arch);
            println!("Description: {}", meta.description);
            println!("Author: {}", meta.author);
            println!("License: {}", meta.license);
            println!("Release: {}", meta.release_counter);
            println!("Signed: {}", parsed.is_signed());
            println!("Files: {}", parsed.header.entry_count);
            for dep in &meta.deps {
                println!("Dep: {} {} optional={}", dep.name, dep.req, dep.optional);
            }
            0
        }
        Err(e) => {
            eprintln!("FAIL: {e}");
            1
        }
    }
}

fn cmd_list(args: &[String]) -> i32 {
    if args.is_empty() {
        usage();
        return 1;
    }
    match parse_nxp_file(Path::new(&args[0])) {
        Ok((_, parsed, _)) => {
            for f in parsed.files() {
                println!("{:08x} {:>8} {}", f.crc32, f.data.len(), f.path);
            }
            0
        }
        Err(e) => {
            eprintln!("FAIL: {e}");
            1
        }
    }
}

fn cmd_extract(args: &[String]) -> i32 {
    if args.len() < 2 {
        usage();
        return 1;
    }
    let out_dir = Path::new(&args[1]);
    match parse_nxp_file(Path::new(&args[0])) {
        Ok((_, parsed, _)) => {
            if let Err(e) = parsed.verify() {
                eprintln!("FAIL: {e:?}");
                return 1;
            }
            for f in parsed.files() {
                let dst = out_dir.join(f.path);
                if let Some(parent) = dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Err(e) = fs::write(&dst, f.data) {
                    eprintln!("ERROR: {}: {e}", dst.display());
                    return 1;
                }
            }
            0
        }
        Err(e) => {
            eprintln!("FAIL: {e}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        process::exit(1);
    }
    let code = match args[0].as_str() {
        "bundle" => build_bundle(&args[1..]),
        "index" => build_index(&args[1..]),
        "verify" => cmd_verify(&args[1..]),
        "info" => cmd_info(&args[1..]),
        "list" => cmd_list(&args[1..]),
        "extract" => cmd_extract(&args[1..]),
        _ => build_package(&args),
    };
    process::exit(code);
}
