use crate::hal::acpi::{self, AcpiSdtHeader, Rsdp};
use crate::log::LogSubsys;

// ── ACPI table signatures ──────────────────────────────────────────
const HPET_SIGNATURE: [u8; 4] = *b"HPET";
const RSDT_SIGNATURE: [u8; 4] = *b"RSDT";
const XSDT_SIGNATURE: [u8; 4] = *b"XSDT";
const MCFG_SIGNATURE: [u8; 4] = *b"MCFG";
const APIC_SIGNATURE: [u8; 4] = *b"APIC";

// ── HPET MMIO register offsets ─────────────────────────────────────
const HPET_GEN_CAP_ID: u64       = 0x000;
const HPET_GEN_CONFIG: u64       = 0x010;
const HPET_GEN_INT_STATUS: u64   = 0x020;
const HPET_MAIN_COUNTER: u64     = 0x0F0;
const HPET_TIMER0_CFG: u64       = 0x100;
const HPET_TIMER0_COMPARATOR: u64 = 0x108;
const HPET_TIMER1_CFG: u64        = 0x120;
const HPET_TIMER1_COMPARATOR: u64 = 0x128;

// ── HPET configuration bits ────────────────────────────────────────
const HPET_CFG_ENABLE: u64       = 1 << 0;
const HPET_CFG_LEGACY: u64       = 1 << 1;

const HPET_TIMER_TYPE: u64       = 1 << 1;   // 0=edge, 1=level
const HPET_TIMER_INT_ENABLE: u64 = 1 << 2;
const HPET_TIMER_PERIODIC: u64   = 1 << 3;
const HPET_TIMER_SET_VAL: u64    = 1 << 6;   // force timer to use comparator value

// ── ACPI HPET table ────────────────────────────────────────────────
#[repr(C, packed)]
struct AcpiHpet {
    header: AcpiSdtHeader,
    hardware_rev_id: u32,
    base_addr: GenericAddr,
    hpet_number: u8,
    min_period: u16,
    page_protect: u8,
}

#[repr(C, packed)]
struct GenericAddr {
    address_space_id: u8,
    register_bit_width: u8,
    register_bit_offset: u8,
    access_size: u8,
    address: u64,
}

// ── MMIO access helpers ────────────────────────────────────────────

#[inline]
unsafe fn hpet_read(base: u64, offset: u64) -> u64 {
    crate::hal::mmio::read64((base + offset) as usize)
}

#[inline]
unsafe fn hpet_write(base: u64, offset: u64, val: u64) {
    crate::hal::mmio::write64((base + offset) as usize, val);
}

// ── ACPI MCFG (PCI Express MMIO config space) table ────────────────

#[repr(C, packed)]
struct AcpiMcfg {
    header: AcpiSdtHeader,
    reserved: [u8; 8],
    // Followed by one or more McfgEntry
}

#[repr(C, packed)]
struct McfgEntry {
    base_addr: u64,
    segment_group: u16,
    start_bus: u8,
    end_bus: u8,
    reserved: [u8; 4],
}

