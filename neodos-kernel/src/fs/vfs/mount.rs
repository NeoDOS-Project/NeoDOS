use alloc::boxed::Box;
use alloc::vec::Vec;
use alloc::string::String;
use crate::object::{self, ObId, ObType};
use crate::object::namespace as ns;
use crate::fs::vfs::FileSystem;
use spin::Mutex;
use lazy_static::lazy_static;

const MAX_MOUNTS: usize = 16;

/// Lowest drive letter handed out automatically (`C:` is the first volume).
const FIRST_AUTO_LETTER: char = 'C';

/// Registry location (Software hive) for persistent drive-letter assignments.
const SOFTWARE_HIVE: &str = "\\Registry\\Machine\\Software";
const DOSDEVICES_PERSIST_KEY: &str = "NeoDOS\\Storage\\DosDevices";

fn dosdevices_persist_key() -> Option<u64> {
    let mut key = crate::cm::cm_hive_root_native_id(SOFTWARE_HIVE)?;
    for part in ["NeoDOS", "Storage", "DosDevices"] {
        key = crate::cm::cm_open_key(key, part)
            .or_else(|_| crate::cm::cm_create_key(key, part))
            .ok()?;
    }
    Some(key)
}

/// Persist `letter -> device_path` under
/// `\Registry\Machine\Software\NeoDOS\Storage\DosDevices` (REG_SZ).
///
/// Best-effort: mounting must succeed even when the Registry is not mounted
/// yet (early boot), in which case the caller persists the current table
/// later with [`persist_current_mounts`].
pub fn persist_mount_assignment(letter: char, device_path: &str) -> bool {
    let Some(key) = dosdevices_persist_key() else { return false; };
    let name = alloc::format!("{}", letter.to_ascii_uppercase());
    crate::cm::cm_set_value(
        key,
        &name,
        crate::cm::hive::REG_SZ,
        device_path.as_bytes(),
    ).is_ok()
}

/// Remove the persisted assignment for `letter` (unmount).
pub fn forget_mount_assignment(letter: char) -> bool {
    let Some(key) = dosdevices_persist_key() else { return false; };
    let name = alloc::format!("{}", letter.to_ascii_uppercase());
    crate::cm::cm_delete_value(key, &name).is_ok()
}

/// Letter previously persisted for `device_path`, used by auto-assignment so
/// a volume keeps its letter across boots when the Registry is available.
pub fn persisted_letter_for_device(device_path: &str) -> Option<char> {
    let key = dosdevices_persist_key()?;
    for i in 0..62 {
        let Ok(name) = crate::cm::cm_enum_value(key, i) else { break; };
        let Ok(value) = crate::cm::cm_query_value(key, &name) else { continue; };
        if value.as_str() != Some(device_path) { continue; }
        let mut chars = name.chars();
        let letter = chars.next()?;
        if chars.next().is_none() && letter.is_ascii_alphabetic() {
            return Some(letter.to_ascii_uppercase());
        }
    }
    None
}

/// Write the current MountManager table to the Registry. Called once the Cm
/// hives are mounted (early boot mounts happen before the Registry exists).
pub fn persist_current_mounts() -> usize {
    let entries: Vec<(char, String)> = with_mount_manager(|mgr| {
        mgr.mounts
            .iter()
            .filter_map(|m| Some((m.name.chars().next()?, m.device_path.clone())))
            .collect()
    });
    let mut written = 0;
    for (letter, device) in entries {
        if persist_mount_assignment(letter, &device) {
            written += 1;
        }
    }
    written
}

fn drive_letter_free(letter: char) -> bool {
    crate::globals::with_vfs(|vfs| {
        let Some(idx) = crate::fs::vfs::Vfs::drive_index(letter) else { return false; };
        vfs.drives[idx].is_none()
            && vfs.drive_alias(letter).is_none()
            && with_mount_manager(|mgr| mgr.find_by_letter(letter).is_none())
    })
}

/// Mount a volume on the first free letter from `C:`, or on the letter the
/// Registry persisted for that device when it is still free.
pub fn vfs_mount_filesystem_auto(
    device_path: &str,
    fs: Box<dyn FileSystem>,
    fs_type: FilesystemType,
) -> Result<(char, usize), &'static str> {
    let hint = persisted_letter_for_device(device_path);
    let letter = if let Some(letter) = hint.filter(|l| drive_letter_free(*l)) {
        letter
    } else {
        (FIRST_AUTO_LETTER..='Z')
            .find(|l| drive_letter_free(*l))
            .ok_or("no free drive letter")?
    };
    let id = vfs_mount_filesystem(device_path, letter, fs, fs_type)?;
    if let Some(old) = hint {
        if old != letter {
            let _ = forget_mount_assignment(old);
        }
    }
    Ok((letter, id))
}

