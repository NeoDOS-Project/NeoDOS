//! Syscall utilities — extracted from mod.rs (mechanical split)
use alloc::string::{String, ToString};
use spin::Mutex;
use crate::scheduler::Scheduler;

// P0.2: dedicated lock for user-memory address space (heap/mmap) to make user
// copies atomic against munmap/brk/terminate without deadlocking on SCHEDULER.
// Order: SCHEDULER -> USER_MEMORY_LOCK (always). Every page-freer of user
// memory (brk shrink, munmap, process exit) MUST hold this lock while freeing,
// and every user copy holds it while validating + accessing, so a validated
// pointer cannot be freed mid-copy (NEODOS-04 / #634).
pub(crate) static USER_MEMORY_LOCK: Mutex<()> = Mutex::new(());

/// Effective access check on the active address space: the walk verifies
/// PRESENT + USER_ACCESSIBLE at every paging level and WRITABLE at the leaf
/// for writes (SMAP/SMEP-compatible effective permissions).
#[inline]
fn page_effective(p: u64, write: bool) -> bool {
    let root = crate::arch::x64::vmm::active_root();
    let Some((flags, _huge)) = crate::arch::x64::vmm::effective_user_access(root, p) else {
        return false;
    };
    if flags & crate::arch::x64::vmm::PTE_PRESENT == 0
        || flags & crate::arch::x64::vmm::PTE_USER == 0
    {
        return false;
    }
    if write && flags & crate::arch::x64::vmm::PTE_WRITABLE == 0 {
        return false;
    }
    true
}

/// Ownership/range + effective-permission check for one byte in a process.
fn user_byte_allowed(sched: &Scheduler, p: u64, write: bool) -> bool {
    let pid = sched.current_pid();
    let Some(ep) = sched.find_eprocess(pid) else {
        return false;
    };
    // The active hardware root must be this process's private root; never
    // validate a pointer against a stale/different translation.
    if ep.address_space.root == 0
        || crate::arch::x64::vmm::active_root() != ep.address_space.root
    {
        return false;
    }

    // Heap: strictly inside the current brk and present/effective.
    if ep.heap_base != 0 && p >= ep.heap_base && p < ep.heap_break {
        return page_effective(p, write);
    }
    if crate::arch::x64::paging::is_heap_virtual_addr(p) {
        return false;
    }

    // mmap: only registered VMAs, and only within their effective pages.
    if crate::arch::x64::paging::is_mmap_virtual_addr(p) {
        let in_region = ep.mmap_regions.iter().any(|r| {
            r.base != 0 && p >= r.base && p < r.base + r.len
        });
        if in_region {
            return page_effective(p, write);
        }
        // Section views live in the reserved upper half of the mmap window;
        // accept them only when a live view of this exact root/pid covers p
        // and the effective PTE permissions allow the access (#956).
        if crate::object::section::view_allow_pointer(
            ep.address_space.root, ep.pid, p,
        ) {
            return page_effective(p, write);
        }
        return false;
    }

    // User stacks (initial at USER_STACK_TOP and additional thread stacks in
    // the fixed arena) are decoupled from the code range; only Active regions
    // currently owned by this process are valid pointers. The guard page is
    // outside every Active region and therefore denied.
    if crate::arch::x64::paging::is_thread_stack_arena(p)
        || crate::arch::x64::paging::is_user_stack_virtual_addr(p)
    {
        return ep.user_stacks.contains_active(p) && page_effective(p, write);
    }

    // Dynamically sized user code/data range, args page, TEB and loaded NXL
    // slots only exist in this root if they belong to this process. Range
    // checks keep stale PTEs (if any) from authorizing unrelated addresses.
    let own_code = ep.user_slot.map(|s| {
        let base = crate::arch::x64::paging::user_slot_code_base(s);
        let size = crate::arch::x64::paging::user_slot_code_size(s);
        (base, base.saturating_add(size))
    });
    let in_own_code = own_code
        .map(|(b, e)| p >= b && p < e)
        .unwrap_or(false);
    let in_args = (0x41F000..0x420000).contains(&p);
    let in_teb = (0x7000..0x8000).contains(&p);
    let in_nxl = (0x1e00_0000..0x1e20_0000).contains(&p);
    if in_own_code || in_args || in_teb || in_nxl {
        return page_effective(p, write);
    }
    false
}

