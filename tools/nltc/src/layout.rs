//! Per-app NLT source layout (`--repo <root>` mode).
//!
//! Discovers `userbin/<app>/locale/<lang>.toml` and `tools/<app>/locale/<lang>.toml`
//! and reuses the exact same coverage report, keymap writer and NLT builder as
//! the classic `<locale-dir>/<lang>/<app>.toml` layout (external language packs).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{
    build_nlt, catalog_id_map, options_from_args, read_source, report_coverage, write_keymap,
    BuildOptions, NltSource,
};

/// One `<app>/locale/<lang>.toml` source file discovered in a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoCatalog {
    pub app: String,
    pub lang: String,
    pub path: PathBuf,
}

fn valid_lang_stem(lang: &str) -> bool {
    !lang.is_empty()
        && lang
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn sorted_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Discover all `<group>/<app>/locale/<lang>.toml` files under `root` (`userbin`
/// and `tools`), sorted by `(lang, app)`. Duplicate `(lang, app)` pairs across
/// groups are rejected instead of silently overwriting one another.
pub fn discover_repo_catalogs(root: &Path) -> Result<Vec<RepoCatalog>, String> {
    if !root.is_dir() {
        return Err(format!("repo root '{}' is not a directory", root.display()));
    }

    let mut out = Vec::new();
    for group in ["userbin", "tools"] {
        for app_dir in sorted_subdirs(&root.join(group)) {
            let locale_dir = app_dir.join("locale");
            if !locale_dir.is_dir() {
                continue;
            }
            let app = app_dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("non-UTF-8 app directory '{}'", app_dir.display()))?
                .to_string();

            let mut files: Vec<PathBuf> = std::fs::read_dir(&locale_dir)
                .map_err(|e| format!("cannot read '{}': {e}", locale_dir.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("toml")
                })
                .collect();
            files.sort();

            for path in files {
                let lang = path
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                if !valid_lang_stem(&lang) {
                    return Err(format!(
                        "invalid language file stem '{lang}' in '{}' (expected <lang>.toml)",
                        locale_dir.display()
                    ));
                }
                out.push(RepoCatalog { app: app.clone(), lang, path });
            }
        }
    }

    out.sort_by(|a, b| (&a.lang, &a.app).cmp(&(&b.lang, &b.app)));
    for pair in out.windows(2) {
        if pair[0].lang == pair[1].lang && pair[0].app == pair[1].app {
            return Err(format!(
                "duplicate catalog for app '{}' in language '{}': '{}' and '{}'",
                pair[0].app,
                pair[0].lang,
                pair[0].path.display(),
                pair[1].path.display()
            ));
        }
    }
    Ok(out)
}

fn load_validated(rc: &RepoCatalog) -> Result<NltSource, String> {
    let source = read_source(&rc.path)
        .map_err(|_| format!("failed to read '{}'", rc.path.display()))?;
    if source.meta.app != rc.app {
        return Err(format!(
            "{}: meta.app '{}' does not match crate directory '{}'",
            rc.path.display(),
            source.meta.app,
            rc.app
        ));
    }
    if source.meta.language != rc.lang {
        return Err(format!(
            "{}: meta.language '{}' does not match file name '{}'",
            rc.path.display(),
            source.meta.language,
            rc.lang
        ));
    }
    Ok(source)
}

fn check_coverage(root: &Path, base_lang: &str) -> i32 {
    let catalogs = match discover_repo_catalogs(root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 2;
        }
    };
    if catalogs.is_empty() {
        eprintln!(
            "ERROR: no per-app NLT sources found under '{}' (expected userbin/<app>/locale/<lang>.toml)",
            root.display()
        );
        return 2;
    }

    let mut all: BTreeMap<String, BTreeMap<String, BTreeMap<String, u32>>> = BTreeMap::new();
    for rc in &catalogs {
        let source = match load_validated(rc) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("ERROR: {e}");
                return 2;
            }
        };
        all.entry(rc.lang.clone())
            .or_default()
            .insert(rc.app.clone(), catalog_id_map(&source));
    }

    report_coverage(&all, base_lang, "ERROR: no per-app locales found")
}

fn generate_keymap(root: &Path, lang: &str, output: Option<&Path>) -> i32 {
    let catalogs = match discover_repo_catalogs(root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 2;
        }
    };
    let mut for_lang: Vec<&RepoCatalog> = catalogs.iter().filter(|rc| rc.lang == lang).collect();
    for_lang.sort_by(|a, b| a.app.cmp(&b.app));

    if for_lang.is_empty() {
        eprintln!(
            "ERROR: no per-app catalogs for language '{lang}' under '{}'",
            root.display()
        );
        return 2;
    }

    let mut files = Vec::with_capacity(for_lang.len());
    for rc in for_lang {
        if let Err(e) = load_validated(rc) {
            eprintln!("ERROR: {e}");
            return 2;
        }
        files.push(rc.path.clone());
    }
    write_keymap(&files, output);
    0
}

