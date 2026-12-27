use core::sync::atomic::{fence, Ordering};
use x86_64::structures::paging::page_table::PageTableEntry;
use x86_64::structures::paging::PageTableFlags;
use x86_64::PhysAddr;

pub const PAGE_SIZE: u64 = 4096;

/// Walk the active x86_64 page tables to find the 4 KB PTE for `virt`.
/// Returns `None` if an intermediate table is absent, the address is noncanonical,
/// or a huge page covers the address. The leaf itself may be absent.
pub fn walk_ptes_4k(virt: u64) -> Option<&'static mut PageTableEntry> {
    crate::arch::x64::vmm::walk_pte_in_root(crate::arch::x64::vmm::active_root(), virt)
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn alloc_page() -> *mut u8 {
    match crate::memory::allocate_frame() {
        Some(phys) => phys as *mut u8,
        None => core::ptr::null_mut(),
    }
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn free_page(ptr: *mut u8) {
    let phys = ptr as u64;
    crate::memory::free_frame(phys);
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn map_page(phys: u64, virt: u64, flags: u64) -> i32 {
    if crate::arch::x64::vmm::is_private_virt(virt) {
        return crate::arch::x64::paging::map_user_page_active(phys, virt, flags);
    }
    crate::arch::x64::paging::map_kernel_page(phys, virt, flags)
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn unmap_page(virt: u64) -> i32 {
    if crate::arch::x64::vmm::is_private_virt(virt) {
        let root = crate::arch::x64::vmm::active_root();
        match crate::arch::x64::vmm::unmap_leaf_in_root(root, virt) {
            Some(_) => { crate::hal::flush_tlb(virt); 0 }
            None => -1,
        }
    } else {
        crate::arch::x64::paging::unmap_kernel_page(virt)
    }
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn memory_barrier() {
    fence(Ordering::SeqCst);
}

// ── Force ABI symbol retention ──
#[used]
static KEEP_MEM_ALLOC_PAGE: unsafe extern "C" fn() -> *mut u8 = alloc_page;
#[used]
static KEEP_MEM_FREE_PAGE: unsafe extern "C" fn(*mut u8) = free_page;
#[used]
static KEEP_MEM_MAP_PAGE: unsafe extern "C" fn(u64, u64, u64) -> i32 = map_page;
#[used]
static KEEP_MEM_UNMAP_PAGE: unsafe extern "C" fn(u64) -> i32 = unmap_page;
#[used]
static KEEP_MEM_MEMORY_BARRIER: unsafe extern "C" fn() = memory_barrier;
