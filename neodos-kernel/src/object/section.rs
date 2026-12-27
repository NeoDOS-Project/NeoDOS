use alloc::vec::Vec;
use crate::hal::x64::irql::IfMutex;
use crate::object::{ObError, ObOperations, ObId};
use crate::slot_table::SlotTable;

const MAX_SECTIONS: usize = 32;

#[derive(Debug, Clone, Copy)]
struct SectionView {
    base: u64,
    size: u64,
    /// Process that created the view.
    owner_pid: u32,
    /// Physical PML4 root of that process.  Views are unmapped only through
    /// this root, never through whichever process happens to be current.
    root: u64,
}

#[derive(Debug, Clone)]
struct SectionEntry {
    size: u64,
    prot: u32,
    ob_id: ObId,
    views: Vec<SectionView>,
    /// Shared backing frames (one per 4 KiB page); mapped into every view
    /// with PTE_SW_SHARED and freed once when the section is freed (#956).
    pages: Vec<u64>,
}

pub struct SectionManager {
    sections: SlotTable<SectionEntry, MAX_SECTIONS>,
}

impl SectionManager {
    const fn new() -> Self {
        SectionManager {
            sections: SlotTable::new(),
        }
    }

    pub fn alloc(&mut self, ob_id: ObId, size: u64, prot: u32) -> Result<u32, ObError> {
        if size == 0 || size > 0x100000 {
            return Err(ObError::InvalidParam);
        }
        let entry = SectionEntry {
            size,
            prot,
            ob_id,
            views: Vec::new(),
            pages: Vec::new(),
        };
        self.sections
            .alloc(entry)
            .map(|index| index as u32)
            .map_err(|_| ObError::TableFull)
    }

    pub fn free(&mut self, section_id: u32) {
        if let Some(section) = self.take(section_id) {
            Self::release_entry(section);
        }
    }

    /// Remove a section without unmapping/freeing; callers must run
    /// [`Self::release_entry`] after dropping the SECTION_MANAGER lock so TLB
    /// shootdowns never run with interrupts disabled under the lock (#943 C3).
    pub fn take(&mut self, section_id: u32) -> Option<SectionEntry> {
        self.sections.free(section_id as usize)
    }

    pub fn release_entry(mut section: SectionEntry) {
        for view in section.views.drain(..) {
            unmap_view_pages(view.root, view.base, view.size);
        }
        for phys in section.pages.drain(..) {
            if phys != 0 {
                crate::hal::free_page(phys as *mut u8);
            }
        }
    }

    /// Remove one view record and return it for unmapping outside the lock.
    pub fn detach_view(
        &mut self,
        section_id: u32,
        base: u64,
        owner_pid: u32,
        root: u64,
    ) -> Option<SectionView> {
        let s = self.sections.get_mut(section_id as usize)?;
        let pos = s.views.iter().position(|v| {
            v.base == base && v.owner_pid == owner_pid && v.root == root
        })?;
        Some(s.views.remove(pos))
    }

    pub fn map_view(&mut self, section_id: u32, owner_pid: u32, root: u64) -> Option<u64> {
        let (size, prot) = {
            let s = self.sections.get(section_id as usize)?;
            (s.size, s.prot)
        };
        if root == 0 || root != crate::arch::x64::vmm::active_root() {
            return None;
        }

        let aligned_size = (size + 0xFFF) & !0xFFF;
        // Reuse freed VA holes per root instead of a process-wide monotonic
        // cursor that permanently exhausts the 16 MB view window (#956 C9).
        let base = self.allocate_view_region(root, aligned_size)?;

        let page_count = (aligned_size / 0x1000) as usize;
        let mut new_pages: Vec<u64> = Vec::new();
        {
            let current = self.sections.get(section_id as usize)?;
            if current.pages.len() < page_count {
                let need = page_count - current.pages.len();
                if new_pages.try_reserve(need).is_err() {
                    return None;
                }
                for _ in 0..need {
                    let p = crate::hal::alloc_page();
                    if p.is_null() {
                        for q in new_pages {
                            crate::hal::free_page(q as *mut u8);
                        }
                        return None;
                    }
                    unsafe {
                        core::ptr::write_bytes(p, 0, 0x1000);
                    }
                    new_pages.push(p as u64);
                }
            }
        }
        {
            let slot = self.sections.get_mut(section_id as usize)?;
            slot.pages.extend_from_slice(&new_pages);
        }
        let pages = self.sections.get(section_id as usize)?.pages.clone();
        if pages.len() < page_count {
            return None;
        }
        let writable = prot & 2 != 0;
        if !map_section_view(base, aligned_size, root, &pages[..page_count], writable) {
            rollback_view_local(root, base, aligned_size);
            return None;
        }

        let slot = self.sections.get_mut(section_id as usize)?;
        if slot.views.try_reserve(1).is_err() {
            rollback_view_local(root, base, aligned_size);
            return None;
        }
        slot.views.push(SectionView {
            base,
            size: aligned_size,
            owner_pid,
            root,
        });

        Some(base)
    }

