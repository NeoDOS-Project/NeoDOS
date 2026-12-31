//! Virtual-memory-manager primitives for per-process address spaces.
//!
//! A process address space owns a private PML4 root.  Kernel mappings are
//! copied as supervisor-only references (shared page-table pages where the
//! kernel region is already split), while every Ring-3 virtual range gets a
//! private PDPT/PD/PT hierarchy.  User mappings carry two software-only bits:
//!
//! * `PTE_SW_OWNED`  – the physical frame belongs to this address space and is
//!   returned to the buddy allocator when the space is destroyed;
//! * `PTE_SW_SHARED` – the frame is an immutable shared library page and must
//!   not be freed with the process.
//!
//! All operations take the root physical address explicitly, so a process can
//! be prepared or torn down without installing its CR3 on the current CPU.

use core::sync::atomic::{AtomicU64, Ordering};
use alloc::vec::Vec;
use crate::hal::x64::irql::IfMutex;
use x86_64::structures::paging::page_table::PageTableEntry;
use x86_64::structures::paging::PageTableFlags;
use x86_64::PhysAddr;

use super::paging::{
    HUGE_PAGE_SIZE, MAX_HEAP_SLOTS, MMAP_BASE, MMAP_TOTAL_SIZE, NXL_REGION_BASE,
    NXL_REGION_SIZE, PAGE_4K, PROCESS_HEAP_BASE, PROCESS_HEAP_SIZE, USER_BASE, USER_LIMIT,
};
use crate::arch::x64::cpu_local::MAX_CPUS;

// ── Raw x86_64 entry bits (kept explicit because several bits are software) ──

pub const PTE_PRESENT: u64 = 1 << 0;
pub const PTE_WRITABLE: u64 = 1 << 1;
pub const PTE_USER: u64 = 1 << 2;
pub const PTE_PWT: u64 = 1 << 3;
pub const PTE_PCD: u64 = 1 << 4;
/// Bit 7: PS (huge page) in PDE/PD, but PAT index bit in a 4 KiB PTE.
pub const PTE_HUGE: u64 = 1 << 7;
/// Explicit alias for bit 7 when used as the 4 KiB PAT index.
pub const PTE_PAT_4K: u64 = 1 << 7;
/// PAT index bit in 2 MiB/1 GiB huge PDEs/PDPTEs.
pub const PTE_PAT_HUGE: u64 = 1 << 12;
pub const PTE_GLOBAL: u64 = 1 << 8;
/// Hardware-set Accessed/Dirty bits. Non-leaf entries only have Accessed;
/// leaf PTEs (4 KiB and huge) have both Accessed and Dirty.
pub const PTE_ACCESSED: u64 = 1 << 5;
pub const PTE_DIRTY: u64 = 1 << 6;
pub const PTE_LEAF_HW_BITS: u64 = PTE_ACCESSED | PTE_DIRTY;
/// Software bit: the leaf physical frame is owned by the address space.
pub const PTE_SW_OWNED: u64 = 1 << 9;
/// Software bit: the leaf physical frame is an immutable shared page.
pub const PTE_SW_SHARED: u64 = 1 << 10;
pub const PTE_NX: u64 = 1 << 63;
pub const PTE_ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
/// Physical-address mask for a 2 MiB huge PDE leaf.  Bits 12..20 are not part
/// of the address: bit 12 is PAT and bits 13..20 are reserved.  Using
/// `PTE_ADDR_MASK` here would fold PAT=1 into the physical base (+0x1000).
pub const PTE_HUGE_2M_ADDR_MASK: u64 = 0x000f_ffff_ffe0_0000;
/// Physical-address mask for a 1 GiB huge PDPTE leaf (bit 12 is PAT).
pub const PTE_HUGE_1G_ADDR_MASK: u64 = 0x000f_ffff_c000_0000;

/// Raw flags for an intermediate (PDPT/PD) table entry.
#[inline]
pub const fn dir_flags() -> u64 {
    PTE_PRESENT | PTE_WRITABLE | PTE_USER
}

/// True when the raw entry is present.
#[inline]
pub const fn entry_present(entry: u64) -> bool {
    entry & PTE_PRESENT != 0
}

