//! Crash-safe userland transaction with backups, same-directory staging and
//! rollback. Uses only existing Ob/VFS syscalls (`FlushFile`, `VfsRename`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::Error;
use crate::fsio::{FileSystem, RECOVERY_DIR};
use crate::meta::{DepEntry, PackageKind};
use crate::store::{FileRecord, HistoryRecord, PackageRecord, PackageStore};
use crate::version::{Version, VersionReq};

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
    /// Keep backups and old records after commit so the transaction can be
    /// rolled back explicitly (used for upgrade transactions).
    pub retain_backup: bool,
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

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, value: &str) -> Result<(), Error> {
    if value.len() > 1024 * 1024 {
        return Err(Error::TooLarge);
    }
    put_u32(out, value.len() as u32);
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn put_record(out: &mut Vec<u8>, rec: &PackageRecord) -> Result<(), Error> {
    put_str(out, &rec.name)?;
    put_str(out, &rec.version.to_string())?;
    put_str(out, rec.kind.as_str())?;
    put_str(out, &rec.description)?;
    put_str(out, &rec.author)?;
    put_str(out, &rec.license)?;
    put_str(out, &rec.arch)?;
    put_str(out, &rec.install_path)?;
    out.push(rec.state);
    put_u32(out, rec.signature_key_id);
    put_u64(out, rec.release_counter);
    put_u64(out, rec.installed_at);
    out.push(rec.core as u8);
    out.push(rec.boot as u8);
    put_u32(out, rec.files.len() as u32);
    for f in &rec.files {
        put_str(out, &f.path)?;
        put_u32(out, f.crc32);
        out.extend_from_slice(&f.sha256);
        put_u32(out, f.flags);
    }
    put_u32(out, rec.deps.len() as u32);
    for (name, req) in &rec.deps {
        put_str(out, name)?;
        put_str(out, req)?;
    }
    put_u32(out, rec.conflicts.len() as u32);
    for c in &rec.conflicts {
        put_str(out, &c.name)?;
        put_str(out, &c.req.to_string())?;
        out.push(c.optional as u8);
    }
    put_u32(out, rec.provides.len() as u32);
    for p in &rec.provides {
        put_str(out, p)?;
    }
    Ok(())
}

fn encode_records(old_records: &[(String, Option<PackageRecord>)]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    put_u32(&mut out, old_records.len() as u32);
    for (name, old) in old_records {
        put_str(&mut out, name)?;
        match old {
            Some(rec) => {
                out.push(1);
                put_record(&mut out, rec)?;
            }
            None => out.push(0),
        }
    }
    Ok(out)
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n).ok_or(Error::InvalidState)?;
        if end > self.data.len() {
            return Err(Error::InvalidState);
        }
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, Error> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn string(&mut self) -> Result<String, Error> {
        let len = self.u32()? as usize;
        if len > 1024 * 1024 {
            return Err(Error::InvalidState);
        }
        let bytes = self.take(len)?;
        core::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|_| Error::InvalidState)
    }
    fn record(&mut self) -> Result<PackageRecord, Error> {
        let name = self.string()?;
        let version = Version::parse(&self.string()?).ok_or(Error::InvalidState)?;
        let kind = PackageKind::parse(&self.string()?).ok_or(Error::InvalidState)?;
        let description = self.string()?;
        let author = self.string()?;
        let license = self.string()?;
        let arch = self.string()?;
        let install_path = self.string()?;
        let state = self.u8()?;
        let signature_key_id = self.u32()?;
        let release_counter = self.u64()?;
        let installed_at = self.u64()?;
        let core = self.u8()? != 0;
        let boot = self.u8()? != 0;
        let file_count = self.u32()? as usize;
        if file_count > 1_000_000 {
            return Err(Error::InvalidState);
        }
        let mut files = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            let path = self.string()?;
            let crc32 = self.u32()?;
            let b = self.take(32)?;
            let mut sha256 = [0u8; 32];
            sha256.copy_from_slice(b);
            let flags = self.u32()?;
            files.push(FileRecord {
                path,
                crc32,
                sha256,
                flags,
            });
        }
        let dep_count = self.u32()? as usize;
        if dep_count > 100_000 {
            return Err(Error::InvalidState);
        }
        let mut deps = Vec::with_capacity(dep_count);
        for _ in 0..dep_count {
            deps.push((self.string()?, self.string()?));
        }
        let conflict_count = self.u32()? as usize;
        if conflict_count > 100_000 {
            return Err(Error::InvalidState);
        }
        let mut conflicts = Vec::with_capacity(conflict_count);
        for _ in 0..conflict_count {
            let cname = self.string()?;
            let req = VersionReq::parse(&self.string()?).ok_or(Error::InvalidState)?;
            let optional = self.u8()? != 0;
            conflicts.push(DepEntry {
                name: cname,
                req,
                optional,
            });
        }
        let provide_count = self.u32()? as usize;
        if provide_count > 100_000 {
            return Err(Error::InvalidState);
        }
        let mut provides = Vec::with_capacity(provide_count);
        for _ in 0..provide_count {
            provides.push(self.string()?);
        }
        Ok(PackageRecord {
            name,
            version,
            kind,
            description,
            author,
            license,
            arch,
            install_path,
            state,
            signature_key_id,
            release_counter,
            installed_at,
            core,
            boot,
            files,
            deps,
            conflicts,
            provides,
        })
    }
}