/// Find the MCFG table by scanning RSDP → RSDT/XSDT.
fn find_mcfg_table() -> Option<&'static AcpiMcfg> {
    let rsdp = acpi::find_rsdp(unsafe { crate::timers::BOOT_RSDP_ADDR })?;
    let sdt: Option<&'static AcpiSdtHeader>;

    if rsdp.revision >= 2 && rsdp.xsdt_addr != 0 {
        let xsdt_ptr = rsdp.xsdt_addr as *const AcpiSdtHeader;
        unsafe {
            let sig = core::ptr::read_unaligned(core::ptr::addr_of!((*xsdt_ptr).signature));
            if sig != XSDT_SIGNATURE { return None; }
            let len = core::ptr::read_unaligned(core::ptr::addr_of!((*xsdt_ptr).length)) as usize;
            let entry_count = (len - core::mem::size_of::<AcpiSdtHeader>()) / 8;
            let entries = core::slice::from_raw_parts(
                (rsdp.xsdt_addr + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u64,
                entry_count,
            );
            sdt = acpi::find_table_in_xsdt(entries, &MCFG_SIGNATURE);
        }
    } else {
        let rsdt_ptr = rsdp.rsdt_addr as u64 as *const AcpiSdtHeader;
        unsafe {
            let sig = core::ptr::read_unaligned(core::ptr::addr_of!((*rsdt_ptr).signature));
            if sig != RSDT_SIGNATURE { return None; }
            let len = core::ptr::read_unaligned(core::ptr::addr_of!((*rsdt_ptr).length)) as usize;
            let entry_count = (len - core::mem::size_of::<AcpiSdtHeader>()) / 4;
            let entries = core::slice::from_raw_parts(
                (rsdp.rsdt_addr as u64 + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u32,
                entry_count,
            );
            sdt = acpi::find_table_in_rsdt(entries, &MCFG_SIGNATURE);
        }
    }

    unsafe {
        let header = sdt?;
        Some(&*(header as *const AcpiSdtHeader as *const AcpiMcfg))
    }
}

/// Extract the first ECAM base address from the MCFG table.
/// Returns (base_addr, segment_group, start_bus, end_bus) or None.
pub fn get_ecam_info() -> Option<(u64, u16, u8, u8)> {
    let mcfg = find_mcfg_table()?;
    let header_size = core::mem::size_of::<AcpiSdtHeader>() as u32;
    let mcfg_fixed = core::mem::size_of::<AcpiMcfg>() as u32;
    let entry_size = core::mem::size_of::<McfgEntry>() as u32;
    let hdr_len = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(mcfg.header.length)) };
    let data_avail = hdr_len.saturating_sub(header_size);
    let entries_bytes = data_avail.saturating_sub(mcfg_fixed - header_size);
    if entries_bytes < entry_size {
        return None;
    }
    unsafe {
        let entry_ptr = (mcfg as *const AcpiMcfg as u64 + mcfg_fixed as u64) as *const McfgEntry;
        let entry = &*entry_ptr;
        if entry.base_addr == 0 {
            return None;
        }
        Some((entry.base_addr, entry.segment_group, entry.start_bus, entry.end_bus))
    }
}

// ── ACPI MADT (Multiple APIC Description Table) ────────────────────

#[repr(C, packed)]
struct AcpiMadt {
    header: AcpiSdtHeader,
    local_apic_addr: u32,
    flags: u32,
    // Followed by interrupt controller structures (MADT entries)
}

#[repr(C, packed)]
struct MadtEntryHeader {
    entry_type: u8,
    record_length: u8,
}

#[repr(C, packed)]
struct MadtIoApic {
    header: MadtEntryHeader,
    ioapic_id: u8,
    _reserved: u8,
    ioapic_addr: u32,
    gsi_base: u32,
}

#[repr(C, packed)]
struct MadtIsoOverride {
    header: MadtEntryHeader,
    bus: u8,
    source: u8,
    gsi: u32,
    flags: u16,
}