/// Physical address encoded in a table entry (4 KiB leaf or table pointer).
/// Do not use this on a huge leaf: bit 12 is the PAT bit there and is excluded
/// by [`entry_addr_2m`]/[`entry_addr_1g`].
#[inline]
pub const fn entry_addr(entry: u64) -> u64 {
    entry & PTE_ADDR_MASK
}

/// Physical base of a 2 MiB huge leaf entry (excludes PAT bit 12).
#[inline]
pub const fn entry_addr_2m(entry: u64) -> u64 {
    entry & PTE_HUGE_2M_ADDR_MASK
}

/// Physical base of a 1 GiB huge leaf entry (excludes PAT bit 12).
#[inline]
pub const fn entry_addr_1g(entry: u64) -> u64 {
    entry & PTE_HUGE_1G_ADDR_MASK
}

/// True when a non-leaf table entry still denotes the expected publication.
/// Hardware may set Accessed (but never Dirty) on a paging-structure entry.
#[inline]
pub fn table_entry_matches(current: u64, expected: u64) -> bool {
    (current & !PTE_ACCESSED) == (expected & !PTE_ACCESSED)
}

/// True when a leaf PTE (4 KiB or huge) still denotes the expected mapping.
/// Hardware may set Accessed and Dirty at any time after installation.
#[inline]
pub fn leaf_entry_matches(current: u64, expected: u64) -> bool {
    (current & !PTE_LEAF_HW_BITS) == (expected & !PTE_LEAF_HW_BITS)
}

/// Compose a non-leaf rollback value while preserving the hardware-owned
/// Accessed bit from the current entry.
#[inline]
pub fn table_entry_restore(old: u64, current: u64) -> u64 {
    if old & PTE_PRESENT == 0 {
        return old & !PTE_ACCESSED;
    }
    // Preserve hardware Accessed already observed on the old mapping as well
    // as any Accessed the temporary mapping accumulated before rollback.
    (old & !PTE_ACCESSED) | ((old | current) & PTE_ACCESSED)
}

/// Compose a leaf rollback value while preserving hardware-owned A/D bits.
/// A non-present rollback target never inherits A/D bits (which would leave
/// stray non-zero bits in an absent entry).
#[inline]
pub fn leaf_entry_restore(old: u64, current: u64) -> u64 {
    if old & PTE_PRESENT == 0 {
        return old & !PTE_LEAF_HW_BITS;
    }
    // Restore must not forget Accessed/Dirty that the old live mapping already
    // had: union them with hardware bits accumulated by the temporary entry.
    (old & !PTE_LEAF_HW_BITS) | ((old | current) & PTE_LEAF_HW_BITS)
}

/// Build a raw entry from a physical address and flags.
#[inline]
pub const fn make_entry(phys: u64, flags: u64) -> u64 {
    (phys & PTE_ADDR_MASK) | flags
}

/// True when `virt` belongs to a range whose page tables are private to a
/// process (the low 2 MiB low-memory/TEB page, user window, heap, NXL, mmap).
#[inline]
pub fn is_private_2mb_page(addr2m: u64) -> bool {
    let low = 0u64;
    let teb = 0u64;
    let user = USER_BASE & !(HUGE_PAGE_SIZE - 1);
    let user_end = USER_LIMIT;
    let heap = PROCESS_HEAP_BASE;
    let heap_end = PROCESS_HEAP_BASE + MAX_HEAP_SLOTS as u64 * PROCESS_HEAP_SIZE;
    let nxl = NXL_REGION_BASE;
    let nxl_end = NXL_REGION_BASE + NXL_REGION_SIZE;
    let mmap = MMAP_BASE;
    let mmap_end = MMAP_BASE + MMAP_TOTAL_SIZE;
    (addr2m == low)
        || (addr2m == teb)
        || (addr2m >= user && addr2m < user_end)
        || (addr2m >= heap && addr2m < heap_end)
        || (addr2m >= nxl && addr2m < nxl_end)
        || (addr2m >= mmap && addr2m < mmap_end)
}