fn decode_records(data: &[u8]) -> Result<Vec<(String, Option<PackageRecord>)>, Error> {
    let mut r = Reader::new(data);
    let count = r.u32()? as usize;
    if count > 100_000 {
        return Err(Error::InvalidState);
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let name = r.string()?;
        let marker = r.u8()?;
        let old = match marker {
            0 => None,
            1 => Some(r.record()?),
            _ => return Err(Error::InvalidState),
        };
        out.push((name, old));
    }
    if r.pos != data.len() {
        return Err(Error::InvalidState);
    }
    Ok(out)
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
    if req.retain_backup {
        let records_path = format!("{txdir}\\records.bin");
        let encoded = match encode_records(&old_records) {
            Ok(bytes) => bytes,
            Err(_) => {
                let _ = fs.remove_dir_all(&txdir);
                return Err(Error::Io);
            }
        };
        if fs.write(&records_path, &encoded).is_err() || fs.sync_file(&records_path).is_err() {
            let _ = fs.remove_dir_all(&txdir);
            return Err(Error::Io);
        }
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
    if req.retain_backup {
        // Keep only the most recent retained upgrade backup.
        if let Ok(hist) = store.list_history(1000) {
            for h in hist {
                if h.id == history_id
                    || h.action != "upgrade"
                    || h.status != "completed"
                    || h.backup_path.is_empty()
                    || h.backup_path == txdir
                {
                    continue;
                }
                if fs.exists(&h.backup_path) {
                    let _ = fs.remove_dir_all(&h.backup_path);
                    let _ = store.update_history_status(h.id, "expired");
                }
            }
            let _ = store.flush();
        }
    } else {
        let _ = fs.remove_dir_all(&txdir);
    }

    Ok(TxOutcome {
        transaction: history_id,
        recovery_dir: txdir,
        written,
        removed,
    })
}

/// Roll back a committed upgrade transaction whose backup was retained.
pub fn rollback_committed(
    store: &mut dyn PackageStore,
    fs: &mut dyn FileSystem,
    txdir: &str,
) -> Result<(usize, usize), Error> {
    if !fs.is_admin() {
        return Err(Error::NotAdmin);
    }
    let committed = format!("{txdir}\\committed");
    if !fs.exists(&committed) {
        return Err(Error::InvalidState);
    }
    let manifest = fs.read(&format!("{txdir}\\manifest.txt"))?;
    let encoded = fs.read(&format!("{txdir}\\records.bin"))?;
    let old_records = decode_records(&encoded)?;
    let text = core::str::from_utf8(&manifest).map_err(|_| Error::InvalidState)?;
    let mut targets: Vec<(usize, String, bool)> = Vec::new();
    let mut stages: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("S ") {
            if let Some((_, stage)) = rest.split_once(' ') {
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
            return Err(Error::InvalidState);
        };
        let Ok(idx) = idx.parse::<usize>() else {
            return Err(Error::InvalidState);
        };
        if had != "0" && had != "1" {
            return Err(Error::InvalidState);
        }
        targets.push((idx, dest.to_string(), had == "1"));
    }
    targets.sort_by_key(|t| t.0);
    for (idx, _, had) in &targets {
        if *had && !fs.exists(&backup_path(txdir, *idx)) {
            return Err(Error::InvalidState);
        }
    }
    let mut files_restored = 0usize;
    for (idx, dest, had) in targets.iter().rev() {
        let backup = backup_path(txdir, *idx);
        if *had {
            fs.replace_file(&backup, dest)?;
            files_restored += 1;
        } else if fs.exists(dest) {
            fs.remove_file(dest)?;
        }
    }
    for stage in stages {
        if fs.exists(&stage) {
            let _ = fs.remove_file(&stage);
        }
    }
    for (name, old) in &old_records {
        match old {
            Some(rec) => store.put_package(rec)?,
            None => store.delete_package(name)?,
        }
    }
    store.flush()?;
    let packages_restored = old_records.iter().filter(|(_, r)| r.is_some()).count();
    if let Ok(hist) = store.list_history(1000) {
        if let Some(h) = hist
            .iter()
            .find(|h| h.backup_path == txdir && h.action == "upgrade" && h.status == "completed")
        {
            let _ = store.update_history_status(h.id, "rolled_back");
            let _ = store.flush();
        }
    }
    fs.remove_dir_all(txdir)?;
    Ok((files_restored, packages_restored))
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
            // Retained upgrade snapshots (with records.bin) stay available for
            // an explicit rollback; only mark a crash-interrupted commit done.
            if fs.exists(&format!("{}\\records.bin", txdir)) {
                if let Ok(hist) = store.list_history(1000) {
                    if let Some(h) = hist
                        .iter()
                        .find(|h| h.backup_path == txdir && h.status == "pending")
                    {
                        let _ = store.update_history_status(h.id, "completed");
                        let _ = store.flush();
                    }
                }
                continue;
            }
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
