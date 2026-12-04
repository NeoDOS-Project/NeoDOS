use x86_64::structures::paging::{PageTable, PageTableFlags};
use x86_64::PhysAddr;
use crate::scheduler::MmapRegion;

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
fn tlb_target_mask(my_cpu: usize, online_cpus: usize) -> u64 {
    if online_cpus == 0 || my_cpu >= 64 {
        return 0;
    }
    let online = if online_cpus >= 64 {
        u64::MAX
    } else {
        (1u64 << online_cpus) - 1
    };
    online & !(1u64 << my_cpu)
}

/// Build a CPU bitmask of all CPUs that might have user pages cached in TLB.
/// See [`tlb_target_mask`]: lock-free, because callers may already hold the
/// scheduler lock.
fn build_tlb_target_mask() -> u64 {
    let my_cpu = unsafe { crate::arch::x64::cpu_local::this_cpu_id() } as usize;
    let count = crate::arch::x64::cpu_local::cpu_count() as usize;
    tlb_target_mask(my_cpu, count)
}

/// Perform a cross-CPU TLB shootdown for a single page.
fn shootdown_single_page(page: u64) {
    let mask = build_tlb_target_mask();
    if mask != 0 {
        let _ = crate::arch::x64::ipi::tlb_shootdown(page, page + 4096, mask);
    }
}

/// Perform a cross-CPU TLB shootdown for a range of pages.
fn shootdown_range(start: u64, end: u64) {
    let mask = build_tlb_target_mask();
    if mask != 0 {
        let _ = crate::arch::x64::ipi::tlb_shootdown(start, end, mask);
    }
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

// Extra PDPT + PDs for physical memory above 4 GiB (framebuffer, etc.)
static mut PDPT_HIGH: AlignedPageTable = AlignedPageTable(PageTable::new());
static mut PD_HIGH: [AlignedPageTable; 4] = [
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
    AlignedPageTable(PageTable::new()),
];

/// Base address of the user-accessible memory window.
/// Must stay inside the 4 GiB identity-mapped range.
pub const USER_BASE:  u64 = 0x0040_0000; // 4 MB
pub const USER_LIMIT: u64 = 0x0240_0000; // 36 MB (32 MB window, v0.40)

/// Per-process slot constants.
///
/// `MAX_BIN_SIZE` is the per-binary read cap (see `usermode::MAX_PROCESS_BIN`).
/// The user window (`USER_BASE..USER_LIMIT`) tiles into `USER_SLOT_COUNT` slots
/// of `USER_SLOT_SIZE` each. Raised from 64 KB once `neoshell.nxe` grew past it
/// (#458) and from 192 KB when `neocurl.nxe` (crypto + TLS + trust store)
/// crossed it and the loader silently truncated the image (#755).
pub const MAX_BIN_SIZE: u64 = 1024 * 1024;  // 1 MB per user binary (#470)
pub const USER_STACK_SIZE: u64 = 256 * 1024; // 256 KB (#470)
pub const USER_SLOT_SIZE: u64 = MAX_BIN_SIZE + USER_STACK_SIZE; // 576 KB
pub const USER_SLOT_COUNT: u64 = (USER_LIMIT - USER_BASE) / USER_SLOT_SIZE; // 58

pub struct UserSlot {
    pub code_base: u64,
    pub stack_top: u64,
    pub slot_idx: u8,
}

static SLOT_USED: [core::sync::atomic::AtomicBool; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicBool::new(false) }; USER_SLOT_COUNT as usize];
/// #476: pid that last allocated the slot (diagnostic owner tag).
static SLOT_OWNER: [core::sync::atomic::AtomicU32; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicU32::new(0) }; USER_SLOT_COUNT as usize];
/// #476: has this slot ever been handed out by `alloc_user_slot`? Synthetic
/// test Eprocesses have a `user_slot` without a real allocation; only real
/// allocations may raise a FREE_BAD on the free path.
static SLOT_ALLOCATED: [core::sync::atomic::AtomicBool; USER_SLOT_COUNT as usize] =
    [const { core::sync::atomic::AtomicBool::new(false) }; USER_SLOT_COUNT as usize];

/// Per-process heap region: each Ring 3 process gets a 2 MB heap.
/// Region starts at 256 MB to stay clear of kernel heap and image.
pub const PROCESS_HEAP_BASE: u64 = 0x1000_0000;   // 256 MB
pub const PROCESS_HEAP_SIZE: u64 = 0x20_0000;     // 2 MB per process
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

