# Boot Flow

## UEFI Bootloader

The bootloader resides in `neodos-bootloader/` (target `x86_64-unknown-uefi`).
UEFI firmware (OVMF for QEMU) parses the GPT, finds the ESP (FAT32), and loads
`/EFI/BOOT/BOOTX64.EFI`.

### Bootloader Steps

1. **Initialize UEFI services** — call `uefi::helpers::init()`, set up logging
2. **Initialize GOP** — open `GraphicsOutput` protocol via `GetProtocol` (shared
   open; avoids crash on ThinkPad X270). If `get_handle_for_protocol` fails or
   the first handle is unusable, enumerate all GOP handles via `find_handles`.
   Validate pixel format (`Rgb`/`Bgr` only; `Bitmask`/`BltOnly`/invalid rejected
   without touching `frame_buffer()`), non-zero dimensions, `stride >= width`,
   checked `width * height * 4` and `stride * height * 4`, non-null base,
   buffer capacity and `base + needed/capacity` address overflow through
   `libboot-abi` before accessing the framebuffer. The raw 32-bit GOP
   pixel-format field is read through the `repr(transparent)` `ModeInfo` ->
   `uefi_raw::GraphicsOutputModeInformation` view and classified with
   `gop_pixel_format_from_raw` instead of calling `ModeInfo::pixel_format()`
   (which panics on invalid firmware discriminants in `uefi` 0.37); the
   transparent cast is guarded by compile-time size/alignment assertions.
   With no usable GOP the bootloader continues with `NO_GOP_FALLBACK`
3. **Select A/B kernel slot and load kernel ELF** — read the fixed 64-byte
   `\EFI\NeoDOS\slot.cfg` (`ACTIVE=A|B`, `TRIES=0..3`, default A/3). If
   `TRIES=0` switch slots first; decrement `TRIES` and persist it before
   jumping. Slot A is `\EFI\NeoDOS\kernel.elf`; slot B is the preallocated
   16 MiB `\EFI\NeoDOS\kernelb.elf` (8.3 name for the FAT32 driver). If the
   selected slot is missing or fails the `.neodos.boot`/ELF validation, the
   bootloader immediately switches to the other slot and persists the recovery
   state; the kernel resets `TRIES=3` once boot completes (see below). Read the
   selected ELF from ESP via
   `SimpleFileSystem` (regular files only; bounded/fallible allocation). Validate
   the kernel's `.neodos.boot` boot ABI marker (`magic`, `BOOT_ABI_VERSION`,
   `BOOTINFO_STRUCT_SIZE`) from the ELF64 section table and reject an
   incompatible kernel before loading segments or jumping. Both marker and
   segment loading validate the ELF64 little-endian x86-64 architecture
   (`e_machine = 0x3e`) and reject malformed/truncated headers. `KernelElf::parse`
   checks program-header table bounds/entry size, every `PT_LOAD` segment's
   `filesz <= memsz`, `offset + filesz` file bounds, `vaddr + memsz` overflow,
   alignment congruence, and that `e_entry` lies inside a `PT_LOAD` segment.
   The bootloader computes the page range with checked arithmetic, allocates
   via `AllocateType::Address` (fallback to `AnyPages` only if it returns the
   same required base address), zeroes each segment's full `memsz` (including
   BSS-only segments) and copies its `filesz` bytes
4. **Load NeoDOS FS image** — read `\EFI\NeoDOS\neodos.fs` from ESP (regular
   files only; non-regular entries rejected without panic), allocate pages via
   `AllocateType::AnyPages`, copy image into allocated memory
5. **Locate ACPI RSDP** — scan UEFI configuration tables for ACPI 2.0 GUID
   (preferred), fallback to ACPI 1.0 GUID
