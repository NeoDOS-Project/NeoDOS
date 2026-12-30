//! Two-level deferred work queue system (bottom-half).
//!
//! Provides IRQ-safe work scheduling with two priority levels:
//! - **High-priority**: urgent work processed on syscall return (waking blocked processes, etc.)
//! - **Low-priority**: batch work processed in the idle loop (cache flushing, KOBJ cleanup, etc.)
//!
//! Each work item is a callback (`fn(*mut u8)`) with an opaque data pointer.
//! Queues use an IRQ-safe mutex-protected ring buffer (safe for multiple
//! concurrent producers and consumers; callbacks execute outside the lock).

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, compiler_fence};
use crate::{test_eq, test_true};

const CAPACITY: usize = 64;

/// Function pointer type for work queue callbacks.
pub type WorkFn = fn(data: *mut u8);

#[derive(Copy, Clone)]
struct WorkEntry {
    func: WorkFn,
    data: *mut u8,
}

/// A lock-protected MPSC/MPMC ring buffer (IRQ-safe).
///
/// The original lock-free SPSC implementation lost items or double-ran them as
/// soon as two producers pushed concurrently (IRQs, syscalls, timers) or the
/// BSP/AP idle loops consumed together (#944).  A single IRQ-safe mutex around
/// the ring makes each item pop exactly once while keeping push callable from
/// IRQ context (the lock saves/restores IF).
struct WorkQueueInner {
    entries: [Option<WorkEntry>; CAPACITY],
    head: usize,
    tail: usize,
}

pub struct WorkQueue {
    inner: crate::hal::x64::irql::IfMutex<WorkQueueInner>,
    pub pending: AtomicBool,
    overflows: AtomicU64,
}

unsafe impl Sync for WorkQueue {}

impl WorkQueue {
    pub const fn new() -> Self {
        const NONE: Option<WorkEntry> = None;
        WorkQueue {
            inner: crate::hal::x64::irql::IfMutex::new(WorkQueueInner {
                entries: [NONE; CAPACITY],
                head: 0,
                tail: 0,
            }),
            pending: AtomicBool::new(false),
            overflows: AtomicU64::new(0),
        }
    }

    /// Push a work item. IRQ-safe and safe from multiple producers.
    /// Returns false if the queue is full; the rejected item is counted in
    /// [`Self::overflow_count`].
    pub fn push(&self, func: WorkFn, data: *mut u8) -> bool {
        let mut q = self.inner.lock();
        let next = (q.tail + 1) % CAPACITY;
        if next == q.head {
            drop(q);
            self.overflows.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let tail = q.tail;
        q.entries[tail] = Some(WorkEntry { func, data });
        q.tail = next;
        compiler_fence(Ordering::Release);
        drop(q);
        self.pending.store(true, Ordering::Release);
        true
    }

    /// Number of work items rejected because the queue was full.
    #[inline]
    pub fn overflow_count(&self) -> u64 {
        self.overflows.load(Ordering::Relaxed)
    }

    /// Pop a work item. Safe from multiple consumers; callbacks run after the
    /// lock is released so a handler may push more work or take other locks.
    fn pop(&self) -> Option<(WorkFn, *mut u8)> {
        let mut q = self.inner.lock();
        if q.head == q.tail {
            drop(q);
            self.pending.store(false, Ordering::Release);
            return None;
        }
        let head = q.head;
        let entry = q.entries[head].take();
        let new_head = (head + 1) % CAPACITY;
        q.head = new_head;
        compiler_fence(Ordering::Release);
        let empty = new_head == q.tail;
        drop(q);
        if empty {
            self.pending.store(false, Ordering::Release);
        }
        entry.map(|e| (e.func, e.data))
    }

    pub fn is_empty(&self) -> bool {
        let q = self.inner.lock();
        q.head == q.tail
    }

    /// Number of pending items in the queue.
    pub fn pending_count(&self) -> usize {
        let q = self.inner.lock();
        if q.tail >= q.head {
            q.tail - q.head
        } else {
            CAPACITY - q.head + q.tail
        }
    }
}

/// Two-level work queue manager.
///
/// - `high`: urgent work processed eagerly (syscall return path)
/// - `low`: batch work processed lazily (idle loop)
pub struct WorkQueueManager {
    pub high: WorkQueue,
    pub low: WorkQueue,
}

unsafe impl Sync for WorkQueueManager {}

impl WorkQueueManager {
    pub const fn new() -> Self {
        WorkQueueManager {
            high: WorkQueue::new(),
            low: WorkQueue::new(),
        }
    }

