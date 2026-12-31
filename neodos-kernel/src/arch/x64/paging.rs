use x86_64::structures::paging::{PageTable, PageTableFlags};
use x86_64::structures::paging::page_table::PageTableEntry;
use x86_64::PhysAddr;
use crate::scheduler::MmapRegion;
use super::vmm::{self, PTE_PRESENT, PTE_WRITABLE, PTE_USER, PTE_PWT, PTE_PCD, PTE_NX,
    PTE_SW_OWNED, PTE_SW_SHARED, PTE_ADDR_MASK};

// ── Process address-space management ─────────────────────────────────────

/// NXL shared-library window constants (shared with the loader).
pub const NXL_REGION_BASE: u64 = 0x1e00_0000;
pub const NXL_REGION_SIZE: u64 = 0x20_0000;

#[inline]
fn hw_flags_from_hal(flags: u64) -> u64 {
    let mut raw = PTE_PRESENT;
    if flags & 0x2 != 0 { raw |= PTE_WRITABLE; }
    if flags & 0x4 != 0 { raw |= PTE_USER; }
    if flags & 0x8 != 0 { raw |= PTE_PWT; }
    if flags & 0x10 != 0 { raw |= PTE_PCD; }
    if flags & (1u64 << 63) != 0 { raw |= PTE_NX; }
    raw
}

/// Map a physical frame into the currently active Ring-3 address space.
/// Called by the HAL `map_page` for addresses in private user ranges.
pub fn map_user_page_active(phys: u64, virt: u64, flags: u64) -> i32 {
    let root = vmm::active_root();
    let raw = hw_flags_from_hal(flags) | PTE_SW_OWNED;
    if vmm::map_user_leaf_in_root(root, virt, phys, raw).is_ok() { 0 } else { -1 }
}

/// Explicit user mapping into an arbitrary address space root.
/// `owned` frames are released with the address space; `shared` immutable
/// library frames are skipped during teardown.
pub fn map_user_page_in_root(root: u64, phys: u64, virt: u64, flags: u64, owned: bool, shared: bool) -> Result<(), ()> {
    let mut raw = hw_flags_from_hal(flags) | PTE_USER;
    if shared {
        raw |= PTE_SW_SHARED;
    } else if owned {
        raw |= PTE_SW_OWNED;
    }
    vmm::map_user_leaf_in_root(root, virt, phys, raw)
}

