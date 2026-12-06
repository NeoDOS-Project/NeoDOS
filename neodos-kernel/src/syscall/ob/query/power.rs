//! Ob query — power manager state and active plan (`ObInfoClass::PowerState`,
//! `ObInfoClass::PowerPlanInfo`, #510/#62).

use crate::object::types::{ObInfoClass, ObPowerPlanInfo};
use crate::syscall::{copy_to_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::PowerState as u32
        || info_class == ObInfoClass::PowerPlanInfo as u32
}

fn power_manager_object(entry: crate::handle::HandleEntry) -> Result<(), u64> {
    if entry.object_id == 0 {
        return Err(err_to_u64(SyscallError::Inval));
    }
    let obj = match crate::object::ob_lookup(entry.object_id) {
        Some(o) => o,
        None => return Err(err_to_u64(SyscallError::BadF)),
    };
    if obj.obj_type != crate::object::ObType::PowerManager {
        return Err(err_to_u64(SyscallError::Inval));
    }
    Ok(())
}

/// Dispatch the `power` info classes.
///
/// `PowerState` writes the current `PowerSystemState` discriminant as a
/// little-endian `u32` (0 = Active .. 5 = Off). `PowerPlanInfo` writes an
/// [`ObPowerPlanInfo`] snapshot of the active plan and returns its size.
pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    match info_class {
        _ if info_class == ObInfoClass::PowerState as u32 => {
            if let Err(e) = power_manager_object(entry) {
                return e;
            }
            let sz = core::mem::size_of::<u32>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }
            let state = crate::power::POWER_MANAGER.lock().state() as u32;
            if copy_to_user(buf_ptr, &state.to_le_bytes()).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::PowerPlanInfo as u32 => {
            if let Err(e) = power_manager_object(entry) {
                return e;
            }
            let sz = core::mem::size_of::<ObPowerPlanInfo>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }

            let mut info = ObPowerPlanInfo {
                active_index: 0,
                plan_count: 0,
                display_timeout_minutes: 0,
                sleep_timeout_minutes: 0,
                hibernate_enabled: 0,
                cpu_policy: 0,
                lid_action: 0,
                power_button_action: 0,
                name: [0u8; 32],
            };
            {
                let pm = crate::power::POWER_MANAGER.lock();
                info.active_index = pm.active_plan() as u32;
                info.plan_count = pm.plan_count() as u32;
                if let Some(p) = pm.policies() {
                    info.display_timeout_minutes = p.display_timeout_minutes;
                    info.sleep_timeout_minutes = p.sleep_timeout_minutes;
                    info.hibernate_enabled = p.hibernate_enabled as u32;
                    info.cpu_policy = p.cpu_policy as u32;
                    info.lid_action = p.lid_action as u32;
                    info.power_button_action = p.power_button_action as u32;
                }
                let name = pm.active_plan_name().as_bytes();
                let n = name.len().min(info.name.len() - 1);
                info.name[..n].copy_from_slice(&name[..n]);
            }

            let bytes = unsafe {
                core::slice::from_raw_parts(
                    &info as *const ObPowerPlanInfo as *const u8,
                    sz,
                )
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
