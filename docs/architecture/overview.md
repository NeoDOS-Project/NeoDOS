# NeoDOS Architecture

This document describes the *current* NeoDOS boot/runtime architecture as implemented in the repository.

> **⚠️ NUEVA GUÍA ARQUITECTÓNICA:** Para la visión a largo plazo (v0.40 → v1.0), el plan director,
> el diagnóstico de arquitectura, el roadmap por versiones y las decisiones de diseño estratégicas,
> consultar [`vision.md`](vision.md).
>
> Este documento describe el estado actual. El documento de visión describe hacia dónde vamos.

## v0.57.0 — Kernel Foundation

Esta release consolida el aislamiento por proceso (PML4/CR3 privados), el modelo
de memoria virtual y TLB, el scheduler SMP (bitmap online, terminación remota
diferida, locks de timer/semáforo sin inversión), el endurecimiento de ACL/
sesiones/secciones, el ciclo de vida NEM y el watchdog NMI independiente del
tick. La ABI pública se mantiene en v8 y NEM sin cambios incompatibles.

## Boot Flow

```text
UEFI Firmware (OVMF)
  └─ parses GPT → finds ESP → loads `bootloader.efi` from `/EFI/BOOT/BOOTX64.EFI`
       ↓
NeoDOS Bootloader (UEFI application)
  - initializes UEFI services + logging
  - initializes GOP framebuffer info (validated RGB/BGR, BltOnly/Bitmask rejected)
  - loads `kernel.elf` from the ESP (FAT32 partition) and validates its
    `.neodos.boot` boot ABI marker before loading/jumping
  - loads ELF PT_LOAD segments into memory
  - loads NeoDOS FS image into memory (RAM disk)
  - reads optional `boot.cfg` (max 4096 bytes, warning + defaults on errors)
  - calls ExitBootServices and captures the final UEFI memory map
  - calls the kernel entry point as: extern "sysv64" fn(*const BootInfo) -> !
       ↓
NeoDOS Kernel (x86_64-unknown-none)
  - entry: validate BootInfo header (magic, boot ABI version, struct_size) from
    the raw pointer before reading any other field; halt with LED/serial on mismatch
  - graphics init + RAM disk + serial + VGA console
  - CPU structures (GDT/IDT/MSI/PIC)
  - timers: HPET (ACPI, includes ACPI power init: RSDP→FADT→S5/reset) → APIC timer
  - PS/2 controller init
  - physical memory init (UEFI mem map → buddy frame allocator)
  - watchdog init (A3.3)
   - kernel heap allocator init (slab allocator + linked_list_allocator fallback)
   - PHASE 2.759: Object Manager (Ob) init (`object::init_object_manager`)
   - PHASE 2.7595: Timer Manager init (64 slots, `object::timer::init_timer_manager`)
   - PHASE 2.76: Ob namespace init — root `\` + standard dirs (`\Device`, `\Global`, `\Registry`, etc.) + `\Global\Info\*` virtual objects
   - PHASE 2.765: Power Manager init (initial Ob object `\System\PowerManager`)
   - PHASE 2.77: Security subsystem init (default tokens)
   - SMP: INIT-SIPI-SIPI + per-CPU KPRCB + IPI infrastructure (PHASE 2.8 + 2.9)
   - I/O APIC: detect from MADT, disable PIC, route ISA IRQs 0/1/4/12 (PHASE 2.91)
   - enable interrupts (STI)
   - custom kernel page tables (4 GiB supervisor identity map, demand-paging heap/mmap split) + per-process PML4 roots installed on context switch
   - heap/mmap demand-paging split (PHASE 6 / PHASE 3): 16×2 MB huge pages → 4 KB PTEs
   - TEB page mapping at 0x7000 USER_ACCESSIBLE for SEH (PHASE 6.1)
   - PCIe ECAM init: read MCFG → map MMIO as UC- → activate ECAM (PIO fallback) (PHASE 2.3)
   - ATA boot stub (BootAta) + AHCI probe + NVMe probe + VirtIO probe (PHASE 3)
   - Page Cache init (128×4 KB = 512 KB, hash + LRU) + GPT scan → IoStacks for NeoDOS + ESP (PHASE 3)
   - NeoDOS FS mount on `\Device\NeoDosVolume0` → C: (PHASE 3)
   - FAT32 ESP mount on `\Device\EspVolume0` → A: (PHASE 3)
   - Input Manager init (VT subsystem, A4.4)
   - Keyboard Manager init (PHASE 3.875): NeoKBD loads layouts, creates \Device\Keyboard
   - Driver Isolation Layer (PHASE 3.80, X4): 16×1 MB slots @ 0x30000000
   - Driver Manager (PHASE 3.85): escaneo PCI → matching declarativo (manifest.rs) →
     carga selectiva solo de drivers con hardware detectado (device/ + driver_manager.rs)
   - AHCI port reclaim — BootAhci DMA register fix after NEM AHCI init (PHASE 3.86)
   - NEM bridges + DLL loader (PHASE 3.87): RTC bridge, hot reload, NXL region + loading
   - Networking init (PHASE 3.88): ARP cache, \Device\Tcp/\Device\Udp. NICs via NEM drivers
   - Cm Registry init (PHASE 3.881): mount SYSTEM hive, create \Registry tree
   - Default registry values (PHASE 3.881b): `ensure_boot_defaults()` + `ensure_language_default()` — NeoInit/Service defaults if hive empty
   - Service Manager init (PHASE 3.882): load service definitions from Registry, create \Service\ namespace, resolve dependencies
   - Power Manager runtime init (PHASE 3.883): load plans and policies from Registry
   - ABI validation + ABI freeze check (PHASE 3.9)
   - Kernel self-tests + netpump kernel-thread spawn + benchmarks (PHASE 4)
   - Auto-start services (PHASE 4): start System/Auto services in dependency order
   - NeoInit (PID 1) starts the configured Ring 3 shell, desktop.nxe by default;
     the desktop can launch neoshell.nxe for user commands
```

## Disco único GPT

Todo el sistema cabe en una sola imagen de disco con tabla de particiones GUID (GPT):

```text
┌──────────────────────────────┐
│  LBA 0:  Protective MBR     │
│  LBA 1:  GPT Header         │
│  LBA 2–33: Partition Table  │
│  LBA 34–2047: (alignment)   │
│  LBA 2048–206847: ESP/FAT32 │  ← bootloader.efi + kernel.elf
│  LBA 206848–227327: NeoDOS  │  ← Sistema de archivos NeoDOS
│  ... backup GPT ...         │
└──────────────────────────────┘
```

La imagen se genera con NeoDev (`neodev build --image`, implementado en `neodev/src/image.rs`),
que utiliza `sfdisk` (util-linux) para crear la tabla GPT y luego copia los datos de cada
partición en su offset correcto.
El kernel incluye `drivers/storage/gpt.rs` que parsea la tabla y encuentra la partición NeoDOS
por su GUID de tipo (`EBD0A0A2-B9E5-4433-87C0-68B6B72699C7`).

