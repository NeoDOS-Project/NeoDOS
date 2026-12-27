use alloc::vec::Vec;
use spin::Mutex;
use core::sync::atomic::{AtomicU64, Ordering};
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
        };
        self.sections
            .alloc(entry)
            .map(|index| index as u32)
            .map_err(|_| ObError::TableFull)
    }

    pub fn free(&mut self, section_id: u32) {
        if let Some(mut section) = self.sections.free(section_id as usize) {
            for view in section.views.drain(..) {
                unmap_view_pages(view.root, view.base, view.size);
            }
        }
    }

    pub fn map_view(&mut self, section_id: u32, owner_pid: u32, root: u64) -> Option<u64> {
        let size = self.sections.get(section_id as usize)?.size;
        if root == 0 || root != crate::arch::x64::vmm::active_root() {
            return None;
        }

        let aligned_size = (size + 0xFFF) & !0xFFF;
        let base = allocate_mmap_region(aligned_size)?;

        if !map_section_view(base, aligned_size, root) {
            return None;
        }

        let slot = self.sections.get_mut(section_id as usize)?;
        if slot.views.try_reserve(1).is_err() {
            unmap_view_pages(root, base, aligned_size);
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

    pub fn unmap_view(
        &mut self,
        section_id: u32,
        base: u64,
        owner_pid: u32,
        root: u64,
    ) -> bool {
        if let Some(s) = self.sections.get_mut(section_id as usize) {
            if let Some(pos) = s.views.iter().position(|v| {
                v.base == base && v.owner_pid == owner_pid && v.root == root
            }) {
                let view = s.views.remove(pos);
                unmap_view_pages(view.root, view.base, view.size);
                return true;
            }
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

fn allocate_mmap_region(size: u64) -> Option<u64> {
    use crate::arch::x64::paging::{SECTION_VIEW_BASE, SECTION_VIEW_SIZE};
    let end = SECTION_VIEW_BASE.checked_add(SECTION_VIEW_SIZE)?;

    static SECTION_NEXT: AtomicU64 = AtomicU64::new(0);

    let mut cur = SECTION_NEXT.load(Ordering::Relaxed);
    loop {
        let base = if cur == 0 { SECTION_VIEW_BASE } else { cur };
        let next = base.checked_add(size)?;
        if next > end {
            return None;
        }
        match SECTION_NEXT.compare_exchange_weak(
            cur,
            next,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return Some(base),
            Err(actual) => cur = actual,
        }
    }
}

fn map_section_view(base: u64, size: u64, root: u64) -> bool {
    use crate::arch::x64::vmm::{self, PTE_PRESENT};
    let active = vmm::active_root();
    if root != active {
        return false;
    }
    let mut addr = base;
    while addr < base + size {
        // Never overwrite an existing user/owned mapping (including an
        // overlapping VMA or another view); section views are allocated only
        // in their own window.  A supervisor-only kernel identity leaf (kernel
        // root tests) is replaced, matching mmap_alloc_page behavior.
        if let Some(raw) = vmm::walk_pte_raw_in_root(root, addr) {
            if raw & PTE_PRESENT != 0
                && (raw & vmm::PTE_USER != 0 || raw & vmm::PTE_SW_OWNED != 0)
            {
                unmap_view_pages(root, base, addr - base);
                return false;
            }
        }
        // Split 2MB page if needed (4K PTE doesn't exist yet)
        if crate::hal::walk_ptes_4k(addr).is_none()
            && crate::arch::x64::paging::split_2mb_page(addr).is_err()
        {
            unmap_view_pages(root, base, addr - base);
            return false;
        }
        if crate::arch::x64::paging::mmap_alloc_page(addr, true).is_none() {
            unmap_view_pages(root, base, addr - base);
            return false;
        }
        addr += 0x1000;
    }
    true
}

static SECTION_MANAGER: Mutex<SectionManager> = Mutex::new(SectionManager::new());

pub struct SectionObOps;

impl ObOperations for SectionObOps {
    fn on_destroy(&self, _id: ObId, native_id: u64) {
        SECTION_MANAGER.lock().free(native_id as u32);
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

pub fn unmap_view(section_id: u32, base: u64, owner_pid: u32, root: u64) -> bool {
    if owner_pid == 0 || root == 0
        || root == crate::arch::x64::paging::kernel_pml4()
    {
        return false;
    }
    SECTION_MANAGER.lock().unmap_view(section_id, base, owner_pid, root)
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