fn generate_all(root: &Path, out_dir: &Path, opts: &BuildOptions) -> i32 {
    let catalogs = match discover_repo_catalogs(root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 2;
        }
    };
    if catalogs.is_empty() {
        eprintln!("ERROR: no per-app NLT sources found under '{}'", root.display());
        return 1;
    }

    let mut compiled = 0u32;
    let mut failed = 0u32;
    for rc in &catalogs {
        let source = match load_validated(rc) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  ERROR: {e}");
                failed += 1;
                continue;
            }
        };
        let output = out_dir.join(&rc.lang).join(format!("{}.nlt", rc.app));
        eprintln!("Compiling: {} ...", rc.path.display());
        match build_nlt(&source, opts, false) {
            Ok(nlt) => {
                let write_result = output
                    .parent()
                    .map(std::fs::create_dir_all)
                    .unwrap_or(Ok(()))
                    .and_then(|()| std::fs::write(&output, &nlt));
                match write_result {
                    Ok(()) => {
                        eprintln!("  -> {} ({} bytes)", output.display(), nlt.len());
                        compiled += 1;
                    }
                    Err(e) => {
                        eprintln!("  ERROR: write failed: {e}");
                        failed += 1;
                    }
                }
            }
            Err(e) => {
                eprintln!("  ERROR: {e}");
                failed += 1;
            }
        }
    }
    eprintln!("\nResult: {compiled} compiled, {failed} failed");
    if failed > 0 {
        1
    } else {
        0
    }
}

fn print_repo_usage() {
    eprintln!("Per-app layout usage (--repo <root>):");
    eprintln!("  nltc --check-coverage --repo <root> [base-lang]");
    eprintln!("  nltc --generate-keymap --repo <root> [--lang <lang>] [out.rs]");
    eprintln!("  nltc --generate-all --repo <root> [out-dir] [options]");
}

