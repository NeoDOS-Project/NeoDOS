// src/drivers/nem/v3loader.rs
// NEM v3 — Standalone binary driver loader
//
// Loads a NEM v3 standalone binary (.nem file), allocates memory from the
// kernel heap, applies relocations, resolves undefined symbols against the
// kernel export table, and returns function pointers for entry points.

use alloc::vec::Vec;
use crate::nem::{self, NemReloc, NemSymbol, ParsedNemV3, DriverCategory};
use crate::nem::{
    R_NEM_64, R_NEM_PC32, R_NEM_32, R_NEM_32S, R_NEM_PLT32,
    NEM_SECT_TEXT, NEM_SECT_RODATA, NEM_SECT_DATA, NEM_SECT_UNDEF,
};
use crate::drivers::driver_runtime;
use crate::drivers::isolation;
use crate::log::LogSubsys;

// ── Kernel Export Table ──

pub struct KernelExport {
    pub name: &'static str,
    pub addr: *const (),
}

// Safety: KernelExport is read-only after init, only mutated at compile-time
unsafe impl Sync for KernelExport {}

macro_rules! export_entry {
    ($fn:ident) => {
        KernelExport { name: stringify!($fn), addr: $fn as *const () }
    };
}

pub fn kernel_exports() -> &'static [KernelExport] {
    KERNEL_EXPORTS
}

pub fn resolve_export(name: &str) -> Option<*const ()> {
    KERNEL_EXPORTS.iter().find(|e| e.name == name).map(|e| e.addr)
}

use crate::drivers::nem::hst::{
    hst_ack_irq, hst_ecam_is_active, hst_ecam_read_dword, hst_ecam_write_dword,
    hst_get_ticks, hst_inb, hst_inl, hst_inw,
    hst_log, hst_outb, hst_outl, hst_outw,
    hst_push_event, hst_push_input_byte, hst_push_mouse_event,
    hst_register_block_device, hst_unregister_block_device,
    hst_virt_to_phys,
};
use crate::drivers::nem::net_bridge::{
    hst_register_network_device, hst_set_network_link_state, hst_unregister_network_device,
};

static KERNEL_EXPORTS: &[KernelExport] = &[
    export_entry!(hst_push_input_byte),
    export_entry!(hst_push_mouse_event),
    export_entry!(hst_log),
    export_entry!(hst_get_ticks),
    export_entry!(hst_ack_irq),
    export_entry!(hst_push_event),
    export_entry!(hst_inb),
    export_entry!(hst_outb),
    export_entry!(hst_inw),
    export_entry!(hst_outw),
    export_entry!(hst_inl),
    export_entry!(hst_outl),
    export_entry!(hst_ecam_is_active),
    export_entry!(hst_ecam_read_dword),
    export_entry!(hst_ecam_write_dword),
    export_entry!(hst_register_block_device),
    export_entry!(hst_unregister_block_device),
    export_entry!(hst_register_network_device),
    export_entry!(hst_unregister_network_device),
    export_entry!(hst_set_network_link_state),
    export_entry!(hst_virt_to_phys),
];

// ── Memory allocation (isolated region) ──

/// Allocate a slot in the isolated driver region.
/// Uses a placeholder driver ID that will be replaced after registration.
fn alloc_driver_memory(size: usize) -> Option<*mut u8> {
    if size == 0 || size > isolation::MAX_DRIVER_SIZE as usize {
        return None;
    }
    // Allocate a slot in the isolated region (temp driver_id = 0xFFFF_FFFE)
    let slot_base = isolation::allocate_driver_slot(0xFFFF_FFFE, size as u64)?;

    // Allocate pages for the driver within the slot, initially as RW for loading
    // (will be set to RX/R/RW after copying sections)
    let end = slot_base + size as u64;
    let mut addr = slot_base;
    while addr < end {
        if isolation::alloc_isolated_page(addr, 0x2).is_none() {
            // Rollback on OOM: freeing the slot once unmaps/releases only the
            // pages actually allocated so far.
            isolation::free_driver_slot_at(slot_base);
            return None;
        }
        addr += crate::arch::x64::paging::PAGE_4K;
    }

    Some(slot_base as *mut u8)
}

