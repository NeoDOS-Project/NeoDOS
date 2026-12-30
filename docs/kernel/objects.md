# Object Manager

The Object Manager (`Ob`) is the central abstraction for syscalls, handles,
security, and namespace. It unifies what were previously separate subsystems
(handles, KOBJ, URN, security) into a single kernel object graph. Every
kernel-visible resource is an ObObject, accessible via path in the Ob
namespace or by handle in a process's handle table.

## Core Data Structures

### ObObjectTable

```rust
pub struct ObObjectTable {
    slots: Vec<Option<ObObject>>,
    count: usize,
    next_id: ObId,
}
```

The global object table is protected by `Mutex<ObObjectTable>`. It stores all
live kernel objects. Objects are assigned an `ObId` (u64) on creation and
looked up by ID.

### ObObject

```rust
pub struct ObObject {
    pub id: ObId,
    pub obj_type: ObType,
    pub name: [u8; OB_NAME_LEN],   // 128 bytes
    pub refcount: u32,
    pub flags: u32,
    pub native_id: u64,
    pub ops: Option<&'static dyn ObOperations>,
}
```

- `id`: unique 64-bit identifier, monotonically increasing from 1
- `obj_type`: discriminates object semantics (Process, Pipe, Event, etc.)
- `name`: 128-byte zero-terminated string, human-readable
- `refcount`: number of outstanding references (handles + namespace entries)
- `native_id`: opaque type-specific data (inode for files, PID for processes)
- `flags`: type-specific flags (e.g., drive index for file handles)
- `ops`: optional vtable for polymorphic behavior

### ObOperations Trait

```rust
pub trait ObOperations: Send + Sync {
    fn on_destroy(&self, _id: ObId, _native_id: u64) {}
}
```

Currently provides `on_destroy()` called when the object is removed. This
enables type-specific cleanup (e.g., pipe buffer teardown, semaphore wake).
The `FileHandleOps` struct is a no-op implementation used by VFS handles.

### HandleEntry (Per-Process)

```rust
pub struct HandleEntry {
    pub object_id: ObId,
    pub offset: u64,       // per-handle file offset
}
```

Special sentinel IDs: `HANDLE_CLOSED=0`, `HANDLE_STDIN=ObId::MAX`,
`HANDLE_STDOUT=ObId::MAX-1`, `HANDLE_STDERR=ObId::MAX-2`.

Each process's handle table (`HandleTable`) is a `Vec<HandleEntry>` with fds
0=stdin, 1=stdout, 2=stderr pre-allocated. `alloc_handle()` finds the first
free slot >= 3. The `ob_object()` variant also stores `desired_access` in
offset for SeAccessCheck re-verification.

### Bounded slot tables

Fixed-capacity managers (timers, semaphores, sections, event handlers, pipes and
the IRP pool) store their entries in `slot_table::SlotTable<T, N>`
(`src/slot_table.rs`). `alloc()` returns `Result<usize, SlotTableFull>`, so
exhaustion is distinguishable from an invalid argument; the owning manager maps
it to its own error (usually `ObError::TableFull`). There is no silent
`None`/`false` overflow.

Most tables use first-free allocation. The IRP pool uses indexed allocation
(`alloc_at(id % IRP_POOL_SIZE)`) because its slot is derived from the global IRP
ID; pipes keep their per-entry refcount/KOBJ lifecycle inside the slot table.

## ObType Enum

