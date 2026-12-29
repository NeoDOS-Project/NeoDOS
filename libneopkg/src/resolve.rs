//! Dependency and conflict resolver (v1 linear backtracking, virtual provides).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::Error;
use crate::index::IndexEntry;
use crate::meta::DepEntry;
use crate::version::{Version, VersionReq};

/// Installed package view used by the resolver.
#[derive(Clone, Debug)]
pub struct InstalledPkg {
    pub name: String,
    pub version: Version,
    pub provides: Vec<String>,
    pub conflicts: Vec<DepEntry>,
}

/// One requested package.
#[derive(Clone, Debug)]
pub struct ResolveRequest {
    pub name: String,
    pub req: VersionReq,
}

impl ResolveRequest {
    pub fn new(name: &str, req: VersionReq) -> Self {
        ResolveRequest {
            name: name.to_string(),
            req,
        }
    }
}

/// Result of dependency resolution.
#[derive(Clone, Debug, Default)]
pub struct ResolvePlan {
    /// Packages to install/replace, dependencies first.
    pub install: Vec<IndexEntry>,
    /// Installed/replaced packages to remove first.
    pub remove: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct State {
    chosen: Vec<IndexEntry>,
    removed: Vec<String>,
}

impl State {
    fn provider(&self, name: &str) -> Option<&IndexEntry> {
        self.chosen
            .iter()
            .find(|e| e.name == name || e.provides.iter().any(|p| p == name))
    }
}

fn req_matches(entry_version: &Version, req: &VersionReq) -> bool {
    req.matches(entry_version)
}

fn installed_satisfies(
    installed: &[InstalledPkg],
    removed: &[String],
    name: &str,
    req: &VersionReq,
) -> bool {
    installed.iter().any(|p| {
        !removed.iter().any(|r| r == &p.name)
            && (p.name == name || p.provides.iter().any(|x| x == name))
            && req_matches(&p.version, req)
    })
}

fn is_conflict(entry: &IndexEntry, installed: &[InstalledPkg], state: &State) -> bool {
    for conflict in &entry.conflicts {
        if conflict.name == entry.name {
            continue;
        }
        if state.chosen.iter().any(|c| {
            c.name != entry.name
                && (c.name == conflict.name || c.provides.iter().any(|p| p == &conflict.name))
                && req_matches(&c.version, &conflict.req)
        }) {
            return true;
        }
        if installed.iter().any(|p| {
            p.name != entry.name
                && !state.removed.iter().any(|r| r == &p.name)
                && (p.name == conflict.name || p.provides.iter().any(|x| x == &conflict.name))
                && req_matches(&p.version, &conflict.req)
        }) {
            return true;
        }
    }
    // Inverse conflict: an already chosen or installed package lists `entry`.
    for other in &state.chosen {
        if other.name == entry.name {
            continue;
        }
        if other.conflicts.iter().any(|c| {
            (c.name == entry.name || entry.provides.iter().any(|p| p == &c.name))
                && req_matches(&entry.version, &c.req)
        }) {
            return true;
        }
    }
    for p in installed {
        if state.removed.iter().any(|r| r == &p.name) || p.name == entry.name {
            continue;
        }
        for c in &p.conflicts {
            let matches = c.name == entry.name || entry.provides.iter().any(|x| x == &c.name);
            if matches && req_matches(&entry.version, &c.req) {
                return true;
            }
        }
    }
    false
}

fn check_replaces(entry: &IndexEntry, installed: &[InstalledPkg], state: &mut State) {
    for repl in &entry.replaces {
        if repl.name == entry.name {
            continue;
        }
        let matches = |name: &str, version: &Version, provides: &[String]| {
            (name == repl.name || provides.iter().any(|p| p == &repl.name))
                && req_matches(version, &repl.req)
        };
        let mut removed_names = Vec::new();
        for chosen in &state.chosen {
            if matches(&chosen.name, &chosen.version, &chosen.provides) {
                removed_names.push(chosen.name.clone());
            }
        }
        for p in installed {
            if matches(&p.name, &p.version, &p.provides) && !removed_names.contains(&p.name) {
                removed_names.push(p.name.clone());
            }
        }
        for name in removed_names {
            state.chosen.retain(|c| c.name != name);
            if !state.removed.contains(&name) {
                state.removed.push(name);
            }
        }
    }
}

fn candidates<'a>(
    available: &'a [IndexEntry],
    name: &str,
    req: &VersionReq,
) -> Vec<&'a IndexEntry> {
    let mut out: Vec<&IndexEntry> = available
        .iter()
        .filter(|e| {
            (e.name == name || e.provides.iter().any(|p| p == name)) && req.matches(&e.version)
        })
        .collect();
    out.sort_by(|a, b| b.version.cmp(&a.version));
    out
}

