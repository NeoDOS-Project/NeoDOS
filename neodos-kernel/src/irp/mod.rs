//! Async I/O Request Packet (IRP) system.
//!
//! ─── FROZEN ABI (v0.43) ──────────────────────────────────────────────
//! The following APIs are stable and will not change:
//!   - irp_alloc() / irp_free() / irp_get_params()
//!   - irp_complete() / irp_complete_result()
//!   - irp_get_status()
//!   - IrpQueue (per-device FIFO)
//!   - BlockDevice trait: submit_irp() / poll_irp()
//!
//! Protocol invariants:
//!   - IRP IDs are global u32 (monotonic via AtomicU32)
//!   - Pool index = id % 64; slot collision returns None
//!   - Drivers MUST call irp_get_params() to extract fields under pool lock
//!   - Completion: irp_complete() sets status, wakes waiter, dispatches callback
//!   - Callbacks are dispatched via high-priority work queue (never in IRQ)
//!   - All 5 BlockDevice implementors complete synchronously in submit_irp()
//!
//! ─────────────────────────────────────────────────────────────────────
//!
//! Unified asynchronous I/O model for all kernel block operations.
//! Every I/O operation is represented as an IRP with a unique ID,
//! operation type, buffer, completion callback, and state.
//!
//! Devices maintain IRP queues and process them either synchronously
//! (immediate completion) or asynchronously (polled completion).
//! Completion callbacks are dispatched via the high-priority work queue.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;
use crate::slot_table::SlotTable;
use crate::work_queue::WORK_QUEUE;
use crate::{test_case, test_eq, test_ne, test_true};

const IRP_POOL_SIZE: usize = 64;

/// Number of `irp_alloc` calls rejected because the slot for the generated ID
/// was still in use (pool exhausted or `id % IRP_POOL_SIZE` collision).
static IRP_ALLOC_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Total number of IRP allocations rejected by the pool.
#[inline]
pub fn irp_alloc_failures() -> u64 {
    IRP_ALLOC_FAILURES.load(Ordering::Relaxed)
}

