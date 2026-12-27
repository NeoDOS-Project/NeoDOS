# Espacios de direcciones por proceso

## Auditoría del modelo anterior

Antes de esta migración el kernel usaba un único espacio de direcciones:

- `KERNEL_PML4` mapeaba 0..4 GiB con hojas de 2 MiB y marcaba
  `USER_BASE..USER_LIMIT`, heap, mmap y NXL como `USER_ACCESSIBLE` en la misma
  raíz.
- `memory::address_space::AddressSpace` solo guardaba los segmentos validados
  del ELF; no poseía tablas ni raíz física.
- La ventana de usuario era un alias directo VA = PA. Aunque el buddy reservaba
  esos frames, todos los procesos compartían las mismas traducciones: un
  proceso podía leer/escribir el código, pila, heap o mmap de otro conociendo la
  dirección virtual.
- `heap_base` era un slot global de 2 MiB por proceso, `mmap` comenzaba en la
  misma VA para todos, y el TEB global vivía en `0x7000` para todos.
- `split_2mb_page`, `map_page` y `unmap_page` operaban solo sobre `CR3`, el
  scheduler no cambiaba de raíz y el cargador NXE/NXL escribía directamente en
  las tablas activas.
- El shootdown TLB usaba un payload global sin generación ni ACK por CPU; las
  rutas de rango liberaban frames antes de invalidar y descartaban timeouts.
- `kill_pid` liberaba slot/heap/mmap/handles aunque la víctima siguiera
  ejecutando en otra CPU.

## Diseño

### HAL y Memory Manager

- `arch::x64::vmm` concentra las operaciones de tablas sobre una raíz física
  explícita (`create_address_space`, `map_user_leaf_in_root`,
  `walk_pte_in_root`, `effective_user_access`, `propagate_kernel_pde`).
- Cada proceso posee un PML4 privado con PDPT y PD0/PD1 privados. Las entradas
  kernel (imagen, heap del kernel, identidad 2..4 GiB, driver isolation) se
  clonan como referencias supervisoras; los rangos de usuario se crean como PT
  privados bajo demanda.
- La página baja de 2 MiB se clona con sus entradas de identidad supervisoras y
  una hoja TEB privada por proceso en `0x7000`.
- Las páginas de usuario llevan bits software:
  - `PTE_SW_OWNED`: el frame pertenece al espacio y se libera al destruirlo.
  - `PTE_SW_SHARED`: página inmutable de NXL compartida; no se libera.
- `destroy_address_space` camina las tablas privadas, libera frames propios y
  tablas privadas, y rechaza destruir una raíz todavía instalada en alguna CPU.
- Los frames de tablas y datos de usuario se manipulan mediante el alias físico
  supervisor del kernel; no hace falta activar la raíz destino durante la carga.
- El rango físico de la ventana NXL se reserva también en el buddy para evitar
  alias con frames del kernel.

### Creación, NXE, pila y TEB

- `create_process_from_ob_path` y el arranque de NeoInit crean una raíz nueva,
  mapean la pila `USER_STACK_SIZE` con página de guarda inferior, la página
  heredada de argumentos `0x41F000` y el TEB privado, y cargan el ELF con
  `elf::load_elf_in_root`.
- `load_elf_in_root` valida todos los `PT_LOAD` y el `LoadRegion` antes de
  mapear/copiar, traduce cada VA al frame físico destino, aplica relocaciones
  dentro de segmentos validados y fija permisos finales por página (union de
  `PF_W`/`PF_X` con NX cuando corresponde).
