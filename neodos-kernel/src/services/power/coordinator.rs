use core::sync::atomic::{AtomicBool, Ordering};
use super::{PowerSystemState, POWER_MANAGER};
use crate::log::LogSubsys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Shutdown,
    Reboot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerError {
    Busy,
}

/// Serializes shutdown/reboot. A second concurrent request returns `Busy`
/// instead of running the teardown sequence twice.
static POWER_TRANSITION_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Attempt to claim the one-shot power transition slot and publish state.
pub fn try_begin_power_transition(action: PowerAction) -> Result<(), PowerError> {
    if POWER_TRANSITION_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(PowerError::Busy);
    }
    let state = match action {
        PowerAction::Shutdown => PowerSystemState::ShuttingDown,
        PowerAction::Reboot => PowerSystemState::Rebooting,
    };
    POWER_MANAGER.lock().set_state(state);
    Ok(())
}

/// Test-only reset of the transition guard.
pub fn reset_power_transition_for_test() {
    POWER_TRANSITION_ACTIVE.store(false, Ordering::Release);
    POWER_MANAGER.lock().set_state(PowerSystemState::Active);
}

fn stop_services_and_aps() {
    let services = crate::services::stop_all_services_for_shutdown();
    let aps = crate::arch::x64::ap_stop::stop_aps();
    kinfo!(LogSubsys::Power, "Power transition: stopped {} service(s), {} AP(s)", services, aps);
}

fn dispatch_shutdown_event() {
    let _ = crate::eventbus::EVENT_BUS.push_event(
        crate::eventbus::EVENT_SHUTDOWN,
        crate::eventbus::SOURCE_KERNEL,
        0, 0, 0, 0,
    );
    crate::eventbus::EVENT_BUS.dispatch_pending();
}

fn final_flush() {
    crate::cm::cm_flush_all_hives();
    crate::globals::flush_all_pages();
}

/// Run the ordered teardown steps: claim guard, stop services/APs, deliver the
/// shutdown event, then perform the final registry/page-cache flush last so no
/// subscriber can write after flush and before poweroff.
pub(crate) fn run_power_transition<FStop, FEvent, FFlush>(
    action: PowerAction,
    mut stop: FStop,
    mut event: FEvent,
    mut flush: FFlush,
) -> Result<(), PowerError>
where
    FStop: FnMut(),
    FEvent: FnMut(),
    FFlush: FnMut(),
{
    try_begin_power_transition(action)?;
    stop();
    event();
    flush();
    Ok(())
}

/// Attempt a full shutdown. Returns `Err(PowerError::Busy)` if another
/// shutdown/reboot is already in progress; on success it powers off and never
/// returns.
pub fn try_shutdown() -> Result<(), PowerError> {
    kinfo!(LogSubsys::Power, "Shutting down...");
    run_power_transition(
        PowerAction::Shutdown,
        stop_services_and_aps,
        dispatch_shutdown_event,
        final_flush,
    )?;
    ktrace!(LogSubsys::Power, "Shutting down: powering off via hal");
    crate::hal::poweroff()
}

/// Attempt a full reboot. Returns `Err(PowerError::Busy)` on concurrent calls.
pub fn try_reboot() -> Result<(), PowerError> {
    kinfo!(LogSubsys::Power, "Rebooting...");
    run_power_transition(
        PowerAction::Reboot,
        stop_services_and_aps,
        dispatch_shutdown_event,
        final_flush,
    )?;
    crate::hal::reboot()
}

pub fn shutdown() -> ! {
    match try_shutdown() {
        Ok(()) | Err(_) => crate::hal::halt(),
    }
}

pub fn reboot() -> ! {
    match try_reboot() {
        Ok(()) | Err(_) => crate::hal::halt(),
    }
}

/// Emergency reset used from IRQ/terminal context (watchdog expiry). Skips the
/// registry and page-cache flush, which take blocking locks that the interrupted
/// CPU may hold (INV-3, Rule 3.5.1) — the machine is already declared hung, so
/// resetting without flushing is preferable to deadlocking the timer IRQ.
pub fn emergency_reboot() -> ! {
    kerror!(LogSubsys::Power, "Emergency reboot (no registry/cache flush)");
    crate::hal::reboot();
}

// ── Tests ────────────────────────────────────────────────────────────────

pub fn register_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("pm_power_transition_second_call_busy", {
        reset_power_transition_for_test();
        test_true!(try_begin_power_transition(PowerAction::Shutdown).is_ok());
        test_eq!(try_begin_power_transition(PowerAction::Shutdown), Err(PowerError::Busy));
        test_eq!(try_begin_power_transition(PowerAction::Reboot), Err(PowerError::Busy));
        reset_power_transition_for_test();
        test_true!(try_begin_power_transition(PowerAction::Reboot).is_ok());
        reset_power_transition_for_test();
    });

    test_case!("pm_power_transition_stop_then_event_then_flush", {
        reset_power_transition_for_test();
        let step = core::cell::RefCell::new(alloc::vec::Vec::new());
        let result = run_power_transition(
            PowerAction::Shutdown,
            || step.borrow_mut().push("stop"),
            || step.borrow_mut().push("event"),
            || step.borrow_mut().push("flush"),
        );
        test_true!(result.is_ok());
        let order = step.borrow();
        test_eq!(order.as_slice(), &["stop", "event", "flush"]);
        reset_power_transition_for_test();
    });

    test_case!("pm_power_transition_busy_skips_steps", {
        reset_power_transition_for_test();
        test_true!(try_begin_power_transition(PowerAction::Shutdown).is_ok());
        let calls = core::cell::Cell::new(0u32);
        let result = run_power_transition(
            PowerAction::Reboot,
            || calls.set(calls.get() + 1),
            || calls.set(calls.get() + 1),
            || calls.set(calls.get() + 1),
        );
        test_eq!(result, Err(PowerError::Busy));
        test_eq!(calls.get(), 0);
        reset_power_transition_for_test();
    });
}
