pub mod address_space;
pub mod allocator;
pub mod buddy;
pub mod layout;
pub mod slab;

use core::mem::size_of;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;
use lazy_static::lazy_static;
use crate::log::LogSubsys;

const PAGE_SIZE: u64 = 4096;

const MEM_LOADER_CODE: u32 = 1;
const MEM_LOADER_DATA: u32 = 2;
const MEM_BOOT_SERVICES_CODE: u32 = 3;
const MEM_BOOT_SERVICES_DATA: u32 = 4;
const MEM_RUNTIME_SERVICES_CODE: u32 = 5;
const MEM_RUNTIME_SERVICES_DATA: u32 = 6;
const MEM_CONVENTIONAL: u32 = 7;
const MEM_ACPI_RECLAIM: u32 = 9;
const MEM_ACPI_NVS: u32 = 10;

// Page-table entry bits used by the boot-time "is this frame safe to reuse"
// walk (see `reserve_firmware_paging_frames`).
const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_HUGE: u64 = 1 << 7;
const PTE_ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
// Huge leaves use bit 12 as PAT, not as an address bit.
const PTE_HUGE_2M_ADDR_MASK: u64 = 0x000f_ffff_ffe0_0000;
const PTE_HUGE_1G_ADDR_MASK: u64 = 0x000f_ffff_c000_0000;
const HUGE_PAGE_2M: u64 = 0x20_0000;
const HUGE_PAGE_1G: u64 = 0x4000_0000;

/// Authoritative firmware-reported RAM ranges, kept lock-free so panic and
/// emergency paths can reject MMIO/holes before dereferencing a frame.
const MAX_RAM_REGIONS: usize = 256;
static RAM_REGION_START: [AtomicU64; MAX_RAM_REGIONS] =
    [const { AtomicU64::new(0) }; MAX_RAM_REGIONS];
static RAM_REGION_END: [AtomicU64; MAX_RAM_REGIONS] =
    [const { AtomicU64::new(0) }; MAX_RAM_REGIONS];
static RAM_REGION_COUNT: AtomicUsize = AtomicUsize::new(0);

fn record_ram_region(start: u64, end: u64) {
    if end <= start {
        return;
    }
    let idx = RAM_REGION_COUNT.load(Ordering::Relaxed);
    if idx >= MAX_RAM_REGIONS {
        return; // fail closed: unrecorded regions are not trusted
    }
    RAM_REGION_START[idx].store(start, Ordering::Relaxed);
    RAM_REGION_END[idx].store(end, Ordering::Release);
    RAM_REGION_COUNT.store(idx + 1, Ordering::Release);
}

/// True when `[start, start + size)` lies wholly inside a firmware-reported
/// usable RAM range. Lock-free and allocation-free: safe from panic paths.
pub fn is_ram_range(start: u64, size: u64) -> bool {
    if size == 0 {
        return false;
    }
    let end = match start.checked_add(size) {
        Some(e) => e,
        None => return false,
    };
    let count = RAM_REGION_COUNT.load(Ordering::Acquire).min(MAX_RAM_REGIONS);
    // Firmware maps often describe one contiguous RAM span as several
    // adjacent descriptors (loader data, boot services, conventional...).
    // Walk coverage across all recorded ranges instead of requiring one
    // single descriptor to cover the whole request.
    let mut covered = start;
    loop {
        if covered >= end {
            return true;
        }
        let mut next = covered;
        for i in 0..count {
            let lo = RAM_REGION_START[i].load(Ordering::Relaxed);
            let hi = RAM_REGION_END[i].load(Ordering::Acquire);
            if lo <= covered && hi > next {
                next = hi;
            }
        }
        if next == covered {
            return false;
        }
        covered = next;
    }
}

/// Highest physical end of any firmware-reported RAM range. Used by the
/// paging layer to identity-map RAM above 4 GiB so the buddy allocator can
/// safely dereference frames it manages through virtual == physical.
pub fn max_ram_end() -> u64 {
    let count = RAM_REGION_COUNT.load(Ordering::Acquire).min(MAX_RAM_REGIONS);
    let mut end = 0u64;
    for i in 0..count {
        let hi = RAM_REGION_END[i].load(Ordering::Acquire);
        if hi > end {
            end = hi;
        }
    }
    end
}

/// Whether a whole 4 KiB frame is firmware-reported RAM.
pub fn is_ram_frame(phys: u64) -> bool {
    phys & (PAGE_SIZE - 1) == 0 && is_ram_range(phys, PAGE_SIZE)
}

/// Lowest physical address accepted for the buddy bitmap. Leaving the first
/// MiB alone keeps the real-mode/SMP trampoline area untouched.
const BITMAP_MIN_PHYS: u64 = 0x10_0000;

/// Bitmap words needed to track `highest` bytes of *usable* memory.
///
/// The bitmap must only cover memory the allocator actually manages. Sizing it
/// from `phys_max` (which includes the multi-TiB PCIe ECAM window) produced a
/// 32 MB bitmap for a 512 MB machine (#714).
#[inline]
fn bitmap_words_for(highest: u64) -> usize {
    (highest >> 12).div_ceil(64) as usize
}

/// Read the leaf entry that maps `phys` in the active page tables.
///
/// The kernel runs identity-mapped on the firmware page tables until
/// `init_custom_page_tables()`, so virtual == physical here. Returns the leaf
/// entry and its granularity (`HUGE_PAGE_1G`, `HUGE_PAGE_2M` or `PAGE_SIZE`).
unsafe fn walk_leaf(phys: u64) -> Option<(u64, u64)> {
    let cr3 = crate::hal::read_cr3() & !0xFFF;
    let pml4e = *((cr3 + 8 * ((phys >> 39) & 0x1FF)) as *const u64);
    if pml4e & PTE_PRESENT == 0 { return None; }

    let pdpt = (pml4e & PTE_ADDR_MASK) as *const u64;
    let pdpte = *pdpt.add(((phys >> 30) & 0x1FF) as usize);
    if pdpte & PTE_PRESENT == 0 { return None; }
    if pdpte & PTE_HUGE != 0 { return Some((pdpte, HUGE_PAGE_1G)); }

    let pd = (pdpte & PTE_ADDR_MASK) as *const u64;
    let pde = *pd.add(((phys >> 21) & 0x1FF) as usize);
    if pde & PTE_PRESENT == 0 { return None; }
    if pde & PTE_HUGE != 0 { return Some((pde, HUGE_PAGE_2M)); }

    let pt = (pde & PTE_ADDR_MASK) as *const u64;
    let pte = *pt.add(((phys >> 12) & 0x1FF) as usize);
    if pte & PTE_PRESENT == 0 { return None; }
    Some((pte, PAGE_SIZE))
}

/// Whether every 4 KiB page in `[start, start + size)` is mapped writable by
/// the active page tables.
unsafe fn range_writable(start: u64, size: u64) -> bool {
    let mut p = start;
    while p < start + size {
        match walk_leaf(p) {
            Some((entry, _)) if entry & PTE_WRITABLE != 0 => {}
            _ => return false,
        }
        p += PAGE_SIZE;
    }
    true
}

