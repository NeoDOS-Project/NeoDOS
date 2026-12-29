// src/interrupts/msi.rs
//! MSI and MSI-X interrupt support infrastructure.
//!
//! # Architecture
//! This module has two operational modes:
//!
//! **Direct mode** (default, no NEM PCI driver):
//!   The kernel writes MSI registers directly through the port-IO primitives in
//!   `drivers::pci`. This is the fast path used during early boot before the NEM
//!   driver stack is initialised.
//!
//! **Delegated mode** (when `pci.nem` is ACTIVE):
//!   The kernel pushes an `EVENT_MSI_CONFIGURE` event onto the event bus.
//!   `pci.nem` receives the event, performs the PCI config-space writes using its
//!   own `hst_outl`/`hst_inl` HST calls (which go through the capability/isolation
//!   layer), and fires back `EVENT_MSI_CONFIGURED`. This keeps all PCI access
//!   within the NEM driver's security boundary.
//!
//! # Vector allocator
//! A 256-entry boolean bitmap tracks which interrupt vectors are in use.
//! Vectors 0-47 are pre-marked as reserved:
//!   - 0-31  : CPU exceptions
//!   - 32-47 : legacy PIC IRQs (IRQ0-15 remapped)
//!   - 0x80  : syscall gate (INT 0x80)
//!
//! # Dynamic IDT dispatch
//! Because the IDT is a `lazy_static!` it cannot be rebuilt at runtime.
//! Instead, every MSI vector (48-255) uses a shared dispatch path through
//! `arch::x64::idt::msi_dispatch` which consults a per-vector handler table.

use lazy_static::lazy_static;
use spin::Mutex;
use crate::log::LogSubsys;

// ─── Vector allocator ────────────────────────────────────────────────────────

const MAX_VECTOR: usize = 256;
const FIRST_MSI_VECTOR: usize = 48;

lazy_static! {
    /// `true` = vector is in use / reserved.
    static ref VECTOR_BITMAP: Mutex<[bool; MAX_VECTOR]> = {
        let mut bm = [false; MAX_VECTOR];
        for b in bm.iter_mut().take(FIRST_MSI_VECTOR) { *b = true; }
        bm[0x80] = true;   // syscall gate
        // IPI vectors 0xF0-0xF2 have fixed IDT entries (reschedule, TLB
        // shootdown, call-function). If the allocator handed one to a device,
        // the IPI handler would run instead of `msi_dispatch` and the device
        // interrupt would be lost — and we would clobber an IPI.
        bm[0xF0] = true;
        bm[0xF1] = true;
        bm[0xF2] = true;
        // Software profiling interrupt (PROFILE_LEVEL handler). Must never be
        // assigned to a device MSI or the profile handler would be replaced.
        bm[0xF3] = true;
        Mutex::new(bm)
    };
}

/// Allocate a free interrupt vector in the MSI range (48-255).
pub fn msi_alloc_vector() -> Option<u8> {
    let mut bitmap = VECTOR_BITMAP.lock();
    for i in FIRST_MSI_VECTOR..MAX_VECTOR {
        if !bitmap[i] {
            bitmap[i] = true;
            return Some(i as u8);
        }
    }
    None
}

/// Release a previously-allocated MSI vector.
pub fn msi_free_vector(vector: u8) {
    let idx = vector as usize;
    if !(FIRST_MSI_VECTOR..MAX_VECTOR).contains(&idx) { return; }
    // Fixed kernel vectors are permanently reserved and must never become
    // allocatable even if a caller releases them by mistake.
    if vector == 0x80 || (0xF0..=0xF3).contains(&vector) { return; }
    VECTOR_BITMAP.lock()[idx] = false;
}

// ─── PCI NEM driver detection ─────────────────────────────────────────────────

/// Returns `true` when the `pci.nem` NEM driver is loaded and active.
/// In that case, MSI configuration should be delegated via the event bus.
static PCI_NEM_PROBE: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Register the driver-runtime probe without making `interrupts` depend on
/// `drivers` (INV-1). The boot/driver layer wires this after loading drivers.
pub fn set_pci_nem_probe(probe: fn() -> bool) {
    PCI_NEM_PROBE.store(probe as usize, core::sync::atomic::Ordering::Release);
}

fn pci_nem_is_active() -> bool {
    let raw = PCI_NEM_PROBE.load(core::sync::atomic::Ordering::Acquire);
    if raw == 0 {
        return false;
    }
    let probe: fn() -> bool = unsafe { core::mem::transmute(raw) };
    probe()
}

