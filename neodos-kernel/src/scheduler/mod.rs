//! A1.5 EPROCESS/KTHREAD split — Thread-based scheduler
//!
//! - EPROCESS: shared resources (address space, handle table, heap, mmap, CWD)
//! - KTHREAD: per-thread CPU context, priority, time slice, kernel stack
//! - Schedule operates on threads, lazy CR3 swap across EPROCESS boundaries

pub mod types;
pub mod stack;
pub mod process;
pub mod thread;
pub mod queue;
pub mod smp;
pub mod aging;
pub mod lifecycle;
pub mod user_stack;
pub mod wake;
pub use wake::set_foreground_clear_hook;
pub mod schedule;
pub mod snapshot;
pub mod accounting;
pub mod diag;

pub use types::{Kthread, Eprocess, ThreadState, ProcessState, MmapRegion, MMAP_FLAG_ANON, MMAP_FLAG_DISPLAY, KernelName, NAME_MAX, KERNEL_STACK_SIZE, IDLE_STACK_SIZE, IDLE_TIME_SLICE, PRIORITY_HIGH, PRIORITY_ABOVE_NORMAL, PRIORITY_NORMAL, PRIORITY_IDLE, PRIORITY_COUNT, TIME_SLICES, BOOT_TID, IDLE_TID, AGING_INTERVAL_TICKS, MAX_STARVATION_TICKS, MAX_KTHREADS, TEB_SIZE, STACK_CANARY, WAIT_RESULT_NONE};
pub use stack::{AlignedKStack, check_kernel_stack_canary, check_kernel_stack_canary_sized, kernel_stack_canary_addr, spawn_net_kthread, init_ring3_frame};
pub use schedule::{sched_forensic_enable, sched_forensic_verbose_enable, sched_forensic_verbose};
pub use snapshot::{
    kernel_snapshot_dump, kernel_snapshot_into, ProcSnapshot, ProcessSnapshot, ThreadSnapshot,
    MAX_SNAPSHOT_PROCESSES, MAX_SNAPSHOT_THREADS,
};

// ── Preempt-disable for kernel spinlock critical sections ──────────────────
//
// The per-CPU run queues are FIFO and the FS spinlocks (VFS/PAGE_CACHE/
// BLOCK_DEVICES) are not IRQ-safe by themselves. A thread holding one of them
// must not be descheduled by the timer: if it is published `Ready` with a
// Ring-0 frame, the Ring-3 selection paths reject it while every waiter spins
// on the held lock with interrupts disabled — a permanent deadlock (#376).
//
// `with_vfs`/`with_page_cache`/`with_block_devices` bracket their critical
// sections with `preempt_disable()`/`preempt_enable()`; `on_timer_tick` does
// not deschedule a thread while the counter is non-zero.
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
pub static PREEMPT_COUNT: [AtomicU32; crate::arch::x64::cpu_local::MAX_CPUS] =
    [const { AtomicU32::new(0) }; crate::arch::x64::cpu_local::MAX_CPUS];

/// Preempt tracking is only safe once the per-CPU `%gs` area exists. Enabled
/// after SMP/per-CPU bring-up; before that `preempt_disable` is a no-op.
static PREEMPT_TRACKING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn preempt_tracking_enable() {
    PREEMPT_TRACKING.store(true, Ordering::Release);
    // NEODOS-08 (#638): per-CPU identity + preempt tracking are now valid.
    set_phase(BootPhase::SmpReady);
}

// ── Boot-phase readiness (NEODOS-08 / #638) ─────────────────────────────────
/// Explicit boot ordering. Subsystems that depend on a later phase must gate on
/// it via [`require_phase`] instead of silently no-op-ing (the class of
/// timing/partial-init bug behind #474/#482/#488).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum BootPhase {
    /// Before per-CPU `%gs`/KPRCB exists (preempt tracking is a no-op).
    Early = 0,
    /// Per-CPU identity valid and preempt tracking enabled.
    SmpReady = 1,
    /// APs are allowed to run the scheduler.
    ApScheduling = 2,
    /// First Ring-3 hand-off performed.
    Userland = 3,
    /// Steady-state interactive.
    Ready = 4,
}

static BOOT_PHASE: AtomicU8 = AtomicU8::new(BootPhase::Early as u8);
/// Monotonic-transition violations (attempts to go backwards). Must stay 0.
pub static BOOT_PHASE_REGRESSION: AtomicU64 = AtomicU64::new(0);
/// `preempt_disable` used while tracking is off *past* bring-up. Must stay 0.
pub static PREEMPT_USE_TOO_EARLY: AtomicU64 = AtomicU64::new(0);
/// Subsystems used before their required phase. Must stay 0.
pub static READINESS_VIOLATIONS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn phase() -> BootPhase {
    match BOOT_PHASE.load(Ordering::Acquire) {
        0 => BootPhase::Early,
        1 => BootPhase::SmpReady,
        2 => BootPhase::ApScheduling,
        3 => BootPhase::Userland,
        _ => BootPhase::Ready,
    }
}

#[inline]
pub fn phase_at_least(p: BootPhase) -> bool {
    (phase() as u8) >= (p as u8)
}

/// Advance the boot phase. Monotonic: going backwards is a bug and is reported
/// (never silently accepted).
pub fn set_phase(p: BootPhase) {
    let cur = BOOT_PHASE.load(Ordering::Acquire);
    if (p as u8) < cur {
        BOOT_PHASE_REGRESSION.fetch_add(1, Ordering::Relaxed);
        kerror!(LogSubsys::Boot,
            "boot phase regression: {} -> {}", cur, p as u8);
        return;
    }
    if (p as u8) != cur {
        BOOT_PHASE.store(p as u8, Ordering::Release);
        crate::serial_println!("[BOOT_PHASE] -> {:?}", p);
    }
}

/// Require a minimum phase. Records a violation and returns `false` (never
/// silent) when a subsystem is used too early.
pub fn require_phase(p: BootPhase, what: &'static str) -> bool {
    if phase_at_least(p) {
        true
    } else {
        READINESS_VIOLATIONS.fetch_add(1, Ordering::Relaxed);
        kerror!(LogSubsys::Boot,
            "subsystem used before ready: {} requires {:?}, phase={:?}", what, p, phase());
        false
    }
}

#[inline]
fn preempt_tracking_on() -> bool {
    PREEMPT_TRACKING.load(Ordering::Acquire)
}

