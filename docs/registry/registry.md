# Registry Subsystem

## Cm Syscalls (RAX 50-59)

All implemented as `handler_cm_*` in `src/syscall/cm.rs`. Operate on Ob objects of type `ObType::Key` (12). Argument registers follow the standard calling convention (`RBX`=arg0, `RCX`=arg1, `RDX`=arg2, `R8`=arg3, `R9`=arg4).

| RAX | Name | Description | Parameters |
| ----- | ------ | ------------- | ------------ |
| 50 | `cm_open_key` | Open registry key by path | rbx = path_ptr (null-terminated) -> returns fd in rax |
| 51 | `cm_create_key` | Create subkey under key handle | rbx = parent_fd, rcx = name_ptr -> returns new fd |
| 52 | `cm_query_value` | Read value by name | rbx = key_fd, rcx = name_ptr, rdx = buf_ptr, r8 = buf_len -> returns written size |
| 53 | `cm_set_value` | Set value (type + data) | rbx = key_fd, rcx = name_ptr, rdx = value_type, r8 = data_ptr, r9 = data_len |
| 54 | `cm_enum_key` | Enumerate subkeys by index | rbx = key_fd, rcx = index (u32), rdx = buf_ptr, r8 = buf_len -> returns name length incl. NUL (0 at end, EINVAL if short) |
| 55 | `cm_enum_value` | Enumerate values by index | rbx = key_fd, rcx = index (u32), rdx = buf_ptr, r8 = buf_len -> returns name length incl. NUL (0 at end, EINVAL if short) |
| 56 | `cm_delete_key` | Delete key and all subkeys | rbx = key_fd (u64) |
| 57 | `cm_flush_key` | Flush hive to disk | rbx = key_fd (u64) |
| 58 | `cm_load_hive` | Load hive from file (admin) | rbx = name_ptr, rcx = mount_ptr |
| 59 | `cm_unload_hive` | Unload hive (admin) | rbx = mount_ptr |

Path format: `\Registry\Machine\System\CurrentControlSet\Services\...`

## Cell-Based Hive Format

File: `src/cm/hive/`. Each hive is a contiguous buffer (`HiveBuffer`) of cells indexed by u16 offset. Maximum 2048 cells per hive.

### CellType

| Value | Variant | Description |
| ------- | --------- | ------------- |
| 0 | `Free` | Unallocated cell, part of free list |
| 1 | `Key` | Registry key with subkey/value links |
| 2 | `Value` | Named value with typed data |
| 3 | `Security` | Security descriptor (planned) |

### KeyCell

```text
KeyCell {
    name: [u8; 255],       // null-terminated UTF-8, max 254 chars
    name_len: u16,          // actual name length in bytes
    parent_cell: u16,       // offset of parent KeyCell
    subkeys_head: u16,      // offset of first child key sibling
    subkeys_sibling: u16,   // offset of next sibling key
    values_head: u16,       // offset of first ValueCell
    sec_desc_cell: u16,     // offset of security descriptor cell
    last_write_time: u64,   // timestamp (ticks since boot)
}
```

### ValueCell

```text
ValueCell {
    name: [u8; 255],        // null-terminated UTF-8
    name_len: u16,
    value_type: u32,        // REG_NONE(0), REG_SZ(1), REG_DWORD(2), REG_BINARY(3)
    data: [u8; 4096],       // inline value data
    data_len: u32,          // actual data size in bytes
    next: u16,              // offset of next ValueCell in chain
}
```

Cell addressing uses `u16` offsets relative to the start of the hive buffer. Cell 0 is reserved as the root cell. Free cells form a singly-linked list for allocation.

## Namespace

Root path: `\Registry\Machine` maps to an `ObType::Key` object in the Ob namespace. All registry operations go through the standard Ob handle/namespace layer.

```text
\Registry
  \Machine              -> hive storage root
    \System
      \CurrentControlSet
        \Services
          \NeoInit
            \DefaultShell
          \FontManager
            DefaultFont           (REG_SZ, "Vga8x16")
            FontPath              (REG_SZ, "C:\\NeoDOS\\System\\Fonts")
          \Ntpd
            \Parameters
              Enabled
              Servers
              Interval
              Timeout
            \Status
              State
              Server
              OffsetMs
              LastError
    \Network
      \Interfaces
        \0
          DHCPEnabled
    \Software
      \NeoDOS
        \Boot
          BootloaderVersion      (REG_SZ, written at boot from BootInfo)
          BootloaderReleaseCode  (REG_DWORD, 0x00MMmmPP)
          BootAbiVersion         (REG_DWORD)
          BootInfoStructSize     (REG_DWORD)
    \Control
      \ComputerName
        \ComputerName
      \WaitForNetwork
      \Locale
        \Language
      \TimeZoneInformation
        UtcOffsetMinutes
        DaylightOffsetMinutes
        DaylightEnabled
        DaylightStartMonth
        DaylightStartDay
        DaylightStartHour
        DaylightEndMonth
        DaylightEndDay
        DaylightEndHour
        TimeZoneKeyName
      \Library
        math      C:\System\Libraries\math.nxl
        net       C:\System\Libraries\net.nxl
        console   C:\System\Libraries\console.nxl
```