unsafe fn free_heap_fallback(ptr: *mut u8, size: usize) {
    if let Ok(layout) = core::alloc::Layout::from_size_align(size, 16) {
        alloc::alloc::dealloc(ptr, layout);
    }
}

// ── Load result ──

#[derive(Debug)]
pub struct NemV3LoadResult {
    pub base: *mut u8,
    pub total_size: usize,
    pub text_base: *mut u8,
    pub rodata_base: *mut u8,
    pub data_base: *mut u8,
    pub text_size: u64,
    pub rodata_size: u64,
    pub data_size: u64,
    pub bss_size: u64,
    pub entry_init: Option<unsafe extern "C" fn() -> i32>,
    pub entry_event: Option<unsafe extern "C" fn(*const crate::eventbus::Event) -> i32>,
    pub entry_activate: Option<unsafe extern "C" fn() -> i32>,
    pub entry_fini: Option<unsafe extern "C" fn() -> i32>,
    pub name: Vec<u8>,
    pub category: DriverCategory,
    pub isolated: bool,             // X4: true if loaded in isolated region
    pub driver_id: u32,             // X4: driver ID (0 = not yet bound)
}

/// Load a NEM v3 standalone binary into the isolated region (or heap fallback).
///
/// 1. Parses the .nem v3 format
/// 2. Validates ABI
/// 3. Allocates slot in isolated driver region (falls back to kernel heap)
/// 4. Copies sections, sets page permissions (RX for code, R for rodata, RW for data)
/// 5. Applies relocations (resolves kernel exports)
/// 6. Finds entry points
pub fn load_nem_v3(data: &[u8]) -> Result<NemV3LoadResult, &'static str> {
    let parsed = nem::parse_nem_v3(data).ok_or("Invalid NEM v3 header")?;
    validate_v3_abi(&parsed)?;

    let total = parsed.header.total_mem_size as usize;
    if total == 0 || total > isolation::MAX_DRIVER_SIZE as usize {
        return Err("Invalid driver size");
    }

    let text_size = parsed.header.text_size as u64;
    let rodata_size = parsed.header.rodata_size as u64;
    let data_size = parsed.header.data_size as u64;
    // AUDIT-002 (defense in depth): the parser already rejects sections that do
    // not fit in `total_mem_size`, but a second checked computation here keeps
    // the allocation/copy invariant local and makes an underflow impossible.
    let section_bytes = text_size
        .checked_add(rodata_size)
        .and_then(|v| v.checked_add(data_size))
        .ok_or("Driver section sizes overflow")?;
    if section_bytes > total as u64 {
        return Err("Driver sections exceed total_mem_size");
    }
    let bss_size = (total as u64)
        .checked_sub(section_bytes)
        .ok_or("Driver section sizes exceed total_mem_size")?;

    // Isolated drivers use page-aligned section bases so each section can get
    // independent W^X permissions. Heap fallback keeps the compact layout.
    let align_up = |v: usize| (v + 0xFFF) & !0xFFF;
    let aligned_rodata_off = align_up(text_size as usize);
    let aligned_data_off = align_up(aligned_rodata_off + rodata_size as usize);
    let aligned_bss_off = align_up(aligned_data_off + data_size as usize);
    let aligned_total = aligned_bss_off
        .checked_add(align_up(bss_size as usize))
        .ok_or("Aligned section sizes overflow")?;

    // A page-aligned W^X layout must fit inside one isolated slot. Refusing
    // oversized aligned layouts is safer than silently dropping isolation and
    // falling back to executable/executable-capable heap memory.
    if aligned_total > isolation::MAX_DRIVER_SIZE as usize {
        return Err("Aligned driver layout exceeds isolated slot size");
    }
    let base = alloc_driver_memory(aligned_total)
        .ok_or("No isolated driver slot available")?;
    let isolated = true;

    let (rodata_off, data_off, bss_off) = if isolated {
        (aligned_rodata_off, aligned_data_off, aligned_bss_off)
    } else {
        let rodata_off = text_size as usize;
        let data_off = rodata_off + rodata_size as usize;
        let bss_off = data_off + data_size as usize;
        (rodata_off, data_off, bss_off)
    };

    unsafe {
        core::ptr::copy_nonoverlapping(parsed.text.as_ptr(), base, parsed.text.len());
        core::ptr::copy_nonoverlapping(parsed.rodata.as_ptr(), base.add(rodata_off), parsed.rodata.len());
        core::ptr::copy_nonoverlapping(parsed.data.as_ptr(), base.add(data_off), parsed.data.len());
    }

    let text_base = base;
    let rodata_base = unsafe { base.add(rodata_off) };
    let data_base = unsafe { base.add(data_off) };
    let bss_base = unsafe { base.add(bss_off) };

    if isolated {
        let slot_base = base as u64;
        let aligned_text = align_up(text_size as usize) as u64;
        let aligned_rodata = align_up(rodata_size as usize) as u64;
        let aligned_data = align_up(data_size as usize) as u64;
        let aligned_bss = align_up(bss_size as usize) as u64;
        if !isolation::set_driver_layout_at(
            slot_base, aligned_text, aligned_rodata, aligned_data, aligned_bss,
        ) {
            isolation::free_driver_slot_at(slot_base);
            return Err("Failed to bind isolated driver layout");
        }
        kinfo!(LogSubsys::Nem, "Loaded into isolated region @ 0x{:x} ({} KB, mode=basic)", slot_base, aligned_total / 1024);
    }

    // Apply relocations
    for reloc in parsed.relocs {
        if let Err(e) = apply_relocation(
            reloc,
            text_base,
            rodata_base,
            data_base,
            bss_base,
            text_size,
            rodata_size,
            data_size,
            bss_size,
            parsed.symbols,
            parsed.strtab,
        ) {
            // AUDIT-003: a rejected relocation must not leak the slot/heap
            // allocation made for this image.
            if isolated {
                isolation::free_driver_slot_at(base as u64);
            } else {
                unsafe { free_heap_fallback(base, total); }
            }
            return Err(e);
        }
    }

    // Enforce W^X on isolated sections after relocations and before any
    // driver code can execute.
    if isolated {
        let ok = isolation::set_rx_permissions(base as u64, text_size)
            && isolation::set_ro_permissions(rodata_base as u64, rodata_size)
            && isolation::set_rw_permissions(data_base as u64, data_size)
            && isolation::set_rw_permissions(bss_base as u64, bss_size);
        if !ok {
            isolation::free_driver_slot_at(base as u64);
            return Err("Failed to apply isolated driver page permissions");
        }
    }

    // Find entry points (first by symbol name, fallback to header offset).
    // Any entry symbol/offset must resolve inside the executable text section.
    let entries = (|| -> Result<_, &'static str> {
        let entry_init = find_entry_fn(parsed.symbols, parsed.strtab, "driver_init", text_base, text_size, parsed.header.entry_init)?;
        let entry_event = find_entry_event(parsed.symbols, parsed.strtab, "driver_on_event", text_base, text_size, parsed.header.entry_event)?;
        let entry_activate = find_entry_fn(parsed.symbols, parsed.strtab, "driver_activate", text_base, text_size, 0)?;
        let entry_fini = find_entry_fn(parsed.symbols, parsed.strtab, "driver_fini", text_base, text_size, parsed.header.entry_fini)?;
        Ok((entry_init, entry_event, entry_activate, entry_fini))
    })();
    let (entry_init, entry_event, entry_activate, entry_fini) = match entries {
        Ok(v) => v,
        Err(e) => {
            if isolated {
                isolation::free_driver_slot_at(base as u64);
            } else {
                unsafe { free_heap_fallback(base, total); }
            }
            return Err(e);
        }
    };

    Ok(NemV3LoadResult {
        base,
        total_size: if isolated { aligned_total } else { total },
        text_base,
        rodata_base,
        data_base,
        text_size,
        rodata_size,
        data_size,
        bss_size,
        entry_init,
        entry_event,
        entry_activate,
        entry_fini,
        name: parsed.name.as_bytes().to_vec(),
        category: parsed.category,
        isolated,
        driver_id: 0,
    })
}

