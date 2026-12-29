//! Non-Ob syscall handlers — process, I/O, filesystem, memory, thread lifecycle.
//! All functions are `pub(super)` for SSDT registration in `mod.rs`.

use crate::log::LogSubsys;
use crate::scheduler;
use crate::net::types::Ipv4Addr;
use super::{err_to_u64, SyscallError, is_user_ptr_valid, copy_user_string,
           copy_from_user, copy_to_user,
           current_handle_entry, set_current_handle, set_need_resched};

// ── Poll struct ──

const POLLIN: i16 = 1;
const POLLOUT: i16 = 2;
const POLLERR: i16 = 4;
const POLLHUP: i16 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

pub(super) fn handler_exit(regs: super::Registers) -> u64 {
    let code = regs.rbx;
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut scheduler = s.lock();
        let tid = scheduler.current_tid_for_this_cpu();
        let pid = scheduler.current_pid();
        if pid == 2 {
            crate::serial_println!("[EXIT] NeoInit (pid={} tid={}) exit code={}", pid, tid, code);
        }
        // Centralized termination (also used by exception path) — handles thread_count, resources, waiters, defer reap
        if tid > 0 {
            scheduler.terminate_current(code as i64);
            // terminate_current already queued the zombie (defer_reap_with_scheduler) and woke waiters; ensure resched
            crate::syscall::set_need_resched();
        }
        kdebug!(LogSubsys::Syscall, "done (after if tid > 0 block)");
    });
    kdebug!(LogSubsys::Syscall, "returned from without_interrupts");
    code
}

// ═══════════════════════════════════════════════════════════════════════
// I/O handlers
// ═══════════════════════════════════════════════════════════════════════

/// Largest buffer a single legacy `sys_read`/`sys_write` copies through its
/// 4 KiB kernel bounce buffer. Larger user buffers are written partially; the
/// userland shims in `libneodos` loop (#774).
pub(super) const MAX_IO_BYTES: usize = 4096;

pub(super) fn clamp_io_len(len: usize) -> usize {
    len.min(MAX_IO_BYTES)
}

pub(super) fn handler_write(regs: super::Registers) -> u64 {
    let fd = regs.rbx as u8;
    let len = clamp_io_len(regs.rdx as usize);
    // Fault-safe copy: validation + read happen atomically under
    // SCHEDULER -> USER_MEMORY_LOCK (NEODOS-04 / #634).
    let mut kbuf = [0u8; 4096];
    let n = match copy_from_user(&mut kbuf[..len], regs.rcx) {
        Ok(n) => n,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };
    let slice = &kbuf[..n];

    let entry = current_handle_entry(fd);
    if entry.obj_type() == Some(crate::object::ObType::Filesystem)
        && entry.access & crate::security::acl::ACCESS_WRITE == 0
    {
        return err_to_u64(SyscallError::Perm);
    }

    // NEODOS-06 (#636): if the Ob object implements `write`, it handles it;
    // otherwise fall through to the legacy per-type path below.
    if entry.has_ob_object() {
        if let Some(w) = crate::object::ob_dispatch_write(entry.object_id, entry.offset, slice) {
            return w as u64;
        }
    }

    if entry.is_stdout() || entry.is_stderr() {
        if let Ok(s) = core::str::from_utf8(slice) {
            crate::console::print_str(s);
        }
        len as u64
    } else if entry.is_pipe_write() {
        let pipe_id = entry.native_id().unwrap_or(0) as u16;
        match crate::object::pipe::PIPE_MANAGER.write(pipe_id, slice) {
            Ok(n) => n as u64,
            // Full pipe: park until a reader frees space (or closes) and report
            // EAGAIN; userland retries. A closed reader is a real EPIPE.
            Err(crate::object::pipe::PipeWriteError::Full) => {
                crate::object::pipe::block_current_for_pipe_write(pipe_id);
                err_to_u64(SyscallError::Again)
            }
            Err(crate::object::pipe::PipeWriteError::Closed) => {
                err_to_u64(SyscallError::Pipe)
            }
        }
    } else if entry.obj_type() == Some(crate::object::ObType::Filesystem) {
        let Some((drive_idx, inode_num)) = entry.live_fs_target() else {
            return err_to_u64(SyscallError::BadF);
        };
        let handle_offset = entry.offset;
        let result = crate::globals::write(drive_idx, inode_num, handle_offset, slice);
        match result {
            Ok(bytes_written) => {
                crate::hal::without_interrupts(|| {
                    let s = crate::scheduler::current_scheduler();
                    let mut lock = s.lock();
                    if let Some(ep) = lock.current_eprocess_mut() {
                        ep.handle_table[fd as usize].offset += bytes_written as u64;
                    }
                });
                bytes_written as u64
            }
            Err(_) => err_to_u64(SyscallError::Io),
        }
    } else {
        err_to_u64(SyscallError::BadF)
    }
}