The `\Control\Library` key is the `KnownDlls`-style source of userland NXL
paths (see [libneodos](../userland/libneodos.md#nxl-path-resolution)). Clients
resolve it with `libneodos::nxl::library_path`.

### CmManager

File: `src/cm/manager.rs`. `CmManager` maintains mounted hives (`Vec<HiveMount>`); each hive is backed by a `HiveBuffer` and registered as an ObObject.
Each mount carries a stable hive id used in `encode_cell(id, cell)`; the id is
reserved atomically at mount time and never changes when another hive is
unmounted. The core SYSTEM and SOFTWARE hives cannot be unloaded. Dirty hives
carry a mutation generation so a flush only marks the hive clean when no write
raced it (#982, #983).

```rust
pub struct CmManager {
    hives: Vec<HiveMount>,
}
```

Default keys created at boot (Phase 3.881):

- `\Registry\Machine\System\CurrentControlSet\Services\NeoInit\DefaultShell` = `"shell.nxe"`
- `\Registry\Machine\System\CurrentControlSet\Services\FontManager\DefaultFont` = `"Vga8x16"` (REG_SZ) and `FontManager\FontPath` = `"C:\NeoDOS\System\Fonts"` (REG_SZ). The kernel Font Manager enumerates every `.psf` under `FontPath`, registers `\Font\<file-stem>`, and activates `DefaultFont`; `ui-kit` reads `DefaultFont` for GUI text.
- `\Registry\Machine\Network\Interfaces\0\DHCPEnabled` = `1` (REG_DWORD)
- `\Registry\Machine\Control\WaitForNetwork` = `0` (REG_DWORD)
- `\Registry\Machine\System\CurrentControlSet\Control\ComputerName\ComputerName` = `"NeoDOS-PC"` (REG_SZ)
- `\Registry\Machine\System\CurrentControlSet\Control\TimeZoneInformation\UtcOffsetMinutes` = `0` (REG_DWORD, signed minutes; `local = UTC + offset`). DST fields (`DaylightOffsetMinutes`, `DaylightEnabled`, `DaylightStartMonth/Day/Hour`, `DaylightEndMonth/Day/Hour`) default to disabled (#357). `TimeZoneKeyName` (REG_SZ) holds the selected IANA id (e.g. `Europe/Madrid`), empty = UTC/no zone; `Libtimezone` uses it with TZif files under `C:\NeoDOS\System\Zoneinfo` for precise conversion. Writes go through `ObSetInfoClass::TimeZone = 73` (admin-only, validated and flushed).

### Power Plan Registry Structure (Phase 3.883, PM-PHASE2)

Default power plan keys generated by `tools/gen-hiv`:

```text
\Registry\Machine\System\Power
  \ActivePlan = 0 (REG_DWORD)  — 0=Balanced, 1=Performance, 2=PowerSaver
  \Plans
    \Balanced
      \DisplayTimeout = 10 (REG_DWORD, minutes)
      \SleepTimeout = 30 (REG_DWORD, minutes)
      \HibernateEnabled = 1 (REG_DWORD, bool)
      \CpuPolicy = "Balanced" (REG_SZ)
      \LidAction = 1 (REG_DWORD: 0=Nothing, 1=Sleep, 2=Hibernate, 3=Shutdown)
      \PowerButtonAction = 3 (REG_DWORD)
    \Performance
      \DisplayTimeout = 30
      \SleepTimeout = 60
      \HibernateEnabled = 0
      \CpuPolicy = "Performance"
      \LidAction = 0
      \PowerButtonAction = 3
    \PowerSaver
      \DisplayTimeout = 3
      \SleepTimeout = 10
      \HibernateEnabled = 1
      \CpuPolicy = "PowerSave"
      \LidAction = 1
      \PowerButtonAction = 2 (Hibernate)
```

## Persistence

`cm_flush_key` serializes the entire hive to `C:\System\Registry\<name>.hiv`. On boot, the hive is loaded from disk if the file exists; otherwise, default keys are created.

Dirty tracking: `cm_set_value` marks the containing cell as dirty via `Cell::set_dirty()`. A future `cm_flush` pass will write only dirty cells.

### Hive File Format (planned for multi-hive architecture)

| Component | File |
| ----------- | ------ |
| SYSTEM hive | `C:\System\Registry\SYSTEM.hiv` |
| SOFTWARE hive | `C:\System\Registry\SOFTWARE.hiv` |
| SECURITY hive | `C:\System\Registry\SECURITY.hiv` |
| DEFAULT hive | `C:\System\Registry\DEFAULT.hiv` |

### Future Enhancements

- Write-ahead logging (WAL) for crash-safe transactions
- Multi-hive architecture splitting SYSTEM/SOFTWARE/SECURITY/DEFAULT
- Key ACL enforcement via `sec_desc_cell` (currently planned in `src/cm/security.rs`)

## Source Files

| File | Responsibility |
| ------ | --------------- |
| `src/cm/manager.rs` | `CmManager` + syscall dispatch |
| `src/cm/hive/` | Cell-based hive buffer, key/value CRUD |
| `src/cm/security.rs` | Key ACLs (planned) |
| `src/syscall/cm.rs` | Syscall handlers for RAX 50-59 |