#[inline]
pub fn is_private_virt(virt: u64) -> bool {
    is_private_2mb_page(virt & !(HUGE_PAGE_SIZE - 1))
}

// ── Active root tracking ─────────────────────────────────────────────────

static ACTIVE_ROOT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ROOTS: IfMutex<Vec<u64>> = IfMutex::new(Vec::new());

/// Serializes page-table structural modifications and root teardown so two
/// CPUs cannot race a shared PT/PDE allocation or walk a root while it is
/// being destroyed (#943 C4/C6/C7).  Never held across a TLB shootdown.
pub static PAGE_TABLE_LOCK: IfMutex<()> = IfMutex::new(());

#[inline]
pub fn current_cpu_index() -> usize {
    if crate::hal::safe::GsBase::read() == 0 {
        return 0;
    }
    let id = unsafe { crate::arch::x64::cpu_local::this_cpu_id() as usize };
    if id < MAX_CPUS { id } else { 0 }
}

/// Record the root that hardware CR3 now points at on this CPU.
pub fn note_root_installed(root: u64) {
    let cpu = current_cpu_index();
    ACTIVE_ROOT[cpu].store(root & PTE_ADDR_MASK, Ordering::Release);
}

/// Install `root` on this CPU.  Avoids the CR3 reload when the root is already
/// installed; the caller must ensure no user pages are live when skipping.
pub fn install_root(root: u64) {
    if root == 0 {
        return;
    }
    let root = root & PTE_ADDR_MASK;
    let cpu = current_cpu_index();
    if ACTIVE_ROOT[cpu].load(Ordering::Acquire) == root {
        return;
    }
    // Serialize root installation with destroy_address_space and root
    // creation/unregistration. `destroy_address_space` holds PAGE_TABLE_LOCK
    // while confirming no CPU is active and freeing tables, so an installer
    // cannot slip in after the quiescence check. The kernel root is always
    // installable; every private root must still be registered.
    let _ptl = PAGE_TABLE_LOCK.lock();
    if root != (crate::arch::x64::paging::kernel_pml4() & PTE_ADDR_MASK)
        && !ROOTS.lock().contains(&root)
    {
        return;
    }
    crate::hal::write_cr3(root);
    note_root_installed(root);
}

/// Root currently installed on this CPU (falls back to hardware CR3).
pub fn active_root() -> u64 {
    let cpu = current_cpu_index();
    let r = ACTIVE_ROOT[cpu].load(Ordering::Acquire);
    if r != 0 {
        return r;
    }
    crate::hal::read_cr3() & PTE_ADDR_MASK
}

/// Root recorded as installed on a specific CPU (0 if never recorded).
pub fn active_root_on_cpu(cpu: usize) -> u64 {
    if cpu >= MAX_CPUS {
        return 0;
    }
    ACTIVE_ROOT[cpu].load(Ordering::Acquire)
}

/// True when any CPU still has `root` installed.
pub fn is_root_active(root: u64) -> bool {
    let root = root & PTE_ADDR_MASK;
    for r in ACTIVE_ROOT.iter() {
        if r.load(Ordering::Acquire) == root {
            return true;
        }
    }
    false
}

/// Lock the root registry for a compound create/propagate operation.  Holding
/// this guard across table cloning prevents `propagate_kernel_pde` from
/// updating a root that is still being built (and from racing with free).
pub fn lock_roots() -> crate::hal::x64::irql::IfMutexGuard<'static, Vec<u64>> {
    ROOTS.lock()
}

pub fn register_root_locked(roots: &mut Vec<u64>, root: u64) -> bool {
    let root = root & PTE_ADDR_MASK;
    if roots.contains(&root) {
        return true;
    }
    if roots.try_reserve(1).is_err() {
        return false;
    }
    roots.push(root);
    true
}

