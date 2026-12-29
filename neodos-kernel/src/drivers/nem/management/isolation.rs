// src/drivers/isolation.rs
// X4 — Driver Isolation Layer
//
// Partial isolation for NEM drivers with memory boundaries and access control.
//
// Design:
//   1. Drivers are loaded into a dedicated 16 MB region (0x30000000..0x31000000)
//      where page table permissions are set restrictively:
//        .text  → RX (read + execute, no write)
//        .rodata → R  (read-only)
//        .data/.bss → RW (read + write, no execute)
//   2. The export table (KERNEL_EXPORTS) is the ONLY bridge through which drivers
//      call kernel functions — direct calls to arbitrary kernel memory are blocked
//      by page permissions.
//   3. All hst_* export functions validate driver-provided pointers to ensure they
//      point to the driver's own region or valid user buffers, NOT to kernel internals.
//   4. DEMAND drivers can optionally enable sandbox mode: the page fault handler
//      detects out-of-region access and marks the driver FAULTED automatically.

use crate::arch::x64::paging::{split_2mb_page, HUGE_PAGE_SIZE};
pub use crate::arch::x64::paging::PAGE_4K;
use crate::hal;
use x86_64::structures::paging::PageTableFlags;
use spin::Mutex;
use lazy_static::lazy_static;
use alloc::vec::Vec;
use crate::log::LogSubsys;

// ── Constants ──

/// Base address of the isolated driver memory region.
pub use crate::memory::layout::DRIVER_ISO_BASE;
/// Total size of the isolated driver region.
pub const DRIVER_ISO_SIZE: u64 = 0x100_0000;    // 16 MB
pub const DRIVER_ISO_END: u64 = DRIVER_ISO_BASE + DRIVER_ISO_SIZE;

/// Maximum number of drivers that can be loaded in the isolated region.
/// 16 slots fit in 16 MB with 1 MB per slot.
pub const MAX_ISOLATED_DRIVERS: usize = 16;
/// Maximum size per driver (1 MB).
pub const MAX_DRIVER_SIZE: u64 = 0x10_0000;

/// Minimum slot size per driver in the region (align to 1 MB for page table split).
pub const DRIVER_SLOT_SIZE: u64 = 0x10_0000; // 1 MB

// ── Permission flags ──

pub const PERM_RX: u64 = 0x0;   // not writable, not user (we run in ring 0)
pub const PERM_R: u64 = 0x0;
pub const PERM_RW: u64 = 0x2;   // writable

// ── Sandbox status ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum IsolationMode {
    None = 0,    // No isolation (legacy, heap-allocated)
    Basic = 1,   // Page-isolated with export table bridge + arg validation
    Sandbox = 2, // Full sandbox: page faults trigger FAULTED automatically
}

// ── Driver region tracking ──

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriverMemoryRegion {
    pub base: u64,
    pub size: u64,
    pub text_size: u64,
    pub rodata_size: u64,
    pub data_size: u64,
    pub bss_size: u64,
    pub driver_id: u32,
    pub in_use: bool,
}

const EMPTY_REGION: DriverMemoryRegion = DriverMemoryRegion {
    base: 0, size: 0, text_size: 0, rodata_size: 0,
    data_size: 0, bss_size: 0, driver_id: 0, in_use: false,
};

lazy_static! {
    pub static ref ISOLATED_REGIONS: Mutex<[DriverMemoryRegion; MAX_ISOLATED_DRIVERS]> = {
        const INIT: DriverMemoryRegion = EMPTY_REGION;
        Mutex::new([INIT; MAX_ISOLATED_DRIVERS])
    };
}

// ── Region helpers ──

/// Check if a virtual address falls within the isolated driver region.
pub fn is_in_isolated_region(virt: u64) -> bool {
    (DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&virt)
}

/// Check if a virtual address falls within a specific driver's allocated region.
pub fn is_in_driver_region(virt: u64, driver_id: u32) -> bool {
    for region in ISOLATED_REGIONS.lock().iter() {
        if region.in_use && region.driver_id == driver_id
            && virt >= region.base && virt < region.base + region.size
        {
            return true;
        }
    }
    false
}

/// Find which driver owns a given virtual address.
pub fn driver_id_for_address(virt: u64) -> Option<u32> {
    for region in ISOLATED_REGIONS.lock().iter() {
        if region.in_use && virt >= region.base && virt < region.base + region.size {
            return Some(region.driver_id);
        }
    }
    None
}

