use spin::Mutex;
use lazy_static::lazy_static;
use core::cmp;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::memory::slab;

/// Frames that could not be inserted into a fixed free-list (order slot full).
/// They are marked used again instead of being silently dropped; free_pages
/// stays exact and the overflow is observable.
pub static FREE_SLOT_OVERFLOW: AtomicU64 = AtomicU64::new(0);

pub fn free_slot_overflow_count() -> u64 {
    FREE_SLOT_OVERFLOW.load(Ordering::Relaxed)
}

const PAGE_SIZE: u64 = 4096;
pub const MAX_ORDER: usize = 10;
pub const MAX_FREE_SLOTS: usize = 512;
/// Legacy fixed bitmap size (16384 u64 = 1,048,576 frames = 4 GB).
/// Used as fallback when dynamic allocation fails.
pub const LEGACY_BITMAP_WORDS: usize = 16384;

pub struct BuddyAllocator {
    free_lists: [u64; MAX_ORDER + 1],
    free_counts: [u16; MAX_ORDER + 1],
    free_slots: [[u64; MAX_FREE_SLOTS]; MAX_ORDER + 1],
    bitmap: *mut u64,
    bitmap_words: usize,
    free_pages: u64,
    total_pages: u64,
    /// Highest frame index the bitmap manages (index bound, not a count).
    frame_limit: usize,
    /// Ranges reserved after `init_from_regions` (kernel image, boot stack,
    /// user window, firmware tables…). Freeing one of these frames is an
    /// ownership violation, not a free (#666).
    reserved: [(u64, u64); MAX_RESERVED_RANGES],
    reserved_count: usize,
}

/// How many reserved ranges the buddy free-path audit remembers.
pub const MAX_RESERVED_RANGES: usize = 64;

unsafe impl Send for BuddyAllocator {}
unsafe impl Sync for BuddyAllocator {}

impl BuddyAllocator {
    const fn new() -> Self {
        BuddyAllocator {
            free_lists: [0; 11],
            free_counts: [0; 11],
            free_slots: [[0; MAX_FREE_SLOTS]; 11],
            bitmap: core::ptr::null_mut(),
            bitmap_words: 0,
            free_pages: 0,
            total_pages: 0,
            frame_limit: 0,
            reserved: [(0, 0); MAX_RESERVED_RANGES],
            reserved_count: 0,
        }
    }

    fn bitmap_set(&mut self, frame: usize) {
        if frame < self.bitmap_words * 64 {
            unsafe { (*self.bitmap.add(frame / 64)) |= 1u64 << (frame % 64); }
        }
    }

    fn bitmap_clear(&mut self, frame: usize) {
        if frame < self.bitmap_words * 64 {
            unsafe { (*self.bitmap.add(frame / 64)) &= !(1u64 << (frame % 64)); }
        }
    }

    fn bitmap_test(&self, frame: usize) -> bool {
        if frame < self.bitmap_words * 64 {
            unsafe { (*self.bitmap.add(frame / 64) & (1u64 << (frame % 64))) != 0 }
        } else {
            true
        }
    }

    /// True when `frame` lies in a range reserved after init.
    fn frame_is_reserved(&self, frame: usize) -> bool {
        let addr = Self::frame_to_page(frame);
        self.reserved[..self.reserved_count]
            .iter()
            .any(|&(start, end)| addr >= start && addr < end)
    }

    /// True when the block that would contain `frame` at `order` (or any
    /// larger order) is already in a free list: a double free or a free of a
    /// never-allocated frame that happens to be inside a free block.
    fn block_is_free(&self, frame: usize, order: usize) -> bool {
        for o in order..=MAX_ORDER {
            let start = frame & !((1usize << o) - 1);
            let addr = Self::frame_to_page(start);
            let count = self.free_counts[o] as usize;
            if self.free_slots[o][..count].iter().any(|&a| a == addr) {
                return true;
            }
        }
        false
    }

    fn page_to_frame(page: u64) -> usize {
        (page / PAGE_SIZE) as usize
    }

    fn frame_to_page(frame: usize) -> u64 {
        (frame as u64) * PAGE_SIZE
    }

    fn buddy_of(frame: usize, order: usize) -> usize {
        frame ^ (1usize << order)
    }

    fn push_slot(&mut self, order: usize, addr: u64) -> bool {
        let count = self.free_counts[order] as usize;
        if count < MAX_FREE_SLOTS {
            self.free_slots[order][count] = addr;
            self.free_counts[order] = (count + 1) as u16;
            true
        } else {
            false
        }
    }

    fn mark_block_used(&mut self, frame: usize, order: usize) {
        let pages = 1usize << order;
        for f in frame..frame.saturating_add(pages) {
            self.bitmap_set(f);
        }
    }

