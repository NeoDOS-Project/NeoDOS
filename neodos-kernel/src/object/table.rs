//! Object table — extracted from mod.rs (mechanical split)
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use crate::hal::x64::irql::IfMutex;
use lazy_static::lazy_static;
use crate::object::types::{ObError, ObId, ObType, OB_NAME_LEN, ObObjectSnapshot, ObEnumEntry};
use crate::id_index::IdIndex;
use core::sync::atomic::{AtomicU64, Ordering};

// ── Reference-count observability (#663) ────────────────────────────────────
// A saturating or underflowing object refcount is a lifecycle bug; it must
// never be silent. Exposed via `ob_refcount_stats()`.
static OB_REF_OVERFLOW: AtomicU64 = AtomicU64::new(0);
static OB_REF_UNDERFLOW: AtomicU64 = AtomicU64::new(0);

pub trait ObOperations: Send + Sync {
    fn on_destroy(&self, _id: ObId, _native_id: u64) {}

    // NEODOS-06 (#636): Ob is the central dispatch point. Each hook returns
    // `None` when the object type does not implement it, so callers fall back to
    // their legacy path (behavior unchanged until a type registers ops).
    /// Synchronous read into `buf` at `offset`; `Some(n)` = handled (n bytes).
    fn read(&self, _id: ObId, _native_id: u64, _offset: u64, _buf: &mut [u8]) -> Option<usize> { None }
    /// Synchronous write from `buf` at `offset`; `Some(n)` = handled (n bytes).
    fn write(&self, _id: ObId, _native_id: u64, _offset: u64, _buf: &[u8]) -> Option<usize> { None }
    /// Device control; `Some(reply)` = handled.
    fn ioctl(&self, _id: ObId, _native_id: u64, _cmd: u32, _arg: u64) -> Option<i64> { None }
    /// Wait/peek; `Some(true)` = currently signalled/waitable.
    fn wait(&self, _id: ObId, _native_id: u64) -> Option<bool> { None }
}

/// Ops for file/directory handles opened via ObOpen → VFS resolution.
/// Currently a no-op; future use: release file locks, flush dirty pages.
pub struct FileHandleOps;

impl ObOperations for FileHandleOps {
    fn on_destroy(&self, _id: ObId, _native_id: u64) {}
}

pub static FILE_HANDLE_OPS: FileHandleOps = FileHandleOps;

// ── Per-object metadata ──

#[derive(Clone, Copy)]
pub struct ObObject {
    pub id: ObId,
    pub obj_type: ObType,
    pub name: [u8; OB_NAME_LEN],
    pub refcount: u32,
    pub flags: u32,
    pub native_id: u64,
    pub ops: Option<&'static dyn ObOperations>,
}

impl ObObject {
    pub fn name_str(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(OB_NAME_LEN);
        core::str::from_utf8(&self.name[..len]).unwrap_or("<?>")
    }

    fn set_name(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let len = bytes.len().min(OB_NAME_LEN - 1);
        self.name[..len].copy_from_slice(&bytes[..len]);
        self.name[len] = 0;
    }
}

// ── Object table ──

const INITIAL_TABLE_CAPACITY: usize = 64;

pub struct ObObjectTable {
    slots: Vec<Option<ObObject>>,
    /// NEODOS-05 (#635): `ObId -> slot` O(1) index instead of a linear scan over
    /// all slots (every handle access hits this).
    index: IdIndex,
    count: usize,
    next_id: ObId,
}

impl ObObjectTable {
    pub fn new() -> Self {
        ObObjectTable {
            slots: Vec::with_capacity(INITIAL_TABLE_CAPACITY),
            index: IdIndex::new(),
            count: 0,
            next_id: 1,
        }
    }