/// Reserve the frames that back the live firmware page tables and every RAM
/// range the firmware mapped read-only (W^X code, page-table pages).
///
/// The kernel keeps running on the firmware tables until
/// `init_custom_page_tables()`, so handing these frames to the buddy would
/// either fault on write or corrupt paging. Must run *after*
/// `buddy::init_from_regions()` (which frees the usable regions).
unsafe fn reserve_firmware_paging_frames() {
    let cr3 = crate::hal::read_cr3() & !0xFFF;
    buddy::mark_used_region(cr3, PAGE_SIZE);
    let _ = crate::arch::x64::paging::mark_page_table_frame(cr3);

    let pml4 = cr3 as *const u64;
    for i in 0..512usize {
        let e1 = *pml4.add(i);
        if e1 & PTE_PRESENT == 0 { continue; }
        let pdpt_frame = e1 & PTE_ADDR_MASK;
        buddy::mark_used_region(pdpt_frame, PAGE_SIZE);
        let _ = crate::arch::x64::paging::mark_page_table_frame(pdpt_frame);

        let pdpt = pdpt_frame as *const u64;
        for j in 0..512usize {
            let e2 = *pdpt.add(j);
            if e2 & PTE_PRESENT == 0 { continue; }
            if e2 & PTE_HUGE != 0 {
                if e2 & PTE_WRITABLE == 0 {
                    buddy::mark_used_region(e2 & PTE_HUGE_1G_ADDR_MASK, HUGE_PAGE_1G);
                }
                continue;
            }
            let pd_frame = e2 & PTE_ADDR_MASK;
            buddy::mark_used_region(pd_frame, PAGE_SIZE);
            let _ = crate::arch::x64::paging::mark_page_table_frame(pd_frame);

            let pd = pd_frame as *const u64;
            for k in 0..512usize {
                let e3 = *pd.add(k);
                if e3 & PTE_PRESENT == 0 { continue; }
                if e3 & PTE_HUGE != 0 {
                    if e3 & PTE_WRITABLE == 0 {
                        buddy::mark_used_region(e3 & PTE_HUGE_2M_ADDR_MASK, HUGE_PAGE_2M);
                    }
                    continue;
                }
                let pt_frame = e3 & PTE_ADDR_MASK;
                buddy::mark_used_region(pt_frame, PAGE_SIZE);
                let _ = crate::arch::x64::paging::mark_page_table_frame(pt_frame);

                // 4 KiB leaves: coalesce adjacent read-only pages.
                let pt = pt_frame as *const u64;
                let mut run_start = 0u64;
                let mut run_end = 0u64;
                for l in 0..512usize {
                    let e4 = *pt.add(l);
                    let ro = e4 & PTE_PRESENT != 0 && e4 & PTE_WRITABLE == 0;
                    if ro {
                        let p = e4 & PTE_ADDR_MASK;
                        if run_end == p {
                            run_end = p + PAGE_SIZE;
                        } else {
                            if run_end > run_start {
                                buddy::mark_used_region(run_start, run_end - run_start);
                            }
                            run_start = p;
                            run_end = p + PAGE_SIZE;
                        }
                    } else if run_end > run_start {
                        buddy::mark_used_region(run_start, run_end - run_start);
                        run_start = 0;
                        run_end = 0;
                    }
                }
                if run_end > run_start {
                    buddy::mark_used_region(run_start, run_end - run_start);
                }
            }
        }
    }
}

/// `[USER_BASE, USER_LIMIT)` is identity-mapped and used directly for Ring 3
/// code and stacks; allocator metadata must never live there.
const USER_WINDOW: (u64, u64) = (0x0040_0000, 0x0240_0000);

/// Per-process heap virtual range (mirror of
/// `arch::x64::paging::PROCESS_HEAP_BASE` + 16 slots of 12 MiB).
///
/// `init_heap_demand_paging` splits these 2 MiB pages and marks the leaves
/// USER_ACCESSIBLE, while `heap_alloc_page` maps arbitrary frames at those
/// virtual addresses. The physical frames in this identity-mapped range must
/// never enter the buddy free lists: a kernel page table or slab placed there
/// faults under SMAP (and would be writable from Ring 3). Heap pages allocate
/// frames from the rest of RAM.
const PROCESS_HEAP_WINDOW: (u64, u64) = (
    crate::arch::x64::paging::PROCESS_HEAP_BASE,
    crate::arch::x64::paging::PROCESS_HEAP_BASE
        + crate::arch::x64::paging::MAX_HEAP_SLOTS as u64
            * crate::arch::x64::paging::PROCESS_HEAP_SIZE,
);

/// Anonymous `mmap` virtual range (mirror of
/// `arch::x64::paging::MMAP_BASE` + `MMAP_TOTAL_SIZE`).
///
/// `init_mmap_demand_paging` splits these 2 MiB pages and marks the leaves
/// USER_ACCESSIBLE|WRITABLE; a kernel page table or slab placed in one of
/// those physical frames would be writable from Ring 3 (#939).
const MMAP_WINDOW: (u64, u64) = (
    crate::arch::x64::paging::MMAP_BASE,
    crate::arch::x64::paging::MMAP_BASE + crate::arch::x64::paging::MMAP_TOTAL_SIZE,
);

/// NXL shared-library virtual window (mirrors `arch::x64::paging`).  The
/// virtual range is never used as kernel memory; reserve its identity slots so
/// the buddy allocator cannot place page tables/heap objects where a kernel
/// identity leaf could alias a process mapping.
const NXL_WINDOW: (u64, u64) = (
    crate::arch::x64::paging::NXL_REGION_BASE,
    crate::arch::x64::paging::NXL_REGION_BASE + crate::arch::x64::paging::NXL_REGION_SIZE,
);

/// NEM isolated driver virtual window (16 MiB at 0x3000_0000).
const DRIVER_ISO_WINDOW: (u64, u64) = (
    crate::memory::layout::DRIVER_ISO_BASE,
    crate::memory::layout::DRIVER_ISO_BASE + 0x0100_0000,
);

/// Crash-dump area zeroed by `crash::init_crash_dump_area()` during boot
/// (mirrors `crash::CRASH_DUMP_AREA_BASE/SIZE`; memory must not depend on crash).
const CRASH_DUMP_WINDOW: (u64, u64) = (0x0F00_0000, 0x1000_0000);

#[inline]
fn overlaps_window(start: u64, size: u64) -> bool {
    let Some(end) = start.checked_add(size) else { return true; };
    let start = start;
    let hits = |w: (u64, u64)| start < w.1 && w.0 < end;
    hits(USER_WINDOW)
        || hits(PROCESS_HEAP_WINDOW)
        || hits(MMAP_WINDOW)
        || hits(NXL_WINDOW)
        || hits(DRIVER_ISO_WINDOW)
        || hits(CRASH_DUMP_WINDOW)
        || hits((
            crate::memory::allocator::HEAP_START,
            crate::memory::allocator::HEAP_START + crate::memory::allocator::HEAP_SIZE,
        ))
}

/// Place the bitmap in writable memory, preferring the highest clean segment
/// (away from low memory and the user window). Returns 0 if no candidate is
/// usable, in which case the caller retries with the legacy bitmap size.
/// `avoid` is a live range (the boot stack) the bitmap must never overlap.
/// Subtract `[rs, re)` from `segments[..*count]`, splitting or dropping
/// overlapping runs. Used for firmware-reserved and virtual-alias windows so
/// neither the bitmap nor the buddy allocator can use those frames.
/// Maximum clean memory runs retained after merging/subtracting reserved,
/// alias and heap windows. Beyond this we fail closed (halt) rather than
/// silently dropping free memory or exposing a reserved range.
const MAX_CLEAN_SEGMENTS: usize = 160;

/// Clamp a firmware usable range to the kernel direct-map boundary so the
/// buddy allocator never returns frames the kernel cannot dereference.
fn clamp_usable_range(start: u64, end: u64) -> Option<(u64, u64)> {
    let limit = crate::memory::layout::DIRECT_MAP_LIMIT;
    if start >= limit || end <= start {
        return None;
    }
    let clamped_end = end.min(limit);
    if clamped_end > start && clamped_end - start >= PAGE_SIZE {
        Some((start, clamped_end))
    } else {
        None
    }
}

#[inline]
fn valid_page_range(start: u64, end: u64) -> bool {
    start < end && start & (PAGE_SIZE - 1) == 0 && end & (PAGE_SIZE - 1) == 0
}

fn append_clean_segment(
    segments: &mut [(u64, u64)],
    count: &mut usize,
    start: u64,
    end: u64,
) -> bool {
    if !valid_page_range(start, end) {
        return false;
    }
    if *count >= segments.len() {
        return false;
    }
    segments[*count] = (start, end);
    *count += 1;
    true
}

/// Sort and merge overlapping/adjacent usable ranges so firmware descriptors
/// cannot duplicate frames or exceed the clean-segment capacity.
fn normalize_clean_segments(segments: &mut [(u64, u64)], count: &mut usize) {
    let n = *count;
    for i in 1..n {
        let mut j = i;
        while j > 0 && segments[j - 1].0 > segments[j].0 {
            segments.swap(j - 1, j);
            j -= 1;
        }
    }
    let mut out = 0usize;
    for i in 0..n {
        let (s, e) = segments[i];
        if !valid_page_range(s, e) {
            continue;
        }
        if out > 0 && s <= segments[out - 1].1 {
            let prev_end = segments[out - 1].1;
            segments[out - 1].1 = prev_end.max(e);
        } else {
            segments[out] = (s, e);
            out += 1;
        }
    }
    *count = out;
}