/// Entry point for any `nltc` invocation passing `--repo`.
pub fn run_repo_command(args: &[String]) -> i32 {
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    if !matches!(cmd, "--check-coverage" | "--generate-keymap" | "--generate-all") {
        eprintln!(
            "ERROR: --repo is only supported with --check-coverage, --generate-keymap or --generate-all"
        );
        print_repo_usage();
        return 2;
    }

    let mut root: Option<PathBuf> = None;
    let mut lang: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                if root.is_some() || i + 1 >= args.len() {
                    eprintln!("ERROR: --repo expects a single <repo-root> directory");
                    return 2;
                }
                root = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--lang" => {
                if lang.is_some() || i + 1 >= args.len() {
                    eprintln!("ERROR: --lang expects a single language tag");
                    return 2;
                }
                lang = Some(args[i + 1].clone());
                i += 2;
            }
            "--sign-key" => {
                if i + 1 >= args.len() {
                    eprintln!("ERROR: --sign-key expects a hex seed");
                    return 2;
                }
                i += 2;
            }
            "--no-compress" | "--utf16" | "--no-sign" | "--verbose" => {
                i += 1;
            }
            other if other.starts_with("--") => {
                eprintln!("ERROR: unknown option '{other}' for --repo mode");
                print_repo_usage();
                return 2;
            }
            _ => {
                positional.push(args[i].clone());
                i += 1;
            }
        }
    }

    let Some(root) = root else {
        eprintln!("ERROR: --repo <root> is required");
        print_repo_usage();
        return 2;
    };

    match cmd {
        "--check-coverage" => {
            if positional.len() > 1 || (lang.is_some() && !positional.is_empty()) {
                print_repo_usage();
                return 2;
            }
            let base = lang
                .as_deref()
                .or_else(|| positional.first().map(String::as_str))
                .unwrap_or("en-US");
            check_coverage(&root, base)
        }
        "--generate-keymap" => {
            if positional.len() > 1 {
                print_repo_usage();
                return 2;
            }
            let lang = lang.as_deref().unwrap_or("en-US");
            let output = positional.first().map(PathBuf::from);
            generate_keymap(&root, lang, output.as_deref())
        }
        "--generate-all" => {
            if positional.len() > 1 || lang.is_some() {
                print_repo_usage();
                return 2;
            }
            let out_dir = positional
                .first()
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("target").join("nlt"));
            let opts = options_from_args(args, 2);
            generate_all(&root, &out_dir, &opts)
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "nltc-layout-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_toml(path: &Path, app: &str, lang: &str, extra_key: bool) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let extra = if extra_key { "EXTRA = 1002\n" } else { "" };
        let extra_str = if extra_key { "EXTRA = 'extra'\n" } else { "" };
        std::fs::write(
            path,
            format!(
                "[meta]\napp = \"{app}\"\nlanguage = \"{lang}\"\n\n[ids]\nHELLO = 1001\n{extra}\n[strings]\nHELLO = 'hello'\n{extra_str}"
            ),
        )
        .unwrap();
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn discovers_userbin_and_tools_sorted_and_rejects_duplicates() {
        let root = temp_dir("discover");
        write_toml(&root.join("userbin/zeta/locale/es-ES.toml"), "zeta", "es-ES", false);
        write_toml(&root.join("userbin/alpha/locale/en-US.toml"), "alpha", "en-US", false);
        write_toml(&root.join("tools/beta/locale/en-US.toml"), "beta", "en-US", false);

        let found = discover_repo_catalogs(&root).unwrap();
        let pairs: Vec<(&str, &str)> = found
            .iter()
            .map(|c| (c.lang.as_str(), c.app.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![("en-US", "alpha"), ("en-US", "beta"), ("es-ES", "zeta")]
        );

        write_toml(&root.join("tools/alpha/locale/en-US.toml"), "alpha", "en-US", false);
        assert!(discover_repo_catalogs(&root).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn repo_coverage_matches_languages_and_validates_meta() {
        let root = temp_dir("coverage");
        write_toml(&root.join("userbin/alpha/locale/en-US.toml"), "alpha", "en-US", false);
        write_toml(&root.join("userbin/alpha/locale/es-ES.toml"), "alpha", "es-ES", false);
        write_toml(&root.join("tools/beta/locale/en-US.toml"), "beta", "en-US", false);
        write_toml(&root.join("tools/beta/locale/es-ES.toml"), "beta", "es-ES", false);

        let root_s = root.to_str().unwrap();
        assert_eq!(
            run_repo_command(&args(&["nltc", "--check-coverage", "--repo", root_s, "en-US"])),
            0
        );

        // Missing key in one locale fails coverage with exit code 1.
        write_toml(&root.join("tools/beta/locale/es-ES.toml"), "beta", "es-ES", true);
        assert_eq!(
            run_repo_command(&args(&["nltc", "--check-coverage", "--repo", root_s, "en-US"])),
            1
        );
        write_toml(&root.join("tools/beta/locale/es-ES.toml"), "beta", "es-ES", false);

        // Wrong meta.language inside <lang>.toml is rejected with exit code 2.
        write_toml(&root.join("userbin/alpha/locale/es-ES.toml"), "alpha", "en-US", false);
        assert_eq!(
            run_repo_command(&args(&["nltc", "--check-coverage", "--repo", root_s, "en-US"])),
            2
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn repo_keymap_is_byte_identical_to_classic_locale_dir_keymap() {
        let root = temp_dir("keymap-repo");
        let classic = temp_dir("keymap-classic");

        write_toml(&root.join("userbin/alpha/locale/en-US.toml"), "alpha", "en-US", false);
        write_toml(&root.join("tools/beta/locale/en-US.toml"), "beta", "en-US", true);

        // Classic layout: <dir>/<app>.toml files in en-US directory.
        std::fs::create_dir_all(classic.join("en-US")).unwrap();
        std::fs::copy(
            root.join("userbin/alpha/locale/en-US.toml"),
            classic.join("en-US/alpha.toml"),
        )
        .unwrap();
        std::fs::copy(
            root.join("tools/beta/locale/en-US.toml"),
            classic.join("en-US/beta.toml"),
        )
        .unwrap();

        let repo_out = root.join("keymap.rs");
        let classic_out = classic.join("keymap.rs");
        super::super::cmd_generate_keymap(&classic.join("en-US"), Some(&classic_out));

        let rc = run_repo_command(&args(&[
            "nltc",
            "--generate-keymap",
            "--repo",
            root.to_str().unwrap(),
            repo_out.to_str().unwrap(),
        ]));
        assert_eq!(rc, 0);
        assert_eq!(
            std::fs::read(&repo_out).unwrap(),
            std::fs::read(&classic_out).unwrap()
        );

        // Unknown language fails rather than emitting an empty keymap.
        assert_eq!(
            run_repo_command(&args(&[
                "nltc",
                "--generate-keymap",
                "--repo",
                root.to_str().unwrap(),
                "--lang",
                "fr-FR"
            ])),
            2
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&classic);
    }

    #[test]
    fn repo_generate_all_writes_target_nlt_tree() {
        let root = temp_dir("genall");
        write_toml(&root.join("userbin/alpha/locale/en-US.toml"), "alpha", "en-US", false);
        write_toml(&root.join("tools/beta/locale/es-ES.toml"), "beta", "es-ES", false);

        let rc = run_repo_command(&args(&[
            "nltc",
            "--generate-all",
            "--repo",
            root.to_str().unwrap(),
            "--no-sign",
        ]));
        assert_eq!(rc, 0);
        assert!(root.join("target/nlt/en-US/alpha.nlt").is_file());
        assert!(root.join("target/nlt/es-ES/beta.nlt").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }
}
