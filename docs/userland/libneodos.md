# libneodos — User-Mode Library

## Overview

`no_std` library for Ring 3 user-mode binaries. Target: `x86_64-unknown-none`. Located in `libneodos/`. Provides syscall wrappers, I/O primitives, filesystem access, memory management, and console features for `.NXE` binaries.

## Three Packages (No Workspace)

The project uses three independent Cargo packages with separate `Cargo.toml` files, not a Cargo workspace:

| Package | Location | Target | Description |
| --------- | ---------- | -------- | ------------- |
| neodos-bootloader | `neodos-bootloader/` | UEFI | UEFI bootloader |
| neodos-kernel | `neodos-kernel/` | freestanding | Kernel binary |
| libneodos | `libneodos/` | `x86_64-unknown-none` | User-mode library |

Each has independent dependencies and build configuration.

## Full Module Table

### Syscall (`src/syscall.rs`)

SSDT (System Service Dispatch Table): a 256-slot array mapping the RAX number to a handler function pointer. A permission table maps each syscall number to its required privilege level. There are **37 assigned syscalls** (RAX 0-99); the authoritative table is [`docs/kernel/syscalls.md`](../kernel/syscalls.md).

All wrappers return `Result<T, i64>` where `T` is the return type and `i64` is the negative errno on failure.

**Assigned syscalls** (libneodos wrappers map 1:1):

