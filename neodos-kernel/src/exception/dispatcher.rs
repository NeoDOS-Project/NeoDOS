//! Exception dispatcher — routes CPU exceptions to kernel panic or user-mode SEH handlers.

use crate::log::LogSubsys;
use crate::scheduler::current_teb_base;
use crate::panic_classification::PanicClass;

// ── Exception type constants (shared with libneodos user-mode) ──

#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_DIVIDE_ERROR: u32 = 0;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_DEBUG: u32 = 1;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_NMI: u32 = 2;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_BREAKPOINT: u32 = 3;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_OVERFLOW: u32 = 4;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_BOUND_RANGE: u32 = 5;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_INVALID_OPCODE: u32 = 6;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_DEVICE_NOT_AVAILABLE: u32 = 7;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_DOUBLE_FAULT: u32 = 8;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_INVALID_TSS: u32 = 10;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_SEGMENT_NOT_PRESENT: u32 = 11;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_STACK_SEGMENT_FAULT: u32 = 12;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_GPF: u32 = 13;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_PAGE_FAULT: u32 = 14;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_X87: u32 = 16;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_ALIGNMENT_CHECK: u32 = 17;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_MACHINE_CHECK: u32 = 18;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_SIMD: u32 = 19;
#[allow(dead_code)] // architectural exception vector
pub const EXCEPTION_VIRTUALIZATION: u32 = 20;

// ── Exception action enum ──

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionAction {
    Continue = 0,
    Terminate = 1,
    ReevaluateFilters = 2,
}

// ── TEB Exception Frame ──

/// Exception handler frame stored in the TEB.
/// Forms a linked list — the head is at `TEB.exception_list`.
#[repr(C)]
pub struct ExceptionFrame {
    pub prev_frame: Option<&'static ExceptionFrame>,
    pub handler_fn: Option<extern "C" fn(u32, u64, u64) -> u32>,
    pub exception_type: u32,
}

// ── TEB structure ──

/// Thread Environment Block layout at 0x7000.
#[repr(C)]
pub struct Teb {
    /// Self-pointer for validation
    pub teb_self: u64,
    /// PID of the owning process
    pub pid: u32,
    /// TID of this thread
    pub tid: u32,
    /// Head of exception handler linked list (NULL if none)
    pub exception_list: Option<&'static ExceptionFrame>,
    /// Reserved for future use (TLS etc.)
    pub _reserved: [u64; 125],
}

impl Teb {
    pub const fn new() -> Self {
        Teb {
            teb_self: 0,
            pid: 0,
            tid: 0,
            exception_list: None,
            _reserved: [0u64; 125],
        }
    }
}

/// TEB virtual address (4 KB page)
pub const TEB_VADDR: u64 = 0x7000;

// ── Initialize TEB paging ──

/// Initialize the TEB page at 0x7000 by splitting the first 2 MB huge page
/// and mapping the TEB page as USER_ACCESSIBLE.
///
/// Must be called once at boot (Phase 2.5-ish), after the crash dump init
/// but before any Ring 3 process is created.
pub fn init_teb_paging() {
    use crate::arch::x64::paging::PAGE_4K;
    // Split the first 2 MB huge page (covers 0x0..0x200000) so the kernel low
    // PT exists and can be cloned per process.  The TEB itself is per-process
    // (private frame mapped at 0x7000 inside each address-space root), never a
    // global user page.
    let aligned = TEB_VADDR & !(PAGE_4K - 1);
    if crate::hal::walk_ptes_4k(aligned).is_none() {
        match crate::arch::x64::paging::split_2mb_page(aligned) {
            Ok(()) => {
                let _ = crate::arch::x64::paging::set_pd_user_accessible(aligned, true);
                kdebug!(LogSubsys::Seh, "Split 2MB page @ 0x0 for per-process TEB at 0x{:x}", TEB_VADDR);
            }
            Err(_) => {
                kerror!(LogSubsys::Seh, "Failed to split 2MB page for TEB!");
                return;
            }
        }
    }
}

// ── User exception delivery ──

/// SEH handlers are user-mode callbacks. Executing them from a Ring-0
/// exception handler via a function pointer would either execute user code at
/// CPL0 or fault on SMEP, and the TEB chain itself is writable by user mode
/// (#984). Until proper Ring-3 delivery exists, user exceptions terminate the
/// faulting process and the kernel never dereferences the TEB handler chain.

/// Clear the TEB exception chain for the current thread.
///
/// Called with `None` by sys_set_exception_handler (RAX=4). Non-zero handler
/// registration is rejected until callbacks can be entered at CPL3 (#984), so
/// the kernel never invokes user code from Ring 0. Returns 0 on clear, -1 if
/// rejected or if the TEB is not initialized.
pub fn set_thread_exception_handler(
    handler_fn: Option<extern "C" fn(u32, u64, u64) -> u32>,
) -> i64 {
    // #984: check the rejected path before the TEB state so the fail-closed
    // decision does not depend on which thread calls it.
    if handler_fn.is_some() {
        return -1;
    }
    let teb_base = current_teb_base();
    if teb_base == 0 {
        return -1;
    }
    let teb = teb_base as *mut Teb;
    crate::hal::safe::with_user_access(|| unsafe {
        (*teb).exception_list = None;
    });
    0
}