/// Map a kernel/MMIO/driver physical frame.  The kernel root is authoritative;
/// split PT pages are shared with every process root, so the PTE update is
/// immediately visible in all address spaces.
pub fn map_kernel_page(phys: u64, virt: u64, flags: u64) -> i32 {
    let kroot = kernel_pml4();
    if kroot == 0 {
        return -1;
    }
    let raw = hw_flags_from_hal(flags) & !(PTE_SW_OWNED | PTE_SW_SHARED);
    let old = {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let pte = match vmm::walk_pte_in_root(kroot, virt) {
            Some(pte) => pte,
            None => return -1,
        };
        let old = unsafe { core::ptr::read_volatile(pte as *const _ as *const u64) };
        let new = (phys & PTE_ADDR_MASK) | raw;
        if new == old {
            return 0;
        }
        pte.set_addr(PhysAddr::new(phys), PageTableFlags::from_bits_truncate(raw));
        old
    };
    crate::hal::flush_tlb(virt);
    // Present -> present (or flag change) may have a cached translation on
    // other CPUs.  Absent -> present needs no remote invalidation: hardware
    // cannot have cached a valid translation for an absent leaf.
    if old & PTE_PRESENT != 0 {
        let new_raw = (phys & PTE_ADDR_MASK) | raw;
        let mask = build_tlb_target_mask();
        if mask != 0 {
            if crate::arch::x64::ipi::tlb_shootdown(virt, virt + PAGE_4K, mask).is_err() {
                // Roll back only if the entry is still exactly our publication;
                // never clobber a concurrent modification (#943 C1).
                let restored = {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    if let Some(pte) = vmm::walk_pte_in_root(kroot, virt) {
                        let ptr = pte as *const _ as *mut u64;
                        let cur = unsafe { core::ptr::read_volatile(ptr) };
                        if vmm::leaf_entry_matches(cur, new_raw) {
                            let restored = vmm::leaf_entry_restore(old, cur);
                            unsafe { core::ptr::write_volatile(ptr, restored); }
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                crate::hal::flush_tlb(virt);
                if restored {
                    let _ = crate::arch::x64::ipi::tlb_shootdown(
                        virt, virt + PAGE_4K, build_tlb_target_mask(),
                    );
                }
                kwarn!(crate::log::LogSubsys::Memory,
                    "map_kernel_page shootdown timeout virt=0x{:x}; rollback_restored={}",
                    virt, restored);
                return -1;
            }
        }
    }
    0
}

/// Clear a kernel PTE in the authoritative kernel root and invalidate remote
/// translations that share the split page table.
pub fn unmap_kernel_page(virt: u64) -> i32 {
    let kroot = kernel_pml4();
    if kroot == 0 {
        return -1;
    }
    let old = {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let pte = match vmm::walk_pte_in_root(kroot, virt) {
            Some(pte) => pte,
            None => return -1,
        };
        let old = unsafe { core::ptr::read_volatile(pte as *const _ as *const u64) };
        if old & PTE_PRESENT == 0 {
            return -1;
        }
        pte.set_unused();
        old
    };
    crate::hal::flush_tlb(virt);
    let mask = build_tlb_target_mask();
    if mask != 0 {
        if crate::arch::x64::ipi::tlb_shootdown(virt, virt + PAGE_4K, mask).is_err() {
            // A timed-out unmap must not report success: restore the valid
            // mapping only if the entry is still empty; a concurrent mapping
            // that owns the entry now must not be clobbered (#943 C1).
            let restored = {
                let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                if let Some(pte) = vmm::walk_pte_in_root(kroot, virt) {
                    let ptr = pte as *const _ as *mut u64;
                    let cur = unsafe { core::ptr::read_volatile(ptr) };
                    if cur & PTE_PRESENT == 0 {
                        let restored = vmm::leaf_entry_restore(old, cur);
                        unsafe { core::ptr::write_volatile(ptr, restored); }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            crate::hal::flush_tlb(virt);
            if restored {
                let _ = crate::arch::x64::ipi::tlb_shootdown(
                    virt, virt + PAGE_4K, build_tlb_target_mask(),
                );
            }
            kwarn!(crate::log::LogSubsys::Memory,
                "unmap_kernel_page shootdown timeout virt=0x{:x}; restored={}",
                virt, restored);
            return -1;
        }
    }
    0
}

/// Allocate a private PML4 root for a Ring-3 process.
///
/// The private hierarchy covers 0..2 GiB in two owned PD pages:
/// * PD0 has private PTs for the low 2 MiB (TEB), the user window, all heap
///   slots and the NXL window; other entries are copied from the kernel PD.
/// * PD1 has private PTs for the mmap window; other entries are copied.
/// PDPT entries 2/3 (2..4 GiB kernel identity) and PML4 entries >0 are shared
/// from the kernel root.  All kernel mappings are supervisor-only.
pub fn create_address_space() -> Option<u64> {
    let kroot = kernel_pml4();
    if kroot == 0 {
        return None;
    }

    // Ensure the kernel low 2 MiB has a 4 KiB PT so it can be cloned with a
    // private TEB entry.
    if split_kernel_2mb_page(0).is_err() {
        return None;
    }

    let root = vmm::alloc_zero_table()?;
    let pdpt = match vmm::alloc_zero_table() {
        Some(p) => p,
        None => { vmm::free_table(root); return None; }
    };
    let pd0 = match vmm::alloc_zero_table() {
        Some(p) => p,
        None => { vmm::free_table(pdpt); vmm::free_table(root); return None; }
    };
    let pd1 = match vmm::alloc_zero_table() {
        Some(p) => p,
        None => { vmm::free_table(pd0); vmm::free_table(pdpt); vmm::free_table(root); return None; }
    };

    // Serialize table cloning with kernel-PDE propagation.  If another CPU
    // splits a kernel 2 MiB page while we copy, it either updates the kernel
    // root before this lock (so we clone the split entry) or blocks in
    // propagate_kernel_pde until the root is registered and then updates it.
    let mut roots = vmm::lock_roots();

    // Copy shared upper-level kernel entries (PML4[1..], including high MMIO).
    unsafe {
        for i in 1..512usize {
            let e = vmm::read_raw(kroot, i);
            vmm::write_raw(root, i, e);
        }
        core::ptr::write_bytes(pdpt as *mut u8, 0, PAGE_4K as usize);
        core::ptr::write_bytes(pd0 as *mut u8, 0, PAGE_4K as usize);
        core::ptr::write_bytes(pd1 as *mut u8, 0, PAGE_4K as usize);

        let kpml4e0 = vmm::read_raw(kroot, 0);
        let kpml4_flags = kpml4e0 & !PTE_ADDR_MASK;
        vmm::write_raw(root, 0, vmm::make_entry(pdpt, kpml4_flags | PTE_PRESENT));

        let kpdpt = vmm::entry_addr(kpml4e0);
        for i in 0..512usize {
            let e = vmm::read_raw(kpdpt, i);
            if i == 0 || i == 1 {
                let target = if i == 0 { pd0 } else { pd1 };
                vmm::write_raw(pdpt, i, vmm::make_entry(target, vmm::dir_flags()));
            } else {
                // Kernel-only upper PDPT entries (2..4 GiB) stay shared; strip
                // the user bit from the directory entry defensively.
                vmm::write_raw(pdpt, i, e & !PTE_USER);
            }
        }

        // Clone kernel PD0/PD1 entries, zeroing every private 2 MiB range.
        let kpd0 = vmm::read_raw(kpdpt, 0);
        let kpd1 = vmm::read_raw(kpdpt, 1);
        if !vmm::entry_present(kpd0) || !vmm::entry_present(kpd1)
            || kpd0 & vmm::PTE_HUGE != 0 || kpd1 & vmm::PTE_HUGE != 0
        {
            vmm::free_table(pd1); vmm::free_table(pd0); vmm::free_table(pdpt); vmm::free_table(root);
            return None;
        }
        let kpd0_phys = vmm::entry_addr(kpd0);
        let kpd1_phys = vmm::entry_addr(kpd1);
        for i in 0..512usize {
            let addr0 = i as u64 * HUGE_PAGE_SIZE;
            let addr1 = 512 * HUGE_PAGE_SIZE + i as u64 * HUGE_PAGE_SIZE;
            let e0 = vmm::read_raw(kpd0_phys, i);
            let e1 = vmm::read_raw(kpd1_phys, i);
            if !vmm::is_private_2mb_page(addr0) {
                vmm::write_raw(pd0, i, e0);
            }
            if !vmm::is_private_2mb_page(addr1) {
                // User window/heap/NXL have no entries in the 1..2 GiB PD,
                // but mmap is private there.
                vmm::write_raw(pd1, i, e1);
            }
        }

        // Clone the low 2 MiB PT so kernel low memory looks identical but the
        // TEB virtual page (0x7000) is private to this process.
        let kpde0 = vmm::read_raw(kpd0_phys, 0);
        if !vmm::entry_present(kpde0) || kpde0 & vmm::PTE_HUGE != 0 {
            vmm::free_table(pd1); vmm::free_table(pd0); vmm::free_table(pdpt); vmm::free_table(root);
            return None;
        }
        let kpt0 = vmm::entry_addr(kpde0);
        let low_pt = match vmm::alloc_zero_table() {
            Some(p) => p,
            None => { vmm::free_table(pd1); vmm::free_table(pd0); vmm::free_table(pdpt); vmm::free_table(root); return None; }
        };
        for i in 0..512usize {
            // 0x7000 (index 7) is the per-process TEB: never inherit the
            // kernel's global mapping.
            if i != 7 {
                let e = vmm::read_raw(kpt0, i);
                vmm::write_raw(low_pt, i, e & !(PTE_SW_OWNED | PTE_SW_SHARED));
            }
        }
        // PDE for the low 2 MiB must allow user access so the TEB leaf works.
        let low_pde_flags = (kpde0 & !(PTE_ADDR_MASK | vmm::PTE_HUGE))
            | PTE_PRESENT | PTE_WRITABLE | PTE_USER;
        vmm::write_raw(pd0, 0, vmm::make_entry(low_pt, low_pde_flags));
    }

    if !vmm::register_root_locked(&mut *roots, root) {
        // OOM growing the registry: tear down all just-built private tables
        // while still holding the roots lock (no CPU can observe this root).
        unsafe {
            let pde0 = vmm::read_raw(pd0, 0);
            if vmm::entry_present(pde0) && pde0 & vmm::PTE_HUGE == 0 {
                vmm::free_table(vmm::entry_addr(pde0));
            }
        }
        vmm::free_table(pd1); vmm::free_table(pd0); vmm::free_table(pdpt);
        drop(roots);
        vmm::free_table(root);
        return None;
    }
    Some(root)
}

/// Tear down a process address space and return all owned frames/tables to
/// the buddy allocator.  Must only be called after every CPU has left `root`
/// (the scheduler zombie path guarantees this before recycling).
pub fn destroy_address_space(root: u64) -> bool {
    let root = root & PTE_ADDR_MASK;
    if root == 0 || root == kernel_pml4() {
        return false;
    }
    // Serialize with unmap_owned_range_in_root/map_user_leaf_in_root so no CPU
    // can be walking or modifying these page tables while they are freed
    // (#943 C7).
    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
    if vmm::is_root_active(root) || vmm::active_root() == root {
        // A CPU still has this root installed: defer, never free live tables.
        return false;
    }
    if !vmm::root_is_registered(root) {
        return false;
    }
    vmm::unregister_root(root);

    unsafe {
        let pml4e0 = vmm::read_raw(root, 0);
        if !vmm::entry_present(pml4e0) {
            vmm::free_table(root);
            return true;
        }
        let pdpt = vmm::entry_addr(pml4e0);
        for pdpt_idx in 0..2usize {
            let pe = vmm::read_raw(pdpt, pdpt_idx);
            if !vmm::entry_present(pe) || pe & vmm::PTE_HUGE != 0 {
                continue;
            }
            let pd = vmm::entry_addr(pe);
            for i in 0..512usize {
                let addr2m = ((pdpt_idx as u64) << 30) + (i as u64) * HUGE_PAGE_SIZE;
                if !vmm::is_private_2mb_page(addr2m) {
                    continue;
                }
                let pde = vmm::read_raw(pd, i);
                if !vmm::entry_present(pde) || pde & vmm::PTE_HUGE != 0 {
                    continue;
                }
                let pt = vmm::entry_addr(pde);
                for l in 0..512usize {
                    let leaf = vmm::read_raw(pt, l);
                    if !vmm::entry_present(leaf) {
                        continue;
                    }
                    if leaf & PTE_SW_OWNED != 0 && leaf & PTE_SW_SHARED == 0 {
                        crate::hal::free_page(vmm::entry_addr(leaf) as *mut u8);
                    }
                }
                vmm::free_table(pt);
            }
            vmm::free_table(pd);
        }
        vmm::free_table(pdpt);
        vmm::free_table(root);
    }
    true
}

/// Unmap and free every owned leaf in `[start, end)` of an explicit root.
/// Used to roll back an unpublished/failed kernel template slot; it must not
/// be used for a root that is still installed (use scheduled teardown).
pub fn release_owned_pages_in_root(root: u64, start: u64, end: u64) -> u32 {
    let root = root & PTE_ADDR_MASK;
    if root == 0 {
        return 0;
    }
    let start = start & !(PAGE_4K - 1);
    let end = (end.saturating_add(PAGE_4K - 1)) & !(PAGE_4K - 1);
    let mut cleared: alloc::vec::Vec<(u64, u64)> = alloc::vec::Vec::new();
    {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let mut page = start;
        while page < end {
            if let Some(entry) = vmm::walk_pte_in_root(root, page) {
                let raw = unsafe {
                    core::ptr::read_volatile(entry as *const _ as *const u64)
                };
                if raw & PTE_PRESENT != 0
                    && raw & PTE_SW_OWNED != 0
                    && raw & PTE_SW_SHARED == 0
                {
                    if cleared.try_reserve(1).is_err() {
                        // OOM in recovery: stop clearing further PTEs so the
                        // remaining owned frames stay mapped/leaked, never
                        // silently lost or double-freed.
                        kwarn!(crate::log::LogSubsys::Memory,
                            "release_owned_pages_in_root: OOM recording page 0x{:x}; stopping",
                            page);
                        break;
                    }
                    entry.set_unused();
                    cleared.push((page, vmm::entry_addr(raw)));
                }
            }
            page += PAGE_4K;
        }
    }
    if cleared.is_empty() {
        return 0;
    }
    // Invalidate remote translations before returning frames to the buddy
    // allocator; a timeout quarantines them instead of freeing (#943 C11).
    let mask = build_tlb_target_mask();
    let ok = crate::arch::x64::ipi::tlb_shootdown(start, end, mask).is_ok();
    if !ok {
        kwarn!(crate::log::LogSubsys::Memory,
            "release_owned_pages_in_root shootdown timeout 0x{:x}..0x{:x}; {} frame(s) quarantined",
            start, end, cleared.len());
    }
    let count = cleared.len() as u32;
    for (page, phys) in cleared {
        crate::hal::flush_tlb(page);
        if ok {
            crate::hal::free_page(phys as *mut u8);
        } else {
            defer_free_frame(page, page + PAGE_4K, phys);
        }
    }
    count
}

/// Map a fresh, zeroed owned frame at `virt` in an explicit root.
pub fn map_fresh_user_page_in_root(root: u64, virt: u64, flags: u64) -> Option<u64> {
    let phys = crate::hal::alloc_page();
    if phys.is_null() {
        return None;
    }
    let phys = phys as u64;
    unsafe { core::ptr::write_bytes(phys as *mut u8, 0, PAGE_4K as usize); }
    if map_user_page_in_root(root, phys, virt, flags, true, false).is_err() {
        crate::hal::free_page(phys as *mut u8);
        return None;
    }
    Some(phys)
}

/// Apply final W^X flags to a page already mapped in `root`, preserving its
/// software ownership bits.
pub fn protect_user_page_in_root(root: u64, virt: u64, writable: bool, executable: bool) -> bool {
    let mut flags = PTE_PRESENT | PTE_USER;
    if writable {
        flags |= PTE_WRITABLE;
    }
    // Defense in depth: a writable page is never executable.  Explicit-root
    // ELF/NXL loading rejects mixed W/X pages before reaching this helper.
    if (!executable || writable) && crate::arch::x64::features::nx_enabled() {
        flags |= PTE_NX;
    }
    vmm::update_leaf_flags_in_root(root, virt, flags)
}

/// Map and zero a process's user stack (`USER_STACK_SIZE`, minus the guard
/// page) in `root`, leaving a one-page non-present guard hole at its base.
/// The stack lives in its dedicated top-of-window region (`USER_STACK_BASE..
/// USER_STACK_TOP`), decoupled from the dynamic code/data range; the guard
/// catches overflow before it reaches code or the thread-stack arena.
pub fn map_user_stack_in_root(root: u64, stack_top: u64) -> bool {
    if stack_top < USER_STACK_SIZE || stack_top & (PAGE_4K - 1) != 0 {
        return false;
    }
    let start = stack_top - USER_STACK_SIZE;
    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    let mut page = start + PAGE_4K; // guard page at `start` stays unmapped
    while page < stack_top {
        if map_fresh_user_page_in_root(root, page, 0x6 | nx).is_none() {
            return false;
        }
        page += PAGE_4K;
    }
    true
}

/// Legacy per-process arguments page at the fixed `0x41F000` address.
pub fn map_user_args_page_in_root(root: u64) -> bool {
    const ARGS_ADDR: u64 = 0x41F000;
    let page = ARGS_ADDR & !(PAGE_4K - 1);
    if let Some(raw) = vmm::walk_pte_raw_in_root(root, page) {
        if raw & PTE_PRESENT != 0 {
            return true;
        }
    }
    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    map_fresh_user_page_in_root(root, page, 0x6 | nx).is_some()
}

/// Update the TEB header fields after a process has been assigned its PID/TID.
pub fn set_teb_identity_in_root(root: u64, pid: u32, tid: u32) -> bool {
    const TEB_VADDR: u64 = 0x7000;
    let raw = match vmm::walk_pte_raw_in_root(root, TEB_VADDR) {
        Some(e) => e,
        None => return false,
    };
    if raw & PTE_PRESENT == 0 || raw & PTE_SW_OWNED == 0 {
        return false;
    }
    let phys = vmm::entry_addr(raw);
    unsafe {
        *(phys as *mut u64) = TEB_VADDR;
        *((phys + 8) as *mut u32) = pid;
        *((phys + 12) as *mut u32) = tid;
    }
    true
}

/// Allocate and install a private TEB page at 0x7000 in `root`.
pub fn setup_teb_in_root(root: u64, pid: u32, tid: u32) -> bool {
    const TEB_VADDR: u64 = 0x7000;
    let _fault = FAULT_LOCK.lock();
    let existing = vmm::walk_pte_raw_in_root(root, TEB_VADDR).unwrap_or(0);
    if existing & PTE_PRESENT != 0 && existing & PTE_SW_OWNED != 0 {
        return true;
    }
    let phys = crate::hal::alloc_page();
    if phys.is_null() {
        return false;
    }
    let phys = phys as u64;
    unsafe {
        core::ptr::write_bytes(phys as *mut u8, 0, PAGE_4K as usize);
        // TEB layout: teb_self @0, pid @8, tid @12.
        *(phys as *mut u64) = TEB_VADDR;
        *((phys + 8) as *mut u32) = pid;
        *((phys + 12) as *mut u32) = tid;
    }
    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    // PRESENT | WRITABLE | USER_ACCESSIBLE | NX
    if map_user_page_in_root(root, phys, TEB_VADDR, 0x6 | nx, true, false).is_err() {
        crate::hal::free_page(phys as *mut u8);
        return false;
    }
    true
}

// ── TLB shootdown helpers ────────────────────────────────────────────────

/// Compute the set of CPUs that may hold stale TLB entries for a freed user
/// page: every online CPU except `my_cpu`.
///
/// Pure and lock-free by construction, and it MUST stay that way. The
/// page-free paths (`heap_free_range`, `mmap_free_range`) are invoked from
/// `terminate_current` / `recycle_terminated`, which already hold the global
/// `SCHEDULER` spinlock. The previous implementation queried the scheduler
/// here, re-acquiring that non-reentrant lock and self-deadlocking the exiting
/// CPU; on SMP>1 every other CPU then wedged spinning on the same lock with
/// interrupts disabled (#331 "shell never returns / parent stuck in OB_WAIT").
///
/// Scoping the mask to the scheduler's current threads was also incomplete: a
/// CPU that ran the process earlier still caches its page even if it now runs
/// an unrelated (or idle) thread. This kernel uses a single shared address
/// space (one CR3) with the user window mapped on every CPU, so all online
/// CPUs are targeted. A spurious remote invalidation is harmless.
#[inline]
fn tlb_target_mask(my_cpu: usize, online: u64) -> u64 {
    if online == 0 || my_cpu >= 64 {
        return 0;
    }
    online & !(1u64 << my_cpu)
}

/// Build a CPU bitmask of all operational CPUs that might have user pages
/// cached in TLB.  Built from `ONLINE_MASK` (not a contiguous count), so a
/// missing middle CPU never shifts or invents target IDs; lock-free because
/// callers may already hold the scheduler lock (#331/#950).
fn build_tlb_target_mask() -> u64 {
    let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    tlb_target_mask(my_cpu, crate::arch::x64::cpu_local::online_mask())
}

/// Frames whose TLB shootdown timed out: never returned to the buddy until a
/// later successful global invalidation confirms the stale translation is gone.
struct PendingFree {
    start: u64,
    end: u64,
    phys: u64,
    /// True for an owned page-table frame (must be unmarked before free),
    /// false for a leaf data frame.
    is_table: bool,
}

static PENDING_FREES: crate::hal::x64::irql::IfMutex<alloc::vec::Vec<PendingFree>> =
    crate::hal::x64::irql::IfMutex::new(alloc::vec::Vec::new());
static PENDING_FREE_DROPS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

pub fn pending_free_drop_count() -> u64 {
    PENDING_FREE_DROPS.load(core::sync::atomic::Ordering::Relaxed)
}

/// Serializes check-then-map for demand-paged user pages so two CPUs faulting
/// on the same page cannot allocate two frames and overwrite one PTE (#943 C4).
pub static FAULT_LOCK: crate::hal::x64::irql::IfMutex<()> =
    crate::hal::x64::irql::IfMutex::new(());

/// Number of frames currently quarantined after a failed shootdown.
pub fn pending_free_count() -> usize {
    PENDING_FREES.lock().len()
}

fn defer_free_entry(start: u64, end: u64, phys: u64, is_table: bool) {
    let mut guard = PENDING_FREES.lock();
    if guard.try_reserve(1).is_ok() {
        guard.push(PendingFree { start, end, phys, is_table });
    } else {
        // Allocation failure: leaking the quarantined frame is safer than
        // returning it to the buddy allocator while a stale TLB may exist.
        PENDING_FREE_DROPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        kwarn!(crate::log::LogSubsys::Memory,
            "pending-free table full; frame 0x{:x} kept quarantined until reboot", phys);
    }
}

fn defer_free_frame(start: u64, end: u64, phys: u64) {
    defer_free_entry(start, end, phys, false);
}

fn defer_free_table(start: u64, end: u64, phys: u64) {
    defer_free_entry(start, end, phys, true);
}

/// Retry quarantined shootdowns.  Called before allocating new shootdown work;
/// only frees frames whose range now ACKs successfully.
pub fn retry_pending_tlb_frees() {
    retry_pending_frees();
}

fn retry_pending_frees() {
    let pending = {
        let mut guard = PENDING_FREES.lock();
        if guard.is_empty() {
            return;
        }
        core::mem::take(&mut *guard)
    };
    let mask = build_tlb_target_mask();
    let mut keep = alloc::vec::Vec::new();
    for p in pending {
        // `tlb_shootdown` always invalidates the local TLB even when there
        // are no remote targets; never skip the call on `mask == 0` (#943 P0).
        let ok = crate::arch::x64::ipi::tlb_shootdown(p.start, p.end, mask).is_ok();
        if ok {
            if p.is_table {
                vmm::free_table(p.phys);
            } else {
                crate::hal::free_page(p.phys as *mut u8);
            }
        } else {
            if keep.try_reserve(1).is_ok() {
                keep.push(p);
            } else {
                PENDING_FREE_DROPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    if !keep.is_empty() {
        let mut guard = PENDING_FREES.lock();
        // try_reserve(additional) requires room for len + additional, so ask
        // for all pending entries; the old capacity-based delta under-reserved
        // when spare capacity existed and could make extend() allocate
        // infallibly in this OOM-recovery path.
        if guard.try_reserve(keep.len()).is_ok() {
            guard.extend(keep);
        } else {
            // Keep whatever fits without panicking; leak the rest fail-closed.
            for p in keep {
                if guard.try_reserve(1).is_ok() {
                    guard.push(p);
                } else {
                    PENDING_FREE_DROPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }
}

/// Perform a cross-CPU TLB shootdown for a single page. Returns false on
/// timeout; callers must keep the physical frame quarantined in that case.
fn shootdown_single_page(page: u64) -> bool {
    shootdown_single_page_with_mask(page, build_tlb_target_mask())
}

/// Same as [`shootdown_single_page`] with an explicit target mask.  The local
/// invalidation always runs, even for mask 0 (single CPU / no remote targets).
fn shootdown_single_page_with_mask(page: u64, mask: u64) -> bool {
    retry_pending_frees();
    crate::arch::x64::ipi::tlb_shootdown(page, page + 4096, mask).is_ok()
}

/// Perform a cross-CPU TLB shootdown for a range of pages.
fn shootdown_range(start: u64, end: u64) -> bool {
    shootdown_range_with_mask(start, end, build_tlb_target_mask())
}

/// Range shootdown with an explicit target mask; local `invlpg` still runs
/// when `mask == 0`, so no stale translation survives a single-CPU unmap/free.
fn shootdown_range_with_mask(start: u64, end: u64, mask: u64) -> bool {
    retry_pending_frees();
    crate::arch::x64::ipi::tlb_shootdown(start, end, mask).is_ok()
}

#[repr(align(4096))]
pub struct AlignedPageTable(PageTable);

static mut PML4: AlignedPageTable = AlignedPageTable(PageTable::new());
static mut PDPT: AlignedPageTable = AlignedPageTable(PageTable::new());

/// Final kernel PML4 physical address, published once `init_custom_page_tables`
/// has loaded it. APs adopt this before enabling scheduling so they share the
/// kernel address space (identity map + user window) instead of the
/// bootloader's boot-time tables.
pub static KERNEL_PML4: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Return the final kernel PML4 physical address (0 until published).
pub fn kernel_pml4() -> u64 {
    KERNEL_PML4.load(core::sync::atomic::Ordering::Acquire)
}

/// Set once all boot-time page-table setup is complete: custom tables, heap and
/// mmap demand-paging splits, TEB mapping and ECAM. APs wait for this before
/// adopting `KERNEL_PML4`, so they never observe a half-initialized table.
static PAGING_FINAL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn publish_paging_final() {
    PAGING_FINAL.store(true, core::sync::atomic::Ordering::Release);
}

pub fn paging_final() -> bool {
    PAGING_FINAL.load(core::sync::atomic::Ordering::Acquire)
}

// Identity-mapped PD tables for physical memory above 4 GiB (4..68 GiB).
// These are linked into the main kernel PDPT entries 4..68 so the framebuffer
// physical address is also its virtual identity address (#1025).
pub const HIGH_PDPT_BASE: usize = 4;
pub const HIGH_PDPT_ENTRIES: usize = 64;
pub const HIGH_PHYS_LIMIT: u64 = crate::memory::layout::DIRECT_MAP_LIMIT;
static mut PD_HIGH: [AlignedPageTable; HIGH_PDPT_ENTRIES] = [
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
];

/// Base address of the user-accessible memory window.
/// Must stay inside the 4 GiB identity-mapped range.
pub const USER_BASE:  u64 = 0x0040_0000; // 4 MB
pub const USER_LIMIT: u64 = 0x0240_0000; // 36 MB (32 MB window, v0.40)

/// User stack constants.
///
/// Every Ring 3 process gets a private 256 KiB stack at the top of the user
/// window, with a non-present guard page at its base. The stack is decoupled
/// from the code range: the initial stack lives at a fixed virtual address
/// (private roots make it process-local) instead of trailing a code slot.
pub const USER_STACK_SIZE: u64 = 256 * 1024; // 256 KiB (#470)
pub const USER_STACK_TOP: u64 = USER_LIMIT;
pub const USER_STACK_BASE: u64 = USER_STACK_TOP - USER_STACK_SIZE;

/// Legacy/test range owned by logical slot 0 (`USER_BASE..USER_BASE+2MB`).
/// It contains the fixed `0x41F000` arguments page and the page used by
/// user-pointer tests. Slot 0 is never handed to a real process.
pub const USER_SLOT0_SPAN: u64 = 2 * 1024 * 1024;
pub const USER_SLOT_FIRST_ALLOC: usize = 1;

/// Fixed per-process arena for additional user-thread stacks. Every thread
/// owns a unique region here (guard page + usable stack), independent of
/// `thread_count`; the initial thread stack lives at `USER_STACK_TOP`.
pub const THREAD_STACK_ARENA_BASE: u64 = USER_BASE + USER_SLOT0_SPAN; // 6 MB
pub const THREAD_STACK_ARENA_SIZE: u64 = 1024 * 1024; // 1 MiB
pub const THREAD_STACK_ARENA_END: u64 = THREAD_STACK_ARENA_BASE + THREAD_STACK_ARENA_SIZE;
pub const USER_THREAD_STACK_SIZE: u64 = 64 * 1024;
pub const USER_THREAD_STACK_GUARD: u64 = PAGE_4K;
pub const USER_THREAD_STACK_STRIDE: u64 =
    USER_THREAD_STACK_SIZE + USER_THREAD_STACK_GUARD;
pub const MAX_ADDITIONAL_USER_STACKS: usize =
    ((THREAD_STACK_ARENA_END - THREAD_STACK_ARENA_BASE) / USER_THREAD_STACK_STRIDE) as usize;
/// Region 0 is the initial-thread stack; regions 1.. are arena stacks.
pub const MAX_USER_STACK_REGIONS: usize = 1 + MAX_ADDITIONAL_USER_STACKS;

/// Start of the dynamically allocated NXE code/data range inside the user
/// window. Images are placed after the thread-stack arena and their size is
/// derived from the ELF PT_LOAD span (`elf::image_span`), with no fixed byte
/// cap; only the available user address window and free memory bound it.
pub const USER_CODE_BASE: u64 = THREAD_STACK_ARENA_END; // 7 MB
/// Largest contiguous ELF image that fits between the code base and the
/// process stack. This is a window boundary, not a per-binary cap.
pub const USER_MAX_IMAGE_SPAN: u64 = USER_STACK_BASE - USER_CODE_BASE;

/// Logical user process slot count (slot ids 1..USER_SLOT_COUNT-1). Code
/// ranges are allocated dynamically per process (private roots may overlap);
/// this table only tracks process-slot ownership and per-slot ELF geometry.
pub const USER_SLOT_COUNT: u64 = 25;

#[inline]
pub const fn thread_stack_arena_base_region(id: usize) -> u64 {
    THREAD_STACK_ARENA_BASE + (id as u64) * USER_THREAD_STACK_STRIDE
}

#[inline]
pub fn is_thread_stack_arena(addr: u64) -> bool {
    addr >= THREAD_STACK_ARENA_BASE && addr < THREAD_STACK_ARENA_END
}

/// True when `addr` falls inside the process's initial user-stack window
/// (including its guard page; the guard is never mapped/active).
#[inline]
pub fn is_user_stack_virtual_addr(addr: u64) -> bool {
    addr >= USER_STACK_BASE && addr < USER_STACK_TOP
}

/// Map and zero one additional thread stack region in `root`. The guard page
/// below `usable_base` must remain non-present. Used only for thread creation;
/// region reuse keeps the mapping and sanitizes the pages in place.
pub fn map_thread_stack_in_root(root: u64, usable_base: u64, usable_top: u64, guard_base: u64) -> bool {
    if root == 0 || usable_base >= usable_top || usable_base < PAGE_4K
        || usable_base & (PAGE_4K - 1) != 0 || usable_top & (PAGE_4K - 1) != 0
        || guard_base != usable_base - PAGE_4K
    {
        return false;
    }
    // The guard page must never be present.
    if let Some(raw) = vmm::walk_pte_raw_in_root(root, guard_base) {
        if raw & PTE_PRESENT != 0 {
            return false;
        }
    }
    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    let mut page = usable_base;
    while page < usable_top {
        if map_fresh_user_page_in_root(root, page, 0x6 | nx).is_none() {
            // Roll back pages mapped for this failed reservation.
            let _ = release_owned_pages_in_root(root, usable_base, page);
            return false;
        }
        page += PAGE_4K;
    }
    true
}

/// Zero every present owned page in a thread stack region (sanitization on
/// quiescent release/reuse). The mapping stays present; data writes are
/// coherent across CPUs and the guard page is untouched.
pub fn sanitize_thread_stack_in_root(root: u64, usable_base: u64, usable_top: u64) {
    if root == 0 {
        return;
    }
    let mut page = usable_base;
    while page < usable_top {
        if let Some(raw) = vmm::walk_pte_raw_in_root(root, page) {
            if raw & PTE_PRESENT != 0
                && raw & PTE_SW_OWNED != 0
                && raw & PTE_SW_SHARED == 0
            {
                let phys = vmm::entry_addr(raw);
                if phys != 0 {
                    unsafe {
                        core::ptr::write_bytes(phys as *mut u8, 0, PAGE_4K as usize);
                    }
                }
            }
        }
        page += PAGE_4K;
    }
}

pub struct UserSlot {
    pub code_base: u64,
    /// Page-aligned contiguous ELF image span for this process.
    pub code_size: u64,
    pub stack_top: u64,
    pub slot_idx: u8,
}

static SLOT_USED: [core::sync::atomic::AtomicBool; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicBool::new(false) }; USER_SLOT_COUNT as usize];
/// Dynamic NXE code range assigned to each logical slot by
/// `alloc_user_slot_for_span`.
static SLOT_CODE_BASE: [core::sync::atomic::AtomicU64; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicU64::new(0) }; USER_SLOT_COUNT as usize];
static SLOT_CODE_SIZE: [core::sync::atomic::AtomicU64; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicU64::new(0) }; USER_SLOT_COUNT as usize];
/// #476: pid that last allocated the slot (diagnostic owner tag).
static SLOT_OWNER: [core::sync::atomic::AtomicU32; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicU32::new(0) }; USER_SLOT_COUNT as usize];
/// #476: has this slot ever been handed out by `alloc_user_slot_for_span`? Synthetic
/// test Eprocesses have a `user_slot` without a real allocation; only real
/// allocations may raise a FREE_BAD on the free path.
static SLOT_ALLOCATED: [core::sync::atomic::AtomicBool; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicBool::new(false) }; USER_SLOT_COUNT as usize];

/// Per-process heap region: each Ring 3 process gets a 12 MB heap.
/// 12 MB accommodates package downloads plus the base-kernel package buffer
/// (the stripped kernel `.nxp` is ~5.5 MB and the custom allocator rounds
/// large blocks to 8 MB). Region starts at 256 MB to stay clear of the kernel
/// heap and image.
pub const PROCESS_HEAP_BASE: u64 = 0x1000_0000;   // 256 MB
pub const PROCESS_HEAP_SIZE: u64 = 0xC0_0000;     // 12 MB per process
pub const MAX_HEAP_SLOTS: usize = 16;

static HEAP_SLOT_USED: [core::sync::atomic::AtomicBool; MAX_HEAP_SLOTS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; MAX_HEAP_SLOTS];
/// #476: pid that last allocated the heap slot (diagnostic owner tag).
static HEAP_SLOT_OWNER: [core::sync::atomic::AtomicU32; MAX_HEAP_SLOTS] =
    [const { core::sync::atomic::AtomicU32::new(0) }; MAX_HEAP_SLOTS];
/// #476: has this heap slot ever been handed out by `alloc_heap_slot`?
static HEAP_SLOT_ALLOCATED: [core::sync::atomic::AtomicBool; MAX_HEAP_SLOTS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; MAX_HEAP_SLOTS];

/// MEM-PROC (#274): resident 4 KB heap pages per heap slot (working-set proxy).
/// Updated only in `heap_alloc_page` / `heap_free_page` / `heap_free_range`, the
/// single choke points for heap residency, so it also covers demand-faulted
/// pages. Read by the scheduler snapshot under the SCHEDULER lock. Relaxed
/// atomics: a torn read across CPUs is harmless for a diagnostic counter.
static HEAP_SLOT_RESIDENT: [core::sync::atomic::AtomicU32; MAX_HEAP_SLOTS] =
    [const { core::sync::atomic::AtomicU32::new(0) }; MAX_HEAP_SLOTS];

/// Heap slot index for a heap virtual address, or `None` if outside the region.
#[inline]
pub fn heap_slot_of(virt: u64) -> Option<usize> {
    if !is_heap_virtual_addr(virt) { return None; }
    let idx = ((virt - PROCESS_HEAP_BASE) / PROCESS_HEAP_SIZE) as usize;
    if idx < MAX_HEAP_SLOTS { Some(idx) } else { None }
}

/// Resident (mapped) 4 KB heap pages for a heap slot.
#[inline]
pub fn heap_slot_resident_pages(slot: usize) -> u32 {
    if slot >= MAX_HEAP_SLOTS { return 0; }
    HEAP_SLOT_RESIDENT[slot].load(core::sync::atomic::Ordering::Relaxed)
}

/// Reset a heap slot's resident counter (called when the slot is freed).
#[inline]
pub fn heap_slot_reset(slot: usize) {
    if slot < MAX_HEAP_SLOTS {
        HEAP_SLOT_RESIDENT[slot].store(0, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Test/accounting hook: add `n` resident pages to a heap slot. The production
/// path updates this implicitly via `heap_alloc_page`; this exists so the
/// counter arithmetic can be unit-tested without real mappings.
#[inline]
pub fn heap_slot_add_resident(slot: usize, n: u32) {
    if slot < MAX_HEAP_SLOTS {
        HEAP_SLOT_RESIDENT[slot].fetch_add(n, core::sync::atomic::Ordering::Relaxed);
    }
}

pub struct HeapSlot {
    pub base: u64,
}

/// #477: atomically claim the first free slot in `used`, skipping any slot a
/// concurrent CPU wins. Pure w.r.t. caller-owned state, so it is unit-testable.
#[inline]
fn claim_first_free(used: &[core::sync::atomic::AtomicBool]) -> Option<usize> {
    use core::sync::atomic::Ordering;
    for i in 0..used.len() {
        if used[i]
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return Some(i);
        }
    }
    None
}

/// #477: atomically claim a specific slot. Returns `false` if another CPU
/// already holds it (the caller must not hand out a slot it did not claim).
#[inline]
fn claim_at(used: &[core::sync::atomic::AtomicBool], idx: usize) -> bool {
    use core::sync::atomic::Ordering;
    used[idx]
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
}

pub fn alloc_heap_slot() -> Option<HeapSlot> {
    use core::sync::atomic::Ordering;
    // #477: claim the slot atomically. A failed `compare_exchange` means another
    // CPU won the race; keep looking instead of handing out the same slot.
    let i = claim_first_free(&HEAP_SLOT_USED)?;
    HEAP_SLOT_ALLOCATED[i].store(true, Ordering::Relaxed);
    HEAP_SLOT_OWNER[i].store(crate::scheduler::current_pid(), Ordering::Relaxed);
    let base = PROCESS_HEAP_BASE + i as u64 * PROCESS_HEAP_SIZE;
    Some(HeapSlot { base })
}

pub fn free_heap_slot(index: u8) {
    use core::sync::atomic::Ordering;
    let idx = index as usize;
    if idx < MAX_HEAP_SLOTS {
        let allocated = HEAP_SLOT_ALLOCATED[idx].load(Ordering::Relaxed);
        let was_used = HEAP_SLOT_USED[idx].swap(false, Ordering::AcqRel);
        if allocated && !was_used {
            // #476 FREE_BAD: freeing an already-free slot. If two processes
            // raced on `alloc_heap_slot` they shared the slot, so this is the
            // second (invalid) free.
            crate::slab::record_free_bad_at(
                crate::slab::FreeBadKind::AlreadyFree, "paging_heap_slot",
                idx as u64, HEAP_SLOT_OWNER[idx].load(Ordering::Relaxed) as u64);
        }
    }
}

pub fn used_heap_slots() -> usize {
    use core::sync::atomic::Ordering;
    HEAP_SLOT_USED[..MAX_HEAP_SLOTS].iter().filter(|s| s.load(Ordering::Relaxed)).count()
}

/// Number of user slots currently claimed (`alloc_user_slot_for_span` minus
/// `free_user_slot`). Diagnostic and regression surface for slot leaks.
pub fn used_user_slots() -> usize {
    use core::sync::atomic::Ordering;
    SLOT_USED[USER_SLOT_FIRST_ALLOC..USER_SLOT_COUNT as usize]
        .iter()
        .filter(|s| s.load(Ordering::Relaxed))
        .count()
}

/// Code base (load address) of logical user slot `slot_idx`.
///
/// Slots 1.. are assigned dynamically from `alloc_user_slot_for_span`; slot 0
/// is the reserved legacy/test range at `USER_BASE`.
#[inline]
pub fn user_slot_code_base(slot_idx: u8) -> u64 {
    if slot_idx == 0 { return USER_BASE; }
    let idx = slot_idx as usize;
    if idx >= USER_SLOT_COUNT as usize { return 0; }
    SLOT_CODE_BASE[idx].load(core::sync::atomic::Ordering::Relaxed)
}

/// Page-aligned code/data span allocated for logical slot `slot_idx`.
#[inline]
pub fn user_slot_code_size(slot_idx: u8) -> u64 {
    if slot_idx == 0 { return USER_SLOT0_SPAN; }
    let idx = slot_idx as usize;
    if idx >= USER_SLOT_COUNT as usize { return 0; }
    SLOT_CODE_SIZE[idx].load(core::sync::atomic::Ordering::Relaxed)
}

/// Top of the initial user stack (fixed per-process virtual address; every
/// process has a private address-space root).
#[inline]
pub fn user_slot_stack_top(_slot_idx: u8) -> u64 {
    USER_STACK_TOP
}

/// #477 regression: the atomic slot-claim helpers must never hand out a slot
/// that is already claimed, and must skip contended slots. This is the
/// primitive both `alloc_user_slot_for_span` and `alloc_heap_slot` now use.
pub fn register_slot_tests() {
    use core::sync::atomic::AtomicBool;
    crate::testing::register("paging_slot_claim_atomic", || {
        let used: [AtomicBool; 4] = core::array::from_fn(|_| AtomicBool::new(false));
        // Distinct indices until the table is exhausted.
        crate::test_eq!(claim_first_free(&used), Some(0));
        crate::test_eq!(claim_first_free(&used), Some(1));
        // An already-claimed slot is never re-issued (atomic claim).
        crate::test_true!(!claim_at(&used, 0));
        crate::test_true!(!claim_at(&used, 1));
        crate::test_true!(claim_at(&used, 2));
        crate::test_eq!(claim_first_free(&used), Some(3));
        crate::test_eq!(claim_first_free(&used), None);
        // Pre-claimed slots are skipped.
        let used2: [AtomicBool; 4] = core::array::from_fn(|i| AtomicBool::new(i == 0 || i == 2));
        crate::test_eq!(claim_first_free(&used2), Some(1));
        crate::test_eq!(claim_first_free(&used2), Some(3));
        crate::test_eq!(claim_first_free(&used2), None);
        Ok(())
    });

    crate::testing::register("paging_user_slot_zero_reserved", || {
        // Slot 0 contains the legacy 0x41F000 args page and must never be
        // assigned to a process image.
        if let Some(slot) = alloc_user_slot_for_span(PAGE_4K) {
            let reserved_ok = slot.slot_idx as usize >= USER_SLOT_FIRST_ALLOC
                && slot.stack_top == USER_STACK_TOP
                && slot.code_size == PAGE_4K
                && slot.code_base >= USER_CODE_BASE
                && slot.code_base + slot.code_size <= USER_STACK_BASE;
            free_user_slot(slot.slot_idx);
            crate::test_true!(reserved_ok);
        }
        Ok(())
    });

    crate::testing::register("paging_dynamic_nxe_slots_no_fixed_cap", || {
        // Layout invariants: stack is decoupled from the code range, no fixed
        // per-binary byte cap, and the full window span can be allocated.
        crate::test_eq!(USER_SLOT0_SPAN, 2 * 1024 * 1024);
        crate::test_eq!(THREAD_STACK_ARENA_BASE, USER_BASE + USER_SLOT0_SPAN);
        crate::test_eq!(USER_CODE_BASE, THREAD_STACK_ARENA_END);
        crate::test_eq!(USER_STACK_BASE, USER_STACK_TOP - USER_STACK_SIZE);
        crate::test_eq!(USER_MAX_IMAGE_SPAN, USER_STACK_BASE - USER_CODE_BASE);
        crate::test_true!(USER_MAX_IMAGE_SPAN > 16 * 1024 * 1024);
        crate::test_eq!(user_slot_code_base(0), USER_BASE);
        crate::test_eq!(user_slot_code_size(0), USER_SLOT0_SPAN);
        crate::test_eq!(user_slot_stack_top(0), USER_STACK_TOP);
        for s in 0..USER_SLOT_COUNT {
            crate::test_eq!(user_slot_stack_top(s as u8), USER_STACK_TOP);
        }
        // Too large for the window -> clean None, no leak.
        crate::test_true!(alloc_user_slot_for_span(USER_MAX_IMAGE_SPAN + PAGE_4K).is_none());
        crate::test_eq!(used_user_slots(), 0);
        // A multi-megabyte image (well past the old 1 MB cap) allocates.
        let span = 4 * 1024 * 1024;
        let slot = alloc_user_slot_for_span(span).expect("4 MB dynamic slot");
        crate::test_true!(slot.code_size == span);
        crate::test_true!(slot.code_base >= USER_CODE_BASE);
        crate::test_true!(slot.code_base + slot.code_size <= USER_STACK_BASE);
        crate::test_eq!(user_slot_code_base(slot.slot_idx), slot.code_base);
        crate::test_eq!(user_slot_code_size(slot.slot_idx), slot.code_size);
        crate::test_eq!(used_user_slots(), 1);
        free_user_slot(slot.slot_idx);
        crate::test_eq!(used_user_slots(), 0);
        // Maximum span fits only at USER_CODE_BASE.
        let full = alloc_user_slot_for_span(USER_MAX_IMAGE_SPAN).expect("full-window slot");
        crate::test_eq!(full.code_base, USER_CODE_BASE);
        crate::test_eq!(full.code_size, USER_MAX_IMAGE_SPAN);
        free_user_slot(full.slot_idx);
        Ok(())
    });

    crate::testing::register("vmm_rollback_match_preserves_hardware_ad_bits", || {
        // Hardware may set Accessed/Dirty asynchronously on installed PTEs.
        let mut old = vmm::make_entry(0x200000, vmm::PTE_PRESENT | vmm::PTE_WRITABLE);
        let mut new = vmm::make_entry(0x300000, vmm::PTE_PRESENT | vmm::PTE_WRITABLE | vmm::PTE_SW_OWNED);
        // Same mapping with A/D + accessed on non-leaf: still our publication.
        let cur = new | vmm::PTE_ACCESSED | vmm::PTE_DIRTY;
        crate::test_true!(vmm::leaf_entry_matches(cur, new));
        let restored = vmm::leaf_entry_restore(old, cur);
        crate::test_eq!(restored & !vmm::PTE_LEAF_HW_BITS, old & !vmm::PTE_LEAF_HW_BITS);
        crate::test_eq!(
            restored & vmm::PTE_LEAF_HW_BITS,
            (old | cur) & vmm::PTE_LEAF_HW_BITS
        );
        // Dirty/Accessed present on the old mapping survive a rollback even
        // when the temporary entry was not accessed/written (e.g. unmap
        // restored after a failed shootdown).
        let old_ad = old | vmm::PTE_ACCESSED | vmm::PTE_DIRTY;
        let restored_old = vmm::leaf_entry_restore(old_ad, 0);
        crate::test_eq!(
            restored_old & vmm::PTE_LEAF_HW_BITS,
            vmm::PTE_ACCESSED | vmm::PTE_DIRTY
        );
        let restored_table = vmm::table_entry_restore(new | vmm::PTE_ACCESSED, 0);
        crate::test_eq!(restored_table & vmm::PTE_ACCESSED, vmm::PTE_ACCESSED);
        // Concurrent modification (different physical frame/flags) must not
        // match and therefore must never be clobbered by rollback.
        let concurrent = vmm::make_entry(0x400000, vmm::PTE_PRESENT);
        crate::test_true!(!vmm::leaf_entry_matches(concurrent, new));
        // Non-present rollback target strips A/D bits instead of leaving them
        // set in an absent entry.
        old &= !vmm::PTE_PRESENT;
        let restored_absent = vmm::leaf_entry_restore(old, cur);
        crate::test_eq!(restored_absent & vmm::PTE_LEAF_HW_BITS, 0);
        crate::test_true!(vmm::table_entry_matches(
            new | vmm::PTE_ACCESSED,
            new,
        ));
        crate::test_true!(!vmm::table_entry_matches(
            new | vmm::PTE_DIRTY,
            new,
        ));
        Ok(())
    });

    crate::testing::register("framebuffer_high_range_plan_and_flags", || {
        let flags = high_fb_flags();
        crate::test_true!(flags.contains(PageTableFlags::PRESENT));
        crate::test_true!(flags.contains(PageTableFlags::WRITABLE));
        crate::test_true!(flags.contains(PageTableFlags::HUGE_PAGE));
        crate::test_true!(flags.contains(PageTableFlags::NO_CACHE));
        crate::test_true!(!flags.contains(PageTableFlags::USER_ACCESSIBLE));
        crate::test_eq!(high_range_plan(0x1_0000_0000, 0x1_0000_0000 + 0x20_0000), Some((0x1_0000_0000, 0x1_0000_0000 + 0x20_0000)));
        crate::test_eq!(high_range_plan(0x2_0000_0000, 0x2_0000_0000 + 0x20_0000), Some((0x2_0000_0000, 0x2_0000_0000 + 0x20_0000)));
        crate::test_eq!(high_range_plan(0x4_0000_0000, 0x4_0000_0000 + 0x20_0000), Some((0x4_0000_0000, 0x4_0000_0000 + 0x20_0000)));
        crate::test_true!(high_range_plan(HIGH_PHYS_LIMIT, HIGH_PHYS_LIMIT + 0x20_0000).is_none());
        crate::test_true!(high_range_plan(0x1_FFFF_FFF000, u64::MAX).is_none());
        unsafe {
            crate::test_true!(!configure_framebuffer(HIGH_PHYS_LIMIT, 0x20_0000));
            crate::test_true!(!configure_framebuffer(0, 0));
        }
        Ok(())
    });

    crate::testing::register("framebuffer_mapping_rejects_private_and_invalid", || {
        // Empty/overflow/out-of-window and process-private virtual ranges must
        // be rejected without touching page tables.
        unsafe {
            crate::test_true!(!configure_framebuffer(0, 0x20_0000));
            crate::test_true!(!configure_framebuffer(0x1000, 0));
            crate::test_true!(!configure_framebuffer(u64::MAX - 0x1000, 0x20_0000));
            // Overlaps user window (0x400000..0x2400000).
            crate::test_true!(!configure_framebuffer(USER_BASE, 0x20_0000));
            // Overlaps per-process heap and mmap windows.
            crate::test_true!(!configure_framebuffer(PROCESS_HEAP_BASE, 0x20_0000));
            crate::test_true!(!configure_framebuffer(MMAP_BASE, 0x20_0000));
            // High range beyond the 4..68 GiB identity window.
            crate::test_true!(!configure_framebuffer(HIGH_PHYS_LIMIT, 0x20_0000));
            crate::test_true!(!configure_framebuffer(0x10_0000_0000, 0x10_0000_0000));
        }
        crate::test_true!(fb_mapping_plan(0x0E00_0000, 0x20_0000).is_some());
        crate::test_true!(fb_mapping_plan(0x1_0000_0000, 0x20_0000).is_some());
        crate::test_true!(fb_mapping_plan(0x10_0000_0000, 0x20_0000).is_some());
        crate::test_true!(!kernel_identity_range_mapped(USER_BASE, 0x1000));
        crate::test_true!(kernel_identity_range_mapped(0x1C00_0000, 0x1000));
        // An identity-mapped address outside firmware RAM (MMIO/hole) is
        // rejected by the authoritative RAM map; 1 TiB is beyond the 68 GiB
        // direct-map window even on machines with high RAM.
        crate::test_true!(!kernel_identity_range_mapped(0x100_0000_0000, 0x1000));
        Ok(())
    });

    crate::testing::register("framebuffer_configure_low_high_propagation_and_rollback", || {
        unsafe {
            // Low (<4 GiB) framebuffer in the 0..2 GiB PD0 range (224 MiB,
            // non-private): UC- flag is set and propagated to the private PD
            // copy of an existing process root. Save/restore its raw PDE.
            let low_va: u64 = 0x0E00_0000;
            let pd_idx = (low_va >> 30) as usize;
            let entry_idx = ((low_va >> 21) & 0x1ff) as usize;
            let low_ptr = &mut PD[pd_idx].0[entry_idx] as *mut PageTableEntry as *mut u64;
            let old_low = core::ptr::read_volatile(low_ptr);
            if old_low & vmm::PTE_PRESENT != 0
                && old_low & vmm::PTE_HUGE != 0
                && old_low & vmm::PTE_PCD == 0
            {
                let root_before = create_address_space().expect("test low root");
                crate::test_true!(configure_framebuffer(low_va, HUGE_PAGE_SIZE));
                let new_low = core::ptr::read_volatile(low_ptr);
                crate::test_true!(new_low & vmm::PTE_PCD != 0);
                crate::test_true!(new_low & vmm::PTE_USER == 0);
                crate::test_true!(framebuffer_mapping_verified(low_va, HUGE_PAGE_SIZE));
                // Existing process root's private PD entry was propagated.
                let root_pd = vmm::private_pd_for_2mb(root_before, low_va).unwrap();
                crate::test_eq!(
                    vmm::read_raw(root_pd, entry_idx),
                    new_low
                );
                // Idempotent re-apply.
                crate::test_true!(configure_framebuffer(low_va, HUGE_PAGE_SIZE));
                crate::test_true!(destroy_address_space(root_before));
                // Restore original low PDE and flush; no roots remain.
                let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                core::ptr::write_volatile(low_ptr, old_low);
                drop(_ptl);
                crate::hal::flush_tlb(low_va);
            }

            // High (>4 GiB) framebuffer: identity-maps into PD_HIGH, verifies
            // UC-/supervisor flags, and propagates the PDPT entry to existing
            // and future process roots.
            let high_va: u64 = 0x10_0000_0000; // 64 GiB
            let pdpt_idx = (high_va >> 30) as usize;
            let hi = pdpt_idx - HIGH_PDPT_BASE;
            let leaf_idx = ((high_va >> 21) & 0x1ff) as usize;
            let old_pdpt = core::ptr::read_volatile(
                &PDPT.0[pdpt_idx] as *const PageTableEntry as *const u64);
            let old_leaf = core::ptr::read_volatile(
                &PD_HIGH[hi].0[leaf_idx] as *const PageTableEntry as *const u64);
            if old_pdpt == 0 && old_leaf == 0 {
                // Process root created BEFORE configure must be updated.
                let root_before = create_address_space().expect("test root");
                crate::test_true!(configure_framebuffer(high_va, HUGE_PAGE_SIZE));
                crate::test_true!(framebuffer_mapping_verified(high_va, HUGE_PAGE_SIZE));
                let expected_pdpt = vmm::make_entry(
                    &PD_HIGH[hi] as *const _ as u64,
                    vmm::PTE_PRESENT | vmm::PTE_WRITABLE,
                );
                let root_before_pdpt = vmm::entry_addr(vmm::read_raw(root_before, 0));
                crate::test_eq!(
                    vmm::read_raw(root_before_pdpt, pdpt_idx),
                    expected_pdpt
                );
                // And a root created AFTER configure clones it too.
                let root_after = create_address_space().expect("test root");
                let root_after_pdpt = vmm::entry_addr(vmm::read_raw(root_after, 0));
                crate::test_eq!(
                    vmm::read_raw(root_after_pdpt, pdpt_idx),
                    expected_pdpt
                );
                crate::test_true!(destroy_address_space(root_before));
                crate::test_true!(destroy_address_space(root_after));

                // Idempotent re-apply of an already valid mapping.
                crate::test_true!(configure_framebuffer(high_va, HUGE_PAGE_SIZE));

                // Restore the shared tables so later boot stages see them clean.
                let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                core::ptr::write_volatile(
                    &mut PDPT.0[pdpt_idx] as *mut PageTableEntry as *mut u64, old_pdpt);
                core::ptr::write_volatile(
                    &mut PD_HIGH[hi].0[leaf_idx] as *mut PageTableEntry as *mut u64, old_leaf);
                drop(_ptl);
                crate::hal::flush_tlb(high_va);
            }
        }
        Ok(())
    });

    crate::testing::register("framebuffer_unaligned_boundaries_and_ad_bits_preserved", || {
        unsafe {
            let low_va: u64 = 0x0E00_0000;
            let pd_idx = (low_va >> 30) as usize;
            let entry_idx = ((low_va >> 21) & 0x1ff) as usize;
            let low_ptr = &mut PD[pd_idx].0[entry_idx] as *mut PageTableEntry as *mut u64;
            let old_low = core::ptr::read_volatile(low_ptr);
            if old_low & vmm::PTE_PRESENT != 0
                && old_low & vmm::PTE_HUGE != 0
                && old_low & vmm::PTE_PCD == 0
            {
                // Unaligned start/size within one 2 MiB huge page must be
                // accepted, round correctly for the mapping and verify.
                let unaligned = low_va + 0x1234;
                let size = 0x3456;
                crate::test_true!(configure_framebuffer(unaligned, size));
                crate::test_true!(framebuffer_mapping_verified(unaligned, size));
                // Hardware sets Accessed/Dirty; re-apply must be idempotent
                // and preserve both bits.
                let ad = (1u64 << 5) | (1u64 << 6);
                {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    let cur = core::ptr::read_volatile(low_ptr);
                    core::ptr::write_volatile(low_ptr, cur | ad);
                }
                crate::test_true!(framebuffer_mapping_verified(unaligned, size));
                crate::test_true!(configure_framebuffer(unaligned, size));
                crate::test_true!(core::ptr::read_volatile(low_ptr) & ad == ad);
                // Restore.
                {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(low_ptr, old_low);
                }
                crate::hal::flush_tlb(low_va);
            }
        }
        Ok(())
    });

    crate::testing::register("framebuffer_split_pte_verification_and_cleanup", || {
        unsafe {
            let low_va: u64 = 0x0E00_0000;
            let pd_idx = (low_va >> 30) as usize;
            let entry_idx = ((low_va >> 21) & 0x1ff) as usize;
            let low_ptr = &mut PD[pd_idx].0[entry_idx] as *mut PageTableEntry as *mut u64;
            let old_pde = core::ptr::read_volatile(low_ptr);
            if old_pde & vmm::PTE_PRESENT != 0
                && old_pde & vmm::PTE_HUGE != 0
            {
                if split_kernel_2mb_page(low_va).is_ok() {
                    let split_pde = core::ptr::read_volatile(low_ptr);
                    let pt_phys = vmm::entry_addr(split_pde);
                    crate::test_true!(split_pde & vmm::PTE_HUGE == 0);
                    crate::test_true!(split_pde & vmm::PTE_PCD == 0);
                    crate::test_true!(configure_framebuffer(low_va, PAGE_4K));
                    // Parent PDE PCD is irrelevant for a 4 KiB split leaf; the
                    // leaf itself must carry UC- and verify must not demand PCD
                    // on the parent.
                    let leaf0 = core::ptr::read_volatile(pt_phys as *const u64);
                    crate::test_true!(leaf0 & vmm::PTE_PCD != 0);
                    crate::test_true!(framebuffer_mapping_verified(low_va, PAGE_4K));
                    // Restore leaf0, parent PDE and free the split PT.
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(pt_phys as *mut u64, 0);
                    core::ptr::write_volatile(low_ptr, old_pde);
                    vmm::propagate_kernel_pde(low_va, old_pde);
                    drop(_ptl);
                    crate::hal::flush_tlb(low_va);
                    let mask = build_tlb_target_mask();
                    if mask == 0 || crate::arch::x64::ipi::tlb_shootdown(
                        low_va, low_va + HUGE_PAGE_SIZE, mask,
                    ).is_ok() {
                        vmm::free_table(pt_phys);
                    } else {
                        defer_free_table(low_va, low_va + HUGE_PAGE_SIZE, pt_phys);
                    }
                }
            }
        }
        Ok(())
    });

    crate::testing::register("huge_pat_bit_is_not_part_of_physical_address", || {
        // Bit 12 is PAT in 2 MiB/1 GiB huge leaves, not part of the base.
        let base2m: u64 = 0x0000_00E0_0000_0000;
        let raw2m = base2m | vmm::PTE_PRESENT | vmm::PTE_HUGE | vmm::PTE_PAT_HUGE
            | vmm::PTE_PCD | vmm::PTE_WRITABLE;
        crate::test_eq!(vmm::entry_addr_2m(raw2m), base2m);
        crate::test_true!(vmm::entry_addr_2m(raw2m) & PTE_PAT_HUGE == 0);
        let base1g: u64 = 0x0000_0040_0000_0000;
        let raw1g = base1g | vmm::PTE_PRESENT | vmm::PTE_HUGE | vmm::PTE_PAT_HUGE;
        crate::test_eq!(vmm::entry_addr_1g(raw1g), base1g);

        // Split a real kernel 2 MiB identity leaf carrying PAT=1.  The
        // resulting 4 KiB identity leaves must still target the original
        // physical base (not base + 0x1000) and carry PAT in bit 7.
        unsafe {
            let low_va: u64 = 0x0E00_0000;
            let pd_idx = (low_va >> 30) as usize;
            let entry_idx = ((low_va >> 21) & 0x1ff) as usize;
            let low_ptr = &mut PD[pd_idx].0[entry_idx] as *mut PageTableEntry as *mut u64;
            let old_pde = core::ptr::read_volatile(low_ptr);
            if old_pde & vmm::PTE_PRESENT != 0 && old_pde & vmm::PTE_HUGE != 0 {
                let pat_pde = (old_pde | PTE_PAT_HUGE) & !vmm::PTE_PCD;
                {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(low_ptr, pat_pde);
                }
                crate::hal::flush_tlb(low_va);
                if split_kernel_2mb_page(low_va).is_ok() {
                    let split_pde = core::ptr::read_volatile(low_ptr);
                    let pt_phys = vmm::entry_addr(split_pde);
                    crate::test_true!(split_pde & vmm::PTE_HUGE == 0);
                    let leaf0 = core::ptr::read_volatile(pt_phys as *const u64);
                    crate::test_eq!(leaf0 & vmm::PTE_ADDR_MASK, low_va);
                    crate::test_true!(leaf0 & PTE_PAT_4K != 0);
                    crate::test_true!(leaf0 & PTE_PAT_HUGE == 0);
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(pt_phys as *mut u64, 0);
                    core::ptr::write_volatile(low_ptr, old_pde);
                    vmm::propagate_kernel_pde(low_va, old_pde);
                    drop(_ptl);
                    crate::hal::flush_tlb(low_va);
                    let mask = build_tlb_target_mask();
                    if mask == 0 || crate::arch::x64::ipi::tlb_shootdown(
                        low_va, low_va + HUGE_PAGE_SIZE, mask,
                    ).is_ok() {
                        vmm::free_table(pt_phys);
                    } else {
                        defer_free_table(low_va, low_va + HUGE_PAGE_SIZE, pt_phys);
                    }
                } else {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(low_ptr, old_pde);
                    vmm::propagate_kernel_pde(low_va, old_pde);
                    drop(_ptl);
                    crate::hal::flush_tlb(low_va);
                    let mask = build_tlb_target_mask();
                    let _ = crate::arch::x64::ipi::tlb_shootdown(
                        low_va, low_va + HUGE_PAGE_SIZE, mask,
                    );
                }
            }
        }
        Ok(())
    });

    crate::testing::register("framebuffer_injected_tlb_failure_rollback_quarantine_alias", || {
        unsafe {
            let aligned = |va: u64| va & !(HUGE_PAGE_SIZE - 1);
            let high_state = |va: u64| -> (u64, u64) {
                let pidx = (va >> 30) as usize;
                let hi = pidx - HIGH_PDPT_BASE;
                let li = ((va >> 21) & 0x1ff) as usize;
                let p = core::ptr::read_volatile(
                    &PDPT.0[pidx] as *const PageTableEntry as *const u64);
                let l = core::ptr::read_volatile(
                    &PD_HIGH[hi].0[li] as *const PageTableEntry as *const u64);
                (p, l)
            };
            let restore_high = |va: u64, p: u64, l: u64| {
                let pidx = (va >> 30) as usize;
                let hi = pidx - HIGH_PDPT_BASE;
                let li = ((va >> 21) & 0x1ff) as usize;
                let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                core::ptr::write_volatile(
                    &mut PDPT.0[pidx] as *mut PageTableEntry as *mut u64, p);
                core::ptr::write_volatile(
                    &mut PD_HIGH[hi].0[li] as *mut PageTableEntry as *mut u64, l);
                drop(_ptl);
                crate::hal::flush_tlb(va);
            };

            // Injected single shootdown failure -> rollback succeeds, range is
            // reusable and tables are restored.
            let va_rollback: u64 = aligned(0x10_4000_0000); // 65 GiB
            let (p0, l0) = high_state(va_rollback);
            if p0 == 0 && l0 == 0 {
                inject_tlb_failures_for_test(1);
                crate::test_true!(!configure_framebuffer(va_rollback, HUGE_PAGE_SIZE));
                inject_tlb_failures_for_test(0);
                crate::test_eq!(high_state(va_rollback), (0, 0));
                crate::test_true!(!framebuffer_mapping_verified(va_rollback, HUGE_PAGE_SIZE));
                // Reusable after a clean rollback.
                crate::test_true!(configure_framebuffer(va_rollback, HUGE_PAGE_SIZE));
                restore_high(va_rollback, p0, l0);
            }

            // Conflicting pre-existing physical alias in PD_HIGH rejected.
            let va_alias: u64 = aligned(0x10_C000_0000); // 67 GiB
            let (p_alias, l_alias) = high_state(va_alias);
            if p_alias == 0 && l_alias == 0 {
                let pidx = (va_alias >> 30) as usize;
                let hi = pidx - HIGH_PDPT_BASE;
                let li = ((va_alias >> 21) & 0x1ff) as usize;
                let bad = vmm::make_entry(0x0100_0000, HIGH_FB_REQUIRED_RAW);
                {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(
                        &mut PD_HIGH[hi].0[li] as *mut PageTableEntry as *mut u64,
                        bad,
                    );
                }
                crate::test_true!(!configure_framebuffer(va_alias, HUGE_PAGE_SIZE));
                crate::test_eq!(high_state(va_alias), (0, bad));
                {
                    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                    core::ptr::write_volatile(
                        &mut PD_HIGH[hi].0[li] as *mut PageTableEntry as *mut u64,
                        l_alias,
                    );
                }
            }

            // Double inject -> rollback table restore cannot be confirmed by
            // TLB shootdown -> range quarantined and never reused.
            let va_bad: u64 = aligned(0x10_8000_0000); // 66 GiB
            let (p_bad, l_bad) = high_state(va_bad);
            if p_bad == 0 && l_bad == 0 {
                inject_tlb_failures_for_test(2);
                crate::test_true!(!configure_framebuffer(va_bad, HUGE_PAGE_SIZE));
                inject_tlb_failures_for_test(0);
                crate::test_eq!(high_state(va_bad), (0, 0));
                crate::test_true!(!framebuffer_mapping_verified(va_bad, HUGE_PAGE_SIZE));
                crate::test_true!(!configure_framebuffer(va_bad, HUGE_PAGE_SIZE));
            }
        }
        Ok(())
    });
}

/// Allocate a logical user slot for an ELF image whose page-aligned span is
/// `span` bytes. The image base is randomized inside
/// `[USER_CODE_BASE, USER_STACK_BASE - span]`; there is no fixed binary-size
/// cap beyond the user window (`None` when the span cannot fit).
pub fn alloc_user_slot_for_span(span: u64) -> Option<UserSlot> {
    use core::sync::atomic::Ordering;
    let aligned = span.checked_add(PAGE_4K - 1)? & !(PAGE_4K - 1);
    if aligned == 0 || aligned > USER_MAX_IMAGE_SPAN {
        return None;
    }
    let count = USER_SLOT_COUNT as usize;
    let first = USER_SLOT_FIRST_ALLOC;
    let slots = &SLOT_USED[first..count];

    // Count free logical slots first (slot 0 is reserved for the legacy args page).
    let free_count = slots
        .iter()
        .filter(|s| !s.load(Ordering::Relaxed))
        .count();
    if free_count == 0 {
        return None;
    }

    // Pick a random free slot id: use RDRAND if available, fallback to sequential.
    let mut target_rel: usize = 0;
    if free_count == 1 {
        for (i, s) in slots.iter().enumerate() {
            if !s.load(Ordering::Relaxed) {
                target_rel = i;
                break;
            }
        }
    } else if let Some(r) = crate::hal::rdrand() {
        let pick = (r as usize) % free_count;
        let mut seen = 0;
        for (i, s) in slots.iter().enumerate() {
            if !s.load(Ordering::Relaxed) {
                if seen == pick {
                    target_rel = i;
                    break;
                }
                seen += 1;
            }
        }
    } else {
        let tsc = unsafe { crate::hal::raw::raw_read_tsc() };
        let pick = (tsc as usize) % free_count;
        let mut seen = 0;
        for (i, s) in slots.iter().enumerate() {
            if !s.load(Ordering::Relaxed) {
                if seen == pick {
                    target_rel = i;
                    break;
                }
                seen += 1;
            }
        }
    }

    // #477: claim the picked slot atomically; on contention fall back to the
    // first free slot (never hand out a slot another CPU already claimed).
    let claimed_rel = if claim_at(slots, target_rel) {
        target_rel
    } else {
        match claim_first_free(slots) {
            Some(i) => i,
            None => return None,
        }
    };
    let claimed = first + claimed_rel;

    // Randomize the image base within the remaining code window (ASLR v1).
    let max_base = USER_STACK_BASE - aligned;
    let positions = ((max_base - USER_CODE_BASE) / PAGE_4K) + 1;
    let pick = match crate::hal::rdrand() {
        Some(r) => (r as u64) % positions,
        None => {
            let tsc = unsafe { crate::hal::raw::raw_read_tsc() };
            tsc % positions
        }
    };
    let code_base = USER_CODE_BASE + pick * PAGE_4K;
    SLOT_CODE_BASE[claimed].store(code_base, Ordering::Relaxed);
    SLOT_CODE_SIZE[claimed].store(aligned, Ordering::Relaxed);
    SLOT_ALLOCATED[claimed].store(true, Ordering::Relaxed);
    SLOT_OWNER[claimed].store(crate::scheduler::current_pid(), Ordering::Relaxed);
    Some(UserSlot {
        code_base,
        code_size: aligned,
        stack_top: USER_STACK_TOP,
        slot_idx: claimed as u8,
    })
}

/// Free a previously allocated user slot by index.
pub fn free_user_slot(slot_idx: u8) {
    use core::sync::atomic::Ordering;
    let idx = slot_idx as usize;
    if idx >= USER_SLOT_FIRST_ALLOC && idx < USER_SLOT_COUNT as usize {
        let allocated = SLOT_ALLOCATED[idx].load(Ordering::Relaxed);
        let was_used = SLOT_USED[idx].swap(false, Ordering::AcqRel);
        if allocated && !was_used {
            // #476 FREE_BAD: freeing an already-free user slot (a shared slot
            // freed twice after a concurrent `alloc_user_slot_for_span`).
            crate::slab::record_free_bad_at(
                crate::slab::FreeBadKind::AlreadyFree, "paging_user_slot",
                idx as u64, SLOT_OWNER[idx].load(Ordering::Relaxed) as u64);
        }
    }
}

/// Size of one 2 MB huge page used by the PD entries.
pub const HUGE_PAGE_SIZE: u64 = 0x200000;

/// Page Directory tables (for identity-mapped 4 GiB).
/// Public because heap/alloc initialization needs to update flags.
pub static mut PD: [AlignedPageTable; 4] = [
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
];

/// Set up the kernel's own page tables (replaces the UEFI-provided ones).
///
/// Layout:
///   PML4[0] → PDPT[0..4] → PD[0..4] → 2 MB huge pages
///   → identity map 0..4 GiB
///
/// USER_BASE..USER_LIMIT is additionally marked USER_ACCESSIBLE so Ring 3 can
/// read and write it.  All other pages stay kernel-only (no USER_ACCESSIBLE).

// Raw x86-64 PTE bits used by the framebuffer cache-attribute dance.
// Hardware sets Accessed (bit 5) and Dirty (bit 6) on leaf entries; every edit
// preserves them. For 4 KiB PTEs PAT is bit 7; for 2 MiB huge PDEs PAT is
// bit 12 (which is also inside PTE_ADDR_MASK, so huge address checks must
// exclude it explicitly).
const PTE_PAT_4K: u64 = 1 << 7;
const PTE_PAT_HUGE: u64 = 1 << 12;
const PTE_HUGE_ADDR_MASK: u64 = vmm::PTE_HUGE_2M_ADDR_MASK;

/// Normalize a 2 MiB huge PDE to uncacheable-minus (UC-): PCD=1, PWT=0,
/// PAT=0. Preserves Accessed/Dirty and the identity address. Using PAT index 2
/// with the default PAT MSR gives UC- (PCD=1, PWT=0, PAT=0) for both 4 KiB
/// and 2 MiB pages without touching the PAT MSR.
#[inline]
fn uc_huge_flags(raw: u64) -> u64 {
    (raw | vmm::PTE_PCD | vmm::PTE_WRITABLE) & !vmm::PTE_PWT & !PTE_PAT_HUGE
}

/// Normalize a 4 KiB PTE to UC- (PCD=1, PWT=0, PAT=0), preserving A/D and
/// ensuring the framebuffer is writable.
#[inline]
fn uc_4k_flags(raw: u64) -> u64 {
    (raw | vmm::PTE_PCD | vmm::PTE_WRITABLE) & !vmm::PTE_PWT & !PTE_PAT_4K
}

/// Page flags for high (>4 GiB) framebuffer identity pages: UC-.
pub fn high_fb_flags() -> PageTableFlags {
    PageTableFlags::PRESENT
        | PageTableFlags::WRITABLE
        | PageTableFlags::HUGE_PAGE
        | PageTableFlags::NO_CACHE
}

/// Raw required flags for high framebuffer leaves (A/D are allowed on top).
const HIGH_FB_REQUIRED_RAW: u64 =
    vmm::PTE_PRESENT | vmm::PTE_WRITABLE | vmm::PTE_HUGE | vmm::PTE_PCD;

/// Validate and align the high physical range `[start, end)` to 2 MiB pages.
/// Returns None when the range is empty, overflows, or exceeds the static
/// identity-map window (4..68 GiB).
fn high_range_plan(start: u64, end: u64) -> Option<(u64, u64)> {
    if end <= 0x1_0000_0000 {
        return Some((0, 0));
    }
    if end < start {
        return None;
    }
    let start_high = start.max(0x1_0000_0000);
    let start_aligned = start_high & !(HUGE_PAGE_SIZE - 1);
    let end_aligned = end.checked_add(HUGE_PAGE_SIZE - 1)? & !(HUGE_PAGE_SIZE - 1);
    if end_aligned == 0 || end_aligned > HIGH_PHYS_LIMIT {
        return None;
    }
    Some((start_aligned, end_aligned))
}

#[derive(Clone, Copy)]
struct FbMappingPlan {
    /// Actual framebuffer sub-range below 4 GiB.
    low: Option<(u64, u64)>,
    /// 2 MiB-aligned identity-mapped sub-range above 4 GiB.
    high: Option<(u64, u64)>,
}

/// Validate the framebuffer physical range before touching page tables.
/// Rejects empty/overflowing ranges, the >4 GiB window limit, and any range
/// that overlaps a process-private virtual window (where process roots replace
/// the identity mapping and would hide the framebuffer).
fn fb_mapping_plan(fb_start: u64, fb_size: u64) -> Option<FbMappingPlan> {
    if fb_start == 0 || fb_size == 0 {
        return None;
    }
    let end = fb_start.checked_add(fb_size)?;
    let low = if fb_start < 0x1_0000_0000 {
        let low_end = end.min(0x1_0000_0000);
        let first = fb_start & !(HUGE_PAGE_SIZE - 1);
        let last = (low_end - 1) & !(HUGE_PAGE_SIZE - 1);
        let mut page = first;
        loop {
            if vmm::is_private_2mb_page(page) {
                return None;
            }
            if page == last {
                break;
            }
            page += HUGE_PAGE_SIZE;
        }
        Some((fb_start, low_end))
    } else {
        None
    };
    let high = if end > 0x1_0000_0000 {
        let (hs, he) = high_range_plan(fb_start.max(0x1_0000_0000), end)?;
        if he <= hs {
            return None;
        }
        Some((hs, he))
    } else {
        None
    };
    if low.is_none() && high.is_none() {
        return None;
    }
    Some(FbMappingPlan { low, high })
}

enum FbEdit {
    /// A PTE/PDE/PD_HIGH leaf. `pde2m` is set when the edited entry is a
    /// low-2GiB 2 MiB PDE that process roots keep a private copy of.
    Leaf {
        ptr: *mut u64,
        old: u64,
        new: u64,
        pde2m: Option<(u64, u64)>,
    },
    /// A high PDPT entry linking the kernel PD_HIGH table.
    Pdpt { idx: usize, old: u64, new: u64 },
}

fn push_fb_edit(edits: &mut alloc::vec::Vec<FbEdit>, edit: FbEdit) -> bool {
    if edits.len() == edits.capacity() && edits.try_reserve(1).is_err() {
        return false;
    }
    edits.push(edit);
    true
}

// Ranges whose framebuffer mapping could not be safely restored (double TLB
// failure) are quarantined: never reuse them as a framebuffer identity alias
// until reboot, and the caller disables graphical output.
static QUARANTINE_START: [core::sync::atomic::AtomicU64; 4] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 4];
static QUARANTINE_END: [core::sync::atomic::AtomicU64; 4] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 4];

// Test-only fault injection for the TLB shootdown path. Production leaves this
// at 0; tests can make the next N shootdown attempts fail to exercise rollback
// and quarantine.
static FAIL_NEXT_SHOOTDOWNS: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

#[doc(hidden)]
pub fn inject_tlb_failures_for_test(n: u32) {
    FAIL_NEXT_SHOOTDOWNS.store(n, core::sync::atomic::Ordering::Release);
}

fn fb_range_quarantined(start: u64, end: u64) -> bool {
    for i in 0..QUARANTINE_START.len() {
        let qs = QUARANTINE_START[i].load(core::sync::atomic::Ordering::Acquire);
        let qe = QUARANTINE_END[i].load(core::sync::atomic::Ordering::Acquire);
        if qs != 0 && start < qe && qs < end {
            return true;
        }
    }
    false
}

fn quarantine_fb_range(start: u64, end: u64) {
    for i in 0..QUARANTINE_START.len() {
        let qs = QUARANTINE_START[i].load(core::sync::atomic::Ordering::Acquire);
        if qs == 0 {
            QUARANTINE_START[i].store(start.max(1), core::sync::atomic::Ordering::Release);
            QUARANTINE_END[i].store(end, core::sync::atomic::Ordering::Release);
            return;
        }
    }
    // Table full: fall back to widening the last slot so further attempts still
    // fail closed.
    let last = QUARANTINE_START.len() - 1;
    let qs = QUARANTINE_START[last].load(core::sync::atomic::Ordering::Acquire);
    QUARANTINE_START[last].store(qs.min(start.max(1)), core::sync::atomic::Ordering::Release);
    let qe = QUARANTINE_END[last].load(core::sync::atomic::Ordering::Acquire);
    QUARANTINE_END[last].store(qe.max(end), core::sync::atomic::Ordering::Release);
}

fn fb_shootdown_plan(plan: &FbMappingPlan, mask: u64) -> bool {
    if FAIL_NEXT_SHOOTDOWNS.load(core::sync::atomic::Ordering::Acquire) != 0 {
        let _ = FAIL_NEXT_SHOOTDOWNS.fetch_update(
            core::sync::atomic::Ordering::AcqRel,
            core::sync::atomic::Ordering::Acquire,
            |v| v.checked_sub(1),
        );
        return false;
    }
    let mut ok = true;
    if let Some((low_start, low_end)) = plan.low {
        let start = low_start & !(PAGE_4K - 1);
        let end = (low_end + PAGE_4K - 1) & !(PAGE_4K - 1);
        if crate::arch::x64::ipi::tlb_shootdown(start, end, mask).is_err() {
            ok = false;
        }
    }
    if let Some((hs, he)) = plan.high {
        if crate::arch::x64::ipi::tlb_shootdown(hs, he, mask).is_err() {
            ok = false;
        }
    }
    ok
}

/// Apply the framebuffer page attributes (UC-) and identity-map ranges above
/// 4 GiB.  Returns false if the range cannot be mapped (caller must disable
/// the framebuffer renderer and fall back to serial output).
///
/// All validation/planning happens before the first table write. Table locks
/// are released before the cross-CPU TLB shootdown. If any step fails the
/// table edits (and their propagation to process roots) are rolled back.
pub unsafe fn configure_framebuffer(fb_start: u64, fb_size: u64) -> bool {
    let Some(plan) = fb_mapping_plan(fb_start, fb_size) else {
        kwarn!(crate::log::LogSubsys::Memory,
            "FB range 0x{:x}+0x{:x} rejected (invalid/private/out of window)",
            fb_start, fb_size);
        return false;
    };
    let fb_end = fb_start.saturating_add(fb_size);
    if fb_range_quarantined(fb_start, fb_end) {
        kwarn!(crate::log::LogSubsys::Memory,
            "FB range 0x{:x}+0x{:x} is quarantined after an earlier failed restore",
            fb_start, fb_size);
        return false;
    }
    let mut edits: alloc::vec::Vec<FbEdit> = alloc::vec::Vec::new();
    {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        // ── Validation/planning pass (no writes yet) ──
        if let Some((low_start, low_end)) = plan.low {
            let first_page = low_start & !(HUGE_PAGE_SIZE - 1);
            let last_page = (low_end - 1) & !(HUGE_PAGE_SIZE - 1);
            let mut page_addr = first_page;
            loop {
                let pd_idx = (page_addr >> 30) as usize;
                if pd_idx >= 4 {
                    return false;
                }
                let entry_idx = ((page_addr >> 21) & 0x1ff) as usize;
                let pde_ptr = &mut PD[pd_idx].0[entry_idx] as *mut PageTableEntry as *mut u64;
                let pde = core::ptr::read_volatile(pde_ptr);
                if pde & vmm::PTE_PRESENT == 0 || pde & vmm::PTE_USER != 0 {
                    return false;
                }
                if pde & vmm::PTE_HUGE != 0 {
                    // Identity huge page expected; never change its address.
                    // PAT (bit 12) is excluded from the huge address compare
                    // and cleared to guarantee UC- with PCD=1/PWT=0.
                    if pde & PTE_HUGE_ADDR_MASK != page_addr {
                        return false;
                    }
                    let new_pde = uc_huge_flags(pde);
                    if new_pde != pde {
                        let propagate = if page_addr < 0x8000_0000 {
                            Some((page_addr, new_pde))
                        } else {
                            None
                        };
                        if !push_fb_edit(&mut edits, FbEdit::Leaf {
                            ptr: pde_ptr, old: pde, new: new_pde, pde2m: propagate,
                        }) {
                            return false;
                        }
                    }
                } else {
                    let pt = vmm::entry_addr(pde);
                    let start = low_start.max(page_addr);
                    let end = low_end.min(page_addr + HUGE_PAGE_SIZE);
                    let first_leaf = ((start - page_addr) / PAGE_4K) as u64;
                    let last_leaf = ((end - 1 - page_addr) / PAGE_4K) as u64;
                    for leaf in first_leaf..=last_leaf {
                        let va = page_addr + leaf * PAGE_4K;
                        let pte_ptr = (pt + leaf * 8) as *mut u64;
                        let pte = core::ptr::read_volatile(pte_ptr);
                        // In a 4 KiB PTE bit 7 is PAT, not PS/HUGE; a valid
                        // PAT=1 leaf is accepted and normalized by uc_4k_flags.
                        if pte & vmm::PTE_PRESENT == 0
                            || pte & vmm::PTE_USER != 0
                            || pte & vmm::PTE_ADDR_MASK != va
                        {
                            return false;
                        }
                        let new_pte = uc_4k_flags(pte);
                        if new_pte != pte
                            && !push_fb_edit(&mut edits, FbEdit::Leaf {
                                ptr: pte_ptr, old: pte, new: new_pte, pde2m: None,
                            })
                        {
                            return false;
                        }
                    }
                }
                if page_addr == last_page {
                    break;
                }
                page_addr += HUGE_PAGE_SIZE;
            }
        }

        if let Some((hs, he)) = plan.high {
            let first_idx = (hs >> 30) as usize;
            let last_idx = ((he - 1) >> 30) as usize;
            for pdpt_idx in first_idx..=last_idx {
                if pdpt_idx < HIGH_PDPT_BASE
                    || pdpt_idx >= HIGH_PDPT_BASE + HIGH_PDPT_ENTRIES
                {
                    return false;
                }
                let hi = pdpt_idx - HIGH_PDPT_BASE;
                let pd_addr = &PD_HIGH[hi] as *const _ as u64;
                let pdpt_ptr = &mut PDPT.0[pdpt_idx] as *mut PageTableEntry as *mut u64;
                let pdpt = core::ptr::read_volatile(pdpt_ptr);
                if pdpt & vmm::PTE_PRESENT != 0 {
                    if pdpt & vmm::PTE_HUGE != 0
                        || pdpt & vmm::PTE_USER != 0
                        || pdpt & vmm::PTE_ADDR_MASK != pd_addr
                    {
                        return false;
                    }
                } else {
                    let new_pdpt = vmm::make_entry(pd_addr, vmm::PTE_PRESENT | vmm::PTE_WRITABLE);
                    if !push_fb_edit(&mut edits, FbEdit::Pdpt {
                        idx: pdpt_idx, old: pdpt, new: new_pdpt,
                    }) {
                        return false;
                    }
                }

                let seg_start = hs.max((pdpt_idx as u64) << 30);
                let seg_end = he.min(((pdpt_idx as u64) + 1) << 30);
                let mut va = seg_start & !(HUGE_PAGE_SIZE - 1);
                while va < seg_end {
                    let pi = ((va >> 21) & 0x1ff) as usize;
                    let leaf_ptr = &mut PD_HIGH[hi].0[pi] as *mut PageTableEntry as *mut u64;
                    let leaf = core::ptr::read_volatile(leaf_ptr);
                    let expected = vmm::make_entry(va, HIGH_FB_REQUIRED_RAW);
                    if leaf & vmm::PTE_PRESENT != 0 {
                        // Accept an existing identity huge leaf even after the
                        // CPU set Accessed/Dirty. Normalize cache attrs to UC-
                        // while preserving A/D and any non-conflicting flags.
                        if leaf & PTE_HUGE_ADDR_MASK != va
                            || leaf & vmm::PTE_HUGE == 0
                            || leaf & vmm::PTE_USER != 0
                        {
                            return false;
                        }
                        let normalized = (uc_huge_flags(leaf) | vmm::PTE_WRITABLE)
                            & !vmm::PTE_USER;
                        if normalized != leaf
                            && !push_fb_edit(&mut edits, FbEdit::Leaf {
                                ptr: leaf_ptr, old: leaf, new: normalized, pde2m: None,
                            })
                        {
                            return false;
                        }
                    } else if !push_fb_edit(&mut edits, FbEdit::Leaf {
                        ptr: leaf_ptr, old: leaf, new: expected, pde2m: None,
                    }) {
                        return false;
                    }
                    va += HUGE_PAGE_SIZE;
                }
            }
        }

        // ── Apply pass ──
        for edit in edits.iter() {
            match edit {
                FbEdit::Leaf { ptr, new, .. } => {
                    core::ptr::write_volatile(*ptr, *new);
                }
                FbEdit::Pdpt { idx, new, .. } => {
                    let ptr = &mut PDPT.0[*idx] as *mut PageTableEntry as *mut u64;
                    core::ptr::write_volatile(ptr, *new);
                }
            }
        }
        // Propagate to process roots sharing/copying the kernel tables.
        for edit in edits.iter() {
            match edit {
                FbEdit::Leaf { pde2m: Some((addr2m, raw)), .. } => {
                    vmm::propagate_kernel_pde(*addr2m, *raw);
                }
                FbEdit::Pdpt { idx, new, .. } => {
                    vmm::propagate_kernel_pdpt(*idx, *new);
                }
                _ => {}
            }
        }
        if !framebuffer_mapping_verified_plan(&plan) {
            // Restore before dropping the table lock. Only touch entries that
            // still hold the value this transaction published.
            for edit in edits.iter().rev() {
                match edit {
                    FbEdit::Leaf { ptr, old, new, pde2m } => {
                        let cur = core::ptr::read_volatile(*ptr);
                        if vmm::leaf_entry_matches(cur, *new) {
                            let restored = vmm::leaf_entry_restore(*old, cur);
                            core::ptr::write_volatile(*ptr, restored);
                            if let Some((addr2m, _)) = pde2m {
                                vmm::propagate_kernel_pde(*addr2m, restored);
                            }
                        }
                    }
                    FbEdit::Pdpt { idx, old, new } => {
                        let ptr = &mut PDPT.0[*idx] as *mut PageTableEntry as *mut u64;
                        let cur = core::ptr::read_volatile(ptr);
                        if vmm::table_entry_matches(cur, *new) {
                            let restored = vmm::table_entry_restore(*old, cur);
                            core::ptr::write_volatile(ptr, restored);
                            vmm::propagate_kernel_pdpt(*idx, restored);
                        }
                    }
                }
            }
            drop(_ptl);
            flush_fb_plan_local(&plan);
            let rollback_mask = build_tlb_target_mask();
            if !fb_shootdown_plan(&plan, rollback_mask) {
                quarantine_fb_range(fb_start, fb_end);
                kerror!(crate::log::LogSubsys::Memory,
                    "FB verification rollback 0x{:x}+0x{:x} quarantine: restore TLB shootdown failed",
                    fb_start, fb_size);
            }
            return false;
        }
    }

    // ── TLB invalidation after releasing table locks ──
    let mask = build_tlb_target_mask();
    if !fb_shootdown_plan(&plan, mask) {
        kwarn!(crate::log::LogSubsys::Memory,
            "FB mapping 0x{:x}+0x{:x}: TLB shootdown failed; rolling back",
            fb_start, fb_size);
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        // Roll back only entries still equal to what this transaction wrote;
        // a concurrent page-table edit must never be clobbered. Propagate
        // the restored PDE values to process roots only when restored.
        for edit in edits.iter().rev() {
            match edit {
                FbEdit::Leaf { ptr, old, new, pde2m } => {
                    let cur = core::ptr::read_volatile(*ptr);
                    if vmm::leaf_entry_matches(cur, *new) {
                        let restored = vmm::leaf_entry_restore(*old, cur);
                        core::ptr::write_volatile(*ptr, restored);
                        if let Some((addr2m, _)) = pde2m {
                            vmm::propagate_kernel_pde(*addr2m, restored);
                        }
                    }
                }
                FbEdit::Pdpt { idx, old, new } => {
                    let ptr = &mut PDPT.0[*idx] as *mut PageTableEntry as *mut u64;
                    let cur = core::ptr::read_volatile(ptr);
                    if vmm::table_entry_matches(cur, *new) {
                        let restored = vmm::table_entry_restore(*old, cur);
                        core::ptr::write_volatile(ptr, restored);
                        vmm::propagate_kernel_pdpt(*idx, restored);
                    }
                }
            }
        }
        drop(_ptl);
        flush_fb_plan_local(&plan);
        // Rollback must also be visible on remote CPUs. If the restore TLB
        // invalidation cannot be confirmed, quarantine the range so it can
        // never be reused with an inconsistent translation.
        if !fb_shootdown_plan(&plan, mask) {
            quarantine_fb_range(fb_start, fb_end);
            kerror!(crate::log::LogSubsys::Memory,
                "FB range 0x{:x}+0x{:x} quarantined: restore TLB shootdown failed; graphics disabled",
                fb_start, fb_size);
        }
        return false;
    }

    ktrace!(crate::log::LogSubsys::Memory,
        "FB mapping 0x{:x}+0x{:x} configured ({} table edit(s))",
        fb_start, fb_size, edits.len());
    true
}

/// Flush the local TLB for the ranges in `plan` (best-effort rollback path).
fn flush_fb_plan_local(plan: &FbMappingPlan) {
    if let Some((start, end)) = plan.low {
        let s = start & !(PAGE_4K - 1);
        let e = (end + PAGE_4K - 1) & !(PAGE_4K - 1);
        let mut va = s;
        while va < e {
            crate::hal::flush_tlb(va);
            va += PAGE_4K;
        }
    }
    if let Some((start, end)) = plan.high {
        let mut va = start;
        while va < end {
            crate::hal::flush_tlb(va);
            va += PAGE_4K;
        }
    }
}

/// Verify that `fb_start+fb_size` is identity mapped UC- supervisor-only in
/// the kernel tables (used by tests and as a post-apply sanity check).
pub fn framebuffer_mapping_verified(fb_start: u64, fb_size: u64) -> bool {
    match fb_mapping_plan(fb_start, fb_size) {
        Some(plan) => framebuffer_mapping_verified_plan(&plan),
        None => false,
    }
}

fn framebuffer_mapping_verified_plan(plan: &FbMappingPlan) -> bool {
    if let Some((low_start, low_end)) = plan.low {
        let first_page = low_start & !(HUGE_PAGE_SIZE - 1);
        let last_page = (low_end - 1) & !(HUGE_PAGE_SIZE - 1);
        let mut page_addr = first_page;
        loop {
            let pd_idx = (page_addr >> 30) as usize;
            if pd_idx >= 4 {
                return false;
            }
            let entry_idx = ((page_addr >> 21) & 0x1ff) as usize;
            let pde_ptr = unsafe {
                &PD[pd_idx].0[entry_idx] as *const PageTableEntry as *const u64
            };
            let pde = unsafe { core::ptr::read_volatile(pde_ptr) };
            if pde & vmm::PTE_PRESENT == 0 || pde & vmm::PTE_USER != 0 {
                return false;
            }
            if pde & vmm::PTE_HUGE != 0 {
                // Huge leaf: effective cache attribute lives on the PDE.
                // Address compare masks PAT (bit 12); A/D bits are ignored.
                if pde & PTE_HUGE_ADDR_MASK != page_addr
                    || pde & vmm::PTE_PCD == 0
                    || pde & vmm::PTE_PWT != 0
                    || pde & PTE_PAT_HUGE != 0
                    || pde & vmm::PTE_WRITABLE == 0
                {
                    return false;
                }
            } else {
                // Split PT: the parent PDE's PCD/PWT are ignored for 4 KiB
                // leaves; verify cache attrs + identity on every leaf instead.
                let pt = vmm::entry_addr(pde);
                let start = low_start.max(page_addr);
                let end = low_end.min(page_addr + HUGE_PAGE_SIZE);
                let first_leaf = ((start - page_addr) / PAGE_4K) as u64;
                let last_leaf = ((end - 1 - page_addr) / PAGE_4K) as u64;
                for leaf in first_leaf..=last_leaf {
                    let va = page_addr + leaf * PAGE_4K;
                    let pte = unsafe { core::ptr::read_volatile((pt + leaf * 8) as *const u64) };
                    if pte & vmm::PTE_PRESENT == 0
                        || pte & vmm::PTE_USER != 0
                        || pte & vmm::PTE_ADDR_MASK != va
                        || pte & vmm::PTE_PCD == 0
                        || pte & vmm::PTE_PWT != 0
                        || pte & PTE_PAT_4K != 0
                        || pte & vmm::PTE_WRITABLE == 0
                    {
                        return false;
                    }
                }
            }
            if page_addr == last_page {
                break;
            }
            page_addr += HUGE_PAGE_SIZE;
        }
    }
    if let Some((hs, he)) = plan.high {
        let first_idx = (hs >> 30) as usize;
        let last_idx = ((he - 1) >> 30) as usize;
        for pdpt_idx in first_idx..=last_idx {
            if pdpt_idx < HIGH_PDPT_BASE
                || pdpt_idx >= HIGH_PDPT_BASE + HIGH_PDPT_ENTRIES
            {
                return false;
            }
            let hi = pdpt_idx - HIGH_PDPT_BASE;
            let pd_addr = unsafe { &PD_HIGH[hi] as *const _ as u64 };
            let pdpt = unsafe {
                core::ptr::read_volatile(&PDPT.0[pdpt_idx] as *const PageTableEntry as *const u64)
            };
            if pdpt & vmm::PTE_PRESENT == 0
                || pdpt & vmm::PTE_HUGE != 0
                || pdpt & vmm::PTE_USER != 0
                || pdpt & vmm::PTE_ADDR_MASK != pd_addr
            {
                return false;
            }
            let seg_start = hs.max((pdpt_idx as u64) << 30);
            let seg_end = he.min(((pdpt_idx as u64) + 1) << 30);
            let mut va = seg_start & !(HUGE_PAGE_SIZE - 1);
            while va < seg_end {
                let pi = ((va >> 21) & 0x1ff) as usize;
                let leaf_ptr = unsafe {
                    &PD_HIGH[hi].0[pi] as *const PageTableEntry as *const u64
                };
                let leaf = unsafe { core::ptr::read_volatile(leaf_ptr) };
                if leaf & vmm::PTE_PRESENT == 0
                    || leaf & vmm::PTE_USER != 0
                    || leaf & vmm::PTE_HUGE == 0
                    || leaf & PTE_HUGE_ADDR_MASK != va
                    || leaf & vmm::PTE_PCD == 0
                    || leaf & vmm::PTE_PWT != 0
                    || leaf & PTE_PAT_HUGE != 0
                    || leaf & vmm::PTE_WRITABLE == 0
                    || leaf & 0x1f_e000 != 0
                {
                    return false;
                }
                va += HUGE_PAGE_SIZE;
            }
        }
    }
    true
}

/// True when `[start, start+size)` is actually mapped in the current active
/// page tables as a present, supervisor-only, identity translation. Used by
/// the panic/crash path before dereferencing a suspected stack pointer,
/// Kthread/KPRCB address or CR3-derived PML4 page.
pub fn kernel_identity_range_mapped(start: u64, size: u64) -> bool {
    if size == 0 || kernel_pml4() == 0 {
        return false;
    }
    // Never accept MMIO holes/reserved firmware space as diagnostic RAM.
    if !crate::memory::is_ram_range(start, size) {
        return false;
    }
    let end = match start.checked_add(size) {
        Some(e) => e,
        None => return false,
    };
    if start < 0x1000 || end > crate::memory::layout::DIRECT_MAP_LIMIT {
        return false;
    }
    let root = crate::hal::read_cr3() & !(PAGE_4K - 1);
    if root == 0 || !identity_table_readable(root) {
        return false;
    }
    let mut page = start & !(PAGE_4K - 1);
    let last = (end - 1) & !(PAGE_4K - 1);
    loop {
        if !active_identity_supervisor_page(root, page) {
            return false;
        }
        if page == last {
            break;
        }
        page += PAGE_4K;
    }
    true
}

/// Validated fixed-width reads for panic/forensic paths. They verify the
/// address is actually mapped supervisor identity memory in the active page
/// tables before touching it (no blind dereference of RSP/CR3/KPRCB values).
pub fn safe_read_u8(addr: u64) -> Option<u8> {
    if !kernel_identity_range_mapped(addr, 1) {
        return None;
    }
    Some(unsafe { core::ptr::read_volatile(addr as *const u8) })
}

pub fn safe_read_u32(addr: u64) -> Option<u32> {
    if addr & 3 != 0 || !kernel_identity_range_mapped(addr, 4) {
        return None;
    }
    Some(unsafe { core::ptr::read_volatile(addr as *const u32) })
}

pub fn safe_read_u64(addr: u64) -> Option<u64> {
    if addr & 7 != 0 || !kernel_identity_range_mapped(addr, 8) {
        return None;
    }
    Some(unsafe { core::ptr::read_volatile(addr as *const u64) })
}

/// Physical page-table frames are read through the identity map during panic
/// diagnostics; reject private holes and out-of-window addresses first.
fn identity_table_readable(phys: u64) -> bool {
    phys >= 0x1000
        && phys < crate::memory::layout::DIRECT_MAP_LIMIT
        && phys & (PAGE_4K - 1) == 0
        && !vmm::is_private_2mb_page(phys & !(HUGE_PAGE_SIZE - 1))
        && crate::memory::is_ram_frame(phys)
        && is_page_table_frame(phys)
}

/// Walk the active 4-level page tables for `va` and require a present,
/// supervisor, identity-mapped leaf covering it.
fn active_identity_supervisor_page(root: u64, va: u64) -> bool {
    if vmm::is_private_2mb_page(va & !(HUGE_PAGE_SIZE - 1)) {
        return false;
    }
    let read_entry = |table: u64, idx: usize| -> Option<u64> {
        if !identity_table_readable(table) {
            return None;
        }
        Some(unsafe {
            core::ptr::read_volatile((table + (idx as u64) * 8) as *const u64)
        })
    };
    let pml4_idx = ((va >> 39) & 0x1ff) as usize;
    let pml4e = match read_entry(root, pml4_idx) {
        Some(e) => e,
        None => return false,
    };
    if pml4e & vmm::PTE_PRESENT == 0 || pml4e & vmm::PTE_HUGE != 0
        || pml4e & 0x7ff0_0000_0000_0000 != 0
    {
        return false;
    }
    let pdpt = vmm::entry_addr(pml4e);
    let pdpt_idx = ((va >> 30) & 0x1ff) as usize;
    let pdpte = match read_entry(pdpt, pdpt_idx) {
        Some(e) => e,
        None => return false,
    };
    if pdpte & vmm::PTE_PRESENT == 0
        || pdpte & 0x7ff0_0000_0000_0000 != 0
    {
        return false;
    }
    if pdpte & vmm::PTE_HUGE != 0 {
        if pdpte & 0x3fff_e000 != 0 {
            return false; // reserved bits must be zero
        }
        let base = vmm::entry_addr_1g(pdpte);
        let phys = base | (va & 0x3fff_ffff);
        return pdpte & vmm::PTE_USER == 0 && phys == va;
    }
    let pd = vmm::entry_addr(pdpte);
    let pd_idx = ((va >> 21) & 0x1ff) as usize;
    let pde = match read_entry(pd, pd_idx) {
        Some(e) => e,
        None => return false,
    };
    if pde & vmm::PTE_PRESENT == 0
        || pde & 0x7ff0_0000_0000_0000 != 0
    {
        return false;
    }
    if pde & vmm::PTE_HUGE != 0 {
        if pde & 0x1f_e000 != 0 {
            return false; // reserved bits must be zero
        }
        let base = vmm::entry_addr_2m(pde);
        let phys = base | (va & 0x1f_ffff);
        return pde & vmm::PTE_USER == 0 && phys == va;
    }
    let pt = vmm::entry_addr(pde);
    let pt_idx = ((va >> 12) & 0x1ff) as usize;
    let pte = match read_entry(pt, pt_idx) {
        Some(e) => e,
        None => return false,
    };
    // Bit 7 is PAT in a 4 KiB PTE, not a huge-page flag.
    pte & vmm::PTE_PRESENT != 0
        && pte & vmm::PTE_USER == 0
        && (pte & vmm::PTE_ADDR_MASK) == va
}

pub unsafe fn init_custom_page_tables() {
    kinfo!(crate::log::LogSubsys::Kernel, "Initializing custom Page Tables...");

    let kernel_flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;
    let dir_flags    = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE;

    // 1. Link PML4[0] → PDPT
    let pdpt_addr = PhysAddr::new(&PDPT as *const _ as u64);
    PML4.0[0].set_addr(pdpt_addr, dir_flags);

    // 2. Link PDPT[0..4] → PD[0..4]
    for (i, pd) in PD.iter().enumerate() {
        let pd_addr = PhysAddr::new(pd as *const _ as u64);
        PDPT.0[i].set_addr(pd_addr, dir_flags);
    }

    // 3. Identity-map 0..4 GiB with supervisor-only 2 MB huge pages.
    // User virtual ranges are carved out of every process root and mapped with
    // private 4 KiB page tables; the shared kernel identity map must never be
    // user-accessible (INV-8 / process isolation).
    for (i, pd) in PD.iter_mut().enumerate().take(4) {
        for j in 0..512usize {
            let addr = (i * 512 + j) as u64 * HUGE_PAGE_SIZE;
            let entry_flags = kernel_flags | PageTableFlags::HUGE_PAGE;
            pd.0[j].set_addr(PhysAddr::new(addr), entry_flags);
        }
    }


    // 3b. Identity-map physical RAM above 4 GiB with supervisor-only 2 MB
    // huge pages into the static PD_HIGH tables. Without this, frames that
    // the buddy allocator reports above 4 GiB fault as soon as the kernel
    // dereferences them after switching to these tables (5 GiB machines).
    let ram_end = crate::memory::max_ram_end();
    if ram_end > 0x1_0000_0000 {
        let capped_end = ram_end
            .saturating_add(HUGE_PAGE_SIZE - 1)
            .min(HIGH_PHYS_LIMIT)
            & !(HUGE_PAGE_SIZE - 1);
        if capped_end > 0x1_0000_0000 {
            let last_pdpt = ((capped_end - 1) >> 30) as usize;
            for pdpt_idx in HIGH_PDPT_BASE..=last_pdpt.min(HIGH_PDPT_BASE + HIGH_PDPT_ENTRIES - 1) {
                let hi = pdpt_idx - HIGH_PDPT_BASE;
                let pd_addr = unsafe { &PD_HIGH[hi] as *const _ as u64 };
                PDPT.0[pdpt_idx].set_addr(
                    PhysAddr::new(pd_addr),
                    PageTableFlags::PRESENT | PageTableFlags::WRITABLE,
                );
                for j in 0..512usize {
                    let addr = (pdpt_idx as u64) * (1u64 << 30) + j as u64 * HUGE_PAGE_SIZE;
                    if addr >= capped_end {
                        break;
                    }
                    let entry_flags = kernel_flags | PageTableFlags::HUGE_PAGE;
                    unsafe {
                        PD_HIGH[hi].0[j].set_addr(PhysAddr::new(addr), entry_flags);
                    }
                }
            }
        }
    }

    // Framebuffer attributes are applied by boot through
    // `configure_framebuffer` (arch must not depend on graphics).

    // 5. Load our PML4 into CR3.
    let pml4_addr = &PML4 as *const _ as u64;
    if pml4_addr & 0xFFF != 0 {
        panic!("PML4 address 0x{:x} not 4 KB-aligned", pml4_addr);
    }
    // Register static kernel table frames as owned page tables.
    let _ = mark_page_table_frame(pml4_addr);
    let _ = mark_page_table_frame(&PDPT as *const _ as u64);
    for pd in PD.iter() {
        let _ = mark_page_table_frame(pd as *const _ as u64);
    }
    for pdh in PD_HIGH.iter() {
        let _ = mark_page_table_frame(pdh as *const _ as u64);
    }
    crate::hal::write_cr3(pml4_addr);
    KERNEL_PML4.store(pml4_addr, core::sync::atomic::Ordering::Release);
    kinfo!(crate::log::LogSubsys::Kernel,
        "Custom Page Tables loaded: 4 GiB identity-mapped, \
         user window 0x{:x}..0x{:x}",
        USER_BASE, USER_LIMIT
    );

    // #650: make the kernel image W^X now that the tables are active.
    protect_kernel_image();
}

// ── Page-table frame ownership registry ─────────────────────────────────
//
// Lock-free bitmap of physical frames that are (or were, until safely freed)
// owned as page tables. Panic diagnostics dereference table frames from CR3 /
// entries only when this registry says the frame is an owned table frame in
// firmware RAM, preventing arbitrary RAM/heap frames from being interpreted as
// page tables. Writes are atomic; readers need no lock or allocation.
const PT_FRAME_MAX_PHYS: u64 = crate::memory::layout::DIRECT_MAP_LIMIT;
const PT_FRAME_WORDS: usize = (PT_FRAME_MAX_PHYS as usize / PAGE_4K as usize) / 64;
static PAGE_TABLE_FRAMES: [core::sync::atomic::AtomicU64; PT_FRAME_WORDS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; PT_FRAME_WORDS];

fn pt_frame_index(phys: u64) -> Option<(usize, usize)> {
    if phys == 0 || phys >= PT_FRAME_MAX_PHYS || phys & (PAGE_4K - 1) != 0 {
        return None;
    }
    let idx = (phys / PAGE_4K) as usize;
    Some((idx / 64, idx % 64))
}

pub fn mark_page_table_frame(phys: u64) -> bool {
    let Some((word, bit)) = pt_frame_index(phys) else { return false; };
    PAGE_TABLE_FRAMES[word].fetch_or(1u64 << bit, core::sync::atomic::Ordering::Release);
    true
}

pub fn unmark_page_table_frame(phys: u64) -> bool {
    let Some((word, bit)) = pt_frame_index(phys) else { return false; };
    let old = PAGE_TABLE_FRAMES[word].fetch_and(!(1u64 << bit), core::sync::atomic::Ordering::AcqRel);
    old & (1u64 << bit) != 0
}

pub fn is_page_table_frame(phys: u64) -> bool {
    let Some((word, bit)) = pt_frame_index(phys) else { return false; };
    PAGE_TABLE_FRAMES[word].load(core::sync::atomic::Ordering::Acquire) & (1u64 << bit) != 0
}

/// Returns true if the 2 MB huge page starting at `addr` overlaps the user window.
///
/// A page overlaps the window if it starts inside [USER_BASE, USER_LIMIT) or
/// its end extends into the window from below.  Because our huge pages are
/// 2 MB-aligned and USER_BASE is 4 MB-aligned, a page either lies entirely
/// inside or entirely outside the window.
/// Make the kernel image W^X when NX is available (#650).
///
/// The identity map covers the image with 2 MiB huge pages
/// (`PRESENT|WRITABLE`). Split the pages that contain `__kernel_start..
/// __kernel_end` and set `NO_EXECUTE` on everything from `__kernel_text_end`
/// (data/bss/dbg) onwards; the text+rodata part stays executable.
pub fn protect_kernel_image() {
    if !crate::arch::x64::features::nx_enabled() {
        return;
    }
    extern "C" {
        static __kernel_start: u8;
        static __kernel_text_end: u8;
        static __kernel_end: u8;
    }
    let start = unsafe { &__kernel_start as *const u8 as u64 } & !(PAGE_4K - 1);
    let text_end = unsafe { &__kernel_text_end as *const u8 as u64 };
    let end = (unsafe { &__kernel_end as *const u8 as u64 } + PAGE_4K - 1) & !(PAGE_4K - 1);

    // Split every huge page that covers the image so page granularity applies.
    let mut huge = start & !(HUGE_PAGE_SIZE - 1);
    while huge < end {
        if split_2mb_page(huge).is_err() {
            // Refuse to leave the kernel image writable+executable after a
            // failed split; W^X is a boot invariant (#650).
            panic!("protect_kernel_image: split 2MB page 0x{:x} failed", huge);
        }
        huge += HUGE_PAGE_SIZE;
    }

    let mut addr = start;
    while addr < end {
        if let Some(entry) = crate::hal::walk_ptes_4k(addr) {
            let phys = entry.addr();
            let mut flags = entry.flags();
            if addr < text_end {
                flags.remove(PageTableFlags::NO_EXECUTE);
            } else {
                flags |= PageTableFlags::NO_EXECUTE;
            }
            entry.set_addr(phys, flags);
            crate::hal::flush_tlb(addr);
        }
        addr += PAGE_4K;
    }
    kdebug!(crate::log::LogSubsys::Memory,
        "Kernel image W^X: text 0x{:x}..0x{:x}, data NX up to 0x{:x}",
        start, text_end, end);
}

/// Walk the active page tables and report the first leaf that is
/// `USER_ACCESSIBLE` but lies outside the Ring-3 user window.
///
/// Returns `(virt, size)` of the offending mapping, or `None` when the audit
/// passes. Intermediate tables are `USER_ACCESSIBLE` by construction (they gate
/// the whole 4 GiB identity map), so only present 4 KiB / 2 MiB / 1 GiB leaves
/// are inspected. NEODOS-09 / #639.
pub fn user_accessible_kernel_mapping() -> Option<(u64, u64)> {
    /// Ranges that legitimately belong to Ring 3: the user window (code,
    /// data, stacks), the per-process heaps, the mmap region, the TEB page and
    /// the NXL library slots.
    fn is_user_owned(virt: u64, size: u64) -> bool {
        let end = virt + size;
        let within = |base: u64, len: u64| virt >= base && end <= base + len;
        within(0x7000, 0x1000) // TEB
            || within(USER_BASE, USER_LIMIT - USER_BASE)
            || within(PROCESS_HEAP_BASE, MAX_HEAP_SLOTS as u64 * PROCESS_HEAP_SIZE)
            || within(MMAP_BASE, MMAP_TOTAL_SIZE)
            || within(0x1e00_0000, 0x20_0000) // NXL slots
    }

    #[inline]
    fn check(virt: u64, size: u64, flags: PageTableFlags, out: &mut Option<(u64, u64)>) {
        if out.is_some() { return; }
        if !flags.contains(PageTableFlags::PRESENT) { return; }
        if !flags.contains(PageTableFlags::USER_ACCESSIBLE) { return; }
        if is_user_owned(virt, size) { return; }
        *out = Some((virt, size));
    }

    let mut out: Option<(u64, u64)> = None;
    let pml4_base = crate::hal::read_cr3() & !0xFFF;
    unsafe {
        let pml4 = &*(pml4_base as *const PageTable);
        for (i, pml4e) in pml4.iter().enumerate() {
            if !pml4e.flags().contains(PageTableFlags::PRESENT) { continue; }
            let pdpt = &*(pml4e.addr().as_u64() as *const PageTable);
            for (j, pdpte) in pdpt.iter().enumerate() {
                if !pdpte.flags().contains(PageTableFlags::PRESENT) { continue; }
                if pdpte.flags().contains(PageTableFlags::HUGE_PAGE) {
                    check(((i << 39) | (j << 30)) as u64, 1 << 30, pdpte.flags(), &mut out);
                    continue;
                }
                let pd = &*(pdpte.addr().as_u64() as *const PageTable);
                for (k, pde) in pd.iter().enumerate() {
                    if !pde.flags().contains(PageTableFlags::PRESENT) { continue; }
                    if pde.flags().contains(PageTableFlags::HUGE_PAGE) {
                        check(((i << 39) | (j << 30) | (k << 21)) as u64, 1 << 21, pde.flags(), &mut out);
                        continue;
                    }
                    let pt = &*(pde.addr().as_u64() as *const PageTable);
                    for (l, pte) in pt.iter().enumerate() {
                        let virt = ((i << 39) | (j << 30) | (k << 21) | (l << 12)) as u64;
                        check(virt, 1 << 12, pte.flags(), &mut out);
                    }
                }
            }
        }
    }
    out
}

// Extend the user-accessible window to cover `base..base+size`.
//
// Both `base` and `base+size` must be 2 MB-aligned and within 0..4 GiB.
// This function updates the PD entries in-place and flushes the TLB via CR3
// ─────────────────────────────────────────────────────────
// 4 KB page-level heap management (on-demand paging)
// ─────────────────────────────────────────────────────────
//
// The heap region (PROCESS_HEAP_BASE .. +MAX_HEAP_SLOTS*PROCESS_HEAP_SIZE)
// is initially identity-mapped via 2 MB huge pages.
// We split those huge pages into 4 KB page tables so we can
// grant/revoke USER_ACCESSIBLE on individual pages.

pub const PAGE_4K: u64 = 4096;

// ─────────────────────────────────────────────────────────
// mmap region (file-backed + anonymous lazy mapping)
// ─────────────────────────────────────────────────────────
// Region: 0x2000_0000 .. 0x2200_0000 (32 MB)
// Above heap (0x1000_0000..0x1C00_0000), within identity-mapped 4 GiB.

pub const MMAP_BASE: u64 = 0x2000_0000;
pub const MMAP_TOTAL_SIZE: u64 = 0x200_0000; // 32 MB
/// Lower half of the mmap window: ordinary anonymous/file VMAs.  The upper
/// half is reserved for section views so section mappings and process VMAs can
/// never alias in the same address space.
pub const MMAP_USER_SIZE: u64 = 0x100_0000; // 16 MB
pub const SECTION_VIEW_BASE: u64 = MMAP_BASE + MMAP_USER_SIZE;
pub const SECTION_VIEW_SIZE: u64 = MMAP_TOTAL_SIZE - MMAP_USER_SIZE;

/// Check if a virtual address falls within the mmap region.
pub fn is_mmap_virtual_addr(virt: u64) -> bool {
    (MMAP_BASE..MMAP_BASE + MMAP_TOTAL_SIZE).contains(&virt)
}

/// Split all 2 MB huge pages in the mmap region for 4 KB demand paging.
pub fn init_mmap_demand_paging() {
    let mut count = 0;
    let end = MMAP_BASE + MMAP_TOTAL_SIZE;
    let mut addr = MMAP_BASE;
    while addr < end {
        if split_2mb_page(addr).is_err() {
            kerror!(crate::log::LogSubsys::Memory, "MMAP split @ 0x{:x} FAILED", addr);
        } else {
            count += 1;
        }
        addr += HUGE_PAGE_SIZE;
    }
    kdebug!(crate::log::LogSubsys::Memory, "MMAP region: {} huge pages split for 4 KB demand paging", count);
}

/// Allocate a physical 4 KB page and map it as USER_ACCESSIBLE at `virt`.
/// `virt` must be in the mmap range and 4 KB-aligned.
/// PTE flags for a mmap page: USER + PRESENT, writable only when the VMA
/// allows it, and NX whenever the CPU supports it (W^X, #819 / #639).
pub(crate) fn mmap_pte_flags(writable: bool) -> u64 {
    let mut flags = 0x4; // USER_ACCESSIBLE (PRESENT comes from map_page)
    if writable {
        flags |= 0x2;
    }
    if crate::arch::x64::features::nx_enabled() {
        flags |= 1u64 << 63;
    }
    flags
}

pub fn mmap_alloc_page(virt: u64, writable: bool) -> Option<u64> {
    if !is_mmap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return None;
    }
    let _fault = FAULT_LOCK.lock();
    // Another CPU may have populated the page while we were queued.
    if let Some(raw) = vmm::walk_pte_raw_in_root(vmm::active_root(), virt) {
        if raw & PTE_PRESENT != 0 && raw & PTE_USER != 0 {
            return Some(vmm::entry_addr(raw));
        }
    }
    let phys = crate::hal::alloc_page();
    if phys.is_null() { return None; }
    let phys_u64 = phys as u64;
    unsafe { core::ptr::write_bytes(phys_u64 as *mut u8, 0, PAGE_4K as usize); }
    let rc = crate::hal::map_page(phys_u64, virt, mmap_pte_flags(writable));
    if rc != 0 {
        crate::hal::free_page(phys);
        return None;
    }
    Some(phys_u64)
}

/// Free a single 4 KB mmap page: unmap, invalidate remote TLBs, then release
/// the frame only after every target acknowledged (or quarantine on timeout).
pub fn mmap_free_page(virt: u64) {
    if !is_mmap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return;
    }
    let root = vmm::active_root();
    let raw = {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let entry = match vmm::walk_pte_in_root(root, virt) {
            Some(e) => e,
            None => return,
        };
        let raw = unsafe { core::ptr::read_volatile(entry as *const _ as *const u64) };
        if raw & PTE_PRESENT == 0 || raw & PTE_SW_OWNED == 0 {
            return;
        }
        entry.set_unused();
        raw
    };
    let phys = vmm::entry_addr(raw);
    if shootdown_single_page(virt) {
        crate::hal::free_page(phys as *mut u8);
    } else {
        defer_free_frame(virt, virt + PAGE_4K, phys);
    }
}

/// Unmap an owned range in an explicit root in bounded chunks.  Each chunk is
/// unmapped first, then a single shootdown is performed, and only after a
/// successful ACK are its frames returned to the buddy allocator.
/// TLB shootdown targets for user mappings owned by an explicit root: only
/// CPUs currently running that address space can hold translations for it.
/// Every CR3 install records its root in `ACTIVE_ROOT` and flushes non-global
/// entries, so unrelated CPUs must not receive (and spin on) an IPI.
fn tlb_mask_for_root(root: u64) -> u64 {
    let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    let online = crate::arch::x64::cpu_local::online_mask();
    let root = root & vmm::PTE_ADDR_MASK;
    if root == 0 {
        return 0;
    }
    let mut mask = 0u64;
    for cpu in 0..crate::arch::x64::cpu_local::MAX_CPUS {
        if cpu == my_cpu || (online & (1u64 << cpu)) == 0 {
            continue;
        }
        if vmm::active_root_on_cpu(cpu) == root {
            mask |= 1u64 << cpu;
        }
    }
    mask
}

fn unmap_owned_range_in_root(root: u64, start: u64, end: u64) -> u32 {
    let root = root & PTE_ADDR_MASK;
    if root == 0 {
        return 0;
    }
    // Never touch a root that has already been destroyed/unregistered.
    if root != (kernel_pml4() & PTE_ADDR_MASK) && !vmm::root_is_registered(root) {
        return 0;
    }
    let root_mask = tlb_mask_for_root(root);
    let mut addr = start & !(PAGE_4K - 1);
    // Round the exclusive end UP so a non-page-aligned range also revokes the
    // final partial page instead of silently leaving it mapped (#940/#943 C8).
    let end = (end.saturating_add(PAGE_4K - 1)) & !(PAGE_4K - 1);
    let mut unmapped = 0u32;
    const CHUNK: usize = 64;
    let mut addrs = [0u64; CHUNK];
    let mut physes = [0u64; CHUNK];
    let mut owned = [false; CHUNK];

    while addr < end {
        let chunk_start = addr;
        let mut n = 0usize;
        {
            let _ptl = vmm::PAGE_TABLE_LOCK.lock();
            let is_kernel = root == (kernel_pml4() & PTE_ADDR_MASK);
            if !is_kernel && !vmm::root_is_registered(root) {
                break;
            }
            while addr < end && n < CHUNK {
                if let Some(entry) = vmm::walk_pte_in_root(root, addr) {
                    let raw = unsafe { core::ptr::read_volatile(entry as *const _ as *const u64) };
                    // Clear every present user leaf in this user range.  Owned
                    // frames are freed only after successful shootdown; shared
                    // frames (section views) are unmapped but stay owned by the
                    // SectionManager (#956).
                    if raw & PTE_PRESENT != 0 && raw & PTE_USER != 0 {
                        let is_owned = raw & PTE_SW_OWNED != 0 && raw & PTE_SW_SHARED == 0;
                        entry.set_unused();
                        addrs[n] = addr;
                        physes[n] = if is_owned { vmm::entry_addr(raw) } else { 0 };
                        owned[n] = is_owned;
                        n += 1;
                    }
                }
                addr += PAGE_4K;
            }
        }
        if n > 0 {
            let last = addrs[n - 1] + PAGE_4K;
            let ok = shootdown_range_with_mask(chunk_start, last, root_mask);
            for i in 0..n {
                if owned[i] {
                    if ok {
                        crate::hal::free_page(physes[i] as *mut u8);
                    } else {
                        defer_free_frame(addrs[i], addrs[i] + PAGE_4K, physes[i]);
                    }
                }
            }
            unmapped += n as u32;
        }
    }
    unmapped
}

fn unmap_owned_range(start: u64, end: u64) -> u32 {
    unmap_owned_range_in_root(vmm::active_root(), start, end)
}

/// Unmap and free owned mmap pages in an explicit owner root.  Used by section
/// views so teardown acts on the creator's address space, never on whichever
/// process happens to be current.
pub fn unmap_mmap_range_in_root(root: u64, start: u64, end: u64) -> u32 {
    let s = start.max(MMAP_BASE);
    let e = end.min(MMAP_BASE + MMAP_TOTAL_SIZE);
    unmap_owned_range_in_root(root, s, e)
}

/// Free all mmap pages in the range `[start, end)` in the active root.
pub fn mmap_free_range(start: u64, end: u64) {
    let _ = unmap_mmap_range_in_root(vmm::active_root(), start, end);
}

/// Handle a page fault for on-demand mmap page allocation (anonymous + file-backed).
/// Called from the page fault handler.
pub fn handle_mmap_page_fault(virt: u64, user: bool, write: bool) -> bool {
    if !user { return false; }
    if !is_mmap_virtual_addr(virt) { return false; }

    let aligned = virt & !(PAGE_4K - 1);

    // Look up the VMA for this address
    let region = crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut scheduler = s.lock();
        if let Some(ep) = scheduler.current_eprocess_mut() {
            for r in &ep.mmap_regions {
                if aligned >= r.base && aligned < r.base + r.len {
                    return Some(*r);
                }
            }
        }
        None
    });

    let region = match region {
        Some(r) => r,
        None => return false,
    };

    // Check write protection
    if write && region.prot & 2 == 0 {
        kerror!(crate::log::LogSubsys::Memory, "Write fault on read-only page @ 0x{:x}", aligned);
        return false;
    }

    // Split 2 MB page if needed (PTE doesn't exist yet)
    if crate::hal::walk_ptes_4k(aligned).is_none() && split_2mb_page(aligned).is_err() {
        return false;
    }

    let handled = if region.flags & 1 != 0 {
        // Anonymous: allocate zero-filled page
        match mmap_alloc_page(aligned, region.prot & 2 != 0) {
            Some(phys) => {
                ktrace!(crate::log::LogSubsys::Memory, "Demand-alloc anon 4K @ 0x{:x} → phys 0x{:x}", aligned, phys);
                true
            }
            None => false,
        }
    } else {
        // File-backed: load the relevant block from disk
        load_file_mmap_page(aligned, &region)
    };
    if !handled {
        return false;
    }
    // TOCTOU guard (#943 C5): munmap may have removed the VMA while we were
    // populating the page.  If so, revoke the just-installed mapping instead
    // of leaving a stray PTE outside any VMA.
    let still_mapped = crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut scheduler = s.lock();
        scheduler.current_eprocess_mut().is_some_and(|ep| {
            ep.mmap_regions
                .iter()
                .any(|r| aligned >= r.base && aligned < r.base + r.len)
        })
    });
    if !still_mapped {
        mmap_free_page(aligned);
        return false;
    }
    true
}

/// File-backed mmap loader registered by the VFS layer at boot. Arch must not
/// depend on globals/VFS (INV-1); the boot code wires the hook after mounting.
type MmapFileLoader = fn(u64, u8, u32, u32, u64, u16) -> bool;

static MMAP_FILE_LOADER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

pub fn set_mmap_file_loader(loader: MmapFileLoader) {
    MMAP_FILE_LOADER.store(loader as usize, core::sync::atomic::Ordering::Release);
}

fn load_file_mmap_page(virt: u64, region: &MmapRegion) -> bool {
    let raw = MMAP_FILE_LOADER.load(core::sync::atomic::Ordering::Acquire);
    if raw == 0 {
        return false;
    }
    // SAFETY: only `set_mmap_file_loader` writes this slot, with a valid
    // function pointer of this exact type.
    let loader: MmapFileLoader = unsafe { core::mem::transmute(raw) };
    loader(
        virt,
        region.drive,
        region.inode,
        region.file_size,
        region.base,
        region.prot,
    )
}

/// Split a 2 MB huge page at `virt` into 512 × 4 KB page table entries.
///
/// Process-private ranges (TEB/user window/heap/NXL/mmap) are split only in the
/// active root.  Kernel-only ranges split the shared kernel PD and propagate
/// the new shared PT pointer to every registered process root.
static SPLIT_LOCK: crate::hal::x64::irql::IfMutex<()> = crate::hal::x64::irql::IfMutex::new(());

/// Acquire SPLIT_LOCK without creating an IPI/tlb-shootdown cycle. A CPU
/// holding SPLIT_LOCK can be waiting for our TLB shootdown ACK; waiting for
/// the lock with IF=0 or blindly disabling interrupts would never service
/// that inbound shootdown. While spinning we inline-service shootdown slots
/// and preserve caller IF/IRQL (IfMutex::try_lock restores IF on failure).
fn lock_split() -> crate::hal::x64::irql::IfMutexGuard<'static, ()> {
    loop {
        if let Some(guard) = SPLIT_LOCK.try_lock() {
            return guard;
        }
        crate::arch::x64::ipi::service_inbound_tlb_shootdowns_inline();
        core::hint::spin_loop();
    }
}

