#![allow(unused_imports)]
//! Scheduler tests — extracted from mod.rs (mechanical split)
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use crate::scheduler::types::{Kthread, Eprocess, ThreadState, MmapRegion, KernelName, NAME_MAX, PRIORITY_HIGH, PRIORITY_NORMAL, PRIORITY_IDLE, PRIORITY_ABOVE_NORMAL, TIME_SLICES, IDLE_TID, BOOT_TID, MAX_STARVATION_TICKS, AGING_INTERVAL_TICKS, IDLE_TIME_SLICE, KERNEL_STACK_SIZE};
use crate::scheduler::Scheduler;
use crate::log::LogSubsys;


use super::{add_test_thread, prepare_test_schedule, set_test_current};
pub fn register() {
    use crate::test_case;
    use crate::test_eq;
    use crate::test_ne;
    use crate::test_true;
    test_case!("mmap_region_create", {
        let r = MmapRegion {
            base: 0x20000000, len: 0x1000, prot: 3, flags: 1,
            drive: 0, inode: 0, file_size: 0,
        };
        test_eq!(r.base, 0x20000000);
        test_eq!(r.len, 0x1000);
        test_eq!(r.prot, 3);
        test_eq!(r.flags, 1);
    });
    test_case!("mmap_region_anonymous", {
        let r = MmapRegion {
            base: 0x20001000, len: 0x4000, prot: 1, flags: 1,
            drive: 0, inode: 0, file_size: 0,
        };
        test_true!((r.flags & 1) != 0);
        test_eq!(r.prot & 2, 0);
        test_eq!(r.prot & 1, 1);
    });
    test_case!("mmap_region_file_backed", {
        let r = MmapRegion {
            base: 0x20010000, len: 0x2000, prot: 3, flags: 0,
            drive: 2, inode: 42, file_size: 8192,
        };
        test_eq!(r.flags & 1, 0);
        test_eq!(r.drive, 2);
        test_eq!(r.inode, 42);
        test_eq!(r.file_size, 8192);
    });
    test_case!("mmap_region_contains", {
        let r = MmapRegion {
            base: 0x20000000, len: 0x10000, prot: 3, flags: 1,
            drive: 0, inode: 0, file_size: 0,
        };
        test_true!(0x20000000 >= r.base && 0x20000000 < r.base + r.len);
        test_true!(0x2000FFF0 >= r.base && 0x2000FFF0 < r.base + r.len);
        test_true!(!(0x20010000 >= r.base && 0x20010000 < r.base + r.len));
    });
    test_case!("mmap_is_mmap_virtual_addr", {
        test_true!(crate::arch::x64::paging::is_mmap_virtual_addr(0x20000000));
        test_true!(crate::arch::x64::paging::is_mmap_virtual_addr(0x21FFFFFF));
        test_true!(!crate::arch::x64::paging::is_mmap_virtual_addr(0x1FFFFFFF));
        test_true!(!crate::arch::x64::paging::is_mmap_virtual_addr(0x22000000));
    });
    test_case!("mmap_process_add_remove", {
        let mut ep = Eprocess::new_ring3(99, 0, 2, "\\", 0x10000000, 0);
        test_eq!(ep.mmap_regions.len(), 0);
        let r1 = MmapRegion {
            base: 0x20000000, len: 0x1000, prot: 3, flags: 1,
            drive: 0, inode: 0, file_size: 0,
        };
        ep.mmap_regions.push(r1);
        test_eq!(ep.mmap_regions.len(), 1);
        test_eq!(ep.mmap_regions[0].base, 0x20000000);
        let r2 = MmapRegion {
            base: 0x20001000, len: 0x2000, prot: 1, flags: 1,
            drive: 0, inode: 0, file_size: 0,
        };
        ep.mmap_regions.push(r2);
        test_eq!(ep.mmap_regions.len(), 2);
        let idx = ep.mmap_regions.iter().position(|r| r.base == 0x20000000);
        test_true!(idx.is_some());
        ep.mmap_regions.remove(idx.unwrap());
        test_eq!(ep.mmap_regions.len(), 1);
        test_eq!(ep.mmap_regions[0].base, 0x20001000);
    });

    test_case!("mmap_page_flags_follow_prot", {
        // #819: PROT_READ must map read-only; all mmap data is NX.
        use x86_64::structures::paging::PageTableFlags;
        let virt = 0x21FF_E000u64;

        let _ = crate::arch::x64::paging::mmap_alloc_page(virt, false).unwrap();
        let e = crate::hal::walk_ptes_4k(virt).unwrap();
        test_true!(e.flags().contains(PageTableFlags::USER_ACCESSIBLE));
        test_true!(!e.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(e.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        crate::arch::x64::paging::mmap_free_page(virt);

        let _ = crate::arch::x64::paging::mmap_alloc_page(virt, true).unwrap();
        let e = crate::hal::walk_ptes_4k(virt).unwrap();
        test_true!(e.flags().contains(PageTableFlags::WRITABLE));
        if crate::arch::x64::features::nx_enabled() {
            test_true!(e.flags().contains(PageTableFlags::NO_EXECUTE));
        }
        // #763: a writable mapping must be usable, not just present.
        let val = crate::hal::safe::with_user_access(|| unsafe {
            (virt as *mut u8).write_volatile(0x5A);
            (virt as *const u8).read_volatile()
        });
        test_eq!(val, 0x5A);
        crate::arch::x64::paging::mmap_free_page(virt);
    });

    // #763: the scheduler assigns the base; base 0 is never a valid mapping.
    fn region(len: u64) -> MmapRegion {
        MmapRegion {
            base: 0,
            len,
            prot: 3,
            flags: 1,
            drive: 0,
            inode: 0,
            file_size: 0,
        }
    }

    test_case!("mmap_add_assigns_base_inside_window", {
        use crate::arch::x64::paging::MMAP_BASE;
        let mut ep = Eprocess::new_ring3(99, 0, 2, "\\", 0x10000000, 0);
        let base = ep.mmap_add(region(0x3000)).unwrap();
        test_eq!(base, MMAP_BASE);
        test_ne!(base, 0);
        test_eq!(ep.mmap_regions.len(), 1);
        test_eq!(ep.mmap_regions[0].base, base);
        test_eq!(ep.mmap_regions[0].len, 0x3000);
        test_eq!(ep.mmap_next, base + 0x3000);

        let second = ep.mmap_add(region(0x1000)).unwrap();
        test_eq!(second, base + 0x3000);
        test_eq!(ep.mmap_regions.len(), 2);
    });

    test_case!("mmap_add_rounds_unaligned_len", {
        let mut ep = Eprocess::new_ring3(99, 0, 2, "\\", 0x10000000, 0);
        let base = ep.mmap_add(region(0x1001)).unwrap();
        test_eq!(ep.mmap_regions[0].len, 0x2000);
        test_eq!(ep.mmap_next, base + 0x2000);
        // Zero length is rejected, not rounded to a page.
        test_true!(ep.mmap_add(region(0)).is_none());
    });

    test_case!("mmap_add_rejects_overlap", {
        let mut ep = Eprocess::new_ring3(99, 0, 2, "\\", 0x10000000, 0);
        let base = ep.mmap_add(region(0x1000)).unwrap();
        let mut dup = region(0x1000);
        dup.base = base;
        test_true!(ep.mmap_add(dup).is_none());
        test_eq!(ep.mmap_regions.len(), 1);
    });

    test_case!("mmap_remove_is_idempotent", {
        use crate::arch::x64::paging::MMAP_BASE;
        let mut ep = Eprocess::new_ring3(99, 0, 2, "\\", 0x10000000, 0);
        let base = ep.mmap_add(region(0x2000)).unwrap();
        test_true!(ep.mmap_remove(base).is_some());
        test_eq!(ep.mmap_regions.len(), 0);
        // Second removal of the same base is rejected.
        test_true!(ep.mmap_remove(base).is_none());
        // The window tail rolled back, so the same size is allocatable again.
        test_eq!(ep.mmap_next, MMAP_BASE);
        test_eq!(ep.mmap_add(region(0x2000)).unwrap(), base);
        // munmap(0) is always invalid.
        test_true!(ep.mmap_remove(0).is_none());
    });

    test_case!("mmap_window_exhaustion", {
        use crate::arch::x64::paging::{MMAP_BASE, MMAP_USER_SIZE, SECTION_VIEW_BASE};
        let mut ep = Eprocess::new_ring3(99, 0, 2, "\\", 0x10000000, 0);
        test_eq!(ep.mmap_add(region(MMAP_USER_SIZE)).unwrap(), MMAP_BASE);
        test_true!(ep.mmap_add(region(0x1000)).is_none());
        // One page over the user half (into the section-view half) is rejected.
        let mut ep2 = Eprocess::new_ring3(100, 0, 2, "\\", 0x10000000, 0);
        test_true!(ep2.mmap_add(region(MMAP_USER_SIZE + 0x1000)).is_none());
        test_eq!(ep2.mmap_regions.len(), 0);
        let mut upper = region(0x1000);
        upper.base = SECTION_VIEW_BASE;
        test_true!(ep2.mmap_add(upper).is_none());
    });

    test_case!("mmap_user_ptr_rejects_null", {
        // #763: is_user_ptr_valid must not accept a base-0 region.
        test_true!(!crate::syscall::util::is_user_ptr_valid(0, 8));
        test_true!(!crate::syscall::util::is_user_ptr_valid(0, 0x1000));
    });
}
