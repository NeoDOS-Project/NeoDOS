//! Ob set — system shutdown/reboot and power-plan configuration (#62).

use crate::object::types::{ObPowerPolicyUpdate, ObSetInfoClass};
use crate::syscall::{copy_from_user, err_to_u64, SyscallError};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObSetInfoClass::PowerShutdown as u32
        || info_class == ObSetInfoClass::PowerReboot as u32
        || info_class == ObSetInfoClass::PowerSetPlan as u32
        || info_class == ObSetInfoClass::PowerSetPolicy as u32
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
pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    match info_class {
        _ if info_class == ObSetInfoClass::PowerShutdown as u32 => {
            ktrace!(crate::log::LogSubsys::Power, "dispatch PowerShutdown: entering");
            if let Err(e) = power_manager_object(entry) {
                return e;
            }
            ktrace!(crate::log::LogSubsys::Power, "dispatch PowerShutdown: calling power_shutdown");
            crate::object::power::power_shutdown();
        }
        _ if info_class == ObSetInfoClass::PowerReboot as u32 => {
            if let Err(e) = power_manager_object(entry) {
                return e;
            }
            crate::object::power::power_reboot();
        }
        _ if info_class == ObSetInfoClass::PowerSetPlan as u32 => {
            if let Err(e) = power_manager_object(entry) {
                return e;
            }
            if buf_size < core::mem::size_of::<u32>() {
                return err_to_u64(SyscallError::Inval);
            }
            let mut raw = [0u8; 4];
            if copy_from_user(&mut raw, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let index = u32::from_le_bytes(raw) as usize;

            let mut pm = crate::power::POWER_MANAGER.lock();
            if pm.set_active_plan(index).is_err() {
                return err_to_u64(SyscallError::Inval);
            }
            // Re-read the persisted policy set for the new plan and make sure
            // the registry contains it.
            let _ = pm.load_plan_from_registry(index);
            let saved = pm.save_plan_to_registry(index).is_ok()
                && pm.save_active_plan_to_registry().is_ok();
            if !saved {
                return err_to_u64(SyscallError::Io);
            }
            ktrace!(
                crate::log::LogSubsys::Power,
                "PowerSetPlan: active={}",
                pm.active_plan()
            );
            0
        }
        _ if info_class == ObSetInfoClass::PowerSetPolicy as u32 => {
            if let Err(e) = power_manager_object(entry) {
                return e;
            }
            if buf_size < core::mem::size_of::<ObPowerPolicyUpdate>() {
                return err_to_u64(SyscallError::Inval);
            }
            let mut raw = [0u8; 8];
            if copy_from_user(&mut raw, buf_ptr).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            let update = ObPowerPolicyUpdate {
                policy_id: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                value: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
            };
            let mut pm = crate::power::POWER_MANAGER.lock();
            if pm.set_policy(update.policy_id, update.value).is_err() {
                return err_to_u64(SyscallError::Inval);
            }
            let active = pm.active_plan();
            let saved = pm.save_plan_to_registry(active).is_ok();
            let _ = pm.save_active_plan_to_registry();
            if !saved {
                return err_to_u64(SyscallError::Io);
            }
            0
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
