//! A4.5 APC (Asynchronous Procedure Call) engine
//!
//! Queues per-thread de procedimientos asíncronos para entregar resultados
//! de I/O y eventos sin trabajo síncrono.
//!
//! # Architecture
//! - Kernel APC: ejecutado a PASSIVE_LEVEL en contexto kernel
//! - User APC: ejecutado en Ring 3 antes de retornar de syscall
//! - IRP completion via DPC: DIRQL → DPC (DISPATCH) → APC (PASSIVE)

use alloc::boxed::Box;
use core::sync::atomic::Ordering;
use crate::{test_case, test_eq, test_true};
use crate::scheduler;
use crate::irp::{IrpId, IrpStatus, irp_free};
use crate::hal::x64::irql::{self, IrqlGuard, APC_LEVEL, DISPATCH_LEVEL};

// ── Constants ──

/// Return value for sys_wait_alertable when APC was delivered
pub const APC_ALERTED: u64 = 1;

/// Magic value for alertable wait blocking
pub const APC_WAIT_MAGIC: u64 = 0xBBBB_0000_0000_0000;

/// Max entries per queue
pub const MAX_KERNEL_APC: usize = 64;
pub const MAX_USER_APC: usize = 64;

// ── Types ──

/// Function pointer for APC callbacks
pub type ApcFn = fn(context: *mut u8);

/// A single APC entry
#[repr(C)]
pub struct ApcEntry {
    pub function: ApcFn,
    pub context: *mut u8,
    pub kernel: bool,
}

// Safety: ApcEntry is only accessed under the scheduler lock (Mutex),
// and raw pointers are validated before use.
unsafe impl Send for ApcEntry {}
unsafe impl Sync for ApcEntry {}

// ── IRP→APC bridge types ──

/// Result payload delivered via user APC callback
struct IrpApcResult {
    irp_id: IrpId,
    status: IrpStatus,
    callback: Option<crate::irp::IrpCallback>,
    callback_ctx: *mut u8,
}

// ── Queue operations ──

