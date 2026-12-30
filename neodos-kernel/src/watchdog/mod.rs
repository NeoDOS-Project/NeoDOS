//! A3.3 Watchdog subsystem — HPET-based kernel hang detection with NMI-like recovery.
//!
//! Detects kernel hangs by tracking whether the timer tick calls `watchdog_pet()`
//! within a 5-second window. On expiry, captures a crash dump via the existing
//! crash infrastructure and resets the machine.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::log::LogSubsys;
use crate::test_case;
use crate::test_eq;
use crate::test_true;

// ── Constants ──

/// Watchdog timeout in HPET ticks (5 seconds at typical 10 MHz = 50M ticks).
/// Computed from HPET_FS_PERIOD at init.
const WATCHDOG_TIMEOUT_US: u64 = 5_000_000; // 5 seconds in microseconds

/// Maximum number of recoverable watchdog NMIs before forced reset.
const MAX_NMI_RECOVERIES: u64 = 3;

/// KOBJ type identifier for watchdog stats
pub const WATCHDOG_KOBJ_ID: u64 = 0x5744_0000_0000_0001; // "WD\0\0..."

// ── Static state ──

/// Monotonic ID for each watchdog event.
static WATCHDOG_EVENT_ID: AtomicU64 = AtomicU64::new(0);

/// Counter of NMI-triggered watchdog events.
static WATCHDOG_NMI_COUNT: AtomicU64 = AtomicU64::new(0);

/// Number of successful crash dump writes.
static WATCHDOG_DUMP_WRITES: AtomicU64 = AtomicU64::new(0);

/// Number of successful recoveries (reset triggered).
static WATCHDOG_RECOVERIES: AtomicU64 = AtomicU64::new(0);

/// HPET counter value at last pet.
static WATCHDOG_LAST_PET_HPET: AtomicU64 = AtomicU64::new(0);

/// Whether the watchdog timer is armed.
static WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);

/// Whether we are currently in the watchdog NMI handler (prevents re-entry).
static WATCHDOG_IN_HANDLER: AtomicBool = AtomicBool::new(false);

/// Counter in HPET ticks for the timeout.
static WATCHDOG_TIMEOUT_TICKS: AtomicU64 = AtomicU64::new(0);

/// Counter of total watchdog checks.
static WATCHDOG_CHECKS: AtomicU64 = AtomicU64::new(0);

/// Counter of expiry events.
static WATCHDOG_EXPIRIES: AtomicU64 = AtomicU64::new(0);

/// True when HPET timer 1 is armed as an independent NMI watchdog source.
static WATCHDOG_NMI_ARMED: AtomicBool = AtomicBool::new(false);

// ── Initialization ──

/// Initialize the watchdog subsystem.
///
/// Must be called after HPET is initialized (Phase 2).
/// Computes the timeout tick count from HPET fs_period.
pub fn init_watchdog() {
    let period = crate::timers::hpet::hpet_fs_period();
    if period == 0 {
        kwarn!(LogSubsys::Watchdog, "HPET not available, watchdog disabled");
        return;
    }

    // Calculate ticks for 5 seconds
    let counter_hz = 1_000_000_000_000_000u64 / period;
    let ticks_needed = (counter_hz * WATCHDOG_TIMEOUT_US) / 1_000_000;

    WATCHDOG_TIMEOUT_TICKS.store(ticks_needed, Ordering::Relaxed);
    WATCHDOG_ARMED.store(true, Ordering::Relaxed);

    // Record initial pet timestamp
    let now = crate::timers::hpet::read_counter();
    WATCHDOG_LAST_PET_HPET.store(now, Ordering::Relaxed);

    // Independent NMI source (#997) needs the IOAPIC, which is initialised
    // later in boot (phase 2.91); see `init_nmi_source()`.
    WATCHDOG_NMI_ARMED.store(false, Ordering::Release);
    kinfo!(LogSubsys::Watchdog, "Watchdog armed: {} HPET ticks ({} us timeout; NMI source armed after IOAPIC init)",
        ticks_needed, WATCHDOG_TIMEOUT_US);
}