pub fn split_2mb_page(virt: u64) -> Result<(), ()> {
    let addr2m = virt & !(HUGE_PAGE_SIZE - 1);
    if vmm::is_private_virt(addr2m) {
        split_private_2mb_page(addr2m)
    } else {
        split_kernel_2mb_page(addr2m)
    }
}

fn split_private_2mb_page(addr2m: u64) -> Result<(), ()> {
    // Serialize PDE observation + PT allocation; without this two CPUs can
    // both see HUGE_PAGE and leak one of the new page tables.
    let _split = lock_split();
    let _ptl = vmm::PAGE_TABLE_LOCK.lock();
    let root = vmm::active_root();
    let pd = vmm::private_pd_for_2mb(root, addr2m).ok_or(())?;
    let idx = ((addr2m >> 21) & 0x1ff) as usize;
    let pde = unsafe { vmm::read_raw(pd, idx) };
    if vmm::entry_present(pde) && pde & vmm::PTE_HUGE == 0 {
        return Ok(()); // Already split
    }
    if vmm::entry_present(pde) && pde & vmm::PTE_HUGE != 0 {
        let pt = vmm::alloc_zero_table().ok_or(())?;
        // Only the low 2 MiB identity page must remain present after a split
        // (kernel low memory / trampoline / TEB base).  Heap, mmap, NXL and
        // user windows are demand-paged: leave every leaf non-present so the
        // first Ring 3 access faults and allocates a private zeroed frame (#940).
        // Populating identity leaves here would keep `phys == virt` mappings
        // present (no #PF, munmap cannot revoke them, and W^X is lost).
        if addr2m == 0 {
            let huge_base = vmm::entry_addr_2m(pde);
            let huge_flags = pde & !vmm::PTE_ADDR_MASK;
            let pat_4k = if pde & PTE_PAT_HUGE != 0 { PTE_PAT_4K } else { 0 };
            for i in 0..512u64 {
                let leaf_phys = huge_base + i * PAGE_4K;
                // Identity leaves stay supervisor-only; user leaves are installed
                // explicitly by map_user_page_active with W^X permissions.
                let leaf_flags = (huge_flags & !(vmm::PTE_HUGE | PTE_USER | PTE_SW_OWNED | PTE_SW_SHARED))
                    | PTE_PRESENT | pat_4k;
                unsafe { vmm::write_raw(pt, i as usize, vmm::make_entry(leaf_phys, leaf_flags)); }
            }
        }
        let new_flags = (pde & !(vmm::PTE_ADDR_MASK | vmm::PTE_HUGE))
            | PTE_PRESENT | PTE_WRITABLE | PTE_USER;
        unsafe { vmm::write_raw(pd, idx, vmm::make_entry(pt, new_flags)); }
    } else {
        let pt = vmm::alloc_zero_table().ok_or(())?;
        let new_flags = PTE_PRESENT | PTE_WRITABLE | PTE_USER;
        unsafe { vmm::write_raw(pd, idx, vmm::make_entry(pt, new_flags)); }
    }
    crate::hal::flush_tlb(addr2m);
    ktrace!(crate::log::LogSubsys::Memory, "Split private 2MB page @ 0x{:x}", addr2m);
    Ok(())
}

