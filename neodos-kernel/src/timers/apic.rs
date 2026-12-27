use crate::log::LogSubsys;
use core::sync::atomic::{AtomicBool, Ordering};

// ── MSRs ───────────────────────────────────────────────────────────
const IA32_APIC_BASE: u32 = 0x1B;
const IA32_APIC_BASE_ENABLE: u64 = 1 << 11;
const IA32_APIC_BASE_ADDR_MASK: u64 = 0xFFFF_FFFF_FFFF_F000;

// ── Local APIC register offsets (MMIO from base) ───────────────────
const APIC_LVT_TIMER: u64       = 0x320;
const APIC_TIMER_INIT_COUNT: u64 = 0x380;
const APIC_TIMER_CUR_COUNT: u64 = 0x390;
const APIC_TIMER_DIVIDER: u64   = 0x3E0;
const APIC_SVR: u64             = 0x0F0;   // Spurious Interrupt Vector
const APIC_EOI: u64             = 0x0B0;

// ── LVT Timer bits ─────────────────────────────────────────────────
const APIC_LVT_TIMER_PERIODIC: u32    = 1 << 17;
const APIC_LVT_TIMER_ONE_SHOT: u32    = 0 << 17;

// ── Divider values ─────────────────────────────────────────────────
const APIC_DIVIDE_1: u32   = 0b1011;
const APIC_DIVIDE_2: u32   = 0b0000;
const APIC_DIVIDE_4: u32   = 0b0001;
const APIC_DIVIDE_8: u32   = 0b0010;
const APIC_DIVIDE_16: u32  = 0b0011;
const APIC_DIVIDE_32: u32  = 0b1000;
const APIC_DIVIDE_64: u32  = 0b1001;
const APIC_DIVIDE_128: u32 = 0b1010;

// ── State ──────────────────────────────────────────────────────────

/// Local APIC MMIO base address (0 if not initialized).
static mut APIC_BASE: u64 = 0;

/// Calibrated bus frequency in KHz (0 if not calibrated).
pub static mut APIC_BUS_KHZ: u64 = 0;

/// Set once the local APIC periodic timer is programmed; used to verify that
/// HPET periodic IRQ0 interrupts were disabled in favor of the APIC timer.
static APIC_TIMER_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_apic_timer_active() -> bool {
    APIC_TIMER_ACTIVE.load(Ordering::Acquire)
}

// ── MSR helpers ────────────────────────────────────────────────────

#[inline]
unsafe fn rdmsr(msr: u32) -> u64 {
    crate::hal::raw::raw_read_msr(msr)
}

// ── MMIO helpers ───────────────────────────────────────────────────

#[inline]
unsafe fn apic_read(offset: u64) -> u32 {
    crate::hal::mmio::read32((APIC_BASE + offset) as usize)
}

#[inline]
unsafe fn apic_write(offset: u64, val: u32) {
    crate::hal::mmio::write32((APIC_BASE + offset) as usize, val);
}

/// Set the LAPIC MMIO base and publish the EOI register address to the HAL.
#[inline]
unsafe fn set_apic_base(base: u64) {
    APIC_BASE = base;
    crate::hal::set_lapic_eoi_addr(base + APIC_EOI);
}

// ── Public API ─────────────────────────────────────────────────────

/// Return the calibrated APIC bus frequency in KHz (0 if not calibrated).
pub fn apic_bus_khz() -> u64 {
    unsafe { APIC_BUS_KHZ }
}

/// Check if the Local APIC is present and enabled.
/// Returns `true` if IA32_APIC_BASE MSR indicates APIC is enabled.
pub fn is_apic_present() -> bool {
    unsafe {
        let base = rdmsr(IA32_APIC_BASE);
        (base & IA32_APIC_BASE_ENABLE) != 0
    }
}

