//! Scheduler Eprocess impl — extracted from mod.rs
use alloc::string::ToString;
use crate::scheduler::types::{Eprocess, Kthread, MmapRegion};
use crate::memory::address_space;

impl Eprocess {
    pub fn new_idle(pid: u32) -> Self {
        Eprocess {
            pid,
            name: crate::scheduler::types::KernelName::from_str("idle"),
            parent_pid: 0,
            handle_table: crate::handle::HandleTable::new(),
            cwd_drive: 2,
            cwd_path: alloc::string::String::from("\\"),
            heap_base: 0,
            heap_break: 0,
            user_slot: None,
            mmap_regions: alloc::vec::Vec::new(),
            mmap_next: 0,
            thread_count: 0,
            exit_code: 0,
            state: crate::scheduler::types::ProcessState::Running,
            kill_pending: false,
            obj_id: None,
            ob_id: None,
            address_space: address_space::AddressSpace::new(),
            token: crate::security::DEFAULT_SYSTEM_TOKEN.clone(),
            vt_num: 0,
            args: [0u8; 256],
            user_stacks: crate::scheduler::user_stack::UserStackTable::for_process(None),
        }
    }

    pub fn new_kernel(pid: u32) -> Self {
        Eprocess {
            pid,
            name: crate::scheduler::types::KernelName::from_str("kernel"),
            parent_pid: 0,
            handle_table: crate::handle::HandleTable::new(),
            cwd_drive: 2,
            cwd_path: alloc::string::String::from("\\"),
            heap_base: 0,
            heap_break: 0,
            user_slot: None,
            mmap_regions: alloc::vec::Vec::new(),
            mmap_next: 0,
            thread_count: 0,
            exit_code: 0,
            state: crate::scheduler::types::ProcessState::Running,
            kill_pending: false,
            obj_id: None,
            ob_id: None,
            address_space: address_space::AddressSpace::new(),
            token: crate::security::DEFAULT_SYSTEM_TOKEN.clone(),
            vt_num: 0,
            args: [0u8; 256],
            user_stacks: crate::scheduler::user_stack::UserStackTable::for_process(None),
        }
    }

    pub fn new_ring3(pid: u32, slot_idx: u8, cwd_drive: u8, cwd_path: &str, heap_base: u64, parent_pid: u32) -> Self {
        Eprocess {
            pid,
            name: crate::scheduler::types::KernelName::from_str("process"),
            parent_pid,
            handle_table: crate::handle::HandleTable::with_defaults(),
            cwd_drive,
            cwd_path: cwd_path.to_string(),
            heap_base,
            heap_break: heap_base,
            user_slot: Some(slot_idx),
            mmap_regions: alloc::vec::Vec::new(),
            mmap_next: crate::arch::x64::paging::MMAP_BASE,
            thread_count: 1,
            exit_code: 0,
            state: crate::scheduler::types::ProcessState::Initializing,
            kill_pending: false,
            obj_id: None,
            ob_id: None,
            address_space: address_space::AddressSpace::new(),
            token: crate::security::DEFAULT_SYSTEM_TOKEN.clone(),
            vt_num: 0,
            args: [0u8; 256],
            user_stacks: crate::scheduler::user_stack::UserStackTable::for_process(Some(slot_idx)),
        }
    }

    /// Phase 14-A: read-only accessor. Allocation-free, no locks, no mutation.
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    /// Assign a base and register an mmap region (#763).
    ///
    /// `region.base == 0` means "allocate": the region lands at `mmap_next`
    /// (or [`MMAP_BASE`] when the process has never mapped anything). A
    /// non-zero base is honored only if it is page-aligned, inside the mmap
    /// window and does not overlap an existing region. `region.len` is rounded
    /// up to a page. Returns the base or `None` on exhaustion/overlap/invalid
    /// input; the region is left untouched on failure.
    pub fn mmap_add(&mut self, mut region: MmapRegion) -> Option<u64> {
        use crate::arch::x64::paging::{MMAP_BASE, MMAP_USER_SIZE, PAGE_4K};

        let len = mmap_len_aligned(region.len)?;
        // Ordinary VMAs use the lower half; the upper half is reserved for
        // per-process section views (SECTION_VIEW_BASE..).
        let window_end = MMAP_BASE.checked_add(MMAP_USER_SIZE)?;
        let base = if region.base == 0 {
            let next = self.mmap_next.max(MMAP_BASE);
            next.checked_add(PAGE_4K - 1)? & !(PAGE_4K - 1)
        } else {
            region.base
        };
        if base < MMAP_BASE || base & (PAGE_4K - 1) != 0 {
            return None;
        }
        let end = base.checked_add(len)?;
        if end > window_end {
            return None;
        }
        if self
            .mmap_regions
            .iter()
            .any(|r| base < r.base.saturating_add(r.len) && r.base < end)
        {
            return None;
        }
        if self.mmap_regions.try_reserve(1).is_err() {
            return None;
        }

        region.base = base;
        region.len = len;
        self.mmap_regions.push(region);
        if end > self.mmap_next {
            self.mmap_next = end;
        }
        Some(base)
    }

    /// Remove the mmap region that starts at `base` (#763).
    ///
    /// Rejects `base == 0` and unaligned bases. When the removed region is the
    /// tail of the window, `mmap_next` rolls back so repeated mmap/munmap of the
    /// same size does not exhaust the 32 MB window.
    pub fn mmap_remove(&mut self, base: u64) -> Option<MmapRegion> {
        use crate::arch::x64::paging::PAGE_4K;

        if base == 0 || base & (PAGE_4K - 1) != 0 {
            return None;
        }
        let idx = self.mmap_regions.iter().position(|r| r.base == base)?;
        let region = self.mmap_regions.remove(idx);
        if self.mmap_next == region.base.saturating_add(region.len) {
            self.mmap_next = region.base;
        }
        Some(region)
    }
}

/// Round a requested mmap length up to a page (#763).
///
/// Returns `None` for zero or for a length that overflows when rounded.
pub(crate) fn mmap_len_aligned(len: u64) -> Option<u64> {
    use crate::arch::x64::paging::PAGE_4K;

    if len == 0 {
        return None;
    }
    len.checked_add(PAGE_4K - 1).map(|v| v & !(PAGE_4K - 1))
}
