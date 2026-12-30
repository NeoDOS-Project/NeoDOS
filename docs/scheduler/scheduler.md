# NeoDOS Scheduler

Source: `src/scheduler/schedule.rs`, `src/scheduler/mod.rs`,
`src/arch/x64/cpu_local.rs`. Priority-based preemptive scheduler with 4 levels,
per-CPU O(1) priority run queues (bitmap-selected), work stealing, aging, and
round-robin within each level; a global priority scan remains the fallback.

---

## Architecture Overview

The scheduler uses a **multi-tier** decision mechanism:

| Tier | Component | Purpose |
|------|-----------|---------|
| 1    | **Per-CPU priority run queue** | O(1) bitmap-selected dispatch of the highest-priority Ready thread |
| 2    | **Work stealing** | Drain a remote CPU's queue when the local queue is empty |
| 3    | **Global priority scan** | Fallback fair round-robin selection across all Ready threads |
| 4    | **Idle fallback** | Select this CPU's idle thread when no Ready thread exists |

```text
Thread wakes / created / unblocked / timeslice expiry
        |
        v
  enqueue into the owning CPU's priority sub-queue (dedup)
        |
        v
  schedule() called (timer IRQ, explicit yield, wakeup)
        |
        v
  try_dequeue_local()  → O(1) bitmap pick, highest priority first
        |
        v  (empty)
  try_work_steal()     → remote CPU priority queue
        |
        v  (empty)
  GLOBAL PRIORITY SCAN → fallback fairness by priority + round-robin
        |
        v  (no Ready threads)
   Idle fallback → this CPU's idle thread (PRIORITY_IDLE)
```

### Key invariant: the run queue is the fast dispatch path

The per-CPU priority run queue is the primary selection mechanism
(`try_dequeue_local`). Each CPU owns four priority sub-queues (64 entries each,
256 total) indexed by an `active_bitmap`; `pop()` picks the highest-priority
non-empty sub-queue in O(1) via `trailing_zeros`. Every entry is deduplicated
(`contains()`), and a thread re-homed to another CPU is removed from its old
queue.