> **Propuesta de rediseño:** el layout interno de `C:` y su migración a una
> arquitectura estilo NT se describen en [Disk Layout](disk-layout.md).

## ATA, PCI DMA y AHCI

El kernel usa una arquitectura de dos niveles para ATA:

### Boot stub (`neodos-kernel/src/drivers/hw/ata.rs`)

`BootAta` — PIO only, primary channel only. Used during early boot (PHASE 3.6–3.8) for GPT
parsing, NeoDOS superblock read, and block cache warmup before NEM drivers are loaded.

### NEM v3 standalone driver (`drivers/ata/` → `ata.nem`, SYSTEM category)

Full-featured ATA driver loaded at PHASE 3.85 by the boot loader. Scans PCI for IDE controller
(class 0x01, subclass 0x01) with bus-master capability (prog-if bit 7). Enables bus-master bit
in PCI command register. Initializes primary + secondary channels. Supports DMA read/write (via
PRDT, up to 8 sectors / 4 KB) and PIO multi-sector fallback. Each active channel registers a
block device via `hst_register_block_device()` with the kernel's `NemBlockDevice` registry.

### AHCI fallback

If an AHCI controller is found after PCI scan, the storage manager uses AHCI in preference to
ATA. The AHCI driver uses DMA polling per port with separate buffers, supports ATA (READ/WRITE
DMA EXT) and ATAPI (PACKET + READ_10 CDB). If AHCI has no active ports, falls back to ATA boot
stub (or NEM ATA driver once loaded).

`base_lba` se configura en `main.rs` después de parsear la GPT.

## RAM Disk

The bootloader loads the NeoDOS filesystem image into memory (as a raw byte buffer) and passes the address/size in `BootInfo`. The kernel stores these in `globals::RAM_DISK_BASE` / `RAM_DISK_SIZE` and provides `globals::ram_disk_buf() -> Option<&[u8]>`. The RAM disk is used during boot to load the NeoDOS FS and user binaries.

## Boot ABI (`BootInfo`)

The boot ABI types and validation live in the shared `no_std` crate
`libboot-abi` (`libboot-abi/src/lib.rs`); both the bootloader and the kernel
depend on it as a path dependency (no duplicated structs).

The bootloader passes a pointer to `BootInfo` using the System V AMD64 ABI:

- `RDI` = `*const BootInfo`

`BootInfo` (120 bytes for `BOOT_ABI_VERSION = 2`, align 8) starts with a stable
16-byte `BootHeader`:

- `magic: u32` — must be `0x4E444F53` ("NDOS")
- `abi_version: u32` — `BOOT_ABI_VERSION = 2` (binary layout contract)
- `struct_size: u32` — `BOOTINFO_STRUCT_SIZE = 120` (must match `size_of`)
- `release_version: u32` — product release code (`0x00MMmmPP`), informational only

Remaining fields:

- `fb_info: FramebufferInfo` (48 bytes: base, size, width, height, stride, bpp, format, flags)
- raw pointer to the final UEFI memory map buffer plus its metadata (`size`, `desc_size`, `desc_version`)
- `fs_image_addr: u64` / `fs_image_size: u64` — RAM disk buffer location
- `acpi_rsdp_addr: u64` — ACPI RSDP (0 if not found)

`rust_start` rejects null/misaligned pointers and validates magic, boot ABI
version and `struct_size` from the raw header before creating a `&BootInfo` or
reading any other field; an incompatible layout is rejected with a distinct LED
code, raw serial diagnostic and halt. A
release-version mismatch is only logged as a warning. The bootloader also
validates the kernel's required `.neodos.boot` marker (`magic = "NDOSABI\0"`,
ABI version, struct size) from the ELF section table before jumping, so an old
kernel is rejected before execution.

The memory map buffer is intentionally leaked by the bootloader after `ExitBootServices` so the kernel can read it.

## Memory Model (Current)

- Kernel link/entry address starts at `0x4000000` (see `neodos-kernel/kernel.ld`).
- Custom paging identity-maps the first 4 GiB.
- **User heap**: 192 MB virtual range `0x10000000..0x1C000000`, organised as 16 × 12 MB slots. At boot `init_heap_demand_paging()` splits each 2 MB huge page into 4 KB page tables. Physical frames are allocated on demand by the page fault handler when user-space touches a new page.
- **Demand paging**: The page fault handler (`idt.rs`) checks if the faulting address falls in the heap range; if so, it calls `handle_heap_page_fault()` which walks the 4 KB page tables and allocates a physical frame via `allocate_frame()` marked as `USER_ACCESSIBLE`. On heap shrink (`sys_brk`), `heap_free_range()` unmaps pages and returns frames to the frame allocator. `heap_alloc_page()` touches pages to trigger page faults.
- The frame allocator manages physical memory via a buddy allocator (`memory/buddy.rs`) with 11 order levels (4 KB → 4 MB). Detects total RAM from UEFI memory map — no hard limit, supports >4 GB natively.
- The `MEM` shell command (Ring 3 `NEOMEM.NXE` from `userbin/neomem/`) reports totals derived from the UEFI memory map with reservations applied:
  - first 1 MiB
  - kernel image (`__kernel_start..__kernel_end`)
  - framebuffer range

## Driver Architecture (v0.16+)

NeoDOS implements a **layered driver architecture**. Built-in kernel drivers go through `HAL ABI v0.4`; NEM drivers are native Ring-0 code loaded into isolated regions and may program MMIO directly through the exported primitives. Capabilities gate the `hst_*` entry points, not arbitrary instructions: treat them as fault-isolation/cooperative policy, not a security sandbox at the level of Ring 3/IOMMU.

```text
┌──────────────────────────────────────────────────────────┐
│                    Drivers (NEM v3 / built-in)            │
│   AHCI · ATA · PS/2 · FAT32 · RTC · PCI · NVMe · USB    │
│   null · echo · timer_listener · reference drivers       │
└─────────────────────────┬────────────────────────────────┘
                          │ Event Bus v2 (56-byte Event struct)
┌─────────────────────────▼────────────────────────────────┐
│                    Event Bus v2                            │
│   src/eventbus/mod.rs — priority queues, filters,         │
│   2 priority levels (high 16, normal 64 slots)            │
│   18 event types, 64 handlers max, dynamic payload        │
│   dispatch from scheduler (NEVER in IRQ context)          │
└─────────────────────────┬────────────────────────────────┘
                          │ 29 primitives extern "C"
┌─────────────────────────▼────────────────────────────────┐
│              HAL ABI v0.4                                  │
│   src/hal/x64/ — cpu, io, mem, irq, time                 │
│   Port I/O · CPU control · Page memory · IRQ · Timer      │
└─────────────────────────┬────────────────────────────────┘
                          │ inb/outb, STI/CLI, alloc_page, etc.
┌─────────────────────────▼────────────────────────────────┐
│                    Hardware (x86_64)                       │
│   PIT · COM1 · PS/2 · PCI · Framebuffer · ATA · AHCI     │
└──────────────────────────────────────────────────────────┘
```