/// Magic number for IRP waiting — F-03 full-width 64-bit: high 32 tag, low 32 id.
pub const IRP_WAIT_MAGIC: u64 = 0xAAAA_0000_0000_0000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IrpOp {
    Read,
    Write,
    Flush,
    IoCtl(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IrpStatus {
    Pending,
    Completed,
    Error(u32),
}

pub type IrpId = u32;
pub type IrpCallback = fn(irp_id: IrpId, status: IrpStatus, ctx: *mut u8);

#[repr(C)]
pub struct Irp {
    pub id: IrpId,
    pub op: IrpOp,
    pub lba: u64,
    pub count: u8,
    pub buf: *mut u8,
    pub buf_len: usize,
    pub status: IrpStatus,
    pub callback: Option<IrpCallback>,
    pub callback_ctx: *mut u8,
    pub waiting_pid: Option<u32>,
}

/// Snapshot of IRP parameters needed by a device driver to perform I/O.
/// Obtained via `irp_get_params()` — the driver copies these fields out
/// before calling `irp_complete()`, avoiding double-lock deadlock.
#[derive(Debug, Clone, Copy)]
pub struct IrpParams {
    pub op: IrpOp,
    pub lba: u64,
    pub count: u8,
    pub buf: *mut u8,
    pub buf_len: usize,
    pub id: IrpId,
}

pub(crate) struct IrpPoolInner {
    slots: SlotTable<Irp, IRP_POOL_SIZE>,
}

impl IrpPoolInner {
    fn new_irp(id: IrpId) -> Irp {
        Irp {
            id,
            op: IrpOp::Read,
            lba: 0,
            count: 0,
            buf: core::ptr::null_mut(),
            buf_len: 0,
            status: IrpStatus::Pending,
            callback: None,
            callback_ctx: core::ptr::null_mut(),
            waiting_pid: None,
        }
    }

    fn alloc(&mut self, id: IrpId) -> Option<&mut Irp> {
        let idx = (id as usize) % IRP_POOL_SIZE;
        self.slots.alloc_at(idx, Self::new_irp(id)).ok()?;
        self.slots.get_mut(idx)
    }

    fn free(&mut self, id: IrpId) {
        let idx = (id as usize) % IRP_POOL_SIZE;
        // Only release the slot if it still belongs to this generation; a
        // stale id must never free a newer IRP that reused the slot.
        if self.slots.get(idx).is_some_and(|irp| irp.id == id) {
            self.slots.free(idx);
        }
    }

    pub fn get_mut(&mut self, id: IrpId) -> Option<&mut Irp> {
        let idx = (id as usize) % IRP_POOL_SIZE;
        if self.slots.get(idx).is_some_and(|irp| irp.id == id) {
            self.slots.get_mut(idx)
        } else {
            None
        }
    }
}

pub struct IrpPool {
    pub(crate) inner: Mutex<IrpPoolInner>,
    next_id: AtomicU32,
}

// Safety: the Mutex provides exclusive access to the inner pool.
// Raw pointers within Irp are only accessed under the lock.
unsafe impl Sync for IrpPool {}

impl IrpPool {
    pub const fn new() -> Self {
        IrpPool {
            inner: Mutex::new(IrpPoolInner {
                slots: SlotTable::new(),
            }),
            next_id: AtomicU32::new(1),
        }
    }
}

/// Global IRP pool.
pub static IRP_POOL: IrpPool = IrpPool::new();

/// IRQ-safe access to the global IRP pool (INV-3, Rule 3.5.1). The pool lock is
/// reachable from the timer IRQ's DPC dispatch (`apc::irp_complete_with_apc`),
/// so it MUST never be held with interrupts enabled by a non-IRQ caller.
#[inline]
pub(crate) fn with_pool<R>(f: impl FnOnce(&mut IrpPoolInner) -> R) -> R {
    crate::hal::without_interrupts(|| f(&mut IRP_POOL.inner.lock()))
}

/// Allocate an IRP from the global pool.
/// Returns `None` if the pool slot for this ID is already in use.
pub fn irp_alloc(
    op: IrpOp,
    lba: u64,
    count: u8,
    buf: *mut u8,
    buf_len: usize,
    callback: Option<IrpCallback>,
    callback_ctx: *mut u8,
) -> Option<IrpId> {
    let id = IRP_POOL.next_id.fetch_add(1, Ordering::Relaxed);
    with_pool(|pool| {
        let irp = match pool.alloc(id) {
            Some(irp) => irp,
            None => {
                IRP_ALLOC_FAILURES.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        irp.op = op;
        irp.lba = lba;
        irp.count = count;
        irp.buf = buf;
        irp.buf_len = buf_len;
        irp.status = IrpStatus::Pending;
        irp.callback = callback;
        irp.callback_ctx = callback_ctx;
        irp.waiting_pid = None;
        Some(id)
    })
}

/// Free an IRP, returning it to the pool.
pub fn irp_free(id: IrpId) {
    with_pool(|pool| pool.free(id));
}

/// Get a snapshot of IRP parameters for a device driver.
/// The driver copies these fields out, does I/O, then calls `irp_complete()`.
/// This avoids double-lock deadlock (the pool lock is released before the
/// driver calls `irp_complete`, which also takes the pool lock).
pub fn irp_get_params(id: IrpId) -> Option<IrpParams> {
    with_pool(|pool| {
        let irp = pool.get_mut(id)?;
        Some(IrpParams {
            op: irp.op,
            lba: irp.lba,
            count: irp.count,
            buf: irp.buf,
            buf_len: irp.buf_len,
            id: irp.id,
        })
    })
}

/// Get the current status of an IRP.
pub fn irp_get_status(id: IrpId) -> IrpStatus {
    with_pool(|pool| pool.get_mut(id).map_or(IrpStatus::Error(1), |irp| irp.status))
}

// ── Work queue dispatch for completion callbacks ──────────────────────

/// Internal payload for deferred completion callback dispatch.
struct IrpCbDispatch {
    callback: IrpCallback,
    irp_id: IrpId,
    status: IrpStatus,
    ctx: *mut u8,
}

fn irp_cb_dispatch(data: *mut u8) {
    let info = unsafe { Box::from_raw(data.cast::<IrpCbDispatch>()) };
    (info.callback)(info.irp_id, info.status, info.ctx);
}

/// Wake a process waiting on an IRP.
fn irp_wake_waiter(pid: u32) {
    let magic = IRP_WAIT_MAGIC | pid as u64;
    let old_irql = unsafe {
        crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL)
    };
    let s = crate::scheduler::current_scheduler();
    let mut scheduler = s.lock();
    for k in scheduler.kthreads.iter_mut().flatten() {
        if matches!(k.state, crate::scheduler::ThreadState::Blocked { .. })
            && k.waiting_for == Some(magic)
        {
            k.waiting_for = None;
            crate::kwait::clear_waiter_timeout(k, magic);
            crate::scheduler::Scheduler::make_thread_ready(k);
            crate::scheduler::request_resched();
        }
    }
    drop(scheduler);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
}

/// Complete an IRP. Sets its status, wakes any waiting process,
/// handles chaining, and dispatches the completion callback via
/// the high-priority work queue.
pub fn irp_complete(irp_id: IrpId, status: IrpStatus) {
    let mut cb_info: Option<(IrpCallback, *mut u8)> = None;
    let mut waiter_pid: Option<u32> = None;

    with_pool(|pool| {
        if let Some(irp) = pool.get_mut(irp_id) {
            irp.status = status;
            waiter_pid = irp.waiting_pid.take();
            cb_info = irp.callback.take().map(|cb| (cb, irp.callback_ctx));
        }
    });

    if let Some(pid) = waiter_pid {
        irp_wake_waiter(pid);
    }

    if let Some((callback, ctx)) = cb_info {
        let info = Box::new(IrpCbDispatch {
            callback,
            irp_id,
            status,
            ctx,
        });
        let ptr = Box::into_raw(info).cast::<u8>();
        if !WORK_QUEUE.push_high(irp_cb_dispatch, ptr) {
            crate::hal::without_interrupts(|| {
                WORK_QUEUE.process_high();
            });
            if !WORK_QUEUE.push_high(irp_cb_dispatch, ptr) {
                // The queue is still full after draining it: run the completion
                // inline so a full queue can never lose a driver callback.
                irp_cb_dispatch(ptr);
            }
        }
    }
}

/// Convenience: complete an IRP with the result of a synchronous I/O.
pub fn irp_complete_result(irp_id: IrpId, result: Result<(), ()>) {
    match result {
        Ok(()) => irp_complete(irp_id, IrpStatus::Completed),
        Err(()) => irp_complete(irp_id, IrpStatus::Error(1)),
    }
}

// ── Per-device IRP Queue ──────────────────────────────────────────────

const IRP_QUEUE_DEPTH: usize = 32;

/// A simple FIFO queue of `IrpId`s for per-device pending I/O.
pub struct IrpQueue {
    entries: [IrpId; IRP_QUEUE_DEPTH],
    head: usize,
    tail: usize,
}

impl IrpQueue {
    pub const fn new() -> Self {
        IrpQueue {
            entries: [0; IRP_QUEUE_DEPTH],
            head: 0,
            tail: 0,
        }
    }

    pub fn push(&mut self, id: IrpId) -> bool {
        let next = (self.tail + 1) % IRP_QUEUE_DEPTH;
        if next == self.head {
            return false;
        }
        self.entries[self.tail] = id;
        self.tail = next;
        true
    }

    pub fn pop(&mut self) -> Option<IrpId> {
        if self.head == self.tail {
            return None;
        }
        let id = self.entries[self.head];
        self.head = (self.head + 1) % IRP_QUEUE_DEPTH;
        Some(id)
    }

    pub fn peek(&self) -> Option<IrpId> {
        if self.head == self.tail {
            None
        } else {
            Some(self.entries[self.head])
        }
    }

    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    pub fn len(&self) -> usize {
        if self.tail >= self.head {
            self.tail - self.head
        } else {
            IRP_QUEUE_DEPTH - self.head + self.tail
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────

fn test_irp_alloc_free() -> Result<(), &'static str> {
    let id = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("irp_alloc failed")?;
    test_true!(id != 0);
    test_eq!(irp_get_status(id), IrpStatus::Pending);
    irp_free(id);
    Ok(())
}

fn test_irp_complete_updates_status() -> Result<(), &'static str> {
    let id = irp_alloc(IrpOp::Write, 100, 4, core::ptr::null_mut(), 2048, None, core::ptr::null_mut())
        .ok_or("irp_alloc failed")?;
    irp_complete(id, IrpStatus::Completed);
    test_eq!(irp_get_status(id), IrpStatus::Completed);
    irp_free(id);
    Ok(())
}

fn test_irp_error_status() -> Result<(), &'static str> {
    let id = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("irp_alloc failed")?;
    irp_complete(id, IrpStatus::Error(5));
    test_eq!(irp_get_status(id), IrpStatus::Error(5));
    irp_free(id);
    Ok(())
}

fn test_irp_alloc_unique_ids() -> Result<(), &'static str> {
    let id1 = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("alloc1 failed")?;
    let id2 = irp_alloc(IrpOp::Write, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("alloc2 failed")?;
    test_ne!(id1, id2);
    irp_free(id1);
    irp_free(id2);
    Ok(())
}

fn test_irp_free_reuse() -> Result<(), &'static str> {
    let id1 = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("alloc1 failed")?;
    irp_free(id1);
    let id2 = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("alloc2 failed")?;
    test_true!(id2 != 0);
    irp_free(id2);
    Ok(())
}

fn test_irp_free_stale_id_does_not_free_reused_slot() -> Result<(), &'static str> {
    let id1 = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
        .ok_or("alloc1 failed")?;
    irp_free(id1);
    let mut ids = alloc::vec::Vec::new();
    let mut reused = None;
    for _ in 0..(IRP_POOL_SIZE - 1) {
        let id = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut())
            .ok_or("reuse alloc failed")?;
        if id as usize % IRP_POOL_SIZE == id1 as usize % IRP_POOL_SIZE {
            reused = Some(id);
        }
        ids.push(id);
    }
    let id2 = reused.ok_or("slot was not reused")?;
    // Stale free of id1 must leave the newer IRP in the same slot alive.
    irp_free(id1);
    test_eq!(irp_get_status(id2), IrpStatus::Pending);
    for id in ids {
        irp_free(id);
    }
    Ok(())
}

