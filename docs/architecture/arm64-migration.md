# NeoDOS — Migración multiarquitectura (x86_64 + aarch64)

> **Documento:** `docs/architecture/arm64-migration.md`
> **Estado:** Propuesta v1 — auditoría completada, pendiente de aprobación
> **Objetivo:** que kernel, bootloader, librerías, userland y drivers **compilen**
> para `x86_64` y `aarch64`
> **Fuera de alcance:** arranque real en aarch64 (fase opcional 8)
> **Seguimiento:** GitHub Issues `ARM64-01..16`
> **Fecha:** 2026-12-06

---

## 1. Resumen ejecutivo

NeoDOS es hoy x86_64-only: no existe `arch/aarch64`, ni backend HAL alternativo,
ni target aarch64 en build/CI, ni Issues previas de multiarquitectura.

La buena noticia es que el acoplamiento es **estructural, no total**. La mayor
parte de la lógica (Object Manager, VFS, NeoFS, red, Configuration Manager,
política de scheduler, crypto, i18n) es portable. El trabajo consiste en aislar
la frontera de arquitectura, no en reescribir el sistema operativo.

| Pieza | Estado | Distancia a compilar en aarch64 |
| ------- | -------- | --------------------------------- |
| Bootloader UEFI | Casi portable | Baja: ABI de llamada, `cli`, validación ELF |
| Kernel | Acoplado a x86 | Alta: `arch/x64`, HAL, paginación, contexto |
| HAL | Solo x64 | Media: backend aarch64 de las primitivas |
| `libneodos` | 15 usos de `int 0x80` | Baja: capa por arquitectura |
| NXL (6) | 24 `asm!` + `hlt` | Media: wrappers y flags |
| Userbin (64) | 3 focos x86 + 63 configs | Baja: configuración y 4 fuentes |
| Drivers NEM (10) | Casi todos MMIO | Media para compilar; alta para ejecutar |
| Build/CI/NeoDev | 100 % x86 | Media-alta: targets, rutas, imagen, QEMU |

**Estimación:** 6–10 semanas con 2–3 agentes en paralelo; 10–15 semanas en
solitario. El camino crítico es `arch facade → backend aarch64 → gating x86`.

---

## 2. Alcance y niveles de soporte

Se definen tres niveles para evitar que el port se convierta en un arranque
completo sin querer:

| Nivel | Nombre | Criterio |
| ------- | -------- | ---------- |
| **Tier 1** | x86_64 bootable | Estado actual: `neodev build --image` y `neodev test` |
| **Tier 2** | aarch64 compila | Todos los artefactos compilan y enlazan; sin arranque |
| **Tier 3** | aarch64 bootable | Arranque en QEMU `virt` hasta shell y tests |

Este documento planifica **Tier 1 + Tier 2**. Tier 3 queda como milestone
separado y opcional.

Definición de hecho para Tier 2:

- Kernel y bootloader producen ELF/PE con la máquina correcta.
- `libneodos`, las bibliotecas NXL, los binarios de usuario y los drivers compilan para aarch64.
- x86_64 sigue arrancando y pasando tests sin regresiones.
- CI compila ambas arquitecturas.
- La documentación y el manifiesto ABI reflejan la realidad.

---

## 3. Línea base auditada

| Métrica | Valor |
| --------- | ------- |
| Kernel | 315 archivos `.rs`, ~90.773 líneas |
| `arch/x64` | 20 archivos, ~6.784 líneas |
| HAL | ~2.243 líneas |
| Scheduler | 29 archivos, ~10.097 líneas |
| Syscalls | 54 archivos, ~13.150 líneas |
| Referencias `arch::x64` fuera de `arch/` | **579** (347 `cpu_local`, 142 `paging`) |
| `global_asm!` | 6 bloques |
| `asm!` inline | 113 invocaciones en 13 archivos |
| Archivos que usan el crate `x86_64` | 19 (10 genéricos con `PageTableFlags`) |
| `.cargo/config.toml` | **75**; 71 con `-melf_x86_64` |
| Userbin | 64 crates, 63 configs, 63 `.nxe` |
| NXL | 6 crates |
| Drivers NEM | 9, compilados y empaquetados por `neodev build --nem` |
| Syscalls asignadas | 37; `MAX_VALID = 99`; tabla de 256 |
| ABI | v8; `INT 0x80`; RAX/RBX/RCX/RDX/R8/R9 |
| Toolchain | `nightly-2026-12-06`; targets aarch64 disponibles |
| CI | Solo kernel x86; sin bootloader/userbin/NXL/drivers |

