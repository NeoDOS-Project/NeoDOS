// Hot Reload — driver unload/reload with graceful drain, ownership tracking, and ABI check
//
// W2. Hot reload drivers — Runtime loading/unloading/reloading without reboot
//
// Features:
//   1. Graceful unload: calls driver_fini(), sends EVENT_DRIVER_UNLOAD, waits for ack
//   2. Force unload: skips ack wait, marks orphaned resources
//   3. Resource tracking: block devices, event handlers tracked per driver
//   4. Version check: ABI compatibility verified on reload
//   5. Clean state machine integration: Active → Unloading → Unloaded → Loaded

use alloc::string::ToString;
use crate::drivers::driver_runtime::{self, DriverId, DriverState, PipelineStep};
use crate::drivers::nem::v3loader;
use crate::drivers::nem::v3loader::NemV3LoadResult;
use crate::eventbus::{EVENT_DRIVER_UNLOAD, EVENT_DRIVER_UNLOAD_ACK, SOURCE_KERNEL, Event};
use crate::nem;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Mutex;
use lazy_static::lazy_static;
use crate::log::LogSubsys;

// ── Constants ──

/// Maximum ticks to wait for a driver ACK before force-unloading.
pub const UNLOAD_DRAIN_TIMEOUT_TICKS: u64 = 100;

// ── Resource types ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ResourceType {
    BlockDevice = 0,
    NetworkDevice = 1,
    ObNamespace = 2,
}

#[derive(Debug, Clone, Copy)]
pub struct ResourceRecord {
    pub driver_id: DriverId,
    pub resource_type: ResourceType,
    pub resource_id: u32,
}

// ── Hot reload entry (stores load result for unload cleanup) ──

pub struct HotReloadEntry {
    pub driver_id: DriverId,
    pub entry_fini: Option<unsafe extern "C" fn() -> i32>,
    pub name: Vec<u8>,
    pub category: nem::DriverCategory,
    pub isolated: bool,
    pub isolated_base: u64,
    pub isolated_size: u64,
    pub loaded_at_tick: u64,
}

// ── Resource registry ──

pub struct ResourceRegistry {
    resources: Vec<ResourceRecord>,
}

impl ResourceRegistry {
    pub const fn new() -> Self {
        ResourceRegistry { resources: Vec::new() }
    }

    pub fn track(&mut self, driver_id: DriverId, resource_type: ResourceType, resource_id: u32) {
        self.resources.push(ResourceRecord { driver_id, resource_type, resource_id });
    }

    pub fn untrack(&mut self, driver_id: DriverId, resource_type: ResourceType, resource_id: u32) {
        self.resources.retain(|r| !(r.driver_id == driver_id && r.resource_type == resource_type && r.resource_id == resource_id));
    }

    pub fn untrack_all(&mut self, driver_id: DriverId) -> Vec<ResourceRecord> {
        let mut removed = Vec::new();
        self.resources.retain(|r| {
            if r.driver_id == driver_id {
                removed.push(*r);
                false
            } else {
                true
            }
        });
        removed
    }

    pub fn resources_for(&self, driver_id: DriverId) -> Vec<ResourceRecord> {
        self.resources.iter().filter(|r| r.driver_id == driver_id).copied().collect()
    }
}

// ── Hot reload registry ──

pub struct HotReloadRegistry {
    entries: Vec<HotReloadEntry>,
}

impl HotReloadRegistry {
    pub const fn new() -> Self {
        HotReloadRegistry { entries: Vec::new() }
    }

    /// Register (or replace) a load result. The registry is unbounded in
    /// practice (drivers are bounded by DriverRuntime::MAX_DRIVERS) so unload
    /// metadata is never dropped for a live driver.
    pub fn register(&mut self, driver_id: DriverId, result: &NemV3LoadResult) -> bool {
        // Remove old entry for same driver_id (if reloading)
        self.entries.retain(|e| e.driver_id != driver_id);
        self.entries.push(HotReloadEntry {
            driver_id,
            entry_fini: result.entry_fini,
            name: result.name.clone(),
            category: result.category,
            isolated: result.isolated,
            isolated_base: result.base as u64,
            isolated_size: result.total_size as u64,
            loaded_at_tick: crate::hal::get_ticks(),
        });
        true
    }

