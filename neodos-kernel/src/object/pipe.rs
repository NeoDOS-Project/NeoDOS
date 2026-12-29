//! Pipe IPC system.
//!
//! FROZEN ABI (v0.43). See protocol invariants below.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, Ordering};
use crate::hal::x64::irql::IfMutex;
use crate::object::{self, ObError, ObOperations, ObId, ObType};
use crate::slot_table::SlotTable;

pub const PIPE_BUF_SIZE: usize = 4096;
pub const MAX_PIPES: usize = 16;

/// Distinguish a full pipe (backpressure: wait for writable, `EAGAIN`) from a
/// pipe whose read side is closed (`EPIPE`). Returning one generic error made
/// userspace unable to tell the two apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeWriteError {
    /// The read end is closed; no future reader can consume data.
    Closed,
    /// The buffer is full; retry after a reader frees space (or closes).
    Full,
}

/// Deferred pipe wake collected by process teardown while the scheduler lock
/// is already held. The scheduler performs the actual wake without re-locking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipeWake {
    pub pipe_id: u16,
    /// `true` wakes writers blocked on `PipeWrite` (reader closed);
    /// `false` wakes readers blocked on `PipeRead` (last writer closed).
    pub writers: bool,
}

// ── Pipe buffer (heap-allocated, v0.41) ──

struct PipeInner {
    buf: Box<[u8; PIPE_BUF_SIZE]>,
    head: usize,
    tail: usize,
    len: usize,
    write_closed: bool,
    read_closed: bool,
    in_use: bool,
    read_refs: u32,
    write_refs: u32,
}

impl PipeInner {
    fn new_unused() -> Self {
        PipeInner {
            buf: Box::new([0u8; PIPE_BUF_SIZE]),
            head: 0,
            tail: 0,
            len: 0,
            write_closed: false,
            read_closed: false,
            in_use: false,
            read_refs: 0,
            write_refs: 0,
        }
    }

    fn reset(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.len = 0;
        self.write_closed = false;
        self.read_closed = false;
        self.read_refs = 0;
        self.write_refs = 0;
    }

    fn used(&self) -> usize {
        self.len
    }

    fn free(&self) -> usize {
        PIPE_BUF_SIZE - self.len
    }

    fn read_into(&mut self, buf: &mut [u8]) -> usize {
        let to_read = core::cmp::min(self.len, buf.len());
        for (i, b) in buf.iter_mut().enumerate().take(to_read) {
            *b = self.buf[(self.head + i) % PIPE_BUF_SIZE];
        }
        self.head = (self.head + to_read) % PIPE_BUF_SIZE;
        self.len -= to_read;
        to_read
    }

    fn write_from(&mut self, buf: &[u8]) -> usize {
        let to_write = core::cmp::min(self.free(), buf.len());
        for (i, &b) in buf.iter().enumerate().take(to_write) {
            self.buf[(self.tail + i) % PIPE_BUF_SIZE] = b;
        }
        self.tail = (self.tail + to_write) % PIPE_BUF_SIZE;
        self.len += to_write;
        to_write
    }
}

// ── Pipe Manager ──

struct PipeEntry {
    inner: IfMutex<PipeInner>,
    kobj_id: Option<ObId>,
    /// ObId of the path-created pipe object (the one handed to userspace).
    /// `on_destroy` only releases the slot when it still belongs to that exact
    /// object, preventing a late destroy callback from resetting a reused slot.
    owner_ob_id: Option<ObId>,
    /// Public, never-reused id exposed through Ob.native_id and wait magics.
    public_id: u16,
}

static NEXT_PUBLIC_PIPE_ID: AtomicU32 = AtomicU32::new(1);

fn next_public_pipe_id() -> Option<u16> {
    NEXT_PUBLIC_PIPE_ID
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            if v == 0 || v >= 0xFFFF { None } else { Some(v + 1) }
        })
        .ok()
        .map(|v| v as u16)
}

pub struct PipeManager {
    pipes: IfMutex<SlotTable<PipeEntry, MAX_PIPES>>,
}

impl PipeManager {
    pub const fn new() -> Self {
        PipeManager {
            pipes: IfMutex::new(SlotTable::new()),
        }
    }

    fn set_kobj_id(&self, idx: usize, id: Option<ObId>) {
        if let Some(entry) = self.pipes.lock().get_mut(idx) {
            entry.kobj_id = id;
        }
    }

    /// Bind the path-created pipe object to its pipe slot. Must be called
    /// before the object can be closed (otherwise its destroy callback cannot
    /// know whether the slot still belongs to it).
    pub fn bind_object(&self, pipe_id: u16, ob_id: ObId) {
        let mut pipes = self.pipes.lock();
        let idx = Self::slot_for_public_id(&pipes, pipe_id);
        if let Some(i) = idx {
            if let Some(entry) = pipes.get_mut(i) {
                entry.owner_ob_id = Some(ob_id);
            }
        }
    }

    fn slot_for_public_id(pipes: &SlotTable<PipeEntry, MAX_PIPES>, public_id: u16) -> Option<usize> {
        if public_id == 0 { return None; }
        pipes.iter().find_map(|(i, e)| if e.public_id == public_id { Some(i) } else { None })
    }

    fn with_pipe<R>(&self, public_id: u16, f: impl FnOnce(&mut PipeInner) -> R) -> Option<R> {
        let pipes = self.pipes.lock();
        let idx = Self::slot_for_public_id(&pipes, public_id)?;
        let entry = pipes.get(idx)?;
        let mut inner = entry.inner.lock();
        Some(f(&mut inner))
    }