/// Arm the independent NMI watchdog source after the IOAPIC is initialised.
/// Uses HPET timer 1 as a one-shot 1 s comparator and routes legacy IRQ8/GSI8
/// as an NMI to the BSP; only valid once the APIC timer owns the periodic tick.
/// Falls back to tick-based checking if any prerequisite is unavailable.
pub fn init_nmi_source() -> bool {
    if !WATCHDOG_ARMED.load(Ordering::Relaxed) {
        return false;
    }
    if WATCHDOG_NMI_ARMED.load(Ordering::Acquire) {
        return true;
    }
    let hpet_ok = crate::timers::apic::is_apic_timer_active()
        && crate::timers::hpet::arm_watchdog_timer();
    let route_ok = if hpet_ok {
        crate::interrupts::ioapic::route_nmi_irq(8)
    } else {
        false
    };
    let nmi_ok = hpet_ok && route_ok;
    if hpet_ok && !nmi_ok {
        crate::timers::hpet::disarm_watchdog_timer();
    }
    WATCHDOG_NMI_ARMED.store(nmi_ok, Ordering::Release);
    if nmi_ok {
        kinfo!(LogSubsys::Watchdog, "Independent NMI watchdog source armed (HPET timer 1 / GSI8 NMI)");
    } else {
        kwarn!(LogSubsys::Watchdog,
            "Independent NMI watchdog unavailable (hpet={}, route={}); using tick fallback",
            hpet_ok, route_ok);
    }
    nmi_ok
}

// ── Petting ──

/// Pet the watchdog — resets the timeout counter.
///
/// Called from the timer tick handler (~1 ms). If the scheduler is alive
/// and making forward progress, this function is called regularly.
/// If the system hangs (e.g., spinlock deadlock, infinite loop), the
/// timer tick will stop calling this, and the watchdog will expiry.
#[inline]
pub fn watchdog_pet() {
    if !WATCHDOG_ARMED.load(Ordering::Relaxed) {
        return;
    }
    let now = crate::timers::hpet::read_counter();
    WATCHDOG_LAST_PET_HPET.store(now, Ordering::Relaxed);
    WATCHDOG_CHECKS.fetch_add(1, Ordering::Relaxed);
}

// ── Check ──

