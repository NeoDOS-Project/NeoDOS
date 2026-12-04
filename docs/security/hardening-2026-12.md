# Security and concurrency hardening (pre-framebuffer)

Review performed before the Doom display work (#465). Read-only audit plus
fixes with kernel/Ring 3 tests.

## Fixed

| Finding | Fix | Evidence |
| --- | --- | --- |
| Locale tag from the Registry is user-writable and reached `Globalization\<tag>\<app>.nlt` without validation (path/`..` injection). | `libneodos::i18n::set_lang` canonicalizes with `libi18n::locale::Tag` and rejects overlong tags; `set_user_locale` validates before writing. | `USERLOCALE` probe rejects `../evil`; QEMU PASS |
| Cm key names could contain `\`, `/`, `.`/`..` or control bytes, confusing path-based ACLs. | `cm::security::valid_key_name` rejects them before create. | `cm_key_names_cannot_inject_paths` kernel test |
| SMP lost reschedule: the syscall-return path decided whether to reschedule from the **global** `NEED_RESCHED`, which another CPU may have consumed. | The per-CPU flag alone now triggers `syscall_try_resched`; the global is still cleared/processed. | QEMU 4/2 vCPU PASS |
| FPU/SIMD state was not switched; any userland using SSE kept another thread's XMM. | Per-Kthread FXSAVE area, CR0/CR4 setup, save/restore in timer/syscall/exception paths. | `fpu_fxsave_restore_roundtrip` + full suite |
| `neodev test` waited the full timeout after a panic or a hung guest. | Panic markers abort immediately; the stall detector ignores the netpump heartbeat and aborts after `NEODEV_STALL_SECS` (default 120 s). | NeoDev #65/#66 |
| `raise_irql`/`lower_irql` inferred the interrupt state from the per-CPU IRQL counter. The counter is not part of a thread context, so after a switch `lower_irql` could skip the STI and leave a kernel thread (netpump) spinning with IF=0; the timer never fired again. | `raise_irql` returns a token carrying whether that raise disabled interrupts; `lower_irql` restores exactly that state. The token travels on the caller's stack. | 1 vCPU reaches and passes the command/shell suites; QEMU 1/2/4 PASS |
| `NIC_REGISTRY` is a non-IRQ-safe spin lock. A holder could be descheduled; netpump then spun on the lock with preemption disabled and could never yield, so the holder never ran again on one CPU (TCP loopback probe). | `nic_registry()` guard disables preemption for the lock lifetime at every production acquisition site; the lock is released before preemption is re-enabled. | `TCPTEST` PASS at 1 vCPU |
| The timer's user/kernel preemption branches only honored `preempt_disable` through `on_timer_tick`, so a `yield_requested` set before entering a guarded section still forced a switch-out and stranded the lock holder. | Both branches check `preempt_disabled()`; `preempt_enable` is saturating so an early guard cannot underflow the counter. | 1 vCPU run stable across repeated boots |

## Residual risk

- No known 1-vCPU stall remains (#902). The matrix is closed with kernel
  1131 + command + shell PASS at 1, 2 and 4 vCPUs.
- FXSAVE covers x87/SSE, not AVX; `XSAVE` can be added later.
- FPU restore happens in Rust immediately before the RSP switch. The kernel is
  soft-float, so no compiler-emitted SSE sits between restore and `iretq`;
  this is an invariant to keep if the build changes.
- The audit is focused on the i18n/registry/context-switch surface touched by
  the Doom prerequisites, not a full red-team of every driver.