    pub fn unregister(&mut self, driver_id: DriverId) {
        self.entries.retain(|e| e.driver_id != driver_id);
    }

    pub fn get(&self, driver_id: DriverId) -> Option<&HotReloadEntry> {
        self.entries.iter().find(|e| e.driver_id == driver_id)
    }

}

// ── Global singletons ──

lazy_static! {
    pub static ref HOT_RELOAD_REGISTRY: Mutex<HotReloadRegistry> = Mutex::new(HotReloadRegistry::new());
    pub static ref RESOURCE_REGISTRY: Mutex<ResourceRegistry> = Mutex::new(ResourceRegistry::new());
}

/// Per-driver unload ack flag — set by the driver when it receives EVENT_DRIVER_UNLOAD.
static UNLOAD_ACK_FLAG: AtomicBool = AtomicBool::new(false);
static UNLOAD_ACK_DRIVER: AtomicU32 = AtomicU32::new(0);

// ── Internal: event handler for DRIVER_UNLOAD_ACK ──

fn handle_unload_ack(event: &Event) {
    if event.event_type != EVENT_DRIVER_UNLOAD_ACK {
        return;
    }
    let expected = UNLOAD_ACK_DRIVER.load(Ordering::SeqCst);
    // Ignore stale/unrelated ACKs when the event carries a driver id.
    if expected == 0 || event.data0 == 0 || event.data0 as u32 == expected {
        UNLOAD_ACK_FLAG.store(true, Ordering::SeqCst);
    }
}

// ── Resource tracking API ──

/// Track a resource as owned by a specific driver.
/// Called by hst_register_block_device / similar registration functions.
pub fn track_resource(driver_id: DriverId, resource_type: ResourceType, resource_id: u32) {
    RESOURCE_REGISTRY.lock().track(driver_id, resource_type, resource_id);
    ktrace!(LogSubsys::Hotreload, "Tracked resource type={:?} id={} for driver {}", resource_type, resource_id, driver_id);
}

/// Untrack a single resource.
pub fn untrack_resource(driver_id: DriverId, resource_type: ResourceType, resource_id: u32) {
    RESOURCE_REGISTRY.lock().untrack(driver_id, resource_type, resource_id);
}

/// Track an Ob namespace entry owned by a driver.
pub fn track_ob_entry(driver_id: DriverId, resource_id: u32) {
    track_resource(driver_id, ResourceType::ObNamespace, resource_id);
}

/// Untrack an Ob namespace entry.
pub fn untrack_ob_entry(driver_id: DriverId, resource_id: u32) {
    untrack_resource(driver_id, ResourceType::ObNamespace, resource_id);
}

/// Register a load result for future hot reload/unload use.
pub fn register_load_result(driver_id: DriverId, result: &NemV3LoadResult) {
    let _ = HOT_RELOAD_REGISTRY.lock().register(driver_id, result);
    ktrace!(LogSubsys::Hotreload, "Registered load result for driver {} ({})", driver_id,
        core::str::from_utf8(&result.name).unwrap_or("?"));
}

/// Register the unload ack handler with the event bus.
/// Called once at boot.
pub fn init_hot_reload() {
    let _ = crate::eventbus::EVENT_BUS.register_handler(
        EVENT_DRIVER_UNLOAD_ACK,
        handle_unload_ack,
        "hotreload_unload_ack",
    );
    kinfo!(LogSubsys::Hotreload, "Initialized — unload ACK handler registered");
}

// ── Unload driver ──