El árbol de trabajo puede contener cambios locales ajenos a esta auditoría. El
documento no depende de ellos y no los modifica.

---

## 4. Bloqueadores principales

1. **Dependencia `x86_64` sin target-gate.** `neodos-kernel/Cargo.toml` la
   declara para todos los targets; en aarch64 falla al compilar.
2. **No existe `arch/aarch64`.** `arch/mod.rs` solo expone `x64`; el arranque
   llama directamente a GDT/IDT/PIC/APIC/SMP/paging x86.
3. **HAL solo x64.** Las primitivas tienen semántica x86: puertos, MSR, CR3,
   IRQL, TSC.
4. **Tipos x86 en código genérico.** `PageTableFlags` y `PageFaultErrorCode`
   aparecen en 10 archivos fuera de `arch/`/`hal/`.
5. **Layout de usuario dentro de `arch/x64/paging.rs`.** `USER_BASE`,
   `USER_CODE_BASE`, `USER_STACK_TOP`, el span dinámico de imagen, heap, mmap
   y la tabla lógica de slots son política, no mecanismo.
6. **Per-CPU y context switch atados a GS/IRETQ.** `Kprcb` y las run queues se
   usan en 347 sitios; el frame de contexto es x86.
7. **Entrada de syscall x86.** `INT 0x80` + `iretq`; en aarch64 es `SVC #0` +
   `ERET`.
8. **Asm fuera de `arch/`.** `syscall/usermode.rs`, `libneodos/seh.rs`, NXL,
   `_rdtsc` en `libnet`/`ntpd`, `cli`/`sti` en `input/vt.rs`, `[rbp+8]` en
   `scheduler/diag/vfs_owner.rs`.
9. **Bootloader.** `asm!("cli")`, `extern "sysv64"`, loader sin validación de
   máquina y BSS no inicializado cuando `p_filesz == 0`.
10. **Build, imagen y CI.** Targets, 75 configs, rutas fijas, `BOOTX64.EFI`,
    NeoDev y scripts asumen x86.

---

## 5. Mapa de mecanismos x86_64 → aarch64

| Mecanismo | x86_64 | aarch64 | Impacto |
| ----------- | -------- | --------- | --------- |
| Interrupciones | IDT + `iretq` | `VBAR_EL1` + vectores + `ERET` | Alto |
| Segmentación | GDT/TSS | No existe; `SP_EL1`, `TPIDR_EL1` | Medio |
| Per-CPU | `GS_BASE` | `TPIDR_EL1` (kernel), `TPIDR_EL0` (user) | Alto |
| Syscall | `INT 0x80` | `SVC #0` | Medio |
| IRQ controller | LAPIC/IOAPIC/PIC | GICv3 (ICC_* sysregs) | Alto |
| Timer | PIT/HPET/APIC/TSC | Generic Timer (`CNTPCT_EL0`) | Alto |
| Paginación | PML4/PDPE/PD/PT, 2 MB | TCR/TTBR/MAIR, 4 KB/2 MB/1 GB | Alto |
| FPU | FXSAVE/FXRSTOR | FPSIMD (`FPSR`/`FPCR`) | Medio |
| Máscara IRQ | STI/CLI | `DAIF` | Bajo |
| Port I/O | `inb/outb` | No existe; MMIO | Medio |
| Serial | 16550 COM1 | PL011 MMIO | Bajo |
| Teclado | PS/2 | USB HID / UEFI input | Alto (runtime) |
| RTC | CMOS | PL031 MMIO | Bajo |
| ATA PIO | Port I/O | AHCI/NVMe/virtio | Medio |
| Power | ACPI S5 / reset port | PSCI `SYSTEM_OFF`/`SYSTEM_RESET` | Medio |
| SMP | INIT-SIPI-SIPI | PSCI `CPU_ON` | Alto |
| ELF | `EM_X86_64=62`, `R_X86_64_RELATIVE=8` | `EM_AARCH64=183`, `R_AARCH64_RELATIVE=1027` | Medio |
| NXE/NXL | ELF64 PIE/ET_DYN | Mismo formato; cambia machine/relocs | Medio |
| NEM | Relocs x86 en v3 | v4 con `arch` + relocs ARM64 | Alto |
| UEFI | `BOOTX64.EFI` | `BOOTAA64.EFI` | Bajo |