/// Initialize the Local APIC and configure its timer.
///
/// Steps:
/// 1. Read APIC base from MSR.
/// 2. Enable APIC via SVR (Spurious Interrupt Vector Register).
/// 3. Calibrate the APIC timer against the HPET.
/// 4. Configure LVT Timer in periodic mode with the target vector.
/// 5. Set divider and initial count.
///
/// Returns `true` if APIC timer was successfully configured.
pub fn init_apic_timer() -> bool {
    if !is_apic_present() {
        kerror!(LogSubsys::Apic, "Local APIC not present");
        return false;
    }

    unsafe {
        let base_msr = rdmsr(IA32_APIC_BASE);
        let base = base_msr & IA32_APIC_BASE_ADDR_MASK;
        APIC_BASE = base;
        crate::hal::set_lapic_eoi_addr(base + APIC_EOI);

        kinfo!(LogSubsys::Apic, "Local APIC at MMIO 0x{:x}", base);

        // Enable the APIC by setting the Spurious Interrupt Vector Register
        // bit 8 (APIC enable). Keep vector 0xFF as spurious.
        let svr = apic_read(APIC_SVR);
        apic_write(APIC_SVR, svr | (1 << 8) | 0xFF);

        // Calibrate APIC timer frequency against HPET
        let bus_khz = calibrate_apic_bus();
        APIC_BUS_KHZ = bus_khz;

        if bus_khz == 0 {
            kerror!(LogSubsys::Apic, "Failed to calibrate bus frequency");
            return false;
        }

        kinfo!(LogSubsys::Apic, "Bus frequency: {} KHz", bus_khz);

        // ── Disable legacy timer sources before enabling APIC timer ──
        // Mask IRQ0 on the master PIC (set bit 0 of PIC data port 0x21)
        // to prevent HPET/PIT from sending interrupts via the PIC.
        crate::hal::outb(0x21, crate::hal::inb(0x21) | 0x01);

        // Configure LVT Timer:
        //   - Periodic mode (bit 17 = 1)
        //   - Vector 32 (IRQ0 remap)
        //   - Not masked (bit 16 = 0)
        let vector: u32 = 32;
        let lvt = vector | APIC_LVT_TIMER_PERIODIC;
        apic_write(APIC_LVT_TIMER, lvt);

        // Set divider to 16 for finer granularity
        apic_write(APIC_TIMER_DIVIDER, APIC_DIVIDE_16);

        // Set initial count:
        // Target: TICK_INTERVAL_US microseconds
        // Counter runs at bus_khz / 16 KHz (with divider 16)
        let counter_khz = bus_khz / divider_value(APIC_DIVIDE_16);
        let ticks = (counter_khz * crate::timers::TICK_INTERVAL_US) / 1000;
        apic_write(APIC_TIMER_INIT_COUNT, ticks as u32);

        kinfo!(LogSubsys::Apic, "Timer configured: {} ticks per interval ({} µs)",
            ticks, crate::timers::TICK_INTERVAL_US);

        // Only one periodic interrupt source may remain active: stop HPET
        // timer 0 interrupts and legacy IRQ0 routing now that the APIC timer
        // is configured (#941).  The HPET main counter stays enabled for
        // calibration/timing reads.
        crate::timers::hpet::stop_periodic_interrupts();

        // Write EOI to clear any pending interrupts
        apic_write(APIC_EOI, 0);
    }
    APIC_TIMER_ACTIVE.store(true, Ordering::Release);

    true
}

/// Enable the Local APIC (SVR) of the current CPU without touching the
/// calibrated bus frequency, the legacy PIC or HPET. Used by APs after the BSP
/// has already run `init_apic_timer`.
pub fn init_apic_enable() -> bool {
    // CPUID.01H:EDX[9] — local APIC present on this package.
    if unsafe { core::arch::x86_64::__cpuid(1) }.edx & (1 << 9) == 0 {
        return false;
    }
    unsafe {
        // Software may enable the local APIC through IA32_APIC_BASE bit 11
        // even when firmware left it disabled. Without it the I/O APIC has no
        // delivery target and every IOAPIC interrupt (keyboard, timer) is
        // dropped. This is the single-CPU BSP path: APs call this from their
        // own bring-up, but a 1-vCPU machine has no AP to run it.
        let base_msr = rdmsr(IA32_APIC_BASE);
        if base_msr & IA32_APIC_BASE_ENABLE == 0 {
            crate::hal::raw::raw_write_msr(
                IA32_APIC_BASE,
                base_msr | IA32_APIC_BASE_ENABLE,
            );
        }
        if APIC_BASE == 0 {
            set_apic_base(rdmsr(IA32_APIC_BASE) & IA32_APIC_BASE_ADDR_MASK);
        }
        // Set APIC enable (bit 8) and spurious vector 0xFF.
        let svr = apic_read(APIC_SVR);
        apic_write(APIC_SVR, svr | (1 << 8) | 0xFF);
    }
    true
}

