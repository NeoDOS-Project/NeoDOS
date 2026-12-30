use alloc::vec::Vec;
use core::ops::{Index, IndexMut};
use crate::object::{ObId, ObType, ob_create_object, ob_close_object, ob_lookup};

/// Sentinel values for special file descriptors (stdin/stdout/stderr).
/// These are not real ObObject IDs; they sit in object_id to identify
/// the stream type without needing a separate `kind` field.
pub const HANDLE_CLOSED: ObId = 0;
pub const HANDLE_STDIN: ObId  = ObId::MAX;       // 0xFFFF_FFFF_FFFF_FFFF
pub const HANDLE_STDOUT: ObId = ObId::MAX - 1;   // 0xFFFF_FFFF_FFFF_FFFE
pub const HANDLE_STDERR: ObId = ObId::MAX - 2;   // 0xFFFF_FFFF_FFFF_FFFD

#[derive(Debug, Clone, Copy)]
pub struct HandleEntry {
    /// Object Manager ID. 0 = closed.
    /// HANDLE_STDIN/STDOUT/STDERR sentinels for standard streams.
    /// All other values reference an ObObject in the Object Manager.
    pub object_id: ObId,
    /// Per-handle offset for file-like objects (read/write position).
    pub offset: u64,
    /// Access mask granted by `ObOpen` (NT READ/WRITE/EXECUTE/DELETE bits).
    pub access: u32,
    /// Explicit pipe endpoint ownership: 0 = not a pipe endpoint handle,
    /// 1 = read end (owns one read ref), 2 = write end (owns one write ref).
    /// Generic handles opened with ObOpen on a pipe path are NOT endpoints.
    pub pipe_end: u8,
}

impl HandleEntry {
    pub const fn closed() -> Self {
        HandleEntry { object_id: HANDLE_CLOSED, offset: 0, access: 0, pipe_end: 0 }
    }