fn split_kernel_2mb_page(addr2m: u64) -> Result<(), ()> {
    // Serialize the entire publish -> remote shootdown -> commit/rollback
    // transaction so a concurrent split never observes an uncommitted PT as
    // "already split" and proceeds to mutate a table that may be rolled back.
    let _split = lock_split();
    let (pd, pd_idx, pde, pt, new_pde) = {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let kroot = kernel_pml4();
        if kroot == 0 {
            return Err(());
        }
        let pml4e = unsafe { vmm::read_raw(kroot, 0) };
        if !vmm::entry_present(pml4e) || pml4e & vmm::PTE_HUGE != 0 {
            return Err(());
        }
        let pdpt = vmm::entry_addr(pml4e);
        let pdpt_idx = ((addr2m >> 30) & 0x1ff) as usize;
        if pdpt_idx >= 4 {
            return Err(());
        }
        let pdpe = unsafe { vmm::read_raw(pdpt, pdpt_idx) };
        if !vmm::entry_present(pdpe) || pdpe & vmm::PTE_HUGE != 0 {
            return Err(());
        }
        let pd = vmm::entry_addr(pdpe);
        let pd_idx = ((addr2m >> 21) & 0x1ff) as usize;
        let pde = unsafe { vmm::read_raw(pd, pd_idx) };
        if !vmm::entry_present(pde) {
            return Err(());
        }
        if pde & vmm::PTE_HUGE == 0 {
            return Ok(()); // Already committed split
        }

        let huge_base = vmm::entry_addr_2m(pde);
        let huge_flags = pde & !vmm::PTE_ADDR_MASK;
        let pat_4k = if pde & PTE_PAT_HUGE != 0 { PTE_PAT_4K } else { 0 };
        let pt = vmm::alloc_zero_table().ok_or(())?;
        for i in 0..512u64 {
            let leaf_phys = huge_base + i * PAGE_4K;
            let leaf_flags = (huge_flags & !(vmm::PTE_HUGE | PTE_USER | vmm::PTE_SW_OWNED | vmm::PTE_SW_SHARED))
                | PTE_PRESENT | pat_4k;
            unsafe { vmm::write_raw(pt, i as usize, vmm::make_entry(leaf_phys, leaf_flags)); }
        }
        let new_flags = (pde & !(vmm::PTE_ADDR_MASK | vmm::PTE_HUGE | PTE_USER))
            | PTE_PRESENT | PTE_WRITABLE;
        let new_pde = vmm::make_entry(pt, new_flags);
        unsafe { vmm::write_raw(pd, pd_idx, new_pde); }
        // Every process root that copied this 2 MB kernel PDE now points at
        // the same shared PT page.
        vmm::propagate_kernel_pde(addr2m, new_pde);
        (pd, pd_idx, pde, pt, new_pde)
    };
    crate::hal::flush_tlb(addr2m);
    let mask = build_tlb_target_mask();
    if mask != 0 {
        if crate::arch::x64::ipi::tlb_shootdown(addr2m, addr2m + HUGE_PAGE_SIZE, mask).is_err() {
            // Roll back only if the entry is still exactly our publication;
            // never clobber a concurrent modification. The rollback itself is
            // a new publication and requires its own full remote invalidation
            // before the PT frame can be reclaimed.
            let rolled_back = {
                let _ptl = vmm::PAGE_TABLE_LOCK.lock();
                let cur = unsafe { vmm::read_raw(pd, pd_idx) };
                if vmm::table_entry_matches(cur, new_pde) {
                    let restored = vmm::table_entry_restore(pde, cur);
                    unsafe { vmm::write_raw(pd, pd_idx, restored); }
                    vmm::propagate_kernel_pde(addr2m, restored);
                    true
                } else {
                    false
                }
            };
            crate::hal::flush_tlb(addr2m);
            if rolled_back {
                let rollback_mask = build_tlb_target_mask();
                let rollback_ok = rollback_mask == 0
                    || crate::arch::x64::ipi::tlb_shootdown(
                        addr2m, addr2m + HUGE_PAGE_SIZE, rollback_mask,
                    ).is_ok();
                if rollback_ok {
                    vmm::free_table(pt);
                } else {
                    // A CPU may still hold a paging-structure reference to the
                    // restored-then-removed PT. Quarantine it until a later
                    // full shootdown succeeds; never return it to buddy now.
                    defer_free_table(addr2m, addr2m + HUGE_PAGE_SIZE, pt);
                }
                kwarn!(crate::log::LogSubsys::Memory,
                    "split_kernel_2mb_page shootdown timeout @ 0x{:x}; rolled back (pt_quarantined={})",
                    addr2m, !rollback_ok);
            } else {
                // Concurrent modification won the race. Never quarantine/free
                // the PT if any live root still references it.
                if vmm::table_referenced_by_any_root(addr2m, pt) {
                    kwarn!(crate::log::LogSubsys::Memory,
                        "split_kernel_2mb_page rollback conflict @ 0x{:x}; PT still referenced, kept", addr2m);
                } else {
                    defer_free_table(addr2m, addr2m + HUGE_PAGE_SIZE, pt);
                    kwarn!(crate::log::LogSubsys::Memory,
                        "split_kernel_2mb_page rollback conflict @ 0x{:x}; PT quarantined", addr2m);
                }
            }
            return Err(());
        }
    }
    ktrace!(crate::log::LogSubsys::Memory, "Split kernel 2MB page @ 0x{:x}", addr2m);
    Ok(())
}