| Value | Type | Description |
| ------- | ------ | ------------- |
| 0 | Unknown | Uninitialized/error |
| 1 | Process | Process object (waitable on ChildExit) |
| 2 | Driver | NEM driver object |
| 3 | Device | Hardware device object |
| 4 | Pipe | Unidirectional data pipe |
| 5 | EventBus | Kernel event bus (kernel only) |
| 6 | BlockDevice | Block storage device (kernel) |
| 7 | Filesystem | Filesystem instance (internal) |
| 8 | MemoryRegion | Physical memory region (kernel) |
| 9 | Symlink | Namespace symbolic link |
| 10 | MountPoint | Filesystem mount point (kernel) |
| 11 | Directory | Namespace directory |
| 12 | Key | Registry key (Cm) |
| 13 | Event | Manual/auto-reset event (waitable) |
| 14 | Semaphore | Counting semaphore (waitable) |
| 15 | Timer | One-shot or periodic timer (waitable) |
| 16 | Thread | Thread object (waitable on join) |
| 17 | Section | Shared memory section (maps to VMA) |
| 18 | Socket | Network socket (Tcp/Udp) |
| 19 | Session | Login session (USR-P1a; lifecycle/tokens in USR-P2) |
| 20 | Service | Managed service process (Sm) |
| 21 | PowerManager | Power management (kernel-created, `\System\PowerManager`) |
| 22 | KeyboardDevice | Keyboard device — NeoKBD (kernel-created, `\Device\Keyboard`) |
| 23 | Sam | Security Accounts Manager (`\Security\Sam`; account CRUD via `ObSetInfo`, admin-only) |
| 24 | Display | User-mode display/framebuffer device (`\Device\Display`, kernel-created, #465) |
| 25 | Mouse | Relative mouse input device (`\Device\Mouse`, kernel-created) |
| 26 | Font | Bitmap font resource (`\Font\<name>`, kernel-created, PSF1/PSF2) |

## Namespace Hierarchy

```text
\ (root)
├── \Global\
│   ├── \Global\Info\              — virtual read-only objects
│   │   ├── CpuInfo                — ob_query_info(class=7); CpuStats (class=24)
│   │   ├── Threads                — ob_query_info(class=25) all-thread snapshot
│   │   ├── DateTime               — RTC date/time (query class=9; set class=50 via ob_set_info)
│   │   ├── Memory                 — physical + kernel heap stats (class=10)
│   │   ├── Version                — kernel version string (class=8)
│   │   ├── Cwd                    — current working directory per process
│   │   ├── Keyboard               — keyboard layout (set via ob_set_info, class=5)
│   │   ├── Drives                 — mounted drive list (class=11)
│   │   ├── Drivers                — NEM driver registry (class=12)
│   │   └── VtInfo                 — VT information (class=11 sub)
│   ├── \Global\FileSystem\C:\     — VFS mount point for NeoDOS FS
│   └── \Global\FileSystem\A:\     — VFS mount point for FAT32 ESP
├── \Device\                       — device objects
│   ├── Tcp                        — TCP network device
│   ├── Udp                        — UDP network device
│   ├── Harddisk0                  — primary block device
│   ├── NeoDosVolume0              — NeoDOS FS volume
│   ├── EspVolume0                 — ESP FAT32 volume
│   ├── Keyboard                   — keyboard device (NeoKBD, ObType::KeyboardDevice)
│   ├── Random                     — kernel CSPRNG (query classes 48/49, #712/M8)
│   ├── Display                    — user-mode framebuffer API (ObType::Display, query 65; set 74-76, #465)
│   ├── Mouse                      — relative mouse input (ObType::Mouse, query 66)
│   ├── DebugLog                   — serial-only diagnostic log device (write forwards to COM1, never to the VT)
│   └── ...
├── \Driver\                       — NEM driver objects
│   ├── Ahci                       — AHCI NEM driver
│   ├── E1000                      — e1000 NIC driver
│   └── ...
├── \Font\                         — PSF bitmap fonts (ObType::Font, kernel-created)
│   ├── Default                    — sentinel resolving to the active default font
│   ├── Cascade\                   — reserved fallback directory
│   └── <name>                     — loaded fonts (Vga8x8, Vga8x16, Vga16x32, ...)
├── \System\                       — system objects
│   └── PowerManager               — power management (ObType::PowerManager, selo shutdown/reboot via ob_set_info)
├── \Registry\                     — registry keys (Cm)
├── \Resource\                     — read-only virtual view of installed packages (#87)
│   └── <app>\<path>               — resolves to C:\Programs\<app>\{resources,res} or the app root
├── \Service\                      — registered service objects (ObType::Service)
├── \Security\                     — security objects
│   └── Sam                        — Security Accounts Manager (ObType::Sam; `NET USER`)
├── \Ob\Process\                   — PID-indexed process objects
└── \DosDevices\                   — drive letter symlinks (C:, A:)
```

## Resource Namespace (`\Resource\`, #87)

`\Resource\<app>\<path>` is a read-only virtual namespace over an installed
application package. It exists so userland opens resources through the normal
Object Manager path (`ObOpen`, `ObQueryInfo(File|ReadContent)`) instead of
duplicating the package layout:

```text
\Resource\neoshell\locale\en-US\strings.nlt
    → C:\Programs\neoshell\resources\locale\en-US\strings.nlt
    → C:\Programs\neoshell\res\locale\en-US\strings.nlt
    → C:\Programs\neoshell\locale\en-US\strings.nlt
```

Resolution rules (`object/resource.rs`):

1. Parse `\Resource\<app>\<relative>` case-insensitively; both `\` and `/`
   separate components.
2. Reject any empty component, `.`, `..`, `:`, NUL or component longer than
   `NAME_MAX` (48) with `EINVAL`. The app name is the first component and at
   least one resource component must follow (`ENOENT` otherwise).
3. Try, in order, the two documented `NEM_RES_DIR` values (`resources`, `res`)
   and finally the package root. The kernel does not parse NXE metadata, so the
   package root candidate is what lets a custom `NEM_RES_DIR` directory (and the
   standard `config/`, `icons/` payload) resolve.
4. Only regular files are opened; an app directory, a missing app or a missing
   file return `ENOENT`.
5. The read is checked against the backing file's DACL (`ACCESS_READ`). The
   namespace is read-only: `ACCESS_WRITE` and `ACCESS_DELETE` are rejected with
   `EACCES` even for administrators, and `ObSetInfo(WriteContent)` rejects
   `\Resource\...` object names as a second line of defence.

The resulting handle is a normal ephemeral `ObType::Filesystem` object whose
`flags` is the drive index and whose `native_id` is the inode; no namespace
entry is created. `\Resource` itself is a protected root directory object, so
user-mode code cannot insert or rename entries under it. Only open works;
enumerating `\Resource\<app>` is not implemented.

## Syscall Details

### ob_open (RAX=40)

1. Resolve path via `ob_lookup_path()` (symlink traversal, case-insensitive)
2. Perform `SeAccessCheck` against the object's DACL using the caller's token
3. Allocate a `HandleEntry` in the process handle table with `ob_object(ob_id,
   desired_access)`
4. Return fd (>=3) or error

### ob_create (RAX=41)

1. Validate ObType — only user-creatable types: Process(1), Driver(2), Pipe(4),
   Directory(11), Event(13), Semaphore(14), Timer(15), Thread(16), Section(17),
   Service(20).
   PowerManager(21), KeyboardDevice(22), Display(24) and Mouse(25) are kernel-created only.
2. Call `ob_create_object()` in the global table with given name + type
3. Insert into namespace at the given path
4. Allocate handle entries for any returned fds (pipe creates bidirectional pair)
5. Return fd(s)

> **Process creation is shared (#375).** `ObCreate(Process)` and the kernel
> Service Manager both call the same internal helper
> `usermode::create_process_from_ob_path` (VFS read → user slot → ELF load →
> `spawn_usermode`); there is no second ELF-load/spawn implementation in
> `services/manager.rs`. The new thread is left `Suspended` and is published
> `Ready` by the single activation path
> `Scheduler::activate_suspended_process`, called from the `ObWait` hand-off
> (`syscall/ob/wait.rs`) and, for services, via
> `usermode::activate_process`.

### ob_query_info (RAX=42)

Supports the following info classes:

| Class | Name | Description |
| ------- | ------ | ------------- |
| 0 | Basic | Object type + refcount |
| 1 | Name | Object name string |
| 2 | File | File size + attributes (VFS) |
| 3 | Process | PID + parent PID + priority + thread count + aggregated state |
| 4 | Thread | TID + PID + state + priority of the first matching KTHREAD (see 25 for all threads) |
| 5 | Pipe | Pipe buffer size + available |
| 6 | Device | Device type + status |
| 7 | CpuInfo | `CpuInfoFull` for the *calling* CPU (identity, features, address widths) + total `cpu_count` |
| 8 | Version | Kernel version string |
| 9 | DateTime | RTC date/time |
| 10 | Memory | Phys total/usable/free + heap stats |
| 11 | Drives | Mounted drive list |
| 12 | Drivers | NEM driver list + states |
| 13 | Cwd | Current working directory |
| 14 | KeyboardLayout | Current layout ID |
| 15 | ReadContent | File read at handle offset |
| 16 | VolumeLabel | Volume label (get) |
| 17 | SocketInfo | Socket type + state |
| 18 | SocketAddr | Bound/peer address |
| 19 | TcpStatus | TCP connection state |
| 20 | NicInfo | NIC hardware info (MAC, IP, link, vendor/device IDs, name, description) |
| 21 | RegistryKey | Key metadata |
| 22 | RegistryValue | Value data |
| 23 | SocketRecv | Receive from socket |
| 24 | CpuStats | Per-CPU snapshot `[StatsHeader][CpuStatsEntry]` — `\Global\Info\CpuInfo` |
| 25 | ThreadStats | All-thread snapshot `[StatsHeader][ThreadStatsEntry]` — `\Global\Info\Threads` |
| 26 | ProcessSnapshot | Coherent process+thread snapshot `[ProcSnapshotHeader][ProcessInfoRaw][ThreadInfoRaw]` — `\Global\Info\Processes` |
| 27 | SmpStats | Global work-stealing counters `SmpStats` (24 bytes) — `\Global\Info\CpuInfo` (Fase 3 M3.2) |
| 28 | NetStats | Per-interface counters (40 bytes/entry: rx/tx packets/bytes, rx/tx errors) in `NicInfo` enumeration order — #373 |
| 29 | ServiceState | Service state (state+pid+uptime) |
| 30 | ServiceConfig | Service configuration (start type, restart policy, max failures) |
| 31 | ServiceStatus | Comprehensive status (state+pid+exit count+exit code+failures+uptime) |
| 33 | FsckStatus | FsckStatsRaw — filesystem integrity check results (read-only) |
| 55 | FsckStatusDeep | FsckStatsRaw — like `FsckStatus`, but also reads file content and verifies its CRC32 (`fsck --deep`) (#758) |
| 34 | ProcessId | u32 LE — current process PID |
| 35 | KeyboardInfo | KbdState (modifiers, leds, active_layout_index) — `\Device\Keyboard` |
| 36 | KeyboardCaps | KbdCaps (max_layouts, capabilities, num_layouts) — `\Device\Keyboard` |
| 37 | KeyboardLayouts | [KbdLayoutInfo] — list of loaded layouts on `\Device\Keyboard` |
| 38 | Hostname | System hostname string (null-terminated) — any Ob object, reads from Registry |
| 39 | ProcessArgs | Per-process command-line args (256 bytes, null-terminated) — any valid handle, returns current process args copied atomically at `sys_ob_create(PROCESS)` from `0x41F000` (fixes `0x41F000` data race in pipelines) |
| 40 | TimeZone | `SysTimeZone` (16 bytes: standard/DST offsets + DST window) read from the Registry — `\Global\Info\DateTime` (#357) |
| 41 | LocalDateTime | `SysDateTime` (7 bytes) with the RTC UTC time converted to local using the configured timezone — `\Global\Info\DateTime` (#357) |
| 64 | TimeZoneInfo | `SysTimeZoneInfo` (84 bytes): full fixed config, transition hours, `TimeZoneKeyName` (IANA), effective offset and `dst_active`/`valid` for the current UTC instant — `\Global\Info\DateTime` |
| 42 | ProcessShutdownState | 1 byte: `0` = normal execution, `1` = graceful shutdown requested. Any valid handle; answers for the *calling* process. Set by the Service Manager `stop_service()` and cleared on process exit — #358 |
| 32 | PowerState | PowerSystemState u32 (Active/ShuttingDown/Rebooting/Suspending/Hibernating/Off) — `\System\PowerManager`; returned as a little-endian `u32`. |
| 54 | PowerPlanInfo | `ObPowerPlanInfo` (64 bytes: `active_index`, `plan_count`, `display_timeout_minutes`, `sleep_timeout_minutes`, `hibernate_enabled`, `cpu_policy`, `lid_action`, `power_button_action`, `name[32]`) — active plan snapshot on `\System\PowerManager` (#62). |
| 48 | Random | Fill the buffer from `\Device\Random` (kernel ChaCha20 DRBG). Returns the byte count; at most 4096 bytes per call (#712/M8). |
| 49 | RandomCaps | `SysRandomCaps` (4 bytes: `hw_rdrand`, `hw_rdseed`, `pool_ready`, pad) — `\Device\Random`. Consumers that need a CSPRNG (TLS) fail closed unless a hardware source is reported (#712/M8). |
| 50 | FileSecurity | `ObFileSecurity` (88 bytes: security_id, owner/group length, flags, owner/group SID bytes) for files/directories. Additive ABI extension; `security_id=0` reports the default descriptor (SYSTEM/Administrators). |
| 63 | BootSplash | 1 byte on `\Global\Info\VtInfo` (Key `native_id = 11`): `1` while the bootloader splash is active, `0` when dismissed or never shown. Requires a handle opened with READ access and revalidates the current DACL/token like DismissBootSplash (#1146). |
| 65 | DisplayInfo | `DisplayInfo` (32 bytes: `fb_width`, `fb_height`, `fb_stride`, `fb_format`, `surface_width`, `surface_height`, `flags`, pad) — `\Device\Display`; requires READ access (#465). |
| 66 | MousePoll | Non-blocking drain of 16-byte `MouseEvent` records (`dx: i32`, `dy: i32`, `buttons: u32`, `flags: u32`) from the caller VT mouse ring — `\Device\Mouse`; requires READ access. Returns bytes written (0 when empty). |
| 67 | FontMetrics | `FontMetricsInfo` (24 bytes: `height`, `width`, `ascent`, `descent`, `num_glyphs`, `is_fixed_width`, pad) — any `\Font\<name>` or `\Font\Default`; requires READ access. |
| 68 | FontGlyph | `FontGlyphQuery` (16 bytes: `codepoint`, `buf_size`, pad) overwritten by `FontGlyphResult` (16 bytes: `width`, `height`, `row_stride`, `data_size`) plus `row_stride * height` bitmap bytes — `\Font\<name>`; requires READ access. |

### SMP observability (CpuStats = 24, ThreadStats = 25)

Additive ABI v8 extension: no existing class, struct, or syscall number changed.
Both classes return a size-negotiated snapshot:

```text
buffer = [StatsHeader][Entry; returned]
```

`StatsHeader` (16 bytes, `repr(C)`):

| Field | Type | Meaning |
| ------- | ---- | --------- |
| `version` | u32 | Layout version (currently 1) |
| `total` | u32 | Objects available in this snapshot |
| `returned` | u32 | Objects actually written |
| `entry_size` | u32 | `sizeof(Entry)` for forward-compatible parsing |

The syscall returns the number of bytes written. If `returned < total` the
buffer was too small; retry with a larger buffer. There is no silent truncation.

#### CpuStats (24) — `\Global\Info\CpuInfo`

`CpuStatsEntry` (40 bytes):

| Field | Type | Source |
| ------- | ---- | ------ |
| `interrupt_count` | u64 | `KPRCB.interrupt_count` |
| `context_switch_count` | u64 | `KPRCB.context_switch_count` |
| `timer_tick_count` | u64 | `KPRCB.timer_tick_count` |
| `cpu_id` | u32 | `KPRCB.cpu_id` |
| `apic_id` | u32 | `KPRCB.apic_id` |
| `online` | u8 | 1 if the CPU is in the online set |

Semantics:

- One entry per online CPU (`cpu_local::cpu_count()`).
- Reads are lock-free per-CPU reads of `KPRCB_PAGES[cpu]` (the same mechanism
  `is_pid_running_on_any_cpu` uses). Each field is an aligned scalar (no torn
  word), but the *set* of fields is not one atomic instant: that CPU may update
  a counter between two of our reads. Treat it as a best-effort point-in-time
  sample, not a transactionally consistent snapshot.
- `timer_tick_count` counts timer interrupts. It is **not** CPU busy time. For
  per-process/thread busy time use `ProcessSnapshot` v2 (`cpu_time`); `neotop
  v0.2` computes CPU% from it. This class deliberately exposes no CPU%.
- `interrupt_count` is exposed for ABI completeness, but the kernel currently
  has **no increment site** for it, so it reads 0. `timer_tick_count` and
  `context_switch_count` are maintained.
- `cpu_id` is a scheduler CPU index; `apic_id` identifies hardware. They are not
  assumed equal.
- Online CPUs are currently `0..cpu_count()`: NeoDOS brings APs online
  sequentially and does not support CPU hot-remove.

#### SmpStats (27) — `\Global\Info\CpuInfo`

Fase 3 M3.2. Global work-stealing counters, read from the scheduler's atomics
(`smp::STEAL_ATTEMPTS`, `smp::STEAL_SUCCESS`). Fixed single struct: no header,
no array.

`SmpStats` (24 bytes, `repr(C)`):

| Field | Type | Source |
| ------- | ---- | ------ |
| `version` | u32 | Layout version (currently 1) |
| `_pad` | u32 | Alignment |
| `steal_attempts` | u64 | `smp::STEAL_ATTEMPTS` — every `try_work_steal` call |
| `steal_success` | u64 | `smp::STEAL_SUCCESS` — threads actually migrated |

The syscall returns 24 (the struct size); a smaller buffer is rejected with
`-Inval` (no partial write). `neotop` renders `Work-steal: <success>/<attempts>`
under the process/thread counts.

#### ThreadStats (25) — `\Global\Info\Threads`

`ThreadStatsEntry` (24 bytes):

| Field | Type | Source |
| ------- | ---- | ------ |
| `tid` | u32 | `Kthread.tid` |
| `pid` | u32 | `Kthread.pid` |
| `cpu_id` | u32 | `Kthread.cpu` — CPU the thread is enqueued/running on; follows migration |
| `priority` | u8 | `Kthread.priority` (0 HIGH … 3 IDLE) |
| `state` | u8 | `ThreadState::to_u8` (0 Ready, 1 Running, 2 Blocked, 3 Suspended, 4 Terminated) |
| `cpu_ticks` | u64 | `Kthread.cpu_ticks` — timer ticks charged to this thread |

Semantics:

- Enumerates **all** live KTHREADs, including kernel and per-CPU idle threads
  (idle threads have `pid = 0`). It does not use the Ob namespace, so it is not
  limited to user threads and needs no per-thread Ob object.
- The global scheduler lock is held only while copying thread fields into a
  staging buffer; user memory is written after the lock is released. No
  `Kthread` pointer ever reaches user space (no UAF window).
- Best-effort snapshot: a thread created/terminated concurrently may or may not
  appear, and `Kthread.cpu` can change immediately after the copy (migration).
  At most one snapshot is in flight; a concurrent query returns `-Again` and
  may be retried.
- A snapshot is capped at 128 entries; `total > returned` signals truncation.
- `cpu_ticks` is a **tick counter**, not calibrated time and not a percentage.
  It increments once per timer tick while the thread is the running thread.

#### ProcessSnapshot (26) — `\Global\Info\Processes`

Phase 15-A. A single coherent process+thread inspection snapshot built from
`Scheduler::snapshot_into` (Phase 14-B). Unlike `ThreadStats`, processes and
threads come from **one** scheduler-consistent capture and names are included.

```text
buffer = [ProcSnapshotHeader]
         [ProcessInfoRaw; process_returned]
         [ThreadInfoRaw;  thread_returned]
```

`ProcSnapshotHeader` (32 bytes): `version` (2), `process_total`,
`process_returned`, `thread_total`, `thread_returned`, `process_entry_size`
(48), `thread_entry_size` (56), `flags` (bit0 = truncated).

`ProcessInfoRaw` (48 bytes): `pid: u32`, `name: [u8; 32]`, `thread_count: u32`,
`cpu_time: u64`.

`ThreadInfoRaw` (56 bytes): `tid: u32`, `pid: u32`, `name: [u8; 32]`,
`state: u8` (0 Ready, 1 Running, 2 Blocked, 3 Suspended, 4 Terminated),
`idle: u8`, `is_current: u8`, `_pad: u8`, `cpu: u32`, `cpu_time: u64`.

Semantics:

- Sourced from the logical registries (`Scheduler.eprocesses` /
  `Scheduler.kthreads`), not the run queues. A reaped object does not appear; a
  `Terminated`-but-not-yet-reaped thread does.
- Copied under the global `SCHEDULER` mutex; the lock is released before any
  user-memory write. Read-only, no kernel pointer escapes.
- `cpu` for a Running thread is the `KPRCB.current_thread` owner; otherwise the
  scheduler's `Kthread.cpu` assignment. `is_current` marks the authoritative
  owner (never inferred from `state`).
- `idle` marks per-CPU idle threads (distinct names `idle/0..n`).
- `cpu_time` is the Phase 15-A.1 authoritative **monotonic CPU execution
  counter** (timer intervals): per-thread on `ThreadInfoRaw`, summed over the
  process's threads on `ProcessInfoRaw` (idle threads contribute 0). Two
  snapshots over a measured interval yield a real CPU percentage; the first
  sample has no delta. See `docs/scheduler/scheduler.md`.
- Deterministic ordering: processes by `pid`, threads by `tid`.
- Truncation is explicit (`flags` bit0 and/or `*_returned < *_total`); there is
  no silent loss. At most one snapshot is in flight (`-Again` on contention).
- Names are the bounded Phase 14-A `KernelName` (ASCII, `NAME_MAX = 32`).

##### Version history

| Version | Change |
| ------- | ------ |
| 1 (Phase 15-A) | Initial process+thread snapshot (records 40/48 bytes) |
| 2 (Phase 15-A.1) | Append `cpu_time: u64` to both records (48/56 bytes) |

v2 is **not** byte-compatible with v1 (record and header sizes changed), so
consumers validate `version` *and* `*_entry_size` before parsing; both sides
reject the other's layout rather than misparse it.

#### Process state semantics (`ObProcessInfo.state`)

Class 3 (`Process`) now aggregates its threads' states under the scheduler lock
instead of `thread_count == 0 ? Running : Ready`:

| Value | Meaning |
| ------- | --------- |
| 0 | Ready — no Running thread, at least one Ready |
| 1 | Running — at least one thread Running on some CPU |
| 2 | Blocked — live threads exist, all Blocked/Suspended |
| 3 | Terminated — no live thread |

The struct layout is unchanged.

#### Known limitations (no compatible ABI workaround)

- **Process names**: `Eprocess.name` (Phase 14-A) is the name source; use
  `ProcessSnapshot` (class 26). `ProcessArgs` still returns the *calling*
  process's args, not the queried process's.
- **CPU% / busy time**: `ProcessSnapshot` v2 exposes `cpu_time` (Phase 15-A.1
  monotonic execution accounting); `neotop v0.2` derives CPU% from two samples.
  `CpuStats`/`ThreadStats` still carry only tick counters (not busy time).
- **CPU hotplug**: `online` is derived from the contiguous online range.
- **`sys_ob_enum` truncation**: directory enumeration still has no pagination.
  The new stats classes avoid silent loss via `total`/`returned`; `sys_ob_enum`
  itself is unchanged to preserve ABI v8.

### ob_set_info (RAX=43)

Supported set classes:

| Class | Name | Description |
| ------- | ------ | ------------- |
| 0 | ProcessPriority | Set process priority |
| 1 | ThreadPriority | Set thread priority |
| 2 | ObjectName | Rename object |
| 3 | Security | Set DACL |
| 4 | ProcessTerminate | Kill process |
| 5 | KeyboardLayout | Set layout (1=en, 2=es, 3=de) |
| 6 | VfsRename | Rename VFS file/dir |
| 7 | WriteContent | Write to VFS file at handle offset |
| 8 | SetCwd | Change working directory |
| 9 | SetVolumeLabel | Set volume label |
| 10 | TimerStart | Start timer (oneshot/periodic) |
| 11 | TimerCancel | Cancel running timer |
| 12 | SemaphoreRelease | Increment semaphore count |
| 13 | SectionMapView | Map Section into process address space |
| 14 | SectionUnmapView | Unmap Section view |
| 15 | FileCreate | Create VFS file |
| 16 | FileDelete | Delete VFS file |
| 17 | SetProcessVt | Switch virtual terminal (requires a WRITE handle on `\Global\Info\VtInfo` and a current DACL grant for the caller token) |
| 18 | SocketConnect | Connect TCP socket |
| 19 | SocketBind | Bind UDP/TCP socket |
| 20 | SocketListen | Listen on TCP socket |
| 21 | SocketSend | Send data on socket |
| 22 | SocketClose | Close socket |
| 23 | RegistryCreateKey | Create registry key |
| 24 | RegistryDeleteKey | Delete registry key |
| 25 | RegistrySetValue | Set registry value |
| 26 | RegistryDeleteValue | Delete registry value |
| 27 | SetNicIp | Set NIC IP address and subnet mask |
| 28 | SetNicGateway | Set NIC default gateway (`0.0.0.0` = unset) |
| 29 | SocketBindNic | Pin a socket to a NIC for send-interface selection (u32 LE nic id) — #538 |
| 33 | ServiceStart | Start a service (Stopped/Failed → Starting → Running) |
| 34 | ServiceStop | Stop a running service (Running → Stopping → Stopped) |
| 35 | ServiceRestart | Restart a service (stop + start atomically) |
| 36 | ServiceSetConfig | Modify service configuration (start type, restart policy, max failures) |
| 37 | PowerShutdown | Initiate coordinated system shutdown |
| 38 | PowerReboot | Initiate coordinated system reboot |
| 39 | FsckRepair | Run fsck: payload bit0 = repair, bit1 = deep (verify file content CRCs). Empty payload / `[0]` = check-only (#758) |
| 41 | PowerSetPlan | Switch the active power plan (u32 LE index; Balanced=0, Performance=1, PowerSaver=2); persisted in the Registry (#62) |
| 42 | PowerSetPolicy | Set one policy of the active plan (`ObPowerPolicyUpdate`: `policy_id` + `value`, 8 bytes); persisted in the Registry (#62) |
| 43 | KeyboardSetLayout | Set layout by name (string) — `\Device\Keyboard` |
| 44 | KeyboardSetRepeatDelay | Set repeat delay in ms (u32 LE) — `\Device\Keyboard` |
| 45 | KeyboardSetRepeatRate | Set repeat rate in cps (u32 LE) — `\Device\Keyboard` |
| 46 | KeyboardSetLeds | Set LED state byte — `\Device\Keyboard` |
| 47 | KeyboardSetModifier | Set modifier byte (admin) — `\Device\Keyboard` |
| 49 | SetHostname | Set system hostname (REG_SZ) — any Ob object, admin only |
| 50 | DateTime | Set the system (RTC) clock from a `SysDateTime` (7 bytes) — `\Global\Info\DateTime` only, admin only |
| 51 | SetForegroundProcess | Mark the target Process as the caller VT's foreground process (Ctrl+C target) — used by NeoShell |
| 71 | DismissBootSplash | Dismiss the boot splash and reveal the interactive console (empty payload; target `\Global\Info\VtInfo`; requires `ACCESS_WRITE` on the handle plus a current DACL grant — SYSTEM/Administrators full, interactive sessions write, Users read-only). Idempotent and safe under concurrent calls. — NeoShell/NeoLogon/NeoUI |
| 72 | ProcessActivate | Publish a freshly created suspended process's initial thread Ready (`Suspended -> Ready`) so pipeline stages can start concurrently after setup. Empty payload; target a Process object; idempotent (already active/finished is a no-op success). — NeoShell |
| 73 | TimeZone | Set the validated timezone configuration (`SysTimeZoneConfig`, 84 bytes) and persist it to the Registry; admin only — `\Global\Info\DateTime` |
| 74 | DisplayMapBuffer | Map a writable XRGB8888 surface into the caller's mmap region (`DisplayMap` 16 bytes; returns surface base VA) — `\Device\Display`; requires WRITE access and claims the caller's VT (#465) |
| 75 | DisplayPresent | Present the caller's surface to the GOP framebuffer (`DisplayPresent` 24 bytes; optional damage rect via flags bit0); no-op when the surface VT is inactive — `\Device\Display` (#465) |
| 76 | DisplayFreeBuffer | Release the caller's display surface, unmap its pages and return the VT to text mode (empty payload; idempotent) — `\Device\Display` (#465) |
| 77 | FontLoad | Load a PSF1/PSF2 file from VFS into `\Font\<name>` (`FontLoadInfo`: `path[256]`, `name[64]`, `flags: u32`; bit 0 = make default) — target `\Font` or a Font object; admin only |
| 78 | FontSetDefault | Select an existing loaded font by name as the console default (`name[64]`, NUL-terminated) — target `\Font` or a Font object; admin only |

Process objects carry an explicit lifecycle state (`Initializing`, `Suspended`, `Runnable`, `Running`, `Terminating`, `Quiescent`, `Reclaimed`). `Initializing` processes are private to the kernel scheduler: they are not inserted into `\Process\<pid>`, cannot be opened through the namespace, and both `ProcessActivate` and `ObWait` refuse activation until finalization installs the child security token, argv, inherited standard streams and a per-process SecurityDescriptor. `ProcessActivate` requires a handle opened with `ACCESS_WRITE` and revalidates the current DACL against the caller token; `ObWait` requires `ACCESS_READ` (and `ACCESS_WRITE` for automatic activation of a suspended process). `ProcessTerminate`, `SetForegroundProcess` and priority changes enforce the same handle-right + DACL contract. The per-process DACL grants SYSTEM/Administrators full control, the creator and child tokens full control, and ordinary Users read/query access. Failed finalization/creation rolls back the private objects, namespace entry, user slot and heap slot.

Process creation (`sys_ob_create(PROCESS)`): the child is created `Suspended` and its streams (inherited `0xFF` or explicit open fds), token and argv are installed atomically before the handle is returned. Invalid argv user memory returns `EFAULT` before any process is created; explicit closed stream fds return `EBADF`; failures after process creation terminate/reap the suspended child and release inherited references so no orphan or leaked pipe/object reference remains. Activation happens via `ObWait` or `ObSetInfo(ProcessActivate=72)`.

### ob_enum (RAX=44)

Enumerate a directory fd. Writes `ObEnumEntry` structs (52 bytes each) into the
user buffer. Returns entry count.

```rust
#[repr(C)]
pub struct ObEnumEntry {
    pub id: ObId,
    pub obj_type: u32,
    pub name: [u8; 32],
    pub mode: u16,
    pub _pad: [u8; 2],
    pub size: u32,
}
```

### ob_wait (RAX=45)

Wait on one handle (`count` must be `1`), with wait type (`0` = default/read,
`2` = writable; other values are rejected) and timeout in ms (`0` =
indefinite).

- **Process**: signaled when the child exits; an already-exited process returns
  immediately. ObWait is also the activation hand-off for a newly created
  `Suspended` child.
- **Pipe**: signaled when data is available (pipe read end).
- **Event**: signaled on `set` (manual-reset stays set until cleared). Each
  Event wait records its exact `ObId`; destroying that object aborts only its
  bound waiters with `WAIT_ABORT_RESULT_NOT_FOUND` (using an ObId-specific
  deferred ring when the scheduler lock is contended). Type-level liveness is
  reserved for direct kernel waits by event type, and post-block object lookup
  closes the check-then-destroy race.
- **Timer**: signaled on expiry against an absolute monotonic deadline in ms,
  so contended/skipped ticks catch up without drift; periodic timers advance to
  the next future period and coalesce pending. `TimerCancel` cancels only a
  `Running` timer (returns false for Idle/Expired/free) and does not clear an
  already-expired one-shot signal; `TimerStart` re-arms and clears it. Public
  timer ids are never reused. Expiry publishes a consumable pending signal
  under the timer manager; `ObWait` atomically consumes it or blocks with its
  deadline armed under `SCHEDULER -> TIMER_MANAGER`, so an expiry before
  registration is never lost. Periodic expiries wake one waiter per consumable
  signal; an expired one-shot stays latched for all waiters until Start/free.
- **Thread**: signaled on termination (join); an already-terminated or absent
  thread returns immediately (#1138).
- **Semaphore**: signaled when count > 0.
- **Socket**: Connect/Accept/Read by default; with type `2`, Write (TCP send
  buffer has space).

Returns `0` when signaled, `-ETIMEDOUT` (`-17`) when a finite timeout expires,
`-EBADF` for closed/invalid handles, and other negative errors for invalid
arguments or unsupported object types. Finite deadlines are tracked per waiter
(`magic + tid`) so concurrent waits on the same object do not collide; real
readiness wakes clear the timeout state and deadline. The caller must pass an
explicit `R8` value (0 for indefinite) — uninitialized argument registers are
never inherited from userspace stubs (#1138).

Non-blocking check: Pipe, Semaphore, and Timer perform an immediate check
before entering the KWait block path. This prevents unnecessary context
switches.

### ob_destroy (RAX=46)

Delete an object from the namespace and object table. Calls `on_destroy()` if
the object has a custom `ObOperations` impl. Fails with `-RefCountHeld` if the
refcount indicates open handles or namespace children.

## URN Integration

URN is a frontend of Ob — all URI schemes (`file://`, `device://`,
`registry://`, `kobj://`) resolve via `ob_open_path()` internally.

