pub mod hpet;
pub mod apic;

use crate::log::LogSubsys;

/// Active timer source selected at boot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimerSource {
    Pit = 0,
    Hpet = 1,
    ApicTimer = 2,
}

use core::sync::atomic::{AtomicU8, Ordering};

/// The currently active timer source (0=PIT, 1=HPET, 2=APIC timer).
static ACTIVE_TIMER: AtomicU8 = AtomicU8::new(0);

/// Target tick interval in microseconds (1 ms = 1000 µs at 1 KHz).
pub const TICK_INTERVAL_US: u64 = 1000;

/// ACPI RSDP physical address from bootloader (0 if not provided).
pub static mut BOOT_RSDP_ADDR: u64 = 0;

/// Set the active timer source.
pub fn set_active(source: TimerSource) {
    ACTIVE_TIMER.store(source as u8, Ordering::SeqCst);
    crate::hal::set_timer_source(source as u8);
}

/// Get the active timer source.
pub fn active() -> TimerSource {
    match ACTIVE_TIMER.load(Ordering::Relaxed) {
        0 => TimerSource::Pit,
        1 => TimerSource::Hpet,
        2 => TimerSource::ApicTimer,
        _ => TimerSource::Pit,
    }
}

/// Initialize timer subsystem.
/// Attempts HPET first, falls back to PIT.
pub fn init() {
    kinfo!(LogSubsys::Timers, "Initializing timer subsystem...");

    if hpet::init_hpet() {
        kinfo!(LogSubsys::Timers, "HPET initialized at 1 KHz");
        set_active(TimerSource::Hpet);
    } else {
        kwarn!(LogSubsys::Timers, "HPET not available, using PIT (18.2 Hz)");
        set_active(TimerSource::Pit);
    }

    register_hal_hooks();
}

/// Program the 8254 PIT channel 0 in rate-generator mode (mode 2) at the
/// legacy 18.2 Hz rate used by [`TimerSource::Pit`].
///
/// Used only when the local APIC timer cannot be initialised: the kernel must
/// not rely on the firmware's post-reset PIT state, because some firmware
/// leaves channel 0 stopped and then there is no periodic interrupt at all.
pub fn program_pit_channel0() {
    const PIT_HZ: u32 = 1_193_182;
    // 18.2065 Hz is 1193182/65536; 65535 is the largest representable count
    // (writing a literal 0 is ambiguous on some emulated 8254s).
    let divisor = (PIT_HZ / 18).min(u16::MAX as u32) as u16;
    unsafe {
        // Command: channel 0, access lobyte/hibyte, mode 2 (rate generator),
        // binary. Mode 2 is the classic periodic interrupt mode.
        crate::hal::outb(0x43, 0x34);
        crate::hal::outb(0x40, (divisor & 0xFF) as u8);
        crate::hal::outb(0x40, ((divisor >> 8) & 0xFF) as u8);
    }
}

/// Push the timer source's tick rate and busy-wait down into the HAL so the
/// HAL does not need to depend on the `timers` subsystem.
pub fn register_hal_hooks() {
    let rate = match active() {
        TimerSource::Pit => 18,
        // Period is TICK_INTERVAL_US (1000 µs = 1 ms) → 1e6 µs/s / 1000 µs = 1 kHz.
        TimerSource::Hpet | TimerSource::ApicTimer => 1_000_000 / TICK_INTERVAL_US,
    };
    let sleep = if active() == TimerSource::Hpet {
        Some(hpet_sleep_adapter as fn(u32))
    } else {
        None
    };
    crate::hal::set_timer_hooks(rate, sleep, Some(init as fn()));
}

fn hpet_sleep_adapter(us: u32) {
    hpet::sleep_us(us as u64);
}

/// Timer-source diagnostics regression tests.
pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    // The HAL clock rate must match the active source. When the APIC timer
    // replaced the PIT fallback the HAL kept reporting 18 Hz while ticking at
    // 1 kHz, so uptime ran 55x fast.
    test_case!("timer_hal_rate_matches_active_source", {
        let expected = match active() {
            TimerSource::Pit => 18,
            TimerSource::Hpet | TimerSource::ApicTimer => 1_000_000 / TICK_INTERVAL_US,
        };
        test_eq!(crate::hal::get_tick_rate(), expected);
    });
}