#[inline]
pub fn preempt_disable() {
    if !preempt_tracking_on() {
        // A no-op preempt_disable past bring-up would silently let the timer
        // deschedule a lock holder (#376). Record the misuse (NEODOS-08 / #638).
        if phase_at_least(BootPhase::SmpReady) {
            PREEMPT_USE_TOO_EARLY.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    if cpu < PREEMPT_COUNT.len() {
        PREEMPT_COUNT[cpu].fetch_add(1, Ordering::AcqRel);
    }
}

#[inline]
pub fn preempt_enable() {
    if !preempt_tracking_on() {
        return;
    }
    let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    if cpu < PREEMPT_COUNT.len() {
        // Saturating: a guard acquired before tracking was enabled (where
        // `preempt_disable` was a no-op) must not underflow the counter and
        // leave this CPU permanently non-preemptible (#902).
        if PREEMPT_COUNT[cpu].load(Ordering::Acquire) > 0 {
            PREEMPT_COUNT[cpu].fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[inline]
pub fn preempt_disabled() -> bool {
    if !preempt_tracking_on() {
        return false;
    }
    let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    cpu < PREEMPT_COUNT.len() && PREEMPT_COUNT[cpu].load(Ordering::Acquire) > 0
}

/// Spinlock that disables scheduler preemption while held.
///
/// Use it for locks reachable from a syscall that runs with IF=0 (`int 0x80`):
/// a plain `spin::Mutex` holder can be descheduled by the timer, leaving the
/// syscall spinning forever on the only vCPU (#917). Unlike [`IrqMutex`] this
/// keeps interrupts enabled, so another CPU can still take IPIs/timers and a
/// cross-CPU holder always makes progress.
///
/// [`IrqMutex`]: crate::hal::irql::IrqMutex
pub struct PreemptMutex<T> {
    inner: spin::Mutex<T>,
}

impl<T> PreemptMutex<T> {
    pub const fn new(val: T) -> Self {
        PreemptMutex { inner: spin::Mutex::new(val) }
    }

    #[inline]
    pub fn lock(&self) -> PreemptMutexGuard<'_, T> {
        preempt_disable();
        let lock = self.inner.lock();
        PreemptMutexGuard { lock: Some(lock) }
    }

    #[inline]
    pub fn try_lock(&self) -> Option<PreemptMutexGuard<'_, T>> {
        preempt_disable();
        match self.inner.try_lock() {
            Some(lock) => Some(PreemptMutexGuard { lock: Some(lock) }),
            None => {
                preempt_enable();
                None
            }
        }
    }
}

/// Guard returned by [`PreemptMutex::lock`]; re-enables preemption on drop.
pub struct PreemptMutexGuard<'a, T: 'a + ?Sized> {
    /// Option so `Drop` can release the spin lock *before* re-enabling
    /// preemption. Re-enabling first left a window where the lock was still
    /// held while `preempt_disabled()` was already false: a timer tick with
    /// `yield_requested` set could switch the kernel worker out mid-guard and
    /// leave a network/KWait lock permanently locked (SMP1 hang).
    lock: Option<spin::MutexGuard<'a, T, spin::relax::Spin>>,
}

impl<'a, T: ?Sized> core::ops::Deref for PreemptMutexGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.lock.as_ref().expect("PreemptMutexGuard released")
    }
}

impl<'a, T: ?Sized> core::ops::DerefMut for PreemptMutexGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.lock.as_mut().expect("PreemptMutexGuard released")
    }
}

impl<'a, T: ?Sized> Drop for PreemptMutexGuard<'a, T> {
    fn drop(&mut self) {
        // Release the spin lock while preemption is still disabled, then allow
        // the scheduler to deschedule this thread.
        drop(self.lock.take());
        preempt_enable();
    }
}


use alloc::boxed::Box;
use alloc::collections::VecDeque;
use crate::id_index::IdIndex;

/// Upper bound on EPROCESS slots (each process owns at least one KTHREAD, so
/// this matches MAX_KTHREADS and keeps both tables and their indexes bounded).
pub const MAX_EPROCESSES: usize = MAX_KTHREADS;

/// IdIndex keys are ID+1 so every u32 ID (including 0) is representable.
#[inline]
fn id_key(id: u32) -> u64 { id as u64 + 1 }
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;
use crate::log::LogSubsys;

/// Panic-safe scheduler identity snapshot (see `Scheduler::panic_snapshot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanicSnapshot {
    pub current_tid: u32,
    pub current_pid: u32,
    pub thread_state: u8,
}

pub struct Scheduler {
    pub eprocesses: Vec<Option<Eprocess>>,
    pub kthreads: Vec<Option<Box<Kthread>>>,
    pub current_tid: u32,
    pub next_pid: u32,
    pub next_tid: u32,
    timer_ticks: u64,
    /// Total schedule decisions (diagnostic counter).  The actual fairness
    /// backstops are the global priority scan (which includes boot/kernel TIDs
    /// even when they are not in a per-CPU run queue) and aging; there is no
    /// magic "every Nth call picks idle" rule (S2 doc-drift fix).
    schedule_count: u64,
    /// NEODOS-05 (#635): `pid -> slot` / `tid -> slot` indexes so
    /// `find_eprocess`/`find_kthread` are O(log n), not O(n). Maintained by the
    /// `put_*`/`clear_*` helpers; `find_*` falls back to a linear scan on an
    /// index miss (e.g. a test or legacy direct write).
    pid_index: IdIndex,
    tid_index: IdIndex,
    /// Threads marked `Terminated` whose kernel stack/slot can only be freed
    /// once no CPU is executing on them (#765). Reaped at the start of a later
    /// `schedule()`, which runs on another thread's stack.
    reap_pending: Vec<u32>,
}

#[allow(unused_macros)]
macro_rules! with_current {
    ($sched:expr, $eproc:ident, $body:block) => {{
        let tid = $sched.current_tid_for_this_cpu();
        let pid = $sched.find_kthread(tid).map(|t| t.pid);
        if let Some(pid) = pid {
            if let Some($eproc) = $sched.find_eprocess_mut(pid) {
                $body
            }
        }
    }};
}

#[allow(clippy::new_without_default)]
impl Scheduler {
    pub fn find_eprocess_mut(&mut self, pid: u32) -> Option<&mut Eprocess> {
        if let Some(idx) = self.pid_index.get(id_key(pid)) {
            if self.eprocesses.get(idx).and_then(|e| e.as_ref()).is_some_and(|ep| ep.pid == pid) {
                return self.eprocesses.get_mut(idx).and_then(|e| e.as_mut());
            }
        }
        self.eprocesses.iter_mut()
            .find(|e| e.as_ref().is_some_and(|ep| ep.pid == pid))
            .and_then(|e| e.as_mut())
    }

    pub fn find_eprocess(&self, pid: u32) -> Option<&Eprocess> {
        if let Some(idx) = self.pid_index.get(id_key(pid)) {
            if let Some(ep) = self.eprocesses.get(idx).and_then(|e| e.as_ref()) {
                if ep.pid == pid { return Some(ep); }
            }
        }
        self.eprocesses.iter()
            .find(|e| e.as_ref().is_some_and(|ep| ep.pid == pid))
            .and_then(|e| e.as_ref())
    }

    pub fn find_kthread_mut(&mut self, tid: u32) -> Option<&mut Kthread> {
        if let Some(idx) = self.tid_index.get(id_key(tid)) {
            if self.kthreads.get(idx).and_then(|t| t.as_ref()).is_some_and(|k| k.tid == tid) {
                return self.kthreads.get_mut(idx).and_then(|t| t.as_mut().map(|k| &mut **k));
            }
        }
        self.kthreads.iter_mut()
            .find(|t| t.as_ref().is_some_and(|k| k.tid == tid))
            .and_then(|t| t.as_mut().map(|k| &mut **k))
    }

    pub fn find_kthread(&self, tid: u32) -> Option<&Kthread> {
        if let Some(idx) = self.tid_index.get(id_key(tid)) {
            if let Some(k) = self.kthreads.get(idx).and_then(|t| t.as_ref()) {
                if k.tid == tid { return Some(k); }
            }
        }
        self.kthreads.iter()
            .find(|t| t.as_ref().is_some_and(|k| k.tid == tid))
            .and_then(|t| t.as_ref().map(|k| &**k))
    }

