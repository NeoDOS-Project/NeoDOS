//! Pipe IPC system.
//!
//! FROZEN ABI (v0.43). See protocol invariants below.

use alloc::boxed::Box;
use spin::Mutex;
use crate::object::{self, ObError, ObOperations, ObId, ObType};
use crate::slot_table::SlotTable;

pub const PIPE_BUF_SIZE: usize = 4096;
pub const MAX_PIPES: usize = 16;

// ── Pipe buffer (heap-allocated, v0.41) ──

struct PipeInner {
    buf: Box<[u8; PIPE_BUF_SIZE]>,
    head: usize,
    tail: usize,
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
        self.write_closed = false;
        self.read_closed = false;
        self.read_refs = 0;
        self.write_refs = 0;
    }

    fn used(&self) -> usize {
        if self.tail >= self.head {
            self.tail - self.head
        } else {
            PIPE_BUF_SIZE - self.head + self.tail
        }
    }

    fn free(&self) -> usize {
        PIPE_BUF_SIZE - self.used() - 1
    }

    fn read_into(&mut self, buf: &mut [u8]) -> usize {
        let available = self.used();
        let to_read = core::cmp::min(available, buf.len());
        for (i, b) in buf.iter_mut().enumerate().take(to_read) {
            *b = self.buf[(self.head + i) % PIPE_BUF_SIZE];
        }
        self.head = (self.head + to_read) % PIPE_BUF_SIZE;
        to_read
    }

    fn write_from(&mut self, buf: &[u8]) -> usize {
        let free = self.free();
        let to_write = core::cmp::min(free, buf.len());
        for (i, &b) in buf.iter().enumerate().take(to_write) {
            self.buf[(self.tail + i) % PIPE_BUF_SIZE] = b;
        }
        self.tail = (self.tail + to_write) % PIPE_BUF_SIZE;
        to_write
    }
}

// ── Pipe Manager ──

struct PipeEntry {
    inner: Mutex<PipeInner>,
    kobj_id: Option<ObId>,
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

    fn get_kobj_id(&self, idx: usize) -> Option<ObId> {
        self.pipes.lock().get(idx).and_then(|entry| entry.kobj_id)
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
                Some(i) => i,
                None => {
                    let mut inner = PipeInner::new_unused();
                    inner.in_use = true;
                    pipes
                        .alloc(PipeEntry {
                            inner: Mutex::new(inner),
                            kobj_id: None,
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
        let kid = self.get_kobj_id(idx);
        let should_free = self
            .with_pipe(idx, |pipe| {
                if pipe.read_refs == 0 && pipe.write_refs == 0 {
                    pipe.in_use = false;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if should_free {
            if let Some(kobj_id) = kid {
                object::ob_destroy_object(kobj_id).ok();
                self.set_kobj_id(idx, None);
            }
        }
    }

    /// Drop one read-end reference.  The end is only marked closed when the
    /// final reference goes away (#948): closing a dup'd fd must not force
    /// EOF on the surviving copies.
    pub fn dec_read_ref(&self, pipe_id: u8) {
        self.with_pipe(pipe_id as usize, |pipe| {
            if pipe.read_refs > 0 {
                pipe.read_refs -= 1;
            }
            if pipe.read_refs == 0 {
                pipe.read_closed = true;
            }
        });
        self.maybe_free_pipe(pipe_id);
    }

    /// Drop one write-end reference without waking readers. Returns true when
    /// the final writer closed the pipe. Callers that may already hold the
    /// scheduler lock (for example process teardown) use this and perform the
    /// wake through Scheduler::wake_blocked_on_magic while still under the
    /// lock, avoiding a re-entrant scheduler lock (#1138 pipeline deadlock).
    pub fn dec_write_ref_deferred(&self, pipe_id: u8) -> bool {
        let closed = self
            .with_pipe(pipe_id as usize, |pipe| {
                if pipe.write_refs > 0 {
                    pipe.write_refs -= 1;
                }
                if pipe.write_refs == 0 {
                    pipe.write_closed = true;
                    true
                } else {
                    false
                }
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
            wake_pipe_readers(pipe_id);
        }
        result
    }

    pub fn write(&self, pipe_id: u8, buf: &[u8]) -> Result<usize, ()> {
        let result = {
            let pipes = self.pipes.lock();
            let entry = pipes.get(pipe_id as usize).ok_or(())?;
            let mut pipe = entry.inner.lock();
            if pipe.read_closed || pipe.free() == 0 {
                Err(())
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

/// Peek whether a pipe has data available for reading.
/// Returns None if pipe_id is invalid.
pub fn pipe_peek_read_ready(pipe_id: u8) -> Option<bool> {
    PIPE_MANAGER.with_pipe(pipe_id as usize, |pipe| pipe.used() > 0 || pipe.write_closed)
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

// ── Blocking support (via KWait, OB-031) ──

fn wake_pipe_readers(pipe_id: u8) {
    crate::kwait::kwait_wake(&crate::kwait::WaitReason::PipeRead { pipe_id: pipe_id as u16 });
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

// ── ObOperations integration (OB-016) ──

pub struct PipeObOps;

impl ObOperations for PipeObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        let pipe_id = native_id as u8;
        PIPE_MANAGER.free_pipe(pipe_id);
    }
}

pub static PIPE_OPS: PipeObOps = PipeObOps;

impl PipeManager {
    pub fn free_pipe(&self, pipe_id: u8) {
        let idx = pipe_id as usize;
        // Unregister KOBJ if registered
        let kid = self.get_kobj_id(idx);
        if let Some(obj_id) = kid {
            let _ = object::ob_destroy_object(obj_id);
            self.set_kobj_id(idx, None);
        }
        // Mark pipe slot as reusable
        self.with_pipe(idx, |pipe| {
            pipe.in_use = false;
            pipe.reset();
        });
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
        test_true!(total > 0);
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
        test_true!(result.is_err());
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
}
