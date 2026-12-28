# Test Framework

## Overview

In-kernel test harness. No external test runner required; the suite is compiled directly into the kernel image. Tests execute in kernel mode and can exercise all subsystems including privileged operations.

Two execution paths:

1. **Boot-time**: `test` shell command (built-in) calls `testing::run_all()` — prints PASS/FAIL per test, returns summary count.
2. **Automated**: `neodev test` boots QEMU headless with serial output, waits for test completion line, parses PASS/FAIL counts from serial console.

## Registration

Global test list in `src/testing.rs`. Each subsystem exports a `register_*_tests()` function (e.g., `register_neofs_tests()`). The central `testing::register_tests()` function calls all module registration functions to populate the static test array.

## Macro API

```rust
test_case!("my_test", {
    // test body
    test_eq!(a, b);
    test_ne!(a, b);
    test_true!(cond);
    test_fail!("message");
});
```

- `test_case!(name, { body })`: Registers a named test. Clean completion = PASS; an assertion returns `Err` = FAIL.
- `test_eq!(a, b)`: Asserts a == b; returns `Err` with both values on mismatch.
- `test_ne!(a, b)`: Asserts a != b; returns `Err` on equality.
- `test_true!(cond)`: Asserts condition is true.
- `test_fail!(msg)`: Always returns `Err` with the formatted message (for testing error paths).

## Execution

`testing::run_all()` iterates the global test array and runs each test in sequence with interrupts disabled (`hal::without_interrupts`), printing `TEST <name> ... PASS` or `FAIL: <reason>` to serial. It returns `(passed, failed)`. Tests signal failure by returning `Err(msg)` — there is no `catch_unwind`. The `test` built-in shell command prints a summary line: `TESTS: X total, Y passed, Z failed`.

`neodev test` waits for a regex match on the final summary line, then exits with code 0 if 0 failures, code 1 otherwise.

## Host tests (no kernel, no VM)

Pure libraries are tested on the host with ordinary `cargo test`:

```bash
cargo test --manifest-path libtrust/Cargo.toml --lib
cargo test --manifest-path libtls/Cargo.toml --lib
```

`libtrust`/`libtls` X.509 tests generate their PKI at test time with OpenSSL
and fixed validity dates (`tools/x509-fixtures`). No certificate is committed;
a missing `openssl` or a failed command is a test failure, never a skipped
test. The `Host tests` CI job runs the same two commands.

## Harness caveats

- **Disk image freshness.** Kernel tests mutate the NeoFS volume (mkdir/rmdir,
  unlink, rename, copy-on-write), and a panic can leave it inconsistent.
  Current NeoDev rebuilds the test hive and the NE2/ESP/GPT images from the
  build artifacts before every iteration, so `neodev test` always starts from
  the same pristine disk. With an older NeoDev (or `--keep-disk`) rebuild it
  yourself before measuring:

  ```bash
  neodev build --quick --image
  neodev test
  ```

  `neodev image --no-build` is **not** equivalent: it may package the stale
  NEM drivers in `data/nem_bin` (for example an old `rtc.nem` without
  `EVENT_RTC_WRITE`, which fails `ob_set_datetime_rtc_write_acks`). Rebuilding
  the drivers is part of the refresh.

  Expected result is all tests passing; any failure is a regression. The
  current release validation matrix covers SMP1, SMP2 and SMP4 (kernel,
  command and NeoShell suites).
- **1 vCPU / TCG timeout.** With a single vCPU under TCG the userland suites
  (cmdtest, the network probes and shtest) can take longer than 150 s. Use
  `neodev test --timeout 300`; otherwise the harness reaches the deadline while
  shtest is still starting and reports the shell suite as not run. A 2-vCPU run
  finishes in well under a minute.
- **Serial log growth.** `neodev test` writes `qemu_output.log` (gitignored). Very
  large logs (hundreds of MB) can destabilise the run; rotate/delete it if a run
  exits early.
- **Interactive input in automation.** QEMU `-monitor sendkey` delivery is
  intermittent; for keyboard E2E, use a persistent monitor connection with an
  `info status` warm-up and a short read timeout. See
  `docs/investigation/kbd-smp-queue-validation.md` (Phase 10).

## Full Suite Table