    /// Collect all TIDs belonging to an EPROCESS.
    pub fn thread_tids_for_pid(&self, pid: u32) -> Vec<u32> {
        self.kthreads.iter()
            .filter_map(|t| {
                if let Some(k) = t {
                    if k.pid == pid { Some(k.tid) } else { None }
                } else { None }
            })
            .collect()
    }

    /// Check if KPRCB current_thread pointer belongs to this Scheduler instance.
    /// Used to distinguish global SCHEDULER vs local test schedulers (F-01).
    fn kprcb_thread_in_self(&self) -> bool {
        if crate::hal::safe::GsBase::read() == 0 { return false; }
        let ptr = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
        if ptr.is_null() { return false; }
        self.kthreads.iter().any(|t| {
            if let Some(k) = t {
                &**k as *const crate::scheduler::Kthread as *const u8 == ptr as *const u8
            } else { false }
        })
    }

    /// NEODOS-02 (#632): record a KPRCB identity fallback. Called when the
    /// per-CPU identity is unavailable while the global scheduler is active
    /// (`ap_sched_active()`), i.e. a production SMP path would otherwise
    /// silently use the shared global `current_tid`. Site-tagged and counted by
    /// `diag::kprcb_fallback_count` so it is never silent.
    #[inline]
    fn note_kprcb_fallback(&self, site: &'static str) {
        let gs = crate::hal::safe::GsBase::read();
        if gs == 0 {
            // Early boot before GS is programmed: no per-CPU identity exists yet.
            return;
        }
        let ptr = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
        crate::scheduler::diag::kprcb_fallback_ev(site, gs, ptr, self.current_tid);
        // NEODOS-02 (#632): in production (AP scheduling active, GS set) the
        // per-CPU KPRCB identity MUST be available. Falling back to the shared
        // global `current_tid` would let two CPUs operate on the same KTHREAD /
        // kernel stack. Fail explicitly (project BUGCHECK convention) instead of
        // corrupting state silently.
        let cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() };
        panic!(
            "BUGCHECK: KPRCB identity unavailable in production (site={} cpu={} gs=0x{:x} cur=0x{:x} global_current_tid={})",
            site, cpu, gs, ptr as u64, self.current_tid
        );
    }

    /// NEODOS-02 (#632): the single source of "current TID on this CPU".
    ///
    /// Prefers the per-CPU KPRCB identity. If it is unavailable while the
    /// global scheduler is active, records the fallback via
    /// [`Self::note_kprcb_fallback`] instead of falling back silently. Local
    /// test schedulers (KPRCB thread not in `self`) intentionally use
    /// `self.current_tid`.
    fn current_tid_checked(&self, site: &'static str) -> u32 {
        if self.kprcb_thread_in_self() {
            if let Some(tid) = crate::arch::x64::cpu_local::try_per_cpu_tid() {
                return tid;
            }
            // If this scheduler claims the KPRCB current-thread identity but the
            // KPRCB read still fails, treat it as a production safety violation:
            // the fallback path is never silent.
            if crate::scheduler::ap_sched_active() {
                self.note_kprcb_fallback(site);
            }
        } else if crate::scheduler::ap_sched_active() {
            self.note_kprcb_fallback(site);
        }
        self.current_tid
    }

    /// NEODOS-02 (#632): per-CPU PID, checked like [`Self::current_tid_checked`].
    fn current_pid_checked(&self, site: &'static str) -> u32 {
        if self.kprcb_thread_in_self() {
            if let Some(pid) = crate::arch::x64::cpu_local::try_per_cpu_pid() {
                return pid;
            }
            if crate::scheduler::ap_sched_active() {
                self.note_kprcb_fallback(site);
            }
        } else if crate::scheduler::ap_sched_active() {
            self.note_kprcb_fallback(site);
        }
        self.find_kthread(self.current_tid).map(|t| t.pid).unwrap_or(0)
    }

    /// F-01: per-CPU view of current PID.
    /// Allocation-free, non-panicking snapshot for the panic path. Reads only
    /// fields protected by the already-held scheduler lock and never goes
    /// through KPRCB validation / fallback panics.
    pub fn panic_snapshot(&self) -> PanicSnapshot {
        let tid = self.current_tid;
        match self.find_kthread(tid) {
            Some(k) => PanicSnapshot { current_tid: tid, current_pid: k.pid, thread_state: k.state.to_u8() },
            None => PanicSnapshot { current_tid: tid, current_pid: 0, thread_state: 0 },
        }
    }

    pub fn current_pid(&self) -> u32 {
        self.current_pid_checked("current_pid")
    }

    /// F-01: per-CPU helper to get current TID for THIS CPU.
    pub fn current_tid_for_this_cpu(&self) -> u32 {
        self.current_tid_checked("current_tid_for_this_cpu")
    }

    /// Physical CR3 root for `pid`: the process's private root when it owns one,
    /// otherwise the shared kernel root (idle/kernel threads).
    pub fn address_space_root_for_pid(&self, pid: u32) -> u64 {
        if pid == 0 {
            return crate::arch::x64::paging::kernel_pml4();
        }
        self.find_eprocess(pid)
            .map(|ep| ep.address_space.root)
            .filter(|r| *r != 0)
            .unwrap_or_else(crate::arch::x64::paging::kernel_pml4)
    }

    /// True when this process has a private address-space root.
    pub fn eprocess_has_root(&self, pid: u32) -> bool {
        self.find_eprocess(pid)
            .map(|ep| ep.address_space.root != 0)
            .unwrap_or(false)
    }

    pub fn current_eprocess_mut(&mut self) -> Option<&mut Eprocess> {
        let tid = self.current_tid_checked("current_eprocess_mut");
        let pid = self.find_kthread(tid).map(|t| t.pid)?;
        self.find_eprocess_mut(pid)
    }

    pub fn current_kthread_mut(&mut self) -> Option<&mut Kthread> {
        let tid = self.current_tid_checked("current_kthread_mut");
        self.find_kthread_mut(tid)
    }

    pub fn current_eprocess(&self) -> Option<&Eprocess> {
        let tid = self.current_tid_checked("current_eprocess");
        let pid = self.find_kthread(tid).map(|t| t.pid)?;
        self.find_eprocess(pid)
    }

    // ── Construction ──
    pub fn new() -> Self {
        unsafe {
            if crate::arch::x64::cpu_local::KPRCB_PAGES[0] != 0 {
                crate::arch::x64::cpu_local::cpu_run_queue_mut(0).clear();
            }
        }
        crate::scheduler::queue::reset_deferred_ready_for_new_scheduler();
        let mut eprocesses = Vec::with_capacity(32);
        let mut kthreads = Vec::with_capacity(64);

        // Boot EPROCESS (PID 0) + boot KTHREAD (TID 0)
        // The boot thread is the initial execution context (rust_start).
        // It starts Running because it IS already executing on the BSP
        // stack — it does not need a saved iretq frame for first entry.
        // The scheduler will save its context when the first timer IRQ
        // preempts it, and restore it when switching back.
        //
        // kernel_stack_top is set to a non-zero sentinel so that the
        // timer handler never loads RSP0=0 when switching back to boot.
        // If RSP0=0, the very next Ring-3→Ring-0 interrupt triple-faults
        // because the CPU cannot push the exception frame at address 0.
        // TID 0 never actually uses this address as a kernel stack (it
        // runs on the BSP stack), so the exact value is irrelevant as
        // long as it is a valid, mapped address != 0.
        let boot_ks_top = crate::hal::bootstrap_stack_top();
        // Register the reserved BSP bootstrap stack range so panic stack reads
        // are positively verified across the full boot/test call depth.
        let _ = crate::scheduler::stack::register_live_stack(
            crate::scheduler::stack::BOOT_STACK_TOP
                - crate::scheduler::stack::BOOT_STACK_REGION_SIZE as u64,
            crate::scheduler::stack::BOOT_STACK_TOP,
        );
        let boot_eproc = Eprocess::new_kernel(0);
        let boot_thread = Kthread {
            rax: 0, rbx: 0, rcx: 0, rdx: 0,
            rsi: 0, rdi: 0, r8: 0, r9: 0,
            r10: 0, r11: 0, r12: 0, r13: 0,
            r14: 0, r15: 0, rbp: 0,
            rsp: boot_ks_top,
            rip: 0,
            rflags: 0x202,
            fx: crate::arch::x64::fpu::FxArea::initial(),
            tid: BOOT_TID,
            pid: 0,
            state: ThreadState::Running,
            cpu_ticks: 0,
            cpu_time: 0,
            cpu_time_base: Kthread::CPU_TIME_UNSET,
            waiting_for: None,
            wait_generation: 0,
            wait_event_ob: core::sync::atomic::AtomicU64::new(0),
            wait_wake_magic: core::sync::atomic::AtomicU64::new(0),
            execution_stopped: false,
            priority: PRIORITY_NORMAL,
            base_priority: PRIORITY_NORMAL,
            time_slice_remaining: TIME_SLICES[PRIORITY_NORMAL as usize],
            ticks_since_scheduled: 0,
            kernel_stack_top: boot_ks_top,
            // Boot runs on the bootstrap stack, not a scheduler-managed one.
            // The canary is never checked for TID 0 (`check_kernel_stack_canary`
            // returns early for ks_top==0, and boot is excluded from dispatch).
            kernel_stack_size: KERNEL_STACK_SIZE,
            kernel_stack: None,
            teb_base: 0,
            cpu: 0,
            obj_id: None,
            kernel_apc_queue: VecDeque::new(),
            user_apc_queue: VecDeque::new(),
            apc_pending: false,
            is_idle: false,
            is_kernel: true,
            yield_requested: false,
            run_queue_deferred: core::sync::atomic::AtomicBool::new(false),
            timed_out: core::sync::atomic::AtomicBool::new(false),
            wait_timeout_result: core::sync::atomic::AtomicU64::new(WAIT_RESULT_NONE),
            name: KernelName::from_str("boot"),
        };
        eprocesses.push(Some(boot_eproc));
        kthreads.push(Some(Box::new(boot_thread)));

        // Idle KTHREAD (TID 1) — runs the halt loop when nothing else is Ready.
        // Shares the PID 0 EPROCESS (no separate address space needed for idle).
        //
        // #348: the idle stack is only `IDLE_STACK_SIZE` (4 KiB), and its real
        // owned span starts at the `IDLE_STACK` symbol. Initialize its canary
        // here and give the Kthread the *exact* owned size so the canary checker
        // inspects the idle stack bottom (not `ks_top - KERNEL_STACK_SIZE`).
        unsafe { crate::scheduler::stack::init_idle_stack_canary(); }
        let idle_stack_base = unsafe {
            crate::scheduler::stack::IDLE_STACK.as_ptr() as u64
        };
        let idle_stack_top = idle_stack_base
            + crate::scheduler::stack::IDLE_STACK_SIZE as u64;
        let _ = crate::scheduler::stack::register_live_stack(idle_stack_base, idle_stack_top);
        let idle_thread = Kthread::new_idle(
            IDLE_TID, 0,
            crate::scheduler::stack::idle_task as *const () as u64,
            idle_stack_top,
        );
        {
            // Phase 14-A: per-CPU idle names ("idle/0"), bounded.
            let mut mut_idle = idle_thread;
            mut_idle.kernel_stack_size = crate::scheduler::stack::IDLE_STACK_SIZE;
            let mut n = KernelName::from_str("idle/");
            n.push_u32(0);
            mut_idle.name = n;
            kthreads.push(Some(Box::new(mut_idle)));
        }

        let mut sched = Scheduler {
            eprocesses,
            kthreads,
            current_tid: BOOT_TID,
            next_pid: 1,
            next_tid: 2,
            timer_ticks: 0,
            schedule_count: 0,
            pid_index: IdIndex::new(),
            tid_index: IdIndex::new(),
            reap_pending: Vec::new(),
        };
        // Seed indexes for the boot EPROCESS/KTHREAD (slot 0) and idle thread
        // (slot 1) so every live object is authoritatively indexed from start.
        sched.pid_index.insert(id_key(0), 0);
        sched.tid_index.insert(id_key(BOOT_TID), 0);
        sched.tid_index.insert(id_key(IDLE_TID), 1);
        sched
    }

    /// NEODOS-05 (#635): slot writers that keep the id indexes consistent.
    pub(crate) fn put_kthread(&mut self, slot: usize, k: Box<Kthread>) {
        let tid = k.tid;
        if let Some(old) = self.kthreads.get(slot).and_then(|s| s.as_ref()) {
            if old.tid != tid {
                self.tid_index.remove(id_key(old.tid));
            }
        }
        if let Some(prev) = self.tid_index.get(id_key(tid)) {
            if prev != slot {
                self.tid_index.remove(id_key(tid));
            }
        }
        if self.kthreads.len() <= slot { self.kthreads.resize_with(slot + 1, || None); }
        self.kthreads[slot] = Some(k);
        self.tid_index.insert(id_key(tid), slot);
    }
    pub(crate) fn clear_kthread_slot(&mut self, slot: usize) {
        if let Some(k) = self.kthreads.get_mut(slot).and_then(|s| s.take()) {
            crate::scheduler::queue::clear_deferred_ready(&k);
            if self.tid_index.get(id_key(k.tid)) == Some(slot) {
                self.tid_index.remove(id_key(k.tid));
            }
        }
    }
    pub(crate) fn put_eprocess(&mut self, slot: usize, ep: Eprocess) {
        let pid = ep.pid;
        if let Some(old) = self.eprocesses.get(slot).and_then(|s| s.as_ref()) {
            if old.pid != pid {
                self.pid_index.remove(id_key(old.pid));
            }
        }
        if let Some(prev) = self.pid_index.get(id_key(pid)) {
            if prev != slot {
                self.pid_index.remove(id_key(pid));
            }
        }
        if self.eprocesses.len() <= slot { self.eprocesses.resize_with(slot + 1, || None); }
        self.eprocesses[slot] = Some(ep);
        self.pid_index.insert(id_key(pid), slot);
    }
    pub(crate) fn clear_eprocess_slot(&mut self, slot: usize) {
        if let Some(ep) = self.eprocesses.get_mut(slot).and_then(|s| s.take()) {
            if self.pid_index.get(id_key(ep.pid)) == Some(slot) {
                self.pid_index.remove(id_key(ep.pid));
            }
        }
    }
    pub fn has_non_idle_processes(&self) -> bool {
        self.eprocesses.iter().skip(1).any(|e| e.is_some())
    }

    pub fn has_non_idle_threads(&self) -> bool {
        self.kthreads.iter().any(|t| {
            t.as_ref().is_some_and(|k| {
                !k.is_idle &&
                k.state != ThreadState::Terminated &&
                k.state != ThreadState::Suspended
            })
        })
    }

}

