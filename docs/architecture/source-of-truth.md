# NeoDOS Architecture Source of Truth v1.0

> **Governance document.** This file defines architectural invariants that must never be violated.
> If code contradicts this document, the code is wrong — not the document.
> Every rule uses MUST / MUST NOT / ONLY IF language. Violations are architectural regressions.

---

## 1. System Overview

NeoDOS is a monolithic x86_64 kernel with a driver isolation layer, preemptive priority scheduler,
IRP-based async I/O, and a user-mode process model (Ring 3). It runs on UEFI (OVMF) with
bootloader → kernel → NeoInit (PID 1) startup sequence.

- **Kernel image**: ELF64, loaded at `0x4000000`, identity-mapped.
- **User processes**: loads at `0x400000`, heap at `0x10000000`, mmap at `0x20000000`.
- **Drivers**: NEM format (`.nem`), loaded from NeoFS at boot or on demand.
- **NeoInit (PID 1)**: userland supervisor, started by kernel after boot.
- **Interrupts**: IOAPIC (MADT-detected) replacing legacy PIC, MSI-X for PCIe devices, APIC timer, INT 0x80 for syscalls. `ack_irq()` sends APIC EOI for all vectors when IOAPIC active, skipping PIC PIO EOI.
- **Command execution**: all interactive commands MUST run in Ring 3 as `.NXE`/`.BAT` user binaries. Ring 0 may only perform bootstrap, validation, loading, and kernel-internal maintenance; it MUST NOT host user-facing shell commands.
- **Virtual Terminals**: 4 VTs (VT0–VT3) with independent input queues, console state, and shadow buffers. Alt+F1–F4 switches between VTs. Each process has a `vt_num` inherited from its parent. See §11.

---

## 2. Core Invariants (HARD RULES)

**INV-1. NO CIRCULAR DEPENDENCIES BETWEEN SUBSYSTEMS.**
The dependency graph MUST be a DAG. The following couplings are hard-forbidden:

| Consumer | May NOT depend on |
| ---------- | ------------------- |
| Scheduler | VFS, block drivers, AHCI/ATA, filesystems, event bus dispatch |
| IRQ handler | `schedule()`, VFS, heap allocation, pipe operations |
| Block driver | Scheduler, filesystems, other block drivers |
| BlockDevice trait | Scheduler, VFS, filesystems |
| Console | Scheduler, filesystems, drivers |
| Frame allocator | Scheduler, filesystems, drivers, VFS |
| Memory/paging | Scheduler, filesystems, drivers, VFS |
| HAL | Any kernel subsystem except the architecture backend and the frame allocator |

**HAL boundary exceptions (explicit).** The HAL MAY depend on:

- `arch` — the architecture backend is the layer below the HAL.
- `memory` — `alloc_page`/`free_page` delegate to the physical frame allocator.

