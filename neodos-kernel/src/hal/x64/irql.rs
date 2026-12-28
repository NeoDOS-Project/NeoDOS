//! IRQL (Interrupt Request Level) — per-CPU interrupt priority mechanism.
//!
//! IRQL is a per-CPU priority mechanism that controls which interrupts
//! can fire. Higher IRQL levels mask more interrupts:
//!
//! ```text
//! PASSIVE  (0)  — normal kernel/user code, all interrupts enabled
//! APC      (1)  — APC delivery in progress, device interrupts enabled but
//!                 nested APC delivery is blocked
//! DISPATCH (2)  — DPC delivery + scheduler, timer/device IRQs masked
//! DIRQL    (3–11) — device interrupt handlers, mapped per vector by
//!                 [`dirql_for_vector`]
//! PROFILE  (12) — profiling interrupt/sample handler
//! CLOCK    (13) — timer/clock interrupt
//! IPI      (14) — inter-processor interrupt handlers
//! HIGH     (15) — NMI, machine check, double fault
//! ```
//!
//! On x86-64:
//! - PASSIVE/APC: interrupts stay enabled (STI)
//! - DISPATCH+: interrupts disabled (CLI)
//!
//! Storage: per-CPU `current_irql` field in KPRCB (GS-segment offset 0x016).

use crate::arch::x64::cpu_local;
use crate::hal::x64::cpu::{disable_interrupts, enable_interrupts};

// ── IRQL level constants ──────────────────────────────────────────────

/// Passive level — normal execution, all interrupts enabled.
pub const PASSIVE_LEVEL: u8 = 0;

/// APC level — APC delivery, most device interrupts still enabled.
pub const APC_LEVEL: u8 = 1;

/// DISPATCH level — DPC delivery + scheduler. Timer and device IRQs masked.
/// Page faults at this level are fatal (bugcheck KI_EXCEPTION_ACCESS_VIOLATION).
pub const DISPATCH_LEVEL: u8 = 2;

/// Minimum DIRQL — device interrupt handler level.
pub const DIRQL_BASE: u8 = 3;

/// First DIRQL level used by device interrupt handlers.
pub const DIRQL_LOWEST: u8 = DIRQL_BASE;
/// Highest DIRQL level (x64 NT uses 9 DIRQL priorities: 3..=11).
pub const DIRQL_HIGHEST: u8 = 11;
/// Number of distinct DIRQL priorities.
pub const DIRQL_COUNT: u8 = DIRQL_HIGHEST - DIRQL_LOWEST + 1;
/// Profiling interrupt level (below CLOCK, above all device DIRQLs).
pub const PROFILE_LEVEL: u8 = 12;
/// Timer/clock interrupt level.
pub const CLOCK_LEVEL: u8 = 13;
/// Inter-processor interrupt level.
pub const IPI_LEVEL: u8 = 14;
/// Maximum IRQL (NMI, machine check, double fault).
pub const HIGH_LEVEL: u8 = 15;
/// Highest valid IRQL value.
pub const MAX_IRQL: u8 = HIGH_LEVEL;

/// True for an in-range x64 IRQL (0..=15).
#[inline]
pub const fn is_valid_irql(level: u8) -> bool {
    level <= MAX_IRQL
}

/// Deterministic DIRQL assignment for a hardware interrupt vector.
///
/// Legacy vectors 32..=40 map one-to-one onto DIRQL 3..=11; higher vectors
/// (including MSI 48..=255) hash across the same nine DIRQL priorities so
/// every DIRQL level has a concrete vector mapping. The timer vector is
/// handled separately at [`CLOCK_LEVEL`].
#[inline]
pub const fn dirql_for_vector(vector: u8) -> u8 {
    if vector < 32 {
        return DIRQL_BASE;
    }
    DIRQL_BASE + ((vector - 32) % DIRQL_COUNT)
}

// ── Platform IRQL functions ───────────────────────────────────────────

