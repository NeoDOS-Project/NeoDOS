//! Memory + poll/mmap syscall handlers and handler validation tests.
//! Extracted from `handlers.rs` to keep that file under the 800-line limit.

use crate::scheduler;
use super::{err_to_u64, SyscallError};
use super::handlers::handler_poll;


pub(super) fn handler_brk(regs: super::Registers) -> u64 {
    let new_break = regs.rbx;
    let (heap_base, current_break) = crate::scheduler::current_process_heap_range();

    if heap_base == 0 {
        return err_to_u64(SyscallError::NoMem);
    }

    if new_break == 0 {
        return current_break;
    }

    let heap_limit = heap_base + crate::arch::x64::paging::PROCESS_HEAP_SIZE;

    if new_break < heap_base || new_break > heap_limit {
        return err_to_u64(SyscallError::Inval);
    }

    if new_break > current_break {
        let start_page = (current_break + 0xFFF) & !0xFFF;
        // Round *up*: the buffer is zeroed up to `new_break`, so the page that
        // contains it must be mapped too. Rounding down mapped `[start, end)`
        // but zeroed `[current, new_break)`, which wrote one page past the
        // mapping whenever the new break was not page-aligned — the kernel
        // then took a Ring 0 #PF on the last partial page (#745).
        let end_page = (new_break + 0xFFF) & !0xFFF;
        if end_page > start_page {
            let mut page = start_page;
            while page < end_page {
                match crate::arch::x64::paging::heap_alloc_page(page) {
                    Some(_) => {
                        // Heap pages are USER_ACCESSIBLE: zero under SMAP (#639).
                        crate::hal::safe::with_user_access(|| unsafe {
                            core::ptr::write_volatile(page as *mut u8, 0);
                        });
                    }
                    None => {
                        // Serialize page frees with user copies (NEODOS-04 / #634).
                        let _mem = crate::syscall::util::USER_MEMORY_LOCK.lock();
                        crate::arch::x64::paging::heap_free_range(start_page, page);
                        drop(_mem);
                        crate::scheduler::set_current_heap_break(current_break);
                        return err_to_u64(SyscallError::NoMem);
                    }
                }
                page += crate::arch::x64::paging::PAGE_4K;
            }
        }
        crate::hal::safe::with_user_access(|| unsafe {
            core::ptr::write_bytes(current_break as *mut u8, 0,
                (new_break - current_break) as usize);
        });
    } else if new_break < current_break {
        // Freeing user pages while a concurrent copy holds a validated pointer
        // would be a TOCTOU → Ring-0 #PF. Serialize with USER_MEMORY_LOCK; the
        // lock is dropped before set_current_heap_break (order SCHEDULER ->
        // USER_MEMORY_LOCK, never the reverse).
        let _mem = crate::syscall::util::USER_MEMORY_LOCK.lock();
        let shrink_start = new_break;
        let shrink_end = current_break;
        let start_page = (shrink_start + crate::arch::x64::paging::PAGE_4K - 1)
            & !(crate::arch::x64::paging::PAGE_4K - 1);
        let end_page = shrink_end & !(crate::arch::x64::paging::PAGE_4K - 1);
        let mut page = start_page;
        while page < end_page {
            crate::arch::x64::paging::heap_free_page(page);
            page += crate::arch::x64::paging::PAGE_4K;
        }
        drop(_mem);
    }

    crate::scheduler::set_current_heap_break(new_break);
    new_break
}

pub(super) fn handler_mmap(regs: super::Registers) -> u64 {
    let _addr_hint = regs.rbx;
    let length = regs.rcx;
    let prot = regs.rdx as u16;
    let flags = regs.r8 as u16;
    let fd = regs.r9 as u8;

    if length == 0 || length > 0x100000 {
        return err_to_u64(SyscallError::Inval);
    }
    if prot & !3 != 0 {
        return err_to_u64(SyscallError::Inval);
    }

    let is_anon = (flags & 1) != 0;

    if is_anon {
        let alloc_size = (length + 0xFFF) & !0xFFF;
        let region = crate::scheduler::MmapRegion {
            base: 0,
            len: alloc_size,
            prot,
            flags: 1,
            drive: 0,
            inode: 0,
            file_size: 0,
        };
        match crate::scheduler::add_current_mmap_region(region) {
            Some(base) => base,
            None => err_to_u64(SyscallError::NoMem),
        }
    } else {
        let (drive_idx, inode_num) = crate::hal::without_interrupts(|| {
            let s = scheduler::current_scheduler();
            let mut lock = s.lock();
            if let Some(ep) = lock.current_eprocess_mut() {
                let entry = ep.handle_table[fd as usize];
                if entry.obj_type() == Some(crate::object::ObType::Filesystem) {
                    if let Some((drive, inode)) = entry.live_fs_target() {
                        return (drive, inode);
                    }
                }
            }
            (usize::MAX, 0)
        });

        if drive_idx == usize::MAX {
            return err_to_u64(SyscallError::BadF);
        }

        let file_info = crate::globals::stat(drive_idx, inode_num);
        let (file_size, file_mode) = match file_info {
            Ok(node) => (node.size, node.mode),
            Err(_) => return err_to_u64(SyscallError::NoEnt),
        };
        if (file_mode & crate::fs::vfs::MODE_FILE) == 0 {
            return err_to_u64(SyscallError::IsDir);
        }

        let alloc_size = (length + 0xFFF) & !0xFFF;
        let region = crate::scheduler::MmapRegion {
            base: 0,
            len: alloc_size,
            prot,
            flags: 0,
            drive: drive_idx as u8,
            inode: inode_num,
            file_size,
        };
        match crate::scheduler::add_current_mmap_region(region) {
            Some(base) => base,
            None => err_to_u64(SyscallError::NoMem),
        }
    }
}