/// Insert `[start, end)` into a sorted merged interval list. Returns false on
/// capacity exhaustion so callers can fail closed/diagnose instead of
/// silently undercounting.
fn add_merged_range(segments: &mut [(u64, u64)], count: &mut usize, start: u64, end: u64) -> bool {
    if !valid_page_range(start, end) {
        return false;
    }
    let n = *count;
    let mut pos = 0usize;
    while pos < n && segments[pos].1 < start {
        pos += 1;
    }
    let mut lo = start;
    let mut hi = end;
    let mut remove = 0usize;
    let mut scan = pos;
    while scan < n && segments[scan].0 <= hi {
        lo = lo.min(segments[scan].0);
        hi = hi.max(segments[scan].1);
        scan += 1;
        remove += 1;
    }
    if remove == 0 {
        if n >= segments.len() {
            return false;
        }
        segments.copy_within(pos..n, pos + 1);
        segments[pos] = (lo, hi);
        *count = n + 1;
        return true;
    }
    segments[pos] = (lo, hi);
    if scan > pos + 1 {
        segments.copy_within(scan..n, pos + 1);
    }
    *count = n - (remove - 1);
    true
}

/// Subtract `[rs, re)` from `segments[..*count]`, shifting in place. Returns
/// false (without mutating the list) on invalid range or capacity overflow, so
/// callers can fail closed instead of exposing reserved frames.
fn subtract_clean_range(
    segments: &mut [(u64, u64)],
    count: &mut usize,
    rs: u64,
    re: u64,
) -> bool {
    if rs >= re || !valid_page_range(rs, re) {
        return false;
    }
    // Validate capacity for the worst-case single split first so failure
    // leaves the segment list untouched.
    let mut splits = 0usize;
    for k in 0..*count {
        let (s, e) = segments[k];
        if e <= rs || s >= re {
            continue;
        }
        if s < rs && e > re {
            splits += 1;
        }
    }
    if *count + splits > segments.len() {
        return false;
    }
    let mut k = 0usize;
    while k < *count {
        let (s, e) = segments[k];
        if s >= e {
            segments.copy_within(k + 1..*count, k);
            *count -= 1;
            continue;
        }
        if e <= rs || s >= re {
            k += 1;
            continue;
        }
        if s < rs && e > re {
            // Split: shift the tail right by one and write both pieces.
            let n = *count;
            segments.copy_within(k..n, k + 1);
            segments[k] = (s, rs);
            segments[k + 1] = (re, e);
            *count += 1;
            k += 2;
        } else if s < rs {
            segments[k] = (s, rs);
            k += 1;
        } else if e > re {
            segments[k] = (re, e);
            k += 1;
        } else {
            segments.copy_within(k + 1..*count, k);
            *count -= 1;
        }
    }
    true
}

/// The base custom identity map is guaranteed for 0..4 GiB; high RAM is mapped
/// separately through PD_HIGH. The buddy bitmap is dereferenced directly after
/// the CR3 switch, so keep its placement inside the guaranteed 0..4 GiB window.
const BITMAP_IDENTITY_LIMIT: u64 = 0x1_0000_0000;

fn bitmap_candidate_in_identity(candidate: u64, bytes: u64) -> bool {
    candidate >= BITMAP_MIN_PHYS
        && candidate.checked_add(bytes).is_some_and(|end| end <= BITMAP_IDENTITY_LIMIT)
}

