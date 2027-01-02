# NeoDOS — A Modern Rust Operating System for x86-64

[Español](README.es.md)

[![Version](https://img.shields.io/badge/version-v0.59.0-blue.svg)](CHANGELOG.md)
[![Tests](https://img.shields.io/badge/tests-1714-green.svg)](neodos-kernel/src/testing.rs)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](neodos-kernel/rust-toolchain.toml)
[![Organization](https://img.shields.io/badge/org-NeoDOS--Project-blueviolet.svg)](https://github.com/NeoDOS-Project)

> **Official repository moved to the [NeoDOS-Project](https://github.com/NeoDOS-Project) organization.**

NeoDOS is a 64-bit operating system written in Rust with a hybrid architecture: a monolithic kernel with a microkernel-style isolated driver subsystem. It boots via UEFI and supports SMP, an NT-style priority scheduler, certified capability-based drivers, a custom filesystem, and ACL-based security.

> **Philosophy:** Explicit over magic. Layers, not heaps. Fail fast, fail clearly. Isolated drivers, small kernel.

---

## Architecture in 30 Seconds

```text
UEFI boot → Bootloader → Kernel → NeoInit (PID 1) → Desktop (Ring 3) → NeoShell
```

The kernel is organized into five vertical layers:

1. **Arch (x86_64)** — GDT, IDT, four-level paging, SMP trampoline
2. **HAL v0.4** — raw/safe split, 26 extern "C" primitives, confined assembly
3. **System Services** — scheduler (4 priorities, aging, work stealing), memory (buddy+slab, demand paging), KOBJ, VFS, IPC/pipes, IRP async I/O, Event Bus, NT6 security
4. **NEM Driver Runtime** — certification pipeline (8 states), capabilities (12 flags), X4 isolation (16 slots × 1 MB), versioned ABI
5. **Syscall SSDT** — SSDT RAX 0-99, 256-slot table, O(1) dispatch, separate permissions table

---

## Current Status

| Aspect | Status |
| --------- | -------- |
| **Kernel** | v0.59.0 — SSDT RAX 0-99, 31 boot phases |
| **Drivers NEM** | Standalone NEM v3 drivers (PS/2, serial, RTC, ACPI, PCI, ATA, AHCI, virtio-blk) + reference driver |
| **User-mode** | Ring 3 graphical desktop and NeoShell, DoomRS, .NXE utilities and shared .NXL libraries |
| **Object Manager** | Unified Ob: handles, KOBJ, URN, security (RAX 60-66) |
| **Input** | 4 Virtual Terminals (Alt+F1-F4), per-VT input queues, shadow buffers |
| **Virtual Terminals** | Console state save/restore per VT, framebuffer shadow redraw |
| **SMP** | 16 CPUs, per-CPU KPRCB, INIT-SIPI-SIPI AP bring-up, IPI (reschedule, TLB shootdown, call-function) |
| **Scheduler** | Dispatch commit point (`SELECT → VALIDATE FRAME → COMMIT → DISPATCH`), work stealing, per-CPU runqueues |
| **Security** | NT6 SRM: SID, Token, ACL, ACE, SeAccessCheck |
| **Performance** | HPET → APIC timer 1 KHz, slab with per-CPU hot cache, work stealing |

---

## Project Organization

NeoDOS is now developed under the [NeoDOS-Project](https://github.com/NeoDOS-Project) GitHub organization.

| Repository | Description |
|------------|-------------|
| [NeoDOS](https://github.com/NeoDOS-Project/NeoDOS) | Main repository (kernel, bootloader, drivers, tools, docs) |
| [.github](https://github.com/NeoDOS-Project/.github) | Community health files, issue and PR templates |

---

## Quick Start

NeoDev is an external development tool; install it first:

```bash
cargo install --git https://github.com/NeoDOS-Project/NeoDev.git

neodev build --image     # bootloader + kernel + user binaries + GPT disk image
neodev run               # QEMU + OVMF, serial, GDB :1234
neodev test              # automated test suite
neodev list              # discover workspace projects
neodev clean             # clean build artifacts
```

> If `neodev test` reports filesystem failures after an interactive boot,
> `disk_image.img` may be dirty: rebuild with `neodev build --image`
> and retry. See `docs/development/testing.md`.

---

## Key Documentation

| Document | Description |
| ----------- | ------------- |
| [Architecture Vision](docs/architecture/vision.md) | Historical master plan and roadmap (Spanish) |
| [Architecture](docs/architecture/overview.md) | Current system architecture |
| [Source of Truth](docs/architecture/source-of-truth.md) | Architectural invariants and contracts |
| [Boot](docs/boot/boot-flow.md) | Boot sequence, phases, GPT layout |
| [Syscalls](docs/kernel/syscalls.md) | Complete syscall reference |
| [Object Manager](docs/kernel/objects.md) | Ob types, namespace, operations |
| [Memory](docs/memory/memory.md) | Buddy allocator, slab, demand paging |
| [Drivers](docs/drivers/overview.md) | NEM format, certification, capabilities |
| [Filesystem](docs/filesystem/overview.md) | NeoFS, VFS, IoStack |
| [Desktop](docs/userland/desktop.md) | Graphical desktop, windows and launchers |
| [DoomRS](docs/userland/doomrs.md) | DoomRS engine, resources and execution |
| [Repository Architecture](docs/architecture/repository.md) | Multi-repository organization proposal |
| [Documentation Index](docs/README.md) | Master documentation index |
| [Testing](docs/development/testing.md) | Test suite, harness and caveats |
| [Debug](docs/development/debugging.md) | GDB debugging guide |

---

## License

NeoDOS is experimental software. Use it at your own risk.
