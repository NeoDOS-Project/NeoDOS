# Shell Subsystem

## Architecture

Ring 3 binary `neoshell.nxe` in `userbin/neoshell/`. Since the desktop became
the default shell, NeoInit (PID 1) spawns `desktop.nxe`, and double-clicking
the NeoShell desktop icon spawns `neoshell.nxe` inside a desktop terminal
window over stdin/stdout pipes (see [Desktop](desktop.md)). The same binary can
still be used directly on the text console. It communicates with the kernel
exclusively via Ob API and foundation syscalls; no special kernel privileges.

## Command Dispatch

Two dispatch paths:

- **Built-in commands**: CWD, SET, EXIT, CALL. Handled internally by neoshell without spawning a child process.
- **PATH dispatch**: All other command names scanned against PATH directories. PATH is semicolon-delimited (`;`), read from Registry at startup. For each PATH directory the shell checks the installed package layout `<dir>\\<cmd>\\<cmd>.nxe` before `<dir>\\<cmd>.nxe`, so an installed `.nxp` app (e.g. `datetime`) overrides the image copy without rebuilding the image. Default PATH:

  ```text
  \Programs;\System\Tools
  ```

  Search order:
  1. `{drive}:\Programs\{cmd}.NXE`
  2. `{drive}:\System\Tools\{cmd}.NXE`
  3. Current working directory

  Relative entries (starting with `\`) are resolved against the current drive. Absolute entries (`X:\...`) are used as-is. If found, neoshell spawns the binary via `sys_ob_create(PROCESS)` with stdin/stdout inherited. PATH search is fallback after built-in check.

Built-in commands are not pipeable. Only .NXE binaries can appear in pipelines.

## Process Interrupts (Ctrl+C)

While a foreground command runs, NeoShell declares the child as the foreground process of the active VT (`ObSetInfoClass::SetForegroundProcess`) and then blocks in `ObWait`. The designation is explicit: the kernel does **not** infer it from `ObWait`, because NeoInit also waits on NeoShell and that would make Ctrl+C at a fresh prompt kill the shell. Pressing Ctrl+C makes the keyboard handler (IRQ context) queue an IRQ-safe, high-priority work item, and the termination runs later from syscall context (`kill_pid` + `wake_waiters`) so `ObWait` returns and the shell reaches the prompt again. When the child exits or is terminated, the foreground marker is cleared. If no foreground process is declared, Ctrl+C delivers `ETX` (`0x03`) to the VT instead of being decoded as a printable `c`; NeoShell's line editor ignores it, and in a desktop NeoShell window it never terminates the desktop process.

This is a default terminate action, not a POSIX signal API: no handler, job control or suspend/resume. `ping /t` (continuous) is the first consumer.

## PATH Configuration

PATH is stored in the Registry at:

```text
\Registry\Machine\System\CurrentControlSet\Control\Session Manager\Environment\PATH
```

The shell reads this value at startup. If the registry key is unavailable or empty, the shell falls back to `\Programs`. The user can override PATH at runtime with `SET PATH=...`, which modifies the in-memory environment (not persisted to Registry). Future versions may persist runtime SET changes to the Registry.

## TAB Autocomplete

Callback registered via `register_completion()` against `console.nxl` (NXL slot 2, lazy-loaded by console module). The shell scans all PATH directories for case-insensitive prefix match on `.NXE` filenames. Matching candidates are printed to stdout on each TAB press. If exactly one match, the name is auto-completed in the input buffer. Built-in commands are also offered as completion candidates.

## History

`console.nxl` provides a circular buffer of 32 entries. Up arrow sends sentinel byte `0x01` to stdin; down arrow sends `0x02`. The shell interprets these sentinels and requests the previous/next entry via `history_prev()`, `history_next()` API. Entries are added via `history_add_raw()` after each command execution. History is in-memory only, not persisted to disk.

API exposed by console module:

- `history_add_raw(line: &str)`
- `history_prev() -> Option<&str>`
- `history_next() -> Option<&str>`
- `history_reset()`
- `history_get_count() -> u32`
- `history_get_entry(index: u32) -> Option<&str>`

## Pipeline Support

The `|` operator chains commands. Up to 16 commands in a single pipeline.

Pipeline flow:

1. For each `|`, neoshell calls `sys_ob_create("\Pipe\p<pid>_<seq>_<i>", PIPE)` which
   allocates a pipe and returns `[read_fd, write_fd]` via the `fds_out`
   parameter. The PID + per-shell sequence + stage index prefix prevents
   collisions between concurrent shells/pipelines in the `\Pipe` namespace.
2. Each stage is spawned via `sys_ob_create(PROCESS)` with stdin/stdout
   redirected to the adjacent pipe ends (`attrs` encodes stdin/stdout/stderr as
   `si | so<<8 | se<<16`, `0xFF` = inherit). Children stay `Suspended` until
   setup completes, so args, streams and handles are fully installed first.
3. After every stage is created (and the parent closes its remaining pipe
   ends), the shell calls `sys_ob_set_info(fd, ProcessActivate=72, &[])` on
   every child. This publishes all initial threads `Ready` so stages run
   concurrently; waiting sequentially on still-suspended stages would deadlock
   as soon as an earlier stage filled a pipe (>4 KiB) before the reader was
   activated.
4. The shell waits for all processes via `sys_ob_wait` and closes every child
   process handle, reporting wait failures instead of ignoring them (#1138).

Handle management: `rf`/`wf` arrays are initialized to `0xFF` (invalid). If pipe creation fails, previously created pipes are closed before returning. After each spawn the used pipe ends are closed and marked `0xFF` to avoid double-close; before activation/waiting, all remaining parent pipe ends are closed so readers receive EOF. On a partial spawn error (`sys_ob_create` failure, missing command, parse error, builtin or activation error), previously spawned suspended children are terminated (`ProcessTerminate`), reaped with a bounded wait, and their handles closed; pipe names/slots are released, so no orphan survives and wait errors are reported. The pipeline parser's returned pipe count is passed as the active slice; the shell creates only the pipes the line actually needs. Child processes inherit the shell's current stdin/stdout/stderr handles when `attrs` uses `0xFF`, so pipeline stages and redirects stay attached to the shell's stdout even when it is captured by a parent process.

External commands are waited to actual completion before the shell executes the next command. `CD` mirrors the canonical path published by `cd.nxe` into the shell's own working directory only after `sys_ob_wait` reports success; a wait failure is reported and never commits the directory.

Argument passing: arguments are no longer passed solely via the shared `0x41F000` buffer. The shell still writes to `0x41F000` for backward compatibility, but the kernel copies and validates the buffer before creating the child and stores it in `Eprocess.args` at `sys_ob_create(PROCESS)` time (an invalid buffer returns `EFAULT` instead of spawning with empty args). Children retrieve their args via `sys_ob_query_info(fd, ProcessArgs=39)` (`libneodos::args::read_args()`), isolating concurrent pipelines.

Built-in commands (CWD, SET, EXIT, CALL) are not pipeable and produce an error if used in a pipeline.

## File Management Commands

| Command | Implementation | ABI |
| --------- | --------------- | ----- |
| DEL `<path>` | `ob_destroy` (RAX 46) on file ObObject | `sys_ob_destroy(path)` |
| REN `<src> <dst>` | `ob_set_info` with `VfsRename` info class | `sys_ob_set_info(src, VfsRename, &dst)` |
| RD `<dir>` | `ob_destroy` (RAX 46) on directory ObObject | `sys_ob_destroy(path)` |
| COPY `<src> <dst>` | `ob_query_info(ReadContent)` → buffer → `ob_set_info(WriteContent)` | read content, create/overwrite dst, write content |
| TYPE `<path>` | `ob_query_info(ReadContent)` → `sys_write` stdout | read file content to buffer, print to stdout |
| DIR `<path>` | `ob_enum` (RAX 44) on directory; per-entry `ObInfoClass::FileSecurity` (RAX 42, class 50) for the owner | `sys_ob_enum(dir, &entries)` + `sys_ob_query_info(fd, FileSecurity)` → tabla con columna `OWNER` (SID) |
| TREE `<path>` | `ob_enum` recursive (depth-first) | `sys_ob_enum` called per subdirectory |
| CD `<path>` | `ob_set_info(SetCwd)` via `ARGS_ADDR` field; the kernel VFS path resolver canonicalizes `.` / `..`, validates existence + directory type, then commits atomically | `sys_ob_set_info(cwd_handle, SetCwd, &path)` |
| CLS | ANSI escape: `\x1B[2J\x1B[H` | `sys_write(1, escape, 7)` |
| ECHO `<text>` | `sys_write` (RAX 20) to stdout | direct write |
| MD `<dir>` | `ob_create(Directory)` (RAX 41) | `sys_ob_create(path, Directory)` |

El shell interactivo arranca como la cuenta no privilegiada `NeoDOS` (SID
`-1000`); los servicios y NeoInit siguen siendo SYSTEM.

`LOGON` abre una sesión autenticada contra SAM y lanza un shell con ese token
(por defecto `NeoDOS`; acepta cualquier cuenta, p. ej. `amartinper`). `RUNAS`
hace lo mismo pero exige que la cuenta sea administradora (`Administrator`).
Ambos ejecutan `neologon.nxe`; la contraseña se autentica en el kernel y el
token se liga a la sesión, de modo que al salir (`EXIT`) la sesión se cierra y
sus tokens dejan de ser válidos.

`RUNAS /user:<cuenta> <comando>` ejecuta un `.NXE` concreto (resuelto en
`C:\NeoDOS\System` y `C:\NeoDOS\System\Tools`, con argumentos) en una sesión
autenticada; sin comando abre un shell. `WHO` enumera las sesiones
(`\Session` + `SessionInfo`) y `LOGOFF` cierra la sesión del shell actual; el
shell detecta la sesión cerrada y termina, volviendo al shell anterior.

`NET USER` gestiona cuentas SAM al estilo NT (`net.nxe`, en
`C:\NeoDOS\System\Tools`):

| Comando | Efecto |
| ------- | ------ |
| `NET USER` | Lista las cuentas locales (nombre, nombre completo, grupo, estado) |
| `NET USER <usuario>` | Muestra el detalle de una cuenta (SID, grupo, estado) |
| `NET USER <usuario> [<password>] /ADD [/ADMIN]` | Crea la cuenta; `/ADMIN` la añade a Administradores |
| `NET USER <usuario> [<password>] [/ADMIN\|/STANDARD]` | Cambia la contraseña y/o el grupo |
| `NET USER <usuario> /DELETE` | Elimina la cuenta |

Sin `<password>` se solicita por teclado (con confirmación). Crear, modificar y
eliminar exigen una sesión de administrador; listar y consultar no. Las cuentas
integradas y las de desarrollo (`Administrator`, `Guest`, `SYSTEM`, `NeoDOS`,
`amartinper`) están protegidas: no se pueden borrar ni degradar. SAM es
RAM-only, así que los cambios desaparecen al reiniciar.

## System Commands

| Command | Implementation |
| --------- | --------------- |
| FSCK `<drive>` `/F` `/DEEP` | `ob_query_info(FsckStatus=33 / FsckStatusDeep=55)` / `ob_set_info(FsckRepair=39, bit0=repair bit1=deep)` on the Filesystem handle |
| LOADLIB `<nxl>` | `sys_loadlib` (RAX 25) — loads NXL into slot region |
| PS | `ob_enum(\Ob\Process)` then `ob_query_info` per process for name/pid/state |
| KILL `<pid>` | `ob_set_info(Process, ProcessTerminate)` on target process object |
| PRI `<pid> <level>` | `ob_set_info(Process, ProcessPriority, &level)` |
| POWEROFF | `ob_open(\\System\\PowerManager)` + `ob_set_info(PowerShutdown)` — via Object Manager |
| REBOOT | `ob_open(\\System\\PowerManager)` + `ob_set_info(PowerReboot)` — via Object Manager |
| POWERCFG | `ob_query_info(PowerPlanInfo=54)` / `ob_set_info(PowerSetPlan=41, PowerSetPolicy=42)` — plans persisted under `SYSTEM\\Power` |
| VER | `ob_open(\Global\Info\Version)` → `ob_query_info` → print version string |
| VOL `<drive>` | `ob_query_info(VolumeLabel)` on volume object |
| DATE | `ob_query_info(LocalDateTime)` → formatted local print; `/U` uses `DateTime` (UTC). `datetime /S <date> <time>` (or `date`/`time /S`) sets the authoritative UTC clock via `ob_set_info(DateTime)`; admin-only, formats `DD/MM/YY HH:MM[:SS]`. Local time zone/DST uses `Control\TimeZoneInformation` + `libtimezone` (TZif under `C:\NeoDOS\System\Zoneinfo`); `datetime /TZ:<iana>` sets it (admin), `/TZ` shows it, `/ZONES` lists zones. `ntpd` (service, or `ntpd /ONCE`) updates UTC from Internet NTP servers |
| TIME | Same as DATE |
| NEOMEM | `ob_open(\Global\Info\Memory)` → `ob_query_info` → print memory stats |
| DRIVES | `ob_open(\Global\Info\Drives)` → `ob_query_info` → list mounted drives |
| LABEL `<drive> <label>` | `ob_query_info(VolumeLabel)` to read, `ob_set_info(VolumeLabel)` to write |
| FSCHECK | `fsck.nxe` — user-mode wrapper invoking the Ob FsckStatus/FsckStatusDeep/FsckRepair classes (`/F`, `/DEEP`) |

## userbin/.NXE Binaries

User-mode binaries, each a standalone `.NXE` ELF file in `userbin/<name>/`:

| Binary | Category | Description |
| -------- | ---------- | ------------- |
| desktop | core | Win95-style graphical shell, default `DefaultShell`; runs NeoShell and NeoTop in windows and launches DoomRS full-screen (see [Desktop](desktop.md)) |
| neoshell | core | Interactive command shell; runs on the console or inside a desktop terminal window |
| neoinit | core | PID 1 — system initialization |
| neomem | monitor | Memory usage display |
| neotop | monitor | `neotop v0.2`: dynamic process/thread monitor with real CPU% from two kernel snapshots (PID/TID, names, state, CPU, idle/current, CPU% per process; `ObInfoClass::ProcessSnapshot`). Controls: `q` quit, `r` refresh. When launched with stdout on a pipe (desktop double-click), acts as the independent NeoTop window-content provider; the desktop Win95 window supports drag, minimize, maximize/restore and close. |
| neotrace | monitor | System call trace viewer |
| cmdtest | test | Command dispatch test utility |
| ipconfig | network | Network interface configuration |
| ping | network | ICMP echo test |
| neologon | security | Login prompt, password auth |
| sudo | security | Privilege escalation |
| consent | security | UAC-style consent dialog |
| samutil | security | SAM database utility |
| whoami | security | Current user/SID display |
| runas | security | Run as different user |
| secedit | security | Security policy editor |
| neoedit | editor | Text editor |
| neopkg | package | Package manager |
| netcfg | network | Network configuration |
| neocurl | network | HTTP/1.1 client (`neocurl URL`, `/HEAD`, `/INCLUDE`, `/DATA:`, `/OUT:`, `/MAX-TIME:`, `/MAX-BYTES:`) |
| neocfg | admin | Control panel (TUI): system info, keyboard, power/locale — modular, UI-agnostic core (`libneocfg`) |
| dhcp | network | DHCP client |
| cpuinfo | system | CPU information display |
| datetime | system | Date/time display and set |
| hostname | system | Display or set the system hostname (Registry `ComputerName`, admin) |
| subst | system | Map/remove a persisted drive alias (`subst X: C:`, `subst /D X:`, admin) |
| neodisk | system | Storage CLI: `list disk\|partition\|volume\|mount`, `mount`/`unmount`/`assign`, `format ... /YES`, `create/delete partition`, session (`select`/`detail`) and `/JSON` |
| ver | system | Version information |
| echo | utility | Print text |
| cls | utility | Clear screen |
| copy | utility | Copy files |
| del | utility | Delete files |
| ren | utility | Rename files |
| md | utility | Create directories |
| rd | utility | Remove directories |
| tree | utility | Recursive directory listing |
| type | utility | Display file contents |
| drives | utility | List mounted drives |
| neokey | utility | Keyboard management: show state (modifiers/LEDs) and active layout, list layouts, switch layout (`layout <name>`) |
| kill | system | Terminate processes |
| pri | system | Set process priority |
| label | utility | Volume label management |
| fsck | system | Filesystem check |
| progress | utility | Progress bar utility |
| kobj | debug | Kernel object tree viewer |
| cd | utility | Change directory |

## User Window Layout

Address range `0x400000..0x2400000` (32 MiB total).

- `0x400000..0x600000`: reserved slot 0 (legacy `0x41F000` arguments page and test page).
- `0x600000..0x700000`: fixed 1 MiB thread-stack arena (64 KiB stack + 4 KiB guard per extra thread).
- `0x700000..0x23C0000`: dynamic NXE code/data range, sized from the ELF `PT_LOAD` span (`elf::image_span`) with no fixed per-binary cap; max contiguous span 28.75 MiB.
- `0x23C0000..0x2400000`: per-process initial stack (256 KiB, first 4 KiB guard, 252 KiB usable).

ASLR v1: random page-aligned image base within the dynamic code range (RDRAND with RDTSC fallback); logical slot ids 1..24 track process-slot ownership/geometry. Every process has a private PML4 root, so code ranges can overlap safely across processes.

Heap lives separately at `0x10000000` (12 MiB per process).

## User Heap

Address range `0x10000000..0x1C000000` (192 MB total). Divided into 16 slots of 12 MB each. Demand-paged at 4 KB granularity via `sys_mmap`/`sys_munmap`.

Heap managed by user-mode brk/sbrk:

- `brk(addr)`: set program break
- `sbrk(increment)`: increment program break
- Backed by `sys_brk` (RAX 10) or `sys_mmap` (RAX 11)

## Adding a New Command

1. Create `userbin/<name>/` directory with a `Cargo.toml` depending on `libneodos`
2. Implement `#![no_std]` entry point with `pub extern "C" fn _start() -> !`
3. Use `libneodos` wrappers for I/O and syscalls
4. Add the binary to NeoDev's image list (`neodev/src/image.rs`) for the new `.nxe`
5. Verify:
   - `cargo build` in `neodos-kernel/`
   - `neodev test`
6. The binary is available at `\Programs\<name>.nxe` in the built image