/// Find the MADT table.
fn find_madt_table() -> Option<&'static AcpiMadt> {
    let rsdp = acpi::find_rsdp(unsafe { crate::timers::BOOT_RSDP_ADDR })?;
    let sdt: Option<&'static AcpiSdtHeader>;

    if rsdp.revision >= 2 && rsdp.xsdt_addr != 0 {
        let xsdt_ptr = rsdp.xsdt_addr as *const AcpiSdtHeader;
        unsafe {
            let sig = core::ptr::read_unaligned(core::ptr::addr_of!((*xsdt_ptr).signature));
            if sig != XSDT_SIGNATURE { return None; }
            let len = core::ptr::read_unaligned(core::ptr::addr_of!((*xsdt_ptr).length)) as usize;
            let entry_count = (len - core::mem::size_of::<AcpiSdtHeader>()) / 8;
            let entries = core::slice::from_raw_parts(
                (rsdp.xsdt_addr + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u64,
                entry_count,
            );
            sdt = acpi::find_table_in_xsdt(entries, &APIC_SIGNATURE);
        }
    } else {
        let rsdt_ptr = rsdp.rsdt_addr as u64 as *const AcpiSdtHeader;
        unsafe {
            let sig = core::ptr::read_unaligned(core::ptr::addr_of!((*rsdt_ptr).signature));
            if sig != RSDT_SIGNATURE { return None; }
            let len = core::ptr::read_unaligned(core::ptr::addr_of!((*rsdt_ptr).length)) as usize;
            let entry_count = (len - core::mem::size_of::<AcpiSdtHeader>()) / 4;
            let entries = core::slice::from_raw_parts(
                (rsdp.rsdt_addr as u64 + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u32,
                entry_count,
            );
            sdt = acpi::find_table_in_rsdt(entries, &APIC_SIGNATURE);
        }
    }

    unsafe {
        let header = sdt?;
        Some(&*(header as *const AcpiSdtHeader as *const AcpiMadt))
    }
}

/// Iterate MADT entries and return the first I/O APIC found.
/// Returns (ioapic_addr, gsi_base).
pub fn find_ioapic() -> Option<(u32, u32)> {
    let madt = find_madt_table()?;
    let madt_header_size = core::mem::size_of::<AcpiMadt>() as u32;
    let total_len = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(madt.header.length)) };
    if total_len <= madt_header_size {
        return None;
    }
    let data_ptr = madt as *const AcpiMadt as u64;
    let mut offset = madt_header_size as u64;
    while offset + 2 <= total_len as u64 {
        unsafe {
            let entry = (data_ptr + offset) as *const MadtEntryHeader;
            let entry_type = (*entry).entry_type;
            let record_length = (*entry).record_length as u64;
            if record_length < 2 { break; }
            if entry_type == 1 && record_length >= 12 {
                let ioapic = (data_ptr + offset) as *const MadtIoApic;
                let addr = core::ptr::read_unaligned(core::ptr::addr_of!((*ioapic).ioapic_addr));
                let gsi = core::ptr::read_unaligned(core::ptr::addr_of!((*ioapic).gsi_base));
                if addr != 0 {
                    return Some((addr, gsi));
                }
            }
            offset += record_length;
        }
    }
    None
}

/// Dump MADT processor entries for SMP debug
pub fn dump_madt() {
    crate::serial_println!("[MADT] dump_madt called");
    let madt = match find_madt_table() {
        Some(m) => m,
        None => { crate::serial_println!("[MADT] not found - find_madt_table returned None"); return; }
    };
    let madt_header_size = core::mem::size_of::<AcpiMadt>() as u32;
    let total_len = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(madt.header.length)) };
    let local_apic = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(madt.local_apic_addr)) };
    let flags = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(madt.flags)) };
    crate::serial_println!("[MADT] local_apic_addr=0x{:x} flags=0x{:x} len={}", local_apic, flags, total_len);
    let data_ptr = madt as *const AcpiMadt as u64;
    let mut offset = madt_header_size as u64;
    let mut cpu_count = 0;
    while offset + 2 <= total_len as u64 {
        unsafe {
            let entry = (data_ptr + offset) as *const MadtEntryHeader;
            let entry_type = (*entry).entry_type;
            let record_length = (*entry).record_length as u64;
            if record_length < 2 { break; }
            if entry_type == 0 && record_length >= 8 {
                // Processor Local APIC
                let lapic = (data_ptr + offset) as *const MadtProcessorLocalApic;
                let apic_id = core::ptr::read_unaligned(core::ptr::addr_of!((*lapic).apic_id));
                let flags = core::ptr::read_unaligned(core::ptr::addr_of!((*lapic).flags));
                crate::serial_println!("[MADT] CPU{} apic_id={} flags=0x{:x} enabled={}", cpu_count, apic_id, flags, (flags & 1) != 0);
                cpu_count += 1;
            } else if entry_type == 9 && record_length >= 16 {
                // Processor Local x2APIC
                let x2apic = (data_ptr + offset) as *const MadtProcessorLocalX2Apic;
                let apic_id = core::ptr::read_unaligned(core::ptr::addr_of!((*x2apic).apic_id));
                let flags = core::ptr::read_unaligned(core::ptr::addr_of!((*x2apic).flags));
                crate::serial_println!("[MADT] X2APIC apic_id={} flags=0x{:x}", apic_id, flags);
                cpu_count += 1;
            } else if entry_type == 1 {
                let ioapic = (data_ptr + offset) as *const MadtIoApic;
                let ioapic_id = core::ptr::read_unaligned(core::ptr::addr_of!((*ioapic).ioapic_id));
                let ioapic_addr = core::ptr::read_unaligned(core::ptr::addr_of!((*ioapic).ioapic_addr));
                let gsi_base = core::ptr::read_unaligned(core::ptr::addr_of!((*ioapic).gsi_base));
                crate::serial_println!("[MADT] IOAPIC id={} addr=0x{:x} gsi_base={}", ioapic_id, ioapic_addr, gsi_base);
            }
            offset += record_length;
        }
    }
    crate::serial_println!("[MADT] total CPUs from MADT={}", cpu_count);
}

