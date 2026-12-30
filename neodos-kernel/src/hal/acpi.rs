//! Minimal ACPI table discovery shared by the HPET and power subsystems.
//!
//! Only firmware-table walking lives here: the RSDP scan, checksum validation
//! and RSDT/XSDT lookup. Table-specific parsers stay in their owning modules.

/// ACPI RSDP (Root System Description Pointer).
#[repr(C, packed)]
pub struct Rsdp {
    pub signature: [u8; 8],
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub revision: u8,
    pub rsdt_addr: u32,
    // ACPI v2.0+ fields (revision >= 2)
    pub length: u32,
    pub xsdt_addr: u64,
    pub ext_checksum: u8,
    pub reserved: [u8; 3],
}

/// Common ACPI system description table header.
#[repr(C, packed)]
pub struct AcpiSdtHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub oem_table_id: [u8; 8],
    pub oem_revision: u32,
    pub creator_id: u32,
    pub creator_revision: u32,
}

pub const RSDP_SIGNATURE: [u8; 8] = *b"RSD PTR ";
pub const ACPI_HEADER_SIZE: usize = core::mem::size_of::<AcpiSdtHeader>();
pub const RSDT_SIGNATURE: [u8; 4] = *b"RSDT";
pub const XSDT_SIGNATURE: [u8; 4] = *b"XSDT";
/// Upper bound for an ACPI system description table (rejects malformed length).
pub const ACPI_MAX_TABLE_LENGTH: u32 = 16 * 1024 * 1024;
/// Upper bound for an ACPI v2+ RSDP length field.
const RSDP_MAX_LENGTH: u32 = 4096;

/// Validate an ACPI table checksum (all bytes must sum to zero).
pub fn checksum(data: &[u8]) -> bool {
    let mut sum: u8 = 0;
    for &byte in data {
        sum = sum.wrapping_add(byte);
    }
    sum == 0
}

/// Validate a potential RSDP pointer.
pub fn validate_rsdp(ptr: *const Rsdp) -> bool {
    if ptr.is_null() {
        return false;
    }
    unsafe {
        if (*ptr).signature != RSDP_SIGNATURE {
            return false;
        }
        let base = ptr as *const u8;
        // For ACPI v1, checksum first 20 bytes.
        // For ACPI v2+, checksum first 20 bytes, then the full table length
        // (extended checksum) rather than assuming a fixed 36-byte body.
        if !checksum(core::slice::from_raw_parts(base, 20)) {
            return false;
        }
        if (*ptr).revision >= 2 {
            let len = (*ptr).length;
            if len < 36 || len > RSDP_MAX_LENGTH {
                return false;
            }
            let bytes = core::slice::from_raw_parts(base, len as usize);
            if !checksum(bytes) {
                return false;
            }
        }
        true
    }
}

/// Validate the RSDP candidate at `addr` without trusting its revision/length
/// fields before the initial 20-byte signature+checksum check passes.
unsafe fn rsdp_candidate_valid(addr: u64) -> bool {
    let ptr = addr as *const Rsdp;
    if core::ptr::read_volatile(core::ptr::addr_of!((*ptr).signature)) != RSDP_SIGNATURE {
        return false;
    }
    if !checksum(core::slice::from_raw_parts(addr as *const u8, 20)) {
        return false;
    }
    let rev = core::ptr::read_volatile(core::ptr::addr_of!((*ptr).revision));
    if rev < 2 {
        return true;
    }
    let len = core::ptr::read_volatile(core::ptr::addr_of!((*ptr).length));
    if len < 36 || len > RSDP_MAX_LENGTH {
        return false;
    }
    checksum(core::slice::from_raw_parts(addr as *const u8, len as usize))
}

/// Scan a memory range for the RSDP (aligned to 16 bytes).
pub fn scan_range_for_rsdp(start: u64, end: u64) -> Option<&'static Rsdp> {
    let mut addr = start;
    while addr.checked_add(16).map_or(false, |n| n <= end) {
        let ptr = addr as *const Rsdp;
        // The low-memory scan can cross the user TEB page (0x7000): allow
        // the supervisor read under SMAP (#639).
        let found = crate::hal::safe::with_user_access(|| unsafe {
            rsdp_candidate_valid(addr)
        });
        if found {
            return Some(unsafe { &*ptr });
        }
        addr += 16;
    }
    None
}