pub(super) fn handler_yield(_regs: super::Registers) -> u64 {
    crate::hal::without_interrupts(|| {
        let s = crate::scheduler::current_scheduler();
        let mut lock = s.lock();
        let tid = lock.current_tid_for_this_cpu();
        if tid > 0 {
            if let Some(k) = lock.current_kthread_mut() {
                // Phase 13-A: record intent only. Marking the still-running
                // thread Ready/enqueued here exposed a stale `rsp` to other
                // CPUs. `syscall_try_resched` saves `rsp` and publishes it.
                k.yield_requested = true;
            }
        }
    });
    crate::net::network_poll_all();
    set_need_resched();
    0
}

pub(super) fn handler_read(regs: super::Registers) -> u64 {
    let fd = regs.rbx as u8;
    let buf_ptr = regs.rcx;
    let count = clamp_io_len(regs.rdx as usize);

    let entry = current_handle_entry(fd);
    if entry.obj_type() == Some(crate::object::ObType::Filesystem)
        && entry.access & crate::security::acl::ACCESS_READ == 0
    {
        return err_to_u64(SyscallError::Perm);
    }

    // NEODOS-06 (#636): if the Ob object implements `read`, it handles it;
    // otherwise fall through to the legacy per-type path below.
    if entry.has_ob_object() && count <= 4096 {
        let mut kbuf = [0u8; 4096];
        if let Some(n) = crate::object::ob_dispatch_read(entry.object_id, entry.offset, &mut kbuf[..count]) {
            return match copy_to_user(buf_ptr, &kbuf[..n]) {
                Ok(()) => n as u64,
                Err(_) => err_to_u64(SyscallError::Fault),
            };
        }
    }

    if entry.is_stdin() {
        if count == 0 {
            return 0;
        }
        if !crate::syscall::util::is_user_ptr_writable(buf_ptr, count as u64) {
            return err_to_u64(SyscallError::Fault);
        }
        let vt = crate::scheduler::current_vt_num();
        kdebug!(LogSubsys::Syscall,
            "[READB] enter pid={} tid={} vt={} buf=0x{:x} count={}",
            crate::scheduler::current_pid(), crate::scheduler::current_tid(),
            vt, regs.rcx, count);
        // Accumulate into a kernel buffer; the user write happens once, atomically,
        // via copy_to_user (NEODOS-04 / #634).
        let mut kbuf = [0u8; 4096];
        let mut bytes_read = 0usize;
        while bytes_read < count {
            // FIX: Single atomic pop inside without_interrupts to avoid race
            // Previous outer pop (without lock) could race with IRQ push between
            // the outer check and the inner blocking path, causing lost wakeup.
            // Now all pops are done with interrupts disabled.
            let pop_res: Option<Option<u8>> = crate::hal::without_interrupts(|| {
                if let Some(b) = crate::input::pop_byte_from_vt(vt as usize) {
                    return Some(Some(b));
                }
                if bytes_read > 0 {
                    return Some(None); // partial read, return what we have
                }
                // Need to block
                let s = crate::scheduler::current_scheduler();
                let mut lock = s.lock();
                if let Some(k) = lock.current_kthread_mut() {
                    if k.state != crate::scheduler::ThreadState::Terminated {
                        let before = k.state.to_u8();
                        k.state = crate::scheduler::ThreadState::Blocked { waiting_for: 0xFFFFFFFF };
                        k.waiting_for = Some(0xFFFFFFFF);
                        crate::scheduler::diag::ev(
                            crate::scheduler::diag::EV_BLOCK, k.cpu, k.tid, k.rsp, before as u64);
                        crate::trace_sched_state!(k.tid, before, k.state.to_u8(), 3u8);
                    }
                }
                crate::syscall::set_need_resched();
                None // signal block
            });

            match pop_res {
                Some(Some(byte)) => {
                    kbuf[bytes_read] = byte;
                    bytes_read += 1;
                    if byte == b'\r' || byte == b'\n' {
                        break;
                    }
                    // Continue to try to read more if count>1, but for count==1 we break
                    if bytes_read >= count {
                        break;
                    }
                }
                Some(None) => {
                    // Queue empty but we already have some bytes -> return partial
                    break;
                }
                None => {
                    kdebug!(LogSubsys::Syscall,
                        "[READB] blocking pid={} tid={} vt={} (Blocked state set)",
                        crate::scheduler::current_pid(), crate::scheduler::current_tid(), vt);
                    return err_to_u64(SyscallError::Again);
                }
            }
        }
        kdebug!(LogSubsys::Syscall,
            "[READB] exit pid={} tid={} bytes_read={}",
            crate::scheduler::current_pid(), crate::scheduler::current_tid(), bytes_read);
        match copy_to_user(buf_ptr, &kbuf[..bytes_read]) {
            Ok(()) => bytes_read as u64,
            Err(_) => err_to_u64(SyscallError::Fault),
        }
    } else if entry.is_pipe_read() {
        if count == 0 {
            return 0;
        }
        // Validate the destination before consuming pipe data so a faulting
        // buffer cannot silently discard bytes.
        if !crate::syscall::util::is_user_ptr_writable(buf_ptr, count as u64) {
            return err_to_u64(SyscallError::Fault);
        }
        let pipe_id = entry.native_id().unwrap_or(0) as u16;
        let mut temp_buf = alloc::vec![0u8; count];
        match crate::object::pipe::PIPE_MANAGER.read(pipe_id, &mut temp_buf) {
            Ok(0) => {
                0
            }
            Ok(n) => match copy_to_user(buf_ptr, &temp_buf[..n]) {
                Ok(()) => n as u64,
                Err(_) => err_to_u64(SyscallError::Fault),
            },
            Err(()) => {
                crate::object::pipe::block_current_for_pipe(pipe_id);
                err_to_u64(SyscallError::Again)
            }
        }
    } else {
        err_to_u64(SyscallError::BadF)
    }
}