#[repr(C, packed)]
struct MadtProcessorLocalApic {
    header: MadtEntryHeader,
    acpi_processor_id: u8,
    apic_id: u8,
    flags: u32,
}

#[repr(C, packed)]
struct MadtProcessorLocalX2Apic {
    header: MadtEntryHeader,
    _reserved: u16,
    apic_id: u32,
    flags: u32,
    acpi_processor_uid: u32,
}

/// Return the enabled processor APIC IDs advertised by the MADT, in table
/// order.  Used by SMP bring-up so APIC IDs are not assumed linear or BSP=0.
pub fn madt_lapic_ids() -> alloc::vec::Vec<u32> {
    let mut ids = alloc::vec::Vec::new();
    let Some(madt) = find_madt_table() else { return ids; };
    let madt_header_size = core::mem::size_of::<AcpiMadt>() as u32;
    let total_len = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(madt.header.length)) };
    if total_len <= madt_header_size {
        return ids;
    }
    let data_ptr = madt as *const AcpiMadt as u64;
    let mut offset = madt_header_size as u64;
    while offset + 2 <= total_len as u64 {
        unsafe {
            let entry = (data_ptr + offset) as *const MadtEntryHeader;
            let entry_type = (*entry).entry_type;
            let record_length = (*entry).record_length as u64;
            if record_length < 2 { break; }
            if entry_type == 0 && record_length >= 8 {
                let lapic = (data_ptr + offset) as *const MadtProcessorLocalApic;
                let apic_id = core::ptr::read_unaligned(core::ptr::addr_of!((*lapic).apic_id));
                let flags = core::ptr::read_unaligned(core::ptr::addr_of!((*lapic).flags));
                if (flags & 1) != 0 && !ids.contains(&(apic_id as u32)) {
                    ids.push(apic_id as u32);
                }
            } else if entry_type == 9 && record_length >= 16 {
                let x2apic = (data_ptr + offset) as *const MadtProcessorLocalX2Apic;
                let apic_id = core::ptr::read_unaligned(core::ptr::addr_of!((*x2apic).apic_id));
                let flags = core::ptr::read_unaligned(core::ptr::addr_of!((*x2apic).flags));
                if (flags & 1) != 0 && !ids.contains(&apic_id) {
                    ids.push(apic_id);
                }
            }
            offset += record_length;
        }
    }
    ids
}

/// Return all ISA interrupt source overrides from the MADT.
pub fn get_isa_overrides() -> alloc::vec::Vec<(u8, u32, u16)> {
    let mut overrides = alloc::vec::Vec::new();
    let madt = match find_madt_table() {
        Some(m) => m,
        None => return overrides,
    };
    let madt_header_size = core::mem::size_of::<AcpiMadt>() as u32;
    let total_len = madt.header.length;
    if total_len <= madt_header_size {
        return overrides;
    }
    let data_ptr = madt as *const AcpiMadt as u64;
    let mut offset = madt_header_size as u64;
    while offset + 2 <= total_len as u64 {
        unsafe {
            let entry = (data_ptr + offset) as *const MadtEntryHeader;
            let entry_type = (*entry).entry_type;
            let record_length = (*entry).record_length as u64;
            if record_length < 2 { break; }
            if entry_type == 2 && record_length >= 10 {
                let iso = (data_ptr + offset) as *const MadtIsoOverride;
                overrides.push(((*iso).source, (*iso).gsi, (*iso).flags));
            }
            offset += record_length;
        }
    }
    overrides
}