    pub const fn stdin() -> Self {
        HandleEntry { object_id: HANDLE_STDIN, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    pub const fn stdout() -> Self {
        HandleEntry { object_id: HANDLE_STDOUT, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    pub const fn stderr() -> Self {
        HandleEntry { object_id: HANDLE_STDERR, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    /// Create a pipe read handle, registered in the Object Manager.
    /// offset=0 marks this as a read end.
    pub fn pipe_read(pipe_id: u8) -> Self {
        let ob_id = ob_create_object(
            ObType::Pipe,
            core::str::from_utf8(&[b'P', b'I', b'P', b'E', b'_', b'R', pipe_id + b'0']).unwrap_or("PIPE_R"),
            pipe_id as u64, 0, None,
        ).unwrap_or(0);
        HandleEntry { object_id: ob_id, offset: 0, access: 1, pipe_end: 1 }
    }

    /// Create a pipe write handle, registered in the Object Manager.
    /// offset=1 marks this as a write end.
    pub fn pipe_write(pipe_id: u8) -> Self {
        let ob_id = ob_create_object(
            ObType::Pipe,
            core::str::from_utf8(&[b'P', b'I', b'P', b'E', b'_', b'W', pipe_id + b'0']).unwrap_or("PIPE_W"),
            pipe_id as u64, 0, None,
        ).unwrap_or(0);
        HandleEntry { object_id: ob_id, offset: 1, access: 2, pipe_end: 2 }
    }

    /// Create a file handle, registered in the Object Manager.
    /// The drive index is stored in the ObObject's flags field.
    pub fn file(drive: u8, inode: u32) -> Self {
        let ob_id = ob_create_object(
            ObType::Filesystem, "FILE", inode as u64, drive as u32, None,
        ).unwrap_or(0);
        HandleEntry { object_id: ob_id, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    /// Create a device handle.
    pub fn device(device_id: u32) -> Self {
        let ob_id = ob_create_object(
            ObType::Device, "DEVICE", device_id as u64, 0, None,
        ).unwrap_or(0);
        HandleEntry { object_id: ob_id, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    /// Create an event handle.
    pub fn event(event_type: u32) -> Self {
        let ob_id = ob_create_object(
            ObType::Event, "EVENT", event_type as u64, 0, None,
        ).unwrap_or(0);
        HandleEntry { object_id: ob_id, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    /// Create a directory handle.
    /// The drive index is stored in the ObObject's flags field.
    pub fn dir(drive: u8, inode: u32) -> Self {
        let ob_id = ob_create_object(
            ObType::Directory, "DIR", inode as u64, drive as u32, None,
        ).unwrap_or(0);
        HandleEntry { object_id: ob_id, offset: 0, access: u32::MAX, pipe_end: 0 }
    }

    /// Create an Object Manager handle (backed by an existing ObObject).
    /// Used by ObOpen (RAX=60) to reference kernel objects via the namespace.
    pub fn ob_object(object_id: ObId, _access_mask: u32) -> Self {
        HandleEntry { object_id, offset: 0, access: _access_mask, pipe_end: 0 }
    }

    /// Duplicate this handle, acquiring the same references the original
    /// owns (Ob object + pipe end). Used by dup2 and child stdio inheritance
    /// so closing one copy cannot destroy the resource for the other (#815).
    pub fn duplicate(&self) -> Option<Self> {
        let pipe_read = self.is_pipe_read();
        let pipe_write = self.is_pipe_write();
        let pipe_id = self.native_id().unwrap_or(0) as u16;
        if pipe_read {
            if !crate::object::pipe::PIPE_MANAGER.inc_read_ref(pipe_id) {
                return None;
            }
        } else if pipe_write {
            if !crate::object::pipe::PIPE_MANAGER.inc_write_ref(pipe_id) {
                return None;
            }
        }
        if self.has_ob_object() && crate::object::ob_reference(self.object_id).is_err() {
            if pipe_read {
                crate::object::pipe::PIPE_MANAGER.rollback_read_ref(pipe_id);
            } else if pipe_write {
                crate::object::pipe::PIPE_MANAGER.rollback_write_ref(pipe_id);
            }
            return None;
        }
        Some(*self)
    }

    /// Close this handle: release the pipe end and/or the Ob reference.
    /// Double-close and stale-handle scenarios are safe.
    pub fn close(&mut self) {
        if self.is_pipe_read() {
            crate::object::pipe::PIPE_MANAGER
                .dec_read_ref(self.native_id().unwrap_or(0) as u16);
        } else if self.is_pipe_write() {
            crate::object::pipe::PIPE_MANAGER
                .dec_write_ref(self.native_id().unwrap_or(0) as u16);
        }
        if self.has_ob_object() {
            let _ = ob_close_object(self.object_id);
        }
        *self = HandleEntry::closed();
    }

    /// True if this handle references a real ObObject (not a standard stream).
    /// Standard streams (stdin=MAX, stdout=MAX-1, stderr=MAX-2) and
    /// closed (0) all return false.
    pub fn has_ob_object(&self) -> bool {
        self.object_id > 0 && self.object_id < HANDLE_STDERR
    }

    pub fn is_open(&self) -> bool {
        self.object_id != HANDLE_CLOSED
    }

    pub fn is_stdio(&self) -> bool {
        self.object_id >= HANDLE_STDERR
    }

    pub fn is_stdin(&self) -> bool {
        self.object_id == HANDLE_STDIN
    }

    pub fn is_stdout(&self) -> bool {
        self.object_id == HANDLE_STDOUT
    }

    pub fn is_stderr(&self) -> bool {
        self.object_id == HANDLE_STDERR
    }

    /// Check whether the referenced ObObject still exists in the Object Manager.
    /// Standard-stream sentinels (stdin/stdout/stderr) always report valid.
    pub fn is_valid(&self) -> bool {
        if !self.has_ob_object() {
            return true;
        }
        ob_lookup(self.object_id).is_some()
    }

    /// True if the handle is open AND the referenced ObObject is still alive.
    pub fn is_open_and_valid(&self) -> bool {
        self.is_open() && self.is_valid()
    }

    /// True if this handle explicitly owns a pipe read endpoint.
    pub fn is_pipe_read(&self) -> bool {
        self.pipe_end == 1 && self.obj_type() == Some(ObType::Pipe)
    }

    /// True if this handle explicitly owns a pipe write endpoint.
    pub fn is_pipe_write(&self) -> bool {
        self.pipe_end == 2 && self.obj_type() == Some(ObType::Pipe)
    }

    /// Look up the associated ObObject, if any.
    pub fn obj_type(&self) -> Option<ObType> {
        if !self.has_ob_object() { return None; }
        ob_lookup(self.object_id).map(|o| o.obj_type)
    }

    /// Get the native_id from the ObObject (pipe_id, inode, pid, etc.)
    pub fn native_id(&self) -> Option<u64> {
        if !self.has_ob_object() { return None; }
        ob_lookup(self.object_id).map(|o| o.native_id)
    }

    /// Get the drive index from a file/dir ObObject (stored in flags).
    pub fn drive(&self) -> Option<u8> {
        if !self.has_ob_object() { return None; }
        ob_lookup(self.object_id).map(|o| (o.flags & 0xFF) as u8)
    }

    /// Mount generation captured when the filesystem object was opened.
    pub fn mount_id(&self) -> Option<u32> {
        if !self.has_ob_object() { return None; }
        ob_lookup(self.object_id).map(|o| o.flags >> 8)
    }

    /// Resolve `(drive, inode)` only while the captured mount is still the
    /// one published for that drive. A handle that survives unmount/remount
    /// must not reach the new volume (#1105).
    pub fn live_fs_target(&self) -> Option<(usize, u32)> {
        let obj = ob_lookup(self.object_id)?;
        let drive = (obj.flags & 0xFF) as usize;
        let captured = obj.flags >> 8;
        let current = crate::globals::with_vfs(|vfs| vfs.mount_id(drive));
        if captured != current {
            return None;
        }
        Some((drive, self.native_id()? as u32))
    }

    /// True when this filesystem handle still belongs to the live mount.
    pub fn fs_mount_valid(&self) -> bool {
        self.live_fs_target().is_some()
    }
}

const CLOSED_SENTINEL: HandleEntry = HandleEntry::closed();

#[derive(Debug, Clone)]
pub struct HandleTable {
    entries: Vec<HandleEntry>,
}

impl HandleTable {
    /// True when any open handle points at `drive` (used by unmount).
    pub fn any_on_drive(&self, drive: u8) -> bool {
        self.entries.iter().any(|e| e.is_open() && e.drive() == Some(drive))
    }

    pub fn new() -> Self {
        HandleTable { entries: Vec::new() }
    }

    pub fn with_defaults() -> Self {
        let mut table = HandleTable { entries: Vec::new() };
        table.entries.push(HandleEntry::stdin());
        table.entries.push(HandleEntry::stdout());
        table.entries.push(HandleEntry::stderr());
        table
    }

    pub fn entries(&self) -> &[HandleEntry] {
        &self.entries
    }

    pub fn entries_mut(&mut self) -> &mut [HandleEntry] {
        &mut self.entries
    }

    pub fn iter_mut(&mut self) -> core::slice::IterMut<'_, HandleEntry> {
        self.entries.iter_mut()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, fd: u8) -> HandleEntry {
        let idx = fd as usize;
        self.entries.get(idx).copied().unwrap_or(CLOSED_SENTINEL)
    }

    pub fn set(&mut self, fd: u8, entry: HandleEntry) {
        let idx = fd as usize;
        if idx >= self.entries.len() {
            self.entries.resize(idx + 1, HandleEntry::closed());
        }
        self.entries[idx] = entry;
    }

    /// True when `alloc_handle` can succeed without growing past the 255 cap
    /// given the current table state (preflight used under SCHEDULER lock to
    /// make multi-step publication non-fallible after validation).
    pub fn has_handle_capacity(&self) -> bool {
        if (3..self.entries.len()).any(|i| !self.entries[i].is_open()) {
            return true;
        }
        self.entries.len() <= 255
    }

    pub fn alloc_handle(&mut self, entry: HandleEntry) -> Option<u8> {
        for i in 3..self.entries.len() {
            if !self.entries[i].is_open() {
                self.entries[i] = entry;
                return Some(i as u8);
            }
        }
        let len = self.entries.len();
        if len > 255 {
            return None;
        }
        let fd = len as u8;
        self.entries.push(entry);
        Some(fd)
    }

    pub fn alloc_two_handles(&mut self, e1: HandleEntry, e2: HandleEntry) -> Option<(u8, u8)> {
        let mut first: Option<u8> = None;
        let mut second: Option<u8> = None;
        for i in 3..self.entries.len() {
            if !self.entries[i].is_open() {
                if first.is_none() {
                    first = Some(i as u8);
                } else if second.is_none() {
                    second = Some(i as u8);
                    break;
                }
            }
        }
        if let (Some(f), None) = (first, second) {
            // Need to grow the table by one handle. Enforce the same 255-entry
            // cap as `alloc_handle` and use the exact new index: the previous
            // `self.entries.len() as u8 - 1` truncated/underflowed at len >= 256
            // and aliased fd 0 (#668).
            let len = self.entries.len();
            if len > 255 {
                return None;
            }
            self.entries.push(e2);
            self.entries[f as usize] = e1;
            return Some((f, len as u8));
        }
        if first.is_none() && second.is_none() {
            // Empty post-stdio table (fresh process): grow by two entries.
            let len = self.entries.len();
            if len > 254 {
                return None;
            }
            self.entries.push(e1);
            self.entries.push(e2);
            return Some((len as u8, (len + 1) as u8));
        }
        match (first, second) {
            (Some(a), Some(b)) => {
                self.entries[a as usize] = e1;
                self.entries[b as usize] = e2;
                Some((a, b))
            }
            _ => None,
        }
    }

    /// Reserve capacity for two handles and call `reserve` before publishing
    /// either entry. Returns None without mutating the table if capacity or
    /// reference reservation fails, so no thread can observe a partial handle.
    pub fn alloc_two_handles_with(
        &mut self,
        e1: HandleEntry,
        e2: HandleEntry,
        reserve: impl FnOnce() -> bool,
    ) -> Option<(u8, u8)> {
        let mut first: Option<u8> = None;
        let mut second: Option<u8> = None;
        let len = self.entries.len();
        for i in 3..len {
            if !self.entries[i].is_open() {
                if first.is_none() {
                    first = Some(i as u8);
                } else if second.is_none() {
                    second = Some(i as u8);
                    break;
                }
            }
        }
        #[derive(Clone, Copy)]
        enum Plan { Reuse(u8, u8), GrowOne(u8), GrowTwo }
        let plan = match (first, second) {
            (Some(a), Some(b)) => Plan::Reuse(a, b),
            (Some(a), None) => {
                if len > 255 { return None; }
                Plan::GrowOne(a)
            }
            (None, None) => {
                if len > 254 { return None; }
                Plan::GrowTwo
            }
            _ => return None,
        };
        // Reserve Vec capacity fallibly BEFORE incrementing pipe/Ob refs so an
        // OOM cannot leave reserved references behind or panic on push.
        let additional = match plan {
            Plan::Reuse(..) => 0,
            Plan::GrowOne(_) => 1,
            Plan::GrowTwo => 2,
        };
        if additional > 0 && self.entries.try_reserve(additional).is_err() {
            return None;
        }
        if !reserve() {
            return None;
        }
        match plan {
            Plan::Reuse(a, b) => {
                self.entries[a as usize] = e1;
                self.entries[b as usize] = e2;
                Some((a, b))
            }
            Plan::GrowOne(a) => {
                self.entries[a as usize] = e1;
                self.entries.push(e2);
                Some((a, len as u8))
            }
            Plan::GrowTwo => {
                self.entries.push(e1);
                self.entries.push(e2);
                Some((len as u8, (len + 1) as u8))
            }
        }
    }

}

impl Index<usize> for HandleTable {
    type Output = HandleEntry;
    fn index(&self, index: usize) -> &HandleEntry {
        self.entries.get(index).unwrap_or(&CLOSED_SENTINEL)
    }
}

impl IndexMut<usize> for HandleTable {
    fn index_mut(&mut self, index: usize) -> &mut HandleEntry {
        if index >= self.entries.len() {
            self.entries.resize(index + 1, HandleEntry::closed());
        }
        &mut self.entries[index]
    }
}

pub fn default_handle_table() -> HandleTable {
    HandleTable::with_defaults()
}

pub fn closed_handle_table() -> HandleTable {
    HandleTable::new()
}

pub fn alloc_handle(table: &mut HandleTable, entry: HandleEntry) -> Option<u8> {
    table.alloc_handle(entry)
}

pub fn alloc_two_handles(table: &mut HandleTable, e1: HandleEntry, e2: HandleEntry) -> Option<(u8, u8)> {
    table.alloc_two_handles(e1, e2)
}

// ── Tests ──────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use crate::object::ObType;

    test_case!("handle_table_250_handles", {
        let mut ht = HandleTable::with_defaults();
        for i in 0..250 {
            let fd = ht.alloc_handle(HandleEntry::file(0, i));
            test_true!(fd.is_some());
            test_eq!(fd.unwrap() as usize, 3 + i as usize);
        }
        test_eq!(ht.len(), 3 + 250);
        for i in 0..250 {
            let entry = ht.get((3 + i) as u8);
            test_eq!(entry.obj_type(), Some(ObType::Filesystem));
            let nid = entry.native_id().unwrap_or(0xFFFFFFFF);
            test_eq!(nid, i as u64);
        }
    });

    test_case!("alloc_two_handles_with_is_transactional", {
        let mut ht = HandleTable::with_defaults();
        let before = ht.len();
        let e1 = HandleEntry::ob_object(0xAAAA, 1);
        let e2 = HandleEntry::ob_object(0xAAAB, 1);
        test_true!(ht.alloc_two_handles_with(e1, e2, || false).is_none());
        test_eq!(ht.len(), before);
        test_eq!(ht.get(3).is_open(), false);
        test_eq!(ht.get(4).is_open(), false);
        let (r, w) = ht.alloc_two_handles_with(e1, e2, || true).expect("publish");
        test_eq!((r, w), (3, 4));
        test_eq!(ht.get(r).object_id, 0xAAAA);
        test_eq!(ht.get(w).object_id, 0xAAAB);
    });

    test_case!("alloc_two_handles_grows_fresh_table", {
        let mut ht = HandleTable::with_defaults();
        let (r, w) = ht.alloc_two_handles(
            HandleEntry::pipe_read(0),
            HandleEntry::pipe_write(0),
        ).expect("fresh table must grow for a pipe pair");
        test_eq!(r, 3);
        test_eq!(w, 4);
        test_true!(ht.get(r).is_open());
        test_true!(ht.get(w).is_open());
    });

    test_case!("handle_table_reuse_closed_slots", {
        let mut ht = HandleTable::with_defaults();
        for i in 0..10 {
            ht.alloc_handle(HandleEntry::file(0, i));
        }
        test_eq!(ht.len(), 13);
        ht.set(3, HandleEntry::closed());
        ht.set(4, HandleEntry::closed());
        ht.set(5, HandleEntry::closed());
        let fd = ht.alloc_handle(HandleEntry::file(1, 42));
        test_eq!(fd, Some(3));
        test_eq!(ht.get(3).native_id().unwrap_or(0), 42);
    });

    test_case!("alloc_two_handles_respects_capacity", {
        // #668: alloc_two_handles must not exceed the 255-entry cap or truncate
        // the returned fd through u8. The old grow path pushed past the cap at
        // len >= 256 and returned `len as u8 - 1` (aliasing fd 0).
        let mut ht = HandleTable::with_defaults();
        let mut n = 0;
        while ht.alloc_handle(HandleEntry::stdin()).is_some() {
            n += 1;
            if n > 1000 {
                break;
            }
        }
        test_eq!(ht.len(), 256);
        // Exactly one free slot with the table already at the cap: growing by
        // one would exceed it, so alloc_two_handles must refuse.
        ht.set(3, HandleEntry::closed());
        test_true!(ht.alloc_two_handles(HandleEntry::stdin(), HandleEntry::stdout()).is_none());
        // The single free slot is still usable by alloc_handle.
        test_eq!(ht.alloc_handle(HandleEntry::stdin()), Some(3));
    });

    test_case!("handle_table_default", {
        let table = default_handle_table();
        test_true!(table[0].is_stdin());
        test_true!(table[1].is_stdout());
        test_true!(table[2].is_stderr());
        for i in 3..16 {
            test_true!(!table[i].is_open());
        }
    });

    test_case!("handle_table_closed", {
        let table = closed_handle_table();
        for i in 0..16 {
            test_true!(!table[i].is_open());
        }
    });

    test_case!("handle_entry_constructors", {
        let r = HandleEntry::pipe_read(5);
        test_true!(r.is_pipe_read());
        test_eq!(r.native_id(), Some(5));
        let w = HandleEntry::pipe_write(3);
        test_true!(w.is_pipe_write());
        test_eq!(w.native_id(), Some(3));
        let f = HandleEntry::file(2, 42);
        test_eq!(f.obj_type(), Some(ObType::Filesystem));
        test_eq!(f.native_id(), Some(42));
        test_eq!(f.drive(), Some(2));
        test_eq!(f.offset, 0);
    });

    test_case!("vfs_ownership_is_valid", {
        let entry = HandleEntry::file(0, 100);
        test_true!(entry.has_ob_object());
        test_true!(entry.is_open());
        test_true!(entry.is_valid());
        test_true!(entry.is_open_and_valid());
        test_eq!(entry.obj_type(), Some(ObType::Filesystem));
        test_eq!(entry.native_id(), Some(100));
        let mut e = entry;
        e.close();
        test_true!(!e.is_open());
    });

    test_case!("vfs_ownership_is_valid_after_obj_destroyed", {
        let entry = HandleEntry::file(0, 200);
        let obj_id = entry.object_id;
        test_true!(entry.is_valid());
        crate::object::ob_destroy_object(obj_id).unwrap();
        test_true!(!entry.is_valid());
        test_true!(!entry.is_open_and_valid());
        test_true!(entry.obj_type().is_none());
        test_true!(entry.native_id().is_none());
        test_true!(entry.drive().is_none());
        let mut e = entry;
        e.close();
        test_true!(!e.is_open());
    });

    test_case!("vfs_ownership_double_close_safe", {
        let entry = HandleEntry::file(0, 300);
        let obj_id = entry.object_id;
        test_true!(crate::object::ob_lookup(obj_id).is_some());
        let mut e1 = entry;
        e1.close();
        test_true!(!e1.is_open());
        e1.close();
        test_true!(!e1.is_open());
        let entry2 = HandleEntry::file(0, 400);
        let obj_id2 = entry2.object_id;
        let mut e2 = entry2;
        crate::object::ob_destroy_object(obj_id2).unwrap();
        test_true!(e2.is_open());
        test_true!(!e2.is_valid());
        e2.close();
        test_true!(!e2.is_open());
    });

    test_case!("handle_duplicate_keeps_object_alive", {
        let entry = HandleEntry::file(0, 500);
        let obj_id = entry.object_id;
        let dup = entry.duplicate().expect("duplicate file handle");

        let mut first = entry;
        first.close();
        test_true!(crate::object::ob_lookup(obj_id).is_some());
        test_true!(dup.is_valid());

        let mut second = dup;
        second.close();
        test_true!(crate::object::ob_lookup(obj_id).is_none());
    });

    test_case!("vfs_ownership_stdio_always_valid", {
        let sin = HandleEntry::stdin();
        let sout = HandleEntry::stdout();
        let serr = HandleEntry::stderr();
        test_true!(sin.is_valid());
        test_true!(sout.is_valid());
        test_true!(serr.is_valid());
        test_true!(!sin.has_ob_object());
        test_true!(!sout.has_ob_object());
        test_true!(!serr.has_ob_object());
    });

    test_case!("vfs_ownership_closed_not_valid", {
        let entry = HandleEntry::closed();
        test_true!(!entry.is_open());
        test_true!(entry.is_valid());
    });
}