    /// Register a new object. Returns the assigned ObId on success.
    pub fn create(
        &mut self,
        obj_type: ObType,
        name: &str,
        native_id: u64,
        flags: u32,
        ops: Option<&'static dyn ObOperations>,
    ) -> Result<ObId, ObError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);

        let mut object = ObObject {
            id,
            obj_type,
            name: [0u8; OB_NAME_LEN],
            refcount: 1,
            flags,
            native_id,
            ops,
        };
        object.set_name(name);

        let slot_idx = match self.slots.iter().position(|s| s.is_none()) {
            Some(pos) => {
                self.slots[pos] = Some(object);
                pos
            }
            None => {
                self.slots.push(Some(object));
                self.slots.len() - 1
            }
        };
        self.index.insert(id as u64, slot_idx);
        self.count += 1;
        Ok(id)
    }

    /// Look up an object by ID. Returns a copy. O(1) average via the id index.
    pub fn lookup(&self, id: ObId) -> Option<ObObject> {
        let idx = self.index.get(id as u64)?;
        self.slots.get(idx)?.as_ref().copied()
    }

    /// Mutable lookup. O(1) average via the id index.
    pub fn lookup_mut(&mut self, id: ObId) -> Option<&mut ObObject> {
        let idx = self.index.get(id as u64)?;
        self.slots.get_mut(idx)?.as_mut()
    }

    /// Increment reference count. Returns new count. Saturation at `u32::MAX`
    /// is counted in `OB_REF_OVERFLOW` (and logged) instead of being silently
    /// pinned.
    pub fn reference(&mut self, id: ObId) -> Result<u32, ObError> {
        self.lookup_mut(id)
            .map(|o| {
                if o.refcount == u32::MAX {
                    OB_REF_OVERFLOW.fetch_add(1, Ordering::Relaxed);
                    kwarn!(crate::log::LogSubsys::Object,
                        "object refcount overflow (u32::MAX) id={}", id);
                }
                o.refcount = o.refcount.saturating_add(1);
                o.refcount
            })
            .ok_or(ObError::NotFound)
    }

    /// Decrement reference count. Returns new count. A decrement of an
    /// already-zero count is counted in `OB_REF_UNDERFLOW` (and logged) instead
    /// of silently returning 0.
    pub fn dereference(&mut self, id: ObId) -> Result<u32, ObError> {
        self.lookup_mut(id)
            .map(|o| {
                if o.refcount > 0 {
                    o.refcount -= 1;
                } else {
                    OB_REF_UNDERFLOW.fetch_add(1, Ordering::Relaxed);
                    kwarn!(crate::log::LogSubsys::Object,
                        "object refcount underflow (already 0) id={}", id);
                }
                o.refcount
            })
            .ok_or(ObError::NotFound)
    }

    /// Test-only: force an object's reference count, so the overflow/
    /// underflow guards can be exercised deterministically without acquiring
    /// 2^32 references. Never used on a production path.
    #[doc(hidden)]
    pub fn set_refcount_for_test(&mut self, id: ObId, n: u32) -> Result<(), ObError> {
        self.lookup_mut(id).ok_or(ObError::NotFound).map(|o| o.refcount = n)
    }

    /// Validate and unlink an object for destruction, returning its
    /// `(ops, native_id)` so the caller can run `on_destroy` **outside** the
    /// table lock.
    ///
    /// Fails with `RefCountHeld` if the object still has extra references
    /// (refcount > 1). On success the slot is cleared while the lock is held,
    /// so the object is unreachable and cannot be resurrected by a concurrent
    /// `reference` before its `on_destroy` runs.
    ///
    /// The caller MUST invoke the returned callback without holding `OB_TABLE`:
    /// some ops re-enter the Object Manager (e.g. `PipeObOps::on_destroy` ->
    /// `PIPE_MANAGER.free_pipe` -> `ob_destroy_object`), which self-deadlocks on
    /// the non-reentrant table mutex.
    pub fn take_for_destroy(
        &mut self,
        id: ObId,
    ) -> Result<(Option<&'static dyn ObOperations>, u64, ObType), ObError> {
        let idx = self.index.get(id as u64).ok_or(ObError::NotFound)?;

        let refcount = self.slots[idx].as_ref().map_or(0, |o| o.refcount);
        if refcount > 1 {
            return Err(ObError::RefCountHeld);
        }

        // Extract ops and native_id before dropping the slot.
        let ops = self.slots[idx].as_ref().and_then(|o| o.ops);
        let native_id = self.slots[idx].as_ref().map_or(0, |o| o.native_id);
        let obj_type = self.slots[idx].as_ref().map_or(ObType::Unknown, |o| o.obj_type);

        self.slots[idx] = None;
        self.index.remove(id as u64);
        self.count -= 1;
        // Drop any SecurityDescriptor so it cannot leak, and cannot bleed onto a
        // reused ObId (#664). Lock order: OB_TABLE -> OB_SECURITY; there is no
        // path that takes OB_SECURITY then OB_TABLE, so this cannot deadlock.
        OB_SECURITY.lock().remove(&id);
        Ok((ops, native_id, obj_type))
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn snapshot(&self) -> Vec<ObObjectSnapshot> {
        self.slots
            .iter()
            .flatten()
            .map(|o| ObObjectSnapshot {
                id: o.id,
                obj_type: o.obj_type,
                name: alloc::string::String::from(o.name_str()),
                refcount: o.refcount,
                flags: o.flags,
                native_id: o.native_id,
            })
            .collect()
    }
}

