# Scheduler Invariants

This document formalizes the invariants audited for scheduler/context/IPI/wait
stability. Each invariant names its enforcement points and the regression tests
that must remain green. An invariant is only considered verified when its code
paths and tests agree; test existence alone is not evidence.

## S1 — Thread state and run-queue ownership

- A `Ready` thread is present exactly once in the priority run queue of its
  `Kthread::cpu`.
- If a per-priority run queue is full, the `Ready` thread is marked
  `run_queue_deferred` (never dropped); it is absent from the queue, and the
  scheduler forces the global priority scan until it is dispatched.
- A non-`Ready` thread is present in no run queue and is never marked
  deferred. `validate_runqueue_invariants` checks both states.
- `BOOT_TID` and idle threads are never enqueued.
- `Running` means the thread is installed as the live context of exactly one
  CPU (`KPRCB.current_thread`/`current_pid` agree with `Scheduler::current_tid`
  and `Kthread::cpu`).

Enforced by: `Scheduler::validate_runqueue_invariants`,
`enqueue_to_cpu_run_queue` deduplication, `make_thread_ready`,
`remove_from_run_queue`, `Scheduler::consistency_check`.
Tests: `scheduler/tests/*`, `validate_runqueue_invariants`, ready-guard stats.

## S2 — Single execution (no thread on two CPUs)

- A candidate whose pointer is the live `KPRCB.current_thread` of another CPU
  is never committed (I-RUNREADY).
- Before publishing `Ready`, the switching CPU has saved the thread's live
  `rsp` or removed it from its queue and consumed any yield intent.
- Post-commit owner checks must remain at zero
  (`READY_WHILE_RUNNING`, `STALE_RSP_DISPATCH`, `STACK_OWNERSHIP_CONFLICT`).

Enforced by: `candidate_owned_elsewhere`, `note_dispatch_owner_check`,
`save_live_rsp_checked`, `schedule_with_handoff` selection/commit sequence.
Tests: `n474_*`, `n476_*`, `phase13_*`, SMP stress tests.

## S3 — Terminal state is terminal

- `Terminated` threads are never transitioned back to `Ready`/`Running` by a
  late wake, timer expiry, enqueue or IPI.
- Process/thread slot and Object Manager references are reclaimed only after
  the context has stopped executing (`execution_stopped`) and the current CPU
  is no longer using the kernel stack.
- PID/TID reuse and ABA are prevented by generation/epoch checks or by waiting
  for quiescent reclamation. `next_pid`/`next_tid` refuse allocation at `u32::MAX`
  instead of wrapping to 0/reusing ids.
- `kill_pid` refuses the real NeoInit PID recorded at hand-off (not merely the
  historical constant PID 1, which kernel workers may occupy).

Enforced by: `make_thread_ready`, lifecycle teardown/reap, stack quiescence
registry, session generations, wait generations. Tests: `scheduler/tests`,
`kwait` ABA tests, lifecycle teardown tests, SMP8 campaigns.

## S4 — Stack ownership and safe reclaim

- Every kernel stack has one live owner; a stack is never freed while a CPU is
  still switching away from it (`switch_out_clear_at` after `mov rsp`).
- User stacks are owned per process, have guard pages, and are reclaimed only
  after the owning thread is quiescent and sanitized on reuse.
- Kernel heap and page-table frames have explicit ownership; double free is
  rejected fail-closed.

Enforced by: `scheduler/stack.rs`, `user_stack.rs`, `arch/x64/paging.rs`,
`vmm.rs`. Tests: stack canary/ownership tests, user stack reclaim tests,
`address_space_destroy_reclaims_all_frames`.

## S5 — Dispatch frames and Ring boundary

- A user thread may be published `Ready` only with a valid Ring-3 frame
  (`cs & 3 == 3`), except genuine kernel/idle threads that run in Ring 0 by
  design.
- A user thread interrupted inside a syscall (Ring 0) must be deferred to its
  syscall-return path, which saves the real Ring-3 frame.
- `iretq` frames are validated (RIP/CS/SS/RFLAGS/RSP on the owned kernel stack)
  before dispatch.
- All custom ASM entry stubs clear DF before Rust; syscall/sysret gates and TSS
  RSP0 stay synchronized with the current thread's kernel stack.