// ── Exception dispatcher ──

/// Result from exception dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchResult {
    Handled,
    Terminated,
    Panic,
}

/// Main exception dispatch entry point.
///
/// Called from the IDT exception handlers.
///
/// * `exception_type` — One of the EXCEPTION_* constants.
/// * `rip` — Instruction pointer at the time of the exception.
/// * `rsp` — Stack pointer at the time of the exception.
/// * `error_code` — CPU error code (valid for GPF, page fault, etc.).
/// * `is_user` — True if the exception occurred in Ring 3.
/// * `fault_addr` — Faulting address (CR2 for page faults).
/// * `fault_code` — Additional fault code info.
///
/// Returns `DispatchResult` indicating what happened.
pub fn exception_dispatch(
    exception_type: u32,
    rip: u64,
    rsp: u64,
    error_code: u64,
    is_user: bool,
    fault_addr: u64,
    fault_code: u64,
) -> DispatchResult {
    if !is_user {
        // Ring 0: kernel exception — always crash dump + panic
        kerror!(LogSubsys::Exception, "Kernel exception: type={} rip={:#x} rsp={:#x} err={:#x}",
            exception_type, rip, rsp, error_code);

        let panic_class = match exception_type {
            EXCEPTION_PAGE_FAULT => PanicClass::PageFault,
            EXCEPTION_GPF => PanicClass::Gpf,
            EXCEPTION_DOUBLE_FAULT => PanicClass::DoubleFault,
            EXCEPTION_STACK_SEGMENT_FAULT => PanicClass::StackCorruption,
            EXCEPTION_INVALID_TSS => PanicClass::InvalidContextSwitch,
            _ => PanicClass::UnknownCpuException,
        };

        crate::panic_classification::set_panic_class(panic_class);
        // Call crash dump
        let param = [rip, rsp, error_code, exception_type as u64];
        crate::crash::dump_crash(crate::crash::CAUSE_PANIC, &param, rip, rsp);

        DispatchResult::Panic
    } else {
        // Ring 3: user SEH handlers are not entered from Ring 0 (#984);
        // unhandled user exceptions terminate the faulting process.
        let action = ExceptionAction::Terminate;

        match action {
            ExceptionAction::Continue => {
                kdebug!(LogSubsys::Exception, "User exception handled (Continue): type={} rip={:#x}",
                    exception_type, rip);
                DispatchResult::Handled
            }
            ExceptionAction::Terminate => {
                kerror!(LogSubsys::Exception,
                    "User exception unhandled (Terminate): type={} rip={:#x} rsp={:#x} err={:#x} fault=0x{:x} fcode={} pid={} tid={} cpu={}",
                    exception_type, rip, rsp, error_code, fault_addr, fault_code,
                    crate::scheduler::current_pid(),
                    crate::scheduler::current_tid(),
                    unsafe { crate::arch::x64::cpu_local::this_cpu_id() });
                DispatchResult::Terminated
            }
            ExceptionAction::ReevaluateFilters => {
                // Should not reach here — terminate as fallback
                kerror!(LogSubsys::Exception, "User exception filters exhausted: type={} rip={:#x}",
                    exception_type, rip);
                DispatchResult::Terminated
            }
        }
    }
}

// ── Tests ──

static SEH_TEST_HANDLER_CALLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

extern "C" fn seh_test_dummy_handler(_: u32, _: u64, _: u64) -> u32 {
    SEH_TEST_HANDLER_CALLED.store(true, core::sync::atomic::Ordering::SeqCst);
    1
}

static SEH_TEST_MARKER: ExceptionFrame = ExceptionFrame {
    prev_frame: None,
    handler_fn: Some(seh_test_dummy_handler),
    exception_type: EXCEPTION_GPF,
};

