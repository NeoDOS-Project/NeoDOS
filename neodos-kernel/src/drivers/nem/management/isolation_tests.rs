use super::*;

// ── Tests ──

pub fn register_isolation_tests() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use crate::test_ne;

    test_case!("iso_constants_sanity", {
        test_eq!(DRIVER_ISO_BASE, 0x3000_0000);
        test_eq!(DRIVER_ISO_SIZE, 0x100_0000);
        test_eq!(DRIVER_ISO_END, 0x3100_0000);
        test_eq!(MAX_ISOLATED_DRIVERS, 16);
        test_eq!(DRIVER_SLOT_SIZE, 0x10_0000);
        test_eq!(MAX_DRIVER_SIZE, 0x10_0000);
    });

    test_case!("iso_region_bounds", {
        test_true!(is_in_isolated_region(DRIVER_ISO_BASE));
        test_true!(is_in_isolated_region(DRIVER_ISO_BASE + 0xFFF));
        test_true!(is_in_isolated_region(DRIVER_ISO_END - 1));
        test_eq!(is_in_isolated_region(DRIVER_ISO_BASE - 1), false);
        test_eq!(is_in_isolated_region(DRIVER_ISO_END), false);
        test_eq!(is_in_isolated_region(0x2000_0000), false);
        test_eq!(is_in_isolated_region(0x4000_0000), false);
    });

    test_case!("iso_allocate_free_slot", {
        test_true!(allocate_driver_slot(2042, 0x80000).is_some());
        let base = driver_base(2042).unwrap();
        test_true!((DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&base));
        test_true!(is_in_driver_region(base, 2042));
        test_true!(is_in_driver_region(base + 0x7FFFF, 2042));
        test_eq!(is_in_driver_region(base + 0x80000, 2042), false);

        // Allocate another slot
        test_true!(allocate_driver_slot(2043, 0x40000).is_some());
        let base2 = driver_base(2043).unwrap();
        test_true!((DRIVER_ISO_BASE..DRIVER_ISO_END).contains(&base2));
        test_ne!(base, base2);
        test_true!(is_in_driver_region(base2, 2043));

        // Free first slot
        free_driver_slot(2042);
        test_eq!(is_in_driver_region(base, 2042), false);
        test_true!(is_in_driver_region(base2, 2043));

        // Clean up
        free_driver_slot(2043);
    });

    test_case!("iso_driver_id_for_address", {
        let slot = allocate_driver_slot(2010, 0x10000);
        test_ne!(slot, None);
        let base = slot.unwrap();
        let r1 = driver_id_for_address(base);
        test_eq!(r1, Some(2010));
        let r2 = driver_id_for_address(base + 0xFFFF);
        test_eq!(r2, Some(2010));
        let r3 = driver_id_for_address(base + DRIVER_SLOT_SIZE);
        // Should be the next driver or none
        test_true!(r3 != Some(2010)); // not our driver
        free_driver_slot(2010);
    });

    test_case!("iso_set_driver_layout", {
        test_true!(allocate_driver_slot(2005, 0x100000).is_some());
        test_true!(set_driver_layout(2005, 0x4000, 0x2000, 0x8000, 0x1000));

        let region = ISOLATED_REGIONS.lock().iter().find(|r| r.in_use && r.driver_id == 2005).copied();
        test_ne!(region, None);
        let r = region.unwrap();
        test_eq!(r.text_size, 0x4000);
        test_eq!(r.rodata_size, 0x2000);
        test_eq!(r.data_size, 0x8000);
        test_eq!(r.bss_size, 0x1000);

        free_driver_slot(2005);
    });

    test_case!("iso_validate_ptr_driver_data", {
        test_true!(allocate_driver_slot(2007, 0x100000).is_some());
        set_driver_layout(2007, 0x4000, 0x2000, 0x8000, 0x1000);

        let base = driver_base(2007).unwrap();
        let data_start = base + 0x4000 + 0x2000; // text + rodata

        // Valid data pointer
        let data_ptr = data_start as *const u8;
        test_true!(validate_driver_ptr(data_ptr, 0x100, 2007, true).is_ok());

        // Read-only section (text) — writable check fails
        let text_ptr = base as *const u8;
        test_true!(validate_driver_ptr(text_ptr, 0x100, 2007, false).is_ok());
        test_true!(validate_driver_ptr(text_ptr, 0x100, 2007, true).is_err());

        // Null pointer
        test_true!(validate_driver_ptr(core::ptr::null(), 0x100, 2007, false).is_err());

        // Outside region (0x4000_0000 is beyond the identity-mapped 4 GB range and not allowed)
        let outside_ptr = 0x4000_0000 as *const u8;
        test_true!(validate_driver_ptr(outside_ptr, 0x100, 2007, false).is_err());

        free_driver_slot(2007);
    });

    test_case!("iso_validate_ptr_overflow", {
        test_true!(allocate_driver_slot(2008, 0x100000).is_some());
        let base = driver_base(2008).unwrap();
        // Pointer + size wraps around
        test_true!(validate_driver_ptr(
            (base + 0x100) as *const u8,
            usize::MAX,
            2008,
            false,
        ).is_err());
        free_driver_slot(2008);
    });

    test_case!("iso_driver_max_slots", {
        // Count already-used slots (boot drivers may occupy some slots)
        let used_before = ISOLATED_REGIONS.lock().iter().filter(|r| r.in_use).count();
        let available = MAX_ISOLATED_DRIVERS - used_before;
        let mut ids = alloc::vec::Vec::new();

        // Allocate all available slots
        for i in 0..available {
            let slot = allocate_driver_slot((i + 100) as u32, 0x10000);
            test_ne!(slot, None);
            ids.push((i + 100) as u32);
        }
        // No more slots available
        let full = allocate_driver_slot(200, 0x10000);
        test_eq!(full, None);

        // Free all allocated
        for &id in ids.iter() {
            free_driver_slot(id);
        }
        // Should be able to allocate again
        let slot = allocate_driver_slot(201, 0x10000);
        test_ne!(slot, None);
        free_driver_slot(201);
    });

    test_case!("iso_validate_str_ptr", {
        test_true!(allocate_driver_slot(2009, 0x100000).is_some());
        let base = driver_base(2009).unwrap();

        // Allocate a page in the data region and write a string
        let data_page = base + 0x6000;
        test_true!(alloc_isolated_page(data_page, 0x2).is_some()); // RW

        let s = b"Hello\0";
        unsafe {
            core::ptr::copy_nonoverlapping(s.as_ptr(), data_page as *mut u8, s.len());
        }
        let result = validate_driver_str_ptr(data_page as *const u8, 2009);
        test_true!(result.is_ok());
        test_eq!(result.unwrap(), 5);

        // Null pointer
        test_true!(validate_driver_str_ptr(core::ptr::null(), 2009).is_err());

        free_driver_slot(2009);
    });

    test_case!("iso_page_lifecycle_wx_and_quarantine", {
        let slot = allocate_driver_slot(2060, 0x100000).expect("slot");
        let page = slot + 0x2000;
        let phys = alloc_isolated_page(page, 0x2).expect("isolated page");
        test_true!(phys != 0);
        // Isolated pages are backed by buddy frames outside the reserved
        // DRIVER_ISO physical window.
        test_true!(phys < DRIVER_ISO_BASE || phys >= DRIVER_ISO_END);
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(pte.flags().contains(PageTableFlags::PRESENT));
        test_true!(pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        // Duplicate allocation on a live VA must not overwrite/leak.
        test_eq!(alloc_isolated_page(page, 0x2), None);
        // W^X transitions use the safe mapping path.
        test_true!(set_rx_permissions(page, PAGE_4K));
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(pte.flags().contains(PageTableFlags::PRESENT));
        test_true!(!pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(!pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        test_true!(set_ro_permissions(page, PAGE_4K));
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(!pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        test_true!(set_rw_permissions(page, PAGE_4K));
        let pte = hal::walk_ptes_4k(page).expect("pte");
        test_true!(pte.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(pte.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        test_true!(free_driver_slot_at(slot));
        test_eq!(driver_base(2060), None);
        test_true!(hal::walk_ptes_4k(page).map(|e| !e.flags().contains(PageTableFlags::PRESENT)).unwrap_or(true));
        test_eq!(free_driver_slot_at(slot), false);
    });

    test_case!("iso_mode_for_category", {
        test_eq!(isolation_mode_for_category(crate::nem::DriverCategory::Boot), IsolationMode::Basic);
        test_eq!(isolation_mode_for_category(crate::nem::DriverCategory::System), IsolationMode::Basic);
        test_eq!(isolation_mode_for_category(crate::nem::DriverCategory::Demand), IsolationMode::Sandbox);
    });

    test_case!("iso_mode_str", {
        test_eq!(isolation_mode_str(IsolationMode::None), "NONE");
        test_eq!(isolation_mode_str(IsolationMode::Basic), "BASIC");
        test_eq!(isolation_mode_str(IsolationMode::Sandbox), "SANDBOX");
    });

    test_case!("iso_fault_violation_marks_sandbox_driver_faulted", {
        use crate::drivers::driver_runtime::{self, DriverState};
        let id = driver_runtime::register_driver_ext(
            "ISO1008", crate::nem::NemDriverType::Null, 1, 0, 1, 1, 1,
            crate::nem::DriverCategory::Demand,
        ).expect("register");
        let base = allocate_driver_slot(id, 0x4000).expect("slot");
        test_true!(set_driver_layout_at(base, 0x1000, 0x1000, 0x2000, 0));
        test_true!(alloc_isolated_page(base, 0x2).is_some());
        test_true!(set_rx_permissions(base, PAGE_4K));
        unsafe { crate::drivers::nem::driver::set_current_driver(id); }
        let handled = handle_isolated_page_fault(base, false, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        test_eq!(handled, false);
        let drv = driver_runtime::get_driver(id).expect("driver");
        test_eq!(drv.state, DriverState::Faulted);
        test_eq!(drv.last_error, driver_runtime::ERR_POLICY_VIOLATION);
        test_true!(free_driver_slot_at(base));
        driver_runtime::DRIVER_RUNTIME.lock().remove(id);
    });

    test_case!("iso_fault_violation_uses_real_driver_category", {
        use crate::drivers::driver_runtime::{self, DriverState};
        let id = driver_runtime::register_driver_ext(
            "ISO1008S", crate::nem::NemDriverType::Null, 1, 0, 1, 1, 1,
            crate::nem::DriverCategory::System,
        ).expect("register");
        let base = allocate_driver_slot(id, 0x4000).expect("slot");
        test_true!(set_driver_layout_at(base, 0x1000, 0x1000, 0x2000, 0));
        test_true!(alloc_isolated_page(base, 0x2).is_some());
        test_true!(set_rx_permissions(base, PAGE_4K));
        unsafe { crate::drivers::nem::driver::set_current_driver(id); }
        let handled = handle_isolated_page_fault(base, false, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        test_eq!(handled, false);
        let drv = driver_runtime::get_driver(id).expect("driver");
        test_ne!(drv.state, DriverState::Faulted);
        test_eq!(drv.last_error, driver_runtime::ERR_NONE);
        test_true!(free_driver_slot_at(base));
        driver_runtime::DRIVER_RUNTIME.lock().remove(id);
    });

    test_case!("iso_fault_outside_slot_marks_sandbox_driver_faulted", {
        use crate::drivers::driver_runtime::{self, DriverState};
        let id = driver_runtime::register_driver_ext(
            "ISO1008C", crate::nem::NemDriverType::Null, 1, 0, 1, 1, 1,
            crate::nem::DriverCategory::Demand,
        ).expect("register");
        let base = allocate_driver_slot(id, 0x2000).expect("slot");
        unsafe { crate::drivers::nem::driver::set_current_driver(id); }
        // Adjacent slot/guard page is outside this driver's region.
        let handled = handle_isolated_page_fault(base + 0x5000, false, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        test_eq!(handled, false);
        let drv = driver_runtime::get_driver(id).expect("driver");
        test_eq!(drv.state, DriverState::Faulted);
        test_eq!(drv.last_error, driver_runtime::ERR_POLICY_VIOLATION);
        test_true!(free_driver_slot_at(base));
        driver_runtime::DRIVER_RUNTIME.lock().remove(id);
    });

    test_case!("iso_fault_demand_alloc_recovers", {
        use crate::drivers::driver_runtime::{self, DriverState};
        let id = driver_runtime::register_driver_ext(
            "ISO1008D", crate::nem::NemDriverType::Null, 1, 0, 1, 1, 1,
            crate::nem::DriverCategory::Demand,
        ).expect("register");
        let base = allocate_driver_slot(id, 0x4000).expect("slot");
        test_true!(set_driver_layout_at(base, 0x1000, 0x1000, 0x2000, 0));
        let data_page = base + 0x2000;
        unsafe { crate::drivers::nem::driver::set_current_driver(id); }
        let handled = handle_isolated_page_fault(data_page, false, true);
        unsafe { crate::drivers::nem::driver::clear_current_driver(); }
        test_true!(handled);
        let pte = hal::walk_ptes_4k(data_page).expect("demand pte");
        test_true!(pte.flags().contains(PageTableFlags::PRESENT));
        test_true!(pte.flags().contains(PageTableFlags::WRITABLE));
        let drv = driver_runtime::get_driver(id).expect("driver");
        test_ne!(drv.state, DriverState::Faulted);
        test_true!(free_driver_slot_at(base));
        driver_runtime::DRIVER_RUNTIME.lock().remove(id);
    });
}