/// True when the kernel root or a registered process root still links `pt`
/// in the PDE covering `addr2m`.
pub fn table_referenced_by_any_root(addr2m: u64, pt: u64) -> bool {
    let check = |root: u64| -> bool {
        unsafe {
            let pml4e = read_raw(root, ((addr2m >> 39) & 0x1ff) as usize);
            if !entry_present(pml4e) || pml4e & PTE_HUGE != 0 { return false; }
            let pdpte = read_raw(entry_addr(pml4e), ((addr2m >> 30) & 0x1ff) as usize);
            if !entry_present(pdpte) || pdpte & PTE_HUGE != 0 { return false; }
            let pde = read_raw(entry_addr(pdpte), ((addr2m >> 21) & 0x1ff) as usize);
            entry_present(pde) && pde & PTE_HUGE == 0 && entry_addr(pde) == pt
        }
    };
    let kroot = crate::arch::x64::paging::kernel_pml4();
    if kroot != 0 && check(kroot) { return true; }
    let roots = ROOTS.lock();
    roots.iter().any(|&r| r != kroot && check(r))
}

pub fn unregister_root(root: u64) {
    let root = root & PTE_ADDR_MASK;
    ROOTS.lock().retain(|r| *r != root);
}


pub fn root_is_registered(root: u64) -> bool {
    ROOTS.lock().contains(&(root & PTE_ADDR_MASK))
}

// ── Low-level page-table access through physical identity aliases ────────

#[inline]
pub unsafe fn read_raw(table_phys: u64, idx: usize) -> u64 {
    core::ptr::read_volatile((table_phys + (idx as u64) * 8) as *const u64)
}

#[inline]
pub unsafe fn write_raw(table_phys: u64, idx: usize, val: u64) {
    core::ptr::write_volatile((table_phys + (idx as u64) * 8) as *mut u64, val);
}

#[inline]
fn valid_canonical(virt: u64) -> bool {
    let top = virt >> 48;
    top == 0 || top == 0xffff
}

/// Allocate a zeroed page-table frame from the buddy allocator.
pub fn alloc_zero_table() -> Option<u64> {
    let p = crate::hal::alloc_page();
    if p.is_null() {
        return None;
    }
    let phys = p as u64;
    if !crate::arch::x64::paging::mark_page_table_frame(phys) {
        crate::hal::free_page(p);
        return None;
    }
    unsafe { core::ptr::write_bytes(phys as *mut u8, 0, PAGE_4K as usize); }
    Some(phys)
}

/// Return a table frame to the buddy allocator after verifying that it is a
/// currently owned page-table frame. Unmarked/double-freed frames are leaked
/// fail-closed instead of corrupting the buddy allocator.
pub fn free_table(phys: u64) {
    if !crate::arch::x64::paging::unmark_page_table_frame(phys) {
        crate::raw_serial_println!(
            "[VMM] refusing to free unowned page-table frame 0x{:x}", phys);
        return;
    }
    crate::hal::free_page(phys as *mut u8);
}

/// Walk page tables rooted at `root` and return the leaf 4 KiB entry.
/// Returns `None` for non-canonical addresses, absent intermediate tables or
/// huge-page leaves.
pub fn walk_pte_in_root(root: u64, virt: u64) -> Option<&'static mut PageTableEntry> {
    if !valid_canonical(virt) {
        return None;
    }
    let pml4 = root & PTE_ADDR_MASK;
    if pml4 == 0 {
        return None;
    }
    let mut table = pml4;
    for shift in [39u32, 30, 21] {
        let idx = ((virt >> shift) & 0x1ff) as usize;
        let e = unsafe { read_raw(table, idx) };
        if !entry_present(e) || e & PTE_HUGE != 0 {
            return None;
        }
        table = entry_addr(e);
        if table == 0 {
            return None;
        }
    }
    let idx = ((virt >> 12) & 0x1ff) as usize;
    let ptr = (table + (idx as u64) * 8) as *mut PageTableEntry;
    Some(unsafe { &mut *ptr })
}

/// Raw version of [`walk_pte_in_root`].
pub fn walk_pte_raw_in_root(root: u64, virt: u64) -> Option<u64> {
    walk_pte_in_root(root, virt).map(|e| unsafe {
        core::ptr::read_volatile(e as *const PageTableEntry as *const u64)
    })
}