/// Program this CPU's LAPIC timer using the BSP-calibrated bus frequency.
///
/// Per-AP variant of [`init_apic_timer`]: it does **not** calibrate against the
/// HPET and does **not** mask the legacy PIC or HPET legacy replacement. It only
/// enables the local APIC and starts a periodic timer on vector 32, matching the
/// BSP so both CPUs run the same `timer_handler_asm` path.
pub fn init_apic_timer_ap() -> bool {
    if !is_apic_present() {
        return false;
    }
    let bus_khz = apic_bus_khz();
    if bus_khz == 0 {
        return false;
    }
    unsafe {
        if APIC_BASE == 0 {
            set_apic_base(rdmsr(IA32_APIC_BASE) & IA32_APIC_BASE_ADDR_MASK);
        }
        let svr = apic_read(APIC_SVR);
        apic_write(APIC_SVR, svr | (1 << 8) | 0xFF);

        let vector: u32 = 32;
        apic_write(APIC_LVT_TIMER, vector | APIC_LVT_TIMER_PERIODIC);
        apic_write(APIC_TIMER_DIVIDER, APIC_DIVIDE_16);

        let counter_khz = bus_khz / divider_value(APIC_DIVIDE_16);
        let ticks = (counter_khz * crate::timers::TICK_INTERVAL_US) / 1000;
        apic_write(APIC_TIMER_INIT_COUNT, ticks as u32);
        apic_write(APIC_EOI, 0);
    }
    APIC_TIMER_ACTIVE.store(true, Ordering::Release);
    true
}

/// Calibrate the APIC bus frequency using HPET as reference.
/// Returns bus frequency in KHz, or 0 on failure.
unsafe fn calibrate_apic_bus() -> u64 {
    // Check if HPET is available for calibration
    let hpet_base = crate::timers::hpet::hpet_mmio_base();
    if hpet_base == 0 {
        // No ACPI HPET table (e.g. VirtualBox): measure the APIC counter
        // directly against PIT channel 2 through the HAL reference clock. This
        // avoids depending on the TSC calibration (and on the assumption that
        // the TSC is stable), and works the same with HPET on or off.
        kwarn!(LogSubsys::Apic, "No HPET available for calibration, using PIT channel 2");
        let khz = calibrate_apic_bus_pit();
        if khz != 0 {
            return khz;
        }
        kwarn!(LogSubsys::Apic, "PIT calibration failed, using TSC");
        return calibrate_apic_bus_tsc();
    }

    // HPET counter frequency in Hz
    let fs_period = crate::timers::hpet::hpet_fs_period();
    if fs_period == 0 {
        return 0;
    }
    let hpet_hz = 1_000_000_000_000_000u64 / fs_period;

    // Configure APIC timer in one-shot mode for calibration
    apic_write(APIC_LVT_TIMER, 32 | APIC_LVT_TIMER_ONE_SHOT);

    // Measure: start APIC counter at a known value, wait for HPET to
    // elapse a known time, read remaining APIC count.
    const CALIBRATION_US: u32 = 1000; // 1 ms calibration period
    let hpet_ticks = (hpet_hz * CALIBRATION_US as u64) / 1_000_000;

    if hpet_ticks == 0 {
        return 0;
    }

    // Use a large initial count to avoid underflow
    let initial_count: u32 = 0xFFFF_FFFF;
    apic_write(APIC_TIMER_DIVIDER, APIC_DIVIDE_16);
    apic_write(APIC_TIMER_INIT_COUNT, initial_count);

    // Read HPET start time
    let hpet_start = crate::timers::hpet::read_raw_counter(hpet_base);

    // Wait for HPET to elapse CALIBRATION_US
    loop {
        let now = crate::timers::hpet::read_raw_counter(hpet_base);
        if now.wrapping_sub(hpet_start) >= hpet_ticks {
            break;
        }
        crate::hal::raw::raw_pause();
    }

    // Read remaining APIC count
    let remaining = apic_read(APIC_TIMER_CUR_COUNT);

    // Ticks elapsed = initial_count - remaining
    let elapsed = initial_count.wrapping_sub(remaining);

    if elapsed == 0 {
        return 0;
    }

    let bus_khz = bus_khz_from_elapsed(elapsed as u64, CALIBRATION_US);

    if bus_khz > MAX_PLAUSIBLE_BUS_KHZ {
        // Sanity check: bus frequency shouldn't exceed 10 GHz
        // This likely means the calibration loop didn't work correctly
        return 2_000_000; // default fallback: 2 GHz
    }

    bus_khz
}

/// Upper bound used to reject a calibration sample: no x86 APIC bus runs above
/// 10 GHz, so a larger value means the measurement loop failed.
const MAX_PLAUSIBLE_BUS_KHZ: u64 = 10_000_000;

/// Convert the number of APIC timer ticks observed in `calibration_us`
/// microseconds into the bus frequency in kHz.
///
/// The counter runs at `bus / 16` (divider 16), so
/// `bus_khz = elapsed * 16 * 1000 / calibration_us`.
#[inline]
fn bus_khz_from_elapsed(elapsed: u64, calibration_us: u32) -> u64 {
    if calibration_us == 0 || elapsed == 0 {
        return 0;
    }
    elapsed.saturating_mul(16_000) / calibration_us as u64
}