```rust
// URN resolving:
//   "file://C:/foo.txt"  ->  ob_open_path("\\Global\\FileSystem\\C:\\foo.txt")
//   "device://Tcp"       ->  ob_open_path("\\Device\\Tcp")
//   "registry://..."     ->  ob_open_path("\\Registry\\...")
```

`UrnHandle` wraps a kernel fd returned by `ob_open_path()`. There are 19
dedicated URN tests.

## Display Object (`\Device\Display`, #465)

`\Device\Display` is a kernel-created singleton (`ObType::Display = 24`) that
exposes a user-mode software surface and presenter:

- `ObOpen` with READ gives `DisplayInfo` (class 65); WRITE is required for
  map/present/free.
- `DisplayMapBuffer` (74) accepts `{ width, height, format, pad }` (0 = native
  framebuffer dimensions, format `1 = XRGB8888`), claims the caller's VT in
  graphics mode, allocates a process-owned VMA in `0x2000_0000..0x2100_0000`
  and returns its base VA. Mapping twice with the same geometry returns the
  existing VA.
- `DisplayPresent` (75) scales nearest-neighbour from the surface to the
  current GOP mode (e.g. 320×200 → 800×600) and converts XRGB8888 to the
  framebuffer format. It is a no-op while the surface VT is inactive.