// ── Global table ──

lazy_static! {
    pub(crate) static ref OB_TABLE: IfMutex<ObObjectTable> = IfMutex::new(ObObjectTable::new());

    /// Separate store for SecurityDescriptors, keyed by ObId.
    /// Kept separate from ObObject to preserve Copy on ObObject.
    pub(crate) static ref OB_SECURITY: IfMutex<BTreeMap<ObId, crate::security::acl::SecurityDescriptor>> =
        IfMutex::new(BTreeMap::new());
}

pub fn init_object_manager() {
    let mut table = OB_TABLE.lock();
    // Create the root namespace directory
    let _ = table.create(ObType::Directory, "\\", 0, 0, None);
    // Register base type directory entries for the namespace
    for (name, typ, native_id) in &[
        ("Process", ObType::Process, 1u64),
        ("Driver", ObType::Driver, 2),
        ("Device", ObType::Device, 3),
        ("Pipe", ObType::Pipe, 4),
        ("Filesystem", ObType::Filesystem, 5),
        ("Directory", ObType::Directory, 6),
        ("Key", ObType::Key, 7),
        ("Event", ObType::Event, 8),
        ("MemoryRegion", ObType::MemoryRegion, 9),
        ("Section", ObType::Section, 10),
        ("Socket", ObType::Socket, 11),
    ] {
        let _ = table.create(*typ, name, *native_id, 0, None);
    }
}

// ── Public API ──

pub fn ob_create_object(
    obj_type: ObType,
    name: &str,
    native_id: u64,
    flags: u32,
    ops: Option<&'static dyn ObOperations>,
) -> Result<ObId, ObError> {
    let mut table = OB_TABLE.lock();
    let id = table.create(obj_type, name, native_id, flags, ops)?;
    // Register Event liveness while the table lock is still held so a
    // concurrent destroy of another Event of the same type cannot observe
    // this object as published but uncounted.
    if obj_type == ObType::Event {
        super::event_object_registered(native_id as u32);
    }
    Ok(id)
}

fn notify_event_destroyed(
    id: ObId,
    obj_type: ObType,
    native_id: u64,
) {
    if obj_type == ObType::Event {
        let _ = super::event_object_unregistered(native_id as u32);
        let magic = crate::kwait::WaitReason::Event {
            event_type: native_id as u32,
        }.encode_magic();
        let result = crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND;
        if crate::scheduler::abort_event_waiters_for_ob(id as u64, magic, result).is_none() {
            // Scheduler contended: defer an ObId-specific abort (never a
            // type-wide abort that could hit another live Event object).
            crate::scheduler::defer_event_abort(id as u64, magic, result);
        }
    }
}