    fn pop_slot(&mut self, order: usize) -> Option<u64> {
        let count = self.free_counts[order] as usize;
        if count == 0 {
            return None;
        }
        let new_count = count - 1;
        self.free_counts[order] = new_count as u16;
        Some(self.free_slots[order][new_count])
    }

    fn scan_for_buddy(&self, order: usize, buddy_addr: u64) -> Option<usize> {
        let count = self.free_counts[order] as usize;
        (0..count).find(|&i| self.free_slots[order][i] == buddy_addr)
    }

    fn remove_slot_at(&mut self, order: usize, idx: usize) {
        let count = self.free_counts[order] as usize;
        if idx < count {
            let last = count - 1;
            self.free_slots[order][idx] = self.free_slots[order][last];
            self.free_counts[order] = last as u16;
        }
    }

    /// Initialise bitmap pointer and fill with all-1 (all used).
    /// Must be called before `init_from_regions`.
    pub fn init_bitmap(&mut self, ptr: *mut u64, words: usize) {
        self.bitmap = ptr;
        self.bitmap_words = words;
        for i in 0..words {
            unsafe { ptr.add(i).write(u64::MAX); }
        }
    }

    pub fn init_from_regions(&mut self, regions: &[(u64, u64)], phys_max: u64) {
        let max_frames = phys_max.max(1).div_ceil(PAGE_SIZE);
        let limit = (max_frames as usize).min(self.bitmap_words * 64);

        // `total_pages` counts the *managed* (usable) frames, not the frames up
        // to `phys_max` (which includes high MMIO regions). Deriving it from
        // `phys_max` made `MemoryStats.total_pages` inconsistent with
        // `free_pages`/`used_pages` (#611).
        let mut covered: u64 = 0;
        for &(start, end) in regions {
            let first = (start / PAGE_SIZE) as usize;
            let last = end.div_ceil(PAGE_SIZE) as usize;
            let hi = last.min(limit);
            if hi > first {
                for frame in first..hi {
                    self.bitmap_clear(frame);
                }
                covered += (hi - first) as u64;
            }
        }
        self.total_pages = covered;
        self.frame_limit = limit;
        self.rebuild_free_lists();
    }

    /// Recompute the order free lists and `free_pages` from the bitmap.
    ///
    /// Reservations performed *after* `init_from_regions` (e.g. the kernel
    /// heap, the crash-dump area or firmware page tables) only flip bitmap
    /// bits; without this rebuild the allocator would keep handing out those
    /// frames from the stale free lists.
    pub fn rebuild_free_lists(&mut self) {
        for order in 0..=MAX_ORDER {
            self.free_counts[order] = 0;
        }
        self.free_pages = 0;

        let limit = self.frame_limit.min(self.bitmap_words * 64);
        let mut run_start: Option<usize> = None;
        for frame in 0..=limit {
            let is_free = if frame < limit { !self.bitmap_test(frame) } else { false };
            if is_free && run_start.is_none() {
                run_start = Some(frame);
            } else if !is_free {
                if let Some(s) = run_start {
                    let count = frame - s;
                    if count > 0 {
                        self.free_pages += self.free_add_run(s, count) as u64;
                    }
                    run_start = None;
                }
            }
        }
    }

    /// Insert a free run into the per-order lists.  Returns the number of
    /// pages actually inserted; a block whose order list is full is marked
    /// used again and counted as overflow (never silently lost).
    fn free_add_run(&mut self, start_frame: usize, count: usize) -> usize {
        let mut addr = start_frame;
        let mut remaining = count;
        let mut inserted = 0usize;
        while remaining > 0 {
            let mut order = MAX_ORDER;
            while order > 0 && (addr & ((1usize << order) - 1)) != 0 {
                order -= 1;
            }
            while order > 0 && (1usize << order) > remaining {
                order -= 1;
            }
            if (1usize << order) > remaining {
                order = 0;
                while order < MAX_ORDER && (1usize << (order + 1)) <= remaining
                    && (addr & ((1usize << (order + 1)) - 1)) == 0 {
                    order += 1;
                }
            }
            let block_pages = 1usize << order;
            let phys = Self::frame_to_page(addr);
            if self.push_slot(order, phys) {
                inserted += block_pages;
            } else {
                let lost = FREE_SLOT_OVERFLOW.fetch_add(1, Ordering::Relaxed) + 1;
                self.mark_block_used(addr, order);
                if lost == 1 || lost.is_multiple_of(64) {
                    kwarn!(crate::log::LogSubsys::Memory,
                        "buddy free-list overflow order={} addr=0x{:x} lost_frames={}",
                        order, phys, block_pages);
                }
            }
            remaining -= block_pages;
            addr += block_pages;
        }
        inserted
    }