/// Set USER_ACCESSIBLE on the PD entry covering `virt` in the active root.
pub fn set_pd_user_accessible(virt: u64, user: bool) -> Result<(), ()> {
    let addr2m = virt & !(HUGE_PAGE_SIZE - 1);
    let root = vmm::active_root();
    {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let pml4e = unsafe { vmm::read_raw(root, ((virt >> 39) & 0x1ff) as usize) };
        if !vmm::entry_present(pml4e) || pml4e & vmm::PTE_HUGE != 0 {
            return Err(());
        }
        let pdpt = vmm::entry_addr(pml4e);
        let pdpe = unsafe { vmm::read_raw(pdpt, ((virt >> 30) & 0x1ff) as usize) };
        if !vmm::entry_present(pdpe) || pdpe & vmm::PTE_HUGE != 0 {
            return Err(());
        }
        let pd = vmm::entry_addr(pdpe);
        let idx = ((virt >> 21) & 0x1ff) as usize;
        let pde = unsafe { vmm::read_raw(pd, idx) };
        if !vmm::entry_present(pde) || pde & vmm::PTE_HUGE != 0 {
            // Never mark a 2 MiB huge leaf user-accessible wholesale.
            return Err(());
        }
        let new_pde = if user { pde | PTE_USER } else { pde & !PTE_USER };
        if new_pde != pde {
            unsafe { vmm::write_raw(pd, idx, new_pde); }
        }
    }
    crate::hal::flush_tlb(addr2m);
    let mask = build_tlb_target_mask();
    if mask != 0 {
        crate::arch::x64::ipi::tlb_shootdown(
            addr2m, addr2m + HUGE_PAGE_SIZE, mask,
        ).map_err(|_| ())?;
    }
    Ok(())
}

