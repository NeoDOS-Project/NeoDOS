use core::sync::atomic::{AtomicU8, AtomicBool, Ordering};
use crate::eventbus::{EVENT_RTC_READ, EVENT_RTC_DATA, EVENT_RTC_WRITE, SOURCE_KERNEL};

static RTC_SECOND: AtomicU8 = AtomicU8::new(0);
static RTC_MINUTE: AtomicU8 = AtomicU8::new(0);
static RTC_HOUR: AtomicU8 = AtomicU8::new(0);
static RTC_DAY: AtomicU8 = AtomicU8::new(0);
static RTC_MONTH: AtomicU8 = AtomicU8::new(0);
static RTC_YEAR: AtomicU8 = AtomicU8::new(0);
static RTC_VALID: AtomicBool = AtomicBool::new(false);

pub use crate::hal::DateTime;

fn rtc_data_handler(event: &crate::eventbus::Event) {
    let packed = event.data0;
    RTC_SECOND.store(packed as u8, Ordering::Relaxed);
    RTC_MINUTE.store((packed >> 8) as u8, Ordering::Relaxed);
    RTC_HOUR.store((packed >> 16) as u8, Ordering::Relaxed);
    RTC_DAY.store((packed >> 24) as u8, Ordering::Relaxed);
    RTC_MONTH.store((packed >> 32) as u8, Ordering::Relaxed);
    RTC_YEAR.store((packed >> 40) as u8, Ordering::Relaxed);
    RTC_VALID.store(true, Ordering::Release);
}

pub fn init() {
    let _ = crate::eventbus::EVENT_BUS.register_handler(
        EVENT_RTC_DATA,
        rtc_data_handler,
        "rtc_bridge",
    );
}

/// Push an RTC request, draining queued events (e.g. timer-tick events) if the
/// normal event queue is momentarily full so the request is never silently
/// lost. Returns false only if the queue cannot be drained after retries.
fn push_rtc_event(event_type: u32, data0: u64) -> bool {
    for _ in 0..8 {
        if crate::eventbus::EVENT_BUS
            .push_event(event_type, SOURCE_KERNEL, 0, data0, 0, 0)
            .is_ok()
        {
            return true;
        }
        let _ = crate::eventbus::EVENT_BUS.dispatch_pending();
    }
    false
}

pub fn request_datetime() -> Option<DateTime> {
    RTC_VALID.store(false, Ordering::Relaxed);
    if !push_rtc_event(EVENT_RTC_READ, 0) {
        return None;
    }
    crate::eventbus::EVENT_BUS.dispatch_pending();
    crate::eventbus::EVENT_BUS.dispatch_pending();
    if RTC_VALID.load(Ordering::Acquire) {
        Some(DateTime {
            second: RTC_SECOND.load(Ordering::Relaxed),
            minute: RTC_MINUTE.load(Ordering::Relaxed),
            hour: RTC_HOUR.load(Ordering::Relaxed),
            day: RTC_DAY.load(Ordering::Relaxed),
            month: RTC_MONTH.load(Ordering::Relaxed),
            year: RTC_YEAR.load(Ordering::Relaxed),
        })
    } else {
        None
    }
}

/// Pack a [`DateTime`] into the event payload used by the RTC driver.
fn pack_datetime(dt: &DateTime) -> u64 {
    (dt.second as u64)
        | ((dt.minute as u64) << 8)
        | ((dt.hour as u64) << 16)
        | ((dt.day as u64) << 24)
        | ((dt.month as u64) << 32)
        | ((dt.year as u64) << 40)
}

/// Set the hardware clock through the RTC driver.
///
/// Returns `true` if the driver acknowledged the write by publishing a fresh
/// `EVENT_RTC_DATA` read-back. Callers must validate the field ranges first
/// (see `crate::syscall::ob::validate_datetime`).
pub fn set_datetime(dt: &DateTime) -> bool {
    let packed = pack_datetime(dt);
    RTC_VALID.store(false, Ordering::Relaxed);
    if !push_rtc_event(EVENT_RTC_WRITE, packed) {
        return false;
    }
    crate::eventbus::EVENT_BUS.dispatch_pending();
    crate::eventbus::EVENT_BUS.dispatch_pending();
    RTC_VALID.load(Ordering::Acquire)
}