/// Unload a driver by name.
///
/// `force`: if true, skips waiting for the driver's ACK and force-cleanup resources.
///
/// Returns Ok(message) or Err(error_message).
pub fn unload_driver(name: &str, force: bool) -> Result<alloc::string::String, &'static str> {
    let drv = driver_runtime::get_driver_by_name(name).ok_or("Driver not found in runtime")?;
    let id = drv.id;

    // Check if we have hot reload info for this driver. Fall back to the
    // runtime isolation metadata if the bounded hot-reload table lost it.
    let isolated_fallback = driver_runtime::DRIVER_RUNTIME.lock()
        .get(id)
        .map(|d| (d.isolated_base, d.isolated_size))
        .filter(|(base, _)| *base != 0);
    let entry = HOT_RELOAD_REGISTRY.lock().get(id).map(|e| HotReloadEntry {
        driver_id: e.driver_id,
        entry_fini: e.entry_fini,
        name: e.name.clone(),
        category: e.category,
        isolated: e.isolated,
        isolated_base: e.isolated_base,
        isolated_size: e.isolated_size,
        loaded_at_tick: e.loaded_at_tick,
    }).or_else(|| isolated_fallback.map(|(base, size)| HotReloadEntry {
        driver_id: id,
        entry_fini: None,
        name: name.as_bytes().to_vec(),
        category: nem::DriverCategory::Demand,
        isolated: true,
        isolated_base: base,
        isolated_size: size,
        loaded_at_tick: 0,
    }));

    // Step 1: Transition to Unloading state
    {
        let mut rt = driver_runtime::DRIVER_RUNTIME.lock();
        if rt.try_transition(id, DriverState::Unloading).is_err() {
            return Err("Cannot transition to Unloading state");
        }
    }
    kinfo!(LogSubsys::Hotreload, "Driver {} ({}) transitioning to UNLOADING", name, id);

    // Step 2: Call driver_fini() if available
    if let Some(ref entry) = entry {
        if let Some(fini_fn) = entry.entry_fini {
            kinfo!(LogSubsys::Hotreload, "Calling driver_fini() for {}", name);
            unsafe {
                crate::drivers::nem::driver::set_current_driver(id);
                fini_fn();
                crate::drivers::nem::driver::clear_current_driver();
            }
        }
    }

    // Step 3: Send EVENT_DRIVER_UNLOAD. Drain stale queued events first so a
    // full queue never drops the unload notification silently.
    let _ = crate::eventbus::EVENT_BUS.dispatch_pending();
    UNLOAD_ACK_FLAG.store(false, Ordering::SeqCst);
    UNLOAD_ACK_DRIVER.store(id, Ordering::SeqCst);
    let mut pushed = crate::eventbus::EVENT_BUS
        .push_event(
            EVENT_DRIVER_UNLOAD,
            SOURCE_KERNEL,
            0,
            id as u64,
            name.len() as u64,
            0,
        )
        .is_ok();
    if !pushed {
        let _ = crate::eventbus::EVENT_BUS.dispatch_pending();
        pushed = crate::eventbus::EVENT_BUS
            .push_event(
                EVENT_DRIVER_UNLOAD,
                SOURCE_KERNEL,
                0,
                id as u64,
                name.len() as u64,
                0,
            )
            .is_ok();
    }
    kinfo!(LogSubsys::Hotreload, "Sent EVENT_DRIVER_UNLOAD to {} (pushed={})", name, pushed);

    // Step 4: Wait for ack (unless force)
    if !force {
        let start_tick = crate::hal::get_ticks();
        loop {
            let tick = crate::hal::get_ticks();
            if tick.wrapping_sub(start_tick) >= UNLOAD_DRAIN_TIMEOUT_TICKS {
                kerror!(LogSubsys::Hotreload, "Timeout waiting for DRIVER_UNLOAD_ACK from {} — forcing unload", name);
                break;
            }
            if UNLOAD_ACK_FLAG.load(Ordering::SeqCst) {
                kinfo!(LogSubsys::Hotreload, "Received DRIVER_UNLOAD_ACK from {}", name);
                break;
            }
            // Drain the Event Bus while we wait: on a single vCPU this syscall
            // context is the only consumer, so relying on another CPU's
            // syscall-return/idle drain would always hit the timeout (#990).
            let _dispatched = crate::eventbus::EVENT_BUS.dispatch_pending();
            if UNLOAD_ACK_FLAG.load(Ordering::SeqCst) {
                kinfo!(LogSubsys::Hotreload, "Received DRIVER_UNLOAD_ACK from {}", name);
                break;
            }
            if !pushed || !crate::hal::x64::interrupts_enabled() {
                // No notification was queued or interrupts are masked: waiting
                // for a timer or another CPU would spin forever (also true in
                // the kernel test harness).
                break;
            }
            // Yield to allow the driver/timer to run
            crate::hal::hlt_once();
        }
    }

    // Step 5: Clean up resources
    let resources = RESOURCE_REGISTRY.lock().untrack_all(id);
    for res in &resources {
        match res.resource_type {
            ResourceType::BlockDevice => {
                crate::drivers::block::unregister_nem_block_device(res.resource_id as usize);
                kinfo!(LogSubsys::Hotreload, "Unregistered block device idx={} for driver {}", res.resource_id, id);
            }
            ResourceType::NetworkDevice => {
                crate::net::nic::nic_unregister(res.resource_id);
                kinfo!(LogSubsys::Hotreload, "Unregistered network device id={} for driver {}", res.resource_id, id);
            }
            ResourceType::ObNamespace => {
                // Remove the Ob object by ID
                let _ = crate::object::namespace::ob_remove_by_id(res.resource_id as u64);
                kinfo!(LogSubsys::Hotreload, "Removed Ob namespace entry id={} for driver {}", res.resource_id, id);
            }
        }
    }

    // Step 5b: Even if the driver self-unregistered its NIC from inside a
    // callback (so the resource record is already gone), wait for every
    // in-flight NIC callback before freeing driver code.
    if !crate::net::nic::nic_wait_for_callbacks() {
        return Err("Driver has an active network callback on this CPU");
    }
    // Step 6: Detach event handlers before freeing code so no queued or
    // future event can jump into unmapped driver memory (#942), then free
    // isolated/heap memory.
    let removed_handlers = v3loader::unregister_v3_driver(id);
    if removed_handlers > 0 {
        kinfo!(LogSubsys::Hotreload, "Removed {} v3 event handler(s) for driver {}", removed_handlers, id);
    }
    let mut free_failed = false;
    if let Some(ref entry) = entry {
        if entry.isolated {
            if crate::drivers::isolation::free_driver_slot_at(entry.isolated_base) {
                kinfo!(LogSubsys::Hotreload, "Freed isolated memory for driver {}", id);
            } else {
                kerror!(LogSubsys::Hotreload,
                    "Failed to free isolated memory for driver {} (slot quarantined)", id);
                free_failed = true;
            }
        } else {
            // Heap-backed driver: release the image too.
            let dummy = v3loader::NemV3LoadResult {
                base: entry.isolated_base as *mut u8,
                total_size: entry.isolated_size as usize,
                text_base: core::ptr::null_mut(),
                rodata_base: core::ptr::null_mut(),
                data_base: core::ptr::null_mut(),
                text_size: 0, rodata_size: 0, data_size: 0, bss_size: 0,
                entry_init: None, entry_event: None, entry_activate: None, entry_fini: None,
                name: alloc::vec::Vec::new(),
                category: nem::DriverCategory::Demand,
                isolated: false,
                driver_id: id,
            };
            unsafe { v3loader::unload_nem_v3(&dummy); }
        }
    }

    // Step 7: Remove from runtime registry
    let removed = {
        let mut rt = driver_runtime::DRIVER_RUNTIME.lock();
        rt.remove(id)
    };
    if removed.is_none() {
        return Err("Failed to remove driver from runtime");
    }

    // Step 8: Remove from hot reload registry
    HOT_RELOAD_REGISTRY.lock().unregister(id);

    if free_failed {
        return Err("Failed to release isolated driver memory; slot quarantined");
    }
    let msg = alloc::format!("Driver '{}' (id={}) unloaded successfully{}", name, id,
        if force { " (forced)" } else { "" });
    kinfo!(LogSubsys::Hotreload, "{}", msg);
    Ok(msg)
}