---

## 6. Diseño objetivo

### 6.1 Una sola fuente, dos backends

```text
neodos-kernel/src/
  arch/
    mod.rs          # cfg(target_arch) -> pub use current
    x64/            # backend actual
    aarch64/        # backend nuevo (stubs primero)
  hal/
    mod.rs          # API estable de primitivas
    x64/            # implementación actual
    aarch64/        # DAIF/WFI/TPIDR/MMIO/TTBR/GIC/timer
  memory/           # PageFlags, page faults, layout de usuario
  scheduler/        # Kprcb/runqueues neutrales + contexto por arch
```

Regla de oro: `arch::x64` y `arch::aarch64` no se mencionan fuera de `arch/` y
`hal/`. El código genérico usa `arch::current`, `hal::*`, `memory::PageFlags`
y `arch::percpu`.

### 6.2 Qué mover fuera de `arch/x64`

| Hoy en `arch/x64` | Destino | Motivo |
| ------------------- | --------- | -------- |
| Constantes de layout de usuario | `memory/` | Es política, no mecanismo |
| `Kprcb`, run queues, slab caches | `scheduler/` + `memory/` | Solo el acceso es arch |
| Ticks, uptime, tick rate | `hal::time` | El reloj es arch; la contabilidad no |
| Niveles IRQL, `IrqMutex` | `hal::irql` | Solo STI/CLI es arch |
| `FxArea` y save/restore | `arch::fpu` | Tamaño fijo por arquitectura |
| `usermode.rs` (IRETQ) | `arch::usermode` | Transición Ring 0/3 |
| Serial 16550 | `arch::serial` | PL011 en ARM |

Esto reduce el backend aarch64 de "reimplementar 6.784 líneas" a unas
**1.500–2.500 líneas** de mecanismo real.

### 6.3 ABI de syscalls

Se conservan números, errores y semántica (ABI v8); solo cambia el transporte.

| | x86_64 | aarch64 |
| --- | -------- | --------- |
| Número | RAX | x8 |
| Argumentos | RBX, RCX, RDX, R8, R9 | x0–x4 |
| Retorno | RAX | x0 |
| Instrucción | `INT 0x80` | `SVC #0` |

El stub aarch64 debe salvar/restaurar los registros que el contrato x86
preserva. Documentar la enmienda como **Regla 13.1.4** en
`docs/architecture/source-of-truth.md`.

Recomendación: extraer un crate `libneo-abi` (no_std) con números, errores y
`raw_syscall0..4` por arquitectura, usado por `libneodos` y las 6 NXL. Hoy hay
cuatro copias del mismo asm.

### 6.4 ELF, NXE y NXL

- `infra/elf.rs`: sustituir `EM_X86_64` por `arch::elf::EM_MACHINE`; añadir
  `R_AARCH64_RELATIVE=1027`, `GLOB_DAT=1025`, `JUMP_SLOT=1026`, `ABS64=257`.
- `syscall/nxl.rs`: mismos cambios para imports de NXL.
- Tests: añadir fixtures aarch64 y `cfg(target_arch)`.
- `InvalidMachine` debe seguir rechazando la máquina equivocada.
- Mantener `NXL_BASE = 0x1e00_0000` y `AbiTable` v8: el layout es neutral a
  64 bits y no obliga a romper el ABI.

### 6.5 NEM

NEM v3 no tiene campo de arquitectura y sus relocaciones son x86.

Problema crítico: el kernel está en `0x0400_0000` y los drivers en
`0x3000_0000` (704 MB). En x86 un `R_X86_64_PLT32` alcanza ±2 GB; en aarch64 un
`bl` (`CALL26`) solo alcanza **±128 MB**. No cabe.

Opciones:

| Opción | Valoración |
| -------- | ----------- |
| Tabla de punteros HST + `blr` | **Recomendada**: sin límite de rango y refuerza aislamiento |
| PLT/trampolines cerca de los drivers | Funciona, pero añade mecanismo al loader |
| Reposicionar `DRIVER_ISO_BASE` | No escala y toca layout existente |

Para Tier 2 basta compilar los drivers como librerías. El modelo de llamada
y NEM v4 se deciden en la fase 6.