---

### 0. Object Manager — Ob (`src/object/`)

Unified object manager system for creating, tracking, referencing, and enumerating kernel objects. Replaces legacy KOBJ (eliminado en v0.46). Includes hierarchical object namespace with symbolic links (NT5), case-insensitive path lookup, and VFS mount point integration.

| Concept | Location | Description |
| --------- | ---------- | ------------- |
| **ObObject** | `src/object/mod.rs` | Per-object metadata: ObId (u64), ObType, 128-byte name, refcount, flags, native_id, ObOperations callbacks |
| **ObObjectTable** | `src/object/mod.rs` | Dynamic `Vec<Option<ObObject>>`, no hard limit, protected by `spin::Mutex`, global via `lazy_static!` |
| **ObType** | `src/object/types.rs` | Enum (u32): Unknown(0), Process(1), Driver(2), Device(3), Pipe(4), EventBus(5), BlockDevice(6), Filesystem(7), MemoryRegion(8), Symlink(9), MountPoint(10), Directory(11), Key(12), Event(13), Semaphore(14), Timer(15), Thread(16), Section(17), Socket(18), Session(19), Service(20), PowerManager(21), KeyboardDevice(22) |
| **Namespace** | `src/object/namespace.rs` | Hierarchical `\`-rooted tree with `DirectoryObject` nodes, `BTreeMap`-backed children, case-insensitive keys. Standard dirs: `\Device`, `\DosDevices`, `\Global`, `\Driver`, `\FileSystem`, `\Ob`, `\Registry`, `\Process` |
| **Symlinks** | `src/object/namespace.rs` | `SymlinkEntry` in namespace nodes, max 10 hop resolution with loop detection |
| **Mount points** | `src/fs/vfs/mount.rs` | `MountManager` owns the Ob projection (`MountPoint`, `FilesystemType`, `\DosDevices` symlink) for `Vfs.drives[]`; `verify_mount_consistency()` checks both tables after boot |
| **Public API** | `src/object/mod.rs` | `ob_create_object()`, `ob_destroy_object()`, `ob_lookup()`, `ob_open_object(id)`, `ob_close_object(id)`, `ob_reference()`, `ob_dereference()`, `ob_count()`, `ob_enum_snapshot()`, `ob_open_path(path, token, access)` |
| **Namespace API** | `src/object/namespace/` | `ob_insert_object()`/`ob_remove_object()`, `ob_lookup_path()`, `ob_create_directory()`, `ob_enumerate_namespace()`, `ob_insert_symlink()`, `ob_find_path_by_id()`, `normalize_path()` |
| **Integration** | | Processes, drivers, pipes, timers, semaphores and sections register during creation and unregister when destroyed. Mount points register via `vfs_mount()` during boot |
| **CLI** | | `KOBJ` via Ring 3 `kobj.nxe` (ob_enum RAX=44) — lists all namespace objects |

The Ob registry is populated at boot by driver loading and at runtime by process/pipe/timer/semaphore/section creation. Objects are removed when their lifecycle ends (process exit, driver unload, pipe close, timer/semaphore free). Directory entries for `\Device`, `\DosDevices`, `\Global`, `\Driver`, `\FileSystem`, `\Ob`, `\Registry`, `\Process` are created at boot via `init_object_namespace()`. MountPoints for `C:` (NeoDOS FS) and `A:` (FAT32 ESP) are registered during PHASE 3.

---

### 1. HAL ABI v0.4 — raw/safe split (`src/hal/`)

Lowest kernel layer. All inline assembly confined to `src/hal/` (55 asm calls). Zero `asm!()` outside.

| Layer | Module | Contents |
| ------- | -------- | ---------- |
| **raw** | `hal/raw/` | Bare asm primitives: `raw_read_msr`, `raw_write_msr`, `raw_pause`, `raw_sti/cli`, `raw_halt`, `raw_read_tsc`, `raw_cpuid`, `raw_read_cr0/2/3/4`, `raw_write_cr3`, `raw_invlpg`, `raw_invpcid`, `raw_read_rflags`, `raw_lgdt/lidt/ltr`, `raw_set_segment_regs`, `raw_gs_read/write_u64/u32/u16/u8`, `raw_inb/outb/inw/outw/inl/outl`, `raw_rep_stosd` |
| **safe** | `hal/safe/` | Type-safe wrappers: `Msr` trait with `read_msr<T: Msr>()` / `write_msr<T: Msr>()`, MSR constants (`GS_BASE`, `APIC_BASE_MSR`, `EFER`), `IsSafe` flag, `read_cr2()` |
| **x64 ABI** | `hal/x64/` | Extern "C" ABI surface (29 primitives), delegates to `hal/raw`. `cpu.rs`, `io.rs`, `mem.rs`, `irq.rs`, `time.rs`, `irql.rs`, `mod.rs` |

**Extern "C" primitives (ABI surface):**

| Module | Primitives |
| -------- | ------------ |
| CPU | `enable_interrupts()`, `disable_interrupts()`, `halt()`, `poweroff()`, `reboot()`, `read_cr2()`, `read_cr3()`, `write_cr3()`, `flush_tlb()`, `interrupts_enabled()`, `hlt_once()` |
| Port I/O | `inb()`, `outb()`, `inw()`, `outw()`, `inl()`, `outl()` |
| Page Memory | `alloc_page()`, `free_page()`, `map_page()`, `unmap_page()`, `memory_barrier()` |
| Interrupts | `register_irq()` (stub), `ack_irq()` |
| Timing | `get_ticks()`, `increment_ticks()`, `sleep_hint()` |
| IRQL | `raise_irql()`, `lower_irql()`, `current_irql()`, `at_or_above_dispatch()`, `IrqMutex<T>`, `at_dispatch()` |

Non-ABI helpers (Rust ABI): `without_interrupts()` (legacy), `walk_ptes_4k()`, `cpu_info()`.

CPU initialization code (GDT, IDT, PIC, paging) stays in `arch/x64/` — it is architecture-specific and not part of the HAL contract.

---

### 2. Event Bus v2 (`src/eventbus/mod.rs`)

**Centralized event routing layer** with priority queues, subscription filters, dynamic payload, and backpressure. Transforms raw IRQs into normalized events.

**`Event` structure** (56 bytes, `#[repr(C)]`, ABI-stable for NEM drivers):

```rust
struct Event {
    event_id: u64,       // monotonically increasing
    event_type: u32,     // TIMER_TICK, KEYBOARD_INPUT, etc.
    source: u32,         // SOURCE_HAL, DRIVER, KERNEL, USERLAND
    timestamp: u64,      // HAL tick at push time
    device_id: u32,
    driver_target: u32,
    data0: u64, data1: u64,
    flags: u32,          // URGENT, BROADCAST
}
```