- IRQL/IF are restored from the per-raise token; no lock is held across a
  preemption point unless the lock is IRQ-safe/preempt-disabled.

Enforced by: `ring0_publish_is_dispatchable`, `frame_is_ring3`,
`accept_non_ring3_dispatch`, `syscall_try_resched`, `gdt::prepare_ring3_return`,
`diag::iretq::audit`, `hal/x64/irql.rs`, ASM stubs. Tests: `n474_*`,
`n476_*`, `irql_*`, Ring3 isolation tests.

## S6 — Wait publication and wake protocol

- A blocking wait publishes `Blocked { waiting_for }` under `SCHEDULER`,
  together with a fresh `wait_generation` and (if finite) its deadline entry.
- A wake transitions only a `Blocked` waiter whose `waiting_for` matches; it
  clears `waiting_for`, cancels the exact-generation deadline, clears timeout
  state, and enqueues the thread exactly once.
- Every wait has exactly one terminal transition (`Blocked -> Ready`): real
  wake or timeout. A timed-out waiter cannot satisfy a later wait generation.
- Check-after-publish protocols (pipes, sockets, events, timers, semaphores)
  close the lost-wakeup window: after publishing `Blocked`, re-check readiness
  and self-wake if readiness was already true.
- Destroyed dispatcher objects abort blocked waiters with a staged error result
  (never park forever and never synthesize success). Semaphore/timer/pipe/socket
  public ids are monotonic and never reused across slot reuse. Aborts/normal
  socket wakes use an allocation-free deferred ring when the scheduler lock is
  already held (process teardown); entries are coalesced per magic and the ring
  never drops obligations. If the fixed ring saturates, the drain path runs a
  full blocked-waiter reconciliation against lock-free/ordered object liveness
  tables, so every destroyed-object obligation is still delivered. The queue
  is drained by `schedule()` and the timer tick.
- A blocked syscall must never return to Ring 3 as the running thread; the
  syscall-return path must switch to a runnable thread or this CPU's idle.

Enforced by: `kwait::kwait_block_with_deadline_status`,
`wake_waiters_n_locked`, `deadline_tick*`, `scheduler/wake.rs`,
`object/pipe.rs`, `object/semaphore.rs`, `object/timer.rs`,
`syscall/resched.rs`. Tests: `kwait_*`, `apc_*`, `pipe_*`, `timer_*`,
`scheduler/tests/regressions.rs`.

## S7 — Scheduler/core SMP crossing

- `Scheduler` is global; per-CPU state is in KPRCB (GS-relative) and run queues
  are per-CPU. Any global-state mutation or thread migration happens under the
  scheduler lock with interrupts disabled/IRQL >= DISPATCH.
- A remote enqueue/wake/migration sends `IPI_RESCHEDULE` to the destination.
- Work stealing removes from the victim queue and installs into the thief
  queue atomically with `Kthread::cpu` update; victim/thief queues are locked
  in canonical address order.
- `on_timer_tick` never publishes a non-dispatchable frame; time-slice expiry
  rehomes the thread to the CPU that ran it before enqueueing.
- Aging runs on real time, not N times faster with N CPUs: the global aging
  tick counter advances only on the BSP, while every CPU measures its own
  timeslice/accounting from its local timer tick. A boost is applied at most
  once per starvation window and restored on real dispatch.

Enforced by: `schedule.rs`, `smp.rs`, `aging.rs`, `queue.rs`,
`syscall/resched.rs`, `arch/x64/idt/mod.rs`, IPI code.
Tests: `scheduler/tests/*`, aging/priority tests, `ipi_*`, `tlb_*`.

## S8 — IPI/TLB generations and cancellation

- Each cross-CPU function call and TLB shootdown owns a request slot and a
  monotonically increasing generation; payload fields are immutable while
  active.
- Call-function slot publication/claim/ACK/cancellation is serialized by a
  per-slot IRQ-safe mutex; only `ACTIVE`/`CANCELLED` are serviceable, so a late
  IPI from an older generation can never claim, execute or ACK a new request.
  A timed-out request is cancelled and waits for in-flight callbacks before
  reuse.
- Per-CPU ACKs are compared against the generation: a late ACK from an old
  request can never complete a new one.