- `DisplayFreeBuffer` (76) unmaps/frees the surface and returns the VT to text
  mode; process exit performs the same cleanup automatically. While a VT is in
  graphics mode the text console updates its shadow buffer but suppresses
  framebuffer output, cursor blinking and text redraws; switching back redraws
  from the shadow buffer.

## Mouse Input Object (`\Device\Mouse`)

`\Device\Mouse` is a kernel-created input device (`ObType::Mouse = 25`).
PS/2 mouse packets are decoded directly from the IRQ12 path (like the keyboard
IRQ path) into a bounded per-VT lock-free ring drained by `MousePoll`
(class 66). NEM input drivers may also inject normalized events via the HST
`hst_push_mouse_event` bridge:

- `dx`/`dy` are relative screen deltas (positive right/down), `buttons` is a
  bitmask (`1` left, `2` right, `4` middle), `flags` is reserved (0).
- `MousePoll` drains up to `buf_size / 16` events and returns bytes written,
  or 0 when the ring is empty. It is non-blocking and requires a READ handle
  on `\Device\Mouse`; events go to the caller's active VT.

## Font Objects (`\Font\`)

The kernel Font Manager (`neodos-kernel/src/graphics/font.rs`) parses PSF1 and
PSF2 fonts and registers loaded fonts as `ObType::Font = 26` objects under
`\Font\`. `\Font\Default` is a sentinel (`native_id = u32::MAX`) that always
resolves to the active default font; `\Font\Cascade\` is reserved for a future
fallback chain. Font objects are kernel-created only.

- Boot loads the embedded 8x16 PSF fallback before VFS is available, then
  reads `FontManager\FontPath` (`C:\NeoDOS\System\Fonts`) and
  `FontManager\DefaultFont` (`Vga8x16`) from
  `\Registry\Machine\System\CurrentControlSet\Services\FontManager`,
  enumerates every `.psf` in `FontPath` and registers each as
  `\Font\<file-stem>`, then selects `DefaultFont`.
- `FontMetrics` (67) and `FontGlyph` (68) expose dimensions and glyph bitmaps
  to Ring 3 (`libneodos::font`); `FontLoad` (77) and `FontSetDefault` (78)
  are admin-only mutations.
- The text console uses the default font's cell width/height for layout,
  scrolling, cursor placement and shadow-buffer redraws.
- The GUI (`ui-kit`) embeds the PSF assets from `data/fonts/`, exposes
  `Small`/`Normal`/`Large` faces and selects its default face from
  `FontManager\DefaultFont` with a 8x16 fallback.

## ObError Codes

| Value | Name | Meaning |
| ------- | ------ | --------- |
| 0 | Success | Operation succeeded |
| -1 | NotFound | Object path not found |
| -2 | AlreadyExists | Object already exists at path |
| -3 | InvalidParam | Bad argument |
| -4 | RefCountHeld | Object has active references |
| -5 | OutOfMemory | Allocation failure |
| -6 | AccessDenied | Security check failed |
| -7 | NotSupported | Operation not supported for this type |
| -8 | InvalidType | Wrong ObType for operation |
| -9 | TableFull | Object table capacity exhausted |

## Migration from KOBJ

The legacy `kobj/` subsystem was eliminated in v0.46. All objects now use the
Ob architecture. The mapping is straightforward:

```text
KObjType::X           ->  ObType::X
kobj_register(t,n,id) ->  ob_create_object(t,n,id,0,None)
kobj_lookup(id)       ->  ob_lookup(id)
```

## Detailed Architecture Reference

For the complete design history, evolution from KOBJ v1 through Ob unification,
namespace design rationale, and future roadmap, see:
**`docs/kernel/obj-arch.md`** — historical design companion document.

### Frozen Design Decisions

The following are locked decisions for the Ob architecture (archived from
`obj-arch.md` §15):

1. **ObObject is mandatory.** Every kernel resource MUST be an `ObObject` in the
   global object table. No parallel resource tracking outside Ob.
2. **ObId is unique and never reused.** `next_id` increments monotonically.
3. **ObType enum is the unique discriminator.** No second enum, no type punning
   via native_id. Adding a new resource type means adding one variant to
   `ObType`.
4. **All handles are ObHandles.** HandleEntry stores only `object_id: ObId` and
   `offset: u64`. The old per-type kind field is eliminated.
5. **sys_close works via Ob.** Closes the handle, calls `ob_release_object`,
   triggers `on_destroy` if refcount reaches zero.
6. **Ob namespace is hierarchical.** Paths like `\Global\FileSystem\C:\...`.
   No flat namespace.
7. **Security is integrated into Ob.** `SeAccessCheck` is called on
   `ob_open_path`. Every object has a DACL.
8. **URN is a frontend of Ob.** All URI schemes resolve via `ob_open_path()`.
9. **Migration is incremental.** Legacy syscalls coexist with Ob syscalls during
   migration. No flag day.
10. **ObOperations trait is the extension point.** Custom `on_destroy` for
    type-specific cleanup. The trait can grow new methods as needed.

## Stabilization contract (audit follow-up)

- `ObQueryInfo(Process)` requires handle `ACCESS_READ` plus live `ob_check_access`; a missing/reclaimed EPROCESS or a `Terminating`/`Quiescent`/`Reclaimed` lifecycle state reports `state = 3` (Terminated), while `Initializing`/`Suspended` reports `2` (Blocked). Only non-terminated threads participate in live-state aggregation. `ObQueryInfo(Thread)` accepts Process or Thread handles, requires READ + live DACL, and reports `state = 4` (Terminated) rather than Ready when no live KTHREAD exists.
- Process finalization installs SD/token/argv/stdio and reserves the creator handle/reference under one scheduler critical section before `\Process\<pid>` becomes visible; every failure path rolls back state, stdio entries, handle slots and namespace insertion.
- Per-process user stacks are owned by a `UserStackTable` independent of
  `thread_count`: unique disjoint regions with guard pages are reserved before
  creation, activated only after mapping, and returned to `Free` only after the
  reaper confirms quiescence and sanitizes the pages. Kernel stacks are
  registered in the live-stack registry and allocated without large stack
  temporaries; the kernel heap range is reserved from the buddy allocator.
- Session tokens carry a monotonic `session_generation` validated against the
  lock-free per-slot `(generation, active)` record; destroy, logoff and rebind
  advance/invalidate it so stale or inherited tokens never revalidate across
  session-id reuse. Lock clears the published Active bit (revoking tokens) for
  the same still-bound incarnation; Unlock re-authenticates and restores Active
  only for that exact object/generation. Legacy SYSTEM/session 0/1 tokens remain valid.
- Page-table frames are registered in a lock-free ownership bitmap; root
  installation is serialized with teardown, map rollbacks validate current
  entries and retry shootdown before freeing, and failed shoots quarantine
  frames instead of returning them to the buddy allocator.
- `ObCreate(Thread)` creates a single authoritative Thread object (`thread/<tid>`) with an owner/DACL, validates that the entry lies in the process code slot, allocates a distinct 64 KiB stack slice under the process stack top (initial + 3 additional threads), reserves the caller handle and only then publishes the thread Ready. Multiple user threads beyond the four slots fail with `NoMem` rather than sharing a stack.
- User `ObCreate` rejects protected namespace paths (`\Process`, `\Ob`, `\Device`, `\Service`, `\Session`, ... except trusted internal Session/Service paths and VFS directory operations under `\Global\FileSystem`). Process image loading validates every ancestor directory for `ACCESS_EXECUTE` and the image for `ACCESS_READ|ACCESS_EXECUTE` using the caller token; a non-root caller with a vanished parent fails closed instead of inheriting SYSTEM.
- Socket waits are level-triggered: post-block rechecks wake normally on readiness or wait-reason change (`SocketConnect` to `SocketRead`), while socket disappearance aborts with a staged `EBADF` result (never synthetic success). `ObType::Socket` objects register `SocketObOps` so final reference release (generic handle close, ObClose, or process teardown) atomically marks the socket and current accepted children closed, closes open TCP connections, frees the native sockets and aborts blocked waiters; explicit `SocketClose` uses the same destroy path and remains idempotent. `socket_free` aborts every removed socket and accepted child (deferred abort when SCHEDULER is held); UDP delivery wakes readers; `socket_connect` returns failure if TCP has no connection object or `tcp_connect` fails.
