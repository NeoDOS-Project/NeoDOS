# BUG v0.56.2 — hijos que no se despachan y shell que no despierta con 1 vCPU

- Worktree: `/home/amartinper/rust-os/neodos-v056` (detached en `af05613`, v0.56.2)
- Entorno de reproducción: VirtualBox 7.2 sobre este host, VM `NeoDOS-T`, VRDE off
- Build: `~/rust-os/neodev/target/release/neodev` 0.6.0 con
  `--config /tmp/neodev-vbox1.toml`
- Estado: causa raíz identificada, parche aplicado y verificado en 1 y 2 vCPUs.
  No se ha hecho `push`; los cambios están sin commitear en el worktree.

## 1. Resumen ejecutivo

El scheduler no tiene ningún timer periódico en VirtualBox. VirtualBox no expone
tabla ACPI HPET, y el kernel solo inicializaba el timer del APIC local cuando el
HPET existía. El fallback declarado ("PIT 18.2 Hz") nunca programaba el canal 0
del 8254 ni habilitaba el APIC local del BSP, así que **IRQ0 (timer) e IRQ1
(teclado) no se entregaban**.

Consecuencias:

- **1 vCPU**: el shell bloqueado en `READB` nunca se despacha al teclear,
  porque el IRQ del teclado no llega (el APIC local del BSP no está habilitado)
  y, aunque llegase, no hay tick de timer que fuerce el cambio de contexto.
- **2 vCPUs**: el teclado funciona (el APIC del BSP queda habilitado de rebote
  por el bring-up de los AP), pero sigue sin haber timer. Los hijos solo se
  despachan por la ruta de retorno de syscall (`syscall_try_resched`). Si el
  hijo se activa en otra CPU que está en `HLT`, el `IPI_RESCHEDULE` solo pone
  `need_resched`; como el `idle_task` no lo consulta y no hay tick de timer, el
  hijo queda `Ready` para siempre.

No es una regresión de `bbce481`: el código de inicialización de timers es
idéntico entre `79b359b` y `af05613` (`git diff 79b359b af05613 -- timers boot`
sale vacío). Por eso el fallo de 1 vCPU también aparece en `79b359b`, como se
había observado.

## 2. Reproducción

### 2.1 Preparación

```bash
cd /home/amartinper/rust-os/neodos-v056
~/rust-os/neodev/target/release/neodev build --image --config /tmp/neodev-vbox1.toml
VBoxManage controlvm NeoDOS-T poweroff
VBoxManage storageattach NeoDOS-T --storagectl AHCI --port 0 --device 0 --type hdd --medium none
rm -f /tmp/bisect.vdi
VBoxManage convertfromraw disk_image.img /tmp/bisect.vdi --format VDI
VBoxManage storageattach NeoDOS-T --storagectl AHCI --port 0 --device 0 --type hdd --medium /tmp/bisect.vdi
VBoxManage modifyvm NeoDOS-T --cpus 1 --vrde off
: > /tmp/neodos_t_serial.log
VBoxManage startvm NeoDOS-T --type headless
```

Esperar a que el log contenga de verdad `C:\> _[READB] enter` antes de inyectar.
No inyectar antes del prompt.

### 2.2 Inyección de teclas

```bash
# "uptime" + Enter
VBoxManage controlvm NeoDOS-T keyboardputscancode 16 96 19 99 14 94 17 97 32 b2 12 92 1c 9c
# "ver" + Enter
VBoxManage controlvm NeoDOS-T keyboardputscancode 2f af 12 92 13 93 1c 9c
```

### 2.3 Resultado en `af05613` sin parche

Con 1 vCPU y el binario instrumentado con trazas de diagnóstico
(`/tmp/log-1cpu-debug.log`):

```text
NeoDOS Kernel v0.56.2 (git af05613)
[HPET] ERROR: ACPI HPET table not found
[TIMER] WARN: HPET not available, using PIT (18.2 Hz)
[MSI] delivery self-check: skipped (no LAPIC)
...
C:\> _[READB] enter pid=7 tid=8 vt=0 ...
[READB] blocking pid=7 tid=8 vt=0 (Blocked state set)
```

Tras inyectar `ver` + Enter:

```text
tdbg=0          # timer_handler_inner nunca se ejecutó
kbd=0           # keyboard_handler nunca recibió un scancode
readb_exit=0    # el shell no salió nunca del READB
```

Con 2 vCPUs el teclado sí funciona (`READB] exit` aparece), pero el timer
tampoco se ejecuta: el tick global no avanza y `uptime` queda a 0.

## 3. Causa raíz

Cadena exacta, en `neodos-kernel/src/boot/mod.rs` y
`neodos-kernel/src/timers/`:

```rust
// boot/mod.rs (af05613)
timers::init();                       // HPET ausente -> TimerSource::Pit
...
if timers::active() == timers::TimerSource::Hpet {
    if timers::apic::init_apic_timer() { ... }   // solo con HPET
}
```

1. `timers::init()` elige PIT cuando `hpet::init_hpet()` falla, pero **no
   programa el canal 0 del PIT**. Confía en el estado post-reset del firmware,
   que en VirtualBox deja IRQ0 sin generar.
2. `timers::apic::init_apic_timer()` es el único sitio del BSP que:
   - habilita el APIC local (`IA32_APIC_BASE.EN` + `SVR`),
   - publica la dirección del registro EOI (`set_lapic_eoi_addr`),
   - programa el LVT timer periódico de 1 kHz.
   Y solo se ejecuta si el HPET existe.
3. En 1 vCPU no hay APs, y el bring-up de APs es el único sitio que llama a
   `init_apic_enable()`. Resultado: el APIC local del BSP queda sin habilitar
   por software y el I/O APIC no tiene destino; IRQ0 e IRQ1 se descartan.
4. En 2 vCPUs el AP habilita su propio APIC y, de paso, publica el EOI global,
   lo que hace funcionar IRQ1. Pero IRQ0 sigue sin fuente periódica (el PIT no
   está programado), así que no hay preempción por timer.

Sin timer, el único punto de despacho es el retorno de syscall
(`syscall_try_resched`). Eso explica que un hijo creado y activado desde el
propio syscall del padre sí corra (`uptime` en nuestra primera prueba de 2
vCPUs), pero que falle de forma intermitente cuando el hijo se re-homing a una
CPU ociosa: el `IPI_RESCHEDULE` solo marca `need_resched` y el `idle_task` hace
`hlt` en bucle sin consultarlo.

## 4. Commits de la ventana `79b359b..af05613`

Ninguno introduce la causa; la ventana solo hace el fallo más visible:

| Commit | Relación con el síntoma |
| --- | --- |
| `bbce481` fix(sched): 1-vCPU stall | Introduce `prefer_ring3` y los gates de `preempt_disabled`; dependen de que exista tick de timer. No arregla ni causa la ausencia de timer. |
| `d98b28c` pre-framebuffer hardening | Añade IPI al hacer `Ready` un hilo. Correcto, pero el IPI solo marca `need_resched`; sin timer no se actúa. Es el commit más cercano al síntoma "hijo creado y no despachado". |
| `15e944d` SMEP/SMAP | Irrelevante en esta VM: `[CPU_FEAT] SMEP=false SMAP=false`. |
| `79b359b` frame bloqueado | Necesario para reanudar syscalls bloqueantes; no toca timers. |

Estrechamiento: el fallo es **portabilidad del subsistema de timers**, no una
regresión del scheduler en esa ventana. `git diff 79b359b af05613 --
neodos-kernel/src/timers neodos-kernel/src/boot/mod.rs` está vacío.

## 5. Parche aplicado

Seis ficheros: el arranque de timers, el diagnóstico de syscalls y un punto de
exclusión mutua del Service Manager que el timer recién habilitado destapó.

### 5.1 `neodos-kernel/src/boot/mod.rs`

- Habilita el APIC local del BSP siempre, con
  `timers::apic::init_apic_enable()`, antes de habilitar interrupciones.
- Inicializa el timer del APIC **siempre**, no solo con HPET.
- Tras activar el APIC timer, vuelve a registrar los hooks del HAL
  (`timers::register_hal_hooks()`) para publicar 1 kHz en lugar del 18 Hz del
  fallback (evita que `uptime` corra 55x rápido).