pub fn ob_destroy_object(id: ObId) -> Result<(), ObError> {
    // Phase 1: validate + unlink under the table lock.
    let (ops, native_id, obj_type) = {
        let mut table = OB_TABLE.lock();
        table.take_for_destroy(id)?
    };
    // Phase 2: run the type callback WITHOUT holding OB_TABLE. Some ops re-enter
    // the Object Manager (PipeObOps::on_destroy -> PIPE_MANAGER.free_pipe ->
    // ob_destroy_object); running them under the non-reentrant table mutex
    // would self-deadlock (#662).
    if let Some(cb) = ops {
        cb.on_destroy(id, native_id);
    }
    notify_event_destroyed(id, obj_type, native_id);
    // VFS-1.3: Remove stale namespace entry for this ObId.
    let _ = crate::object::namespace::ob_remove_by_id(id);
    Ok(())
}

pub fn ob_lookup(id: ObId) -> Option<ObObject> {
    OB_TABLE.lock().lookup(id)
}

pub fn ob_open_object(id: ObId, _access: u32) -> Result<(), ObError> {
    OB_TABLE.lock().reference(id)?;
    Ok(())
}

pub fn ob_close_object(id: ObId) -> Result<(), ObError> {
    // Phase 1: drop the final reference and unlink the object under the lock.
    // Unlinking while the lock is held closes the finalize window (#661): once
    // the refcount reaches 0 the object is unreachable, so a concurrent
    // reference/open cannot resurrect it and a second close/destroy cannot run
    // on_destroy again.
    let (ops, native_id, obj_type) = {
        let mut table = OB_TABLE.lock();
        let cnt = table.dereference(id)?;
        if cnt > 0 {
            return Ok(());
        }
        table.take_for_destroy(id)?
    };
    // Phase 2: run on_destroy WITHOUT holding OB_TABLE (some ops re-enter the
    // Object Manager; see ob_destroy_object / PipeObOps, #662).
    if let Some(cb) = ops {
        cb.on_destroy(id, native_id);
    }
    notify_event_destroyed(id, obj_type, native_id);
    // VFS-1.3: Remove stale namespace entry for this ObId.
    let _ = crate::object::namespace::ob_remove_by_id(id);
    Ok(())
}

pub fn ob_reference(id: ObId) -> Result<u32, ObError> {
    OB_TABLE.lock().reference(id)
}

pub fn ob_dereference(id: ObId) -> Result<u32, ObError> {
    OB_TABLE.lock().dereference(id)
}

/// `(overflow, underflow)` reference-count anomaly counters (#663).
pub fn ob_refcount_stats() -> (u64, u64) {
    (
        OB_REF_OVERFLOW.load(Ordering::Relaxed),
        OB_REF_UNDERFLOW.load(Ordering::Relaxed),
    )
}

/// Test-only: force an object's reference count (see `set_refcount_for_test`).
#[doc(hidden)]
pub fn ob_set_refcount_for_test(id: ObId, n: u32) -> Result<(), ObError> {
    OB_TABLE.lock().set_refcount_for_test(id, n)
}

pub fn ob_count() -> usize {
    OB_TABLE.lock().len()
}

pub fn ob_enum_snapshot() -> Vec<ObObjectSnapshot> {
    OB_TABLE.lock().snapshot()
}

// ── OB-010: ObOpen path-based lookup with security ──