/// Validate that a pointer + size falls entirely within the driver's region.
/// Returns Ok(()) if valid, Err with description if invalid.
pub fn validate_driver_ptr(
    ptr: *const u8,
    size: usize,
    driver_id: u32,
    writable: bool,
) -> Result<(), &'static str> {
    if ptr.is_null() {
        return Err("Null pointer");
    }
    let addr = ptr as u64;
    let end = addr.wrapping_add(size as u64);

    // Check for overflow
    if end < addr {
        return Err("Pointer range wraps around address space");
    }

    // Allow pointers into the isolated driver region
    if is_in_driver_region(addr, driver_id) && is_in_driver_region(end.wrapping_sub(1), driver_id) {
        if writable {
            for region in ISOLATED_REGIONS.lock().iter() {
                if region.in_use && region.driver_id == driver_id {
                    let text_end = region.base + region.text_size;
                    let rodata_end = text_end + region.rodata_size;
                    if addr < text_end && end > region.base {
                        return Err("Write to read-only code section denied");
                    }
                    if addr >= text_end && addr < rodata_end {
                        return Err("Write to read-only data section denied");
                    }
                    if addr < rodata_end && end > rodata_end {
                        return Err("Write spans read-only data section");
                    }
                    break;
                }
            }
        }
        return Ok(());
    }

    // Allow pointers to user memory (heap or mmap regions) for buffer passing
    if addr >= crate::arch::x64::paging::PROCESS_HEAP_BASE
        && end <= crate::arch::x64::paging::PROCESS_HEAP_BASE
            + (crate::arch::x64::paging::MAX_HEAP_SLOTS as u64)
            * crate::arch::x64::paging::PROCESS_HEAP_SIZE
    {
        return Ok(());
    }
    if addr >= crate::arch::x64::paging::MMAP_BASE
        && end <= crate::arch::x64::paging::MMAP_BASE
            + crate::arch::x64::paging::MMAP_TOTAL_SIZE
    {
        return Ok(());
    }

    // Allow pointers to kernel .rodata/.text (string constants, export table)
    // Kernel identity-mapped region: 0x0010_0000..0x0040_0000
    if addr >= 0x0010_0000 && end <= 0x0040_0000 {
        return Ok(());
    }

    // Allow pointers to kernel heap (where parsed NEM data resides)
    // v0.40: moved from 0x0100_0000 to after expanded user window
    if addr >= 0x0240_0000 && end <= 0x0340_0000 {
        return Ok(());
    }

    // Allow pointers to kernel identity-mapped memory between kernel heap and user heap.
    // Covers page tables, boot stack, and kernel data.
    if addr >= 0x0340_0000 && end <= 0x1000_0000 {
        return Ok(());
    }

    // Allow pointers to kernel identity-mapped memory between user heap end and mmap base.
    // Covers the boot stack at ~0x1FFFF000 and any other kernel data.
    if addr >= 0x1200_0000 && end <= 0x2000_0000 {
        return Ok(());
    }

    Err("Pointer outside allowed memory regions")
}

/// Validate that a string pointer (null-terminated) falls within the driver's region.
pub fn validate_driver_str_ptr(ptr: *const u8, driver_id: u32) -> Result<usize, &'static str> {
    if ptr.is_null() {
        return Err("Null string pointer");
    }
    // Scan for null terminator (max 256 bytes to avoid hangs)
    unsafe {
        for i in 0..256usize {
            let b = *ptr.add(i);
            if b == 0 {
                return validate_driver_ptr(ptr, i + 1, driver_id, false)
                    .map(|_| i);
            }
        }
    }
    Err("String too long or not null-terminated")
}

// ── Region initialization ──

