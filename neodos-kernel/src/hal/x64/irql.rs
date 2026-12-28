//! IRQL (Interrupt Request Level) — per-CPU interrupt priority mechanism.
//!
//! IRQL is a per-CPU priority mechanism that controls which interrupts
//! can fire. Higher IRQL levels mask more interrupts:
//!
//! ```text
//! PASSIVE  (0) — normal kernel/user code, all interrupts enabled
//! APC      (1) — APC delivery, most device interrupts enabled
//! DISPATCH (2) — DPC delivery + scheduler, timer/device IRQs masked
//! DIRQL    (3–11) — device interrupt handlers (mapped to vectors 32–40)
//! HIGH     (15) — NMI, machine check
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

/// Maximum IRQL (NMI, machine check).
pub const HIGH_LEVEL: u8 = 15;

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
    let old_level = cpu_local::this_cpu_irql();
    let mut restore_if = false;
    if new_level > old_level {
        cpu_local::this_cpu_set_irql(new_level);
        if new_level >= DISPATCH_LEVEL {
            // Remember whether *this* raise turned interrupts off. The
            // per-CPU IRQL value is not part of a thread's context, so after
            // a context switch `lower_irql` cannot infer it from the per-CPU
            // counter alone. Encoding the IF state in the token returned to
            // the caller (which lives on that thread's stack) makes the
            // restore immune to IRQL drift across switches (#902: netpump
            // resumed with IF=0 and spun forever because `lower_irql` saw a
            // stale PASSIVE counter and skipped the STI).
            let was_enabled = (crate::hal::raw::raw_read_rflags() & 0x200) != 0;
            disable_interrupts();
            restore_if = was_enabled;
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
    let old_level = token & 0x7f;
    cpu_local::this_cpu_set_irql(old_level);
    if token & 0x80 != 0 {
        enable_interrupts();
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
