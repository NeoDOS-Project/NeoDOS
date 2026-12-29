//! NeoGet CLI (NT-style switches) and formatting helpers.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use libneodos::{i18n, syscall};
use libneopkg::guest::{is_admin, os_version, GuestDownloader, GuestFs, RegistryStore};
use libneopkg::{Engine, Error, FileStatus, InstallOptions, VersionReq};

const APP_NAME: &str = "neoget";

fn out(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}
fn out_line(s: &str) {
    out(s.as_bytes());
    out(b"\r\n");
}
fn err_line(s: &str) {
    err(s.as_bytes());
    err(b"\r\n");
}
fn fail(msg: &str) -> ! {
    err(b"neoget: ");
    err_line(msg);
    syscall::sys_exit(1)
}
fn fail_err(e: Error) -> ! {
    err(b"neoget: ERROR: ");
    err_line(e.as_str());
    syscall::sys_exit(1)
}
fn num(mut v: u64) -> String {
    let mut b = [0u8; 20];
    let mut i = b.len();
    if v == 0 {
        return "0".to_string();
    }
    while v > 0 {
        i -= 1;
        b[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    core::str::from_utf8(&b[i..]).unwrap_or("0").to_string()
}
fn bool_str(v: bool) -> &'static str {
    if v {
        "yes"
    } else {
        "no"
    }
}

fn usage() {
    out_line("NeoGet - NeoDOS package manager");
    out_line("Usage: neoget /COMMAND [options] [arguments]");
    out_line("");
    out_line("Commands:");
    out_line("  /INSTALL <path|url|name>   Install a .nxp/.nxb, URL or repository package");
    out_line("  /REMOVE <name>             Remove an installed package");
    out_line("  /UPGRADE                   Upgrade all upgradable packages");
    out_line("  /UPDATE                    Sync repository indexes");
    out_line("  /SEARCH <query>            Search repository indexes");
    out_line("  /LIST                      List installed packages");
    out_line("  /INFO <name|file>          Show package details");
    out_line("  /VERIFY <name> | /ALL      Verify installed file integrity");
    out_line("  /FILES <name>              List files owned by a package");
    out_line("  /DEPENDS <name>            Show package dependencies");
    out_line("  /REPO /LIST                Manage repositories");
    out_line("  /CACHE /CLEAN              Clean downloaded package cache");
    out_line("  /HISTORY                   Show transaction history");
    out_line("  /DOCTOR                    Diagnose package issues");
    out_line("  /TRUST /LIST               Manage trusted Ed25519 keys");
    out_line("  /POLICY                    Show/set signature policy");
    out_line("  /RECOVER                   Roll back interrupted transactions");
    out_line("  /?                         Show this help");
    out_line("");
    out_line("Options: /REINSTALL /DOWNGRADE /OFFLINE /FORCE /ALL /CORE /YES");
    out_line("         /LIMIT:<n> /NAME:<n> /URL:<url> /KEY:<hex> /PRIORITY:<n>");
    out_line("         /ALLOW-UNSIGNED:<0|1> /FILE:<path>");
}

fn switch_name(tok: &[u8]) -> &[u8] {
    let end = tok.iter().position(|&b| b == b':').unwrap_or(tok.len());
    &tok[..end]
}
fn eq_sw(tok: &[u8], name: &[u8]) -> bool {
    libntargs::eq_switch(switch_name(tok), name)
}
fn sw_val<'a>(tokens: &[&'a [u8]], name: &[u8]) -> Option<&'a str> {
    for t in tokens {
        if let Some(v) = libntargs::switch_value(t, name) {
            return core::str::from_utf8(v).ok();
        }
    }
    None
}
fn has_sw(tokens: &[&[u8]], name: &[u8]) -> bool {
    tokens.iter().any(|t| eq_sw(t, name))
}
fn positional<'a>(tokens: &[&'a [u8]]) -> Option<&'a str> {
    tokens
        .iter()
        .skip(1)
        .find(|t| !libntargs::is_switch(t))
        .and_then(|t| core::str::from_utf8(t).ok())
}
fn command_value<'a>(tokens: &[&'a [u8]], name: &[u8]) -> Option<&'a str> {
    if let Some(v) = sw_val(tokens, name) {
        return Some(v);
    }
    positional(tokens)
}