    fn allocate_view_region(&self, root: u64, size: u64) -> Option<u64> {
        use crate::arch::x64::paging::{SECTION_VIEW_BASE, SECTION_VIEW_SIZE};
        let end = SECTION_VIEW_BASE.checked_add(SECTION_VIEW_SIZE)?;
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for (_, entry) in self.sections.iter() {
            for v in &entry.views {
                if v.root == root {
                    ranges.push((v.base, v.base.saturating_add(v.size)));
                }
            }
        }
        ranges.sort_unstable_by_key(|r| r.0);
        let mut cur = SECTION_VIEW_BASE;
        for (b, e) in ranges {
            if e <= cur {
                continue;
            }
            if cur.checked_add(size).is_some_and(|next| next <= b) {
                return Some(cur);
            }
            if b > cur {
                cur = b;
            }
            if e > cur {
                cur = e;
            }
        }
        if cur.checked_add(size).is_some_and(|next| next <= end) {
            Some(cur)
        } else {
            None
        }
    }

    pub fn unmap_view(
        &mut self,
        section_id: u32,
        base: u64,
        owner_pid: u32,
        root: u64,
    ) -> bool {
        if let Some(view) = self.detach_view(section_id, base, owner_pid, root) {
            unmap_view_pages(view.root, view.base, view.size);
            return true;
        }
        false
    }

    /// Drop metadata for every view owned by `root` without unmapping: the
    /// caller is tearing that root down and `destroy_address_space` reclaims
    /// all owned frames.  Must run before the root is unregistered/freed so a
    /// later section free cannot dereference a recycled root.
    pub fn remove_views_for_root(&mut self, root: u64) -> usize {
        if root == 0 {
            return 0;
        }
        let mut removed = 0usize;
        for (_, entry) in self.sections.iter_mut() {
            let before = entry.views.len();
            entry.views.retain(|v| v.root != root);
            removed += before - entry.views.len();
        }
        removed
    }

    pub fn size(&self, section_id: u32) -> u64 {
        self.sections.get(section_id as usize).map_or(0, |s| s.size)
    }

    pub fn prot(&self, section_id: u32) -> u32 {
        self.sections.get(section_id as usize).map_or(0, |s| s.prot)
    }
}

fn unmap_view_pages(root: u64, base: u64, size: u64) {
    if size == 0 {
        return;
    }
    let _ = crate::arch::x64::paging::unmap_mmap_range_in_root(root, base, base + size);
}

/// Unmap a partially-built view that was never published to any other thread:
/// local invalidation only (no remote shootdown while SECTION_MANAGER lock is
/// held).
fn rollback_view_local(root: u64, base: u64, size: u64) {
    let mut addr = base;
    let end = base.saturating_add(size);
    while addr < end {
        let _ = crate::arch::x64::vmm::unmap_leaf_in_root(root, addr);
        crate::hal::flush_tlb(addr);
        addr += 0x1000;
    }
}

fn map_section_view(
    base: u64,
    size: u64,
    root: u64,
    pages: &[u64],
    writable: bool,
) -> bool {
    use crate::arch::x64::vmm::{self, PTE_PRESENT};
    if root != vmm::active_root() {
        return false;
    }
    let nx = if crate::arch::x64::features::nx_enabled() {
        1u64 << 63
    } else {
        0
    };
    let mut flags = nx;
    if writable {
        flags |= 0x2;
    }
    let mut addr = base;
    let mut idx = 0usize;
    while addr < base + size && idx < pages.len() {
        // Never overwrite an existing user/owned mapping (including an
        // overlapping VMA or another view).
        if let Some(raw) = vmm::walk_pte_raw_in_root(root, addr) {
            if raw & PTE_PRESENT != 0
                && (raw & vmm::PTE_USER != 0
                    || raw & vmm::PTE_SW_OWNED != 0
                    || raw & vmm::PTE_SW_SHARED != 0)
            {
                return false;
            }
        }
        if crate::arch::x64::paging::map_user_page_in_root(
            root, pages[idx], addr, flags, false, true,
        )
        .is_err()
        {
            return false;
        }
        addr += 0x1000;
        idx += 1;
    }
    idx == pages.len()
}