pub(super) fn handler_dup2(regs: super::Registers) -> u64 {
    let old_fd = regs.rbx as u8;
    let new_fd = regs.rcx as u8;

    if old_fd == new_fd {
        return if current_handle_entry(old_fd).is_open() {
            new_fd as u64
        } else {
            err_to_u64(SyscallError::BadF)
        };
    }

    let src_entry = current_handle_entry(old_fd);
    if !src_entry.is_open() {
        return err_to_u64(SyscallError::BadF);
    }

    // Each fd owns its own reference; close the destination's references and
    // give the duplicate a fresh one (#815).
    let Some(dup) = src_entry.duplicate() else {
        return err_to_u64(SyscallError::NoMem);
    };
    let mut dst_entry = current_handle_entry(new_fd);
    if dst_entry.is_open() {
        dst_entry.close();
    }

    set_current_handle(new_fd, dup);
    new_fd as u64
}

pub(super) fn handler_close(regs: super::Registers) -> u64 {
    let fd = regs.rbx as u8;
    let mut entry = super::take_current_handle(fd);
    if entry.is_open() {
        entry.close();
    }
    0
}

// ═══════════════════════════════════════════════════════════════════════
// Memory handlers
// ═══════════════════════════════════════════════════════════════════════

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

pub(super) fn handler_loadlib(regs: super::Registers) -> u64 {
    let path_str = match copy_user_string(regs.rbx) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    if path_str.is_empty() {
        return err_to_u64(SyscallError::NoEnt);
    }

    match crate::nxl::nxl_load(&path_str) {
        Some(base) => {
            kinfo!(LogSubsys::Syscall, "sys_loadlib '{}' => 0x{:x}", path_str, base);
            base
        }
        None => {
            kerror!(LogSubsys::Syscall, "sys_loadlib FAILED '{}'", path_str);
            err_to_u64(SyscallError::NoEnt)
        }
    }
}