The remaining HAL → * outward dependencies are temporary debt tracked for
removal: HAL → `timers` (#436), HAL → `interrupts` (#437), HAL → `power`
(#438), and HAL → `drivers` in PCI tests (#426).

**INV-2. NO DYNAMIC ALLOCATION IN IRQ CONTEXT.**
IRQ handlers MUST NOT call `alloc`, `Box::new`, `Vec::push`, or any heap-allocating function.
Ring buffers and lock-free queues used in IRQ context MUST be pre-allocated at boot.

**INV-3. NO BLOCKING IN IRQ CONTEXT.**
An IRQ handler runs with interrupts disabled on the CPU it interrupted. It MUST NOT
block waiting for a lock that interruptible (interrupts-enabled) code could be holding
on that same CPU: a blocking acquire would spin forever, because the interrupted code
cannot run to release it, and the CPU is wedged. Concretely:

- **Rule 3.5.1 (IRQ lock safety).** Every lock reachable from an IRQ handler MUST be
  either (a) acquired IRQ-safe at *all* sites — wrapped in
  `crate::hal::without_interrupts`, held via `IrqMutex` / IRQL >= `DISPATCH_LEVEL`, or
  taken from another IRQ handler — or (b) acquired in the handler with `try_lock()` and
  skipped when contended.
- A lock that non-IRQ code takes with interrupts *enabled* MUST NOT be taken with a
  blocking acquire from an IRQ handler. If such a lock is needed in IRQ context, either
  make all non-IRQ acquisitions IRQ-safe or use `try_lock()` in the handler.
- IRQ handlers MUST NOT call `schedule()` and MUST NOT allocate (see INV-2).

> Worked example: the graphical-console cursor is drawn from the BSP timer IRQ
> (`console::cursor_timer_tick -> draw_cursor`). When `draw_cursor` used a blocking
> `graphics::RENDERER.lock()` while thread code held `RENDERER` with interrupts enabled
> (e.g. `console::scroll()`), the timer handler spun forever and froze the system. Fixed
> by `try_lock()` in the handler; see `docs/investigation/console-irq-lock-freeze-2026-10-11.md`.
>
> **Keyboard hotkeys** (`Alt+F1..F8` VT switch, `Ctrl+Alt+V` diagnostics) and
> the console/ANSI/VT state locks are likewise **never** acquired in IRQ context:
> the keyboard IRQ only enqueues work on the IRQ-safe work queue; the worker
> runs in normal context under the IRQ-safe console lock. `console::write_char`,
> `clear_screen`, VT switch and splash dismiss serialize console/ANSI/VT state
> and take `RENDERER` only after the console lock (lock order: console ->
> renderer); the timer cursor path remains atomics + `RENDERER.try_lock()`.
>
> **Panic/emergency path**: the panic handler disables interrupts, claims a
> single global panic owner (re-entrant/concurrent panics print one raw line and
> halt), enters `graphics::SplashState::Emergency` (normal console/serial output
> suppressed), and writes essential diagnostics through the lock-free raw COM1
> writer before any graphics attempt. It never calls `println!`, `SERIAL1.lock()`,
> `format!` or allocates. Framebuffer output is best-effort with `try_lock`
> only and is skipped until the framebuffer mapping was committed; crash dumps
> are written to the RAM buffer and raw serial regardless of framebuffer state.
> `Emergency` is terminal: `commit_mapping`, `finish_splash_dismiss` (CAS),
> `disable` and renderer readiness revalidation never overwrite it or draw after
> a transition. The panic path never triggers lazy scheduler initialization
> (`scheduler::is_initialized` / `try_lock_for_panic`), checks explicit
> crash-area readiness before writing the RAM dump, validates RSP/RBP/CR3/KPRCB
> and Kthread addresses by walking the active page tables, and every UART status
> poll is bounded so absent serial hardware cannot hang the kernel.
> Normal renderer users revalidate `ConsoleReady` + `RENDERER_READY` after
> acquiring the renderer lock.

**INV-4. NO SCHEDULER INVOCATION FROM RING 0 (KERNEL) EXCEPT EXPLICIT SITES.**
The scheduler is invoked at exactly these points:

- Syscall return (when `NEED_RESCHED` is set)
- Timer tick preempting Ring 3 (CS=0x1B)
- `sys_yield` from Ring 3
- `sys_exit` (final reschedule)
No Ring 0 code path MAY invoke `schedule()` outside the explicit sites above (there is no Ring 0 shell).

**INV-5. EVERY PHYSICAL FRAME HAS EXACTLY ONE OWNER AT ALL TIMES.**
Frame allocator hands out frames. A frame MUST NOT be mapped in two different page tables with
different identities unless explicitly coordinated (e.g., identity-mapped DMA buffer shared with
device). `free_frame()` MUST only be called by the owner.

**INV-6. EVERY PROCESS SLOT IS EITHER FREE OR VALID.**
No half-initialized slots. The scheduler recycles a slot only after `cleanup_terminated_process`
completes all resource freeing.

**INV-7. NO INTERRUPT-STACK EXECUTION OF SCHEDULER CODE.**
The scheduler, frame allocator, and slab allocator must never execute on the interrupt stack.
Only interrupt dispatch and IRQ handler bodies run on the interrupt stack.

**INV-8. KERNEL HEAP (0x02400000..0x03400000) MUST NOT BE IDENTITY-MAPPED AS USER-ACCESSIBLE.**
User processes must never be able to read or write kernel heap pages.

**INV-9. THE SYSCALL HANDLER IS THE ONLY GATE FROM RING 3 TO RING 0.**
No other interrupt or exception vector may transfer control from Ring 3 to Ring 0 with user-controlled
register state. The INT 0x80 handler is the sole entry point.

**INV-10. NeoInit (PID 1) MUST NEVER BE KILLED.**
`sched::kill_pid(1)` is refused (returns `false`); `pid == 0` is likewise refused. `sys_exit` from PID 1 is equivalent to kernel panic.

**INV-11. NO USER-FACING COMMANDS IN RING 0.**
There is no Ring 0 shell. All operator-facing commands MUST run in Ring 3.
All commands intended for operator interaction MUST be implemented as Ring 3 `.NXE`/`.BAT` binaries under `userbin/`
and launched via NeoInit / neoshell.

**INV-12. PROTECTED REGISTRY SUBTREES ARE ENFORCED AT Cm MUTATION POINTS.**
Cm keys are hive cells, not long-lived Ob objects, so object DACLs cannot protect
them. Every mutation API (`cm_create_key`, `cm_set_value`, `cm_delete_value`,
`cm_delete_key`, including their `ob_set_info` entry points) MUST authorize the
full key path, evaluate the DACL and mutate the cell **inside the same
`CM_MANAGER` critical section**. No unlock/relock between authorization and
mutation. The caller token is obtained before locking Cm. Deleting an ancestor
of a protected subtree is itself a protected mutation (deletion is recursive).

**INV-13. VFS FILE ACCESS USES NT DACLs, NOT UNIX MODE BITS.**
NeoFS entries carry a `security_id` (padding of the 128-byte `DirEntryV2`) that
references a persisted `SecurityDescriptor` (owner, group, DACL). Every file
access path (`ObOpen`, read/write, create, delete, rename, directory destroy and
traversal) MUST evaluate `SeAccessCheck` before acting. `security_id = 0` uses
the safe default descriptor; it is never a bypass. New files receive an owner
descriptor from the creating token.

**INV-15. PROCESS PUBLICATION IS FINALIZED AND AUTHORIZED.**
A process exists as `Initializing` with private kernel objects only; it MUST NOT be
inserted into `\Process\<pid>`, become visible as a usable object, or execute
before the final security token, argv, inherited standard streams and process
SecurityDescriptor are installed. `ProcessActivate` and `ObWait` MUST refuse an
`Initializing` target, MUST check the handle access mask AND revalidate the
current DACL through `ob_check_access`, and MAY activate only a finalized
`Suspended` process. Failed finalization/creation MUST roll back every acquired
resource and reference.

**INV-16. OB REFERENCES ARE RELEASED EXACTLY ONCE AT QUIESCENCE.**
Scheduler-owned process/thread Ob references are owned until the single
quiescent completion point (no CPU executes the pid and address-space teardown
succeeded). Teardown/recycle retries MUST be idempotent (`Option::take`-style
ownership transfer), MUST NOT remove/close refs twice, and MUST keep completion
objects alive while valid user handles remain open. `thread_count == 0` alone
is never process completion.

**INV-17. KWAIT DEADLINES ARE IRQ-SAFE AND BOUNDED.**
The deadline registry is fixed-size (no heap allocation in IRQ sweeps) and
acquired with IRQ-safe synchronization at non-IRQ sites. The timer-IRQ sweep
MUST use `try_lock` on scheduler then deadline registry and leave expired
entries queued when contended (no blocking, no reinsertion), preserving
generation ABA checks, exact cancellation and one terminal result per wait.
Deadlines of terminated/reclaimed threads are cancelled. Lock order is
`SCHEDULER -> WAIT_DEADLINES`.

**INV-18. CUSTOM ASM RUST ENTRY STUBS CLEAR DF.**
Every custom asm stub that calls Rust (timer, syscall, user-return, AP entry,
probe helpers) MUST execute `cld` before entering Rust: compiler_builtins
`memmove`/`memset` use `std`/`rep stos` assuming DF=0, and an IRQ taken while
DF=1 corrupts its own stack.

**INV-19. TLB SHOOTDOWN PRESERVES CALLER IF/IRQL.**
`tlb_shootdown` and cross-CPU wait loops MUST NOT forcibly enable interrupts
(`sti`) while the caller may hold `SCHEDULER`, `USER_MEMORY_LOCK` or any other
non-IRQ-safe lock. Concurrent senders with IF=0 service inbound shootdown
slots inline while spinning, and hardware/frame reclamation waits for the ACK
or times out fail-closed.

**INV-20. QUERY, THREAD AND USER CREATE ENFORCE LIVE AUTHORIZATION.**
Process/Thread queries require a handle with READ access and a live DACL grant;
reclaimed/terminated objects never report Ready. User `ObCreate` cannot populate
protected kernel namespace prefixes (`\Process`, `\Ob`, `\Device`, ...).
User `ObCreate(Thread)` publishes one authoritative Thread object with an
explicit owner/DACL only after its creator handle and distinct stack slice are
reserved; failures never leave a runnable orphan.

**INV-21. USER STACKS AND KERNEL STACKS HAVE EXPLICIT OWNERSHIP.**
Every process user stack is owned by a per-process `UserStackTable`
(`Free -> Reserved -> Active -> Releasing -> Free`) independent of
`thread_count`, with unique disjoint regions and a guard page; a region returns
to `Free` only after the reaper confirms thread quiescence and sanitizes its
pages. Kernel stacks are allocated without large stack temporaries, registered
in the lock-free live-stack registry while owned, and the kernel heap region is
reserved in the buddy allocator so physical frames cannot overlap live heap
objects.

**INV-22. SESSION TOKENS ARE BOUND TO A LIFETIME GENERATION.**
Authorization MUST validate a token's `session_generation` against the
lock-free per-slot `(generation, active)` record. Destroy, logoff and rebind
allocate a new monotonic generation (or clear the slot), so stale tokens and
inherited child tokens can never revalidate across session-id reuse. Lock
clears the published `Active` bit for the same still-bound incarnation (tokens
are denied while locked); Unlock re-authenticates the session user and may
restore `Active` only for that exact object/generation and unchanged state
epoch (so an in-flight authentication cannot undo a newer Lock), never for a
destroyed, logged-off or rebound one. Legacy unbound SYSTEM/session 0 and session 1 tokens
remain valid; all real sessions require `id >= 2` and an active matching
generation.

**INV-23. TIMER EXPIRATION USES A CONSUMABLE SIGNAL AND MONOTONIC DEADLINES.**
Timer expiry publishes a pending signal under `TIMER_MANAGER`; `ObWait(Timer)`
performs consume-or-block atomically under `SCHEDULER -> TIMER_MANAGER` (with
in-waiter deadline arming), and the timer IRQ uses non-blocking `try_lock` and
catches up from absolute monotonic deadlines on the next tick when contended
(no per-tick drift). `TimerCancel` acts only on Running timers and leaves an
already-expired one-shot signal latched until Start/free; Start clears stale
pending signals. Public timer ids never alias reused slots. A periodic expiry
wakes one waiter per consumable signal; an expired one-shot stays latched so
all queued waiters are released and later waiters still observe it until
Start/free.

**INV-24. PAGE-TABLE FRAMES ARE OWNED AND NEVER RECLAIMED EARLY.**
Page-table frames are allocated/freed by the VMM, registered in the lock-free
page-table ownership bitmap for panic validation, and only freed after
`PAGE_TABLE_LOCK` confirms the root is not installing or active; `install_root`
is serialized with root destruction. Mapping/split rollbacks MUST validate the
current entry (ignoring hardware Accessed/Dirty bits but rejecting concurrent
mapping changes) before restoring, retry remote shootdown for rollback, and
quarantine a table frame after an unconfirmed shootdown. Failed shoots never
clobber concurrent PTE changes.

**INV-25. REQUIRED GUEST MARKERS ARE LINE-ATOMIC.**
Required probe and suite completion markers are emitted in a single console
write on their own line (leading CRLF), so concurrent serial output cannot
prefix/torn them; NeoDev still requires whole-line exact markers and never
accepts prompt or partial text as success.

**INV-14. BOOT ABI IS SHARED, HEADER-VALIDATED AND VERSIONED SEPARATELY.**
`BootInfo`, `FramebufferInfo`, their constants and layout assertions MUST live
only in `libboot-abi`. `BootInfo` MUST start with the stable `BootHeader`
(magic, `BOOT_ABI_VERSION`, `BOOTINFO_STRUCT_SIZE`, informational release
version). The kernel entry MUST validate magic, boot ABI version and
`struct_size` from the raw header BEFORE forming a reference or reading any
other field; incompatible layouts MUST halt with a distinct diagnostic and MUST
NOT be interpreted as the current struct. The bootloader MUST validate the
kernel ELF `.neodos.boot` marker before jumping. The boot ABI version MUST be
bumped on incompatible layout changes and MUST remain independent from the
project release version (release mismatch is informational only).

---

## 3. Kernel Contract

### 3.1 Boot Sequence

The kernel boot sequence is a strict linear pipeline of phases:

```text
PHASE 0     Entry validation: read only BootHeader, verify magic/BOOT_ABI_VERSION/
            BOOTINFO_STRUCT_SIZE before reading any other BootInfo field
PHASE 1     Graphics init (preserve bootloader splash flag) + serial init, GDT, IDT (early exceptions)
PHASE 2     CPU structures: IDT, MSI, PIC remap, HPET/PIT/APIC timer
PHASE 2.3   PCIe ECAM: read MCFG, map MMIO as UC-, activate ECAM (after heap + pagetables)
PHASE 2.5   Memory init: UEFI map → buddy allocator, crash dump area
PHASE 2.75  Heap allocator: slab + linked_list fallback
PHASE 2.77  Security subsystem: admin/user tokens, SIDs, ACLs
PHASE 2.8   SMP: INIT-SIPI-SIPI, per-CPU KPRCB
PHASE 2.9   IPI: reschedule, TLB shootdown, call-function
PHASE 2.91  I/O APIC: detect from MADT, disable PIC, route ISA IRQs 0/1/4/12
PHASE 3     Custom page tables, demand paging (heap + mmap 4K)
PHASE 3.5   Boot storage (A0 scan: NVMe > AHCI > ATA PIO), GPT parse
PHASE 3.7   Block cache init, NeoFS mount
PHASE 3.8   VFS init, working directory
PHASE 3.80  Driver isolation region init (0x30000000)
PHASE 3.85  Boot driver loader (from C:\System\Drivers, dependency-sorted)
PHASE 3.87  ACPI power init: RSDP discovery → FADT parse → S5/reset register
PHASE 3.875 Keyboard Manager (NeoKBD) init: `kbd::kbd_init()` — loads layouts,
           creates `\Device\Keyboard`, registers event handler
PHASE 3.882 Service Manager init: load service definitions from Registry,
           create `\Service\` namespace, resolve dependencies
PHASE 3.883 Power Manager object init: creates `\System\PowerManager` Ob object
PHASE 4     NeoInit loader: the kernel ELF loader starts PID 1 from `C:\NeoDOS\System\neoinit.nxe`
```

**Rule 3.1.1**: Phases MUST execute in order. No phase may run before its predecessor completes.
**Rule 3.1.2**: If Phase 3 (storage) fails, the system MUST panic (no fallback).
**Rule 3.1.3**: If NeoInit fails to load, the system MUST panic.
**Rule 3.1.4**: Driver load failures in Phase 3.85 are non-fatal — the driver is marked `Faulted`
and boot continues.

### 3.2 Kernel Address Space Layout

| Region | Base | Size | Owner |
| -------- | ------ | ------ | ------- |
| Kernel image | 0x4000000 | ~1.2 MB | Kernel (read-only exec) |
| Kernel .rodata | 0x00100000 | ~1 MB | Kernel (read-only) |
| Kernel heap | 0x02400000 | 16 MB | Slab allocator (global) |
| User window | 0x400000 | 36 MB | User processes (code+stack) |
| User heap | 0x10000000 | 192 MB | Per-process 12 MB (demand paged) |
| NXL region | 0x1E000000 | 2 MB | Shared libraries |
| mmap region | 0x20000000 | 32 MB | Lower 16 MB per-process VMAs; upper 16 MB section views |
| Driver isolation | 0x30000000 | 16 MB | NEM drivers (per-slot) |

**Rule 3.2.1**: All regions MUST be registered in `MemoryLayout` at boot. Overlap detection
MUST panic.
**Rule 3.2.2**: The identity map covers 0..4 GiB. Any region added outside 4 GiB requires separate
page table management.
**Rule 3.2.3**: User-accessible PTEs may only exist in a process's private address-space root
and only for that process's own TEB, dynamic code/data range, user stack/thread stacks, heap
pages, mapped VMA pages and loaded NXL pages. The shared kernel root (`KERNEL_PML4`) maps the
kernel and device regions supervisor-only; it is never used to execute Ring 3 code. Driver
isolation is kernel-only.
User leaves MUST NOT carry the global bit.

### 3.3 Syscall Handler Integrity

**Rule 3.3.1**: `syscall_handler_asm` MUST save all callee-saved registers (RBX, R12–R15, RBP)
before dispatching to Rust code.
**Rule 3.3.2**: On `sys_exit` (RAX=0), the handler MUST NOT return through the normal dispatch —
it MUST jump to `exit_to_kernel` which restores `EXIT_RSP`/`EXIT_RIP` and callee-saved regs.
**Rule 3.3.3**: `validate_abi()` MUST be called at boot and panic if any syscall number is
unhandled or if error encoding is incorrect.
**Rule 3.3.4**: Return convention: `≥ 0` success, `< 0` error. This MUST NOT change.

---

## 4. Process Model Contract

### 4.1 Process States

```text
Ready ──→ Running ──→ Ready        (preemption / yield)
Running ──→ Blocked                (pipe read, IRP wait, waitpid)
Blocked ──→ Ready                  (wake event)
Running ──→ Terminated             (sys_exit / kill)
Terminated ──→ (recycled)          (waitpid or cleanup_terminated_process)
```

**Rule 4.1.1**: Only `Running` processes may be on a CPU.
**Rule 4.1.2**: `Terminated` processes hold no resources except their scheduler slot
and kernel stack. Those are freed in `cleanup_terminated_process`.
**Rule 4.1.3**: `Blocked` MUST store `waiting_for: u64` to identify the wake source.
**Rule 4.1.4 (Termination vs quiescence)**: `ThreadState::Terminated` means execution
termination was requested, not that the CPU has stopped executing the thread. A
remote-killed or exiting thread becomes join-complete only after the reaper
confirms no CPU is running it (`Kthread::execution_stopped == true`), at which
point ThreadJoin and ChildExit waiters are woken and the Service Manager is
notified. Thread/Process completion objects are released with `ob_close_object`
(not `ob_destroy_object`) by the scheduler so an outstanding waiter handle keeps
the object alive with its native PID/TID until the handle is closed.

### 4.2 Handle Table

**Rule 4.2.1**: fds 0 (stdin), 1 (stdout), 2 (stderr) are reserved and always present.
**Rule 4.2.2**: `HandleEntry::Closed` slots can be reused. `HandleTable` grows dynamically.
**Rule 4.2.3**: Pipe handles carry reference counts. `sys_close` on a pipe fd decrements refcount.
Pipe is freed when refcount reaches 0.
**Rule 4.2.4**: File handles carry `offset: u64` for independent per-fd read/write positioning.
**Rule 4.2.5**: `sys_exit` MUST iterate the handle table and release all resource types (pipes
decrement refcount, files closed, devices detached).

### 4.3 User Process Memory

**Rule 4.3.1**: Code/data is loaded into a dynamically sized, page-aligned
range inside `[USER_CODE_BASE, USER_STACK_BASE - span]`, where `span` is the
maximum `p_vaddr + p_memsz` of the ELF `PT_LOAD` segments (`elf::image_span`);
there is no fixed per-binary byte cap (only the user window and free memory
bound it). Each process gets a decoupled `USER_STACK_SIZE` (256 KiB) stack at
the top of the user window (`USER_STACK_BASE = 0x23C0000`,
`USER_STACK_TOP = 0x2400000`) with a non-present guard page at its base
(usable stack is `USER_STACK_SIZE - 4 KiB`). Additional thread stacks live in
the 1 MiB arena at `0x600000..0x700000`; dynamic code starts at
`USER_CODE_BASE = 0x700000`. The whole window `USER_BASE..USER_LIMIT` is
`0x400000..0x2400000`. Slot 0's fixed `0x400000..0x600000` range is reserved
for the legacy `0x41F000` arguments page and is never handed to a process;
slots 1..24 are logical process slots with per-slot dynamic geometry.
**Rule 4.3.1a**: `elf::load_elf` MUST receive a `LoadRegion` and MUST reject the image before
copying a byte when a `PT_LOAD` leaves the region, overlaps another segment, has
`vaddr == 0`/overflows, or declares `filesz > memsz`. `R_X86_64_RELATIVE` targets MUST fall
inside an already-validated segment. `addr_space` is optional extra validation, never the
reason a copy is safe.
**Rule 4.3.2**: Heap grows from `PROCESS_HEAP_BASE` via demand paging in the current process's
private root. `sys_brk` adjusts the break; `handle_heap_page_fault` MUST reject every fault
outside the current process's `heap_base..heap_break` (including other heap slots).
**Rule 4.3.3**: Process teardown MUST destroy the process's private address-space root via
`free_eprocess_resources` -> `destroy_address_space` after every CPU has left that root.
All owned user frames and private page-table pages are returned to the buddy allocator.
**Rule 4.3.4**: `sys_munmap` and `sys_brk` shrink free pages through `mmap_free_range` /
`heap_free_range` only after the range has been unmapped and the cross-CPU shootdown ACKed.
**Rule 4.3.5**: Every Ring 3 process has an independent PML4 root stored in its EPROCESS
(`address_space.root`). Context switches (timer, syscall, exception, initial handoff and return
to boot) MUST install the incoming thread's process root, or `KERNEL_PML4` for kernel/idle
threads, before any APC or user memory access. Each CPU records the root actually installed.
**Rule 4.3.6**: ELF/NXE loading MUST populate the target root explicitly (`load_elf_in_root`),
apply page permissions with NX on non-executable pages, reserve a guard page below the stack and
roll back the entire root on failure. Relocations crossing a page boundary MUST translate/copy
through both target pages (never a direct 8-byte write via the first physical alias).
The dynamic code range, user stack, heap, mmap, TEB and argument pages are private mappings. Explicit-root loads MUST
reject RWX segments and any 4 KiB page shared by W and X segments (`WxViolation`); the NXE/NXL
linker scripts keep R/RX/RW segments page-separated, and stack/TEB/heap/mmap/data pages are NX.
**Rule 4.3.7**: TLB shootdowns MUST be per-sender/generation-safe (a seqlock `seq` and
per-target `ack_seq`; a late ACK from an old generation never satisfies the new one), ACK per
target CPU, and frames MUST NOT return to the buddy allocator until the shootdown succeeds. A
timeout quarantines the frames for retry; the BSP idle loop retries quarantined shootdowns
periodically. The shootdown wait MUST preserve caller IF/IRQL (never force STI), service
inbound shootdown slots inline when waiting with IF=0, and use explicit cancellation with
bounded in-flight drain/poisoning rather than unbounded loops.
The VMM metadata locks (`ROOTS`, `PAGE_TABLE_LOCK`, `PENDING_FREES`,
`SECTION_MANAGER`, `FAULT_LOCK`) MUST be IRQ-safe (IF saved/restored on acquire/release) and
MUST NOT be held across a shootdown wait. `SPLIT_LOCK` serializes a split publication through
its shootdown/rollback transaction, so waiters for `SPLIT_LOCK` MUST service inbound TLB
shootdowns inline while spinning; no lock inversion may make a shooter wait on a CPU blocked
on `SPLIT_LOCK`. LAPIC ICR programming MUST be serialized per CPU with bounded
delivery-status waits and propagate send timeouts. Root creation/destruction, explicit-root
walks and kernel-PDE propagation MUST be serialized by `PAGE_TABLE_LOCK` (and the root
registry lock); failed teardown MUST retain the EPROCESS and retry. Demand-paging population
(heap, mmap, TEB, file-backed mmap) MUST re-check the existing PTE under `FAULT_LOCK` and
revalidate the VMA/heap range after mapping so concurrent faults or munmap/brk cannot
duplicate or leak a frame. Present->present kernel remaps and unmaps MUST propagate
shootdown failure (roll back for `map_kernel_page`/`unmap_kernel_page`/`split_kernel_2mb_page`,
quarantine frames for `release_owned_pages_in_root`), and local invalidation MUST only run
when the target root is the active root.
**Rule 4.3.8**: NXL libraries map immutable pages shared read-only into each process root;
writable segments (GOT, initialized data/BSS) are private initialized copies per process, and
the dependency closure is mapped before returning exports. Kernel templates live supervisor-only
in `KERNEL_PML4` (no `PTE_USER`), and a failed template load releases its owned frames, symbols
and registry slot. Data such as console state is never shared mutably between processes.
**Rule 4.3.9**: Syscall user-memory copies MUST validate ownership and effective permissions
(`PRESENT` + `USER_ACCESSIBLE` at every level, `WRITABLE` for writes) for every page of the
range including the final byte before copying, under `SCHEDULER -> USER_MEMORY_LOCK` and with
SMAP allow-windows. Output buffers are validated writable before side effects.
**Rule 4.3.10**: Section objects MUST own their shared backing frames (one allocation shared by
every view, mapped with `PTE_SW_SHARED`, freed once when the section is destroyed); views use
the section's `prot` (`WRITABLE` only for read/write sections) and reuse freed VA holes in
`SECTION_VIEW_BASE..+SECTION_VIEW_SIZE` rather than a monotonic cursor. Section objects carry a
creator/admin DACL and `SectionMapView`/`SectionUnmapView` MUST enforce both the handle's
granted access and the live DACL (RW maps require write). Each view records `owner_pid` and the
owning physical `root`, unmaps only through that explicit root (never the currently active
root), rejects unmapping by a different owner/root, and drops its metadata before
`destroy_address_space` frees the root. A sentinel id prevents a failed create from freeing a
live section slot 0.

---

## 5. Memory Ownership Rules

**Rule 5.1**: The frame allocator (`buddy.rs`) owns the free frame metadata (free lists + bitmap).
Allocated frames are owned by the allocator client until `free_frame` is called.

**Rule 5.2**: A frame allocated for a user process heap page is owned by that process. It is
freed ONLY by `heap_free_page` / `heap_free_range`, or by `destroy_address_space` during
process exit after the root is quiescent.

**Rule 5.3**: A frame allocated for an mmap page is owned by the process's VMA list entry.
It is freed ONLY by `mmap_free_range` / `sys_munmap`, or by `destroy_address_space` on exit.
Shared immutable NXL template pages are marked `PTE_SW_SHARED` and are never freed with a
process root.

**Rule 5.4**: Slab-allocated objects (`Box`, `Vec`, `String`) are owned by the allocating
subsystem. Cross-subsystem ownership transfer requires explicit documentation.

**Rule 5.5**: IRP structures are owned by the allocator (global pool `irp_alloc`/`irp_free`).
An IRP is live from `irp_alloc` through `irp_complete` and callback dispatch. After callback,
the IRP is freed and MUST NOT be accessed.

**Rule 5.6**: The kernel heap (`0x02400000..0x03400000`) is exclusively managed by
`SlabAllocator` (small objects) and `linked_list_allocator::LockedHeap` (large objects).
No other code may allocate from this region.

**Rule 5.7**: Driver isolation slots (`0x30000000` per slot) are owned by the isolation layer.
Each slot's memory is freed ONLY by `free_driver_slot` / `free_isolated_range`.

---

## 6. Scheduler & Execution Rules

### 6.1 Priority Model

| Level | Constant | Time Slice | Purpose |
| ------- | ---------- | ----------- | --------- |
| 0 | `PRIORITY_HIGH` | 400 ticks | System-critical processes |
| 1 | `PRIORITY_ABOVE_NORMAL` | 200 ticks | Important user processes |
| 2 | `PRIORITY_NORMAL` | 100 ticks | Default |
| 3 | `PRIORITY_IDLE` | 50 ticks | Background only |

**Rule 6.1.1**: `schedule()` scans HIGH → IDLE, round-robin within the same level.
**Rule 6.1.2**: A RUNNING process at a higher priority starves all lower levels.
**Rule 6.1.3**: Aging MUST boost priority of any Ready process not scheduled in ≥ 5000 ticks (`MAX_STARVATION_TICKS`).
**Rule 6.1.4 (Dispatch commit point)**: `schedule()` MUST NOT commit a candidate to
`Running`, nor update `Scheduler.current_tid` / KPRCB, until the candidate's saved
context has been validated as dispatchable for the caller's context. Callers that
return via `iretq` to Ring 3 (`syscall_try_resched`, timer user-preempt,
`exception_do_resched`) MUST use `schedule_with(require_ring3 = true)` and MUST only
commit candidates whose saved `CS` is Ring 3 (`CS & 3 == 3`). A non-dispatchable
candidate MUST be returned to its runqueue without any state mutation (contract:
`SELECT → VALIDATE FRAME → COMMIT → DISPATCH`).
**Rule 6.1.5 (Per-CPU current authority)**: On SMP, the authoritative identity of the
thread currently executing on a CPU is `KPRCB.current_thread` (per-CPU). The global
`Scheduler.current_tid` is bookkeeping only and MUST NOT be used as per-CPU identity.
**Rule 6.1.6 (KPRCB field width)**: Every write to a KPRCB field MUST use the exact
field width (`gs_write_u32` for `current_pid`, `gs_write_u8` for `idle` /
`need_resched` / `current_irql`, `gs_write_u64` for pointers/counters). A wider
store spills into the following byte fields and silently clears per-CPU state;
`this_cpu_set_current_pid` previously used a u64 store and cleared
`idle`/`need_resched`/`current_irql` on every context switch (F-01-A audit).
The HAL raw helpers `raw_gs_write_u8`/`raw_gs_write_u16` MUST issue a byte/word
store (`mov byte/word ptr gs:[...]`), never a 32-bit register store; otherwise
writing `need_resched` at offset 0x015 clears `current_irql`/padding and
`run_queue.active_bitmap` at 0x018.

### 6.2 Preemption

**Rule 6.2.1**: All threads in Ready state may be preempted on the next timer tick.
Ring 3 user threads are preempted on timeslice expiry. Ring 0 kernel threads are preempted
only when their state is Ready (after yield or timeslice expiry), not while Running.
The idle thread is preempted whenever any non-idle thread is Ready.
**Rule 6.2.2**: `timer_handler_inner` uses a three-branch preemption check: (a) Ring 3 user
thread — preempt if state==Ready; (b) Idle thread (IDLE_TID=1) — preempt if state==Ready
and non-idle threads exist; (c) Ring 0 kernel thread — preempt if state==Ready and non-idle
threads exist. Each branch saves RSP, calls `schedule()`, and updates TSS.RSP0 on switch.
Branch (c) is restricted to genuine kernel/idle threads: a **user** thread observed in Ring 0
is inside a syscall, its live RSP is not a dispatch frame, and it MUST be deferred to its
syscall-return path (`schedule::ring0_publish_is_dispatchable`, #474). Publishing it Ready
was the wild-`iretq` `INVALID_OPCODE` on SMP2.

### 6.3 Process Slot Management

**Rule 6.3.1**: Process and thread slots are allocated dynamically (there is no fixed `MAX_PROCESSES`); slot indices are reused and MUST NOT be treated as stable identity.
**Rule 6.3.2**: PIDs and TIDs are monotonically increasing and NEVER reused (`next_pid`/`next_tid`
only ever increment), which is what prevents stale-PID use-after-free. A per-slot `pid_gen` counter
is therefore NOT required today and is not implemented; if PID reuse is ever introduced, the slot
MUST gain a generation counter and the zombie queue / KPRCB identity checks MUST become
generation-tagged (#665, audit F-02-D).
**Rule 6.3.3**: `cleanup_terminated_process` is called exactly once per process lifecycle:
after `sys_exit` and before slot recycle.

---

## 7. IRP / I/O System Contract

### 7.1 IRP Lifecycle

```text
irp_alloc() → Pending
  → submit to device queue
  → device processes → irp_complete() → Completed / Error
  → callback dispatched via work queue (sync path) or APC (async alertable path)
  → irp_free() (automatic after callback)
```

**Rule 7.1.1**: An IRP MUST NOT be accessed after `irp_complete` dispatches its callback.
**Rule 7.1.3**: The device driver calls `irp_complete` exactly once per IRP.
**Rule 7.1.5**: `irp_complete_with_apc` delivers the IRP completion callback via the
target thread's user APC queue (DIRQL → DPC → APC flow). The callback runs at PASSIVE_LEVEL
in user context before the next user-mode instruction.

### 7.2 BlockDevice Trait

```rust
trait BlockDevice {
    fn submit_irp(&mut self, irp_id: IrpId) -> Result<(), DeviceError>;
    fn poll_irp(&mut self, irp_id: IrpId) -> Option<IrpStatus>;
}
```

**Rule 7.2.1**: `submit_irp` MUST NOT block. It enqueues and returns immediately.
**Rule 7.2.2**: `poll_irp` MUST return `None` if the IRP is still pending.
**Rule 7.2.3**: Every implementor (RamDisk, BootAta, AhciDriver, NvmeDriver, NemBlockDevice)
MUST call `irp_get_params` before processing and `irp_complete_result` on completion.
**Rule 7.2.4**: No block device implementation may call `schedule()`, allocate memory, or
access filesystems.

### 7.3 IRP Pool

**Rule 7.3.1**: The global pool has 64 slots. `irp_alloc` returns `None` if exhausted.
**Rule 7.3.2**: IDs are sequential via `AtomicU32` — wrap-around MUST NOT produce IDs
that collide with live IRPs. (Pool size 64 vs 32-bit ID space makes this safe.)
**Rule 7.3.3**: `irp_get_params` returns a snapshot struct to avoid double-lock deadlock
— callers MUST NOT hold the pool lock when calling this.

---

## 8. NEM Driver ABI Contract

### 8.1 Header Format (v3)

Matches `NemHeaderV3` in `neodos-kernel/src/drivers/nem/format.rs` (80-byte header, magic `b"NEM3"`).

| Offset | Size | Field | Notes |
| -------- | ------ | ------- | ------- |
| 0 | 4 | magic | `b"NEM3"` (legacy `b"NEM\0"` is rejected) |
| 4 | 4 | version | 3 |
| 8 | 4 | header_size | 80 |
| 12 | 4 | flags | |
| 16 | 2 | abi_min | 1..=ABI_MAX_VALID |
| 18 | 2 | abi_target | ABI_MIN_VALID..=ABI_MAX_VALID |
| 20 | 2 | abi_max | ABI_MIN_VALID..=ABI_MAX_VALID |
| 22 | 2 | driver_type | [0, 5] |
| 24 | 2 | category | 0 (Boot), 1 (System), 2 (Demand) |
| 26 | 2 | reserved | zero (struct alignment) |
| 28 | 4 | text_size | |
| 32 | 4 | rodata_size | |
| 36 | 4 | data_size | |
| 40 | 4 | bss_size | |
| 44 | 4 | total_mem_size | ≥ 1, ≤ MAX_DRIVER_SIZE |
| 48 | 4 | entry_init | offset from text base |
| 52 | 4 | entry_event | offset from text base |
| 56 | 4 | entry_fini | offset from text base |
| 60 | 4 | num_relocs | |
| 64 | 4 | relocs_offset | |
| 68 | 4 | syms_offset | |
| 72 | 4 | strtab_offset | |
| 76 | 4 | name_offset | ASCII, null-terminated |

### 8.2 Lifecycle States (W2 Hot Reload compatible)

```text
Loaded ──→ Initialized ──→ Registered ──→ Bound ──→ Active
Active ──→ Unloading ──→ Unloaded ──→ Loaded (reload loop)
Faulted ──→ Unloading ──→ Unloaded ──→ Loaded (cleanup/reload)
Any ──→ Faulted
Any ──→ Unloaded
```

**Rule 8.2.1**: Only the transitions listed above are valid. All others produce
`TransitionError`.
**Rule 8.2.2**: A driver is `Active` ONLY IF:

- State == `Bound` (all prior transitions passed)
- `last_error == ERR_NONE`
- Not `Faulted`
**Rule 8.2.3**: `certify_and_activate` runs the full check. If any condition fails,
state stays unchanged and `last_error = ERR_CERTIFICATION_FAILED`.

### 8.3 ABI Negotiation

**Rule 8.3.1**: A driver is compatible iff ALL of:

- `driver.abi_min ≥ 1`
- `driver.abi_max ≥ ABI_MIN_VALID`
- `driver.abi_min ≤ ABI_MAX_VALID`
- `ABI_MIN_VALID ≤ driver.abi_target ≤ ABI_MAX_VALID`

**Rule 8.3.2**: If driver is compatible but `driver.abi_max < ABI_TARGET`, the kernel
issues `CompatibleWithWarnings("Driver ABI predates kernel target...")`.
**Rule 8.3.3**: If incompatible, the driver MUST NOT be loaded.

### 8.4 Capability System

**Rule 8.4.1**: Every `hst_*` export function MUST call `check_cap(required_cap)` before
executing. If denied, return error sentinel (0, -1, or no-op).
**Rule 8.4.2**: Category defaults:

- BOOT → `CAP_ALL` (all 13 flags)
- SYSTEM → `CAP_PORTIO | CAP_IRQ | CAP_MMIO | CAP_DMA | CAP_EVENT_BUS | CAP_INPUT | CAP_LOG | CAP_TIMING`
- DEMAND → `CAP_EVENT_BUS | CAP_LOG | CAP_TIMING`

**Rule 8.4.3**: SYSTEM may request additional caps via `EVENT_CAP_ESCALATION` (type `0x2000`).
DEMAND MUST NOT escalate.
**Rule 8.4.4**: `current_driver_id()` tracks the active driver. It is set before
`driver_init`/activate/event callbacks and cleared after return.

### 8.5 Isolation Layer

**Rule 8.5.1**: `DRIVER_ISO_BASE` = `0x30000000`, size = `0x1000000` (16 MB).
**Rule 8.5.2**: `MAX_ISOLATED_DRIVERS` = 16, `DRIVER_SLOT_SIZE` = `0x100000` (1 MB).
**Rule 8.5.3**: `validate_driver_ptr` accepts only:

- Driver's own isolated slot
- User heap (`0x10000000..0x1C000000`)
- mmap region (`0x20000000..0x22000000`)
- Kernel `.rodata`/`.text` (`0x00100000..0x00400000`)
- Kernel heap (`0x02400000..0x03400000`, relocated after the expanded 36 MB user window)
- Kernel identity-mapped memory (`0x03400000..0x10000000` and `0x1C000000..0x20000000`)

All other addresses are rejected.
**Rule 8.5.4**: Isolation mode `Sandbox` (DEMAND drivers) marks the driver `FAULTED` on any
page fault within its slot. `None` and `Basic` ignore the fault.
**Rule 8.5.5**: The physical frame range `0x30000000..0x31000000` corresponding
to the `DRIVER_ISO` virtual window MUST stay reserved in the buddy allocator so
kernel physical-address aliases never collide with isolated driver mappings.

---

## 9. Event Bus Rules

### 9.1 Event Structure

```rust
#[repr(C)]
struct Event {
    event_id: u64,
    event_type: EventType,
    source: EventSource,  // SOURCE_HAL, SOURCE_DRIVER, SOURCE_KERNEL, SOURCE_USERLAND
    timestamp: u64,
    device_id: u32,
    driver_target: u32,
    data0: u64,
    data1: u64,
    flags: u32,
};
```

### 9.2 Queue Architecture

**Rule 9.2.1**: Two priority queues:

- **High** (16 slots) — timers, IRQ completions
- **Normal** (64 slots) — system events, keyboard, disk

**Rule 9.2.2**: High queue is drained first. Normal queue is drained only when high is empty.
**Rule 9.2.3**: Queue ring/head/tail mutations are protected by `queue_lock` with local
interrupts masked, so pushes from IRQ context and concurrent SMP producers/consumers are safe.
**Rule 9.2.4**: If a queue is full, `push_event` returns `Err(())` (backpressure). The
producer MUST handle this.

### 9.3 Dispatch

**Rule 9.3.1**: `dispatch_pending()` is called from:

1. `clear_need_resched()` on every syscall return
2. The idle loop (before HLT)
3. The shell input loop

**Rule 9.3.2**: No driver callback is executed in IRQ context. All callbacks run in
kernel thread context (syscall return or idle loop).
**Rule 9.3.3**: Dispatch is serialized across CPUs (`dispatch_lock`), and recursive dispatch is
forbidden: if `dispatch_pending`/`dispatch_one` is called on the CPU that owns `dispatch_owner`,
it MUST return immediately (0/false) instead of deadlocking.

### 9.4 Subscription

**Rule 9.4.1**: Maximum 64 handlers. New subscription past 64 returns error.
**Rule 9.4.2**: `EventFilter` supports filtering by `event_type`, `source_mask` (bitfield),
and `device_id`.
**Rule 9.4.3**: Unsubscription is by callback pointer (`unregister_handler`) or by name
(`unregister_handler_by_name`).

---

## 10. NeoInit (PID 1) Authority Model

### 10.1 Startup Contract

**Rule 10.1.1**: NeoInit is loaded from `C:\Programs\neoinit.nxe` at Phase 4.
**Rule 10.1.2**: NeoInit is the only process that starts at boot. All other user processes
are descendants of NeoInit.
**Rule 10.1.3**: NeoInit receives argv `["/Programs/neoinit.nxe"]` and inherits fds 0/1/2
pointing to the kernel console.

### 10.2 Privileges

**Rule 10.2.1**: NeoInit MAY:

- Create pipes (`ob_create(Pipe)`)
- Spawn child processes via `sys_ob_create(PROCESS)` (RAX 41)
- Redirect child fds via `sys_dup2` before spawn
- Wait for any process (`sys_waitpid`)
- Receive SIGCHLD equivalent when children exit

**Rule 10.2.2**: NeoInit MUST NOT:

- Call `sys_exit` (this panics the kernel — INV-10)
- Be killed by `kill_pid(1)` (this panics)
- Have its priority reduced below `PRIORITY_HIGH` by user command

### 10.3 Respawning Policy

**Rule 10.3.1**: If NeoInit crashes (page fault, GPF), the kernel panics. There is no
respawn for PID 1.
**Rule 10.3.2**: NeoInit SHOULD respawn its direct children if they exit (unless the exit
was intentional).

---

## 11. Virtual Terminal (VT) Model Contract

### 11.1 VT Architecture (A4.4)

**Rule 11.1.1**: The kernel manages exactly 4 Virtual Terminals (VT0–VT3), each with:

- Independent `VtInputQueue` (4 KB lock-free ring buffer accessed via atomics)
- Independent console state (`ConsoleState`: cursor row/col, foreground/background color, bold, cursor visibility)
- Independent shadow buffer (`VtShadowBuffer`: 160×50 char array for framebuffer redraw)
- Foreground PID tracking (which process receives keyboard input when this VT is active)

**Rule 11.1.2**: `InputManager` (global singleton in `src/input/manager.rs`) owns all VT state:

- `active_vt: AtomicUsize` — which VT is currently displayed
- `vt_queues[4]` — per-VT input ring buffers
- `vt_states[4]` — per-VT console state snapshots
- `vt_shadow[4]` — per-VT framebuffer shadow buffers

### 11.2 Input Flow

**Rule 11.2.1**: Input flow: PS/2 IRQ1 (`keyboard_handler`) → scancode →
NeoKBD (`kbd_event_handler_direct` → `NeoKbd::process_scancode`) → decoded UTF-8 →
`VtInputQueue::push(byte)` on the **currently active VT's queue**. The decode runs
synchronously in IRQ context (locking `KBD` with `try_lock`; contention falls back to
the lock-free pending-scancode queue). There is **no** ps2kbd NEM driver: the PS/2
keyboard is kernel-owned (see Rule 11.6.2). `EVENT_KEYBOARD_INPUT` remains a valid
producer path for other/future input sources and funnels into the same NeoKBD decoder.

**Rule 11.2.2**: `sys_read(fd=0)` reads from the **calling process's VT queue**, determined by
`eprocess.vt_num`. Each process has a `vt_num` field (u8) inherited from its parent at
spawn time.

**Rule 11.2.3**: Keyboard input flows through NeoKBD (`src/input/kbd/`), which is the
single owner of scancode decoding. The PS/2 IRQ handler calls it directly; the
`EVENT_KEYBOARD_INPUT` dispatch path reaches the same decode function for other
producers. NeoKBD processes scancodes through the layout engine, producing
`EVENT_KEYDOWN` (27), `EVENT_KEYUP` (28), `EVENT_KEY_CHAR` (29), and
`EVENT_KBD_MODIFIER` (30) events. Layout switching is via
`ob_set_info(KeyboardSetLayout=43)` on `\Device\Keyboard`.

**Rule 11.2.4**: The input system produces sentinel bytes `0x01` (up arrow) and `0x02`
(down arrow) for shell history navigation.

### 11.3 Output Flow

**Rule 11.3.1**: `sys_write(fd=1, buf)` writes to the physical framebuffer via the
console module. The console writes characters to both the framebuffer AND the active VT's
shadow buffer (`VtShadowBuffer.chars[row][col]`).

**Rule 11.3.2**: When the calling process's `vt_num` does not match the active VT, characters
are written only to the shadow buffer, not to the physical framebuffer. This prevents
inactive VT processes from corrupting the visible display.

### 11.4 VT Switching

**Rule 11.4.1**: VT switching is triggered by Alt+F1–F4 in the PS/2 IRQ1 handler,
which **only enqueues a work item** on the IRQ-safe work queue (never performs the
switch or console rendering in IRQ context):

- Alt+F1 → VT0 (scancode 0x3B)
- Alt+F2 → VT1 (scancode 0x3C)
- Alt+F3 → VT2 (scancode 0x3D)
- Alt+F4 → VT3 (scancode 0x3E)

**Rule 11.4.2**: The deferred VT switch worker runs under the IRQ-safe console
lock and:

1. Saves the current VT's `ConsoleState` (cursor, colors, visibility)
2. Restores the target VT's saved `ConsoleState`
3. Clears the physical framebuffer (suppressed while the splash/emergency state owns it)
4. Redraws all non-zero characters from the target VT's `VtShadowBuffer`

**Rule 11.4.3**: VT switching does NOT alter the foreground process or scheduler state.
The process on the new VT remains in whatever state it was (Running, Ready, Blocked).

### 11.5 Per-Process VT Association

**Rule 11.5.1**: Every `Eprocess` has a `vt_num: u8` field (default 0). This is inherited
from the parent process at spawn time in `add_ring3_process()`.

**Rule 11.5.2**: A process can read its VT number by opening `\Global\Info\VtInfo` and
either reading the file content (returns `[vt_num, active_vt, ...]`) or calling
`ob_query_info`.

**Rule 11.5.3**: A process can change its own VT number by opening `\Global\Info\VtInfo`
with WRITE access and calling `ob_set_info(fd, 17, &[new_vt])`.
This affects which VT queue `sys_read(fd=0)` reads from for that process.
The caller's handle must have been opened with `ACCESS_WRITE` and the object's
current DACL is revalidated against the caller token; `\Global\Info\VtInfo` is
created with an explicit descriptor (SYSTEM/Administrators full, `Interactive`
read/write, `Users` read-only), so `None`/NULL DACL allow-all semantics never
apply to it. The same gates apply to `DismissBootSplash = 71`.

### 11.6 Keyboard Layout (NeoKBD)

**Rule 11.6.1**: NeoKBD (`src/input/kbd/`) is the kernel keyboard manager. It loads `.kbd` binary
layout files from `C:\System\Keyboard\` at boot and exposes them through `\Device\Keyboard`
(ObType::KeyboardDevice = 22). Layouts are compiled from `.klc` source files by
`tools/kbdcompile/` and bundled into the disk image.

**Rule 11.6.2**: NeoKBD owns scancode decoding for the PS/2 keyboard. The IRQ handler
feeds raw scancodes directly into NeoKBD, which handles scancode → Unicode conversion,
dead key composition, modifier tracking, and hotkey dispatch (Ctrl+Alt+Del → poweroff,
Alt+F1-F8 → VT switch). The former `ps2kbd.nem` NEM driver was removed (#393): it had
become an orphan decoder with private `MODS`/`EXTENDED` state that never received
events, while the kernel decoded in the IRQ. Hardware init stays in the kernel PS/2
module (`src/drivers/hw/ps2.rs`). A NEM keyboard driver may only be reintroduced
together with a real HST event path and no duplicate decoding.

**Rule 11.6.3**: Layout switching is via `ob_set_info(KeyboardSetLayout=43)` on
`\Device\Keyboard` with a layout name string (e.g., "es-ES", "en-US"). The `neokey.nxe`
binary provides the user interface: `NEOKEY layout <name>`, `NEOKEY layouts`, `NEOKEY show`.

**Rule 11.6.4**: Keyboard configuration (active layout, repeat delay/rate,
NumLock/CapsLock/ScrollLock on boot) is persisted in
`\Registry\Machine\System\Keyboard\*` through Cm key APIs (`Layout`,
`RepeatDelay`, `RepeatRate`, `NumLockOnBoot`, `CapsLockOnBoot`,
`ScrollLockOnBoot`) and applied at boot after `ensure_boot_defaults`.

---

## 12. Unified Wait Engine (KWait) Contract

### 12.1 KWait Architecture

KWait unifies all kernel blocking/wake mechanisms (pipe, IRP, thread join, child exit,
event, timer, alertable wait) under a single API. It replaces ad-hoc magic constants
with typed WaitReason variants.

```rust
enum WaitReason {
    PipeRead(u32),     // Waiting for pipe data (pipe_id in lower bits)
    IrpComplete(u32),  // Waiting for IRP completion (irp_id in lower bits)
    ThreadJoin(u32),   // Waiting for thread exit (tid in lower bits)
    ChildExit(u32),    // Waiting for child process exit (pid in lower bits)
    Event(u32),        // Waiting for event bus event (event_type in lower bits)
    Timer(u32),        // Waiting for timer expiry (ms in lower bits)
    Alertable,         // Alertable wait (APC dispatch)
}
```

**Synchronization contract (v0.57+)**: Every wait operation receives a unique
monotonic `Kthread::wait_generation` while the scheduler lock is held. Deadline
entries carry `(magic, tid, generation, deadline)`; a real wake clears
`waiting_for`, the generation-matched deadline and any staged timeout result,
while an expiry only wakes when `(magic, tid, generation)` still matches. Lock
order is `SCHEDULER -> WAIT_DEADLINES`; deadline sweeps take `WAIT_DEADLINES`
only to pop an expired entry and release it before taking the scheduler lock.
The timer-IRQ sweep uses `try_lock` on both locks and re-registers an entry for
the next tick if the scheduler lock is contended (never blocks in IRQ). Each
wait has exactly one terminal `Blocked -> Ready` transition: normal wake,
semaphore/permit wake (`kwait_wake_n`) or timeout expiry. `kwait_wake` and
`kwait_wake_n` share the same per-waiter wake path.

**Rule 12.1.1**: KWait encodes the reason type as a 32-bit tag in the upper
32 bits (0x0001–0x000E) and the full instance ID in the lower 32 bits:
`magic = (tag << 32) | id`. `WaitReason::Sleep { id }` uses the TID as its id.

**Rule 12.1.2**: `kwait_block(reason)` sets the current thread's state to `Blocked`
with the encoded magic as `waiting_for`, then sets `NEED_RESCHED`.

**Rule 12.1.3**: `kwait_wake(reason)` scans all threads and transitions any thread
whose `waiting_for` matches the reason from `Blocked` → `Ready`.

**Rule 12.1.4**: WaitReason variants MUST NOT be reordered or removed. New variants
MUST be appended to the end.

### 12.2 Migration Path (v0.42+)

| Original mechanism | Replaced by | Status |
| ------------------- | ------------- | -------- |
| Pipe blocking (0xFFFF_0000 magic) | `kwait_block(PipeRead(id))` | API ready |
| IRP wait (0xAAAA_0000 magic) | `kwait_block(IrpComplete(id))` | API ready |
| Thread join (scheduler ad-hoc) | `kwait_block(ThreadJoin(tid))` | API ready |
| Child exit (scheduler ad-hoc) | `kwait_block(ChildExit(pid))` | API ready |
| `sys_wait_alertable` | `kwait_block(Alertable)` | Planned v0.50 |
| `sys_sleep_ex` | `kwait_block(Sleep { id } + deadline)` | Implemented (#283) |

### 12.3 ABI Freeze

**Rule 12.3.1**: `abi_freeze::verify_all_frozen_abis()` MUST run at boot Phase 3.9
and panic on any mismatch.

**Rule 12.3.2**: The following interfaces are FROZEN at v0.42:

| Interface | Frozen values | Rule |
| ----------- | -------------- | ------ |
| Event types 0–15 | 16 named constants | MUST NOT reassign |
| Event struct layout | 56-byte `#[repr(C)]` | MUST NOT change |
| Capability flags (bits 0–11 frozen at v0.42; 13 defined, bit 12 = `CAP_NS_WRITE`) | 13 named constants | MUST NOT reassign bits 0–11 |
| IOAPIC public API | init, is_active, mask/unmask, route_pci_vector, eoi_irq | MUST NOT change signatures |
| KWait WaitReason variants | 7 variants (tag 0x0001–0x0007) | MUST NOT reorder/remove |

**Rule 12.3.3**: New event types MUST start at 16+. New capability flags MUST use
bit 12+. New WaitReason variants MUST be appended after `Alertable`.

---

## 13. Syscall ABI Contract

### 13.1 Calling Convention

```text
RAX = syscall number
RBX = arg0
RCX = arg1
RDX = arg2
R8  = arg3
R9  = arg4
Return: RAX (≥ 0 success, < 0 error)
```

**Rule 13.1.1**: This convention is frozen. New syscalls MUST use this convention.
**Rule 13.1.2**: Error is encoded as negative `u64`. `err_to_u64(SyscallError::NoEnt)`
produces `0xFFFF_FFFF_FFFF_FFFE`. User code checks `cmp rax, -1`.
**Rule 13.1.3**: `validate_abi()` at boot confirms every SSDT entry (0..=MAX_SYSCALL) has a handler
and error encoding is correct.

### 12.1.1 SSDT Architecture

The syscall dispatch uses a centralized indexed table (SSDT) instead of a monolithic match:

```rust
pub static SYSCALL_TABLE: [Option<SyscallFn>; 256]  // handler dispatch
pub static SYSCALL_PERMISSIONS: [SyscallPermission; 256]  // parallel permissions
```

**Rule 13.1.1.1**: All syscalls 0..=MAX_SYSCALL MUST have entries in both tables.
**Rule 13.1.1.2**: Adding a new syscall requires: 1 handler function + 1 SSDT entry + 1 permission entry.
**Rule 13.1.1.3**: Unknown syscalls (None in SSDT) return ENOSYS without panic.

### 12.2 Syscall Table

Authoritative table: `docs/kernel/syscalls.md`. Current ABI: **v8**, 37 assigned
syscalls, highest assigned RAX = 99.

| RAX | Name | Signature | Stability |
| ----- | ------ | ----------- | ----------- |
| 0 | `exit` | `(code)` | STABLE |
| 1 | `yield` | `()` | STABLE |
| 2 | `wait_alertable` | `()` | STABLE |
| 3 | `sleep_ex` | `()` | STABLE |
| 4 | `set_exception_handler` | `(handler_fn)` | STABLE (clear only; non-zero registration rejected with `EINVAL`) |
| 10 | `brk` | `(new_break)` | STABLE |
| 11 | `mmap` | `(hint, len, prot, flags, fd)` | STABLE |
| 12 | `munmap` | `(addr, len)` | STABLE |
| 20 | `write` | `(fd, buf, len)` | STABLE |
| 21 | `read` | `(fd, buf, count)` | STABLE |
| 22 | `dup2` | `(old, new)` | STABLE |
| 23 | `close` | `(fd)` | STABLE |
| 24 | `poll` | `(pfds, nfds, timeout)` | STABLE |
| 25 | `loadlib` | `(path)` | STABLE |
| 30 | `cursor_blink` | `(enable)` | STABLE |
| 35 | `driver_unload` | `(name, force)` | ADMIN-ONLY |
| 36 | `icmp_ping` | `(ip_be)` | STABLE |
| 40 | `ob_open` | `(path, access)` | STABLE |
| 41 | `ob_create` | `(path, type, fds, attrs)` | STABLE |
| 42 | `ob_query_info` | `(fd, class, buf, size)` | STABLE |
| 43 | `ob_set_info` | `(fd, class, buf, size)` | STABLE |
| 44 | `ob_enum` | `(dir_fd, buf, max)` | STABLE |
| 45 | `ob_wait` | `(count, handles, type, timeout)` | STABLE |
| 46 | `ob_destroy` | `(fd)` | STABLE |
| 47 | `ob_service` | `(fd, control, buf, size)` | ADMIN-ONLY |
| 48 | `ob_snapshot` | `(fd, op, buf, size)` | ADMIN-ONLY |
| 50-59 | `cm_*` | registry keys/values | STABLE |
| 99 | `debug_dump` | `()` | STABLE |

**Rule 13.2.1**: Unassigned slots MUST NOT be reassigned to an incompatible
purpose without a breaking-change version bump.
**Rule 13.2.2**: Adding a new syscall at the next available RAX is NOT a breaking change.
**Rule 13.2.3**: Changing the signature, return convention, or semantics of a STABLE syscall
IS a breaking change.

---

## 14. Failure & Recovery Rules

### 14.1 Process Crash

**Rule 14.1.1**: If a user process (Ring 3) triggers a page fault, general protection fault,
or any other exception:

1. The exception handler in `idt.rs` calls `syscall_dispatch` with RAX=0 (forced exit).
2. Resources (heap, mmap, handles, pipes) are freed.
3. `waitpid` unblocks the parent (if any) with the exit code.
4. The scheduler slot is recycled.

**Rule 14.1.2**: An exception in Ring 0 is always a kernel panic.
**Rule 14.1.3**: A Ring-0 page fault inside the driver isolation region is offered to
`handle_isolated_page_fault` before the kernel panic path. A recoverable demand-paged
access returns `true` and resumes. A protection/ownership violation in `Sandbox` mode
marks the faulting driver `Faulted` (`ERR_POLICY_VIOLATION`) before the fault remains
fatal (the faulting instruction cannot safely resume).

### 14.2 Driver Failure

**Rule 14.2.1**: If a driver crashes (page fault, GPF) in its isolation slot:

- `Sandbox` mode: driver → `Faulted`; `handle_isolated_page_fault` returns true only
  when it demand-mapped the page and recovered the fault.
- `Basic` or `None` mode: kernel panics.

**Rule 14.2.2**: A `Faulted` driver can transition to `Unloading` (cleanup/reload) and
then `Unloaded`.
**Rule 14.2.3**: Unloading a Faulted driver cleans up its isolation slot, unregisters
it from the event bus, and marks it `Unloaded`.

### 14.3 OOM Policy

**Rule 14.3.1**: If the frame allocator cannot satisfy a request, the kernel panics.
No OOM killer.
**Rule 14.3.2**: If `irp_alloc` returns `None` (pool exhausted), the caller receives
`Err(ERR_OUT_OF_MEMORY)` propagated to user as `-ENOMEM`.
**Rule 14.3.3**: If the slab allocator cannot grow (heap frame allocation fails), the
kernel panics.

### 14.4 Blocking Pipe Read Timeout

**Rule 14.4.1**: A process reading from an empty pipe with the write end still open
transitions to `Blocked { waiting_for: 0xFFFF_0000 | pipe_id }`.
**Rule 14.4.2**: On pipe write, `wake_pipe_readers()` scans scheduler processes and
transitions Blocked→Ready.
**Rule 14.4.3**: There is no timeout on pipe reads. If the writer never writes, the
reader blocks indefinitely.

---

## 15. Forbidden Behaviors (ANTI-PATTERNS)

**AP-1**: ATA or AHCI driver calling `schedule()` or any VFS function. (Block driver
MUST NOT depend on scheduler or filesystem.)

**AP-2**: Timer IRQ handler calling `schedule()` when the current thread is still Running
(not Ready) and the interrupted code is Ring 0. (Ring 0 Running→Ready transition occurs only
on timeslice expiry; preemption fires on the *next* tick after the thread has yielded or
expired its slice.)

**AP-3**: An IRQ handler allocating memory (`Box::new`, `Vec::push`, `String::push`, etc.).
(No heap allocation in IRQ context — INV-2.)

**AP-4**: A kernel subsystem calling `schedule()` from a spinlock-protected region.
(Can deadlock if scheduler needs the same lock.)

**AP-5**: A NEM driver accessing memory outside its validated region.
(`validate_driver_ptr` MUST catch this.)

**AP-6**: The shell invoking `schedule()` directly. (Shell runs in Ring 0; scheduling
happens only on syscall return or timer tick while in Ring 3.)

**AP-7**: Two subsystems writing to the same physical frame without coordination.
(Every frame has exactly one owner — INV-5.)

**AP-8**: A pipe reader busy-looping on `-EAGAIN` in user space without yielding.
(Userspace MUST call `sys_yield` or accept the `-EAGAIN` retry in the `read` syscall.)

**AP-9**: Calling `sys_exit(pid)` with PID != current process. (There is no kill-other
syscall; use `KILL` command or `kill_pid` internal.)

**AP-10**: Registering a new `BlockDevice` implementor that depends on filesystem types.
(`BlockDevice` trait must not pull in `NeoDosFsV2`, `Fat32`, or any filesystem.)

---

## 16. Versioning & Breaking Change Policy

### 15.1 Version Format

The kernel version follows `MAJOR.MINOR.PATCH`:

- **MAJOR**: ABI-breaking changes (syscall semantics change, NEM ABI change, IRP format change).
- **MINOR**: Feature additions without breaking ABI (new syscall at next RAX, new driver,
  new shell command).
- **PATCH**: Bug fixes, refactoring, documentation, test additions.

### 15.2 What Counts as Breaking

The following changes are ALWAYS breaking (MAJOR bump):

| Component | Breaking Change |
| ----------- | ---------------- |
| Syscall ABI | Change any syscall number, signature, or return convention |
| Syscall ABI | Change error encoding (negative u64) |
| NEM header | Change field offset, size, or interpretation |
| NEM ABI | Change ABI_MIN_VALID / ABI_MAX_VALID |
| IRP format | Change `#[repr(C)]` struct layout |
| Event struct | Change `#[repr(C)]` struct layout |
| Capability flags | Change `CAP_*` bit positions |
| Driver lifecycle | Add/remove states or transition rules |
| Memory layout | Change base address of a registered region |
| Process states | Add/remove states or transition rules |
| Boot phases | Reorder, remove, or add mandatory phases between existing ones |
| Boot ABI (`BootInfo`/`FramebufferInfo`) | Change field layout/size without bumping `BOOT_ABI_VERSION`/`BOOTINFO_STRUCT_SIZE` |

**Rule 16.2.1**: Breaking changes MUST be documented in `CHANGELOG.md` with a `### Breaking`
header.
**Rule 16.2.2**: New syscalls at the next available RAX are NOT breaking.
**Rule 16.2.3**: New event types are NOT breaking.
**Rule 16.2.4**: Increasing pool sizes or queue depths are NOT breaking.

---

## 17. Testable Invariants (MANDATORY TESTS)

Every invariant below SHOULD have a corresponding automated test in `testing.rs`.
Coverage is currently partial: where no dedicated test exists yet, the invariant is
verified by source inspection and tracked as a gap (see
`docs/reference/system-audit-2026-10-07.md`). The test suite MUST be run before every release.

| # | Invariant | Test type | What to assert |
| --- | ----------- | ----------- | ---------------- |
| T1 | INV-1: No circular dep | Static analysis | `neodev check-deps` exits 0 |
| T2 | INV-2: No alloc in IRQ | Code review + test | IRQ handlers never call heap alloc. Test IRQ handler list. |
| T3 | INV-4: Scheduler not invoked from Ring 0 outside explicit sites | Functional | Ring 0 code other than syscall return / timer preemption does not reschedule; process priority unchanged across timer ticks |
| T4 | INV-5: Frame has one owner | Unit | Allocate frame, read bitmap, free, confirm bitmap cleared |
| T5 | INV-6: Process slots valid | Unit | Create process, read slot state, terminate, confirm recycled |
| T6 | INV-8: Kernel heap not user-accessible | Functional | Try reading kernel heap from user mode → page fault |
| T7 | INV-10: Kill PID 1 refused | Unit | Call `kill_pid(1)` → expect `false` (never killed) |
| T8 | Scheduler aging | Unit | Ready process with 5000+ ticks unscheduled → priority boosted |
| T9 | Scheduler priority | Unit | Higher-priority process always scheduled before lower |
| T10 | IRP lifecycle | Unit | Alloc → complete → callback → freed. Double-complete fails. |
| T11 | IRP pool exhaustion | Unit | Alloc 65 IRPs → 65th returns None |
| T12 | NEM ABI negotiation | Unit | Valid, invalid, warning scenarios (10 cases) |
| T13 | Driver lifecycle transitions | Unit | All valid transitions pass; all invalid produce TransitionError |
| T14 | Capability enforcement | Unit | Check denied hst call returns error sentinel |
| T15 | Isolation pointer validation | Unit | Valid pointers accepted, invalid rejected (12 test cases) |
| T16 | Event bus backpressure | Unit | Fill queue → 65th push returns Err |
| T17 | Event bus dispatch order | Unit | High queue events dispatched before normal |
| T18 | Process handle cleanup on exit | Unit | Open pipes/files → exit → refcounts decremented, handles recycled |
| T19 | Demand paging | Unit | Allocate page → read/write succeeds without pre-allocation |
| T20 | mmap lazy allocation | Unit | Register VMA → page fault on access → frame allocated |
| T21 | Pipe blocking/wake | Unit | Read empty pipe → blocked → writer writes → reader unblocked |
| T22 | Preempt Ring 0 on yield | Functional | Long kernel loop with yield → rescheduled; Running Ring 0 not preempted on timer tick |
| T23 | Syscall ABI validation at boot | Unit | `validate_abi()` panics on missing handler |
| T24 | NeoFS permission enforcement | Unit | Read-only file → write → denied |
| T25 | Boot phase ordering | Unit | Phase N+1 cannot execute before Phase N completes |
| T26 | Slab allocator per-size stress | Unit | Alloc/free all sizes, mix sizes, large fallback, reuse |
| T27 | Buddy allocator merge | Unit | Alloc adjacent blocks, free both, alloc larger order succeeds |
| T28 | KOBJ unregister edge cases | Unit | Double unregister, lookup after unregister, refcount zero |
| T29 | Mmap region bounds | Unit | Out-of-bounds addresses rejected by VMA add |
| T30 | Hot reload driver lifecycle | Unit | Unload → reload → Active again, resources tracked |

---

## Appendix A: Architecture Compliance Checklist

Before any commit, verify:

- [ ] `neodev check-deps` passes (T1)
- [ ] `neodev test` passes (full kernel test suite + command/shell tests, SMP1/SMP2/SMP4)
- [ ] `cargo build` in `neodos-kernel/` compiles without warnings
- [ ] No new `use` statements that create forbidden dependencies (INV-1)
- [ ] No new heap allocation in IRQ handlers (INV-2)
- [ ] No new `schedule()` call outside allowed sites (INV-4)
- [ ] Any new syscall added at the next available RAX (Section 12)
- [ ] Any new driver passes ABI negotiation (Section 8.3)
- [ ] `CHANGELOG.md` updated if this commit changes user-visible behavior
- [ ] `docs/` updated if adding syscalls, commands, or driver categories
