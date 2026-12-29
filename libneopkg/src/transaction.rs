//! Crash-safe userland transaction with backups, same-directory staging and
//! rollback. Uses only existing Ob/VFS syscalls (`FlushFile`, `VfsRename`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::Error;
use crate::fsio::{FileSystem, RECOVERY_DIR};
use crate::store::{HistoryRecord, PackageRecord, PackageStore};

/// One file operation in a transaction.
#[derive(Clone, Debug)]
pub struct TxFile {
    pub dest: String,
    /// `Some` writes/replaces the file; `None` deletes it.
    pub new_data: Option<Vec<u8>>,
}

/// Full transaction request.
#[derive(Clone, Debug, Default)]
pub struct TxRequest {
    pub files: Vec<TxFile>,
    pub record_puts: Vec<PackageRecord>,
    pub record_deletes: Vec<String>,
    /// Best-effort cache copies written after commit.
    pub cache_writes: Vec<(String, Vec<u8>)>,
    pub action: String,
    pub name: String,
    pub version: String,
}

/// Result of a committed transaction.
#[derive(Clone, Debug)]
pub struct TxOutcome {
    pub transaction: u64,
    pub recovery_dir: String,
    pub written: usize,
    pub removed: usize,
}

fn backup_path(txdir: &str, idx: usize) -> String {
    format!("{txdir}\\backup\\{idx}")
}

fn parent_dir(path: &str) -> &str {
    match path.rfind(['\\', '/']) {
        Some(i) if i > 2 => &path[..i],
        _ => "C:\\",
    }
}

/// Staging path in the destination directory so `VfsRename` (same-directory
/// rename) can replace the target atomically. Name is <= 48 bytes.
fn staged_path(tx_id: u64, idx: usize, dest: &str) -> String {
    format!("{}\\ng{:x}_{}.tmp", parent_dir(dest), tx_id, idx)
}