    /// Like `with_pipe`, but returns `None` once the slot was detached
    /// (`in_use == false`). Closed-state peeks intentionally still observe the
    /// retained flags until slot reuse, while real I/O and refcount changes
    /// must never touch a detached pipe.
    fn with_active_pipe<R>(&self, public_id: u16, f: impl FnOnce(&mut PipeInner) -> R) -> Option<R> {
        let pipes = self.pipes.lock();
        let idx = Self::slot_for_public_id(&pipes, public_id)?;
        let entry = pipes.get(idx)?;
        let mut inner = entry.inner.lock();
        if !inner.in_use {
            return None;
        }
        Some(f(&mut inner))
    }

    /// If a waiter on this pipe wait reason must be aborted, return the staged
    /// result. `write_wait = false` is a blocked reader, `true` a blocked
    /// writer. Used by the scheduler's deferred-wake overflow reconciliation.
    pub fn wait_abort_result(&self, public_id: u16, write_wait: bool) -> Option<u64> {
        let pipes = self.pipes.lock();
        let Some(idx) = Self::slot_for_public_id(&pipes, public_id) else {
            return Some(crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);
        };
        let Some(entry) = pipes.get(idx) else {
            return Some(crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);
        };
        let inner = entry.inner.lock();
        if !inner.in_use {
            return Some(crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);
        }
        if !write_wait && inner.read_closed {
            return Some(crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE);
        }
        if write_wait && inner.write_closed {
            return Some(crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE);
        }
        None
    }

    pub fn alloc(&self) -> Result<u16, ObError> {
        let (index, public_id) = {
            let mut pipes = self.pipes.lock();
            // Locate a reusable detached slot before touching the monotonic
            // public-id allocator. Exhaustion must not consume an id.
            let mut reusable = None;
            for (i, entry) in pipes.iter() {
                let pipe = entry.inner.lock();
                if !pipe.in_use {
                    reusable = Some(i);
                    break;
                }
            }
            if reusable.is_none() && pipes.used() >= MAX_PIPES {
                return Err(ObError::TableFull);
            }
            let public_id = next_public_pipe_id().ok_or(ObError::TableFull)?;
            let index = match reusable {
                Some(i) => {
                    if let Some(entry) = pipes.get_mut(i) {
                        entry.owner_ob_id = None;
                        entry.public_id = public_id;
                        entry.inner.lock().in_use = true;
                        entry.inner.lock().reset();
                    }
                    i
                }
                None => {
                    let mut inner = PipeInner::new_unused();
                    inner.in_use = true;
                    match pipes.alloc(PipeEntry {
                        inner: IfMutex::new(inner),
                        kobj_id: None,
                        owner_ob_id: None,
                        public_id,
                    }) {
                        Ok(i) => i,
                        Err(_) => return Err(ObError::TableFull),
                    }
                }
            };
            (index, public_id)
        };

        let name = alloc::format!("pipe/{}", public_id);
        if let Ok(kid) = object::ob_create_object(ObType::Pipe, &name, public_id as u64, 0, None) {
            self.set_kobj_id(index, Some(kid));
        }
        Ok(public_id)
    }

    /// Reserve one read endpoint reference. Returns false if the pipe is gone
    /// or the reference count would overflow (never silently saturates).
    pub fn inc_read_ref(&self, pipe_id: u16) -> bool {
        let mut ok = false;
        let _ = self.with_active_pipe(pipe_id, |pipe| {
            if !pipe.read_closed {
                if let Some(next) = pipe.read_refs.checked_add(1) {
                    pipe.read_refs = next;
                    ok = true;
                }
            }
        });
        ok
    }

    /// Reserve one write endpoint reference. Returns false on overflow.
    pub fn inc_write_ref(&self, pipe_id: u16) -> bool {
        let mut ok = false;
        let _ = self.with_active_pipe(pipe_id, |pipe| {
            if !pipe.write_closed {
                if let Some(next) = pipe.write_refs.checked_add(1) {
                    pipe.write_refs = next;
                    ok = true;
                }
            }
        });
        ok
    }

    /// Undo a reference increment that never produced a published handle.
    /// Quiet: does not mark the endpoint closed or wake waiters.
    pub(crate) fn rollback_read_ref(&self, pipe_id: u16) {
        let _ = self.with_active_pipe(pipe_id, |pipe| {
            pipe.read_refs = pipe.read_refs.saturating_sub(1);
        });
    }

    pub(crate) fn rollback_write_ref(&self, pipe_id: u16) {
        let _ = self.with_active_pipe(pipe_id, |pipe| {
            pipe.write_refs = pipe.write_refs.saturating_sub(1);
        });
    }

    fn maybe_free_pipe(&self, pipe_id: u16) {
        let kid = {
            let mut pipes = self.pipes.lock();
            let Some(idx) = Self::slot_for_public_id(&pipes, pipe_id) else { return; };
            let Some(entry) = pipes.get_mut(idx) else { return; };
            let mut pipe = entry.inner.lock();
            if pipe.read_refs == 0 && pipe.write_refs == 0 {
                // Keep the public id/flags until the physical slot is reused
                // by a new allocation: a stale non-handle probe still observes
                // the final closed state, while the next alloc rewrites the
                // public id so old ids can never alias it.
                pipe.in_use = false;
                entry.owner_ob_id = None;
                entry.kobj_id.take()
            } else {
                return;
            }
        };
        Self::abort_destroyed_waits(pipe_id);
        if let Some(kobj_id) = kid {
            object::ob_destroy_object(kobj_id).ok();
        }
    }