/// Number of user slots currently claimed (`alloc_user_slot` minus
/// `free_user_slot`). Diagnostic and regression surface for slot leaks.
pub fn used_user_slots() -> usize {
    use core::sync::atomic::Ordering;
    SLOT_USED[..USER_SLOT_COUNT as usize].iter().filter(|s| s.load(Ordering::Relaxed)).count()
}

/// Code base (load address) of user slot `slot_idx`.
///
/// Single source of truth for the per-process slot layout: callers must not
/// recompute `USER_BASE + slot * USER_SLOT_SIZE` by hand.
#[inline]
pub fn user_slot_code_base(slot_idx: u8) -> u64 {
    USER_BASE + (slot_idx as u64) * USER_SLOT_SIZE
}

/// Top of the user stack for user slot `slot_idx` (end of the slot).
#[inline]
pub fn user_slot_stack_top(slot_idx: u8) -> u64 {
    user_slot_code_base(slot_idx) + MAX_BIN_SIZE + USER_STACK_SIZE
}

/// #477 regression: the atomic slot-claim helpers must never hand out a slot
/// that is already claimed, and must skip contended slots. This is the
/// primitive both `alloc_user_slot` and `alloc_heap_slot` now use.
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
}

/// Allocate a free user slot, returning its base addresses.
/// Uses ASLR v0.44: picks a random free slot instead of sequential first-free.
/// Returns `None` if all slots are in use.
pub fn alloc_user_slot() -> Option<UserSlot> {
    let count = USER_SLOT_COUNT as usize;

    // Count free slots first
    let free_count = SLOT_USED[..count]
        .iter()
        .filter(|s| !s.load(core::sync::atomic::Ordering::Relaxed))
        .count();
    if free_count == 0 {
        return None;
    }

    // Pick a random free slot: use RDRAND if available, fallback to sequential
    let mut target_idx: usize = 0;
    if free_count == 1 {
        // Only one free slot — find it directly
        unsafe {
            for (i, s) in SLOT_USED.iter().enumerate().take(count) {
                if !s.load(core::sync::atomic::Ordering::Relaxed) {
                    target_idx = i;
                    break;
                }
            }
        }
    } else if let Some(r) = crate::hal::rdrand() {
        // Random offset within the free slots
        let pick = (r as usize) % free_count;
        let mut seen = 0;
        unsafe {
            for (i, s) in SLOT_USED.iter().enumerate().take(count) {
                if !s.load(core::sync::atomic::Ordering::Relaxed) {
                    if seen == pick {
                        target_idx = i;
                        break;
                    }
                    seen += 1;
                }
            }
        }
    } else {
        // No RDRAND — use TSC-based fallback
        let tsc = unsafe { crate::hal::raw::raw_read_tsc() };
        let pick = (tsc as usize) % free_count;
        let mut seen = 0;
        unsafe {
            for (i, s) in SLOT_USED.iter().enumerate().take(count) {
                if !s.load(core::sync::atomic::Ordering::Relaxed) {
                    if seen == pick {
                        target_idx = i;
                        break;
                    }
                    seen += 1;
                }
            }
        }
    }

    // #477: claim the picked slot atomically; on contention fall back to the
    // first free slot (never hand out a slot another CPU already claimed).
    let claimed = if claim_at(&SLOT_USED[..count], target_idx) {
        target_idx
    } else {
        match claim_first_free(&SLOT_USED[..count]) {
            Some(i) => i,
            None => return None,
        }
    };
    SLOT_ALLOCATED[claimed].store(true, core::sync::atomic::Ordering::Relaxed);
    SLOT_OWNER[claimed].store(crate::scheduler::current_pid(), core::sync::atomic::Ordering::Relaxed);
    Some(UserSlot {
        code_base: user_slot_code_base(claimed as u8),
        stack_top: user_slot_stack_top(claimed as u8),
        slot_idx: claimed as u8,
    })
}