/// Scan for the ACPI RSDP.
///
/// Strategy:
/// 0. Boot-provided RSDP address (from UEFI config table) — most reliable.
/// 1. Legacy BIOS area (0xE0000..0x100000) — works on SeaBIOS / real HW.
/// 2. EBDA (Extended BIOS Data Area at segment 0x40E) — early BIOS area.
/// 3. Option ROM area (0xC0000..0xE0000) — some UEFI puts RSDP here.
/// 4. Low memory (0x80000..0xA0000) — some firmware places RSDP here.
/// 5. First 64 KB (0x0..0x10000) — rare but worth checking.
pub fn find_rsdp(boot_rsdp: u64) -> Option<&'static Rsdp> {
    // 0. Boot-provided RSDP (from UEFI configuration table, most reliable)
    if boot_rsdp != 0 {
        let ptr = boot_rsdp as *const Rsdp;
        if validate_rsdp(ptr) {
            return Some(unsafe { &*ptr });
        }
    }

    // 1. Standard legacy BIOS area
    if let Some(rsdp) = scan_range_for_rsdp(0xE0000, 0x100000) {
        return Some(rsdp);
    }

    // 2. EBDA
    let ebda_seg = unsafe { crate::hal::raw::raw_inw(0x40E) } as u64;
    if ebda_seg > 0 {
        let ebda_addr = ebda_seg << 4;
        if let Some(rsdp) = scan_range_for_rsdp(ebda_addr, ebda_addr + 1024) {
            return Some(rsdp);
        }
    }

    // 3. Option ROM area
    if let Some(rsdp) = scan_range_for_rsdp(0xC0000, 0xE0000) {
        return Some(rsdp);
    }

    // 4. Extended BIOS data area
    if let Some(rsdp) = scan_range_for_rsdp(0x80000, 0xA0000) {
        return Some(rsdp);
    }

    // 5. First 64 KB (BDA area)
    if let Some(rsdp) = scan_range_for_rsdp(0x0, 0x10000) {
        return Some(rsdp);
    }

    None
}

/// True when `[addr, addr+len)` is mapped as readable kernel identity memory.
///
/// Early boot (before custom page tables are published) uses the firmware
/// identity map covering the first 4 GiB; afterwards the mapping is checked
/// against the firmware RAM map and active page tables.
fn table_range_readable(addr: u64, len: usize) -> bool {
    if len == 0 || addr < 0x1000 {
        return false;
    }
    let size = len as u64;
    let Some(end) = addr.checked_add(size) else {
        return false;
    };
    if end > crate::memory::layout::DIRECT_MAP_LIMIT {
        return false;
    }
    if crate::arch::x64::paging::kernel_pml4() != 0 {
        crate::arch::x64::paging::kernel_identity_range_mapped(addr, size)
    } else {
        end <= 0x1_0000_0000
    }
}

/// Validate a system description table header before any field is trusted.
///
/// Requires the header to be mapped, a sane length covering the header and
/// full table, and a valid ACPI checksum over the declared length.
pub fn validate_sdt_header(addr: u64) -> Option<&'static AcpiSdtHeader> {
    if !table_range_readable(addr, ACPI_HEADER_SIZE) {
        return None;
    }
    let len = unsafe {
        core::ptr::read_unaligned((addr + 4) as *const u32)
    };
    if (len as usize) < ACPI_HEADER_SIZE || len > ACPI_MAX_TABLE_LENGTH {
        return None;
    }
    if !table_range_readable(addr, len as usize) {
        return None;
    }
    let bytes = unsafe {
        core::slice::from_raw_parts(addr as *const u8, len as usize)
    };
    if !checksum(bytes) {
        return None;
    }
    Some(unsafe { &*(addr as *const AcpiSdtHeader) })
}

/// Look up a table with `signature` through the RSDP's RSDT or XSDT.
///
/// All table header lengths and checksums are validated before a match is
/// returned; malformed SDT/XSDT headers are rejected instead of dereferenced.
pub fn find_table_in_rsdp(
    rsdp: &Rsdp,
    signature: &[u8; 4],
) -> Option<&'static AcpiSdtHeader> {
    let use_xsdt = rsdp.revision >= 2 && rsdp.xsdt_addr != 0;
    let (root_addr, expected) = if use_xsdt {
        (rsdp.xsdt_addr, XSDT_SIGNATURE)
    } else {
        (rsdp.rsdt_addr as u64, RSDT_SIGNATURE)
    };
    if root_addr == 0 {
        return None;
    }
    let root = validate_sdt_header(root_addr)?;
    if root.signature != expected {
        return None;
    }
    let root_len = root.length as usize;
    let entry_size = if use_xsdt { 8 } else { 4 };
    let entries_len = root_len.checked_sub(ACPI_HEADER_SIZE)?;
    if entries_len % entry_size != 0 {
        return None;
    }
    let count = entries_len / entry_size;
    let entries_addr = root_addr.checked_add(ACPI_HEADER_SIZE as u64)?;
    if !table_range_readable(entries_addr, entries_len) {
        return None;
    }
    if use_xsdt {
        let entries = unsafe {
            core::slice::from_raw_parts(entries_addr as *const u64, count)
        };
        find_table_in_xsdt(entries, signature)
    } else {
        let entries = unsafe {
            core::slice::from_raw_parts(entries_addr as *const u32, count)
        };
        find_table_in_rsdt(entries, signature)
    }
}