/// Explicit one-time scheduler singleton.
///
/// `spin::Once` publishes the value only after `Scheduler::new()` has returned
/// and the `Once` status is `Complete`; `get()` never initializes and never
/// blocks. The panic path uses `get()` + `try_lock()` so it can neither trigger
/// lazy allocation nor spin behind an in-progress initializer on another CPU.
static SCHEDULER: spin::Once<Mutex<Scheduler>> = spin::Once::new();

// ── Deferred wait-abort delivery (object destruction under SCHEDULER lock) ──
//
// Destroying a dispatcher object (Timer/Semaphore) may happen while the caller
// already holds the global scheduler lock (process teardown closes Ob handles
// through `free_eprocess_resources`). Re-acquiring SCHEDULER there would
// self-deadlock, while skipping the wake would leave a waiter parked forever
// (or let a recycled object id satisfy a stale waiter). Bound the obligation
// in a fixed-size queue (no allocation in IRQ/teardown) and drain it from
// every scheduler/timer pass, where the scheduler lock is already held.
#[derive(Clone, Copy)]
struct DeferredWake {
    magic: u64,
    result: u64,
}

const DEFERRED_WAKE_CAP: usize = MAX_KTHREADS;

struct DeferredWakes {
    entries: [DeferredWake; DEFERRED_WAKE_CAP],
    head: usize,
    len: usize,
    /// Set when a distinct obligation could not fit in the fixed ring. The
    /// obligation is NOT lost: the drain path reconciles every blocked waiter
    /// against the authoritative dispatcher-object liveness tables.
    overflow: bool,
    /// Set when an evicted obligation was a normal wake (not an abort). The
    /// drain path conservatively re-signals all blocked socket waiters, whose
    /// readiness checks are level-triggered.
    overflow_normal: bool,
    overflow_events: u64,
}