| RAX | Name | Description |
| ----- | ------ | ------------- |
| 0 | `exit` | Terminate process |
| 1 | `yield` | Yield CPU |
| 2 | `wait_alertable` | Alertable wait (dispatch pending APC) |
| 3 | `sleep_ex` / `sleep_ms` | Alertable yield (`sys_sleep_ex`) or bounded sleep (`sys_sleep_ms`) |
| 4 | `set_exception_handler` | Clear SEH chain; non-zero registration rejected until CPL3 delivery (#984) |
| 10 | `brk` | Set program break |
| 11 | `mmap` | Map memory (lazy) |
| 12 | `munmap` | Unmap memory |
| 20 | `write` | Write to file/pipe |
| 21 | `read` | Read from file/pipe |
| 22 | `dup2` | Duplicate file descriptor |
| 23 | `close` | Close file descriptor |
| 24 | `poll` | Poll multiple fds (blocking up to the timeout) |
| 25 | `loadlib` | Load NXL library |
| 30 | `cursor_blink` | Toggle cursor blink |
| 35 | `driver_unload` (admin) | Unload a NEM driver |
| 36 | `icmp_ping` | ICMP echo request → RTT (µs) |
| 40-48 | `ob_*` | Object Manager (see below) |
| 50-59 | `cm_*` | Registry (Cm) (see below) |
| 99 | `debug_dump` | Diagnostic dump |

Legacy wrappers `getpid`, `pipe`, `spawn`, `readdir`, `waitpid`, `open`, `chdir`,
`thread_create` and `thread_join` were removed and migrated to the Ob API
(e.g. `getpid` → `ob_query_info(ProcessId = 34)`; file/dir operations →
`ob_open`/`ob_create`/`ob_query_info`/`ob_set_info`). Power control is exposed as
`ob_power_shutdown()` / `ob_power_reboot()`:

| Name | Mechanism | Description |
| ------ | ----------- | ------------- |
| `ob_power_shutdown` | Ob API | Open `\System\PowerManager` + `ob_set_info(PowerShutdown=37)` |
| `ob_power_reboot` | Ob API | Open `\System\PowerManager` + `ob_set_info(PowerReboot=38)` |
| `ob_power_plan_info` | Ob API | Open `\System\PowerManager` + `ob_query_info(PowerPlanInfo=54)` → `PowerPlanInfo` |
| `ob_power_set_plan` | Ob API | `ob_set_info(PowerSetPlan=41)` with a `u32` LE index; persisted in the Registry |
| `ob_power_set_policy` | Ob API | `ob_set_info(PowerSetPolicy=42)` with `PowerPolicyUpdate { policy_id, value }`; persisted |

**Object Manager syscalls** (RAX 40-48, the Ob API):

| Name | RAX | Description |
| ------ | ----- | ------------- |
| `ob_open` | 40 | Open Ob object by path → handle |
| `ob_create` | 41 | Create Ob object (File, Directory, Pipe, etc.) |
| `ob_query_info` | 42 | Query object info (ReadContent, FsckStatus, etc.) |
| `ob_set_info` | 43 | Set object info (WriteContent, VfsRename, etc.) |
| `ob_enum` | 44 | Enumerate objects (directory listing) |
| `ob_wait` | 45 | Wait on object for signal/event |
| `ob_destroy` | 46 | Destroy Ob object |
| `ob_service` | 47 | Service control (admin) |
| `ob_snapshot` | 48 | Filesystem snapshot operations (admin) |

**Registry syscalls** (RAX 50-59, the Cm API):

| Name | RAX | Description |
| ------ | ----- | ------------- |
| `cm_open_key` | 50 | Open registry key |
| `cm_create_key` | 51 | Create registry key |
| `cm_query_value` | 52 | Read registry value |
| `cm_set_value` | 53 | Write registry value |
| `cm_enum_key` | 54 | Enumerate subkeys |
| `cm_enum_value` | 55 | Enumerate values |
| `cm_delete_key` | 56 | Delete registry key |
| `cm_flush_key` | 57 | Flush key to disk |
| `cm_load_hive` | 58 | Load registry hive (admin) |
| `cm_unload_hive` | 59 | Unload registry hive (admin) |

All use `int 0x80` via inline assembly.

`sys_write(fd, buf)` loops the kernel's 4 KiB chunks, short/partial writes and
`EAGAIN` backpressure retries until the whole buffer is accepted (or an error
such as `EPIPE` on a closed pipe reader); it returns the partial count if an
error happens after progress. `sys_read(fd, buf)` retries `EAGAIN` from parked
stdin/pipe reads until data or EOF (`Ok(0)`, only after the last pipe writer
closes). `sys_ob_create(PROCESS)` leaves the child suspended; use
`ob_activate_process(fd)` (`ObSetInfoClass::ProcessActivate = 72`) to publish
all pipeline stages Ready after setup, or let `sys_ob_wait` activate it.

### IO (`src/io.rs`)

`Stdout`, `Stdin`, `Stderr` structs wrapping FDs 1, 0, 2 respectively. Each provides:

```rust
impl Stdout {
    pub fn write(&self, buf: &[u8]) -> usize;
}
impl Stdin {
    pub fn read(&self, buf: &mut [u8]) -> usize;
}
impl Stderr {
    pub fn write(&self, buf: &[u8]) -> usize;
}
```

All three implement `core::fmt::Write` for use with `write!`/`writeln!`. Stack-buffered `_print()` and `_eprint()` functions use a 1024-byte stack buffer before calling `sys_write`.

### FS (`src/fs.rs`)

```rust
pub struct File { /* fd: u8, closed: bool */ }

impl File {
    pub fn open(path: &str) -> Result<File, i64>;   // ob_open RW, read-only fallback
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, i64>;  // ob_query_info ReadContent
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, i64>;     // ob_set_info WriteContent
    pub fn seek(&mut self, offset: i64, whence: u8) -> Result<u64, i64>;
    pub fn close(self);                                          // explicit close
}
impl Drop for File { /* closes the fd */ }
```

Wraps the Ob API for file access. `File::open` requests read-write and falls
back to read-only when the file/token has no write access (#1017); a `write`
on the read-only fallback returns `EPERM`. `File` closes its handle on `close()`
or when dropped (#1036), so a loop of opens does not exhaust the handle table.

### Mem (`src/mem.rs`)

```rust
pub fn brk(addr: u64) -> u64;          // sys_brk RAX 18
pub fn sbrk(increment: i64) -> u64;    // brk(current + increment)
pub fn mmap(addr: u64, size: u64, prot: i32, flags: i32) -> u64;  // sys_mmap RAX 19
pub fn munmap(addr: u64, size: u64);                                // sys_munmap RAX 20
```

Constants:

- `PROT_READ: i32` = 1
- `PROT_WRITE: i32` = 2
- `MAP_ANONYMOUS: i32` = 0x20

`sbrk` is implemented as `brk(current_break + increment)` with the current break tracked via static variable.

### Args (`src/args.rs`)

```rust
pub fn read_args() -> [u8; 256];
pub fn is_help_flag(args: &[u8]) -> bool;
pub fn trim_ascii(s: &[u8]) -> &[u8];
```

`read_args()` returns the current process command-line args. Since v0.50.3 it first tries the kernel per-process store via `sys_ob_open("\\Global\\Info\\Process")` + `sys_ob_query_info(ProcessArgs=39)` (populated atomically by `sys_ob_create(PROCESS)` from the legacy `0x41F000` buffer, fixing the pipeline data race). If that query fails (old kernel) it falls back to the legacy shared buffer at `0x41F000`.

### Console (`src/console.rs`)

```rust
pub fn read_byte() -> u8;             // blocking read from stdin
pub fn history_add_raw(line: &str);
pub fn history_prev() -> Option<&str>;
pub fn history_next() -> Option<&str>;
pub fn history_reset();
pub fn history_get_count() -> u32;
pub fn history_get_entry(index: u32) -> Option<&str>;
pub fn register_completion(callback: CompletionFn);
pub fn progress_begin(title: &str, total: u64) -> i32;
pub fn progress_update(id: i32, current: u64);
pub fn progress_set_message(id: i32, text: &str);
pub fn progress_finish(id: i32);
pub fn spinner_begin(title: &str);
pub fn spinner_update();
pub fn spinner_finish();
pub fn dismiss_boot_splash();
pub fn try_dismiss_boot_splash() -> Result<(), i64>;
pub fn boot_splash_active() -> Option<bool>;
pub fn boot_splash_active_checked() -> Result<bool, i64>;
```

`dismiss_boot_splash()` is the compatibility wrapper; `try_dismiss_boot_splash()`
returns the real `ObOpen`/`DismissBootSplash`/close error. It targets
`\Global\Info\VtInfo`, clears the graphical boot splash and reveals the
interactive console. Interactive UIs (NeoShell, NeoLogon, future NeoUI) call it
before their first prompt; repeated calls are no-ops. `boot_splash_active()`
wraps `boot_splash_active_checked()`, which preserves `Err(EACCES/EPERM/ENOSYS/
EINVAL/...)` so callers can distinguish access denied, unsupported kernels and
generic query failure from a normal inactive splash. The kernel query
revalidates the handle READ access, object type (`VtInfo`, `native_id=11`) and
the object's current DACL against the caller token. NeoInit uses the checked
variants for bounded readiness supervision, fallback dismissal retries and
accurate failure reporting (#1146).

`sys_ob_wait(fd)` passes `timeout_ms = 0` explicitly and blocks indefinitely
until the object is signaled; `sys_ob_wait_timeout(fd, ms)` uses a finite
deadline and returns `Err(ETIMEDOUT)` on expiry. All syscall asm wrappers write
every argument register (including unused `R8`/`R9`/staging registers) before
`int 0x80` so no stale value can become an unintended timeout (#1138).

The console module is lazy-loaded via `sys_loadlib` on first use from `console.nxl` (NXL slot 2). All history and completion callbacks are provided by the NXL.

Progress bars render with Unicode block characters (`▓` filled, `░` empty), adapt to terminal width, show percentage and `(current/total)` ratio, and only redraw when the percentage changes. The spinner cycles through `| / - \` for tasks with unknown duration.

### Keyboard (`src/keyboard.rs`)

User-mode keyboard management API wrapping `\Device\Keyboard` Ob object:

```rust
pub struct KbdState {
    pub modifiers: u8,
    pub leds: u8,
    pub active_layout_index: u32,
}
pub struct KbdLayoutInfo {
    pub index: u32,
    pub name: [u8; 32],
    pub lang_tag: [u8; 16],
    pub scancode_count: u16,
    pub compose_count: u16,
}
pub fn kbd_get_layout() -> Result<[u8; 32], i64>;       // active layout name
pub fn kbd_set_layout(name: &str) -> Result<(), i64>;    // switch by name
pub fn kbd_list_layouts() -> Result<LayoutList, i64>;    // all loaded layouts
pub fn kbd_get_state() -> Result<KbdState, i64>;         // modifiers, leds, layout
pub fn kbd_set_leds(leds: u8) -> Result<(), i64>;
pub fn kbd_get_repeat() -> Result<(u32, u32), i64>;      // (delay_ms, rate_cps)
pub fn kbd_set_repeat(delay: u32, rate: u32) -> Result<(), i64>;
```

Modifier constants: `KBD_SHIFT`, `KBD_CTRL`, `KBD_ALT`, `KBD_ALTGR`,
`KBD_CAPS`, `KBD_NUMLOCK`, `KBD_SCROLLLOCK`.

### Display (`src/display.rs`, #465)

User-mode framebuffer API over `\Device\Display`:

```rust
let display = libneodos::display::Display::open()?;
let info = display.info()?;          // DisplayInfo: fb/surface geometry + format
let surface = display.map(320, 200)?; // XRGB8888 0x00RRGGBB surface in mmap window
// write surface.base[row * surface.stride + col]
display.present(None)?;              // full-frame nearest-neighbour scale + format convert
display.present(Some((x, y, w, h)))?; // optional destination damage rect
display.free_buffer()?;              // unmap and return the VT to text mode
```

`Surface` exposes `base: *mut u32`, `width`, `height`, `stride` and `format`.
`libneodos::display::blit_indexed8(&palette, &src, &mut dst, count)` expands an
8-bit indexed software framebuffer (e.g. Doom) to XRGB8888. `Display::map(0, 0)`
maps a surface matching the native GOP mode; unsupported formats or oversized
surfaces fail closed. While a surface is mapped the caller's VT enters graphics
mode: text output updates the VT shadow buffer but does not overwrite the
framebuffer, and `present` is a no-op while that VT is inactive.

### Mouse (`src/mouse.rs`)

Relative mouse input over `\Device\Mouse`:

```rust
let mouse = libneodos::mouse::Mouse::open()?;
let mut events = [libneodos::mouse::MouseEvent::NONE; 16];
let n = mouse.poll(&mut events)?;
for ev in &events[..n] {
    // ev.dx / ev.dy are relative screen deltas (+right, +down)
    // ev.left(), ev.right(), ev.middle() expose button state
}
```

`MousePoll` (class 66) is non-blocking and per-VT; when the ring is empty
`poll` returns 0. Button bits are `MOUSE_BUTTON_LEFT` (1), `RIGHT` (2) and
`MIDDLE` (4).

### Font (`src/font.rs`)

User-mode API over `\Font\<name>` objects (PSF1/PSF2 bitmap fonts):

```rust
let font = libneodos::font::Font::open("Vga8x16")?;
let metrics = font.metrics()?;           // width, height, ascent, descent, num_glyphs
let mut buf = [0u8; 16 + 16 * 64];       // FontGlyphResult + bitmap
let glyph = font.glyph(b'A' as u32, &mut buf)?;
// buf[16..16 + glyph.data_size] is the bitmap, row_stride bytes per row

libneodos::font::load_font(r"C:\NeoDOS\System\Fonts\vga8x8.psf", "Vga8x8", false)?;
libneodos::font::set_default("Vga8x8")?; // admin only; switches console default
```

`Font::open` resolves `\Font\<name>` with READ access; metrics and glyph
queries map to `ObInfoClass::FontMetrics` (67) and `FontGlyph` (68).
`load_font` / `set_default` map to the admin-only `FontLoad` (77) and
`FontSetDefault` (78) classes. The default face for GUI rendering is read
from `\Registry\Machine\System\CurrentControlSet\Services\FontManager\DefaultFont`
by `ui-kit`.

### DebugLog (`src/debuglog.rs`)

Serial-only diagnostic log over `\Device\DebugLog`:

```rust
let log = libneodos::debuglog::DebugLog::open()?;
log.write(b"[component] heartbeat\r\n")?; // COM1 only; never drawn on screen
log.close();
```

Use this for high-frequency diagnostics that must appear in the serial log
without disturbing interactive console output.

### i18n (`src/i18n.rs`)

Internationalization runtime. Loads NLTv2/v3 tables and looks up translated
strings. The binary format itself lives in the shared `libnlt` crate.

```rust
pub fn i18n_init();                              // read locale from Registry
pub fn i18n_language() -> &'static str;          // "es-ES"
pub fn i18n_load(app: &str) -> Result<(), ()>;   // NLTv2/v3, fallback chain
pub fn i18n_get_id(id: u32) -> &'static str;     // "?" on miss
pub fn i18n_plural(id: u32, n: u64) -> &'static str;
pub fn i18n_format(id: u32, args: &[&str]) -> &'static str;
pub fn i18n_region() -> Option<Region<'static>>;
pub fn i18n_available_locales() -> &'static str;
pub fn i18n_is_rtl() -> bool;
pub fn i18n_set_language(tag: &str);
pub fn i18n_reload_all();
```

Macros: `tr_id!(ID)`, `tr_fmt!(ID, args)`, `plural_id!(ID, n)`. See
[`nlt.md`](nlt.md) for the format, compiler (`nltc`) and tooling.

### Macros (`src/macros.rs`)

```rust
print!(fmt, args..);    // write formatted to stdout
println!(fmt, args..);  // write formatted + CRLF to stdout
eprint!(fmt, args..);   // write formatted to stderr
eprintln!(fmt, args..); // write formatted + CRLF to stderr
```

All output macros append `\r\n` for CRLF line endings (NT console convention). Implemented via `core::fmt::Write` on stdout/stderr.

## How to Create a User Binary

1. **Cargo.toml**: Add dependency:

   ```toml
   [dependencies]
   libneodos = { path = "../libneodos" }
   ```

2. **Target**: Configure `.cargo/config.toml`:

   ```toml
   [build]
   target = "x86_64-unknown-none"
   rustflags = ["-C", "relocation-model=static"]
   ```

3. **Linker script**: Use `user.ld` linking at address 0 (runtime loading places code starting at `0x400000` via ASLR slot):

   ```toml
   cargo:rustc-link-arg=-Tuser.ld
   ```

4. **Entry point**:

   ```rust
   #![no_std]
   #![no_main]

   #[no_mangle]
   pub extern "C" fn _start() -> ! {
       // application code
       libneodos::syscall::exit(0)
   }
   ```

5. **Build**: `cargo build --release`

The resulting ELF binary is the `.NXE` file placed in the disk image at `\Programs\<name>.NXE`.

## NXL Loading

NXL (NeoDOS eXecutable Library) files are loaded via `sys_loadlib` (RAX 25) into
region `0x1e000000..0x1e200000` (2 MB total), divided into 8 slots of 256 KB
each. The maximum library size is one slot (256 KB); a larger file is rejected
rather than silently truncated.

Two library models are supported:

- **Legacy (`ET_EXEC`, fixed base):** linked to a specific slot base and loaded
  without relocation. Only the core `libneodos.nxl` remains on this model: its
  `AbiTable` is the syscall gateway and thin clients reference it at
  `0x1e000000`.
- **Relocatable (`ET_DYN` / PIE):** linked at virtual 0 and loaded into **any
  free slot**; the loader applies `R_X86_64_RELATIVE` relocations and reports
  the `.export_table` address. A PIE NXL may import symbols from already-loaded
  libraries (`R_X86_64_64` / `GLOB_DAT` / `JUMP_SLOT`), resolved by name from a
  loader-maintained symbol registry built from each library's `.dynsym`. Build
  such a library as a shared object with `--export-dynamic`.

Every NXL export table starts with `version: u32` (uniform convention); a zero
version is rejected (fail closed). The core `libneodos.nxl` `AbiTable` is
version 8, version-first.

| NXL | Model | Load policy |
| ----- | ----- | ------------- |
| `libneodos.nxl` (`fs.nxl`) | Legacy (fixed slot 0) | Auto-loaded at boot |
| `libmath.nxl` | PIE | Auto-loaded at boot |
| `libarith.nxl` | PIE | Auto-loaded at boot (imports `math_add`) |
| `console.nxl` | PIE | Lazy-loaded by the console module |
| `net.nxl` | PIE | Lazy-loaded by `libnet` |

Fixed-base (legacy) libraries occupy their designated slot; PIE libraries take
the first free slot at load time.

An already-loaded PIE is reused by a stable key: a 192-bit hash of its
**canonicalized, case-insensitive path**. The legacy and canonical spellings
(`C:\System\Libraries\math.nxl` and `C:\NeoDOS\Libraries\math.nxl`) map to
the same key and return the same base; two files whose names only differ after
the old 23-byte prefix get different keys (#777).

### NXL path resolution

Userland thin clients (`libmath`, `libnet`, `libneodos::console`) resolve the
library path with `libneodos::nxl::library_path(name, buf)`: a `KnownDlls`-style
Registry value first, then a built-in fallback.

```text
\Registry\Machine\System\CurrentControlSet\Control\Library\<name>   REG_SZ
    math      C:\System\Libraries\math.nxl
    net       C:\System\Libraries\net.nxl
    console   C:\System\Libraries\console.nxl
```

Defaults are created at boot by `cm::init::ensure_boot_defaults`. The kernel
itself never reads these values: `math.nxl`/`net.nxl`/`console.nxl` are userland
libraries and are loaded on demand. Only `fs.nxl` (the syscall gateway) is
boot-loaded, at a fixed path.

## System information helpers (#327)

`libneodos::sysinfo` wraps the `\Global\Info\*` objects so userland does not
repeat `ob_open` + `ob_query_info` + `ob_close`:

```rust
pub fn sys_version() -> Result<[u8; 64], i64>;
pub fn sys_mem_info() -> Result<MemInfo, i64>;
pub fn sys_cpu_info() -> Result<CpuInfoFull, i64>;
pub fn sys_drive_list() -> Result<[DriveInfo; 26], i64>;
pub fn sys_date_time() -> Result<DateTime, i64>;
pub fn sys_service_status(fd: u8) -> Result<ServiceStatus, i64>;
```

Every helper closes the handle on success and on error. `sys_service_status`
takes an already-open service object fd and returns the 29-byte
`ServiceStatus` layout (state, pid, exit counters, start tick).

## ABI Table (Version 8)

Current ABI is **v8**. Key ABI structs (all `#[repr(C)]`, defined in `libneodos/src/syscall.rs`):

- `ObBasicInfo` — base info for any Ob object (type, refcount, name)
- `ObEnumEntry` — directory listing entry (id, type, name, mode, size)
- `ObFileSecurity` — NT owner/group/security_id metadata (`ob_query_file_security`)
- `ObTokenInfo` — current token SID, groups, session and integrity (`ob_query_token_info`)
- `ObSessionInfo` — session state, identity and process count (`ob_query_session_info`)
- `ob_create_session` / `ob_session_logon` / `ob_session_logoff` / `ob_session_unlock` — logon lifecycle
- `ob_spawn_in_session` — spawn a process with an authenticated session token
- `ObProcessInfo` — process query result (pid, parent pid, priority, thread count, state)
- `CpuStatsEntry` / `ThreadStatsEntry` — SMP observability snapshots (classes 24/25)
- `SmpStats` — global work-stealing counters (class 27, `\Global\Info\CpuInfo`)
- `ProcSnapshotHeader` / `ProcessInfoRaw` / `ThreadInfoRaw` — coherent process+thread snapshot (class 26)

NEM drivers and NXL libraries that interact with these structs must match the v8
layout exactly. The kernel-side definitions live in
`neodos-kernel/src/syscall/ob/types.rs`.