pub fn register_exception_tests() {
    use crate::test_case;
    use crate::test_false;
    use crate::test_true;
    use crate::test_eq;

    test_case!("seh_teb_frame_alloc", {
        let frame = alloc::boxed::Box::new(ExceptionFrame {
            prev_frame: None,
            handler_fn: None,
            exception_type: 0,
        });
        let ptr = core::ptr::addr_of!(*frame) as u64;
        test_true!(ptr != 0);
        drop(frame);
    });

    test_case!("seh_exception_action_values", {
        test_eq!(ExceptionAction::Continue as u32, 0);
        test_eq!(ExceptionAction::Terminate as u32, 1);
        test_eq!(ExceptionAction::ReevaluateFilters as u32, 2);
    });

    test_case!("seh_teb_layout", {
        let teb = Teb::new();
        test_eq!(teb.teb_self, 0);
        test_eq!(teb.pid, 0);
        test_eq!(teb.tid, 0);
        test_true!(teb.exception_list.is_none());
    });

    test_case!("seh_exception_type_constants", {
        test_eq!(EXCEPTION_DIVIDE_ERROR, 0);
        test_eq!(EXCEPTION_GPF, 13);
        test_eq!(EXCEPTION_PAGE_FAULT, 14);
        test_eq!(EXCEPTION_BREAKPOINT, 3);
    });

    test_case!("seh_nonzero_handler_is_rejected", {
        extern "C" fn dummy(_: u32, _: u64, _: u64) -> u32 { 1 }
        // Registration cannot succeed until handlers run at CPL3 (#984).
        test_eq!(set_thread_exception_handler(Some(dummy)), -1);
    });

    test_case!("seh_user_exception_terminates_without_ring0_handler", {
        // The TEB chain is never consulted or invoked from Ring 0: a user
        // exception is rejected (Terminated) without touching user memory.
        let result = exception_dispatch(
            EXCEPTION_PAGE_FAULT, 0x0040_1000, 0x0000_7fff_0000_1000,
            0, true, 0x0040_1000, 0,
        );
        test_eq!(result, DispatchResult::Terminated);
    });

    test_case!("seh_cleanup_clears_teb_and_never_executes_ring0_handler", {
        use alloc::boxed::Box;
        use core::sync::atomic::Ordering;
        // Give the current kthread a temporary TEB and restore it on exit.
        let mut teb = Box::new(Teb::new());
        teb.exception_list = Some(&SEH_TEST_MARKER);
        let teb_addr = (&mut *teb as *mut Teb) as u64;
        let tid = crate::scheduler::current_tid();
        let old_teb = crate::hal::without_interrupts(|| {
            let s = crate::scheduler::current_scheduler();
            let mut lock = s.lock();
            let k = lock.find_kthread_mut(tid)?;
            let old = k.teb_base;
            k.teb_base = teb_addr;
            Some(old)
        });
        let Some(old_teb) = old_teb else {
            return Err("current kthread not found");
        };
        struct TebGuard {
            tid: u32,
            old: u64,
        }
        impl Drop for TebGuard {
            fn drop(&mut self) {
                crate::hal::without_interrupts(|| {
                    let s = crate::scheduler::current_scheduler();
                    let mut lock = s.lock();
                    if let Some(k) = lock.find_kthread_mut(self.tid) {
                        k.teb_base = self.old;
                    }
                });
            }
        }
        let _guard = TebGuard { tid, old: old_teb };
        SEH_TEST_HANDLER_CALLED.store(false, Ordering::SeqCst);
        // Non-zero registration is rejected and leaves the TEB chain intact.
        test_eq!(set_thread_exception_handler(Some(seh_test_dummy_handler)), -1);
        test_true!(teb.exception_list.is_some());
        test_false!(SEH_TEST_HANDLER_CALLED.load(Ordering::SeqCst));
        // handler_fn=0 clears the TEB exception chain (cleanup path).
        test_eq!(set_thread_exception_handler(None), 0);
        test_true!(teb.exception_list.is_none());
        test_false!(SEH_TEST_HANDLER_CALLED.load(Ordering::SeqCst));
        // A crafted TEB chain is never executed from Ring 0 on a user
        // exception: dispatch still terminates the process.
        teb.exception_list = Some(&SEH_TEST_MARKER);
        let result = exception_dispatch(
            EXCEPTION_GPF, 0x0040_1000, 0x0000_7fff_0000_1000,
            0, true, 0x0040_1000, 0,
        );
        test_eq!(result, DispatchResult::Terminated);
        test_false!(SEH_TEST_HANDLER_CALLED.load(Ordering::SeqCst));
    });

    // test_case!("seh_dispatch_kernel_classification", {
    //     let result = exception_dispatch(
    //         EXCEPTION_DIVIDE_ERROR, 0x200042, 0x1F0000, 0, false, 0, 0,
    //     );
    //     test_eq!(result, DispatchResult::Panic);

    //     let result = exception_dispatch(
    //         EXCEPTION_GPF, 0x200042, 0x1F0000, 0, false, 0, 0,
    //     );
    //     test_eq!(result, DispatchResult::Panic);
    // });
}

// ── NXL AbiTable entry for sys_set_exception_handler ──
// The user-mode library calls through the NXL export table.
// The kernel's syscall handler (RAX=4) invokes set_thread_exception_handler.

/// Initialize the TEB contents at `addr` (mapped by arch/paging).
pub fn init_teb_at(addr: u64) {
    let teb_ptr = addr as *mut Teb;
    // The TEB is mapped USER_ACCESSIBLE; initialise it under SMAP (#639).
    // Preserve identity fields written by the paging layer: only create a
    // fresh TEB when no self-pointer exists yet.
    crate::hal::safe::with_user_access(|| unsafe {
        if (*teb_ptr).teb_self == 0 {
            core::ptr::write(teb_ptr, Teb::new());
            (*teb_ptr).teb_self = addr;
        }
    });
}
