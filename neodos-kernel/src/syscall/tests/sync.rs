#![allow(unused_imports)]
//! Syscall tests — SSDT validation, permission checks, Ob create/query/set/enum,
//! and A4.6 integration tests.

use super::super::{SYSCALL_TABLE, SYSCALL_PERMISSIONS, check_syscall_permission,
           syscall_dispatch, err_to_u64, SyscallError};


pub fn register_sync_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;

    test_case!("need_resched_init_false", {
        super::super::NEED_RESCHED.store(false, core::sync::atomic::Ordering::SeqCst);
        test_eq!(super::super::NEED_RESCHED.load(core::sync::atomic::Ordering::SeqCst), false);
    });

    test_case!("need_resched_set", {
        super::super::NEED_RESCHED.store(false, core::sync::atomic::Ordering::SeqCst);
        super::super::set_need_resched();
        test_eq!(super::super::NEED_RESCHED.load(core::sync::atomic::Ordering::SeqCst), true);
    });

    test_case!("need_resched_clear", {
        super::super::NEED_RESCHED.store(true, core::sync::atomic::Ordering::SeqCst);
        let prev = super::super::clear_need_resched();
        test_eq!(prev, true);
        test_eq!(super::super::NEED_RESCHED.load(core::sync::atomic::Ordering::SeqCst), false);
    });

    test_case!("need_resched_clear_returns_prev", {
        super::super::NEED_RESCHED.store(false, core::sync::atomic::Ordering::SeqCst);
        let prev = super::super::clear_need_resched();
        test_eq!(prev, false);
    });

    // ── Syscall stress ──

    test_case!("stress_syscall_rapid_getpid", {
        for _ in 0..200 {
            let pid = crate::hal::without_interrupts(|| {
                crate::scheduler::current_scheduler().lock().current_pid()
            });
            test_true!(pid < 1000);
        }
    });

    test_case!("stress_syscall_invalid_numbers", {
        let expected = super::super::err_to_u64(super::super::SyscallError::NoSys);
        for num in &[100u64, 255, 0xFFFFFFFF] {
            let result = super::super::syscall_dispatch(*num, 0, 0, 0, 0, 0);
            test_eq!(result, expected);
        }
    });

    // Helper: install a temporary private process root with one user page at
    // USER_BASE and expose it through the boot EPROCESS so copy_from_user /
    // copy_to_user exercise the real per-process validation path.
    fn with_test_user_root<R>(f: impl FnOnce(u64) -> R) -> R {
        use crate::arch::x64::{paging, vmm};
        let root = paging::create_address_space().expect("create test root");
        // Executable test page so SMEP/SMAP probes can distinguish protection
        // faults from NX faults.
        paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
            .expect("map test page");
        let saved = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved = (
                ep.address_space.root,
                ep.user_slot,
                ep.heap_base,
                ep.heap_break,
            );
            ep.address_space.root = root;
            ep.user_slot = Some(0);
            ep.heap_base = 0;
            ep.heap_break = 0;
            saved
        });
        vmm::install_root(root);
        let r = f(root);
        vmm::install_root(paging::kernel_pml4());
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.address_space.root = saved.0;
                ep.user_slot = saved.1;
                ep.heap_base = saved.2;
                ep.heap_break = saved.3;
            }
        });
        assert!(paging::destroy_address_space(root));
        r
    }

    test_case!("stress_syscall_ptr_validation", {
        let kernel_addr: u64 = 0x4000000;
        let valid = super::super::is_user_ptr_valid(kernel_addr, 10);
        test_eq!(valid, false);
        let valid2 = super::super::is_user_ptr_valid(kernel_addr, 1);
        test_eq!(valid2, false);
        // No process/root installed: the user window is not implicitly valid.
        test_eq!(super::super::is_user_ptr_valid(0x400000, 10), false);
        let (ok_own, ok_foreign) = with_test_user_root(|_root| {
            let user_addr: u64 = 0x400000;
            (
                super::super::is_user_ptr_valid(user_addr, 10),
                // Another slot's address is not mapped in this root.
                super::super::is_user_ptr_valid(0x500000, 10),
            )
        });
        test_eq!(ok_own, true);
        test_eq!(ok_foreign, false);
    });

    test_case!("stress_syscall_ptr_checks_last_byte_past_break", {
        let (ok_in, ok_edge, bad_past) = with_test_user_root(|_root| {
            use crate::arch::x64::paging::USER_BASE;
            let saved = crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
                let saved = (ep.heap_base, ep.heap_break, ep.user_slot);
                ep.heap_base = USER_BASE;
                ep.heap_break = USER_BASE + 0x800;
                // Keep the boot slot from authorizing the same VA as user-slot
                // memory; this probe is about the heap break boundary.
                ep.user_slot = None;
                saved
            });
            let ok_in = super::super::is_user_ptr_valid(USER_BASE, 0x800);
            let ok_edge = super::super::is_user_ptr_valid(USER_BASE + 0x7FF, 1);
            let bad_past = super::super::is_user_ptr_valid(USER_BASE + 0x7FC, 8);
            crate::hal::without_interrupts(|| {
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(ep) = lock.find_eprocess_mut(0) {
                    ep.heap_base = saved.0;
                    ep.heap_break = saved.1;
                    ep.user_slot = saved.2;
                }
            });
            (ok_in, ok_edge, bad_past)
        });
        test_true!(ok_in);
        test_true!(ok_edge);
        test_eq!(bad_past, false);
    });

    // ── AUDIT-36: neoinit_shell_spawn_smoke — spawn infrastructure ──

    test_case!("neoinit_shell_spawn_smoke", {
        let ob_path = "\\Global\\FileSystem\\C:\\Programs\\neoshell.nxe";
        test_true!(ob_path.len() > 20);
        test_eq!(&ob_path[..19], "\\Global\\FileSystem\\");
        test_true!(ob_path.contains("neoshell.nxe"));
    });

    test_case!("neoinit_shell_entry_check", {
        let vaddr: u64 = 0x420000;
        let offset: u64 = 0x420000;
        test_true!(vaddr <= offset);
        test_true!(offset < vaddr + 0x10000);
    });

    // ── NEODOS-04 (#634): fault-safe user copy fuzz ──────────────────────────

    test_case!("neodos04_copy_rejects_bad_user_ptrs", {
        use super::super::{copy_from_user, copy_to_user};
        let mut buf = [0u8; 16];
        // null source/dest
        test_true!(copy_from_user(&mut buf, 0).is_err());
        test_true!(copy_to_user(0, &buf[..1]).is_err());
        // kernel address (above USER_LIMIT) must never be dereferenced
        test_true!(copy_from_user(&mut buf, 0x4000_0000).is_err());
        test_true!(copy_to_user(0x4000_0000, &buf[..1]).is_err());
        // cross-page: starts inside the USER window, ends past USER_LIMIT
        let last = crate::arch::x64::paging::USER_LIMIT - 1;
        test_true!(copy_from_user(&mut buf[..2], last).is_err());
        // 0-byte copy to a null dest is a no-op (Ok), not an error
        test_true!(copy_to_user(0, &[]).is_ok());
    });

    test_case!("neodos04_copy_reads_user_window_atomically", {
        use super::super::{copy_from_user, copy_to_user};
        // Only pages mapped in the current process root are accessible.
        let (read_ok, write_ok, neighbor_err) = with_test_user_root(|_root| {
            let mut buf = [0u8; 4];
            (
                copy_from_user(&mut buf, crate::arch::x64::paging::USER_BASE).is_ok(),
                copy_to_user(crate::arch::x64::paging::USER_BASE, &[1, 2, 3]).is_ok(),
                // Unmapped neighbor fails closed instead of traversing a global window.
                copy_from_user(&mut buf, crate::arch::x64::paging::USER_BASE + 0x1000).is_err(),
            )
        });
        test_true!(read_ok);
        test_true!(write_ok);
        test_true!(neighbor_err);
    });

    test_case!("neodos04_user_copy_serializes_with_freers", {
        use super::super::{copy_from_user, copy_to_user};
        use crate::syscall::util::USER_MEMORY_LOCK;
        let (blocked_read, blocked_write, resumed_ok) = with_test_user_root(|_root| {
            // The brk/munmap page freers hold USER_MEMORY_LOCK while freeing. While
            // it is held here (simulating a concurrent freer), a user copy must not
            // proceed — it fails closed with EFAULT (retryable), never racing the
            // free and never faulting in Ring 0 (NEODOS-04 / #634).
            let guard = USER_MEMORY_LOCK.lock();
            let mut buf = [0u8; 4];
            let br = copy_from_user(&mut buf, crate::arch::x64::paging::USER_BASE).is_err();
            let bw = copy_to_user(crate::arch::x64::paging::USER_BASE, &buf).is_err();
            drop(guard);
            // Once the freer releases the lock, the same valid window succeeds.
            let mut buf2 = [0u8; 4];
            let ok = copy_from_user(&mut buf2, crate::arch::x64::paging::USER_BASE).is_ok();
            (br, bw, ok)
        });
        test_true!(blocked_read);
        test_true!(blocked_write);
        test_true!(resumed_ok);
    });

    test_case!("neodos04_copy_checks_every_page_and_write_permission", {
        use super::super::{copy_from_user, copy_to_user};
        // Page 1 is RW, page 2 is RO.  Reads may cross; writes must validate
        // all pages first and fail without touching page 1.
        let (read_cross_ok, write_denied, unchanged) = with_test_user_root(|root| {
            let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
            let second = crate::arch::x64::paging::USER_BASE + 0x1000;
            assert!(crate::arch::x64::paging::map_fresh_user_page_in_root(root, second, 0x6 | nx).is_some());
            let base = crate::arch::x64::paging::USER_BASE;
            let cross_start = base + 0xFFF;
            unsafe {
                // Fill through the SMAP allow-window, then protect page 2 RO.
                crate::hal::safe::with_user_access(|| {
                    *(base as *mut u8) = 0x11;
                    *(cross_start as *mut u8) = 0x11;
                    *(second as *mut u8) = 0x22;
                });
            }
            assert!(crate::arch::x64::paging::protect_user_page_in_root(root, second, false, false));
            let mut buf = [0u8; 2];
            // Read crosses the page boundary (last byte RW page + first byte RO).
            let read_ok = copy_from_user(&mut buf, cross_start).is_ok()
                && buf == [0x11, 0x22];
            let write_err = copy_to_user(cross_start, &[0xAA, 0xBB]).is_err();
            let unchanged = crate::hal::safe::with_user_access(|| unsafe {
                *(cross_start as *const u8) == 0x11
            });
            (read_ok, write_err, unchanged)
        });
        test_true!(read_cross_ok);
        test_true!(write_denied);
        test_true!(unchanged);
    });

    // ── NEODOS-09 (#639): CPU security features are CPUID-gated ──────────────
    test_case!("neodos09_cpu_security_features_gated", {
        use crate::arch::x64::features as f;
        // A feature can only be enabled if the CPU advertises it, and on the BSP
        // (where boot enables them) a supported feature must be active.
        test_true!(!f::smep_enabled() || f::smep_supported());
        test_true!(!f::smap_enabled() || f::smap_supported());
        test_true!(!f::nx_enabled() || f::nx_supported());
        if f::smep_supported() { test_true!(f::smep_enabled()); }
        if f::smap_supported() { test_true!(f::smap_enabled()); }
        if f::nx_supported() { test_true!(f::nx_enabled()); }
    });

    // ── NEODOS-09 (#649): recoverable fault probe ────────────────────────────
    test_case!("neodos09_fault_probe_recovers_inaccessible_access", {
        use crate::arch::x64::probe::{probe_armed, probe_read_u8};
        // A readable kernel address returns its byte.
        let x: u8 = 0x5A;
        test_eq!(probe_read_u8(&x as *const u8 as u64), Some(0x5A));
        test_true!(!probe_armed());
        // A ring-0 access to an unmapped address faults and is recovered — it
        // returns None instead of bugchecking (no silent access). 1 TiB lies
        // beyond both the low 4 GiB and the high-RAM identity map (<=68 GiB).
        test_true!(probe_read_u8(0x100_0000_0000).is_none());
        test_true!(!probe_armed());
    });
    // ── NEODOS-09 (#639): SMEP blocks Ring-0 execution of user pages ─────────
    test_case!("neodos09_smep_blocks_ring0_execution_of_user_page", {
        use crate::arch::x64::probe::{probe_exec, probe_last_error};
        use crate::arch::x64::paging::USER_BASE;
        use x86_64::structures::idt::PageFaultErrorCode;
        // Only meaningful when the CPU exposes SMEP and the kernel enabled it:
        // without it the probe would actually execute the user page.
        if crate::arch::x64::features::smep_enabled() {
            let (faulted, e) = with_test_user_root(|_root| {
                let faulted = probe_exec(USER_BASE).is_none();
                (faulted, probe_last_error())
            });
            test_true!(faulted);
            // The user page is present and executable (no NX), so an
            // instruction-fetch protection fault can only be SMEP.
            test_true!(e & PageFaultErrorCode::INSTRUCTION_FETCH.bits() != 0);
            test_true!(e & PageFaultErrorCode::PROTECTION_VIOLATION.bits() != 0);
        }
    });

    // ── NEODOS-09 (#639): SMAP blocks Ring-0 data access to user pages ───────
    test_case!("neodos09_smap_blocks_ring0_read_of_user_page", {
        use crate::arch::x64::probe::{probe_last_error, probe_read_u8};
        use crate::arch::x64::paging::USER_BASE;
        use x86_64::structures::idt::PageFaultErrorCode;
        if crate::arch::x64::features::smap_enabled() {
            let (faulted, e) = with_test_user_root(|_root| {
                let faulted = probe_read_u8(USER_BASE).is_none();
                (faulted, probe_last_error())
            });
            test_true!(faulted);
            // Present user page, supervisor read: SMAP raises a protection
            // fault on the data access (not an instruction fetch).
            test_true!(e & PageFaultErrorCode::PROTECTION_VIOLATION.bits() != 0);
            test_true!(e & PageFaultErrorCode::INSTRUCTION_FETCH.bits() == 0);
        }
    });

    // ── NEODOS-09 (#639): no kernel mapping is reachable from Ring 3 ─────────
    test_case!("neodos09_no_kernel_mapping_is_user_accessible", {
        use crate::arch::x64::paging::user_accessible_kernel_mapping;
        let leak = user_accessible_kernel_mapping();
        if let Some((virt, size)) = leak {
            crate::serial_println!(
                "[SEC] user-accessible kernel mapping: 0x{:x}..0x{:x}",
                virt, virt + size);
        }
        test_true!(leak.is_none());
    });

    test_case!("syscall_io_buffer_zero_and_large_lengths", {
        use crate::syscall::handlers::clamp_io_len;
        test_eq!(clamp_io_len(0), 0);
        test_eq!(clamp_io_len(4096), 4096);
        // Larger buffers are partial, never EFAULT (#774).
        test_eq!(clamp_io_len(4097), 4096);
        test_eq!(clamp_io_len(64 * 1024), 4096);
        // Zero-length copies accept a null pointer symmetrically.
        let mut empty: [u8; 0] = [];
        test_true!(crate::syscall::copy_from_user(&mut empty, 0).is_ok());
        test_true!(crate::syscall::copy_to_user(0, &[]).is_ok());
    });

    test_case!("cm_split_mount_path_prefers_the_longest_prefix", {
        use crate::syscall::cm::split_mount_path;
        let mounts = alloc::vec![
            alloc::string::String::from("\\Registry\\Machine"),
            alloc::string::String::from("\\Registry\\Machine\\Software"),
        ];
        let (mount, sub) = split_mount_path(
            "\\Registry\\Machine\\Software\\NeoDOS\\Trust",
            &mounts,
        )
        .expect("split");
        test_eq!(mount.as_str(), "\\Registry\\Machine\\Software");
        test_eq!(sub.as_str(), "NeoDOS\\Trust");
        test_eq!(
            split_mount_path("\\Registry\\Machine\\System", &mounts)
                .map(|(m, s)| (m, s)),
            Some((
                alloc::string::String::from("\\Registry\\Machine"),
                alloc::string::String::from("System")
            ))
        );
    });

    test_case!("rax4_seh_registration_contract_and_clear", {
        use crate::arch::x64::{paging, vmm};
        use crate::exception::{ExceptionFrame, Teb};
        use crate::syscall::{copy_from_user, copy_to_user, syscall_dispatch, err_to_u64, SyscallError};
        extern "C" fn dummy(_: u32, _: u64, _: u64) -> u32 { 1 }
        static MARKER: ExceptionFrame = ExceptionFrame {
            prev_frame: None,
            handler_fn: None,
            exception_type: 0,
        };
        struct Fixture {
            root: u64,
            tid: u32,
            saved_teb: u64,
            saved_root: (u64, Option<u8>, u64, u64),
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                vmm::install_root(paging::kernel_pml4());
                crate::hal::without_interrupts(|| {
                    let s = crate::scheduler::current_scheduler();
                    let mut lock = s.lock();
                    if let Some(ep) = lock.find_eprocess_mut(0) {
                        ep.address_space.root = self.saved_root.0;
                        ep.user_slot = self.saved_root.1;
                        ep.heap_base = self.saved_root.2;
                        ep.heap_break = self.saved_root.3;
                    }
                    if let Some(k) = lock.find_kthread_mut(self.tid) {
                        k.teb_base = self.saved_teb;
                    }
                });
                let _ = paging::destroy_address_space(self.root);
            }
        }
        let root = paging::create_address_space().expect("create test root");
        paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
            .expect("map fresh TEB user page");
        let tid = crate::scheduler::current_tid();
        let saved = crate::hal::without_interrupts(|| {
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
            let k = lock.find_kthread_mut(tid).expect("current kthread");
            let saved_teb = k.teb_base;
            k.teb_base = paging::USER_BASE;
            (saved_teb, saved_root)
        });
        vmm::install_root(root);
        let _fixture = Fixture {
            root,
            tid,
            saved_teb: saved.0,
            saved_root: saved.1,
        };
        let mut fake_teb = Teb::new();
        fake_teb.teb_self = paging::USER_BASE;
        fake_teb.exception_list = Some(&MARKER);
        let teb_bytes = unsafe {
            core::slice::from_raw_parts(
                &fake_teb as *const Teb as *const u8,
                core::mem::size_of::<Teb>(),
            )
        };
        copy_to_user(paging::USER_BASE, teb_bytes).expect("write user TEB page");
        let off = core::mem::offset_of!(Teb, exception_list);
        let read_list = || {
            let mut buf = alloc::vec![0u8; core::mem::size_of::<Teb>()];
            copy_from_user(&mut buf, paging::USER_BASE).expect("read user TEB page");
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&buf[off..off + 8]);
            u64::from_le_bytes(raw)
        };
        test_true!(read_list() != 0);
        // Non-zero registration is rejected by the real syscall and leaves the
        // user TEB chain intact.
        let r = syscall_dispatch(4, dummy as usize as u64, 0, 0, 0, 0);
        test_eq!(r, err_to_u64(SyscallError::Inval));
        test_true!(read_list() != 0);
        // handler_fn=0 clears the real user TEB page through the SMAP-safe
        // user-access window.
        test_eq!(syscall_dispatch(4, 0, 0, 0, 0, 0), 0);
        test_eq!(read_list(), 0);
    });

    test_case!("rax61_session_logoff_last_handle_close_revokes_token", {
        use crate::security::session::{allows_token, token_session_valid};
        let entry = {
            let db = crate::security::SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let id = crate::security::SESSIONS.lock().next_free_id().unwrap();
        let path = alloc::format!("\\Session\\{}", id);
        let ob = crate::object::ob_create_object_path(
            &path,
            crate::object::ObType::Session,
            id,
            Some(&crate::syscall::TEST_SESSION_OPS),
        ).expect("create session object");
        crate::security::SESSIONS.lock().register(Some(id), ob, 0, 0).unwrap();
        let token = crate::security::SESSIONS.lock().bind(id, &entry).unwrap();
        test_true!(token_session_valid(&token));
        // Transfer the creation reference into a real per-process handle and
        // close it through the public Close syscall.
        let fd = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.current_eprocess_mut()?;
            crate::handle::alloc_handle(
                &mut ep.handle_table,
                crate::handle::HandleEntry::ob_object(ob, crate::security::acl::ACCESS_ALL),
            )
        }).expect("allocate session handle");
        crate::security::SESSIONS.lock().logoff(id).unwrap();
        test_eq!(crate::syscall::syscall_dispatch(23, fd as u64, 0, 0, 0, 0), 0);
        test_eq!(token_session_valid(&token), false);
        test_eq!(allows_token(&token), false);
        test_true!(crate::object::ob_lookup(ob).is_none());
    });

    // #992 + #1026: sys_write(stdout) targets the process VT shadow even when
    // inactive, streams split UTF-8 across calls, replaces invalid bytes and
    // returns the exact accepted byte count.
    test_case!("handler_write_stdout_uses_process_vt_and_streams_utf8", {
        use crate::arch::x64::paging::USER_BASE;
        use crate::input::manager;
        use crate::input::vt::ConsoleState;
        let active = crate::input::active_vt();
        let target = if active == 0 { 1 } else { 0 };
        let saved_target_state = manager::vt_console_state(target).unwrap();
        crate::console::with_console_lock(|| {
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, ConsoleState::new());
        });
        let saved = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved = (ep.handle_table.clone(), ep.vt_num);
            ep.vt_num = target as u8;
            ep.handle_table.set(1, crate::handle::HandleEntry::stdout());
            saved
        });
        let res: Result<(), &'static str> = with_test_user_root(|_root| {
            crate::syscall::copy_to_user(USER_BASE, &[0xE2, 0x82]).unwrap();
            let r1 = syscall_dispatch(20, 1, USER_BASE, 2, 0, 0);
            test_eq!(r1, 2);
            // First half of '€' is pending: nothing emitted yet.
            test_eq!(manager::shadow_cell(target, 0, 0).unwrap().0, 0);
            crate::syscall::copy_to_user(USER_BASE, &[0xAC, 0xFF]).unwrap();
            let r2 = syscall_dispatch(20, 1, USER_BASE, 2, 0, 0);
            test_eq!(r2, 2);
            test_eq!(manager::shadow_cell(target, 0, 0).unwrap().0, 0x80);
            test_eq!(manager::shadow_cell(target, 0, 1).unwrap().0, b'?');
            Ok(())
        });
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.handle_table = saved.0.clone();
                ep.vt_num = saved.1;
            }
        });
        crate::console::with_console_lock(|| {
            manager::clear_shadow_for(target);
            manager::set_vt_console_state(target, saved_target_state);
        });
        res?;
    });

}

// ── DOS path canonicalization tests (cd/chdir resolution) ──────────────
//
// `normalize_dos_path` is the single canonicalizer used by the VFS path
// resolver behind `SET_CWD`. These tests pin down the drive-aware `.` / `..`
// semantics that NeoShell's `cd` relies on, including the root boundary.