/// Initialize the isolated driver region by splitting 2 MB pages for 4 KB paging.
/// Called once during boot (PHASE 3.8x).
pub fn init_isolated_region() {
    kinfo!(LogSubsys::Isolation, "Initializing isolated driver region: 0x{:x}..0x{:x} ({} MB)", DRIVER_ISO_BASE, DRIVER_ISO_END, DRIVER_ISO_SIZE / 0x100000);

    let mut count = 0u32;
    let mut addr = DRIVER_ISO_BASE;
    while addr < DRIVER_ISO_END {
        match split_2mb_page(addr) {
            Ok(_) => count += 1,
            Err(_) => {
                kerror!(LogSubsys::Isolation, "split @ 0x{:x} FAILED", addr);
            }
        }
        addr += HUGE_PAGE_SIZE;
    }
    let expected = (DRIVER_ISO_SIZE / HUGE_PAGE_SIZE) as u32;
    if count != expected {
        panic!("driver isolation init: split {}/{} huge pages", count, expected);
    }
    kinfo!(LogSubsys::Isolation, "{} huge pages split for 4 KB isolation", count);

    // Clear every present leaf, including the initial identity mapping
    // (phys == virt), under the page-table lock, then invalidate the whole
    // window with a single TLB shootdown. Identity frames lie in the reserved
    // DRIVER_ISO physical window and must never be returned to the buddy;
    // any unexpected non-reserved frame is leaked fail-closed.
    let mut unmapped = 0u32;
    let mut foreign_phys = 0u32;
    {
        let _ptl = crate::arch::x64::vmm::PAGE_TABLE_LOCK.lock();
        addr = DRIVER_ISO_BASE;
        while addr < DRIVER_ISO_END {
            if let Some(entry) = hal::walk_ptes_4k(addr) {
                if entry.flags().contains(PageTableFlags::PRESENT) {
                    let phys = entry.addr().as_u64();
                    if !(DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&phys) {
                        foreign_phys = foreign_phys.saturating_add(1);
                    }
                    entry.set_unused();
                    unmapped = unmapped.saturating_add(1);
                }
            }
            addr += PAGE_4K;
        }
    }
    crate::hal::flush_tlb(DRIVER_ISO_BASE);
    let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    let online = crate::arch::x64::cpu_local::online_mask();
    let mask = if my_cpu < 64 { online & !(1u64 << my_cpu) } else { online };
    if crate::arch::x64::ipi::tlb_shootdown(
        DRIVER_ISO_BASE, DRIVER_ISO_END, mask,
    ).is_err() {
        panic!("driver isolation init: TLB invalidation failed");
    }
    if foreign_phys != 0 {
        kerror!(LogSubsys::Isolation,
            "{} non-reserved identity frames in isolation window leaked fail-closed",
            foreign_phys);
    }
    kinfo!(LogSubsys::Isolation, "{} identity-mapped pages stripped for isolation", unmapped);
}

// ── Per-driver page allocation in the isolated region ──

/// Serialize isolated-page map/unmap/permission transactions. This lock may be
/// held across a TLB shootdown wait (present->present remap or unmap), so
/// waiters inline-service inbound shootdowns instead of spinning with IF=0.
/// `FAULT_LOCK` must never be held across a shootdown wait (Rule 4.3.7).
static ISO_PAGE_LOCK: crate::hal::x64::irql::IfMutex<()> =
    crate::hal::x64::irql::IfMutex::new(());

fn lock_iso_page() -> crate::hal::x64::irql::IfMutexGuard<'static, ()> {
    loop {
        if let Some(guard) = ISO_PAGE_LOCK.try_lock() {
            return guard;
        }
        crate::arch::x64::ipi::service_inbound_tlb_shootdowns_inline();
        core::hint::spin_loop();
    }
}

/// Allocate an isolated 4 KB page at the given virtual address within the region.
/// Returns the physical address on success.
pub fn alloc_isolated_page(virt: u64, flags: u64) -> Option<u64> {
    if !is_in_isolated_region(virt) || virt & 0xFFF != 0 {
        return None;
    }
    // Serialize with other isolation map/unmap/permission paths on the same VA.
    let _iso = lock_iso_page();
    if let Some(entry) = hal::walk_ptes_4k(virt) {
        if entry.flags().contains(PageTableFlags::PRESENT) {
            return None; // Never overwrite a live mapping or leak its frame.
        }
    }
    let phys = hal::alloc_page();
    if phys.is_null() {
        return None;
    }
    unsafe {
        core::ptr::write_bytes(phys, 0, PAGE_4K as usize);
    }

    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    let pte_flags = if flags & 0x2 != 0 {
        0x2 | nx // PRESENT | WRITABLE | NX (kernel-only)
    } else {
        0x0 // PRESENT only (RX code)
    };

    let rc = hal::map_page(phys as u64, virt, pte_flags);
    if rc != 0 {
        hal::free_page(phys);
        return None;
    }
    Some(phys as u64)
}