fn valid_table_entry(addr: u64, signature: &[u8; 4]) -> Option<&'static AcpiSdtHeader> {
    let header = validate_sdt_header(addr)?;
    if header.signature == *signature {
        Some(header)
    } else {
        None
    }
}

/// Scan RSDT for a table with the given signature.
pub fn find_table_in_rsdt(
    rsdt: &[u32],
    signature: &[u8; 4],
) -> Option<&'static AcpiSdtHeader> {
    for &entry in rsdt {
        if let Some(header) = valid_table_entry(entry as u64, signature) {
            return Some(header);
        }
    }
    None
}

/// Scan XSDT for a table with the given signature.
pub fn find_table_in_xsdt(
    xsdt: &[u64],
    signature: &[u8; 4],
) -> Option<&'static AcpiSdtHeader> {
    for &entry in xsdt {
        if let Some(header) = valid_table_entry(entry, signature) {
            return Some(header);
        }
    }
    None
}

// ── Tests ────────────────────────────────────────────────────────────────

fn test_alloc_table(signature: [u8; 4], len: usize, revision: u8) -> *mut u8 {
    extern crate alloc;
    use alloc::alloc::{alloc_zeroed, Layout};
    let buf = unsafe { alloc_zeroed(Layout::from_size_align(len, 16).unwrap()) };
    assert!(!buf.is_null());
    unsafe {
        core::ptr::copy_nonoverlapping(signature.as_ptr(), buf, 4);
        core::ptr::copy_nonoverlapping((len as u32).to_le_bytes().as_ptr(), buf.add(4), 4);
        *buf.add(8) = revision;
    }
    buf
}

fn test_fix_checksum(buf: *mut u8, len: usize) {
    unsafe {
        *buf.add(9) = 0;
        let mut sum: u8 = 0;
        for i in 0..len {
            sum = sum.wrapping_add(*buf.add(i));
        }
        *buf.add(9) = 0u8.wrapping_sub(sum);
    }
}

fn test_table(signature: [u8; 4], len: usize) -> &'static AcpiSdtHeader {
    let buf = test_alloc_table(signature, len, 1);
    test_fix_checksum(buf, len);
    unsafe { &*(buf as *const AcpiSdtHeader) }
}

fn test_rsdp(revision: u8, rsdt: u32, xsdt: u64) -> &'static Rsdp {
    extern crate alloc;
    use alloc::alloc::{alloc_zeroed, Layout};
    let buf = unsafe { alloc_zeroed(Layout::from_size_align(36, 16).unwrap()) };
    assert!(!buf.is_null());
    unsafe {
        core::ptr::copy_nonoverlapping(RSDP_SIGNATURE.as_ptr(), buf, 8);
        *buf.add(15) = revision;
        core::ptr::copy_nonoverlapping(rsdt.to_le_bytes().as_ptr(), buf.add(16), 4);
        if revision >= 2 {
            core::ptr::copy_nonoverlapping(36u32.to_le_bytes().as_ptr(), buf.add(20), 4);
            core::ptr::copy_nonoverlapping(xsdt.to_le_bytes().as_ptr(), buf.add(24), 8);
            let sum36: u8 = (0..36).fold(0u8, |a, i| a.wrapping_add(*buf.add(i)));
            *buf.add(32) = 0u8.wrapping_sub(sum36);
        }
        let sum20: u8 = (0..20).fold(0u8, |a, i| a.wrapping_add(*buf.add(i)));
        *buf.add(8) = 0u8.wrapping_sub(sum20);
        // Changing byte 8 invalidates the extended checksum; recompute it.
        if revision >= 2 {
            *buf.add(32) = 0;
            let sum36: u8 = (0..36).fold(0u8, |a, i| a.wrapping_add(*buf.add(i)));
            *buf.add(32) = 0u8.wrapping_sub(sum36);
        }
    }
    unsafe { &*(buf as *const Rsdp) }
}