fn place_bitmap(segments: &mut [(u64, u64)], count: usize, pages: usize, avoid: (u64, u64)) -> u64 {
    let bytes = pages as u64 * PAGE_SIZE;
    if bytes == 0 { return 0; }
    let overlaps_avoid = |candidate: u64| {
        candidate
            .checked_add(bytes)
            .is_some_and(|end| candidate < avoid.1 && avoid.0 < end)
    };

    // Highest first: keeps low memory contiguous and avoids reserved windows.
    for seg in segments[..count].iter_mut().rev() {
        let (s, e) = *seg;
        if e <= s || e.checked_sub(s).is_none_or(|len| len < bytes) { continue; }
        let candidate = e - bytes;
        if !bitmap_candidate_in_identity(candidate, bytes)
            || overlaps_window(candidate, bytes)
            || overlaps_avoid(candidate)
        {
            continue;
        }
        if !unsafe { range_writable(candidate, bytes) } { continue; }
        *seg = (s, candidate);
        return candidate;
    }
    // Fallback: first writable segment that fits, taken from its start.
    for seg in segments[..count].iter_mut() {
        let (s, e) = *seg;
        if e <= s || e.checked_sub(s).is_none_or(|len| len < bytes) { continue; }
        let candidate = s;
        if !bitmap_candidate_in_identity(candidate, bytes)
            || overlaps_window(candidate, bytes)
            || overlaps_avoid(candidate)
        {
            continue;
        }
        let Some(next) = candidate.checked_add(bytes) else { continue; };
        if !unsafe { range_writable(candidate, bytes) } { continue; }
        *seg = (next, e);
        return candidate;
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemoryDescriptorV1 {
    ty: u32,
    _pad: u32,
    phys_start: u64,
    virt_start: u64,
    page_count: u64,
    att: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryStats {
    // Physical memory (6 fields, backward compatible with v0.44)
    pub phys_max: u64,
    pub total_kib: u64,
    pub usable_kib: u64,
    pub free_kib: u64,
    pub used_kib: u64,
    pub reserved_kib: u64,

    // Kernel heap (added in v0.46 / NeoMem v0.1)
    pub kernel_heap_total_kib: u64,
    pub kernel_heap_used_kib: u64,
    pub kernel_heap_free_kib: u64,

    // User memory pools
    pub user_memory_total_kib: u64,
    pub user_memory_used_kib: u64,
    pub user_memory_free_kib: u64,

    // Paging
    pub total_pages: u64,
    pub free_pages: u64,
    pub used_pages: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct MemoryMap {
    pub total_phys: u64,
    pub highest_page: u64,
}

impl MemoryMap {
    pub fn highest_addr(&self) -> u64 {
        self.highest_page * PAGE_SIZE
    }
}

lazy_static! {
    static ref STATS: Mutex<MemoryStats> = Mutex::new(MemoryStats::default());
    static ref MMAP: Mutex<MemoryMap> = Mutex::new(MemoryMap { total_phys: 0, highest_page: 0 });
}

extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

pub fn init(boot_info: &crate::BootInfo) {
    let mut phys_max = 0u64;
    // Highest address that the allocator can actually hand out. Drives the
    // bitmap size; deliberately excludes reserved/MMIO space (#714).
    let mut usable_max = 0u64;
    let mut total_frames = 0u64;
    let mut usable_frames = 0u64;
    let mut clean_segments: [(u64, u64); MAX_CLEAN_SEGMENTS] =
        [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
    let mut clean_count = 0usize;
    let mut clean_overflow = false;
    let mut total_segments: [(u64, u64); MAX_CLEAN_SEGMENTS] =
        [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
    let mut total_count = 0usize;
    let mut total_overflow = false;

    let (Ok(mmap_addr), Ok(mmap_size), Ok(desc_size)) = (
        usize::try_from(boot_info.memory_map_addr),
        usize::try_from(boot_info.memory_map_size),
        usize::try_from(boot_info.memory_map_desc_size),
    ) else {
        return;
    };

    if mmap_addr == 0
        || desc_size < size_of::<MemoryDescriptorV1>()
        || desc_size == 0
        || mmap_size == 0
        || boot_info
            .memory_map_addr
            .checked_add(boot_info.memory_map_size)
            .is_none()
    {
        return;
    }

    RAM_REGION_COUNT.store(0, Ordering::Relaxed);
    let mmap_bytes = unsafe { core::slice::from_raw_parts(mmap_addr as *const u8, mmap_size) };
    let entry_count = mmap_size / desc_size;

    for i in 0..entry_count {
        let off = i * desc_size;
        let desc_ptr = unsafe { mmap_bytes.as_ptr().add(off) as *const MemoryDescriptorV1 };
        let desc = unsafe { core::ptr::read_unaligned(desc_ptr) };

        if desc.page_count == 0 {
            continue;
        }
        let Some(span) = desc.page_count.checked_mul(PAGE_SIZE) else {
            continue;
        };
        let start = desc.phys_start;
        let Some(end) = start.checked_add(span) else {
            continue;
        };
        if !valid_page_range(start, end) {
            continue;
        }
        phys_max = phys_max.max(end);

        let total_for_this = (end - start) / PAGE_SIZE;
        if !add_merged_range(&mut total_segments, &mut total_count, start, end) {
            total_overflow = true;
        }

        // Authoritative RAM set for panic/diagnostic validation: include all
        // firmware RAM types (loader/boot/runtime/conventional/ACPI), exclude
        // unusable(8), reserved(0) and MMIO/port/pal/persistent(11+).
        if matches!(
            desc.ty,
            MEM_LOADER_CODE | MEM_LOADER_DATA
                | MEM_BOOT_SERVICES_CODE | MEM_BOOT_SERVICES_DATA
                | MEM_RUNTIME_SERVICES_CODE | MEM_RUNTIME_SERVICES_DATA
                | MEM_CONVENTIONAL | MEM_ACPI_RECLAIM | MEM_ACPI_NVS
        ) {
            record_ram_region(start, end);
        }
        if matches!(desc.ty, MEM_CONVENTIONAL | MEM_BOOT_SERVICES_CODE | MEM_BOOT_SERVICES_DATA) {
            if let Some((usable_start, usable_end)) = clamp_usable_range(start, end) {
                usable_max = usable_max.max(usable_end);
                if !add_merged_range(
                    &mut clean_segments,
                    &mut clean_count,
                    usable_start,
                    usable_end,
                ) {
                    clean_overflow = true;
                }
            }
        }
    }
    if clean_overflow {
        kwarn!(LogSubsys::Memory,
            "Firmware memory map exceeds {} usable regions; refusing to drop memory silently",
            MAX_CLEAN_SEGMENTS);
        panic!("memory: firmware memory map exceeds clean-segment capacity");
    }
    if total_overflow {
        kwarn!(LogSubsys::Memory,
            "Firmware memory map exceeds {} total regions", MAX_CLEAN_SEGMENTS);
        panic!("memory: firmware memory map exceeds total-region capacity");
    }
    total_frames = total_segments[..total_count].iter()
        .map(|&(s, e)| (e - s) / PAGE_SIZE)
        .sum();
    normalize_clean_segments(&mut clean_segments, &mut clean_count);
    // Recount usable frames after merging raw descriptors so duplicate or
    // overlapping firmware entries cannot inflate memory statistics.
    usable_frames = clean_segments[..clean_count].iter()
        .map(|&(s, e)| (e - s) / PAGE_SIZE)
        .sum();

    let fb_reserved = if boot_info.fb_info.is_valid() {
        let base = boot_info.fb_info.base_address;
        (base, base.saturating_add(boot_info.fb_info.size as u64))
    } else {
        // Invalid/missing framebuffer: reserve nothing (the (0, 0) empty range
        // is a no-op in the segment subtraction below).
        (0, 0)
    };
    let reserved: &[(u64, u64)] = &[
        (0, 0x10_0000),
        (unsafe { &__kernel_start as *const u8 as u64 },
         unsafe { &__kernel_end as *const u8 as u64 }),
        fb_reserved,
    ];

    let mut ranges_to_subtract: [(u64, u64); 10] = [(0, 0); 10];
    ranges_to_subtract[0] = reserved[0];
    ranges_to_subtract[1] = reserved[1];
    ranges_to_subtract[2] = reserved[2];
    ranges_to_subtract[3] = USER_WINDOW;
    ranges_to_subtract[4] = (
        crate::memory::allocator::HEAP_START,
        crate::memory::allocator::HEAP_START + crate::memory::allocator::HEAP_SIZE,
    );
    ranges_to_subtract[5] = PROCESS_HEAP_WINDOW;
    ranges_to_subtract[6] = MMAP_WINDOW;
    ranges_to_subtract[7] = NXL_WINDOW;
    ranges_to_subtract[8] = DRIVER_ISO_WINDOW;
    ranges_to_subtract[9] = CRASH_DUMP_WINDOW;
    for &(raw_s, raw_e) in &ranges_to_subtract {
        if raw_s >= raw_e {
            continue;
        }
        // Expand reserved regions to whole pages so no partially covered
        // frame is ever handed to the allocator.
        let rs = raw_s & !(PAGE_SIZE - 1);
        let re = match raw_e.checked_add(PAGE_SIZE - 1) {
            Some(v) => v & !(PAGE_SIZE - 1),
            None => {
                kwarn!(LogSubsys::Memory,
                    "Reserved range end overflow 0x{:x}..0x{:x}; failing closed", raw_s, raw_e);
                panic!("memory: reserved range overflow");
            }
        };
        if re <= rs {
            continue;
        }
        if !subtract_clean_range(&mut clean_segments, &mut clean_count, rs, re) {
            kwarn!(LogSubsys::Memory,
                "Invalid/overflowing reserved range 0x{:x}..0x{:x}; failing closed", rs, re);
            panic!("memory: cannot subtract reserved/alias range from clean map");
        }
    }

    // ── Allocate dynamic bitmap for buddy allocator ──
    // The bitmap must be allocated BEFORE buddy init since the buddy
    // allocator manages all remaining physical memory.
    //
    // Size it from the highest *usable* address, never from `phys_max`: the
    // UEFI map contains a multi-TiB PCIe ECAM window, which used to inflate
    // the bitmap to 32 MB and push it over firmware page tables (#714).
    let mut bitmap_words = bitmap_words_for(usable_max);
    let mut bitmap_pages = bitmap_words.saturating_mul(8).div_ceil(4096);
    let mut bitmap_phys = 0u64;

    // The firmware memory map reports the whole 1 MiB..end as usable, but the
    // kernel image, the live boot stack and low memory are still in use. The
    // bitmap was placed at 0x1f03f000, inside the BSP stack, and corrupted it
    // (wild jumps / BTree pointers) (#844). Reserve a generous window around
    // the current RSP and keep the bitmap out of it.
    let boot_rsp = unsafe { crate::hal::raw::raw_read_rsp() };
    let stack_lo = boot_rsp.saturating_sub(128 * 1024) & !0xFFF;
    let stack_hi = (boot_rsp + 64 * 1024 + 0xFFF) & !0xFFF;
    let avoid = (stack_lo, stack_hi);

    if bitmap_pages > 0 {
        bitmap_phys = place_bitmap(&mut clean_segments, clean_count, bitmap_pages, avoid);
        if bitmap_phys == 0 {
            // Retry with the legacy 4 GB tracking bitmap (128 KB). This is a
            // last resort for maps where no writable segment fits the full
            // bitmap; it must never place the bitmap over read-only frames.
            kwarn!(LogSubsys::Memory,
                "Could not place {} bitmap pages in writable memory, \
                 limiting to 4 GB tracking",
                bitmap_pages
            );
            bitmap_words = crate::memory::buddy::LEGACY_BITMAP_WORDS;
            bitmap_pages = bitmap_words.saturating_mul(8).div_ceil(4096);
            bitmap_phys = place_bitmap(&mut clean_segments, clean_count, bitmap_pages, avoid);
        }
        if bitmap_phys == 0 {
            panic!("Cannot allocate bitmap pages for buddy allocator");
        }
        // Zero-fill the bitmap pages
        for i in 0..bitmap_pages {
            unsafe { core::ptr::write_bytes((bitmap_phys + i as u64 * 4096) as *mut u8, 0, 4096); }
        }
    }

    // Initialise the buddy bitmap
    buddy::init_bitmap(bitmap_phys as *mut u64, bitmap_words);

    let mut buddy_regions: [(u64, u64); MAX_CLEAN_SEGMENTS] = [(0, 0); MAX_CLEAN_SEGMENTS];
    let mut buddy_count = 0usize;
    for &(s, e) in clean_segments[..clean_count].iter() {
        if e > s && buddy_count < MAX_CLEAN_SEGMENTS {
            buddy_regions[buddy_count] = (s, e);
            buddy_count += 1;
        }
    }

    buddy::init_from_regions(&buddy_regions[..buddy_count], phys_max);

    // Mark bitmap pages as used in the buddy allocator
    if bitmap_phys > 0 && bitmap_pages > 0 {
        buddy::mark_used_region(bitmap_phys, bitmap_pages as u64 * 4096);
    }

    // Low memory (real-mode IVT/trampoline), the loaded kernel image and the
    // live boot stack are reported as usable by firmware but must never be
    // handed out: the bitmap itself was placed inside the BSP stack (#844).
    let kernel_end = unsafe {
        extern "C" { static __kernel_end: u8; }
        (&__kernel_end as *const u8 as u64 + 0xFFF) & !0xFFF
    };
    buddy::mark_used_region(0, 0x10_0000);
    buddy::mark_used_region(0x10_0000, kernel_end.saturating_sub(0x10_0000));
    buddy::mark_used_region(stack_lo, stack_hi.saturating_sub(stack_lo));
    kinfo!(
        LogSubsys::Memory,
        "Reserved low memory, kernel image 0x100000..0x{:x} and boot stack 0x{:x}..0x{:x}",
        kernel_end,
        stack_lo,
        stack_hi
    );

    // #761: the user window (4-36 MB) is identity-mapped with USER_ACCESSIBLE
    // in the shared page tables. Those physical frames belong to Ring 3 code
    // and stacks, so the buddy allocator must never hand them to the kernel:
    // a page table or heap object placed there would be writable from Ring 3.
    buddy::mark_used_region(USER_WINDOW.0, USER_WINDOW.1 - USER_WINDOW.0);
    // Kernel heap (36-52 MB) is a fixed identity-mapped virtual range owned by
    // the kernel allocator; never hand its physical frames to buddies/user
    // mappings (a zeroed user page or page table could corrupt live heap
    // objects such as kernel stacks).
    buddy::mark_used_region(
        crate::memory::allocator::HEAP_START,
        crate::memory::allocator::HEAP_SIZE,
    );
    // Process heaps are identity-mapped USER_ACCESSIBLE; never hand their
    // frames to the kernel (SMAP fault / Ring 3 exposure).
    buddy::mark_used_region(
        PROCESS_HEAP_WINDOW.0,
        PROCESS_HEAP_WINDOW.1 - PROCESS_HEAP_WINDOW.0,
    );
    // #939: the mmap window is identity-mapped USER_ACCESSIBLE|WRITABLE by
    // `init_mmap_demand_paging`; its frames must never back kernel page
    // tables, slab objects or stacks (writable from Ring 3 otherwise).
    buddy::mark_used_region(MMAP_WINDOW.0, MMAP_WINDOW.1 - MMAP_WINDOW.0);
    // NXL virtual window: reserved for shared library mappings.
    if NXL_WINDOW.0 < usable_max {
        let end = NXL_WINDOW.1.min(usable_max);
        if end > NXL_WINDOW.0 {
            buddy::mark_used_region(NXL_WINDOW.0, end - NXL_WINDOW.0);
        }
    }
    // NEM driver isolation window: its virtual range is remapped to driver
    // frames in every process root (shared kernel PT), so physical frames at
    // these addresses must never be handed out as user/page-table frames.
    // Otherwise kernel physical-address aliases (ELF load, PTE walks) would
    // hit the isolated driver mapping instead of the allocated frame (#ISO).
    if DRIVER_ISO_WINDOW.0 < usable_max {
        let end = DRIVER_ISO_WINDOW.1.min(usable_max);
        if end > DRIVER_ISO_WINDOW.0 {
            buddy::mark_used_region(DRIVER_ISO_WINDOW.0, end - DRIVER_ISO_WINDOW.0);
        }
    }

    // Firmware page tables and read-only (W^X) RAM are still live: keep them
    // out of the buddy allocator until the kernel installs its own tables.
    unsafe { reserve_firmware_paging_frames(); }
    // The reservations above only set bitmap bits; rebuild the order lists so
    // those frames are not handed out from stale free runs.
    buddy::rebuild_free_lists();

    kinfo!(LogSubsys::Memory,
        "Buddy bitmap: {} KB at 0x{:x} for {} MiB usable",
        bitmap_words.saturating_mul(8) / 1024,
        bitmap_phys,
        usable_max / 0x10_0000);

    let free_pages = buddy::free_pages();
    let _total_frames = total_frames;
    let _usable_frames = usable_frames;
    // Boot-time snapshot: dynamic fields (kernel_heap, user, paging) are
    // recomputed in stats() on each call. Set them to 0 here.
    let stats = MemoryStats {
        phys_max,
        total_kib: _total_frames.saturating_mul(4),
        usable_kib: _usable_frames.saturating_mul(4),
        free_kib: free_pages.saturating_mul(4),
        used_kib: _usable_frames.saturating_mul(4).saturating_sub(free_pages.saturating_mul(4)),
        reserved_kib: _total_frames.saturating_mul(4).saturating_sub(_usable_frames.saturating_mul(4)),
        kernel_heap_total_kib: 0,
        kernel_heap_used_kib: 0,
        kernel_heap_free_kib: 0,
        user_memory_total_kib: 0,
        user_memory_used_kib: 0,
        user_memory_free_kib: 0,
        total_pages: 0,
        free_pages: 0,
        used_pages: 0,
    };
    *STATS.lock() = stats;

    let highest_page = if phys_max > 0 { (phys_max - 1) / PAGE_SIZE + 1 } else { 0 };
    *MMAP.lock() = MemoryMap { total_phys: phys_max, highest_page };

    layout::init_default();
    validate_layout_consistency();
}

pub fn validate_layout_consistency() {
    let l = layout::layout().lock();
    if let Some(r) = l.find_region(b"user_window\0") {
        assert_eq!(r.base, crate::arch::x64::paging::USER_BASE,
            "layout USER_BASE mismatch: layout=0x{:x}, const=0x{:x}", r.base, crate::arch::x64::paging::USER_BASE);
    }
    if let Some(r) = l.find_region(b"kernel_heap\0") {
        assert_eq!(r.base, 0x0240_0000,
            "layout kernel_heap mismatch");
    }
    if let Some(r) = l.find_region(b"driver_iso\0") {
        assert_eq!(r.base, crate::memory::layout::DRIVER_ISO_BASE,
            "layout DRIVER_ISO_BASE mismatch");
    }
}

pub fn stats() -> MemoryStats {
    let base = *STATS.lock();

    // Recompute free/used from buddy allocator (changes dynamically)
    let free_pages_now = buddy::free_pages();
    let free_kib = free_pages_now.saturating_mul(4);
    let used_kib = base.usable_kib.saturating_sub(free_kib);

    // Kernel heap: total from allocator, used from slab allocator
    let kernel_heap_total = crate::allocator::HEAP_SIZE / 1024;
    let (_, _, _, slab_used_bytes) = crate::allocator::ALLOCATOR.usage();
    let kernel_used = slab_used_bytes / 1024;
    let kernel_free = kernel_heap_total.saturating_sub(kernel_used);

    // User memory: total pool sizes (heap slots + mmap region)
    let user_heap_total = crate::arch::x64::paging::MAX_HEAP_SLOTS as u64
        * crate::arch::x64::paging::PROCESS_HEAP_SIZE / 1024;
    let mmap_total = crate::arch::x64::paging::MMAP_TOTAL_SIZE / 1024;
    let user_total = user_heap_total + mmap_total;
    let used_slots = crate::arch::x64::paging::used_heap_slots() as u64;
    let user_used = used_slots * crate::arch::x64::paging::PROCESS_HEAP_SIZE / 1024;
    let user_free = user_total.saturating_sub(user_used);

    // Paging stats from buddy allocator
    let total_frames = buddy::total_frames();

    MemoryStats {
        phys_max: base.phys_max,
        total_kib: base.total_kib,
        usable_kib: base.usable_kib,
        free_kib,
        used_kib,
        reserved_kib: base.reserved_kib,
        kernel_heap_total_kib: kernel_heap_total,
        kernel_heap_used_kib: kernel_used,
        kernel_heap_free_kib: kernel_free,
        user_memory_total_kib: user_total,
        user_memory_used_kib: user_used,
        user_memory_free_kib: user_free,
        total_pages: total_frames,
        free_pages: free_pages_now,
        used_pages: total_frames.saturating_sub(free_pages_now),
    }
}

pub fn memory_map() -> MemoryMap {
    *MMAP.lock()
}

/// Frames handed out inside the user window (must stay zero). Diagnostic
/// counter for the #761 invariant guard.
static USER_WINDOW_ALLOCS: AtomicU64 = AtomicU64::new(0);

pub fn user_window_alloc_count() -> u64 {
    USER_WINDOW_ALLOCS.load(Ordering::Relaxed)
}

#[inline]
fn overlaps_user_window(addr: u64, size: u64) -> bool {
    let (start, end) = USER_WINDOW;
    addr < end && addr.saturating_add(size) > start
}

pub fn allocate_frame() -> Option<u64> {
    let addr = buddy::allocate_frame()?;
    if addr >= crate::memory::allocator::HEAP_START
        && addr < crate::memory::allocator::HEAP_START + crate::memory::allocator::HEAP_SIZE
    {
        panic!("buddy allocator returned frame 0x{:x} inside kernel heap", addr);
    }
    if overlaps_user_window(addr, PAGE_SIZE) {
        USER_WINDOW_ALLOCS.fetch_add(1, Ordering::Relaxed);
        panic!(
            "buddy allocator returned frame 0x{:x} inside USER_WINDOW",
            addr
        );
    }
    Some(addr)
}

pub fn free_frame(phys: u64) {
    buddy::free_frame(phys);
}

pub fn alloc_frames(order: usize) -> Option<u64> {
    let addr = buddy::alloc_frames(order)?;
    let size = PAGE_SIZE << order;
    if addr + size > crate::memory::allocator::HEAP_START
        && addr < crate::memory::allocator::HEAP_START + crate::memory::allocator::HEAP_SIZE
    {
        panic!("buddy allocator returned block 0x{:x}+0x{:x} inside kernel heap", addr, size);
    }
    if overlaps_user_window(addr, size) {
        USER_WINDOW_ALLOCS.fetch_add(1, Ordering::Relaxed);
        panic!(
            "buddy allocator returned {}-frame block 0x{:x} inside USER_WINDOW",
            1usize << order,
            addr
        );
    }
    Some(addr)
}

pub fn free_frames(phys: u64, order: usize) {
    buddy::free_frames(phys, order);
}

pub fn reserve_range(start: u64, size: u64) {
    buddy::mark_used_region(start, size);
    // `mark_used_region` only updates the bitmap, so the frame could still sit
    // inside an already-published free run. Rebuild the free lists.
    buddy::rebuild_free_lists();
}

pub fn page_size() -> u64 {
    PAGE_SIZE
}

pub fn max_phys_addr() -> u64 {
    MMAP.lock().highest_addr()
}

// ── Stress tests ───────────────────────────────────────────────────

pub fn register_stress_tests() {
    extern crate alloc;
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use alloc::boxed::Box;
    use alloc::vec::Vec;
    use alloc::string::String;

    // Regression for #611: paging totals must reflect managed frames, not
    // phys_max, so they stay consistent with free/used.
    test_case!("memory_paging_stats_consistent", {
        let s = stats();
        test_eq!(s.used_pages, s.total_pages.saturating_sub(s.free_pages));
        test_true!(s.free_pages <= s.total_pages);
        test_true!(s.total_pages.saturating_mul(4) <= s.total_kib);
    });

    // Regression for #714: the buddy bitmap must be sized from usable memory,
    // not from `phys_max` (which includes the multi-TiB PCIe ECAM window), and
    // must never be placed over firmware read-only frames.
    test_case!("memory_ram_map_covers_loader_and_crash_area", {
        // The kernel image/page tables/boot stack live in loader/boot-services
        // memory from the firmware map; the fixed crash-dump area must also be
        // firmware RAM, not an MMIO hole.
        let rsp = unsafe { crate::hal::raw::raw_read_rsp() };
        test_true!(is_ram_range(rsp.saturating_sub(0x1000) & !0xFFF, 0x1000));
        test_true!(is_ram_range(0x0F00_0000, 0x1000));
        // Known non-RAM address well above any firmware RAM/MMIO window
        // (4 GiB machines can legitimately have RAM starting at 0x1_0000_0000).
        test_true!(!is_ram_range(0x0000_8000_0000_0000, 0x1000));
    });

    test_case!("memory_bitmap_sized_by_usable", {
        // 512 MB of usable RAM -> 131072 frames -> 2048 words -> 16 KiB.
        test_eq!(bitmap_words_for(0x2000_0000), 2048);
        // Sizing from the 1 TiB ECAM window used to request 32 MB.
        test_true!(bitmap_words_for(0x1000_0000_0000) > 4_000_000);
        test_true!(bitmap_words_for(0x2000_0000) < bitmap_words_for(0x1000_0000_0000));
    });

    // Regression for #761: the identity-mapped user window must be reserved in
    // the buddy allocator, so no kernel allocation can alias Ring 3 memory.
    test_case!("memory_kernel_heap_reserved_from_buddy", {
        // The kernel heap is a fixed identity-mapped range owned by the slab
        // allocator; its physical frames must never be handed out as generic
        // user/page-table frames.
        let start = crate::memory::allocator::HEAP_START;
        let end = start + crate::memory::allocator::HEAP_SIZE;
        test_true!(!buddy::is_free_frame(start));
        test_true!(!buddy::is_free_frame(end - PAGE_SIZE));
        let frames = 64usize;
        for _ in 0..frames {
            if let Some(p) = allocate_frame() {
                test_true!(p < start || p >= end);
                free_frame(p);
            }
        }
    });

    test_case!("memory_user_window_reserved", {
        let base = crate::arch::x64::paging::USER_BASE;
        let limit = crate::arch::x64::paging::USER_LIMIT;
        test_true!(!buddy::is_free_frame(base));
        test_true!(!buddy::is_free_frame(limit - PAGE_SIZE));

        let mut frames = Vec::new();
        for _ in 0..128 {
            match allocate_frame() {
                Some(p) => {
                    test_true!(p < base || p >= limit);
                    frames.push(p);
                }
                None => break,
            }
        }
        for p in frames {
            free_frame(p);
        }

        let block = alloc_frames(2).expect("alloc_frames failed");
        test_true!(block + 4 * PAGE_SIZE <= base || block >= limit);
        free_frames(block, 2);
        test_eq!(user_window_alloc_count(), 0);
    });

    // Every page-table frame must live outside the user window; otherwise a
    // Ring 3 write could rewrite the tables that map the kernel (#761).
    test_case!("memory_page_tables_outside_user_window", {
        let base = crate::arch::x64::paging::USER_BASE;
        let limit = crate::arch::x64::paging::USER_LIMIT;
        let outside = |p: u64| !(p < limit && p + PAGE_SIZE > base);

        let cr3 = crate::hal::read_cr3() & !0xFFF;
        test_true!(outside(cr3));
        let pml4 = cr3 as *const u64;
        for i in 0..512usize {
            let e1 = unsafe { *pml4.add(i) };
            if e1 & PTE_PRESENT == 0 || e1 & PTE_HUGE != 0 {
                continue;
            }
            let pdpt = (e1 & PTE_ADDR_MASK) as *const u64;
            test_true!(outside(pdpt as u64));
            for j in 0..512usize {
                let e2 = unsafe { *pdpt.add(j) };
                if e2 & PTE_PRESENT == 0 || e2 & PTE_HUGE != 0 {
                    continue;
                }
                let pd = (e2 & PTE_ADDR_MASK) as *const u64;
                test_true!(outside(pd as u64));
                for k in 0..512usize {
                    let e3 = unsafe { *pd.add(k) };
                    if e3 & PTE_PRESENT == 0 || e3 & PTE_HUGE != 0 {
                        continue;
                    }
                    let pt = (e3 & PTE_ADDR_MASK) as *const u64;
                    test_true!(outside(pt as u64));
                }
            }
        }
    });

    // Regression: the NEM isolation window remaps 0x3000_0000..0x3100_0000
    // to driver frames in the shared kernel page tables. Physical frames in
    // that range must never be allocated to user/page-table memory, otherwise
    // kernel identity-alias copies (ELF loading, page-table walks) silently
    // write/read the driver mapping instead of the allocated frame.
    test_case!("memory_driver_iso_window_reserved", {
        let base = crate::memory::layout::DRIVER_ISO_BASE;
        let limit = base + 0x0100_0000;
        for p in (base..limit).step_by(PAGE_SIZE as usize) {
            test_true!(!buddy::is_free_frame(p));
        }
        let mut frames = Vec::new();
        for _ in 0..128 {
            match allocate_frame() {
                Some(p) => {
                    test_true!(p < base || p >= limit);
                    frames.push(p);
                }
                None => break,
            }
        }
        for p in frames {
            free_frame(p);
        }
        let block = alloc_frames(2).expect("alloc_frames failed");
        test_true!(block + 4 * PAGE_SIZE <= base || block >= limit);
        free_frames(block, 2);
    });

    // Regression: the dynamic buddy bitmap itself must not be placed inside
    // a fixed alias window (notably DRIVER_ISO): the isolation layer later
    // remaps those virtual addresses to driver frames, which would overwrite
    // the live bitmap. A candidate segment wholly inside the window has no
    // safe placement and must return 0 rather than alias the bitmap.
    test_case!("memory_bitmap_placement_avoids_virtual_alias_windows", {
        for window in [
            USER_WINDOW,
            PROCESS_HEAP_WINDOW,
            MMAP_WINDOW,
            NXL_WINDOW,
            DRIVER_ISO_WINDOW,
            CRASH_DUMP_WINDOW,
        ] {
            let mut seg = [(window.0, window.1)];
            let phys = place_bitmap(&mut seg, 1, 1, (0, 0));
            test_eq!(phys, 0);
        }
    });

    test_case!("memory_bitmap_stays_inside_identity_map", {
        // Firmware may map RAM above 4 GiB writable, but the kernel's custom
        // page tables only identity-map 0..4 GiB. The bitmap must never be
        // placed above that boundary (5 GiB machines used to fault on first
        // allocation after CR3 switch).
        let mut seg = [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
        seg[0] = (0x1_0000_0000, 0x1_4000_0000);
        let count = 1usize;
        test_eq!(place_bitmap(&mut seg, count, 4, (0, 0)), 0);
        let mut seg2 = [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
        seg2[0] = (0x100_0000, 0x4000_0000);
        seg2[1] = (0x4000_0000, 0x1_4000_0000);
        let phys = place_bitmap(&mut seg2, 2, 4, (0, 0));
        test_true!(phys >= 0x100_0000 && phys + 4 * PAGE_SIZE <= 0x1_0000_0000);
    });

    test_case!("memory_bitmap_clean_segments_split_around_windows", {
        let mut seg = [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
        seg[0] = (USER_WINDOW.0, CRASH_DUMP_WINDOW.1);
        let mut count = 1usize;
        test_true!(subtract_clean_range(&mut seg, &mut count, USER_WINDOW.0, USER_WINDOW.1));
        test_true!(subtract_clean_range(&mut seg, &mut count, CRASH_DUMP_WINDOW.0, CRASH_DUMP_WINDOW.1));
        test_eq!(count, 1);
        test_eq!(seg[0], (USER_WINDOW.1, CRASH_DUMP_WINDOW.0));
    });

    test_case!("memory_clean_segments_fragmented_and_capacity", {
        // 64 disjoint usable runs are retained and an interior split adds one;
        // invalid/empty ranges fail closed without mutating the list.
        let mut seg = [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
        let mut count = 0usize;
        for i in 0..65u64 {
            let s = 0x0010_0000 + i * 0x20_0000;
            test_true!(append_clean_segment(&mut seg, &mut count, s, s + 0x10_0000));
        }
        test_eq!(count, 65);
        test_eq!(subtract_clean_range(&mut seg, &mut count, 0x0020_0000, 0x0020_0000), false);
        test_eq!(subtract_clean_range(&mut seg, &mut count, 0x0030_0000, 0x0020_0000), false);
        test_eq!(count, 65);
        test_true!(subtract_clean_range(&mut seg, &mut count, 0x0018_0000, 0x001C_0000));
        test_eq!(count, 66);
        // Overlapping descriptors are merged, not double-counted.
        let mut overlap = [(0x100000u64, 0x300000u64), (0x200000, 0x400000)];
        let mut oc = 2usize;
        normalize_clean_segments(&mut overlap, &mut oc);
        test_eq!(oc, 1);
        test_eq!(overlap[0], (0x100000, 0x400000));
        // Many adjacent firmware descriptors must merge in place instead of
        // overflowing the fixed capacity before normalization.
        let mut adjacent = [(0u64, 0u64); MAX_CLEAN_SEGMENTS];
        let mut ac = 0usize;
        for i in 0..161u64 {
            let s = 0x1000_0000 + i * 0x10_0000;
            test_true!(add_merged_range(&mut adjacent, &mut ac, s, s + 0x10_0000));
        }
        test_eq!(ac, 1);
        test_eq!(adjacent[0], (0x1000_0000, 0x1000_0000 + 161 * 0x10_0000));
        // Capacity exhaustion fails closed without mutating the array.
        let mut full = [(0x100000u64, 0x200000u64); MAX_CLEAN_SEGMENTS];
        let mut fc = MAX_CLEAN_SEGMENTS;
        let before = full[0];
        test_eq!(subtract_clean_range(&mut full, &mut fc, 0x150000, 0x160000), false);
        test_eq!(fc, MAX_CLEAN_SEGMENTS);
        test_eq!(full[0], before);
        // Misaligned/empty descriptors are rejected.
        test_eq!(append_clean_segment(&mut seg, &mut count, 0x1001, 0x2000), false);
        test_eq!(append_clean_segment(&mut seg, &mut count, 0x2000, 0x2000), false);
        // Usable ranges above the 68 GiB direct-map limit are never exposed.
        let limit = crate::memory::layout::DIRECT_MAP_LIMIT;
        test_eq!(clamp_usable_range(limit, limit + 0x10_0000), None);
        let straddle = clamp_usable_range(limit - 0x20_0000, limit + 0x20_0000);
        test_eq!(straddle, Some((limit - 0x20_0000, limit)));
        test_eq!(clamp_usable_range(0x1000_0000, 0x2000_0000), Some((0x1000_0000, 0x2000_0000)));
    });

    // Regression for #939: the mmap window is identity-mapped with
    // USER_ACCESSIBLE|WRITABLE, so the buddy must never hand its frames to
    // the kernel. The reservation only matters when RAM extends past the
    // window (it starts at 512 MiB).
    test_case!("memory_mmap_window_reserved", {
        let base = crate::arch::x64::paging::MMAP_BASE;
        let limit = base + crate::arch::x64::paging::MMAP_TOTAL_SIZE;
        // Every 4 KiB frame in the window must be reserved.
        for p in (base..limit).step_by(PAGE_SIZE as usize) {
            test_true!(!buddy::is_free_frame(p));
        }

        let mut frames = Vec::new();
        for _ in 0..128 {
            match allocate_frame() {
                Some(p) => {
                    test_true!(p < base || p >= limit);
                    frames.push(p);
                }
                None => break,
            }
        }
        for p in frames {
            free_frame(p);
        }

        let block = alloc_frames(2).expect("alloc_frames failed");
        test_true!(block + 4 * PAGE_SIZE <= base || block >= limit);
        free_frames(block, 2);
    });

    // The 4 KiB split of the mmap window must allocate its page-table frames
    // outside the window too; otherwise Ring 3 could rewrite them (#939).
    // Also verifies that demand-page allocation still works.
    test_case!("memory_mmap_split_tables_outside_window", {
        let base = crate::arch::x64::paging::MMAP_BASE;
        let limit = base + crate::arch::x64::paging::MMAP_TOTAL_SIZE;
        let outside = |p: u64| !(p < limit && p + PAGE_SIZE > base);

        // #940: the boot split must leave mmap leaves non-present so the
        // first Ring 3 access still triggers demand paging at 4 KiB granularity.
        test_true!(unsafe { walk_leaf(base).is_none() });

        let cr3 = crate::hal::read_cr3() & !0xFFF;
        let pml4e = unsafe { *((cr3 + 8 * ((base >> 39) & 0x1FF)) as *const u64) };
        test_true!(pml4e & PTE_PRESENT != 0);
        let pdpt = pml4e & PTE_ADDR_MASK;
        test_true!(outside(pdpt));
        let pdpte = unsafe { *((pdpt + 8 * ((base >> 30) & 0x1FF)) as *const u64) };
        test_true!(pdpte & PTE_PRESENT != 0 && pdpte & PTE_HUGE == 0);
        let pd = pdpte & PTE_ADDR_MASK;
        test_true!(outside(pd));
        let pde = unsafe { *((pd + 8 * ((base >> 21) & 0x1FF)) as *const u64) };
        test_true!(pde & PTE_PRESENT != 0 && pde & PTE_HUGE == 0);
        let pt = pde & PTE_ADDR_MASK;
        test_true!(outside(pt));

        let phys = crate::arch::x64::paging::mmap_alloc_page(base, true)
            .expect("mmap_alloc_page failed");
        test_true!(phys < base || phys >= limit);
        test_true!(phys != base);
        // A freshly mapped anonymous page is zero-filled (no stale identity).
        unsafe {
            let bytes = core::slice::from_raw_parts(phys as *const u8, PAGE_SIZE as usize);
            test_true!(bytes.iter().all(|&b| b == 0));
        }
        let (leaf, granularity) = unsafe { walk_leaf(base).expect("mmap page leaf missing") };
        test_eq!(granularity, PAGE_SIZE);
        test_true!(leaf & PTE_PRESENT != 0);
        crate::arch::x64::paging::mmap_free_page(base);
        test_true!(unsafe { walk_leaf(base).is_none() });
    });

    test_case!("buddy_alloc_free_sanity", {
        let p = allocate_frame().expect("alloc failed");
        free_frame(p);
    });

    test_case!("buddy_free_clears_bitmap", {
        // Frees must clear the used bit; `rebuild_free_lists` relies on the
        // bitmap being authoritative.
        let p = allocate_frame().expect("alloc failed");
        test_true!(!buddy::is_free_frame(p));
        free_frame(p);
        test_true!(buddy::is_free_frame(p));
    });

    test_case!("buddy_double_free_is_rejected", {
        // #666 INV-5: a second free must be recorded as FREE_BAD and must not
        // change the free count or the free lists.
        let (bad_before, _) = crate::memory::slab::free_bad_stats();
        let free_before = buddy::free_pages();
        let p = allocate_frame().expect("alloc failed");
        free_frame(p);
        let free_after_first = buddy::free_pages();
        test_eq!(free_after_first, free_before);
        free_frame(p);
        let (bad_after, _) = crate::memory::slab::free_bad_stats();
        test_eq!(bad_after, bad_before + 1);
        test_eq!(buddy::free_pages(), free_after_first);
        // The allocator must still work after the rejected free.
        let q = allocate_frame().expect("alloc after double free");
        free_frame(q);
    });

    test_case!("buddy_invalid_free_reserved_is_rejected", {
        // Frame 0 belongs to reserved low memory (#666): freeing it is an
        // ownership violation, not a valid release.
        let (bad_before, _) = crate::memory::slab::free_bad_stats();
        let free_before = buddy::free_pages();
        free_frame(0);
        let (bad_after, _) = crate::memory::slab::free_bad_stats();
        test_eq!(bad_after, bad_before + 1);
        test_eq!(buddy::free_pages(), free_before);
    });

    test_case!("buddy_misaligned_and_out_of_range_frees_are_rejected", {
        let (bad_before, _) = crate::memory::slab::free_bad_stats();
        let free_before = buddy::free_pages();
        let p = allocate_frame().expect("alloc failed");
        free_frames(p + 1, 0); // misaligned
        free_frames(u64::MAX & !0xFFF, 0); // beyond the managed frames
        let (bad_after, _) = crate::memory::slab::free_bad_stats();
        test_eq!(bad_after, bad_before + 2);
        test_eq!(buddy::free_pages(), free_before - 1);
        free_frame(p);
    });

    test_case!("buddy_reserve_after_init_takes_effect", {
        // Regression for #714: reserving a range after `init_from_regions`
        // must remove it from the published free lists, not just flip bitmap
        // bits. Otherwise the allocator keeps handing the frame out.
        let p = allocate_frame().expect("alloc failed");
        free_frame(p);
        reserve_range(p, PAGE_SIZE);
        for _ in 0..64 {
            let q = allocate_frame().expect("alloc failed");
            test_true!(q != p);
            free_frame(q);
        }
    });

    test_case!("buddy_multiple_orders", {
        for order in 0..=4 {
            let p = alloc_frames(order).expect("alloc failed");
            free_frames(p, order);
        }
    });

    test_case!("kernel_data_pages_are_nx", {
        // #650: a kernel data page must be non-executable when NX is active.
        use crate::arch::x64::probe::{probe_exec, probe_last_error};
        use x86_64::structures::idt::PageFaultErrorCode;
        #[repr(C, align(4096))]
        struct WxPage([u8; 4096]);
        static mut WX_PAGE: WxPage = WxPage([0; 4096]);
        if !crate::arch::x64::features::nx_enabled() {
            return Ok(());
        }
        let addr = core::ptr::addr_of_mut!(WX_PAGE) as u64;
        // `ret`, in case the page were executable by mistake.
        unsafe { core::ptr::write_volatile(addr as *mut u8, 0xC3); }
        test_true!(probe_exec(addr).is_none());
        let e = probe_last_error();
        test_true!(e & PageFaultErrorCode::INSTRUCTION_FETCH.bits() != 0);
        test_true!(e & PageFaultErrorCode::PROTECTION_VIOLATION.bits() != 0);
    });

    test_case!("kernel_text_pages_stay_executable", {
        use crate::arch::x64::probe::probe_exec;
        if !crate::arch::x64::features::nx_enabled() {
            return Ok(());
        }
        extern "C" fn wx_text_probe() {}
        let addr = wx_text_probe as usize as u64;
        test_true!(probe_exec(addr).is_some());
    });

    test_case!("buddy_stress_100k_cycles", {
        let start = crate::hal::get_ticks();
        for _ in 0..100_000 {
            let p = allocate_frame().expect("alloc failed");
            free_frame(p);
        }
        let elapsed = crate::hal::get_ticks().wrapping_sub(start);
        let _ = elapsed;
    });

    test_case!("buddy_stress_random_orders", {
        for _ in 0..1000 {
            let order = (0usize..=6).map(|i| i * 3 % 7).next().unwrap_or(0);
            let p = alloc_frames(order).expect("alloc failed");
            free_frames(p, order);
        }
    });

    test_case!("stress_mem_alloc_free_storm", {
        for _ in 0..200 {
            let b = Box::new(42u64);
            let v = *b;
            core::mem::drop(b);
            test_eq!(v, 42);
        }
    });

    test_case!("stress_mem_vec_churn", {
        let mut v = Vec::new();
        for i in 0..100 { v.push(i); }
        test_eq!(v.len(), 100);
        while v.pop().is_some() {}
        test_eq!(v.len(), 0);
        for i in 0..50 { v.push(i * 2); }
        test_eq!(v.len(), 50);
        test_eq!(v[0], 0);
        test_eq!(v[49], 98);
    });

    test_case!("stress_mem_string_churn", {
        let mut s = String::new();
        for i in 0..50 {
            s.push_str("hello");
            test_eq!(s.len(), (i + 1) * 5);
        }
        s.clear();
        test_eq!(s.len(), 0);
        for _ in 0..30 { s.push('x'); }
        test_eq!(s.len(), 30);
    });
}

// ── #476 FREE_BAD allocator ownership audit tests ──────────────────────

pub fn register_free_bad_tests() {
    extern crate alloc;
    use crate::test_case;
    use crate::test_eq;
    use crate::test_true;
    use core::alloc::Layout;

    test_case!("n476_free_bad_ownership_detector", {
        use crate::slab::{audit_free_probe, FreeBadKind};

        let l8 = Layout::from_size_align(8, 8).unwrap();
        let l16 = Layout::from_size_align(16, 8).unwrap();

        // Valid slab allocation: ownership must be accepted.
        let p = unsafe { alloc::alloc::alloc(l8) };
        test_true!(!p.is_null());
        test_eq!(unsafe { audit_free_probe(p, l8) }, None);

        // Misaligned pointer into the same slab page.
        test_eq!(unsafe { audit_free_probe(p.add(1), l8) }, Some(FreeBadKind::Misaligned));

        // Wrong size class => owner mismatch.
        test_eq!(unsafe { audit_free_probe(p, l16) }, Some(FreeBadKind::OwnerMismatch));

        // Out of range (page base 0).
        test_eq!(unsafe { audit_free_probe(0x8 as *mut u8, l8) }, Some(FreeBadKind::OutOfRange));

        // Not owned: a kernel image address, outside the fallback heap and with
        // no slab page magic.
        static SENTINEL: u64 = 0;
        let s = (&SENTINEL) as *const u64 as *mut u8;
        test_eq!(unsafe { audit_free_probe(s, l8) }, Some(FreeBadKind::NotOwned));

        // Free it, then re-probe: a second free must be detected.
        unsafe { alloc::alloc::dealloc(p, l8) };
        test_eq!(unsafe { audit_free_probe(p, l8) }, Some(FreeBadKind::AlreadyFree));
    });

    test_case!("n476_free_bad_cross_cpu_slab_cache", {
        use crate::slab::{audit_free_probe, FreeBadKind};
        use crate::arch::x64::cpu_local;
        let l8 = Layout::from_size_align(8, 8).unwrap();
        let p = unsafe { alloc::alloc::alloc(l8) };
        test_true!(!p.is_null());
        // Inject p into CPU1's hot cache for the 8-byte size class, then probe
        // as if a migrated thread freed it a second time on CPU0.
        let page = cpu_local::kprcb_page(1);
        if let Some(page) = page {
            let cache_base = page + cpu_local::OFFSET_SLAB_CACHES as u64;
            let count_ptr = (cache_base + 0x108) as *mut u16;
            let slot0_ptr = (cache_base + 0x008) as *mut u64;
            let saved_count = unsafe { core::ptr::read_volatile(count_ptr) };
            let saved_slot0 = unsafe { core::ptr::read_volatile(slot0_ptr) };
            unsafe {
                core::ptr::write_volatile(slot0_ptr, p as u64);
                core::ptr::write_volatile(count_ptr, 1u16);
                core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
            }
            let found = unsafe { audit_free_probe(p, l8) };
            unsafe {
                core::ptr::write_volatile(count_ptr, saved_count);
                core::ptr::write_volatile(slot0_ptr, saved_slot0);
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            }
            test_eq!(found, Some(FreeBadKind::AlreadyFree));
        }
        unsafe { alloc::alloc::dealloc(p, l8) };
    });
}


