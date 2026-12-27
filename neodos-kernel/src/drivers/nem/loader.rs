// src/drivers/nem/loader.rs
// VFS mode bit (kept local to avoid drivers -> fs).
const MODE_FILE: u16 = 0x80;
// NEM v3 Loader — loads standalone NEM v3 drivers from NeoFS
//
// This loader reads .nem files from the filesystem and loads them into kernel memory
// using the v3 loader backend. All drivers must be NEM v3 format.

pub mod driver;
pub mod event;
pub mod hst;
pub mod net_bridge;
pub mod runtime;
pub mod v3loader;

use alloc::vec::Vec;
use crate::nem::NemDriverType;
use crate::drivers::driver_runtime::{self, DriverId, DriverState};
use crate::log::LogSubsys;


/// Load a .nem v3 driver from a NeoFS path.
/// 
/// 1. Reads the binary from the filesystem
/// 2. Parses and validates NEM v3 format
/// 3. Allocates memory and applies relocations
/// 4. Returns driver ID on success
pub fn load_nem(path: &str) -> Result<DriverId, &'static str> {
    // Read .nem file from NeoFS
    let data = read_file(path).map_err(|_| "Failed to read .nem file")?;

    // Load using v3 backend
    let mut result = v3loader::load_nem_v3(&data)?;

    // Register in driver runtime with the image's real category/ABI.
    let driver_name = core::str::from_utf8(&result.name)
        .map(|s| s.split('\0').next().unwrap_or("UNKNOWN"))
        .unwrap_or("UNKNOWN");

    let id = match driver_runtime::register_driver_ext(
        driver_name,
        NemDriverType::Null,
        1, // NEM_API_VERSION
        0, // compat_flags
        0,
        1,
        1,
        result.category,
    ) {
        Ok(id) => id,
        Err(e) => {
            unsafe { v3loader::unload_nem_v3(&result); }
            return Err(e);
        }
    };
    result.driver_id = id;

    // Bind the isolation slot (allocated under the placeholder id) to the real
    // driver id and publish the region in the runtime (#951).
    v3loader::bind_isolated_driver(id, &result);
    crate::drivers::hotreload::register_load_result(id, &result);

    let cleanup = |id: DriverId, result: &v3loader::NemV3LoadResult, call_fini: bool| {
        if call_fini {
            if let Some(fini) = result.entry_fini {
                unsafe {
                    crate::drivers::nem::driver::set_current_driver(id);
                    fini();
                    crate::drivers::nem::driver::clear_current_driver();
                }
            }
        }
        let _ = driver_runtime::DRIVER_RUNTIME.lock().remove(id);
        crate::drivers::hotreload::HOT_RELOAD_REGISTRY.lock().unregister(id);
        unsafe { v3loader::unload_nem_v3(result); }
    };

    unsafe { crate::drivers::nem::driver::set_current_driver(id); }
    let init_ok = match result.entry_init {
        Some(init_fn) => unsafe { init_fn() == 0 },
        None => true,
    };
    if !init_ok {
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        cleanup(id, &result, false);
        return Err("driver_init failed");
    }
    {
        let mut rt = driver_runtime::DRIVER_RUNTIME.lock();
        let _ = rt.try_transition(id, DriverState::Initialized);
        let _ = rt.try_transition(id, DriverState::Registered);
        let _ = rt.try_transition(id, DriverState::Bound);
    }
    let activate_ok = match result.entry_activate {
        Some(activate_fn) => unsafe { activate_fn() == 0 },
        None => true,
    };
    if !activate_ok {
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        cleanup(id, &result, true);
        return Err("driver_activate failed");
    }
    if driver_runtime::DRIVER_RUNTIME.lock().certify_and_activate(id).is_err() {
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        cleanup(id, &result, true);
        return Err("driver certification failed");
    }
    unsafe { crate::drivers::nem::driver::clear_current_driver(); }

    kinfo!(LogSubsys::Nem, "v3 driver loaded: {} (path={}, id={})", driver_name, path, id);
    Ok(id)
}

/// Read a .nem file from NeoFS into a Vec<u8>.
pub fn read_file(path: &str) -> Result<Vec<u8>, ()> {
    crate::globals::with_vfs(|vfs| {
        let (drive_idx, node) = vfs.resolve_path(path).map_err(|_| ())?;
        if node.mode & MODE_FILE == 0 {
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
