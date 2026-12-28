//! Pipe IPC system.
//!
//! FROZEN ABI (v0.43). See protocol invariants below.

use alloc::boxed::Box;
use spin::Mutex;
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
    pub pipe_id: u8,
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
    read_refs: u8,
    write_refs: u8,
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
    inner: Mutex<PipeInner>,
    kobj_id: Option<ObId>,
    /// ObId of the path-created pipe object (the one handed to userspace).
    /// `on_destroy` only releases the slot when it still belongs to that exact
    /// object, preventing a late destroy callback from resetting a reused slot.
    owner_ob_id: Option<ObId>,
}

pub struct PipeManager {
    pipes: Mutex<SlotTable<PipeEntry, MAX_PIPES>>,
}

impl PipeManager {
    pub const fn new() -> Self {
        PipeManager {
            pipes: Mutex::new(SlotTable::new()),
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
    pub fn bind_object(&self, pipe_id: u8, ob_id: ObId) {
        if let Some(entry) = self.pipes.lock().get_mut(pipe_id as usize) {
            entry.owner_ob_id = Some(ob_id);
        }
    }

    fn with_pipe<R>(&self, idx: usize, f: impl FnOnce(&mut PipeInner) -> R) -> Option<R> {
        let pipes = self.pipes.lock();
        let entry = pipes.get(idx)?;
        let mut inner = entry.inner.lock();
        Some(f(&mut inner))
    }

    pub fn alloc(&self) -> Result<u8, ObError> {
        let index = {
            let mut pipes = self.pipes.lock();
            let mut reusable = None;
            for (i, entry) in pipes.iter() {
                let mut pipe = entry.inner.lock();
                if !pipe.in_use {
                    pipe.in_use = true;
                    pipe.reset();
                    reusable = Some(i);
                    break;
                }
            }
            match reusable {
                Some(i) => {
                    if let Some(entry) = pipes.get_mut(i) {
                        entry.owner_ob_id = None;
                    }
                    i
                }
                None => {
                    let mut inner = PipeInner::new_unused();
                    inner.in_use = true;
                    pipes
                        .alloc(PipeEntry {
                            inner: Mutex::new(inner),
                            kobj_id: None,
                            owner_ob_id: None,
                        })
                        .map_err(|_| ObError::TableFull)?
                }
            }
        };

        let name = alloc::format!("pipe/{}", index);
        if let Ok(kid) = object::ob_create_object(ObType::Pipe, &name, index as u64, 0, None) {
            self.set_kobj_id(index, Some(kid));
        }
        Ok(index as u8)
    }

    pub fn inc_read_ref(&self, pipe_id: u8) {
        self.with_pipe(pipe_id as usize, |pipe| {
            pipe.read_refs = pipe.read_refs.saturating_add(1);
        });
    }

    pub fn inc_write_ref(&self, pipe_id: u8) {
        self.with_pipe(pipe_id as usize, |pipe| {
            pipe.write_refs = pipe.write_refs.saturating_add(1);
        });
    }

    fn maybe_free_pipe(&self, pipe_id: u8) {
        let idx = pipe_id as usize;
        let kid = {
            let mut pipes = self.pipes.lock();
            let Some(entry) = pipes.get_mut(idx) else { return; };
            let mut pipe = entry.inner.lock();
            if pipe.read_refs == 0 && pipe.write_refs == 0 {
                pipe.in_use = false;
                entry.kobj_id.take()
            } else {
                return;
            }
        };
        if let Some(kobj_id) = kid {
            object::ob_destroy_object(kobj_id).ok();
        }
    }

    /// Drop one read-end reference without waking writers. Returns true when
    /// the final reader closed the pipe. Callers that already hold the
    /// scheduler lock (process teardown) use this and wake writers via
    /// `Scheduler::wake_blocked_on_magic` (deferred wake).
    pub fn dec_read_ref_deferred(&self, pipe_id: u8) -> bool {
        let closed = self
            .with_pipe(pipe_id as usize, |pipe| {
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
        closed
    }

    /// Drop one read-end reference. The final reader closes the read side and
    /// wakes writers blocked on a full pipe so they observe `EPIPE`.
    pub fn dec_read_ref(&self, pipe_id: u8) {
        if self.dec_read_ref_deferred(pipe_id) {
            wake_pipe_writers(pipe_id);
        }
    }

    /// Drop one write-end reference without waking readers. Returns true when
    /// the final writer closed the pipe. Callers that may already hold the
    /// scheduler lock (for example process teardown) use this and perform the
    /// wake through Scheduler::wake_blocked_on_magic while still under the
    /// lock, avoiding a re-entrant scheduler lock (#1138 pipeline deadlock).
    pub fn dec_write_ref_deferred(&self, pipe_id: u8) -> bool {
        let closed = self
            .with_pipe(pipe_id as usize, |pipe| {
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
        closed
    }

    /// Drop one write-end reference.  The last writer raises write_closed and
    /// wakes every blocked reader so they observe EOF (#948).
    pub fn dec_write_ref(&self, pipe_id: u8) {
        if self.dec_write_ref_deferred(pipe_id) {
            wake_pipe_readers(pipe_id);
        }
    }

    pub fn read(&self, pipe_id: u8, buf: &mut [u8]) -> Result<usize, ()> {
        if buf.is_empty() {
            return Ok(0);
        }
        let result = {
            let pipes = self.pipes.lock();
            let entry = pipes.get(pipe_id as usize).ok_or(())?;
            let mut pipe = entry.inner.lock();
            if pipe.used() > 0 {
                Ok(pipe.read_into(buf))
            } else if pipe.write_closed {
                Ok(0)
            } else {
                Err(())
            }
        };
        if matches!(result, Ok(n) if n > 0) {
            // Reading freed ring space: wake blocked writers. Also keep the
            // pre-existing reader wake (more data may remain available).
            wake_pipe_writers(pipe_id);
            wake_pipe_readers(pipe_id);
        }
        result
    }

    pub fn write(&self, pipe_id: u8, buf: &[u8]) -> Result<usize, PipeWriteError> {
        let result = {
            let pipes = self.pipes.lock();
            let entry = pipes.get(pipe_id as usize).ok_or(PipeWriteError::Closed)?;
            let mut pipe = entry.inner.lock();
            if pipe.read_closed {
                Err(PipeWriteError::Closed)
            } else if buf.is_empty() {
                Ok(0)
            } else if pipe.free() == 0 {
                Err(PipeWriteError::Full)
            } else {
                Ok(pipe.write_from(buf))
            }
        };
        if matches!(result, Ok(n) if n > 0) {
            wake_pipe_readers(pipe_id);
        }
        result
    }
}

// ── Poll helpers (added v0.43 for sys_poll) ──

/// Peek whether a pipe has data available for reading or is at EOF.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_read_ready(pipe_id: u8) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| pipe.used() > 0 || pipe.write_closed)
}

/// Peek whether a writer can make progress: either space is available or the
/// read side is closed (so the next write reports EPIPE). Used by the
/// check-after-block protocol to close lost-wakeup races.
pub fn pipe_peek_write_ready(pipe_id: u8) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| pipe.read_closed || pipe.free() > 0)
}

/// Peek whether a pipe write end is currently writable (space free and reader
/// still open). Used by poll(POLLOUT).
pub fn pipe_peek_writable(pipe_id: u8) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| !pipe.read_closed && pipe.free() > 0)
}

/// Peek whether a pipe's write end is still open.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_write_closed(pipe_id: u8) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| pipe.write_closed)
}

