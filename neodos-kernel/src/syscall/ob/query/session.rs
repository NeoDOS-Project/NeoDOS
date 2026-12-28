//! Ob query — basic/name/pipe/version/keyboard/service classes and the login
//! session metadata (#37).

use crate::object::types::ObInfoClass;
use crate::syscall::{err_to_u64, SyscallError, copy_to_user};
use crate::syscall::ob::types::{ObBasicInfo, ObPipeInfo, ObSessionInfo};

pub(super) fn handles(info_class: u32) -> bool {
    info_class == ObInfoClass::Basic as u32
        || info_class == ObInfoClass::Name as u32
        || info_class == ObInfoClass::Pipe as u32
        || info_class == ObInfoClass::Version as u32
        || info_class == ObInfoClass::KeyboardLayout as u32
        || info_class == ObInfoClass::KeyboardInfo as u32
        || info_class == ObInfoClass::KeyboardCaps as u32
        || info_class == ObInfoClass::KeyboardLayouts as u32
        || info_class == ObInfoClass::ServiceState as u32
        || info_class == ObInfoClass::ServiceConfig as u32
        || info_class == ObInfoClass::ServiceStatus as u32
        || info_class == ObInfoClass::SessionInfo as u32
        || info_class == ObInfoClass::BootSplash as u32
}