    /// Drop one read-end reference without waking writers. Returns true when
    /// the final reader closed the pipe. Callers that already hold the
    /// scheduler lock (process teardown) use this and wake writers via
    /// `Scheduler::wake_blocked_on_magic` (deferred wake).
    pub fn dec_read_ref_deferred(&self, pipe_id: u16) -> bool {
        let closed = self
            .with_active_pipe(pipe_id, |pipe| {
                let was_closed = pipe.read_closed;
                if pipe.read_refs > 0 {
                    pipe.read_refs -= 1;
                }
                if pipe.read_refs == 0 {
                    pipe.read_closed = true;
                }
                !was_closed && pipe.read_closed
            })
            .unwrap_or(false);
        self.maybe_free_pipe(pipe_id);
        if closed {
            // Readers parked on this pipe have no live read handle anymore;
            // release them with an error instead of leaving them blocked.
            let magic = crate::kwait::WaitReason::PipeRead { pipe_id }.encode_magic();
            crate::scheduler::abort_or_defer_wait(
                magic, crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE);
        }
        closed
    }

    /// Drop one read-end reference. The final reader closes the read side and
    /// wakes writers blocked on a full pipe so they observe `EPIPE`.
    pub fn dec_read_ref(&self, pipe_id: u16) {
        if self.dec_read_ref_deferred(pipe_id) {
            wake_pipe_writers(pipe_id);
        }
    }

    /// Drop one write-end reference without waking readers. Returns true when
    /// the final writer closed the pipe. Callers that may already hold the
    /// scheduler lock (for example process teardown) use this and perform the
    /// wake through Scheduler::wake_blocked_on_magic while still under the
    /// lock, avoiding a re-entrant scheduler lock (#1138 pipeline deadlock).
    pub fn dec_write_ref_deferred(&self, pipe_id: u16) -> bool {
        let closed = self
            .with_active_pipe(pipe_id, |pipe| {
                let was_closed = pipe.write_closed;
                if pipe.write_refs > 0 {
                    pipe.write_refs -= 1;
                }
                if pipe.write_refs == 0 {
                    pipe.write_closed = true;
                }
                !was_closed && pipe.write_closed
            })
            .unwrap_or(false);
        self.maybe_free_pipe(pipe_id);
        if closed {
            // A blocked writer whose write side disappeared must be aborted
            // with an error, not left parked forever on a full pipe.
            if let Some(result) = self.wait_abort_result(pipe_id, true) {
                let magic = crate::kwait::WaitReason::PipeWrite { pipe_id }.encode_magic();
                crate::scheduler::abort_or_defer_wait(magic, result);
            }
        }
        closed
    }

    /// Drop one write-end reference.  The last writer raises write_closed and
    /// wakes every blocked reader so they observe EOF (#948).
    pub fn dec_write_ref(&self, pipe_id: u16) {
        if self.dec_write_ref_deferred(pipe_id) {
            wake_pipe_readers(pipe_id);
        }
    }

    pub fn read(&self, pipe_id: u16, buf: &mut [u8]) -> Result<usize, ()> {
        if buf.is_empty() {
            return Ok(0);
        }
        let result = self
            .with_active_pipe(pipe_id, |pipe| {
                if pipe.used() > 0 {
                    Ok(pipe.read_into(buf))
                } else if pipe.write_closed {
                    Ok(0)
                } else {
                    Err(())
                }
            })
            .unwrap_or(Err(()));
        if matches!(result, Ok(n) if n > 0) {
            // Reading freed ring space: wake blocked writers. Also keep the
            // pre-existing reader wake (more data may remain available).
            wake_pipe_writers(pipe_id);
            wake_pipe_readers(pipe_id);
        }
        result
    }

    pub fn write(&self, pipe_id: u16, buf: &[u8]) -> Result<usize, PipeWriteError> {
        let result = self
            .with_active_pipe(pipe_id, |pipe| {
                if pipe.read_closed {
                    Err(PipeWriteError::Closed)
                } else if buf.is_empty() {
                    Ok(0)
                } else if pipe.free() == 0 {
                    Err(PipeWriteError::Full)
                } else {
                    Ok(pipe.write_from(buf))
                }
            })
            .unwrap_or(Err(PipeWriteError::Closed));
        if matches!(result, Ok(n) if n > 0) {
            wake_pipe_readers(pipe_id);
        }
        result
    }
}

// ── Poll helpers (added v0.43 for sys_poll) ──

/// Peek whether a pipe has data available for reading or is at EOF.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_read_ready(pipe_id: u16) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id, |pipe| pipe.used() > 0 || pipe.write_closed)
}

/// Peek whether a writer can make progress: either space is available or the
/// read side is closed (so the next write reports EPIPE). Used by the
/// check-after-block protocol to close lost-wakeup races.
pub fn pipe_peek_write_ready(pipe_id: u16) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id, |pipe| pipe.read_closed || pipe.free() > 0)
}

/// Peek whether a pipe write end is currently writable (space free and reader
/// still open). Used by poll(POLLOUT).
pub fn pipe_peek_writable(pipe_id: u16) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id, |pipe| !pipe.read_closed && pipe.free() > 0)
}

/// Peek whether a pipe's write end is still open.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_write_closed(pipe_id: u16) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id, |pipe| pipe.write_closed)
}

/// Peek whether a pipe's read end is still open.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_read_closed(pipe_id: u16) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id, |pipe| pipe.read_closed)
}

/// Current reference counts `(read_refs, write_refs)` for diagnostics.
pub fn pipe_refcounts(pipe_id: u16) -> Option<(u32, u32)> {
    PIPE_MANAGER.with_pipe(pipe_id, |pipe| (pipe.read_refs, pipe.write_refs))
}

// ── Blocking support (via KWait, OB-031) ──

fn wake_pipe_readers(pipe_id: u16) {
    crate::kwait::kwait_wake(&crate::kwait::WaitReason::PipeRead { pipe_id });
}

