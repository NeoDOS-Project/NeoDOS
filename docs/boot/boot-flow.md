# Boot Flow

## UEFI Bootloader

The bootloader resides in `neodos-bootloader/` (target `x86_64-unknown-uefi`).
UEFI firmware (OVMF for QEMU) parses the GPT, finds the ESP (FAT32), and loads
`/EFI/BOOT/BOOTX64.EFI`.

### Bootloader Steps

1. **Initialize UEFI services** — call `uefi::helpers::init()`, set up logging
2. **Initialize GOP** — open `GraphicsOutput` protocol via `GetProtocol` (shared
   open; avoids crash on ThinkPad X270). Enumerate all GOP handles if first
   handle fails. Extract framebuffer address, width, height, stride, pixel
   format (32-bpp RGB/BGR only) and validate `stride * height * 4 <= size`
3. **Load kernel ELF** — read `\EFI\NeoDOS\kernel.elf` from ESP via
   `SimpleFileSystem`. Parse ELF header: locate PT_LOAD segments, compute
   address range, allocate pages via `AllocateType::Address` (fallback to
   `AnyPages` if exact address fails), copy segment data, zero BSS
4. **Load NeoDOS FS image** — read `\EFI\NeoDOS\neodos.fs` from ESP, allocate
   pages via `AllocateType::AnyPages`, copy image into allocated memory
5. **Locate ACPI RSDP** — scan UEFI configuration tables for ACPI 2.0 GUID
   (preferred), fallback to ACPI 1.0 GUID
6. **Boot config + graphical splash** — read optional `\EFI\NeoDOS\boot.cfg`
   (`VERBOSE=0/1`, `SPLASH=1/0`). In normal mode render the embedded
   320×212 BGRX NeoDOS logo (`neodos-bootloader/assets/neodos-boot-logo.bgrx`)
   through GOP `BLT_VIDEO_FILL` + `BLT_BUFFER_TO_VIDEO`, centred dynamically on
   the active resolution, and set `FramebufferInfo.flags` bit 0
   (`FB_FLAG_SPLASH_ACTIVE`). Unsupported/small resolutions, GOP failures or
   verbose mode skip the splash and keep the graphical console path
7. **ExitBootServices** — 2-second stall, then `exit_boot_services()` captures
   the final UEFI memory map (buffer leaked via `core::mem::forget`)
8. **Jump to kernel** — `cli`, transmute entry point to
   `extern "sysv64" fn(&BootInfo) -> !`, call with BootInfo reference

### BootInfo Struct

```rust
#[repr(C)]
pub struct BootInfo {
    pub magic: u32,                    // 0x4E444F53 ("NDOS")
    pub version: u32,                  // bootloader version code
    pub fb_info: FramebufferInfo,      // base_address, size, width, height, stride, bpp, format, flags
    pub memory_map_addr: u64,          // physical address of UEFI memory map
    pub memory_map_size: u64,          // total size in bytes
    pub memory_map_desc_size: u64,     // size of each descriptor
    pub memory_map_desc_version: u32,  // descriptor format version
    pub fs_image_addr: u64,            // physical address of FS image (RAM disk)
    pub fs_image_size: u64,            // size in bytes
    pub acpi_rsdp_addr: u64,           // ACPI RSDP (0 if not found)
}
```

## Graphical Boot Splash Lifecycle

The splash is rendered only by the UEFI bootloader; the kernel never draws
the logo or duplicates the renderer. `FramebufferInfo.flags` bit 0
(`FB_FLAG_SPLASH_ACTIVE`) carries the hand-off in the existing reserved bytes
(BootInfo size and offsets are unchanged).

1. **Bootloader** renders the logo centred on pure black over the full screen
   via GOP BLT and sets the splash flag. The asset is embedded with
   `include_bytes!`; there is no image decoder or direct framebuffer format
   assumption (GOP converts the `BltPixel` buffer to the active mode).
2. **Kernel phase 1** (`graphics::init`) sees the flag and skips the initial
   black clear. While the splash is active, `graphics::with_renderer` returns
   `None`, cursor blink/VT redraws are suppressed, and `console` output only
   updates serial logging (and harmless state); no boot text is painted over
   the logo. Serial diagnostics remain complete.
3. **Interactive UI hand-off / readiness contract** — before printing its
   first prompt, NeoShell, NeoLogon (and future NeoUI) calls
   `libneodos::console::dismiss_boot_splash()`, which sends
   `ObSetInfoClass::DismissBootSplash = 71` (empty payload) to
   `\Global\Info\VtInfo`. The kernel clears the screen, resets console state
   and all VT shadow buffers, and re-enables console rendering. DismissBootSplash
   is the explicit "UI ready" signal; no executable names are coupled in the
   kernel (#1146).
   - NeoInit queries splash state through `ObInfoClass::BootSplash = 63` (one
     byte on `\Global\Info\VtInfo`, READ access) and polls only while the
     splash is active, using bounded `sys_ob_wait_timeout` slices (100 ms).
     An inactive splash skips polling entirely, so successful boots are not
     delayed.
   - If the spawned shell exits before dismissing, NeoInit dismisses once and
     prints the accurate early-exit message. If the UI is still alive and has
     not dismissed after a bounded deadline (8 s), NeoInit dismisses as a
     fallback but keeps supervising the live child until it exits (never kills
     it); custom/non-dismissing UIs therefore cannot leave the logo stuck.
   - Spawn failures and short-lived child exits use bounded exponential backoff
     (`sys_sleep_ms`, 100 ms → 2 s cap) to prevent respawn storms. NeoInit calls
     `dismiss_boot_splash()` on spawn/wait failure so diagnostics are visible.
4. **Panics and critical boot failures** reveal diagnostics immediately:
   the panic handler resets console state and clears the splash with a
   non-blocking `try_lock`, and fatal boot paths (`storage`, `superblock`,
   `filesystem mount`, `user slot`, `NeoInit spawn`) dismiss the splash before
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
| 0 | Verify boot info magic + version. Halt on bad magic | `rust_start():106` |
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

`VERBOSE=1` or `SPLASH=0` disables the splash. Invalid values or unknown keys
are ignored; serial diagnostics are always emitted in both modes.

## Boot ABI

| Constant | Value | Description |
| ---------- | ------- | ------------- |
| `BOOTINFO_MAGIC` | `0x4E444F53` | "NDOS" magic in BootInfo |
| `KERNEL_VERSION_CODE` | `(57 << 8) \| 0` = `0x3900` | v0.57.0 |
| `BOOT_VERSION` | `(57 << 8) \| 0` = `0x3900` | Bootloader version (v0.57.0); must equal `KERNEL_VERSION_CODE` |

The bootloader version (`boot_info.version`) is compared against
`KERNEL_VERSION_CODE` at kernel entry (`neodos-kernel/src/boot/mod.rs`). A
mismatch is non-fatal but produces a `kwarn!(Kernel, "Version mismatch...")` on
the serial console. Both values follow the project version and must be bumped
together, as described in `skills/release/SKILL.md`. Current state:
kernel and bootloader both use `0x3900` (v0.57.0); keep
`BOOT_VERSION`, `KERNEL_VERSION_CODE` and both `Cargo.toml` versions in sync.

## RAM Disk

If `neodos.fs` is found on the ESP, the bootloader allocates pages and copies
the filesystem image into memory, passing the address/size in `BootInfo`. The
kernel calls `drivers::block::set_ram_disk()` to register it as the `RAMDISK`
block device. If no FS image is found, the kernel expects a real disk with
a NeoDOS partition.