/// Find the HPET ACPI table by scanning RSDP → RSDT/XSDT → HPET.
fn find_hpet_table() -> Option<&'static AcpiHpet> {
    let rsdp = acpi::find_rsdp(unsafe { crate::timers::BOOT_RSDP_ADDR })?;
    let hpetsdt: Option<&'static AcpiSdtHeader>;

    if rsdp.revision >= 2 && rsdp.xsdt_addr != 0 {
        // Use XSDT (64-bit table pointers)
        let xsdt_ptr = rsdp.xsdt_addr as *const AcpiSdtHeader;
        unsafe {
            let sig = core::ptr::read_unaligned(core::ptr::addr_of!((*xsdt_ptr).signature));
            if sig != XSDT_SIGNATURE {
                return None;
            }
            let len = core::ptr::read_unaligned(core::ptr::addr_of!((*xsdt_ptr).length)) as usize;
            let entry_count = (len - core::mem::size_of::<AcpiSdtHeader>()) / 8;
            let entries = core::slice::from_raw_parts(
                (rsdp.xsdt_addr + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u64,
                entry_count,
            );
            hpetsdt = acpi::find_table_in_xsdt(entries, &HPET_SIGNATURE);
        }
    } else {
        // Use RSDT (32-bit table pointers)
        let rsdt_ptr = rsdp.rsdt_addr as u64 as *const AcpiSdtHeader;
        unsafe {
            let sig = core::ptr::read_unaligned(core::ptr::addr_of!((*rsdt_ptr).signature));
            if sig != RSDT_SIGNATURE {
                return None;
            }
            let len = core::ptr::read_unaligned(core::ptr::addr_of!((*rsdt_ptr).length)) as usize;
            let entry_count = (len - core::mem::size_of::<AcpiSdtHeader>()) / 4;
            let entries = core::slice::from_raw_parts(
                (rsdp.rsdt_addr as u64 + core::mem::size_of::<AcpiSdtHeader>() as u64) as *const u32,
                entry_count,
            );
            hpetsdt = acpi::find_table_in_rsdt(entries, &HPET_SIGNATURE);
        }
    }

    unsafe {
        let header = hpetsdt?;
        Some(&*(header as *const AcpiSdtHeader as *const AcpiHpet))
    }
}

// ── Public API ─────────────────────────────────────────────────────

/// Global HPET MMIO base address, programmed into HPET_BASE on init.
static mut HPET_MMIO_BASE: u64 = 0;

/// Counter period in femtoseconds, from HPET capabilities.
pub static mut HPET_FS_PERIOD: u64 = 0;

/// Return the HPET MMIO base address (0 if not initialized).
pub fn hpet_mmio_base() -> u64 {
    unsafe { HPET_MMIO_BASE }
}

/// Return the HPET counter period in femtoseconds (0 if not initialized).
pub fn hpet_fs_period() -> u64 {
    unsafe { HPET_FS_PERIOD }
}

/// Read the raw HPET main counter value at a given MMIO base.
/// Used by the APIC timer calibration code.
pub unsafe fn read_raw_counter(base: u64) -> u64 {
    if base != 0 {
        hpet_read(base, HPET_MAIN_COUNTER)
    } else {
        0
    }
}

/// Read the HPET general configuration register.

/// Write the HPET general configuration register.