fn wake_pipe_writers(pipe_id: u16) {
    crate::kwait::kwait_wake(&crate::kwait::WaitReason::PipeWrite { pipe_id });
}

pub fn block_current_for_pipe(pipe_id: u16) {
    let reason = crate::kwait::WaitReason::PipeRead { pipe_id };
    crate::kwait::kwait_block(reason);
    // Close the check->block race (#948): after publishing Blocked, re-check
    // readability (data or EOF).  A writer/close that ran between the caller's
    // failed read and kwait_block would otherwise have sent its wake before we
    // were Blocked; self-wake here makes the retry happen.
    if let Some(result) = PIPE_MANAGER.wait_abort_result(pipe_id, false) {
        // The pipe was destroyed or its read side closed after the initial
        // read failed and before we published Blocked: no future waker exists,
        // so abort our own wait with the staged error result. Check this
        // before readiness because a destroyed pipe retains its final flags.
        crate::scheduler::abort_or_defer_wait(reason.encode_magic(), result);
    } else if matches!(pipe_peek_read_ready(pipe_id), Some(true)) {
        crate::kwait::kwait_wake(&reason);
    }
}

/// Block a writer whose pipe was full. Re-checks writability (space or reader
/// close) after publishing `Blocked` so a concurrent read/close cannot lose
/// its wakeup.
pub fn block_current_for_pipe_write(pipe_id: u16) {
    let reason = crate::kwait::WaitReason::PipeWrite { pipe_id };
    crate::kwait::kwait_block(reason);
    if let Some(result) = PIPE_MANAGER.wait_abort_result(pipe_id, true) {
        crate::scheduler::abort_or_defer_wait(reason.encode_magic(), result);
    } else if matches!(pipe_peek_write_ready(pipe_id), Some(true)) {
        crate::kwait::kwait_wake(&reason);
    }
}

// ── ObOperations integration (OB-016) ──

pub struct PipeObOps;

impl ObOperations for PipeObOps {
    fn on_destroy(&self, id: ObId, native_id: u64) {
        let pipe_id = native_id as u16;
        PIPE_MANAGER.on_main_object_destroy(pipe_id, id);
    }
}

pub static PIPE_OPS: PipeObOps = PipeObOps;

impl PipeManager {
    /// Reset and release a pipe slot only when `expected_owner` is `None` or
    /// still matches the pipe's bound object. A late destroy callback from a
    /// previously freed object can then never reset a reused slot.
    fn reset_slot(&self, public_id: u16, expected_owner: Option<ObId>) -> bool {
        if public_id == 0 { return false; }
        let kobj = {
            let mut pipes = self.pipes.lock();
            let Some(idx) = Self::slot_for_public_id(&pipes, public_id) else { return false; };
            let Some(entry) = pipes.get_mut(idx) else { return false; };
            if let Some(owner) = expected_owner {
                if entry.owner_ob_id != Some(owner) {
                    return false;
                }
            }
            entry.owner_ob_id = None;
            entry.public_id = 0;
            {
                let mut pipe = entry.inner.lock();
                pipe.in_use = false;
                pipe.reset();
            }
            entry.kobj_id.take()
        };
        if let Some(kid) = kobj {
            let _ = object::ob_destroy_object(kid);
        }
        true
    }

    fn abort_destroyed_waits(pipe_id: u16) {
        let result = crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND;
        let read_magic = crate::kwait::WaitReason::PipeRead { pipe_id }.encode_magic();
        let write_magic = crate::kwait::WaitReason::PipeWrite { pipe_id }.encode_magic();
        crate::scheduler::abort_or_defer_wait(read_magic, result);
        crate::scheduler::abort_or_defer_wait(write_magic, result);
    }

    pub fn on_main_object_destroy(&self, pipe_id: u16, ob_id: ObId) {
        if self.reset_slot(pipe_id, Some(ob_id)) {
            Self::abort_destroyed_waits(pipe_id);
        }
    }

    pub fn free_pipe(&self, pipe_id: u16) {
        if self.reset_slot(pipe_id, None) {
            Self::abort_destroyed_waits(pipe_id);
        }
    }
}

lazy_static::lazy_static! {
    pub static ref PIPE_MANAGER: PipeManager = PipeManager::new();
}