/// Set the leaf entry at `virt` in `root`, creating the private user page
/// tables on demand.  Only for user/private ranges (or boot test roots).
pub fn map_user_leaf_in_root(root: u64, virt: u64, phys: u64, flags: u64) -> Result<(), ()> {
    if virt & (PAGE_4K - 1) != 0 {
        return Err(());
    }
    let _ptl = PAGE_TABLE_LOCK.lock();
    let pml4 = root & PTE_ADDR_MASK;
    if pml4 == 0 || !valid_canonical(virt) {
        return Err(());
    }
    let pml4_idx = ((virt >> 39) & 0x1ff) as usize;
    let mut e = unsafe { read_raw(pml4, pml4_idx) };
    if !entry_present(e) || e & PTE_HUGE != 0 {
        return Err(());
    }
    let pdpt = entry_addr(e);
    if pdpt == 0 {
        return Err(());
    }
    let pdpt_idx = ((virt >> 30) & 0x1ff) as usize;
    e = unsafe { read_raw(pdpt, pdpt_idx) };
    if !entry_present(e) || e & PTE_HUGE != 0 {
        return Err(());
    }
    let pd = entry_addr(e);
    if pd == 0 {
        return Err(());
    }
    let pd_idx = ((virt >> 21) & 0x1ff) as usize;
    let pde = unsafe { read_raw(pd, pd_idx) };
    let pt = if entry_present(pde) && pde & PTE_HUGE == 0 {
        entry_addr(pde)
    } else if entry_present(pde) && pde & PTE_HUGE != 0 {
        // Split a huge identity leaf into 4 KiB identity leaves, then replace
        // the PDE.  Used by boot-test roots that still carry the kernel huge
        // map in a user range.
        let huge_base = entry_addr_2m(pde);
        let huge_flags = pde & !(PTE_HUGE | PTE_ADDR_MASK);
        let pat_4k = if pde & PTE_PAT_HUGE != 0 { PTE_PAT_4K } else { 0 };
        let pt_new = alloc_zero_table().ok_or(())?;
        for i in 0..512u64 {
            let leaf_phys = huge_base + i * PAGE_4K;
            let leaf_flags = (huge_flags & !(PTE_USER | PTE_SW_OWNED | PTE_SW_SHARED)) | pat_4k;
            unsafe {
                write_raw(pt_new, i as usize, make_entry(leaf_phys, leaf_flags | PTE_PRESENT));
            }
        }
        let new_flags = (pde & !(PTE_HUGE | PTE_ADDR_MASK)) | PTE_PRESENT | PTE_WRITABLE | PTE_USER;
        unsafe { write_raw(pd, pd_idx, make_entry(pt_new, new_flags)); }
        pt_new
    } else {
        let pt_new = alloc_zero_table().ok_or(())?;
        let new_flags = PTE_PRESENT | PTE_WRITABLE | PTE_USER;
        unsafe { write_raw(pd, pd_idx, make_entry(pt_new, new_flags)); }
        pt_new
    };
    let pt_idx = ((virt >> 12) & 0x1ff) as usize;
    let raw = make_entry(phys, (flags & !PTE_ADDR_MASK) | PTE_PRESENT);
    unsafe { write_raw(pt, pt_idx, raw); }
    if root == active_root() {
        crate::hal::flush_tlb(virt);
    }
    Ok(())
}

/// Clear a leaf entry in `root` (does not free the frame).
pub fn unmap_leaf_in_root(root: u64, virt: u64) -> Option<u64> {
    let _ptl = PAGE_TABLE_LOCK.lock();
    let entry = walk_pte_in_root(root, virt)?;
    let old = unsafe { core::ptr::read_volatile(entry as *const PageTableEntry as *const u64) };
    if old & PTE_PRESENT == 0 {
        return None;
    }
    entry.set_unused();
    if root == active_root() {
        crate::hal::flush_tlb(virt);
    }
    Some(old)
}