impl DeferredWakes {
    const fn new() -> Self {
        Self {
            entries: [DeferredWake { magic: 0, result: 0 }; DEFERRED_WAKE_CAP],
            head: 0,
            len: 0,
            overflow: false,
            overflow_normal: false,
            overflow_events: 0,
        }
    }

    fn push(&mut self, magic: u64, result: u64) {
        // Coalesce repeated obligations for the same dispatcher object: one
        // abort scan per magic is sufficient and keeps no-waiter churn from
        // consuming ring capacity. An error abort always dominates an earlier
        // normal wake (e.g. readiness then destruction before drain); keep the
        // first abort result otherwise.
        for i in 0..self.len {
            let idx = (self.head + i) % DEFERRED_WAKE_CAP;
            if self.entries[idx].magic == magic {
                if result != WAIT_RESULT_NONE
                    && self.entries[idx].result == WAIT_RESULT_NONE
                {
                    self.entries[idx].result = result;
                }
                return;
            }
        }
        if self.len >= DEFERRED_WAKE_CAP {
            self.overflow_events += 1;
            if !self.overflow {
                crate::raw_serial_println!(
                    "[SCHED] deferred wake ring saturated (cap={}); draining via liveness reconciliation",
                    DEFERRED_WAKE_CAP);
            }
            self.overflow = true;
            if result == crate::scheduler::WAIT_RESULT_NONE {
                self.overflow_normal = true;
            }
            return;
        }
        let idx = (self.head + self.len) % DEFERRED_WAKE_CAP;
        self.entries[idx] = DeferredWake { magic, result };
        self.len += 1;
    }

    fn pop(&mut self) -> Option<DeferredWake> {
        if self.len == 0 {
            return None;
        }
        let e = self.entries[self.head];
        self.head = (self.head + 1) % DEFERRED_WAKE_CAP;
        self.len -= 1;
        Some(e)
    }

    fn take_overflow(&mut self) -> (bool, bool) {
        (
            core::mem::replace(&mut self.overflow, false),
            core::mem::replace(&mut self.overflow_normal, false),
        )
    }

    fn is_empty(&self) -> bool { self.len == 0 && !self.overflow && !self.overflow_normal }
}

static DEFERRED_WAKES: crate::hal::x64::irql::IfMutex<DeferredWakes> =
    crate::hal::x64::irql::IfMutex::new(DeferredWakes::new());

const DEFERRED_EVENT_ABORT_CAP: usize = 64;
#[derive(Clone, Copy)]
struct DeferredEventAbort { magic: u64, ob_id: u64, result: u64 }
struct DeferredEventAborts {
    entries: [DeferredEventAbort; DEFERRED_EVENT_ABORT_CAP],
    head: usize,
    len: usize,
    overflow: bool,
}
impl DeferredEventAborts {
    const fn new() -> Self {
        Self {
            entries: [DeferredEventAbort { magic: 0, ob_id: 0, result: 0 }; DEFERRED_EVENT_ABORT_CAP],
            head: 0, len: 0, overflow: false,
        }
    }
    fn push(&mut self, ob_id: u64, magic: u64, result: u64) {
        for i in 0..self.len {
            let idx = (self.head + i) % DEFERRED_EVENT_ABORT_CAP;
            if self.entries[idx].magic == magic && self.entries[idx].ob_id == ob_id {
                return;
            }
        }
        if self.len >= DEFERRED_EVENT_ABORT_CAP {
            self.overflow = true;
            return;
        }
        let idx = (self.head + self.len) % DEFERRED_EVENT_ABORT_CAP;
        self.entries[idx] = DeferredEventAbort { magic, ob_id, result };
        self.len += 1;
    }
    fn pop(&mut self) -> Option<DeferredEventAbort> {
        if self.len == 0 { return None; }
        let e = self.entries[self.head];
        self.head = (self.head + 1) % DEFERRED_EVENT_ABORT_CAP;
        self.len -= 1;
        Some(e)
    }
    fn is_empty(&self) -> bool { self.len == 0 && !self.overflow }
}
static DEFERRED_EVENT_ABORTS: crate::hal::x64::irql::IfMutex<DeferredEventAborts> =
    crate::hal::x64::irql::IfMutex::new(DeferredEventAborts::new());

pub(crate) fn defer_event_abort(ob_id: u64, magic: u64, result: u64) {
    DEFERRED_EVENT_ABORTS.lock().push(ob_id, magic, result);
}

pub(crate) fn pop_deferred_event_abort() -> Option<(u64, u64, u64)> {
    DEFERRED_EVENT_ABORTS.lock().pop().map(|e| (e.ob_id, e.magic, e.result))
}

pub(crate) fn take_deferred_event_abort_overflow() -> bool {
    let mut q = DEFERRED_EVENT_ABORTS.lock();
    core::mem::replace(&mut q.overflow, false)
}

/// Enqueue a wait-abort notification (destroyed dispatcher object). Safe from
/// IRQ/teardown context: never blocks on SCHEDULER and allocates nothing.
pub(crate) fn defer_wait_abort(magic: u64, result: u64) {
    DEFERRED_WAKES.lock().push(magic, result);
}

/// Wake blocked waiters for a destroyed object now when the scheduler lock is
/// uncontended; otherwise record a deferred abort. The scheduler lock may be
/// held by this CPU, so only `try_lock` is attempted.
pub(crate) fn abort_or_defer_wait(magic: u64, result: u64) {
    let old_irql = unsafe { crate::hal::x64::irql::raise_irql(crate::hal::x64::irql::DISPATCH_LEVEL) };
    if let Some(mut sched) = current_scheduler().try_lock() {
        sched.abort_blocked_on_magic(magic, result);
        drop(sched);
        unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
    } else {
        unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
        defer_wait_abort(magic, result);
    }
}

