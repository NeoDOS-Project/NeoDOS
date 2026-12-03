//! FPU/SIMD context support (#471).
//!
//! Each thread owns a 512-byte FXSAVE area. The timer/syscall switch paths
//! save the outgoing thread's state at entry and restore the incoming one just
//! before returning the new RSP. Lazy switching (CR0.TS) is intentionally not
//! used: the kernel runs with SSE enabled and the per-thread area is small.

use core::arch::asm;

/// 512-byte FXSAVE area (x87 + XMM + MXCSR), 16-byte aligned as required.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct FxArea {
    pub bytes: [u8; 512],
}

impl FxArea {
    /// Zeroed area (not directly loadable until [`initial`](Self::initial)).
    pub const fn zeroed() -> Self {
        Self { bytes: [0; 512] }
    }

    /// A valid initial state: x87 reset (FCW 0x037F, empty tag word) and the
    /// default MXCSR 0x1F80. Built from constants because a temporary stack
    /// `FXSAVE` destination is not guaranteed 16-byte aligned by the compiler.
    pub const fn initial() -> Self {
        let mut area = Self::zeroed();
        area.bytes[0] = 0x7F;
        area.bytes[1] = 0x03;
        area.bytes[4] = 0xFF;
        area.bytes[5] = 0x00;
        area.bytes[24] = 0x80;
        area.bytes[25] = 0x1F;
        area
    }
}

/// Enable SSE and a clean FPU state on the current CPU.
pub fn init() {
    unsafe {
        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nostack, preserves_flags));
        // Clear EM (bit 2) and TS (bit 3); set MP (bit 1).
        cr0 &= !(1 << 2) & !(1 << 3);
        cr0 |= 1 << 1;
        asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));

        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nostack, preserves_flags));
        // OSFXSR (bit 9) + OSXMMEXCPT (bit 10).
        cr4 |= (1 << 9) | (1 << 10);
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
        asm!("fninit", options(nostack, preserves_flags));
    }
}

/// Save the current CPU state into `area`.
///
/// # Safety
/// `area` must be 16-byte aligned (guaranteed by [`FxArea`]).
pub unsafe fn save_to(area: &mut FxArea) {
    asm!("fxsave [{}]", in(reg) area.bytes.as_mut_ptr(), options(nostack, preserves_flags));
}

/// Restore CPU state from `area`.
///
/// # Safety
/// `area` must contain a valid FXSAVE image (from a previous save or
/// [`FxArea::initial`]).
pub unsafe fn restore_from(area: &FxArea) {
    asm!("fxrstor [{}]", in(reg) area.bytes.as_ptr(), options(nostack, preserves_flags));
}

/// Save the live state into the current thread's area (no-op for idle/null).
pub fn save_current() {
    let k = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
    if k.is_null() {
        return;
    }
    unsafe {
        save_to(&mut (*k).fx);
    }
}

/// Save `old` and restore `next`, immediately before switching RSP.
pub unsafe fn switch_threads(
    old: *mut crate::scheduler::Kthread,
    next: *mut crate::scheduler::Kthread,
) {
    if !old.is_null() {
        save_to(&mut (*old).fx);
    }
    restore_thread(next);
}

/// Restore `next`'s state. Call immediately before switching RSP.
pub fn restore_thread(next: *mut crate::scheduler::Kthread) {
    if next.is_null() {
        return;
    }
    unsafe {
        restore_from(&(*next).fx);
    }
}
