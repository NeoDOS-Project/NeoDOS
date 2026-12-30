use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

/// ECAM (Enhanced Configuration Access Mechanism) base address.
/// Set from MCFG ACPI table or default QEMU value.
static ECAM_BASE: AtomicU64 = AtomicU64::new(0);

/// MCFG bus range covered by the ECAM window (inclusive).
static ECAM_START_BUS: AtomicU8 = AtomicU8::new(0);
static ECAM_END_BUS: AtomicU8 = AtomicU8::new(255);

/// Whether ECAM is active (true) or we fall back to legacy PIO.
static ECAM_ACTIVE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Set the ECAM base address and MCFG bus range, and mark ECAM as active.
pub fn set_ecam_range(base: u64, start_bus: u8, end_bus: u8) {
    ECAM_BASE.store(base, Ordering::SeqCst);
    ECAM_START_BUS.store(start_bus, Ordering::SeqCst);
    ECAM_END_BUS.store(end_bus, Ordering::SeqCst);
    ECAM_ACTIVE.store(true, Ordering::SeqCst);
}

/// Set the ECAM base address with the full 0..=255 bus range.
pub fn set_ecam_base(base: u64) {
    set_ecam_range(base, 0, 255);
}

/// Return the current ECAM base address (0 if not set).
pub fn ecam_base() -> u64 {
    ECAM_BASE.load(Ordering::Relaxed)
}

/// Return the MCFG bus range `(start_bus, end_bus)` covered by ECAM.
pub fn ecam_bus_range() -> (u8, u8) {
    (
        ECAM_START_BUS.load(Ordering::Relaxed),
        ECAM_END_BUS.load(Ordering::Relaxed),
    )
}

/// Check whether ECAM mode is active.
pub fn ecam_is_active() -> bool {
    ECAM_ACTIVE.load(Ordering::Relaxed)
}

/// Deactivate ECAM (fall back to legacy PIO).
pub fn ecam_deactivate() {
    ECAM_ACTIVE.store(false, Ordering::SeqCst);
}

/// Validate a PCI config-space request against the MCFG ECAM window.
///
/// ECAM layout per bus is 1 MiB: 32 devices × 8 functions × 4 KiB config
/// space. Bus numbers are relative to the MCFG start bus (#1011).
pub fn ecam_access_is_valid(bus: u8, dev: u8, func: u8, offset: u16) -> bool {
    let base = ECAM_BASE.load(Ordering::Relaxed);
    let (start_bus, end_bus) = ecam_bus_range();
    base != 0
        && start_bus <= end_bus
        && bus >= start_bus
        && bus <= end_bus
        && dev < 32
        && func < 8
        && offset < 0x1000
}

/// Compute the MMIO address for a given PCI bus/device/function/offset
/// under the ECAM scheme, or `None` if the request is outside the MCFG
/// window or has invalid dev/func/offset fields.
///
/// ECAM addressing:
///   addr = ECAM_BASE + ((bus - start_bus) << 20)
///                   + (dev << 15) + (func << 12) + offset
#[inline]
fn ecam_address(bus: u8, dev: u8, func: u8, offset: u16) -> Option<u64> {
    if !ecam_access_is_valid(bus, dev, func, offset) {
        return None;
    }
    let base = ECAM_BASE.load(Ordering::Relaxed);
    let start_bus = ECAM_START_BUS.load(Ordering::Relaxed);
    Some(
        base + (((bus - start_bus) as u64) << 20)
            + ((dev as u64) << 15)
            + ((func as u64) << 12)
            + (offset as u64),
    )
}

/// Read a 32-bit value from PCI config space via ECAM MMIO.
/// Returns `0xFFFF_FFFF` when the request is outside the MCFG ECAM window.
///
/// # Safety
/// - `offset` must point inside the 4 KiB config space; out-of-range
///   requests are rejected before touching MMIO.
/// - The ECAM region must be identity-mapped by `init_ecam()`.
pub unsafe fn ecam_read_config_dword(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    match ecam_address(bus, dev, func, (offset & 0xFC) as u16) {
        Some(addr) => crate::hal::mmio::read32(addr as usize),
        None => 0xFFFF_FFFF,
    }
}

/// Read a 16-bit value from PCI config space via ECAM MMIO.
pub unsafe fn ecam_read_config_word(bus: u8, dev: u8, func: u8, offset: u8) -> u16 {
    let dword = ecam_read_config_dword(bus, dev, func, offset & 0xFC);
    ((dword >> ((offset as u32 & 3) * 8)) & 0xFFFF) as u16
}