fn is_user_range_valid(ptr: u64, len: u64, write: bool) -> bool {
    if len == 0 {
        return ptr != 0;
    }
    let end = match ptr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    let last = end - 1;
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };
    let sched = crate::scheduler::current_scheduler().lock();
    let mut ok = true;
    let mut p = ptr;
    while p < end {
        if !user_byte_allowed(&sched, p, write) {
            ok = false;
            break;
        }
        let next_page = (p & !0xfff) + 0x1000;
        p = next_page.min(end);
    }
    // Ownership boundaries (e.g. heap_break) can fall inside a page, so the
    // page-start scan alone would accept a range that ends past the break.
    if ok && !user_byte_allowed(&sched, last, write) {
        ok = false;
    }
    drop(sched);
    unsafe { crate::hal::irql::lower_irql(old_irql); }
    ok
}

pub(crate) fn is_user_ptr_valid(ptr: u64, len: u64) -> bool {
    is_user_range_valid(ptr, len, false)
}

/// Same range check as [`is_user_ptr_valid`] but requires write permission.
/// Use for output buffers before performing syscall side effects.
pub(crate) fn is_user_ptr_writable(ptr: u64, len: u64) -> bool {
    is_user_range_valid(ptr, len, true)
}

/// Is a single byte of user memory accessible by the current process? Must be
/// called with SCHEDULER + USER_MEMORY_LOCK held (F-DEV-01: heap/mmap require
/// the PTE to be PRESENT so we never fault at DISPATCH, INV-14).
fn is_valid_user_byte_locked(sched: &Scheduler, p: u64, write: bool) -> bool {
    user_byte_allowed(sched, p, write)
}

/// Run `op` with SCHEDULER -> USER_MEMORY_LOCK held, so that validating a user
/// pointer and then accessing it is atomic against concurrent munmap/brk/exit.
///
/// Bounded spin (F-DEV-03): if either lock is contended beyond the budget we
/// return `Err(())` (safe, retryable — NT STATUS_DEVICE_BUSY analog) instead of
/// reintroducing a TOCTOU with a lock-free fallback.
fn with_user_memory_locked<R>(
    op: impl FnOnce(&Scheduler) -> Result<R, ()>,
) -> Result<R, ()> {
    let old_irql = unsafe { crate::hal::irql::raise_irql(crate::hal::irql::DISPATCH_LEVEL) };

    let sched_guard = {
        let mut guard = None;
        // Generous bounded spin: 1000 iterations was tiny under SMP and
        // produced spurious EFAULT failures for valid user buffers when
        // another CPU briefly held the scheduler lock during spawn storms.
        for _ in 0..5_000_000 {
            if let Some(g) = crate::scheduler::current_scheduler().try_lock() {
                guard = Some(g);
                break;
            }
            core::hint::spin_loop();
        }
        guard
    };
    let sched = match sched_guard {
        Some(g) => g,
        None => {
            unsafe { crate::hal::irql::lower_irql(old_irql); }
            return Err(());
        }
    };

    let mem_guard = {
        let mut guard = None;
        for _ in 0..5_000_000 {
            if let Some(g) = USER_MEMORY_LOCK.try_lock() {
                guard = Some(g);
                break;
            }
            core::hint::spin_loop();
        }
        guard
    };
    let _mem = match mem_guard {
        Some(g) => g,
        None => {
            drop(sched);
            unsafe { crate::hal::irql::lower_irql(old_irql); }
            return Err(());
        }
    };

    // SMAP: the kernel may only touch user pages with RFLAGS.AC set. The HAL
    // wraps the validated access so it stays fault-safe under SMAP (NEODOS-09 /
    // #639); on CPUs without SMAP this is a no-op.
    let result = crate::hal::safe::with_user_access(|| op(&sched));

    drop(_mem);
    drop(sched);
    unsafe { crate::hal::irql::lower_irql(old_irql); }
    result
}

/// Checked user-address arithmetic. A wrapped address must never be validated
/// as a different (valid) user page.
#[inline]
pub(crate) fn user_addr(base: u64, offset: usize) -> Result<u64, ()> {
    base.checked_add(offset as u64).ok_or(())
}