/// Calibrate the APIC bus frequency directly against PIT channel 2.
///
/// Takes three 10 ms samples and keeps the median to reject a sample disturbed
/// by an SMI or emulator jitter. Uses only the HAL reference clock and the
/// APIC counter, so it does not depend on HPET or the TSC.
unsafe fn calibrate_apic_bus_pit() -> u64 {
    const CALIBRATION_US: u32 = 10_000;
    const INITIAL_COUNT: u32 = 0xFFFF_FFFF;

    apic_write(APIC_LVT_TIMER, 32 | APIC_LVT_TIMER_ONE_SHOT);
    apic_write(APIC_TIMER_DIVIDER, APIC_DIVIDE_16);

    let mut samples = [0u64; 3];
    for sample in samples.iter_mut() {
        apic_write(APIC_TIMER_INIT_COUNT, INITIAL_COUNT);
        let (start, end) = crate::hal::timebase_measure_us(CALIBRATION_US, || {
            apic_read(APIC_TIMER_CUR_COUNT) as u64
        });
        let elapsed = start.wrapping_sub(end);
        if elapsed == 0 {
            return 0;
        }
        *sample = elapsed;
    }

    // Median of three without sorting (no allocation in early boot).
    let a = samples[0];
    let b = samples[1];
    let c = samples[2];
    let elapsed = a + b + c
        - a.min(b).min(c)
        - a.max(b).max(c);
    let bus_khz = bus_khz_from_elapsed(elapsed, CALIBRATION_US);
    if bus_khz < 1_000 || bus_khz > MAX_PLAUSIBLE_BUS_KHZ {
        return 0;
    }
    bus_khz
}

/// Calibrate the APIC bus frequency against the calibrated TSC.
///
/// Used when the HPET is absent. `tsc_khz()` is in TSC ticks per millisecond,
/// and the APIC counter runs at `bus / 16`, so a 1 ms window yields
/// `bus_khz = elapsed * 16`.
unsafe fn calibrate_apic_bus_tsc() -> u64 {
    let tsc_khz = crate::hal::tsc_khz();
    if tsc_khz == 0 {
        kerror!(LogSubsys::Apic, "TSC not calibrated; cannot measure APIC bus");
        return 0;
    }

    apic_write(APIC_LVT_TIMER, 32 | APIC_LVT_TIMER_ONE_SHOT);
    const CALIBRATION_US: u32 = 1000;
    let initial_count: u32 = 0xFFFF_FFFF;
    apic_write(APIC_TIMER_DIVIDER, APIC_DIVIDE_16);
    apic_write(APIC_TIMER_INIT_COUNT, initial_count);

    // One millisecond in TSC ticks (tsc_khz is ticks/ms).
    let wait_ticks = tsc_khz * CALIBRATION_US as u64 / 1000;
    let start = crate::hal::rdtsc();
    while crate::hal::rdtsc().wrapping_sub(start) < wait_ticks {
        crate::hal::raw::raw_pause();
    }

    let remaining = apic_read(APIC_TIMER_CUR_COUNT);
    let elapsed = initial_count.wrapping_sub(remaining);
    if elapsed == 0 {
        return 0;
    }

    let bus_khz = bus_khz_from_elapsed(elapsed as u64, CALIBRATION_US);
    if bus_khz == 0 || bus_khz > MAX_PLAUSIBLE_BUS_KHZ {
        return 2_000_000;
    }
    bus_khz
}

fn divider_value(div_reg: u32) -> u64 {
    match div_reg {
        APIC_DIVIDE_1 => 1,
        APIC_DIVIDE_2 => 2,
        APIC_DIVIDE_4 => 4,
        APIC_DIVIDE_8 => 8,
        APIC_DIVIDE_16 => 16,
        APIC_DIVIDE_32 => 32,
        APIC_DIVIDE_64 => 64,
        APIC_DIVIDE_128 => 128,
        _ => 16,
    }
}


/// Register APIC timer calibration regression tests.
pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;

    // 1 GHz bus with divider 16: 625_000 counter ticks per 10 ms.
    test_case!("apic_bus_khz_from_elapsed", {
        test_eq!(bus_khz_from_elapsed(625_000, 10_000), 1_000_000);
        test_eq!(bus_khz_from_elapsed(62_500, 1_000), 1_000_000);
        test_eq!(bus_khz_from_elapsed(0, 10_000), 0);
        test_eq!(bus_khz_from_elapsed(625_000, 0), 0);
    });

    // The PIT divisor for the 10 ms reference window must stay 11932.
    test_case!("hal_pit_divisor_10ms", {
        test_eq!(crate::hal::pit_divisor_for_us(10_000), 11_932);
        test_eq!(crate::hal::pit_divisor_for_us(1_000), 1_193);
        test_eq!(crate::hal::pit_divisor_for_us(0), 1);
    });
}
