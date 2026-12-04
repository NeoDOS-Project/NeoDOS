use std::fs;
use std::path::{Path, PathBuf};

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, out)?;
        } else {
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push((rel, fs::read(&path)?));
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: nxpbuild <dir> <name> <version> <out.nxp>");
        std::process::exit(1);
    }
    let root = PathBuf::from(&args[1]);
    let mut files = Vec::new();
    if let Err(e) = collect(&root, &root, &mut files) {
        eprintln!("ERROR: {}", e);
        std::process::exit(1);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let build: Vec<libneopkg::BuildFile> = files
        .iter()
        .map(|(p, d)| libneopkg::BuildFile {
            path: p,
            data: d,
            flags: if p.ends_with(".nxe") { 1 } else if p.ends_with(".nlt") { 4 } else { 0 },
        })
        .collect();
    let mut buf = vec![0u8; 16 * 1024 * 1024];
    let n = match libneopkg::build_into(&mut buf, &args[2], &args[3], "NeoDOS package", "x86_64", &build) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("ERROR: {e:?}");
            std::process::exit(1);
        }
    };
    if let Err(e) = fs::write(&args[4], &buf[..n]) {
        eprintln!("ERROR: {}", e);
        std::process::exit(1);
    }
    println!("nxp: {} file(s) -> {} ({} bytes)", files.len(), args[4], n);
}
