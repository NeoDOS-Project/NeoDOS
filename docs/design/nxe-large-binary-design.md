# Large NXE Binaries / User Stack — Design Document

> **Version:** v1.0
> **Status:** Implemented
> **Issue:** [#470](https://github.com/NeoDOS-Project/NeoDOS/issues/470)
> **Related:** [#397](https://github.com/NeoDOS-Project/NeoDOS/issues/397),
> [#396](https://github.com/NeoDOS-Project/NeoDOS/issues/396)
> **ABI Impact:** None (address-space policy; see source-of-truth Rule 4.3.1)

---

## 1. Goal

NXE images must not be limited by a fixed per-binary byte cap. The kernel reads
the exact inode, derives the required contiguous span from the ELF `PT_LOAD`
segments (`elf::image_span`) and places the image dynamically inside the user
window. The user stack is decoupled from the code range and keeps a dedicated
guard page.

The only bound is the available user virtual window (`USER_BASE..USER_LIMIT`,
32 MiB) and free physical memory; an image that does not fit fails cleanly with
`NoMemory` before any partial mapping is published.

## 2. Implemented Layout

| Region | Range | Purpose |
| --- | --- | --- |
| Legacy slot 0 | `0x0040_0000..0x0060_0000` | Reserved; `0x41F000` arguments page and user-pointer test page. Never handed to a process. |
| Thread-stack arena | `0x0060_0000..0x0070_0000` | 1 MiB fixed arena for additional thread stacks (64 KiB usable + 4 KiB guard each; 15 regions). |
| Dynamic NXE code/data | `0x0070_0000..0x023C_0000` | Per-process image range sized from `elf::image_span`; randomized page-aligned base (ASLR); max contiguous span **28.75 MiB**. |
| Initial user stack | `0x023C_0000..0x0240_0000` | Fixed 256 KiB stack per process; first 4 KiB page is an unmapped guard, usable stack is 252 KiB. |

- `USER_SLOT_COUNT = 25` is now a logical process-slot table (ids `1..24`);
  each slot records its dynamically assigned `code_base` and `code_size`.
  Because every process has its own PML4 root, code ranges may overlap across
  processes safely; no cross-process address-space fragmentation occurs.
- `USER_STACK_TOP = USER_LIMIT` and `USER_STACK_BASE = USER_STACK_TOP -
  USER_STACK_SIZE` are fixed virtual addresses (process-private roots). Slot 0
  keeps the fixed legacy test geometry (`USER_BASE`, 2 MiB).
- Constants removed: `MAX_BIN_SIZE`, `MAX_PROCESS_BIN`, `USER_SLOT_SIZE`.
  `USER_MAX_IMAGE_SPAN = USER_STACK_BASE - USER_CODE_BASE` is only the window
  boundary, not a per-binary policy cap.

## 3. Loader Changes

### 3.1 Exact-size reads

Both boot (`boot::load_boot_image`) and process creation
(`usermode::create_process_from_ob_path_with_token`) read exactly `node.size`
bytes from VFS (fallible `try_reserve_exact` for `NoMemory`) instead of a fixed
buffer, so no truncation or artificial read limit exists.

### 3.2 Dynamic placement

1. Validate NXE headers/metadata and signature as before.
2. Compute `span = elf::image_span(&bytes)` (max `p_vaddr + p_memsz` across
   `PT_LOAD`; malformed/no segments → `InvalidElf`).
3. `alloc_user_slot_for_span(span)`:
   - aligns span to 4 KiB and rejects only when `span > USER_MAX_IMAGE_SPAN`;
   - claims a free logical slot id;
   - picks a randomized page-aligned base in
     `[USER_CODE_BASE, USER_STACK_BASE - span]` (RDRAND with TSC fallback);
   - stores geometry in per-slot tables and returns
     `UserSlot { code_base, code_size, stack_top, slot_idx }`.
4. Create the private root, map the fixed stack (`map_user_stack_in_root`),
   args page and TEB, then call `load_elf_in_root` with
   `LoadRegion::new(slot.code_base, slot.code_size)` and `load_offset =
   slot.code_base`.
5. Any failure frees the slot and destroys the root; nothing is published.

`UserSlot` carries `code_size` so callers no longer use a global cap. Entry
validation for new threads uses `user_slot_code_size(slot_idx)`, and user
pointer validation (`syscall::util::user_byte_allowed`) checks each process's
dynamic `[code_base, code_base + code_size)` range plus its active stack
regions.

### 3.3 Stack and guard checks

- Initial stack: `USER_STACK_SIZE = 256 KiB`; `map_user_stack_in_root` leaves
  the first page (`USER_STACK_BASE`) unmapped as a guard and maps
  `USER_STACK_BASE + 4 KiB..USER_STACK_TOP` RW+NX.
- `UserStackTable` region 0 uses the fixed stack geometry; additional thread
  stacks live in the separate 1 MiB arena with their own guard pages.
- `syscall::util::user_byte_allowed` accepts stack addresses only while their
  `StackRegion` is `Active` in the current process, so the guard page and
  unowned regions are rejected.

## 4. Tests

- `paging_dynamic_nxe_slots_no_fixed_cap`: layout invariants, multi-megabyte
  allocation, full-window boundary, clean rejection above window, slot reclaim.
- `elf_image_span_large_pie_no_fixed_cap`: 3 MiB bss span reported correctly;
  malformed input rejected.
- `elf_large_pie_loads_dynamically_in_root`: 3 MiB image loads into a private
  root, entry/base and RW+NX bss pages verified, root destruction reclaims.
- `process_create_oversized_image_rejected_no_slot_leak`: image larger than
  the user window fails with `NoMemory` and no slot leak.
- `process_create_malicious_elf_rejects_and_frees_slot` and
  `process_create_loads_real_userbin_image` cover malformed and real NXE loads.
- `address_space_stack_has_guard_and_wx_pages` verifies the guard page and W^X
  stack permissions; `user_stack_regions_are_disjoint_with_guards` verifies
  stack/arena layout disjointness.

## 5. Future Work

- File-backed demand paging for NXE segments (`PT_LOAD` mapped on fault) to
  remove even the user-window bound and reduce resident memory.
- Optional per-binary stack size metadata in the NXE note.
- Variable thread-stack sharing once file-backed VMAs are available.