fn manifest_bytes(tx_id: u64, targets: &[(String, bool, Option<String>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, (dest, had_backup, stage)) in targets.iter().enumerate() {
        out.extend_from_slice(
            format!("T {idx} {} {dest}\n", if *had_backup { 1 } else { 0 }).as_bytes(),
        );
        if let Some(stage) = stage {
            out.extend_from_slice(format!("S {idx} {stage}\n").as_bytes());
        }
    }
    let _ = tx_id;
    out
}

struct Target {
    dest: String,
    had_backup: bool,
    stage: Option<String>,
}

fn restore_files(fs: &mut dyn FileSystem, txdir: &str, targets: &[Target]) -> bool {
    let mut ok = true;
    for (idx, target) in targets.iter().enumerate().rev() {
        let backup = backup_path(txdir, idx);
        if fs.exists(&backup) {
            if fs.replace_file(&backup, &target.dest).is_err() {
                ok = false;
            }
        } else if !target.had_backup && fs.exists(&target.dest) {
            if fs.remove_file(&target.dest).is_err() {
                ok = false;
            }
        }
        if let Some(stage) = &target.stage {
            if fs.exists(stage) && fs.remove_file(stage).is_err() {
                ok = false;
            }
        }
    }
    ok
}

fn restore_records(store: &mut dyn PackageStore, old_records: &[(String, Option<PackageRecord>)]) {
    for (name, old) in old_records {
        match old {
            Some(rec) => {
                let _ = store.put_package(rec);
            }
            None => {
                let _ = store.delete_package(name);
            }
        }
    }
    let _ = store.flush();
}

/// Apply a full transaction atomically. The caller has already verified and
/// authorized the package contents and records.
pub fn apply(
    store: &mut dyn PackageStore,
    fs: &mut dyn FileSystem,
    req: &TxRequest,
) -> Result<TxOutcome, Error> {
    if !fs.is_admin() {
        return Err(Error::NotAdmin);
    }
    for (i, f) in req.files.iter().enumerate() {
        for other in &req.files[..i] {
            if other.dest.eq_ignore_ascii_case(&f.dest) {
                return Err(Error::CaseCollision);
            }
        }
    }
    let mut affected: Vec<String> = Vec::new();
    for rec in &req.record_puts {
        if !affected.contains(&rec.name) {
            affected.push(rec.name.clone());
        }
    }
    for name in &req.record_deletes {
        if !affected.contains(name) {
            affected.push(name.clone());
        }
    }
    let mut old_records: Vec<(String, Option<PackageRecord>)> = Vec::new();
    for name in &affected {
        old_records.push((name.clone(), store.get_package(name)?));
    }

    let tx_id = fs.next_tx_id();
    let txdir = format!("{}\\{:x}-{:x}", RECOVERY_DIR, fs.now_unix(), tx_id);
    fs.mkdir_all(&format!("{txdir}\\backup"))?;

    // Back up every existing target before publishing the manifest.
    let mut targets: Vec<Target> = Vec::with_capacity(req.files.len());
    for (idx, file) in req.files.iter().enumerate() {
        let had_backup = fs.exists(&file.dest);
        if had_backup {
            let old = fs.read(&file.dest).map_err(|_| {
                let _ = fs.remove_dir_all(&txdir);
                Error::Io
            })?;
            let backup = backup_path(&txdir, idx);
            fs.write(&backup, &old).map_err(|_| {
                let _ = fs.remove_dir_all(&txdir);
                Error::Io
            })?;
            fs.sync_file(&backup).map_err(|_| {
                let _ = fs.remove_dir_all(&txdir);
                Error::Io
            })?;
        }
        let stage = if file.new_data.is_some() {
            Some(staged_path(tx_id, idx, &file.dest))
        } else {
            None
        };
        targets.push(Target {
            dest: file.dest.clone(),
            had_backup,
            stage,
        });
    }
    let manifest_view: Vec<(String, bool, Option<String>)> = targets
        .iter()
        .map(|t| (t.dest.clone(), t.had_backup, t.stage.clone()))
        .collect();
    let manifest = manifest_bytes(tx_id, &manifest_view);
    if fs
        .write(&format!("{txdir}\\manifest.txt"), &manifest)
        .is_err()
        || fs.sync_file(&format!("{txdir}\\manifest.txt")).is_err()
    {
        let _ = fs.remove_dir_all(&txdir);
        return Err(Error::Io);
    }

    let history_id = store
        .add_history(&HistoryRecord {
            id: 0,
            action: req.action.clone(),
            name: req.name.clone(),
            version: req.version.clone(),
            status: "pending".to_string(),
            timestamp: fs.now_unix(),
            backup_path: txdir.clone(),
        })
        .map_err(|_| {
            let _ = fs.remove_dir_all(&txdir);
            Error::Io
        })?;

    let rollback = |store: &mut dyn PackageStore,
                    fs: &mut dyn FileSystem,
                    targets: &[Target],
                    old_records: &[(String, Option<PackageRecord>)],
                    history_id: u64,
                    txdir: &str| {
        restore_records(store, old_records);
        let ok = restore_files(fs, txdir, targets);
        let _ = store.update_history_status(history_id, "rolled_back");
        let _ = store.flush();
        if ok {
            let _ = fs.remove_dir_all(txdir);
        }
    };

    // Stage new files in their destination directory and verify the write.
    for (idx, file) in req.files.iter().enumerate() {
        if let Some(data) = &file.new_data {
            let Some(stage) = &targets[idx].stage else {
                continue;
            };
            if fs.write(stage, data).is_err() || fs.sync_file(stage).is_err() {
                rollback(store, fs, &targets, &old_records, history_id, &txdir);
                return Err(Error::Io);
            }
            match fs.read(stage) {
                Ok(back) if back == *data => {}
                _ => {
                    rollback(store, fs, &targets, &old_records, history_id, &txdir);
                    return Err(Error::Io);
                }
            }
        }
    }

    // Commit files: same-directory VfsRename replaces existing targets.
    let mut written = 0usize;
    let mut removed = 0usize;
    for (idx, file) in req.files.iter().enumerate() {
        let result = match &file.new_data {
            Some(_) => {
                let Some(stage) = &targets[idx].stage else {
                    rollback(store, fs, &targets, &old_records, history_id, &txdir);
                    return Err(Error::TransactionFailed);
                };
                fs.replace_file(stage, &file.dest)
            }
            None => {
                if fs.exists(&file.dest) {
                    fs.remove_file(&file.dest)
                } else {
                    Ok(())
                }
            }
        };
        if result.is_err() {
            rollback(store, fs, &targets, &old_records, history_id, &txdir);
            return Err(Error::TransactionFailed);
        }
        if file.new_data.is_some() {
            written += 1;
        } else {
            removed += 1;
        }
    }

    let mut db_ok = true;
    for rec in &req.record_puts {
        if store.put_package(rec).is_err() {
            db_ok = false;
            break;
        }
    }
    if db_ok {
        for name in &req.record_deletes {
            if store.delete_package(name).is_err() {
                db_ok = false;
                break;
            }
        }
    }
    if db_ok && store.flush().is_err() {
        db_ok = false;
    }
    if !db_ok {
        rollback(store, fs, &targets, &old_records, history_id, &txdir);
        return Err(Error::TransactionFailed);
    }

    let committed = format!("{txdir}\\committed");
    if fs.write(&committed, b"1").is_err() || fs.sync_file(&committed).is_err() {
        rollback(store, fs, &targets, &old_records, history_id, &txdir);
        return Err(Error::TransactionFailed);
    }
    let _ = store.update_history_status(history_id, "completed");
    let _ = store.flush();

    for (path, data) in &req.cache_writes {
        if !fs.exists(path) {
            if let Some(parent) = path.rsplit_once('\\').map(|(p, _)| p) {
                let _ = fs.mkdir_all(parent);
            }
            let _ = fs.write(path, data);
            let _ = fs.sync_file(path);
        }
    }
    let _ = fs.remove_dir_all(&txdir);

    Ok(TxOutcome {
        transaction: history_id,
        recovery_dir: txdir,
        written,
        removed,
    })
}

/// Scan `C:\System\Recovery\` and roll back (or clean committed) transactions.
pub fn recover_pending(
    store: &mut dyn PackageStore,
    fs: &mut dyn FileSystem,
) -> Result<usize, Error> {
    let entries = match fs.list_dir(RECOVERY_DIR) {
        Ok(e) => e,
        Err(_) => return Ok(0),
    };
    let mut recovered = 0usize;
    for name in entries {
        let txdir = format!("{}\\{}", RECOVERY_DIR, name);
        let committed = format!("{}\\committed", txdir);
        if fs.exists(&committed) {
            let _ = fs.remove_dir_all(&txdir);
            if let Ok(hist) = store.list_history(1000) {
                if let Some(h) = hist
                    .iter()
                    .find(|h| h.backup_path == txdir && h.status == "pending")
                {
                    let _ = store.update_history_status(h.id, "completed");
                }
            }
            recovered += 1;
            continue;
        }
        let manifest = match fs.read(&format!("{}\\manifest.txt", txdir)) {
            Ok(m) => m,
            Err(_) => {
                let _ = fs.remove_dir_all(&txdir);
                recovered += 1;
                continue;
            }
        };
        let text = core::str::from_utf8(&manifest).unwrap_or("");
        let mut stages: Vec<String> = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("S ") {
                if let Some(stage) = rest.splitn(2, ' ').nth(1) {
                    stages.push(stage.to_string());
                }
                continue;
            }
            let Some(rest) = line.strip_prefix("T ") else {
                continue;
            };
            let mut parts = rest.splitn(3, ' ');
            let (Some(idx), Some(had), Some(dest)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(n) = idx.parse::<usize>() else {
                continue;
            };
            let backup = backup_path(&txdir, n);
            if had == "1" && fs.exists(&backup) {
                let _ = fs.replace_file(&backup, dest);
            } else if had == "0" && fs.exists(dest) {
                let _ = fs.remove_file(dest);
            }
        }
        for stage in stages {
            if fs.exists(&stage) {
                let _ = fs.remove_file(&stage);
            }
        }
        if let Ok(hist) = store.list_history(1000) {
            if let Some(h) = hist
                .iter()
                .find(|h| h.backup_path == txdir && h.status == "pending")
            {
                let _ = store.update_history_status(h.id, "rolled_back");
            }
        }
        let _ = store.flush();
        let _ = fs.remove_dir_all(&txdir);
        recovered += 1;
    }
    Ok(recovered)
}