fn test_irp_alloc_exhaustion_counted() -> Result<(), &'static str> {
    let before = irp_alloc_failures();
    let mut ids = alloc::vec::Vec::new();
    loop {
        match irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, None, core::ptr::null_mut()) {
            Some(id) => ids.push(id),
            None => break,
        }
    }
    test_true!(ids.len() <= IRP_POOL_SIZE);
    test_eq!(irp_alloc_failures(), before + 1);
    for id in ids {
        irp_free(id);
    }
    Ok(())
}

fn test_irp_queue_fifo() -> Result<(), &'static str> {
    let mut q = IrpQueue::new();
    test_true!(q.is_empty());
    test_true!(q.push(10));
    test_true!(q.push(20));
    test_true!(q.push(30));
    test_eq!(q.len(), 3);
    test_eq!(q.pop(), Some(10));
    test_eq!(q.pop(), Some(20));
    test_eq!(q.pop(), Some(30));
    test_true!(q.is_empty());
    Ok(())
}

fn test_irp_queue_wraparound() -> Result<(), &'static str> {
    let mut q = IrpQueue::new();
    for i in 0..(IRP_QUEUE_DEPTH - 1) {
        test_true!(q.push(i as IrpId));
    }
    test_eq!(q.len(), IRP_QUEUE_DEPTH - 1);
    test_true!(!q.push(999));
    for i in 0..16 {
        test_eq!(q.pop(), Some(i));
    }
    for i in 100..110 {
        test_true!(q.push(i));
    }
    for i in 16..(IRP_QUEUE_DEPTH - 1) {
        test_eq!(q.pop(), Some(i as IrpId));
    }
    for i in 100..110 {
        test_eq!(q.pop(), Some(i));
    }
    test_true!(q.is_empty());
    Ok(())
}