/// Check if a virtual address falls within any process's heap range.
pub fn is_heap_virtual_addr(virt: u64) -> bool {
    virt >= PROCESS_HEAP_BASE
        && virt < PROCESS_HEAP_BASE + MAX_HEAP_SLOTS as u64 * PROCESS_HEAP_SIZE
}

/// Initialize the heap region for on-demand 4 KB paging:
/// split every 2 MB huge page covering the heap slots (a 12 MiB slot spans
/// six huge pages, not just its first page).
pub fn init_heap_demand_paging() {
    let total = MAX_HEAP_SLOTS as u64 * PROCESS_HEAP_SIZE;
    let pages = (total + HUGE_PAGE_SIZE - 1) / HUGE_PAGE_SIZE;
    for i in 0..pages {
        let virt = PROCESS_HEAP_BASE + i * HUGE_PAGE_SIZE;
        if split_2mb_page(virt).is_err() {
            kerror!(crate::log::LogSubsys::Memory, "Split heap huge page {} @ 0x{:x} FAILED", i, virt);
        }
    }
    kdebug!(crate::log::LogSubsys::Memory, "Heap {} huge pages split for 4 KB demand paging ({} slots)", pages, MAX_HEAP_SLOTS);
}

/// Allocate a physical 4 KB page and map it as USER_ACCESSIBLE at `virt`.
/// `virt` must be in the heap range and 4 KB-aligned.
/// Returns the physical address mapped, or `None` on OOM.
pub fn heap_alloc_page(virt: u64) -> Option<u64> {
    if !is_heap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return None;
    }
    let _fault = FAULT_LOCK.lock();
    if let Some(raw) = vmm::walk_pte_raw_in_root(vmm::active_root(), virt) {
        if raw & PTE_PRESENT != 0 && raw & PTE_USER != 0 {
            return Some(vmm::entry_addr(raw));
        }
    }
    let phys = crate::hal::alloc_page();
    if phys.is_null() { return None; }
    let phys_u64 = phys as u64;
    // Never hand stale contents to a new process.
    unsafe { core::ptr::write_bytes(phys_u64 as *mut u8, 0, PAGE_4K as usize); }
    // PRESENT | WRITABLE | USER_ACCESSIBLE, plus NX when the CPU supports it:
    // heap data is never executable (W^X, NEODOS-09 / #639).
    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    let rc = crate::hal::map_page(phys_u64, virt, 0x6 | nx);
    if rc != 0 {
        crate::hal::free_page(phys);
        return None;
    }
    // MEM-PROC (#274): count this resident page against its heap slot.
    if let Some(slot) = heap_slot_of(virt) {
        HEAP_SLOT_RESIDENT[slot].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    Some(phys_u64)
}

