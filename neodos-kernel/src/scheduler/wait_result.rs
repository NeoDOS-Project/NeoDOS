//! KWait timeout delivery on the return-to-Ring-3 path.
//!
//! A blocking syscall is published `Blocked` lazily: the handler computes its
//! result, returns, and `syscall_try_resched` switches away. When the thread is
//! dispatched again it resumes directly at `iretq`, so a deadline expiry can no
//! longer change the value the handler returned.
//!
//! The timer/deadline sweep therefore marks `Kthread::timed_out`, and this hook
//! — called from the syscall, timer and exception return assembly right before
//! the saved registers are popped — substitutes the staged timeout value in the
//! saved Ring 3 `RAX` slot (`sys_ob_wait` stages `-ETIMEDOUT`).
//!
//! It lives in the scheduler layer because `arch/x64/idt` may not depend on
//! `syscall`; the symbol is `syscall_apply_wait_result` for the assembly.
//! Lock-free: only the resuming CPU consumes its own thread's atomics.

use core::sync::atomic::Ordering;

/// Saved frame layout: 15 GPRs (`RAX` first), then RIP/CS/RFLAGS/RSP/SS.
const FRAME_CS_OFFSET: u64 = 128;

#[no_mangle]
pub extern "C" fn syscall_apply_wait_result(frame_rsp: u64) {
    if frame_rsp == 0 {
        return;
    }
    let cs = unsafe { *((frame_rsp + FRAME_CS_OFFSET) as *const u64) };
    if cs & 3 != 3 {
        return; // Ring-0 dispatch frame: no syscall return slot.
    }
    let k = unsafe { crate::arch::x64::cpu_local::this_cpu_current_thread() };
    if k.is_null() {
        return;
    }
    let k = unsafe { &*k };
    k.wait_wake_magic.store(0, Ordering::Release);
    if k.timed_out.load(Ordering::Acquire) {
        k.timed_out.store(false, Ordering::Release);
        let value = k.wait_timeout_result.load(Ordering::Acquire);
        k.wait_timeout_result
            .store(crate::scheduler::WAIT_RESULT_NONE, Ordering::Release);
        if value != crate::scheduler::WAIT_RESULT_NONE {
            unsafe { *(frame_rsp as *mut u64) = value; }
        }
    }
}