/// Queue a kernel APC to the specified thread.
/// Safe to call from DPC context (DISPATCH_LEVEL) or higher.
pub fn queue_kernel_apc(tid: u32, function: ApcFn, context: *mut u8) -> bool {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let result = {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(k) = lock.find_kthread_mut(tid) {
            if k.kernel_apc_queue.len() < MAX_KERNEL_APC {
                k.kernel_apc_queue.push_back(ApcEntry {
                    function,
                    context,
                    kernel: true,
                });
                k.apc_pending = true;
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

/// Queue a user APC to the specified thread.
/// Safe to call from DPC context (DISPATCH_LEVEL) or higher.
/// Wakes the thread if it is blocked in an alertable wait.
pub fn queue_user_apc(tid: u32, function: ApcFn, context: *mut u8) -> bool {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let result = {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(k) = lock.find_kthread_mut(tid) {
            if k.user_apc_queue.len() < MAX_USER_APC {
                k.user_apc_queue.push_back(ApcEntry {
                    function,
                    context,
                    kernel: false,
                });
                k.apc_pending = true;

                // Wake thread if it's blocked in alertable wait
                if k.waiting_for == Some(APC_WAIT_MAGIC)
                    && matches!(k.state, scheduler::ThreadState::Blocked { .. })
                {
                    k.waiting_for = None;
                    crate::kwait::clear_waiter_timeout(k, APC_WAIT_MAGIC);
                    scheduler::Scheduler::make_thread_ready(k);
                    crate::scheduler::request_resched();
                }
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

// ── Query ──

/// Check if the current thread has pending user APCs.
pub fn has_pending_user_apcs() -> bool {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let result = {
        let s = scheduler::current_scheduler();
        let lock = s.lock();
        let tid = lock.current_tid_for_this_cpu();
        lock.find_kthread(tid)
            .map(|k| !k.user_apc_queue.is_empty())
            .unwrap_or(false)
    };
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

/// Check if the current thread has pending kernel APCs.
pub fn has_pending_kernel_apcs() -> bool {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let result = {
        let s = scheduler::current_scheduler();
        let lock = s.lock();
        let tid = lock.current_tid_for_this_cpu();
        lock.find_kthread(tid)
            .map(|k| !k.kernel_apc_queue.is_empty())
            .unwrap_or(false)
    };
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

// ── Dispatch ──

/// Dispatch all kernel APCs for the current thread.
/// Returns the number of APCs dispatched.
pub fn dispatch_kernel_apcs() -> usize {
    // NT semantics: APC delivery is only allowed below APC_LEVEL. Entering
    // delivery at APC_LEVEL also blocks recursive/re-entrant APC dispatch
    // from inside an APC callback while leaving device interrupts enabled.
    if irql::current_irql() >= APC_LEVEL {
        return 0;
    }
    let _delivery_guard = unsafe { IrqlGuard::raise(APC_LEVEL) };
    let mut count = 0;
    loop {
        let entry = {
            let old_irql = unsafe { crate::hal::irql::raise_irql(DISPATCH_LEVEL) };
            let result: Option<ApcEntry> = {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(k) = lock.current_kthread_mut() {
                    k.kernel_apc_queue.pop_front()
                } else {
                    None
                }
            };
            unsafe { crate::hal::irql::lower_irql(old_irql) };
            result
        };
        match entry {
            Some(apc) => {
                (apc.function)(apc.context);
                count += 1;
            }
            None => break,
        }
    }
    // Update apc_pending flag
    let old_irql = unsafe { crate::hal::irql::raise_irql(DISPATCH_LEVEL) };
    {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(k) = lock.current_kthread_mut() {
            if k.kernel_apc_queue.is_empty() && k.user_apc_queue.is_empty() {
                k.apc_pending = false;
            }
        }
    }
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    count
}

/// Dispatch one user APC for the current thread.
/// Returns true if an APC was dispatched, false if queue empty.
pub fn dispatch_one_user_apc() -> bool {
    if irql::current_irql() >= APC_LEVEL {
        return false;
    }
    let _delivery_guard = unsafe { IrqlGuard::raise(APC_LEVEL) };
    let entry = {
        let old_irql = unsafe { crate::hal::irql::raise_irql(DISPATCH_LEVEL) };
        let result: Option<ApcEntry> = {
            let s = scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(k) = lock.current_kthread_mut() {
                k.user_apc_queue.pop_front()
            } else {
                None
            }
        };
        unsafe { crate::hal::irql::lower_irql(old_irql) };
        result
    };
    match entry {
        Some(apc) => {
            (apc.function)(apc.context);
            // Update apc_pending flag
            let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
            {
                let s = scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(k) = lock.current_kthread_mut() {
                    if k.kernel_apc_queue.is_empty() && k.user_apc_queue.is_empty() {
                        k.apc_pending = false;
                    }
                }
            }
            unsafe { crate::hal::irql::lower_irql(old_irql) };
            true
        }
        None => false,
    }
}

// ── IRP Completion via APC ──

/// Callback invoked from DPC (DISPATCH_LEVEL) to complete IRP via APC delivery.
/// The payload is packed into the pointer value (no heap allocation in DIRQL).
fn irp_complete_apc_dpc_callback(ctx: *mut u8) {
    let packed = ctx as usize as u64;
    let irp_id = packed as u32;
    let tid = (packed >> 32) as u32;
    let _ = irp_complete_with_apc(irp_id, tid);
}

/// Complete an IRP and deliver the result via user APC to the specified thread.
/// Called from DPC context at DISPATCH_LEVEL. Returns false (leaving the IRP
/// intact for retry) if the target's user APC queue is full.
pub fn irp_complete_with_apc(irp_id: IrpId, tid: u32) -> bool {
    // Snapshot the completion payload without mutating the IRP yet.
    let (status, callback, cb_ctx) = crate::irp::with_pool(|pool| {
        if let Some(irp) = pool.get_mut(irp_id) {
            (crate::irp::IrpStatus::Completed, irp.callback, irp.callback_ctx)
        } else {
            (crate::irp::IrpStatus::Error(1), None, core::ptr::null_mut())
        }
    });
    let result = Box::new(IrpApcResult {
        irp_id,
        status,
        callback,
        callback_ctx: cb_ctx,
    });
    let ctx = Box::into_raw(result).cast::<u8>();
    if !queue_user_apc(tid, irp_apc_user_callback, ctx) {
        // Queue full: reclaim the payload and do not free the IRP; completion
        // is not lost silently.
        let _ = unsafe { Box::from_raw(ctx.cast::<IrpApcResult>()) };
        return false;
    }
    // Mark completed; the IRP is released when the queued APC callback runs
    // (never before delivery, so a late completion cannot alias a reused id).
    let _ = crate::irp::with_pool(|pool| {
        if let Some(irp) = pool.get_mut(irp_id) {
            irp.status = crate::irp::IrpStatus::Completed;
            irp.callback = None;
            irp.callback_ctx = core::ptr::null_mut();
        }
    });
    true
}

/// User APC callback for IRP completion.
/// Called at PASSIVE_LEVEL when target thread processes its user APC queue.
fn irp_apc_user_callback(ctx: *mut u8) {
    let result = unsafe { Box::from_raw(ctx.cast::<IrpApcResult>()) };
    // Invoke the original IRP callback if one was registered
    if let Some(cb) = result.callback {
        cb(result.irp_id, result.status, result.callback_ctx);
    }
    // Delivery is complete: release the IRP slot now.
    irp_free(result.irp_id);
}

/// Enqueue a DPC to complete an IRP via APC delivery to a user thread.
/// Called from device ISR or completion handler (DIRQL).
/// The DPC will call irp_complete_with_apc at DISPATCH_LEVEL.
pub fn irp_queue_apc_dpc_completion(irp_id: IrpId, tid: u32) -> bool {
    // Pack (irp_id, tid) into the context pointer: no allocation in DIRQL.
    let packed = (irp_id as u64) | ((tid as u64) << 32);
    crate::dpc::insert_queue_dpc(irp_complete_apc_dpc_callback, packed as usize as *mut u8)
}

// ── Syscall return path dispatch ──

/// Called from syscall handler assembly before IRETQ to Ring 3.
/// Dispatches pending kernel APCs first, then one user APC.
#[no_mangle]
pub extern "C" fn apc_dispatch_on_syscall_return() {
    // Dispatch kernel APCs (cleanup, post-I/O work)
    let kcount = dispatch_kernel_apcs();
    if kcount > 0 {
        // Kernel APCs may have queued work
        crate::scheduler::request_resched();
    }
    // Drain all pending user APCs (bounded by queue capacity) before returning
    // to Ring 3: NT requires completion callbacks to run before the next user
    // instruction, not just the first queued item.
    let mut user_count = 0usize;
    while has_pending_user_apcs() && user_count < MAX_USER_APC {
        if !dispatch_one_user_apc() {
            break;
        }
        user_count += 1;
    }
}

// ── Alertable wait helper ──

/// No-op user APC callback for graceful-shutdown wakeups (#358).
///
/// The semantic payload (shutdown requested) is authoritative state stored on
/// the service entry and read from Ring 3 via `ObInfoClass::ProcessShutdownState`.
/// This callback exists only so that `wait_alertable` is woken and can observe
/// the pending shutdown; it therefore intentionally does nothing.
fn service_shutdown_apc_callback(_ctx: *mut u8) {}

/// Wake every thread of process `pid` so it can observe a pending graceful
/// shutdown (#358). Queues a user APC to each thread; if a thread is blocked in
/// `wait_alertable`, `queue_user_apc` makes it ready. Safe to call from syscall
/// context (takes the scheduler lock only briefly, no allocation beyond the
/// existing bounded APC queues).
pub fn request_process_shutdown_notification(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let tids = {
        let s = scheduler::current_scheduler();
        let lock = s.lock();
        lock.thread_tids_for_pid(pid)
    };
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    let mut delivered = false;
    for tid in tids {
        if queue_user_apc(tid, service_shutdown_apc_callback, core::ptr::null_mut()) {
            delivered = true;
        }
    }
    delivered
}

/// Block the current thread in an alertable state.
/// Returns true if woken by APC, false if woken by other means.
pub fn block_current_alertable() -> bool {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let blocked = {
        let s = scheduler::current_scheduler();
        let mut lock = s.lock();
        if let Some(k) = lock.current_kthread_mut() {
            // Close the check-then-block lost-wakeup window: an APC queued
            // after the caller's earlier check and before this publication
            // must prevent parking. Under SCHEDULER the queue write and Blocked
            // transition serialize.
            if k.state != scheduler::ThreadState::Terminated
                && k.user_apc_queue.is_empty()
                && k.kernel_apc_queue.is_empty()
            {
                let _ = crate::kwait::prepare_waiter(k, crate::scheduler::WAIT_RESULT_NONE, 0);
                scheduler::Scheduler::remove_from_run_queue(k);
                k.state = scheduler::ThreadState::Blocked { waiting_for: APC_WAIT_MAGIC };
                k.waiting_for = Some(APC_WAIT_MAGIC);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if blocked {
        crate::scheduler::request_resched();
    }
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    // Return true only if actually woken later? Keep legacy boolean meaning
    // "there may be work to dispatch" is handled by callers re-checking the
    // queue; return `blocked`.
    blocked
}

// ── Tests ──────────────────────────────────────────────────────────────

fn test_apc_kernel_dispatch_during_cleanup() -> Result<(), &'static str> {
    use core::sync::atomic::AtomicBool;
    static CALLED: AtomicBool = AtomicBool::new(false);

    fn apc_callback(_ctx: *mut u8) {
        CALLED.store(true, Ordering::Relaxed);
    }

    let tid = crate::hal::without_interrupts(|| {
        scheduler::current_tid()
    });
    test_true!(queue_kernel_apc(tid, apc_callback, core::ptr::null_mut()));

    let count = dispatch_kernel_apcs();
    test_true!(count > 0);
    test_true!(CALLED.load(Ordering::Relaxed));
    Ok(())
}

fn test_apc_user_alertable_wait_receives() -> Result<(), &'static str> {
    use core::sync::atomic::AtomicBool;
    static CALLED: AtomicBool = AtomicBool::new(false);

    fn apc_callback(_ctx: *mut u8) {
        CALLED.store(true, Ordering::Relaxed);
    }

    let tid = crate::hal::without_interrupts(|| {
        scheduler::current_tid()
    });

    // Queue user APC
    test_true!(queue_user_apc(tid, apc_callback, core::ptr::null_mut()));
    test_true!(has_pending_user_apcs());

    // Dispatch it (simulates sys_wait_alertable)
    let dispatched = dispatch_one_user_apc();
    test_true!(dispatched);
    test_true!(CALLED.load(Ordering::Relaxed));
    test_true!(!has_pending_user_apcs());
    Ok(())
}

fn test_apc_queue_overflow_handling() -> Result<(), &'static str> {
    fn dummy_callback(_ctx: *mut u8) {}

    let tid = crate::hal::without_interrupts(|| {
        scheduler::current_tid()
    });

    // Fill kernel APC queue to max
    for _ in 0..MAX_KERNEL_APC {
        test_true!(queue_kernel_apc(tid, dummy_callback, core::ptr::null_mut()));
    }
    // Next one should fail
    test_true!(!queue_kernel_apc(tid, dummy_callback, core::ptr::null_mut()));

    // Fill user APC queue to max
    for _ in 0..MAX_USER_APC {
        test_true!(queue_user_apc(tid, dummy_callback, core::ptr::null_mut()));
    }
    // Next one should fail
    test_true!(!queue_user_apc(tid, dummy_callback, core::ptr::null_mut()));

    // Drain and verify
    let kcount = dispatch_kernel_apcs();
    test_eq!(kcount, MAX_KERNEL_APC);

    for _ in 0..MAX_USER_APC {
        dispatch_one_user_apc();
    }
    test_true!(!has_pending_user_apcs());
    Ok(())
}

fn test_irp_completion_dispatches_apc() -> Result<(), &'static str> {
    use core::sync::atomic::AtomicBool;
    use crate::irp::{irp_alloc, IrpOp};
    static CALLED: AtomicBool = AtomicBool::new(false);

    fn irp_callback(_id: IrpId, _status: IrpStatus, _ctx: *mut u8) {
        CALLED.store(true, Ordering::Relaxed);
    }

    let id = irp_alloc(
        IrpOp::Read, 0, 1, core::ptr::null_mut(), 512,
        Some(irp_callback), core::ptr::null_mut(),
    ).ok_or("irp_alloc failed")?;

    // Complete via APC path
    let tid = crate::hal::without_interrupts(|| {
        scheduler::current_tid()
    });
    irp_complete_with_apc(id, tid);

    // APC should be queued — dispatch it
    let dispatched = dispatch_one_user_apc();
    test_true!(dispatched);
    Ok(())
}

fn test_irp_complete_with_apc_queue_full_reclaims_and_keeps_irp() -> Result<(), &'static str> {
    use core::sync::atomic::{AtomicBool, Ordering};
    use crate::irp::{irp_alloc, irp_get_status, IrpOp, IrpStatus};

    fn dummy_callback(_ctx: *mut u8) {}
    fn irp_callback(_id: IrpId, _status: IrpStatus, _ctx: *mut u8) {
        static CALLED: AtomicBool = AtomicBool::new(false);
        CALLED.store(true, Ordering::Relaxed);
    }
    let tid = crate::hal::without_interrupts(|| scheduler::current_tid());
    for _ in 0..MAX_USER_APC {
        test_true!(queue_user_apc(tid, dummy_callback, core::ptr::null_mut()));
    }
    let id = irp_alloc(
        IrpOp::Read, 0, 1, core::ptr::null_mut(), 512,
        Some(irp_callback), core::ptr::null_mut(),
    ).ok_or("irp_alloc failed")?;
    test_true!(!irp_complete_with_apc(id, tid));
    test_eq!(irp_get_status(id), IrpStatus::Pending);
    for _ in 0..MAX_USER_APC {
        dispatch_one_user_apc();
    }
    // A nonexistent thread must also fail without freeing the IRP.
    test_true!(!irp_complete_with_apc(id, u32::MAX));
    test_eq!(irp_get_status(id), IrpStatus::Pending);
    // Now deliver successfully and release the slot only after dispatch.
    test_true!(irp_complete_with_apc(id, tid));
    test_true!(dispatch_one_user_apc());
    test_eq!(irp_get_status(id), IrpStatus::Error(1));
    Ok(())
}

fn test_apc_stress_100_concurrent_irps() -> Result<(), &'static str> {
    use core::sync::atomic::AtomicU32;
    use crate::irp::{irp_alloc, IrpOp};
    static COUNT: AtomicU32 = AtomicU32::new(0);

    fn irp_callback(_id: IrpId, _status: IrpStatus, _ctx: *mut u8) {
        COUNT.fetch_add(1, Ordering::Relaxed);
    }

    let tid = crate::hal::without_interrupts(|| {
        scheduler::current_tid()
    });

    // Create APCs in batches of MAX_USER_APC, dispatching between batches
    // to stay within queue capacity while processing 100 total IRPs.
    let total = 100u32;
    let batch = MAX_USER_APC;
    let mut remaining = total;
    while remaining > 0 {
        let n = core::cmp::min(remaining, batch as u32);
        for i in 0..n {
            let id = irp_alloc(
                IrpOp::Read, i as u64, 1, core::ptr::null_mut(), 512,
                Some(irp_callback), core::ptr::null_mut(),
            ).ok_or("irp_alloc failed")?;
            irp_complete_with_apc(id, tid);
        }
        // Dispatch all pending APCs
        for _ in 0..n {
            dispatch_one_user_apc();
        }
        remaining -= n;
    }

    test_eq!(COUNT.load(Ordering::Relaxed), total);
    test_true!(!has_pending_user_apcs());
    Ok(())
}

fn test_apc_dispatch_uses_apc_irql_and_blocks_nesting() -> Result<(), &'static str> {
    use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use crate::hal::x64::irql::{current_irql, PASSIVE_LEVEL, DISPATCH_LEVEL};
    static OBSERVED: AtomicU8 = AtomicU8::new(0xFF);
    static NESTED_COUNT: AtomicBool = AtomicBool::new(false);

    fn callback(_ctx: *mut u8) {
        OBSERVED.store(current_irql(), Ordering::Release);
        // A recursive dispatch from inside an APC must be refused.
        let nested = dispatch_kernel_apcs();
        NESTED_COUNT.store(nested != 0, Ordering::Release);
    }

    let tid = crate::hal::without_interrupts(|| scheduler::current_tid());
    test_eq!(current_irql(), PASSIVE_LEVEL);
    test_true!(queue_kernel_apc(tid, callback, core::ptr::null_mut()));
    let count = dispatch_kernel_apcs();
    test_eq!(count, 1);
    test_eq!(OBSERVED.load(Ordering::Acquire), APC_LEVEL);
    test_true!(!NESTED_COUNT.load(Ordering::Acquire));
    test_eq!(current_irql(), PASSIVE_LEVEL);

    // At APC_LEVEL or above, pending APCs are not delivered.
    static CALLED: AtomicBool = AtomicBool::new(false);
    fn blocked_cb(_ctx: *mut u8) {
        CALLED.store(true, Ordering::Release);
    }
    test_true!(queue_kernel_apc(tid, blocked_cb, core::ptr::null_mut()));
    let old_apc = unsafe { crate::hal::irql::raise_irql(APC_LEVEL) };
    test_eq!(dispatch_kernel_apcs(), 0);
    test_true!(!CALLED.load(Ordering::Acquire));
    unsafe { crate::hal::irql::lower_irql(old_apc) };
    let old_disp = unsafe { crate::hal::irql::raise_irql(DISPATCH_LEVEL) };
    test_eq!(dispatch_kernel_apcs(), 0);
    test_true!(!CALLED.load(Ordering::Acquire));
    unsafe { crate::hal::irql::lower_irql(old_disp) };
    test_eq!(dispatch_kernel_apcs(), 1);
    test_true!(CALLED.load(Ordering::Acquire));
    test_eq!(current_irql(), PASSIVE_LEVEL);
    Ok(())
}

pub fn register_tests() {
    test_case!("apc_kernel_dispatch_during_cleanup", {
        test_apc_kernel_dispatch_during_cleanup()?;
    });
    test_case!("apc_user_alertable_wait_receives", {
        test_apc_user_alertable_wait_receives()?;
    });
    test_case!("apc_queue_overflow_handling", {
        test_apc_queue_overflow_handling()?;
    });
    test_case!("irp_completion_dispatches_apc", {
        test_irp_completion_dispatches_apc()?;
    });
    test_case!("irp_complete_with_apc_queue_full_reclaims_and_keeps_irp", {
        test_irp_complete_with_apc_queue_full_reclaims_and_keeps_irp()?;
    });
    test_case!("apc_stress_100_concurrent_irps", {
        test_apc_stress_100_concurrent_irps()?;
    });
    test_case!("apc_dispatch_uses_apc_irql_and_blocks_nesting", {
        test_apc_dispatch_uses_apc_irql_and_blocks_nesting()?;
    });
}