### 6.6 ACPI-first para el runtime

AAVMF expone RSDP en ARM. MADT contiene la descripción de GIC y GTDT la del
generic timer. Reutilizar `hal/acpi` evita escribir un parser FDT para QEMU
`virt`. El device tree queda para hardware real (Raspberry Pi y similares).

---

## 7. Hallazgos verificados que condicionan el plan

### 7.1 NXE sin metadata de arquitectura

`NEM_ARCH` (`0x0007`) está documentado en `docs/userland/nxe-format.md`, pero
ningún crate emite `.note.neodos`: no hay `link_section` ni macro de metadata.
Los `.nxe` reales no la contienen.

Es un gap preexistente y una oportunidad: implementarla ahora con
`NEM_ARCH=aarch64` permite rechazar artefactos de la arquitectura equivocada.

### 7.2 Deriva de documentación en el layout de usuario

| Dato | Docs | Código |
| ------ | ------ | -------- |
| Tamaño máximo de binario | Dinámico (span ELF) | **Sin cap fijo** (ventana de usuario ~28.75 MiB + memoria libre) |
| Pila | 64 KB | **256 KB** separada del código + guarda 4 KiB |
| Slot | 256 KB | **Lógico (1..24)**; rango de código dinámico |
| Número de slots | 58 | **25 lógicos** |

Corregir al mover las constantes a `memory/`, antes de que el backend ARM las
herede.

### 7.3 Paquetes sin validación de arquitectura

- `tools/nxpbuild` fija `"x86_64"`.
- `libneopkg` escribe el TLV `ARCH`, pero `verify()` solo comprueba CRC.
- `neoget` ignora `ARCH`.
- `nxeinfo` rechaza todo lo que no sea `62` y mantiene un límite obsoleto de
  64 KB.
- `nxdump` solo mapea `62`.

Riesgo: instalar o inspeccionar un artefacto de otra arquitectura sin error.

### 7.4 Bugs del bootloader a corregir ya

`load_elf()` no valida `EI_CLASS`, `EI_DATA` ni `e_machine`; ignora `p_align`
y W^X. Además, el zeroing de BSS solo ocurre si `p_filesz > 0`, por lo que un
`PT_LOAD` puramente BSS no se limpia. El fallback `AnyPages` avisa de que
"likely crash" pero continúa. No son específicos de ARM, pero el port los
heredaría.

### 7.5 Contrato de arranque implícito

`arch/x64/entry.rs` fija `esp = 0x1FFF0000` y salta a `rust_start` sin pasar
argumentos; `BootInfo` llega en `rdi` por convención. En aarch64 hay que
hacerlo explícito: `BootInfo` en `x0`, pila desde un símbolo del linker y
estado de entrada documentado.

`BootInfo` mide 120 bytes (boot ABI v2, align 8) y su layout es idéntico en
LP64; incluye una cabecera estable de 16 bytes (`magic`, `abi_version`,
`struct_size`, `release_version`). `BootInfo` y `FramebufferInfo` (48 bytes) ya
no están duplicados: viven en `libboot-abi`, con aserciones compile-time de
`size_of`/`offset_of` y tests host. El kernel incrusta el marcador
`.neodos.boot` que el bootloader valida antes del salto.

### 7.6 NeoDev: versión y backend

| Fuente | Versión | Commit |
| -------- | --------- | -------- |
| Clon local | **0.6.1** | `f56c965` |
| Binario instalado | 0.3.3 | — |
| CI (`NEODEV_REV`) | 0.3.3 | `b1aa8a5` |

El plan debe fijar 0.6.x y actualizar CI. Además, `neodev.toml` usa
`backend = "virtualbox"`; QEMU requiere `--backend qemu`. `--quick` compila
solo kernel y bootloader, no userbin/NXL/NEM.

### 7.7 Emulación aarch64 disponible

Verificado en el host: QEMU 11.1.3, AAVMF, `-machine virt`, CPUs
`cortex-a72`/`neoverse-n1`, dispositivos `e1000`/`ahci`/`nvme`/`virtio-blk-pci`.
KVM cruzado no funciona en host x86; hay que usar TCG. VirtualBox no es una
opción asumible para ARM sin un backend específico.

---

## 8. Roadmap por fases

### Fase 0 — Baseline y guardrails (3–4 días)