- Si el APIC timer no está disponible y la fuente es PIT, programa el canal 0.

### 5.2 `neodos-kernel/src/timers/apic.rs`

- `init_apic_enable()` fuerza `IA32_APIC_BASE.EN` por software (con guarda
  CPUID.01H:EDX[9]) y habilita `SVR`; antes devolvía `false` si el firmware
  dejaba el APIC deshabilitado, que es justo el caso a corregir.
- `calibrate_apic_bus()` cae a `calibrate_apic_bus_tsc()` cuando no hay HPET.
  Usa el TSC ya calibrado en `boot_benchmark::init()` contra el PIT canal 2.

### 5.3 `neodos-kernel/src/timers/mod.rs`

- `program_pit_channel0()`: programa el 8254 canal 0 en modo 2 con divisor
  65535 (~18.2 Hz). Solo se usa si el APIC timer no se puede inicializar.
- `register_hal_hooks()` pasa a `pub` para poder refrescar la tasa tras cambiar
  de fuente.
- Nuevo test `timer_hal_rate_matches_active_source`.

### 5.4 `neodos-kernel/src/syscall/resched.rs`

`[SYSCALL_CORRUPT]` es un chequeo heurístico por CPU: guarda el frame de usuario
en phase 0 y lo compara en phase 1. Si un syscall bloqueante se expropia y otro
hilo ejecuta un syscall en la misma CPU, la comparación es un falso positivo.
Se añade `SAVED_USER_TID` y solo se compara cuando el TID coincide. Con el timer
funcionando el chequeo se disparaba 16 veces en cada arranque; ahora da 0.

### 5.5 `neodos-kernel/src/services/registry.rs`

Con el timer ya activo, con 2 vCPUs el arranque se quedaba de forma
reproducible en `[SM] start service idx=2` (Netd). `sm_start_auto_services`
mantiene `SERVICE_MANAGER` (spin lock no IRQ-safe) durante
`start_service → spawn_process → create_process_from_ob_path`. Si el timer
expropia el hilo de arranque ahí y la siguiente selección prefiere trabajo
Ring 3, el hilo puede quedarse `Ready` sin volver a ejecutarse y el arranque no
termina.

El parche envuelve ese crítico con `preempt_disable()`/`preempt_enable()`
(INV-3 / Regla 14): un hilo que mantiene un lock no IRQ-safe no puede ser
despachado. Con esto, 3 arranques consecutivos de 2 vCPUs llegan al prompt y
completan los 4 servicios.

## 6. Evidencias con el parche

### 6.1 1 vCPU (`/tmp/final-1cpu.log`)

```text
[+] BSP local APIC enabled
[MSI] delivery self-check: PASS (vector 48)
[+] APIC timer active (1002672 KHz bus)
...
[READB] exit pid=7 tid=8 bytes_read=1   (x11)
...
activo 0h 0m 14s (monotónico 14812 ms, tick 1000 Hz)
[SYSCALL_CORRUPT] ... (0 líneas)
```

`ver` y `uptime` se ejecutan y devuelven salida; el teclado despierta el shell.

### 6.2 2 vCPUs (`/tmp/final-2cpu.log`)

```text
[+] BSP local APIC enabled
[MSI] delivery self-check: PASS (vector 48)
[SM] auto-start complete: 4 started, 0 failed
...
[OB] Process spawned: child_pid=9 entry=0x...
...
0.56.2
activo 0h 0m 40s (monotónico 40628 ms, tick 1000 Hz)
[SYSCALL_CORRUPT] ... (0 líneas)
```

Además, 3 arranques consecutivos de 2 vCPUs llegaron al prompt con
`auto-start complete` (antes del arreglo de `registry.rs` el arranque se
quedaba en el servicio índice 2 de forma reproducible).

### 6.3 Suite automática

```text
neodev test --backend qemu --config /tmp/neodev-vbox1.toml --timeout 600

[PASS] Kernel tests: 1143 passed
[PASS] Command tests passed
[PASS] Shell tests passed
OVERALL: PASSED
```