pub(crate) fn bind_current_event_wait(ob_id: u64) {
    let old_irql = unsafe { crate::hal::x64::irql::raise_irql(crate::hal::x64::irql::DISPATCH_LEVEL) };
    if let Some(mut sched) = Some(current_scheduler().lock()) {
        let tid = sched.current_tid_for_this_cpu();
        if let Some(k) = sched.find_kthread_mut(tid) {
            k.wait_event_ob.store(ob_id, core::sync::atomic::Ordering::Release);
        }
    }
    unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
}

pub(crate) fn clear_current_event_wait() {
    let old_irql = unsafe { crate::hal::x64::irql::raise_irql(crate::hal::x64::irql::DISPATCH_LEVEL) };
    {
        let mut sched = current_scheduler().lock();
        let tid = sched.current_tid_for_this_cpu();
        if let Some(k) = sched.find_kthread_mut(tid) {
            k.wait_event_ob.store(0, core::sync::atomic::Ordering::Release);
        }
    }
    unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
}

pub(crate) fn abort_event_waiters_for_ob(ob_id: u64, magic: u64, result: u64) -> Option<bool> {
    let old_irql = unsafe { crate::hal::x64::irql::raise_irql(crate::hal::x64::irql::DISPATCH_LEVEL) };
    if let Some(mut sched) = current_scheduler().try_lock() {
        let matched = sched.abort_blocked_event_ob(magic, ob_id, result);
        drop(sched);
        unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
        Some(matched)
    } else {
        unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
        None
    }
}

pub(crate) fn abort_current_waiter(result: u64) {
    let old_irql = unsafe { crate::hal::x64::irql::raise_irql(crate::hal::x64::irql::DISPATCH_LEVEL) };
    {
        let mut sched = current_scheduler().lock();
        let tid = sched.current_tid_for_this_cpu();
        let _ = sched.abort_current_blocked(tid, result);
    }
    unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
}

/// Normal wake when the scheduler lock is uncontended, otherwise defer a
/// normal-wake obligation (`WAIT_RESULT_NONE` sentinel) without blocking.
/// Safe from object destruction or paths that may already hold SCHEDULER.
pub(crate) fn wake_or_defer_magic(magic: u64) {
    let old_irql = unsafe { crate::hal::x64::irql::raise_irql(crate::hal::x64::irql::DISPATCH_LEVEL) };
    if let Some(mut sched) = current_scheduler().try_lock() {
        sched.wake_blocked_on_magic(magic);
        drop(sched);
        unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
    } else {
        unsafe { crate::hal::x64::irql::lower_irql(old_irql) };
        defer_wait_abort(magic, WAIT_RESULT_NONE);
    }
}

pub(crate) fn deferred_wakes_pending() -> bool {
    !DEFERRED_WAKES.lock().is_empty()
        || !DEFERRED_EVENT_ABORTS.lock().is_empty()
}

#[doc(hidden)]
pub(crate) fn deferred_wake_overflow_stats() -> (bool, u64) {
    let q = DEFERRED_WAKES.lock();
    (q.overflow, q.overflow_events)
}

#[doc(hidden)]
pub(crate) fn deferred_wake_fill_for_test(base_magic: u64, count: usize) {
    let mut q = DEFERRED_WAKES.lock();
    for i in 0..count {
        q.push(base_magic.wrapping_add(i as u64), 0);
    }
}

/// Whether the scheduler singleton is already completely constructed.
/// Allocation-free, non-blocking and safe in panic/early-boot paths.
pub fn is_initialized() -> bool {
    SCHEDULER.get().is_some()
}

/// Best-effort scheduler lock for panic/forensic paths: never triggers lazy
/// initialization and only uses `try_lock` so it cannot deadlock on another
/// CPU holding the scheduler lock.
pub fn try_lock_for_panic() -> Option<spin::MutexGuard<'static, Scheduler, spin::relax::Spin>> {
    SCHEDULER.get()?.try_lock()
}

/// True when any live process holds an open handle on `drive`.
pub fn drive_has_open_handles(drive: u8) -> bool {
    // May be called from normal kernel/FS context with interrupts enabled.
    // Disable interrupts around SCHEDULER so a timer IRQ can never re-enter
    // the non-reentrant scheduler mutex on the same CPU.
    crate::hal::without_interrupts(|| {
        let sched = current_scheduler();
        let sched = sched.lock();
        sched
            .eprocesses
            .iter()
            .flatten()
            .any(|ep| ep.handle_table.any_on_drive(drive))
    })
}

pub fn current_scheduler() -> &'static Mutex<Scheduler> {
    SCHEDULER.call_once(|| Mutex::new(Scheduler::new()))
}

// ── SMP test isolation ──
// When true, AP work-stealing and timer preemption are paused
// so that k18/k19 tests can manipulate global runqueues without
// concurrent AP interference. Set by the test harness.
pub(crate) static SCHED_TEST_MODE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Phase 13: APs enter the scheduler only after the BSP has finished the boot
/// test suite (set by `main.rs`), keeping the suite deterministic. This is a
/// bring-up gate, not a scheduling workaround: no thread is forced, no runqueue
/// is drained, no extra yield is injected.
static AP_SCHED_ACTIVE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Whether APs are allowed to run the scheduler.
pub fn ap_sched_active() -> bool {
    AP_SCHED_ACTIVE.load(core::sync::atomic::Ordering::Acquire)
}

/// Enable/disable AP scheduling. Must only be toggled by the BSP.
pub fn set_ap_sched_active(v: bool) {
    if v {
        // NEODOS-08 (#638): AP scheduling requires per-CPU bring-up done.
        require_phase(BootPhase::SmpReady, "ap_sched_active");
    }
    AP_SCHED_ACTIVE.store(v, core::sync::atomic::Ordering::Release);
    if v {
        set_phase(BootPhase::ApScheduling);
    }
}

/// Establish the BSP's per-CPU identity (KPRCB.current_thread = boot thread)
/// once GS is programmed. Without this, CPU0's KPRCB thread stays null and
/// `current_tid_for_this_cpu()` falls back to the global `current_tid`, which
/// APs also write — breaking Rule 6.1.5. No-op before GS is set.
pub fn sync_bsp_identity() {
    if crate::hal::safe::GsBase::read() == 0 {
        return;
    }
    crate::hal::without_interrupts(|| {
        let s = current_scheduler();
        let lock = s.lock();
        if let Some(k) = lock.find_kthread(BOOT_TID) {
            let ptr = k as *const Kthread as *mut Kthread;
            unsafe {
                crate::arch::x64::cpu_local::sync_per_cpu_current(ptr, k.pid);
            }
        }
    });
}