/// Peek whether a pipe's read end is still open.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_read_closed(pipe_id: u8) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| pipe.read_closed)
}

/// Current reference counts `(read_refs, write_refs)` for diagnostics.
pub fn pipe_refcounts(pipe_id: u8) -> Option<(u8, u8)> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| (pipe.read_refs, pipe.write_refs))
}

// ── Blocking support (via KWait, OB-031) ──

fn wake_pipe_readers(pipe_id: u8) {
    crate::kwait::kwait_wake(&crate::kwait::WaitReason::PipeRead { pipe_id: pipe_id as u16 });
}

fn wake_pipe_writers(pipe_id: u8) {
    crate::kwait::kwait_wake(&crate::kwait::WaitReason::PipeWrite { pipe_id: pipe_id as u16 });
}

pub fn block_current_for_pipe(pipe_id: u8) {
    let reason = crate::kwait::WaitReason::PipeRead { pipe_id: pipe_id as u16 };
    crate::kwait::kwait_block(reason);
    // Close the check->block race (#948): after publishing Blocked, re-check
    // readability (data or EOF).  A writer/close that ran between the caller's
    // failed read and kwait_block would otherwise have sent its wake before we
    // were Blocked; self-wake here makes the retry happen.
    if matches!(pipe_peek_read_ready(pipe_id), Some(true)) {
        crate::kwait::kwait_wake(&reason);
    }
}

/// Block a writer whose pipe was full. Re-checks writability (space or reader
/// close) after publishing `Blocked` so a concurrent read/close cannot lose
/// its wakeup.
pub fn block_current_for_pipe_write(pipe_id: u8) {
    let reason = crate::kwait::WaitReason::PipeWrite { pipe_id: pipe_id as u16 };
    crate::kwait::kwait_block(reason);
    if matches!(pipe_peek_write_ready(pipe_id), Some(true)) {
        crate::kwait::kwait_wake(&reason);
    }
}

// ── ObOperations integration (OB-016) ──

pub struct PipeObOps;

impl ObOperations for PipeObOps {
    fn on_destroy(&self, id: ObId, native_id: u64) {
        let pipe_id = native_id as u8;
        PIPE_MANAGER.on_main_object_destroy(pipe_id, id);
    }
}

pub static PIPE_OPS: PipeObOps = PipeObOps;

impl PipeManager {
    /// Reset and release a pipe slot only when `expected_owner` is `None` or
    /// still matches the pipe's bound object. A late destroy callback from a
    /// previously freed object can then never reset a reused slot.
    fn reset_slot(&self, idx: usize, expected_owner: Option<ObId>) -> bool {
        let kobj = {
            let mut pipes = self.pipes.lock();
            let Some(entry) = pipes.get_mut(idx) else {
                return false;
            };
            if let Some(owner) = expected_owner {
                if entry.owner_ob_id != Some(owner) {
                    return false;
                }
            }
            entry.owner_ob_id = None;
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

    pub fn on_main_object_destroy(&self, pipe_id: u8, ob_id: ObId) {
        self.reset_slot(pipe_id as usize, Some(ob_id));
    }

    pub fn free_pipe(&self, pipe_id: u8) {
        let _ = self.reset_slot(pipe_id as usize, None);
    }
}

lazy_static::lazy_static! {
    pub static ref PIPE_MANAGER: PipeManager = PipeManager::new();
}

// ── Tests ──────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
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
        let pid2 = PIPE_MANAGER.alloc().expect("reuse after ob free");
        test_eq!(pid, pid2);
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
        let pid2 = PIPE_MANAGER.alloc().expect("reuse after destroy");
        test_eq!(pid, pid2);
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
        test_eq!(new, old);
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
}