/// Create an object and register it in the Ob namespace at the specified path.
/// Used by sys_ob_create (RAX=61).
/// For Pipe objects, also creates the underlying pipe buffer.
pub fn ob_create_object_path(
    path_str: &str,
    obj_type: ObType,
    attrs: u32,
    ops: Option<&'static dyn ObOperations>,
) -> Result<ObId, ObError> {
    let normalized = crate::object::namespace::normalize_path(path_str);
    let leaf = match normalized.rfind('\\') {
        Some(idx) => &normalized[idx + 1..],
        None => return Err(ObError::InvalidParam),
    };
    if leaf.is_empty() || leaf == "\\" {
        return Err(ObError::InvalidParam);
    }

    // Reject Unknown type — only concrete types are valid for path creation
    if obj_type == ObType::Unknown {
        return Err(ObError::InvalidType);
    }

    // VFS-3.3: Prevent ob_create inside \Global\FileSystem\ — FS objects go through VFS
    if normalized.starts_with("\\Global\\FileSystem") {
        return Err(ObError::InvalidParam);
    }

    let native_id = match obj_type {
        ObType::Pipe => {
            let pipe_id = crate::object::pipe::PIPE_MANAGER.alloc()?;
            pipe_id as u64
        }
        _ => attrs as u64,
    };

    // Path-created pipes always get the pipe destroy callback so closing the
    // final handle releases the slot even when the caller passed no ops.
    let ops = match (obj_type, ops) {
        (ObType::Pipe, None) => Some(&crate::object::pipe::PIPE_OPS as &'static dyn ObOperations),
        (_, ops) => ops,
    };

    let id = match ob_create_object(obj_type, leaf, native_id, attrs, ops) {
        Ok(id) => id,
        Err(e) => {
            if obj_type == ObType::Pipe {
                crate::object::pipe::PIPE_MANAGER.free_pipe(native_id as u16);
            }
            return Err(e);
        }
    };
    if obj_type == ObType::Pipe {
        crate::object::pipe::PIPE_MANAGER.bind_object(native_id as u16, id);
    }

    // Insert into namespace (create parent directories as needed)
    let _ = crate::object::namespace::ob_create_directory_tree(&normalized);
    match crate::object::namespace::ob_insert_object(&normalized, id) {
        Ok(_) => Ok(id),
        Err(_) => {
            let _ = ob_destroy_object(id);
            Err(ObError::AlreadyExists)
        }
    }
}


/// Attach a SecurityDescriptor to an existing Object Manager object.
/// Used to enable access checks for ObOpen.
/// Set the name of an ObObject (used by ObSetInfo).
pub fn ob_set_object_name(id: ObId, name: &str) -> Result<(), ObError> {
    let mut table = OB_TABLE.lock();
    let obj = table.lookup_mut(id).ok_or(ObError::NotFound)?;
    let bytes = name.as_bytes();
    let len = bytes.len().min(OB_NAME_LEN - 1);
    obj.name[..len].copy_from_slice(&bytes[..len]);
    obj.name[len] = 0;
    Ok(())
}

/// Kernel-internal name update for VFS operations (rename). Userland renames
/// go through `ObSetInfo(ObjectName)`, which rejects protected namespaces and
/// path-like names (AUDIT-004 / #812).
pub fn ob_set_object_name_trusted(id: ObId, name: &str) -> Result<(), ObError> {
    ob_set_object_name(id, name)
}

pub fn ob_set_security(
    id: ObId,
    sd: crate::security::acl::SecurityDescriptor,
) -> Result<(), ObError> {
    // Serialize existence validation and descriptor publication with
    // take_for_destroy/ob_close_object using the canonical OB_TABLE ->
    // OB_SECURITY order; otherwise a concurrent final close can remove the
    // object between lookup and insert and leave an orphan descriptor.
    let table = OB_TABLE.lock();
    table.lookup(id).ok_or(ObError::NotFound)?;
    OB_SECURITY.lock().insert(id, sd);
    drop(table);
    Ok(())
}

/// Re-evaluate the object's current DACL against `token` for `desired_access`.
/// Used by operations that must honor both the handle's granted access and
/// any later DACL change (#956).
pub fn ob_check_access(
    id: ObId,
    token: &crate::security::token::Token,
    desired_access: u32,
) -> bool {
    let sd = OB_SECURITY.lock().get(&id).cloned();
    crate::security::access::se_access_check(token, sd.as_ref(), desired_access)
}

// ── Tests ──