/// Free a previously allocated user slot by index.
pub fn free_user_slot(slot_idx: u8) {
    use core::sync::atomic::Ordering;
    let idx = slot_idx as usize;
    if idx < USER_SLOT_COUNT as usize {
        let allocated = SLOT_ALLOCATED[idx].load(Ordering::Relaxed);
        let was_used = SLOT_USED[idx].swap(false, Ordering::AcqRel);
        if allocated && !was_used {
            // #476 FREE_BAD: freeing an already-free user slot (a shared slot
            // freed twice after a concurrent `alloc_user_slot`).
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

/// Apply the framebuffer page attributes (UC-) and map >4 GiB ranges.
/// Called by boot with the range from the graphics layer (arch must not import
/// `graphics`, INV-1).
pub unsafe fn configure_framebuffer(fb_start: u64, fb_size: u64) {
    if fb_size == 0 { return; }
    crate::hal::without_interrupts(|| {
        if fb_start < 0x1_0000_0000 {
            let start_idx = (fb_start / HUGE_PAGE_SIZE) as usize;
            let end_idx = ((fb_start + fb_size - 1) / HUGE_PAGE_SIZE) as usize;
            for page_idx in start_idx..=end_idx.min(2047) {
                let pd_idx = page_idx / 512;
                let entry_idx = page_idx % 512;
                if pd_idx < 4 {
                    let phys = PD[pd_idx].0[entry_idx].addr();
                    let flags = PD[pd_idx].0[entry_idx].flags() | PageTableFlags::NO_CACHE;
                    PD[pd_idx].0[entry_idx].set_addr(phys, flags);
                }
            }
            ktrace!(crate::log::LogSubsys::Memory,
                "FB 0x{:x}..0x{:x}: {} page(s) -> UC-",
                fb_start, fb_start + fb_size, end_idx - start_idx + 1);
        }
    });
    if fb_start + fb_size > 0x1_0000_0000 {
        crate::hal::without_interrupts(|| {
            map_phys_range_above_4g(
                fb_start,
                fb_start + fb_size,
                PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::HUGE_PAGE,
            );
        });
    }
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

    // 3. Identity-map 0..4 GiB with 2 MB huge pages.
    for (i, pd) in PD.iter_mut().enumerate().take(4) {
        for j in 0..512usize {
            let addr = (i * 512 + j) as u64 * HUGE_PAGE_SIZE;

            let mut entry_flags = kernel_flags | PageTableFlags::HUGE_PAGE;
            if is_user_range(addr) {
                entry_flags |= PageTableFlags::USER_ACCESSIBLE;
            }

            pd.0[j].set_addr(PhysAddr::new(addr), entry_flags);
        }
    }


    // Framebuffer attributes and >4 GiB mapping are applied by boot through
    // `configure_framebuffer` (arch must not depend on graphics).

    // 5. Load our PML4 into CR3.
    let pml4_addr = &PML4 as *const _ as u64;
    if pml4_addr & 0xFFF != 0 {
        panic!("PML4 address 0x{:x} not 4 KB-aligned", pml4_addr);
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

/// Map a physical range above 4 GiB using PML4[1] → PDPT_HIGH → PD_HIGH.
/// Range must be 2 MiB-aligned and within 4..8 GiB.
unsafe fn map_phys_range_above_4g(start: u64, end: u64, flags: PageTableFlags) {
    let dir_flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;
    let pdpt_addr = PhysAddr::new(&PDPT_HIGH as *const _ as u64);
    PML4.0[1].set_addr(pdpt_addr, dir_flags);

    let start_aligned = start & !(HUGE_PAGE_SIZE - 1);
    let end_aligned = (end + HUGE_PAGE_SIZE - 1) & !(HUGE_PAGE_SIZE - 1);

    for addr in (start_aligned..end_aligned).step_by(HUGE_PAGE_SIZE as usize) {
        // 4..8 GiB → PML4[1], PDPT entry = (addr-4GiB) / 1GiB
        let _pml4_idx = 1;
        let pdpt_idx = ((addr - 0x1_0000_0000) / (512 * HUGE_PAGE_SIZE)) as usize;
        let pd_idx = ((addr - 0x1_0000_0000) / HUGE_PAGE_SIZE % 512) as usize;

        if pdpt_idx < 4 {
            // Link PDPT_HIGH[pdpt_idx] → PD_HIGH[pdpt_idx]
            let pd_addr = PhysAddr::new(&PD_HIGH[pdpt_idx] as *const _ as u64);
            PDPT_HIGH.0[pdpt_idx].set_addr(pd_addr, dir_flags);
            PD_HIGH[pdpt_idx].0[pd_idx].set_addr(PhysAddr::new(addr), flags);
        }
    }
}

/// Returns true if the 2 MB huge page starting at `addr` overlaps the user window.
///
/// A page overlaps the window if it starts inside [USER_BASE, USER_LIMIT) or
/// its end extends into the window from below.  Because our huge pages are
/// 2 MB-aligned and USER_BASE is 4 MB-aligned, a page either lies entirely
/// inside or entirely outside the window.
#[inline]
fn is_user_range(addr: u64) -> bool {
    (USER_BASE..USER_LIMIT).contains(&addr)
}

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
        let _ = split_2mb_page(huge);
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
// Above heap (0x1000_0000..0x1200_0000), within identity-mapped 4 GiB.

pub const MMAP_BASE: u64 = 0x2000_0000;
pub const MMAP_TOTAL_SIZE: u64 = 0x200_0000; // 32 MB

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
    let phys = crate::hal::alloc_page();
    if phys.is_null() { return None; }
    let rc = crate::hal::map_page(phys as u64, virt, mmap_pte_flags(writable));
    if rc != 0 { return None; }
    Some(phys as u64)
}

/// Free a single 4 KB mmap page.
pub fn mmap_free_page(virt: u64) {
    if !is_mmap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return;
    }
    if let Some(entry) = crate::hal::walk_ptes_4k(virt) {
        if entry.flags().contains(PageTableFlags::PRESENT) {
            let phys = entry.addr().as_u64();
            let _ = crate::hal::unmap_page(virt);
            shootdown_single_page(virt);
            crate::hal::free_page(phys as *mut u8);
        }
    }
}

/// Free all mmap pages in the range `[start, end)`.
pub fn mmap_free_range(start: u64, end: u64) {
    let s = start.max(MMAP_BASE);
    let e = end.min(MMAP_BASE + MMAP_TOTAL_SIZE);
    let mut addr = s & !(PAGE_4K - 1);
    let mut freed_first = 0u64;
    let mut freed_last = 0u64;
    while addr < e {
        if let Some(entry) = crate::hal::walk_ptes_4k(addr) {
            if entry.flags().contains(PageTableFlags::PRESENT) {
                let phys = entry.addr().as_u64();
                if phys != addr {
                    let _ = crate::hal::unmap_page(addr);
                    crate::hal::free_page(phys as *mut u8);
                    if freed_first == 0 { freed_first = addr; }
                    freed_last = addr + PAGE_4K;
                }
            }
        }
        addr += PAGE_4K;
    }
    if freed_first < freed_last {
        shootdown_range(freed_first, freed_last);
    }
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

    if region.flags & 1 != 0 {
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
    }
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
/// Allocates a physical page for the new PT from the frame allocator.
pub fn split_2mb_page(virt: u64) -> Result<(), ()> {
    let pml4_base = crate::hal::read_cr3() & !0xFFF;

    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx   = ((virt >> 21) & 0x1FF) as usize;

    unsafe {
        let pml4 = &mut *(pml4_base as *mut PageTable);
        let pdpt = &mut *(pml4[pml4_idx].addr().as_u64() as *mut PageTable);
        let pd   = &mut *(pdpt[pdpt_idx].addr().as_u64() as *mut PageTable);

        let pde = &pd[pd_idx];
        if !pde.flags().contains(PageTableFlags::HUGE_PAGE) {
            return Ok(()); // Already split
        }
        if !pde.flags().contains(PageTableFlags::PRESENT) {
            return Err(()); // Not present
        }

        let huge_base = pde.addr().as_u64();
        let huge_flags = pde.flags();

        // Allocate a 4 KB frame for the new page table
        let pt_phys = crate::hal::alloc_page();
        if pt_phys.is_null() { return Err(()); }
        let pt = &mut *(pt_phys as *mut PageTable);
        *pt = PageTable::new();

        // Fill PT with identity-mapped 4 KB entries. Heap/mmap pages must be
        // reachable from Ring 3, so mark their PTEs USER_ACCESSIBLE too — only
        // setting it on the PDE leaves the leaves kernel-only and any Ring-3
        // access faults with a *protection* #PF (not handled by the demand
        // pager, which only recovers not-present faults). This is #300.
        let leaf_is_user = is_heap_virtual_addr(virt) || is_mmap_virtual_addr(virt);
        for i in 0..512u64 {
            let entry_phys = huge_base + i * PAGE_4K;
            let mut entry_flags = huge_flags;
            entry_flags.remove(PageTableFlags::HUGE_PAGE);
            if leaf_is_user {
                entry_flags |= PageTableFlags::USER_ACCESSIBLE;
            }
            pt[i as usize].set_addr(PhysAddr::new(entry_phys), entry_flags);
        }

        // Replace PD entry: point to PT, clear HUGE_PAGE
        let mut new_flags = huge_flags;
        new_flags.remove(PageTableFlags::HUGE_PAGE);
        if is_heap_virtual_addr(virt) || is_mmap_virtual_addr(virt) {
            new_flags |= PageTableFlags::USER_ACCESSIBLE;
        }
        pd[pd_idx].set_addr(PhysAddr::new(pt_phys as u64), new_flags);
    }

    crate::hal::flush_tlb(virt);
    ktrace!(crate::log::LogSubsys::Memory, "Split 2MB page @ 0x{:x}", virt);
    Ok(())
}

/// Set USER_ACCESSIBLE on the PD entry covering `virt`.
/// Required when `split_2mb_page` creates a new page table for a non-heap/mmap address,
/// because the PD entry gates user access for all 512 PTEs it covers.
pub fn set_pd_user_accessible(virt: u64, user: bool) -> Result<(), ()> {
    let pml4_base = crate::hal::read_cr3() & !0xFFF;
    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx   = ((virt >> 21) & 0x1FF) as usize;

    unsafe {
        let pml4 = &mut *(pml4_base as *mut PageTable);
        let pdpt = &mut *(pml4[pml4_idx].addr().as_u64() as *mut PageTable);
        let pd   = &mut *(pdpt[pdpt_idx].addr().as_u64() as *mut PageTable);

        let pde = &mut pd[pd_idx];
        let phys = pde.addr();
        let mut flags = pde.flags();
        if user {
            flags |= PageTableFlags::USER_ACCESSIBLE;
        } else {
            flags.remove(PageTableFlags::USER_ACCESSIBLE);
        }
        pde.set_addr(phys, flags);
    }

    crate::hal::flush_tlb(virt);
    Ok(())
}

/// Check if a virtual address falls within any process's heap range.
pub fn is_heap_virtual_addr(virt: u64) -> bool {
    virt >= PROCESS_HEAP_BASE
        && virt < PROCESS_HEAP_BASE + MAX_HEAP_SLOTS as u64 * PROCESS_HEAP_SIZE
}

/// Initialize the heap region for on-demand 4 KB paging:
/// split all 2 MB huge pages covering the heap slots.
pub fn init_heap_demand_paging() {
    for i in 0..MAX_HEAP_SLOTS {
        let virt = PROCESS_HEAP_BASE + i as u64 * PROCESS_HEAP_SIZE;
        if split_2mb_page(virt).is_err() {
            kerror!(crate::log::LogSubsys::Memory, "Split heap slot {} @ 0x{:x} FAILED", i, virt);
        }
    }
    kdebug!(crate::log::LogSubsys::Memory, "Heap {} slots split for 4 KB demand paging", MAX_HEAP_SLOTS);
}

/// Allocate a physical 4 KB page and map it as USER_ACCESSIBLE at `virt`.
/// `virt` must be in the heap range and 4 KB-aligned.
/// Returns the physical address mapped, or `None` on OOM.
pub fn heap_alloc_page(virt: u64) -> Option<u64> {
    if !is_heap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return None;
    }
    let phys = crate::hal::alloc_page();
    if phys.is_null() { return None; }
    // PRESENT | WRITABLE | USER_ACCESSIBLE, plus NX when the CPU supports it:
    // heap data is never executable (W^X, NEODOS-09 / #639).
    let nx = if crate::arch::x64::features::nx_enabled() { 1u64 << 63 } else { 0 };
    let rc = crate::hal::map_page(phys as u64, virt, 0x6 | nx);
    if rc != 0 { return None; }
    // MEM-PROC (#274): count this resident page against its heap slot.
    if let Some(slot) = heap_slot_of(virt) {
        HEAP_SLOT_RESIDENT[slot].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    Some(phys as u64)
}

/// Free a 4 KB heap page: clear its PTE and release the physical frame.
pub fn heap_free_page(virt: u64) {
    if !is_heap_virtual_addr(virt) || virt & 0xFFF != 0 {
        return;
    }
    let entry = crate::hal::walk_ptes_4k(virt);
    let Some(entry) = entry else { return };
    let phys = entry.addr().as_u64();
    let _ = crate::hal::unmap_page(virt);
    shootdown_single_page(virt);
    crate::hal::free_page(phys as *mut u8);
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
    let mut addr = s & !(PAGE_4K - 1);
    let mut freed_first = 0u64;
    let mut freed_last = 0u64;
    let mut freed_pages = 0u32;

    while addr < e {
        if let Some(entry) = crate::hal::walk_ptes_4k(addr) {
            if entry.flags().contains(PageTableFlags::PRESENT) {
                let phys = entry.addr().as_u64();
                if phys != addr {
                    let _ = crate::hal::unmap_page(addr);
                    crate::hal::free_page(phys as *mut u8);
                    freed_pages += 1;
                    if freed_first == 0 { freed_first = addr; }
                    freed_last = addr + PAGE_4K;
                }
            }
        }
        addr += PAGE_4K;
    }
    // MEM-PROC (#274): subtract the freed pages from the owning heap slot(s).
    if freed_pages > 0 {
        if let Some(slot) = heap_slot_of(s) {
            let _ = HEAP_SLOT_RESIDENT[slot].fetch_update(
                core::sync::atomic::Ordering::Relaxed,
                core::sync::atomic::Ordering::Relaxed,
                |v| Some(v.saturating_sub(freed_pages)));
        }
    }
    if freed_first < freed_last {
        shootdown_range(freed_first, freed_last);
    }
}

/// Handle a page fault for the TEB page at 0x7000.
/// Returns true if the fault was handled.
pub fn handle_teb_page_fault(virt: u64) -> bool {
    // TEB is at 0x7000, within the first 4 KB page of the TEB region
    if (0x7000..0x8000).contains(&virt) {
        // Check if PTEs exist (page table was split)
        let aligned = virt & !(PAGE_4K - 1);
        if crate::hal::walk_ptes_4k(aligned).is_none() {
            // Need to split the 2 MB page first
            if split_2mb_page(aligned).is_err() {
                return false;
            }
            let _ = set_pd_user_accessible(aligned, true);
        }
        // Check if the TEB page is already mapped
        if let Some(entry) = crate::hal::walk_ptes_4k(aligned) {
            if entry.flags().contains(PageTableFlags::PRESENT) {
                return true; // Already mapped
            }
        }
        // Allocate and map TEB page
        let phys = crate::hal::alloc_page();
        if phys.is_null() { return false; }
        unsafe { core::ptr::write_bytes(phys, 0, 4096); }
        let rc = crate::hal::map_page(phys as u64, aligned, 0x7);
        if rc != 0 {
            crate::hal::free_page(phys);
            return false;
        }
        // The exception layer initializes the TEB contents; arch only maps it.
        teb_writer_hook(aligned);
        return true;
    }
    false
}

/// Handle a page fault for on-demand heap allocation.
/// Called from the page fault handler.
/// Returns true if the fault was handled (instruction will be re-executed).
pub fn handle_heap_page_fault(virt: u64, user: bool, write: bool) -> bool {
    if !is_heap_virtual_addr(virt) {
        return false;
    }
    // Only handle user-mode page-not-present faults in the heap range
    if !user {
        return false;
    }

    let aligned = virt & !(PAGE_4K - 1);

    // Check if the PT entry exists (page table split)
    if crate::hal::walk_ptes_4k(aligned).is_none() {
        // Try to split the 2 MB page on demand
        if split_2mb_page(aligned).is_err() {
            return false;
        }
    }

    // Allocate a physical page and map it
    match heap_alloc_page(aligned) {
        Some(phys) => {
            kdebug!(crate::log::LogSubsys::Memory,
                "Demand-alloc 4K @ 0x{:x} → phys 0x{:x} (write={})",
                aligned, phys, write
            );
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
    for off in (0..size).step_by(PAGE_4K as usize) {
        let v = virt + off;
        let p = phys + off;
        let pte = match crate::hal::walk_ptes_4k(v) {
            Some(e) => e,
            None => return false,
        };
        pte.set_addr(PhysAddr::new(p), flags);
        crate::hal::flush_tlb(v);
    }
    true
}

// ── Tests ────────────────────────────────────────────────────────────────

/// Regression tests for #331: the TLB target mask must never re-acquire the
/// scheduler lock from within the process-exit page-free path.
pub fn register_paging_tests() {
    use crate::{test_case, test_eq};

    test_case!("tlb_target_mask_excludes_self", {
        test_eq!(tlb_target_mask(0, 1), 0b0);
        test_eq!(tlb_target_mask(0, 2), 0b10);
        test_eq!(tlb_target_mask(1, 2), 0b01);
        test_eq!(tlb_target_mask(0, 4), 0b1110);
        test_eq!(tlb_target_mask(3, 4), 0b0111);
    });

    test_case!("tlb_target_mask_empty_on_up", {
        test_eq!(tlb_target_mask(0, 0), 0);
        test_eq!(tlb_target_mask(0, 1), 0);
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
            let v = tlb_target_mask(0, 2);
            let _ = guard.current_tid;
            v
        });
        test_eq!(value, 0b10);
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