/// Check whether the watchdog has expired.
///
/// Called from the timer tick handler AFTER `watchdog_pet()`.
/// If the current HPET counter minus last pet exceeds the timeout,
/// the watchdog triggers.
#[inline]
pub fn watchdog_check() -> bool {
    if !WATCHDOG_ARMED.load(Ordering::Relaxed) {
        return false;
    }
    if WATCHDOG_IN_HANDLER.load(Ordering::Relaxed) {
        return false; // Already handling — prevent re-entry
    }

    let last = WATCHDOG_LAST_PET_HPET.load(Ordering::Relaxed);
    let now = crate::timers::hpet::read_counter();
    let elapsed = now.wrapping_sub(last);
    let timeout = WATCHDOG_TIMEOUT_TICKS.load(Ordering::Relaxed);

    if elapsed >= timeout {
        WATCHDOG_EXPIRIES.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    false
}

// ── NMI Trigger ──

/// Called when the watchdog expiry is detected.
///
/// Captures crash dump with CAUSE_WATCHDOG, publishes event, and resets.
/// This is analogous to an NMI handler in behaviour.
pub fn watchdog_trigger() {
    let rsp = unsafe { crate::hal::raw::raw_read_rsp() };
    let rip = unsafe { (rsp as *const u64).read() };
    watchdog_trigger_at(rip, rsp);
}

/// Trigger from a known context (NMI handler stack frame or tick handler).
pub fn watchdog_trigger_at(rip: u64, rsp: u64) {
    if WATCHDOG_IN_HANDLER.swap(true, Ordering::SeqCst) {
        return; // Already in handler
    }

    WATCHDOG_NMI_COUNT.fetch_add(1, Ordering::Relaxed);
    let event_id = WATCHDOG_EVENT_ID.fetch_add(1, Ordering::Relaxed);

    kerror!(LogSubsys::Watchdog, "\nWATCHDOG EXPIRED (event #{}) — kernel appears hung", event_id);
    kerror!(LogSubsys::Watchdog, "Last pet HPET counter value: {}",
        WATCHDOG_LAST_PET_HPET.load(Ordering::Relaxed));
    kerror!(LogSubsys::Watchdog, "Current HPET counter value: {}",
        crate::timers::hpet::read_counter());

    // 1. Publish NMI_WATCHDOG event
    let _ = crate::eventbus::EVENT_BUS.push_event(
        crate::eventbus::EVENT_NMI_WATCHDOG,
        crate::eventbus::SOURCE_KERNEL,
        0,
        event_id,
        WATCHDOG_NMI_COUNT.load(Ordering::Relaxed),
        0,
    );

    // 2. Dump crash to serial + RAM buffer
    crate::crash::dump_watchdog(rip, rsp, event_id);

    // 3. Try to write dump to disk (best-effort)
    watchdog_write_dump_to_disk();

    // 4. Increment recovery counter
    WATCHDOG_RECOVERIES.fetch_add(1, Ordering::Relaxed);

    // 5. Re-arm for next cycle if below max NMI count, otherwise reset
    let nmi_count = WATCHDOG_NMI_COUNT.load(Ordering::Relaxed);
    if nmi_count < MAX_NMI_RECOVERIES {
        kinfo!(LogSubsys::Watchdog, "Re-arming watchdog (NMI {}/{})", nmi_count, MAX_NMI_RECOVERIES);
        let now = crate::timers::hpet::read_counter();
        WATCHDOG_LAST_PET_HPET.store(now, Ordering::Relaxed);
        WATCHDOG_IN_HANDLER.store(false, Ordering::SeqCst);
    } else {
        kerror!(LogSubsys::Watchdog, "Max NMIs reached ({}). Forcing system reset.", MAX_NMI_RECOVERIES);
        watchdog_reset_system();
    }
}

/// True when the independent HPET/NMI watchdog source is armed.
pub fn watchdog_nmi_armed() -> bool {
    WATCHDOG_NMI_ARMED.load(Ordering::Acquire)
}

/// Called from the NMI handler before treating an NMI as a fatal fault.
/// Returns true when the NMI came from the watchdog HPET comparator (handled:
/// checks expiry and dumps/triggers if the last tick is stale), false when it
/// is a genuine hardware NMI.
pub fn handle_watchdog_nmi(rip: u64, rsp: u64) -> bool {
    if !WATCHDOG_NMI_ARMED.load(Ordering::Acquire) {
        return false;
    }
    if !crate::timers::hpet::take_watchdog_interrupt() {
        return false;
    }
    // Re-arm a one-shot comparator for the next period before checking expiry.
    crate::timers::hpet::rearm_watchdog_timer();
    if watchdog_check() {
        watchdog_trigger_at(rip, rsp);
    }
    true
}

/// Write the crash header to the timestamped dump file in `C:\Logs`.
///
/// Uses the `VfsNode` returned by `create` and writes to that inode (never the
/// volume root). Returns a short error string for logging.
pub(crate) fn write_crash_dump_to_vfs(
    vfs: &mut crate::fs::vfs::Vfs,
    header: &crate::crash::CrashDumpHeader,
) -> Result<(), &'static str> {
    let ts = header.timestamp;
    let path = alloc::format!("C:\\Logs\\WDT_{}.dmp", ts);

    let (drive_idx, _) = match vfs.resolve_path("C:\\Logs") {
        Ok(v) => v,
        Err(_) => {
            vfs.mkdir("C:\\Logs").map_err(|_| "mkdir C:\\Logs failed")?;
            vfs.resolve_path("C:\\Logs").map_err(|_| "resolve C:\\Logs failed")?
        }
    };

    let header_bytes = unsafe {
        core::slice::from_raw_parts(
            header as *const crate::crash::CrashDumpHeader as *const u8,
            core::mem::size_of::<crate::crash::CrashDumpHeader>(),
        )
    };

    let node = vfs.create(&path).map_err(|_| "create dump file failed")?;
    let written = vfs
        .write(drive_idx, node.inode, 0, header_bytes)
        .map_err(|_| "write dump file failed")?;
    if written != header_bytes.len() {
        return Err("short dump write");
    }
    Ok(())
}