/// Initialize the HPET timer.
///
/// 1. Locate the HPET ACPI table via RSDP → RSDT/XSDT.
/// 2. Read the MMIO base address and counter period.
/// 3. Configure timer 0 in periodic mode.
/// 4. Route interrupt to IRQ0 (legacy replacement).
/// 5. Set comparator for `TICK_INTERVAL_US` (1 ms at 1 KHz).
/// 6. Enable the main counter.
///
/// Returns `true` if HPET was successfully initialized.
pub fn init_hpet() -> bool {
    let hpet = match find_hpet_table() {
        Some(h) => h,
        None => {
            kerror!(LogSubsys::Hpet, "ACPI HPET table not found");
            return false;
        }
    };

    let base_addr;
    let fs_period;
    unsafe {
        base_addr = hpet.base_addr.address;
        fs_period = read_hpet_fs_period(base_addr);
    }

    if base_addr == 0 {
        kerror!(LogSubsys::Hpet, "Invalid HPET base address");
        return false;
    }

    kinfo!(LogSubsys::Hpet, "Found at MMIO 0x{:x}, period={} fs",
        base_addr, fs_period);

    // Calculate comparator value for TICK_INTERVAL_US
    // counter_period = fs_period * 10^-15 seconds per tick
    // ticks_needed = (TICK_INTERVAL_US * 10^-6) / (fs_period * 10^-15)
    //            = TICK_INTERVAL_US * 10^9 / fs_period
    let counter_hz = 1_000_000_000_000_000u64 / fs_period;
    let ticks_needed = (counter_hz * crate::timers::TICK_INTERVAL_US) / 1_000_000;

    kdebug!(LogSubsys::Hpet, "Counter freq: {} Hz, ticks/interval: {}",
        counter_hz, ticks_needed);

    if ticks_needed == 0 || ticks_needed > 0xFFFF_FFFF {
        kerror!(LogSubsys::Hpet, "Invalid comparator value {}", ticks_needed);
        return false;
    }

    unsafe {
        // Disable HPET while configuring
        hpet_write(base_addr, HPET_GEN_CONFIG, 0);

        // Check that timer 0 supports periodic mode.
        // Bit 4 of timer config = periodic mode capable.
        let t0_cap = hpet_read(base_addr, HPET_TIMER0_CFG);
        if t0_cap & (1u64 << 4) == 0 {
            kerror!(LogSubsys::Hpet, "Timer 0 does not support periodic mode");
            return false;
        }

        // Configure timer 0:
        //   - Periodic mode (bit 3 = 1)
        //   - Interrupt enable (bit 2 = 1)
        //   - Use 32-bit mode for easier compat (clear bit 5)
        //   - Clear routing bits; defaults to IRQ0
        let t0_cfg = HPET_TIMER_INT_ENABLE | HPET_TIMER_PERIODIC;
        hpet_write(base_addr, HPET_TIMER0_CFG, t0_cfg);

        // Set comparator to target interval.
        hpet_write(base_addr, HPET_TIMER0_COMPARATOR, ticks_needed);

        // Enable legacy replacement: HPET timer 0 -> IRQ0, timer 1 -> IRQ8 (RTC).
        // This disables the PIT and RTC via PIC directly.
        // Enable main counter.
        hpet_write(base_addr, HPET_GEN_CONFIG, HPET_CFG_ENABLE | HPET_CFG_LEGACY);

        // Store for later use (e.g., APIC calibration)
        HPET_MMIO_BASE = base_addr;
        HPET_FS_PERIOD = fs_period;
    }

    kinfo!(LogSubsys::Hpet, "Timer 0 configured: {} Hz ({} µs per tick)",
        counter_hz / ticks_needed, crate::timers::TICK_INTERVAL_US);

    true
}

/// Read the HPET counter period in femtoseconds from the capabilities register.
unsafe fn read_hpet_fs_period(base_addr: u64) -> u64 {
    let cap = hpet_read(base_addr, HPET_GEN_CAP_ID);
    // Bits 31:32 = counter clock period in femtoseconds
    cap >> 32
}

/// Stop HPET timer 0 periodic interrupts and legacy IRQ0 routing once the
/// APIC timer is active.  The main counter keeps running so `read_counter()`
/// remains usable for calibration/watchdog diagnostics (#941).
pub fn stop_periodic_interrupts() {
    unsafe {
        let base = HPET_MMIO_BASE;
        if base == 0 {
            return;
        }
        // Clear interrupt enable + periodic mode on timer 0.
        hpet_write(base, HPET_TIMER0_CFG, 0);
        let cfg = hpet_read(base, HPET_GEN_CONFIG);
        hpet_write(base, HPET_GEN_CONFIG, cfg & !HPET_CFG_LEGACY);
    }
}