pub(super) fn handler_munmap(regs: super::Registers) -> u64 {
    let addr = regs.rbx;
    let length = regs.rcx;

    // #763: base 0 is not a valid mapping and must never free anything.
    if length == 0 || addr == 0 || addr & 0xFFF != 0 {
        return err_to_u64(SyscallError::Inval);
    }

    let region = crate::scheduler::remove_current_mmap_region(addr);
    match region {
        Some(r) => {
            // Free under USER_MEMORY_LOCK so it is serialized with user copies
            // (NEODOS-04 / #634).
            let _mem = crate::syscall::util::USER_MEMORY_LOCK.lock();
            crate::scheduler::free_current_mmap_pages(r.base, r.len);
            drop(_mem);
            0
        }
        None => err_to_u64(SyscallError::Inval),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// #763 — mmap argument validation
// ═══════════════════════════════════════════════════════════════════════

pub fn register_mmap_tests() {
    use crate::syscall::{err_to_u64, Registers, SyscallError};
    use crate::{test_case, test_eq};

    test_case!("sys_mmap_rejects_invalid_args", {
        // RBX=hint, RCX=len, RDX=prot, R8=flags, R9=fd.
        let invalid = [
            Registers::new(0, 0, 0, 1, 1, 0),          // len 0
            Registers::new(0, 0, 0x100001, 1, 1, 0),   // > 1 MB
            Registers::new(0, 0, 0x1000, 4, 1, 0),     // prot bits outside RW
        ];
        for regs in invalid {
            test_eq!(handler_mmap(regs), err_to_u64(SyscallError::Inval));
        }
    });

    test_case!("sys_munmap_rejects_zero_and_unaligned", {
        // RBX=addr, RCX=len.
        test_eq!(
            handler_munmap(Registers::new(0, 0, 0x1000, 0, 0, 0)),
            err_to_u64(SyscallError::Inval)
        );
        test_eq!(
            handler_munmap(Registers::new(0, 0x2000_1001, 0x1000, 0, 0, 0)),
            err_to_u64(SyscallError::Inval)
        );
        test_eq!(
            handler_munmap(Registers::new(0, 0x2000_1000, 0, 0, 0, 0)),
            err_to_u64(SyscallError::Inval)
        );
        // Not a registered region: EINVAL, never a silent free.
        test_eq!(
            handler_munmap(Registers::new(0, 0x2000_1000, 0x1000, 0, 0, 0)),
            err_to_u64(SyscallError::Inval)
        );
    });

    test_case!("sys_poll_rejects_invalid_args_before_blocking", {
        // RBX=pfds_ptr, RCX=nfds, RDX=timeout_ms. Everything here must fail
        // before the handler can arm a sleep deadline.
        let invalid = [
            Registers::new(0, 0, 1, 0, 0, 0),        // null buffer
            Registers::new(0, 1, 0, 1, 0, 0),        // nfds == 0
            Registers::new(0, 1, 257, 1, 0, 0),      // nfds > 256
        ];
        for regs in invalid {
            test_eq!(handler_poll(regs), err_to_u64(SyscallError::Inval));
        }
    });

    test_case!("vfs_errors_map_to_syscall_status", {
        use crate::fs::vfs::VfsError;
        use crate::syscall::{vfs_err_to_syscall, SyscallError};
        test_eq!(vfs_err_to_syscall(VfsError::AlreadyExists), SyscallError::Exist);
        test_eq!(vfs_err_to_syscall(VfsError::NotFound), SyscallError::NoEnt);
        test_eq!(vfs_err_to_syscall(VfsError::NoSpace), SyscallError::NoMem);
        test_eq!(vfs_err_to_syscall(VfsError::PermissionDenied), SyscallError::Acces);
        test_eq!(vfs_err_to_syscall(VfsError::NameTooLong), SyscallError::NameTooLong);
        test_eq!(vfs_err_to_syscall(VfsError::IOError), SyscallError::Io);
    });
}