// ─── Helper: pack a BDF + offset into a single u32 ───────────────────────────

#[inline]
fn pack_bdf(bus: u8, dev: u8, func: u8) -> u32 {
    ((bus as u32) << 16) | ((dev as u32) << 11) | ((func as u32) << 8)
}

// ─── Direct MSI configuration (kernel → PCI config space) ────────────────────

/// Physical APIC ID used as the MSI destination (BSP by default policy).
pub fn destination_apic_id() -> u32 {
    crate::arch::x64::cpu_local::apic_id(0).unwrap_or(0)
}

/// Build an xAPIC MSI message address targeting `apic_id` (bits 19:12).
pub const fn msi_message_address(apic_id: u32) -> u32 {
    0xFEE0_0000 | ((apic_id & 0xFF) << 12)
}

/// Write MSI registers directly. Used when `pci.nem` is not active.
fn configure_msi_direct(bus: u8, dev: u8, func: u8, cap: u8, vector: u8) {
    use crate::hal::pci::{
        pci_config_read_word, pci_config_write_dword, pci_config_write_word,
    };

    let ctrl = pci_config_read_word(bus, dev, func, cap + 2);
    let is_64bit = (ctrl & (1 << 7)) != 0;

    // Message Address: real BSP APIC ID (not hard-coded CPU 0/APIC 0).
    pci_config_write_dword(
        bus, dev, func, cap + 4, msi_message_address(destination_apic_id()),
    );
    if is_64bit {
        pci_config_write_dword(bus, dev, func, cap + 8, 0);
    }

    // Message Data: fixed delivery, edge-triggered, vector[7:0]
    let data_off = if is_64bit { cap + 12 } else { cap + 8 };
    pci_config_write_dword(bus, dev, func, data_off, (vector as u32) & 0xFF);

    // Enable MSI (bit 0), clear MME[6:4]
    let new_ctrl = (ctrl & !0x0070) | 0x0001;
    pci_config_write_word(bus, dev, func, cap + 2, new_ctrl);
}

/// Delegate MSI configuration to `pci.nem` via the event bus.
/// Returns immediately — `pci.nem` acks asynchronously with EVENT_MSI_CONFIGURED.
fn configure_msi_via_eventbus(bus: u8, dev: u8, func: u8, cap: u8, vector: u8) {
    // data0: [63:32] = vector, [31:0] = packed BDF
    // data1: [7:0] = cap_offset, [15:8] = destination APIC ID
    let packed_bdf = pack_bdf(bus, dev, func);
    let data0: u64 = ((vector as u64) << 32) | (packed_bdf as u64);
    let data1: u64 = (cap as u64) | (((destination_apic_id() & 0xFF) as u64) << 8);

    let _ = crate::eventbus::EVENT_BUS.push_event(
        crate::eventbus::EVENT_MSI_CONFIGURE,
        crate::eventbus::SOURCE_KERNEL,
        0,          // device_id not used here
        data0,
        data1,
        crate::eventbus::EVENT_FLAG_URGENT,
    );
}

// ─── MSI-X per-entry table support ────────────────────────────────────────────

/// MSI-X table entry in a device's MMIO BAR (16 bytes each).
#[repr(C, packed)]
struct MsixTableEntry {
    msg_addr_low: u32,
    msg_addr_high: u32,
    msg_data: u32,
    vector_ctrl: u32,
}

const MSIX_VECTOR_CTRL_MASK: u32 = 1;