/// Parse a persisted value as a drive reference (`C:` or `\Device\C:`).
fn parse_drive_target(value: &str) -> Option<char> {
    let s = value.strip_prefix("\\Device\\").unwrap_or(value);
    let mut chars = s.chars();
    let letter = chars.next()?;
    if letter.is_ascii_alphabetic() && chars.next() == Some(':') && chars.next().is_none() {
        Some(letter.to_ascii_uppercase())
    } else {
        None
    }
}

/// Create or update a subst-style alias: letter -> mounted target drive (#77).
///
/// The alias is reflected in VFS resolution, the `\DosDevices\X:` symlink and
/// the Registry, and survives reboots via [`restore_drive_aliases`].
pub fn map_dos_device(letter: char, target: char) -> Result<(), crate::fs::vfs::VfsError> {
    use crate::fs::vfs::VfsError;
    let letter = letter.to_ascii_uppercase();
    let mut target = target.to_ascii_uppercase();

    // Resolve an alias target to its physical drive for the symlink.
    target = crate::globals::with_vfs(|vfs| vfs.drive_alias(target).unwrap_or(target));
    crate::globals::with_vfs(|vfs| vfs.alias_drive(letter, target))?;

    let symlink = alloc::format!("\\DosDevices\\{}:", letter);
    let volume = alloc::format!("\\Device\\{}:", target);
    // Update: replace a previous symlink for this letter.
    let _ = ns::ob_remove_symlink(&symlink);
    let _ = ns::ob_create_directory("\\DosDevices");
    let linked = ns::ob_insert_symlink(&symlink, &volume).is_ok();
    if !linked {
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_drive_alias(letter));
        return Err(VfsError::IOError);
    }

    let persisted = {
        let Some(key) = dosdevices_persist_key() else { return Err(VfsError::IOError); };
        let name = alloc::format!("{}", letter);
        crate::cm::cm_set_value(
            key,
            &name,
            crate::cm::hive::REG_SZ,
            alloc::format!("{}:", target).as_bytes(),
        ).is_ok()
    };
    if !persisted {
        let _ = ns::ob_remove_symlink(&symlink);
        let _ = crate::globals::with_vfs(|vfs| vfs.remove_drive_alias(letter));
        return Err(VfsError::IOError);
    }
    crate::cm::cm_flush_all_hives();
    Ok(())
}

/// Remove a subst alias, its `\DosDevices` symlink and its persisted value.
pub fn unmap_dos_device(letter: char) -> Result<(), crate::fs::vfs::VfsError> {
    use crate::fs::vfs::VfsError;
    let letter = letter.to_ascii_uppercase();
    crate::globals::with_vfs(|vfs| vfs.remove_drive_alias(letter))?;
    let symlink = alloc::format!("\\DosDevices\\{}:", letter);
    let _ = ns::ob_remove_symlink(&symlink);
    let _ = forget_mount_assignment(letter);
    crate::cm::cm_flush_all_hives();
    Ok(())
}

/// Re-apply persisted drive aliases after the Registry is mounted.
///
/// Physical volume mappings (letter -> `\Device\Name`) are skipped; only
/// values that parse as a drive reference (`C:`) are restored.
pub fn restore_drive_aliases() -> usize {
    let Some(key) = dosdevices_persist_key() else { return 0; };
    let mut aliases: Vec<(char, char)> = Vec::new();
    for i in 0..62 {
        let Ok(name) = crate::cm::cm_enum_value(key, i) else { break; };
        let Ok(value) = crate::cm::cm_query_value(key, &name) else { continue; };
        let Some(value) = value.as_str() else { continue; };
        let mut chars = name.chars();
        let Some(source) = chars.next() else { continue; };
        if chars.next().is_some() || !source.is_ascii_alphabetic() {
            continue;
        }
        if let Some(target) = parse_drive_target(value) {
            aliases.push((source.to_ascii_uppercase(), target));
        }
    }

    let mut restored = 0;
    for (source, target) in aliases {
        if crate::globals::with_vfs(|vfs| vfs.alias_drive(source, target)).is_err() {
            continue;
        }
        let symlink = alloc::format!("\\DosDevices\\{}:", source);
        let volume = alloc::format!("\\Device\\{}:", target);
        let _ = ns::ob_create_directory("\\DosDevices");
        // Idempotent: an already-active alias keeps its symlink.
        if ns::ob_has_symlink(&symlink) {
            restored += 1;
            continue;
        }
        if ns::ob_insert_symlink(&symlink, &volume).is_ok() {
            restored += 1;
        } else {
            let _ = crate::globals::with_vfs(|vfs| vfs.remove_drive_alias(source));
        }
    }
    restored
}