// ── Tests ──────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_ne;
    use crate::test_true;

    test_case!("pipe_alloc_free", {
        let pid = PIPE_MANAGER.alloc().expect("pipe alloc failed");
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_write_read", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        let data = b"Hello, Pipe!";
        let n = PIPE_MANAGER.write(pid, data).unwrap();
        test_eq!(n, data.len());
        let mut buf = [0u8; 64];
        let n = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n, data.len());
        test_eq!(&buf[..n], data);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_multiple_writes", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.write(pid, b"abc").unwrap();
        PIPE_MANAGER.write(pid, b"def").unwrap();
        PIPE_MANAGER.write(pid, b"ghi").unwrap();
        let mut buf = [0u8; 16];
        let n = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n, 9);
        test_eq!(&buf[..n], b"abcdefghi");
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_eof", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.write(pid, b"data").unwrap();
        PIPE_MANAGER.dec_write_ref(pid);
        let mut buf = [0u8; 16];
        let n = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n, 4);
        let n2 = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n2, 0);
        PIPE_MANAGER.dec_read_ref(pid);
    });

    test_case!("pipe_buffer_capacity", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        let buf = [0xABu8; 256];
        let mut total = 0usize;
        while let Ok(n) = PIPE_MANAGER.write(pid, &buf) {
            total += n;
        }
        test_eq!(total, PIPE_BUF_SIZE);
        let mut out = [0u8; 256];
        let mut read_total = 0usize;
        while let Ok(n) = PIPE_MANAGER.read(pid, &mut out) {
            if n == 0 { break; }
            read_total += n;
        }
        test_eq!(read_total, total);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_write_after_read_close", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.dec_read_ref(pid);
        let result = PIPE_MANAGER.write(pid, b"test");
        test_eq!(result, Err(PipeWriteError::Closed));
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_refcount_over_255_roundtrip_and_overflow", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        test_true!(PIPE_MANAGER.inc_read_ref(pid));
        test_true!(PIPE_MANAGER.inc_write_ref(pid));
        for _ in 0..300 {
            test_true!(PIPE_MANAGER.inc_write_ref(pid));
        }
        test_eq!(pipe_refcounts(pid), Some((1, 301)));
        for _ in 0..300 {
            PIPE_MANAGER.dec_write_ref(pid);
        }
        test_eq!(pipe_refcounts(pid), Some((1, 1)));
        test_eq!(pipe_peek_write_closed(pid), Some(false));
        PIPE_MANAGER.write(pid, b"x").unwrap();
        PIPE_MANAGER.dec_write_ref(pid);
        test_eq!(pipe_peek_write_closed(pid), Some(true));
        // Explicit overflow rejection without wrapping/saturating.
        let _ = PIPE_MANAGER.with_active_pipe(pid, |pipe| {
            pipe.read_refs = u32::MAX;
        });
        test_eq!(PIPE_MANAGER.inc_read_ref(pid), false);
        test_eq!(pipe_refcounts(pid), Some((u32::MAX, 0)));
        let _ = PIPE_MANAGER.with_active_pipe(pid, |pipe| {
            pipe.read_refs = 1;
        });
        PIPE_MANAGER.dec_read_ref(pid);
        test_eq!(pipe_peek_read_closed(pid), Some(true));
    });

    test_case!("pipe_handle_endpoint_refs_ignore_generic_obopen", {
        use crate::handle::HandleEntry;
        let pid = PIPE_MANAGER.alloc().unwrap();
        let ob = crate::object::ob_create_object(
            crate::object::ObType::Pipe, "PIPE_HANDLE_TEST", pid as u64, 0,
            Some(&crate::object::pipe::PIPE_OPS),
        ).unwrap();
        PIPE_MANAGER.bind_object(pid, ob);
        test_true!(PIPE_MANAGER.inc_read_ref(pid));
        test_true!(PIPE_MANAGER.inc_write_ref(pid));
        assert!(crate::object::ob_reference(ob).is_ok()); // read handle ref
        assert!(crate::object::ob_reference(ob).is_ok()); // write handle ref
        assert!(crate::object::ob_reference(ob).is_ok()); // generic ObOpen ref
        let read = HandleEntry { object_id: ob, offset: 0, access: 1, pipe_end: 1 };
        let write = HandleEntry { object_id: ob, offset: 1, access: 2, pipe_end: 2 };
        test_true!(read.is_pipe_read());
        test_true!(write.is_pipe_write());
        let mut generic = HandleEntry::ob_object(ob, u32::MAX);
        test_eq!(generic.is_pipe_read(), false);
        test_eq!(generic.is_pipe_write(), false);
        generic.close();
        test_eq!(pipe_refcounts(pid), Some((1, 1)));
        let mut dup = read.duplicate().expect("duplicate read endpoint");
        test_eq!(pipe_refcounts(pid), Some((2, 1)));
        dup.close();
        test_eq!(pipe_refcounts(pid), Some((1, 1)));
        let mut r = read;
        let mut w = write;
        r.close();
        test_eq!(pipe_refcounts(pid), Some((0, 1)));
        test_eq!(PIPE_MANAGER.inc_read_ref(pid), false);
        w.close();
        test_eq!(pipe_refcounts(pid), Some((0, 0)));
        let _ = crate::object::ob_close_object(ob); // creation ref
    });

    test_case!("pipe_failed_alloc_does_not_consume_ids", {
        let mut pipes = alloc::vec::Vec::new();
        while let Ok(pid) = PIPE_MANAGER.alloc() {
            pipes.push(pid);
        }
        test_eq!(pipes.len(), MAX_PIPES);
        let next_before = NEXT_PUBLIC_PIPE_ID.load(Ordering::Acquire);
        for _ in 0..16 {
            test_eq!(PIPE_MANAGER.alloc(), Err(ObError::TableFull));
        }
        test_eq!(NEXT_PUBLIC_PIPE_ID.load(Ordering::Acquire), next_before);
        // Free one slot and verify the next successful pipe gets the exact
        // next monotonic id (failed allocations did not burn identifiers).
        let freed = pipes.pop().unwrap();
        PIPE_MANAGER.free_pipe(freed);
        let new_pid = PIPE_MANAGER.alloc().unwrap();
        test_eq!(new_pid as u32, next_before);
        pipes.push(new_pid);
        for pid in pipes {
            PIPE_MANAGER.free_pipe(pid);
        }
    });

    test_case!("pipe_alloc_max", {
        let mut pipes = alloc::vec::Vec::new();
        while let Ok(pid) = PIPE_MANAGER.alloc() {
            pipes.push(pid);
        }
        test_true!(pipes.len() <= 16);
        test_true!(!pipes.is_empty());
        test_eq!(PIPE_MANAGER.alloc(), Err(ObError::TableFull));
        for pid in pipes {
            PIPE_MANAGER.inc_read_ref(pid);
            PIPE_MANAGER.inc_write_ref(pid);
            PIPE_MANAGER.dec_read_ref(pid);
            PIPE_MANAGER.dec_write_ref(pid);
        }
    });

    test_case!("pipe_block_current_wake_kwait", {
        use crate::scheduler::ThreadState;
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        crate::object::pipe::block_current_for_pipe(pid);
        let expected_magic = crate::kwait::WaitReason::PipeRead { pipe_id: pid as u16 }.encode_magic();
        let state = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            lock.kthreads[0].as_ref().unwrap().state
        });
        test_eq!(state, ThreadState::Blocked { waiting_for: expected_magic });
        crate::kwait::kwait_wake(&crate::kwait::WaitReason::PipeRead { pipe_id: pid as u16 });
        let state2 = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            lock.kthreads[0].as_ref().unwrap().state
        });
        test_eq!(state2, ThreadState::Ready);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_refcount_close_semantics", {
        // #948: closing a duplicated end must not close the pipe until the
        // last reference is dropped.
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
        test_eq!(pipe_peek_write_closed(pid), Some(false));
        PIPE_MANAGER.write(pid, b"still-open").unwrap();
        let mut buf = [0u8; 32];
        test_eq!(PIPE_MANAGER.read(pid, &mut buf).unwrap(), b"still-open".len());
        PIPE_MANAGER.dec_write_ref(pid);
        test_eq!(pipe_peek_write_closed(pid), Some(true));
        test_eq!(PIPE_MANAGER.read(pid, &mut buf).unwrap(), 0);
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.dec_read_ref(pid);
        test_eq!(pipe_peek_read_closed(pid), Some(false));
        PIPE_MANAGER.dec_read_ref(pid);
        test_eq!(pipe_peek_read_closed(pid), Some(true));
    });

    test_case!("pipe_block_rechecks_readiness_after_block", {
        // #948: a write/close racing with block publication must not lose the
        // wakeup: block_current_for_pipe rechecks and makes the thread Ready.
        use crate::scheduler::ThreadState;
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        // Data is already available before the block call: the post-block
        // recheck must wake the thread immediately.
        PIPE_MANAGER.write(pid, b"x").unwrap();
        crate::object::pipe::block_current_for_pipe(pid);
        let state = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            lock.kthreads[0].as_ref().unwrap().state
        });
        test_eq!(state, ThreadState::Ready);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_two_commands", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        let data = b"pipeline two commands";
        PIPE_MANAGER.write(pid, data).unwrap();
        PIPE_MANAGER.dec_write_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
        PIPE_MANAGER.inc_read_ref(pid);
        let mut buf = [0u8; 64];
        let n = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n, data.len());
        test_eq!(&buf[..n], data);
        let n2 = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n2, 0);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_read_ref(pid);
    });

    test_case!("pipe_chain_three", {
        let p1 = PIPE_MANAGER.alloc().unwrap();
        let p2 = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(p1); PIPE_MANAGER.inc_write_ref(p1);
        PIPE_MANAGER.inc_read_ref(p2); PIPE_MANAGER.inc_write_ref(p2);
        PIPE_MANAGER.inc_write_ref(p1);
        PIPE_MANAGER.write(p1, b"data1").unwrap();
        PIPE_MANAGER.dec_write_ref(p1);
        PIPE_MANAGER.dec_write_ref(p1);
        PIPE_MANAGER.inc_read_ref(p1);
        PIPE_MANAGER.inc_write_ref(p2);
        let mut tmp = [0u8; 16];
        let n = PIPE_MANAGER.read(p1, &mut tmp).unwrap();
        test_eq!(n, 5);
        test_eq!(&tmp[..n], b"data1");
        test_eq!(PIPE_MANAGER.read(p1, &mut tmp).unwrap(), 0);
        PIPE_MANAGER.write(p2, b"data2").unwrap();
        PIPE_MANAGER.dec_read_ref(p1);
        PIPE_MANAGER.dec_write_ref(p2);
        PIPE_MANAGER.dec_read_ref(p1);
        PIPE_MANAGER.dec_write_ref(p2);
        PIPE_MANAGER.inc_read_ref(p2);
        let mut out = [0u8; 16];
        let n2 = PIPE_MANAGER.read(p2, &mut out).unwrap();
        test_eq!(n2, 5);
        test_eq!(&out[..n2], b"data2");
        test_eq!(PIPE_MANAGER.read(p2, &mut out).unwrap(), 0);
        PIPE_MANAGER.dec_read_ref(p2);
        PIPE_MANAGER.dec_read_ref(p2);
    });

    test_case!("pipe_blocking_read", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        let mut buf = [0u8; 16];
        test_true!(PIPE_MANAGER.read(pid, &mut buf).is_err());
        PIPE_MANAGER.write(pid, b"now data").unwrap();
        let n = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n, 8);
        test_eq!(&buf[..n], b"now data");
        test_true!(PIPE_MANAGER.read(pid, &mut buf).is_err());
        PIPE_MANAGER.dec_write_ref(pid);
        let n2 = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n2, 0);
        PIPE_MANAGER.dec_read_ref(pid);
    });

    test_case!("pipe_ob_create_destroy", {
        let pid = PIPE_MANAGER.alloc().expect("pipe alloc");
        let name = alloc::format!("OBPIPE{}", pid);
        let ob_id = crate::object::ob_create_object(
            crate::object::ObType::Pipe, &name, pid as u64, 0, Some(&crate::object::pipe::PIPE_OPS),
        ).expect("ob create");
        PIPE_MANAGER.bind_object(pid, ob_id);
        test_true!(ob_id > 0);
        let obj = crate::object::ob_lookup(ob_id).expect("ob lookup");
        test_eq!(obj.obj_type, crate::object::ObType::Pipe);
        test_eq!(obj.native_id, pid as u64);
        crate::object::ob_close_object(ob_id).unwrap();
        test_true!(crate::object::ob_lookup(ob_id).is_none());
        let pid2 = PIPE_MANAGER.alloc().expect("alloc after ob free");
        test_ne!(pid, pid2);
        PIPE_MANAGER.dec_read_ref(pid2);
        PIPE_MANAGER.dec_write_ref(pid2);
    });

    test_case!("ob_destroy_object_callback_runs_without_lock", {
        // #662: `ob_destroy_object` must run `on_destroy` WITHOUT holding
        // OB_TABLE. `PIPE_OPS::on_destroy` -> `PIPE_MANAGER.free_pipe` ->
        // `ob_destroy_object(kobj)` re-enters the Object Manager; under the
        // non-reentrant table mutex that self-deadlocks. This must complete,
        // remove the object, and release the pipe slot.
        let pid = PIPE_MANAGER.alloc().expect("pipe alloc");
        let name = alloc::format!("OBDPIPE{}", pid);
        let ob_id = crate::object::ob_create_object(
            crate::object::ObType::Pipe, &name, pid as u64, 0,
            Some(&crate::object::pipe::PIPE_OPS),
        ).expect("ob create");
        PIPE_MANAGER.bind_object(pid, ob_id);
        test_true!(ob_id > 0);
        crate::object::ob_destroy_object(ob_id).expect("destroy pipe object");
        test_true!(crate::object::ob_lookup(ob_id).is_none());
        let pid2 = PIPE_MANAGER.alloc().expect("alloc after destroy");
        test_ne!(pid, pid2);
        PIPE_MANAGER.dec_read_ref(pid2);
        PIPE_MANAGER.dec_write_ref(pid2);
    });

    test_case!("pipe_ob_read_write", {
        let pid = PIPE_MANAGER.alloc().expect("pipe alloc");
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        let data = b"OB-016 rw test";
        let n = PIPE_MANAGER.write(pid, data).unwrap();
        test_eq!(n, data.len());
        let mut buf = [0u8; 64];
        let n = PIPE_MANAGER.read(pid, &mut buf).unwrap();
        test_eq!(n, data.len());
        test_eq!(&buf[..n], data);
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_full_vs_closed_distinct", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        let chunk = [0x5Au8; 128];
        let mut written = 0usize;
        loop {
            match PIPE_MANAGER.write(pid, &chunk) {
                Ok(n) => written += n,
                Err(e) => {
                    test_eq!(e, PipeWriteError::Full);
                    break;
                }
            }
        }
        test_eq!(written, PIPE_BUF_SIZE);
        // Full is retryable: reading a little frees space for another write.
        let mut out = [0u8; 64];
        test_eq!(PIPE_MANAGER.read(pid, &mut out).unwrap(), 64);
        test_eq!(pipe_peek_writable(pid), Some(true));
        test_eq!(PIPE_MANAGER.write(pid, &chunk).unwrap(), 64);
        // Closing the last reader is disconnected, not backpressure.
        PIPE_MANAGER.dec_read_ref(pid);
        test_eq!(pipe_peek_read_closed(pid), Some(true));
        test_eq!(PIPE_MANAGER.write(pid, b"x"), Err(PipeWriteError::Closed));
        test_eq!(PIPE_MANAGER.write(pid, b""), Err(PipeWriteError::Closed));
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_write_ready_rechecks_after_block", {
        use crate::scheduler::ThreadState;
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        // Space is available before the block call: the post-block recheck
        // must immediately self-wake the writer (lost-wakeup guard).
        crate::object::pipe::block_current_for_pipe_write(pid);
        let expected_magic = crate::kwait::WaitReason::PipeWrite { pipe_id: pid as u16 }.encode_magic();
        let (state, waiting) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let lock = s.lock();
            let k = lock.kthreads[0].as_ref().unwrap();
            (k.state, k.waiting_for)
        });
        test_eq!(state, ThreadState::Ready);
        test_true!(waiting != Some(expected_magic));
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(k) = lock.find_kthread_mut(0) {
                crate::scheduler::Scheduler::remove_from_run_queue(k);
                k.state = ThreadState::Running;
                k.waiting_for = None;
            }
        });
        PIPE_MANAGER.dec_read_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
    });

    test_case!("pipe_eof_only_after_last_writer", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.write(pid, b"ab").unwrap();
        PIPE_MANAGER.dec_write_ref(pid);
        let mut buf = [0u8; 8];
        test_eq!(PIPE_MANAGER.read(pid, &mut buf).unwrap(), 2);
        // One writer still open: empty read is backpressure, not EOF.
        test_true!(PIPE_MANAGER.read(pid, &mut buf).is_err());
        test_eq!(pipe_peek_read_ready(pid), Some(false));
        PIPE_MANAGER.dec_write_ref(pid);
        test_eq!(pipe_peek_read_ready(pid), Some(true));
        test_eq!(PIPE_MANAGER.read(pid, &mut buf).unwrap(), 0);
        PIPE_MANAGER.dec_read_ref(pid);
    });

    test_case!("pipe_late_destroy_does_not_reset_reused_slot", {
        // A stale path object's destroy callback must not clobber a slot that
        // has already been reallocated and bound to a new object.
        let old = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(old);
        PIPE_MANAGER.inc_write_ref(old);
        let old_ob = crate::object::ob_create_object(
            crate::object::ObType::Pipe, "OLD_OWNER", old as u64, 0,
            Some(&crate::object::pipe::PIPE_OPS),
        ).unwrap();
        PIPE_MANAGER.bind_object(old, old_ob);
        PIPE_MANAGER.dec_read_ref(old);
        PIPE_MANAGER.dec_write_ref(old);
        let new = PIPE_MANAGER.alloc().unwrap();
        test_ne!(new, old);
        PIPE_MANAGER.inc_read_ref(new);
        PIPE_MANAGER.inc_write_ref(new);
        let new_ob = crate::object::ob_create_object(
            crate::object::ObType::Pipe, "NEW_OWNER", new as u64, 0,
            Some(&crate::object::pipe::PIPE_OPS),
        ).unwrap();
        PIPE_MANAGER.bind_object(new, new_ob);
        // Destroying the old object (owner mismatch) is a no-op for the slot.
        crate::object::ob_destroy_object(old_ob).unwrap();
        PIPE_MANAGER.write(new, b"live").unwrap();
        let mut buf = [0u8; 8];
        test_eq!(PIPE_MANAGER.read(new, &mut buf).unwrap(), 4);
        test_eq!(&buf[..4], b"live");
        PIPE_MANAGER.dec_read_ref(new);
        PIPE_MANAGER.dec_write_ref(new);
        crate::object::ob_destroy_object(new_ob).unwrap();
    });

    test_case!("pipe_public_ids_not_reused_and_destroy_aborts_waiter", {
        let a = PIPE_MANAGER.alloc().unwrap();
        let b = PIPE_MANAGER.alloc().unwrap();
        test_ne!(a, b);
        PIPE_MANAGER.dec_read_ref(a);
        PIPE_MANAGER.dec_write_ref(a);
        let c = PIPE_MANAGER.alloc().unwrap();
        test_ne!(c, a);
        test_ne!(c, b);
        PIPE_MANAGER.dec_read_ref(b);
        PIPE_MANAGER.dec_write_ref(b);
        PIPE_MANAGER.dec_read_ref(c);
        PIPE_MANAGER.dec_write_ref(c);

        let pid = PIPE_MANAGER.alloc().unwrap();
        let ob = crate::object::ob_create_object(
            crate::object::ObType::Pipe, "ABORT_PIPE", pid as u64, 0,
            Some(&crate::object::pipe::PIPE_OPS),
        ).unwrap();
        PIPE_MANAGER.bind_object(pid, ob);
        let orig = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(Ordering::Relaxed),
                k.wait_timeout_result.load(Ordering::Relaxed));
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = crate::scheduler::ThreadState::Running;
            k.waiting_for = None;
            (saved, saved_tid)
        });
        block_current_for_pipe(pid);
        crate::object::ob_destroy_object(ob).unwrap();
        let (state, timed, res) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (k.state, k.timed_out.load(Ordering::Relaxed),
             k.wait_timeout_result.load(Ordering::Relaxed))
        });
        test_eq!(state, crate::scheduler::ThreadState::Ready);
        test_true!(timed);
        test_eq!(res, crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = orig.0.0;
            k.waiting_for = orig.0.1;
            k.wait_generation = orig.0.2;
            k.timed_out.store(orig.0.3, Ordering::Relaxed);
            k.wait_timeout_result.store(orig.0.4, Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = orig.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });


    test_case!("pipe_write_close_reports_write_abort", {
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.inc_read_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.inc_write_ref(pid);
        PIPE_MANAGER.dec_write_ref(pid);
        test_eq!(PIPE_MANAGER.wait_abort_result(pid, true), None);
        PIPE_MANAGER.dec_write_ref(pid);
        test_eq!(
            PIPE_MANAGER.wait_abort_result(pid, true),
            Some(crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE)
        );
        PIPE_MANAGER.dec_read_ref(pid);
    });

    test_case!("pipe_destroy_before_block_self_aborts_waits", {
        use crate::scheduler::ThreadState;
        let saved = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (
                k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(Ordering::Relaxed),
                k.wait_timeout_result.load(Ordering::Relaxed),
            );
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = ThreadState::Running;
            k.waiting_for = None;
            (saved, saved_tid)
        });

        // Reader wait published after the pipe was already destroyed: the
        // post-block check sees no live pipe and self-aborts with NOT_FOUND.
        let pid = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.free_pipe(pid);
        block_current_for_pipe(pid);
        let (state, waiting, timed_out, result) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (
                k.state, k.waiting_for,
                k.timed_out.load(Ordering::Relaxed),
                k.wait_timeout_result.load(Ordering::Relaxed),
            )
        });
        test_eq!(state, ThreadState::Ready);
        test_eq!(waiting, None);
        test_true!(timed_out);
        test_eq!(result, crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);

        // Restore the test thread and repeat for a writer wait.
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            let orig = saved.0;
            k.state = orig.0;
            k.waiting_for = orig.1;
            k.wait_generation = orig.2;
            k.timed_out.store(orig.3, Ordering::Relaxed);
            k.wait_timeout_result.store(orig.4, Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved.1;
        });
        let pid2 = PIPE_MANAGER.alloc().unwrap();
        PIPE_MANAGER.free_pipe(pid2);
        block_current_for_pipe_write(pid2);
        let (state, waiting, timed_out, result) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            (
                k.state, k.waiting_for,
                k.timed_out.load(Ordering::Relaxed),
                k.wait_timeout_result.load(Ordering::Relaxed),
            )
        });
        test_eq!(state, ThreadState::Ready);
        test_eq!(waiting, None);
        test_true!(timed_out);
        test_eq!(result, crate::kwait::WAIT_ABORT_RESULT_NOT_FOUND);

        // Restore the original test-thread state.
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_mut().unwrap();
            let orig = saved.0;
            k.state = orig.0;
            k.waiting_for = orig.1;
            k.wait_generation = orig.2;
            k.timed_out.store(orig.3, Ordering::Relaxed);
            k.wait_timeout_result.store(orig.4, Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });

}