- Documento `docs/architecture/multiarch.md` o este mismo, con tiers.
- Añadir `aarch64-unknown-none` y `aarch64-unknown-uefi` al CI y a la doc.
- `scripts/check-arch-boundaries.sh`: prohibir `x86_64::`,
  `core::arch::x86_64`, `int 0x80`, `-melf_x86_64` y `BOOTX64` fuera de
  `arch/`, `hal/` y del tooling de build.
- Job aarch64 **no bloqueante** al principio.

**Salida:** los fallos de aarch64 son de código, no de entorno.

### Fase 1 — Build y bootloader (1–2 semanas)

- Target-gate de `x86_64` en `neodos-kernel/Cargo.toml`.
- Secciones `[target.aarch64-*]` en kernel, bootloader, `libneodos`, NXL,
  userbin y drivers.
- Bootloader: `extern "C"`, `msr daifset`, validación ELF, zeroing de BSS.
- Contrato de arranque explícito y pila desde el linker.
- `neodev.toml` con targets por arquitectura y `--arch`.

**Salida:** el bootloader produce `BOOTAA64.EFI` (PE32+ ARM64); el kernel falla
solo por código.

### Fase 2 — Fachada de arquitectura (3–4 semanas)

- `arch::current` y módulos `arch::{cpu,percpu,paging,interrupts,context,serial,fpu,smp,probe}`.
- Reemplazar las 579 referencias `arch::x64` fuera de `arch/`.
- `memory::PageFlags` y `memory::PageFaultError`.
- Mover layout de usuario, `Kprcb`, tiempo e IRQL a módulos neutrales.
- Eliminar asm fuera de `arch/`/`hal/` y `cfg`-gatear `register_tests`.

**Salida:** el kernel x86 arranca igual; el código genérico no menciona x86.

### Fase 3 — Backend aarch64 mínimo (3–4 semanas, paralela con Fase 2)

- `arch/aarch64/`: entry, DAIF, WFI, `TPIDR_EL1`, MMIO, TTBR/TLBI stub,
  vector table stub, GIC/timer/PL011 stub.
- `hal/aarch64/`: primitivas con `panic!("ARM64-RUNTIME")` donde no aplique.
- Linker script y `_start` aarch64; `rust_start` con `extern "C"`.
- Auditoría de memory ordering (TSO → orden débil).

**Salida:** `cargo build --release --target aarch64-unknown-none` produce un
ELF con `e_machine=183`.

### Fase 4 — Gating de subsistemas x86 (1–2 semanas)

- GDT/IDT/TSS, PIC/LAPIC/IOAPIC/MSI, PIT/HPET/APIC, PS/2, ATA PIO, CMOS RTC y
  VGA tras `cfg(target_arch = "x86_64")` o backend aarch64.
- El pipeline de arranque mantiene las fases portables (memoria, Ob, VFS, Cm,
  red).
- Drivers built-in por MMIO se mantienen; ATA/PS2/RTC quedan x86-only.

**Salida:** el kernel aarch64 enlaza sin símbolos x86; x86 no cambia.

### Fase 5 — Syscall ABI y userland (2–3 semanas, paralela)

- `SVC #0` en kernel y wrappers; frame de syscall neutral.
- `libneodos`: módulo `syscall/arch/{x86_64,aarch64}.rs`.
- NXL: migrar los 24 `asm!` y `hlt` → `wfi`.
- `libneodos/seh.rs`: `ENOSYS`/no-op en aarch64.
- `libnet`/`ntpd`: `_rdtsc` → `ob_uptime_ms` o `CNTVCT_EL0`.
- `neocfg`/`neolocale`: arquitectura desde `cfg!(target_arch)`.
- Emitir y validar `.note.neodos` con `NEM_ARCH`.

**Salida:** todos los NXE y NXL compilan para aarch64; sin `int 0x80`/`rdtsc` fuera
de `arch/`.

### Fase 6 — ELF/NXE/NXL y drivers (2 semanas, paralela)

- Constantes `EM_AARCH64`/`R_AARCH64_*` y fixtures aarch64.
- `abi/kernel-abi.json` con mapeo de registros por arquitectura.
- `cargo check --target aarch64-unknown-none` para los 10 drivers.
- Decidir NEM v4/ELF y el modelo de llamada HST vs PLT.
- `tools/nxpbuild --arch aarch64`; validación de `ARCH` en `libneopkg`/`neoget`.
- NeoTools: `nxeinfo`, `nxdump`, `nxpkg` con 183/aarch64.