fn resolve_one(
    name: &str,
    req: &VersionReq,
    available: &[IndexEntry],
    installed: &[InstalledPkg],
    state: &mut State,
    stack: &mut Vec<String>,
    depth: usize,
) -> Result<bool, Error> {
    if depth > 64 {
        return Err(Error::DependencyFailed);
    }
    // Already selected?
    if let Some(existing) = state.provider(name) {
        if req_matches(&existing.version, req) {
            return Ok(false);
        }
        // A different version of the same package cannot coexist.
        if existing.name == name {
            // Allow selecting a newer candidate only during upgrade requests;
            // here a direct requirement conflict is fatal.
            return Err(Error::Conflict);
        }
        return Err(Error::Conflict);
    }
    // Already installed and satisfying?
    if installed_satisfies(installed, &state.removed, name, req) {
        return Ok(false);
    }
    if stack.iter().any(|s| s == name) {
        // Cycle: the currently-resolving package will be selected by the
        // caller; if no version matches yet this is a conflict.
        return Err(Error::Conflict);
    }
    let cands = candidates(available, name, req);
    if cands.is_empty() {
        return if available.iter().any(|e| e.name == name) {
            Err(Error::VersionNotFound)
        } else {
            Err(Error::PackageNotFound)
        };
    }
    let mut last_err = Error::Conflict;
    for cand in cands {
        let mut next = state.clone();
        let cand = cand.clone();
        // Same-name installed package is replaced (upgrade/downgrade), so it
        // does not conflict with itself.
        if cand.conflicts.iter().any(|c| c.name == cand.name) {
            // self-conflict entries are ignored by is_conflict too
        }
        check_replaces(&cand, installed, &mut next);
        if is_conflict(&cand, installed, &next) {
            last_err = Error::Conflict;
            continue;
        }
        if next.chosen.iter().any(|c| c.name == cand.name) {
            last_err = Error::SameNameConflict;
            continue;
        }
        next.chosen.push(cand.clone());
        // Installed same-name package will be replaced by the new version.
        if installed.iter().any(|p| p.name == cand.name) && !next.removed.contains(&cand.name) {
            next.removed.push(cand.name.clone());
        }
        stack.push(cand.name.clone());
        let mut ok = true;
        for dep in &cand.deps {
            match resolve_one(
                &dep.name,
                &dep.req,
                available,
                installed,
                &mut next,
                stack,
                depth + 1,
            ) {
                Ok(_) => {}
                Err(e)
                    if dep.optional
                        && matches!(e, Error::PackageNotFound | Error::VersionNotFound) => {}
                Err(e) => {
                    last_err = e;
                    ok = false;
                    break;
                }
            }
        }
        stack.pop();
        if ok {
            *state = next;
            return Ok(true);
        }
    }
    Err(last_err)
}

fn topo_order(entries: &[IndexEntry]) -> Vec<IndexEntry> {
    let mut remaining: Vec<IndexEntry> = entries.to_vec();
    let mut out: Vec<IndexEntry> = Vec::with_capacity(entries.len());
    let mut progress = true;
    while progress && !remaining.is_empty() {
        progress = false;
        let mut i = 0;
        while i < remaining.len() {
            let entry = &remaining[i];
            let deps_pending = entry.deps.iter().any(|d| {
                remaining.iter().any(|other| {
                    other.name != entry.name
                        && (other.name == d.name || other.provides.iter().any(|p| p == &d.name))
                })
            });
            if !deps_pending {
                out.push(remaining.remove(i));
                progress = true;
            } else {
                i += 1;
            }
        }
    }
    out.extend(remaining);
    out
}

/// Resolve packages to install. `include_optional` already encoded in entries.
pub fn resolve(
    requests: &[ResolveRequest],
    installed: &[InstalledPkg],
    available: &[IndexEntry],
) -> Result<ResolvePlan, Error> {
    let mut state = State::default();
    let mut stack = Vec::new();
    for request in requests {
        resolve_one(
            &request.name,
            &request.req,
            available,
            installed,
            &mut state,
            &mut stack,
            0,
        )?;
    }
    let install = topo_order(&state.chosen);
    Ok(ResolvePlan {
        install,
        remove: state.removed,
    })
}

/// Choose the latest available version for `name` with `req` (used by upgrade).
pub fn latest_matching(
    available: &[IndexEntry],
    name: &str,
    req: &VersionReq,
) -> Option<IndexEntry> {
    let mut cands: Vec<&IndexEntry> = available
        .iter()
        .filter(|e| {
            (e.name == name || e.provides.iter().any(|p| p == name)) && req.matches(&e.version)
        })
        .collect();
    cands.sort_by(|a, b| a.version.cmp(&b.version));
    cands.last().map(|e| (*e).clone())
}

/// Check a package metadata's conflicts against installed packages.
pub fn conflicts_with_installed(entry: &IndexEntry, installed: &[InstalledPkg]) -> bool {
    let state = State::default();
    is_conflict(entry, installed, &state)
}

/// Parse dependency requirement helper for callers.
pub fn parse_dep(text: &str, optional: bool) -> Result<DepEntry, Error> {
    DepEntry::parse(text, optional)
}