fn test_irp_callback_dispatched() -> Result<(), &'static str> {
    static mut CALLED: bool = false;
    static mut SEEN_STATUS: IrpStatus = IrpStatus::Pending;

    fn test_cb(_id: IrpId, status: IrpStatus, _ctx: *mut u8) {
        unsafe {
            CALLED = true;
            SEEN_STATUS = status;
        }
    }

    let id = irp_alloc(IrpOp::Read, 0, 1, core::ptr::null_mut(), 512, Some(test_cb), core::ptr::null_mut())
        .ok_or("alloc failed")?;
    irp_complete(id, IrpStatus::Completed);

    crate::hal::without_interrupts(|| {
        crate::work_queue::WORK_QUEUE.process_high();
    });

    unsafe {
        test_true!(CALLED);
        test_eq!(SEEN_STATUS, IrpStatus::Completed);
    }
    irp_free(id);
    Ok(())
}

fn test_irp_flush_op() -> Result<(), &'static str> {
    let id = irp_alloc(IrpOp::Flush, 0, 0, core::ptr::null_mut(), 0, None, core::ptr::null_mut())
        .ok_or("alloc failed")?;
    irp_complete(id, IrpStatus::Completed);
    test_eq!(irp_get_status(id), IrpStatus::Completed);
    irp_free(id);
    Ok(())
}