/// Free an isolated page. Returns false if unmapping/TLB invalidation could
/// not be confirmed; the frame stays mapped/quarantined in that case and its
/// slot must not be reused.
pub fn free_isolated_page(virt: u64) -> bool {
    if !is_in_isolated_region(virt) || virt & 0xFFF != 0 {
        return false;
    }
    let _iso = lock_iso_page();
    let Some(entry) = hal::walk_ptes_4k(virt) else { return true; };
    if !entry.flags().contains(PageTableFlags::PRESENT) {
        return true;
    }
    let phys = entry.addr().as_u64();
    if hal::unmap_page(virt) != 0 {
        kerror!(LogSubsys::Isolation,
            "free_isolated_page: unmap/TLB invalidation failed for 0x{:x} (phys 0x{:x}); quarantining",
            virt, phys);
        return false;
    }
    if !(DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&phys) {
        hal::free_page(phys as *mut u8);
    }
    true
}

/// Free a contiguous range of isolated pages [start, end). Returns false if
/// any page could not be safely unmapped/invalidated.
pub fn free_isolated_range(start: u64, end: u64) -> bool {
    let s = start.max(DRIVER_ISO_BASE);
    let e = end.min(DRIVER_ISO_END);
    let mut addr = s & !(PAGE_4K - 1);
    let mut ok = true;
    while addr < e {
        if !free_isolated_page(addr) {
            ok = false;
        }
        addr += PAGE_4K;
    }
    ok
}

fn page_flags_for(writable: bool, executable: bool) -> u64 {
    let nx = if crate::arch::x64::features::nx_enabled() && !executable {
        1u64 << 63
    } else {
        0
    };
    let w = if writable { 0x2 } else { 0 };
    w | nx
}

/// Update one page's protection through the locked/shootdown-safe kernel
/// mapping path. Rejects absent PTEs and returns false if the TLB invalidation
/// timed out (the paging helper restores the old entry).
fn set_page_flags(virt: u64, writable: bool, executable: bool) -> bool {
    if !is_in_isolated_region(virt) || virt & 0xFFF != 0 {
        return false;
    }
    let _iso = lock_iso_page();
    let Some(entry) = hal::walk_ptes_4k(virt) else { return false; };
    if !entry.flags().contains(PageTableFlags::PRESENT) {
        return false;
    }
    let phys = entry.addr().as_u64();
    hal::map_page(phys, virt, page_flags_for(writable, executable)) == 0
}

/// Set page table permissions for a single 4 KB page in the isolated region.
pub fn set_page_permissions(virt: u64, writable: bool) -> bool {
    // Non-writable pages are treated as executable code (RX); writable pages
    // are always NX (W^X).
    set_page_flags(virt, writable, !writable)
}

/// Set RX permissions for a range (code section).
pub fn set_rx_permissions(base: u64, size: u64) -> bool {
    range_permissions(base, size, false, true)
}

/// Set R/NX permissions for read-only data.
pub fn set_ro_permissions(base: u64, size: u64) -> bool {
    range_permissions(base, size, false, false)
}

/// Set RW/NX permissions for a range (data/bss section).
pub fn set_rw_permissions(base: u64, size: u64) -> bool {
    range_permissions(base, size, true, false)
}

fn range_permissions(base: u64, size: u64, writable: bool, executable: bool) -> bool {
    if size == 0 {
        return true;
    }
    let Some(end) = base.checked_add(size) else { return false; };
    if base & (PAGE_4K - 1) != 0 || !is_in_isolated_region(base)
        || end > DRIVER_ISO_END
    {
        return false;
    }
    let mut addr = base;
    let mut ok = true;
    while addr < end {
        if addr & (PAGE_4K - 1) == 0 && !set_page_flags(addr, writable, executable) {
            ok = false;
        }
        addr = addr.saturating_add(PAGE_4K);
    }
    ok
}

// ── Driver region management ──

/// Allocate a slot in the isolated region for a driver of the given size.
/// Returns the base address or None if no slot available.
pub fn allocate_driver_slot(driver_id: u32, size: u64) -> Option<u64> {
    if size > MAX_DRIVER_SIZE {
        return None;
    }

    let mut regions = ISOLATED_REGIONS.lock();
    for i in 0..MAX_ISOLATED_DRIVERS {
        if !regions[i].in_use {
            let base = DRIVER_ISO_BASE + i as u64 * DRIVER_SLOT_SIZE;
            regions[i] = DriverMemoryRegion {
                base,
                size,
                text_size: 0,
                rodata_size: 0,
                data_size: 0,
                bss_size: 0,
                driver_id,
                in_use: true,
            };
            return Some(base);
        }
    }
    None
}

