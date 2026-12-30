# Memory Architecture

## Buddy Allocator

Source: `src/memory/buddy.rs`. Physical page allocator managing system RAM via the
binary buddy algorithm. Supports 11 power-of-2 orders:

| Order | Size    | Pages per block |
|-------|---------|-----------------|
| 0     | 4 KB    | 1               |
| 1     | 8 KB    | 2               |
| 2     | 16 KB   | 4               |
| 3     | 32 KB   | 8               |
| 4     | 64 KB   | 16              |
| 5     | 128 KB  | 32              |
| 6     | 256 KB  | 64              |
| 7     | 512 KB  | 128             |
| 8     | 1 MB    | 256             |
| 9     | 2 MB    | 512             |
| 10    | 4 MB    | 1024            |

Each order maintains a free list stored as `free_lots[[u64; MAX_FREE_SLOTS]; 11]`
with `free_counts[11]` tracking the number of entries. MAX_FREE_SLOTS = 512 per order.

A bitmap tracks the used/free status of every 4 KB frame, providing O(1) buddy
lookup. The legacy fallback uses 16384 u64 words covering 1,048,576 frames (4 GB).
In practice the bitmap is dynamically sized from the highest **usable** address
in the UEFI memory map, never from the raw physical maximum: reserved MMIO such
as the multi-TiB PCIe ECAM window would otherwise inflate the bitmap (a 512 MB
guest used to allocate 32 MB; it now uses ~16 KB). The bitmap is placed in the
highest segment that the active page tables map writable, above the first MiB
and outside the Ring 3 identity-mapped user window.

```rust
// Round a physical address to the containing 2 MB-aligned buddy block
let block_start = addr & !(HUGE_PAGE_SIZE - 1);
let order = 9; // 2 MB
```

API:

- `alloc_frames(order)` -- allocate a block of 2^order pages, returns physical address
- `free_frames(addr, order)` -- return a block to the appropriate free list, coalesce
- `allocate_frame()` / `free_frame()` -- convenience wrappers for order 0

Global instance:

```rust
lazy_static! {
    pub static ref ALLOCATOR: Mutex<BuddyAllocator> = Mutex::new(BuddyAllocator::new());
}
```

## Dynamic Physical Memory

Source: `src/memory/mod.rs`. `PHYS_MEM_END` is determined dynamically from the UEFI
memory map, not hard-coded. Initialization sequence:

1. `init_bitmap(ptr, words)` -- sets all bits to 1 (allocated)
2. `init_from_regions(regions, phys_max)` -- clears bits for usable UEFI regions:
   - Conventional memory (type 7)
   - Boot services code/data (types 3, 4)