/// Phase 7 diagnostic: dump every KTHREAD (tid/pid/state/cpu/rsp) plus each
/// per-CPU runqueue's TIDs. Read-only, used by Ctrl+Alt+V / syscall 99 to
/// localize a consumer that never wakes. No scheduler behavior change.
pub fn sched_dump() {
    // Diagnostic may be invoked from IRQ/Ctrl+Alt+V context: mask interrupts
    // while taking the non-reentrant scheduler lock. Stay allocation-free
    // because this path can run in IRQ context.
    crate::hal::without_interrupts(|| {
        let s = current_scheduler().lock();
        crate::serial_println!("[SCHED_DUMP] current_tid={} next_tid={} schedule_count={}",
            s.current_tid, s.next_tid, s.schedule_count);
        for k_opt in s.kthreads.iter() {
            if let Some(k) = k_opt {
                let st = match k.state {
                    ThreadState::Ready => "READY",
                    ThreadState::Running => "RUNNING",
                    ThreadState::Blocked { .. } => "BLOCKED",
                    ThreadState::Suspended => "SUSPENDED",
                    ThreadState::Terminated => "TERMINATED",
                };
                crate::serial_println!("[SCHED_DUMP] tid={} pid={} state={} cpu={} prio={} rsp=0x{:x} wait={:?}",
                    k.tid, k.pid, st, k.cpu, k.priority, k.rsp, k.waiting_for);
            }
        }
    });
    // Best-effort lock-free read: this diagnostic is called from IRQ context
    // (Ctrl+Alt+V) and MUST NOT spin on RUNQUEUE_LOCKS held by the interrupted
    // context (self-deadlock). try_lock and skip if busy.
    for cpu in 0..crate::arch::x64::cpu_local::MAX_CPUS {
        let kprcb = unsafe { crate::arch::x64::cpu_local::KPRCB_PAGES[cpu] };
        if kprcb == 0 { continue; }
        let guard = crate::arch::x64::cpu_local::RUNQUEUE_LOCKS[cpu].try_lock();
        if guard.is_none() {
            crate::serial_println!("[SCHED_DUMP] cpu={} runqueue=BUSY (lock held by interrupted ctx)", cpu);
            continue;
        }
        let rq = unsafe {
            &*((kprcb + crate::arch::x64::cpu_local::OFFSET_RUN_QUEUE as u64)
                as *const crate::arch::x64::cpu_local::CpuRunQueue)
        };
        let v = rq.entries_vec();
        crate::serial_println!("[SCHED_DUMP] cpu={} runqueue_tids={:?} count={}", cpu, v, rq.count);
        drop(guard);
    }
}



/// Phase 13 evidence: dump each online CPU's KPRCB current identity and its
/// run queue length. One-shot diagnostic (not a hot path).
pub fn dump_per_cpu_current() {
    for cpu in 0..crate::arch::x64::cpu_local::MAX_CPUS {
        if !crate::arch::x64::cpu_local::cpu_is_online(cpu) {
            continue;
        }
        let kprcb = unsafe { crate::arch::x64::cpu_local::KPRCB_PAGES[cpu] };
        if kprcb == 0 { continue; }
        let cur_ptr = unsafe {
            core::ptr::read_volatile(
                (kprcb + crate::arch::x64::cpu_local::OFFSET_CURRENT_THREAD as u64) as *const u64
            )
        };
        let cur_pid = unsafe {
            core::ptr::read_volatile(
                (kprcb + crate::arch::x64::cpu_local::OFFSET_CURRENT_PID as u64) as *const u32
            )
        };
        let idle = unsafe {
            core::ptr::read_volatile(
                (kprcb + crate::arch::x64::cpu_local::OFFSET_IDLE as u64) as *const u8
            )
        };
        let tid = if cur_ptr == 0 { 0 } else {
            unsafe { (*(cur_ptr as *const Kthread)).tid }
        };
        let name: &str = if cur_ptr == 0 { "" } else {
            unsafe { (*(cur_ptr as *const Kthread)).name() }
        };
        let qlen = crate::arch::x64::cpu_local::with_runqueue(cpu, |rq| rq.len() as usize);
        crate::serial_println!(
            "[AP_EVIDENCE] cpu={} kprcb=0x{:x} current_tid={} current_pid={} name={} idle={} qlen={}",
            cpu, kprcb, tid, cur_pid, name, idle, qlen);
    }
    // Phase 13-A.3 forensics: candidate deferrals vs escaped I-RUNREADY events.
    let (rejected, ready_while_running, stale_rsp_dispatch, stack_conflict) =
        schedule::sched_ready_guard_stats();
    crate::serial_println!(
        "[READY_GUARD_STATS] rejected={} ready_while_running={} stale_rsp_dispatch={} stack_ownership_conflict={}",
        rejected, ready_while_running, stale_rsp_dispatch, stack_conflict);
    crate::serial_println!(
        "[IRETQ_AUDIT] checked={} bad={}",
        crate::scheduler::diag::iretq::IRETQ_CHECKED.load(core::sync::atomic::Ordering::Relaxed),
        crate::scheduler::diag::iretq::IRETQ_BAD_COUNT.load(core::sync::atomic::Ordering::Relaxed));
    // Phase 14-B: explicit process/thread snapshot for this SMP evidence dump.
    snapshot::kernel_snapshot_dump();
}

/// Recycle a terminated EPROCESS. External resources are released here
/// (idempotently) if the caller has not already done so.
pub fn cleanup_terminated_process(pid: u32) {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    {
        let mut sched = current_scheduler().lock();
        if crate::arch::x64::cpu_local::is_pid_running_on_any_cpu(pid) {
            // F-02-B: the pid still has a thread executing on some CPU (SMP).
            // Do not drop its kernel stack now; defer reclaim to the reaper.
            crate::scheduler::lifecycle::defer_reap_with_scheduler(&mut *sched, pid);
        } else if sched.recycle_terminated(pid) {
            // Direct recycle succeeded: remove the queued obligation so the
            // reaper does not count a valid reclamation as a stale zombie.
            crate::scheduler::lifecycle::zombie_remove_recycled(pid);
        } else if sched.find_eprocess(pid).is_some() {
            // Failed (active root): keep an explicit retry obligation.
            crate::scheduler::lifecycle::defer_reap_with_scheduler(&mut *sched, pid);
        }
    }
    unsafe { crate::hal::irql::lower_irql(old_irql) };
}

