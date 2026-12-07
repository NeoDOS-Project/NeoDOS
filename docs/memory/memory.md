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
5. Supports physical RAM above 4 GiB natively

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
| user_heap    | 0x10000000| 32 MB    | Per-process heap (2 MB x16)     |
| nxl_region   | 0x1E000000| 2 MB     | NXL user libraries              |
| mmap_region  | 0x20000000| 32 MB    | Anonymous + file-backed mmap    |
| driver_iso   | 0x30000000| 16 MB    | Isolated NEM driver slots       |

`validate_layout_consistency()` asserts boot-time invariants: no overlap between
any two reserved regions, all regions fit within detected physical memory, and
critical regions (kernel_image, kernel_heap) are non-overlapping.

### Ventana de usuario 4–36 MB (#761)

`USER_BASE..USER_LIMIT` (0x0040_0000..0x0240_0000) is identity-mapped with
`USER_ACCESSIBLE`; each process slot (code + stack) lives directly at its
physical address. Because the kernel uses a single CR3, a frame allocated to the
kernel inside that range would be readable and writable from Ring 3 — including
page tables, which would allow arbitrary mappings.

At boot, `memory::init()` marks the whole window as used in the buddy bitmap and
rebuilds the free lists, so `allocate_frame()`/`alloc_frames()` never return a
frame there. The wrappers also keep a diagnostic counter and panic if the
invariant is ever violated. The window remains reserved for user slots; it is
not general-purpose memory.

This closes the physical aliasing bug, but **not** process-to-process isolation:
all slots are still mapped in the same address space and a process can read or
write another process's slot. Per-process page tables remain tracked separately
(the process-isolation work).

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

Allocates one physical 4 KB frame for a new page table, fills 512 PTEs pointing at
consecutive physical pages, and updates the Page Directory entry to point at the new
table instead of a huge page.

### walk_ptes_4k

Traverses the 4-level page table hierarchy (PML4 -> PDPT -> PD -> PT) and returns
a mutable reference to the final PTE, or None if any intermediate entry is not
present.

### Heap Page Management

Every Ring 3 process gets a 2 MB heap at `PROCESS_HEAP_BASE + slot_idx *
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

Region: `0x20000000..0x22000000` (32 MB), initially split into 4 KB page table
entries by `init_mmap_demand_paging()`.

The window is identity-mapped with `USER_ACCESSIBLE|WRITABLE`, so `memory::init()`
marks the whole range as used in the buddy bitmap (like the user and process-heap
windows, #939). Kernel page tables, slab objects and stacks therefore never land
on frames that Ring 3 can rewrite. Tests: `memory_mmap_window_reserved` and
`memory_mmap_split_tables_outside_window`.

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

- `sys_mmap(RAX=11)` -- registers the VMA and assigns its base; no physical
  pages allocated. The scheduler picks the first free page in the window
  (`Eprocess::mmap_add`), rounds `len` to a page and returns `ENOMEM` when the
  window is exhausted or the range overlaps (#763).
- `sys_munmap(RAX=12)` -- frees pages, removes the VMA and rolls `mmap_next`
  back when the tail is freed. `addr == 0`, unaligned or unknown regions are
  rejected with `EINVAL` (`Eprocess::mmap_remove`).
- Anonymous faults: `allocate_frame()` + zero-fill + map USER_ACCESSIBLE
- File-backed faults: read from VFS (checking PageCache first) into a freshly
  allocated physical frame, then map USER_ACCESSIBLE

`is_user_ptr_valid()` extends to cover both the user window (0x400000..0x2400000)
and all registered mmap regions, ignoring base-0 entries. Process exit frees
every mmap region.

Cross-CPU TLB shootdown: `shootdown_single_page()` / `shootdown_range()` builds a
CPU bitmask of **all online CPUs except the caller** and sends IPI vector 0xF1.
The mask builder (`build_tlb_target_mask()`) is deliberately **lock-free**: it
is reached from `terminate_current()` / `recycle_terminated()` with the global
`SCHEDULER` mutex already held, so querying the scheduler there would
self-deadlock the CPU (see
`docs/investigation/smp331-exit-tlb-shootdown-self-deadlock.md`). Because the
kernel uses one shared address space (one CR3), every online CPU can cache a
freed user page; spurious remote invalidations are harmless.
