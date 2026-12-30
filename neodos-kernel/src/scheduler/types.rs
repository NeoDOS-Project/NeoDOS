//! Scheduler types — extracted from mod.rs (mechanical split, no behavior change)
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64};
use crate::object::ObId;
use crate::security::token::Token;

/// Sentinel for [`Kthread::wait_timeout_result`]: leave the syscall handler's
/// return value untouched.
pub const WAIT_RESULT_NONE: u64 = u64::MAX;

// Constants (moved verbatim)
pub const KERNEL_STACK_SIZE: usize = 16384;
/// #348: size of the BSP idle thread's static stack (`stack::IDLE_STACK`). It is
/// shorter than `KERNEL_STACK_SIZE`, so the canary checker must not derive its
/// bottom from the global constant. Public so allocation sites and the canary
/// checker share one source of truth.
pub const IDLE_STACK_SIZE: usize = 4096;
pub const IDLE_TIME_SLICE: u16 = 10;

pub const PRIORITY_HIGH: u8 = 0;
pub const PRIORITY_ABOVE_NORMAL: u8 = 1;
pub const PRIORITY_NORMAL: u8 = 2;
pub const PRIORITY_IDLE: u8 = 3;
pub const PRIORITY_COUNT: u8 = 4;

pub const TIME_SLICES: [u16; PRIORITY_COUNT as usize] = [400, 200, 100, 50];

pub const BOOT_TID: u32 = 0;
pub const IDLE_TID: u32 = 1;

pub const AGING_INTERVAL_TICKS: u64 = 500;
pub const MAX_STARVATION_TICKS: u64 = 5000;
/// Hard bound on live KTHREAD slots. Ties the fixed KWait deadline table
/// capacity to the scheduler so a finite-timeout wait can always register its
/// deadline and can never park without one.
pub const MAX_KTHREADS: usize = 1024;

pub const TEB_SIZE: u64 = 0x1000;

pub const STACK_CANARY: u64 = 0xDEAD_BEEF_CAFE_BABE;

/// Phase 14-A: hard maximum byte length of a kernel process/thread name.
///
/// Names are bounded fixed-size metadata; they never cause heap allocation and
/// are immutable after the owning object is published. Over-long input is
/// truncated at `NAME_MAX` bytes; non-ASCII bytes are replaced with `?` so the
/// stored value is always valid ASCII/UTF-8.
pub const NAME_MAX: usize = 32;

/// Bounded, allocation-free kernel object name (process/thread).
///
/// This is *metadata*: PID/TID remain the authoritative numeric identity and
/// the name never participates in lookups, scheduling or security decisions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KernelName {
    bytes: [u8; NAME_MAX],
    len: u8,
}

impl KernelName {
    pub const fn empty() -> Self {
        KernelName { bytes: [0u8; NAME_MAX], len: 0 }
    }

    /// Bounded copy of `s` (ASCII; non-ASCII bytes become `?`), truncated.
    pub fn from_str(s: &str) -> Self {
        let mut n = Self::empty();
        n.push_str(s);
        n
    }

    /// Derive a short name from a filesystem/object path: take the substring
    /// after the last `\` or `/` and strip a trailing `.nxe` (any case).
    /// A plain name with no separators/suffix is returned unchanged.
    pub fn from_path(path: &str) -> Self {
        let base = path.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(path);
        let base = base
            .strip_suffix(".nxe")
            .or_else(|| base.strip_suffix(".NXE"))
            .unwrap_or(base);
        Self::from_str(base)
    }

    /// Bounded append; stops at `NAME_MAX` (deterministic truncation).
    pub fn push_str(&mut self, s: &str) {
        for &b in s.as_bytes() {
            if (self.len as usize) >= NAME_MAX {
                break;
            }
            self.bytes[self.len as usize] = if b.is_ascii() { b } else { b'?' };
            self.len += 1;
        }
    }

    /// Bounded append of a decimal `u32` (used for `idle/<cpu>`).
    pub fn push_u32(&mut self, mut v: u32) {
        if v == 0 {
            if (self.len as usize) < NAME_MAX {
                self.bytes[self.len as usize] = b'0';
                self.len += 1;
            }
            return;
        }
        let mut tmp = [0u8; 10];
        let mut i = 0usize;
        while v > 0 && i < tmp.len() {
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            if (self.len as usize) >= NAME_MAX {
                break;
            }
            self.bytes[self.len as usize] = tmp[i];
            self.len += 1;
        }
    }

    /// Borrow the stored name. Always valid UTF-8 (ASCII by construction).
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    pub fn len(&self) -> usize { self.len as usize }
    pub fn is_empty(&self) -> bool { self.len == 0 }
}

impl Default for KernelName {
    fn default() -> Self { Self::empty() }
}

impl fmt::Debug for KernelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for KernelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// MmapRegion flags: anonymous lazy mapping.
pub const MMAP_FLAG_ANON: u16 = 1;
/// MmapRegion flags: display-owned surface mapping (not user-munmap-able).
pub const MMAP_FLAG_DISPLAY: u16 = 0x8000;