/// Get current thread's EPROCESS CWD.
pub fn get_current_cwd() -> (u8, String) {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let lock = current_scheduler().lock();
    let result = if let Some(ep) = lock.current_eprocess() {
        (ep.cwd_drive, ep.cwd_path.clone())
    } else {
        (2, String::from("\\"))
    };
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn set_current_cwd(drive: u8, path: &str) {
    let current_pid = current_pid();
    let _ = set_cwd_for_pid(current_pid, drive, path);
}

pub fn set_cwd_for_pid(pid: u32, drive: u8, path: &str) -> bool {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let mut lock = current_scheduler().lock();
    let result = if let Some(ep) = lock.find_eprocess_mut(pid) {
        ep.cwd_drive = drive;
        ep.cwd_path = path.to_string();
        true
    } else {
        false
    };
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn current_process_heap_range() -> (u64, u64) {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let lock = current_scheduler().lock();
    let result = if let Some(ep) = lock.current_eprocess() {
        (ep.heap_base, ep.heap_break)
    } else {
        (0, 0)
    };
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn current_vt_num() -> u8 {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let lock = current_scheduler().lock();
    let result = if let Some(ep) = lock.current_eprocess() { ep.vt_num } else { 0 };
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn set_current_heap_break(new_break: u64) {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let mut lock = current_scheduler().lock();
    if let Some(ep) = lock.current_eprocess_mut() {
        ep.heap_break = new_break;
    }
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
}

pub fn current_process_mmap_regions() -> Vec<MmapRegion> {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let lock = current_scheduler().lock();
    let result = if let Some(ep) = lock.current_eprocess() {
        ep.mmap_regions.clone()
    } else {
        Vec::new()
    };
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn add_current_mmap_region(region: MmapRegion) -> Option<u64> {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let mut lock = current_scheduler().lock();
    let _mem_guard = crate::syscall::util::USER_MEMORY_LOCK.lock();
    let result = if let Some(ep) = lock.current_eprocess_mut() {
        // #763: the scheduler owns base assignment; a caller-supplied base of 0
        // means "pick the next free page inside the mmap window".
        ep.mmap_add(region)
    } else {
        None
    };
    drop(_mem_guard);
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn remove_current_mmap_region(base: u64) -> Option<MmapRegion> {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let mut lock = current_scheduler().lock();
    let _mem_guard = crate::syscall::util::USER_MEMORY_LOCK.lock();
    let result = if let Some(ep) = lock.current_eprocess_mut() {
        // Display surfaces own their VMA and are freed through DisplayFreeBuffer
        // or process exit, never a generic munmap (#465).
        if ep
            .mmap_regions
            .iter()
            .any(|r| r.base == base && r.flags & MMAP_FLAG_DISPLAY != 0)
        {
            None
        } else {
            ep.mmap_remove(base)
        }
    } else {
        None
    };
    drop(_mem_guard);
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

/// Remove a VMA and unmap/free its owned pages under SCHEDULER +
/// USER_MEMORY_LOCK. `allow_display` gates display-owned VMAs so normal munmap
/// cannot reach them; display free/rollback passes true.
pub fn free_current_mmap_region(base: u64, allow_display: bool) -> Option<MmapRegion> {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let mut lock = current_scheduler().lock();
    let _mem_guard = crate::syscall::util::USER_MEMORY_LOCK.lock();
    let result = if let Some(ep) = lock.current_eprocess_mut() {
        let idx = ep.mmap_regions.iter().position(|r| {
            r.base == base && (allow_display || r.flags & MMAP_FLAG_DISPLAY == 0)
        });
        idx.map(|i| {
            let region = ep.mmap_regions.remove(i);
            if ep.mmap_next == region.base.saturating_add(region.len) {
                ep.mmap_next = region.base;
            }
            region
        })
    } else {
        None
    };
    if let Some(region) = result {
        crate::arch::x64::paging::mmap_free_range(region.base, region.base + region.len);
    }
    drop(_mem_guard);
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn free_current_mmap_pages(base: u64, len: u64) {
    crate::arch::x64::paging::mmap_free_range(base, base + len);
}

/// Find a thread's TEB base address.
pub fn current_teb_base() -> u64 {
    // Prefer this CPU's KPRCB identity. Do not fall back to the global
    // current_tid when per-CPU identity exists: kernel/idle threads legitimately
    // have teb_base == 0, and falling back could return another CPU's user TEB.
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let result = {
        let lock = current_scheduler().lock();
        if let Some(tid) = crate::arch::x64::cpu_local::try_per_cpu_tid() {
            lock.find_kthread(tid).map(|k| k.teb_base).unwrap_or(0)
        } else {
            lock.find_kthread(lock.current_tid).map(|k| k.teb_base).unwrap_or(0)
        }
    };
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

// ── Convenience: current PID/TID (F-01: per-CPU via KPRCB, fallback to global) ──

pub fn current_pid() -> u32 {
    if let Some(pid) = crate::arch::x64::cpu_local::try_per_cpu_pid() {
        return pid;
    }
    if !is_initialized() {
        return 0;
    }
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let lock = current_scheduler().lock();
    let result = lock.current_pid();
    drop(lock);
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

pub fn current_tid() -> u32 {
    if let Some(tid) = crate::arch::x64::cpu_local::try_per_cpu_tid() {
        return tid;
    }
    if !is_initialized() {
        return 0;
    }
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let result = current_scheduler().lock().current_tid;
    unsafe { crate::hal::irql::lower_irql(old_irql) };
    result
}

/// Yield execution of current thread cooperatively back to the scheduler.
///
/// Phase 13-A: This does **not** mark the thread Ready nor enqueue it. A
/// running thread's `rsp` still points at a stale/initial frame, so exposing it
/// as dispatchable would let another CPU run it concurrently on the same kernel
/// stack (the AP `iretq` GPF). Instead we record the yield intent; the next
/// timer/syscall switch-out saves `rsp` and only then publishes it as Ready.
pub fn yield_current_thread() {
    crate::hal::without_interrupts(|| {
        let s = current_scheduler();
        let mut lock = s.lock();
        let tid = lock.current_tid_for_this_cpu();
        if tid > 0 {
            if let Some(k) = lock.current_kthread_mut() {
                k.yield_requested = true;
            }
        }
        // Signal reschedule so the yield is not a no-op.
        // Without this, kernel threads (notably netd) set state=Ready but
        // continue running until the next timer tick catches them in
        // Running state.  On a busy system this can starve other threads.
        crate::syscall::set_need_resched();
    });
}

/// For thread_join: block current thread until target TID terminates (via KWait, OB-031).
pub fn block_current_for_thread(tid: u32) {
    crate::kwait::kwait_block(crate::kwait::WaitReason::ThreadJoin { tid });
}

/// Wake a thread blocked on join (via KWait, OB-031).
pub fn wake_thread_joiner(tid: u32) {
    crate::kwait::kwait_wake(&crate::kwait::WaitReason::ThreadJoin { tid });
}



pub mod wait_result;

pub mod tests;
pub use tests::register_tests;

/// Global reschedule request (per-CPU flag mirror for compatibility).
pub static NEED_RESCHED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Ask the current CPU to reschedule at the next safe boundary.
pub fn request_resched() {
    NEED_RESCHED.store(true, core::sync::atomic::Ordering::SeqCst);
    unsafe { crate::arch::x64::cpu_local::this_cpu_set_need_resched(true); }
}

/// Handle a remote `IPI_RESCHEDULE` (#S1): mark this CPU for reschedule and,
/// when it is currently running an idle thread, publish that idle thread as
/// `Ready` with a zero slice immediately. The next APIC timer tick (<=1 ms)
/// then takes the idle-preemption branch instead of waiting up to
/// `IDLE_TIME_SLICE` (10) ticks for the normal slice expiry. Uses try_lock so
/// the IPI handler can never deadlock on a contended scheduler lock; if the
/// lock is busy, the tick path still observes NEED_RESCHED.
pub fn handle_resched_ipi() {
    unsafe { crate::arch::x64::cpu_local::this_cpu_set_need_resched(true); }
    // Never publish the idle thread Ready while this CPU is inside a
    // preempt-disabled (lock-holding) critical section. The timer's idle
    // preemption branch also checks preempt_disabled and need_resched.
    if crate::scheduler::preempt_disabled() {
        return;
    }
    if let Some(mut sched) = current_scheduler().try_lock() {
        let tid = crate::arch::x64::cpu_local::try_per_cpu_tid()
            .unwrap_or(sched.current_tid);
        if let Some(k) = sched.kthreads.iter_mut().flatten().find(|k| k.tid == tid) {
            if k.is_idle && k.state == ThreadState::Running {
                k.time_slice_remaining = 0;
                k.state = ThreadState::Ready;
            }
        }
    }
}