/// Replace a leaf entry's flags while preserving its physical frame.
pub fn update_leaf_flags_in_root(root: u64, virt: u64, flags: u64) -> bool {
    let _ptl = PAGE_TABLE_LOCK.lock();
    let entry = match walk_pte_in_root(root, virt) {
        Some(e) => e,
        None => return false,
    };
    let raw = unsafe { core::ptr::read_volatile(entry as *const PageTableEntry as *const u64) };
    if raw & PTE_PRESENT == 0 {
        return false;
    }
    entry.set_addr(
        PhysAddr::new(entry_addr(raw)),
        PageTableFlags::from_bits_truncate(flags & (PTE_PRESENT | PTE_WRITABLE | PTE_USER | PTE_PWT | PTE_PCD | PTE_PAT_4K | PTE_GLOBAL | PTE_NX))
            | PageTableFlags::from_bits_truncate(raw & (PTE_SW_OWNED | PTE_SW_SHARED)),
    );
    if root == active_root() {
        crate::hal::flush_tlb(virt);
    }
    true
}

/// Read the effective flags of a translated page, checking that every level
/// carries `USER_ACCESSIBLE` and is present.  Returns `(leaf_flags, is_huge)`.
pub fn effective_user_access(root: u64, virt: u64) -> Option<(u64, bool)> {
    if !valid_canonical(virt) {
        return None;
    }
    let pml4 = root & PTE_ADDR_MASK;
    let mut table = pml4;
    for shift in [39u32, 30, 21, 12] {
        let idx = ((virt >> shift) & 0x1ff) as usize;
        let e = unsafe { read_raw(table, idx) };
        if !entry_present(e) || e & PTE_USER == 0 {
            return None;
        }
        if e & PTE_HUGE != 0 && shift >= 21 {
            return Some((e, true));
        }
        if shift == 12 {
            return Some((e, false));
        }
        table = entry_addr(e);
        if table == 0 {
            return None;
        }
    }
    None
}

// ── Kernel mapping propagation ───────────────────────────────────────────

/// Find the private PD page for a 2 MiB slot in `root` (PD0 for <1 GiB,
/// PD1 for 1..2 GiB).  Returns `None` for higher kernel-only PDPT entries.
pub fn private_pd_for_2mb(root: u64, addr2m: u64) -> Option<u64> {
    let pml4 = root & PTE_ADDR_MASK;
    let e0 = unsafe { read_raw(pml4, 0) };
    if !entry_present(e0) || e0 & PTE_HUGE != 0 {
        return None;
    }
    let pdpt = entry_addr(e0);
    let pdpt_idx = ((addr2m >> 30) & 0x1ff) as usize;
    // Only 0 and 1 are private in process roots (0..2 GiB).
    if pdpt_idx > 1 {
        return None;
    }
    let pe = unsafe { read_raw(pdpt, pdpt_idx) };
    if !entry_present(pe) || pe & PTE_HUGE != 0 {
        return None;
    }
    Some(entry_addr(pe))
}

/// Update (or insert) the 2 MiB PDE for `addr2m` in every registered process
/// root.  Used when a kernel-only 2 MiB huge page is split into a shared PT.
/// The kernel root itself is updated by the caller.
pub fn propagate_kernel_pde(addr2m: u64, pde_raw: u64) {
    // Keep the registry lock while writing: destroy_address_space unregisters
    // before freeing tables, so a root cannot be freed between the lookup and
    // the raw write above it.
    let roots = ROOTS.lock();
    for root in roots.iter() {
        if let Some(pd) = private_pd_for_2mb(*root, addr2m) {
            let idx = ((addr2m >> 21) & 0x1ff) as usize;
            unsafe { write_raw(pd, idx, pde_raw); }
        }
    }
}

/// Update (or insert) a shared kernel PDPT entry in every registered process
/// root. Used when a high (>4 GiB) framebuffer identity mapping is added to the
/// kernel root after a root was cloned. The kernel root itself is updated by
/// the caller before this runs.
pub fn propagate_kernel_pdpt(pdpt_idx: usize, entry_raw: u64) {
    if pdpt_idx >= 512 {
        return;
    }
    let roots = ROOTS.lock();
    for root in roots.iter() {
        let pml4e0 = unsafe { read_raw(*root, 0) };
        if !entry_present(pml4e0) || pml4e0 & PTE_HUGE != 0 {
            continue;
        }
        let pdpt = entry_addr(pml4e0);
        unsafe { write_raw(pdpt, pdpt_idx, entry_raw); }
    }
}