/// Free a 4 KB heap page: clear its PTE, invalidate remote TLBs, release frame.
pub fn heap_free_page(virt: u64) {
    if !is_heap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return;
    }
    let root = vmm::active_root();
    let raw = {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        let entry = match vmm::walk_pte_in_root(root, virt) {
            Some(e) => e,
            None => return,
        };
        let raw = unsafe { core::ptr::read_volatile(entry as *const _ as *const u64) };
        if raw & PTE_PRESENT == 0 || raw & PTE_SW_OWNED == 0 {
            return;
        }
        entry.set_unused();
        raw
    };
    let phys = vmm::entry_addr(raw);
    if shootdown_single_page(virt) {
        crate::hal::free_page(phys as *mut u8);
    } else {
        defer_free_frame(virt, virt + PAGE_4K, phys);
    }
    // MEM-PROC (#274): drop this page from its heap slot's resident count.
    if let Some(slot) = heap_slot_of(virt) {
        let _ = HEAP_SLOT_RESIDENT[slot].fetch_update(
            core::sync::atomic::Ordering::Relaxed,
            core::sync::atomic::Ordering::Relaxed,
            |v| Some(v.saturating_sub(1)));
    }
}

/// Free all heap pages in the range `[start, end)`.
pub fn heap_free_range(start: u64, end: u64) {
    let s = start.max(PROCESS_HEAP_BASE);
    let e = end.min(PROCESS_HEAP_BASE + MAX_HEAP_SLOTS as u64 * PROCESS_HEAP_SIZE);
    if s >= e { return; }
    let freed_pages = unmap_owned_range(s, e);
    // MEM-PROC (#274): subtract the freed pages from the owning heap slot.
    if freed_pages > 0 {
        if let Some(slot) = heap_slot_of(s) {
            let _ = HEAP_SLOT_RESIDENT[slot].fetch_update(
                core::sync::atomic::Ordering::Relaxed,
                core::sync::atomic::Ordering::Relaxed,
                |v| Some(v.saturating_sub(freed_pages)));
        }
    }
}

/// Handle a page fault for the TEB page at 0x7000.
/// Returns true if the fault was handled.
pub fn handle_teb_page_fault(virt: u64) -> bool {
    if (0x7000..0x8000).contains(&virt) {
        let aligned = virt & !(PAGE_4K - 1);
        let root = vmm::active_root();
        if root == 0 || root == kernel_pml4() {
            return false;
        }
        if let Some(raw) = vmm::walk_pte_raw_in_root(root, aligned) {
            if raw & PTE_PRESENT != 0 && raw & PTE_USER != 0 {
                return true;
            }
        }
        // A process must already own a root and slot; never populate a global
        // TEB for kernel/idle contexts.
        let (pid, tid) = (crate::scheduler::current_pid(), crate::scheduler::current_tid());
        if pid == 0 || !setup_teb_in_root(root, pid, tid) {
            return false;
        }
        // The exception layer may initialize extra TEB fields through the hook.
        crate::hal::safe::with_user_access(|| teb_writer_hook(aligned));
        true
    } else {
        false
    }
}

/// Handle a page fault for on-demand heap allocation.
/// Called from the page fault handler.
/// Returns true if the fault was handled (instruction will be re-executed).
pub fn handle_heap_page_fault(virt: u64, user: bool, write: bool) -> bool {
    if !is_heap_virtual_addr(virt) || !user {
        return false;
    }
    let aligned = virt & !(PAGE_4K - 1);
    // #949: only the current process's heap_base..heap_break may fault in a
    // page.  Never accept another slot or a page past brk.
    let (heap_base, heap_break) = crate::scheduler::current_process_heap_range();
    if heap_base == 0 || aligned < heap_base || aligned >= heap_break {
        return false;
    }
    let root = vmm::active_root();
    if root == 0 || root == kernel_pml4() {
        return false;
    }
    // Ensure the private page table exists; never map another process's slot.
    if vmm::walk_pte_in_root(root, aligned).is_none() && split_2mb_page(aligned).is_err() {
        return false;
    }
    match heap_alloc_page(aligned) {
        Some(phys) => {
            // TOCTOU guard (#943 C5): brk shrink may have lowered heap_break
            // while we were populating this page.  Revoke the mapping if the
            // range is no longer committed.
            let (_, now_break) = crate::scheduler::current_process_heap_range();
            if aligned >= now_break {
                heap_free_page(aligned);
                return false;
            }
            kdebug!(crate::log::LogSubsys::Memory,
                "Demand-alloc 4K @ 0x{:x} → phys 0x{:x} (write={})",
                aligned, phys, write);
            true
        }
        None => false,
    }
}

/// Map a physical MMIO region at a chosen virtual address within 0..4 GiB.
/// The virtual address must be 4 KB-aligned and the range must fit within one
/// 2 MB huge page (the caller must split it first via `split_2mb_page`).
/// Each 4 KB page gets `flags` (e.g. PRESENT|WRITABLE|NO_CACHE for MMIO).
pub fn map_mmio_4k(virt: u64, phys: u64, size: u64, flags: PageTableFlags) -> bool {
    if size == 0 {
        return true;
    }
    if virt & (PAGE_4K - 1) != 0 || phys & (PAGE_4K - 1) != 0 {
        return false;
    }
    let pages = match size.checked_add(PAGE_4K - 1).map(|n| n & !(PAGE_4K - 1)) {
        Some(n) => n / PAGE_4K,
        None => return false,
    };
    if pages == 0 || pages > 512 {
        return false;
    }
    let end = match virt.checked_add(pages * PAGE_4K) {
        Some(e) => e,
        None => return false,
    };
    if phys.checked_add(pages * PAGE_4K).is_none() {
        return false;
    }
    let flag_bits = flags.bits();
    let mut old_raw = [0u64; 512];
    let mut applied = 0usize;
    {
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        // Prevalidate every target PTE before any mutation.
        for i in 0..pages as usize {
            let v = virt + (i as u64) * PAGE_4K;
            let pte = match crate::hal::walk_ptes_4k(v) {
                Some(e) => e,
                None => return false,
            };
            old_raw[i] = unsafe { core::ptr::read_volatile(pte as *const _ as *const u64) };
        }
        for i in 0..pages as usize {
            let v = virt + (i as u64) * PAGE_4K;
            let pte = match crate::hal::walk_ptes_4k(v) {
                Some(e) => e,
                None => break,
            };
            pte.set_addr(PhysAddr::new(phys + (i as u64) * PAGE_4K), flags);
            applied = i + 1;
        }
    }
    if applied != pages as usize {
        // Should not happen: the PTs were validated under the same lock.
        let _ptl = vmm::PAGE_TABLE_LOCK.lock();
        for i in 0..applied {
            let v = virt + (i as u64) * PAGE_4K;
            if let Some(pte) = crate::hal::walk_ptes_4k(v) {
                let ptr = pte as *const _ as *mut u64;
                let cur = unsafe { core::ptr::read_volatile(ptr) };
                let expected = ((phys + (i as u64) * PAGE_4K) & vmm::PTE_ADDR_MASK) | flag_bits;
                if vmm::leaf_entry_matches(cur, expected) {
                    let restored = vmm::leaf_entry_restore(old_raw[i], cur);
                    unsafe { core::ptr::write_volatile(ptr, restored); }
                }
            }
        }
        return false;
    }
    for i in 0..pages as usize {
        crate::hal::flush_tlb(virt + (i as u64) * PAGE_4K);
    }
    let mask = build_tlb_target_mask();
    if mask != 0
        && crate::arch::x64::ipi::tlb_shootdown(virt, end, mask).is_err()
    {
        // Restore only entries still equal to our publication; never clobber
        // concurrent edits. Then flush local and retry shootdown for rollback.
        {
            let _ptl = vmm::PAGE_TABLE_LOCK.lock();
            for i in 0..pages as usize {
                let v = virt + (i as u64) * PAGE_4K;
                let expected = ((phys + (i as u64) * PAGE_4K) & vmm::PTE_ADDR_MASK) | flag_bits;
                if let Some(pte) = crate::hal::walk_ptes_4k(v) {
                    let ptr = pte as *const _ as *mut u64;
                    let cur = unsafe { core::ptr::read_volatile(ptr) };
                    if vmm::leaf_entry_matches(cur, expected) {
                        let restored = vmm::leaf_entry_restore(old_raw[i], cur);
                        unsafe { core::ptr::write_volatile(ptr, restored); }
                    }
                }
            }
        }
        for i in 0..pages as usize {
            crate::hal::flush_tlb(virt + (i as u64) * PAGE_4K);
        }
        if mask != 0 {
            let _ = crate::arch::x64::ipi::tlb_shootdown(virt, end, mask);
        }
        kwarn!(crate::log::LogSubsys::Memory,
            "map_mmio_4k shootdown timeout 0x{:x}..0x{:x}; rolled back", virt, end);
        return false;
    }
    true
}

// ── Tests ────────────────────────────────────────────────────────────────

// SMP split serialization test worker (shared explicit process root).
static SPLIT_TEST_ROOT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SPLIT_TEST_ADDR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SPLIT_TEST_READY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SPLIT_TEST_GO: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SPLIT_TEST_DONE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SPLIT_TEST_RESULT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

// Concurrent-fault test worker: both CPUs fault on the same mmap page of the
// same shared process root at the same time (#943 C4).
static FAULT_TEST_ROOT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FAULT_TEST_ADDR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FAULT_TEST_READY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FAULT_TEST_GO: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FAULT_TEST_PHYS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

unsafe extern "C" fn fault_test_worker(_arg: u64) {
    use core::sync::atomic::Ordering;
    let root = FAULT_TEST_ROOT.load(Ordering::Acquire);
    let addr = FAULT_TEST_ADDR.load(Ordering::Acquire);
    vmm::install_root(root);
    FAULT_TEST_READY.store(1, Ordering::Release);
    while FAULT_TEST_GO.load(Ordering::Acquire) == 0 {
        unsafe { crate::hal::raw::raw_pause(); }
    }
    let phys = mmap_alloc_page(addr, true).unwrap_or(0);
    FAULT_TEST_PHYS.store(phys, Ordering::Release);
    let kroot = kernel_pml4();
    if kroot != 0 {
        vmm::install_root(kroot);
    }
}

unsafe extern "C" fn split_test_worker(_arg: u64) {
    use core::sync::atomic::Ordering;
    let root = SPLIT_TEST_ROOT.load(Ordering::Acquire);
    vmm::install_root(root);
    SPLIT_TEST_READY.store(1, Ordering::Release);
    while SPLIT_TEST_GO.load(Ordering::Acquire) == 0 {
        unsafe { crate::hal::raw::raw_pause(); }
    }
    let r = split_2mb_page(SPLIT_TEST_ADDR.load(Ordering::Acquire));
    SPLIT_TEST_RESULT.store(if r.is_ok() { 1 } else { 0 }, Ordering::Release);
    SPLIT_TEST_DONE.store(1, Ordering::Release);
    let kroot = kernel_pml4();
    if kroot != 0 {
        vmm::install_root(kroot);
    }
}

// Shared-kernel split worker: contends for SPLIT_LOCK while the BSP holds it
// waiting for this CPU's TLB shootdown ACK. Regression for the circular wait
// where an IF=0 lock spinner cannot service inbound shootdowns.
static SHARED_SPLIT_ADDR2: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SHARED_SPLIT_GO: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SHARED_SPLIT_DONE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SHARED_SPLIT_OK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

unsafe extern "C" fn shared_split_worker(_arg: u64) {
    use core::sync::atomic::Ordering;
    while SHARED_SPLIT_GO.load(Ordering::Acquire) == 0 {
        core::hint::spin_loop();
    }
    let r = split_2mb_page(SHARED_SPLIT_ADDR2.load(Ordering::Acquire));
    SHARED_SPLIT_OK.store(if r.is_ok() { 1 } else { 0 }, Ordering::Release);
    SHARED_SPLIT_DONE.store(1, Ordering::Release);
}