// MmapRegion
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MmapRegion {
    pub base: u64,
    pub len: u64,
    pub prot: u16,
    pub flags: u16,
    pub drive: u8,
    pub inode: u32,
    pub file_size: u32,
}

/// Process lifecycle phase (protected by the scheduler lock).
///
/// `Initializing` marks a process whose kernel objects exist privately but
/// whose final token, argv, standard streams and security descriptor have not
/// yet been installed. It is never published in the `\Process\<pid>` namespace
/// and cannot be activated. `Suspended` is fully initialized and waiting for
/// an explicit `ProcessActivate`/`ObWait` hand-off. `Terminating` covers a
/// forced/deferred kill whose execution quiescence is still being confirmed;
/// `Quiescent` is published only after every CPU has stopped executing it;
/// `Reclaimed` is the final slot-recycling state (slot gone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ProcessState {
    Initializing = 0,
    Suspended = 1,
    Runnable = 2,
    Running = 3,
    Terminating = 4,
    Quiescent = 5,
    Reclaimed = 6,
}

// ThreadState — F-03: waiting_for is now u64 full-width (no 16-bit truncation)
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThreadState {
    Ready,
    Running,
    Blocked { waiting_for: u64 },
    Suspended,
    Terminated,
}

impl ThreadState {
    pub fn to_u8(&self) -> u8 {
        match self {
            ThreadState::Ready => 0,
            ThreadState::Running => 1,
            ThreadState::Blocked { .. } => 2,
            ThreadState::Suspended => 3,
            ThreadState::Terminated => 4,
        }
    }
}

// Kthread — kernel thread control block
#[repr(C)]
pub struct Kthread {
    pub rax: u64,  pub rbx: u64,  pub rcx: u64,  pub rdx: u64,
    pub rsi: u64,  pub rdi: u64,  pub r8: u64,   pub r9: u64,
    pub r10: u64,  pub r11: u64,  pub r12: u64,  pub r13: u64,
    pub r14: u64,  pub r15: u64,  pub rbp: u64,
    pub rsp: u64,  pub rip: u64,  pub rflags: u64,
    /// FPU/SIMD state (#471), saved/restored on context switch.
    pub fx: crate::arch::x64::fpu::FxArea,
    pub tid: u32,
    pub pid: u32,
    pub state: ThreadState,
    /// Phase 14-A legacy counter: number of timer ticks observed while this
    /// thread was `Running`. This is a *tick count*, not execution time
    /// (see `cpu_time`); kept for ABI/`ThreadStatsEntry` compatibility.
    pub cpu_ticks: u64,
    /// Phase 15-A.1: authoritative monotonic CPU execution counter, in timer
    /// intervals. Only advances while this thread is `Running` (never for
    /// idle threads). `u64::MAX`/`CPU_TIME_UNSET` means "not accumulating".
    pub cpu_time: u64,
    /// Per-CPU tick value captured when `cpu_time` was last refreshed
    /// (dispatch/tick). `u64::MAX` when the thread is not accumulating.
    pub cpu_time_base: u64,
    pub waiting_for: Option<u64>,
    /// Monotonic generation for the current/last wait operation on this
    /// thread. Protected by the scheduler lock. Deadline entries carry the
    /// generation they were armed for so a stale timeout can never terminate a
    /// later wait that reuses the same (magic, tid) pair.
    pub wait_generation: u64,
    /// ObId of the Event object this waiter is bound to (0 = none/direct).
    pub wait_event_ob: AtomicU64,
    /// Wait magic recently woken normally but not yet consumed by the Ring 3
    /// syscall-return hook; lets a later deferred abort override the wake.
    pub wait_wake_magic: AtomicU64,
    /// True only after every CPU has stopped executing this KTHREAD. A thread
    /// marked `Terminated` on a remote CPU is not join-complete until the
    /// reaper confirms quiescence and sets this flag.
    pub execution_stopped: bool,
    pub priority: u8,
    /// Base (un-boosted) priority. Aging temporarily boosts `priority` while a
    /// thread is starved; when the thread runs again it is restored to this
    /// value. Without this, a one-off starvation boost would permanently raise
    /// a thread's priority and let it starve every other thread.
    pub base_priority: u8,
    pub time_slice_remaining: u16,
    pub ticks_since_scheduled: u64,
    pub kernel_stack_top: u64,
    /// #348: byte size of the kernel stack owned at `kernel_stack_top`. The
    /// canary lives at `kernel_stack_top - kernel_stack_size` and the checker
    /// must use this value, not the global `KERNEL_STACK_SIZE`: the per-CPU idle
    /// threads own shorter stacks (BSP idle: `IDLE_STACK_SIZE`; AP idle: the
    /// unused remainder of the AP's 16 KiB region below the fabricated frame).
    pub kernel_stack_size: usize,
    pub kernel_stack: Option<Box<crate::scheduler::stack::AlignedKStack>>,
    pub teb_base: u64,
    pub cpu: u32,
    pub obj_id: Option<ObId>,
    pub kernel_apc_queue: VecDeque<crate::apc::ApcEntry>,
    pub user_apc_queue: VecDeque<crate::apc::ApcEntry>,
    pub apc_pending: bool,
    /// True for the per-CPU idle thread. Idle threads are never enqueued and
    /// are only selected when no other thread is Ready. Replaces the old
    /// `tid == IDLE_TID` checks so AP idle threads (distinct TIDs) are handled.
    pub is_idle: bool,
    /// True for genuine kernel threads (and idle): threads that run in Ring 0
    /// **by design** and whose saved context is a valid Ring-0 dispatch frame.
    /// Unlike a user thread interrupted inside a syscall, these may be
    /// dispatched from a Ring-3 context (syscall return / timer user-preempt)
    /// without the transient-frame hazard that `require_ring3` protects against.
    pub is_kernel: bool,
    /// Set when a *running* thread asks to yield (`yield_current_thread` /
    /// `sys_yield`). The thread is NOT marked Ready nor enqueued at that point:
    /// doing so would expose a live context with a stale `rsp` to other CPUs,
    /// which could dispatch the same KTHREAD concurrently on two CPUs sharing
    /// one kernel stack (Phase 13-A: AP iretq GPF). The flag is consumed by the
    /// timer/syscall switch-out path, which saves `rsp` first and only then
    /// publishes the thread as Ready.
    pub yield_requested: bool,
    /// True when this Ready thread could not be inserted into its per-CPU
    /// run queue (queue overflow). The global priority scan is then forced so
    /// the thread cannot be starved behind lower-priority queued work.
    pub run_queue_deferred: AtomicBool,
    /// Set by `kwait::deadline_tick` when this thread's finite wait deadline
    /// expired. Consumed by the syscall/timer return hook, which then delivers
    /// `wait_timeout_result` in the saved `RAX` slot of a Ring 3 frame.
    /// Atomics because the deadline sweep and the resuming CPU are different
    /// CPUs and the return hook must not take the scheduler lock.
    pub timed_out: AtomicBool,
    /// `RAX` value to deliver when the wait ends by deadline expiry. Only
    /// meaningful for waits armed with a finite deadline (`sys_ob_wait` maps it
    /// to `-Timeout`); `WAIT_RESULT_NONE` = keep the handler's value (poll and
    /// sleep, whose `0` is already the right timeout result).
    pub wait_timeout_result: AtomicU64,
    /// Phase 14-A: human-readable thread name (bounded, immutable after
    /// publication). Metadata only — never used for scheduling/identity.
    pub name: KernelName,
}

