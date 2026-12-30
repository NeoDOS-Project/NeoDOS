//! Display/framebuffer tests (#465).

use crate::hal::x64::irql::IfMutex;

struct TestRoot {
    root: u64,
    saved: (u64, Option<u8>, u64, u64, alloc::vec::Vec<crate::scheduler::MmapRegion>, u64, u8),
}

impl TestRoot {
    fn install(vt: u8) -> Self {
        use crate::arch::x64::{paging, vmm};
        let root = paging::create_address_space().expect("create test root");
        paging::map_fresh_user_page_in_root(root, paging::USER_BASE, 0x6)
            .expect("map test user page");
        let saved = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved = (
                ep.address_space.root,
                ep.user_slot,
                ep.heap_base,
                ep.heap_break,
                ep.mmap_regions.clone(),
                ep.mmap_next,
                ep.vt_num,
            );
            ep.address_space.root = root;
            ep.user_slot = Some(0);
            ep.heap_base = 0;
            ep.heap_break = 0;
            ep.mmap_regions.clear();
            ep.mmap_next = paging::MMAP_BASE;
            ep.vt_num = vt;
            saved
        });
        vmm::install_root(root);
        TestRoot { root, saved }
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        use crate::arch::x64::{paging, vmm};
        let _ = super::free_buffer(0, self.root);
        let _ = super::release_for_root(self.root);
        vmm::install_root(paging::kernel_pml4());
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.address_space.root = self.saved.0;
                ep.user_slot = self.saved.1;
                ep.heap_base = self.saved.2;
                ep.heap_break = self.saved.3;
                ep.mmap_regions = self.saved.4.clone();
                ep.mmap_next = self.saved.5;
                ep.vt_num = self.saved.6;
            }
        });
        let _ = paging::destroy_address_space(self.root);
    }
}

struct HandleGuard(u8);

impl HandleGuard {
    fn new(ob_id: crate::object::ObId, access: u32) -> Result<Self, &'static str> {
        use crate::handle::{alloc_handle, HandleEntry};
        let fd = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0)?;
            alloc_handle(&mut ep.handle_table, HandleEntry::ob_object(ob_id, access))
        })
        .ok_or("alloc handle")?;
        Ok(HandleGuard(fd))
    }
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        let mut entry = crate::syscall::take_current_handle(self.0);
        if entry.is_open() {
            entry.close();
        }
    }
}

fn alloc_display_handle(access: u32) -> Result<HandleGuard, &'static str> {
    let token = crate::security::token::Token::new_admin();
    let id = crate::object::ob_open_path(super::DISPLAY_PATH, &token, access)
        .map_err(|_| "display object missing")?;
    HandleGuard::new(id, access)
}

fn user_write(ptr: u64, bytes: &[u8]) {
    crate::hal::safe::with_user_access(|| unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
    });
}

fn user_read(ptr: u64, len: usize) -> alloc::vec::Vec<u8> {
    crate::hal::safe::with_user_access(|| unsafe {
        let mut out = alloc::vec![0u8; len];
        core::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), len);
        out
    })
}