/// Bind an isolated region slot to a driver after registration.
/// Called by the boot loader after `driver_runtime::register_driver_ext()` returns an ID.
/// Sets the driver_id on the slot and records the isolation region in the driver runtime.
pub fn bind_isolated_driver(driver_id: u32, result: &NemV3LoadResult) {
    if !result.isolated {
        return;
    }
    let old_id = 0xFFFF_FFFEu32;

    // Update the slot's driver_id in the isolation tracker
    let slot_base = result.base as u64;
    // The isolation tracker uses the old placeholder ID; we need to
    // free the old slot and re-allocate with the real ID.
    // Since re-allocation with the same address isn't directly supported,
    // we directly update the region table.
    for region in isolation::ISOLATED_REGIONS.lock().iter_mut() {
        if region.in_use && region.driver_id == old_id && region.base == slot_base {
            region.driver_id = driver_id;
            break;
        }
    }

    // Record isolation info in the driver runtime
    let size = result.total_size as u64;
    let _ = driver_runtime::DRIVER_RUNTIME.lock()
        .set_isolation_region(driver_id, slot_base, size);

    kinfo!(LogSubsys::Nem, "Isolation bound: driver {} → isolated region @ 0x{:x}", driver_id, slot_base);
}

/// Unload a driver from the isolated region (or free heap memory).
pub unsafe fn unload_nem_v3(result: &NemV3LoadResult) {
    if result.isolated {
        // Always release by exact slot base: an unbound/failed load still has
        // the placeholder driver id but its slot must be reclaimed.
        isolation::free_driver_slot_at(result.base as u64);
    } else {
        free_heap_fallback(result.base, result.total_size);
    }
}