/// Fault-safe copy of `src` (user VA) into `dst` (kernel buffer). Validates and
/// reads each byte under SCHEDULER -> USER_MEMORY_LOCK, so the range cannot be
/// unmapped/freed between validation and the read (NEODOS-04 / #634).
///
/// Returns `Ok(dst.len())` on success, `Err(())` (EFAULT) if any byte is not
/// accessible user memory or the locks are contended. Never faults in Ring 0.
pub(crate) fn copy_from_user(dst: &mut [u8], src: u64) -> Result<usize, ()> {
    // A zero-length copy is valid even with a null pointer; only a non-empty
    // range needs a user address (#774).
    if dst.is_empty() {
        return Ok(0);
    }
    if src == 0 {
        return Err(());
    }
    with_user_memory_locked(|sched| {
        // Validate the complete range (every page, every paging level) before
        // copying any byte so a fault cannot leave a partial kernel buffer.
        for i in 0..dst.len() {
            let cur = user_addr(src, i)?;
            if !is_valid_user_byte_locked(sched, cur, false) {
                return Err(());
            }
        }
        for (i, slot) in dst.iter_mut().enumerate() {
            let cur = user_addr(src, i)?;
            *slot = unsafe { (cur as *const u8).read() };
        }
        Ok(dst.len())
    })
}

/// Fault-safe copy of `src` (kernel buffer) into `dst` (user VA). Validates and
/// writes each byte under SCHEDULER -> USER_MEMORY_LOCK (NEODOS-04 / #634).
pub(crate) fn copy_to_user(dst: u64, src: &[u8]) -> Result<(), ()> {
    if dst == 0 && !src.is_empty() {
        return Err(());
    }
    with_user_memory_locked(|sched| {
        // Pre-validate every destination byte (effective WRITABLE on the leaf
        // and USER on all levels) before performing any write.
        for i in 0..src.len() {
            let cur = user_addr(dst, i)?;
            if !is_valid_user_byte_locked(sched, cur, true) {
                return Err(());
            }
        }
        for (i, b) in src.iter().enumerate() {
            let cur = user_addr(dst, i)?;
            unsafe { (cur as *mut u8).write(*b) };
        }
        Ok(())
    })
}

/// F-05: fault-safe copy_user_string — makes validation + dereference atomic
/// against concurrent unmap/free on another CPU (TOCTOU → Ring0 fault).
/// Uses bounded spin on the scheduler lock to avoid false -EFAULT under SMP
/// contention (F-DEV-03). If the lock is contended beyond spin budget, we return
/// Fault (safe) and let the syscall be retried — availability vs safety trade-off
/// (NT STATUS_DEVICE_BUSY analog).
///
/// F-DEV-01: heap/mmap are checked for PTE PRESENT via walk_ptes_4k to avoid
/// #PF at DISPATCH (INV-14). USER window huge pages stay unconditionally present.
pub(crate) fn copy_user_string(ptr: u64) -> Result<String, ()> {
    if ptr == 0 {
        return Err(());
    }
    let mut buf = [0u8; 256];
    let mut len = 0usize;
    let mut terminated = false;

    with_user_memory_locked(|sched| {
        while len < 255 {
            let cur = user_addr(ptr, len)?;
            if !is_valid_user_byte_locked(sched, cur, false) {
                return Err(());
            }
            let byte = unsafe { (cur as *const u8).read() };
            if byte == 0 {
                terminated = true;
                break;
            }
            buf[len] = byte;
            len += 1;
        }
        Ok(())
    })?;

    if !terminated {
        return Err(());
    }

    core::str::from_utf8(&buf[..len]).map(|s| s.to_string()).map_err(|_| ())
}

pub fn register_util_tests() {
    use crate::{test_case, test_eq, test_true};

    test_case!("syscall_user_addr_checked", {
        test_eq!(user_addr(0x1000, 0), Ok(0x1000));
        test_eq!(user_addr(0x1000, 0xFFF), Ok(0x1FFF));
        test_true!(user_addr(u64::MAX, 1).is_err());
        test_true!(user_addr(u64::MAX, 0).is_ok());
    });

    test_case!("syscall_copy_from_user_rejects_wrapped_range", {
        let mut buf = [0u8; 2];
        test_true!(copy_from_user(&mut buf, u64::MAX - 1).is_err());
        test_true!(copy_to_user(u64::MAX - 1, &[1, 2]).is_err());
    });
}