/// Raise the current CPU's IRQL to `new_level`.
///
/// Returns the previous IRQL. If the new level is higher than the current
/// and >= DISPATCH_LEVEL, disables interrupts (CLI).
///
/// # Safety
/// Must be called with interrupts enabled or at PASSIVE_LEVEL.
/// Caller must ensure `lower_irql` is called exactly once with the
/// returned old level.
#[inline(always)]
pub unsafe fn raise_irql(new_level: u8) -> u8 {
    // Hardware/software invariant: IRQL is a 4-bit priority (0..=15). An
    // out-of-range request saturates to HIGH_LEVEL instead of corrupting the
    // token or leaving the CPU in an undefined priority.
    let new_level = if new_level > MAX_IRQL { MAX_IRQL } else { new_level };
    let old_level = cpu_local::this_cpu_irql();
    let mut restore_if = false;
    if new_level > old_level {
        if new_level >= DISPATCH_LEVEL {
            // Disable interrupts BEFORE publishing the new IRQL: publishing
            // first left a window where a timer IRQ could enter with IF=1 and
            // current_irql already at DISPATCH, then return with stale IRQL
            // (user page faults bugchecked at IRQL 2 and kernels wedged).
            // Remember whether *this* raise turned interrupts off: the per-CPU
            // IRQL value is not part of a thread context, so `lower_irql`
            // restores IF from this token (#902).
            let was_enabled = (crate::hal::raw::raw_read_rflags() & 0x200) != 0;
            if was_enabled {
                disable_interrupts();
            }
            cpu_local::this_cpu_set_irql(new_level);
            restore_if = was_enabled;
        } else {
            cpu_local::this_cpu_set_irql(new_level);
        }
    }
    old_level | if restore_if { 0x80 } else { 0 }
}

/// Lower the current CPU's IRQL to the previous level.
///
/// If the old level was below DISPATCH and the current level was at or
/// above DISPATCH, re-enables interrupts (STI).
///
/// # Safety
/// `old_level` must be the value returned by a prior `raise_irql` call.
#[inline(always)]
pub unsafe fn lower_irql(token: u8) {
    let raw = token & 0x7f;
    let old_level = if raw > MAX_IRQL { MAX_IRQL } else { raw };
    cpu_local::this_cpu_set_irql(old_level);
    if token & 0x80 != 0 {
        enable_interrupts();
    }
}

/// RAII IRQL guard: raises to `level` on construction and restores the
/// previous level/IF state on drop. Intended for interrupt handlers (which
/// have many early returns) and scoped kernel critical sections.
pub struct IrqlGuard {
    token: u8,
    restore: bool,
}

impl IrqlGuard {
    /// Raise the current CPU to `level`.
    ///
    /// # Safety
    /// Must be used only where the caller is allowed to change IRQL (normal
    /// kernel context or an interrupt handler); the guard must be dropped on
    /// the same CPU.
    #[inline]
    pub unsafe fn raise(level: u8) -> Self {
        Self { token: raise_irql(level), restore: true }
    }

    /// Step the active level down while this guard is in scope (e.g. a clock
    /// ISR lowers from CLOCK to DISPATCH before running DPCs). Both levels
    /// must be >= DISPATCH so IF stays masked; `Drop` still restores the
    /// original interrupt-context token.
    #[inline]
    pub unsafe fn step_down(&mut self, new_level: u8) {
        let cur = current_irql();
        if new_level >= DISPATCH_LEVEL && new_level < cur {
            cpu_local::this_cpu_set_irql(new_level);
        }
    }

    /// Mark that a context switch to another thread has happened: the
    /// incoming thread's IRQL is not the interrupted thread's token, so the
    /// guard must not overwrite the per-CPU level on drop.
    #[inline]
    pub fn disarm(&mut self) {
        self.restore = false;
    }
}

impl Drop for IrqlGuard {
    #[inline]
    fn drop(&mut self) {
        if self.restore {
            unsafe { lower_irql(self.token); }
        }
    }
}

/// Get the current CPU's IRQL level (read-only, no side effects).
#[inline(always)]
pub fn current_irql() -> u8 {
    unsafe { cpu_local::this_cpu_irql() }
}

/// Check if the current CPU is at DISPATCH_LEVEL or higher.
#[inline(always)]
pub fn at_or_above_dispatch() -> bool {
    current_irql() >= DISPATCH_LEVEL
}

// ── IrqMutex: spinlock with automatic IRQL raise/lower ────────────────

/// A wrapper around `spin::Mutex` that automatically raises IRQL to
/// `DISPATCH_LEVEL` on acquire and lowers it on release.
///
/// This is the preferred way to protect shared kernel state that must
/// not be interrupted by timer/device IRQs. Using `IrqMutex` directly
/// satisfies the invariant: holding a spinlock implies IRQL >= DISPATCH.
pub struct IrqMutex<T> {
    inner: spin::Mutex<T>,
}

impl<T> IrqMutex<T> {
    /// Create a new `IrqMutex` wrapping the given value.
    pub const fn new(val: T) -> Self {
        IrqMutex {
            inner: spin::Mutex::new(val),
        }
    }