To preserve fairness, a popped candidate whose priority is lower than the global
`highest_ready_priority()` (an O(CPUs) bitmap scan over all CPUs) is returned to
the queue and selection falls through to the global priority scan instead of
starving a higher-priority Ready thread (#382).

If a priority sub-queue is full (64 entries), `enqueue_to_cpu_run_queue` does
not drop the thread: it marks `Kthread::run_queue_deferred` and increments
`RUNQUEUE_OVERFLOW`. While any Ready thread is deferred, the scheduler skips
both queue fast paths and uses the global priority scan, preserving priority and
starvation guarantees under saturation. `validate_runqueue_invariants` accepts
a Ready deferred thread only with zero queue entries.

---

## Thread Lifecycle

### State transitions

```text
                 ┌─────────────────┐
                 │     READY       │
                 └────────┬────────┘
                          │ schedule() picks thread
                          ▼
                 ┌─────────────────┐
    timer tick → │    RUNNING      │ → syscall/kwait → BLOCKED
    (expiry)     │                 │
                 └────────┬────────┘
                          │ thread exit
                          ▼
                 ┌─────────────────┐
                 │   TERMINATED    │
                 └─────────────────┘

    BLOCKED → READY: wake_waiters() / wake_blocked_on_magic() + enqueue
```

### Finite waits (KWait deadlines, #283)

`kwait_block_with_deadline(reason, deadline_tsc)` publishes the thread `Blocked`
and registers `(magic, deadline_tsc)` in the deadline table inside the same
scheduler critical section (no SMP window where the tick can expire it with no
waiter, #920). The deadline table is swept from two places:

- the timer tick (BSP) via `deadline_tick_try`, which uses `try_lock` so a timer
  IRQ never blocks on the registry (INV-3 / rule 3.5.1); and
- the network pump (`net_tick`), which keeps socket deadlines serviced
  independently of the timer.

Expiry marks `Kthread::timed_out` and makes the waiter Ready through the same
enqueue path as `kwait_wake`; normal readiness clears the flag (a real wake
supersedes a timeout). Each wait operation carries a unique monotonic
`Kthread::wait_generation`; deadlines are keyed by
`(magic, tid, wait_generation, deadline)` so an expired deadline can never
terminate a later wait that reuses the same magic/tid. Lock order is
`SCHEDULER -> WAIT_DEADLINES`; the timer sweep uses `try_lock` for both and
re-registers an expired entry on contention instead of blocking in IRQ.
`ThreadJoin`/`ChildExit` completion is published only after the reaper confirms
`execution_stopped`, never merely after `Terminated` is set. Because blocking is published lazily — the handler
returns and `syscall_try_resched` switches away — the timeout result is written
into the saved Ring 3 `RAX` slot by `syscall_apply_wait_result` on the return
path (syscall, timer and exception dispatch). `sys_ob_wait` stages
`-ETIMEDOUT`; `sys_poll` and `sys_sleep_ex` keep `0`, their success/timeout
value. `WaitReason::Sleep { id }` carries the TID so concurrent sleepers have
distinct magics and do not expire each other.

### Thread creation flow

```text
spawn_kthread()          add_ring3_process()
    │                         │
    ├─ alloc_kthread_slot()   ├─ alloc_eprocess_slot()
    ├─ Box<AlignedKStack>()   ├─ alloc_kthread_slot()
    ├─ init_ring0_frame()     ├─ Kthread::new_ring3()
    ├─ Kthread{state:Ready}   ├─ init_ring3_frame()
    ├─ Eprocess::new_kernel() ├─ enqueue_to_cpu_run_queue()
    └─ (no run queue enqueue) └─ return PID
       Thread found by
       global priority scan
```

**Kernel threads** (`spawn_kthread_named`) are made `Ready` and enqueued in the
run queue of the current CPU, just like Ring 3 threads, so they use the O(1)
fast path. The boot thread (TID 0) is never enqueued; the global priority scan
remains the fairness backstop for threads not present in a per-CPU queue.

**Syscall-return dispatch of kernel workers.** `syscall_try_resched` must
dispatch a genuine non-idle Ring-0 kernel worker selected by
`schedule_with_handoff(true, true)` even when a Ready Ring-3 fallback exists.
Vetoing the worker behind that fallback starves `netpump`, `asyncio` and
`writeback` on a single CPU: userland services call `sys_yield` continuously,
so every syscall return picks Ring-3 again and the timer tick never gets a
chance to switch to the worker. TCP payload flush/retransmit timers
(`tcp_tick`) and async VFS completions then stall. The accepted worker runs
one turn, calls `yield_current_thread()` (the switch happens on the next timer
tick; the live Ring-0 frame is only published after the timer saves it, #338 /
Phase 13-A) and is re-enqueued at the tail, so queued Ring-3 threads keep
progressing. The explicit #355 idle hand-off remains the only way to dispatch
this CPU's idle through a Ring-3 return, and a user thread interrupted inside a
syscall (`is_kernel == false`) is still rejected.

**Lock release ordering.** `PreemptMutex` and `IrqMutex` guards release the
inner spin lock while preemption/interrupts are still disabled, then re-enable
them. The reverse order left a window where the lock was still held while
`preempt_disabled()` was false or IF was set; a timer tick could then switch the
worker out mid-unlock (or an IRQ could re-enter the lock), leaving the lock
locked forever.

**Ring 3 threads** (`add_ring3_process`) DO enqueue themselves. This sends an
`IPI_RESCHEDULE` to the target CPU on SMP systems. The IPI handler marks the
CPU for reschedule and, when the target is running its idle thread, publishes
the idle thread `Ready` with a zero slice so the next timer tick (<=1 ms)
takes the idle-preemption path instead of waiting for the 10-tick idle slice
to expire.

---

## Priority Levels

| Level | Constant               | Time Slice | Description                      |
|-------|------------------------|------------|----------------------------------|
| 0     | PRIORITY_HIGH          | 400 ticks  | Critical system processes        |
| 1     | PRIORITY_ABOVE_NORMAL  | 200 ticks  | Important user processes         |
| 2     | PRIORITY_NORMAL        | 100 ticks  | Default (new processes, boot)    |
| 3     | PRIORITY_IDLE          | 50 ticks   | Background, runs when idle       |

```rust
pub const PRIORITY_COUNT: u8 = 4;
pub const TIME_SLICES: [u16; 4] = [400, 200, 100, 50];
pub const IDLE_TIME_SLICE: u16 = 10;   // idle thread: brief CPU then yield
```

---

## Global Priority Scan

### `schedule()`

1. Increment `schedule_count` (diagnostic counter; the backstops are the global priority scan and aging — there is no periodic forced-idle rule)
2. **Run queue**: `try_dequeue_local()` → O(1) bitmap pick from this CPU's
   priority sub-queues, gated by `highest_ready_priority()` (#382)
3. **Work stealing**: `try_work_steal()` → steal from a remote CPU priority queue
4. **Global scan** (fallback): iterate priority levels HIGH → IDLE, round-robin within level
5. **Fallback**: dispatch this CPU's idle thread (`dispatch_idle`); panic only if no idle is available

The global scan iterates **all** TIDs (including boot/kernel TIDs), checking `state == Ready`
at each priority level. The idle thread (TID 1) has PRIORITY_IDLE and is naturally
skipped while any higher-priority thread is Ready.

### Round-robin

Within a priority level, the scan starts from `(current_tid + 1) % next_tid`
and wraps around. This gives natural round-robin fair scheduling across all
Ready threads at the same priority.

---

## Timer Tick

`on_timer_tick(current_rsp, interrupted_cs)` at each timer interrupt:

1. Increment `timer_ticks`
2. If current thread is Running:
   - Decrement `time_slice_remaining`
   - On expiry: emit `trace_sched_state!`, set `needs_resched`
3. Every `AGING_INTERVAL_TICKS` (500): run aging check

The expired thread transitions to Ready and is **re-enqueued** into the owning
CPU's priority run queue (`k.cpu` is re-homed to the running CPU first), so the
next `schedule()` picks it up on the fast path. Kernel/idle threads and threads
inside a preemption-disabled section keep the historical behaviour.

The global aging cadence increments only on the BSP; each CPU still performs its
own timeslice/accounting tick from its local timer and applies the shared aging
scan once per real interval rather than N times faster with N CPUs.

### #338: Ring-0 interruption must not publish a Ready dispatch frame

`interrupted_cs` is the CS of the frame the timer interrupted (`cs & 3 == 3`
means Ring 3). Timeslice expiry only transitions the thread to `Ready` when the
interrupted context was **Ring 3**. A user thread whose slice expires while it
is inside a syscall runs on its Ring-0 kernel stack (`cs == 0x08`); publishing
it `Ready` with that frame would make it permanently undispatchable, because
`schedule_with(require_ring3 = true)` rejects every non-Ring-3 frame. In that
case the thread keeps a fresh slice and stays `Running`; its syscall return path
captures the real Ring-3 frame and re-enqueues it.

Invariant:

```text
Ready + saved dispatch frame  =>  cs & 3 == 3   (for user threads)
```

The same gate is applied to the timer switch-out save block in `arch/x64/idt.rs`
(user-preempt branch): a non-Ring-3 frame is never published as a Ready dispatch
frame for a user thread. Kernel threads and idle threads (threads without a user
image: `Eprocess::user_slot == None`, or `is_idle`) are exempt — they run in
Ring 0 by design and are dispatched through their Ring-0 frame by
`schedule_with(require_ring3 = false)`. Exempting them by `pid == 0` would be
wrong: `spawn_kthread_named` gives kernel threads a real pid (e.g. `netpump`), so
keying on the pid starves them.

#### Issue #474: the kernel-preempt branch is not kernel-only

Issue #338 left the *kernel-preempt* branch of `timer_handler_inner` ungated, on the
assumption that only kernel threads reach it. A **user** thread interrupted while
in Ring 0 (`cs == 0x08`, inside a syscall) reaches it too. When it has
`yield_requested` set (`sys_yield` records the intent; a timer can land before
`syscall_try_resched` consumes it), the branch published the thread `Ready` with
a transient Ring-0 call frame. A later `mov rsp,next_rsp; pop 15; iretq` then read
arbitrary stack contents as RIP/CS and jumped to a wild address
(`INVALID_OPCODE rip=0x148` on SMP2). The gate is now applied there as well via
`schedule::ring0_publish_is_dispatchable(interrupted_cs, is_kernel_thread)`: a
user thread in Ring 0 is deferred to its syscall-return path (NEED_RESCHED),
while genuine kernel/idle threads keep the historical Ring-0 preemption.

See `docs/investigation/issue-474-smp2-ring0-invalid-opcode.md`.

---

## CPU Execution Accounting (Phase 15-A.1)

Every schedulable thread carries an **authoritative monotonic CPU execution
counter**, `Kthread.cpu_time`, maintained by `src/scheduler/accounting.rs`.
`neotop v0.2` divides the delta of that counter by the *actual* elapsed wall
time to obtain a real CPU percentage.

### Time unit and base

One accounting unit == one timer tick interval. Each CPU runs its own periodic
local-APIC timer at the same BSP-calibrated rate, so one interval of execution
on any CPU adds exactly one unit. The free-running base for the current CPU is
`KPRCB.timer_tick_count`, read via `this_cpu_timer_tick_count()`. The counter is
maintained **per thread**, so:

- Migration is free: a thread dispatched on CPU1 is re-armed against CPU1's
  counter and keeps the total accumulated on CPU0.
- There is no global accounting lock and no O(n) scan: the hot path is one
  addition on the current thread, under the scheduler lock the caller already
  holds.

### Accounting boundaries

| Boundary | Where | Effect |
|----------|-------|--------|
| Dispatch (switch-in) | `schedule_with` success (run queue, steal, global scan) | `mark_dispatch`: arm `cpu_time_base` |
| Timer tick (while Running) | `on_timer_tick` | `account_tick`: fold elapsed interval into `cpu_time` |
| Voluntary yield / block | next `account_tick` after re-dispatch | the in-flight interval is **not** charged (see below) |

A thread is only ever refreshed while it is the current thread of a CPU, so
`Running → Ready` and `Running → Blocked` cannot double-count: the switch-out
path stops the clock, and re-dispatch re-arms it. Idle threads
(`Kthread.is_idle`) are excluded at both boundaries, so idle CPU is never
attributed to the PID-0 process.

### Reading the counter

`accounting::cpu_time_now(k, owner)` resolves the counter as of "now" by folding
the in-flight interval without mutating the thread. The fold is taken against
the **owning CPU's** counter (each CPU's `KPRCB.timer_tick_count` has its own
origin), so a thread running on another CPU is accounted correctly and a
switched-out thread returns its stored value. This is what
`Scheduler::snapshot_into` uses; **process** CPU time is the sum of its threads'
resolved counters (there is no independent process counter to drift).

### Semantics

- The counter is **monotonic**: it never decreases.
- Process CPU% may exceed 100% on SMP: a process with threads on N CPUs can
  approach N×100%. It is never clamped.
- CPU% is an **interval-based** measurement; the first sample of a new interval
  (or a process that just appeared) has no meaningful delta and is reported N/A.
- `cpu_ticks` (the older per-thread field) is a *tick count*, not execution time,
  and is kept only for the `ThreadStatsEntry` ABI.

---

## Per-CPU Run Queues

```rust
pub struct CpuRunQueue {
    pub active_bitmap: AtomicU8,       // bit p set while sub-queue p is non-empty
    pub count: u16,                    // total entries across all four levels
    pub queues: [PrioritySubQueue; 4], // one ring buffer per priority level
}
// PrioritySubQueue: entries: [u32; RUNQUEUE_PRIO_CAP] (64), head_idx, tail_idx, count
```

- `push_priority(tid, prio)` → enqueue at `prio`; if that sub-queue is full it
  degrades to a *lower* level (never higher) so a Ready thread is never silently
  dropped. Returns false only when all four sub-queues are full.
- `pop() -> Option<u32>` → O(1): read `active_bitmap`, take
  `trailing_zeros()` (lowest index = highest priority) and dequeue from its head.

`read_active_bitmap(cpu)` reads a CPU's bitmap with **no spinlock**; it backs the
O(CPUs) `highest_ready_priority()` guard. When a thread is enqueued on a remote
CPU, `IPI_RESCHEDULE` (vector 0xF0) is sent.

### When threads enter the run queue

| Operation | Enqueues? | Reason |
|-----------|-----------|--------|
| `add_ring3_process` | Yes | New Ring 3 thread, needs discoverability + IPI |
| `add_thread_to_process` | Yes | Additional Ring 3 thread |
| `wake_waiters` | Yes | Unblocked thread, may be on remote CPU |
| `wake_blocked_on_magic` | Yes | KWait unblock, may be on remote CPU |
| `spawn_kthread_named` | Yes | Kernel thread becomes `Ready` via `make_thread_ready` and enters the current CPU's run queue; TID 0 is never enqueued and the global scan remains the fallback |
| `on_timer_tick` (expiry) | Yes | Re-enqueued into the owning CPU's level |

---

## Context Switch

### Timer ISR Assembly (`timer_handler_asm`)

```text
timer_handler_asm:
    push all 15 GPRs (rbp, r15, ..., rax)
    mov rdi, rsp                  // current_rsp = RSP after GPR pushes
    call timer_handler_inner      // returns new thread's RSP in RAX
    mov rsp, rax                  // switch to new thread's saved stack
    pop all 15 GPRs (reverse order)
    iretq
```

### `timer_handler_inner` (Rust)

1. Acquire `SCHEDULER` lock
2. `on_timer_tick()` → decrement time slice, check expiry, emit `trace_sched_state!` on expiry
3. Three-branch `should_preempt` check:
   - **Ring 3 (user mode)**: preempt if state == Ready (timeslice expired or yielded)
   - **Idle thread (TID = IDLE_TID = 1)**: preempt if state == Ready AND non-idle threads exist
   - **Ring 0 kernel thread (non-idle)**: preempt if state == Ready AND non-idle threads exist (kernel threads are not preempted on every tick — only when they have voluntarily yielded or their timeslice expired)
4. Each branch emits `trace_timer_irq!` with the decision code
5. If preempting: save `k.rsp = current_rsp`, call `schedule()`, update TSS.RSP0, emit `trace_cswitch!`
6. Update per-CPU current thread/PID/context switch count
7. Return new thread's `rsp` (or `current_rsp` if no switch)
8. Release lock

### Ring 0 vs Ring 3 context switch

| Thread type | Frame init function | iretq frame | Transition |
|-------------|---------------------|-------------|------------|
| Kernel (Ring 0) | `init_ring0_frame()` | 3 entries: RIP, CS=0x08, RFLAGS=0x202 | Ring 0→Ring 0 |
| User (Ring 3) | `init_ring3_frame()` | 5 entries: RIP, CS=0x1B, RFLAGS, RSP, SS=0x23 | Ring 0→Ring 3 |

---

## Kernel Threads (`spawn_kthread`)

Kernel threads are created with:

- A **heap-allocated stack** (`Box<AlignedKStack>` of 16 KB, 16-byte aligned)
- An EPROCESS marked as kernel (`Eprocess::new_kernel`)
- State `Ready`, published through `make_thread_ready` and enqueued in the
  per-CPU run queue like any other thread; the boot thread (TID 0) is never
  enqueued, and the global priority scan remains the fairness fallback
- Priority `PRIORITY_NORMAL` by default, overridable

The kernel stack is freed when the Kthread is dropped (via `kill_pid` or
`recycle_thread`), which drops the `Box<AlignedKStack>`.

### Deferred reclamation of terminated threads (#765)

A terminating thread cannot free the stack it is still running on.
`terminate_current` marks it `Terminated` and queues its TID in
`reap_pending`. The next `schedule()` call — which runs on another thread's
stack — calls `reap_terminated`, which frees the slot and stack only after
`kthread_current_cpu()` confirms that no CPU still has the Kthread as its live
`KPRCB.current_thread`. Threads still owned by a CPU stay queued for a later
safe point. This keeps the stack alive across the context switch without
leaking 16 KB per terminated thread.

### `netpump` — network kernel thread (RX pump)

```rust
pub fn spawn_net_kthread(entry: u64) -> Option<u32> {
    crate::hal::without_interrupts(|| {
        current_scheduler().lock()
            .spawn_kthread_named(entry, PRIORITY_NORMAL, "netpump")
    })
}
```

`netpump` is created during boot (in `main.rs`) after all kernel tests complete.
It runs `netpump_entry()` which loops:

```rust
pub fn netpump_entry() -> ! {
    loop {
        net_tick();                       // network_poll_all + arp_tick + tcp_tick
        yield_current_thread();
        for _ in 0..64 { core::hint::spin_loop(); }
    }
}
```

This is the Ring-0 data-plane worker. It is **not** the Ring 3 `netd` network
service (#362/#372), which the kernel Service Manager launches separately.
`yield_current_thread()` records `yield_requested` rather than switching
in-place; the next timer tick (<=1 ms) performs the switch-out and publishes
the saved Ring-0 frame. Because `tcp_tick()` only runs in `net_tick()`, the
worker must be dispatched promptly by the syscall-return path as well (see
"Syscall-return dispatch of kernel workers"): on a single CPU, preferring a
continuously runnable Ring-3 thread over it leaves TCP payloads buffered in
`send_buf` until probe timeouts expire, while `sys_yield` only polls RX.

**Scheduler lock protection**: `spawn_net_kthread` wraps the lock acquisition in
`without_interrupts`. This prevents a deadlock where the timer IRQ handler
(`timer_handler_inner`) tries to acquire the same `SCHEDULER` lock while the
boot code holds it. All other scheduler lock acquisitions in the codebase
follow this same pattern.

---

## Aging

Every 500 ticks, all Ready non-idle threads are scanned. Threads that have been
Ready for ≥ 5000 ticks get their priority boosted by one level (up to HIGH); the
boosted thread is removed from its run queue and re-enqueued at the new level.
This prevents low-priority starved threads from being permanently ignored.

---

## Work Stealing

`try_work_steal()` iterates all remote CPUs' run queues and steals one thread
into the local run queue. This balances load across CPUs when one CPU's queue
is empty and another has Ready threads.

---

## BSS Stack Corruption (investigated v0.49)

### Symptom

When the network kernel thread was first introduced, the static `NET_THREAD_STACK` ([u8; 16384])
caused a GPF at the `iretq` instruction (`0x400c811`) with error code `0xb17c`
(segment selector referencing the LDT). The CS value at `[sp-16]` of the initial
frame (written by `init_ring0_frame()`) was corrupted.

### Root cause hypothesis

The static array was placed in the kernel's BSS section (0x414e938−0x41f3d20)
by the linker, adjacent to mutable static variables such as `HPET_FS_PERIOD`,
`ACTIVE_TIMER`, and `WATCHDOG_*`. With LTO enabled (`lto = true`) and
`opt-level = 3`, the compiler/linker may have produced aliasing or off-by-one
placement of the stack array relative to adjacent 8-byte variables. The 34,000+
timer ticks during kernel self-tests wrote to timer and watchdog structures,
and one or more of these writes reached the stack area.

### Fix

Replaced the static array with a heap-allocated `Box<AlignedKStack>`, placing
kernel thread stacks at heap addresses (0x2400000 range) completely separate
from the BSS section.

### Recommendations for future investigation

- Build with `lto = false` temporarily and retest: if the GPF disappears, LTO
  is confirmed as the cause.
- Use `cargo careful` (cargo-careful) to detect undefined behavior in unsafe
  code that may trigger the corruption.
- Generate a linker map (`-C link-arg=-Map=kernel.map`) to visualize the exact
  layout of variables in the BSS section and detect potential overlaps.

---

## Process and Thread Model

### KTHREAD

Per-thread CPU context, kernel stack, and scheduling state.

### EPROCESS

Shared per-process resources: address space, handle table, heap, mmap, token.

### ThreadState

```rust
pub enum ThreadState { Ready, Running, Blocked { waiting_for: u64 }, Suspended, Terminated }
```

### Names (Phase 14-A)

`KTHREAD` and `EPROCESS` each carry a bounded, human-readable `KernelName`
(`[u8; NAME_MAX]` + length, `NAME_MAX = 32`). Names are **observability
metadata only**:

- PID/TID remain the authoritative numeric identity. Names never participate in
  scheduling, lookup, security decisions, or the user ABI; an absent/empty name
  leaves all existing behaviour unchanged.
- Ownership: the process name lives in `EPROCESS.name`; each thread's name lives
  in `KTHREAD.name`. The initial thread of a user process inherits the process
  name. For kernel threads the process is named `kernel`.
- Mutation: a name is written once during creation, before the object is
  published, and is immutable afterwards. Reading a name takes no lock
  (`Kthread::name()` / `Eprocess::name()`); no name-specific global lock exists.
- Bounded: storage is fixed-size. Over-long input is truncated at `NAME_MAX`
  bytes and non-ASCII bytes become `?`, so the stored value is always valid
  ASCII. No heap allocation is performed for names.
- Defaults: BSP idle `idle/0`; AP idle `idle/<cpu>` (`register_ap_idle`); boot
  thread `boot`; `spawn_kthread` `kthread`; spawned user processes take the
  executable basename (e.g. `neoshell`); the network kernel thread is `netpump`.

### Inspection Snapshot (Phase 14-B)

`Scheduler::snapshot_into(&mut ProcSnapshot)` (and the global
`kernel_snapshot_into`) produces a read-only, **scheduler-consistent** view of
the logical process/thread registry (`Scheduler.eprocesses` /
`Scheduler.kthreads`) — not the run queues.

- Data source: the live `Eprocess`/`Kthread` registries. A thread appears while
  it is a live registry object (`Ready`/`Running`/`Blocked`/`Suspended`/
  `Terminated`); a reaped object has already been removed from the registry and
  does not appear. `Terminated`-but-not-yet-reaped threads remain visible with
  `state == Terminated`.
- Snapshot model: bounded, owned copies — `ProcessSnapshot { pid, name,
  thread_count, cpu_time, committed_bytes, working_set_bytes }` and
  `ThreadSnapshot { tid, pid, name, state, cpu, idle, is_current, cpu_time }`.
  Names reuse `KernelName` (`NAME_MAX = 32`); no references into live objects and
  no heap allocation proportional to string length. The container is
  fixed-capacity (`MAX_SNAPSHOT_PROCESSES` / `MAX_SNAPSHOT_THREADS`) and sets
  `truncated` when the registry is larger. `cpu_time` is the Phase 15-A.1
  monotonic execution counter (see "CPU Execution Accounting" above); process
  `cpu_time` is the sum over its threads.
- Memory (MEM-PROC #274): `committed_bytes` = heap span
  (`heap_break - heap_base`) plus the sum of `mmap_regions.len`;
  `working_set_bytes` = mapped 4 KB heap pages × 4096, maintained per heap slot
  in `arch::x64::paging` at the single choke points `heap_alloc_page` /
  `heap_free_page` / `heap_free_range` (so demand-faulted pages are counted
  too). Idle processes report 0. Note: processes that do not grow their heap or
  map regions legitimately report `0` for both (many `.nxe` use static buffers);
  a process is only expected to show non-zero memory while it holds allocated
  heap/mmap.
- Consistency: all fields are copied while the global `SCHEDULER` mutex is held;
  the lock is released before the snapshot is formatted or printed (no console
  I/O under a lock). `KPRCB.current_thread` is written under the same mutex, so
  the CPU/ownership view is coherent with process/thread state. This is a
  *scheduler-consistent snapshot*, not a lock-free atomic read of every field.
- CPU semantics: for a `Running` thread, `cpu` is the `KPRCB.current_thread`
  owner (`is_current == true`); otherwise it is the scheduler's `Kthread.cpu`
  assignment.
- Ordering: processes by `pid`, threads by `tid` (deterministic).
- Lifecycle visibility: `created`/`ready`/`running`/`blocked`/`suspended`/
  `terminated` are exposed using the existing `ThreadState`; `zombie`/`reaped`
  objects do not appear. The snapshot never mutates scheduler state.

---

## SMP Integration

### Per-CPU Data (KPRCB)

Each CPU has a KPRCB at a fixed address, accessed via GS segment:

| Offset | Size | Field          |
|--------|------|----------------|
| 0x000  | 8    | current_thread |
| 0x008  | 8    | idle_thread    |
| 0x010  | 1    | need_resched   |
| 0x018  | 264  | run_queue      |
| 0x120  | 8    | exit_rsp       |
| 0x128  | 8    | exit_rip       |

### IPI Vectors

| Vector | Purpose            |
|--------|--------------------|
| 0xF0   | IPI_RESCHEDULE     |
| 0xF1   | IPI_TLB_SHOOTDOWN  |
| 0xF2   | IPI_CALL_FUNCTION  |

---

## API

| Function                          | Purpose                        |
|-----------------------------------|--------------------------------|
| `sched_set_process_priority(pid, priority)` | Change priority at runtime   |
| `sys_yield(RAX=1)`                | Voluntary yield                 |
| `spawn_kthread(entry, priority)`  | Create kernel thread (Ring 0)   |
| `add_ring3_process(...)`          | Create user thread (Ring 3)     |

---

## Tests

Current kernel tests cover:

- Priority scheduling (HIGH before IDLE)
- Round-robin within same priority
- Time-slice expiration and reschedule
- Aging boost after starvation
- Thread state transitions
- New process creation and cleanup

## v0.57.0 baseline

- `ONLINE_MASK` es la fuente de verdad operativa (no un contador contiguo):
  máscaras IPI/TLB, work stealing y scans usan el bitmap.
- `kill_pid` difiere recursos, notificaciones a waiters y Service Manager hasta
  que la víctima deja todas las CPUs (`Eprocess.kill_pending`); el reaper corre
  también desde el idle del BSP.
- `TIMER_MANAGER` y `SEMAPHORE_MANAGER` liberan sus locks antes de tocar
  `SCHEDULER` (`tick_collect`/`release_prepare` + `kwait_wake[_n]`) y están
  cubiertos por `lock_order`.
- `IPI_RESCHEDULE` marca `need_resched` y publica el idle `Ready` con slice 0
  para que el siguiente tick lo preemplace; el watchdog NMI no depende del tick.

## Related hardening invariants

- **SMP queue ownership and IPI generations.** Call-function slots are published,
  claimed, acknowledged and cancelled under a per-slot IRQ-safe mutex with
  monotonic generations, so a late IPI from an old request can never execute or
  acknowledge a newer one. TLB shootdown slots use the same generation/ACK
  discipline; timed-out requests are retracted and drained before reuse.
- **Waiting on destroyed objects.** Timers, semaphores, pipes and sockets use
  monotonic public ids (independent of reusable manager slots). Object
  destruction wakes blocked waiters with a staged error result (or a normal
  socket wake) via `abort_or_defer_wait`/`wake_or_defer_magic`, using an
  allocation-free deferred ring when the caller already holds the scheduler
  lock. The ring coalesces duplicate magics and, on saturation, reconciles all
  blocked waiters against authoritative liveness tables instead of dropping an
  obligation. Check-after-publish rechecks (including `None`/destroyed
  results) close the wait-readiness race for pipes and ObWait.
- **IRQ-safe locks and timers.** ZOMBIE_QUEUE, OB_TABLE, OB_SECURITY,
  OB_NAMESPACE, pipe, semaphore and timer managers are IRQ-safe; the timer ISR
  steps to DISPATCH before bounded per-CPU DPC dispatch and scheduler work, and
  context switches disarm the timer's IRQL guard instead of restoring the
  interrupted thread's token onto the incoming thread.
- **Context switch FPU/SIMD.** Timer, exception and syscall-return switches all
  save/restore the thread's FXSAVE area. Syscall returns also apply fresh
  timeslice/dispatch accounting (`account_dispatch`) on manual fallback paths.

See `docs/scheduler/invariants.md` for the full invariant list and checkpoints.