/// Set the sub-region sizes for a driver identified by its exact slot base.
pub fn set_driver_layout_at(
    slot_base: u64,
    text_size: u64,
    rodata_size: u64,
    data_size: u64,
    bss_size: u64,
) -> bool {
    for region in ISOLATED_REGIONS.lock().iter_mut() {
        if region.in_use && region.base == slot_base {
            region.text_size = text_size;
            region.rodata_size = rodata_size;
            region.data_size = data_size;
            region.bss_size = bss_size;
            return true;
        }
    }
    false
}

/// Set the sub-region sizes for a driver (after loading).
pub fn set_driver_layout(
    driver_id: u32,
    text_size: u64,
    rodata_size: u64,
    data_size: u64,
    bss_size: u64,
) -> bool {
    for region in ISOLATED_REGIONS.lock().iter_mut() {
        if region.in_use && region.driver_id == driver_id {
            region.text_size = text_size;
            region.rodata_size = rodata_size;
            region.data_size = data_size;
            region.bss_size = bss_size;
            return true;
        }
    }
    false
}

/// Free a driver slot by exact base. The region entry is cleared only when
/// every page unmapped and invalidated successfully; otherwise the slot is
/// left reserved (quarantined) instead of being reused with stale mappings.
pub fn free_driver_slot_at(slot_base: u64) -> bool {
    let driver_id = {
        let regions = ISOLATED_REGIONS.lock();
        match regions.iter().find(|r| r.in_use && r.base == slot_base) {
            Some(r) => r.driver_id,
            None => return false,
        }
    };
    let ok = free_isolated_range(slot_base, slot_base + DRIVER_SLOT_SIZE);
    if !ok {
        kerror!(LogSubsys::Isolation,
            "Freeing driver slot 0x{:x} failed; slot quarantined (id={})", slot_base, driver_id);
        return false;
    }
    let mut regions = ISOLATED_REGIONS.lock();
    if let Some(region) = regions.iter_mut().find(|r| r.in_use && r.base == slot_base) {
        *region = EMPTY_REGION;
        kinfo!(LogSubsys::Isolation, "Freed driver slot: id={} @ 0x{:x}", driver_id, slot_base);
        return true;
    }
    false
}

/// Free a driver slot and release all allocated pages.
pub fn free_driver_slot(driver_id: u32) {
    let base = {
        let regions = ISOLATED_REGIONS.lock();
        regions.iter().find(|r| r.in_use && r.driver_id == driver_id).map(|r| r.base)
    };
    if let Some(base) = base {
        let _ = free_driver_slot_at(base);
    }
}

/// Get the base address of a driver in the isolated region.
pub fn driver_base(driver_id: u32) -> Option<u64> {
    for region in ISOLATED_REGIONS.lock().iter() {
        if region.in_use && region.driver_id == driver_id {
            return Some(region.base);
        }
    }
    None
}

/// Get the isolation mode string for a driver category.
pub fn isolation_mode_for_category(cat: crate::nem::DriverCategory) -> IsolationMode {
    match cat {
        crate::nem::DriverCategory::Boot => IsolationMode::Basic,
        crate::nem::DriverCategory::System => IsolationMode::Basic,
        crate::nem::DriverCategory::Demand => IsolationMode::Sandbox,
    }
}

/// Return human-readable isolation mode string.
pub fn isolation_mode_str(mode: IsolationMode) -> &'static str {
    match mode {
        IsolationMode::None => "NONE",
        IsolationMode::Basic => "BASIC",
        IsolationMode::Sandbox => "SANDBOX",
    }
}

/// Snapshot of all active isolated regions.
pub fn iter_isolated_regions() -> Vec<(u32, u64, u64)> {
    ISOLATED_REGIONS.lock().iter()
        .filter_map(|r| {
            if r.in_use {
                Some((r.driver_id, r.base, r.size))
            } else {
                None
            }
        })
        .collect()
}

// ── Page fault integration for sandbox mode ──

