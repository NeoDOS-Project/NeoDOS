//! Stop application processors before a final power transition.

use crate::arch::x64::cpu_local;
use crate::arch::x64::ipi;

const ICR_SHORTHAND_ALL_EXCL_SELF: u64 = 3 << 18;
const ICR_MODE_INIT: u64 = 5 << 8;
const ICR_TRIGGER_EDGE: u64 = 0 << 15;
const ICR_LEVEL_ASSERT: u64 = 1 << 14;

/// Stop all application processors before a final power transition.
///
/// Sends an INIT IPI (all-excluding-self) so APs leave their idle loops and
/// wait for a SIPI, then returns the number of online APs targeted.
pub fn stop_aps() -> u32 {
    let remote = cpu_local::online_mask() & !1u64;
    if remote == 0 {
        return 0;
    }
    // INIT delivery is edge-triggered and puts each AP in wait-for-SIPI.
    let icr = ICR_SHORTHAND_ALL_EXCL_SELF
        | ICR_MODE_INIT
        | ICR_TRIGGER_EDGE
        | ICR_LEVEL_ASSERT;
    unsafe {
        let _ = ipi::send_icr_raw(icr);
    }
    // Give the delivery a brief moment before the caller tears down devices.
    crate::hal::sleep_hint(1000);
    remote.count_ones()
}