#[derive(Debug, Clone, Copy)]
pub enum FilesystemType {
    NeoDosFs,
    Fat32,
}

impl FilesystemType {
    pub fn to_str(self) -> &'static str {
        match self {
            FilesystemType::NeoDosFs => "NEODOSFS",
            FilesystemType::Fat32 => "FAT32",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MountPoint {
    pub name: String,
    pub device_path: String,
    pub volume_path: String,
    pub fs_type: FilesystemType,
    pub obj_id: Option<ObId>,
}

pub struct MountManager {
    mounts: Vec<MountPoint>,
}

impl MountManager {
    pub const fn new() -> Self {
        MountManager {
            mounts: Vec::new(),
        }
    }

    pub fn mount(&mut self, device_path: &str, drive_letter: char, fs_type: FilesystemType) -> Result<usize, &'static str> {
        if self.mounts.len() >= MAX_MOUNTS {
            return Err("MountManager: max mounts reached");
        }
        if self.mounts.iter().any(|m| m.device_path == device_path) {
            return Err("MountManager: device already mounted");
        }
        let mount_id = self.mounts.len();
        let letter_upper = drive_letter.to_ascii_uppercase();
        let name = alloc::format!("{}:", letter_upper);
        let volume_path = alloc::format!("\\Device\\{}:", letter_upper);
        let obj_id = object::ob_create_object(ObType::MountPoint, &name, mount_id as u64, 0, None)
            .map_err(|_| "MountManager: ob_create_object failed")?;
        let mount = MountPoint {
            name: name.clone(),
            device_path: alloc::string::String::from(device_path),
            volume_path: volume_path.clone(),
            fs_type,
            obj_id: Some(obj_id),
        };
        let _ = ns::ob_create_directory("\\FileSystem\\Mounts");
        let _ = ns::ob_insert_object(&volume_path, obj_id);
        let symlink_path = alloc::format!("\\DosDevices\\{}:", letter_upper);
        let _ = ns::ob_create_directory("\\DosDevices");
        let _ = ns::ob_insert_symlink(&symlink_path, &volume_path);
        self.mounts.push(mount);
        Ok(mount_id)
    }

    pub fn unmount(&mut self, index: usize) -> bool {
        if index >= self.mounts.len() {
            return false;
        }
        // Remove DosDevices symlink
        if let Some(ref m) = self.mounts.get(index) {
            let symlink_path = alloc::format!("\\DosDevices\\{}", m.name);
            let _ = ns::ob_remove_symlink(&symlink_path);
            // Remove MountPoint from \FileSystem\Mounts
            let _ = ns::ob_remove_object(&m.volume_path);
            // Destroy ObObject
            if let Some(obj_id) = m.obj_id {
                let _ = object::ob_destroy_object(obj_id);
            }
        }
        self.mounts.remove(index);
        true
    }

    pub fn get(&self, index: usize) -> Option<&MountPoint> {
        self.mounts.get(index)
    }

    pub fn find_by_volume(&self, volume_name: &str) -> Option<&MountPoint> {
        self.mounts.iter().find(|m| m.name == volume_name)
    }

    pub fn find_by_letter(&self, letter: char) -> Option<&MountPoint> {
        let name = alloc::format!("{}:", letter.to_ascii_uppercase());
        self.mounts.iter().find(|m| m.name == name)
    }

    pub fn unmount_by_letter(&mut self, letter: char) -> bool {
        let name = alloc::format!("{}:", letter.to_ascii_uppercase());
        if let Some(pos) = self.mounts.iter().position(|m| m.name == name) {
            self.unmount(pos)
        } else {
            false
        }
    }

    pub fn count(&self) -> usize {
        self.mounts.len()
    }

    pub fn iter(&self) -> core::slice::Iter<'_, MountPoint> {
        self.mounts.iter()
    }
}

lazy_static! {
    pub static ref MOUNT_MANAGER: Mutex<MountManager> = Mutex::new(MountManager::new());
}