/// Read an 8-bit value from PCI config space via ECAM MMIO.
pub unsafe fn ecam_read_config_byte(bus: u8, dev: u8, func: u8, offset: u8) -> u8 {
    let dword = ecam_read_config_dword(bus, dev, func, offset & 0xFC);
    ((dword >> ((offset as u32 & 3) * 8)) & 0xFF) as u8
}

/// Write a 32-bit value to PCI config space via ECAM MMIO.
/// Out-of-window requests are ignored.
///
/// # Safety
/// - `offset` must point inside the 4 KiB config space; out-of-range
///   requests are rejected before touching MMIO.
/// - The ECAM region must be identity-mapped by `init_ecam()`.
pub unsafe fn ecam_write_config_dword(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    if let Some(addr) = ecam_address(bus, dev, func, (offset & 0xFC) as u16) {
        crate::hal::mmio::write32(addr as usize, value);
    }
}

/// Write a 16-bit value to PCI config space via ECAM MMIO.
pub unsafe fn ecam_write_config_word(bus: u8, dev: u8, func: u8, offset: u8, value: u16) {
    let aligned = offset & 0xFC;
    let dword = ecam_read_config_dword(bus, dev, func, aligned);
    let shift = (offset & 3) * 8;
    let mask = !(0xFFFFu32 << shift);
    let new_dword = (dword & mask) | ((value as u32) << shift);
    ecam_write_config_dword(bus, dev, func, aligned, new_dword);
}

/// Write an 8-bit value to PCI config space via ECAM MMIO.
pub unsafe fn ecam_write_config_byte(bus: u8, dev: u8, func: u8, offset: u8, value: u8) {
    let aligned = offset & 0xFC;
    let dword = ecam_read_config_dword(bus, dev, func, aligned);
    let shift = (offset & 3) * 8;
    let mask = !(0xFFu32 << shift);
    let new_dword = (dword & mask) | ((value as u32) << shift);
    ecam_write_config_dword(bus, dev, func, aligned, new_dword);
}

// ── Tests ──────────────────────────────────────────────────────────

/// Register ECAM tests. Called from the kernel test harness.
pub fn register_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_ne;
    use crate::test_true;

    fn restore_ecam(base: u64, active: bool, start_bus: u8, end_bus: u8) {
        ECAM_BASE.store(base, Ordering::SeqCst);
        ECAM_START_BUS.store(start_bus, Ordering::SeqCst);
        ECAM_END_BUS.store(end_bus, Ordering::SeqCst);
        if active {
            ECAM_ACTIVE.store(true, Ordering::SeqCst);
        } else {
            ecam_deactivate();
        }
    }

    test_case!("ecam_base_default", {
        // ECAM may be active (Q35 with MCFG) or inactive (PIIX3 without MCFG).
        // Invariant: if active → base != 0, if inactive → base == 0.
        let active = ecam_is_active();
        let base = ecam_base();
        let (start_bus, end_bus) = ecam_bus_range();
        if active {
            test_ne!(base, 0);
            test_true!(start_bus <= end_bus);
        } else {
            test_eq!(base, 0);
        }
    });

    test_case!("ecam_address_calc", {
        // `ecam_address` reads ECAM_BASE; save the real state first and restore
        // it afterwards so later tests observe the boot configuration.
        let saved_base = ecam_base();
        let saved_active = ecam_is_active();
        let (saved_start, saved_end) = ecam_bus_range();

        set_ecam_base(0xE000_0000);
        let r0 = ecam_address(0, 0, 0, 0);
        let r1 = ecam_address(0, 0x1F, 0, 0);
        let r2 = ecam_address(1, 0, 0, 0);
        let r3 = ecam_address(0, 0, 7, 0xFF);

        restore_ecam(saved_base, saved_active, saved_start, saved_end);

        test_eq!(r0, Some(0xE000_0000));
        test_eq!(r1, Some(0xE000_0000 | ((0x1F_u64) << 15)));
        test_eq!(r2, Some(0xE000_0000 | (1u64 << 20)));
        test_eq!(r3, Some(0xE000_0000 | ((7_u64) << 12) | 0xFF));
    });

    test_case!("ecam_address_rejects_invalid_fields", {
        let saved_base = ecam_base();
        let saved_active = ecam_is_active();
        let (saved_start, saved_end) = ecam_bus_range();

        set_ecam_range(0xE000_0000, 0, 255);
        // Valid boundary values.
        test_eq!(
            ecam_address(0, 31, 7, 0xFFF),
            Some(0xE000_0000 + (31u64 << 15) + (7u64 << 12) + 0xFFF)
        );
        // Out-of-range device/function/offset must never alias another field.
        test_eq!(ecam_address(0, 32, 0, 0), None);
        test_eq!(ecam_address(0, 0, 8, 0), None);
        test_eq!(ecam_address(0, 0, 0, 0x1000), None);
        test_true!(!ecam_access_is_valid(0, 32, 0, 0));
        test_true!(!ecam_access_is_valid(0, 0, 8, 0));
        test_true!(!ecam_access_is_valid(0, 0, 0, 0x1000));

        restore_ecam(saved_base, saved_active, saved_start, saved_end);
    });

    test_case!("ecam_address_nonzero_start_bus", {
        let saved_base = ecam_base();
        let saved_active = ecam_is_active();
        let (saved_start, saved_end) = ecam_bus_range();

        set_ecam_range(0xE000_0000, 16, 31);
        // Buses outside the MCFG window are rejected.
        test_eq!(ecam_address(15, 0, 0, 0), None);
        test_eq!(ecam_address(32, 0, 0, 0), None);
        // Bus numbering is relative to MCFG start_bus, not absolute.
        test_eq!(ecam_address(16, 0, 0, 0), Some(0xE000_0000));
        test_eq!(
            ecam_address(17, 1, 2, 0x10),
            Some(0xE000_0000 + (1u64 << 20) + (1u64 << 15) + (2u64 << 12) + 0x10)
        );
        test_eq!(ecam_address(31, 31, 7, 0xFFF), Some(0xE000_0000 + (15u64 << 20) + (31u64 << 15) + (7u64 << 12) + 0xFFF));

        restore_ecam(saved_base, saved_active, saved_start, saved_end);
    });
}