/// True if the HPET can still generate periodic IRQ0 interrupts.
pub fn periodic_interrupts_enabled() -> bool {
    unsafe {
        let base = HPET_MMIO_BASE;
        if base == 0 {
            return false;
        }
        let cfg = hpet_read(base, HPET_GEN_CONFIG);
        let t0 = hpet_read(base, HPET_TIMER0_CFG);
        // Only a periodic timer 0 counts as a kernel tick source; the
        // watchdog's one-shot timer 0 comparator (routed as NMI) is not one
        // (#941/#997).
        (cfg & HPET_CFG_ENABLE != 0)
            && (t0 & HPET_TIMER_INT_ENABLE) != 0
            && (t0 & HPET_TIMER_PERIODIC) != 0
    }
}

/// IEEE/ACPI period (ticks) and mode for the dedicated watchdog timer.
static WATCHDOG_PERIOD_TICKS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
static WATCHDOG_ONESHOT: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Arm HPET timer 1 as the watchdog NMI comparator (legacy IRQ8/GSI8, which
/// the watchdog routes through the IOAPIC as NMI).  Timer 1 is a one-shot
/// comparator re-armed from the NMI handler so it works even when periodic
/// mode is unsupported (#997); timer 0 remains free for the kernel tick.
pub fn arm_watchdog_timer() -> bool {
    unsafe {
        let base = HPET_MMIO_BASE;
        if base == 0 {
            return false;
        }
        let fs_period = HPET_FS_PERIOD;
        if fs_period == 0 {
            return false;
        }
        let period_ticks = (1_000_000_000_000_000u64 / fs_period).max(1); // 1 second
        let t1_cap = hpet_read(base, HPET_TIMER1_CFG);
        let cfg = hpet_read(base, HPET_GEN_CONFIG);
        hpet_write(base, HPET_GEN_CONFIG, cfg & !HPET_CFG_LEGACY);
        hpet_write(base, HPET_TIMER1_CFG, 0);
        // Clear any stale timer-1 interrupt status (write-1-to-clear).
        hpet_write(base, HPET_GEN_INT_STATUS, 1u64 << 1);
        let now = hpet_read(base, HPET_MAIN_COUNTER);
        hpet_write(base, HPET_TIMER1_COMPARATOR, now.wrapping_add(period_ticks));
        let mut t1_cfg = HPET_TIMER_INT_ENABLE;
        if t1_cap & (1u64 << 5) == 0 {
            // Timer is not 64-bit capable: force 32-bit comparator mode.
            t1_cfg |= 1u64 << 5;
        }
        WATCHDOG_PERIOD_TICKS.store(period_ticks, core::sync::atomic::Ordering::Relaxed);
        WATCHDOG_ONESHOT.store(true, core::sync::atomic::Ordering::Relaxed);
        hpet_write(base, HPET_TIMER1_CFG, t1_cfg);
        // Legacy replacement routes timer 1 to IRQ8 (GSI8); the IOAPIC pin is
        // reprogrammed to NMI delivery by the watchdog initialisation.
        hpet_write(base, HPET_GEN_CONFIG, cfg | HPET_CFG_ENABLE | HPET_CFG_LEGACY);
        true
    }
}

/// Re-arm the one-shot watchdog comparator for the next second.
pub fn rearm_watchdog_timer() {
    if !WATCHDOG_ONESHOT.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    unsafe {
        let base = HPET_MMIO_BASE;
        if base == 0 {
            return;
        }
        let period = WATCHDOG_PERIOD_TICKS.load(core::sync::atomic::Ordering::Relaxed);
        if period == 0 {
            return;
        }
        let now = hpet_read(base, HPET_MAIN_COUNTER);
        hpet_write(base, HPET_TIMER1_COMPARATOR, now.wrapping_add(period));
    }
}

/// Disable the watchdog HPET timer comparator.
pub fn disarm_watchdog_timer() {
    unsafe {
        let base = HPET_MMIO_BASE;
        if base == 0 {
            return;
        }
        hpet_write(base, HPET_TIMER1_CFG, 0);
        let cfg = hpet_read(base, HPET_GEN_CONFIG);
        hpet_write(base, HPET_GEN_CONFIG, cfg & !HPET_CFG_LEGACY);
        hpet_write(base, HPET_GEN_INT_STATUS, 1u64 << 1);
        WATCHDOG_ONESHOT.store(false, core::sync::atomic::Ordering::Relaxed);
    }
}

/// True (and clears the pending status bit) if HPET timer 1 raised the
/// interrupt that triggered the current NMI.
pub fn take_watchdog_interrupt() -> bool {
    unsafe {
        let base = HPET_MMIO_BASE;
        if base == 0 {
            return false;
        }
        let status = hpet_read(base, HPET_GEN_INT_STATUS);
        if status & (1u64 << 1) != 0 {
            hpet_write(base, HPET_GEN_INT_STATUS, 1u64 << 1);
            return true;
        }
        // Some emulated HPETs (VirtualBox) route the legacy timer-1
        // comparator interrupt without latching GEN_INT_STATUS bit 1.  The
        // one-shot comparator has fired when the main counter has reached or
        // passed the programmed comparator value.
        if WATCHDOG_ONESHOT.load(core::sync::atomic::Ordering::Relaxed) {
            let comp = hpet_read(base, HPET_TIMER1_COMPARATOR);
            let now = hpet_read(base, HPET_MAIN_COUNTER);
            if comp != 0 && now >= comp {
                hpet_write(base, HPET_GEN_INT_STATUS, 1u64 << 1);
                return true;
            }
        }
        false
    }
}

/// Read the current HPET main counter value (for high-resolution timing).
pub fn read_counter() -> u64 {
    unsafe {
        if HPET_MMIO_BASE != 0 {
            hpet_read(HPET_MMIO_BASE, HPET_MAIN_COUNTER)
        } else {
            0
        }
    }
}

/// Convert HPET counter ticks to microseconds.
/// Requires HPET to be initialized.
pub fn ticks_to_us(ticks: u64) -> u64 {
    unsafe {
        if HPET_FS_PERIOD == 0 { return 0; }
        // ticks * fs_period * 10^-15 seconds / 10^-6 = ticks * fs_period / 10^9
        (ticks * HPET_FS_PERIOD) / 1_000_000_000
    }
}

/// Sleep for approximately `us` microseconds using the HPET counter.
/// Busy-waits; only suitable for short delays.
pub fn sleep_us(us: u64) {
    unsafe {
        if HPET_MMIO_BASE == 0 {
            crate::hal::io_delay(us as u32);
            return;
        }
        // Calculate target tick count for the requested delay
        let counter_hz = 1_000_000_000_000_000u64 / HPET_FS_PERIOD;
        let ticks_needed = (counter_hz * us) / 1_000_000;
        let start = hpet_read(HPET_MMIO_BASE, HPET_MAIN_COUNTER);
        loop {
            let now = hpet_read(HPET_MMIO_BASE, HPET_MAIN_COUNTER);
            if now.wrapping_sub(start) >= ticks_needed {
                break;
            }
            // Pause hint for hyperthreading
            crate::hal::raw::raw_pause();
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────

/// Register HPET/ACPI tests. Called from the kernel test harness.
pub fn register_tests() {
    // Moved from hal/pci.rs: MCFG parsing owns the ECAM base, so the check
    // belongs to the module that parses the table.
    crate::testing::register("hpet_ecam_mcfg_table_parse", || {
        if let Some((base, _seg, _start, _end)) = get_ecam_info() {
            crate::test_true!(base > 0);
        }
        Ok(())
    });

    crate::testing::register("hpet_stopped_when_apic_timer_active", || {
        // #941: once init_apic_timer enabled the LVT timer, HPET must not keep
        // generating periodic IRQ0 interrupts (double tick source).
        if crate::timers::apic::is_apic_timer_active()
            && crate::timers::hpet::hpet_mmio_base() != 0
        {
            crate::test_true!(!crate::timers::hpet::periodic_interrupts_enabled());
        }
        Ok(())
    });
}


