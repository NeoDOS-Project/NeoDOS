//! Ob query — system date/time and timezone.

use crate::object::types::ObInfoClass;
use crate::syscall::{err_to_u64, SyscallError, copy_to_user};
use crate::syscall::ob::types::{SysDateTime, SysTimeZone, SysTimeZoneInfo};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::DateTime as u32
        || info_class == ObInfoClass::TimeZone as u32
        || info_class == ObInfoClass::TimeZoneInfo as u32
        || info_class == ObInfoClass::LocalDateTime as u32
        || info_class == ObInfoClass::Uptime as u32
        || info_class == ObInfoClass::HighResTime as u32
}

/// Dispatch the `time` info classes.
pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    match info_class {
        // ── Uptime (44): monotonic uptime in ms + tick rate (#467) ──
        _ if info_class == ObInfoClass::Uptime as u32 => {
            #[repr(C)]
            struct SysUptime {
                uptime_ms: u64,
                tick_hz: u32,
                _pad: u32,
            }
            let sz = core::mem::size_of::<SysUptime>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }
            let (uptime_ms, tick_hz) = crate::hal::uptime_ms();
            let info = SysUptime {
                uptime_ms,
                tick_hz,
                _pad: 0,
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&info as *const SysUptime as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        // ── HighResTime (47): calibrated TSC + kHz (#467) ──
        _ if info_class == ObInfoClass::HighResTime as u32 => {
            #[repr(C)]
            struct SysHighRes {
                tsc: u64,
                tsc_khz: u32,
                _pad: u32,
            }
            let sz = core::mem::size_of::<SysHighRes>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }
            let (tsc, tsc_khz) = crate::net::tcp::tcp_high_res_time();
            let info = SysHighRes {
                tsc,
                tsc_khz,
                _pad: 0,
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&info as *const SysHighRes as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::DateTime as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 5 {
                return err_to_u64(SyscallError::Inval);
            }
            let sz = core::mem::size_of::<SysDateTime>() as usize;
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let dt = crate::drivers::rtc_bridge::request_datetime();
            let sysdt = match dt {
                Some(d) => SysDateTime {
                    second: d.second,
                    minute: d.minute,
                    hour: d.hour,
                    day: d.day,
                    month: d.month,
                    year: d.year,
                    valid: 1,
                },
                None => SysDateTime {
                    second: 0, minute: 0, hour: 0,
                    day: 0, month: 0, year: 0, valid: 0,
                },
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&sysdt as *const SysDateTime as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::TimeZone as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 5 {
                return err_to_u64(SyscallError::Inval);
            }
            let sz = core::mem::size_of::<SysTimeZone>() as usize;
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let tz = crate::cm::timezone::load();
            let sys = SysTimeZone {
                utc_offset_minutes: tz.utc_offset_minutes,
                dst_offset_minutes: tz.dst_offset_minutes,
                dst_enabled: if tz.dst_enabled { 1 } else { 0 },
                dst_start_month: tz.dst_start_month,
                dst_start_day: tz.dst_start_day,
                dst_end_month: tz.dst_end_month,
                dst_end_day: tz.dst_end_day,
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&sys as *const SysTimeZone as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::TimeZoneInfo as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 5 {
                return err_to_u64(SyscallError::Inval);
            }
            let sz = core::mem::size_of::<SysTimeZoneInfo>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let tz = crate::cm::timezone::load();
            let info = match crate::drivers::rtc_bridge::request_datetime() {
                Some(d) => SysTimeZoneInfo {
                    utc_offset_minutes: tz.utc_offset_minutes,
                    dst_offset_minutes: tz.dst_offset_minutes,
                    effective_offset_minutes: tz.offset_for_datetime(&d),
                    dst_active: if tz.dst_active_at(&d) { 1 } else { 0 },
                    valid: 1,
                    dst_start_month: tz.dst_start_month,
                    dst_start_day: tz.dst_start_day,
                    dst_start_hour: tz.dst_start_hour,
                    dst_end_month: tz.dst_end_month,
                    dst_end_day: tz.dst_end_day,
                    dst_end_hour: tz.dst_end_hour,
                    key_name: tz.key_name,
                },
                None => SysTimeZoneInfo {
                    utc_offset_minutes: 0,
                    dst_offset_minutes: 0,
                    effective_offset_minutes: 0,
                    dst_active: 0,
                    valid: 0,
                    dst_start_month: 0,
                    dst_start_day: 0,
                    dst_start_hour: 0,
                    dst_end_month: 0,
                    dst_end_day: 0,
                    dst_end_hour: 0,
                    key_name: [0u8; 64],
                },
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&info as *const SysTimeZoneInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::LocalDateTime as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 5 {
                return err_to_u64(SyscallError::Inval);
            }
            let sz = core::mem::size_of::<SysDateTime>() as usize;
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let tz = crate::cm::timezone::load();
            let sysdt = match crate::drivers::rtc_bridge::request_datetime() {
                Some(d) => {
                    let l = tz.to_local(&d);
                    SysDateTime {
                        second: l.second, minute: l.minute, hour: l.hour,
                        day: l.day, month: l.month, year: l.year, valid: 1,
                    }
                }
                None => SysDateTime {
                    second: 0, minute: 0, hour: 0,
                    day: 0, month: 0, year: 0, valid: 0,
                },
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&sysdt as *const SysDateTime as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}