fn test_irp_ioctl_op() -> Result<(), &'static str> {
    let id = irp_alloc(IrpOp::IoCtl(0x1234), 0, 0, core::ptr::null_mut(), 0, None, core::ptr::null_mut())
        .ok_or("alloc failed")?;
    irp_complete(id, IrpStatus::Completed);
    test_eq!(irp_get_status(id), IrpStatus::Completed);
    irp_free(id);
    Ok(())
}

fn test_irp_get_params() -> Result<(), &'static str> {
    let buf = [0u8; 512];
    let id = irp_alloc(
        IrpOp::Read, 42, 3, buf.as_ptr() as *mut u8, 512,
        None, core::ptr::null_mut(),
    ).ok_or("alloc failed")?;
    let params = irp_get_params(id).ok_or("get_params failed")?;
    test_eq!(params.op, IrpOp::Read);
    test_eq!(params.lba, 42);
    test_eq!(params.count, 3);
    test_eq!(params.buf_len, 512);
    test_eq!(params.id, id);
    irp_free(id);
    Ok(())
}

// ── NCQ Tag Map: per-device tag→IRP mapping for AHCI NCQ ────────────

/// Maximum NCQ tags per device (AHCI supports up to 32).
pub const NCQ_MAX_TAGS: usize = 32;

/// Per-device tag map: maps NCQ command tags (0-31) to IRP IDs.
/// Used by AHCI NCQ for out-of-order completion dispatch.
pub struct IrpTagMap {
    tags: [Option<IrpId>; NCQ_MAX_TAGS],
    next_tag_hint: u8,
}

impl IrpTagMap {
    pub fn new() -> Self {
        IrpTagMap {
            tags: [None; NCQ_MAX_TAGS],
            next_tag_hint: 0,
        }
    }

    /// Assign an IRP ID to a specific tag. Returns false if tag already in use.
    pub fn assign(&mut self, tag: u8, irp_id: IrpId) -> bool {
        if (tag as usize) >= NCQ_MAX_TAGS {
            return false;
        }
        if self.tags[tag as usize].is_some() {
            return false;
        }
        self.tags[tag as usize] = Some(irp_id);
        true
    }

    /// Look up the IRP ID for a given tag. Returns None if tag is free.
    pub fn lookup(&self, tag: u8) -> Option<IrpId> {
        if (tag as usize) >= NCQ_MAX_TAGS {
            return None;
        }
        self.tags[tag as usize]
    }

    /// Free a tag, returning the IRP ID that was mapped (if any).
    pub fn free(&mut self, tag: u8) -> Option<IrpId> {
        if (tag as usize) >= NCQ_MAX_TAGS {
            return None;
        }
        self.tags[tag as usize].take()
    }

    /// Allocate the first free tag. Returns None if all tags are in use.
    pub fn alloc_tag(&mut self) -> Option<u8> {
        for i in 0..NCQ_MAX_TAGS {
            let t = ((self.next_tag_hint as usize + i) % NCQ_MAX_TAGS) as u8;
            if self.tags[t as usize].is_none() {
                self.next_tag_hint = (t + 1) % (NCQ_MAX_TAGS as u8);
                return Some(t);
            }
        }
        None
    }

    /// Number of currently assigned tags.
    pub fn in_use(&self) -> usize {
        self.tags.iter().filter(|t| t.is_some()).count()
    }

    /// Check if all tags are free.
    pub fn is_empty(&self) -> bool {
        self.tags.iter().all(|t| t.is_none())
    }

    /// Check if all tags are in use.
    pub fn is_full(&self) -> bool {
        self.tags.iter().all(|t| t.is_some())
    }
}

// ── NCQ Tag Map tests ──────────────────────────────────────────────

