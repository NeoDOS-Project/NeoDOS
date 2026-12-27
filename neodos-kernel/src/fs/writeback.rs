//! Ordered page-cache write-back worker (#78).
//!
//! The cache flushes in dirty-LRU order; this worker runs periodically in Ring 0
//! (after the boot test suite, like `netpump`) and drains a bounded batch so a
//! steady stream of dirty pages cannot accumulate. Syscall-return and the timer
//! path keep the same bounded behaviour.

use core::sync::atomic::Ordering;
use crate::log::LogSubsys;

const SOFTWARE_HIVE: &str = "\\Registry\\Machine\\Software";
const WRITEBACK_KEY: &str = "NeoDOS\\Storage\\WriteBack";
const DIRTY_RATIO_VALUE: &str = "DirtyRatio";
const INTERVAL_VALUE: &str = "IntervalTicks";

/// Apply the write-back policy. `ratio` is a percentage of the cache that may
/// stay dirty before writes are throttled; `interval_ticks` is the periodic
/// flush interval.
pub fn apply_config(ratio: u32, interval_ticks: u64) {
    let ratio = ratio.clamp(1, 100);
    let interval_ticks = interval_ticks.max(1);
    crate::globals::WRITEBACK_DIRTY_RATIO.store(ratio, Ordering::Relaxed);
    crate::globals::WRITEBACK_INTERVAL_TICKS.store(interval_ticks, Ordering::Relaxed);
    crate::globals::with_page_cache(|pc| {
        let limit = (pc.capacity() * ratio as usize / 100).max(8);
        pc.set_dirty_limit(limit);
    });
}

/// Load `DirtyRatio` and `IntervalTicks` from
/// `\Registry\Machine\Software\NeoDOS\Storage\WriteBack`; missing values keep
/// the built-in defaults. Returns false when the Registry is not available.
pub fn load_config() -> bool {
    let Some(root) = crate::cm::cm_hive_root_native_id(SOFTWARE_HIVE) else {
        return false;
    };
    let Ok(key) = crate::cm::cm_open_key(root, WRITEBACK_KEY) else {
        return false;
    };
    let read_dword = |name: &str| -> Option<u32> {
        let value = crate::cm::cm_query_value(key, name).ok()?;
        if value.value_type == crate::cm::hive::REG_DWORD {
            value.as_dword()
        } else {
            None
        }
    };
    let ratio = read_dword(DIRTY_RATIO_VALUE).unwrap_or(75);
    let interval = read_dword(INTERVAL_VALUE).map(|v| v as u64)
        .unwrap_or(crate::globals::FLUSH_INTERVAL_TICKS);
    apply_config(ratio, interval);
    true
}

pub extern "C" fn writeback_entry_wrapper() {
    writeback_entry();
}

pub static WRITEBACK_PTR: unsafe extern "C" fn() = writeback_entry_wrapper;

/// Ring-0 worker: flush a bounded oldest-first batch every interval.
pub fn writeback_entry() -> ! {
    kinfo!(LogSubsys::Fs, "[WB] ordered write-back worker running");
    loop {
        let now = crate::hal::get_ticks();
        let interval = crate::globals::WRITEBACK_INTERVAL_TICKS.load(Ordering::Relaxed);
        let last = crate::globals::LAST_FLUSH_TICK.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= interval {
            let flushed = crate::globals::flush_some_pages(16);
            crate::globals::LAST_FLUSH_TICK.store(now, Ordering::Relaxed);
            if flushed > 0 {
                kdebug!(LogSubsys::Fs, "[WB] flushed {} page(s)", flushed);
            }
        }
        crate::scheduler::yield_current_thread();
        for _ in 0..64 {
            core::hint::spin_loop();
        }
    }
}

pub fn register_tests() {
    crate::test_case!("writeback_config_applies", {
        let (ratio, interval) = (50u32, 120u64);
        apply_config(ratio, interval);
        crate::test_eq!(crate::globals::WRITEBACK_DIRTY_RATIO.load(Ordering::Relaxed), ratio);
        crate::test_eq!(crate::globals::WRITEBACK_INTERVAL_TICKS.load(Ordering::Relaxed), interval);
        let limit = crate::globals::with_page_cache(|pc| pc.dirty_limit());
        let cap = crate::globals::with_page_cache(|pc| pc.capacity());
        crate::test_eq!(limit, (cap * ratio as usize / 100).max(8));

        // Bad values clamp instead of disabling write-back.
        apply_config(0, 0);
        crate::test_eq!(crate::globals::WRITEBACK_DIRTY_RATIO.load(Ordering::Relaxed), 1);
        crate::test_true!(crate::globals::WRITEBACK_INTERVAL_TICKS.load(Ordering::Relaxed) >= 1);
        apply_config(75, crate::globals::FLUSH_INTERVAL_TICKS);
    });

    crate::test_case!("writeback_registry_override", {
        fn key() -> Option<u64> {
            let mut key = crate::cm::cm_hive_root_native_id("\\Registry\\Machine\\Software")?;
            for part in ["NeoDOS", "Storage", "WriteBack"] {
                key = crate::cm::cm_open_key(key, part)
                    .or_else(|_| crate::cm::cm_create_key(key, part)).ok()?;
            }
            Some(key)
        }
        if let Some(key) = key() {
            let ok = crate::cm::cm_set_value(key, "DirtyRatio", crate::cm::hive::REG_DWORD,
                &60u32.to_le_bytes()).is_ok()
                && crate::cm::cm_set_value(key, "IntervalTicks", crate::cm::hive::REG_DWORD,
                &240u32.to_le_bytes()).is_ok();
            crate::test_true!(ok);
            crate::test_true!(load_config());
            crate::test_eq!(crate::globals::WRITEBACK_DIRTY_RATIO.load(Ordering::Relaxed), 60);
            crate::test_eq!(crate::globals::WRITEBACK_INTERVAL_TICKS.load(Ordering::Relaxed), 240);
            let _ = crate::cm::cm_delete_value(key, "DirtyRatio");
            let _ = crate::cm::cm_delete_value(key, "IntervalTicks");
            apply_config(75, crate::globals::FLUSH_INTERVAL_TICKS);
        }
    });
}