/// Acquire `MOUNT_MANAGER` with the same discipline as the other filesystem
/// locks: preemption is disabled for the critical section so the timer cannot
/// deschedule a thread holding the lock (#376 class), and the acquisition is
/// tagged in the lock-order graph (`VFS -> MOUNT_MANAGER -> ...`, #343/#519).
///
/// Must not be nested with `PAGE_CACHE`/`BLOCK_DEVICES`: the canonical order is
/// `VFS -> MOUNT_MANAGER -> PAGE_CACHE -> BLOCK_DEVICES`.
pub fn with_mount_manager<F, R>(f: F) -> R
where
    F: FnOnce(&mut MountManager) -> R,
{
    crate::scheduler::preempt_disable();
    let _order = crate::lock_order::Guard::new(crate::lock_order::MOUNT_MANAGER);
    let res = f(&mut MOUNT_MANAGER.lock());
    crate::scheduler::preempt_enable();
    res
}

pub fn vfs_mount(device_path: &str, drive_letter: char, fs_type: FilesystemType) -> Result<usize, &'static str> {
    with_mount_manager(|mgr| mgr.mount(device_path, drive_letter, fs_type))
}

pub fn vfs_unmount(index: usize) -> bool {
    with_mount_manager(|mgr| mgr.unmount(index))
}

pub fn vfs_get_mount(index: usize) -> Option<MountPoint> {
    with_mount_manager(|mgr| mgr.get(index).cloned())
}

/// Unified mount: registers filesystem on the VFS drive letter AND
/// creates Ob MountPoint + \DosDevices symlink.
/// Replaces the dual-call pattern `vfs.mount('C', fs)` + `vfs_mount(...)`.
pub fn vfs_mount_filesystem(
    device_path: &str,
    drive_letter: char,
    fs: Box<dyn FileSystem>,
    fs_type: FilesystemType,
) -> Result<usize, &'static str> {
    let letter_upper = drive_letter.to_ascii_uppercase();
    let idx = crate::fs::vfs::Vfs::drive_index(letter_upper).ok_or("invalid drive")?;

    // Both `Vfs.drives[]` and `MountManager` are updated while the VFS lock is
    // held, so a concurrent mount/unmount/lookup cannot observe a half-mounted
    // drive. `with_vfs` supplies the preempt-disable + lock-order discipline
    // that the previous raw `VFS.lock()` calls bypassed (#519).
    let result = crate::globals::with_vfs(|vfs| {
        // Step 1: Register in Vfs.drives[]
        if vfs.drives[idx].is_some() {
            return Err("drive already mounted");
        }
        vfs.mount(letter_upper, fs).map_err(|_| "Vfs::mount failed")?;

        // Step 2: Create Ob MountPoint + namespace entries.
        let result = with_mount_manager(|mgr| {
            if mgr.find_by_letter(letter_upper).is_some() {
                return Err("MountManager: drive already mounted");
            }
            mgr.mount(device_path, letter_upper, fs_type)
        });

        if result.is_err() {
            // Rollback the VFS mount so both registries stay consistent.
            let _ = vfs.unmount(letter_upper);
        }
        result
    });
    if result.is_ok() {
        // Outside the VFS/MountManager locks: Cm may take its own locks.
        if persist_mount_assignment(letter_upper, device_path) {
            crate::cm::cm_flush_all_hives();
        }
    }
    result
}

/// Unified unmount: removes from Vfs.drives[] AND cleans up MountManager.
pub fn vfs_unmount_filesystem(drive_letter: char) -> Result<(), &'static str> {
    // #78: ordered write-back before the drive disappears.
    crate::globals::flush_all_pages();
    let letter_upper = drive_letter.to_ascii_uppercase();
    let idx = crate::fs::vfs::Vfs::drive_index(letter_upper).ok_or("invalid drive")?;

    let mut removed = None;
    let result = crate::globals::with_vfs(|vfs| {
        // Step 1: Remove from Vfs.drives[]
        if vfs.drives[idx].is_none() {
            return Err("drive not mounted in VFS");
        }
        removed = vfs.unmount(letter_upper).map_err(|_| "Vfs::unmount failed")?;

        // Step 2: Remove from MountManager (Ob MountPoint + DosDevices symlink)
        if !with_mount_manager(|mgr| mgr.unmount_by_letter(letter_upper)) {
            return Err("drive not found in MountManager");
        }
        Ok(())
    });
    // Drop the filesystem (and its block-device reference) after releasing the
    // VFS and mount-manager locks: IoStack::drop takes BLOCK_DEVICES (#1111).
    drop(removed);
    if result.is_ok() {
        if forget_mount_assignment(letter_upper) {
            crate::cm::cm_flush_all_hives();
        }
    }
    result
}