Baseline `af05613` sin parche, mismo comando: los tests de kernel pasan pero
la suite se queda colgada antes de los command tests
(`Command tests FAILED or not run`, STALL a los 120 s). El parche no solo
desbloquea la suite, también añade un test de regresión.

### 6.4 Matriz 1/2/4 vCPU

`kernel.elf` reconstruido antes de la matriz (el runner de tests refresca la
imagen desde los artefactos, no recompila el kernel; usar un ELF obsoleto da
resultados inválidos).

| Ejecución | Resultado |
| --- | --- |
| VirtualBox 1 vCPU (varias) | PASS: prompt, teclado, `uptime`, 0 `SYSCALL_CORRUPT` |
| QEMU 1 vCPU Skylake, ×3 | 2 PASS; 1 STALL en la fase de shell (TCPTEST) |
| QEMU 1 vCPU `qemu64` | PASS (1143 kernel + command + shell) |
| QEMU 2 vCPU Skylake | PASS (1143 kernel + command + shell) |
| QEMU 4 vCPU Skylake | ejecución 1 STALL en TCPTEST; ejecución 2 PASS |

El stall de QEMU/TCG en TCPTEST es el problema preexistente de #917 (modelo de
CPU y red en bucle local), no la ruta de timers: `qemu64`, 2 vCPU y el segundo
intento de 4 vCPU pasan, y VirtualBox es determinista. #917 queda abierta por
ese motivo; la parte de portabilidad timer/APIC de este informe está resuelta.

`neodev check-deps`: 0 violaciones.

## 7. Riesgos y notas

- **Calibración por TSC**: en hardware sin HPET se asume que el TSC está
  calibrado (lo está: `boot_benchmark::init()` corre al principio). Si en algún
  platform `tsc_khz()==0`, el APIC timer no se inicializa y se usa PIT como
  antes.
- **Doble fuente de IRQ0**: en hardware real donde el firmware deje el PIT
  corriendo, el IOAPIC podría seguir entregando IRQ0 además del APIC timer
  (ambos vector 32). En VirtualBox y QEMU no ocurre (PIT parado / HPET legacy
  desactivado). Queda como mejora enmascarar explícitamente el pin GSI del
  timer al activar el APIC timer.
- **Sleep hook del HPET**: se probó a conservar el busy-wait del HPET tras
  cambiar al APIC timer; con QEMU/TCG eso correlacionó con un cuelgue de
  `tcptest`. El parche final mantiene el hook solo cuando el HPET es la fuente
  activa (comportamiento previo), y `sleep_hint` usa `io_delay` en el resto.
- **Service Manager**: el `preempt_disable` cubre el bucle de auto-arranque.
  Otros caminos que mantengan `SERVICE_MANAGER` durante operaciones bloqueantes
  deberían revisarse con el mismo criterio (INV-3).
- **CPUID APIC**: se comprueba el bit 9 de CPUID.01H:EDX antes de tocar los
  MSR/MMIO del APIC.
- **`[SYSCALL_CORRUPT]`**: el chequeo sigue existiendo para el mismo hilo; si
  vuelve a aparecer, ahora sí indica un frame realmente distinto.
- **Tiempo de arranque**: con 1 kHz el arranque hace más trabajo de timer; en
  nuestras medidas 1 vCPU tarda ~41 s hasta el prompt y 2 vCPUs ~10-45 s. Las
  ejecuciones de 2 vCPUs que parecían "lentas" antes de este parche estaban en
  realidad atascadas en `[SM] start service idx=2` (ver 5.5).
- No se ha tocado `~/rust-os/neodos` ni la VM `NeoDOS-RDP`.

## 8. Estado del árbol

```text
HEAD detached at af05613
 M neodos-kernel/src/boot/mod.rs
 M neodos-kernel/src/services/registry.rs
 M neodos-kernel/src/syscall/resched.rs
 M neodos-kernel/src/testing.rs
 M neodos-kernel/src/timers/apic.rs
 M neodos-kernel/src/timers/mod.rs
```

Sin commit ni push. Los logs de evidencia están en `/tmp/final-1cpu.log`,
`/tmp/final-2cpu.log`, `/tmp/log-1cpu-debug.log` (af05613 sin parche) y
`/tmp/neodev-test-final4.log`.
