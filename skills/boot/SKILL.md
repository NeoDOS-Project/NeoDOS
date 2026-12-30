---
name: boot
description: Modify the bootloader, kernel boot sequence, boot phases, or BootInfo ABI
---

# Boot Flow

## When to use

Modifying the UEFI bootloader, the kernel boot sequence (`src/boot/mod.rs`
`init()` / `src/main.rs` `rust_start()`), the `BootInfo` struct, GPT layout, RAM
disk loading, or boot-time initialization order.

## Goal

Modify the boot process without breaking phase ordering, BootInfo ABI
compatibility, or critical invariants (memory map, framebuffer, filesystem image).

## References

- `docs/boot/boot-flow.md` — boot flow documentation
- `neodos-bootloader/` — UEFI bootloader source (target `x86_64-unknown-uefi`)
- `libboot-abi/` — single source of truth for `BootInfo`, `FramebufferInfo`,
  boot ABI constants/validation, kernel ELF marker and `boot.cfg` parser
- `src/boot/mod.rs` — `init(boot_info)` boot sequence
- `src/main.rs` — `rust_start(*const BootInfo)` header validation, release code,
  `.neodos.boot` marker
- `src/drivers/storage/gpt.rs` — GPT parsing
- `src/drivers/storage/block.rs` — RAM disk registration (`set_ram_disk`)
- `src/object/namespace/` — Ob namespace root (`\`) and standard directories

## Boot ABI (BootInfo)

Defined once in `libboot-abi/src/lib.rs`; the bootloader and kernel both use
path dependency `libboot-abi` (never duplicate the structs).

```rust
#[repr(C)]
pub struct BootHeader {               // 16 bytes at offset 0
    pub magic: u32,                   // 0x4E444F53 ("NDOS")
    pub abi_version: u32,             // BOOT_ABI_VERSION = 2
    pub struct_size: u32,             // BOOTINFO_STRUCT_SIZE = 120
    pub release_version: u32,         // product release code, informational
}

#[repr(C)]
pub struct BootInfo {                 // 120 bytes, align 8
    pub header: BootHeader,
    pub fb_info: FramebufferInfo,     // 48 bytes: base, size, width, height, stride, bpp, format, flags
    pub memory_map_addr: u64,
    pub memory_map_size: u64,
    pub memory_map_desc_size: u64,
    pub memory_map_desc_version: u32,
    pub _reserved0: u32,
    pub fs_image_addr: u64,
    pub fs_image_size: u64,
    pub acpi_rsdp_addr: u64,
}
```

| Constant | Value | Description |
| -------- | ------- | ------------- |
| `BOOTINFO_MAGIC` | `0x4E444F53` | "NDOS" magic |
| `BOOT_ABI_VERSION` | `2` | Boot binary layout revision; bump on any incompatible layout change |
| `BOOTINFO_STRUCT_SIZE` | `120` | `size_of::<BootInfo>()` |
| `FRAMEBUFFER_INFO_SIZE` | `48` | `size_of::<FramebufferInfo>()` |
| `KERNEL_BOOT_MARKER_SECTION` | `.neodos.boot` | ELF section with the kernel's required marker |
| `KERNEL_VERSION_CODE` / `RELEASE_VERSION_CODE` | `(57 << 8) \| 0` = `0x3900` | v0.57.0 product release code, informational only |

`BootHeader::abi_version`/`struct_size` are the compatibility contract, separate
from the product release version (`KERNEL_VERSION_CODE`/`RELEASE_VERSION_CODE`).

- The bootloader validates the kernel ELF `.neodos.boot` marker
  (`validate_kernel_elf_marker`) before loading/jumping and rejects old or
  incompatible kernels (`Status::ABORTED` + serial error).
- The kernel entrypoint `rust_start(*const BootInfo)` rejects null and misaligned
  pointers before forming any typed reference, reads only the 16-byte
  `BootHeader` from the raw pointer, validates magic, `BOOT_ABI_VERSION` and
  `BOOTINFO_STRUCT_SIZE`, and only then forms `&BootInfo`. On mismatch it sets a
  distinct LED pattern (magic/null `0b001`, ABI version `0b010`, size `0b011`,
  misaligned pointer `0b100`; the byte-slice validator also maps
  `TruncatedHeader` to `0b101`), prints a raw
  serial diagnostic and halts.
- A release-version mismatch is a warning only (`kwarn!`), logged after serial
  init.

## Bootloader steps (`neodos-bootloader/`)

1. **UEFI init** — `uefi::helpers::init()`, logging.
2. **GOP init** — open `GraphicsOutput` via shared `GetProtocol`; if
   `get_handle_for_protocol` fails or the first handle is unusable, enumerate
   via `find_handles`. Classify the raw GOP pixel-format discriminant via
   `libboot_abi::gop_pixel_format_from_raw` (do **not** call
   `ModeInfo::pixel_format()`, which panics on invalid firmware values in uefi
   0.37; the raw field is read through the `repr(transparent)` `ModeInfo` view
   with compile-time size/align assertions). Validate format/dims/stride/
   overflow/address arithmetic (`libboot-abi`) before calling `frame_buffer()`
   (never on `BltOnly`), then base non-null and capacity; no-GOP falls back to
   `NO_GOP_FALLBACK`.
3. **Load kernel ELF** — read `\EFI\NeoDOS\kernel.elf` (regular file, bounded
   fallible read), validate `.neodos.boot` marker, parse `PT_LOAD` via
   `libboot_abi::KernelElf` (ELF64 little-endian x86-64 `e_machine=0x3e`,
   phdr table bounds, segment file/address bounds and alignment, entry inside
   `PT_LOAD`), allocate pages with checked arithmetic (verify the returned base
   matches the required address), copy segments, zero full `memsz` including BSS.
4. **Load FS image** — read `\EFI\NeoDOS\neodos.fs` (regular file), allocate + copy.
5. **Locate ACPI RSDP** — scan UEFI config tables (ACPI 2.0, fallback 1.0).
6. **Boot config + splash** — `boot.cfg` optional, max 4096 bytes, defaults on
   any error; splash buffer uses `try_reserve_exact`.
7. **ExitBootServices** — 2 s stall, capture the final memory map.
8. **Jump to the kernel** — `cli`, call `entry(*const BootInfo) -> !`.

## Kernel boot phases (`src/boot/mod.rs`)

| Phase | Description |
| ----- | ----------- |
| 0 | Verify boot info magic + version (halt on bad magic) |
| 1 | Graphics init, RAM disk setup, serial init, benchmark init |
| 2 | GDT (5 selectors + TSS), IDT (exceptions + IRQs + INT 0x80), MSI, PIC remap |
| 3 | HPET init + APIC timer calibration, PS/2 + USB HID init |
| 2.5 | Physical memory: parse UEFI map, buddy allocator, crash dump area (16 MB @ 0x0F000000), watchdog |
| 2.75 | Kernel heap: slab + linked-list allocator fallback |
| 2.759 | Object Manager init |
| 2.7595 | Timer Manager init (64 slots) |
| 2.76 | Ob namespace: `\`, `\Global`, `\Device`, `\Registry`, `\Ob\Process`, `\Security`, `\Global\Info\` |
| 2.77 | Security init (default admin/user tokens) |
| 2.8 | SMP: per-CPU KPRCB, INIT-SIPI-SIPI |
| 2.9 | IPI: reschedule, TLB shootdown, call-function |
| 2.91 | I/O APIC: detect from MADT, disable PIC, route ISA IRQs |
| 3 | **STI**; 4 GiB identity map via 2 MB huge pages |
| 3.0 | Demand paging: split heap + mmap huge pages into 4 KB PTEs |
| 3.1 | TEB page at 0x7000 (`USER_ACCESSIBLE`) for SEH |
| 3.2 | PCIe ECAM: read MCFG, map MMIO, activate |
| 3.3 | Storage init: ATA → AHCI → NVMe → VirtIO probe (priority NVMe > VirtIO > AHCI > ATA) |
| 3.4 | GPT scan, IoStack creation, Block Cache, Page Cache (128 × 4 KB) |
| 3.4b | NeoDOS FS mount → C: |
| 3.4c | FAT32 ESP mount → A: |
| 3.5 | Input manager init (VT subsystem, keyboard) |
| 3.80 | Driver Isolation Layer: 16 × 1 MB slots @ 0x30000000 |
| 3.85 | Boot driver loader: BOOT → SYSTEM `.nem` (dependency-sorted) |
| 3.86 | AHCI port reclaim |
| 3.87 | NEM bridges (RTC), NXL region init, hot-reload, NXL loader |
| 3.88 | Networking init: ARP cache, `\Device\Tcp`/`\Device\Udp`, NICs via NEM |
| 3.881 | Registry init (Cm): create `\Registry` tree, mount SYSTEM hive |
| 3.881b | Default registry values |
| 3.9 | ABI freeze validation (`syscall::validate_abi()`, frozen-ABI verifier) |
| 4 | Kernel self-tests, `netpump` kernel thread, benchmarks, NeoInit (PID 1) |

## GPT layout

| Part | Filesystem | LBA | Mount | GPT Type GUID |
| ---- | ---------- | --- | ----- | ------------- |
| 1 | FAT32 (ESP) | 2048-206847 | A: | C12A7328-F81F-11D2-BA4B-00A0C93EC93B |
| 2 | NeoDOS FS | 206848-227327 | C: | EBD0A0A2-B9E5-4433-87C0-68B6B72699C7 |

The GPT is parsed by `src/drivers/storage/gpt.rs` on the primary block device.

## Steps

### 1. Modify a boot phase

Add the step in `src/boot/mod.rs` (or `rust_start()`), ordered by dependency.
Early init functions may be annotated `#[link_section = ".init"]` so their memory
is reclaimed after boot — never reference them later.

### 2. Add/change a field in `BootInfo`

1. Edit the struct only in `libboot-abi/src/lib.rs` (both sides depend on it).
2. Update the compile-time `size_of`/`align_of`/`offset_of` assertions and bump
   `BOOT_ABI_VERSION` and `BOOTINFO_STRUCT_SIZE` (`FRAMEBUFFER_INFO_SIZE` if the
   framebuffer layout changed). `BootHeader::current` and the kernel marker pick
   up the constants automatically.
3. Set it in the bootloader before `ExitBootServices`.
4. Use it in the kernel (`src/boot/mod.rs`) only after entry header validation.
5. Regenerate `abi/kernel-abi.json` (`cargo run --manifest-path tools/abi-manifest/Cargo.toml`)
   and update `docs/boot/boot-flow.md` / `docs/architecture/overview.md`.
6. Run `cargo test --manifest-path libboot-abi/Cargo.toml` and verify the new
   marker with `readelf -x .neodos.boot ...`. Do not change product versions.

### 3. Modify the GPT layout

Partition geometry is produced by NeoDev (`neodev/src/image.rs`) and configured
via `neodev.toml` / `neodev build --neodos-size`. Update `src/drivers/storage/gpt.rs`
if partition numbers or types change.

### 4. Modify RAM disk loading

The bootloader passes `neodos.fs` via `BootInfo::fs_image_addr/size`; the kernel
registers it:

```rust
drivers::storage::block::set_ram_disk(fs_image_addr, fs_image_size);
```

### 5. Add an init step to NeoInit (PID 1)

NeoInit source: `userbin/neoinit/src/main.rs`. The kernel launches it at Phase 4
after tests complete.

## Best practices

- Phases are dependency-ordered — never initialize a subsystem before its
  prerequisites.
- `BootInfo`/`FramebufferInfo` live only in `libboot-abi`; both sides MUST use
  the same `BOOT_ABI_VERSION` and `BOOTINFO_STRUCT_SIZE`.
- Kernel entry MUST validate the header from the raw pointer before touching
  any other field; release mismatch stays a warning only.
- Kernel ELF MUST keep the `.neodos.boot` section in `kernel.ld` (`KEEP`).
- Kernel image loads at physical address `0x4000000`; don't hardcode others.
- Prefer fractional phase numbering (2.761, 3.881) over renumbering.
- Rebuild the image (`neodev build --image`) after any GPT or boot change.

## Common mistakes

- Forgetting to bump `BOOT_ABI_VERSION` / `BOOTINFO_STRUCT_SIZE` (and delete the
  old kernel marker) on an incompatible `BootInfo`/`FramebufferInfo` change.
- Duplicating `BootInfo`/`FramebufferInfo` instead of importing `libboot-abi`.
- Reading `BootInfo` fields before validating the header, or conflating release
  version with boot ABI version.
- Calling `gop.frame_buffer()` before checking `PixelFormat` (BltOnly panics).
- Calling `ModeInfo::pixel_format()` on raw firmware data: an invalid
  discriminant panics in uefi 0.37. Read the raw u32 and use
  `gop_pixel_format_from_raw`.
- Forming `&BootInfo` from a misaligned raw pointer: align-check before the
  typed reference; reject with `MisalignedPointer` (`0b100`).
- Trusting ELF headers without checking class/data, `e_machine = 0x3e`, phdr
  table bounds, `p_offset + p_filesz`, `p_vaddr + p_memsz`, alignment and
  entry-in-`PT_LOAD` bounds.
- Adding heap allocation before the heap phase, or namespace ops before Phase 2.76.
- Enabling interrupts before Phase 3 (STI).
- Editing GPT geometry without updating the image builder / `gpt.rs`.
- Referencing a `#[link_section = ".init"]` function after boot.

## Final checklist

- [ ] `BootInfo`/`FramebufferInfo` changed only in `libboot-abi`; ABI version,
      struct size, layout assertions and `abi/kernel-abi.json` updated
- [ ] `cargo test --manifest-path libboot-abi/Cargo.toml` passes
- [ ] New phase placed after all dependency phases
- [ ] Kernel marker present (`readelf -SW`/`-x .neodos.boot`) and bootloader
      rejects incompatible kernels
- [ ] GPT changes reflected in the image builder and `gpt.rs`
- [ ] RAM disk loads and mounts correctly
- [ ] `neodev build --image` succeeds; `neodev test` passes
- [ ] QEMU boots to the shell (valid and mismatched pair checks documented)
- [ ] `docs/boot/boot-flow.md` updated
- [ ] `neodev check-deps` passes
