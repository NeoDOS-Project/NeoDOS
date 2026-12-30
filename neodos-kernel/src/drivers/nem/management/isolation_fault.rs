use super::*;

/// Mark the faulting driver `Faulted` when its real isolation mode is
/// `Sandbox` (DEMAND category). Uses the driver's runtime category rather than
/// assuming Demand (#1008).
fn mark_sandbox_violation(driver_id: u32, virt: u64) -> bool {
    let category = match crate::drivers::driver_runtime::get_driver(driver_id) {
        Some(drv) => drv.category,
        None => return false,
    };
    if isolation_mode_for_category(category) != IsolationMode::Sandbox {
        return false;
    }
    kwarn!(LogSubsys::Isolation,
        "sandbox violation @ 0x{:x}: marking driver {} FAULTED", virt, driver_id);
    crate::drivers::driver_runtime::DRIVER_RUNTIME.lock()
        .set_error(driver_id, crate::drivers::driver_runtime::ERR_POLICY_VIOLATION, true);
    true
}

/// Handle a page fault in the isolated region (called from the x64 page-fault
/// handler for Ring-0 faults inside `DRIVER_ISO_BASE..DRIVER_ISO_END`).
///
/// Returns `true` only when the fault was recovered by demand-mapping a page
/// in the owning driver's slot. A protection/ownership violation marks the
/// offending Sandbox driver `Faulted` and returns `false`: the handler cannot
/// safely resume the faulting instruction, so the caller still treats it as a
/// fatal Ring-0 fault after the driver state has been recorded.
pub fn handle_isolated_page_fault(virt: u64, user: bool, _write: bool) -> bool {
    if user || !is_in_isolated_region(virt) {
        return false;
    }

    let faulting = crate::drivers::nem::driver::current_driver_id();
    let owner = driver_id_for_address(virt);
    let offending = if faulting != 0 { faulting } else { owner.unwrap_or(0) };

    let owner_id = match owner {
        Some(id) => id,
        None => {
            kinfo!(LogSubsys::Isolation,
                "Page fault in isolated region at 0x{:x} — no owning driver (faulting={})",
                virt, offending);
            if offending != 0 {
                let _ = mark_sandbox_violation(offending, virt);
            }
            return false;
        }
    };

    // Cross-slot access: the faulting driver touched another driver's slot.
    if faulting != 0 && faulting != owner_id {
        kwarn!(LogSubsys::Isolation,
            "Cross-slot access @ 0x{:x}: driver {} touched slot of driver {}",
            virt, faulting, owner_id);
        let _ = mark_sandbox_violation(faulting, virt);
        return false;
    }

    let aligned = virt & !(PAGE_4K - 1);

    // If the page is not yet allocated, this is an on-demand allocation
    // for a legitimate driver access (code fetch or data access).
    if hal::walk_ptes_4k(aligned).is_none() ||
        !hal::walk_ptes_4k(aligned).unwrap().flags().contains(PageTableFlags::PRESENT)
    {
        // Check which section this address falls in
        let is_code = ISOLATED_REGIONS.lock().iter().any(|r| {
            r.in_use && r.driver_id == owner_id
                && aligned >= r.base
                && aligned < r.base + r.text_size
        });

        let flags = if is_code { 0x0 } else { 0x2 }; // RX for code, RW for data
        match alloc_isolated_page(aligned, flags) {
            Some(phys) => {
                kinfo!(LogSubsys::Isolation, "demand-alloc isolated 4K @ 0x{:x} → phys 0x{:x} (driver {}, {})", aligned, phys, owner_id, if is_code { "code" } else { "data" }
                );
                true
            }
            None => {
                kerror!(LogSubsys::Isolation, "OOM allocating isolated page @ 0x{:x}", aligned);
                false
            }
        }
    } else {
        // Page is present but access was denied (e.g., write to RX page)
        kwarn!(LogSubsys::Isolation, "Access violation in isolated region @ 0x{:x} (driver {})", aligned, owner_id
        );

        // Use the real driver category: only Sandbox (DEMAND) faults mark it
        // FAULTED; Basic/System faults remain fatal without poisoning state.
        let _ = mark_sandbox_violation(offending, aligned);
        false
    }
}