impl fmt::Debug for Kthread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kthread")
            .field("tid", &self.tid)
            .field("pid", &self.pid)
            .field("name", &self.name)
            .field("rip", &self.rip)
            .field("rsp", &self.rsp)
            .field("state", &self.state)
            .field("cpu_ticks", &self.cpu_ticks)
            .field("cpu_time", &self.cpu_time)
            .field("priority", &self.priority)
            .field("time_slice_remaining", &self.time_slice_remaining)
            .field("kernel_stack_top", &self.kernel_stack_top)
            .field("obj_id", &self.obj_id)
            .finish()
    }
}

impl Kthread {
    /// Sentinel for `cpu_time`/`cpu_time_base`: the thread is not accumulating.
    pub const CPU_TIME_UNSET: u64 = u64::MAX;

    pub fn take_kernel_stack(&mut self) -> Option<Box<crate::scheduler::stack::AlignedKStack>> {
        self.kernel_stack.take()
    }

    /// Phase 14-A: read-only accessor. Allocation-free, no locks, no mutation.
    pub fn name(&self) -> &str {
        self.name.as_str()
    }
}

// Eprocess
pub struct Eprocess {
    pub pid: u32,
    /// Phase 14-A: human-readable process name (bounded, immutable after
    /// publication). Metadata only.
    pub name: KernelName,
    pub parent_pid: u32,
    pub handle_table: crate::handle::HandleTable,
    pub cwd_drive: u8,
    pub cwd_path: String,
    pub heap_base: u64,
    pub heap_break: u64,
    pub user_slot: Option<u8>,
    pub mmap_regions: Vec<MmapRegion>,
    pub mmap_next: u64,
    pub thread_count: u32,
    pub exit_code: i64,
    /// Explicit process initialization/publication contract (scheduler lock).
    pub state: ProcessState,
    /// True while a forced kill is waiting for the victim CPU(s) to leave the
    /// process before death becomes visible to waiters/Service Manager (#945).
    pub kill_pending: bool,
    pub obj_id: Option<ObId>,
    pub ob_id: Option<ObId>,
    pub address_space: crate::memory::address_space::AddressSpace,
    pub token: Token,
    pub vt_num: u8,
    pub args: [u8; 256],
    /// Authoritative per-thread user-stack ownership (independent of
    /// `thread_count`); see `scheduler/user_stack.rs`.
    pub user_stacks: crate::scheduler::user_stack::UserStackTable,
}