    pub fn alloc_frames(&mut self, order: usize) -> Option<u64> {
        let order = order.min(MAX_ORDER);
        for o in order..=MAX_ORDER {
            if self.free_counts[o] > 0 {
                let addr = self.pop_slot(o)?;
                let frame = Self::page_to_frame(addr);

                let allocated_pages = 1usize << o;
                let needed_pages = 1usize << order;
                // Every frame of the allocated block must be marked used: only
                // setting the first frame left the tail "free" in the bitmap,
                // so a later rebuild_free_lists() resurrected live sub-pages
                // (e.g. the tail of an order-2 AP stack) into the free lists.
                for f in frame..frame + needed_pages {
                    self.bitmap_set(f);
                }
                let mut lost_pages = 0usize;
                if allocated_pages > needed_pages {
                    let remaining_start = frame + needed_pages;
                    let remaining_count = allocated_pages - needed_pages;
                    let inserted = self.free_add_run(remaining_start, remaining_count);
                    lost_pages = remaining_count.saturating_sub(inserted);
                }

                self.free_pages -= (needed_pages + lost_pages) as u64;
                return Some(addr);
            }
        }
        None
    }

    pub fn free_frames(&mut self, addr: u64, order: usize) {
        let order = order.min(MAX_ORDER);
        let needed_pages = 1usize << order;
        let block_bytes = (needed_pages as u64) * PAGE_SIZE;
        let mut frame = Self::page_to_frame(addr);

        // INV-5 (#666): reject double/invalid frees instead of corrupting the
        // free lists. Violations are recorded through the shared FREE_BAD
        // machinery and the frame is leaked (never marked free).
        let violation = if addr % block_bytes != 0 {
            Some(slab::FreeBadKind::Misaligned)
        } else if frame.saturating_add(needed_pages) > self.frame_limit {
            Some(slab::FreeBadKind::OutOfRange)
        } else if self.block_is_free(frame, order) {
            Some(slab::FreeBadKind::AlreadyFree)
        } else if self.frame_is_reserved(frame) {
            Some(slab::FreeBadKind::NotOwned)
        } else {
            None
        };
        if let Some(kind) = violation {
            slab::record_free_bad_at(kind, "buddy", addr, frame as u64);
            return;
        }

        let mut cur_order = order;

        // The whole block was marked used on allocation; clear every sub-page.
        for f in frame..frame + needed_pages {
            self.bitmap_clear(f);
        }

        while cur_order < MAX_ORDER {
            let buddy = Self::buddy_of(frame, cur_order);
            let buddy_addr = Self::frame_to_page(buddy);

            if let Some(idx) = self.scan_for_buddy(cur_order, buddy_addr) {
                self.remove_slot_at(cur_order, idx);
                self.bitmap_clear(buddy);
                frame = cmp::min(frame, buddy);
                cur_order += 1;
            } else {
                break;
            }
        }

        let merged_addr = Self::frame_to_page(frame);
        if self.push_slot(cur_order, merged_addr) {
            self.free_pages += needed_pages as u64;
        } else {
            // Never silently drop a freed block: restore the used bits and do
            // not inflate free_pages; the overflow is counted/logged.  Any
            // absorbed buddy pages were already counted as free, so remove them
            // from free_pages because the merged block is now leaked-used.
            let lost = FREE_SLOT_OVERFLOW.fetch_add(1, Ordering::Relaxed) + 1;
            let leaked_pages = 1usize << cur_order;
            self.mark_block_used(frame, cur_order);
            self.free_pages = self.free_pages
                .saturating_sub(leaked_pages.saturating_sub(needed_pages) as u64);
            if lost == 1 || lost.is_multiple_of(64) {
                kwarn!(crate::log::LogSubsys::Memory,
                    "buddy free-list full on free: order={} addr=0x{:x} frame={}",
                    cur_order, merged_addr, frame);
            }
        }
    }

    pub fn allocate_frame(&mut self) -> Option<u64> {
        self.alloc_frames(0)
    }

    pub fn free_frame(&mut self, addr: u64) {
        self.free_frames(addr, 0);
    }