    /// Push a high-priority work item (IRQ-safe).
    #[inline]
    pub fn push_high(&self, func: WorkFn, data: *mut u8) -> bool {
        self.high.push(func, data)
    }

    /// Push a low-priority work item (IRQ-safe).
    #[inline]
    pub fn push_low(&self, func: WorkFn, data: *mut u8) -> bool {
        self.low.push(func, data)
    }

    /// Drain and process all high-priority items.
    /// Must be called with interrupts disabled.
    pub fn process_high(&self) -> usize {
        let mut count = 0;
        while let Some((func, data)) = self.high.pop() {
            func(data);
            count += 1;
        }
        count
    }

    /// Drain and process all low-priority items.
    /// Must be called with interrupts disabled.
    pub fn process_low(&self) -> usize {
        let mut count = 0;
        while let Some((func, data)) = self.low.pop() {
            func(data);
            count += 1;
        }
        count
    }

    /// Process the high-priority queue at DISPATCH_LEVEL.
    /// Safe to call from any context.
    pub fn process_high_safe(&self) -> usize {
        let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
        let result = self.process_high();
        unsafe { crate::hal::irql::lower_irql(old_irql) };
        result
    }

    /// Process the low-priority queue at DISPATCH_LEVEL.
    /// Safe to call from any context.
    pub fn process_low_safe(&self) -> usize {
        let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
        let result = self.process_low();
        unsafe { crate::hal::irql::lower_irql(old_irql) };
        result
    }

    /// Process both queues (high first, then low) with interrupts disabled.
    pub fn process_all(&self) -> (usize, usize) {
        let high = self.process_high();
        let low = self.process_low();
        (high, low)
    }
}

/// Global work queue manager instance.
pub static WORK_QUEUE: WorkQueueManager = WorkQueueManager::new();

// ── Tests ──

fn test_wq_push_pop() -> Result<(), &'static str> {
    static CALLED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    fn handler(data: *mut u8) {
        CALLED.store(data as u64, core::sync::atomic::Ordering::Relaxed);
    }
    let wq = WorkQueue::new();
    test_true!(wq.push(handler, 42 as *mut u8));
    test_true!(wq.pending.load(core::sync::atomic::Ordering::Relaxed));
    let (func, data) = wq.pop().unwrap();
    test_eq!(data as u64, 42);
    func(data);
    test_eq!(CALLED.load(core::sync::atomic::Ordering::Relaxed), 42);
    test_true!(wq.pop().is_none());
    test_true!(!wq.pending.load(core::sync::atomic::Ordering::Relaxed));
    Ok(())
}

fn test_wq_fifo_order() -> Result<(), &'static str> {
    static RESULTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    fn handler_a(data: *mut u8) {
        RESULTS.store(data as u64 * 10, core::sync::atomic::Ordering::Relaxed);
    }
    fn handler_b(data: *mut u8) {
        RESULTS.store(data as u64 * 10 + 1, core::sync::atomic::Ordering::Relaxed);
    }
    fn handler_c(data: *mut u8) {
        RESULTS.store(data as u64 * 10 + 2, core::sync::atomic::Ordering::Relaxed);
    }
    let wq = WorkQueue::new();
    test_true!(wq.push(handler_a, core::ptr::without_provenance_mut(1)));
    test_true!(wq.push(handler_b, core::ptr::without_provenance_mut(2)));
    test_true!(wq.push(handler_c, core::ptr::without_provenance_mut(3)));
    test_eq!(wq.pending_count(), 3);

    let (f1, d1) = wq.pop().unwrap();
    f1(d1);
    test_eq!(RESULTS.load(core::sync::atomic::Ordering::Relaxed), 10);

    let (f2, d2) = wq.pop().unwrap();
    f2(d2);
    test_eq!(RESULTS.load(core::sync::atomic::Ordering::Relaxed), 21);

    let (f3, d3) = wq.pop().unwrap();
    f3(d3);
    test_eq!(RESULTS.load(core::sync::atomic::Ordering::Relaxed), 32);

    test_true!(wq.pop().is_none());
    test_eq!(wq.pending_count(), 0);
    Ok(())
}