/// Regression tests for #331: the TLB target mask must never re-acquire the
/// scheduler lock from within the process-exit page-free path.
pub fn register_paging_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("walk_ptes_4k_rejects_missing_intermediate_table", {
        // The boot identity map occupies the bottom of the canonical range.
        test_eq!(crate::hal::walk_ptes_4k(0x0000_7f80_0000_0000).is_none(), true);
    });

    test_case!("tlb_target_mask_excludes_self", {
        // Second argument is the online bitmap (contiguous normal case).
        test_eq!(tlb_target_mask(0, 0b01), 0b0);
        test_eq!(tlb_target_mask(0, 0b11), 0b10);
        test_eq!(tlb_target_mask(1, 0b11), 0b01);
        test_eq!(tlb_target_mask(0, 0b1111), 0b1110);
        test_eq!(tlb_target_mask(3, 0b1111), 0b0111);
        // Non-contiguous online set (e.g. CPU1 missing): only online id 2 targeted.
        test_eq!(tlb_target_mask(0, 0b0101), 0b0100);
        test_eq!(tlb_target_mask(2, 0b0101), 0b0001);
    });

    test_case!("tlb_mask_for_root_targets_only_active_cpus", {
        let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
        let my_root = vmm::active_root();
        let mask = tlb_mask_for_root(my_root);
        test_eq!(mask & (1u64 << my_cpu), 0);
        // A root installed on no remote CPU needs no remote IPIs.
        let unmapped_root = 0x0000_0DEA_D000_0000u64;
        test_eq!(tlb_mask_for_root(unmapped_root), 0);
        test_eq!(tlb_mask_for_root(0), 0);
        for cpu in 0..crate::arch::x64::cpu_local::MAX_CPUS {
            if cpu != my_cpu && vmm::active_root_on_cpu(cpu) == my_root {
                test_true!(mask & (1u64 << cpu) != 0);
            } else {
                test_eq!(mask & (1u64 << cpu), 0);
            }
        }
    });

    test_case!("tlb_target_mask_empty_on_up", {
        test_eq!(tlb_target_mask(0, 0), 0);
        test_eq!(tlb_target_mask(0, 0b01), 0);
    });

    test_case!("tlb_target_mask_is_lock_free", {
        // #331: build_tlb_target_mask() is called from terminate_current() /
        // recycle_terminated() while the global SCHEDULER lock is already held.
        // It must not re-acquire that non-reentrant lock. Holding the lock and
        // calling it here would self-deadlock before the fix.
        crate::hal::without_interrupts(|| {
            let guard = crate::scheduler::current_scheduler().lock();
            let mask = build_tlb_target_mask();
            // Keep the guard alive across the call (do not let NLL drop it early).
            let _ = guard.current_tid;
            // On any real machine the mask must exclude the calling CPU.
            let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
            let _ = mask & !(1u64 << my_cpu);
        });
    });

    test_case!("tlb_target_mask_pure_under_scheduler_lock", {
        // The pure helper is the lock-free core of build_tlb_target_mask();
        // calling it with the scheduler lock held must be trivial.
        let value = crate::hal::without_interrupts(|| {
            let guard = crate::scheduler::current_scheduler().lock();
            let v = tlb_target_mask(0, 0b11);
            let _ = guard.current_tid;
            v
        });
        test_eq!(value, 0b10);
    });

    test_case!("address_space_private_backing_same_va", {
        let root_a = create_address_space().expect("root A");
        let root_b = create_address_space().expect("root B");
        let phys_a = vmm::alloc_zero_table().expect("frame A");
        let phys_b = vmm::alloc_zero_table().expect("frame B");
        test_true!(phys_a != phys_b);
        unsafe {
            core::ptr::write_bytes(phys_a as *mut u8, 0xA1, PAGE_4K as usize);
            core::ptr::write_bytes(phys_b as *mut u8, 0xB2, PAGE_4K as usize);
        }
        // Same virtual address in both address spaces, different physical frames.
        test_true!(map_user_page_in_root(root_a, phys_a, USER_BASE, 0x6, true, false).is_ok());
        test_true!(map_user_page_in_root(root_b, phys_b, USER_BASE, 0x6, true, false).is_ok());
        let ea = vmm::walk_pte_raw_in_root(root_a, USER_BASE).unwrap();
        let eb = vmm::walk_pte_raw_in_root(root_b, USER_BASE).unwrap();
        test_eq!(vmm::entry_addr(ea), phys_a);
        test_eq!(vmm::entry_addr(eb), phys_b);
        test_eq!(unsafe { *(phys_a as *const u8) }, 0xA1);
        test_eq!(unsafe { *(phys_b as *const u8) }, 0xB2);
        // A page mapped only in A is not visible in B, and both roots enforce U.
        let (fa, _) = vmm::effective_user_access(root_a, USER_BASE).unwrap();
        test_true!(fa & PTE_USER != 0);
        test_eq!(vmm::effective_user_access(root_b, USER_BASE + PAGE_4K).is_some(), false);
        test_true!(destroy_address_space(root_a));
        test_true!(destroy_address_space(root_b));
    });

    test_case!("address_space_kernel_mappings_supervisor_only", {
        let root = create_address_space().expect("root");
        // Kernel image identity mapping must be present but never USER reachable.
        test_true!(vmm::effective_user_access(root, 0x400_0000).is_none());
        // Low memory identity (except TEB) stays supervisor.
        test_true!(vmm::effective_user_access(root, 0x8000).is_none());
        // Foreign process heap/NXL slots are unmapped in a fresh root.
        test_true!(vmm::walk_pte_raw_in_root(root, PROCESS_HEAP_BASE)
            .map(|e| e & PTE_PRESENT != 0).unwrap_or(false) == false);
        test_true!(vmm::walk_pte_raw_in_root(root, MMAP_BASE)
            .map(|e| e & PTE_PRESENT != 0).unwrap_or(false) == false);
        // The shared kernel root itself must not expose the NXL template,
        // low TEB page or user window to Ring 3.
        let kroot = kernel_pml4();
        test_true!(vmm::effective_user_access(kroot, NXL_REGION_BASE).is_none());
        test_true!(vmm::effective_user_access(kroot, 0x7000).is_none());
        test_true!(vmm::effective_user_access(kroot, USER_BASE).is_none());
        test_true!(destroy_address_space(root));
    });

    test_case!("address_space_stack_has_guard_and_wx_pages", {
        let root = create_address_space().expect("root");
        let top = USER_STACK_TOP;
        test_true!(map_user_stack_in_root(root, top));
        let stack_start = top - USER_STACK_SIZE;
        // First page below the stack is an unmapped guard hole.
        test_true!(vmm::effective_user_access(root, stack_start).is_none());
        // The rest of the stack is mapped RW and NX (W^X).
        let (sflags, _) = vmm::effective_user_access(root, stack_start + PAGE_4K).unwrap();
        test_true!(sflags & PTE_USER != 0);
        test_true!(sflags & PTE_WRITABLE != 0);
        if crate::arch::x64::features::nx_enabled() {
            test_true!(sflags & PTE_NX != 0);
        }
        // Data-only pages stay writable and NX regardless of the requested
        // executable bit being false; executable pages keep NX clear.
        let page = USER_BASE + 0x1000;
        test_true!(map_fresh_user_page_in_root(root, page, 0x6).is_some());
        test_true!(protect_user_page_in_root(root, page, true, false));
        let (wflags, _) = vmm::effective_user_access(root, page).unwrap();
        test_true!(wflags & PTE_WRITABLE != 0);
        if crate::arch::x64::features::nx_enabled() {
            test_true!(wflags & PTE_NX != 0);
        }
        test_true!(protect_user_page_in_root(root, page, false, true));
        let (xflags, _) = vmm::effective_user_access(root, page).unwrap();
        test_true!(xflags & PTE_WRITABLE == 0);
        if crate::arch::x64::features::nx_enabled() {
            test_true!(xflags & PTE_NX == 0);
        }
        test_true!(destroy_address_space(root));
    });

    test_case!("address_space_destroy_reclaims_all_frames", {
        let before = crate::memory::stats().free_pages;
        test_eq!(pending_free_count(), 0);
        test_eq!(pending_free_drop_count(), 0);
        // Repeat so a per-root leak (root + PDPT + PDs + PTs + stack pages)
        // stands out far above any concurrent allocation on another CPU.
        for _ in 0..4 {
            let root = create_address_space().expect("root");
            test_true!(map_user_stack_in_root(root, USER_STACK_TOP));
            test_true!(setup_teb_in_root(root, 77, 88));
            test_true!(destroy_address_space(root));
        }
        let after = crate::memory::stats().free_pages;
        // Small SMP noise tolerance; leaking one root costs dozens of frames.
        test_true!(after + 16 >= before);
    });

    test_case!("split_2mb_page_serialized_smp", {
        use core::sync::atomic::Ordering;
        struct Guards {
            prev: u64,
            root: u64,
        }
        impl Drop for Guards {
            fn drop(&mut self) {
                crate::scheduler::SCHED_TEST_MODE.store(false, Ordering::Relaxed);
                x86_64::instructions::interrupts::disable();
                vmm::install_root(self.prev);
                let _ = destroy_address_space(self.root);
            }
        }
        let prev = vmm::active_root();
        let root = create_address_space().expect("root");
        let _guards = Guards { prev, root };
        vmm::install_root(root);

        let addr = MMAP_BASE;
        SPLIT_TEST_ROOT.store(root, Ordering::Release);
        SPLIT_TEST_ADDR.store(addr, Ordering::Release);
        SPLIT_TEST_READY.store(0, Ordering::Release);
        SPLIT_TEST_GO.store(0, Ordering::Release);
        SPLIT_TEST_DONE.store(0, Ordering::Release);
        SPLIT_TEST_RESULT.store(0, Ordering::Release);

        let online = crate::arch::x64::cpu_local::online_mask();
        let has_remote = (online & !1u64) != 0;
        let remote_mask = if has_remote {
            let m = online & !1u64;
            1u64 << m.trailing_zeros()
        } else {
            0
        };
        let before = crate::memory::stats().free_pages;
        crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Relaxed);
        x86_64::instructions::interrupts::enable();
        let expected = if has_remote {
            let e = crate::arch::x64::ipi::call_function_async_start(
                split_test_worker, 0, remote_mask,
            ).map_err(|_| "ipi start")?;
            while SPLIT_TEST_READY.load(Ordering::Acquire) == 0 {
                unsafe { crate::hal::raw::raw_pause(); }
            }
            Some(e)
        } else {
            None
        };
        SPLIT_TEST_GO.store(1, Ordering::Release);
        let bsp_ok = split_2mb_page(addr).is_ok();
        if let Some(token) = expected {
            crate::arch::x64::ipi::call_function_async_wait(token)
                .map_err(|_| "ipi wait")?;
            test_eq!(SPLIT_TEST_DONE.load(Ordering::Acquire), 1);
            test_eq!(SPLIT_TEST_RESULT.load(Ordering::Acquire), 1);
        }
        test_true!(bsp_ok);
        let after = crate::memory::stats().free_pages;
        // Exactly one page-table frame allocated for the shared 2 MB split.
        test_eq!(before.saturating_sub(after), 1);
        test_true!(vmm::walk_pte_raw_in_root(root, addr).is_some());
    });

    test_case!("split_shared_kernel_tables_services_shootdown_while_locking", {
        use core::sync::atomic::Ordering;
        let online = crate::arch::x64::cpu_local::online_mask();
        let remote_mask = online & !1u64;
        if remote_mask == 0 {
            return Ok::<(), &'static str>(());
        }
        let a1: u64 = 0x0C00_0000;
        let a2: u64 = 0x0C20_0000;
        let idx1 = ((a1 >> 21) & 0x1ff) as usize;
        let idx2 = ((a2 >> 21) & 0x1ff) as usize;
        let old1 = unsafe { core::ptr::read_volatile(&PD[0].0[idx1] as *const PageTableEntry as *const u64) };
        let old2 = unsafe { core::ptr::read_volatile(&PD[0].0[idx2] as *const PageTableEntry as *const u64) };
        if old1 & vmm::PTE_PRESENT == 0 || old1 & vmm::PTE_HUGE == 0
            || old2 & vmm::PTE_PRESENT == 0 || old2 & vmm::PTE_HUGE == 0
        {
            return Ok::<(), &'static str>(());
        }
        SHARED_SPLIT_ADDR2.store(a2, Ordering::Release);
        SHARED_SPLIT_GO.store(0, Ordering::Release);
        SHARED_SPLIT_DONE.store(0, Ordering::Release);
        SHARED_SPLIT_OK.store(0, Ordering::Release);
        crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Relaxed);
        let token = crate::arch::x64::ipi::call_function_async_start(
            shared_split_worker, 0, remote_mask,
        ).map_err(|_| "ipi start")?;
        SHARED_SPLIT_GO.store(1, Ordering::Release);
        let bsp_ok = split_2mb_page(a1).is_ok();
        let wait_ok = crate::arch::x64::ipi::call_function_async_wait(token).is_ok();
        crate::scheduler::SCHED_TEST_MODE.store(false, Ordering::Relaxed);
        let remote_ok = SHARED_SPLIT_DONE.load(Ordering::Acquire) == 1
            && SHARED_SPLIT_OK.load(Ordering::Acquire) == 1;
        // Restore the shared kernel huge mappings and free the split PTs only
        // after remote quiescence/shootdown.
        let (pt1, pt2) = unsafe {
            let _ptl = vmm::PAGE_TABLE_LOCK.lock();
            let new1 = core::ptr::read_volatile(&PD[0].0[idx1] as *const PageTableEntry as *const u64);
            let new2 = core::ptr::read_volatile(&PD[0].0[idx2] as *const PageTableEntry as *const u64);
            core::ptr::write_volatile(&mut PD[0].0[idx1] as *mut PageTableEntry as *mut u64, old1);
            core::ptr::write_volatile(&mut PD[0].0[idx2] as *mut PageTableEntry as *mut u64, old2);
            vmm::propagate_kernel_pde(a1, old1);
            vmm::propagate_kernel_pde(a2, old2);
            (
                if new1 & vmm::PTE_PRESENT != 0 && new1 & vmm::PTE_HUGE == 0 { vmm::entry_addr(new1) } else { 0 },
                if new2 & vmm::PTE_PRESENT != 0 && new2 & vmm::PTE_HUGE == 0 { vmm::entry_addr(new2) } else { 0 },
            )
        };
        let mask = build_tlb_target_mask();
        let ok1 = mask == 0 || crate::arch::x64::ipi::tlb_shootdown(
            a1, a1 + HUGE_PAGE_SIZE, mask,
        ).is_ok();
        let ok2 = mask == 0 || crate::arch::x64::ipi::tlb_shootdown(
            a2, a2 + HUGE_PAGE_SIZE, mask,
        ).is_ok();
        if pt1 != 0 {
            if ok1 {
                vmm::free_table(pt1);
            } else {
                defer_free_table(a1, a1 + HUGE_PAGE_SIZE, pt1);
                test_true!(false);
            }
        }
        if pt2 != 0 {
            if ok2 {
                vmm::free_table(pt2);
            } else {
                defer_free_table(a2, a2 + HUGE_PAGE_SIZE, pt2);
                test_true!(false);
            }
        }
        test_true!(bsp_ok);
        test_true!(wait_ok);
        test_true!(remote_ok);
        Ok::<(), &'static str>(())
    });

    test_case!("mmap_concurrent_fault_allocates_one_frame_smp", {
        use core::sync::atomic::Ordering;
        struct Guards { prev: u64, root: u64 }
        impl Drop for Guards {
            fn drop(&mut self) {
                crate::scheduler::SCHED_TEST_MODE.store(false, Ordering::Relaxed);
                x86_64::instructions::interrupts::disable();
                vmm::install_root(self.prev);
                let _ = destroy_address_space(self.root);
            }
        }
        let online = crate::arch::x64::cpu_local::online_mask();
        let remote_mask = online & !1u64;
        if remote_mask == 0 {
            return Ok::<(), &'static str>(());
        }
        let remote = 1u64 << remote_mask.trailing_zeros();
        let prev = vmm::active_root();
        let root = create_address_space().expect("root");
        let _guards = Guards { prev, root };
        vmm::install_root(root);
        let addr = MMAP_BASE + 0x4000;
        FAULT_TEST_ROOT.store(root, Ordering::Release);
        FAULT_TEST_ADDR.store(addr, Ordering::Release);
        FAULT_TEST_READY.store(0, Ordering::Release);
        FAULT_TEST_GO.store(0, Ordering::Release);
        FAULT_TEST_PHYS.store(0, Ordering::Release);
        crate::scheduler::SCHED_TEST_MODE.store(true, Ordering::Relaxed);
        x86_64::instructions::interrupts::enable();
        let expected = crate::arch::x64::ipi::call_function_async_start(
            fault_test_worker, 0, remote,
        ).map_err(|_| "ipi start")?;
        while FAULT_TEST_READY.load(Ordering::Acquire) == 0 {
            unsafe { crate::hal::raw::raw_pause(); }
        }
        FAULT_TEST_GO.store(1, Ordering::Release);
        let bsp_phys = mmap_alloc_page(addr, true).expect("bsp fault");
        crate::arch::x64::ipi::call_function_async_wait(expected).map_err(|_| "ipi wait")?;
        let remote_phys = FAULT_TEST_PHYS.load(Ordering::Acquire);
        test_eq!(remote_phys, bsp_phys);
        let raw = vmm::walk_pte_raw_in_root(root, addr).unwrap_or(0);
        test_eq!(vmm::entry_addr(raw), bsp_phys);
        test_true!(raw & PTE_PRESENT != 0);
        // Only one owned frame exists for this PTE; a duplicate would leak.
        // (The page is shared by the test root and reclaimed on destroy.)
        Ok::<(), &'static str>(())
    });

    test_case!("tlb_local_invalidation_runs_with_zero_remote_mask", {
        // #943 P0: range shootdown with an empty remote mask must still
        // invalidate the calling CPU's TLB.  Cache a translation, unmap the
        // PTE without flushing, then require the old translation to be gone.
        let va = MMAP_BASE + 0x1F_F000;
        let phys = mmap_alloc_page(va, true).expect("mmap_alloc_page");
        let value = crate::hal::safe::with_user_access(|| unsafe {
            (va as *mut u8).write_volatile(0x5A);
            (va as *const u8).read_volatile()
        });
        test_eq!(value, 0x5A);
        // Unmap the leaf without flushing to model unmap_owned_range_in_root.
        {
            let e = crate::hal::walk_ptes_4k(va).expect("leaf");
            e.set_unused();
        }
        let ok = shootdown_range_with_mask(va, va + PAGE_4K, 0);
        test_true!(ok);
        let after = crate::hal::safe::with_user_access(|| {
            crate::arch::x64::probe::probe_read_u8(va)
        });
        test_true!(after.is_none());
        if ok {
            crate::hal::free_page(phys as *mut u8);
        } else {
            defer_free_frame(va, va + PAGE_4K, phys);
        }
    });

    test_case!("page_table_frame_ownership_registry", {
        let frame = vmm::alloc_zero_table().expect("table frame");
        test_true!(is_page_table_frame(frame));
        // A fresh data frame is not marked as a table frame.
        let data = crate::hal::alloc_page() as u64;
        test_true!(data != 0);
        test_true!(!is_page_table_frame(data));
        crate::hal::free_page(data as *mut u8);
        vmm::free_table(frame);
        test_true!(!is_page_table_frame(frame));
    });

    test_case!("address_space_destroy_refuses_active_root", {
        let root = create_address_space().expect("root");
        let prev = vmm::active_root();
        vmm::install_root(root);
        test_true!(!destroy_address_space(root));
        vmm::install_root(prev);
        test_true!(destroy_address_space(root));
    });

    test_case!("heap_fault_rejects_foreign_slot_and_past_brk", {
        use crate::arch::x64::vmm;
        let root = create_address_space().expect("root");
        let base = PROCESS_HEAP_BASE;
        let saved = unsafe {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved = (ep.address_space.root, ep.heap_base, ep.heap_break);
            ep.address_space.root = root;
            ep.heap_base = base;
            ep.heap_break = base + PAGE_4K;
            saved
        };
        vmm::install_root(root);
        let foreign = PROCESS_HEAP_BASE + (MAX_HEAP_SLOTS as u64 - 1) * PROCESS_HEAP_SIZE;
        test_true!(!handle_heap_page_fault(base + PAGE_4K, true, true)); // past break
        test_true!(!handle_heap_page_fault(foreign, true, true));       // other slot
        test_true!(handle_heap_page_fault(base, true, true));           // own break
        // #940: the heap page must be a private zeroed frame, not identity.
        let heap_raw = vmm::walk_pte_raw_in_root(root, base).expect("heap PTE");
        test_true!(heap_raw & vmm::PTE_PRESENT != 0);
        test_true!(heap_raw & vmm::PTE_USER != 0);
        test_true!(heap_raw & vmm::PTE_SW_OWNED != 0);
        let heap_phys = vmm::entry_addr(heap_raw);
        test_true!(heap_phys != base);
        if crate::arch::x64::features::nx_enabled() {
            test_true!(heap_raw & vmm::PTE_NX != 0);
        }
        unsafe {
            let bytes = core::slice::from_raw_parts(heap_phys as *const u8, PAGE_4K as usize);
            test_true!(bytes.iter().all(|&b| b == 0));
        }
        vmm::install_root(kernel_pml4());
        heap_slot_reset(0);
        unsafe {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.address_space.root = saved.0;
                ep.heap_base = saved.1;
                ep.heap_break = saved.2;
            }
        }
        test_true!(destroy_address_space(root));
    });

    test_case!("mmap_anon_fault_allocates_zeroed_private_frame_and_unmaps", {
        use crate::arch::x64::vmm;
        use crate::scheduler::MmapRegion;
        // Boot split of the kernel root must leave heap/mmap leaves unpresent.
        let kroot = kernel_pml4();
        test_true!(vmm::walk_pte_raw_in_root(kroot, PROCESS_HEAP_BASE)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);
        test_true!(vmm::walk_pte_raw_in_root(kroot, MMAP_BASE)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);

        let root = create_address_space().expect("root");
        let prev_root = vmm::active_root();
        let saved = unsafe {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let ep = lock.find_eprocess_mut(0).expect("boot eprocess");
            let saved = (
                ep.address_space.root,
                ep.mmap_regions.clone(),
                ep.mmap_next,
            );
            ep.address_space.attach_root(root);
            ep.mmap_regions.clear();
            ep.mmap_next = MMAP_BASE;
            saved
        };
        let region = MmapRegion {
            base: 0,
            len: PAGE_4K,
            prot: 3,
            flags: 1,
            drive: 0,
            inode: 0,
            file_size: 0,
        };
        let base = unsafe {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            lock.find_eprocess_mut(0).unwrap().mmap_add(region).expect("vma")
        };
        vmm::install_root(root);

        // No present leaf before the fault; no identity mapping at all.
        test_true!(vmm::walk_pte_raw_in_root(root, base)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);
        test_true!(handle_mmap_page_fault(base, true, true));

        let raw = vmm::walk_pte_raw_in_root(root, base).expect("mmap PTE");
        test_true!(raw & vmm::PTE_PRESENT != 0);
        test_true!(raw & vmm::PTE_USER != 0);
        test_true!(raw & vmm::PTE_WRITABLE != 0);
        test_true!(raw & vmm::PTE_SW_OWNED != 0);
        if crate::arch::x64::features::nx_enabled() {
            test_true!(raw & vmm::PTE_NX != 0);
        }
        let phys = vmm::entry_addr(raw);
        test_true!(phys != base);
        test_true!(phys < MMAP_BASE || phys >= MMAP_BASE + MMAP_TOTAL_SIZE);
        unsafe {
            let bytes = core::slice::from_raw_parts(phys as *const u8, PAGE_4K as usize);
            test_true!(bytes.iter().all(|&b| b == 0));
        }

        // munmap revokes both the VMA mapping and the leaf, freeing the frame.
        mmap_free_range(base, base + PAGE_4K);
        test_true!(vmm::walk_pte_raw_in_root(root, base)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);
        // The local TLB must really be invalidated: a stale translation would
        // let this read succeed through the probe instead of faulting.
        let stale = crate::hal::safe::with_user_access(|| {
            crate::arch::x64::probe::probe_read_u8(base)
        });
        test_true!(stale.is_none());

        vmm::install_root(prev_root);
        unsafe {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.find_eprocess_mut(0) {
                ep.address_space.root = saved.0;
                ep.mmap_regions = saved.1;
                ep.mmap_next = saved.2;
            }
        }
        test_true!(destroy_address_space(root));
    });
}

static TEB_WRITER_HOOK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_teb_writer(hook: fn(u64)) {
    TEB_WRITER_HOOK.store(hook as usize, core::sync::atomic::Ordering::Release);
}

fn teb_writer_hook(addr: u64) {
    let raw = TEB_WRITER_HOOK.load(core::sync::atomic::Ordering::Acquire);
    if raw != 0 {
        let f: fn(u64) = unsafe { core::mem::transmute(raw) };
        f(addr);
    }
}