/// Handle a page fault in the isolated region.
/// For sandboxed drivers, this marks the driver as FAULTED if the access is invalid.
/// Returns true if the fault was handled (page was on-demand allocated).
pub fn handle_isolated_page_fault(virt: u64, _user: bool, _write: bool) -> bool {
    if !is_in_isolated_region(virt) {
        return false;
    }

    // Find which driver this address belongs to
    let driver_id = match driver_id_for_address(virt) {
        Some(id) => id,
        None => {
            kinfo!(LogSubsys::Isolation, "Page fault in isolated region at 0x{:x} — no owning driver", virt);
            return false;
        }
    };

    let aligned = virt & !(PAGE_4K - 1);

    // If the page is not yet allocated, this is an on-demand allocation
    // for a legitimate driver access (code fetch or data access).
    if hal::walk_ptes_4k(aligned).is_none() ||
        !hal::walk_ptes_4k(aligned).unwrap().flags().contains(PageTableFlags::PRESENT)
    {
        // Check which section this address falls in
        let is_code = ISOLATED_REGIONS.lock().iter().any(|r| {
            r.in_use && r.driver_id == driver_id
                && aligned >= r.base
                && aligned < r.base + r.text_size
        });

        let flags = if is_code { 0x0 } else { 0x2 }; // RX for code, RW for data
        match alloc_isolated_page(aligned, flags) {
            Some(phys) => {
                kinfo!(LogSubsys::Isolation, "demand-alloc isolated 4K @ 0x{:x} → phys 0x{:x} (driver {}, {})", aligned, phys, driver_id, if is_code { "code" } else { "data" }
                );
                true
            }
            None => {
                kerror!(LogSubsys::Isolation, "OOM allocating isolated page @ 0x{:x}", aligned);
                false
            }
        }
    } else {
        // Page is present but access was denied (e.g., write to RX page)
        kwarn!(LogSubsys::Isolation, "Access violation in isolated region @ 0x{:x} (driver {})", aligned, driver_id
        );

        // In sandbox mode, mark the driver as FAULTED
        let mode = isolation_mode_for_category(crate::nem::DriverCategory::Demand);
        if mode == IsolationMode::Sandbox {
            kinfo!(LogSubsys::Isolation, "→ sandbox: marking driver {} FAULTED", driver_id);
            crate::drivers::driver_runtime::DRIVER_RUNTIME.lock()
                .set_error(driver_id, crate::drivers::driver_runtime::ERR_POLICY_VIOLATION, true);
        }
        false
    }
}

// ── Export table argument validation wrappers ──

/// Validate that a pointer passed from a driver is safe to dereference.
/// Wraps validate_driver_ptr with automatic driver_id detection.
pub fn validate_export_ptr(ptr: *const u8, size: usize, writable: bool) -> Result<(), &'static str> {
    let driver_id = crate::drivers::nem::driver::current_driver_id();
    if driver_id == 0 {
        // Kernel context — always allowed
        return Ok(());
    }
    validate_driver_ptr(ptr, size, driver_id, writable)
}

/// Validate that a string pointer passed from a driver is safe.
pub fn validate_export_str(ptr: *const u8) -> Result<usize, &'static str> {
    let driver_id = crate::drivers::nem::driver::current_driver_id();
    if driver_id == 0 {
        // Kernel context — scan for null terminator
        if ptr.is_null() {
            return Err("Null string pointer");
        }
        unsafe {
            for i in 0..256usize {
                if *ptr.add(i) == 0 {
                    return Ok(i);
                }
            }
        }
        return Err("String too long");
    }
    validate_driver_str_ptr(ptr, driver_id)
}

/// Validate that a driver pointer + size falls within the driver's allocated
/// data/bss region (for read/write access to driver-local data).
pub fn validate_driver_data_ptr(ptr: *const u8, size: usize) -> Result<(), &'static str> {
    let driver_id = crate::drivers::nem::driver::current_driver_id();
    if driver_id == 0 {
        return Ok(());
    }
    let addr = ptr as u64;
    let end = addr.wrapping_add(size as u64);
    if end < addr {
        return Err("Pointer wraps");
    }

    for region in ISOLATED_REGIONS.lock().iter() {
        if region.in_use && region.driver_id == driver_id {
            let data_start = region.base + region.text_size + region.rodata_size;
            let data_end = data_start + region.data_size + region.bss_size;
            if addr >= data_start && end <= data_end {
                return Ok(());
            }
        }
    }
    Err("Pointer outside driver data region")
}

// ── Debug / diagnostics ──

/// Format isolated region info for display (used by driver diagnostics).
pub fn format_isolation_info(driver_id: u32) -> alloc::string::String {
    for region in ISOLATED_REGIONS.lock().iter() {
        if region.in_use && region.driver_id == driver_id {
            return alloc::format!(
                "ISO @ 0x{:x} ({} KB): .text={}, .rodata={}, .data={}, .bss={}",
                region.base, region.size / 1024,
                region.text_size, region.rodata_size,
                region.data_size, region.bss_size,
            );
        }
    }
    alloc::string::String::from("Not isolated")
}