pub(super) fn handler_wait_alertable(_regs: super::Registers) -> u64 {
    if crate::apc::has_pending_user_apcs() {
        crate::apc::dispatch_one_user_apc();
        return crate::apc::APC_ALERTED;
    }
    crate::apc::block_current_alertable();
    if crate::apc::has_pending_user_apcs() {
        crate::apc::dispatch_one_user_apc();
        return crate::apc::APC_ALERTED;
    }
    0
}

/// RAX 3: sleep/yield. `RBX` = duration in milliseconds (0 = cooperative
/// alertable yield, the legacy behaviour).
///
/// A non-zero duration blocks on `WaitReason::Sleep` with a finite deadline; the
/// timer tick (`kwait::deadline_tick_try`) is the only waker, so there is no
/// busy-wait. On expiry the call returns 0 (poll-style timeout, not an error).
pub(super) fn handler_sleep_ex(regs: super::Registers) -> u64 {
    if crate::apc::has_pending_user_apcs() {
        crate::apc::dispatch_one_user_apc();
        return crate::apc::APC_ALERTED;
    }
    let ms = regs.rbx;
    if ms == 0 {
        crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let tid = lock.current_tid_for_this_cpu();
            if tid > 0 {
                if let Some(k) = lock.current_kthread_mut() {
                    // Phase 13-A: record yield intent; `syscall_try_resched`
                    // saves `rsp` and publishes the thread.
                    k.yield_requested = true;
                }
            }
        });
        set_need_resched();
        if crate::apc::has_pending_user_apcs() {
            crate::apc::dispatch_one_user_apc();
            return crate::apc::APC_ALERTED;
        }
        return 0;
    }

    let deadline = crate::net::tcp::tcp_deadline_from_ms(ms);
    let reason = crate::kwait::WaitReason::Sleep {
        id: crate::scheduler::current_tid(),
    };
    match crate::kwait::kwait_block_with_deadline(reason, deadline) {
        crate::kwait::KwaitBlockOutcome::DeadlineTableFull => {
            err_to_u64(SyscallError::NoMem)
        }
        _ => 0,
    }
}

pub(super) fn handler_set_exception_handler(regs: super::Registers) -> u64 {
    let handler_fn_addr = regs.rbx;

    if handler_fn_addr == 0 {
        let teb_base = crate::scheduler::current_teb_base();
        if teb_base == 0 {
            return (-1i64) as u64;
        }
        let teb = teb_base as *mut crate::exception::Teb;
        // The TEB is a user page; clear it under the SMAP allow-window (#639).
        crate::hal::safe::with_user_access(|| unsafe {
            (*teb).exception_list = None;
        });
        return 0;
    }

    // #984: a user exception handler cannot be invoked safely from Ring 0.
    // Fail closed until handlers are entered at CPL3 via a proper Ring-3
    // transition; clearing (handler_fn_addr == 0) remains supported.
    err_to_u64(SyscallError::Inval)
}