// ── ABI validation ──

fn validate_v3_abi(parsed: &ParsedNemV3) -> Result<(), &'static str> {
    let result = crate::drivers::abi::negotiate_default(
        parsed.header.abi_min,
        parsed.header.abi_target,
        parsed.header.abi_max,
    );
    if result.is_compatible() {
        Ok(())
    } else {
        Err(result.to_str())
    }
}

// ── Entry point resolution ──

fn get_sym_name<'a>(sym: &NemSymbol, strtab: &'a [u8]) -> Option<&'a str> {
    let off = sym.name_off as usize;
    if off >= strtab.len() { return None; }
    let end = strtab[off..].iter().position(|&b| b == 0)?;
    core::str::from_utf8(&strtab[off..off + end]).ok()
}

fn resolve_entry_offset(
    symbols: &[NemSymbol], strtab: &[u8], name: &str,
    text_size: u64, fallback: u32,
) -> Result<Option<usize>, &'static str> {
    for sym in symbols {
        if sym.section == NEM_SECT_UNDEF { continue; }
        if get_sym_name(sym, strtab) == Some(name) {
            if sym.section != NEM_SECT_TEXT as u16 {
                return Err("Entry symbol is not in text section");
            }
            if (sym.value as u64) >= text_size {
                return Err("Entry symbol offset outside text section");
            }
            return Ok(Some(sym.value as usize));
        }
    }
    if fallback != 0 && fallback != 0xFFFFFFFF {
        if fallback as u64 >= text_size {
            return Err("Entry fallback offset outside text section");
        }
        return Ok(Some(fallback as usize));
    }
    Ok(None)
}

fn find_entry_fn(
    symbols: &[NemSymbol], strtab: &[u8], name: &str,
    text_base: *mut u8, text_size: u64, fallback: u32,
) -> Result<Option<unsafe extern "C" fn() -> i32>, &'static str> {
    Ok(resolve_entry_offset(symbols, strtab, name, text_size, fallback)?.map(|off| {
        let addr = unsafe { text_base.add(off) };
        // SAFETY: offset was validated inside the executable text section.
        unsafe { core::mem::transmute::<*mut u8, unsafe extern "C" fn() -> i32>(addr) }
    }))
}