**Salida:** artefactos con machine correcta; drivers compilan como librerías.

### Fase 7 — NeoDev, CI e integración (1–2 semanas)

- `neodev build --arch aarch64`; rutas por target; `BOOTAA64.EFI`.
- Matriz CI dual y guard de fronteras.
- Verificación de `e_machine` y de máquina PE.
- `neodev test` x86 intacto; ARM con error explícito hasta Tier 3.
- Actualizar `NEODEV_REV` a 0.6.x, scripts y `.gdbinit`.

**Salida:** hito **compilación dual** cerrado.

### Fase 8 — aarch64 bootable (opcional, otro milestone)

MMU/TCR/MAIR, GICv3, generic timer, PL011, PSCI, ACPI (MADT/GTDT), virtio,
GOP/ramfb, QEMU `virt` + AAVMF + TCG, arranque hasta shell y tests.
6–10 semanas adicionales. **No forma parte de Tier 2.**

---

## 9. Issues propuestas

Milestone sugerido: **`v0.57.1 — Multi-arch (arm64 compile)`**, independiente
de `v0.57 — Executive Manager`.

| ID | Título | Prioridad | Depende de |
| ---- | -------- | ----------- | ------------ |
| ARM64-01 | Build scaffolding dual + targets CI | `priority/high` | — |
| ARM64-02 | Bootloader aarch64 (ABI C, daifset, ELF, BSS) | `priority/high` | 01 |
| ARM64-03 | Fachada `arch::current` y tipos neutrales | `priority/critical` | 01 |
| ARM64-04 | Backend aarch64 mínimo + enlace kernel | `priority/critical` | 03 |
| ARM64-05 | Gating de subsistemas x86 | `priority/high` | 04 |
| ARM64-06 | Syscall ABI dual (`svc #0`) | `priority/high` | 03 |
| ARM64-07 | Userbin/NXL aarch64 | `priority/high` | 06 |
| ARM64-08 | ELF/NXE/NXL machine + relocs | `priority/medium` | 03 |
| ARM64-09 | Drivers/NEM/NXP aarch64 | `priority/medium` | 03 |
| ARM64-10 | NeoDev multi-arch + imagen/CI | `priority/high` | 01, 02, 04, 07 |
| ARM64-11 | Docs y gobernanza multiarch | `priority/medium` | 01–10 |
| ARM64-12 | (Opcional) Boot QEMU virt | `priority/low` | 05, 10 |
| ARM64-13 | Metadata NXE con `NEM_ARCH` y validación | `priority/medium` | 01 |
| ARM64-14 | Modelo de llamada NEM para aarch64 (HST) | `priority/medium` | 09 |
| ARM64-15 | Contrato de arranque explícito y pila por linker | `priority/high` | 01 |
| ARM64-16 | Auditoría de memory ordering (TSO → débil) | `priority/medium` | 03 |

---

## 10. Criterios de aceptación del hito

- [ ] `neodos-kernel`: `cargo build --release --target aarch64-unknown-none`
      produce un ELF `EM_AARCH64`.
- [ ] `neodos-bootloader`: `cargo build --release --target aarch64-unknown-uefi`
      produce PE32+ `AA64`.
- [ ] `libneodos` + bibliotecas NXL + binarios de usuario compilan para aarch64.
- [ ] Los drivers compilan como librerías para aarch64.
- [ ] x86: `neodev build --image` y `neodev test` siguen pasando.
- [ ] `scripts/check-arch-boundaries.sh` verde.
- [ ] CI dual verde; docs y ABI actualizados.
- [ ] `readelf -n` de un `.nxe` arm muestra `NEM_ARCH=aarch64`.
- [ ] `neoget` rechaza un `.nxp` de arquitectura distinta.
- [ ] Un `PT_LOAD` solo-BSS queda a cero (test del bootloader).
- [ ] `BootInfo` mantiene tamaño y offsets en ambas arquitecturas (v2: 120 bytes; `FramebufferInfo`: 48 bytes; marcador `.neodos.boot` validado).
- [ ] Ningún driver aarch64 depende de `bl` a más de 128 MB.

---

## 11. Verificación y CI

### 11.1 Comandos locales