pub fn register_display_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_ne;
    use crate::test_true;

    test_case!("display_object_created_at_boot", {
        let id = crate::object::namespace::ob_lookup_path(super::DISPLAY_PATH)
            .map_err(|_| "display object missing")?;
        let obj = crate::object::ob_lookup(id).ok_or("display object not in table")?;
        test_eq!(obj.obj_type, crate::object::ObType::Display);
    });

    test_case!("display_info_framebuffer_fields", {
        let info = super::info(u32::MAX).map_err(|_| "display info failed")?;
        test_eq!(core::mem::size_of::<super::DisplayInfo>(), 32);
        test_eq!(info.fb_format, super::DISPLAY_FORMAT_XRGB8888);
        if info.fb_width != 0 {
            test_true!(info.fb_height != 0);
            test_true!(info.fb_stride >= info.fb_width);
        }
    });

    test_case!("display_present_scaling_and_format", {
        use super::present::blit_pixels;
        use crate::graphics::{FramebufferInfo, FB_FORMAT_BGR, FB_FORMAT_RGB};
        #[repr(align(64))]
        struct Fb([u32; 16 * 16]);
        static mut FB: Fb = Fb([0; 16 * 16]);
        let src = [0x00FF0000u32, 0x0000FF00, 0x000000FFu32, 0x00FFFFFF];
        for (format, expected_0, expected_1) in [
            (FB_FORMAT_BGR, 0x00FF0000u32, 0x0000FF00u32),
            (FB_FORMAT_RGB, 0x000000FFu32, 0x0000FF00u32),
        ] {
            let frame = unsafe { core::ptr::addr_of_mut!(FB.0) as u64 };
            unsafe { core::ptr::write_bytes(frame as *mut u8, 0, 16 * 16 * 4); }
            let fb = FramebufferInfo {
                base_address: frame,
                size: 16 * 16 * 4,
                width: 16,
                height: 16,
                stride: 16,
                bpp: 32,
                format,
                flags: 0,
                _reserved: [0; 5],
            };
            let pixel = |flat: u32, _row: u32| src[(flat % 2 + (flat / 2) * 2) as usize];
            blit_pixels(&fb, 2, 2, pixel, None).map_err(|_| "blit failed")?;
            let x0 = unsafe { *((frame as *const u32).add(0)) };
            let x1 = unsafe { *((frame as *const u32).add(1)) };
            test_eq!(x0, expected_0);
            let x8 = unsafe { *((frame as *const u32).add(8)) };
            test_eq!(x8, expected_1);
            test_eq!(x1, expected_0);
        }
    });

    test_case!("display_present_damage_rect_only_touches_rect", {
        use super::present::blit_pixels;
        use crate::graphics::{FramebufferInfo, FB_FORMAT_BGR};
        #[repr(align(64))]
        struct Fb([u32; 4 * 4]);
        static mut FB: Fb = Fb([0x00123456; 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(FB.0) as u64 };
        let fb = FramebufferInfo {
            base_address: frame,
            size: 4 * 4 * 4,
            width: 4,
            height: 4,
            stride: 4,
            bpp: 32,
            format: FB_FORMAT_BGR,
            flags: 0,
            _reserved: [0; 5],
        };
        let rect = super::DamageRect { x: 1, y: 1, width: 2, height: 2 };
        blit_pixels(&fb, 1, 1, |_, _| 0x00ABCDEF, Some(rect)).map_err(|_| "blit")?;
        test_eq!(unsafe { *((frame as *const u32).add(0)) }, 0x00123456);
        test_eq!(unsafe { *((frame as *const u32).add(5)) }, 0x00ABCDEF);
        test_eq!(unsafe { *((frame as *const u32).add(6)) }, 0x00ABCDEF);
        test_eq!(unsafe { *((frame as *const u32).add(9)) }, 0x00ABCDEF);
        test_eq!(unsafe { *((frame as *const u32).add(10)) }, 0x00ABCDEF);
        let bad = super::DamageRect { x: 3, y: 3, width: 2, height: 1 };
        test_true!(blit_pixels(&fb, 1, 1, |_, _| 0, Some(bad)).is_err());
    });

    test_case!("display_object_ops_query_and_access_errors", {
        use crate::graphics::{FramebufferInfo, FB_FORMAT_BGR};
        use crate::syscall::{handler_ob_query_info, handler_ob_set_info, err_to_u64, Registers, SyscallError};
        #[repr(align(64))]
        struct Fb([u32; 16 * 16]);
        static mut FB: Fb = Fb([0; 16 * 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(FB.0) as u64 };
        let fb = FramebufferInfo {
            base_address: frame, size: 16 * 16 * 4, width: 16, height: 16,
            stride: 16, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
        };
        crate::graphics::with_test_console_renderer(fb, || -> Result<(), &'static str> {
            let _root = TestRoot::install(0);
            let handle = alloc_display_handle(3).map_err(|_| "display handle")?;

            // DisplayInfo: small buffer rejected; valid query returns 32 bytes.
            let r = handler_ob_query_info(Registers::new(
                42, handle.0 as u64, 65, crate::arch::x64::paging::USER_BASE, 16, 0,
            ));
            test_eq!(r, err_to_u64(SyscallError::Inval));
            let r = handler_ob_query_info(Registers::new(
                42, handle.0 as u64, 65, crate::arch::x64::paging::USER_BASE, 32, 0,
            ));
            test_eq!(r, 32);
            let raw = user_read(crate::arch::x64::paging::USER_BASE, 32);
            let info: super::DisplayInfo = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const _) };
            test_eq!(info.fb_width, 16);
            test_eq!(info.fb_height, 16);
            test_eq!(info.fb_format, super::DISPLAY_FORMAT_XRGB8888);

            // Present before map -> EINVAL.
            let r = handler_ob_set_info(Registers::new(
                43, handle.0 as u64, 75, crate::arch::x64::paging::USER_BASE, 24, 0,
            ));
            test_eq!(r, err_to_u64(SyscallError::Inval));

            // Map a 2x2 surface through the syscall handler.
            let map = super::DisplayMap { width: 2, height: 2, format: 1, _pad: 0 };
            let map_bytes = unsafe {
                core::slice::from_raw_parts(&map as *const _ as *const u8, 16)
            };
            user_write(crate::arch::x64::paging::USER_BASE, map_bytes);
            let va = handler_ob_set_info(Registers::new(
                43, handle.0 as u64, 74, crate::arch::x64::paging::USER_BASE, 16, 0,
            ));
            test_true!(va > 0);
            use crate::arch::x64::paging::{is_mmap_virtual_addr, MMAP_BASE, MMAP_TOTAL_SIZE};
            test_true!(va >= MMAP_BASE && va < MMAP_BASE + MMAP_TOTAL_SIZE);
            test_true!(is_mmap_virtual_addr(va));
            // Map twice is idempotent.
            let va2 = handler_ob_set_info(Registers::new(
                43, handle.0 as u64, 74, crate::arch::x64::paging::USER_BASE, 16, 0,
            ));
            test_eq!(va2, va);
            test_eq!(super::surface_va(0), va as u64);

            // Generic munmap must not detach a display-owned VMA.
            test_true!(crate::scheduler::remove_current_mmap_region(va as u64).is_none());

            // Fill 2x2: red, green / blue, white.
            crate::hal::safe::with_user_access(|| unsafe {
                let p = va as *mut u32;
                core::ptr::write_volatile(p, 0x00FF0000);
                core::ptr::write_volatile(p.add(1), 0x0000FF00);
                core::ptr::write_volatile(p.add(2), 0x000000FF);
                core::ptr::write_volatile(p.add(3), 0x00FFFFFF);
            });
            // Active VT must now be in Graphics mode.
            test_true!(crate::input::manager::vt_is_graphics(0));

            let present = super::DisplayPresent { x: 0, y: 0, width: 0, height: 0, flags: 0, _pad: 0 };
            let present_bytes = unsafe {
                core::slice::from_raw_parts(&present as *const _ as *const u8, 24)
            };
            user_write(crate::arch::x64::paging::USER_BASE, present_bytes);
            let r = handler_ob_set_info(Registers::new(
                43, handle.0 as u64, 75, crate::arch::x64::paging::USER_BASE, 24, 0,
            ));
            test_eq!(r, 0);
            let px = |x: usize, y: usize| unsafe { *((frame as *const u32).add(y * 16 + x)) };
            test_eq!(px(0, 0), 0x00FF0000);
            test_eq!(px(7, 7), 0x00FF0000);
            test_eq!(px(8, 0), 0x0000FF00);
            test_eq!(px(0, 8), 0x000000FF);
            test_eq!(px(8, 8), 0x00FFFFFF);

            // Damage rect only updates the requested region.
            crate::hal::safe::with_user_access(|| unsafe {
                let p = va as *mut u32;
                core::ptr::write_volatile(p, 0x00111111);
                core::ptr::write_volatile(p.add(1), 0x00111111);
                core::ptr::write_volatile(p.add(2), 0x00111111);
                core::ptr::write_volatile(p.add(3), 0x00111111);
            });
            let dmg = super::DisplayPresent { x: 4, y: 4, width: 4, height: 4, flags: 1, _pad: 0 };
            let dmg_bytes = unsafe {
                core::slice::from_raw_parts(&dmg as *const _ as *const u8, 24)
            };
            user_write(crate::arch::x64::paging::USER_BASE, dmg_bytes);
            let r = handler_ob_set_info(Registers::new(
                43, handle.0 as u64, 75, crate::arch::x64::paging::USER_BASE, 24, 0,
            ));
            test_eq!(r, 0);
            test_eq!(px(0, 0), 0x00FF0000); // untouched
            test_eq!(px(4, 4), 0x00111111); // inside damage
            test_eq!(px(7, 7), 0x00111111);

            // Console output must not paint over the graphics VT.
            let before = px(0, 0);
            crate::console::write_bytes_for_vt(0, b"TEXT");
            test_eq!(px(0, 0), before);
            test_eq!(crate::input::manager::shadow_cell(0, 0, 0).map(|c| c.0), Some(b'T'));

            // FreeBuffer releases surface/VT and unmaps the PAGE; second free no-op.
            let r = handler_ob_set_info(Registers::new(43, handle.0 as u64, 76, 0, 0, 0));
            test_eq!(r, 0);
            test_eq!(super::surface_va(0), 0);
            test_true!(!crate::input::manager::vt_is_graphics(0));
            let r = handler_ob_set_info(Registers::new(43, handle.0 as u64, 76, 0, 0, 0));
            test_eq!(r, 0);
            test_true!(crate::arch::x64::vmm::walk_pte_raw_in_root(
                crate::arch::x64::vmm::active_root(), va as u64
            ).map(|e| e & crate::arch::x64::vmm::PTE_PRESENT == 0).unwrap_or(true));

            // A wrong object type is rejected.
            let other = crate::object::ob_create_object(
                crate::object::ObType::Event, "DisplayWrongType", 1, 0, None,
            ).map_err(|_| "event object")?;
            let other_h = HandleGuard::new(other, 3).map_err(|_| "handle")?;
            let r = handler_ob_query_info(Registers::new(
                42, other_h.0 as u64, 65, crate::arch::x64::paging::USER_BASE, 32, 0,
            ));
            test_eq!(r, err_to_u64(SyscallError::Inval));
            test_ne!(other_h.0, handle.0);
            Ok(())
        })?;
        Ok::<(), &'static str>(())
    });

    test_case!("display_vt_switch_represents_surface", {
        use crate::graphics::{FramebufferInfo, FB_FORMAT_BGR};
        #[repr(align(64))]
        struct Fb([u32; 16 * 16]);
        static mut FB: Fb = Fb([0; 16 * 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(FB.0) as u64 };
        let fb = FramebufferInfo {
            base_address: frame, size: 16 * 16 * 4, width: 16, height: 16,
            stride: 16, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
        };
        crate::graphics::with_test_console_renderer(fb, || -> Result<(), &'static str> {
            let _root = TestRoot::install(0);
            let va = super::map_surface(0, crate::arch::x64::vmm::active_root(), 0, 2, 2, 1)
                .map_err(|_| "map")?;
            crate::hal::safe::with_user_access(|| unsafe {
                core::ptr::write_volatile(va as *mut u32, 0x00FF0000);
            });
            super::present(0, None).map_err(|_| "present")?;
            test_eq!(unsafe { *((frame as *const u32).add(0)) }, 0x00FF0000);
            crate::input::switch_vt(1);
            test_eq!(unsafe { *((frame as *const u32).add(0)) }, 0);
            crate::input::switch_vt(0);
            test_eq!(unsafe { *((frame as *const u32).add(0)) }, 0x00FF0000);
            super::free_buffer(0, crate::arch::x64::vmm::active_root()).map_err(|_| "free")?;
            Ok(())
        })?;
        Ok::<(), &'static str>(())
    });

    test_case!("display_map_rejects_bad_format_and_oversize", {
        use crate::graphics::{FramebufferInfo, FB_FORMAT_BGR};
        use crate::syscall::{handler_ob_set_info, err_to_u64, Registers, SyscallError};
        #[repr(align(64))]
        struct Fb([u32; 16 * 16]);
        static mut FB: Fb = Fb([0; 16 * 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(FB.0) as u64 };
        let fb = FramebufferInfo {
            base_address: frame, size: 16 * 16 * 4, width: 16, height: 16,
            stride: 16, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
        };
        crate::graphics::with_test_console_renderer(fb, || -> Result<(), &'static str> {
            let _root = TestRoot::install(0);
            let handle = alloc_display_handle(3).map_err(|_| "display handle")?;
            let base = crate::arch::x64::paging::USER_BASE;
            let bad_fmt = super::DisplayMap { width: 2, height: 2, format: 2, _pad: 0 };
            user_write(base, unsafe {
                core::slice::from_raw_parts(&bad_fmt as *const _ as *const u8, 16)
            });
            test_eq!(
                handler_ob_set_info(Registers::new(43, handle.0 as u64, 74, base, 16, 0)),
                err_to_u64(SyscallError::Inval)
            );
            let huge = super::DisplayMap { width: 4096, height: 4096, format: 1, _pad: 0 };
            user_write(base, unsafe {
                core::slice::from_raw_parts(&huge as *const _ as *const u8, 16)
            });
            test_eq!(
                handler_ob_set_info(Registers::new(43, handle.0 as u64, 74, base, 16, 0)),
                err_to_u64(SyscallError::NoMem)
            );
            // Another PID's VT ownership rejects map with Busy.
            test_true!(crate::input::manager::claim_vt_graphics(0, 1));
            let ok = super::DisplayMap { width: 2, height: 2, format: 1, _pad: 0 };
            user_write(base, unsafe {
                core::slice::from_raw_parts(&ok as *const _ as *const u8, 16)
            });
            test_eq!(
                handler_ob_set_info(Registers::new(43, handle.0 as u64, 74, base, 16, 0)),
                err_to_u64(SyscallError::Busy)
            );
            test_true!(crate::input::manager::release_vt_graphics(0, 1));
            Ok(())
        })?;
        Ok::<(), &'static str>(())
    });

    test_case!("display_present_inactive_vt_is_noop", {
        use crate::graphics::{FramebufferInfo, FB_FORMAT_BGR};
        #[repr(align(64))]
        struct Fb([u32; 16 * 16]);
        static mut FB: Fb = Fb([0x0055AA33; 16 * 16]);
        let frame = unsafe { core::ptr::addr_of_mut!(FB.0) as u64 };
        let fb = FramebufferInfo {
            base_address: frame, size: 16 * 16 * 4, width: 16, height: 16,
            stride: 16, bpp: 32, format: FB_FORMAT_BGR, flags: 0, _reserved: [0; 5],
        };
        crate::graphics::with_test_console_renderer(fb, || -> Result<(), &'static str> {
            let _root = TestRoot::install(1);
            let va = super::map_surface(0, crate::arch::x64::vmm::active_root(), 1, 2, 2, 1)
                .map_err(|_| "map")?;
            crate::hal::safe::with_user_access(|| unsafe {
                core::ptr::write_volatile(va as *mut u32, 0x00FF0000);
            });
            // Active VT is not 1: present is a no-op.
            let r = super::present(0, None);
            test_true!(r.is_ok());
            let p0 = unsafe { *((frame as *const u32).add(0)) };
            test_eq!(p0, 0x0055AA33);
            test_true!(crate::input::manager::vt_mode(1) == crate::input::vt::VtMode::Graphics { owner_pid: 0 });
            super::free_buffer(0, crate::arch::x64::vmm::active_root()).map_err(|_| "free")?;
            Ok(())
        })?;
        Ok::<(), &'static str>(())
    });
}