| Suite | --- | Description |
| ------- | --- | ------------- |
| NeoFS | --- | NeoFS v1 removed. NeoFS v2 tests via btree, freelist, snapshot, neodos_dir |
| NEM | — | v1/v2/v3 parsing, header validation, type decoding, ABI field extraction, category parsing, v3 relocations/symbols/sections |
| ELF | — | Header validation, segment loading, edge cases (empty, truncated, corrupted), PIE offset/relocation, address space validation |
| Event Bus | — | v2 queue ops, subscription filters, dynamic payload lifecycle, backpressure, priority dispatch, handler registration/unregistration |
| Driver State | — | 8-state lifecycle (`Loaded, Initialized, Registered, Bound, Active, Faulted, Unloaded, Unloading`), transition matrix validation, certification, error tracking |
| Object | — | ObObjectTable create/lookup/destroy, refcount management, close-auto-destroy, namespace path resolution |
| Page Cache | — | Hash map O(1) lookups, LRU doubly-linked list, create/peek/dirty/invalidate, capacity enforcement, stats, hit_rate, pending_writes |
| Syscall | — | SSDT dispatch routing, permission table enforcement, handler_close for file+pipe resources, A4.6 spawn/readdir integration |
| Input | — | Ring buffer operations, VT switching between consoles, independent queue isolation, framebuffer swap, input routing to active VT |
| Pipe | — | Alloc/free (all 16 slots), write/read data integrity, EOF detection, EPIPE on reader-drop, blocking semantics, fd table integration |
| Security | — | SID format validation, Token inheritance chain, ACL allow/deny evaluation, SeAccessCheck path coverage, admin bypass, SAM binary serialization |
| Isolation | — | X4 isolation: constants, bounds checking, alloc/free cycles, driver_id lookup, pointer validation, mode string formatting |
| Stress | — | Scheduler stress (1000 context switches), syscall storm, memory pressure, buddy allocator fragmentation, handle table exhaustion |
| URN | — | Parse all URI schemes (file://, device://, registry://, kobj://), resolve each scheme to Ob path, Ob frontend integration |
| Hot Reload | — | Resource tracking across reloads, registry persistence, state transition (Unloaded→Loaded→Unloaded), error code propagation |
| PS/2 Kbd Ref | — | Entrypoint validation, lifecycle (init→read→cleanup), key event generation, error handling for invalid scancodes |
| IRP | — | IRP alloc/free cycling, status transitions Pending→Completed/Error, error code propagation, queue FIFO/wraparound, callback dispatch ordering |
| ABI | — | Version negotiation (v6/v7), compatibility matrix, edge cases (min>max), warning generation |
| Slab | — | Per-size alloc/free (16B to 2KB), multi-page slab expansion, realloc fallback, memory reuse after free |
| Boot Loader | — | NEM driver scan, load, init, activate, unload lifecycle, category ordering (Boot→System→FileSystem→Input→Network) |
| Framebuffer Ref | — | Entrypoint validation, lifecycle (init→clear→pixel→scroll→cleanup), error handling for null params |
| Scheduler | — | Priority levels, time-slice accounting, round-robin fairness, aging boost after starvation threshold |
| Mmap | — | MmapRegion struct layout, flag combinations, address bounds validation, VMA add/remove from process address space |
| FSCK | — | Framework trait (`FsckTrait` check/repair). NeoFS v2: B-tree walk + CRC32 node verification, freelist coherency, superblock checksum, corrupt node detection, repair mode. FAT32: geometry validation, FAT chain/cross-link detection, orphan clustering + repair |
| UTF-8 | — | Validation: valid 1-4 byte sequences, overlong rejection, surrogate rejection, continuation byte errors |
| Work Queue | — | Push/pop ordering, FIFO semantics, empty queue behavior, overflow returns Err, high/low queue isolation, pending flag atomicity |
| IPI | — | Constants verification, TLB shootdown struct layout, call function struct layout, local-only mask, no-targets edge case |
| Per-CPU Slab | — | Alloc/free on AP CPUs, refill/drain batching threshold, scalability with CPU count |
| IRQL | — | Raise/lower transition, page fault invariant (IRQL <= APC_LEVEL), spinlock implicit raise to DISPATCH_LEVEL, nesting depth, preemption disabled at high IRQL |
| DPC | — | Enqueue/dispatch cycle, IRQ→DPC transition, nesting depth, callback ordering FIFO, stress test (100 enqueue) |
| KPRCB | — | Struct size assertion, slab cache count (0-3), run queue operations, init sequence, offset sanity (CPU field at correct offset) |
| IoStack | — | Partition offset passthrough, cache level routing, device read passthrough, offset accumulation across layers |
| ANSI | — | Color foreground/background escape sequences, cursor position (row/col), clear screen (erase display) |
| SMP | — | Constants (MAX_CPUS=8), trampoline size < 4 KB, BSP is CPU 0 invariant |
| PCI Enum | — | Bus 0 device scan, bus 1 empty (no secondary bus), bridge detection config space |
| Process/Thread | — | Kthread struct layout, ThreadState enum values, Eprocess constructor field initialization |
| Allocator | — | Box, Vec, String allocation/deallocation, capacity growth, zero-size allocation, aligned allocation |
| Sync | — | Atomic flags: NEED_RESCHED bit test/set/clear, cross-CPU visibility |
| Capability | — | Capability flag bit values, CapabilitySet construction, category defaults (kernel vs user), check/enforce logic, escalation rules |
| Keyboard | — | UTF-8 encoding from scancode, compose key sequences (e.g., dead keys), modifier combinations |
| IoStack | — | Partition offset passthrough, cache layer routing, device-level read, offset accumulation |
| Capability | — | Flag values, set operations, category defaults, check/enforce path, escalation detection |
| Allocator | — | Box/ Vec/String allocation, drop, resize, zero-size edge cases |

## Adding a New Test

1. Write `test_case!("my_test", { ... })` in the relevant module.
2. Create a `pub fn register_my_tests()` function in that module that invokes `test_case!` (macro registers at call site).
3. Add a call to `register_my_tests()` inside `testing::register_tests()` in `src/testing.rs`.
4. Build: `cargo build` in `neodos-kernel/`.
5. Run: `neodev test`.
6. Verify the new test appears in the PASS/FAIL output.

The test name appears in the serial log and `neodev test` output, making it easy to identify failures in CI or manual testing.

## HAL tests

- HAL tests are registered from `src/hal/tests.rs` (`register_hal_tests`).
- Tests that depend on x86_64 state use the `x64_` prefix (e.g.
  `x64_cr2_page_fault_addr`, `x64_msr_raw_safe_match`).
- Device-register MMIO has a smoke test, `hal_mmio_roundtrip`
  (`src/hal/mmio.rs`), which round-trips the `hal::mmio` helpers over normal
  mapped memory.
- Asm placement (HAL assembly confined to `src/hal/raw/`) is enforced by
  tooling/grep, not by a kernel test.

### Display resolution and no-GOP matrices

`neodev run --resolution <WxH|none|default>` and
`neodev test --resolution <WxH|none|default>` select the guest UEFI GOP mode
(QEMU VGA EDID / VirtualBox `VBoxInternal2/EfiGraphicsResolution`) or disable the
graphics device to exercise the serial fallback. `[vm] resolution` in
`neodev.toml` sets the same default. The boot-splash suite is validated at
1280×800, 1024×768, 1920×1080, 800×600 and 640×480, plus `none` (no GOP) and
verbose `boot.cfg`.

The dedicated NeoInit readiness E2E harness (#1146) boots the real image with
temporary `DefaultShell` overrides and checks the serial output for normal
hand-off, early exit, never-dismissing fallback, spawn failure, no-GOP and
verbose boot:

```text
cargo run --release --manifest-path tools/readiness-e2e/Cargo.toml -- \
    --config /tmp/opencode/neodev_qemu_smp2.toml
```

It builds the base artifacts once, regenerates the SYSTEM hive, fresh NEM
drivers and disk image per scenario, keeps logs under `target/readiness-e2e/`
and restores the production image afterwards.

## Release validation matrix

For releases, run the full build/image, the complete kernel suite plus Command
and NeoShell suites on SMP1, SMP2 and SMP4, and the static checks
(`check-deps`, `check-skills.sh`, `check-version.sh`, `check-irq-locks.sh`,
dead-code detector, ABI manifest and markdownlint). Record the real counts from
that run in the release notes; do not copy stale counts from older documents.