/// Configure a single MSI-X table entry for a device.
///
/// Reads the MSI-X capability to find the BAR index and table offset,
/// maps the BAR MMIO region, writes the per-entry message address + data,
/// and clears the entry's mask bit.
pub fn configure_msix_entry(
    bus: u8, dev: u8, func: u8, entry_index: u16, vector: u8,
) -> Result<(), &'static str> {
    use crate::hal::pci::{pci_config_read_word, pci_config_read_dword, pci_config_write_word};

    let cap = crate::hal::pci::find_capability(bus, dev, func, 0x11)
        .ok_or("Device has no MSI-X capability")?;

    let msg_ctrl = pci_config_read_word(bus, dev, func, cap + 2);
    let table_size = (msg_ctrl & 0x7FF) + 1;
    if entry_index >= table_size {
        return Err("MSI-X entry index out of range");
    }

    let bir_offset = pci_config_read_dword(bus, dev, func, cap + 4);
    let bir = (bir_offset & 0x7) as u8;
    let table_offset = (bir_offset & 0xFFFF_FFF8) as u64;

    let bar_raw = crate::hal::pci::read_bar(bus, dev, func, bir);
    if bar_raw == 0 || (bar_raw & 1) != 0 {
        return Err("MSI-X BAR is I/O space or not present");
    }
    let is_64bit = (bar_raw & 0x6) == 0x4;
    let bar_base = if is_64bit {
        let high = crate::hal::pci::read_bar(bus, dev, func, bir + 1) as u64;
        ((bar_raw & 0xFFFF_FFF0) as u64) | (high << 32)
    } else {
        (bar_raw & 0xFFFF_FFF0) as u64
    };

    let table_phys = bar_base + table_offset;

    let table_size_bytes = (table_size as u64) * 16;
    let page_aligned = table_phys & !0xFFF;
    let table_end = table_phys + table_size_bytes;
    let map_size = ((table_end + 0xFFF) & !0xFFF) - page_aligned;

    // Map the table through a fixed low virtual window, so tables above 4 GiB
    // (e.g. NVMe BAR0 at 0xC000000000) are usable without extending the
    // identity map.
    let virt_table = unsafe {
        match map_msix_table_mmio(page_aligned, map_size) {
            Some(base) => base + (table_phys - page_aligned),
            None => return Err("Failed to map MSI-X table MMIO"),
        }
    };

    let entry_addr = virt_table + (entry_index as u64) * 16;
    unsafe {
        // The MSI-X table lives in device MMIO (mapped UC-). Write each entry
        // field through the HAL MMIO abstraction.
        let entry = entry_addr as *mut MsixTableEntry;
        crate::hal::mmio::write32(
            core::ptr::addr_of_mut!((*entry).msg_addr_low) as usize,
            msi_message_address(destination_apic_id()));
        crate::hal::mmio::write32(
            core::ptr::addr_of_mut!((*entry).msg_addr_high) as usize, 0);
        crate::hal::mmio::write32(
            core::ptr::addr_of_mut!((*entry).msg_data) as usize, vector as u32);
        crate::hal::mmio::write32(
            core::ptr::addr_of_mut!((*entry).vector_ctrl) as usize, 0);
    }

    let new_ctrl = msg_ctrl | (1 << 15);
    pci_config_write_word(bus, dev, func, cap + 2, new_ctrl);

    kinfo!(LogSubsys::Msi,
        "Entry {} configured: vector {:#04x}, BAR{} + 0x{:x}",
        entry_index, vector, bir, table_offset
    );

    Ok(())
}

/// Fixed low virtual window used to map MSI-X tables. Tables can live above
/// 4 GiB (NVMe BAR0 is at 0xC000000000), and `map_mmio_4k` needs existing page
/// tables at the *virtual* address, so this 2 MiB window inside the low
/// identity region is split to 4 KiB pages first. Only one table is mapped at a
/// time (sufficient for the current single MSI-X consumer).
const MSIX_TABLE_VIRT: u64 = 0xFFC0_0000;
const MSIX_TABLE_MAP_MAX: u64 = 0x20_0000; // 2 MiB

/// Map the MSI-X table MMIO region as UC- (uncacheable) at [`MSIX_TABLE_VIRT`].
/// Returns the virtual base corresponding to `phys`, or `None` on failure.
unsafe fn map_msix_table_mmio(phys: u64, size: u64) -> Option<u64> {
    use x86_64::structures::paging::PageTableFlags;

    if size == 0 || size > MSIX_TABLE_MAP_MAX {
        return None;
    }

    let mut addr = MSIX_TABLE_VIRT & !0x1F_FFFF;
    let end = (MSIX_TABLE_VIRT + size + 0x1F_FFFF) & !0x1F_FFFF;
    while addr < end {
        if crate::arch::x64::paging::split_2mb_page(addr).is_err() {
            return None;
        }
        addr += 0x200_000;
    }

    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_CACHE;
    if !crate::arch::x64::paging::map_mmio_4k(MSIX_TABLE_VIRT, phys, size, flags) {
        return None;
    }
    Some(MSIX_TABLE_VIRT)
}