```bash
rustup target add aarch64-unknown-none aarch64-unknown-uefi

(cd neodos-kernel && cargo build --release --target aarch64-unknown-none)
(cd neodos-bootloader && cargo build --release --target aarch64-unknown-uefi)

(cd libneodos && cargo build --target aarch64-unknown-none)
for d in lib*-nxl; do (cd "$d" && cargo build --release --target aarch64-unknown-none); done
for d in userbin/*/; do (cd "$d" && cargo build --release --target aarch64-unknown-none); done

for d in drivers/*/; do (cd "$d" && cargo check --target aarch64-unknown-none); done

llvm-readelf -h neodos-kernel/target/aarch64-unknown-none/release/neodos_kernel
llvm-readelf -h neodos-bootloader/target/aarch64-unknown-uefi/release/neodos_bootloader.efi
```

### 11.2 Matriz CI

| Job | x86_64 | aarch64 |
| ----- | -------- | --------- |
| Kernel build | Sí | Sí |
| Bootloader build | Sí (nuevo) | Sí (nuevo) |
| Userbin/NXL | Opcional | `cargo check`/build |
| Drivers | Opcional | `cargo check` |
| Dead-code guard | Sí | No (baseline x86) |
| `neodev test` | Local | No hasta Tier 3 |
| `check-arch-boundaries` | Sí | Sí |

### 11.3 Emulación (Fase 8)

```bash
qemu-system-aarch64 -machine virt,accel=tcg -cpu cortex-a72 -m 256 \
  -bios /usr/share/AAVMF/AAVMF_CODE.fd \
  -device virtio-blk-pci,drive=disk -drive if=none,file=disk_image.img,id=disk \
  -serial stdio
```

KVM no acelera aarch64 en un host x86. Usar TCG. Serial en PL011
(`0x09000000`), no COM1.

---

## 12. Riesgos

| Riesgo | Mitigación |
| -------- | ----------- |
| El port deriva a "arrancar arm64" | Tier 2 explícito; stubs `panic!` etiquetados |
| Per-CPU/context switch es lo más delicado | Mover Kprcb/runqueues a código neutral |
| `PageTableFlags` sigue filtrándose | Guard de CI + revisión en `skills/review` |
| 63 configs de userbin se desincronizan | Script generador o workspace |
| NEM v3 no es multiarch | No empaquetar NEM arm en Tier 2 |
| `bl` fuera de rango en NEM | Tabla HST con `blr` |
| ABI v8 "congelada" | Enmienda documentada: mismos números, distinto transporte |
| Modelo de memoria débil | Auditoría de barreras en Fase 3 |
| CI lento por 70+ builds | `CARGO_TARGET_DIR` compartido y caché |
| Toolchain nightly cambia | Pin `nightly-2026-12-06` + targets |
| Bootloader carga en dirección fija | Verificar `AllocateAddress` en AAVMF; fallback actual no sirve |

---

## 13. Decisiones pendientes

1. **NEM:** tabla HST con `blr` (recomendada) frente a PLT/trampolines.
2. **Runtime:** ACPI-first en QEMU `virt` (recomendado) frente a parser FDT.
3. **Hardware real:** solo QEMU, solo placas concretas, o ambos.
4. **VirtualBox:** declararlo no soportado para ARM o invertir en backend.
5. **Milestone:** crear `v0.57.1` o colgar las Issues de otro existente.

---

## 14. Referencias

- `docs/architecture/source-of-truth.md` — invariantes y contrato de syscalls.
- `docs/architecture/overview.md` — flujo de arranque y mapa de subsistemas.
- `docs/architecture/vision.md` — estrategia a largo plazo.
- `docs/kernel/hal.md` — diseño de la HAL.
- `docs/kernel/syscalls.md` — tabla y convención de syscalls.
- `docs/kernel/objects.md` — Object Manager.
- `docs/filesystem/overview.md` — VFS/NeoFS.
- `docs/networking/stack.md` — pila TCP/IP.
- `docs/drivers/nem-spec.md` — formato NEM.
- `docs/userland/nxe-format.md` — formato NXE y metadata.
- `docs/userland/nxl.md` — formato NXL y ABI.
- `docs/development/testing.md` — suites y harness.
- `neodev.toml`, `.github/workflows/ci.yml` — build y CI actuales.

---

## 15. Historial

| Fecha | Cambio |
| ------- | -------- |
| 2026-12-06 | Propuesta inicial: auditoría de kernel, boot/build, ABI y userland |