    pub fn mark_used_region(&mut self, start: u64, size: u64) {
        // Remember the reservation for the free-path audit. Ranges are
        // page-rounded and kept verbatim (no merging needed for a membership
        // test); beyond the table capacity the audit degrades gracefully.
        if size > 0 && self.reserved_count < MAX_RESERVED_RANGES {
            let lo = start & !(PAGE_SIZE - 1);
            let hi = (start + size + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
            self.reserved[self.reserved_count] = (lo, hi);
            self.reserved_count += 1;
        }
        let first = (start / PAGE_SIZE) as usize;
        let last = (start + size).div_ceil(PAGE_SIZE) as usize;
        let limit = self.frame_limit.min(self.bitmap_words * 64);
        for frame in first..last.min(limit) {
            if !self.bitmap_test(frame) {
                self.bitmap_set(frame);
                self.free_pages = self.free_pages.saturating_sub(1);
            }
        }
    }

    pub fn free_pages(&self) -> u64 {
        self.free_pages
    }

    /// Whether `addr` is currently marked free in the bitmap (diagnostics/tests).
    pub fn is_free_frame(&self, addr: u64) -> bool {
        let frame = Self::page_to_frame(addr);
        !self.bitmap_test(frame)
    }

    pub fn total_pages(&self) -> u64 {
        self.total_pages
    }
}

lazy_static! {
    pub static ref ALLOCATOR: Mutex<BuddyAllocator> = Mutex::new(BuddyAllocator::new());
}

pub fn init_bitmap(ptr: *mut u64, words: usize) {
    ALLOCATOR.lock().init_bitmap(ptr, words);
}

pub fn init_from_regions(regions: &[(u64, u64)], phys_max: u64) {
    ALLOCATOR.lock().init_from_regions(regions, phys_max);
}

pub fn allocate_frame() -> Option<u64> {
    ALLOCATOR.lock().allocate_frame()
}

pub fn free_frame(addr: u64) {
    ALLOCATOR.lock().free_frame(addr);
}

pub fn alloc_frames(order: usize) -> Option<u64> {
    ALLOCATOR.lock().alloc_frames(order)
}

pub fn free_frames(addr: u64, order: usize) {
    ALLOCATOR.lock().free_frames(addr, order);
}

pub fn mark_used_region(start: u64, size: u64) {
    ALLOCATOR.lock().mark_used_region(start, size);
}

/// Rebuild the free lists after out-of-band reservations. See
/// `BuddyAllocator::rebuild_free_lists`.
pub fn rebuild_free_lists() {
    ALLOCATOR.lock().rebuild_free_lists();
}

pub fn free_pages() -> u64 {
    ALLOCATOR.lock().free_pages()
}

/// Whether `addr` is currently marked free in the bitmap (diagnostics/tests).
pub fn is_free_frame(addr: u64) -> bool {
    ALLOCATOR.lock().is_free_frame(addr)
}



pub fn total_frames() -> u64 {
    ALLOCATOR.lock().total_pages()
}

pub fn register_buddy_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("buddy_alloc_frames_marks_all_pages_used", {
        // Regression: allocating an order>0 block must set the bitmap for every
        // sub-page; otherwise rebuild_free_lists resurrects live pages.
        let p = crate::memory::alloc_frames(2).expect("order-2 alloc");
        for i in 0..4u64 {
            test_eq!(is_free_frame(p + i * 4096), false);
        }
        crate::memory::free_frames(p, 2);
        for i in 0..4u64 {
            test_eq!(is_free_frame(p + i * 4096), true);
        }
    });

    test_case!("buddy_free_slot_overflow_is_accounted", {
        // Local allocator with a 1026-page region: allocate every frame, then
        // free the 513 even frames (buddies stay allocated => no coalescing).
        // The order-0 list holds 512; the 513th free must report overflow and
        // keep free_pages exact instead of silently dropping the block.
        let mut bm = [0u64; 64];
        // Box: BuddyAllocator is ~45 KB (free_slots) and must not live on the
        // 16 KB kernel stack.
        let mut alloc = alloc::boxed::Box::new(BuddyAllocator::new());
        alloc.init_bitmap(bm.as_mut_ptr(), bm.len());
        let pages = 1026usize;
        let bytes = (pages * PAGE_SIZE as usize) as u64;
        alloc.init_from_regions(&[(0, bytes)], bytes);
        test_eq!(alloc.free_pages(), pages as u64);

        let mut frames = alloc::vec::Vec::new();
        for _ in 0..pages {
            frames.push(alloc.allocate_frame().expect("frame"));
        }
        test_eq!(alloc.free_pages(), 0);

        let overflow_before = free_slot_overflow_count();
        for i in (0..=1024).step_by(2) {
            alloc.free_frame(frames[i]);
        }
        test_eq!(alloc.free_pages(), 512);
        test_eq!(free_slot_overflow_count(), overflow_before + 1);
        // The block that could not be inserted is marked used, not "free".
        test_eq!(alloc.is_free_frame(frames[1024]), false);
        test_eq!(alloc.is_free_frame(frames[0]), true);
        // The 512 inserted blocks are still allocatable.
        let p = alloc.allocate_frame().expect("inserted free frame");
        test_true!(p % PAGE_SIZE == 0);
    });
}
