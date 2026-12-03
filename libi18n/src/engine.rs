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

/// Resolve `i18n.nxl` and load it, returning the export table address.
///
/// `libi18n` has no syscall dependency of its own: `libneodos::i18n::i18n_init`
/// registers a loader so the client stays testable on the host and does not
/// create a dependency cycle with its compatibility facade.
pub type Loader = fn(name: &str, path_buf: &mut [u8]) -> Option<u64>;

static LOADER: AtomicUsize = AtomicUsize::new(0);

/// Register the NXL loader (called once by `libneodos::i18n::i18n_init`).
pub fn set_loader(loader: Loader) {
    LOADER.store(loader as usize, Ordering::Release);
    // A previous attempt may have run before registration; retry lazily.
    TABLE.store(0, Ordering::Relaxed);
    STATE.store(UNLOADED, Ordering::Release);
}

fn locate() -> Option<&'static I18nAbiTable> {
    let raw = LOADER.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    let loader: Loader = unsafe { core::mem::transmute(raw) };
    let mut path = [0u8; 260];
    let base = loader("i18n", &mut path)?;
    Some(unsafe { &*(base as *const I18nAbiTable) })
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