/// Configure a range of MSI-X entries for a device.
/// All entries share the same handler function.
pub fn configure_msix_entries(
    bus: u8, dev: u8, func: u8, num_entries: u16,
    handler: fn(vector: u8),
) -> Result<alloc::vec::Vec<u8>, &'static str> {
    let cap = crate::hal::pci::find_capability(bus, dev, func, 0x11)
        .ok_or("Device has no MSI-X capability")?;
    let msg_ctrl = crate::hal::pci::pci_config_read_word(bus, dev, func, cap + 2);
    let table_size = (msg_ctrl & 0x7FF) + 1;
    let count = num_entries.min(table_size);

    let mut vectors = alloc::vec::Vec::with_capacity(count as usize);
    for i in 0..count {
        let vector = msi_alloc_vector().ok_or("No free MSI-X vectors")?;
        configure_msix_entry(bus, dev, func, i, vector)?;
        crate::arch::x64::idt::msi_register_handler(vector, handler);
        vectors.push(vector);
    }

    kinfo!(LogSubsys::Msi,
        "Configured {} entries for {:02x}:{:02x}.{}: vectors {:?}",
        count, bus, dev, func, vectors
    );

    Ok(vectors)
}

// ─── EVENT_MSI_CONFIGURED kernel-side listener ────────────────────────────────

/// Event handler registered in the kernel event bus.
/// Called when `pci.nem` completes an MSI configuration request.
fn on_msi_configured(ev: &crate::eventbus::Event) {
    let packed_bdf = ev.data0 as u32;
    let bus  = ((packed_bdf >> 16) & 0xFF) as u8;
    let dev  = ((packed_bdf >> 11) & 0x1F) as u8;
    let func = ((packed_bdf >>  8) & 0x07) as u8;
    kdebug!(LogSubsys::Msi,
        "pci.nem confirmed MSI on {:02x}:{:02x}.{}",
        bus, dev, func
    );
}

/// Register the `EVENT_MSI_CONFIGURED` listener.  Call once during kernel init
/// (after the event bus is available but before any driver tries MSI).
pub fn init() {
    let _ = crate::eventbus::EVENT_BUS.register_handler(
        crate::eventbus::EVENT_MSI_CONFIGURED,
        on_msi_configured,
        "msi_configured_ack",
    );
}

/// Bounded boot self-check of the whole MSI delivery path: allocate a scratch
/// vector, register a probe handler, send a self-IPI to it and confirm the
/// handler ran through the shared IDT stub (`msi_generic_handler` → LAPIC ISR →
/// `msi_dispatch`). Requires interrupts enabled; the scratch vector is freed
/// afterwards.
pub fn run_delivery_self_check() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static HIT: AtomicBool = AtomicBool::new(false);
    fn probe(_v: u8) {
        HIT.store(true, Ordering::SeqCst);
    }

    let eoi = crate::hal::lapic_eoi_addr();
    if eoi == 0 {
        kinfo!(LogSubsys::Msi, "delivery self-check: skipped (no LAPIC)");
        return;
    }
    let Some(v) = msi_alloc_vector() else {
        kerror!(LogSubsys::Msi, "delivery self-check: no free vector");
        return;
    };
    HIT.store(false, Ordering::SeqCst);
    crate::arch::x64::idt::msi_register_handler(v, probe);

    // Self-IPI through the serialized LAPIC ICR writer (delivery
    // status wait + per-CPU lock), never direct MMIO.
    if unsafe { crate::arch::x64::ipi::send_ipi_self(v) }.is_err() {
        crate::arch::x64::idt::msi_unregister_handler(v);
        msi_free_vector(v);
        kerror!(LogSubsys::Msi, "delivery self-check: ICR send failed (vector {})", v);
        return;
    }
    let mut ok = false;
    for _ in 0..5_000_000 {
        if HIT.load(Ordering::SeqCst) {
            ok = true;
            break;
        }
        core::hint::spin_loop();
    }

    crate::arch::x64::idt::msi_unregister_handler(v);
    msi_free_vector(v);
    if ok {
        kinfo!(LogSubsys::Msi, "delivery self-check: PASS (vector {})", v);
    } else {
        kerror!(LogSubsys::Msi, "delivery self-check: FAIL (vector {})", v);
    }
}

// ─── High-level facade ────────────────────────────────────────────────────────