fn print_inspection(eng: &mut Engine<'_>, target: &str) {
    match eng.inspect_target(target) {
        Ok(i) => {
            out_line(&format!("Name:        {}", i.meta.name));
            out_line(&format!("Version:     {}", i.meta.version));
            out_line(&format!("Kind:        {}", i.meta.kind.as_str()));
            out_line(&format!("Arch:        {}", i.meta.arch));
            out_line(&format!("Release:     {}", i.meta.release_counter));
            out_line(&format!("Signed:      {}", bool_str(i.signed)));
            if let Some(kid) = i.key_id {
                out_line(&format!("KeyID:       {:08x}", kid));
            }
            out_line(&format!("Files:       {}", i.file_count));
            out_line(&format!("Size:        {}", i.total_size));
            if !i.meta.description.is_empty() {
                out_line(&format!("Description: {}", i.meta.description));
            }
            if !i.meta.deps.is_empty() {
                out_line("Dependencies:");
                for d in &i.meta.deps {
                    out_line(&format!("  {} {}", d.name, d.req));
                }
            }
        }
        Err(e) => fail_err(e),
    }
}

fn print_record(rec: &libneopkg::PackageRecord) {
    out_line(&format!("Name:        {}", rec.name));
    out_line(&format!("Version:     {}", rec.version));
    out_line(&format!("Kind:        {}", rec.kind.as_str()));
    out_line(&format!("InstallPath: {}", rec.install_path));
    out_line(&format!("State:       {}", rec.state));
    out_line(&format!("Release:     {}", rec.release_counter));
    out_line(&format!(
        "Core/Boot:   {}/{}",
        bool_str(rec.core),
        bool_str(rec.boot)
    ));
    out_line(&format!("Files:       {}", rec.files.len()));
    if !rec.description.is_empty() {
        out_line(&format!("Description: {}", rec.description));
    }
    if !rec.deps.is_empty() {
        out_line("Dependencies:");
        for (n, r) in &rec.deps {
            out_line(&format!("  {} {}", n, r));
        }
    }
}

fn report_install(r: &libneopkg::InstallReport) {
    out_line(&format!(
        "Installed {} package(s), {} file(s) written, {} removed (transaction {})",
        r.packages.len(),
        r.files_written,
        r.files_removed,
        r.transaction
    ));
    for (n, v) in &r.packages {
        out_line(&format!("  {} {}", n, v));
    }
    for n in &r.removed {
        out_line(&format!("  removed {}", n));
    }
}