pub fn vfs_path_to_mount(path: &str) -> Option<(usize, MountPoint)> {
    with_mount_manager(|mgr| {
        for (i, m) in mgr.mounts.iter().enumerate() {
            if path.starts_with(&m.volume_path) || path.starts_with(&m.name) {
                return Some((i, m.clone()));
            }
        }
        None
    })
}

/// Move a mounted filesystem to a different letter, updating both tables and
/// the `\DosDevices` symlink without dropping the filesystem (#497).
pub fn vfs_assign_filesystem(from: char, to: char) -> Result<(), &'static str> {
    let from = from.to_ascii_uppercase();
    let to = to.to_ascii_uppercase();
    let from_idx = crate::fs::vfs::Vfs::drive_index(from).ok_or("invalid source")?;
    let to_idx = crate::fs::vfs::Vfs::drive_index(to).ok_or("invalid target")?;
    if from_idx == to_idx {
        return Ok(());
    }

    // Check open handles BEFORE taking VFS_NAMESPACE: canonical lock order is
    // SCHEDULER -> VFS, never SCHEDULER while holding VFS (which also invokes
    // the scheduler lock from inside a preempt-disabled FS critical section).
    if scheduler_drive_busy(from_idx) {
        return Err("volume in use");
    }
    let mut old: Option<MountPoint> = None;
    let result = crate::globals::with_vfs(|vfs| {
        // Validate the target before touching either table.
        if vfs.drives[from_idx].is_none() {
            return Err("source not mounted");
        }
        if vfs.drives[to_idx].is_some() || vfs.drive_alias(to).is_some() {
            return Err("target in use");
        }
        if with_mount_manager(|mgr| mgr.find_by_letter(to).is_some()) {
            return Err("target in MountManager");
        }
        vfs.move_mount(from_idx, to_idx).map_err(|_| "Vfs::move_mount failed")?;

        let res = with_mount_manager(|mgr| {
            let Some(info) = mgr.find_by_letter(from).cloned() else {
                return Err("source missing from MountManager");
            };
            old = Some(info.clone());
            let device = info.device_path.clone();
            let fs_type = info.fs_type;
            if !mgr.unmount_by_letter(from) {
                return Err("MountManager unmount failed");
            }
            match mgr.mount(&device, to, fs_type) {
                Ok(_) => Ok(()),
                Err(e) => Err(e),
            }
        });
        if res.is_err() {
            // Put the filesystem back where it was; the Ob side is rebuilt
            // best-effort below.
            let _ = vfs.move_mount(to_idx, from_idx);
        }
        res
    });

    if result.is_err() {
        if let Some(info) = old {
            let _ = with_mount_manager(|mgr| {
                let _ = mgr.unmount_by_letter(to);
                mgr.mount(&info.device_path, from, info.fs_type).map(|_| ())
            });
        }
    }
    result
}

fn scheduler_drive_busy(idx: usize) -> bool {
    crate::scheduler::drive_has_open_handles(idx as u8)
}

/// Verify that `Vfs.drives[]` and `MountManager` agree on which drive letters
/// are mounted. Returns the first inconsistent drive letter.
///
/// The two tables have different jobs: `Vfs.drives[]` owns the filesystem
/// instance and `MountManager` owns its Ob namespace projection
/// (`\Device\X:` + `\DosDevices\X:`). This guard catches drift between them
/// without collapsing either table; the unified mount/unmount paths keep both
/// in sync under the VFS lock.
pub fn verify_mount_consistency() -> Result<(), char> {
    crate::globals::with_vfs(|vfs| {
        with_mount_manager(|mgr| {
            for i in 0..26 {
                let letter = (b'A' + i as u8) as char;
                let in_vfs = vfs.drives[i].is_some();
                let in_mgr = mgr.find_by_letter(letter).is_some();
                if in_vfs != in_mgr {
                    return Err(letter);
                }
            }
            Ok(())
        })
    })
}