static SECTION_MANAGER: IfMutex<SectionManager> = IfMutex::new(SectionManager::new());

pub struct SectionObOps;

impl ObOperations for SectionObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        let entry = SECTION_MANAGER.lock().take(native_id as u32);
        if let Some(entry) = entry {
            SectionManager::release_entry(entry);
        }
    }
}

pub static SECTION_OPS: SectionObOps = SectionObOps;

pub fn alloc_section(ob_id: ObId, size: u64, prot: u32) -> Result<u32, ObError> {
    SECTION_MANAGER.lock().alloc(ob_id, size, prot)
}

pub fn map_view(section_id: u32, owner_pid: u32, root: u64) -> Option<u64> {
    // Kernel/idle contexts never own user section views.
    if owner_pid == 0 || root == 0
        || root == crate::arch::x64::paging::kernel_pml4()
    {
        return None;
    }
    SECTION_MANAGER.lock().map_view(section_id, owner_pid, root)
}

pub fn prot(section_id: u32) -> Option<u32> {
    SECTION_MANAGER.lock().sections.get(section_id as usize).map(|s| s.prot)
}

/// True when `addr` belongs to a live view of the given process/root.  Used
/// by the syscall pointer validator so section-view memory is accepted after
/// effective PRESENT|USER|WRITE checks (#956).
pub fn view_allow_pointer(root: u64, owner_pid: u32, addr: u64) -> bool {
    if root == 0 || owner_pid == 0 {
        return false;
    }
    let mgr = SECTION_MANAGER.lock();
    for (_, entry) in mgr.sections.iter() {
        for v in &entry.views {
            if v.root == root
                && v.owner_pid == owner_pid
                && addr >= v.base
                && addr < v.base.saturating_add(v.size)
            {
                return true;
            }
        }
    }
    false
}

pub fn unmap_view(section_id: u32, base: u64, owner_pid: u32, root: u64) -> bool {
    if owner_pid == 0 || root == 0
        || root == crate::arch::x64::paging::kernel_pml4()
    {
        return false;
    }
    let view = SECTION_MANAGER
        .lock()
        .detach_view(section_id, base, owner_pid, root);
    match view {
        Some(v) => {
            unmap_view_pages(v.root, v.base, v.size);
            true
        }
        None => false,
    }
}

/// Process-exit hook: drop all view records bound to the dying root before
/// `destroy_address_space` releases its page tables/frames.
pub fn drop_views_for_root(root: u64) -> usize {
    SECTION_MANAGER.lock().remove_views_for_root(root)
}