/// Dispatch the `session` info classes.
pub(super) fn dispatch(
    info_class: u32,
    _fd: u8,
    entry: crate::handle::HandleEntry,
    buf_ptr: u64,
    buf_size: usize,
) -> u64 {
    match info_class {
        _ if info_class == ObInfoClass::SessionInfo as u32 => {
            let (session_id, session_generation) =
                match crate::security::session::lifetime_for_ob(entry.object_id) {
                    Some(v) => v,
                    None => return err_to_u64(SyscallError::Inval),
                };
            let (state, vt_num, is_admin, login_tick, username, user_sid) = {
                let mgr = crate::security::SESSIONS.lock();
                let s = match mgr.get(session_id) {
                    Some(s) if s.generation == session_generation => s,
                    _ => return err_to_u64(SyscallError::NoEnt),
                };
                (
                    s.state,
                    s.vt_num,
                    s.token.as_ref().is_some_and(|t| {
                        t.is_effective_admin() && t.session_generation == s.generation
                    }),
                    s.login_tick,
                    s.username.clone(),
                    s.user_sid,
                )
            };
            let process_count = crate::hal::without_interrupts(|| {
                let sched = crate::scheduler::current_scheduler();
                let lock = sched.lock();
                lock.eprocesses
                    .iter()
                    .filter(|e| {
                        e.as_ref().is_some_and(|ep| {
                            ep.token.session_id == session_id
                                && ep.token.session_generation == session_generation
                        })
                    })
                    .count() as u32
            });
            let mut info = ObSessionInfo {
                session_id,
                process_count,
                login_tick,
                state: state as u8,
                vt_num,
                is_admin: is_admin as u8,
                user_sid_len: 0,
                user_sid: [0u8; 40],
                username: [0u8; 32],
            };
            if let Some(sid) = user_sid {
                info.user_sid_len = sid.write_binary(&mut info.user_sid) as u8;
            }
            let name = username.as_bytes();
            let len = name.len().min(31);
            info.username[..len].copy_from_slice(&name[..len]);
            let sz = core::mem::size_of::<ObSessionInfo>();
            if buf_size < sz {
                return err_to_u64(SyscallError::Inval);
            }
            let bytes = unsafe {
                core::slice::from_raw_parts(&info as *const ObSessionInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::Basic as u32 => {
            if entry.object_id == 0 {
                let basic = ObBasicInfo {
                    obj_type: entry.obj_type().map(|t| t as u32).unwrap_or(0),
                    refcount: 1,
                    name: {
                        let mut n = [0u8; 32];
                        let src: &[u8] = if entry.is_stdin() {
                            b"STDIN"
                        } else if entry.is_stdout() {
                            b"STDOUT"
                        } else if entry.is_stderr() {
                            b"STDERR"
                        } else {
                            b"HANDLE"
                        };
                        let len = src.len().min(31);
                        n[..len].copy_from_slice(&src[..len]);
                        n
                    },
                };
                let sz = core::mem::size_of::<ObBasicInfo>();
                if buf_size < sz { return err_to_u64(SyscallError::Inval); }
                let bytes = unsafe {
                    core::slice::from_raw_parts(&basic as *const ObBasicInfo as *const u8, sz)
                };
                if copy_to_user(buf_ptr, bytes).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                return sz as u64;
            }
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                let mut name = [0u8; 32];
                let src = obj.name;
                let len = src.iter().position(|&b| b == 0).unwrap_or(32).min(31);
                name[..len].copy_from_slice(&src[..len]);
                let basic = ObBasicInfo {
                    obj_type: obj.obj_type as u32,
                    refcount: obj.refcount,
                    name,
                };
                let sz = core::mem::size_of::<ObBasicInfo>();
                if buf_size < sz { return err_to_u64(SyscallError::Inval); }
                let bytes = unsafe {
                    core::slice::from_raw_parts(&basic as *const ObBasicInfo as *const u8, sz)
                };
                if copy_to_user(buf_ptr, bytes).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                sz as u64
            } else {
                err_to_u64(SyscallError::BadF)
            }
        }
        _ if info_class == ObInfoClass::Name as u32 => {
            if entry.object_id == 0 {
                return 0u64;
            }
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                let name_str = obj.name_str();
                let bytes = name_str.as_bytes();
                let copy_len = bytes.len().min(buf_size - 1).min(255);
                let mut out = alloc::vec::Vec::with_capacity(copy_len + 1);
                out.extend_from_slice(&bytes[..copy_len]);
                out.push(0);
                if copy_to_user(buf_ptr, &out).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                copy_len as u64
            } else {
                err_to_u64(SyscallError::BadF)
            }
        }
        _ if info_class == ObInfoClass::Pipe as u32 => {
            if entry.obj_type() != Some(crate::object::ObType::Pipe) {
                return err_to_u64(SyscallError::Inval);
            }
            let pipe_id = entry.native_id().unwrap_or(0) as u16;
            let capacity = crate::object::pipe::PIPE_BUF_SIZE;
            let (read_refs, write_refs) =
                crate::object::pipe::pipe_refcounts(pipe_id).unwrap_or((0, 0));
            let info = ObPipeInfo {
                capacity: capacity as u32,
                read_refs: read_refs as u32,
                write_refs: write_refs as u32,
            };
            let sz = core::mem::size_of::<ObPipeInfo>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let bytes = unsafe {
                core::slice::from_raw_parts(&info as *const ObPipeInfo as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::Version as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 4 {
                return err_to_u64(SyscallError::Inval);
            }
            let ver = crate::KERNEL_VERSION.as_bytes();
            let copy_len = ver.len().min(buf_size);
            if copy_to_user(buf_ptr, &ver[..copy_len]).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            ver.len() as u64
        }
        _ if info_class == ObInfoClass::KeyboardLayout as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type == crate::object::ObType::KeyboardDevice {
                if buf_size < 1 { return err_to_u64(SyscallError::Inval); }
                let layout = { crate::kbd::KBD.lock().state.active_layout_index as u8 };
                if copy_to_user(buf_ptr, &[layout]).is_err() {
                    return err_to_u64(SyscallError::Fault);
                }
                return 1u64;
            }
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 9 {
                return err_to_u64(SyscallError::Inval);
            }
            if buf_size < 1 { return err_to_u64(SyscallError::Inval); }
            let layout = { crate::kbd::KBD.lock().state.active_layout_index as u8 };
            if copy_to_user(buf_ptr, &[layout]).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            1u64
        }
        _ if info_class == ObInfoClass::KeyboardInfo as u32 => {
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::KeyboardDevice {
                return err_to_u64(SyscallError::Inval);
            }
            let sz = core::mem::size_of::<crate::kbd::KbdState>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let state = {
                let kbd = crate::kbd::KBD.lock();
                crate::kbd::KbdState {
                    modifiers: kbd.state.modifiers,
                    leds: kbd.state.leds,
                    active_layout_index: kbd.state.active_layout_index,
                }
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&state as *const crate::kbd::KbdState as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::KeyboardCaps as u32 => {
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::KeyboardDevice {
                return err_to_u64(SyscallError::Inval);
            }
            let sz = core::mem::size_of::<crate::kbd::KbdCaps>();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            let caps = {
                let kbd = crate::kbd::KBD.lock();
                crate::kbd::KbdCaps {
                    max_layouts: 64,
                    supports_repeat_config: true,
                    supports_led_control: true,
                    supports_hotkeys: true,
                    num_layouts: kbd.layouts.len() as u32,
                    _pad: [0u8; 3],
                }
            };
            let bytes = unsafe {
                core::slice::from_raw_parts(&caps as *const crate::kbd::KbdCaps as *const u8, sz)
            };
            if copy_to_user(buf_ptr, bytes).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::KeyboardLayouts as u32 => {
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::KeyboardDevice {
                return err_to_u64(SyscallError::Inval);
            }
            let entry_sz = core::mem::size_of::<crate::kbd::KbdLayoutInfo>();
            let mut out = alloc::vec::Vec::new();
            {
                let kbd = crate::kbd::KBD.lock();
                let max_entries = buf_size / entry_sz;
                let count = kbd.layouts.len().min(max_entries);
                for i in 0..count {
                    let info = kbd.layouts[i].to_info(i as u32);
                    let bytes = unsafe {
                        core::slice::from_raw_parts(&info as *const crate::kbd::KbdLayoutInfo as *const u8, entry_sz)
                    };
                    out.extend_from_slice(bytes);
                }
            }
            if copy_to_user(buf_ptr, &out).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            out.len() as u64
        }
        _ if info_class == ObInfoClass::ServiceState as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Service {
                return err_to_u64(SyscallError::Inval);
            }
            let sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            let svc = &sm.services[idx];
            let state_bytes = [svc.state as u8];
            let pid_bytes = svc.pid.to_le_bytes();
            let tick_bytes = svc.start_tick.to_le_bytes();
            let out: [u8; 13] = [
                state_bytes[0],
                pid_bytes[0], pid_bytes[1], pid_bytes[2], pid_bytes[3],
                tick_bytes[0], tick_bytes[1], tick_bytes[2], tick_bytes[3],
                tick_bytes[4], tick_bytes[5], tick_bytes[6], tick_bytes[7],
            ];
            let sz = out.len();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            drop(sm);
            if copy_to_user(buf_ptr, &out).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::ServiceConfig as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Service {
                return err_to_u64(SyscallError::Inval);
            }
            let sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            let svc = &sm.services[idx];
            let st = svc.start_type as u8;
            let rp = svc.restart_policy as u8;
            let mf = svc.max_failures.to_le_bytes();
            let mut display = [0u8; 128];
            let dn_bytes = svc.display_name.as_bytes();
            let dn_len = dn_bytes.len().min(127);
            display[..dn_len].copy_from_slice(&dn_bytes[..dn_len]);
            let mut binpath = [0u8; 256];
            let bp_bytes = svc.binary_path.as_bytes();
            let bp_len = bp_bytes.len().min(255);
            binpath[..bp_len].copy_from_slice(&bp_bytes[..bp_len]);
            let mut out = alloc::vec::Vec::with_capacity(394);
            out.push(st);
            out.push(rp);
            out.extend_from_slice(&mf);
            out.extend_from_slice(&display);
            out.extend_from_slice(&binpath);
            let sz = out.len();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            drop(sm);
            if copy_to_user(buf_ptr, &out).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::ServiceStatus as u32 => {
            if entry.object_id == 0 {
                return err_to_u64(SyscallError::Inval);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Service {
                return err_to_u64(SyscallError::Inval);
            }
            let sm = crate::services::SERVICE_MANAGER.lock();
            let idx = match sm.find_by_obj_id(entry.object_id) {
                Some(i) => i,
                None => return err_to_u64(SyscallError::NoEnt),
            };
            let svc = &sm.services[idx];
            let state = [svc.state as u8];
            let pid = svc.pid.to_le_bytes();
            let ecnt = svc.exit_count.to_le_bytes();
            let lec = svc.last_exit_code.to_le_bytes();
            let fc = svc.failure_count.to_le_bytes();
            let tick = svc.start_tick.to_le_bytes();
            let mut out = [0u8; 29];
            out[0] = state[0];
            out[1..5].copy_from_slice(&pid);
            out[5..9].copy_from_slice(&ecnt);
            out[9..17].copy_from_slice(&lec);
            out[17..21].copy_from_slice(&fc);
            out[21..29].copy_from_slice(&tick);
            let sz = out.len();
            if buf_size < sz { return err_to_u64(SyscallError::Inval); }
            drop(sm);
            if copy_to_user(buf_ptr, &out).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            sz as u64
        }
        _ if info_class == ObInfoClass::BootSplash as u32 => {
            if entry.object_id == 0
                || entry.access & crate::security::acl::ACCESS_READ == 0
            {
                return err_to_u64(SyscallError::Acces);
            }
            let obj = match crate::object::ob_lookup(entry.object_id) {
                Some(o) => o,
                None => return err_to_u64(SyscallError::BadF),
            };
            if obj.obj_type != crate::object::ObType::Key || obj.native_id != 11 {
                return err_to_u64(SyscallError::Inval);
            }
            // Revalidate the object's current DACL and caller token (same
            // policy as DismissBootSplash): a revoked DACL or logged-off
            // session must not keep reading splash state via a stale handle.
            let token = crate::security::current_token();
            if !crate::object::ob_check_access(
                entry.object_id,
                &token,
                crate::security::acl::ACCESS_READ,
            ) {
                return err_to_u64(SyscallError::Acces);
            }
            if buf_size < 1 {
                return err_to_u64(SyscallError::Inval);
            }
            let active = crate::graphics::splash_active() as u8;
            if copy_to_user(buf_ptr, &[active]).is_err() {
                return err_to_u64(SyscallError::Fault);
            }
            1u64
        }
        _ => err_to_u64(SyscallError::Inval),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Tests — #1146 BootSplash query
// ═══════════════════════════════════════════════════════════════════════

pub(crate) fn register_tests() {
    use crate::handle::HandleEntry;
    use crate::syscall::{Registers, err_to_u64, SyscallError};
    use crate::{test_case, test_eq, test_true};

    const BOOT_FD: u8 = 16;

    fn with_query_fixture<R>(
        entry: HandleEntry,
        f: impl FnOnce(u64) -> R,
    ) -> R {
        use crate::arch::x64::{paging, vmm};
        let root = paging::create_address_space().expect("create test root");
        paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
            .expect("map test page");
        let (saved_root, saved_handle) = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved_root = (
                ep.address_space.root,
                ep.user_slot,
                ep.heap_base,
                ep.heap_break,
            );
            ep.address_space.root = root;
            ep.user_slot = Some(0);
            ep.heap_base = 0;
            ep.heap_break = 0;
            let saved_handle = ep.handle_table.get(BOOT_FD);
            ep.handle_table.set(BOOT_FD, entry);
            (saved_root, saved_handle)
        });
        vmm::install_root(root);
        let r = f(paging::USER_BASE);
        vmm::install_root(paging::kernel_pml4());
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.handle_table.set(BOOT_FD, saved_handle);
                ep.address_space.root = saved_root.0;
                ep.user_slot = saved_root.1;
                ep.heap_base = saved_root.2;
                ep.heap_break = saved_root.3;
            }
        });
        assert!(paging::destroy_address_space(root));
        r
    }

    fn query_boot_splash(entry: HandleEntry, buf_size: u64) -> (u64, u8) {
        with_query_fixture(entry, |ptr| {
            let r = crate::syscall::ob::query::handler_ob_query_info(Registers::new(
                42,
                BOOT_FD as u64,
                ObInfoClass::BootSplash as u64,
                ptr,
                buf_size,
                0,
            ));
            let mut out = [0xFFu8; 1];
            let _ = crate::syscall::copy_from_user(&mut out, ptr);
            (r, out[0])
        })
    }

    test_case!("ob_query_boot_splash_class_abi", {
        test_eq!(ObInfoClass::BootSplash as u32, 63);
        // Legacy classes keep their frozen ids.
        test_eq!(ObInfoClass::StorageMounts as u32, 61);
        test_true!(crate::syscall::ob::query::info_class_handled(
            ObInfoClass::BootSplash as u32
        ));
    });

    test_case!("ob_query_boot_splash_valid_handle", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Key,
            "VtInfoTest",
            11,
            0,
            None,
        )
        .unwrap();
        let expected = crate::graphics::splash_active() as u8;
        let (r, byte) = query_boot_splash(HandleEntry::ob_object(id, 1), 1);
        test_eq!(r, 1);
        test_eq!(byte, expected);
        let _ = crate::object::ob_destroy_object(id);
    });

    test_case!("ob_query_boot_splash_requires_read_access", {
        let id = crate::object::ob_create_object(
            crate::object::ObType::Key,
            "VtInfoTestW",
            11,
            0,
            None,
        )
        .unwrap();
        // WRITE-only handle must not be allowed to query.
        let (r, _) = query_boot_splash(HandleEntry::ob_object(id, 2), 1);
        test_eq!(r, err_to_u64(SyscallError::Acces));
        let _ = crate::object::ob_destroy_object(id);
    });

    test_case!("ob_query_boot_splash_wrong_object_rejected", {
        let wrong_type = crate::object::ob_create_object(
            crate::object::ObType::Key,
            "NotVtInfo",
            99,
            0,
            None,
        )
        .unwrap();
        let (r, _) = query_boot_splash(HandleEntry::ob_object(wrong_type, 1), 1);
        test_eq!(r, err_to_u64(SyscallError::Inval));
        let _ = crate::object::ob_destroy_object(wrong_type);

        let not_key = crate::object::ob_create_object(
            crate::object::ObType::Process,
            "NotKey",
            11,
            0,
            None,
        )
        .unwrap();
        let (r, _) = query_boot_splash(HandleEntry::ob_object(not_key, 1), 1);
        test_eq!(r, err_to_u64(SyscallError::Inval));
        let _ = crate::object::ob_destroy_object(not_key);
    });

    test_case!("ob_query_boot_splash_rejects_closed_handle", {
        let (r, _) = query_boot_splash(HandleEntry::closed(), 1);
        test_eq!(r, err_to_u64(SyscallError::BadF));
    });
}