fn cmd_install(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let Some(target) = command_value(tokens, b"/INSTALL") else {
        fail("missing package path, URL or name");
    };
    let opts = InstallOptions {
        allow_reinstall: has_sw(tokens, b"/REINSTALL") || has_sw(tokens, b"/FORCE"),
        allow_downgrade: has_sw(tokens, b"/DOWNGRADE"),
    };
    let result = if has_sw(tokens, b"/OFFLINE") {
        eng.install_offline(target, opts)
    } else {
        eng.install_target(target, opts)
    };
    match result {
        Ok(r) => {
            report_install(&r);
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_remove(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let Some(name) = command_value(tokens, b"/REMOVE") else {
        fail("missing package name");
    };
    match eng.remove_package(name, has_sw(tokens, b"/FORCE")) {
        Ok(r) => {
            out_line(&format!(
                "Removed {} {} ({} file(s), transaction {})",
                r.name, r.version, r.files_removed, r.transaction
            ));
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_upgrade(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let opts = InstallOptions {
        allow_reinstall: false,
        allow_downgrade: has_sw(tokens, b"/DOWNGRADE"),
    };
    match eng.upgrade_all(opts) {
        Ok(r) => {
            if r.upgraded.is_empty() {
                out_line("Everything is up to date.");
            } else {
                out_line(&format!(
                    "Upgraded {} package(s) (transaction {})",
                    r.upgraded.len(),
                    r.transaction
                ));
                for (n, from, to) in &r.upgraded {
                    out_line(&format!("  {} {} -> {}", n, from, to));
                }
            }
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_update(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let result = if let Some(name) = sw_val(tokens, b"/NAME") {
        eng.sync_repo(name)
            .map(|n| alloc::vec![(name.to_string(), n)])
    } else {
        eng.update_all()
    };
    match result {
        Ok(list) => {
            if list.is_empty() {
                out_line("No enabled repositories.");
            }
            for (name, count) in list {
                out_line(&format!("Synced {} ({} package(s))", name, count));
            }
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_search(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let Some(query) = positional(tokens) else {
        fail("missing search query");
    };
    match eng.search(query) {
        Ok(results) => {
            if results.is_empty() {
                out_line("No matching packages.");
            }
            for e in results {
                out_line(&format!(
                    "{} {} [{}] ({})",
                    e.name,
                    e.version,
                    e.kind.as_str(),
                    if e.repo.is_empty() { "local" } else { &e.repo }
                ));
            }
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_list(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    match eng.list_packages() {
        Ok(list) => {
            let core_only = has_sw(tokens, b"/CORE");
            let mut count = 0;
            for p in list {
                if core_only && !p.core {
                    continue;
                }
                out_line(&format!("{} {} ({})", p.name, p.version, p.kind.as_str()));
                count += 1;
            }
            out_line(&format!("{} package(s) installed", count));
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_info(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let Some(target) = command_value(tokens, b"/INFO") else {
        fail("missing package name or file");
    };
    if let Ok(Some(rec)) = eng.find_installed(target) {
        print_record(&rec);
        syscall::sys_exit(0);
    }
    if target.ends_with(".nxp")
        || target.contains('\\')
        || target.contains(':')
        || target.starts_with("http")
    {
        print_inspection(eng, target);
        syscall::sys_exit(0);
    }
    match eng.repo_find(target, &VersionReq::any()) {
        Ok(Some(e)) => {
            out_line(&format!("Name:        {}", e.name));
            out_line(&format!("Version:     {}", e.version));
            out_line(&format!("Kind:        {}", e.kind.as_str()));
            out_line(&format!("Repository:  {}", e.repo));
            out_line(&format!("Path:        {}", e.path));
            out_line(&format!("Size:        {}", e.size));
            out_line(&format!("Release:     {}", e.release_counter));
            syscall::sys_exit(0);
        }
        Ok(None) => fail("package not found"),
        Err(e) => fail_err(e),
    }
}

fn cmd_verify(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let mut failed = false;
    if has_sw(tokens, b"/ALL") {
        match eng.verify_all() {
            Ok(reports) => {
                for r in reports {
                    if r.ok {
                        out_line(&format!("OK {} {}", r.name, r.version));
                    } else {
                        failed = true;
                        out_line(&format!("FAIL {} {}", r.name, r.version));
                        for f in r.files {
                            if f.status != FileStatus::Ok {
                                out_line(&format!(
                                    "  {} {}",
                                    f.path,
                                    if f.status == FileStatus::Missing {
                                        "missing"
                                    } else {
                                        "modified"
                                    }
                                ));
                            }
                        }
                    }
                }
            }
            Err(e) => fail_err(e),
        }
    } else {
        let Some(name) = command_value(tokens, b"/VERIFY") else {
            fail("missing package name or /ALL");
        };
        match eng.verify_package(name) {
            Ok(r) => {
                if r.ok {
                    out_line(&format!(
                        "OK {} {} ({} files)",
                        r.name,
                        r.version,
                        r.files.len()
                    ));
                } else {
                    failed = true;
                    out_line(&format!("FAIL {} {}", r.name, r.version));
                    for f in r.files {
                        if f.status != FileStatus::Ok {
                            out_line(&format!(
                                "  {} {}",
                                f.path,
                                if f.status == FileStatus::Missing {
                                    "missing"
                                } else {
                                    "modified"
                                }
                            ));
                        }
                    }
                }
            }
            Err(e) => fail_err(e),
        }
    }
    syscall::sys_exit(if failed { 1 } else { 0 })
}

fn cmd_files(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let Some(name) = command_value(tokens, b"/FILES") else {
        fail("missing package name");
    };
    match eng.find_installed(name) {
        Ok(Some(rec)) => {
            for f in rec.files {
                out_line(&format!("{} {:08x}", f.path, f.crc32));
            }
            syscall::sys_exit(0);
        }
        Ok(None) => fail("package not installed"),
        Err(e) => fail_err(e),
    }
}

fn cmd_depends(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let Some(name) = command_value(tokens, b"/DEPENDS") else {
        fail("missing package name");
    };
    match eng.find_installed(name) {
        Ok(Some(rec)) => {
            if rec.deps.is_empty() {
                out_line("No dependencies.");
            }
            for (n, req) in rec.deps {
                let status = match eng.find_installed(&n) {
                    Ok(Some(_)) => "installed",
                    _ => "missing",
                };
                out_line(&format!("{} {} [{}]", n, req, status));
            }
            syscall::sys_exit(0);
        }
        Ok(None) => fail("package not installed"),
        Err(e) => fail_err(e),
    }
}

fn cmd_repo(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    if has_sw(tokens, b"/LIST")
        || !has_sw(tokens, b"/ADD")
            && !has_sw(tokens, b"/REMOVE")
            && !has_sw(tokens, b"/SYNC")
            && !has_sw(tokens, b"/PRIORITY")
    {
        match eng.list_repos() {
            Ok(repos) => {
                if repos.is_empty() {
                    out_line("No repositories configured.");
                }
                for r in repos {
                    out_line(&format!(
                        "{} {} priority={} enabled={} synced={}",
                        r.name,
                        r.url,
                        r.priority,
                        bool_str(r.enabled),
                        if r.last_sync == 0 {
                            "never".to_string()
                        } else {
                            num(r.last_sync)
                        }
                    ));
                }
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/ADD") {
        let Some(name) = sw_val(tokens, b"/NAME") else {
            fail("missing /NAME:<repo>");
        };
        let Some(url) = sw_val(tokens, b"/URL") else {
            fail("missing /URL:<url>");
        };
        let key = sw_val(tokens, b"/KEY");
        let priority = sw_val(tokens, b"/PRIORITY").and_then(|v| v.parse::<u32>().ok());
        match eng.add_repo(name, url, key, priority) {
            Ok(r) => {
                out_line(&format!("Repository {} added ({}).", r.name, r.url));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/REMOVE") {
        let Some(name) = sw_val(tokens, b"/NAME") else {
            fail("missing /NAME:<repo>");
        };
        match eng.remove_repo(name) {
            Ok(()) => {
                out_line(&format!("Repository {} removed.", name));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/PRIORITY") {
        let Some(name) = sw_val(tokens, b"/NAME") else {
            fail("missing /NAME:<repo>");
        };
        let Some(value) = sw_val(tokens, b"/VALUE").and_then(|v| v.parse::<u32>().ok()) else {
            fail("missing /VALUE:<n>");
        };
        match eng.set_repo_priority(name, value) {
            Ok(()) => {
                out_line(&format!("Repository {} priority set to {}.", name, value));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/SYNC") {
        let result = if let Some(name) = sw_val(tokens, b"/NAME") {
            eng.sync_repo(name)
                .map(|n| alloc::vec![(name.to_string(), n)])
        } else {
            eng.update_all()
        };
        match result {
            Ok(list) => {
                for (name, count) in list {
                    out_line(&format!("Synced {} ({} package(s))", name, count));
                }
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    fail("unknown /REPO option");
}

fn cmd_history(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    let limit = sw_val(tokens, b"/LIMIT")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(20);
    match eng.get_history(limit) {
        Ok(list) => {
            if list.is_empty() {
                out_line("No transactions recorded.");
            }
            for h in list {
                out_line(&format!(
                    "{} {} {} {} {} {}",
                    h.id, h.action, h.name, h.version, h.status, h.timestamp
                ));
            }
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_doctor(eng: &mut Engine<'_>) -> ! {
    match eng.doctor() {
        Ok(diags) => {
            if diags.is_empty() {
                out_line("No issues detected.");
            }
            let mut errors = 0;
            for d in diags {
                let level = match d.severity {
                    2 => {
                        errors += 1;
                        "ERROR"
                    }
                    1 => "WARN",
                    _ => "INFO",
                };
                out_line(&format!("[{}] {}: {}", level, d.code, d.message));
            }
            syscall::sys_exit(if errors > 0 { 1 } else { 0 });
        }
        Err(e) => fail_err(e),
    }
}

fn cmd_trust(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    if has_sw(tokens, b"/ADD") {
        let Some(key) = sw_val(tokens, b"/KEY").or_else(|| sw_val(tokens, b"/ADD")) else {
            fail("missing /KEY:<hex> or /ADD:<hex>");
        };
        match eng.trust_add_key(key) {
            Ok(id) => {
                out_line(&format!("Trusted key {:08x} added.", id));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/REMOVE") {
        let Some(kid) = sw_val(tokens, b"/REMOVE").and_then(parse_hex32) else {
            fail("missing /REMOVE:<keyid>");
        };
        match eng.trust_remove_key(kid) {
            Ok(()) => {
                out_line(&format!("Key {:08x} removed.", kid));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/REVOKE") {
        let Some(kid) = sw_val(tokens, b"/REVOKE").and_then(parse_hex32) else {
            fail("missing /REVOKE:<keyid>");
        };
        match eng.trust_revoke(kid) {
            Ok(()) => {
                out_line(&format!("Key {:08x} revoked.", kid));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    if has_sw(tokens, b"/UNREVOKE") {
        let Some(kid) = sw_val(tokens, b"/UNREVOKE").and_then(parse_hex32) else {
            fail("missing /UNREVOKE:<keyid>");
        };
        match eng.trust_unrevoke(kid) {
            Ok(()) => {
                out_line(&format!("Key {:08x} unrevoked.", kid));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    match eng.trust_store() {
        Ok(t) => {
            out_line(&format!(
                "Unsigned packages allowed: {}",
                bool_str(t.allow_unsigned)
            ));
            if t.keys().is_empty() {
                out_line("No trusted keys.");
            }
            for (id, key) in t.keys() {
                out_line(&format!(
                    "{:08x} {} {}",
                    id,
                    libneopkg::hex_encode(key),
                    if t.is_revoked(*id) {
                        "revoked"
                    } else {
                        "trusted"
                    }
                ));
            }
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

fn parse_hex32(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 8 {
        return None;
    }
    u32::from_str_radix(text, 16).ok()
}

fn cmd_policy(eng: &mut Engine<'_>, tokens: &[&[u8]]) -> ! {
    if let Some(v) = sw_val(tokens, b"/ALLOW-UNSIGNED") {
        let allow = matches!(v, "1" | "true" | "yes" | "on");
        match eng.set_allow_unsigned(allow) {
            Ok(()) => {
                out_line(&format!("AllowUnsigned set to {}.", bool_str(allow)));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    }
    match eng.allow_unsigned() {
        Ok(allow) => {
            out_line(&format!("AllowUnsigned = {}", if allow { 1 } else { 0 }));
            syscall::sys_exit(0);
        }
        Err(e) => fail_err(e),
    }
}

pub fn entry() -> ! {
    i18n::i18n_init();
    i18n::i18n_set_app_name(APP_NAME);
    if i18n::i18n_load_from_package().is_err() {
        libneodos::embed_catalogs!("neoget");
        let _ = i18n::i18n_load(APP_NAME);
    }
    let raw = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw);
    if args.is_empty() || libneodos::args::is_help_flag(args) {
        usage();
        syscall::sys_exit(if args.is_empty() { 1 } else { 0 });
    }
    let tokens: Vec<&[u8]> = args
        .split(|&b| b == b' ' || b == b'\t')
        .filter(|t| !t.is_empty())
        .collect();
    let first = tokens[0];
    if !libntargs::is_switch(first) {
        usage();
        fail("commands use NT switches, e.g. /LIST or /INSTALL <file.nxp>");
    }
    let mut store = RegistryStore::new();
    let mut fs = GuestFs::new();
    let mut dl = GuestDownloader::new();
    let version = os_version();
    let mut eng = Engine::new(&mut store, &mut fs, &mut dl, version);

    // Automatic interrupted-transaction recovery on every run except doctor.
    if !eq_sw(first, b"/DOCTOR") {
        let _ = eng.recover();
    }

    if eq_sw(first, b"/INSTALL") {
        cmd_install(&mut eng, &tokens);
    } else if eq_sw(first, b"/REMOVE") {
        cmd_remove(&mut eng, &tokens);
    } else if eq_sw(first, b"/UPGRADE") {
        cmd_upgrade(&mut eng, &tokens);
    } else if eq_sw(first, b"/UPDATE") {
        cmd_update(&mut eng, &tokens);
    } else if eq_sw(first, b"/SEARCH") {
        cmd_search(&mut eng, &tokens);
    } else if eq_sw(first, b"/LIST") {
        cmd_list(&mut eng, &tokens);
    } else if eq_sw(first, b"/INFO") {
        cmd_info(&mut eng, &tokens);
    } else if eq_sw(first, b"/VERIFY") {
        cmd_verify(&mut eng, &tokens);
    } else if eq_sw(first, b"/FILES") {
        cmd_files(&mut eng, &tokens);
    } else if eq_sw(first, b"/DEPENDS") {
        cmd_depends(&mut eng, &tokens);
    } else if eq_sw(first, b"/REPO") {
        cmd_repo(&mut eng, &tokens);
    } else if eq_sw(first, b"/CACHE") || eq_sw(first, b"/CLEAN") {
        match eng.clean_cache() {
            Ok(n) => {
                out_line(&format!("Removed {} cached package(s).", n));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    } else if eq_sw(first, b"/HISTORY") {
        cmd_history(&mut eng, &tokens);
    } else if eq_sw(first, b"/DOCTOR") {
        cmd_doctor(&mut eng);
    } else if eq_sw(first, b"/TRUST") {
        cmd_trust(&mut eng, &tokens);
    } else if eq_sw(first, b"/POLICY") {
        cmd_policy(&mut eng, &tokens);
    } else if eq_sw(first, b"/RECOVER") {
        match eng.recover() {
            Ok(n) => {
                out_line(&format!("Recovered {} transaction(s).", n));
                syscall::sys_exit(0);
            }
            Err(e) => fail_err(e),
        }
    } else if eq_sw(first, b"/VERSION") {
        out_line(env!("CARGO_PKG_VERSION"));
        out_line(if is_admin() { "admin" } else { "user" });
        syscall::sys_exit(0);
    } else {
        usage();
        syscall::sys_exit(2);
    }
}