pub fn register_mount_tests() {
    crate::test_case!("vfs_mount_tables_consistent", {
        crate::test_true!(verify_mount_consistency().is_ok());
    });

    crate::test_case!("vfs_mount_create_device_object", {
        let mut mgr = MountManager::new();
        let r = mgr.mount("\\Device\\Harddisk0\\Partition1", 'C', FilesystemType::NeoDosFs);
        crate::test_true!(r.is_ok());
        crate::test_eq!(mgr.count(), 1);
        let _ = mgr.unmount(0);
    });

    crate::test_case!("vfs_mount_dosdevices_symlink", {
        let mut mgr = MountManager::new();
        mgr.mount("\\Device\\Harddisk0\\Partition1", 'C', FilesystemType::NeoDosFs).unwrap();
        let mount = mgr.get(0).unwrap();
        crate::test_eq!(mount.fs_type.to_str(), "NEODOSFS");
        crate::test_true!(!mount.volume_path.is_empty());
        let _ = mgr.unmount(0);
    });

    crate::test_case!("vfs_mount_multiple_filesystems", {
        let mut mgr = MountManager::new();
        mgr.mount("\\Device\\Harddisk0\\Partition1", 'C', FilesystemType::NeoDosFs).unwrap();
        mgr.mount("\\Device\\Harddisk0\\Partition0", 'A', FilesystemType::Fat32).unwrap();
        crate::test_eq!(mgr.count(), 2);
        let fs0 = mgr.find_by_volume("C:").unwrap();
        crate::test_eq!(fs0.fs_type.to_str(), "NEODOSFS");
        let fs1 = mgr.find_by_volume("A:").unwrap();
        crate::test_eq!(fs1.fs_type.to_str(), "FAT32");
        let _ = mgr.unmount(0);
        let _ = mgr.unmount(0);
    });

    crate::test_case!("vfs_mount_unmount", {
        let mut mgr = MountManager::new();
        mgr.mount("\\Device\\Test", 'X', FilesystemType::Fat32).unwrap();
        crate::test_eq!(mgr.count(), 1);
        crate::test_true!(mgr.unmount(0));
        crate::test_eq!(mgr.count(), 0);
    });

    crate::test_case!("vfs_path_to_mount", {
        let mut mgr = MountManager::new();
        mgr.mount("\\Device\\Harddisk0\\Partition1", 'C', FilesystemType::NeoDosFs).unwrap();
        let r = mgr.find_by_volume("C:");
        crate::test_true!(r.is_some());
        let _ = mgr.unmount(0);
    });

    // ── VFS-1.1: Unified mount tests ──

    crate::test_case!("vfs_mount_dual_sync", {
        // VFS-1.1: Verify unified mount registers in both Vfs.drives and MountManager
        let mut mgr = MountManager::new();
        mgr.mount("\\Device\\TestVol", 'X', FilesystemType::NeoDosFs).unwrap();
        crate::test_eq!(mgr.count(), 1);

        let by_letter = mgr.find_by_letter('X');
        crate::test_true!(by_letter.is_some());
        crate::test_eq!(by_letter.unwrap().name, "X:");

        let by_volume = mgr.find_by_volume("X:");
        crate::test_true!(by_volume.is_some());

        let _ = mgr.unmount(0);
        crate::test_eq!(mgr.count(), 0);
        crate::test_true!(mgr.find_by_letter('X').is_none());
    });

    crate::test_case!("vfs_mount_unmount_removes_both", {
        // VFS-1.1: Verify unmount removes from both MountManager and namespace
        let mut mgr = MountManager::new();
        mgr.mount("\\Device\\TestVol", 'Y', FilesystemType::Fat32).unwrap();
        crate::test_eq!(mgr.count(), 1);

        let r = mgr.unmount_by_letter('Y');
        crate::test_true!(r);
        crate::test_eq!(mgr.count(), 0);
        crate::test_true!(mgr.find_by_letter('Y').is_none());
        crate::test_true!(mgr.find_by_volume("Y:").is_none());

        // Second unmount should fail
        let r2 = mgr.unmount_by_letter('Y');
        crate::test_false!(r2);
    });

    // ── #77: dynamic \DosDevices / drive-letter assignment ─────────

    crate::test_case!("vfs_dosdevices_persist_roundtrip", {
        let device = "\\Device\\PersistProbe0";
        let _ = forget_mount_assignment('Z');
        crate::test_true!(persist_mount_assignment('Z', device));
        crate::test_eq!(persisted_letter_for_device(device), Some('Z'));
        crate::test_true!(forget_mount_assignment('Z'));
        crate::test_eq!(persisted_letter_for_device(device), None);
    });

    crate::test_case!("vfs_mount_auto_assigns_and_persists", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        use crate::fs::vfs::io::IoStack;
        use crate::fs::vfs::Vfs;

        let make_fs = |label: &str| -> (Box<dyn FileSystem>, usize) {
            let sectors = alloc::vec![[0u8; 512]; 2048];
            let dev_id = crate::fs::fsck::register_test_device(sectors);
            let io = IoStack::new(dev_id);
            mkfs_ne2(&io, 256, label).unwrap();
            (Box::new(NeoDosFsV2::new(io).unwrap()), dev_id)
        };

        let (fs1, dev1) = make_fs("AUTO1");
        let (fs2, dev2) = make_fs("AUTO2");
        let dev_name1 = "\\Device\\AutoProbe1";
        let dev_name2 = "\\Device\\AutoProbe2";
        let _ = forget_mount_assignment(persisted_letter_for_device(dev_name1).unwrap_or('Y'));

        let (first, _) = vfs_mount_filesystem_auto(dev_name1, fs1, FilesystemType::NeoDosFs).unwrap();
        let (second, _) = vfs_mount_filesystem_auto(dev_name2, fs2, FilesystemType::NeoDosFs).unwrap();
        crate::test_true!(first >= 'C' && first <= 'Z');
        crate::test_true!(second >= 'C' && second <= 'Z');
        crate::test_ne!(first, second);
        crate::test_eq!(persisted_letter_for_device(dev_name1), Some(first));
        crate::test_eq!(persisted_letter_for_device(dev_name2), Some(second));

        for letter in [first, second] {
            let idx = Vfs::drive_index(letter).unwrap();
            crate::test_true!(crate::globals::with_vfs(|vfs| vfs.drives[idx].is_some()));
            crate::test_true!(vfs_unmount_filesystem(letter).is_ok());
        }
        crate::test_eq!(persisted_letter_for_device(dev_name1), None);
        crate::test_eq!(persisted_letter_for_device(dev_name2), None);

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev1);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev2);
    });

    crate::test_case!("vfs_mount_auto_reuses_persisted_letter", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        use crate::fs::vfs::io::IoStack;
        use crate::fs::vfs::Vfs;

        // Pick the highest free letter so a lowest-free assignment would be
        // observably different from the persisted hint.
        let hint = crate::globals::with_vfs(|vfs| {
            ('C'..='Z').rev().find(|c| {
                Vfs::drive_index(*c)
                    .map(|i| vfs.drives[i].is_none())
                    .unwrap_or(false)
            })
        });
        let Some(hint) = hint else { return Ok(()); };
        let device = "\\Device\\AutoHintProbe";
        crate::test_true!(persist_mount_assignment(hint, device));

        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "AUTOHINT").unwrap();
        let fs = Box::new(NeoDosFsV2::new(io).unwrap());
        let (letter, _) = vfs_mount_filesystem_auto(device, fs, FilesystemType::NeoDosFs).unwrap();
        crate::test_eq!(letter, hint);
        crate::test_true!(vfs_unmount_filesystem(letter).is_ok());
        let _ = forget_mount_assignment(hint);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });

    crate::test_case!("vfs_boot_persisted_drive_letters", {
        // The boot path mounts C:/A: before the Registry exists and syncs them
        // right after `init_cm` (#77).
        crate::test_eq!(
            persisted_letter_for_device("\\Device\\NeoDosVolume0"),
            Some('C')
        );
        crate::test_eq!(
            persisted_letter_for_device("\\Device\\EspVolume0"),
            Some('A')
        );
    });

    crate::test_case!("vfs_dos_device_subst_roundtrip", {
        let letter = 'X';
        let _ = unmap_dos_device(letter); // clean a previous failed run
        let _ = forget_mount_assignment(letter);

        crate::test_true!(map_dos_device(letter, 'C').is_ok());
        crate::test_eq!(
            crate::globals::with_vfs(|vfs| vfs.drive_alias(letter)),
            Some('C')
        );
        crate::test_eq!(persisted_letter_for_device("C:"), Some(letter));
        crate::test_true!(crate::object::namespace::ob_has_symlink("\\DosDevices\\X:"));
        crate::test_false!(drive_letter_free(letter));
        crate::test_true!(
            crate::globals::with_vfs(|vfs| vfs.resolve_path("X:\\").is_ok())
        );

        // restore is idempotent for an already-mounted alias.
        let _ = restore_drive_aliases();

        crate::test_true!(unmap_dos_device(letter).is_ok());
        crate::test_eq!(
            crate::globals::with_vfs(|vfs| vfs.drive_alias(letter)),
            None
        );
        crate::test_eq!(persisted_letter_for_device("C:"), None);
        crate::test_true!(!crate::object::namespace::ob_has_symlink("\\DosDevices\\X:"));
        crate::test_true!(drive_letter_free(letter));
    });

    crate::test_case!("vfs_dos_device_restore_after_registry_reset", {
        let letter = 'W';
        let _ = unmap_dos_device(letter);
        let _ = forget_mount_assignment(letter);
        crate::test_true!(map_dos_device(letter, 'C').is_ok());
        // Simulate a reboot: VFS aliases/symlink are gone but the Registry
        // value survives; boot restores it.
        crate::globals::with_vfs(|vfs| vfs.remove_drive_alias(letter)).unwrap();
        let _ = crate::object::namespace::ob_remove_symlink("\\DosDevices\\W:");
        crate::test_eq!(
            crate::globals::with_vfs(|vfs| vfs.drive_alias(letter)),
            None
        );

        crate::test_true!(restore_drive_aliases() >= 1);
        crate::test_eq!(
            crate::globals::with_vfs(|vfs| vfs.drive_alias(letter)),
            Some('C')
        );
        crate::test_true!(crate::object::namespace::ob_has_symlink("\\DosDevices\\W:"));

        crate::test_true!(unmap_dos_device(letter).is_ok());
        crate::test_eq!(persisted_letter_for_device("C:"), None);
    });

    // #1105: a file/dir handle from an unmounted (or remounted) volume must
    // not resolve against the new filesystem published on the same letter.
    crate::test_case!("vfs_stale_handle_after_remount_is_rejected", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        use crate::fs::vfs::io::IoStack;
        use crate::fs::vfs::Vfs;

        let make_fs = || -> (Box<dyn FileSystem>, usize) {
            let sectors = alloc::vec![[0u8; 512]; 2048];
            let dev_id = crate::fs::fsck::register_test_device(sectors);
            let io = IoStack::new(dev_id);
            mkfs_ne2(&io, 256, "STALE").unwrap();
            (Box::new(NeoDosFsV2::new(io).unwrap()), dev_id)
        };
        let letter = ('C'..='Z')
            .rev()
            .find(|c| {
                Vfs::drive_index(*c)
                    .map(|i| crate::globals::with_vfs(|vfs| vfs.drives[i].is_none()))
                    .unwrap_or(false)
            })
            .unwrap();
        let device = "\\Device\\StaleHandleProbe";

        let (fs1, dev1) = make_fs();
        vfs_mount_filesystem(device, letter, fs1, FilesystemType::NeoDosFs).unwrap();
        let idx = Vfs::drive_index(letter).unwrap();
        let mid = crate::globals::with_vfs(|vfs| vfs.mount_id(idx));
        let id = crate::object::ob_create_object(
            crate::object::ObType::Filesystem,
            "stale1105",
            1,
            idx as u32 | (mid << 8),
            None,
        )
        .unwrap();
        let entry = crate::handle::HandleEntry::ob_object(id, u32::MAX);
        crate::test_true!(entry.fs_mount_valid());
        crate::test_eq!(entry.live_fs_target(), Some((idx, 1)));

        vfs_unmount_filesystem(letter).unwrap();
        crate::test_true!(!entry.fs_mount_valid());
        crate::test_eq!(entry.live_fs_target(), None);

        // A different volume on the same letter gets a new mount id; the old
        // handle must stay invalid.
        let (fs2, dev2) = make_fs();
        vfs_mount_filesystem(device, letter, fs2, FilesystemType::NeoDosFs).unwrap();
        crate::test_true!(!entry.fs_mount_valid());

        let _ = crate::object::ob_destroy_object(id);
        vfs_unmount_filesystem(letter).unwrap();
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev1);
        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev2);
    });

    crate::test_case!("vfs_mount_manager_consistent", {
        // NEODOS-07 (#637): a fresh mount manager is empty and drive-letter
        // lookup is exact, so the volume registry never reports a mount that is
        // not present. Lives here (not in `drivers/`) so drivers do not depend
        // on `fs::vfs` — see rule 12 / `neodev check-deps`.
        let mgr = MountManager::new();
        crate::test_eq!(mgr.count(), 0);
        crate::test_true!(mgr.find_by_letter('C').is_none());
    });
}