**18 event types (FROZEN v0.42 — types 0–17 MUST NOT be reassigned):**

| Constant | Value | Description |
| ----------- | ------- | ------------- |
| `EVENT_TIMER_TICK` | 0 | Timer tick (PIT IRQ0) |
| `EVENT_KEYBOARD_INPUT` | 1 | Key pressed (PS/2 IRQ1) |
| `EVENT_SERIAL_DATA` | 2 | Serial data received |
| `EVENT_DISK_IO_COMPLETE` | 3 | Disk operation complete |
| `EVENT_PROCESS_EXIT` | 4 | Process terminated |
| `EVENT_DRIVER_LOADED` | 5 | Driver loaded |
| `EVENT_DRIVER_CRASH` | 6 | Driver crashed |
| `EVENT_POLICY_VIOLATION` | 7 | Policy violation |
| `EVENT_FS_MOUNTED` | 8 | Filesystem mounted |
| `EVENT_KEYB_LAYOUT` | 9 | Keyboard layout switch |
| `EVENT_RTC_READ` | 10 | RTC read request |
| `EVENT_RTC_DATA` | 11 | RTC data ready |
| `EVENT_SHUTDOWN` | 12 | System shutdown request |
| `EVENT_DRIVER_UNLOAD` | 13 | Driver unload request |
| `EVENT_DRIVER_UNLOAD_ACK` | 14 | Driver unload acknowledgement |
| `EVENT_NMI_WATCHDOG` | 15 | NMI watchdog timeout |
| `EVENT_MOUSE_INPUT` | 16 | PS/2 mouse raw bytes |
| `EVENT_NETWORK_PACKET` | 17 | NIC received a packet |
| `EVENT_RTC_WRITE` | 32 | RTC write request (kernel → rtc.nem) |
| `EVENT_USER` | 0x2000 | User-defined event base |
| `EVENT_WILDCARD` | 0xFFFFFFFF | Matches any type |

**Internal architecture:**

- **Priority queues**: Two lock-free SPSC ring buffers — **high** (16 slots) for timers/IRQ completions, **normal** (64 slots) for system events. High queue drained first in all dispatch paths.
- **Handlers**: Up to 64 callbacks `fn(&Event)`, protected by `Mutex<[Option<RegisteredHandler>; 64]>`. Each handler has an `EventFilter` (event_type, source_mask bitfield, device_id).
- **Subscription**: `register_handler_v2(filter, callback, name)` with structured `EventFilter`. v1 `register_handler(type, callback, name)` creates a type-only filter (backward compatible).
- **Dynamic payload**: `push_event_with_dyn_payload()` allocates a copy on the kernel heap, stores pointer in `data0`/`data1`, and auto-frees after dispatch via the handlers table.
- **Backpressure**: When a queue is full, `push_event()` returns `Err(())` — producers must handle. `ERR_EVENT_BUS_FULL` constant (−16) for NEM drivers.
- **Unregistration**: `unregister_handler(callback)` or `unregister_handler_by_name(name)`.
- **Dispatch**: `dispatch_one()` / `dispatch_pending()` — **never** executed in IRQ context. Called from: (1) `clear_need_resched()` on every syscall return, (2) idle loop, (3) shell input loop.
- **IRQ integration**: `push_event()` from PIT IRQ0 (timer tick) and PS/2 IRQ1 (keyboard) — all lock-free pushes.
- **Isolation**: No driver execution in IRQ context. No recursive dispatch. Events immutable after enqueue.

**API:** `push_event()`, `push_event_with_dyn_payload()`, `register_handler()`, `register_handler_v2()`, `unregister_handler()`, `unregister_handler_by_name()`, `dispatch_pending()`, `dispatch_one()`, `handler_count()`, `queue_available()`.

---

### 3. NEM v3 — Driver Format (`src/drivers/nem/format.rs`)

NeoDOS Driver Format v3. 80-byte header + sections (text, rodata, data, bss) + relocation table + symbol table + string table.

**`NemHeaderV3` (80 bytes):**

```text
Offset  Size   Field              Description
0       4      magic              "NEM3"
4       4      version            3
8       4      header_size        80
12      4      flags              Various flags
16      2      abi_min            Minimum required ABI version
18      2      abi_target         Target ABI version
20      2      abi_max            Maximum supported ABI version
22      2      driver_type        NemDriverType (0-5)
24      2      category           DriverCategory (0=Boot,1=System,2=Demand)
26      2      (padding)          Alignment padding
28      4      text_size          Code size
32      4      rodata_size        Read-only data size
36      4      data_size          Initialized data size
40      4      bss_size           BSS size (zero-fill)
44      4      total_mem_size     Total memory required
48      4      entry_init         Offset from text base
52      4      entry_event        Offset from text base
56      4      entry_fini         Offset from text base
60      4      num_relocs         Number of relocations
64      4      relocs_offset      Relocation table offset
68      4      syms_offset        Symbol table offset
72      4      strtab_offset      String table offset
76      4      name_offset        Driver name offset (ASCII)
```

**Driver types (`NemDriverType`):** `Null=0`, `Echo=1`, `Lifecycle=2`, `Mutation=3`, `Fault=4`, `Burst=5`

**Categories (`DriverCategory`):** `Boot=0` (boot-time load), `System=1` (system load), `Demand=2` (on-demand)

**Relocations (`NemReloc`, 12 bytes):** `offset`, `section`, `r_type`, `sym_idx`, `addend`

**Relocation types:** `R_NEM_NONE=0`, `R_NEM_64=1`, `R_NEM_PC32=2`, `R_NEM_32=3`, `R_NEM_32S=4`, `R_NEM_PLT32=5`

**Sections:** `NEM_SECT_TEXT=0`, `NEM_SECT_RODATA=1`, `NEM_SECT_DATA=2`, `NEM_SECT_BSS=3`

**Parser:** `parse_nem_v3(data) → Option<ParsedNemV3>` — zero-copy, no alloc. Validates magic, version, size, ranges, offsets.

**ABI validation:** A driver is ABI-compatible if:

- `abi_min ≤ ABI_MAX_VALID` (driver doesn't require a newer kernel)
- `abi_max ≥ ABI_MIN_VALID` (driver is not too old)
- `ABI_MIN_VALID ≤ abi_target ≤ ABI_MAX_VALID`

ABI constants: `ABI_MIN_VALID=1`, `ABI_TARGET=1`, `ABI_MAX_VALID=2`

---

### 4. NEM v3 Loader (`src/drivers/nem/loader/v3loader.rs`)

Standalone NEM v3 binary driver loader. Loads a `.nem` from NeoFS or raw data, applies relocations, and resolves symbols against the **Kernel Export Table (KET)**.

**Load flow:**

1. Parse NEM v3 header with `parse_nem_v3()`
2. Validate ABI with `validate_v3_abi()`
3. Allocate contiguous memory via `alloc_driver_memory()` (max 1 MB per driver)
4. Copy sections (text, rodata, data, bss zero-fill)
5. Apply relocations: resolve UNDEF symbols against KET
6. Resolve entry points: `entry_init`, `entry_event`, `entry_activate`, `entry_fini`

**Kernel Export Table (KET):** 13 symbols exported to NEM v3 drivers. Each symbol requires the calling driver to hold the corresponding capability (X3 Capability System):

| Symbol | Description | Required Capability |
| --------- | ------------- | ------------------- |
| `hst_push_input_byte(byte)` | Push byte to kernel input buffer | `CAP_INPUT` |
| `hst_log(level, msg, len)` | Logging | `CAP_LOG` |
| `hst_get_ticks()` | Get tick counter | `CAP_TIMING` |
| `hst_ack_irq(vector)` | IRQ acknowledge | `CAP_IRQ` |
| `hst_push_event(et, src, dev, d0, d1, fl)` | Push event to Event Bus | `CAP_EVENT_BUS` |
| `hst_inb(port)` / `hst_outb(port, val)` | 8-bit I/O | `CAP_PORTIO` |
| `hst_inw(port)` / `hst_outw(port, val)` | 16-bit I/O | `CAP_PORTIO` |
| `hst_inl(port)` / `hst_outl(port, val)` | 32-bit I/O | `CAP_PORTIO` |
| `hst_register_block_device(...)` | Register block device with kernel | `CAP_BLOCK_DEVICE` |
| `hst_unregister_block_device(idx)` | Unregister block device | `CAP_BLOCK_DEVICE` |

**Event Bus Bridge:** `register_v3_event_bus_handler()` — bridge between the v3 driver calling convention (`driver_on_event(*const Event) → i32`) and the kernel Event Bus (`fn(&Event)`). Uses a static `AtomicUsize` to store the function pointer.

---

### 5. Driver Certification Pipeline (`src/drivers/nem/runtime/mod.rs`)

Strict **8-state state machine** for driver lifecycle management.

```text
Loaded(0) → Initialized(1) → Registered(2) → Bound(3) → Active(4)
Any state → Faulted(5) | Unloaded(6)
```

| State | Description |
| -------- | ------------- |
| `Loaded` | Binary loaded in memory, not verified |
| `Initialized` | `driver_init()` executed successfully |
| `Registered` | Registered in Driver Runtime + Event Bus notified |
| `Bound` | Event Bus / Device binding completed |
| `Active` | Fully operational, certified |
| `Faulted` | Runtime failure |
| `Unloaded` | Removed from system (terminal) |

**Transition rules:** Only sequential forward transitions are allowed. Any skip (e.g., Loaded → Active) is rejected with `TransitionError`. Any state can transition to Faulted or Unloaded.

**`DriverInstance`** — per-driver struct with:

- `id`, `name[8]`, `driver_type`, `state`
- `api_version`, `compat_flags`, `abi_min/target/max`, `category`
- `events_received`, `tick_count`, `last_event_type/tick`, `registered_at_tick`
- `last_error: u32` — error code (0 = OK)
- `certification_step: u8` — pipeline step where failure occurred
- `caps: u64` — capability bitmap (X3 Capability System)

**Error codes:** `ERR_NONE=0`, `ERR_INIT_FAILED=1`, `ERR_REGISTRATION_FAILED=2`, `ERR_BIND_FAILED=3`, `ERR_SANDBOX_REJECTED=4`, `ERR_CERTIFICATION_FAILED=5`, `ERR_OUT_OF_MEMORY=6`, `ERR_POLICY_VIOLATION=7`, `ERR_LOAD_FAILED=8`, `ERR_CAPABILITY_DENIED=9`.

**`certify_and_activate(id)`**: Only promotes to Active if:

1. Current state == Bound (proves the sequence was followed)
2. `last_error == 0` (no prior errors)
3. Not Faulted

**Pipeline steps:** `PipelineStep::None=0`, `Load=1`, `Init=2`, `Registration=3`, `Binding=4`, `Certification=5`

**Global driver runtime:** `lazy_static! { DRIVER_RUNTIME: Mutex<DriverRuntime> }` with 16 slots max.

#### 5.5. X3 Capability System (`src/drivers/nem/management/caps.rs`)

Fine-grained resource access control for NEM drivers. Each driver inherits a 64-bit capability bitmap at load time based on its category:

| Category | Default Capabilities |
| ---------- | --------------------- |
| **BOOT** | `CAP_ALL` (13 flags: `CAP_IRQ` … `CAP_NS_WRITE`) |
| **SYSTEM** | `CAP_PORTIO \| CAP_IRQ \| CAP_MMIO \| CAP_DMA \| CAP_EVENT_BUS \| CAP_INPUT \| CAP_LOG \| CAP_TIMING` |
| **DEMAND** | `CAP_EVENT_BUS \| CAP_LOG \| CAP_TIMING` |

**Runtime enforcement:** Every `hst_*` function in the KET calls `check_cap()` before executing. If the calling driver lacks the required capability, the function returns a sentinel error (0, -1, or no-op) instead of executing. The `current_driver_id()` static tracks which driver is active — set before each `driver_init`/activate/event dispatch call.

**Capability escalation:** A SYSTEM driver may request `CAP_ALLOC_PAGE`, `CAP_BLOCK_DEVICE`, or `CAP_MEMORY` via `EVENT_CAP_ESCALATION` (type `0x2000`). The kernel audits and may grant. DEMAND drivers cannot escalate — this is a security boundary.

See `docs/drivers/overview.md` for the complete capability flag table and `docs/kernel/hal.md` for primitives.

---

### 6. Boot Driver Loader (`src/drivers/nem/management/boot_loader/mod.rs`)

Automatic NEM v3 driver loading orchestrator at system startup (PHASE 3.85 in `main.rs`).

**Load order:**

1. **BOOT drivers** — scanned from `C:\System\Drivers\` (essential for init)

2. **SYSTEM drivers** — scanned from `C:\System\Drivers\` (standard extensions)
If any BOOT driver fails, boot continues (no panic) and the driver is marked FAULTED.

**API:**

```rust
fn driver_scan(path: &str) -> Vec<String>     // Scan directory for *.nem files
fn read_nem_file(path: &str) -> Result<Vec<u8>, &'static str>
fn boot_load_all()                             // Full orchestrator
```

**Per-driver flow:**

```text
read_nem_file() → parse_nem_v3() → validate ABI → load_nem_v3()
  → register_driver() [Loaded]
  → driver_init() [Initialized]
  → try_transition(Registered) [Registered]
  → register_v3_event_bus_handler() [Bound]
  → entry_activate() [optional]
  → certify_and_activate() [Active]
  → on failure → set_error() + Faulted
```

**`BootSummary`**: returns totals per category (boot/system) with ok/fail counters.

---

### 7. Built-in Drivers (removed)

The former in-kernel `src/drivers/builtin_drivers.rs` (statistics-only `null`,
`echo` and `timer_listener` drivers) no longer exists. Reference drivers now ship
as NEM modules under the repository-root `drivers/` directory.

---

### 8. Legacy: Driver Loading (removed in v0.46.2)

The legacy `driver_loader.rs` was removed in v0.46.2; driver loading moved to
Ring 3. The interim Ring 3 tools that followed (`loadnem.nxe`, `ndreg.nxe`) were
retired in the driver-interface cleanup; a redesigned userland
driver-administration tool is pending.

The underlying kernel loading path is `nem/loader.rs::load_nem()` → v3loader.

---

### 8.5. NXL System (`src/infra/nxl.rs`)

Shared library (NXL) loading subsystem for user-mode processes.

**NXL region**: `0x1e000000..0x1e200000` (2 MB, 8 slots of 256 KB each). Split into 4 KB page tables during boot (PHASE 3.87). Maximum library size is one slot (256 KB).

**NXL models**:

- **Legacy (`ET_EXEC`, fixed base):** linked to its slot base and loaded without relocation. Only `libneodos.nxl` (the syscall gateway) remains on this model.
- **Relocatable (`ET_DYN` / PIE):** linked at virtual 0 and loaded into any free slot; `R_X86_64_RELATIVE` relocations are applied and the loader returns the `.export_table` address. A PIE NXL may import symbols from already-loaded libraries (`GLOB_DAT` / `JUMP_SLOT` / `R_X86_64_64`), resolved by name from a loader symbol registry built from each library's `.dynsym`.

| NXL | Model | Load |
| ----- | ------- | ------ |
| `libneodos.nxl` (`fs.nxl`) | Legacy, slot 0 @ `0x1e000000` | Auto-loaded at boot |
| `libmath.nxl` | PIE | Auto-loaded at boot |
| `libarith.nxl` | PIE | Auto-loaded at boot |
| `console.nxl` | PIE | Lazy-loaded on first use by libneodos |
| `net.nxl` | PIE | Lazy-loaded by `libnet` |

**sys_loadlib (RAX=25)**: loads a NeoDOS NXL from NeoFS into a free slot and returns the export-table address. Every export table starts with `version: u32` (uniform; fail-closed on 0); the loader validates it and applies relocations/import resolution for PIE libraries.

**libneodos wrapper**: `libneodos::loadlib(path)` invokes `sys_loadlib` and returns the export-table address for user-mode `extern "C"` dispatch.

---

### 9. Driver management userland tooling

The interim Ring 3 tools `ndreg.nxe` (driver inspector) and `loadnem.nxe`
(load/unload) were removed; a single redesigned driver-administration CLI is
pending. Until then, driver state remains observable through the Object Manager
(`ob_open("\Global\Info\Drivers")` + `ob_query_info(Drivers)`), and driver
administration remains a kernel capability (`ob_create(Driver)` /
`sys_driver_unload`).

---

### 10. Hardware Drivers (kernel-side)

Beyond the NEM driver framework, the kernel includes integrated hardware drivers:

| Driver | File | Description |
| -------- | --------- | ------------- |
| ATA (boot stub) | `drivers/ata.rs` | PIO only, primary channel, used before NEM driver loads |
| ATA (NEM v3) | `drivers/ata/` (standalone) | DMA + PIO, primary + secondary, ~137 GB, registered via NemBlockDevice |
| AHCI (boot + NEM) | `drivers/boot_ahci.rs` + `drivers/ahci/` (NEM) | DMA polling + NCQ (v0.46.2), per-port, ATA + ATAPI, PRDT scatter-gather |
| PS/2 | `drivers/ps2.rs` | IRQ1, raw scancode → Event Bus → NeoKBD translates via .kbd layouts |
| PCI | `drivers/hw/pci.rs` | Config space primitives via ECAM MMIO with legacy PIO fallback (0xCF8/0xCFC). Init at Phase 2.3 from ACPI MCFG. BAR read/map utilities. |
| GPT | `drivers/storage/gpt.rs` | GUID partition table parser |
| FAT32 | `drivers/fat32.rs` | ESP partition, absolute LBAs |
| RTC | `drivers/rtc_bridge.rs` + `drivers/rtc/` (NEM) | CMOS RTC via NEM driver |
| ACPI | `src/services/power/acpi.rs` + `drivers/acpi/` (NEM) | RSDP/XSDT, poweroff via PM1a |
| NVMe | `drivers/nvme.rs` | NVMe probe + read/write sectors |
| Storage Manager | `drivers/storage_manager.rs` | Unifies NVMe / AHCI / ATA (boot stub) |
| Block Device | `drivers/storage/block.rs` | Trait + block device manager |
| e1000 NIC | `drivers/e1000/` (NEM) | Intel e1000 NIC driver (82540EM/82543GC/82545EM/82574L) |
| ECAM PCIe | `hal/pci.rs` | MMIO ECAM config space: set_ecam_base, ecam_is_active, ecam_read/write_config_dword/word/byte |
| IOAPIC | `interrupts/ioapic.rs` | MADT-detected I/O APIC: init, mask/unmask, ISA IRQ routing, PIC disable |
| MSI-X | `interrupts/msi.rs` | Per-entry MSI-X table programming: configure_msix_entry |

---

### 11. Test Coverage

The kernel testing framework includes the `test_case!` suite with dedicated coverage for the driver architecture:

| Suite | Tests | Description |
| ------- | ------- | ------------- |
| NEM | 23 | v3 parsing, ABI, relocations, edge cases |
| Event Bus | 17 | Creation, push/pop, order, overflow, IDs, dispatch, filters |
| Driver State | 21 | 8-state pipeline, transition matrix, certification |
| Boot Loader | 8 | Scan, load, init, activate, categories |
| PS/2 Kbd Ref | 10 | Reference PS/2 keyboard driver |
| Framebuffer Ref | 8 | Reference framebuffer driver |
| Storage Ref | 14 | Reference storage driver |
| ELF | 20 | ELF64 loader with A4.3 address space validation, PIE/ASLR support |
| Pipe | 13 | IPC pipes |
| Mmap | 6 | Memory mapping |
| FSCK | 6 | Filesystem integrity |
| Page Cache | 13 | Page cache (advanced): hash map O(1), LRU doubly-linked, create, peek, dirty, invalidate, capacity, stats, hit_rate, pending_writes |
| PCI Enumeration | 3 | PCI bus 0 devices, bus 1 empty, bridge detection |
| IRQL | 5 | IRQL raise/lower, page fault invariant, spinlock implicit raise, nesting, preemption threshold |
| DPC | 5 | DPC engine: enqueue/dispatch, IRQ transition, nesting, callback order, stress 100 IRQs |
| APC | 5 | APC engine: kernel dispatch, alertable wait, queue overflow, IRP→APC completion, stress 100 concurrent IRPs |
| KWait | 10 | Unified Wait Engine: block/wake 7 WaitReason variants, PipeRead, IrpComplete, ThreadJoin, ChildExit, Event, Timer, Alertable |
| ABI Freeze | 4 | Frozen event types 0–17, capability bits 0–12, IOAPIC API |
| Object (Ob) | 14 | ObObjectTable: create/lookup/destroy, refcount, close auto-destroy |
| Slab | 9 | Slab allocator: per-size alloc/free, multi-page, realloc fallback |
| Per-CPU Slab | 5 | Per-CPU slab alloc/free, refill/drain batching, scaling |
| IPI | 5 | Inter-processor interrupts: constants, TLB shootdown, call function |
| Work Queue | 6 | Deferred work queue: push/pop, FIFO, empty, overflow, isolation |
| Stress | 14 | Stress: sched, syscall, mem, buddy allocator, handle table |
| Hot Reload | 11 | Hot reload: resource tracking, registry, state transitions |
| Security | 23 | NT6 Security: SID format, Token (groups/privileges/session_id), ACL allow/deny, SeAccessCheck, admin bypass, SAM database (parse/serialize, 64 entries) |
| URN | 15 | NT5.5 Unified Resource Namespace: parse schemes, resolve file/device, Ob frontend (OB-025) |

Tests run automatically at boot. The kernel runs its `test_case!` suite. After boot, NeoInit spawns its user-mode test binaries when enabled via the registry (`userbin/neoinit/src/main.rs`), including the network test `C:\System\Tools\dhcptest.nxe`. Additional boot stress testing via `scripts/stress_boot.sh`.

---

### 12. Architecture Rules

- Drivers **never** touch hardware directly. All access via Event Bus or HAL ABI.
- Drivers **never** execute in IRQ context. Events are queued and dispatched from the scheduler.
- The certification pipeline is **strict**: states cannot be skipped.
- A driver is **ACTIVE** only after Loaded → Initialized → Registered → Bound → Active.
- HAL is the lowest layer. The kernel depends on HAL, never the reverse.
- `without_interrupts()` is used for critical sections that cannot be interrupted.

## Kernel Subsystems (High-Level)

- **apc**: `src/apc/mod.rs` — Asynchronous Procedure Call engine. Per-thread kernel/user APC queues (max 64 each). Kernel APCs dispatched at PASSIVE_LEVEL on syscall return. User APCs dispatched one-at-a-time before IRETQ to Ring 3. Used for IRP completion delivery (DIRQL→DPC→APC flow) and deferred callback execution.
- **object**: `src/object/` — Object Manager (Ob). Unified object tracking with reference counting, type identification (ObType = 26 variants including Display=24 and Mouse=25), Hierarchical object namespace with Directory entries, case-insensitive path lookup, symlinks, and security descriptors. Objects auto-register for lifecycle via `ObOperations::on_destroy`. `KOBJ` via Ring 3 `kobj.nxe` lists all live objects.
- **display**: `src/display/` — user-mode framebuffer API (#465): `\Device\Display` (ObType::Display=24), back-buffer surfaces mapped in the mmap window, nearest-neighbour scaling/present to GOP, and per-VT graphics ownership with text console suppression (`DisplayInfo=65`, `DisplayMapBuffer=74`, `DisplayPresent=75`, `DisplayFreeBuffer=76`).
- **kbd**: `src/input/kbd/` — Keyboard Manager (NeoKBD): layout engine, Unicode composition, dead key compose, hotkey dispatch, auto-repeat, Registry-backed config, `ObType::KeyboardDevice(22)`, `\Device\Keyboard` namespace object
- **power**: `src/services/power/` — Power Manager subsystem: `PowerManager` struct with 3 power plans (Balanced/Performance/PowerSaver), `PowerPlan`/`PowerPolicies`/`CpuPolicy`/`PowerAction` data structures, Registry-backed plan persistence, `coordinator::shutdown()`/`reboot()` for power lifecycle, plus ACPI HAL layer (RSDP discovery, RSDT/XSDT parsing, FADT extraction, S5 sleep, reset register)
- **arch/x64**: GDT, IDT, PIC, paging (4-level, 2 MB huge pages + 4 KB demand-paging), interrupt handlers (timer IRQ0, keyboard IRQ1, syscall INT 0x80)
- **drivers**: ATA (PIO boot stub + NEM v3 standalone DMA driver), AHCI, PS/2 keyboard, USB HID, PCI NEM driver (bus scan + Event Bus service), device event infrastructure
- **buffer**: `buffer/page_cache.rs` — page cache (`CACHE_SIZE = 128` slots, 512 KB; hash map O(1) + LRU for file data I/O, dirty write-back with `flush_batch()`, timer-driven via `NEED_PAGE_CACHE_FLUSH`)
- **fs**: **VFS layer** (`fs/vfs.rs`) — `Vfs` struct with 26 drive slots (A-Z), `FileSystem` trait (`read`/`write`/`lookup`/`readdir`/`mkdir`/`create`/`stat`/`remove_file`/`remove_dir`/`rename`), `VfsNode { inode, mode, size }`, path resolution with `walk_components`, mount point support. Implementations: `NeoDosFsV2` (native format, mounted on C:), `Fat32Driver` (ESP, mounted on A:). **Mount points** (`vfs/mount.rs`) register `ObType::MountPoint` entries and DosDevices symlinks via `MountManager`.
- **memory**: frame allocator (bitmap, 4 GiB max), external heap allocator (`linked_list_allocator` 16 MB @ 0x0240_0000), user heap demand-paging (0x10000000..0x1C000000, 192 MB, 16 × 12 MB slots → 4 KB PTs)
- **process**: `Process` struct with PID, state, registers, `user_slot`, `cwd_drive`/`cwd_path`, `heap_base`/`heap_break`, `waiting_for`, `kernel_stack` (private `Option<Box<AlignedKStack>>`), `handle_table` (unified handle table: files, pipes, devices, events), `mmap_regions`, `ob_id` (optional Ob reference)
- **scheduler**: round-robin (`schedule()`), timer-driven (`on_timer_tick` every 100 ticks ≈ 5.5 Hz), procesos ilimitados (Vec\<Option\`Eprocess\`\> dinámica), idle process (PID 0) siempre presente. `recycle_terminated(pid)` removes a process from the table, dropping its kernel stack and freeing the slot. `cleanup_terminated_process(pid)` is the public wrapper called from `cmd_run` (sys_exit path) and `sys_waitpid`.
- **usermode**: Ring 3 execution via `execute_usermode_asm` (IRETQ), process lifecycle in `spawn_usermode`/`wait_for_process`/`sys_exit` → `exit_to_kernel`. On exit: external resources freed in `syscall_dispatch`, then `cmd_run` calls `cleanup_terminated_process(pid)` to recycle the slot and free the kernel stack. The `KILL` command calls `kill_pid()` which does complete cleanup including heap, mmap, pipes, user slot, and kernel stack, then recycles the slot immediately.
- **shell**: NeoInit (PID 1) starts the configured shell, `desktop.nxe` by default. The desktop can launch the Ring 3 `neoshell.nxe`, which provides PATH dispatch to .NXE commands, TAB autocomplete, pipelines and environment variables.

## Kernel Safety and Synchronization (v0.10.4+)

The kernel architecture prioritizes memory safety and reentrancy:

- **Global State**: Managed via `spin::Mutex<Option<T>>` or `spin::Mutex<T>`. Access helpers: `with_vfs(f)`, `with_ata(f)`, `with_cache(f)` in `globals.rs`.
- **Atomic State**: `RAM_DISK_BASE`/`RAM_DISK_SIZE` (AtomicU64), `TIMER_TICKS` (AtomicU64), `NEED_CACHE_FLUSH` (AtomicBool), console cursor positions.
- **Periodic cache flush**: Timer tick handler sets `NEED_CACHE_FLUSH` every 180 ticks; flushed in `clear_need_resched()` before syscall returns.
- **Reentrancy**: This model prevents data races and undefined behavior when interrupts (like the timer) occur during syscall execution.
- **Input Buffer**: Implements a lock-free Single-Producer/Single-Consumer ring buffer (1024 bytes) using atomic head/tail indices.

## Syscall Table (INT 0x80)

Calling convention: RAX = syscall number, RBX = arg0, RCX = arg1, RDX = arg2, R8 = arg3, R9 = arg4. Return in RAX.

| # | Syscall | Args | Description |
| --- | --------- | ------ | ------------- |
| 0 | sys_exit | RBX=code | Terminate process |
| 1 | sys_yield | — | Yield CPU |
| 2 | sys_wait_alertable | — | Alertable wait (dispatch pending APC) |
| 3 | sys_sleep_ex | — | Alertable sleep |
| 4 | sys_set_exception_handler | RBX=handler_fn | Clear SEH chain (non-zero rejected until CPL3, #984) |
| 10 | sys_brk | RBX=new_break | Set program break (demand-paged) |
| 11 | sys_mmap | RBX=hint, RCX=len, RDX=prot, R8=flags, R9=fd | Lazy mapping (anonymous or file-backed) |
| 12 | sys_munmap | RBX=addr, RCX=len | Free mmap mapping |
| 20 | sys_write | RBX=fd, RCX=ptr, RDX=len | Write to fd (1=console, pipe writer) |
| 21 | sys_read | RBX=fd, RCX=buf, RDX=count | Read from fd (0=stdin, pipe reader) |
| 22 | sys_dup2 | RBX=old_fd, RCX=new_fd | Duplicate file descriptor |
| 23 | sys_close | RBX=fd | Close handle (pipe, file, device, event) |
| 24 | sys_poll | RBX=pfds, RCX=nfds, RDX=timeout | Poll fds for ready I/O |
| 25 | sys_loadlib | RBX=path_ptr | Load NXL from NeoFS into NXL region slot |
| 30 | sys_cursor_blink | RBX=0/1 | Enable/disable cursor blink |
| 35 | sys_driver_unload | RBX=name, RCX=force | Unload NEM driver (admin) |
| 36 | sys_icmp_ping | RBX=ip_be (u32) | ICMP echo request → RTT (µs) |
| 40 | sys_ob_open | RBX=path, RCX=access | Open Ob namespace object |
| 41 | sys_ob_create | RBX=path, RCX=type, RDX=fds, R8=attrs | Create Ob object |
| 42 | sys_ob_query_info | RBX=fd, RCX=class, RDX=buf, R8=size | Query Ob object info |
| 43 | sys_ob_set_info | RBX=fd, RCX=class, RDX=buf, R8=size | Set Ob object info |
| 44 | sys_ob_enum | RBX=dir_fd, RCX=buf, RDX=max | Enumerate Ob directory |
| 45 | sys_ob_wait | RBX=count, RCX=handles, RDX=type, R8=timeout | Wait on Ob objects |
| 46 | sys_ob_destroy | RBX=fd | Destroy/delete Ob object |
| 47 | sys_ob_service | RBX=fd, RCX=control, RDX=buf, R8=size | Service control (admin) |
| 48 | sys_ob_snapshot | RBX=fd, RCX=op, RDX=buf, R8=size | Filesystem snapshot (admin) |
| 50-59 | sys_cm_* | see `docs/registry/registry.md` | Registry (Cm) API |
| 99 | sys_debug_dump | — | Diagnostic dump |

## Debug Interfaces

The provided tooling (`neodev run`) launches QEMU with:

- Serial output to stdout (saved to `neodos/qemu_output.log`)
- QEMU monitor on `telnet 127.0.0.1:4444`
- GDB server on `tcp::1234`

See `docs/development/debugging.md` for a walkthrough.

---

## Current vs. Ideal Architecture Summary

| Aspecto | Actual | Ideal (v1.0) | Prioridad |
| --------- | -------- | --------------- | ----------- |
| **Arrays fijos** | 8 subsistemas con límites duros (16 EPROCESS, 32 KTHREAD, 16 pipes, etc.) | Slab\`T\` dinámico + Vec overflow | **ALTA — v0.41** |
| **Buddy bitmap** | 16384 words → 4GB máximo | Bitmap dinámico por rango o radix tree | **ALTA — v0.40** |
| **User window** | 36 MB (0x400000..0x2400000): rango de código dinámico, pila 256 KiB separada, arena de hilos 1 MiB | Completado | **COMPLETADO — v0.59+** |
| **Static buffers** | BIN_BUF[64KB], CMD_BUF[64KB] globales | Allocación dinámica por llamada | **ALTA — v0.40** |
| **ASLR** | v1 (PIE + load_offset, slot aleatorio) | ASLR v2 pila+heap, v3 full | MEDIA — v0.44 |
| **Scheduler lookup** | O(n) linear scan | Hash map o radix tree por TID | MEDIA — v0.41 |
| **Seguridad** | SID+Token+ACL (groups/privileges/session_id), SAM database, admin bypass completo | SACL, audit | MEDIA — v0.43 |
| **KWait** | Unified Wait Engine (7 WaitReason, kwait_block/wake, KWait integration) | Completado | **COMPLETADO — v0.42** |
| **Device Tree** | Detección ad-hoc (PCI scan, ACPI, HPET, IOAPIC) | Árbol jerárquico + Resource Manager | MEDIA — v0.45 |
| **Registry** | boot.cfg, system.cfg, input.cfg textuales | Hive persistente cell-based (NT Cm) | MEDIA — v0.44 |
| **Networking** | TCP/IP + UDP (e1000 NIC, ARP, IPv4, ICMP, TCP, UDP, socket ObType, KWait) | Completado | **COMPLETADO — v0.47** |
| **IOCP** | No existe (IRP sí, pero sin completion ports) | IoCompletionPort para apps async | BAJA — v0.48 |

Forward-looking architecture reference: [`vision.md`](vision.md).