/// Unload a driver by its runtime id (used by ObDestroy(Driver) where the Ob
/// handle only carries the native driver id) (#951).
pub fn unload_driver_by_id(id: driver_runtime::DriverId, force: bool) -> Result<alloc::string::String, &'static str> {
    let name = driver_runtime::get_driver(id)
        .ok_or("Driver not found in runtime")?
        .name_str()
        .to_string();
    unload_driver(&name, force)
}


// ── Reload driver ──

/// Reload a driver from a NeoFS path.
///
/// Steps:
///   1. Read new binary from NeoFS
///   2. Parse NEM v3 and validate ABI compatibility
///   3. Find existing driver by name, unload gracefully
///   4. Load new driver through v3loader
///   5. Register, initialize, bind event handlers, activate
///
/// Returns Ok(message) or Err(error_message).
pub fn reload_driver(path: &str) -> Result<alloc::string::String, &'static str> {
    // Roll back a failed reload after the new image was loaded/registered.
    let cleanup_failed_reload = |driver_id: driver_runtime::DriverId,
                                 result: &NemV3LoadResult,
                                 call_fini: bool| {
        if call_fini {
            if let Some(fini) = result.entry_fini {
                unsafe {
                    crate::drivers::nem::driver::set_current_driver(driver_id);
                    fini();
                    crate::drivers::nem::driver::clear_current_driver();
                }
            }
        }
        let resources = RESOURCE_REGISTRY.lock().untrack_all(driver_id);
        for res in &resources {
            match res.resource_type {
                ResourceType::BlockDevice => {
                    crate::drivers::block::unregister_nem_block_device(res.resource_id as usize);
                }
                ResourceType::NetworkDevice => {
                    crate::net::nic::nic_unregister(res.resource_id);
                }
                ResourceType::ObNamespace => {
                    let _ = crate::object::namespace::ob_remove_by_id(res.resource_id as u64);
                }
            }
        }
        if !crate::net::nic::nic_wait_for_callbacks() {
            kerror!(LogSubsys::Hotreload, "Leaving driver {} mapped: active NIC callback on this CPU", driver_id);
            return;
        }
        let _ = v3loader::unregister_v3_driver(driver_id);
        let _ = driver_runtime::DRIVER_RUNTIME.lock().remove(driver_id);
        HOT_RELOAD_REGISTRY.lock().unregister(driver_id);
        unsafe { v3loader::unload_nem_v3(result); }
    };

    // Step 1: Read and parse the new binary
    let data = read_whole_file(path).map_err(|_| "Cannot read driver file")?;
    let parsed = nem::parse_nem_v3(&data).ok_or("Invalid NEM v3 format")?;

    let driver_name = parsed.name.to_ascii_uppercase();
    let name_upper = driver_name.clone();

    // Step 2: Check ABI compatibility
    let abi_result = crate::drivers::abi::negotiate_default(
        parsed.header.abi_min,
        parsed.header.abi_target,
        parsed.header.abi_max,
    );
    if !abi_result.is_compatible() {
        return Err("New driver binary is not ABI-compatible with current kernel");
    }

    // Step 3: Find existing driver and unload it
    let existing_id = {
        let rt = driver_runtime::DRIVER_RUNTIME.lock();
        rt.get_by_name(&name_upper).map(|d| d.id)
    };

    if let Some(old_id) = existing_id {
        let old_name = {
            let rt = driver_runtime::DRIVER_RUNTIME.lock();
            rt.get(old_id).map(|d| alloc::string::String::from(d.name_str()))
        };
        kinfo!(LogSubsys::Hotreload, "Found existing driver '{}' (id={}), unloading...", old_name.as_deref().unwrap_or("?"), old_id);
        // Unload with force=true to ensure clean removal
        unload_driver(&name_upper, true)?;
    }

    // Step 4: Load the new driver via v3loader
    kinfo!(LogSubsys::Hotreload, "Loading new driver '{}' from {}", name_upper, path);
    let load_result = v3loader::load_nem_v3(&data)?;

    // Step 5: Register with runtime
    let name_str = core::str::from_utf8(&load_result.name)
        .map(|s| s.split('\0').next().unwrap_or("?"))
        .unwrap_or("?");
    let name_upper_str = name_str.to_ascii_uppercase();

    let rt_id = match driver_runtime::register_driver_ext(
        &name_upper_str,
        nem::NemDriverType::Lifecycle,
        nem::NEM_API_VERSION,
        0,
        parsed.header.abi_min,
        parsed.header.abi_target,
        parsed.header.abi_max,
        load_result.category,
    ) {
        Ok(id) => id,
        Err(_) => {
            unsafe { v3loader::unload_nem_v3(&load_result); }
            return Err("Failed to register reloaded driver in runtime");
        }
    };

    // Step 6: Bind isolation and hot reload tracking
    v3loader::bind_isolated_driver(rt_id, &load_result);
    register_load_result(rt_id, &load_result);

    // Step 7: Initialize the driver
    unsafe { crate::drivers::nem::driver::set_current_driver(rt_id); }

    let init_ok = match load_result.entry_init {
        Some(init_fn) => unsafe { init_fn() == 0 },
        None => true,
    };

    if !init_ok {
        driver_runtime::DRIVER_RUNTIME.lock()
            .set_error(rt_id, driver_runtime::ERR_INIT_FAILED, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        cleanup_failed_reload(rt_id, &load_result, false);
        return Err("Driver init() failed on reload");
    }

    let _ = driver_runtime::DRIVER_RUNTIME.lock()
        .try_transition(rt_id, DriverState::Initialized);

    // Step 8: Register with event bus
    let _ = driver_runtime::DRIVER_RUNTIME.lock()
        .try_transition(rt_id, DriverState::Registered);

    // Step 9: Bind event handlers (simple pass-through — drivers using
    // hst_push_event or register_event handle this themselves)
    let _ = driver_runtime::DRIVER_RUNTIME.lock()
        .try_transition(rt_id, DriverState::Bound);

    // Step 10: Activate
    let activate_ok = match load_result.entry_activate {
        Some(activate_fn) => unsafe { activate_fn() == 0 },
        None => true,
    };

    if !activate_ok {
        driver_runtime::DRIVER_RUNTIME.lock()
            .set_error(rt_id, driver_runtime::ERR_INIT_FAILED, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        cleanup_failed_reload(rt_id, &load_result, true);
        return Err("Driver activate() failed on reload");
    }

    if driver_runtime::DRIVER_RUNTIME.lock()
        .certify_and_activate(rt_id).is_ok()
    {
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        let msg = alloc::format!("Driver '{}' reloaded successfully (new id={})", name_upper_str, rt_id);
        kinfo!(LogSubsys::Hotreload, "{}", msg);
        Ok(msg)
    } else {
        driver_runtime::DRIVER_RUNTIME.lock()
            .set_error(rt_id, driver_runtime::ERR_CERTIFICATION_FAILED, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        cleanup_failed_reload(rt_id, &load_result, true);
        Err("Driver certification failed on reload")
    }
}

// ── Helper: read a whole file from NeoFS ──

fn read_whole_file(path: &str) -> Result<alloc::vec::Vec<u8>, ()> {
    crate::globals::with_vfs(|vfs| {
        let (drive_idx, node) = vfs.resolve_path(path).map_err(|_| ())?;
        if node.mode & 0x80 == 0 {
            return Err(());
        }
        let size = node.size as usize;
        if size == 0 || size > 65536 {
            return Err(());
        }
    let mut buf = alloc::vec![0u8; size];
        let read = vfs.read(drive_idx, node.inode, 0, &mut buf).map_err(|_| ())?;
        buf.truncate(read);
        Ok(buf)
    })
}

#[path = "hotreload_tests.rs"]
mod tests;
pub use tests::register_hotreload_tests;