6. **Boot config + graphical splash** — read optional `\EFI\NeoDOS\boot.cfg`
   (`VERBOSE=0/1`, `SPLASH=1/0`; max 4096 bytes, regular file only, bounded
   fallible read, parser in `libboot-abi`). Missing/unreadable/empty/malformed/
   oversized files log a warning and use defaults. In normal mode allocate the
   logo pixel buffer with `try_reserve_exact` and render the embedded 320×212
   BGRX NeoDOS logo (`neodos-bootloader/assets/neodos-boot-logo.bgrx`) through
   GOP `BLT_VIDEO_FILL` + `BLT_BUFFER_TO_VIDEO`, centred dynamically on the
   active resolution, and set `FramebufferInfo.flags` bit 0
   (`FB_FLAG_SPLASH_ACTIVE`). Unsupported/small resolutions, allocation or GOP
   failures, or verbose mode skip the splash (logging a warning) and keep the
   graphical console path
7. **ExitBootServices** — 2-second stall, then `exit_boot_services()` captures
   the final UEFI memory map (buffer leaked via `core::mem::forget`)
8. **Jump to kernel** — `cli`, transmute entry point to
   `extern "sysv64" fn(*const BootInfo) -> !`, pass `&BootInfo` pointer; the
   kernel validates the header before forming a reference

### BootInfo Struct (boot ABI v2, 120 bytes)

Defined once in `libboot-abi/src/lib.rs` and depended on by both the bootloader
and the kernel (no duplicated structs).

```rust
#[repr(C)]
pub struct BootHeader {               // 16 bytes, stable header at offset 0
    pub magic: u32,                   // 0x4E444F53 ("NDOS")
    pub abi_version: u32,             // BOOT_ABI_VERSION = 2
    pub struct_size: u32,             // BOOTINFO_STRUCT_SIZE = 120
    pub release_version: u32,         // product release code, informational only
}

#[repr(C)]
pub struct FramebufferInfo {          // 48 bytes, align 8
    pub base_address: u64,
    pub size: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub bpp: u8,                      // 32
    pub format: u8,                   // 0 = RGB, 1 = BGR
    pub flags: u8,                    // bit0 = FB_FLAG_SPLASH_ACTIVE
    pub _reserved: [u8; 5],
}

#[repr(C)]
pub struct BootInfo {                 // 120 bytes, align 8
    pub header: BootHeader,           // 0x00..0x10
    pub fb_info: FramebufferInfo,     // 0x10..0x40
    pub memory_map_addr: u64,         // 0x40
    pub memory_map_size: u64,         // 0x48
    pub memory_map_desc_size: u64,    // 0x50
    pub memory_map_desc_version: u32, // 0x58
    pub _reserved0: u32,
    pub fs_image_addr: u64,           // 0x60
    pub fs_image_size: u64,           // 0x68
    pub acpi_rsdp_addr: u64,          // 0x70
}
```

`libboot-abi` enforces sizes, alignments and field offsets with compile-time
assertions and host tests (`cargo test --manifest-path libboot-abi/Cargo.toml`).

### A/B kernel recovery

- `slot.cfg` is written by the bootloader/kernel via UEFI/VFS and by
  `neoupdate /BASE`; it is a fixed 64-byte file so FAT32 can overwrite it in
  place without cluster allocation.
- Boot attempts are counted down (`3 -> 2 -> 1 -> 0`). A completed kernel boot
  confirms the slot by rewriting `TRIES=3` while preserving `ACTIVE`.
- An invalid or missing selected kernel falls back to the other slot
  immediately. A crashing/hanging kernel that never reaches confirmation
  exhausts the attempts and falls back on the next reset.
- `neoupdate /BASE` checks the candidate kernel's `.neodos.boot` ABI marker
  against the running bootloader runtime ABI (and validates the ELF), stages
  the signed `kind = "base"` package into the inactive slot, verifies readback
  byte-for-byte, then switches `ACTIVE` with a fresh attempt budget.
  `/BASE /ROLLBACK` switches back. Bootloader self-update and full
  `neodos.fs` replacement remain outside this mechanism.