fn test_ncq_tag_alloc_free() -> Result<(), &'static str> {
    let mut map = IrpTagMap::new();
    test_true!(map.is_empty());
    test_eq!(map.in_use(), 0);

    let tag = map.alloc_tag().ok_or("alloc_tag failed")?;
    test_eq!(tag, 0);
    test_true!(map.assign(tag, 42));
    test_eq!(map.in_use(), 1);
    test_eq!(map.lookup(tag), Some(42));

    let irp_id = map.free(tag);
    test_eq!(irp_id, Some(42));
    test_true!(map.is_empty());
    Ok(())
}

fn test_ncq_tag_32_concurrent() -> Result<(), &'static str> {
    let mut map = IrpTagMap::new();
    let mut assigned = 0u32;

    // Assign all 32 tags
    for i in 0..32 {
        let tag = map.alloc_tag().ok_or("alloc_tag full early")?;
        test_true!(map.assign(tag, 1000 + i as u32));
        assigned |= 1 << tag;
    }
    test_eq!(assigned, 0xFFFF_FFFF);
    test_true!(map.is_full());

    // Alloc should return None now
    test_true!(map.alloc_tag().is_none());

    // Free all tags
    for t in 0..32 {
        let irp_id = map.free(t as u8);
        test_true!(irp_id.is_some());
    }
    test_true!(map.is_empty());
    Ok(())
}

fn test_ncq_tag_reuse() -> Result<(), &'static str> {
    let mut map = IrpTagMap::new();
    let t1 = map.alloc_tag().ok_or("alloc 1")?;
    test_eq!(t1, 0);
    let t2 = map.alloc_tag().ok_or("alloc 2")?;
    test_eq!(t2, 1);
    test_ne!(t1, t2);

    // Free t1 (tag 0). Round-robin hint is at 2, so next alloc returns 2, not 0.
    let _ = map.free(t1);
    let t3 = map.alloc_tag().ok_or("alloc 3")?;
    test_eq!(t3, 2);  // round-robin: hint=2 → slot 2 free

    // Free t2 (tag 1). Now slots 0 and 1 free.
    let _ = map.free(t2);
    // Free t3 (tag 2). All free.
    let _ = map.free(t3);
    test_true!(map.is_empty());
    Ok(())
}

fn test_ncq_tag_round_robin_hint() -> Result<(), &'static str> {
    let mut map = IrpTagMap::new();

    // Allocate 32 tags, then free even ones
    let mut allocated = [0u8; 32];
    for i in 0..32 {
        let t = map.alloc_tag().ok_or("alloc")?;
        allocated[i as usize] = t;
    }
    for i in (0..32).step_by(2) {
        let _ = map.free(allocated[i]);
    }

    // Allocating again should prefer lower indices (round-robin from freed even)
    let first_re = map.alloc_tag().ok_or("realloc")?;
    test_eq!(first_re, allocated[0]);

    Ok(())
}