pub fn register_tests() {
    crate::test_case!("acpi_rsdp_rejects_bad_extended_checksum", {
        let rsdp = test_rsdp(2, 0, 0x1000);
        crate::test_true!(validate_rsdp(rsdp as *const Rsdp));
        let raw = rsdp as *const Rsdp as *mut u8;
        unsafe { *raw.add(32) = (*raw.add(32)).wrapping_add(1); }
        crate::test_true!(!validate_rsdp(rsdp as *const Rsdp));
    });

    crate::test_case!("acpi_rsdp_scan_ignores_bad_extended_checksum", {
        extern crate alloc;
        use alloc::alloc::{alloc_zeroed, Layout};
        // Two 16-byte aligned candidate slots 48 bytes apart (a v2 RSDP is
        // 36 bytes long, so closer candidates would overlap each other).
        let buf = unsafe { alloc_zeroed(Layout::from_size_align(128, 16).unwrap()) };
        crate::test_true!(!buf.is_null());
        for slot in 0..2usize {
            let base = unsafe { buf.add(slot * 48) };
            unsafe {
                core::ptr::copy_nonoverlapping(RSDP_SIGNATURE.as_ptr(), base, 8);
                *base.add(15) = 2;
                core::ptr::copy_nonoverlapping(36u32.to_le_bytes().as_ptr(), base.add(20), 4);
                let s20: u8 = (0..20).fold(0u8, |a, i| a.wrapping_add(*base.add(i)));
                *base.add(8) = 0u8.wrapping_sub(s20);
                let s36: u8 = (0..36).fold(0u8, |a, i| a.wrapping_add(*base.add(i)));
                *base.add(32) = 0u8.wrapping_sub(s36);
            }
        }
        // Break only the extended checksum of the first candidate.
        unsafe { *buf.add(32) = (*buf.add(32)).wrapping_add(1); }
        let start = buf as u64;
        let found = scan_range_for_rsdp(start, start + 64).unwrap() as *const Rsdp as u64;
        crate::test_eq!(found, start + 48);
    });

    crate::test_case!("acpi_sdt_validation_rejects_malformed_tables", {
        // Too-short length.
        let short = test_alloc_table(*b"FACP", 64, 2);
        unsafe { core::ptr::copy_nonoverlapping(8u32.to_le_bytes().as_ptr(), short.add(4), 4); }
        test_fix_checksum(short, 64);
        crate::test_true!(validate_sdt_header(short as u64).is_none());

        // Length beyond mapped/allocated region.
        let huge = test_alloc_table(*b"FACP", 64, 2);
        unsafe { core::ptr::copy_nonoverlapping(0x7FFF_FFFFu32.to_le_bytes().as_ptr(), huge.add(4), 4); }
        crate::test_true!(validate_sdt_header(huge as u64).is_none());

        // Bad checksum.
        let bad = test_alloc_table(*b"FACP", 64, 2);
        unsafe { *bad.add(32) ^= 0x5A; }
        crate::test_true!(validate_sdt_header(bad as u64).is_none());

        // Null/low pointer is rejected before dereference.
        crate::test_true!(validate_sdt_header(0).is_none());
        crate::test_true!(validate_sdt_header(4).is_none());
        crate::test_true!(validate_sdt_header(0xDEAD_BEEF_0000).is_none());

        // Valid table passes.
        let good = test_table(*b"FACP", 64);
        crate::test_true!(validate_sdt_header(good as *const _ as u64).is_some());
    });

    crate::test_case!("acpi_find_table_validates_entries", {
        extern crate alloc;
        let good = test_table(*b"FACP", 64);
        let bad = test_alloc_table(*b"FACP", 64, 2);
        unsafe { *bad.add(32) ^= 0x11; }
        let entries: [u64; 4] = [
            0,
            0xDEAD_BEEF_0000,
            bad as u64,
            good as *const _ as u64,
        ];
        let found = find_table_in_xsdt(&entries, b"FACP").unwrap();
        crate::test_eq!(found as *const _ as u64, good as *const _ as u64);

        let rsdt_entries: [u32; 4] = [
            0,
            0xDEAD_BEEF,
            bad as u32,
            good as *const _ as u32,
        ];
        let found_rsdt = find_table_in_rsdt(&rsdt_entries, b"FACP").unwrap();
        crate::test_eq!(found_rsdt as *const _ as u64, good as *const _ as u64);
    });

    crate::test_case!("acpi_find_table_in_rsdp_rejects_short_sdt", {
        // XSDT header declares a length smaller than the SDT header itself.
        let xsdt = test_alloc_table(XSDT_SIGNATURE, 64, 1);
        unsafe {
            core::ptr::copy_nonoverlapping(8u32.to_le_bytes().as_ptr(), xsdt.add(4), 4);
        }
        test_fix_checksum(xsdt, 64);
        let rsdp = test_rsdp(2, 0, xsdt as u64);
        crate::test_true!(find_table_in_rsdp(rsdp, b"FACP").is_none());

        // XSDT header do not lie about the length but has unaligned entries.
        let xsdt2 = test_alloc_table(XSDT_SIGNATURE, 40, 1);
        test_fix_checksum(xsdt2, 40);
        let rsdp2 = test_rsdp(2, 0, xsdt2 as u64);
        crate::test_true!(find_table_in_rsdp(rsdp2, b"FACP").is_none());
    });
}
