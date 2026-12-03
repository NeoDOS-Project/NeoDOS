//! Lazy loader for `i18n.nxl` and thin, safe wrappers over its table.
//!
//! State is deliberately minimal: the loaded table address and a tri-state
//! marker. Catalogs, tags and output buffers all belong to the caller.

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use libi18n_abi::*;

const UNLOADED: u8 = 0;
const LOADING: u8 = 1;
const LOADED: u8 = 2;
const FAILED: u8 = 3;

static STATE: AtomicU8 = AtomicU8::new(UNLOADED);
static TABLE: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "none")]
fn locate() -> Option<&'static I18nAbiTable> {
    use libneodos::nxl::library_path;
    let mut path_buf = [0u8; 260];
    let len = library_path("i18n", &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..len]).ok()?;
    let base = libneodos::loadlib(path).ok()?;
    // `loadlib` returns the export table address for PIE NXLs (#584).
    Some(unsafe { &*(base as *const I18nAbiTable) })
}

#[cfg(not(target_os = "none"))]
fn locate() -> Option<&'static I18nAbiTable> {
    // Host builds have no NXL loader; callers exercise the fallback path.
    None
}

/// Loaded export table, loading it on first use. `None` means the engine is
/// absent or ABI-incompatible and callers must use the legacy path.
pub fn table() -> Option<&'static I18nAbiTable> {
    match STATE.load(Ordering::Acquire) {
        LOADED => return Some(unsafe { &*(TABLE.load(Ordering::Relaxed) as *const I18nAbiTable) }),
        FAILED => return None,
        _ => {}
    }
    match STATE.compare_exchange(UNLOADED, LOADING, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            let loaded = locate().filter(|t| table_compatible(t.version, t.struct_size));
            match loaded {
                Some(t) => {
                    TABLE.store(t as *const I18nAbiTable as usize, Ordering::Relaxed);
                    STATE.store(LOADED, Ordering::Release);
                    Some(t)
                }
                None => {
                    STATE.store(FAILED, Ordering::Release);
                    None
                }
            }
        }
        // Another thread is loading: spin until it publishes a result.
        Err(state) => {
            while state == LOADING {
                core::hint::spin_loop();
                match STATE.load(Ordering::Acquire) {
                    LOADED => {
                        return Some(unsafe {
                            &*(TABLE.load(Ordering::Relaxed) as *const I18nAbiTable)
                        })
                    }
                    FAILED => return None,
                    _ => {}
                }
            }
            table()
        }
    }
}