/// Allocate a vector, configure the PCI MSI capability (directly or via
/// `pci.nem`), and register an IDT handler — all in one call.
///
/// Returns the allocated vector number on success.
pub fn msi_request(
    bus: u8, dev: u8, func: u8,
    handler: fn(vector: u8),
) -> Result<u8, &'static str> {
    // 1. Find MSI capability (cap ID 0x05) — kernel always reads this itself.
    let cap = crate::hal::pci::find_capability(bus, dev, func, 0x05)
        .ok_or("Device has no MSI capability")?;

    // 2. Allocate a free IDT vector.
    let vector = msi_alloc_vector().ok_or("No free MSI vectors available")?;

    // 3. Register the handler BEFORE enabling MSI in the device, so a message
    //    that fires immediately is never dispatched to a missing handler
    //    (msi_dispatch would otherwise treat it as spurious and discard it).
    crate::arch::x64::idt::msi_register_handler(vector, handler);

    // 4. Configure PCI registers — delegate to pci.nem if active, else direct.
    if pci_nem_is_active() {
        configure_msi_via_eventbus(bus, dev, func, cap, vector);
        // pci.nem will fire back EVENT_MSI_CONFIGURED asynchronously.
        kdebug!(LogSubsys::Msi,
            "Delegated {:02x}:{:02x}.{} → vector {:#04x} to pci.nem",
            bus, dev, func, vector
        );
    } else {
        configure_msi_direct(bus, dev, func, cap, vector);
        kdebug!(LogSubsys::Msi,
            "Direct config {:02x}:{:02x}.{} → vector {:#04x}",
            bus, dev, func, vector
        );
    }

    Ok(vector)
}

/// Release an MSI vector: disable MSI on the device, unregister the handler,
/// and return the vector to the free pool.
pub fn msi_release(bus: u8, dev: u8, func: u8, vector: u8) {
    // Disable MSI Enable bit via direct access (always safe to write directly).
    if let Some(cap) = crate::hal::pci::find_capability(bus, dev, func, 0x05) {
        let ctrl = crate::hal::pci::pci_config_read_word(bus, dev, func, cap + 2);
        crate::hal::pci::pci_config_write_word(bus, dev, func, cap + 2, ctrl & !0x0001);
    }
    crate::arch::x64::idt::msi_unregister_handler(vector);
    msi_free_vector(vector);
    kinfo!(LogSubsys::Msi,
        "Released {:02x}:{:02x}.{} vector {:#04x}",
        bus, dev, func, vector
    );
}

// ─── Tests ────────────────────────────────────────────────────────────────────

pub fn register_msi_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use crate::arch::x64::cpu_local;

    // The allocator must never hand out the syscall gate (0x80) or an IPI
    // vector (0xF0-0xF2): those have fixed IDT handlers and a device MSI on
    // them would be lost (and an IPI clobbered).
    test_case!("msi_allocator_reserves_syscall_and_ipi_vectors", {
        let mut allocated = alloc::vec::Vec::new();
        for _ in 0..64 {
            match msi_alloc_vector() {
                Some(v) => {
                    test_true!(v != 0x80);
                    test_true!(!(0xF0..=0xF3).contains(&v));
                    allocated.push(v);
                }
                None => break,
            }
        }
        for v in allocated {
            msi_free_vector(v);
        }
    });

    // Register -> dispatch -> unregister round trip through the (now IRQ-safe)
    // handler table.
    test_case!("msi_message_address_uses_real_apic_id", {
        let bsp = destination_apic_id();
        let addr = msi_message_address(bsp);
        test_eq!(addr & 0xFEE0_0000, 0xFEE0_0000);
        test_eq!((addr >> 12) & 0xFF, bsp & 0xFF);
        test_eq!(cpu_local::apic_id(0), Some(bsp));
        // Encodes arbitrary physical IDs, e.g. 0x12.
        test_eq!((msi_message_address(0x12) >> 12) & 0xFF, 0x12);
    });

    test_case!("msi_register_dispatch_unregister", {
        static CALLS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        static OBSERVED_IRQL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
        fn handler(_v: u8) {
            CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            OBSERVED_IRQL.store(
                crate::hal::x64::irql::current_irql(),
                core::sync::atomic::Ordering::Release,
            );
        }
        let v = msi_alloc_vector().expect("no free MSI vector");
        test_true!(!crate::arch::x64::idt::msi_handler_registered(v));
        crate::arch::x64::idt::msi_register_handler(v, handler);
        test_true!(crate::arch::x64::idt::msi_handler_registered(v));
        crate::arch::x64::idt::msi_dispatch(v);
        test_eq!(CALLS.load(core::sync::atomic::Ordering::Relaxed), 1u64);
        test_eq!(
            OBSERVED_IRQL.load(core::sync::atomic::Ordering::Acquire),
            crate::hal::x64::irql::dirql_for_vector(v),
        );
        test_eq!(
            crate::hal::x64::irql::current_irql(),
            crate::hal::x64::irql::PASSIVE_LEVEL,
        );
        crate::arch::x64::idt::msi_unregister_handler(v);
        test_true!(!crate::arch::x64::idt::msi_handler_registered(v));
        msi_free_vector(v);
    });
}