/// Attempt to write the crash dump to disk (best-effort).
/// If I/O fails, the watchdog continues with the reset.
fn watchdog_write_dump_to_disk() {
    let dump_present = crate::crash::is_crash_dump_present();
    if !dump_present {
        kerror!(LogSubsys::Watchdog, "No crash dump present, skipping disk write");
        return;
    }

    let header = match crate::crash::read_dump_header() {
        Some(h) => h,
        None => {
            kerror!(LogSubsys::Watchdog, "Failed to read crash dump header, skipping disk write");
            return;
        }
    };

    // Best-effort, NON-BLOCKING disk write: the watchdog runs from the timer IRQ
    // and must never spin on the VFS lock that an interrupted thread may hold
    // (INV-3, Rule 3.5.1). If the filesystem is busy we skip the disk copy — the
    // dump is already in RAM and on serial.
    match crate::globals::try_with_vfs(|vfs| write_crash_dump_to_vfs(vfs, &header)) {
        Ok(Ok(())) => {
            WATCHDOG_DUMP_WRITES.fetch_add(1, Ordering::Relaxed);
            let ts = header.timestamp;
            kinfo!(LogSubsys::Watchdog, "Crash dump written to C:\\Logs\\WDT_{}.dmp", ts);
        }
        Ok(Err(e)) => {
            kerror!(LogSubsys::Watchdog, "Crash-dump disk write failed: {}", e);
        }
        Err(()) => {
            kerror!(LogSubsys::Watchdog, "VFS busy — skipping crash-dump disk write");
        }
    }
}

/// Force a controlled system reset via ACPI or QEMU debug port.
///
/// Uses the emergency path that skips the registry/page-cache flush: those take
/// blocking locks and the watchdog runs in the timer IRQ (INV-3, Rule 3.5.1).
fn watchdog_reset_system() -> ! {
    kerror!(LogSubsys::Watchdog, "*** SYSTEM RESET due to watchdog timeout ***");
    crate::power::coordinator::emergency_reboot();
}

// ── Stats ──

/// Get the number of NMI-triggered watchdog events.
pub fn watchdog_nmi_count() -> u64 {
    WATCHDOG_NMI_COUNT.load(Ordering::Relaxed)
}

/// Get the number of successful crash dump writes to disk.
pub fn watchdog_dump_writes() -> u64 {
    WATCHDOG_DUMP_WRITES.load(Ordering::Relaxed)
}

/// Get the number of successful recoveries (reset triggered).
pub fn watchdog_recoveries() -> u64 {
    WATCHDOG_RECOVERIES.load(Ordering::Relaxed)
}

/// Get the HPET counter value at the time of the last pet.
pub fn watchdog_last_pet_hpet() -> u64 {
    WATCHDOG_LAST_PET_HPET.load(Ordering::Relaxed)
}

/// Get the total number of watchdog checks performed.
pub fn watchdog_checks() -> u64 {
    WATCHDOG_CHECKS.load(Ordering::Relaxed)
}

/// Get the total number of watchdog expiry events.
pub fn watchdog_expiries() -> u64 {
    WATCHDOG_EXPIRIES.load(Ordering::Relaxed)
}