    /// Lock the mutex, raising IRQL to DISPATCH_LEVEL.
    /// Returns an `IrqMutexGuard` that lowers IRQL on drop.
    #[inline]
    pub fn lock(&self) -> IrqMutexGuard<'_, T> {
        let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
        let lock = self.inner.lock();
        IrqMutexGuard { lock: Some(lock), old_irql }
    }

    /// Try to lock the mutex without spinning. Returns `Some(IrqMutexGuard)`
    /// if the lock was acquired, `None` otherwise. On success, IRQL is raised.
    #[inline]
    pub fn try_lock(&self) -> Option<IrqMutexGuard<'_, T>> {
        let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
        match self.inner.try_lock() {
            Some(lock) => Some(IrqMutexGuard { lock: Some(lock), old_irql }),
            None => {
                unsafe { lower_irql(old_irql) };
                None
            }
        }
    }
}

/// Guard returned by `IrqMutex::lock()`. Lowers IRQL when dropped.
pub struct IrqMutexGuard<'a, T: 'a + ?Sized> {
    /// Option so `Drop` can release the spin lock *before* lowering IRQL
    /// (re-enabling interrupts). Lowering first exposed a window where the
    /// lock was still held with IF=1, so a timer IRQ could take the same
    /// blocking `IrqMutex` and spin forever on the interrupted CPU (INV-3).
    lock: Option<spin::MutexGuard<'a, T, spin::relax::Spin>>,
    old_irql: u8,
}

impl<'a, T: ?Sized> core::ops::Deref for IrqMutexGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.lock.as_ref().expect("IrqMutexGuard released")
    }
}

impl<'a, T: ?Sized> core::ops::DerefMut for IrqMutexGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.lock.as_mut().expect("IrqMutexGuard released")
    }
}

impl<'a, T: ?Sized> Drop for IrqMutexGuard<'a, T> {
    fn drop(&mut self) {
        // Release the spin lock while IRQL is still raised/interrupts masked.
        drop(self.lock.take());
        unsafe { lower_irql(self.old_irql) };
    }
}

// ── IRQL-aware execute helper ─────────────────────────────────────────

/// Execute a closure at DISPATCH_LEVEL, then restore the previous IRQL.
///
/// This is a drop-in replacement for `without_interrupts` that uses
/// IRQL semantics instead of blanket interrupt disable.
#[inline]
pub fn at_dispatch<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let old_irql = unsafe { raise_irql(DISPATCH_LEVEL) };
    let result = f();
    unsafe { lower_irql(old_irql) };
    result
}

// ── IfMutex: IF-safe spinlock for early-boot-capable VMM locks ─────────

/// Spinlock that disables interrupts (IF) while held and restores the
/// previous IF state on release.  Unlike [`IrqMutex`] it does not touch
/// per-CPU GS state, so it is usable during early boot and from page-fault
/// handlers.  All VMM metadata locks (`ROOTS`, `SPLIT_LOCK`, `PENDING_FREES`,
/// `SECTION_MANAGER`, `PAGE_TABLE_LOCK`) use this so timer/device/APC
/// interrupts can never re-enter a lock held on the same CPU (#943 C3).
pub struct IfMutex<T> {
    inner: spin::Mutex<T>,
}

pub struct IfMutexGuard<'a, T: 'a + ?Sized> {
    lock: Option<spin::MutexGuard<'a, T, spin::relax::Spin>>,
    restore_if: bool,
}

impl<T> IfMutex<T> {
    pub const fn new(val: T) -> Self {
        IfMutex {
            inner: spin::Mutex::new(val),
        }
    }

    #[inline]
    pub fn lock(&self) -> IfMutexGuard<'_, T> {
        let was_enabled = (unsafe { crate::hal::raw::raw_read_rflags() } & 0x200) != 0;
        if was_enabled {
            disable_interrupts();
        }
        let lock = self.inner.lock();
        IfMutexGuard {
            lock: Some(lock),
            restore_if: was_enabled,
        }
    }

    #[inline]
    pub fn try_lock(&self) -> Option<IfMutexGuard<'_, T>> {
        let was_enabled = (unsafe { crate::hal::raw::raw_read_rflags() } & 0x200) != 0;
        if was_enabled {
            disable_interrupts();
        }
        match self.inner.try_lock() {
            Some(lock) => Some(IfMutexGuard {
                lock: Some(lock),
                restore_if: was_enabled,
            }),
            None => {
                if was_enabled {
                    enable_interrupts();
                }
                None
            }
        }
    }
}

impl<'a, T: ?Sized> core::ops::Deref for IfMutexGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.lock.as_ref().expect("IfMutexGuard released")
    }
}

impl<'a, T: ?Sized> core::ops::DerefMut for IfMutexGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.lock.as_mut().expect("IfMutexGuard released")
    }
}

impl<'a, T: ?Sized> Drop for IfMutexGuard<'a, T> {
    fn drop(&mut self) {
        drop(self.lock.take());
        if self.restore_if {
            enable_interrupts();
        }
    }
}