pub fn register_tests() {
    test_case!("irp_alloc_free", { test_irp_alloc_free()?; });
    test_case!("irp_complete_updates_status", { test_irp_complete_updates_status()?; });
    test_case!("irp_error_status", { test_irp_error_status()?; });
    test_case!("irp_alloc_unique_ids", { test_irp_alloc_unique_ids()?; });
    test_case!("irp_free_reuse", { test_irp_free_reuse()?; });
    test_case!("irp_free_stale_id_does_not_free_reused_slot", {
        test_irp_free_stale_id_does_not_free_reused_slot()?;
    });
    test_case!("irp_alloc_exhaustion_counted", { test_irp_alloc_exhaustion_counted()?; });
    test_case!("irp_queue_fifo", { test_irp_queue_fifo()?; });
    test_case!("irp_queue_wraparound", { test_irp_queue_wraparound()?; });
    test_case!("irp_callback_dispatched", { test_irp_callback_dispatched()?; });
    test_case!("irp_flush_op", { test_irp_flush_op()?; });
    test_case!("irp_ioctl_op", { test_irp_ioctl_op()?; });
    test_case!("irp_get_params", { test_irp_get_params()?; });
    test_case!("ncq_tag_alloc_free", { test_ncq_tag_alloc_free()?; });
    test_case!("ncq_tag_32_concurrent", { test_ncq_tag_32_concurrent()?; });
    test_case!("ncq_tag_reuse", { test_ncq_tag_reuse()?; });
    test_case!("ncq_tag_round_robin_hint", { test_ncq_tag_round_robin_hint()?; });

    // Additional NCQ tests from the historical test suite
    test_case!("ahci_ncq_32_concurrent_dispatch", {
        let mut map = IrpTagMap::new();
        let mut irp_ids = [0u32; 32];
        let mut tags = [0u8; 32];
        for i in 0..32 {
            let id = irp_alloc(IrpOp::Read, i as u64, 1,
                core::ptr::null_mut(), 512, None, core::ptr::null_mut())
                .ok_or("irp_alloc failed")?;
            irp_ids[i] = id;
            let tag = map.alloc_tag().ok_or("alloc_tag failed")?;
            test_true!(map.assign(tag, id));
            tags[i] = tag;
        }
        test_true!(map.is_full());
        test_eq!(map.in_use(), 32);
        for i in 0..32 {
            let mapped = map.lookup(tags[i]);
            test_eq!(mapped, Some(irp_ids[i]));
        }
        for i in 0..32 {
            let freed = map.free(tags[i]);
            test_eq!(freed, Some(irp_ids[i]));
            irp_free(irp_ids[i]);
        }
        test_true!(map.is_empty());
    });

    test_case!("ahci_ncq_tag_based_completion", {
        let mut map = IrpTagMap::new();
        let id = irp_alloc(IrpOp::Read, 100, 1,
            core::ptr::null_mut(), 512, None, core::ptr::null_mut())
            .ok_or("irp_alloc")?;
        let tag = map.alloc_tag().ok_or("alloc_tag")?;
        test_true!(map.assign(tag, id));
        let matched = map.lookup(tag);
        test_eq!(matched, Some(id));
        irp_complete_result(id, Ok(()));
        let _ = map.free(tag);
        irp_free(id);
    });

    test_case!("ahci_ncq_fallback_to_legacy", {
        let mut map = IrpTagMap::new();
        let mut ids = [0u32; 32];
        for (i, id_slot) in ids.iter_mut().enumerate() {
            let id = irp_alloc(IrpOp::Read, i as u64, 1,
                core::ptr::null_mut(), 512, None, core::ptr::null_mut())
                .ok_or("irp_alloc")?;
            *id_slot = id;
            let tag = map.alloc_tag().ok_or("alloc_tag")?;
            test_true!(map.assign(tag, id));
        }
        test_true!(map.alloc_tag().is_none());
        test_true!(map.is_full());
        for (i, &id) in ids.iter().enumerate() {
            let freed = map.free(i as u8);
            test_eq!(freed, Some(id));
            irp_free(id);
        }
        test_true!(map.is_empty());
    });

    test_case!("ahci_ncq_out_of_order_completion", {
        let mut map = IrpTagMap::new();
        let mut tags = [0u8; 32];
        for (i, tag_slot) in tags.iter_mut().enumerate() {
            let id = irp_alloc(IrpOp::Read, i as u64, 1,
                core::ptr::null_mut(), 512, None, core::ptr::null_mut())
                .ok_or("irp_alloc")?;
            let tag = map.alloc_tag().ok_or("alloc_tag")?;
            test_true!(map.assign(tag, id));
            *tag_slot = tag;
            irp_free(id);
        }
        for i in (0..32).step_by(2).rev() {
            let freed = map.free(tags[i]);
            test_true!(freed.is_some());
        }
        test_eq!(map.in_use(), 16);
        for i in (1..32).step_by(2).rev() {
            let freed = map.free(tags[i]);
            test_true!(freed.is_some());
        }
        test_true!(map.is_empty());
    });

    test_case!("ahci_ncq_stress_load", {
        let mut map = IrpTagMap::new();
        for cycle in 0..100 {
            let mut irp_ids = [0u32; 32];
            let mut tags = [0u8; 32];
            for i in 0..32 {
                let id = irp_alloc(IrpOp::Read, (cycle * 32 + i) as u64, 1,
                    core::ptr::null_mut(), 512, None, core::ptr::null_mut())
                    .ok_or("irp_alloc")?;
                irp_ids[i] = id;
                let tag = map.alloc_tag().ok_or("alloc_tag")?;
                test_true!(map.assign(tag, id));
                tags[i] = tag;
            }
            test_eq!(map.in_use(), 32);
            for i in 0..32 {
                let id = map.free(tags[i]);
                test_eq!(id, Some(irp_ids[i]));
                irp_free(irp_ids[i]);
            }
            if cycle % 10 == 0 {
                test_true!(map.is_empty());
            }
        }
        test_true!(map.is_empty());
    });
}