fn find_entry_event(
    symbols: &[NemSymbol], strtab: &[u8], name: &str,
    text_base: *mut u8, text_size: u64, fallback: u32,
) -> Result<Option<unsafe extern "C" fn(*const crate::eventbus::Event) -> i32>, &'static str> {
    Ok(resolve_entry_offset(symbols, strtab, name, text_size, fallback)?.map(|off| {
        let addr = unsafe { text_base.add(off) };
        // SAFETY: offset was validated inside the executable text section.
        unsafe { core::mem::transmute::<*mut u8, unsafe extern "C" fn(*const crate::eventbus::Event) -> i32>(addr) }
    }))
}

// ── Relocation ──

#[allow(clippy::too_many_arguments)]
fn apply_relocation(
    reloc: &NemReloc,
    text_base: *mut u8,
    rodata_base: *mut u8,
    data_base: *mut u8,
    bss_base: *mut u8,
    text_size: u64,
    rodata_size: u64,
    data_size: u64,
    bss_size: u64,
    symbols: &[NemSymbol],
    strtab: &[u8],
) -> Result<(), &'static str> {
    let (section_base, section_size) = match reloc.section as u8 {
        NEM_SECT_TEXT => (text_base, text_size),
        NEM_SECT_RODATA => (rodata_base, rodata_size),
        NEM_SECT_DATA => (data_base, data_size),
        crate::nem::NEM_SECT_BSS => (bss_base, bss_size),
        _ => return Err("Invalid relocation section"),
    };

    // AUDIT-003: the target of a relocation is attacker-controlled input. A
    // value outside the image is an arbitrary Ring-0 write (LAPIC/IOAPIC, page
    // tables, other driver slots), so validate the destination before writing.
    let write_len: u64 = match reloc.r_type {
        R_NEM_64 => 8,
        R_NEM_PC32 | R_NEM_PLT32 | R_NEM_32 | R_NEM_32S => 4,
        _ => return Err("Unknown relocation type"),
    };
    if (reloc.offset as u64)
        .checked_add(write_len)
        .map_or(true, |end| end > section_size)
    {
        return Err("Relocation offset out of bounds");
    }

    let place = unsafe { section_base.add(reloc.offset as usize) };

    let (sym_value, _is_undef) = if reloc.sym_idx == 0xFF {
        (text_base as u64, false)
    } else if (reloc.sym_idx as usize) < symbols.len() {
        let sym = &symbols[reloc.sym_idx as usize];
        if sym.section == NEM_SECT_UNDEF {
            let sym_name = get_sym_name(sym, strtab).ok_or("Symbol name not found")?;
            let addr = resolve_export(sym_name).ok_or("Unresolved kernel symbol")?;
            (addr as u64, true)
        } else {
            let (sym_section_base, sym_section_size) = match sym.section as u8 {
                NEM_SECT_TEXT => (text_base, text_size),
                NEM_SECT_RODATA => (rodata_base, rodata_size),
                NEM_SECT_DATA => (data_base, data_size),
                crate::nem::NEM_SECT_BSS => (bss_base, bss_size),
                _ => return Err("Invalid symbol section"),
            };
            if sym.value as u64 > sym_section_size {
                return Err("Symbol value out of bounds");
            }
            (unsafe { sym_section_base.add(sym.value as usize) } as u64, false)
        }
    } else {
        return Err("Symbol index out of range");
    };

    let s = sym_value;
    let a = reloc.addend as i64;
    let p = place as u64;

    unsafe {
        match reloc.r_type {
            R_NEM_64 => {
                core::ptr::write(place as *mut u64, s.wrapping_add(a as u64));
            }
            R_NEM_PC32 | R_NEM_PLT32 => {
                core::ptr::write(place as *mut i32, (s as i64).wrapping_add(a).wrapping_sub(p as i64) as i32);
            }
            R_NEM_32 => {
                core::ptr::write(place as *mut u32, s.wrapping_add(a as u64) as u32);
            }
            R_NEM_32S => {
                core::ptr::write(place as *mut i32, (s as i64).wrapping_add(a) as i32);
            }
            _ => return Err("Unknown relocation type"),
        }
    }

    Ok(())
}

// ── Event Bus Bridge ──
// Bridges the v3 driver's driver_on_event(*const NeoEvent) -> i32 calling
// convention to the kernel event bus's fn(&Event) ABI.