/// Get the current HPET counter value.
pub fn watchdog_current_hpet() -> u64 {
    crate::timers::hpet::read_counter()
}

/// Check if the watchdog is armed.
pub fn watchdog_is_armed() -> bool {
    WATCHDOG_ARMED.load(Ordering::Relaxed)
}

/// Check if we are currently in the watchdog handler.
pub fn watchdog_in_handler() -> bool {
    WATCHDOG_IN_HANDLER.load(Ordering::Relaxed)
}

/// Format watchdog stats as a string for KOBJ WATCHDOG display.
pub fn watchdog_stats_string() -> alloc::string::String {
    alloc::format!(
        "WDT Stats: armed={} in_handler={} nmi_count={} dump_writes={} recoveries={} \
         checks={} expiries={} last_pet_hpet={} current_hpet={}",
        watchdog_is_armed(), watchdog_in_handler(),
        watchdog_nmi_count(), watchdog_dump_writes(), watchdog_recoveries(),
        watchdog_checks(), watchdog_expiries(),
        watchdog_last_pet_hpet(), watchdog_current_hpet(),
    )
}

// ── Tests ──

pub fn register_watchdog_tests() {
    test_case!("watchdog_pet_resets_counter", {
        // Initialize HPET first (required for watchdog)
        if crate::timers::hpet::hpet_mmio_base() != 0 {
            // HPET available — run real test
            let before = watchdog_last_pet_hpet();
            watchdog_pet();
            let after = watchdog_last_pet_hpet();
            // Pet should update the counter to a newer value
            test_true!(after >= before);
        }
        // else: HPET not available, skip (soft pass)
    });

    test_case!("watchdog_stats_increment", {
        let before = watchdog_checks();
        watchdog_pet();
        let after = watchdog_checks();
        test_true!(after > before);
    });

    test_case!("watchdog_armed_state", {
        // Without proper HPET, watchdog may not be armed
        // Just verify the state functions don't panic
        let _ = watchdog_is_armed();
        let _ = watchdog_in_handler();
        let _ = watchdog_nmi_count();
        let _ = watchdog_dump_writes();
        let _ = watchdog_recoveries();
    });

    test_case!("watchdog_expiry_and_no_false_positive", {
        // #997: pet clears expiry, but a stale previous pet must be reported
        // as expired even without calling pet in the same check.
        if !watchdog_is_armed() {
            return Ok(());
        }
        watchdog_pet();
        test_true!(!watchdog_check());
        let now = crate::timers::hpet::read_counter();
        let timeout = WATCHDOG_TIMEOUT_TICKS.load(Ordering::Relaxed);
        if timeout > 0 {
            // Simulate a hang: last pet is old while HPET keeps running.
            WATCHDOG_LAST_PET_HPET.store(now.wrapping_sub(timeout + 1000), Ordering::Relaxed);
            test_true!(watchdog_check());
            let before = watchdog_expiries();
            test_true!(watchdog_expiries() >= before);
            // Re-pet must clear the expired condition (no false positive).
            watchdog_pet();
            test_true!(!watchdog_check());
        }
    });

    test_case!("watchdog_nmi_source_state", {
        // #997: on a platform with APIC timer + HPET + IOAPIC the independent
        // NMI source must be armed (verified in VBox/QEMU boots).
        if crate::timers::apic::is_apic_timer_active()
            && crate::timers::hpet::hpet_mmio_base() != 0
            && crate::interrupts::ioapic::is_active()
        {
            test_true!(watchdog_nmi_armed());
        }
        let _ = crate::timers::hpet::take_watchdog_interrupt();
    });

    test_case!("watchdog_trigger_no_reentry", {
        // Verify the re-entry guard works
        test_true!(!WATCHDOG_IN_HANDLER.load(Ordering::SeqCst));
        WATCHDOG_IN_HANDLER.store(true, Ordering::SeqCst);
        // Second call should be no-op
        watchdog_trigger();
        test_true!(WATCHDOG_IN_HANDLER.load(Ordering::SeqCst));
        WATCHDOG_IN_HANDLER.store(false, Ordering::SeqCst);
    });

    test_case!("watchdog_hang_detection_latency", {
        // Verify that the timeout ticks computation is correct
        let period = crate::timers::hpet::hpet_fs_period();
        let counter_hz = 1_000_000_000_000_000u64.checked_div(period).unwrap_or(0);
        let ticks_needed = (counter_hz * WATCHDOG_TIMEOUT_US) / 1_000_000;
        // 5 seconds at the detected frequency should be positive
        test_true!(ticks_needed > 0);
        // Should be less than 2^32 (within 32-bit HPET comparator range)
        test_true!(ticks_needed <= 0xFFFF_FFFF);
    });

    // #677: the watchdog runs from the timer IRQ and its dump path must NOT
    // block on the VFS lock (an interrupted thread can hold it with IF=1). With
    // the lock held, `try_with_vfs` must return `Err` immediately; the old
    // blocking `with_vfs` would deadlock the tester's own thread here.
    test_case!("watchdog_try_with_vfs_is_non_blocking", {
        let guard = crate::globals::VFS_NAMESPACE.lock();
        let res = crate::globals::try_with_vfs(|_| ());
        drop(guard);
        test_true!(res.is_err());
    });

    test_case!("watchdog_dump_writes_created_inode_with_timestamp", {
        use crate::fs::neodos_v2::{mkfs_ne2, NeoDosFsV2};
        use crate::fs::vfs::io::IoStack;
        use alloc::boxed::Box;

        let sectors = alloc::vec![[0u8; 512]; 2048];
        let dev_id = crate::fs::fsck::register_test_device(sectors);
        let io = IoStack::new(dev_id);
        mkfs_ne2(&io, 256, "WDT").unwrap();
        let fs = NeoDosFsV2::new(io).unwrap();
        let mut vfs = crate::fs::vfs::Vfs::new_test();
        vfs.mount('C', Box::new(fs)).unwrap();

        // Snapshot volume root inode (drive 2, inode 1) metadata.
        let root_before = vfs.stat(2, 1).unwrap();

        let mut header = crate::crash::CrashDumpHeader::new_zeroed();
        header.timestamp = 0x1234_ABCD;
        let res = write_crash_dump_to_vfs(&mut vfs, &header);
        test_true!(res.is_ok());

        let expected_path = alloc::format!("C:\\Logs\\WDT_{}.dmp", 0x1234_ABCDu64);
        test_true!(vfs.resolve_path("C:\\Logs\\WDT_.dmp").is_err());
        let (drive, node) = vfs.resolve_path(&expected_path).unwrap();
        test_eq!(drive, 2);
        test_true!(node.inode != 1);
        let header_size = core::mem::size_of::<crate::crash::CrashDumpHeader>();
        test_eq!(node.size as usize, header_size);

        let mut buf = alloc::vec![0u8; header_size];
        let n = vfs.read(2, node.inode, 0, &mut buf).unwrap();
        test_eq!(n, header_size);
        test_eq!(&buf[0..4], &crate::crash::CRASH_DUMP_MAGIC);
        let ts = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        test_eq!(ts, 0x1234_ABCD);

        // Root inode must not have been overwritten.
        let root_after = vfs.stat(2, 1).unwrap();
        test_eq!(root_after.size, root_before.size);
        test_eq!(root_after.mode, root_before.mode);
        let mut root_bytes = [0u8; 4];
        if let Ok(n) = vfs.read(2, 1, 0, &mut root_bytes) {
            test_true!(n == 0 || root_bytes != crate::crash::CRASH_DUMP_MAGIC);
        }

        let _ = crate::globals::BLOCK_DEVICES.lock().force_remove(dev_id);
    });
}