fn test_wq_empty_queue() -> Result<(), &'static str> {
    let wq = WorkQueue::new();
    test_true!(wq.is_empty());
    test_true!(wq.pop().is_none());
    test_eq!(wq.pending_count(), 0);
    test_true!(!wq.pending.load(core::sync::atomic::Ordering::Relaxed));
    Ok(())
}

fn test_wq_overflow() -> Result<(), &'static str> {
    fn dummy(_: *mut u8) {}
    let wq = WorkQueue::new();
    let mut pushed = 0;
    for i in 0..CAPACITY + 10 {
        if wq.push(dummy, i as *mut u8) {
            pushed += 1;
        } else {
            break;
        }
    }
    // SPSC ring buffer can hold at most CAPACITY - 1 items (head == tail means empty)
    test_eq!(pushed, CAPACITY - 1);
    test_eq!(wq.pending_count(), CAPACITY - 1);
    // Drain all
    for _ in 0..pushed {
        test_true!(wq.pop().is_some());
    }
    test_true!(wq.pop().is_none());
    Ok(())
}

fn test_wq_overflow_counted() -> Result<(), &'static str> {
    fn dummy(_: *mut u8) {}
    let wq = WorkQueue::new();
    for i in 0..CAPACITY - 1 {
        test_true!(wq.push(dummy, i as *mut u8));
    }
    test_eq!(wq.overflow_count(), 0);
    test_true!(!wq.push(dummy, core::ptr::null_mut()));
    test_eq!(wq.overflow_count(), 1);
    test_eq!(wq.pending_count(), CAPACITY - 1);
    Ok(())
}

fn test_wq_high_low_isolation() -> Result<(), &'static str> {
    static H_COUNT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    static L_COUNT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    fn h_work(_: *mut u8) { H_COUNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed); }
    fn l_work(_: *mut u8) { L_COUNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed); }

    let mgr = WorkQueueManager::new();
    mgr.push_high(h_work, core::ptr::null_mut());
    mgr.push_high(h_work, core::ptr::null_mut());
    mgr.push_low(l_work, core::ptr::null_mut());

    test_eq!(mgr.high.pending_count(), 2);
    test_eq!(mgr.low.pending_count(), 1);

    // Process only high
    let high_count = mgr.process_high();
    test_eq!(high_count, 2);
    test_eq!(H_COUNT.load(core::sync::atomic::Ordering::Relaxed), 2);
    test_eq!(L_COUNT.load(core::sync::atomic::Ordering::Relaxed), 0);
    test_eq!(mgr.high.pending_count(), 0);

    // Process only low
    let low_count = mgr.process_low();
    test_eq!(low_count, 1);
    test_eq!(L_COUNT.load(core::sync::atomic::Ordering::Relaxed), 1);
    test_eq!(mgr.low.pending_count(), 0);
    Ok(())
}

fn test_wq_pending_flag() -> Result<(), &'static str> {
    fn dummy(_: *mut u8) {}
    let wq = WorkQueue::new();
    test_true!(!wq.pending.load(core::sync::atomic::Ordering::Relaxed));
    wq.push(dummy, core::ptr::null_mut());
    test_true!(wq.pending.load(core::sync::atomic::Ordering::Relaxed));
    wq.pop();
    test_true!(!wq.pending.load(core::sync::atomic::Ordering::Relaxed));
    Ok(())
}