pub fn register_section_tests() {
    use crate::{test_case, test_eq, test_true};
    use crate::arch::x64::vmm;

    test_case!("section_alloc_free", {
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 3).unwrap();
        test_eq!(id, 0);
        test_eq!(mgr.size(id), 4096);
        test_eq!(mgr.prot(id), 3);
        mgr.free(id);
    });

    test_case!("section_table_full", {
        let mut mgr = SectionManager::new();
        for i in 0..MAX_SECTIONS {
            test_true!(mgr.alloc(i as u64, 4096, 3).is_ok());
        }
        test_eq!(mgr.alloc(999, 4096, 3), Err(ObError::TableFull));
    });

    test_case!("section_invalid_size", {
        let mut mgr = SectionManager::new();
        test_true!(mgr.alloc(42, 0, 3).is_err());
        test_true!(mgr.alloc(42, 0x200000, 3).is_err());
    });

    test_case!("section_views_share_backing_and_respect_prot", {
        // #956: two views of the same section share the same physical frames
        // and a read-only section is mapped without WRITABLE.
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 1).unwrap(); // read-only
        let root = vmm::active_root();
        let base1 = mgr.map_view(id, 7, root).expect("first view");
        let base2 = mgr.map_view(id, 7, root).expect("second view");
        let entry = mgr.sections.get(id as usize).unwrap();
        let phys = entry.pages[0];
        let raw1 = vmm::walk_pte_raw_in_root(root, base1).unwrap_or(0);
        let raw2 = vmm::walk_pte_raw_in_root(root, base2).unwrap_or(0);
        test_eq!(vmm::entry_addr(raw1), phys);
        test_eq!(vmm::entry_addr(raw2), phys);
        test_true!(raw1 & vmm::PTE_SW_SHARED != 0);
        test_true!(raw1 & vmm::PTE_WRITABLE == 0);
        test_true!(mgr.unmap_view(id, base1, 7, root));
        test_true!(mgr.unmap_view(id, base2, 7, root));
        mgr.free(id);
    });

    test_case!("section_uses_mmap_page", {
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 3).unwrap();
        let root = vmm::active_root();
        test_true!(mgr.map_view(id, 7, root).is_some());
        mgr.free(id);
    });

    test_case!("section_view_bound_to_owner_root", {
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 3).unwrap();
        let root = vmm::active_root();
        let base = mgr.map_view(id, 77, root).expect("view");
        {
            let entry = mgr.sections.get(id as usize).unwrap();
            test_eq!(entry.views.len(), 1);
            test_eq!(entry.views[0].owner_pid, 77);
            test_eq!(entry.views[0].root & vmm::PTE_ADDR_MASK, root & vmm::PTE_ADDR_MASK);
        }
        // Wrong owner/root cannot unmap the view.
        test_true!(!mgr.unmap_view(id, base, 78, root));
        test_true!(!mgr.unmap_view(id, base, 77, root ^ 0x1000));
        test_true!(mgr.unmap_view(id, base, 77, root));
        test_eq!(mgr.sections.get(id as usize).unwrap().views.len(), 0);
        mgr.free(id);
    });

    test_case!("section_view_unmaps_in_owner_root", {
        use crate::arch::x64::paging::{create_address_space, destroy_address_space};
        struct Guards {
            prev: u64,
            roots: [u64; 2],
        }
        impl Drop for Guards {
            fn drop(&mut self) {
                vmm::install_root(self.prev);
                for root in self.roots {
                    if root != 0 {
                        let _ = destroy_address_space(root);
                    }
                }
            }
        }
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 3).unwrap();
        let root_a = create_address_space().expect("root A");
        let root_b = create_address_space().expect("root B");
        let prev = vmm::active_root();
        let _guards = Guards { prev, roots: [root_a, root_b] };

        vmm::install_root(root_a);
        let base = mgr.map_view(id, 9, root_a).expect("view in A");
        test_true!(vmm::walk_pte_raw_in_root(root_a, base)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false));
        test_true!(vmm::walk_pte_raw_in_root(root_b, base)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);

        // Unmap while another process root is installed; it must still clear A.
        vmm::install_root(root_b);
        test_true!(mgr.unmap_view(id, base, 9, root_a));
        test_true!(vmm::walk_pte_raw_in_root(root_a, base)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);
        test_true!(vmm::walk_pte_raw_in_root(root_b, base)
            .map(|e| e & vmm::PTE_PRESENT != 0).unwrap_or(false) == false);
        mgr.free(id);
    });

    test_case!("section_drop_views_for_root", {
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 3).unwrap();
        let root = vmm::active_root();
        let base = mgr.map_view(id, 77, root).expect("view");
        test_eq!(mgr.remove_views_for_root(root ^ 0x1000), 0);
        test_eq!(mgr.remove_views_for_root(root), 1);
        test_eq!(mgr.sections.get(id as usize).unwrap().views.len(), 0);
        // Simulate root teardown reclaiming the mapped frames.
        let _ = crate::arch::x64::paging::unmap_mmap_range_in_root(root, base, base + 4096);
        mgr.free(id);
    });

    test_case!("section_double_free_safe", {
        let mut mgr = SectionManager::new();
        let id = mgr.alloc(42, 4096, 3).unwrap();
        mgr.free(id);
        mgr.free(id);
    });

    test_case!("section_multiple_allocs", {
        let mut mgr = SectionManager::new();
        let id1 = mgr.alloc(42, 4096, 3).unwrap();
        let id2 = mgr.alloc(43, 8192, 1).unwrap();
        test_eq!(mgr.size(id1), 4096);
        test_eq!(mgr.size(id2), 8192);
        test_eq!(mgr.prot(id1), 3);
        test_eq!(mgr.prot(id2), 1);
        mgr.free(id1);
        mgr.free(id2);
    });

    test_case!("section_reuse_slot", {
        let mut mgr = SectionManager::new();
        let id1 = mgr.alloc(42, 4096, 3).unwrap();
        mgr.free(id1);
        let id2 = mgr.alloc(43, 4096, 1).unwrap();
        test_eq!(id2, id1);
    });
}