- Un fallo de carga destruye la raíz completa y devuelve todos los frames; el
  fallback de arranque NeoInit -> NeoShell usa una raíz nueva y un buffer
  dimensionado por el tamaño real del inodo (#977).
- El hilo inicial se crea suspendido; la raíz y el TEB se publican antes de
  activarlo.

### NXL

- El catálogo global conserva la plantilla cargada una vez en la raíz maestra
  (kernel) y sus símbolos/segmentos.
- Al cargar una librería en un proceso se instancia en su raíz:
  - segmentos inmutables: se comparten los frames de la plantilla como solo
    lectura, con `PTE_SW_SHARED`;
  - segmentos mutables (datos, BSS, GOT): copia privada inicializada por
    proceso, con `PTE_SW_OWNED`;
  - se mapea la clausura de dependencias antes de resolver imports y se
    parchean las relocaciones en las páginas privadas del proceso.
- `fs.nxl` se mapea en cada proceso nuevo; `sys_loadlib` resuelve y mapea la
  librería en la raíz activa. El estado mutable (por ejemplo el estado de
  consola) ya no se comparte entre procesos.

### Scheduler, Dispatch y Object Manager

- `Eprocess.address_space.root` es la raíz propiedad del proceso; los hilos
  kernel/idle usan `KERNEL_PML4`.
- `schedule()` instala la raíz del siguiente hilo en todos los caminos de
  despacho (run queue, work stealing, scan global, idle). `syscall_try_resched`
  reinstala la raíz correcta al revertir un dispatch rechazado y en los
  fallbacks bloqueado/terminado/idle; timer, excepción, handoff inicial y vuelta
  al arranque también cambian CR3 antes de `iretq` o de APCs.
- `hal::write_cr3` registra la raíz realmente instalada por CPU
  (`vmm::ACTIVE_ROOT`), separada de la publicación lógica del scheduler.
- El cambio de raíz ocurre antes de despachar APCs de syscall.
- `free_eprocess_resources` destruye la raíz de forma idempotente; `kill_pid`
  no libera recursos mientras la víctima ejecuta en otra CPU, y el tick puede
  desalojar hilos `Terminated`, dejando el reciclado al reaper zombi cuando
  ninguna CPU usa la raíz.

### Heap, mmap, syscalls e invalidación TLB

- `handle_heap_page_fault` exige que la dirección esté en
  `heap_base..heap_break` del proceso actual y en su raíz (corrige #949).
- `sys_brk`, `mmap`, `munmap`, secciones y fallos de página operan sobre la
  raíz activa; `mmap_free_range` / `heap_free_range` desmapean primero, hacen
  shootdown y después liberan.
- Las copias de syscalls validan, por página y por byte, ownership y permisos
  efectivos de todos los niveles (`PRESENT|USER`, `WRITABLE` para escritura)
  antes de copiar; un fallo no deja escritura parcial.
- TLB shootdown rediseñado por CPU emisora: cada slot tiene `start`, `end`,
  `target_mask`, `ack_mask`; el receptor ACKea por bit de CPU. Un timeout no se
  ignora: el frame se encola en `PENDING_FREES` y no vuelve al buddy hasta que
  un shootdown posterior confirme la invalidación. Durante la validación SMP se
  corrigieron dos bloqueos previos del camino de IPI: el campo destino del ICR
  usaba el desplazamiento incorrecto (los IPIs dirigidos llegaban al APIC 0) y
  `raw_gs_write_u8`/`u16` escribían 32 bits, pisando `run_queue.active_bitmap`
  al fijar `need_resched` en un AP.
- La destrucción de una raíz comprueba que ninguna CPU la tenga activa; además
  el cambio a `KERNEL_PML4` invalida la TLB local antes de liberar tablas.

## Fases de migración

1. **Base VMM + HAL.** `vmm.rs`, raíces con ownership, clonado selectivo,
   `write_cr3` instrumentado, `walk_ptes_4k` sobre raíz activa y mapa kernel
   supervisor-only.
2. **Loader y proceso.** `load_elf_in_root`, mapeo de pila/TEB/args, creación
   transaccional de la raíz en `spawn_usermode`, rollback y fallback de boot.
3. **NXL y memoria dinámica.** Plantilla global + instanciación por proceso,
   copias mutables, dependencias, heap/mmap/TEB sobre raíz activa y validación
   de `heap_break`.
4. **Dispatch y ciclo de vida.** Instalación de CR3 en timer/syscall/excepción/
   handoff/exit, teardown diferido, kill remoto seguro y liberación de raíces.
5. **Invalidación y syscalls.** Shootdown por emisor con ACK por CPU, orden
   unmap -> shootdown -> free, cola de frames pendientes y copias con permisos
   efectivos de todos los niveles.
6. **Validación.** Tests de backing privado, permisos, reutilización de frames,
   fallo de ELF, heap fuera de rango, y suites SMP1/SMP2/SMP4.

## Validación

Tests añadidos en el kernel (todos en `neodev test`):

- `address_space_private_backing_same_va`: dos raíces con la misma VA y frames
  distintos; backing y permisos independientes.
- `address_space_kernel_mappings_supervisor_only`: kernel y memoria baja sin
  acceso usuario; slots ajenos sin mapear en una raíz nueva.
- `address_space_destroy_reclaims_all_frames`: crear pila/TEB y destruir
  devuelve exactamente los frames al buddy.
- `address_space_destroy_refuses_active_root`: no se liberan tablas de una raíz
  activa.
- `heap_fault_rejects_foreign_slot_and_past_brk`: #949, rechazo fuera del break
  y de otro slot.
- `neodos04_copy_checks_every_page_and_write_permission`: copia entre páginas
  RW/RO, permisos efectivos y ausencia de escritura parcial.
- `stress_syscall_ptr_validation` y copias `neodos04_*` sobre raíz privada real.

Resultados ejecutados con VirtualBox y la suite completa del repositorio:

| Configuración | Kernel tests | Command tests | Shell tests |
| --------------- | ------------ | ------------- | ----------- |
| SMP1 (`cpus=1`) | 1377 passed | passed | passed |
| SMP2 (`cpus=2`) | 1377 passed | passed | passed |
| SMP4 (`cpus=4`) | 1377 passed | passed | passed |

El arranque con 1/2/4 CPUs también valida la instalación de raíces en los APs y
el cambio de contexto a procesos Ring 3 bajo carga concurrente.

Seguimiento en [#954](https://github.com/NeoDOS-Project/NeoDOS/issues/954),
[#943](https://github.com/NeoDOS-Project/NeoDOS/issues/943),
[#945](https://github.com/NeoDOS-Project/NeoDOS/issues/945),
[#949](https://github.com/NeoDOS-Project/NeoDOS/issues/949) y
[#977](https://github.com/NeoDOS-Project/NeoDOS/issues/977).