const MAX_V3_HANDLERS: usize = 8;

#[derive(Copy, Clone)]
struct V3HandlerEntry {
    event_type: u32,
    fn_ptr: usize,
    driver_id: u32,
}

static V3_HANDLERS: spin::Mutex<[Option<V3HandlerEntry>; MAX_V3_HANDLERS]> =
    spin::Mutex::new([None; MAX_V3_HANDLERS]);

fn v3_event_bridge_slot(slot: usize, event: &crate::eventbus::Event) {
    let entry = {
        let table = V3_HANDLERS.lock();
        table.get(slot).and_then(|e| *e)
    };
    if let Some(e) = entry {
        if e.event_type == event.event_type {
            unsafe { crate::drivers::nem::driver::set_current_driver(e.driver_id); }
            let f: unsafe extern "C" fn(*const crate::eventbus::Event) -> i32 =
                unsafe { core::mem::transmute(e.fn_ptr) };
            let _ = unsafe { f(event as *const _) };
            unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        }
    }
}

macro_rules! v3_bridge_fn {
    ($name:ident, $idx:expr) => {
        fn $name(event: &crate::eventbus::Event) { v3_event_bridge_slot($idx, event); }
    };
}
v3_bridge_fn!(v3_bridge_0, 0);
v3_bridge_fn!(v3_bridge_1, 1);
v3_bridge_fn!(v3_bridge_2, 2);
v3_bridge_fn!(v3_bridge_3, 3);
v3_bridge_fn!(v3_bridge_4, 4);
v3_bridge_fn!(v3_bridge_5, 5);
v3_bridge_fn!(v3_bridge_6, 6);
v3_bridge_fn!(v3_bridge_7, 7);

const V3_BRIDGES: [fn(&crate::eventbus::Event); MAX_V3_HANDLERS] = [
    v3_bridge_0, v3_bridge_1, v3_bridge_2, v3_bridge_3,
    v3_bridge_4, v3_bridge_5, v3_bridge_6, v3_bridge_7,
];

/// Register a v3 driver's event handler with the kernel event bus.
/// Dispatches to the correct driver via a per-event-type lookup table.
pub fn register_v3_event_bus_handler(
    entry_event: Option<unsafe extern "C" fn(*const crate::eventbus::Event) -> i32>,
    event_type: u32,
    driver_id: u32,
) -> Result<(), ()> {
    let event_fn_ptr = match entry_event {
        Some(f) => f as usize,
        None => return Ok(()),
    };
    let slot_idx = {
        let mut table = V3_HANDLERS.lock();
        let pos = table.iter().position(|slot| slot.is_none());
        match pos {
            Some(i) => {
                table[i] = Some(V3HandlerEntry {
                    event_type,
                    fn_ptr: event_fn_ptr,
                    driver_id,
                });
                i
            }
            None => return Err(()),
        }
    };
    if crate::eventbus::EVENT_BUS
        .register_handler(
            event_type,
            crate::eventbus::EventCallback::from(V3_BRIDGES[slot_idx]),
            "v3_driver_event",
        )
        .is_err()
    {
        V3_HANDLERS.lock()[slot_idx] = None;
        return Err(());
    }
    Ok(())
}

/// Remove every v3 event handler and Event Bus callback owned by `driver_id`
/// before its isolated code is freed (#942).  After this returns no queued or
/// future event can call into the unloaded driver image.
pub fn unregister_v3_driver(driver_id: u32) -> usize {
    let mut removed = 0usize;
    let slots: Vec<usize> = {
        let mut table = V3_HANDLERS.lock();
        let mut indices = Vec::new();
        for (i, slot) in table.iter_mut().enumerate() {
            if slot.is_some_and(|e| e.driver_id == driver_id) {
                *slot = None;
                indices.push(i);
            }
        }
        indices
    };
    for i in slots {
        let _ = crate::eventbus::EVENT_BUS.unregister_handler(V3_BRIDGES[i]);
        removed += 1;
    }
    removed
}

// ── Tests ──

#[path = "v3loader_tests.rs"]
mod tests;
pub use tests::register_v3_loader_tests;