pub(super) fn handler_cursor_blink(regs: super::Registers) -> u64 {
    match regs.rbx {
        0 => { crate::console::set_cursor_blink(false); 0 }
        1 => { crate::console::set_cursor_blink(true); 0 }
        _ => err_to_u64(SyscallError::Inval),
    }
}

pub(super) fn handler_driver_unload(regs: super::Registers) -> u64 {
    let name_ptr = regs.rbx;
    let force = regs.rcx != 0;

    if name_ptr == 0 {
        return err_to_u64(SyscallError::Inval);
    }

    let name = match copy_user_string(name_ptr) {
        Ok(s) => s,
        Err(_) => return err_to_u64(SyscallError::Fault),
    };

    match crate::syscall::unload_driver(&name, force) {
        Ok(_) => 0,
        Err(_) => err_to_u64(SyscallError::Io),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Poll handler
// ═══════════════════════════════════════════════════════════════════════

/// Pick the KWait reason that will wake a blocking single-fd poll early.
/// Returns `None` for objects without a dedicated readiness wait; the caller
/// then falls back to `WaitReason::Sleep`.
fn poll_wait_reason(
    fd_entry: crate::handle::HandleEntry,
    events: i16,
) -> Option<crate::kwait::WaitReason> {
    use crate::kwait::WaitReason;
    if fd_entry.is_stdin() {
        return Some(WaitReason::Keyboard {
            vt: crate::scheduler::current_vt_num() as u32,
        });
    }
    if fd_entry.is_pipe_read() {
        return Some(WaitReason::PipeRead {
            pipe_id: fd_entry.native_id().unwrap_or(0) as u16,
        });
    }
    if fd_entry.is_pipe_write() {
        if events & POLLOUT != 0 {
            return Some(WaitReason::PipeWrite {
                pipe_id: fd_entry.native_id().unwrap_or(0) as u16,
            });
        }
    }
    if fd_entry.obj_type() == Some(crate::object::ObType::Socket) {
        let obj = crate::object::ob_lookup(fd_entry.object_id)?;
        let sid = obj.native_id as u32;
        // Write intent only when the caller asked for writability and not for
        // readability; otherwise wait for the read/connect/accept side.
        let want_write = events & POLLOUT != 0 && events & POLLIN == 0;
        let reason = if want_write {
            crate::net::socket::socket_write_wait_reason(sid)
        } else {
            crate::net::socket::socket_wait_reason(sid)
        };
        return reason.ok().flatten();
    }
    None
}

pub(super) fn handler_poll(regs: super::Registers) -> u64 {
    let fds_ptr = regs.rbx;
    let nfds = regs.rcx as usize;
    let timeout = regs.rdx as i64;

    if fds_ptr == 0 || nfds == 0 || nfds > 256 {
        return err_to_u64(SyscallError::Inval);
    }

    let entry_size = core::mem::size_of::<PollFd>(); // fd:i32 + events:i16 + revents:i16 = 8
    let total = nfds * entry_size;
    // Fault-safe read of the whole fd array (NEODOS-04 / #634). Previously the
    // structs were dereferenced with read_volatile and no validation.
    let mut raw = alloc::vec![0u8; total];
    if copy_from_user(&mut raw, fds_ptr).is_err() {
        return err_to_u64(SyscallError::Fault);
    }
    let mut fds = alloc::vec![PollFd { fd: 0, events: 0, revents: 0 }; nfds];
    for (i, fd_entry) in fds.iter_mut().enumerate() {
        let off = i * entry_size;
        fd_entry.fd = i32::from_ne_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
        fd_entry.events = i16::from_ne_bytes([raw[off + 4], raw[off + 5]]);
    }

    let mut ready_count: u64 = 0;
    for fd_entry in fds.iter_mut() {
        let fd = fd_entry.fd;
        if fd < 0 {
            fd_entry.revents = 0;
            continue;
        }
        let entry = current_handle_entry(fd as u8);
        if !entry.is_open() {
            fd_entry.revents = POLLERR;
            ready_count += 1;
            continue;
        }

        let mut rev: i16 = 0;
        if entry.is_stdin() {
            // Report readable only when a byte is actually queued, so callers
            // can poll without being parked by a blocking read (Phase 15-A.1).
            let vt = crate::scheduler::current_vt_num() as usize;
            let has_data = crate::input::vt_active_occupancy_for(vt) > 0;
            if has_data && fd_entry.events & POLLIN != 0 {
                rev |= POLLIN;
            }
        } else if entry.is_stdout() || entry.is_stderr() {
            if fd_entry.events & POLLOUT != 0 {
                rev |= POLLOUT;
            }
        } else if entry.is_pipe_read() {
            let pipe_id = entry.native_id().unwrap_or(0) as u16;
            let ready = crate::object::pipe::pipe_peek_read_ready(pipe_id).unwrap_or(false);
            if ready && fd_entry.events & POLLIN != 0 {
                rev |= POLLIN;
            }
            if crate::object::pipe::pipe_peek_write_closed(pipe_id).unwrap_or(false) {
                rev |= POLLHUP;
            }
        } else if entry.is_pipe_write() {
            let pipe_id = entry.native_id().unwrap_or(0) as u16;
            let read_closed = crate::object::pipe::pipe_peek_read_closed(pipe_id).unwrap_or(true);
            if read_closed {
                rev |= POLLERR;
            } else if crate::object::pipe::pipe_peek_writable(pipe_id).unwrap_or(false)
                && fd_entry.events & POLLOUT != 0
            {
                rev |= POLLOUT;
            }
        } else if entry.obj_type() == Some(crate::object::ObType::Filesystem)
            || entry.obj_type() == Some(crate::object::ObType::Directory) {
            if fd_entry.events & POLLIN != 0 { rev |= POLLIN; }
            if fd_entry.events & POLLOUT != 0 { rev |= POLLOUT; }
        } else if entry.obj_type() == Some(crate::object::ObType::Socket) {
            // Sockets report real readiness instead of POLLERR (#307).
            if let Some(obj) = crate::object::ob_lookup(entry.object_id) {
                let sid = obj.native_id as u32;
                if crate::net::socket::socket_poll_readable(sid) && fd_entry.events & POLLIN != 0 {
                    rev |= POLLIN;
                }
                if crate::net::socket::socket_poll_writable(sid) && fd_entry.events & POLLOUT != 0 {
                    rev |= POLLOUT;
                }
                if crate::net::socket::socket_poll_hup(sid) {
                    rev |= POLLHUP;
                }
            } else {
                rev |= POLLERR;
            }
        } else {
            rev |= POLLERR;
        }
        fd_entry.revents = rev;
        if rev != 0 {
            ready_count += 1;
        }
    }

    // Write revents back into the same buffer and copy it out atomically.
    for (i, fd_entry) in fds.iter().enumerate() {
        let off = i * entry_size;
        let r = fd_entry.revents.to_ne_bytes();
        raw[off + 6] = r[0];
        raw[off + 7] = r[1];
    }
    if copy_to_user(fds_ptr, &raw).is_err() {
        return err_to_u64(SyscallError::Fault);
    }

    // Nothing ready: honour the timeout instead of returning immediately.
    // A blocked poll ends with 0 (poll convention: no fd ready after the
    // timeout), not an error. Single-fd polls also block on the object's own
    // wait reason so readiness wakes them early; multi-fd polls can only use
    // the timer (the caller re-evaluates readiness when it resumes).
    let mut socket_write_wait = false;
    if ready_count == 0 && timeout > 0 {
        let reason = if nfds == 1 {
            let fd_entry = fds[0];
            if fd_entry.fd >= 0 {
                let entry = current_handle_entry(fd_entry.fd as u8);
                socket_write_wait = fd_entry.events & POLLOUT != 0
                    && fd_entry.events & POLLIN == 0;
                poll_wait_reason(entry, fd_entry.events)
            } else {
                None
            }
            .unwrap_or(crate::kwait::WaitReason::Sleep {
                id: crate::scheduler::current_tid(),
            })
        } else {
            crate::kwait::WaitReason::Sleep {
                id: crate::scheduler::current_tid(),
            }
        };
        let deadline = crate::net::tcp::tcp_deadline_from_ms(timeout as u64);
        if crate::kwait::kwait_block_with_deadline(reason, deadline)
            == crate::kwait::KwaitBlockOutcome::DeadlineTableFull
        {
            return err_to_u64(SyscallError::NoMem);
        }
        // Close the poll check->block race for pipe readiness: if data/space/
        // close arrived just before we parked, self-wake instead of waiting for
        // the timeout.
        match reason {
            crate::kwait::WaitReason::PipeRead { pipe_id } => {
                if let Some(result) =
                    crate::object::pipe::PIPE_MANAGER.wait_abort_result(pipe_id, false)
                {
                    crate::scheduler::abort_or_defer_wait(reason.encode_magic(), result);
                } else if matches!(
                    crate::object::pipe::pipe_peek_read_ready(pipe_id),
                    Some(true)
                ) {
                    crate::kwait::kwait_wake(&reason);
                }
            }
            crate::kwait::WaitReason::PipeWrite { pipe_id } => {
                if let Some(result) =
                    crate::object::pipe::PIPE_MANAGER.wait_abort_result(pipe_id, true)
                {
                    crate::scheduler::abort_or_defer_wait(reason.encode_magic(), result);
                } else if matches!(
                    crate::object::pipe::pipe_peek_write_ready(pipe_id),
                    Some(true)
                ) {
                    crate::kwait::kwait_wake(&reason);
                }
            }
            crate::kwait::WaitReason::SocketRead { socket_id }
            | crate::kwait::WaitReason::SocketConnect { socket_id }
            | crate::kwait::WaitReason::SocketAccept { socket_id }
            | crate::kwait::WaitReason::SocketWrite { socket_id } => {
                let write_intent = socket_write_wait
                    || matches!(reason, crate::kwait::WaitReason::SocketWrite { .. });
                if crate::net::socket::socket_wait_needs_self_wake(
                    socket_id, write_intent, reason,
                ) {
                    if let Some(result) = crate::object::wait_target_abort_result(
                        reason.encode_magic(),
                    ) {
                        crate::scheduler::abort_or_defer_wait(
                            reason.encode_magic(), result,
                        );
                    } else {
                        crate::kwait::kwait_wake(&reason);
                    }
                }
            }
            _ => {}
        }
    }

    ready_count
}

/// RAX 36: icmp_ping(ipv4_addr_be32) -> rtt_us or 0 on failure
/// Sends an ICMP echo request to the given IPv4 address (in big-endian u32)
/// and waits up to ~1 second for a reply. Returns round-trip time in microseconds,
/// or 0 if the ping failed (timeout, ARP failure, no NIC).
pub(super) fn handler_icmp_ping(regs: super::Registers) -> u64 {
    let ip_be = regs.rbx as u32;
    let dest_ip = Ipv4Addr::from_u32(ip_be);
    match crate::net::icmp::icmp_ping(dest_ip, 1_000_000) {
        Some(rtt_us) => rtt_us,
        None => 0,
    }
}

/// RAX 99: debug_dump — Fase 1: volcar contadores VT y ring (+ Phase 6 IRQ33 ownership)
pub(super) fn handler_debug_dump(_regs: super::Registers) -> u64 {
    crate::input::vt::vt_diag_dump();
    crate::arch::x64::idt::kbd_irq_dump();
    crate::interrupts::ioapic::dump_irq_routing(1);
    0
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