## Graphical Boot Splash Lifecycle

The splash is rendered only by the UEFI bootloader; the kernel never draws
the logo or duplicates the renderer. `FramebufferInfo.flags` bit 0
(`FB_FLAG_SPLASH_ACTIVE`) carries the hand-off in boot ABI v2.

1. **Bootloader** renders the logo centred on pure black over the full screen
   via GOP BLT and sets the splash flag. The asset is embedded with
   `include_bytes!`; there is no image decoder or direct framebuffer format
   assumption (GOP converts the `BltPixel` buffer to the active mode).
2. **Kernel phase 1** (`graphics::early_init`) records the framebuffer and
   keeps the display state `Inactive`: rendering stays blocked until the paging
   layer validates and installs the UC- supervisor mapping after custom page
   tables, then `graphics::commit_mapping()` publishes either `Active` (splash
   preserved, no black clear) or `ConsoleReady` (no splash). In `Active`,
   `Dismissing` and `Emergency`, `graphics::with_renderer` returns `None`,
   cursor blink/VT redraws are suppressed, and `console` output only updates
   serial logging (and harmless state); no boot text is painted over the logo.
   Serial diagnostics remain complete.
3. **Interactive UI hand-off / readiness contract** — before printing its
   first prompt, NeoShell, NeoLogon (and future NeoUI) calls
   `libneodos::console::dismiss_boot_splash()`, which sends
   `ObSetInfoClass::DismissBootSplash = 71` (empty payload) to
   `\Global\Info\VtInfo`. The kernel serializes the hand-off through an atomic
   `Active -> Dismissing -> ConsoleReady` state machine under the console lock:
   it resets ANSI/cursor/ROW/COL and all VT shadow buffers, clears the frame and
   then re-enables console rendering. The call is idempotent and concurrent
   callers cannot double-transition. It requires a WRITE handle and a current
   DACL grant (SYSTEM/Administrators full, `Interactive` write, `Users`
   read-only; logged-off sessions denied). DismissBootSplash is the explicit
   "UI ready" signal; no executable names are coupled in the kernel (#1146).
   NeoInit calls the same helper on shell-spawn failure so the error is
   visible.
   - NeoInit queries splash state through `ObInfoClass::BootSplash = 63` (one
     byte on `\Global\Info\VtInfo`, READ access) and polls only while the
     splash is active, using bounded `sys_ob_wait_timeout` slices (100 ms).
     An inactive splash skips polling entirely, so successful boots are not
     delayed.
   - If the spawned shell exits before dismissing, NeoInit attempts dismissal
     and reports success/failure. Query failure is never treated as a
     successful handoff: unsupported (`ENOSYS`/`EINVAL`), access denied
     (`EACCES`/`EPERM`) and generic failures are distinguished, and fallback
     dismissal is retried in bounded slices while the live child is supervised.
   - If the UI is still alive and has not dismissed after a bounded deadline
     (8 s), NeoInit attempts fallback dismissal (retrying every 1 s on failure)
     but keeps supervising the live child until it exits (never kills it and
     never respawns while it is alive); custom/non-dismissing UIs therefore
     cannot leave the logo stuck.
   - Spawn failures, wait failures and short-lived child exits use bounded
     exponential backoff (`sys_sleep_ms`, 100 ms → 2 s cap) to prevent respawn
     storms; a wait error terminates/reaps the child before returning.
   - `tools/gen-hiv` supports `--default-shell` / `NEODOS_DEFAULT_SHELL` for
     E2E tests with custom initial NXE applications (normal NeoShell,
     crash/early-exit `cmdtest`, never-dismissing `dhcpd`).
4. **Panics and critical boot failures** reveal diagnostics safely: the panic
   handler claims a single panic owner, enters `Emergency`, emits essential raw
   lock-free serial diagnostics first, then writes the crash dump/forensic dump
   through the lock-free serial writer and draws a best-effort framebuffer
   banner with `try_lock` only (never `println!`/`SERIAL1.lock()`/heap). Fatal
   boot paths (`storage`, `superblock`, `filesystem mount`, `user slot`,
   `NeoInit spawn`) dismiss the splash through the normal state machine before
   printing the error on both serial and screen.
5. **Verbose boot** — creating `\EFI\NeoDOS\boot.cfg` with `VERBOSE=1` (or
   `SPLASH=0`) skips the splash so the kernel draws the full verbose graphical
   console. Without GOP or with a resolution smaller than 320×212 the splash
   is skipped gracefully and boot continues on the normal console/serial path.

## Kernel Boot Phases

Sequence from `src/boot/mod.rs` `init()`:

> **Nota:** las referencias `:NNN` de la columna «Key Code» son orientativas y
> pueden quedar desfasadas tras refactors; el orden de fases es lo normativo.

| Phase | Description | Key Code |
| ------- | ------------- | ---------- |
| 0 | Entry validation in `rust_start(*const BootInfo)`: reject null and misaligned pointers before dereferencing, read only the 16-byte header, verify magic, `BOOT_ABI_VERSION` and `BOOTINFO_STRUCT_SIZE` before forming a reference/reading fields. On mismatch: distinct LED pattern + raw serial diagnostic + halt. Release-version mismatch is only a warning in phase 1 | `rust_start()` |
| 1 | Graphics init, Caps Lock LED on, RAM disk setup, serial init, boot benchmark init | `:113` |
| 2 | GDT (5 selectors + TSS), IDT (exception + IRQ + INT 0x80 trampoline), MSI init, PIC remap (master 0x20, slave 0xA0) | `:148-158` |
| 3 | HPET init (ACPI RSDP -> HPET table), APIC timer calibration -> APIC timer active (1 KHz bus), PS/2 controller + USB HID init | `:160-179` |
| 2.5 | Physical memory: parse UEFI mem map, init buddy frame allocator, reserve crash dump area (16 MB @ 0x0F000000), init watchdog | `:187-194` |
| 2.75 | Kernel heap: init slab allocator + linked_list_allocator fallback | `:199` |
| 2.759 | Object Manager init: `ObObjectTable` root (Mutex<BTreeMap<ObId, ObObject>>) | `:205` |
| 2.7595 | Timer Manager init (64 slots, integrated with timer tick) | `:210` |
| 2.76 | Ob namespace init: create root `\` and standard directories (`\Global`, `\Device`, `\Registry`, `\Ob\Process`, `\Security`). Create virtual info objects in `\Global\Info\` | `:216-253` |
| 2.77 | Security subsystem init: default admin/user tokens | `:260` |
| 2.8 | SMP: per-CPU KPRCB data structures, INIT-SIPI-SIPI sequence via local APIC ICR | `:266` |
| 2.9 | IPI infrastructure: cross-CPU reschedule, TLB shootdown, call-function | `:272` |
| 2.91 | I/O APIC: detect from MADT, disable legacy PIC, route ISA IRQs | `:278` |
| 3 | **STI** (enable interrupts), then custom page tables: 4 GiB identity-map via 2 MB huge pages | `:285-292` |
| 3.0 | Demand paging: split heap 16x2 MB huge pages -> 4 KB PTEs; split mmap region -> 4 KB PTEs | `:295-297` |
| 3.1 | TEB page mapping at 0x7000 (USER_ACCESSIBLE) for SEH exception handling | `:305` |
| 3.2 | PCIe ECAM: read MCFG, map MMIO as UC-, activate ECAM | `:311` |
| 3.3 | Storage init: ATA boot stub, AHCI probe, NVMe probe, VirtIO probe. Priority NVMe > VirtIO > AHCI > ATA | `:321` |
| 3.4 | GPT scan on primary disk, create IoStacks for NeoDOS + ESP partitions, Block Cache init, Page Cache init (128x4 KB = 512 KB, hash + LRU) | `:332-371` |
| 3.4b | NeoDOS FS mount on `\Device\NeoDosVolume0` -> C: | `:396-406` |
| 3.4c | FAT32 ESP mount on `\Device\EspVolume0` -> A: | `:420-432` |
| 3.5 | Input manager init (VT subsystem, keyboard buffer) | `:441` |
| 3.80 | X4 Driver Isolation Layer: 16x1 MB slots @ 0x30000000 for NEM driver loading | `:449` |
| 3.85 | Boot Driver Loader: auto-scan and load BOOT .nem drivers first, then SYSTEM .nem drivers (dependency-sorted) | `:457` |
| 3.86 | AHCI port reclaim (BootAhci DMA register fix after NEM AHCI init) | `:464` |
| 3.87 | NEM bridges (RTC), NXL region init, hot-reload, NXL loader | `:469-472` |
| 3.88 | Networking init: ARP cache, `\Device\Tcp` + `\Device\Udp` namespace objects. NICs via NEM drivers | `:480` |
| 3.881 | Registry init (Cm): create `\Registry` namespace tree, mount SYSTEM hive | `:488` |
| 3.881b | Default registry values: `CurrentControlSet\Services\NeoInit\DefaultShell`, `Network\Interfaces\0\DHCPEnabled`, `Control\WaitForNetwork` | `:497` |
| 3.9 | ABI freeze validation: `syscall::validate_abi()` asserts SSDT completeness, `abi_freeze::verify_all_frozen_abis()` checks frozen ABI structs | `:503-507` |
| 4 | Kernel self-tests, netpump kernel-thread spawn, benchmarks, NeoInit launch (PID 1, Ring 3) | `:513-663` |

## Unified GPT Disk Layout

| Partition | Filesystem | LBA Range | Mount Point | GPT Type GUID |
| ----------- | ----------- | ----------- | ------------- | --------------- |
| 1 | FAT32 (ESP) | 2048-206847 | A: | C12A7328-F81F-11D2-BA4B-00A0C93EC93B |
| 2 | NeoDOS FS | 206848-227327 | C: | EBD0A0A2-B9E5-4433-87C0-68B6B72699C7 |

The GPT is parsed by `drivers/gpt.rs` which searches for both partition types
on the primary block device. The ESP is always partition 1; the NeoDOS FS is
partition 2.

### Splash Validation Screenshots

Captured with QEMU/KVM (`neodev run` / `neodev test --resolution`, SMP4):

| Case | Screenshot |
| ------ | ------------ |
| Normal boot, 1280×800 | ![Boot splash at 1280x800](screenshots/boot-splash-1280x800.png) |
| Normal boot, 1024×768 (EDID mode) | ![Boot splash at 1024x768](screenshots/boot-splash-1024x768.png) |
| Console hand-off after `DismissBootSplash` | ![Interactive console after splash](screenshots/boot-console-transition-1280x800.png) |
| Verbose boot (`boot.cfg` `VERBOSE=1`) | ![Verbose graphical boot](screenshots/boot-verbose-1280x800.png) |
| Panic reveal during splash | ![Panic diagnostics over the splash](screenshots/boot-panic-visibility-1280x800.png) |

### Boot Configuration (`\EFI\NeoDOS\boot.cfg`)

The optional ESP text file selects the pre-kernel display mode:

```ini
# Normal boot (default when the file is absent): centred splash, quiet graphics
VERBOSE=0
SPLASH=1

# Verbose console boot: skip the splash and show kernel boot output graphically
# VERBOSE=1
# SPLASH=0
```

`VERBOSE=1` or `SPLASH=0` disables the splash. The file is optional and
bounded: maximum **4096 bytes**, regular files only (directories/non-regular
entries rejected without panic), read with checked/fallible allocation and
parsed in `libboot-abi`. Missing, unreadable, empty, oversized, non-UTF-8 or
malformed files emit a warning and fall back to defaults (splash on, verbose
off); malformed/unknown lines inside a valid file are ignored with a warning.
UTF-8 BOM, CRLF, comments (`#`/`;`), quotes, case-insensitive keys/bools and
duplicate keys (last wins) are supported. Serial diagnostics are always emitted
in both modes.

## Boot ABI

Boot ABI compatibility is versioned independently from the project release
version. The product release code is informational and a mismatch only logs a
warning; binary compatibility is decided by magic, `BOOT_ABI_VERSION` and
`BOOTINFO_STRUCT_SIZE`.

| Constant | Value | Description |
| -------- | ------- | ------------- |
| `BOOTINFO_MAGIC` | `0x4E444F53` | "NDOS" magic in `BootHeader` |
| `BOOT_ABI_VERSION` | `2` | Explicit BootInfo/FramebufferInfo layout version |
| `BOOTINFO_STRUCT_SIZE` | `120` | `size_of::<BootInfo>()` for ABI v2 |
| `FRAMEBUFFER_INFO_SIZE` | `48` | `size_of::<FramebufferInfo>()` for ABI v2 |
| `KERNEL_BOOT_MARKER_SECTION` | `.neodos.boot` | ELF section carrying the kernel's required marker |
| `KERNEL_VERSION_CODE` / `RELEASE_VERSION_CODE` | `(57 << 8) \| 0` = `0x3900` | v0.57.0 product release code, informational only |

### Validation both directions

- **Bootloader → kernel (before jump):** the kernel embeds a 16-byte
  `libboot_abi::BootAbiMarker` (`magic = "NDOSABI\0"`, `abi_version`,
  `struct_size`) in `.neodos.boot`, kept by `kernel.ld` (`KEEP`). The bootloader
  parses the ELF64 section header table (`validate_kernel_elf_marker`) and
  refuses to load/jump to a kernel with a missing, old or mismatched marker
  (`Status::ABORTED` plus serial error).
- **Kernel entry (before any field read):** `rust_start(*const BootInfo)` rejects
  a null or misaligned pointer before forming any typed reference, then reads
  only the 16-byte `BootHeader` from the raw pointer, checks magic,
  `BOOT_ABI_VERSION` and `BOOTINFO_STRUCT_SIZE` in that order, and only then
  forms `&BootInfo`. Incompatible headers never get interpreted as the current
  layout: the kernel sets a distinct LED pattern (magic/null `0b001`, ABI
  version `0b010`, struct size `0b011`, misaligned pointer `0b100`; the byte-slice
  validator also maps `TruncatedHeader` to `0b101`), prints a raw serial diagnostic and halts. A
  misaligned pointer is rejected as `BootAbiError::MisalignedPointer` without
  UB or a panic; `validate_boot_header_bytes` rejects slices shorter than 16
  bytes as `TruncatedHeader`.
- **Release version:** `BootHeader::release_version` vs `KERNEL_VERSION_CODE`
  mismatch is logged as an informational warning (`kwarn!`) after serial init.
- **Runtime metadata for updaters:** the kernel writes the validated
  bootloader release code/version, `BootAbiVersion` and `BootInfoStructSize`
  to `\Registry\Machine\Software\NeoDOS\Boot`; `neoupdate /STATUS` displays
  them and `/BASE` compares the candidate kernel's `.neodos.boot` marker
  against the running bootloader ABI before staging a slot.

### Validation procedure

```bash
# 1. Shared layout/validation + boot.cfg host tests
cargo test --manifest-path libboot-abi/Cargo.toml

# 2. Build a valid pair and confirm the embedded marker in the kernel ELF
cargo build --manifest-path neodos-kernel/Cargo.toml
readelf -SW neodos-kernel/target/x86_64-unknown-none/debug/neodos_kernel | grep .neodos.boot
readelf -x .neodos.boot neodos-kernel/target/x86_64-unknown-none/debug/neodos_kernel
# Expect: .neodos.boot section, 16 bytes, content "NDOSABI\0" + 02 00 00 00 + 78 00 00 00
# (ABI v2, struct_size 120 = 0x78).

# 3. Boot the valid image with QEMU/OVMF (bootloader logs "Kernel boot ABI v2",
#    kernel accepts the header and completes the test suite)
neodev build --image && neodev test --backend qemu --kvm

# 4. Negative checks (host tests cover all combinations deterministically)
cargo test --manifest-path libboot-abi/Cargo.toml --lib
# - old/absent kernel marker -> MarkerError::MissingMarker / UnsupportedAbiVersion
# - kernel header ABI/version/size mismatch -> BootAbiError before field access
# - release version mismatch -> accepted (warning only)
```

For a manual mismatched pair, build a kernel from an older branch (without
`.neodos.boot` or with a different `BOOT_ABI_VERSION`) and boot the new
bootloader: the bootloader logs `Kernel boot ABI marker rejected` and returns
`Status::ABORTED` without jumping. Conversely, a stale bootloader/corrupted
`BootInfo` header is rejected by the kernel entry with a serial diagnostic and
LED code rather than misinterpreting fields.

### Validation results (branch `fix/boot-abi-gop-config`)

- `cargo test --manifest-path libboot-abi/Cargo.toml`: 27 passed (layout,
  headers, ABI validation, misaligned/truncated BootInfo, ELF marker and
  ELF64 x86-64 program-header validation, GOP raw pixel-format classification,
  geometry/overflow/address checks including BltOnly/Bitmask and absent GOP,
  `boot.cfg` limits/BOM/CRLF/UTF-8/malformed/duplicates).
- `readelf -SW/-x .neodos.boot kernel.elf`: `.neodos.boot` 16 bytes at file
  offset `0x3c2d98`, bytes `4e444f53 41424900 02000000 78000000`
  (`"NDOSABI\0"`, ABI v2, struct_size 120).
- Valid pair, `neodev test --backend qemu --kvm` SMP1/SMP2/SMP4: bootloader logs
  `Kernel boot ABI v2 (struct 120 bytes)`; 1436 kernel tests + Command + Shell
  PASS. `--resolution none` (no GOP): fallback continues, 1436 tests PASS.
- Intentionally mismatched old kernel marker (patched `.neodos.boot` ABI byte
  from `2` to `1` in the ESP `kernel.elf`): bootloader logs
  `Kernel boot ABI marker rejected: UnsupportedAbiVersion { found: 1, expected: 2 }`
  and `refusing to jump`; no kernel banner.
- Intentionally stale bootloader `BootInfo` header (`struct_size = 104`):
  kernel entry logs `[BOOT] FATAL: incompatible BootInfo header:
  UnexpectedStructSize { found: 104, expected: 120 }` and halts without
  interpreting the layout as current (no kernel banner).
- Release version mismatch (`RELEASE_VERSION_CODE = 0x3800`): kernel logs
  `Release version mismatch (informational): bootloader v3800, kernel v3900;
  boot ABI v2 accepted` and continues booting.
- `boot.cfg` QEMU boots: absent, empty, malformed (`NO_EQUALS`), oversized
  (4097 bytes) log warnings and render the default splash; exact max 4096 bytes
  is accepted; `VERBOSE=1` skips the splash and completes the test suite.

## RAM Disk

If `neodos.fs` is found on the ESP, the bootloader allocates pages and copies
the filesystem image into memory, passing the address/size in `BootInfo`. The
kernel calls `drivers::block::set_ram_disk()` to register it as the `RAMDISK`
block device. If no FS image is found, the kernel expects a real disk with
a NeoDOS partition.