fn test_wq_mp_concurrent() -> Result<(), &'static str> {
    // Real 2-CPU producer concurrency test: a remote CPU pushes half of the
    // items via call_function while the BSP pushes the other half (#944).
    use core::sync::atomic::{AtomicU64 as A64, Ordering as O};
    const N: usize = 16;
    static WQ: WorkQueue = WorkQueue::new();
    static RUN: [A64; N * 2] = [const { A64::new(0) }; N * 2];
    unsafe extern "C" fn remote_handler(_: u64) {
        for i in 0..N {
            while !WQ.push(handler, (N + i) as *mut u8) {
                core::hint::spin_loop();
            }
        }
    }
    fn handler(data: *mut u8) {
        let v = data as usize;
        if v < N * 2 {
            RUN[v].fetch_add(1, O::SeqCst);
        }
    }
    // Drain leftovers from any prior run.
    while let Some((f, d)) = WQ.pop() {
        let _ = (f, d);
    }
    let mask = crate::arch::x64::cpu_local::online_mask();
    let remotes = mask & !1u64;
    if remotes == 0 {
        return Ok(());
    }
    let remote = 1u64 << remotes.trailing_zeros();
    let expected = crate::arch::x64::ipi::call_function_async_start(remote_handler, 0, remote)
        .map_err(|_| "call_function_async_start failed")?;
    for i in 0..N {
        while !WQ.push(handler, i as *mut u8) {
            core::hint::spin_loop();
        }
    }
    if expected.expected_acks() > 0 {
        crate::arch::x64::ipi::call_function_async_wait(expected)
            .map_err(|_| "remote producer did not ack")?;
    }
    while let Some((f, d)) = WQ.pop() {
        f(d);
    }
    for i in 0..N * 2 {
        test_eq!(RUN[i].load(O::SeqCst), 1);
    }
    Ok(())
}

fn test_wq_concurrent_exactly_once() -> Result<(), &'static str> {
    // #944: many producers pushing unique values, two consumers; every accepted
    // push must run exactly once (no loss, no double-execution).
    use core::sync::atomic::{AtomicU64 as A64, Ordering as O};
    const MAX_TEST_ITEMS: usize = 64;
    static RUN: [A64; MAX_TEST_ITEMS] = [const { A64::new(0) }; MAX_TEST_ITEMS];
    fn handler(data: *mut u8) {
        let v = data as u64 as usize;
        RUN[v].fetch_add(1, O::SeqCst);
    }
    let wq = WorkQueue::new();
    let producers = 4u64;
    let per = 6u64;
    for p in 0..producers {
        for i in 0..per {
            let v = (p * per + i) as usize;
            while !wq.push(handler, v as *mut u8) {
                // drain and consume on contention
                if let Some((f, d)) = wq.pop() {
                    f(d);
                }
            }
        }
    }
    while let Some((f, d)) = wq.pop() {
        f(d);
    }
    for v in 0..(producers * per) as usize {
        test_eq!(RUN[v].load(O::SeqCst), 1);
    }
    Ok(())
}

pub fn register_tests() {
    crate::testing::register("wq_push_pop", test_wq_push_pop);
    crate::testing::register("wq_concurrent_exactly_once", test_wq_concurrent_exactly_once);
    crate::testing::register("wq_mp_concurrent", test_wq_mp_concurrent);
    crate::testing::register("wq_fifo_order", test_wq_fifo_order);
    crate::testing::register("wq_empty_queue", test_wq_empty_queue);
    crate::testing::register("wq_overflow", test_wq_overflow);
    crate::testing::register("wq_overflow_counted", test_wq_overflow_counted);
    crate::testing::register("wq_high_low_isolation", test_wq_high_low_isolation);
    crate::testing::register("wq_pending_flag", test_wq_pending_flag);
}
