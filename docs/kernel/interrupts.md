# Interrupt Handling

Multi-level interrupt architecture with IRQL framework, I/O APIC routing, MSI-X, DPC engine, and IPI infrastructure.

## IRQL Framework

File: `src/hal/x64/irql.rs`. Per-CPU interrupt request level mechanism replacing raw `cli`/`sti`. Current IRQL is stored in KPRCB at `GS:0x016` (byte offset).

### IRQL Levels

| Level | Value | Description | Prevents |
| ------- | ------- | ------------- | ---------- |
| `PASSIVE` | 0 | Normal kernel and user code | Nothing |
| `APC` | 1 | Asynchronous procedure call delivery | APC delivery, page faults allowed |
| `DISPATCH` | 2 | DPC and scheduler | APC + page faults (INV-14: panic on #PF) |
| `DIRQL` | 3 | Device interrupt handler | All kernel-mode interrupts at same/lower level |
| `HIGH` | 15 | NMI / machine check | All interrupts |

### API

```rust
pub fn raise_irql(new_level: u8) -> u8;     // returns old IRQL
pub fn lower_irql(old_level: u8);            // restores previous IRQL
pub fn current_irql() -> u8;                 // reads current level
pub fn at_or_above_dispatch() -> bool;       // IRQL >= DISPATCH_LEVEL(2)
pub fn at_dispatch<F, R>(f: F) -> R;         // run closure at DISPATCH_LEVEL
```

`at_dispatch()` raises to DISPATCH, executes the closure, then restores:

```rust
at_dispatch(|| {
    // scheduler-critical section, IRQL >= DISPATCH
});
```

### IrqMutex

`IrqMutex<T>` wraps a `spin::Mutex<T>` with automatic IRQL management. Locking raises to DISPATCH_LEVEL; dropping the guard restores the previous level. Used for data structures shared between PASSIVE and DISPATCH contexts (e.g., work queues, scheduler globals, pipe buffers).

### IRQ lock safety (INV-3 / Rule 3.5.1)

An IRQ handler runs with interrupts disabled on the CPU it interrupted. It MUST
NOT block on a lock that interruptible (IF=1) code could be holding on that same
CPU — the interrupted code cannot run to release it, so the handler spins forever
and the CPU wedges. For every lock reachable from an IRQ handler (timer,
keyboard, serial, mouse, IPI, MSI, exceptions):

- Make the lock IRQ-safe at **all** sites — wrap non-IRQ acquisitions in
  `hal::without_interrupts`, use `IrqMutex` / `raise_irql(DISPATCH_LEVEL)`, or
  ensure the only callers already run with IF=0 (syscall gate).
- Or use `try_lock()` in the handler and skip when contended.
- `preempt_disable()` is **not** sufficient — it prevents descheduling, not
  interrupts.

See `docs/architecture/source-of-truth.md` (INV-3, Rule 3.5.1) and
`docs/investigation/console-irq-lock-freeze-2026-10-11.md`. CI enforces the
sanctioned-accessor rule with `scripts/check-irq-locks.sh` (add a rule there when
a new lock becomes IRQ-reachable).

### Invariant INV-14

A page fault occurring while IRQL >= DISPATCH_LEVEL triggers a `BUGCHECK(KI_EXCEPTION_ACCESS_VIOLATION)`. All pageable data must be accessed only at PASSIVE or APC level.

### Migrated Paths

- `src/scheduler/work_queue.rs` (work queue global lock)
- Scheduler global helpers (run queue operations)
- `src/fs/pipe.rs` (pipe buffer access from DISPATCH context)

## Timer Sources

The periodic tick does not depend on the I/O APIC IRQ0 route being backed by a
running PIT:

- **APIC timer (preferred)**: the local APIC LVT timer runs in periodic mode at
  1 kHz on vector 32. It is calibrated against the HPET when an ACPI HPET table
  exists; otherwise it is measured directly against PIT channel 2 through the
  HAL reference clock (`hal::timebase_measure_us`). The TSC is the last-resort
  fallback. The BSP enables its local APIC before interrupts are unmasked;
  every AP does it in its own bring-up.
- **PIT fallback**: only when the APIC timer cannot be initialised, channel 0 of
  the 8254 is programmed in mode 2 at the legacy 18.2 Hz rate and delivered
  through I/O APIC pin 2 / vector 32.

Do not assume that a machine without an ACPI HPET table has a running PIT:
firmware may leave channel 0 stopped. The kernel programs it explicitly only as
a fallback. Once the active source is known, the HAL clock rate
(`get_tick_rate()`) must match it, or `uptime` is scaled by the wrong factor.

## I/O APIC

File: `src/interrupts/ioapic.rs`. Detected via MADT (ACPI Multiple APIC Description Table). Legacy PIC is masked and disabled during initialization.

Register access uses the IOREGSEL/IOWIN window; a `fence(Ordering::SeqCst)` orders the select write before the window access. Migration of this MMIO access to `hal::mmio` is tracked in #428.

### ISA IRQ Routing

| ISA IRQ | Device | Vector | I/O APIC Pin |
| --------- | -------- | -------- | ------------- |
| 0 | HPET / PIT timer | 32 | 2 |
| 1 | PS/2 keyboard | 33 | 1 |
| 4 | Serial port (COM1) | 36 | 4 |
| 12 | PS/2 mouse | 44 | 12 |

### API

```rust
pub fn init();                          // Parse MADT, disable PIC, route ISA IRQs
pub fn is_active() -> bool;             // I/O APIC initialized?
pub fn mask_irq(irq: u8);              // Mask a specific IRQ
pub fn unmask_irq(irq: u8);            // Unmask a specific IRQ
pub fn ioapic_addr() -> u64;           // MMIO base address of I/O APIC
pub fn ioapic_pin_count() -> u8;       // Number of redirection entries
```

MADT parsing in HPET module: `find_ioapic()` locates the I/O APIC structure; `get_isa_overrides()` returns ISA interrupt override entries.

## MSI-X

File: `src/interrupts/msi.rs`. Per-entry MSI-X table programming for PCI devices.

### Capability Detection

| Capability ID | Type |
| -------------- | ------ |
| 0x05 | MSI (Message Signaled Interrupts) |
| 0x11 | MSI-X (MSI with extended table) |

### API

```rust
pub fn configure_msix_entry(
    bus: u8, dev: u8, func: u8,
    entry_index: u16,
    vector: u8,
);  // Program single MSI-X table entry

pub fn configure_msix_entries(
    bus: u8, dev: u8, func: u8,
    num_entries: u16,
    handler: fn(),
);  // Batch setup with auto-vector allocation
```

Each MSI-X table entry is 16 bytes: message address (64-bit), message data (32-bit), vector control (16-bit) + reserved. `configure_msix_entry` maps the MSI-X BAR, writes the table entry, and sets the function's MSI-X enable bit in the PCI capability register. The table is device MMIO: entry writes use `write_volatile` (fixed in #421); migration to `hal::mmio` is tracked in #430.

## DPC Engine

File: `src/dpc/mod.rs`. Deferred Procedure Calls for dispatching work at DISPATCH_LEVEL.

### Per-CPU Queues

128-entry SPSC (single-producer, single-consumer) ring buffer stored in `DPC_QUEUES[16]` (16 CPUs). Not stored in KPRCB to keep it within the 4096-byte limit.

```rust
pub fn insert_queue_dpc(fn_ptr: fn(ctx: u64), ctx: u64);
    // Producer (runs at DIRQL with interrupts off): SPSC push, no locks
pub fn dpc_dispatch_pending();
    // Consumer (runs at DISPATCH_LEVEL): drain queue
```

### Nesting Protection

`MAX_DPC_DEPTH = 10` prevents infinite recursion when DPCs enqueue other DPCs. Once depth is exceeded, further DPC dispatch is deferred to the next timer tick.

### Integration Points

- **Timer ISR exit** (`src/arch/x64/idt/mod.rs`): `dpc_dispatch_pending()` called after timer interrupt handler completes
- **Syscall return** (`clear_need_resched`): flush pending DPCs before returning to user mode

### Tests

| Test | Description |
| ------ | ------------- |
| enqueue_dispatch | Single DPC enqueue and dispatch |
| irq_transition | IRQL transitions during DPC lifecycle |
| nesting_depth | Recursive DPC nesting limit enforcement |
| fifo_order | DPCs dispatched in FIFO order |
| stress_100_irqs | 100 IRQ injections with DPC dispatch |

## IPI Infrastructure

File: `src/arch/x64/ipi.rs`. Inter-processor interrupts via Local APIC ICR.

### IPI Vectors

| Vector | Name | Protocol | Description |
| -------- | ------ | ---------- | ------------- |
| 0xF0 | `IPI_RESCHEDULE` | Fire-and-forget | Sets per-CPU `need_resched` flag on target |
| 0xF1 | `IPI_TLB_SHOOTDOWN` | ACK protocol | Synchronous TLB invalidation on target CPUs |
| 0xF2 | `IPI_CALL_FUNCTION` | ACK protocol | Execute arbitrary function on remote CPUs |

### TLB Shootdown

```rust
pub fn tlb_shootdown(start: u64, end: u64, target_mask: u64);
```

Each logical CPU owns a `TlbShootdownPayload` slot (`start`, `end`,
`target_mask`, generation `seq`, and `ack_seq[CPU]`). The sender publishes the
page range under an odd/even seqlock generation, sends `IPI_TLB_SHOOTDOWN` to
the target mask, and waits for each target CPU's own `ack_seq` to reach that
generation. Target CPUs execute `invlpg` per page and ACK only the generation
whose range they read; a late ACK from an earlier request can never satisfy a
newer one. A timeout returns `Err(())` and the caller quarantines frames until a
later successful invalidate rather than freeing them silently.

### Online CPU Accounting

`init_smp_with_ids()` waits for `AP_READY_COUNT` to reach the number of enabled
APs advertised by the MADT (or at least one when the MADT is unavailable), with
a bounded timeout so a missing AP does not hang boot. Each AP calls
`cpu_local::mark_cpu_online()` only after its GDT/IDT/PML4/idle/APIC setup is
complete; `CPU_COUNT`/`TOTAL_CPUS` update monotonically (`fetch_max`), so late
APs are still included in the IPI and shootdown masks built from `cpu_count()`.

### Call Function

```rust
pub fn call_function_all(func: fn(u64), arg: u64, target_mask: u64);
```

Uses `CallFunctionPayload` with atomic func pointer and ack counter. Target CPUs execute the function, then ACK. Sender spins on completion.

### Scheduler Integration

`enqueue_to_cpu_run_queue()` sends `IPI_RESCHEDULE` to the target CPU to trigger a reschedule.

### EOI

All vectors >= 32: `ack_irq()` (in `src/hal/x64/irq.rs`) sends End-Of-Interrupt to the Local APIC. The IPI vectors (0xF0-0xF2) are below 32 but still go through the APIC; their ISR handlers call `ack_irq()` explicitly. `ack_irq` currently queries the IOAPIC/LAPIC state directly; removing that HAL → `interrupts`/`timers` dependency is tracked in #437.

## Source Files

| File | Responsibility |
| ------ | --------------- |
| `src/hal/x64/irql.rs` | IRQL raise/lower, current_irql, at_dispatch, IrqMutex |
| `src/interrupts/ioapic.rs` | I/O APIC init, mask/unmask, MADT parsing |
| `src/interrupts/msi.rs` | MSI-X entry programming, batch setup |
| `src/dpc/mod.rs` | Per-CPU DPC queues, dispatch engine |
| `src/arch/x64/ipi.rs` | IPI vectors, TLB shootdown, call function |
| `src/arch/x64/idt/mod.rs` | IDT setup, timer ISR, DPC dispatch hook |

## Watchdog NMI source (#997)

The watchdog is independent of the scheduler timer tick. HPET timer 1 is armed
as a one-shot 1 s comparator (re-armed by the NMI handler) and its legacy
IRQ8/GSI8 line is routed through the IOAPIC with NMI delivery mode to the BSP,
only once the APIC timer owns the periodic kernel tick
(`watchdog::init_nmi_source` / `ioapic::route_nmi_irq`). The NMI handler checks
the HPET timer-1 interrupt status (or the one-shot comparator having passed,
which covers emulated HPETs that do not latch `GEN_INT_STATUS`): if the last
timer tick pet is older than the timeout it dumps `CAUSE_WATCHDOG` and
triggers recovery/reset (up to three NMIs). A fresh tick means the NMI is
ignored as a watchdog heartbeat, never a false positive. If the platform
cannot arm timer 1 or route the NMI, the timer tick checks the previous pet
before updating it as a fallback.