// ── Config-space primitives (shared by interrupts/drivers) ──────────
//
// Kept in the HAL so MSI and virtio can read/write PCI config without
// depending on `drivers` (INV-1 / #823).

const CONFIG_ADDRESS: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

/// ECAM-backed read (MMIO) or legacy PIO fallback.
pub fn pci_config_read_dword(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    if ecam_is_active() {
        unsafe { ecam_read_config_dword(bus, dev, func, offset) }
    } else {
        let addr = 0x8000_0000u32
            | ((bus as u32) << 16)
            | ((dev as u32) << 11)
            | ((func as u32) << 8)
            | (offset as u32 & 0xFC);
        crate::hal::outl(CONFIG_ADDRESS, addr);
        crate::hal::inl(CONFIG_DATA)
    }
}

pub fn pci_config_read_word(bus: u8, dev: u8, func: u8, offset: u8) -> u16 {
    let aligned = offset & 0xFC;
    let dword = pci_config_read_dword(bus, dev, func, aligned);
    ((dword >> ((offset & 3) * 8)) & 0xFFFF) as u16
}

pub fn pci_config_write_dword(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    if ecam_is_active() {
        unsafe { ecam_write_config_dword(bus, dev, func, offset, value); }
    } else {
        let addr = 0x8000_0000u32
            | ((bus as u32) << 16)
            | ((dev as u32) << 11)
            | ((func as u32) << 8)
            | (offset as u32 & 0xFC);
        crate::hal::outl(CONFIG_ADDRESS, addr);
        crate::hal::outl(CONFIG_DATA, value);
    }
}

pub fn pci_config_write_word(bus: u8, dev: u8, func: u8, offset: u8, value: u16) {
    let aligned = offset & 0xFC;
    let dword = pci_config_read_dword(bus, dev, func, aligned);
    let shift = (offset & 3) * 8;
    let mask = !(0xFFFFu32 << shift);
    pci_config_write_dword(
        bus,
        dev,
        func,
        aligned,
        (dword & mask) | ((value as u32) << shift),
    );
}

/// Scan the capability list for `cap_id`. Bounded to 48 hops.
pub fn find_capability(bus: u8, dev: u8, func: u8, cap_id: u8) -> Option<u8> {
    let status = pci_config_read_word(bus, dev, func, 0x06);
    if (status & (1 << 4)) == 0 {
        return None;
    }
    let mut ptr = (pci_config_read_word(bus, dev, func, 0x34) & 0xFF) as u8;
    let mut guard = 0u8;
    while ptr != 0 && guard < 48 {
        let header = pci_config_read_word(bus, dev, func, ptr);
        if (header & 0xFF) as u8 == cap_id {
            return Some(ptr);
        }
        ptr = ((header >> 8) & 0xFF) as u8;
        guard += 1;
    }
    None
}

pub fn read_bar(bus: u8, dev: u8, func: u8, bar_index: u8) -> u32 {
    pci_config_read_dword(bus, dev, func, 0x10 + bar_index * 4)
}