3. Reserves low 1 MiB, kernel image, framebuffer, and page table structures
4. Reserves every frame backing the **live firmware page tables** and every RAM
   range mapped **read-only** by firmware W^X. The kernel still runs on the UEFI
   tables until `init_custom_page_tables()`, so reusing those frames would fault
   on write or corrupt paging (#714)
5. Supports physical RAM above 4 GiB natively: `init_custom_page_tables`
   identity-maps firmware RAM up to the 68 GiB `PD_HIGH` window with supervisor
   2 MiB pages, while the buddy bitmap itself is always placed below 4 GiB in
   the base identity map (5 GiB machines allocate from high RAM safely).

Reservations made after `init_from_regions` (firmware page tables, kernel heap,
crash-dump area) flip bitmap bits and then rebuild the order free lists, so the
allocator cannot hand out a frame that was reserved later.

## Memory Layout Manager

Source: `src/memory/layout.rs`. Tracks reservations via `MemoryRegion`:

```rust
pub struct MemoryRegion {
    pub base: u64,
    pub size: u64,
    pub name: [u8; 24],
    pub flags: u32,
}
```

`MemoryLayout` stores up to 32 regions (`MAX_REGIONS`). `reserve_region()` panics
on overlap detection. `init_default()` defines the canonical layout:

| Name         | Base      | Size     | Purpose                         |
|--------------|-----------|----------|---------------------------------|
| kernel_image | 0x4000000 | ~1.2 MB  | Kernel .text/.rodata/.data/.bss |
| user_window  | 0x400000  | 32 MB    | Ring 3 code + stack slots       |
| kernel_heap  | 0x2400000 | 16 MB    | Kernel linked-list heap         |
| crash_dump   | 0xF000000 | 16 MB    | Panic-time crash dump region    |
| user_heap    | 0x10000000| 192 MB   | Per-process heap (12 MB x16)    |
| nxl_region   | 0x1E000000| 2 MB     | NXL user libraries              |
| mmap_region  | 0x20000000| 32 MB    | 16 MB mmap + 16 MB section views |
| driver_iso   | 0x30000000| 16 MB    | Isolated NEM driver slots       |

`validate_layout_consistency()` asserts boot-time invariants: no overlap between
any two reserved regions, all regions fit within detected physical memory, and
critical regions (kernel_image, kernel_heap) are non-overlapping.

The `driver_iso` virtual window (`0x30000000..0x31000000`), fixed alias/heap
windows, and the crash-dump range are subtracted from the clean usable segments
before bitmap placement and are also reserved in the buddy bitmap during
`memory::init()`. Usable firmware descriptors are validated for page alignment
and overflow, sorted/merged, and tracked with enough segment capacity for
fragmented maps; capacity exhaustion or invalid reservation ranges fail closed
with a diagnostic instead of exposing reserved frames. The NEM isolation layer
remaps `0x30000000..0x31000000` to per-driver 4 KB frames in the shared kernel
page tables, so physical frames from that numeric range must never be allocated
as user or page-table memory. Regressions:
`memory_driver_iso_window_reserved`,
`memory_bitmap_clean_segments_split_around_windows`,
`memory_clean_segments_fragmented_and_capacity`.

### Ventana de usuario 4–36 MB (#761) y raíces por proceso

El kernel comparte un mapa de identidad **solo supervisor** en `KERNEL_PML4`
(0..4 GiB con hojas de 2 MiB sin `USER_ACCESSIBLE`). Cada proceso Ring 3 posee
una raíz PML4 privada (`Eprocess.address_space.root`) que clona únicamente los
subárboles supervisor del kernel y crea tablas privadas para TEB, ventana de
usuario, heap, NXL y mmap. El hardware instala esa raíz en cada cambio de
contexto; nunca se ejecuta Ring 3 sobre `KERNEL_PML4`.

La ventana física `USER_BASE..USER_LIMIT` (y los rangos físicos de heap, mmap y
NXL) siguen reservados en el buddy para que ninguna página del kernel pueda
aliasarse en una dirección de usuario. La ventana global accesible desde Ring 3
ya no existe: cada proceso solo traduce su propio slot, su TEB, su heap y sus
regiones mmap/NXL. Un fallo de acceso fuera de su raíz no puede leer, escribir
ni ejecutar memoria de otro proceso. Detalles, fases y reglas en
[process address spaces](process-address-spaces.md).

Las páginas de usuario llevan bits software `PTE_SW_OWNED` / `PTE_SW_SHARED`:
el teardown de la raíz libera ownership y omite las páginas inmutables de NXL
compartidas. El heap y el mmap validan `heap_base..heap_break` / VMA y las
copias de syscalls recorren todos los niveles (`PRESENT` + `USER` + `WRITE` para
escrituras) antes de copiar, incluyendo el último byte del rango para no cruzar
límites de ownership dentro de una misma página. El slot lógico 0
(`0x400000..0x600000`) queda reservado para la página legacy de argumentos
`0x41F000`; los slots 1..24 son asignables. El código NXE usa un rango
dinámico (`0x700000..0x23C0000`) dimensionado por el span ELF y la pila inicial
es fija y separada en `0x23C0000..0x2400000`. Las páginas de pila dejan una
página de guarda no presente en su base.

Las páginas no ejecutables (pila, TEB, heap, mmap y datos) llevan NX. Los
scripts de enlazador alinean los segmentos R/RX/RW a 4 KiB y el loader rechaza
cualquier página `W+X` (`ElfLoadError::WxViolation`), garantizando W^X estricto.

### SMEP/SMAP/NX y auditoría de `USER_ACCESSIBLE` (#639)

- `arch::x64::features` detects SMEP/SMAP/NX with CPUID and enables
  `CR4.SMEP`, `CR4.SMAP` and `EFER.NXE` on the BSP and on every AP, gated by
  support so unsupported hardware still boots.
- The supervisor only touches user pages inside `hal::safe::with_user_access`,
  which sets `RFLAGS.AC` (`stac`/`clac`) and is nesting-safe. It covers the
  syscall copies, user-page zeroing (`brk`, TEB init), NXE/NXL ELF loading,
  relocation patching and the low-memory ACPI scan that can cross the TEB page.
  `stac`/`clac` asm is not `nomem`, so the compiler cannot move a user access
  outside the window.
- Boot tests exercise the hardware: `neodos09_smep_blocks_ring0_execution_of_user_page`
  (instruction fetch from the user window faults with `PROTECTION_VIOLATION|I/D`),
  `neodos09_smap_blocks_ring0_read_of_user_page` (data read faults without
  `I/D`) and `neodos09_no_kernel_mapping_is_user_accessible`, which walks the
  active page tables and rejects any `USER_ACCESSIBLE` leaf outside the ranges
  owned by Ring 3 (user window, TEB, heap, mmap, NXL slots).
- QEMU must expose the features for the tests to run: NeoDev uses `-cpu host`
  with KVM and `-cpu Skylake-Client` with TCG, so the boot log shows
  `SMEP=true/true SMAP=true/true` instead of the old `false/false`.

### Auditoría de ownership del buddy (#666)

`BuddyAllocator::free_frames` valida antes de tocar las listas:

- tamaño/orden: dirección alineada al bloque y dentro de `frame_limit`;
- **doble free**: el bloque que contiene el frame ya está en alguna free list;
- **free inválido**: el frame cae en una región reservada tras
  `init_from_regions` (imagen del kernel, pila de arranque, ventana de usuario,
  heaps de proceso, ventana mmap, tablas de firmware, bitmap).

Las violaciones se registran con `FREE_BAD` (`record_free_bad_at`) y el frame se
**descarta** (nunca se marca libre), igual que hace el slab. Tests:
`buddy_double_free_is_rejected`,
`buddy_invalid_free_reserved_is_rejected` y
`buddy_misaligned_and_out_of_range_frees_are_rejected`.

## Kernel Slab Allocator

Source: `src/memory/slab.rs`. 9 power-of-2 size classes (`CACHE_SIZES = [8, 16, 32, 64, 128, 256, 512, 1024, 2048]`):

| Class | Size   |
|-------|--------|
| 0     | 8 B    |
| 1     | 16 B   |
| 2     | 32 B   |
| 3     | 64 B   |
| 4     | 128 B  |
| 5     | 256 B  |
| 6     | 512 B  |
| 7     | 1024 B |
| 8     | 2048 B |

Each slab page is 4 KB with a 32-byte header at offset 0:

```rust
pub struct SlabPage {
    magic: u32,        // "SLAB" (0x534C_4142)
    slot_size: u16,
    capacity: u16,
    allocated: u16,
    free_head: u16,
    // ... padding to 32 bytes
}
```

Free slots form an intrusive linked list via inline u16 indices. Slots store the
next-free index at offset 0, giving O(1) alloc and free within a slab page.

Per-CPU hot cache (KPRCB, accessed via GS segment): 32-object free list per size
class. Lock-free fast path for alloc and free:

```rust
// Fast path — no locks, no atomics
let obj = this_cpu_slab_cache_alloc(size);
// Slow path — acquire global Mutex, move batch of 32 objects
```

Objects larger than 2048 bytes fall through to `linked_list_allocator::LockedHeap`.

`SlabAllocator` implements `GlobalAlloc` so all `#[global_allocator]` requests
use slabs for small allocations and the linked-list heap for large ones.

Tests: per-size alloc/free, multi-page slab expansion, mixed-size stress,
large-object fallback, and a 100k-iteration stress test (see
`memory/mod.rs` and `testing.rs`).

## Demand Paging

Source: `arch/x64/paging.rs`. The kernel identity-maps the first 4 GiB with 2 MB
huge pages at boot. Regions that need per-page tracking (user heap, mmap) split
huge pages into 4 KB page tables.

### split_2mb_page

Allocates one physical 4 KB frame for a new page table and points the Page
Directory entry at it instead of the huge page.

- Kernel image / MMIO splits (`split_kernel_2mb_page`) keep present identity
  leaves so `protect_kernel_image()` can apply per-page W^X (#650).
- Low 2 MiB (TEB base / low memory) keeps its identity leaves when split.
- Private demand-paging windows (heap, mmap, NXL, user) leave every leaf
  **non-present** when splitting a huge page (#940). The first Ring 3 access
  faults, allocates a private zero-filled frame (`phys != virt`), and maps it
  with `USER|WRITABLE|NX`. `munmap` / `brk` shrink clear the owned leaves and
  free the frames after remote TLB invalidation. This avoids present identity
  mappings that would bypass demand paging, zero-fill, revocation and W^X.

### walk_ptes_4k

Traverses the 4-level page table hierarchy (PML4 -> PDPT -> PD -> PT) and returns
a mutable reference to the final PTE, or None if any intermediate entry is not
present.

### Heap Page Management

Every Ring 3 process gets a 12 MB heap at `PROCESS_HEAP_BASE + slot_idx *
PROCESS_HEAP_SIZE`. The heap region's huge pages are split at process creation.
On first write to any 4 KB-aligned heap address, the page fault handler allocates
a physical frame and maps it as USER_ACCESSIBLE.

```rust
pub fn heap_alloc_page(virt: u64) -> Option<u64>;
pub fn heap_free_page(virt: u64);
pub fn heap_free_range(start: u64, end: u64);
```

### Heap Growth Flow

```text
sys_brk(new_break)
  -> write to pages in [old_break, new_break)
  -> page fault (if page not mapped)
  -> page_fault_handler -> handle_heap_page_fault
  -> heap_alloc_page -> allocate_frame() + map USER_ACCESSIBLE
  -> instruction re-executed (write succeeds)
```

### Heap Destruction Flow

```text
sys_exit -> heap_free_range(heap_base, heap_base + PROCESS_HEAP_SIZE)
  -> for each present PTE with phys != virt:
       free_frame(phys)
       mark PTE not-present
  -> shootdown_range TLB
  -> mmap_free_range for each MmapRegion
```

## mmap (Lazy)

Region: `0x20000000..0x22000000` (32 MB: `0x20000000..0x21000000` para VMAs
normales y `0x21000000..0x22000000` para vistas de sección). At boot
`init_mmap_demand_paging()` splits each 2 MB huge page into an empty 4 KB page
table (PDE present, **all leaves non-present**; #940). A process root starts
with these private entries absent; the first Ring 3 access triggers a #PF,
allocates a zero-filled frame and maps it with `USER|WRITABLE|NX`.

The virtual window shares physical addresses reserved in the buddy bitmap, so
`memory::init()` marks the whole range as used (like the user and process-heap
windows, #939). Kernel page tables, slab objects and stacks therefore never land
on frames that Ring 3 can rewrite. Tests:
`memory_mmap_window_reserved`, `memory_mmap_split_tables_outside_window` and
`mmap_anon_fault_allocates_zeroed_private_frame_and_unmaps`.

```rust
pub struct MmapRegion {
    pub base: u64,
    pub len: u64,
    pub prot: u16,    // 1=R, 2=W
    pub flags: u16,   // bit0=1 anonymous, 0=file-backed
    pub drive: u8,
    pub inode: u32,
    pub file_size: u32,
}
```

- `sys_mmap(RAX=11)` -- registers the VMA in the lower 16 MB and assigns its base; no physical
  pages allocated. The scheduler picks the first free page in the window
  (`Eprocess::mmap_add`), rounds `len` to a page and returns `ENOMEM` when the
  window is exhausted or the range overlaps (#763).
- `sys_munmap(RAX=12)` -- frees pages, removes the VMA and rolls `mmap_next`
  back when the tail is freed. `addr == 0`, unaligned or unknown regions are
  rejected with `EINVAL` (`Eprocess::mmap_remove`).
- Anonymous faults: `allocate_frame()` + zero-fill + map USER_ACCESSIBLE
- File-backed faults: read from VFS (checking PageCache first) into a freshly
  allocated physical frame, then map USER_ACCESSIBLE

`is_user_ptr_valid()` y las copias de syscalls validan la raíz privada activa:
ownership del slot/heap/mmap/TEB/NXL, `PRESENT|USER` en todos los niveles y
`WRITABLE` para escrituras. `mmap` y `brk` operan sobre la raíz del proceso
actual; el heap falla cerrado fuera de `heap_base..heap_break`. El teardown de
la raíz libera todas las páginas propias y tablas privadas del proceso.

Cross-CPU TLB shootdown: `shootdown_single_page()` / `shootdown_range()` builds a
CPU bitmask of **all online CPUs except the caller** and sends IPI vector 0xF1.
The mask builder (`build_tlb_target_mask()`) is deliberately **lock-free**: it
is reached while scheduler locks may be held, so querying the scheduler there
would self-deadlock the CPU (see
`docs/investigation/smp331-exit-tlb-shootdown-self-deadlock.md`). Cada CPU
emisora tiene su propio payload (`TLB_SHOOTDOWN[cpu]`) con `start`, `end`,
`target_mask`, un `seq` seqlock (impar mientras se actualiza el rango, par
cuando está publicado) y `ack_seq` por CPU objetivo; los shootdowns
concurrentes no se pisan y un ACK tardío de una generación anterior no satisface
la nueva. Las páginas se desmapean primero, se espera el ACK de todos los
targets y **solo entonces** se devuelven al buddy; un timeout deja los frames en
una cola `PENDING_FREES` para reintentar la invalidación (el idle del BSP los
reintenta periódicamente). La espera de ACKs rehabilita IF si el llamante lo tenía
desactivado y lo restaura al volver, evitando deadlocks entre shootdowns
concurrentes. Los locks de metadatos VMM son IRQ-safe y nunca se sostienen durante
la espera del shootdown. Un fallo de teardown
de root por raíz aún activa conserva el EPROCESS y reencola el zombie para
reintentar; los roots de proceso no activos se destruyen solo tras comprobar
que ninguna CPU los tiene instalados.

### Framebuffer mapping lifecycle (low + >4 GiB)

Source: `configure_framebuffer` / `fb_mapping_plan` in
`arch/x64/paging.rs`. The bootloader framebuffer is recorded with
`graphics::early_init` under `SplashState::Inactive`; no pixel write or
renderer access is allowed until the paging layer validates the range and
`graphics::commit_mapping()` publishes it.

- **Plan before write**: reject zero/overflowing ranges, ranges overlapping a
  process-private 2 MiB page (low 2 MiB/TEB, user window, heap, NXL, mmap) and
  >4 GiB ranges outside the 4..68 GiB identity window. Existing low PDE/PTE
  mappings must be present identity entries without `USER_ACCESSIBLE`.
- **Low (<4 GiB)**: normalize the covering 2 MiB huge PDE or each 4 KiB leaf of
  an already-split PT to UC- (`PCD=1, PWT=0, PAT=0`, with PAT at bit 12 for huge
  pages and bit 7 for 4 KiB leaves); never change the mapped address. Hardware
  Accessed/Dirty bits are preserved. Verification checks the effective leaf
  (split-leaf PCD is not required on the parent PDE) and rejects conflicting
  aliases.
- **High (>=4 GiB)**: link `PDPT[4..68] = PD_HIGH[..]` and install 2 MiB identity
  leaves with `PRESENT|WRITABLE|HUGE|NO_CACHE` (supervisor-only, no USER).
  Existing identity leaves are accepted after A/D are set; flags are normalized
  without clobbering A/D.
- **Propagation**: low 2 MiB PDE edits in 0..2 GiB are propagated to the private
  PD copy of every registered process root (`propagate_kernel_pde`); high PDPT
  edits are propagated to every registered root (`propagate_kernel_pdpt`). New
  roots clone the updated tables.
- **TLB**: `PAGE_TABLE_LOCK` is dropped before the TLB shootdown. Local+remote
  invalidation covers both the low and high ranges and requires ACKs from all
  online CPUs (IPI 0xF1).
- **Rollback/fallback**: verification failure or shootdown timeout restores the
  old table entries (including process-root propagation), flushes locally,
  re-invalidates remote TLBs and returns `false`; boot then calls
  `graphics::disable()` and continues on serial. If even the restore shootdown
  cannot be confirmed, the range is quarantined permanently for this boot and
  future configure attempts on it fail closed.
- **Panic safety**: `kernel_identity_range_mapped()` walks the active four-level
  page tables and requires a present, supervisor-only, identity leaf for every
  page (plus explicit crash-area readiness before writing RAM dumps), rather
  than trusting a numeric range alone.

## v0.57.0 baseline

- Cada proceso tiene su propio `PML4` privado; `KERNEL_PML4` solo contiene el
  mapa supervisor compartido y nunca ejecuta Ring 3.
- `PAGE_TABLE_LOCK` serializa creación/destrucción de raíces, splits y
  modificación de PTEs; `FAULT_LOCK` serializa population de páginas de demanda
  y la revalidación de VMA/brk evita mapeos huérfanos tras `munmap`/`brk`.
- Los timeouts de shootdown cuarentenan frames en `PENDING_FREES`, reintentados
  desde el idle del BSP; los locks VMM son `IfMutex` y no se sostienen durante
  la espera de ACKs.
- Las secciones comparten backing con `PTE_SW_SHARED` y liberan cada frame una
  sola vez al destruir la sección.
