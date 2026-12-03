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
| `neodev test` waited the full timeout after a panic. | Panic markers abort the wait immediately. | NeoDev #65 |

## Residual risk

- **1 vCPU**: userland still stops at a variable NeoInit probe (#902). The
  per-CPU resched fix and `LOCK_DIAG=false` reduced the failure surface, but
  the lost wakeup under a single CPU is not closed.
- FXSAVE covers x87/SSE, not AVX; `XSAVE` can be added later.
- FPU restore happens in Rust immediately before the RSP switch. The kernel is
  soft-float, so no compiler-emitted SSE sits between restore and `iretq`;
  this is an invariant to keep if the build changes.
- The audit is focused on the i18n/registry/context-switch surface touched by
  the Doom prerequisites, not a full red-team of every driver.