- On timeout, the request is retracted/cancelled; pending targets observe
  cancellation and never invoke stale payloads, and any callback already
  started is drained before the caller returns/error-frees its argument.
- TLB shootdown local invalidation always runs, preserves caller IF/IRQL,
  services inbound shootdowns inline when waiting with IF=0, and never
  re-enables interrupts to wait. Waiting for SPLIT_LOCK also services inbound
  shootdowns so a lock spinner cannot block the shooter it is waiting for.
- LAPIC ICR writes are serialized per CPU, wait boundedly for delivery-status
  clear before programming the destination and while IF is masked, and report
  delivery timeouts. TLB/call-function cancellation waits for in-flight
  handlers within a bounded TSC budget; a wedged TLB slot is poisoned and never
  reused, while a call-function callback that cannot quiesce fails explicitly
  instead of freeing payload memory still in use.
- A shootdown failure quarantines frames instead of freeing them; pending
  free-drop is fail-closed and observable. Rollback matches ignore hardware
  Accessed/Dirty bits but reject concurrent mapping changes, preserving A/D on
  present restore and clearing them on non-present restore.

Enforced by: `arch/x64/ipi.rs`, `arch/x64/paging.rs`, `arch/x64/vmm.rs`.
Tests: `ipi_call_function_*`, `ipi_tlb_shootdown_*`, `tlb_local_*`,
`split_2mb_page_serialized_smp`, `address_space_destroy_reclaims_all_frames`.

## S9 — IRQL, interrupt and lock discipline

- IRQL is a per-CPU software priority 0..=15: PASSIVE=0, APC=1, DISPATCH=2,
  DIRQL=3..=11, PROFILE=12, CLOCK=13, IPI=14, HIGH=15.
- Raising to >= DISPATCH disables IF before publishing the new IRQL; lowering
  restores both IRQL and IF from the caller token. APC and PASSIVE keep IF.
- IRQ handlers run at their level (CLOCK/IPI/DIRQL/HIGH) and never block on a
  lock that interruptible code can hold on the same CPU; IRQ-reachable locks
  are `IrqMutex`, `IfMutex`, or acquired with `try_lock` in IRQ paths.
- IRQL >= DISPATCH is enforced for spinlocks/PreemptMutex semantics; no
  sleeping/allocating blocking operation runs in IRQ context.
- Lock ordering is documented and enforced: `SCHEDULER -> WAIT_DEADLINES`,
  `SCHEDULER -> TIMER_MANAGER/SEMAPHORE_MANAGER`, `OB_TABLE -> OB_SECURITY`,
  run-queue locks by ascending CPU index, and VFS/SCHEDULER-adjacent locks
  never inverted (the drive-handle check runs before acquiring VFS, not under
  it). Locks reachable from the timer IRQ/reaper (`ZOMBIE_QUEUE`, `OB_TABLE`,
  `OB_SECURITY`, `OB_NAMESPACE`, pipe/semaphore/timer managers) are IRQ-safe,
  and `drive_has_open_handles` masks interrupts around `SCHEDULER`.
- Timeouts are bounded progress safeguards, never a substitute for fixing a
  synchronization failure.

Enforced by: `hal/x64/irql.rs`, IDT handlers, `scripts/check-irq-locks.sh`,
`kwait`/timer/scheduler lock paths. Tests: `irql_*`, `api_*`, `kwait_*`,
`timer_*`, `stress` runs.

## S10 — Memory ordering, ownership and test evidence

- Publication of a thread/queue/endpoint visible to another CPU uses Release
  publication and Acquire consumption (or a lock/fence providing equivalent
  ordering); no unsynchronized data race on shared scheduler/IPI/wait state.
- Stack, frame, object and slot ownership has one owner at a time; teardown
  waits for quiescence; unsafety comments state the invariants relied upon.
- Tests must fail on the defect they claim to cover; no tests disabled or
  weakened, no retries masking stalls, strict campaigns preserve all failure
  logs/diagnostics.

Enforced by: lock-protected scheduler/IPI/wait state, Release/Acquire pairs,
`paging.rs` ownership bitmaps, `testing.rs`, NeoDev strict mode and captured
HMP/register diagnostics.

## Verification status

Rounds and evidence are tracked in the final audit report and in the PR/issue
history. This file is updated whenever an invariant enforcement point changes.