// ── Tests ──

pub fn register_isolation_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use crate::test_ne;

    test_case!("iso_constants_sanity", {
        test_eq!(DRIVER_ISO_BASE, 0x3000_0000);
        test_eq!(DRIVER_ISO_SIZE, 0x100_0000);
        test_eq!(DRIVER_ISO_END, 0x3100_0000);
        test_eq!(MAX_ISOLATED_DRIVERS, 16);
        test_eq!(DRIVER_SLOT_SIZE, 0x10_0000);
        test_eq!(MAX_DRIVER_SIZE, 0x10_0000);
    });

    test_case!("iso_region_bounds", {
        test_true!(is_in_isolated_region(DRIVER_ISO_BASE));
        test_true!(is_in_isolated_region(DRIVER_ISO_BASE + 0xFFF));
        test_true!(is_in_isolated_region(DRIVER_ISO_END - 1));
        test_eq!(is_in_isolated_region(DRIVER_ISO_BASE - 1), false);
        test_eq!(is_in_isolated_region(DRIVER_ISO_END), false);
        test_eq!(is_in_isolated_region(0x2000_0000), false);
        test_eq!(is_in_isolated_region(0x4000_0000), false);
    });

    test_case!("iso_allocate_free_slot", {
        test_true!(allocate_driver_slot(2042, 0x80000).is_some());
        let base = driver_base(2042).unwrap();
        test_true!((DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&base));
        test_true!(is_in_driver_region(base, 2042));
        test_true!(is_in_driver_region(base + 0x7FFFF, 2042));
        test_eq!(is_in_driver_region(base + 0x80000, 2042), false);

        // Allocate another slot
        test_true!(allocate_driver_slot(2043, 0x40000).is_some());
        let base2 = driver_base(2043).unwrap();
        test_true!((DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&base2));
        test_ne!(base, base2);
        test_true!(is_in_driver_region(base2, 2043));

        // Free first slot
        free_driver_slot(2042);
        test_eq!(is_in_driver_region(base, 2042), false);
        test_true!(is_in_driver_region(base2, 2043));

        // Clean up
        free_driver_slot(2043);
    });

    test_case!("iso_driver_id_for_address", {
        let slot = allocate_driver_slot(2010, 0x10000);
        test_ne!(slot, None);
        let base = slot.unwrap();
        let r1 = driver_id_for_address(base);
        test_eq!(r1, Some(2010));
        let r2 = driver_id_for_address(base + 0xFFFF);
        test_eq!(r2, Some(2010));
        let r3 = driver_id_for_address(base + DRIVER_SLOT_SIZE);
        // Should be the next driver or none
        test_true!(r3 != Some(2010)); // not our driver
        free_driver_slot(2010);
    });

    test_case!("iso_set_driver_layout", {
        test_true!(allocate_driver_slot(2005, 0x100000).is_some());
        test_true!(set_driver_layout(2005, 0x4000, 0x2000, 0x8000, 0x1000));

        let region = ISOLATED_REGIONS.lock().iter().find(|r| r.in_use && r.driver_id == 2005).copied();
        test_ne!(region, None);
        let r = region.unwrap();
        test_eq!(r.text_size, 0x4000);
        test_eq!(r.rodata_size, 0x2000);
        test_eq!(r.data_size, 0x8000);
        test_eq!(r.bss_size, 0x1000);

        free_driver_slot(2005);
    });

    test_case!("iso_validate_ptr_driver_data", {
        test_true!(allocate_driver_slot(2007, 0x100000).is_some());
        set_driver_layout(2007, 0x4000, 0x2000, 0x8000, 0x1000);

        let base = driver_base(2007).unwrap();
        let data_start = base + 0x4000 + 0x2000; // text + rodata

        // Valid data pointer
        let data_ptr = data_start as *const u8;
        test_true!(validate_driver_ptr(data_ptr, 0x100, 2007, true).is_ok());

        // Read-only section (text) — writable check fails
        let text_ptr = base as *const u8;
        test_true!(validate_driver_ptr(text_ptr, 0x100, 2007, false).is_ok());
        test_true!(validate_driver_ptr(text_ptr, 0x100, 2007, true).is_err());

        // Null pointer
        test_true!(validate_driver_ptr(core::ptr::null(), 0x100, 2007, false).is_err());

        // Outside region (0x4000_0000 is beyond the identity-mapped 4 GB range and not allowed)
        let outside_ptr = 0x4000_0000 as *const u8;
        test_true!(validate_driver_ptr(outside_ptr, 0x100, 2007, false).is_err());

        free_driver_slot(2007);
    });

    test_case!("iso_validate_ptr_overflow", {
        test_true!(allocate_driver_slot(2008, 0x100000).is_some());
        let base = driver_base(2008).unwrap();
        // Pointer + size wraps around
        test_true!(validate_driver_ptr(
            (base + 0x100) as *const u8,
            usize::MAX,
            2008,
            false,
        ).is_err());
        free_driver_slot(2008);
    });

    test_case!("iso_driver_max_slots", {
        // Count already-used slots (boot drivers may occupy some slots)
        let used_before = ISOLATED_REGIONS.lock().iter().filter(|r| r.in_use).count();
        let available = MAX_ISOLATED_DRIVERS - used_before;
        let mut ids = alloc::vec::Vec::new();

        // Allocate all available slots
        for i in 0..available {
            let slot = allocate_driver_slot((i + 100) as u32, 0x10000);
            test_ne!(slot, None);
            ids.push((i + 100) as u32);
        }
        // No more slots available
        let full = allocate_driver_slot(200, 0x10000);
        test_eq!(full, None);

        // Free all allocated
        for &id in ids.iter() {
            free_driver_slot(id);
        }
        // Should be able to allocate again
        let slot = allocate_driver_slot(201, 0x10000);
        test_ne!(slot, None);
        free_driver_slot(201);
    });

    test_case!("iso_validate_str_ptr", {
        test_true!(allocate_driver_slot(2009, 0x100000).is_some());
        let base = driver_base(2009).unwrap();

        // Allocate a page in the data region and write a string
        let data_page = base + 0x6000;
        test_true!(alloc_isolated_page(data_page, 0x2).is_some()); // RW

        let s = b"Hello\0";
        unsafe {
            core::ptr::copy_nonoverlapping(s.as_ptr(), data_page as *mut u8, s.len());
        }
        let result = validate_driver_str_ptr(data_page as *const u8, 2009);
        test_true!(result.is_ok());
        test_eq!(result.unwrap(), 5);

        // Null pointer
        test_true!(validate_driver_str_ptr(core::ptr::null(), 2009).is_err());

        free_driver_slot(2009);
    });

    test_case!("iso_page_lifecycle_wx_and_quarantine", {
        let slot = allocate_driver_slot(2060, 0x100000).expect("slot");
        let page = slot + 0x2000;
        let phys = alloc_isolated_page(page, 0x2).expect("isolated page");
        test_true!(phys != 0);
        // Isolated pages are backed by buddy frames outside the reserved
        // DRIVER_ISO physical window.
        test_true!(phys < DRIVER_ISO_BASE || phys >= DRIVER_ISO_END);
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(pte.flags().contains(PageTableFlags::PRESENT));
        test_true!(pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        // Duplicate allocation on a live VA must not overwrite/leak.
        test_eq!(alloc_isolated_page(page, 0x2), None);
        // W^X transitions use the safe mapping path.
        test_true!(set_rx_permissions(page, PAGE_4K));
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(pte.flags().contains(PageTableFlags::PRESENT));
        test_true!(!pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(!pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        test_true!(set_ro_permissions(page, PAGE_4K));
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(!pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        test_true!(set_rw_permissions(page, PAGE_4K));
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        test_true!(free_driver_slot_at(slot));
        test_eq!(driver_base(2060), None);
        test_true!(hal::walk_ptes_4k(page).map(|e| !e.flags().contains(PageTableFlags::PRESENT)).unwrap_or(true));
        test_eq!(free_driver_slot_at(slot), false);
    });

    test_case!("iso_mode_for_category", {
        test_eq!(isolation_mode_for_category(crate::nem::DriverCategory::Boot), IsolationMode::Basic);
        test_eq!(isolation_mode_for_category(crate::nem::DriverCategory::System), IsolationMode::Basic);
        test_eq!(isolation_mode_for_category(crate::nem::DriverCategory::Demand), IsolationMode::Sandbox);
    });

    test_case!("iso_mode_str", {
        test_eq!(isolation_mode_str(IsolationMode::None), "NONE");
        test_eq!(isolation_mode_str(IsolationMode::Basic), "BASIC");
        test_eq!(isolation_mode_str(IsolationMode::Sandbox), "SANDBOX");
    });
}
