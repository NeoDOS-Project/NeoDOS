# Changelog

<!-- markdownlint-disable MD013 MD024 MD056 -->

## Unreleased

### i18n coverage for remaining user binaries (#1174)

- First batch of user binaries without an NLT catalog now embed one:
  `durability` (probe markers preserved byte-for-byte in `en-US`), `snapshot`,
  `certctl` and `neocurl`. Each gains `userbin/<app>/locale/{en-US,es-ES,ca-ES}.toml`,
  `embed_catalogs!`, `tr_id!` resolution and a PATCH version bump; the shared
  keymap is regenerated (1002 keys). `certctl` moves its previous Spanish
  literals to `es-ES` and gains an English `en-US` base.
- Second batch: the `httptest` and `nxptest` guest E2E probes embed catalogs
  whose serial protocol markers (`HTTP-E2E`, `PASS/FAIL`, `CLOCK/RNG`,
  `NXPTEST_PASSED/COMPLETE`, ...) stay byte-identical across the three locales
  so host parsers are unaffected; test case names remain stable literals.
  Shared keymap regenerated (1014 keys). The remaining apps (`neoupdate`,
  `neodisk`, `desktop`) follow in the third batch; `doomrs` is excluded.
- Third batch: `neoupdate`, `neodisk` and `desktop` embed English, Spanish
  and Catalan catalogs. NeoDisk retains its JSON and test protocol markers;
  NeoUpdate retains stored history in its original format. Each app receives a
  PATCH version bump, and the shared keymap is regenerated.

### i18n catalog layout (#1172)

- Moved the 186 translation sources (62 catalogs × `en-US`, `es-ES`, `ca-ES`)
  from the shared `data/locale/<lang>/<app>.toml` tree to per-app
  `userbin/<app>/locale/<lang>.toml` files, with `neolocale` under
  `tools/neolocale/locale/`; `data/locale/` is removed.
- Catalogs now compile into `target/nlt/<lang>/<app>.nlt` (NeoDev ≥ 0.14.0,
  `NEODEV_REV` bumped to `68c6436`) before the NXE/NXP build. `embed_catalogs!`
  and `cmdtest`'s `ver.nlt` fixture include from `target/nlt/`; runtime loading
  and NXP `resources/locale/...` packaging are unchanged.
- `nltc` gains repository-aware modes (`--check-coverage --repo`,
  `--generate-keymap --repo [--lang]`, `--generate-all --repo [out-dir]`) while
  keeping the classic `<locale-dir>/<lang>/*.toml` layout for external language
  packs; added unit tests (discovery, meta validation, coverage, byte-identical
  keymap, `target/nlt` output). `scripts/check-i18n.sh` validates the new layout
  and now also checks `tools/neolocale` bindings; the generated
  `libneodos/src/i18n_keymap.rs` stays identical (895 keys).
- PATCH-bumped the 61 user binaries that embed catalogs; `nltc` goes to 0.2.1.
  Apps without a catalog (test probes, `doomrs`) are intentionally unchanged.

### Maintenance

- Made the main project documentation accessible in English and added a Spanish README.
- Removed an unused TLB shootdown wrapper detected by the CI dead-code guard.
- Updated the boot and desktop documentation and corrected a VFS source link.
- Cleaned compiler warnings across `libneodos`, `libnlt`, `libi18n-pack`,
  `libneocfg` and host tools (`crashdump` build error included); `nltc` drops
  semver metadata from its `toml` requirement (`libconsole-nxl` 0.1.2 and
  `libmath-nxl` 0.1.1 warning cleanup).
- NEM drivers build natively in NeoDev (`neodev build --nem`): `[package.metadata.nem]`
  in each `drivers/*/Cargo.toml` replaces the per-driver `build_nem.py` scripts and
  `tools/nem-pack.py`. Warnings from `rustc` are no longer swallowed, driver build
  failures fail the build, and image packaging uses the discovered drivers instead
  of a hardcoded list. Removed unused `hst_outb` extern declaration in `drivers/acpi`.
  Requires NeoDev >= 0.13.2 (`NEODEV_REV` bumped to the post-0.13.2 `main` commit).
- Moved the host-only NLT validator/inspector `neolocale` from `userbin/neolocale`
  to `tools/neolocale` alongside `nltc`: it is a `std` host tool, not a Ring 3
  `.NXE` binary, so `neodev build` (>= 0.13.1, strict exit codes) no longer fails
  looking for `target/x86_64-unknown-none/release/neolocale`.

### Font Manager

- **PSF1/PSF2 Font Manager:** replaced the hardcoded 8x16 bitmap with a
  kernel/userland PSF parser and font registry; removed `build_font.py` and
  the legacy glyph arrays. Console cell layout, cursor, ANSI scroll/clear and
  GTK-free UI text rendering now consume font metrics and glyph bitmaps.
- **Registry and image:** the SYSTEM hive exposes
  `CurrentControlSet\Services\FontManager\DefaultFont` and `FontPath`; the
  kernel enumerates `C:\NeoDOS\System\Fonts` at boot and `ui-kit` reads the
  default face. NeoDev packs the PSF assets from `data/fonts/` into
  `/NeoDOS/System/Fonts` (`Vga8x8`, `Vga8x16`, `Vga16x32`).
- **ABI and APIs:** added `ObType::Font=26`, `FontMetrics=67`, `FontGlyph=68`,
  `FontLoad=77` and `FontSetDefault=78` with `libneodos::font`; added Font
  Object docs and Registry documentation (`desktop 0.3.0`, `neotop 0.2.1`).
- **Tests:** PSF1/PSF2 parse, corrupt-font rejection, metrics/glyph queries,
  Registry defaults, system font loading from the image, and hive-generator
  FontManager coverage.

### Kernel / NXE memory layout (#470)

- **No fixed NXE size cap:** removed `MAX_BIN_SIZE`/`MAX_PROCESS_BIN` and the
  fixed 1 MiB slot grid. Boot and process creation read the exact inode size,
  compute the ELF `PT_LOAD` span (`elf::image_span`) and allocate a dynamic,
  randomized code/data range inside `0x700000..0x23C0000` (private PML4 roots
  allow overlap; bounded only by the 32 MiB user window and free memory).
- **Decoupled user stack:** every process keeps a fixed 256 KiB stack at the
  top of the user window with a 4 KiB guard page; additional thread stacks
  live in a separate 1 MiB arena (`0x600000..0x700000`). User pointer
  validation and thread entry checks use per-slot dynamic geometry.
- **Tests/docs:** added dynamic-slot/large-ELF (3 MiB) load, oversized-image
  `NoMemory`/no-leak, stack layout/guard and reclaim regressions; updated
  NXE/address-space/design docs and ABI-unchanged manifest check.

### Desktop / Application icons

- **Real NeoTop icon embedded in NXE:** added a designed 48x48 32-bpp Windows
  ICO (`userbin/neotop/resources/icons/app.ico`, SVG source alongside) and a
  48x48 ICO/NXE metadata decoder in `ui-kit/icon.rs`. NeoDev reads
  `[package.metadata.nxe] icon = "..."` and embeds it as the `NEM_ICON`
  (`0x0012`) ELF-note TLV, so the icon travels inside `neotop.nxe`; `desktop`
  extracts it from the NXE metadata and falls back to the procedural glyph.
  The taskbar clock now reads the system RTC/local time (`HH:MM`, refreshed
  every second) instead of the hardcoded `12:34`. Bumped `desktop 0.4.0` /
  `neotop 0.2.2`.

### Desktop / NeoShell window

- **NeoShell terminal window:** the desktop can run `neoshell.nxe` inside an
  80x24 Win95 terminal window over stdin/stdout pipes. The shared
  `ui-kit/term.rs` grid parses ANSI/VT output (colors, cursor movement, clear,
  UTF-8) and the desktop forwards keyboard input, supports drag, minimize,
  maximize/restore, close and a taskbar button, and terminates the shell when
  the window closes.
- **Default shell and launchers:** `desktop.nxe` is now the default
  `DefaultShell` and part of `system_bins`; the desktop loads NeoShell, NeoTop
  and DoomRS icons from `NEM_ICON` NXE metadata and double-click launches
  NeoTop in its window or DoomRS full-screen. The desktop releases its display
  surface before DoomRS and remaps/redraws when the game exits.
- **Input fixes:** IRQ1 ignores AUX mouse bytes, PS/2 mouse initialization
  tolerates stray keyboard ACKs and the cursor moves 1:1 from `(0, 0)` for
  RDP/VRDE pointer alignment. Ctrl+C delivers `ETX` when no command is in
  the foreground instead of typing `c`, so it never closes the desktop.
- **Display release:** unmapping a user address space targets TLB shootdowns
  only at CPUs currently running that root, avoiding a cross-CPU deadlock when
  the desktop frees its surface before DoomRS takes over the display.
  Bumped `desktop 0.5.0` and `neoshell 0.4.2`; added
  `docs/userland/desktop.md` and refreshed the NeoDOS CI `NEODEV_REV` pin to
  merged NeoDev `d9cf8fe` (app resources in NXP and image, PR #89).

### Desktop / Window focus

- **Generic focus and stacking:** added `userbin/desktop/src/focus.rs` with
  opaque `WindowId`s, stacking order, hit-testing and keyboard focus that do
  not depend on application types. Clicking a window raises/focuses it with
  active/inactive title bars, desktop/taskbar clicks clear focus, taskbar
  state reflects the active window, and launch/restore/minimize/close choose
  the next focus automatically.
- **Keyboard routing:** the desktop drains the VT keyboard queue every frame
  and forwards bytes only to the focused visible window that accepts keyboard,
  discarding otherwise so background/minimized NeoShell never replays stale
  keys; queued input is flushed after the DoomRS full-screen handoff. New GUI
  programs register a rect and keyboard capability and add only their content
  adapter. Bumped `desktop 0.6.0`.

### Userland games — DoomRS + NXP

- **DoomRS (`userbin/doomrs`):** ported the safe-Rust DOOM engine to no_std
  NeoDOS over the Ring 3 Display, raw keyboard, mouse, monotonic clock and VFS
  APIs. Runs the shareware `doom1.wad` at 320×200 with menus, demos, HUD,
  movement/weapons and automap (`/WARP:<ep>:<map>`, `/SKILL:<1-5>`,
  `/TICS:<n>`, `/IWAD:<path>`). Added a fixed 11.5 MiB arena allocator, mmap
  chunk WAD cache and Codex-designed `NEM_ICON` metadata.
- **NXP package + resources:** `org.neodos/doomrs` (`neopkg.toml`) is built and
  signed by `neodev build --image`; NeoDev now packages app `resources/**` into
  the NXP and copies them beside the image binary (large data files >1 MiB
  stay image-only). `neoget` reads local packages with an exact-size buffer,
  moves local package bytes without cloning, writes the cache from the
  original buffer after commit, and uses exact large allocations to stay
  inside the 12 MiB guest heap. Bumped `neoget 0.2.4`, `libneopkg 0.4.1`,
  `neoupdate 0.3.1` and `nxptest 0.1.2`.

## v0.59.0 — 2026-12-30

Release con userland gráfico Ring 3: API de display/framebuffer, ratón,
escritorio Win95 y NeoTop como ventana independiente. Sin cambios incompatibles
de ABI (syscalls v8, NEM ABI sin cambios; `ObType` añade Display=24 y Mouse=25,
`ObInfoClass` añade DisplayInfo=65 y MousePoll=66).

### User-mode display API (#465)

- **Ring-3 display/framebuffer:** added `\Device\Display` (`ObType::Display=24`)
  with `DisplayInfo=65`, `DisplayMapBuffer=74`, `DisplayPresent=75` and
  `DisplayFreeBuffer=76`; surfaces are XRGB8888 back buffers mapped into the
  process mmap window and scaled nearest-neighbour into the GOP framebuffer.
- Per-VT graphics ownership suppresses text console output/cursor/redraws
  (shadow buffers stay coherent), re-presents on VT switch, and releases on
  free or process exit; added `libneodos::display` (`Display`, `Surface`,
  `blit_indexed8`), ABI manifest update and kernel regression tests.
- **Mouse pointer:** added `\Device\Mouse` (`ObType::Mouse=25`,
  `MousePoll=66`), direct IRQ12 PS/2 packet decoding into a lock-free per-VT
  ring (with HST injection for NEM input drivers), `libneodos::mouse`, and a
  software arrow cursor in the desktop demo with per-frame event coalescing,
  pointer acceleration, shadowed sprite, damage-rectangle present and
  click-to-select icons.
- **Independent window app:** desktop double-click launches `neotop.nxe` as a
  separate process with stdout on a pipe; the shared Win95 window protocol
  streams RLE client frames, and the shared `ui-kit/window` library drives the
  frame, caption buttons, dragging, minimize, maximize/restore and close. The
  old hardcoded My Computer window was removed; minimized NeoTop restores from
  its taskbar button.

### Console and diagnostics

- **Serial debug log:** `\Device\DebugLog` (`libneodos::debuglog`) forwards
  diagnostics to COM1 only; NeoInit supervision heartbeats use it so the
  interactive console/framebuffer stays clean (`neoinit 0.6.4`).

### Security and bug hardening

- **TLS:** reject all-zero X25519 shared secrets (`#1037`), fail closed on a
  present-but-empty `keyUsage` extension (`#1040`), and seal KeyUpdate
  responses with the current write keys before rotating (`#1039`).
- **DNS/DHCP:** validate echoed DNS Questions, use CSPRNG transaction IDs and
  reject cyclic compression pointers (`#1032`, `#1030`); `dhcpd` uses random
  XIDs and validates `chaddr`/server/address state, with host tests (`#1029`,
  `dhcpd 0.1.2`).
- **Network/IPC:** validate IPv4/UDP destination, source and declared length
  (`#1031`, `#963`), enforce the peer TCP window (`#961`), validate IRP slot
  identity and APC delivery cleanup (`#989`), and isolate scheduler aging to
  BSP ticks with 1/2/4-vCPU coverage (`#953`).
- **Drivers:** fix virtio legacy vring layout/qsize (`#972`), e1000 TX
  descriptor backpressure (`#962`), AHCI count/tag completion (`#980`), PS/2
  mouse config byte (`#978`) and PCI ECAM bounds validation (`#1011`).
- **Registry/Cm:** reject duplicate/invalid cells and cyclic traversals on hive
  load/enumeration/delete (`#1018`), pass enum buffer lengths through RAX 54/55
  (`#1015`), generation-checked flush (`#983`), stable hive ids with core-hive
  unmount guards (`#982`) and validated `set_value` targets (`#976`).
- **NEM/lifecycle:** allocate real handles for `ObCreate(Driver)` (`#1014`),
  unload/reload Faulted drivers releasing all resources (`#1009`), route Ring-0
  isolation page faults through a boot-installed hook with real driver
  categories (`#1008`), direct 1-vCPU unload ACK draining (`#990`), plus HST
  network/entry validation regression coverage (`#1007`, `#1010`).
- **Exceptions/IPC:** preserve IF and cover `#GP` diagnostics with scheduler
  locks held (`#998`), add NMI/#MC IST delivery, invalid-RSP and AP tests
  (`#999`), test manipulated `iretq`/Ring-0 user-window `#GP` (`#1000`),
  SEH cleanup/no-Ring-0-dispatch (`#984`), and IRP slot/APC cleanup (`#989`).
- **Power/services:** parse extended ACPI GAS registers and validate table
  headers/checksums (`#1012`, `#979`), serialize shutdown/services/APs with
  final flush (`#1006`), bound service dependency cycles (`#1005`) and write
  watchdog dumps to the created timestamped inode (`#1013`).
- **Console/VT/keyboard:** per-VT cursor/ANSI/UTF-8/color state and stdout
  routing (`#992`, `#993`, `#1026`, `#1027`), bounded CSI parameters/CUP
  (`#1028`), MPSC VT input queue (`#994`), IF-safe Ctrl+Alt+V diagnostics
  (`#995`), shadow scroll/clear parity (`#991`), extended E0 keys/history in
  NeoShell/readline (`#391`) and Registry-persisted keyboard defaults (`#388`,
  `neoshell 0.4.1`, `libconsole-nxl 0.1.1`).
- **Scheduler:** verify BSP-only aging cadence across 1/2/4 vCPUs (`#953`).

### Time zones & Internet time

- **Kernel timezone ABI:** `ObInfoClass::TimeZoneInfo = 64` returns the full
  timezone state (`SysTimeZoneInfo`, 84 bytes, including effective offset,
  DST flag, transition hours and IANA key); `ObSetInfoClass::TimeZone = 73`
  validates, persists and flushes `SysTimeZoneConfig`. Added
  `DaylightStartHour`/`DaylightEndHour`/`TimeZoneKeyName` Registry values and
  hour-aware DST conversion. Legacy `TimeZone=40`/`LocalDateTime=41` unchanged.
- **Userland time zones:** new `libtimezone` crate (TZif v1–v4 parser,
  past/future POSIX footer rules, UTC↔local and gap/fold resolution, host
  tests); curated tzdata (`2026f`, 52 zones including `Europe/Madrid` and
  `UTC`) packed at `C:\NeoDOS\System\Zoneinfo`; `libneodos` wrappers
  (`ob_get_timezone_info`, `ob_set_timezone`, `ob_get_local_datetime`);
  `datetime /TZ:<iana>`, `/TZ`, `/ZONES` and TZif-backed local display.
- **Internet time:** `ntpd` tolerates the 1-second RTC quantization when an
  exchange completes within one second, publishes `State="Synced"` and trusts
  the clock for TLS; verified over VirtualBox NAT with `pool.ntp.org`.
- **Packaged `datetime`:** `userbin/datetime/neopkg.toml` builds
  `org.neodos/datetime` 0.3.0 (with locale resources); `neoshell` resolves
  installed package binaries (`<PATH>/<cmd>/<cmd>.nxe`) before the image copy,
  enabling side-by-side updates from the repository without regenerating the
  image.
- **NeoCfg clock panel:** new Date and time module (`ClockModule`,
  `ModuleId::Clock`) showing IANA zone, UTC offset/DST, active tzdata version
  and `ntpd` status (`State`, `Server`, `LastSync`, `LastError`); Enter runs
  `ntpd /ONCE`. `libneocfg 0.6.0`, `neocfg 0.7.0`.
- **Updatable tzdata:** `packages/tzdata` builds the signed `data` package
  `org.neodos/tzdata` (`Zoneinfo/` tree, `zones.txt` catalog and
  `tzdata.version`, tzdata 2026f -> package 2026.6.0). It installs to
  `C:\ProgramData\tzdata\Zoneinfo`, which `datetime`/`neocfg` consult before
  the image copy in `C:\NeoDOS\System\Zoneinfo`; `/ZONES` and `/TZ` reflect
  the installed package and removing it falls back to the image. `datetime /TZ`
  now prints the active tzdata version.

### NeoGet roadmap (#910)

- **Recommended app packages:** `neopkg.toml` manifests for `neocfg`,
  `neotop`, `neocurl`, `nxlocale`, `certctl`, `powercfg`, `ipconfig`, `ping`,
  `nslookup`, `nxverify` and `nxres`; signed `data/packages/<app>.nxp` builds
  and repository index published (21 packages total including `datetime`,
  `neoget`, `neoedit`, `tzdata`, `neoupdate`, `neocfg` and the NXL libraries).
- **NeoCfg version in About (0.8.0):** the About screen now shows the running
  NeoCfg version (`neocfg_version` in `AboutInfo`), making package updates
  visible after restart.
- **NeoDOS Update (`neoupdate` 0.1.1):** new Ring 3 CLI over `libneopkg`
  (`userbin/neoupdate`, packaged as `org.neodos/neoupdate`) with `/CHECK`,
  `/INSTALL`, `/ROLLBACK`, `/STATUS`, `/RECOVER`, `/HISTORY` and `/VERSION`.
  `/CHECK`/`/INSTALL` sync repositories and delegate resolution and
  transactions to the package engine; `/ROLLBACK` restores the previous
  upgrade transaction from a retained recovery snapshot (files and package
  records); NXL upgrades set the restart-required flag. Status fields are
  persisted in the package store config for other tools.
- **NeoCfg Updates panel (0.9.1):** `libneocfg 0.8.0` adds the read-only
  Updates module showing update result, last check, available count, last
  transaction/upgrade, installed packages, repositories, restart flag and
  details; Enter launches `neoupdate /CHECK`. `libneopkg 0.3.0` adds
  `check_upgrades`, `UpdateStatus` persistence and retained upgrade rollback.
  `neoget 0.2.3` shares the retained-snapshot-safe recovery path. Runtime NLT
  tables now allow 8 KiB per catalog (the expanded `neocfg` catalog is ~5 KiB),
  fixing NeoCfg placeholder ids in packaged builds.
- **Kernel A/B base updates (`neoupdate 0.2.0`):** `neoupdate /BASE` stages
  the signed `org.neodos/base` (`kind = "base"`) kernel into the inactive
  preallocated 16 MiB ESP slot (`kernelb.elf`/`kernel.elf`) and verifies
  readback before switching `slot.cfg`; `/BASE /ROLLBACK` selects the other
  slot. The UEFI bootloader consumes attempts (`TRIES=3..0`), validates the
  slot marker/ELF and falls back automatically on invalid/missing kernels;
  the kernel confirms successful boot (`TRIES=3`). FAT32 gains an in-place
  overwrite path for preallocated slot/state files; kernel heaps grow to 12 MiB
  for the ~5.5 MiB stripped kernel package. NeoDev strips DWARF from the image
  `kernel.elf` (~49 MB -> 5.5 MB) and builds both slots plus `slot.cfg`.
  Bootloader self-update and full ESP `neodos.fs` replacement remain explicit
  out-of-scope items. Validation fixes: NXP payload verification hashes
  incrementally instead of copying the whole package (avoiding a second 8 MiB
  heap block), TCP receive windows grow to 64 KiB with incremental window
  updates and 16 KiB HTTP reads (bulk downloads no longer stall), RX
  poll+dispatch passes are serialized across CPUs with a 64-descriptor e1000
  RX ring (no out-of-order multi-segment downloads), FAT32 reads seek directly
  to the requested range and writes batch 4 KiB sectors,
  `init_heap_demand_paging` splits every 2 MiB page of the heap window, RAM
  coverage checks span adjacent firmware descriptors, the bootstrap stack sits
  below the firmware-reserved top of RAM, the ACPI absence test uses an
  explicit tableless RSDP, and `/BASE` preflights the candidate kernel boot
  ABI/ELF before staging.
- **Runtime bootloader metadata (`neoupdate 0.3.0`):** the kernel records the validated BootInfo
  release/ABI in `\Registry\Machine\Software\NeoDOS\Boot`; `neoupdate
  /STATUS` and `/VERSION` display the running bootloader version/ABI and
  `/BASE` validates the candidate kernel marker against that runtime ABI
  instead of assuming the compile-time constants.
- **NeoCfg protected package:** `org.neodos/neocfg` is marked `core = true`
  (release counter kept monotonic), so `neoget /REMOVE org.neodos/neocfg` is
  rejected with `read-only resource` unless `/FORCE` is passed.
- **NXL versioning and dependencies:** `packages/nxl-{fs,console,i18n,net,math}`
  ship `kind = "lib"` packages versioned by ABI major (`8.0.0`, `3.0.0`,
  `1.0.0`, `1.0.0`, `4.0.0`) and installed under `C:\NeoDOS\Libraries`.
  Application manifests declare `deps = ["org.neodos/nxl-...:^..."]`; NeoDev
  resolves `artifact`/`file` and `deps` from `neopkg.toml`, so NeoGet installs
  the matching NXL set with `neocfg` and the other packaged apps.

- **Package format:** NXP1 v1.1 footer, SHA-256 per file/payload, Ed25519
  signature block, formal manifest tags (`KIND`, `CORE`, `BOOT`, `NOKR`,
  `MINO`, `REL`, `DEP/DEPO/CONF/REPL/PROV`, hashes) and strict path/limit
  validation; legacy v1.0 packages remain readable.
- **Indexes & bundles:** signed NXI1 repository indexes (stored chunked in the
  Registry) and NXB1 deployment bundles (`.nxb`, NeoDOS-specific).
- **Engine:** dependency/conflict resolver (semver, provides, replaces,
  optional), install/remove/upgrade/repair/verify, Registry package database in
  `\Registry\Machine\Software\NeoDOS\Security\Packages`, offline cache,
  userland transactions with same-directory staging, backup/recovery, history
  and doctor. Pure Ring 3 — no kernel changes.
- **NeoGet CLI:** NT-style switches; repository, trust-key, policy, history and
  doctor commands; language catalogs shipped as package resources.
- **Tooling:** `libneopkg` host tests, `nxpbuild` signing/index/bundle support,
  NeoDev reproducible signed package/index generation, NeoTools `nxpkg`
  delegates to `libneopkg`, guest `NXPTEST` probe, and `neocurl` only requires a
  trusted clock for HTTPS/TLS (plain HTTP works without it).
- **Network/DHCP fix (needed for the VBox update test):** connected UDP
  sockets bound to the broadcast address now accept the server's unicast reply
  source (DHCP OFFER/ACK from VirtualBox NAT or LAN).
- **Per-process heap for self-updates:** raised `PROCESS_HEAP_SIZE` from
  2 MB to 8 MB (16 slots, `0x10000000..0x18000000`) so `neoget` can read,
  stage and verify ~1 MB packages such as its own side-by-side self-update.
- **Large-package memory reuse:** `neoget` allocator now recycles power-of-two
  blocks up to 8 MB (was 32 KB), avoiding repeated `sbrk` growth while
  reading/staging ~1 MB packages; `neoget 0.2.1` also builds with
  `opt-level = "z"` so its `.nxe` stays comfortably inside the 1 MiB slot.
- **Package directory ACL fix:** directories created by `mkdir`/package
  installs under image-owned parents now grant Everyone read+execute (matching
  the default VFS descriptor), so data installed by an administrator (such as
  `C:\ProgramData\tzdata\Zoneinfo`) is traversable/readable by regular users.
- **Clock/HTTPS fix:** `ntpd` tolerates one second of RTC quantization when the
  exchange fits in the same RTC second, so `State="Synced"` is published and
  TLS/package downloads can trust the wall clock.
- **i18n/UTF-8 binary headroom:** reduced the per-table/scratch buffers in
  `libneodos` i18n so large userland binaries (`neoget`) fit the 1 MiB process
  slot; fixed HTTP 2xx status classification in the package downloader.

## v0.58.0 — 2026-12-29

Release de estabilidad: consolidación de correcciones de scheduler, memoria,
IPC, red/TCP, aislamiento NEM, sesiones y userland. Sin cambios incompatibles
de ABI (syscalls v8, NEM ABI sin cambios).

### Final correctness campaign

- **TCP/socket hardening**: full 4-tuple demux, listener backlog dedup/reaping,
  validated RST handling (atomic validation+close), CSPRNG ISN/ephemeral ports
  with fail-closed TCP entropy (UDP bind fallback), bounded zero-window probes,
  FinWait payload acceptance, simultaneous-close `TIME_WAIT` linger and orphan
  ACK retries, and EOF/`EAGAIN`/`EIO` distinction for `SocketRecv`.
- **NEM/NIC lifecycle**: isolated driver W^X/TLB lifecycle hardening, callback
  preemption pinning, per-CPU driver context, callback-safe NIC metadata and
  unregister barriers, plus exclusive unload claim and quarantined-slot error
  reporting.
- **Scheduler/objects**: wakeup/abort delivery for deferred and overflow paths,
  generation-safe session revocation, exact Ob wait targets, pipe handle
  transactions and CPU-local wake fixes.
- **Memory/boot**: clean-segment merge-before-capacity, high-RAM identity map
  and bitmap placement bounds, direct-map limits and NEM isolation window
  reservation.
- **Tests/docs**: kernel regression coverage for slot reuse, simultaneous
  close, half-close data delivery, FIFO/TCP orphan lifecycles, SEH fail-closed
  contract and readiness-e2e cleanup; documentation synchronized.

### Stabilization / security

- **Process initialization contract.** Processes start `Initializing` with
  private Ob objects only, are excluded from `\Process\<pid>` until final
  token/argv/stdio/security-descriptor installation, and cannot be activated
  through `ProcessActivate`/`ObWait` beforehand. Process operations enforce
  handle access rights and current-DACL revalidation; creation/finalization
  failures roll back every resource.
- **Exactly-once Ob teardown and completion.** Scheduler-owned process/thread
  references are released once at the quiescent completion point; repeated
  kills, failed recycle retries, zombie reaping loops and premature completion
  on `thread_count == 0` are fixed; retries preserve namespace/handles until
  teardown succeeds.
- **IRQ-safe KWait deadlines and atomic semaphores.** Deadline registry is a
  fixed-size IRQ-safe table; timer sweeps use non-blocking `try_lock` with no
  allocation/reinsertion; thread termination cancels deadlines. Semaphore
  release/wait transfer permits atomically under the scheduler lock; sockets
  recheck readiness after blocking to close check-before-block races.
- **Residual #UD root cause.** Custom timer/syscall/user-return/AP/probe asm
  entries now execute `cld`; compiler-builtins `memmove`/`memset` (`std`/`rep
  stos`) could no longer corrupt the timer stack when interrupted with DF=1
  (observed as Ring-0 `#UD rip=0x44b`).
- **Panic/diagnostics hardening.** Lazy scheduler singleton uses `spin::Once`
  and panic-safe snapshots; early exceptions avoid GS/scheduler lazy init;
  stack walks validate known stack bounds; crash header/table reads are
  validated; UART has a global emergency polling budget; panic classification
  no longer guesses from stale RIP ranges.
- **Framebuffer PAT / boot ELF validation.** 4 KiB PTE bit 7 is treated as PAT
  (not huge), PAT is preserved across splits/updates, low framebuffer mappings
  enforce writable; kernel ELF validation rejects non-executable/BSS entries,
  overlapping/non-identity/W+X segments, and out-of-range load windows.
- **Supervision hardening.** `libneodos::ob_terminate_and_reap` distinguishes
  termination/wait/timeout; NeoInit/NeoShell/NeoLogon no longer respawn or log
  off before confirmed stop, query session process count before logoff, and
  report cleanup failures. NeoDev test validation now requires explicit
  command/shell completion markers and all required guest probes; prompt or
  shell startup no longer fabricates PASS, and DHCP failures return nonzero.

### Stabilization follow-up (audit P0/P1)

- **Huge-page PAT and paging hardening.** 2 MiB/1 GiB huge-leaf physical base
  extraction masks PAT bit 12 (`entry_addr_2m`/`entry_addr_1g`); splits,
  firmware RAM reservation and panic walks use the correct masks and reject
  reserved bits. `create_address_space` rejects huge PDPT leaves, high
  framebuffer verification requires WRITABLE, `protect_kernel_image` fails
  closed if a split fails, and `set_pd_user_accessible` serializes, rejects
  huge PDEs and performs remote TLB shootdown.
- **Panic memory validation.** Firmware-reported RAM ranges are captured
  lock-free and required before identity/diagnostic reads or page-table frame
  dereferences, rejecting MMIO holes and kernel heap as stack memory. Panic
  stack bounds use Kthread/IST/idle-stack ranges and fail closed otherwise;
  UART emergency budget decrements atomically.
- **TLB shootdown and SMP entry safety.** `tlb_shootdown` and
  `call_function_async_wait` no longer force `sti`; shootdown waiters service
  inbound shootdown slots inline, avoiding the SCHEDULER/USER_MEMORY_LOCK
  IRQ inversion behind the residual SMP8 stall. Fixed SysV stack alignment in
  timer/syscall/probe/user-entry stubs, added missing `cld` tails, per-CPU
  probe cleanup and made `SERVICE_MANAGER` an IRQ-safe `IfMutex`.
- **KWait capacity and explicit failure.** Deadline table capacity is tied to
  `MAX_KTHREADS` (`1024`) plus legacy headroom; registration returns success
  and a full table refuses to block finite waits, propagating `ENOMEM` from
  `ObWait`/semaphore/sleep/poll/keyboard instead of parking without timeout.
  Process waits reserve deadlines before activating a child, legacy entries
  cannot wake generation-checked waiters, and IRP/APC wake paths clear stale
  deadlines with IRQ-safe locking.
- **Socket waitup races.** `socket_wait_reason` handles terminal/missing TCP
  states and handshake transitions; post-block self-wake handles reason changes
  (`SocketConnect -> SocketRead`), close/free (`Err`) and write waits in both
  `ObWait` and `poll`; UDP delivery wakes readers, `socket_free` wakes every
  freed socket/child, `socket_connect` propagates failure and closes wake
  outside `SOCKET_MANAGER`.
- **Transactional process/thread publication and query security.** Creator
  handle/reference is reserved inside process finalization before namespace
  publication with full rollback; thread creation creates one authoritative
  Thread Ob with owner/DACL immediately before handle+Ready publication,
  validates entry and distinct per-thread stack slices, and rolls back on
  failure. Process/Thread queries require READ + live DACL and never report
  reclaimed/terminated objects as Ready; ThreadPriority re-buckets Ready threads
  and missing targets return errors.
- **Namespace, image and session security.** User `ObCreate` rejects protected
  namespace prefixes; process image loading enforces ancestor EXECUTE and
  target READ|EXECUTE against VFS DACLs and fails closed when a non-root parent
  disappears. Session logoff/lock accepts the session owner and destroyed
  session ids remain fail-closed. Shell/NeoInit/NeoLogon retain unconfirmed
  child handles with bounded/backoff cleanup (session logoff/drain cannot be
  skipped), and `ob_terminate_and_reap` rejects timeout 0.

### Final residual safety pass (P0/P1/P2)

- **User stack ownership.** Per-process `UserStackTable` owns legacy and
  arena stack regions with guards and generations, reserves before creation,
  rolls back failed mappings, sanitizes/releases only after quiescent reaping,
  and validates only active stacks in user-pointer checks.
- **Page-table reclamation and install races.** `install_root` is serialized
  with teardown; kernel/user map paths validate and roll back without
  clobbering concurrent edits, retry rollback shootdowns, quarantine table
  frames after unconfirmed shootdowns, and leaf mmap/heap frees clear PTEs under
  `PAGE_TABLE_LOCK`. Added a lock-free page-table frame ownership registry for
  panic validation.
- **Session lifetime generations and timers.** Bound tokens carry monotonic
  session generations validated across all authorization and process-spawn
  paths; one-shot/periodic timers expose a consumable pending signal, unique
  public ids, atomic consume-or-block waits, and IRQ-safe contention-retry
  ticks. Kernel heap is reserved in the buddy allocator and live kernel stacks
  are registered for panic reads; allocator stack creation no longer builds a
  16 KiB temporary on a 16 KiB kernel stack.
- **Scheduler indexes and introspection.** PIDs/TIDs are seeded and kept
  authoritative across immediate kill, recycle, stale-slot replacement and id
  reuse; `IdIndex` handles tombstone reuse and compaction, and tables are
  bounded.
- **Validation/readiness markers and NeoDev.** Required probe/suite markers are
  emitted line-atomically; NeoDev strict campaigns emit one final verdict,
  retain failed-attempt diagnostics, fail closed on cleanup/DHCP/exit errors,
  and the readiness harness reports structured observation outcomes with
  liveness heartbeats and respawn detection. Bumped userland binaries changed
  by these fixes.

### Boot

- **Boot ABI v2 con cabecera validada y marcador ELF (#1139).** Nuevo crate
  `no_std` compartido `libboot-abi` como única fuente de verdad de `BootInfo`
  (120 bytes), `FramebufferInfo` (48 bytes), constantes y validación, con
  aserciones compile-time y tests host. `BootInfo` empieza por `BootHeader`
  (magic, `BOOT_ABI_VERSION = 2`, `struct_size`, release informativo); el kernel
  valida la cabecera desde el puntero crudo antes de leer el resto y rechaza
  layouts incompatibles con LEDs/serial; el bootloader valida el marcador
  `.neodos.boot` del kernel antes del salto. `abi/kernel-abi.json` incluye
  `abi.boot`.
- **GOP robusto y fallback de handles (#1140).** `extract_fb_from_gop` valida
  formato (`Rgb`/`Bgr`), dimensiones, `stride`, overflow, base y capacidad antes
  de llamar a `frame_buffer()` (nunca en `BltOnly`); `find_handles` se ejecuta
  aunque falle `get_handle_for_protocol`, manteniendo `GetProtocol`.
- **`boot.cfg` acotado y splash con asignación fallible (#1145).** `boot.cfg`
  opcional con límite de 4096 bytes, rechazo seguro de no regulares, lectura
  acotada/asignación fallible y parser host-testeado en `libboot-abi` con
  fallback a defaults; el buffer del logo usa `try_reserve_exact`.
- **Validación estricta de BootInfo/GOP/ELF.** `libboot-abi` rechaza punteros
  `BootInfo` nulos/desalineados y cabeceras truncadas con errores propios, lee
  el discriminante GOP crudo sin `ModeInfo::pixel_format()` (sin panic),
  comprueba geometría/overflow/buffer del framebuffer y valida ELF64 x86-64
  (cabecera, PHDR, `PT_LOAD`, entry); bootloader y kernel validan copias, BSS,
  mapa de memoria y framebuffer antes de usarlos.

### Kernel

- **KWait generations and ThreadJoin quiescence.** Each wait gets a unique
  monotonic `wait_generation`; deadlines carry `(magic, tid, generation,
  deadline)` so a stale timeout cannot wake a later wait that reuses the same
  magic/tid. IRQ sweeps use `try_lock` and re-register on contention. ThreadJoin
  and ChildExit complete only after the reaper confirms `execution_stopped`;
  scheduler-owned completion objects are released with `ob_close_object`.
- **Framebuffer mapping hardening.** UC- normalization preserves PCD/PWT/PAT
  and A/D bits, split-leaf attributes are verified on the leaf, conflicting
  aliases are rejected, failed rollback shootdowns quarantine the range, and
  identity-range checks walk the active page tables.
- **Panic path safety.** Panic diagnostics never lazily initialize the
  scheduler, validate RSP/RBP/CR3/KPRCB/Kthread addresses through the active
  mappings, skip crash-dump writes until the crash area is ready, and bound all
  UART status polling.
- **Splash hand-off races.** Display transitions use CAS so `Emergency` is
  terminal, normal renderers revalidate readiness after taking the renderer
  lock, and NeoInit uses checked BootSplash query/dismiss with accurate
  early-exit, timeout, access-denied, unsupported and query-failure outcomes.
  `tools/readiness-e2e` boots real images with custom `DefaultShell` overrides
  for hand-off, early exit, never-dismissing fallback, spawn failure, no-GOP
  and verbose boot.
- **Pipeline concurrency and pipe semantics**: new additive
  `ObSetInfoClass::ProcessActivate = 72` publishes a suspended child's initial
  thread `Ready`, letting NeoShell activate all pipeline stages after setup so
  >4 KiB payloads cannot deadlock against still-suspended readers. `sys_write`
  now distinguishes a full pipe (`PipeWriteError::Full` -> `WaitReason::PipeWrite`
  backpressure + `EAGAIN`) from a closed reader (`EPIPE`), wakes writers when a
  reader frees space or closes, validates read buffers before consuming data,
  fixes exact 4096-byte capacity, binds pipe slots to their owning object to
  avoid late-destroy slot resets, and rolls back failed `ob_create(Pipe)`
  output copies. `ObCreate(Process)` validates/copies argv before creation
  (`EFAULT` on failure), validates inherited streams (`EBADF`), and tears down
  suspended children/references on setup failure. `ObPipeInfo` reports real
  refcounts.
- **SMP1 network-lock preemption deadlock.** `ARP_CACHE` and the loopback
  queue are now `PreemptMutex`es: `arp_tick`/netpump run preemptible with IF=1
  while ARP/IPv4 RX inside `sys_yield` runs with IF=0 (`int 0x80`); a plain
  spinlock allowed the holder to be descheduled and the single vCPU to spin
  forever. The network-lock preemption test covers the ARP cache too.
- **SMP1 kernel-worker starvation (netpump/asyncio/writeback).** The syscall
  return path no longer defers a genuine Ring-0 kernel thread behind a Ready
  Ring-3 fallback: on one vCPU, continuously yielding userland services kept
  selecting Ring-3, starving `netpump` (`tcp_tick` payload flush/retransmit
  timers), the async VFS worker and writeback. `tcptest`, `netcli`, `netsrv`
  and `ASYNCTEST` now pass on SMP1. The explicit #355 idle hand-off remains
  required for idle, and user threads interrupted in Ring 0 are still rejected.
  `PreemptMutex` and `IrqMutex` guards now release the inner spin lock before
  re-enabling preemption/interrupts; the old drop order could let a timer switch
  out a kernel worker in the unlock window and leave a network/KWait lock locked.
- **Framebuffer mapping lifecycle (#1141).** `configure_framebuffer` valida y
  planifica rangos bajos y >4 GiB antes de escribir tablas, rechaza ventanas de
  proceso/overflow, aplica UC- supervisor-only, propaga PDE/PDPT a raíces de
  proceso, libera `PAGE_TABLE_LOCK` antes del TLB shootdown y hace rollback si
  falla; el renderer queda bloqueado hasta `commit_mapping()`.
- **Splash state machine (#1142).** Estados atómicos
  `Inactive/Active/Dismissing/ConsoleReady/Emergency`, dismiss idempotente con
  un único ganador bajo lock de consola IRQ-safe, reset sincronizado de
  ANSI/cursor/ROW/COL/VT shadows, hotkeys de VT/diagnóstico diferidos a la work
  queue, y shadows coherentes en scroll/erase.
- **Autorización Ob de VtInfo (#1143).** SID `Interactive` (`S-1-5-4`) en tokens
  con sesión !=0, DACL explícito de `\Global\Info\VtInfo`,
  `DismissBootSplash`/`SetProcessVt` con `entry.access & ACCESS_WRITE` y
  revalidación `ob_check_access` con el token llamante.
- **Pánico/emergencia lock-free (#1144).** Owner único con guard de reentrada,
  estado `Emergency`, serial esencial raw primero, crash/forensic dump sin
  `SERIAL1`/alloc/`format!`, lecturas seguras de RSP/RBP/PML4 y gráficos
  best-effort solo con `try_lock` sobre FB comprometido.

- **`sys_ob_wait` timeout and wake correctness (#1138)**: deadlines are now
  tracked per waiter (`magic + tid`) so concurrent waits on the same
  Process/Thread/Socket cannot overwrite or cancel each other's timeout; real
  readiness wakes (ChildExit, ThreadJoin, sockets, pipes, events) clear
  `timed_out` and cancel the waiter's deadline, and re-waiting with `timeout=0`
  drops any stale deadline. `ThreadJoin` returns immediately for an already
  terminated/absent thread, Process waits keep the atomic check-and-block
  hand-off, and invalid/closed handles return `EBADF`.
- **Boot splash state query (#1146)**: additive `ObInfoClass::BootSplash = 63`
  on `\Global\Info\VtInfo` returns one byte (`1` active / `0` dismissed) to
  READ handles, allowing userland readiness supervision without kernel coupling
  to executable names. ABI manifest and docs updated.
- **Pipeline/process teardown hardening (#1138)**: pipe teardown from process
  exit now defers the reader wake to the scheduler already holding the lock
  (avoiding a re-entrant scheduler deadlock), drops every handle's Ob reference
  (including pipes) so namespace entries are released for repeated pipelines,
  `HandleTable::alloc_two_handles` grows a fresh post-stdio table correctly for
  the first pipe pair, `ObCreate(Process)` `0xFF` stream entries inherit the
  parent's current stdin/stdout/stderr (including redirected capture pipes),
  and the spawn-time argv copy retries under SMP contention instead of silently
  starting the child with empty args.

### Userland

- **NeoShell pipeline activation/cleanup and unique pipes**: pipeline stages
  are created with collision-free `\Pipe\p<pid>_<seq>_<idx>` names, all
  activated via `ProcessActivate` before waiting, and partially spawned
  pipelines terminate/reap created children and close pipe ends on any setup
  failure. `libneodos` loops writes over partial/backpressure and retries
  `EAGAIN` reads, exposes `ob_activate_process`, and adds `ProcessActivate`
  to `ObSetInfoClass`. `cmdtest` (`WAITTEST`) now measures its own wait
  durations with timeout bounds, handles splash active/inactive/unknown
  honestly, and covers binary payloads <4 KiB/>4 KiB/64 KiB/1 MiB through
  3-stage pipelines, slow consumers, early consumer exit (`EPIPE`), failed
  child creation cleanup, and concurrent pipelines.
- **Syscall register hardening (#1138)**: `libneodos` and `libneodos-nxl`
  wrappers explicitly write/zero all syscall argument registers (unused
  `RBX/RCX/RDX/R8/R9` and staging registers) before `int 0x80`; `sys_ob_wait`
  and `nxl_sys_ob_wait` pass `timeout_ms = 0` explicitly. This fixes the
  accidental 1 ms timeout caused by `R8 = 1` in `ob_syscall_3!`.
- **NeoInit supervision (#1138/#1146)**: boot-test probes are waited to actual
  completion with errors propagated and accurate completion messages. The shell
  spawn loop implements explicit UI readiness: bounded 100 ms splash polling
  via `BootSplash`, one-shot dismissal on early exit, bounded 8 s fallback
  dismissal without killing the shell, and bounded exponential backoff on spawn
  failures/short-lived exits.
- **NeoShell (#1138)**: external commands are sequenced by their real wait;
  `cd` mirrors the canonical path only after successful wait completion;
  pipelines use the parsed pipe count (not the full 16-slot array), create
  proper `\Pipe\pN` objects, close all parent pipe ends before waiting, wait
  for all spawned children, close child handles, and report wait failures.
- **NeoLogon (#1138)**: login session stays alive until the child exits, then
  logs off/closes cleanly and propagates wait/session errors.
- **Wait callers audit (#1138)**: `corehelp`, `neodisk`, `tcptest`, `netcli`,
  `netsrv`, `netapplier` and `libnet`/`libnet-deadline` now use bounded waits
  and propagate/report non-timeout wait failures instead of ignoring them;
  `tcptest` no longer blocks indefinitely; the async VFS probe uses a bounded
  sleep instead of a tight yield loop so it completes in single-vCPU runs.
- Regression coverage: kernel wait-handler/deadline/BootSplash tests, KWait
  per-waiter deadline tests, and a `cmdtest WAITTEST` boot probe covering
  >1 ms indefinite waits, finite ETIMEDOUT, BootSplash query, shell sequencing,
  `cd` commit/failure, pipeline wait/EOF cleanup and login session lifetime.

## v0.57.0 — 2026-12-27

### NeoDOS v0.57.0 — Kernel Foundation

Release de consolidación arquitectónica, estabilidad y seguridad. Sin cambios
incompatibles de ABI: syscalls v8, NXL v8/v4/v1/v3/v1 y NEM ABI sin cambios.

### Kernel

- **Aislamiento real entre procesos**: cada proceso Ring 3 posee una raíz PML4
  privada (TEB, ventana de usuario, heap, NXL y mmap) clonada solo en los
  subárboles supervisor del kernel; CR3 se instala en cada cambio de contexto y
  `destroy_address_space` reclama las tablas y frames privados tras confirmar
  que ninguna CPU usa la raíz.
- **Modelo de memoria virtual y TLB**: demanda bajo `FAULT_LOCK` con
  revalidación de VMA/brk (TOCTOU), locks VMM IRQ-safe (`IfMutex`), shootdowns
  con espera de ACKs que restaura IF, propagación de timeouts con cuarentena y
  reintento desde idle, PDE/PT privados sin fugas, rangos alineados al alza y
  invalidación remota en `map_mmio_4k`/`release_owned_pages_in_root`.
- **SMP y scheduler**: `ONLINE_MASK` como fuente de verdad, bitmap de IPIs/TLB,
  bring-up de APs con MADT y trampolín de 256 APIC IDs, `IPI_RESCHEDULE`
  despierta idle en el siguiente tick, terminación remota diferida hasta que la
  víctima deja todas las CPUs (`kill_pending`/reaper), notificaciones de
  servicios sin pérdidas y locks de timer/semáforo integrados en el checker de
  orden.
- **Excepciones y watchdog**: IST independientes para #DF/NMI/#MC en BSP y APs,
  handlers #GP que no habilitan interrupciones antes del panic, clasificación
  CPU/kernel por CS y watchdog NMI con HPET timer 1/GSI8 tras inicializar el
  IOAPIC (fallback por tick).
- **Seguridad**: Deny parcial y Allow repartido en DACL, suplantación evaluada
  sobre el token llamante, DACL en sesiones y `Section`, ACL de `Services` y
  `Control\Library`, `CmFlushKey`/`ObCreate(Service)` admin-only, validación de
  versión NXL en clientes (fail-closed) y rechazo de firmas NXE cuyo hueco
  solape un `PT_LOAD`.
- **Object Manager e IPC**: validación de tamaños por clase en
  ObSetInfo/ObQueryInfo, `SocketClose` cierra handle y libera Ob, secciones con
  frames compartidos reales y VA reutilizable, pipes con refcount/EOF/wake
  correctos, y WorkQueue protegida por mutex IRQ-safe apta para múltiples
  productores/consumidores.
- **Drivers y almacenamiento**: lifecycle NEM con init/activate, enlace del slot
  aislado al `driver_id` real y unload sin handlers colgados; DMA de virtio-blk
  en 8 KiB con datos en offset 512; `file_write` preserva bloques sin copiar el
  fichero al heap; bridge RTC con reintento ante cola de eventos llena; y el
  trabajo de VFS/almacenamiento: bloqueo por drive, mutaciones por fases,
  caches de lookup/path, write-back ordenado, xattrs, overlay, notificaciones,
  I/O asíncrono, aliases de drives, formato/montaje GPT y NE2, `neodisk` y
  endurecimiento de durabilidad/CRC/freelist.
- **Herramientas**: `nxesig` exige clave explícita (`--key`, `--key-file` o
  `--dev-key`), `keygen` sin argumentos usa `/dev/urandom` y el kernel avisa si
  `NxeKeys` contiene la clave de desarrollo.

### Validación

- `cargo build` en `neodos-kernel/` y `neodev build --image` completos.
- `neodev test` SMP1/SMP2/SMP4: 1423 tests de kernel + Command + NeoShell PASS.
- `neodev check-deps`, `scripts/check-skills.sh`, `scripts/check-version.sh`,
  `scripts/check-irq-locks.sh`, `scripts/check-dead-code.py`, manifiesto ABI y
  markdownlint OK.

### Limitaciones conocidas

- La validación SMP cubre 1/2/4 vCPU; SMP8 no se ejecutó en el host de 4 CPUs.
- Siguen abiertas incidencias conocidas de prioridad High/Medium fuera del
  alcance de esta release (NVMe 4Kn/timeouts, selección de puerto BootAhci,
  framebuffer 16/24 bpp y >4 GiB, estado por-VT, endurecimiento TCP/UDP/DHCP/
  libdns/libtls y validación de hives del Registry); están trazadas en GitHub
  Issues y no representan regresiones de esta release.

## v0.56.4 — 2026-12-06

Cierre del milestone v0.56 (NXE/NXP Ecosystem) y del trabajo de entrada/FS:
metadata NXE automática, validación de cabeceras, firmas Ed25519, namespace
`\Resource\`, Unicode completo en teclado, fsck NE2 con snapshots y eviction
de page-cache sin pérdida de datos. ABI de syscalls sin cambios (v8).

### Kernel

- **Keyboard Unicode beyond the BMP (#392)**: the keyboard pipeline is now u32
  end to end — `KeyEntry`, `ComposeEntry`, pending dead keys and
  `unicode_to_utf8` — and the `.kbd` format is version 2: each key column is a
  32-bit codepoint (`u32::MAX` = no mapping) and compose results may be outside
  the BMP, emitted as 4-byte UTF-8. Version 1 files are detected by the header
  version and still parsed (16-bit codepoints, `0xFFFF` sentinel), so existing
  layouts keep working; unknown versions are rejected without loading the
  layout. `xkbcompile` and `kbdcompile` 0.2.0 emit v2 (the bundled
  `data/keyboard/*.kbd` are regenerated), and the encoder maps invalid scalar
  values to U+FFFD instead of writing malformed UTF-8.

- **NXE header validation (#88)**: the process-creation path (`NEOSHELL`,
  `sys_spawn`, Service Manager) and the boot `NeoInit` loader now run
  `nxe::validate_nxe` before mapping an `.nxe`. The ELF layer rejects a bad
  magic/class/endianness/version/machine/type, a truncated program-header
  table, missing `PT_LOAD` segments, segments outside the file or with
  `p_filesz > p_memsz`, and an entry point not contained in any segment
  (a link-time `e_entry` of 0 is valid and maps to the slot code base).
  When a `.note.neodos` note is present its header, name, type and every TLV
  entry are bounds-checked (fixed-width tags must have their declared length,
  `NEM_PRODUCT_NAME`/`NEM_PRODUCT_VER` are required). Metadata stays optional,
  so existing binaries without a note load unchanged. Failures are reported
  with rate-limited `kwarn!` diagnostics (one per 5 s plus a suppressed count).

- **NXE Ed25519 signatures (#89)**: `.note.neodos` gains a real
  `NEM_SIGNATURE` (`0x0011`, 64 bytes) verified by the kernel before
  `load_elf`, over the whole file minus the signature bytes with a domain
  separator. Policy
  `\Registry\Machine\Software\NeoDOS\Security\NxeSignaturePolicy` is `off`
  (default, warn-only), `warn` (one log per image) or `enforce` (reject with
  `EPERM`); unsigned binaries keep loading under the default, while malformed
  tags, duplicates and a missing trusted key are handled explicitly.
  `libcrypto` 0.2.0 adds the `ed25519` feature (RFC 8032) and the new
  `\...\NeoDOS\Security` key store is protected by the same DACL as `Trust`.

- **`\Resource\` virtual Ob namespace (#87)**: `\Resource\<app>\<path>` is a
  read-only view over an installed package, resolved by the kernel at
  `ObOpen` time to `C:\Programs\<app>\resources\<path>`, then `res\`, then the
  package root (the two documented `NEM_RES_DIR` values plus package-level
  `config/`, `icons/` and custom `NEM_RES_DIR` directories). Path parsing
  rejects `.`, `..`, drive letters, empty components and names over 48 bytes
  with `EINVAL`; missing apps/files and directory targets return `ENOENT`;
  `ACCESS_WRITE`/`ACCESS_DELETE` are denied with `EACCES` for every token and
  `ObSetInfo(WriteContent)` refuses `\Resource\...` names. Handles are ordinary
  `ObType::Filesystem` objects, so `ObQueryInfo(File)` and
  `ObQueryInfo(ReadContent)` work unchanged; `\Resource` is a protected root
  directory. Kernel tests cover parsing, traversal/absolute rejection,
  `resources`/`res`/package-root resolution, read-only enforcement and missing
  app/resource.

- **Page-cache eviction never discards dirty data (#709)**: a full cache now
  picks a clean victim, or a dirty page that belongs to the device being
  accessed (written back to that device), and otherwise fails the I/O instead
  of dropping another device's unflushed page. Eviction write errors are
  propagated, eviction no longer copies the whole 4 KB page onto the kernel
  stack, and raw-write invalidations are scoped by `dev_tag` so a device never
  drops another device's cached page at the same LBA. Dirty pages discarded by
  an intentional invalidation are counted (`CacheStats::dirty_discards`).
  Regressions: dirty page on device A surviving cache pressure from device B,
  visible failure when every slot holds another device's dirty data, and
  device-scoped invalidation; plus the NE2 snapshot extraction under a
  pre-filled cache.

- **PS/2 keyboard driver aligned with NeoKBD (#393)**: the orphan `ps2kbd.nem`
  NEM driver was removed. It tracked private `MODS`/`EXTENDED` state without
  receiving `EVENT_KEYBOARD_INPUT`, while IRQ1 decoded directly in `NeoKBD` —
  two input models with one dead decoder. IRQ1 is now the single PS/2 producer
  and NeoKBD (`kbd_event_handler_direct` → `NeoKbd::process_scancode`) the
  single decoder; the PS2KBD manifest descriptor, driver binding and image
  packaging are gone. Kernel tests cover make/break modifiers, lock-key toggles
  and the E0 extended prefix.

- **NE2 FSCK detects corruption and preserves snapshots (#758)**: `fsck` now
  walks every snapshot root and the security table, tracks per-domain block
  ownership to report overlapping extents and doubly-referenced blocks, and
  validates directory entries (`size <= extent_count*4096`, `inline_len <= 16`,
  names matching B-tree keys, strictly increasing keys). `--deep` reads file
  content and compares its CRC32 instead of being ignored. Repair keeps
  `snapshot_table_lba`, the security tree and the rest of the reserved
  superblock fields, and aborts without writing when a snapshot tree cannot be
  fully enumerated; it still never deletes directory entries. New
  `ObInfoClass::FsckStatusDeep` (55) and `FsckRepair` payload bit1 expose deep
  mode to Ring 3.

### Userland

- **Automatic NXE metadata (#86)**: every `.nxe` now carries a
  `.note.neodos` note generated from its `Cargo.toml` by `neodev build`
  (product name, version, description, authors, license, architecture,
  dependencies and `[package.metadata.nxe]` overrides such as subsystem,
  language, minimum kernel and manifest flags). The note is emitted in
  ascending tag order with no timestamp, so identical inputs give identical
  bytes; a missing `package.name`/`package.version` or an unknown
  `[package.metadata.nxe]` key fails the build with a path-qualified error.
  Injection appends a `PT_NOTE` segment and a non-allocated `SHT_NOTE` section
  without touching any `PT_LOAD`, so the kernel loader and image layout are
  unchanged, and re-running it is a no-op. `neodev nxe-meta` exposes the same
  generator for inspection (`--blob`) and manual injection (`--inject`).

- **libneodos 0.8.0 — resource API (#87)**: `res::open(app, resource)`,
  `res::read(fd, buf)` and `res::close(fd)` are the public spelling for
  installed resources; `res_open_app` now builds `\Resource\<app>\<path>`
  instead of a hardcoded VFS path and rejects traversal with `-EINVAL`.
  `res_size` reads the `u64` size at offset 0 of `ObFileInfo`, so
  `res_read_all` no longer reads the caller's whole scratch buffer.

- **`nxesig` (#89)**: new host tool (`tools/nxesig`) that appends or rewrites
  the `.note.neodos` signature TLV and signs deterministically, with `sign`,
  `verify`, `info` and `keygen` commands. The development seed is documented
  and must not be used for production; release images set `NXE_PUBLIC_KEY`.

- **fsck.nxe 0.1.4 (#758)**: `/DEEP` verifies file content CRCs through
  `FsckStatusDeep`, `/F /DEEP` repairs with deep verification, and `/F` keeps
  the legacy repair path.

## v0.56.3 — 2026-12-06

17 commits desde v0.56.2. Estabilidad (timer/APIC sin HPET, poweroff/reboot,
locks de red, timeouts de KWait), validación NE2 y planes de energía por Ob.
ABI de syscalls sin cambios (v8).

### Kernel

- **KWait finite timeouts (#283)**: `sys_ob_wait`'s `R8` timeout now reports a
  distinct `-ETIMEDOUT` (`SyscallError::Timeout = 17`) instead of a spurious
  success; `sys_poll` honours its `RDX` timeout by blocking with a finite
  deadline, and `sys_sleep_ex` accepts a duration in `RBX` ms (`sys_sleep_ms`
  in libneodos) with the legacy no-arg yield preserved. Deadlines are swept
  from the timer tick through an IRQ-safe `try_lock` variant, so timed waits
  wake without a NIC and without busy-waiting. `WaitReason::Sleep { id }` is a
  new appended magic tag (per-TID id), and the timeout status is delivered in
  the saved Ring 3 `RAX` slot on the return path.

- **NE2 entry validation (#759)**: `create`, `mkdir` and `rename` reject names
  longer than `NAME_MAX` (48 bytes) with `NameTooLong` (18) instead of storing a
  B-tree key that the fixed 128-byte `DirEntryV2` truncates. `file_read` caps
  reads to `extent_count * 4096` and returns `IOError` when `size` exceeds the
  extents, the file CRC32 is recomputed for every size (not only <= 64 KiB),
  recreating an existing file truncates it and returns its extents to the
  freelist, and `BTreeNode::serialize` fails before publishing `num_entries`
  when the entries do not fit. VFS errors now map to their syscall status
  (`AlreadyExists` -> `Exist`, `NotFound` -> `NoEnt`, `NoSpace` -> `NoMem`)
  instead of every failure becoming `EIO`.

- **Quiet production logs**: per-keystroke `[READB]` traces and the periodic
  `[NET] netpump` snapshot are now `kdebug!` (suppressed at the default WARN
  level) instead of unconditional serial output. Boot milestones and warnings
  remain.

- **Socket wait deadlines are armed atomically (#920)**: `kwait_block_with_deadline`
  registers the finite timeout inside the scheduler critical section that
  publishes the thread `Blocked`. Registering it before the block let
  `deadline_tick` on another CPU expire it with no waiter, so the 2-vCPU netcli
  accept could sleep forever. The deadline table is also a `PreemptMutex`.

- **Deterministic loopback tests (#920)**: `netcli` 0.1.2 retries the loopback
  self-test with a fresh port and closes failed sockets, printing progress so a
  slow exchange is not reported as a stall; `cmdtest` 0.1.13 retries the
  loopback ICMP ping up to five times. The 2-vCPU loopback pump can rarely drop
  an exchange; the tests now tolerate it without masking a real failure.

- **Network locks disable preemption (#917)**: `TCP`, the socket table and the
  TCP transmit lock are now `PreemptMutex` instead of `spin::Mutex`. Syscalls
  run with IF=0 (`int 0x80` gate), so a plain spinlock held by a kernel thread
  that the timer descheduled made `socket_bind`/`tcp_get_state` spin forever on
  the only vCPU with the timer interrupt pending (`IRR=32`). Disabling
  preemption (not interrupts) keeps the holder running so it releases, while
  another CPU can still take timers/IPIs. Statically initialized, no
  `lazy_static` state. Verified 1/2/4 vCPU without retries.

- **Timer preemption without HPET**: the BSP local APIC is enabled
  unconditionally and the APIC timer is initialised on every machine. Without
  an ACPI HPET table it is measured directly against PIT channel 2 through the
  HAL reference clock (`hal::timebase_measure_us`), with the TSC as a last
  resort. PIT channel 0 is programmed only as a real fallback. This restores
  timer ticks and keyboard IRQs on VirtualBox, so a 1-vCPU shell wakes from
  `READB` and children are dispatched on 2 vCPUs again. The Service Manager
  keeps preemption disabled while spawning a service, and `[SYSCALL_CORRUPT]`
  now only compares frames from the same TID (#902, #917).
- **Power off/reboot fixed**: `PowerShutdown`/`PowerReboot` carry no payload, so
  `ObSetInfo` now accepts an empty buffer for them instead of returning
  `EINVAL`. The `poweroff`/`reboot` NXEs exit with an error on failure instead
  of spinning and leaving the shell blocked, and the bootstrap thread is no
  longer published `Ready` by a timeslice expiry without being enqueued (it
  stranded the boot sequence at 1 vCPU once timer preemption worked). Verified
  in QEMU (q35) and VirtualBox; the ACPI S5/reset paths are documented in
  `docs/services/power-manager.md` (#510).
- **Power plans via Ob (#62)**: `ObInfoClass::PowerPlanInfo=54` returns an
  `ObPowerPlanInfo` snapshot (index, count, policies, name);
  `ObSetInfoClass::PowerSetPlan=41` switches the active plan and
  `PowerSetPolicy=42` updates one policy. Both load/save under `SYSTEM\Power`
  and load/exist-on-create instead of failing when the shipped keys are already
  present. libneodos 0.7.0 exposes `ob_power_plan_info`,
  `ob_power_set_plan` and `ob_power_set_policy`; `powercfg.nxe` 0.1.0 provides
  `/QUERY`, `/SET:<n>` and `/POLICY:<id>:<value>` in the three shipped locales.

### Userland

- **NeoCfg Power module (#98, #62)**: the Power module consumes the Ob
  power-plan API through `PowerOps`. It reports the active plan (marked and
  preselected among the three built-in plans), applies and persists a selected
  plan, and keeps shutdown/reboot. A missing `\System\PowerManager` degrades to
  the existing not-available message; failed plan changes or power actions show
  a notice instead of exiting the panel or panicking. `libneocfg` and
  `neocfg` are now 0.4.0, with host tests for index mapping, active marking,
  selection and error paths.

## v0.56.2 — 2026-12-04

2 commits desde v0.56.1. Endurecimiento de kernel y cierre del almacén de
confianza (#639, #786). ABI de syscalls sin cambios (v8).

### Kernel

- **SMEP/SMAP/NX ejercitados**: NeoDev expone las features (`-cpu host` con
  KVM, `Skylake-Client` con TCG). Todos los accesos del supervisor a páginas
  `USER_ACCESSIBLE` van por la ventana SMAP (`with_user_access`), y
  `stac`/`clac` dejan de ser `nomem` para que el compilador no mueva el acceso
  fuera de la ventana. Tests nuevos de ejecución/lectura desde Ring 0 y
  auditoría de `USER_ACCESSIBLE` (#639).

### Seguridad y almacén de confianza

- **DACL de VFS aplicada**: `ObOpen` conserva la máscara concedida y
  `WriteContent`/`FileCreate`/`FileDelete`/`VfsRename` comprueban el handle y
  revalidan la DACL actual. `SYSTEM.hiv`/`SOFTWARE.hiv` y `roots.der` solo los
  escriben SYSTEM/Administrators (#42/#43).
- **`roots.der` inmutable en runtime**, incluso para administradores; solo se
  cambia reconstruyendo la imagen (o un paquete firmado futuro, #914).
- **HTTPS con CA privada e identidad no privilegiada**: probe Ring 3 con TLS
  1.3 y `GET /` contra un `openssl s_server` con CA efímera, más
  `scripts/https-ca-test.sh` (QEMU/VirtualBox). Corregido `libtrust`, que pedía
  256 KiB en un solo `ObQueryInfo` (límite 64 KiB) y leía el bundle vacío (#786).

## v0.56.1 — 2026-12-04

5 commits desde v0.56.0. NeoCFG v1 completo; kernel y bootloader 0.56.1
(version code `0x3801`), ABI de syscalls sin cambios (v8).

### NeoCFG v1

- **System** (#323): vista de solo lectura con versión del kernel, uptime,
  CPU/núcleos, memoria total/usada/libre, unidades, procesos y servicios
  (total/en ejecución), todo a través de `CfgPlatform`.
- **Keyboard** (#324): layout actual, menú `en-US`/`es-ES` y aplicación real
  vía `set_keyboard_layout`; los atajos numéricos aplican la selección.
- **Power** (#326): ruta completa preparada sobre `PowerOps` (planes, apagar,
  reiniciar) y probada con mocks; el target sigue mostrando `not.available`
  hasta que el kernel exponga lectura/escritura del plan activo.
- **Locale**: `Intent::Select` aplica el idioma seleccionado.
- `libneocfg` y `neocfg` 0.3.0; 27 tests de módulos y navegación.

### libneodos

- `libneodos::sysinfo` (#327): `sys_version`, `sys_mem_info`,
  `sys_cpu_info`, `sys_drive_list`, `sys_date_time` y `sys_service_status`,
  cerrando el handle en éxito y en error. `NeodosPlatform` ya los consume.
- Versión 0.6.0 por la nueva API pública.

### Documentación

- Estado de implementación y matriz de pruebas §7 actualizados a los seis
  módulos reales; `libneodos.md` documenta los helpers; ADM-5 cerrado.

## v0.56.0 — 2026-12-04

43 commits desde v0.55.1. Kernel 1.131 tests, ABI de syscalls v8.

### Kernel y sistema base

- FPU/SSE por hilo: FXSAVE/FXRSTOR en timer, syscall y excepciones; CR0/CR4
  preparados y prueba `fpu_fxsave_restore_roundtrip`.
- `FileSeek`/`File::seek`, IO parcial de 4 KiB en lugar de `EFAULT`, y slot NXE
  de 1 MiB con pila de usuario de 256 KiB (#468, #470, #873).
- Scheduler: cierre del cuelgue a 1 vCPU (#902) guardando el frame de syscall
  bloqueado, prefiriendo un hijo Ring 3 y respetando `preempt_disable`; sin
  panic en work-stealing (`pop()` vacío) y reclaim de pilas terminadas.
- Reschedule por CPU/IPI y auditoría de frames; `NEODEV_STALL_SECS` en NeoDev
  detecta cuelgues en lugar de esperar el timeout completo.

### Userland y herramientas

- Sintaxis NT (`/FLAG`, `/?`) en todo el userland, parser compartido y
  migración de los flags GNU restantes.
- `neocfg` con Locale real (sistema/usuario), `nxlocale` completo
  (`set --system|--user|--app`, `clear`, `validate`, origen), `datetime` y
  `ver` sobre la fachada i18n.
- `certctl` lee importaciones por la API VFS; fechas/zonas y formato regional
  unificados; correcciones de TLS (`close_notify`, registros de 16 KiB,
  validación X.509 y timeouts reales).

### NXL y NXP (experimental)

- NXL: reutilización de PIE por hash de ruta canónica.
- **Piloto experimental, no producción:** contenedor `NXP1` y `libneopkg`,
  `tools/nxpbuild`, `neolocale nxp-pack/verify/install`, `neoget` y el editor
  `neoedit`; `data/packages/*.nxp` se empaqueta en `C:\Temp\Packages`.
  Quedan firma NXP, SHA-256, repositorios, dependencias, transacciones e
  instalación guest validada (#910).

### Internacionalización

- Fases 1–6 completas: ABI versionada y motor `i18n.nxl`, modelo de locale,
  preferencias de sistema y por usuario (`USER.hiv`), herencia
  sistema → usuario y precedencia app → usuario → sistema.
- 58 apps × 3 locales (en-US, es-ES, ca-ES), 801 claves, claves punteadas y
  `key_id`; plurales CLDR como datos, perfiles regionales v2 con meses/días,
  packs de idioma firmados y `check-i18n.sh` con bindings simbólicos.
- Catálogos embebidos en el NXE (`embed_catalogs!`) con el VFS como fallback
  para packs; la imagen deja de empaquetar los catálogos base. Firmas NLT
  opt-in (`i18n-require-signed`, `NLT_PUBLIC_KEY`, #582).

### Seguridad y estabilidad

- Revalidación de DACL VFS en write/delete/rename; `SOFTWARE.hiv` externo y
  ACL de confianza probada en Ring 3; Cm rechaza nombres de clave con rutas.
- Canonicalización y límites de tags de locale; pruebas de autorización y
  mutación Cm entre CPUs; endurecimiento del parser TLS y límites de syscalls.

### Correcciones y mejoras

- Cuelgue a 1 vCPU y frame obsoleto de syscall bloqueado (#902, #905, #906).
- Work-stealing sin panic (#907); `ENOSPC` explícito en NeoFS; `certctl`
  reparando CAs corruptas; `neocurl`/TLS con cuerpos parciales y alertas.
- CI migrada a acciones Node 24; lockfiles y versiones de userland alineadas.

## v0.55.1 — 2026-12-03

### Security

- **Cuentas SAM y comando `NET USER` (estilo NT).** Nuevo objeto
  `ObType::Sam` en `\Security\Sam` con `ObInfoClass::SamUsers = 53` (listado) y
  `ObSetInfoClass::{SamCreateUser=60, SamDeleteUser=61, SamSetUser=62}` para
  crear, eliminar y modificar cuentas. Las mutaciones exigen token de
  administrador; el listado es legible. Los RIDs nuevos empiezan en 1002 y
  `/ADMIN` añade el grupo Administradores. Las cuentas integradas y las de
  desarrollo (RID < 1002 y SYSTEM) no se pueden borrar ni degradar. `net.nxe`
  implementa `NET USER`, `NET USER <usuario>`, `/ADD`, `/DELETE`, cambio de
  password y `/ADMIN|/STANDARD`; la password se pide enmascarada o se pasa como
  argumento y SAM solo guarda el hash con sal. SAM sigue siendo RAM-only.

- **Topes de asignación en la frontera de syscalls (#764).** `ObQueryInfo`,
  `ObSetInfo` y `ObSnapshot` comparten el límite de 64 KiB (`MAX_OB_IO_BUF`)
  antes de reservar, de modo que un `buf_size` de hasta 32 MB desde Ring 3
  devuelve `EINVAL` en lugar de agotar el heap de 16 MB. `ObEnum` acota
  `max_entries` a 4096 (`MAX_OB_ENUM_ENTRIES`) y deja de leer el directorio
  completo cuando ya tiene las entradas pedidas. Tests de frontera en
  `register_ob_boundary_tests`.

- **Endurecimiento de ObSetInfo (#812/#813/#817).** `ObjectName` rechaza
  renombrar objetos del namespace y convertir un nombre en ruta (evita fabricar
  rutas VFS para `FileDelete`/`VfsRename`); la DACL solo la cambia el propietario
  o un administrador; fsck, etiqueta de volumen, IP/gateway y control de
  servicios exigen administrador (y `ACCESS_WRITE` en el FS). `label` y `fsck`
  abren con escritura cuando mutan.

- **Hardening del loader NEM (#809/#810/#811).** `ObCreate(Driver)` exige
  administrador y una ruta bajo `C:\System\Drivers` (legacy o canónica); el
  parser rechaza secciones que no caben en `total_mem_size`; las relocaciones
  validan sección, offset y valor de símbolo antes de escribir, y un rechazo
  libera el slot aislado o el fallback de heap. Cobertura end-to-end en
  `cmdtest` (`NEMAUTH-USER`, `NEMAUTH-ADMIN`, `NEMLOAD`).

### Fixed

- **La tabla de seguridad sobrevive a la reconstrucción de la free list.**
  Cada mutación deja `freelist_lba = 0`, así que el montaje siguiente
  reconstruye la lista desde los bloques vivos; `live_blocks` no incluía el
  B-tree de descriptores (`security_lba`), de modo que sus bloques se marcaban
  libres y la primera asignación podía reutilizarlos (los perfiles perdían su
  DACL tras remontar). Ahora se recorre el árbol de seguridad al reconstruir.
  Test: `neofs_v2_security_descriptor_persists` llena el volumen tras remontar
  antes de releer el descriptor.

- **COW no libera raíces vivas.** `BTree::insert/delete` ya no publican un
  nodo en LBA 0 (ENOSPC): se trata como fallo de commit en vez de vaciar el
  árbol en silencio. Los merges comprueban que el nodo fusionado cabe y lo
  escriben **antes** de encolar los hermanos reemplazados, y
  `propagate_dir_root` devuelve error en vez de continuar con una raíz
  cacheada obsoleta; las operaciones solo encolan extents/nodos viejos cuando
  la nueva raíz llegó hasta el volumen. `remove_dir` libera también la hoja
  raíz del directorio vacío.

- **`cmdtest` crea el fichero de borrado con `FileCreate`.** `ObCreate` no
  tiene tipo File (0 devuelve `EINVAL`), así que el probe de `DEL` fallaba
  siempre y la suite de comandos se reportaba mal; ahora usa
  `ob_file_create`/`ob_file_delete` con una ruta VFS y emite una línea estable
  por comprobación (`CD`/`MD`/`DEL`/`PING`).

- **Raíces de directorio vivas y un inodo por entrada (#756).** Cada operación
  (`create`, `mkdir`, `write`, `remove`, `rename`, `set_security_bytes`) parte
  de la raíz **viva** del directorio padre (`live_dir_root`/`live_entry`) y de
  la entrada actual, en vez de la copia cacheada que un COW anterior pudo
  dejar obsoleta. Un fichero/directorio tiene un único inodo por
  `(padre, nombre, tipo)`, así que dos handles comparten tamaño y extents; al
  borrar se invalidan las entradas cacheadas para que un handle viejo no
  resucite el nombre; al vaciar un directorio se publica `root = 0` y el
  siguiente `mkdir` crea un árbol nuevo. Tests:
  `neofs_v2_write_after_sibling_create_survives`,
  `neofs_v2_two_handles_share_file_inode`,
  `neofs_v2_interleaved_create_write_delete`,
  `neofs_v2_remove_one_of_many_keeps_dir`,
  `neofs_v2_directory_becomes_empty_then_grows`,
  `neofs_v2_profiles_on_empty_users_container`.

- **Reserva del bitmap del buddy y de la pila de arranque.** El bitmap se
  coloca fuera de la pila de arranque y se reservan la memoria baja, la imagen
  del kernel y la pila viva antes de inicializar el allocator; antes una
  asignación temprana podía caer encima del bitmap o de la pila. La AP ya no
  habilita interrupciones antes del `iretq` al frame idle (el frame ya pone
  `IF=1`).

- **Raíz B-tree obsoleta tras vaciar un directorio (#844).** Al borrar la última
  entrada, `delete_tracked` devolvía `None` y el FS dejaba la raíz cacheada
  apuntando al nodo liberado; el siguiente `insert` indexaba un nodo interno
  vacío (`entries[0]`) y el kernel paniqueaba. Ahora se publica `root = 0` /
  `extent_lba = 0` en el padre (la raíz del volumen mantiene una hoja vacía),
  `rename` no reutiliza una raíz borrada y los directorios vacíos se deduplican
  por `(padre, nombre)`. `lookup`/`insert`/`delete` tratan un nodo interno vacío
  como árbol ausente. Tests: `btree_empty_internal_root_does_not_panic`,
  `btree_delete_merges_then_insert`, `neofs_v2_empty_directory_identity`,
  `neofs_v2_directory_becomes_empty_then_grows`.

- **Orden datos → metadatos y `FlushFileBuffers` (#757).** NeoFS vuelca el
  rango de extents escrito (`PageCache::flush_range`) antes de insertar el
  `DirEntry` y publicar la raíz; `save_sb` propaga los errores de escritura del
  superblock y de la tabla de snapshots en vez de descartarlos. Nueva clase
  `ObSetInfoClass::FlushFile = 63` y wrapper `ob_flush_file` (solo handles con
  escritura); `neocurl` y `cm_flush_key` la usan antes de cerrar/marcar limpio.
  Tests: `page_cache_flush_range_only_range`,
  `neofs_v2_write_survives_unordered_reset`,
  `flush_file_requires_write_access`.

- **Un DACL ya no repunta la raíz de un directorio (#792).** Al publicar el
  `security_id` de un directorio, `set_security_bytes` reescribía su `c.root`
  con el árbol del padre. Los `mkdir`/`create` posteriores (perfiles de
  `/Users`) insertaban entradas en el directorio equivocado y podían producir
  ciclos en el B-tree, con el consiguiente cuelgue al montar o fallos masivos de
  lectura. Ahora solo los ficheros guardan la raíz del padre; el DACL del
  volumen raíz se persiste en `reserved[16..20]` del superblock en vez de
  insertar una entrada falsa `\`. Test
  `neofs_v2_security_keeps_directory_root`.

- **`mmap` asigna una base real (#763).** `sys_mmap` ya no devuelve 0: el
  scheduler asigna la primera VA libre de la ventana de 32 MB
  (`Eprocess::mmap_add`), redondea `len` a página y responde `ENOMEM` si la
  ventana se agota o el rango se solapa. `munmap(0)`, direcciones desalineadas o
  regiones inexistentes devuelven `EINVAL`, y `is_user_ptr_valid` ignora
  entradas de base 0. Tests en `mmap_add_assigns_base_inside_window`,
  `mmap_add_rounds_unaligned_len`, `mmap_remove_is_idempotent`,
  `mmap_window_exhaustion`, `mmap_user_ptr_rejects_null` y
  `sys_munmap_rejects_zero_and_unaligned`.

- **Capacidad del buffer en `poll_packet` (#821).** e1000 usa `*out_len` como
  capacidad y descarta con `-EMSGSIZE` las tramas que no caben; el bridge del
  kernel rechaza longitudes mayores que su buffer. Test
  `net_poll_len_respects_capacity`.

- **`mmap` respeta `prot` y aplica NX (#819).** Las páginas anónimas y
  file-backed derivan `WRITABLE` del VMA y llevan NX cuando la CPU lo soporta;
  un mapping `PROT_READ` ya no es escribible. Test
  `mmap_page_flags_follow_prot`.

- **Cota del buffer de recepción UDP (#818).** `udp_dispatch` limita cada
  socket a `UDP_RECV_BUF` (16 KiB); un flood remoto ya no puede agotar el heap
  del kernel. Test `net_udp_recv_buffer_capped`.

- **Referencias en duplicación/herencia de handles (#815).** `HandleEntry::duplicate`
  adquiere la referencia Ob y del extremo de pipe; `dup2` y la herencia de
  stdio del hijo la usan, y `close` libera ambos. Cerrar un fd ya no invalida
  el duplicado ni libera el pipe que el hijo sigue usando.

- **Bypass de ACL del padre con `/` o ruta relativa (#816).** `FileCreate` y
  `mkdir` usan `paths::parent_dir`, que acepta `\` y `/` y resuelve la raíz del
  volumen cuando no hay separador. Antes `C:/…` y `C:x` se saltaban la DACL del
  directorio padre. Probe Ring 3 `[PATHSLASH] PASS`.

- **Ventana de usuario 4–36 MB reservada en el buddy (#761).** El kernel ya no
  puede asignar marcos en el rango identity-mapped accesible desde Ring 3, así
  que ninguna page table, heap o buffer del kernel queda aliasado por userland.
  Guard con contador y panic, test de reserva, walk de todas las page tables y
  probe Ring 3 (`USERWIN`) que escribe 16 KiB en la ventana sin corromper el
  kernel. Documentado en `docs/memory/memory.md`.

- **TCP malformado: panic remoto por `data_offset` fuera del segmento (#814).**
  `parse_tcp_segment` comprobaba `data_offset >= 20` pero no que el offset
  cupiera en el segmento; un paquete de 20–39 B con offset 15 hacía
  `&data[60..]` y panicaba el kernel. Ahora se descarta antes de la slice, con
  tests del parser y de `tcp_dispatch`.

### Changed

- **Baseline de dependencias 48 → 0 (lote 5, #823).** `usermode`/`nxl` pasan a
  `syscall/`; arch inicializa timers/TEB/framebuffer por hooks; las aristas
  ejecutivas restantes se declaran explícitamente en NeoDev (#57/#58/#59).
  `neodev check-deps`: 0 violaciones.

- **Baseline de dependencias 60 → 48 (lote 4, #823).** `AddressSpace` a
  `memory`, `DateTime` y la fuente de timer a `hal`, el lector de benchmark y
  el hook de foreground a `boot`, y `DRIVER_ISO_BASE` a `memory/layout`.

- **Baseline de dependencias 73 → 60 (lote 3, #823).** GPT pasa a
  `fs/vfs/gpt.rs`; los drivers NEM usan constantes locales de modo; MSI
  consulta `pci.nem` por hook; `syscall` descarga drivers y despierta lectores
  por hooks; `PageCache` se re-exporta desde `globals`.

- **Baseline de dependencias 90 → 73 (lote 2, #823).** MSI y virtio usan
  `hal::pci`; AHCI/virtio-blk emiten contadores por hooks `hal::bench` en vez
  de importar `boot_benchmark`. NeoDev actualizado (PR #56) para las rutas de
  `abi_freeze`/`panic_classification`; pin de CI a `224bd4a`.

- **Baseline de dependencias 141 → 90 (lote 1, #823).** `abi_freeze` pasa a
  `boot/`, `panic_classification` a `arch/x64/idt/`, los tests de la puerta
  admin a `syscall/tests`, `MODE_DIR` a constantes locales y los helpers TSC a
  `hal`. `neodev check-deps`: 90 entradas, sin violaciones nuevas.

- **Primer lote del baseline de dependencias (#823).** `arch` deja de importar
  `globals`/VFS: el loader de páginas `mmap` file-backed vive en
  `fs/vfs/mmap.rs` y `boot` lo registra con `paging::set_mmap_file_loader`.
  Baseline 143 → 141; orden de reducción documentado en
  `docs/architecture/repository.md`.

- **Tabla de permisos de syscalls sin campos muertos (#822).** `caps`/`ring_min`
  nunca se evaluaban; se eliminan para no aparentar defensas inexistentes. La
  única puerta adicional sigue siendo `admin`.

- **Documentación sincronizada (#820) y modelo de seguridad NEM (#824).**
  README/docs/AGENTS reflejan v0.55.0 y 1.080 tests; se corrige el estado de
  #767; `scripts/check-version.sh` vigila la deriva en CI; overview y NEM spec
  describen las capacidades como aislamiento de fallos, no sandbox, con el
  roadmap Ring 3/IOMMU.

## v0.55.0 — 2026-11-25

### Security

- **Cierre del arco de identidad (#38/#65/#67).** `SessionUnlock` (59)
  re-autentica la contraseña de la sesión y la devuelve a `Active` conservando
  el token. El spawn dentro de una sesión exige ser su creador, administrador o
  tener `SE_IMPERSONATE_PRIVILEGE`. `who.nxe` enumera `\Session` con
  `SessionInfo` y `logoff.nxe` cierra la sesión del shell (que termina al quedar
  su token invalidado). `RUNAS /user:<cuenta> <comando>` ejecuta un `.NXE` con
  argumentos en la sesión autenticada; sin comando abre un shell.

## v0.54.0 — 2026-11-25

### Security

- **Sesiones de login y elevación (#37/#39/#40/#67).** `SessionManager` con
  objetos `\Session\{id}` (`ObType::Session`, estados Active/Locked/LoggedOff),
  autenticación de contraseñas SAM (`SHA-256(salt || password)`) y tokens ligados
  a la sesión: `ObSetInfo(SessionLogon/Lock/Logoff)`, `ObInfoClass::SessionInfo`
  (52). `SeAccessCheck` deniega tokens de una sesión cerrada. `ObCreate(Process)`
  bit 33 + fd de sesión en los bits 40..47 lanza un proceso con la identidad
  autenticada; `neologon.nxe` implementa `LOGON` (cualquier cuenta) y `RUNAS`
  (solo administradores), que abren un shell en la nueva sesión. Credenciales de
  desarrollo: `amartinper`/`neodos` (no admin, `-1001`) y
  `Administrator`/`neodos`; SAM sigue siendo RAM-only.

## v0.53.0 — 2026-11-18

### Security

- **Identidad no privilegiada real (#767/#768).** SIDs canónicos de
  `Users` (`S-1-5-32-545`) y `Administrators` (`S-1-5-32-544`); SYSTEM
  (`S-1-5-18`) y Administrator (`-500`) separados. `Token::from_sam` emite el
  token desde SAM con grupos; NeoInit lanza el shell como la cuenta no-admin
  `NeoDOS` mediante el flag de identidad de `ObCreate(Process)`, mientras
  servicios/NeoInit siguen SYSTEM. `TokenInfo` expone SID/grupos/sesión y los
  perfiles reciben DACL de propietario. La elevación (`runas`/login) queda en
  fase 2 (#37/#39/#40).

- **`dir` muestra el owner NT.** `ObInfoClass::FileSecurity` (50) devuelve
  `security_id`, owner y group SID; `coredir` consulta cada entrada y añade la
  columna `OWNER` (por ejemplo `S-1-5-18`). Las entradas con `security_id = 0`
  reportan el owner del descriptor por defecto. La estructura es aditiva y no
  cambia `ObEnumEntry`.

- **Atomicidad de autorización y mutación en Cm (#787).** La ruta, la DACL y la
  mutación se ejecutan bajo el mismo `CM_MANAGER`; se elimina la ventana en la
  que una celda podía borrarse y reutilizarse entre autorizar y escribir. Las
  variantes internas `cm_*_as(token, ...)` permiten probar SYSTEM,
  Administrators y usuario. Tests de mutación permitida/denegada, reutilización
  de celda y `native_id` obsoleto; el harness es secuencial y no reproduce SMP.

- **DACL NT por fichero en NeoFS (#42/#43).** `DirEntryV2` guarda un
  `security_id` en el padding (sin cambiar el tamaño de 128 bytes) que referencia
  una tabla persistente de `SecurityDescriptor` (owner, group y DACL con ACEs).
  `SeAccessCheck` se aplica en `ObOpen`, lectura/escritura, creación, borrado,
  renombrado y recorrido de directorios; los handles conservan el acceso
  concedido. Las entradas antiguas (`security_id = 0`) usan un descriptor por
  defecto: Everyone lee/ejecuta y solo SYSTEM/Administrators escriben. No se
  usan bits rwx de estilo UNIX. La prueba de aislamiento Ring 3 ya es posible
  con la identidad no privilegiada de #767.

- **Autorización real del almacén de confianza.** Las mutaciones del Registry
  sobre `\Registry\Machine\Software\NeoDOS\Trust` pasan por una DACL en Cm
  (`cm/security.rs`): `Everyone` puede leer las CAs públicas; crear, escribir o
  borrar exige administrador. También se protege el borrado de un ancestro
  (borrado recursivo). Los rechazos devuelven `EPERM`. La aplicación
  end-to-end sigue dependiendo de identidades no privilegiadas (#767) y de ACLs
  de VFS (#42/#43).

- **Límite y revalidación del almacén de CAs.** `MAX_CERTIFICATE_DER` (8 KiB) se
  aplica al importar y al leer; la consulta tipada del Registry detecta tipo
  incorrecto, truncamiento y valores sobredimensionados. `anchor_report(now)`
  vuelve a validar DER, huella SHA-256, `basicConstraints`, `keyUsage.keyCertSign`
  y fechas, omite las entradas inválidas y las reporta. `certctl status` muestra
  las ignoradas; `repair` solo limpia corrupción estructural.

- **Validación de anclas en TLS.** `verify_chain` exige que la raíz sea CA, tenga
  `keyCertSign` y esté dentro de validez; `pathLenConstraint` se parsea como
  entero real y el DER debe consumirse completo (sin bytes trailing).

- **PKI X.509 determinista en tests.** Los tests host generan los certificados
  en runtime con OpenSSL y fechas fijas (`tools/x509-fixtures`); no se commitea
  ningún certificado y un fallo de generación nunca se convierte en un test
  omitido. Cubre RSA PKCS#1/PSS, ECDSA P-256/P-384, CA sin `keyUsage`,
  `pathLen` 0/1/300, caducados, no-CA, hostname y cadena incorrecta.

- **SID `Everyone`.** `sid_world()` (`S-1-1-0`) para DACLs de solo lectura.

### Added

- **Importación de CAs de terceros.** `certctl import|list|show|remove|status|
  repair` guarda CAs en `\Registry\Machine\Software\NeoDOS\Trust\UserCAs\<sha256>`
  (una clave por certificado; el árbol vive en un hive `SOFTWARE` propio,
  `C:\NeoDOS\System\config\SOFTWARE.hiv`) y TLS confía en la unión con el
  bundle de la imagen. Acepta PEM (varios por fichero; ignora bloques de clave) y DER,
  valida `basicConstraints.cA`/`keyUsage.keyCertSign`/validez, deduplica por
  SHA-256 y **rechaza certificados de servidor**. Borrar una CA importada no
  toca las raíces del sistema. Detalles en `docs/security/trust-store.md`.

- **Trust store versionado y frescura (D8).** El bundle lleva cabecera
  (`NDTB` + versión + fecha de build + número de certificados); un bundle
  truncado o editado se rechaza en vez de confiar en un subconjunto. `neocurl`
  avisa si el bundle está fechado en el futuro o tiene más de dos años (aviso,
  no fallo).

- **NeoCfg · Certificados.** Nuevo módulo en la lista principal: muestra las
  anclas del sistema (solo lectura, con su recuento), lista las CAs de usuario
  con detalle (sujeto, emisor, validez, huella) y permite importar desde un
  fichero (PEM/DER) o eliminar solo las importadas, con confirmación. Consume
  el trust store a través de `CfgPlatform::certificates()`; claves nuevas en
  `data/locale/{en-US,es-ES,ca-ES}/neocfg.toml` (`i18n_keys.rs` y
  `libneodos/src/i18n_keymap.rs` regenerados).

- **System trust store (D8).** La imagen incluye un bundle DER concatenado en
  `\NeoDOS\System\config\roots.der`, empaquetado por NeoDev desde el store de
  la máquina anfitriona (`NEODOS_TRUST_BUNDLE` lo sustituye). `libnet` lo lee
  y lo trocea con `libtls::der::split_certificates`; `neocurl https://…`
  funciona sin `--ca` y falla cerrado si no hay anclas.

### Fixed

- **Escritura con dos ficheros abiertos en el mismo directorio (#753).** La
  entrada cacheada de un fichero guardaba la raíz del B-tree del directorio en
  el momento del `lookup`. Si otro fichero del mismo directorio crecía el árbol
  después, la segunda escritura insertaba contra una raíz obsoleta y fallaba con
  `IOError`. `write` usa ahora la raíz actual del directorio padre. Cubierto por
  `neofs_v2_chunked_write_in_multi_entry_dir` y
  `neofs_v2_no_shared_blocks_between_files`.

- **TUI en blanco: EFAULT en las escrituras de `console.nxl`.** Las envolturas
  de syscall de los NXL (`libconsole-nxl`, `libneodos-nxl`, `libnet-nxl`)
  dejaban que el compilador asignara los argumentos a `rbx`/`rcx`/`rdx`/`r8`,
  que el propio bloque escribía: `mov eax, 20` podía borrar `buf` (asignado a
  `rax`) y el kernel recibía un puntero basura, devolviendo EFAULT. Ahora se
  copian primero a registros declarados como clobbered y solo después al ABI.
  `neocfg` (y cualquier TUI que escriba por `console.nxl`) vuelve a dibujar.

- **Escritura inline parcial (#755).** `file_write` copiaba `new_size` bytes
  desde un buffer de otra longitud y hacía panic en Ring 0 con cualquier append
  o sobrescritura parcial de un fichero de hasta 16 B. Ahora preserva el prefijo
  no sobrescrito, rellena los huecos con ceros y conserva el contenido al pasar
  de inline a extents.

- **Carga de imágenes ELF fuera del slot (#762).** `elf::load_elf` ahora recibe
  una `LoadRegion` obligatoria y valida todos los `PT_LOAD` (dirección dentro de
  la región, sin solapes, `filesz <= memsz`) **antes** de copiar nada. La ruta de
  producción de procesos y la de NXL pasaban `addr_space = None`, así que un
  `.NXE`/`.nxl` con un `p_vaddr` arbitrario escribía en memoria del kernel; las
  relocalizaciones `R_X86_64_RELATIVE` también comprueban que su destino cae en
  un segmento de la propia imagen. Nuevos tests cubren el rechazo, que el slot
  se libera y que los binarios reales de `userbin/` siguen cargando.

- **Escrituras de fichero en varios trozos (#748, #751).** `file_write` leía el
  prefijo no sobrescrito con el LBA de bloques en vez de sectores: cualquier
  fichero escrito en más de un `sys_write` guardaba basura con el tamaño
  correcto (era el `--ca` con `malformed DER`).

- **Corrupción de ficheros escritos en varios trozos (#753).** Dos causas
  encadenadas: (1) un directorio sin árbol propio (`extent_lba == 0`, como
  `\Users`, `\Program Files` o `\ProgramData` en las imágenes) heredaba la
  raíz del directorio padre, así que crear una entrada dentro insertaba en el
  árbol del padre y dejaba a ambos apuntando al mismo árbol: las entradas se
  duplicaban, un bloque liberado por uno rompía al otro y, en cascada, los datos
  de un fichero acababan siendo un nodo del B-tree; (2) los datos se quedaban
  sucios en el page cache mientras el superbloque ya publicaba el nuevo extent,
  de modo que si la página se descartaba el fichero conservaba el tamaño pero
  apuntaba al contenido anterior del bloque. Un directorio vacío tiene ahora
  raíz vacía y `file_write` escribe los bloques al dispositivo antes de
  publicarlos. `FreeList::free` ignora un rango ya libre (ningún bloque se
  entrega dos veces) y al montar se reconstruye la free list si la persistida
  da por libre un bloque que el árbol referencia.

- **Caché de páginas al liberar bloques COW (#754).** Un bloque liberado
  conservaba su página cacheada; una entrada sucia podía volcarse después,
  encima de los datos del fichero que lo reutilizara.

- **Rutas legacy con doble separador (#750)** y **test del heap-break desde
  hilos de kernel (#752).**

### Changed

- **ABI de `console.nxl` declarado una sola vez (#594).** `libconsole-nxl` y
  `libneodos::console` mantenían copias byte a byte de `ConsoleAbiTable`; ahora
  ambas usan el crate `libconsole-abi` y el consumidor rechaza una tabla con
  versión desconocida en vez de llamar punteros desplazados. `libneotui` deja
  de reimplementar la barra de progreso (solo la usaba su propio test): color,
  borrado de pantalla y progreso van por `console.nxl` a través del seam
  `Console`. La consolidación de la entrada/`readline` queda para #571.

## v0.52 — 2026-11-17

### Added

- **Per-user profiles (#400).** `security::profile` creates
  `C:\Users\<usuario>\{Desktop,Documents,Downloads,AppData\{Local,Roaming}}`
  for every SAM account at boot (idempotent, NT name rules, `SYSTEM` excluded)
  and records `ProfilePath`/`OwnerSid`/`Username` under
  `\Registry\Machine\Software\NeoDOS\Profiles\<usuario>` so the filesystem
  ACL work (Phase 3) has the owner binding it needs. Enforcement itself is
  still pending: `DirEntryV2` carries no owner SID yet.

- **TLS failures say why.** `TlsError::as_str()` and
  `TlsError::Certificate(X509Error)` keep the exact reason (bad signature,
  issuer is not a CA, path length, unsupported algorithm) instead of
  collapsing everything into `NotTrusted`, and `neocurl` prints it after the
  failure via `libnet::http_transport::last_tls_error()`.

- **SHA-384 and ECDSA P-384.** `libcrypto` gained the SHA-512 core with the
  SHA-384 initial values and a verifier parameterised over the NIST curves,
  and `libtls` accepts `ecdsa-with-SHA384` chains and the
  `ecdsa_secp384r1_sha384` `CertificateVerify` scheme. Public CAs sign their
  intermediates this way (`data.iana.org`: leaf → WE1 → GTS Root R4), which
  previously failed as `UnsupportedAlgorithm`. Verified against the live
  `tzdb-2026f.tar.lz` download anchored at GTS Root R4.

- **HTTP/1.1 client + HTTPS (NeoHTTP, #712).** `libhttp` (offline core, framing
  and `execute`) plus `libnet::TcpTransport`/`HttpsTransport`, the `neocurl` CLI
  and an in-guest acceptance runner (`httptest`) with a host orchestrator
  (`tools/http-e2e`). Bulk downloads are reliable: ARP entries expire on
  wall-clock time and are refreshed from received frames, TCP never drops an ACK
  silently, receive-window updates are pushed when the app drains, FINs are
  consumed only in order and RSTs close the connection (#721).

- **TLS 1.3 stack.** `libcrypto` (SHA-256, HMAC/HKDF, ChaCha20-Poly1305,
  X25519, RSA PKCS#1/PSS and ECDSA P-256 verification, with RFC/NIST and
  OpenSSL vectors), `libtls` (TLS 1.3 client with X.509
  chain/hostname/validity checks, SNI and ALPN) and `neocurl --ca FILE
  https://…`. Server authentication is mandatory; there is no insecure mode.

- **Trusted clock and Ring 3 CSPRNG.** `libclock` turns the RTC plus
  `Services\Ntpd\Status` into a fail-closed `Clock`; `\Device\Random` exposes a
  ChaCha20 DRBG seeded from RDSEED/RDRAND through `ObInfoClass::Random=48`/
  `RandomCaps=49`. A TTL-aware DNS cache (`libdns::AnswerCache`) completes the
  prerequisites.

- **GitHub Actions CI (`.github/workflows/ci.yml`).** Compile-oriented: builds the
  kernel with a pinned nightly, runs `neodev check-deps` (rule 12) and
  `scripts/check-skills.sh`. It never publishes artifacts, builds images or boots
  VMs. `neodev` is installed from a pinned NeoDev revision — upstream has no
  releases yet, tracked in NeoDev#37.

- **`scripts/check-skills.sh`: keep `skills/*/SKILL.md` in sync with docs/code
  (#605).** Lightweight drift guard that fails when a skill cites a missing
  `scripts/<name>`, an obsolete heuristic (e.g. `RAX >= 77`, Registry RAX
  67-76), the removed `TestSpec`/`TestResult` harness or `nem_driver!` macro, or
  a stale path (`src/vfs/`, `src/slab.rs`, `src/handle.rs`,
  `src/work_queue.rs`). References that intentionally document a token as
  obsolete are allow-listed per file. Wired into the release, review and
  documentation checklists and the commit workflow.

- **NXL v2: relocatable PIE libraries with symbol resolution (#601, #586).**
  NXL shared libraries can be built position-independent (`ET_DYN`) and load
  into any free slot: the loader applies `R_X86_64_RELATIVE` relocations and
  reports the `.export_table` address. Only the core `libneodos.nxl` (`fs.nxl`,
  the syscall gateway) stays a fixed-base legacy library. The loader also builds
  a symbol registry from each library's `.dynsym` and resolves
  `R_X86_64_64` / `GLOB_DAT` / `JUMP_SLOT`, enabling NXL→NXL imports
  (`libarith-nxl` imports `math_add`). `libmath-nxl`, `libconsole-nxl` and
  `libnet-nxl` are now PIE. Includes uniform version-first export tables (core
  `AbiTable` v7 → v8), a 256 KB slot size cap with fail-closed rejection (#584),
  a compile-time AbiTable layout freeze (#585) and NXL contract tests.

- **Units service in `math.nxl` + `libmath` client (#590).** `math.nxl` (v3)
  exports `kib_to_bytes`, `bytes_to_kib`, `scale_size`, `format_size` and
  `format_size_compact`; the new `libmath` crate is the userland client.
  `neomem`, `drives` and `neotop` now format sizes through the shared service.

- **Userland NXL path resolution via the Registry (#73).** `libmath`, `libnet`
  and `console` resolve their path through
  `\Registry\Machine\System\CurrentControlSet\Control\Library\<name>` (REG_SZ,
  `KnownDlls`-style) with a `C:\System\Libraries\<name>.nxl` fallback; defaults
  are created by `cm::init::ensure_boot_defaults`. The kernel boot-loads only
  `fs.nxl`; `math`/`console`/`net`/`libarith` are userland libraries loaded on
  demand.

- **`libneodos::registry::RegistryKey` (CM-LIB, #73).** RAII Registry client
  (`open` / `create_tree` / `query_dword` / `query_string` / `set_dword` /
  `set_string` / `delete_key` / `delete_value` / `query_multi_string` / `flush`,
  plus `RegistryError`). `libnet::config`, `libnet::dns`, `libneodos::keyboard`
  and `libneodos::i18n` now use it, removing the ad-hoc `[type][len][data]`
  parsers and the duplicated Registry path/value strings (#588).

- **`libneodiag` — table/column padding (#590).** Pure, host-testable
  `pad_width` / `pad_left` / `pad_right`; `ps` and `neotop` use it.

- **`libneoutil` — path/text utilities (#589).** Pure, host-testable
  `to_ob_path` / `to_ob_path_bytes` / `nul_str` / `parse_u32` /
  `split_first_token` / `errno_str`, plus `libneodos::path::normalize_path` for
  cwd resolution. 15 tools migrated off their duplicated `to_ob_path` and 6 off
  `normalize_path`.

- **Shared date/time formatting in `libntp` (#590).** `format_date` /
  `format_time` / `format_datetime`; `datetime` and `ipconfig` use them.

- **Security: `ObType::Session` + built-in SAM accounts (USR-P1a, #19).** Added
  `ObType::Session = 19` — `ob_create`/`ob_destroy` now accept it and create a
  `Session` object in the namespace. Added the built-in account-domain SIDs
  (`sid_builtin_administrator()` = `S-1-5-21-0-0-0-500`, `sid_builtin_guest()` =
  `S-1-5-21-0-0-0-501`, `sid_builtin_system()` = `S-1-5-18`) plus a
  `WELL_KNOWN_SIDS` (`SeWellKnownSids`) table and `well_known_sid(name)`.
  `SamDatabase::with_builtins()` seeds `Administrator` (enabled, admin), `Guest`
  (disabled) and `SYSTEM` (admin); `init_security()` (Phase 2.77) creates the
  global `SAM_DB`. Session tokens and the `\Session\{id}` manager are USR-P2.
  5 new tests.

- **Security: `Token` integrity level + creation time (USR-P1b, #20).** Added the
  `IntegrityLevel` enum (`Untrusted`/`Low`/`Medium`/`High`/`System`) and the
  `Token.integrity_level` + `Token.creation_time` (TSC ticks) fields. Admin
  tokens default to `System`, standard users to `Medium`; `inherit_from` keeps
  the parent's level with a fresh timestamp. Integrity enforcement in
  `SeAccessCheck` is USR-P5a. Also added a focused test for the `ob_create` type
  map (covers the `ObType::Session` acceptance from #19). 3 new tests.

### Changed

- **Image tree moved to `\NeoDOS` (#398).** System binaries live in
  `\NeoDOS\System` (`\Tools` for the rest, until multi-block directories
  land), libraries in `\NeoDOS\Libraries`, hives in `\NeoDOS\System\config`,
  keyboard/localization/drivers under `\NeoDOS\System\…`, and the image now
  ships `\Program Files`, `\ProgramData` and `\Users`. Locations live in
  `neodos-kernel/src/paths.rs` / `libneodos::paths`, and the VFS resolves the
  canonical spelling of a legacy path first so old literals keep working
  while they are migrated.

- **AGENTS.md slimmed down; long agent policies moved to their homes.**
  The Mandatory Scheduler Change Validation Policy now lives in
  `skills/scheduler/SKILL.md` and the Proactive Capability Discovery workflow in
  `docs/development/capability-discovery.md` (indexed in `docs/README.md`); the
  GitHub workflow section was de-duplicated. AGENTS.md keeps the permanent rules
  and short pointers only.

- **`drivers/` no longer depends on `fs::vfs` (rule 12).** The
  `neodos07_mount_manager_consistent` test moved to `fs/vfs/mount.rs`
  (`vfs_mount_manager_consistent`), so `neodev check-deps` is green again without
  growing `check-deps-baseline.txt`.

### Fixed

- **`neocurl` lost its heap mid-handshake.** The userland allocator was a
  plain `sbrk` bump allocator with a no-op `dealloc`, so every temporary
  buffer was lost for good; public-key verification (thousands of small
  big-integer allocations) exhausted the 2 MiB heap. Freed blocks now go to
  size-class free lists, and every block in a class has the class capacity.

- **`ntpd` stepped the clock to 2055.** A transient failure of the first
  `\Global\Info\DateTime` read became `t1 = 0`, so the offset against a
  real server looked like ~28 years (delay ~57 years) and was applied
  verbatim. `libntp::clock_step` detects an unset RTC and sets the time from
  the server instead, rejects unusable round trips and refuses results
  outside 2020–2100. The status printers also dropped the leading digit of
  every timestamp.

- **Kernel panic writing into a fresh heap page.** Heap and mmap slots live
  inside the identity-mapped USER window, and the user-memory validators
  tested the window first and reported "always present", so the kernel wrote
  into a demand-paged page that was not mapped yet (`Ring 0 #PF`). Heap and
  mmap are now checked first, so a non-resident page yields `EFAULT`;
  `libnet` faults its receive buffers in before calling `SocketRecv`.

- **Boot-time `PAGE_TABLE_CORRUPTION` from the buddy bitmap (#714).** The bitmap
  was sized from `phys_max`, which includes the multi-TiB PCIe ECAM window, so a
  512 MB guest allocated a 32 MB bitmap and placed it at the end of the highest
  clean segment. When firmware left a large unfragmented region (e.g. the disk
  image carried no `neodos.fs`), the zero-fill swept over UEFI page-table pages
  and read-only W^X RAM, faulting on write at `0x1f403000` (the PDPT page) and
  panicking as `PAGE_TABLE_CORRUPTION` before the Object Manager came up. The
  bitmap is now sized from the highest usable address (~16 KB for 512 MB),
  placed only in pages the active page tables map writable, and every frame
  backing the live firmware page tables or mapped read-only is reserved until
  the kernel installs its own tables. Post-init reservations now rebuild the
  buddy free lists (they previously only flipped bitmap bits, so reserved
  frames were still handed out), and `free_frames` now clears the used bit
  instead of setting it. Adds `memory_bitmap_sized_by_usable`,
  `buddy_reserve_after_init_takes_effect` and `buddy_free_clears_bitmap`.

- **`check-deps` violation in the page-cache tests (#715).**
  `buffer/page_cache/tests.rs` imported `fs::fsck::TestBlockDevice`, creating a
  forbidden `buffer -> fs` edge that made `neodev check-deps` fail on `develop`.
  The test now defines its own in-memory device, reusing the `BlockDevice`
  trait already imported by the parent module (and `IrpId` is a `u32` alias, so
  no new `drivers`/`irp` edge either).

- **IRQ-reentrant graphical-console lock caused a system-wide freeze after
  network init.** The BSP timer IRQ renders the blinking cursor via
  `console::cursor_timer_tick` → `draw_cursor`, which took the
  `graphics::RENDERER` `spin::Mutex` with a blocking `lock()`. A thread that held
  the lock (e.g. `scroll()` during the burst of console writes from
  `netd`/`dhcpd`/`ntpd` while the shell has cursor blink enabled) could be
  interrupted by the timer; the handler then spun forever on the same CPU with
  interrupts disabled, wedging the BSP. In VirtualBox the shell stopped echoing
  input and the cursor stopped advancing right after the network services
  finished starting; a second CPU was then observed spinning in `font::draw_char`
  (QEMU `-d int`). Fixed by using `try_lock` in the cursor path and adding a
  lock-free glyph blit helper, with a regression test that deadlocks pre-fix.

- **IRQ lock-safety hardening (INV-3 / Rule 3.5.1).** Every `graphics::RENDERER`
  acquisition now goes through `graphics::with_renderer`, which disables
  interrupts for the critical section; this also covers the keyboard
  `Alt+F1..F8` VT-switch path (`redraw_from_shadow`), not just the timer cursor
  blink (which keeps `try_lock`). The IRP pool lock (`irp::IRP_POOL.inner`) is
  acquired IRQ-safe too, so the timer DPC completion path cannot deadlock
  against a driver holding it. The rule — no IRQ handler may block on a lock
  that interruptible code on the same CPU can hold — is codified in
  `docs/architecture/source-of-truth.md` and the review checklist.

- **AP bring-up triple fault ("AP-bringup layout cliff", #522).** The AP
  trampoline enabled long mode (`EFER.LME`) but not no-execute (`EFER.NXE`).
  With NXE clear, bit 63 of a leaf PTE is reserved, so the first AP access
  through such a page raised `#PF(RSVD)` → `#DF` → triple fault (with `-no-reboot`,
  QEMU exits and the VM never boots). Whether the AP stack landed on an NX leaf
  depended on frame-allocation order, so a small kernel change could kill every
  AP. Fixed by enabling `LME | NXE` before paging is enabled.

- **`neotop` i18n: oversized i18n `.bss` spilled into the process stack (#576).**
  The i18n table pool plus its three load scratch buffers totalled ~203 KiB of
  static `.bss` (`(MAX_TABLES + 3) * MAX_FILE`). `neotop`'s large stack buffers
  (an ~11 KiB `proc_buf`) pushed its `.bss` past `MAX_BIN_SIZE` (192 KiB) into
  the process stack region, so the stack silently clobbered `NLT_COUNT` and every
  `tr_id!` fell back to the `#<id>` marker — while `neotop --help`, which exits
  before allocating those buffers, stayed translated. `MAX_FILE` is reduced from
  18 KiB to 8 KiB (the largest shipped NLT is ~1 KiB), bringing the per-binary
  `.bss` well under `MAX_BIN_SIZE`. Verified in VirtualBox: `neotop` renders
  `NeoTOP 0.2 - Monitor del Sistema`, `PROCESO`, `HILO`, `ESTADO`, … in Spanish.

- **`MemoryStats.total_pages` derived from managed frames (#611).** It was
  computed from `phys_max` (including high MMIO regions), so it was inconsistent
  with `free_pages`/`used_pages`; it now counts the managed region frames.

- **`nslookup` toolchain (#618).** It pinned `nightly-2024-09-15`, which cannot
  compile the current `libneodos` (E0658); aligned with the project nightly.

- **`neomem` memory ABI drift (#591).** `neomem` declared a private 13-field
  `MemInfo` that no longer matched the kernel's 15-field `MemoryStats` (120 B),
  so it printed misaligned garbage. It now queries directly into
  `libneodos::syscall::MemInfo`.

- **Security: NT-correct `SeAccessCheck` — empty DACL, group SIDs, SACL audit
  (#22).** `se_access_check` now **denies all access on an empty DACL** (present,
  zero ACEs) while keeping **NULL DACL / absent descriptor = full access**, and
  matches ACEs against the caller's primary SID **and group SIDs**
  (`token.groups`), not only the primary SID. Deny-first ordering is preserved.
  Added a SACL (`SecurityDescriptor::sacl`, `ACE_TYPE_SYSTEM_AUDIT`) and a global
  audit switch (`set_auditing` / `se_audit`) that emits audit records for matching
  audit ACEs without affecting the access decision. 7 new tests
  (`se_empty_dacl_denies`, `se_null_dacl_allows`, `se_absent_sd_allows`,
  `se_group_sid_allow`, `se_group_sid_deny_wins`, `se_audit_absent_sacl_is_noop`,
  `se_acl_sacl_present`); kernel suite now 868/868.

## v0.51.5 — 2026-10-09

### Added

- **Filesystem: lazy free-list persistence + dirty flags (~29% faster metadata
  writes).** The free list is now persisted only at format time; on every
  `save_sb` it is **invalidated** (`freelist_lba = 0`, no ~4 KB node write) and
  its chain blocks are returned to the list. Mount **reconstructs** it from the
  current directory B-tree **and every snapshot's tree** plus the snapshot-table
  node (snapshot-aware), so no block referenced by a snapshot is freed. `FreeList`
  tracks a `dirty` flag and the snapshot table a `snapshot_dirty` flag (rewritten
  in place only when changed). Measured with `neofs_v2_metadata_bench` (200×
  create+write+remove, best of 5): **415.4M → 294.9M TSC (~29%)**. Tests updated
  for the lazy semantics (`neofs_v2_freelist_survives_remount`,
  `neofs_v2_freelist_recovers_without_persisted_list`); the multi-node chain test
  was removed (chaining is no longer used at runtime).

- **Filesystem: NeoFS v2 per-file snapshot extraction (#569).** New
  `SNAPSHOT EXTRACT <id> <src> <dst>` (syscall RAX 48 op `5=EXTRACT`) copies a
  file as it was in a snapshot to the live tree, without rolling back the whole
  volume — the "Previous Versions" style recovery. `NeoDosFsV2::snapshot_extract`
  resolves `src` in the snapshot's B-tree, reads it (inline/extents) and writes
  `dst`. `remove_file`/`remove_dir` now route replaced extents through COW
  garbage so blocks referenced by a snapshot are retained. New Ring 3 command
  `snapshot.nxe` (`LIST/CREATE/RESTORE/DELETE/PURGE/EXTRACT`) + `libneodos`
  wrappers. Tests: `neofs_v2_snapshot_extract_file` (inline + extent, delete
  recovery, remount), `syscall_ob_snapshot_extract` (real `C:`). Docs updated.

- **Filesystem: NeoFS v2 snapshot generations + per-snapshot delete (#16).**
  Each snapshot now carries a monotonic **generation** (used as its stable id:
  never reused across deletes or ring eviction) and the table persists it
  (type-4 entry 16 → 24 bytes). New `SnapshotTable::delete(id)` exposed as
  `sys_ob_snapshot` op `4=DELETE` (RAX 48) and `FileSystem::snapshot_delete`.
  Ring buffer (64), create/restore/list/purge and persistence (#554) unchanged.
  Tests: `snapshot_generation_monotonic_and_delete`,
  `neofs_v2_snapshot_delete_persists`, `syscall_ob_snapshot_delete`.
  `docs/filesystem/neofs-v2.md` updated.

- **Filesystem: size-aware B-tree node capacity (#396).** B-tree nodes now
  split, merge and detect underflow by **serialized byte size** instead of a
  fixed entry count (`MAX_ENTRIES = 200`). With 128-byte directory entries a
  leaf only holds ~28, so the old count-based split let `serialize` silently
  truncate a node (declared count > written entries) and corrupted wide-value
  directories. New helpers `node_fits`/`node_underfull`/`split_index`; merges
  are skipped when the combined node would not fit. Tests:
  `btree_wide_values_multileaf` (60×128 B) and
  `neofs_v2_dir_60_entries_multileaf` (create/lookup/readdir + remount).

- **Memory/FS: page-cache flush is device-scoped (#560).** `flush`,
  `flush_inode` and `flush_batch` take a `dev_tag` and only write pages owned by
  that device; `flush_cache_if_needed` now flushes every present device
  separately, and eviction never writes another device's dirty page to the
  wrong `dev`. Test: `page_cache_flush_is_device_scoped`.

- **Filesystem: O(1)-overhead COW garbage tracking (#559).** B-tree
  `insert`/`delete` gained `insert_tracked`/`delete_tracked` variants that report
  the LBAs of the nodes COW replaces (including collapsed roots and borrowed/
  merged siblings). `NeoDosFsV2` now uses them instead of walking the whole
  directory tree twice per mutation, so #553's reclamation no longer costs O(n)
  node reads per write.

- **Filesystem: NeoFS v2 COW reclamation (#553).** B-tree node blocks and file
  data extents replaced by copy-on-write are now tracked as garbage and
  returned to the free list on `save_sb`. Reclamation is only performed when
  the snapshot table is empty (a snapshot may still reference old roots/data);
  with snapshots present the garbage is retained and released by
  `snapshot_purge`. Tests: `neofs_v2_cow_reclaims_garbage` and
  `neofs_v2_cow_garbage_gated_by_snapshots`.

- **Memory/FS: device-scoped page cache (`#552`).** `CacheSlot` now records the
  owning device (`dev_tag`) and every lookup validates it, so two block devices
  whose LBA ranges overlap no longer return each other's cached pages. The tag
  is threaded through `IoStack` and the NeoFS file I/O path, and a new
  `PageCache::invalidate_device()` drops the pages of a device whose index is
  reused after removal. `register_test_device` now uses it instead of clearing
  the whole cache.

- **Filesystem: NeoFS v2 snapshot table persistence (#554).** The snapshot
  table is now serialized to a type-4 node on every `save_sb` and its LBA stored
  in `SuperblockNE2::snapshot_table_lba`; the previous block is returned to the
  free list and the empty table is represented by `snapshot_table_lba = 0`. On
  mount the table is loaded, so `SNAPSHOT CREATE/RESTORE/LIST/PURGE` survive a
  reboot. Test: `neofs_v2_snapshot_survives_remount`.
  `docs/filesystem/neofs-v2.md` updated.

- **Filesystem: NeoFS v2 free list persistence, best-fit allocation and mount
  recovery (#15).** The free list is now written to disk as a chain of type-3
  nodes whose head LBA lives in `SuperblockNE2::freelist_lba`; every
  `save_sb` re-serializes it and returns the previous chain blocks to the free
  list so no space leaks. On mount the persisted list is loaded and validated,
  and if it is missing, out of range or corrupted the list is reconstructed by
  walking the directory B-tree (nodes, file extents and subdirectories).
  Allocation is now **best-fit** (smallest region that fits, split when
  larger). The B-tree COW allocator draws from this list. The superblock CRC32
  now covers all 512 bytes (with the checksum field zeroed), protecting
  `freelist_lba`. `neodos-kernel/src/fs/neofs/{freelist,neodos_v2,btree/tree}.rs`
  and `docs/filesystem/neofs-v2.md` updated.

- **Scheduler: per-CPU O(1) priority runqueues (`feat/per-cpu-scheduler`).**
  The dispatch fast path no longer performs a global linear scan of all Ready
  threads. Each CPU owns a 4-level priority runqueue (`src/arch/x64/cpu_local.rs`)
  whose `active_bitmap` selects the highest-priority non-empty sub-queue in O(1)
  via `trailing_zeros` (4 × 64 = 256 entries). Enqueue degrades to a lower level
  if a sub-queue is full so a Ready thread is never silently dropped, and entries
  are deduplicated. `read_active_bitmap` is lock-free; the O(CPUs)
  `highest_ready_priority()` guard prevents the fast path from bypassing a
  higher-priority Ready thread (#382). Aging now re-enqueues the boosted thread
  into its owning CPU's queue. The global priority scan remains the fallback.
  A work-stealing overflow counter (`RUNQUEUE_OVERFLOW`) is reported in the boot
  diagnostics. `docs/scheduler/scheduler.md` updated.

- **Network: loopback interface (`127.0.0.0/8`) + local routing (#484/#528).**
  Synthetic `MacAddr::loopback()` (`02:00:00:00:00:01`),
  `Route::{Loopback,OnLink,ViaGateway,Unreachable}` with `nic_route()`, and
  `net/loopback.rs` (`\Device\Loopback`, TX queue + `loopback_pump()` outside
  `NIC_REGISTRY`). UDP/ICMP/TCP send paths route `127/8` through the loopback
  queue without NIC/ARP; `icmp_ping` returns a real RTT. Loopback appears as an
  appended read-only entry in `NicInfo` and in the `ipconfig` "Loopback"
  section. Kernel tests: route, UDP e2e, ping 127/8, TCP segment, 0-NIC.
  `docs/networking/stack.md` updated.

- **Network: per-interface statistics + DHCP options/domain (#373/#532/#533).**
  New `ObInfoClass::NetStats = 28`: per-NIC-slot + loopback RX/TX
  packets/bytes/errors, in `NicInfo` enumeration order;
  `net.nxl::net_iface_stats` and `ipconfig` render per-adapter counters. `dhcpd`
  parses the PRL plus options 58/59/15/28/26/42 with a NAK counter; the Registry
  stores `T1Renew`/`T2Rebind`/`Domain`/`Broadcast`/`NtpServer[3]`/`MTU`;
  `ipconfig` shows domain and renew/rebind datetimes (IDS 1034-1036 en/es/ca).
  `docs/kernel/objects.md` and `docs/networking/userland.md` updated.

- **Network: `ipconfig` arguments, CIDR + divergence warnings (#531/#534).**
  `ipconfig` accepts arguments and a compact per-interface view with `/24`-style
  CIDR, warns when configuration diverges, and retries ping-loopback.

- **Network: DHCP renewal supervisor T1/T2 + DORA restart (#316/#535).**
  Lease-driven renewal supervisor with periodic REQUEST retry (ARP race) and a
  full DORA restart on failure.

- **Network: e1000 multi-instance, probe all NICs (#536/#537).**
  The e1000 NEM driver probes and drives multiple instances (all NICs) instead of
  only the first; a NIC with no Registry entry reports a no-config source rather
  than static.

- **Network: per-NIC DHCP + applier, `SocketBindNic` (#538).**
  Addresses are per NIC (no cross-slot propagation); per-NIC DORA and supervision
  feed a configuration applier. New `ObSetInfoClass::SocketBindNic = 29` pins a
  socket to a NIC for send-interface selection (u32 LE nic id); send honors the
  bound NIC.

- **Network: TCP data path — tick/flush, ACKs, FIN + e2e test (#486/#539).**
  TCP data transfer with tick-driven flush, ACK handling and FIN/orderly close,
  covered by an end-to-end loopback test.

### Changed

- **VFS lock-contention reduction and synchronization hardening (#83, #519).**
  `MOUNT_MANAGER` joins the enforced filesystem lock hierarchy
  (`VFS -> MOUNT_MANAGER -> PAGE_CACHE -> BLOCK_DEVICES`); every production
  `PAGE_CACHE`/`BLOCK_DEVICES` acquisition in the filesystem stack now goes
  through the preempt-disabling, order-checked `with_page_cache`/
  `with_block_devices` helpers; `flush_cache_if_needed` writes back one page per
  lock acquisition (bounded, flag re-armed while dirty) instead of holding both
  locks across a multi-page burst; path resolution no longer allocates under the
  `VFS` lock; and the boot storage probe runs outside the block-device registry
  lock. The global `VFS` and `BLOCK_DEVICES` locks remain (per-drive
  synchronization is future work) and no throughput claim is made. Design,
  baseline and readiness report:
  `docs/investigation/vfs-lock-contention-83-{baseline,report}.md`.

- **#18 / VFS-2.2: trait-based FSCK (`FsckTrait`).** Filesystem integrity
  checking is now a pluggable trait (`check`/`repair`) implemented per
  filesystem, replacing the single NeoFS-only path. `src/fs/fsck/` holds the
  framework plus `ne2.rs` (NeoFS v2, generic B-tree walker + CRC32 + freelist
  rebuild) and `fat32.rs` (FAT32 geometry validation, cross-link and orphan
  detection, orphan repair). Removed the duplicated `drivers/fsck_neodos.rs`
  module and the second CRC32 implementation (#507); the checker now uses the
  shared `fs/crc32.rs`. `FsckStats.repaired` reports the count of fixed issues
  instead of a boolean. Both filesystems are reachable from Ring 3 through
  `ObInfoClass::FsckStatus` / `ObSetInfoClass::FsckRepair` and `fsck.nxe`.

- **#540: reorganize `neodos-kernel/src/drivers` by responsibility.** The
  directory now separates the driver framework from hardware and storage:
  `hw/` (pci, ata, ahci, nvme, virtio_blk, ps2, rtc), `storage/` (block, gpt,
  manager), `virtio/` (bus/transport, moved in from `src/virtio/`), and
  `nem/{loader,runtime,management}/`. VirtIO block-specific ABI moved from
  `virtio/mod.rs` to `hw/virtio_blk.rs`. FAT32 — a `FileSystem` — moved to
  `src/fs/fat32.rs` with its FSCK in `src/fs/fsck/fat32.rs`; the FS-agnostic
  `FsckTrait` now lives in `src/fs/fsck/`. Historical `crate::drivers::<name>`
  paths keep resolving via re-exports in `src/drivers/mod.rs`. No behavior
  change; `check-deps-baseline.txt` refreshed for the moved paths.

- **#541 / P1: consolidate top-level kernel modules.** VFS moved from
  `src/vfs/` into `src/fs/vfs/` (one home with the `FileSystem` trait); the
  NEM *format* parser moved from `src/nem/` to `src/drivers/nem/format.rs`
  (disambiguated from the `drivers/nem` framework); `kbd/` → `input/kbd/`;
  `power/` → `services/power/`; `graphics.rs` + `font.rs` →
  `graphics/{mod,font}.rs`. Historical paths (`crate::vfs`, `crate::nem`,
  `crate::kbd`, `crate::power`, `crate::font`) kept resolving via re-exports
  in `main.rs`; `check-deps-baseline.txt` refreshed. No behavior change.

- **#542 / P2: group root infrastructure and extract `boot/`.** Cross-cutting
  singletons (`cpu`, `handle`, `work_queue`, `globals`, `lock_order`, `trace`,
  `invariants`, `panic_classification`, `abi_freeze`, `boot_benchmark`, `elf`,
  `nxl`, `usermode`) moved to `src/infra/`; `slab.rs` and `allocator.rs` moved
  to `src/memory/`. The ~785-line `rust_start` boot sequence moved from
  `main.rs` to `src/boot/mod.rs::init()`, leaving `main.rs` as a thin
  entrypoint. Historical `crate::<name>` paths kept via re-exports. No behavior
  change.

- **#544 / P4: split monolithic test files; module-layout rule.** Test
  monoliths became directories: `scheduler/tests.rs` (2 670 lines) →
  `scheduler/tests/{scheduling,regressions,mmap,threads,misc}.rs`;
  `net/tests.rs` → `net/tests/{net,dns,socket}.rs`; `syscall/tests.rs` →
  `syscall/tests/{table,sync,path}.rs`; the inline tests of `services/mod.rs`
  moved to `services/tests.rs`. Test count and names unchanged (837).
  `AGENTS.md` gains rule 12 (one directory = one subsystem, downward
  dependencies, `mod.rs`, re-exports during migration).

- **#543 / P3: group NeoFS v2 under `fs/neofs/`.** `neodos_v2`, `neodos_dir`,
  `neodos_io`, `btree`, `freelist` and `snapshot` moved from `fs/` into
  `fs/neofs/`; `crate::fs::<name>` paths kept via re-exports in `fs/mod.rs`.
  `drivers/` deliberately untouched. No behavior change.

### Fixed

- **#519: raw `VFS.lock()`/`MOUNT_MANAGER.lock()` on the unified mount/unmount
  paths.** `vfs_mount_filesystem`/`vfs_unmount_filesystem` bypassed the
  preempt-disable and lock-order guard; they now use `with_vfs` plus the new
  `with_mount_manager`, and update `Vfs.drives[]` and `MountManager` under a
  single `VFS` critical section so a concurrent lookup cannot observe a
  half-mounted drive. Regression tests added for the `MOUNT_MANAGER` lock rank.

- **Filesystem: persist subdirectory B-tree root changes to the parent, and
  re-enable COW reclamation (#563, #553).** `NeoDosFsV2` now tracks each
  directory's parent inode and, when a directory's B-tree root changes,
  re-inserts its `DirEntry` (`extent_lba = new_root`) into the parent tree,
  propagating up to the root (`propagate_dir_root`). Previously the parent kept
  pointing at the replaced root, so subdirectory changes were not persisted and
  freeing the replaced block corrupted `C:` on the second boot. With this fixed,
  COW reclamation (#553) is safe and re-enabled (`reclaim_cow_garbage` frees
  replaced blocks when the snapshot table is empty). Tests:
  `neofs_v2_subdir_persists_across_remount` plus the restored
  `neofs_v2_cow_reclaims_garbage` / `neofs_v2_cow_garbage_gated_by_snapshots`.
  Verified across two consecutive boots on the same image (853/853 each).

- **Scheduler snapshot self-deadlock (BSP freeze before `[PROC_SNAPSHOT]`).**
  `kernel_snapshot_into()` acquired the global `SCHEDULER` spinlock with
  interrupts enabled; a same-CPU timer IRQ then re-entered the non-reentrant
  mutex and self-deadlocked, intermittently hanging the BSP before the shell
  started. The lock is now acquired inside `without_interrupts` for its whole
  hold time. Verified across 8/8 SMP2 boots.

- **#501: NeoInit was left `SUSP` at the bootstrap hand-off; NeoShell never
  started.** `wait_for_process` marked the hand-off target's state via
  `current_kthread_mut()`, which resolves through the per-CPU
  `KPRCB.current_thread`. Since #482 deferred the KPRCB publication to just
  before the Ring-3 `iretq`, that resolver still identified the bootstrap
  thread, so the target stayed `Suspended` and was never scheduled again. The
  target is now marked `Running` by TID via
  `Scheduler::mark_handoff_target_running`; the deferred publication, RSP0
  handling and `iretq` ordering are unchanged. Regression test
  `handoff_target_marked_running_by_tid`. See
  `docs/investigation/issue-501-neoinit-suspend.md`.

- **#491: `ntpd` could not apply the clock (`clock set denied`).** The root
  cause was not a kernel/security/RTC source bug: the disk image packaged a
  stale `rtc.nem` (from the gitignored `data/nem_bin/**` fallback) that
  predates `EVENT_RTC_WRITE` support (#366), so `rtc_bridge::set_datetime`
  never received its read-back ACK. Fixed in the NeoDev image pipeline
  (NeoDOS-Project/NeoDev#21): image generation now builds the NEM drivers
  before packaging them. Added the `ob_set_datetime_rtc_write_acks` kernel
  regression guard. See
  `docs/investigation/issue-491-ntpd-clock-set-denied.md`.

- **#530: e1000 NEM link state + `ipconfig` lease info.** The NEM bridge had no
  link-query slot, so `driver_link_up()` was dead code and the registry stayed
  link-down despite working traffic; the e1000 RX poll path now republishes link
  state via `hst_set_network_link_state` (throttled, one `STATUS.LU` read per 512
  polls). Added the `LeaseObtained` contract and APIPA check; `ipconfig` shows the
  DHCP server, an APIPA mark (`169.254/16`) and lease obtained/expiry dates
  (IDS 1030-1033 en/es/ca).

## v0.51.4 — 2026-10-06

### Fixed

- **#474: SMP2 Ring-0 `INVALID_OPCODE` (`rip=0x148`) — wild `iretq` from a
  non-dispatchable frame.** A user thread interrupted inside a syscall
  (`cs == 0x08`) with `yield_requested` set was published `Ready` by the timer's
  Ring-0 preemption branch with a transient kernel call frame as its saved
  `rsp`. A later `mov rsp,next_rsp; pop 15; iretq` consumed stack data as
  RIP/CS and jumped to a wild address. The branch now defers such threads to
  their syscall-return path via
  `schedule::ring0_publish_is_dispatchable`. Regression test
  `n474_ring0_preempt_only_publishes_dispatchable_frame`. See
  `docs/investigation/issue-474-smp2-ring0-invalid-opcode.md`.

- **#476: syscall KPRCB/RSP ownership window closed (#480).** The syscall
  reschedule path ran with IF=1 at the handoff boundary, so
  `schedule_with_handoff`'s `KPRCB.current_thread = NEXT` was observable by a
  timer before the ASM `mov rsp,next_rsp` (`RSP_FOREIGN`). `syscall_handler_asm`
  now keeps IF=0 across the publication → physical switch; a permanent
  site-tagged ownership assertion (`switch_out_clear_at`) guards the boundary.

- **#477: atomic user/heap slot claim (#481).** `alloc_user_slot` and
  `alloc_heap_slot` used an unsynchronized check-then-set, so concurrent spawns
  could be handed the same slot. They now claim with
  `compare_exchange(false,true)` and skip contended slots. Regression
  `paging_slot_claim_atomic`.

- **#482: `wait_for_process` publishes `KPRCB.current_thread` only after leaving
  the bootstrap stack (#483).** The launch handover published the target
  identity while the CPU still executed on the bootstrap stack; it is now
  published at IF=0 immediately before the Ring-3 `iretq`. Regression
  `[WF_ORDER_VIOLATION]`.

- **#488: boot-thread `IRETQ_BAD_FRAME` false positive removed (#489).** The
  boot thread's `kernel_stack_top` is an RSP snapshot, not the bootstrap stack
  top; the IRETQ audit now exempts `BOOT_TID` (the general Ring-3 check is
  unchanged).

### Known issues

- **#490: three post-#482 residual failures** (`Option::unwrap() on None`,
  Object Manager `#GP`, Ring-3 `#UD`) are **not reproduced** across QEMU
  SMP1/2/4 and VBox SMP2 churn campaigns; tracked, not fixed.
- **#491: `ntpd` cannot apply the clock** (`ob_set_datetime` →
  `rtc_write_unacked`).
- `#353` (`neodev test` Command/Shell detection flaky at SMP2) and `#486` (TCP
  data path incomplete) remain open.

## v0.51.3 — 2026-10-03

### Added

- **NLTv3 internationalization — complete NLT milestone (#90, #91, #106–#111).**
  The NLT format now lives in a single shared, `no_std`, unit-tested crate
  `libnlt` (38 tests) used by the compiler (`nltc`), the runtime
  (`libneodos::i18n`) and the tools, replacing the duplicated NLTv2 parser that
  used to live in `libneodos`. New in NLTv3: LZSS payload compression,
  UTF-16LE string storage with UTF-8 transcoding on load, CLDR plural forms
  (`plural_id!`), regional number/currency/date/time formatting
  (`[region]` block), RTL detection and visual run reordering, and optional
  Ed25519 signatures (`libnlt/signatures`, `nltc --verify`). The old
  string-key design doc `docs/design/i18n-design.md` was removed;
  `docs/userland/nlt.md` is now the format reference. NeoShell gained a
  `LOCALE [LIST | SET <tag>]` built-in and `i18n_format`/`i18n_available_locales`
  are wired up; `neolocale` was converted into a real host tool
  (validate/stats/diff/check/create) and `nxlocale` gained a `region` command.

### Changed

- Milestone separation: the NLT i18n work is published as its own **v0.51.3**
  milestone instead of being bundled into the v0.56–v0.60 range. See
  `ROADMAP.md` M0.2. The per-user locale (I18N-P6) remains in v0.56.

### Fixed

- `res_read_all()` read the whole scratch buffer instead of the resource size,
  corrupting package-bundled NLTs at load time (`copy_from_slice` length
  mismatch panic during NeoInit). It now reads exactly `ObQueryInfo(File).size`.

### Tests

- 13 new in-kernel i18n tests (`neodos-kernel/src/i18n_tests.rs`); kernel suite
  **791 → 804 passing**. 38 `libnlt` host tests.

## Unreleased

### Added

- **Shared network configuration backend `libnet::config` (#363).** A single API
  for reading/writing the interface configuration and applying it to the NIC.
  `netcfg`, `dhcpd`, `ipconfig` and `netapplier` no longer hardcode
  `Network\Interfaces\0` or its value names. The pure contract (canonical names,
  `NetConfig`, IPv4 parse/format, `/24` default, interface path) lives in the
  new dependency-free host-testable `libnet-config` crate (7 unit tests); the
  syscall adapter (`load`/`store`/`publish_lease`/`apply`/…) lives in
  `libnet::config`. The Registry remains the single source of truth.
- **`ntpd` — persistent NTP/SNTP synchronization daemon (#26).** New Ring 3
  service (`userbin/ntpd/`, `C:\System\Tools\ntpd.nxe`) started by the Service
  Manager (`Services\Ntpd`, StartType=Auto). Reads `Services\Ntpd\Parameters`
  (`Enabled`, `Servers`, `Interval`, `Timeout`), resolves servers via
  `libnet::dns`, performs SNTP unicast (UDP 123), computes offset/delay and
  applies the corrected UTC time. Publishes status to `Services\Ntpd\Status`.
  Retries with exponential backoff and tolerates missing network/DNS/servers.
  Protocol logic lives in the new host-testable `libntp` crate (18 unit tests).
- **System clock set API.** `ObSetInfoClass::DateTime` (50) on
  `\Global\Info\DateTime` (admin-only), plumbed through `rtc_bridge` and a new
  `EVENT_RTC_WRITE` (32) handled by `rtc.nem`; `libneodos::ob_set_datetime()`.
  This is a direct step; slew/drift discipline is tracked in #356.
- Default `Ntpd` service and `Parameters` key in the generated Registry hive
  (`tools/gen-hiv`).
- Kernel tests `ob_set_datetime_accepts_valid` and
  `ob_set_datetime_rejects_invalid`.

### Changed

- **`netcfg` is now exclusively the network configuration CLI (#365).** The
  resident configurator daemon was removed from `netcfg` (no more
  `run_daemon()`, no `Netcfg` service); bare `netcfg` applies the Registry
  configuration once and exits, so it can no longer block NeoShell. The
  continuous application role moved to a new Ring 3 service, **`NetApplier`**
  (`userbin/netapplier/`, `C:\System\Tools\netapplier.nxe`, StartType=Auto), the
  single authority that reads `Network\Interfaces\0` and applies IP/mask/gateway
  to the NIC. `dhcpd` still only publishes the lease. The generated Registry
  hive (`tools/gen-hiv`) now creates `Services\NetApplier` instead of
  `Services\Netcfg`. `netd` is not the applier (see #362). `SetNicIp` (27) /
  `SetNicGateway` (28) and the interface value names are unchanged.

### Fixed

- **Default `/24` subnet mask is now correct (#367).** `DEFAULT_MASK` in
  `libnet-config` was `0x00FF_FFFF` (byte-swapped: `0.255.255.255`), so an
  interface with `SubnetMask = 0` got a wrong mask and same-subnet gateways were
  treated as off-subnet. It is now `0xFFFF_FF00` (`255.255.255.0`), matching
  `parse_ip`/`Ipv4Addr::to_u32`. `dhcpd`'s lease default (`0x00FFFFFF`) and the
  APIPA `/16` mask (`0x0000FFFF` -> `0xFFFF0000`) were fixed as well.
- **e1000 RX ring is now initialized before `RCTL.EN` is set (#341).**
  `init_e1000_hw()` previously set `RCTL.EN` **before** programming
  `RDBAL/RDBAH/RDLEN/RDH/RDT` and the per-descriptor `addr`/`status`, enabling
  the receive engine against a partially built ring. That produced descriptors
  with `DD` set and `length == 0` (320–1248 per boot) and caused frames present
  on the wire — notably a DHCP `OFFER` — to be dropped, forcing a `DISCOVER`
  retry. The ring is now fully programmed first and `RCTL.EN` is set last
  (matches the Intel 8254x init flow and the Linux `e1000` driver). No change to
  descriptor consumption, RX polling, the socket path, the scheduler or DHCP
  timing.
- **e1000 link state is now real, not assumed (#339).** The NEM e1000 driver
  exposed the `NetworkInterface::is_link_up` default (`true`), so the kernel
  always reported the NIC as up even before the controller/link settled.
  `init_e1000_hw()` now performs a bounded wait for `STATUS.LU` and caches
  readiness; the driver exports `driver_link_up()`, which publishes live link
  state via `hst_set_network_link_state`, and `netd` stores it in
  `NicSlot::link_up` through `nic_poll_link_state()`. The `NicInfo` query and
  `netcfg`'s link-up edge detection now read the cached real state instead of a
  hardcoded `1`. A freshly registered NIC defaults to link-down and is never
  advertised as usable before its driver reports a real link.
- Regression test `net_nic_link_state_follows_driver_poll` (kernel 744 → 745).

### Notes

- #341 evidence (see `docs/investigation/netd-dhcp-first-discover-2026-09-27.md`):
  a controlled A/B changing only the RX init order moved `DD+len=0` from
  320–1248/boot to **0** and the guest-side OFFER-loss class (`GUEST_MISS`)
  from 6/25 to **0/25**, while the independent external server miss
  (`EXTERNAL_MISS`) stayed unchanged (6/25 vs 7/25).
- The #339 investigation determined that the first DHCP `DISCOVER` is not lost
  during an RX/link bring-up window. The intermittent first-`DISCOVER` loss has
  two independent remainders: an external server miss and a `dhcpd` timeout that
  is counted in `sys_yield` iterations; both are tracked separately.

## v0.51.2 — 2026-09-27

### Fixed

- **SMP4 shell GPF — idle-fallback cross-CPU ownership (#293).** The idle
  fallback in `syscall_try_resched` scanned the global KTHREAD table and took
  the first `is_idle` without checking CPU ownership. On SMP, several CPUs could
  adopt the same idle KTHREAD and execute on one kernel stack
  (`STACK_OWNER_MISMATCH`), leading to an invalid frame and a `#GP`/`#PF` on the
  shell/SMP path. The fallback now requires `k.is_idle && k.cpu == this_cpu`,
  and uses the selected idle's TID instead of the constant `IDLE_TID`
  (per-CPU idle TIDs 1..N). No scheduling policy change. See
  `docs/investigation/smp4-shell-gpf-2026-09-27.md` (Phases 293-A..293-D).
- Regression test `scheduler::tests::idle_fallback_requires_cpu_ownership`
  (kernel suite 737 → 738).

### Validation

- 738/738 kernel tests PASS.
- VirtualBox SMP4 real-shell smoke test PASS; 46
  `read → syscall_try_resched → idle fallback` cycles exercised;
  `CTX_DOUBLE_OWNER=0`, `STACK_OWNER_MISMATCH=0`, `GPF/PF/PANIC=0`.

## v0.51.1 — 2026-09-27

### Added — Phase 15-A.1 (CPU accounting + `neotop v0.2`)

- **Kernel CPU execution accounting** — every schedulable `Kthread` now carries
  an authoritative monotonic `cpu_time` counter (timer intervals), refreshed at
  the timer tick and dispatch boundaries (`src/scheduler/accounting.rs`).
  Migration sums per-CPU execution; idle threads are excluded; the hot path is
  O(1) with no new lock. See `docs/scheduler/scheduler.md`.
- **`ProcessSnapshot` ABI v2** — `ProcessInfoRaw`/`ThreadInfoRaw` gain a
  `cpu_time` field (48/56 bytes): per-thread on `ThreadInfoRaw`, summed per
  process on `ProcessInfoRaw` (idle contributes 0). `version` and entry sizes
  are validated by consumers, so v1/v2 never misparse each other.
- **`neotop v0.2`** — dynamic process/thread monitor. CPU% is the delta of the
  monotonic CPU counter over the *measured* wall interval
  (`Δcpu / Δwall × 100`), so it is real execution time-based, may exceed 100%
  per process on SMP, and is never clamped. First sample shows N/A; controls
  `q` (quit) and `r` (refresh); ~1 s approximate refresh; ANSI clear; clean exit.

### Fixed — syscall hot path

- **The syscall frame diagnostic no longer takes the global scheduler lock on
  every syscall.** `syscall_trace_frame` locked the scheduler twice per syscall
  (entry and return) only to format a message; for blocking syscalls preempted
  by another thread on the same CPU the comparison is a false positive, so the
  report flooded the serial port. Identity/state are now resolved lazily only
  when a report is actually emitted, reports are capped at 16, and the per-CPU
  index uses a cheap atomic guard instead of an MSR read. This removes a global
  contention point that dominated command latency. Related: #119.

### Build

- **Git revision embedded in version strings** — the kernel banner and
  `ver.nxe` (via `\Global\Info\Version`) now print
  `NeoDOS Kernel v<version> (git <short-sha>[-dirty])`, and the bootloader
  banner includes the same revision. Falls back to `unknown` when git is
  unavailable (CI, tarball). See `neodos-kernel/build.rs` and
  `neodos-bootloader/build.rs`.

### Notes

- CPU% is interval-based and approximate in cadence (scheduling jitter), never
  in definition. New host-side tests cover the required 100/50/200%/first-sample/
  lifecycle/monotonicity/multi-thread cases.

## v0.51.0 — 2026-09-26

### Added

- **Kernel process/thread identity (Phase 14-A)** — bounded `KernelName` on
  `Eprocess`/`Kthread` (`NAME_MAX = 32`) with deterministic defaults
  (`idle/<cpu>`, `boot`, `kthread`, executable basename, `netd`); write-once
  metadata, no heap allocation. PID/TID remain the authoritative identity.
- **Process/thread inspection snapshot (Phase 14-B)** — read-only
  `Scheduler::snapshot_into` producing a bounded, scheduler-consistent
  `ProcSnapshot` (processes + threads, names, state, CPU, idle/current,
  deterministic pid/tid ordering, explicit truncation).
- **`neotop` (Phase 15-A)** — static process/thread inspector built on the
  snapshot through an additive `ObInfoClass::ProcessSnapshot = 26`
  (`\Global\Info\Processes`); fixed-width, pointer-free ABI records; prints
  PID/PROCESS/TID/THREAD/STATE/CPU with current/idle markers.

### Changed

- **AP scheduling enabled by default (`smp-ap-sched`)** — APs now run the
  scheduler (default `Cargo` features: `validation`, `smp-ap-sched`, since
  2026-09-26). A cooperative yield records intent (`Kthread.yield_requested`),
  and the timer/syscall switch-out saves `rsp` before publishing, so a `Ready`
  thread stays migratable. See `docs/development/net-recovery-2026-09-26.md`.
- **Network recovery (e1000 NEM)** — fixed the `hst_register_network_device`
  ABI mismatch (5 vs 9 args), descriptor-ring DMA alignment, and DHCP service
  activation; `netd` now runs on an AP. Validated in QEMU (SLiRP: DHCP DORA,
  `10.0.1.80/24`) and VirtualBox (bridged 82540EM). See
  `docs/development/net-recovery-2026-09-26.md` and
  `docs/development/net-recovery-vbox-validation-2026-09-26.md`.

### Notes

- Regression suite: 723 → 726 (additive ABI tests). SMP1/SMP2/SMP4 validated;
  AP scheduling and work stealing remain functional.
- ABI: no syscall-number changes; `ObInfoClass::ProcessSnapshot = 26` added;
  the `ProcessSnapshot` ABI version remains 1.
- Not included: `neotop` v0.2 dynamic refresh (#27).

## v0.50.5 — 2026-09-26

### Fixed

- **AP timer `iretq` #GP (Phase 13-A.1)** — root cause: the cooperative-yield
  path (`yield_current_thread`, `sys_yield`, `sleep_ex`, `waitpid`) published a
  *still-running* thread as `Ready`/enqueued with a stale `rsp`. On SMP another
  CPU's global scan / work-stealing could dispatch the same KTHREAD, so two CPUs
  executed it on one 16 KB kernel stack; their timer frames overlapped and the
  pending `iretq` frame's `CS` was clobbered (`#GP error=0x7800` at
  `timer_handler_asm`). New `Kthread.yield_requested` records the intent instead
  of publishing; the timer/syscall switch-out saves `rsp`, re-homes `k.cpu` and
  only then enqueues. A `Ready` thread is still fully migratable.
- **Boot-thread block on SMP** — `usermode::wait_for_process` used the global
  `Scheduler::current_tid` (advanced by APs) to decide whether to block TID 0,
  leaving two threads `Running` on CPU0 (`SCHED_WARN`). Now uses
  `current_tid_for_this_cpu()`.

### Added

- Regression contract test `sched_yield_intent_not_published_until_ready`
  (kernel suite now 723).

## v0.50.4 — 2026-09-25

### Fixed

- **Scheduler dispatch commit point** — `schedule()` no longer commits a thread to
  `Running` (nor updates `Scheduler.current_tid` / KPRCB) before validating that the
  candidate's saved context is dispatchable. New `schedule_with(require_ring3: bool)`
  and `frame_is_ring3()`; Ring-3 return callers (`syscall_try_resched`, timer user-preempt,
  `exception_do_resched`) only commit candidates whose saved `CS` is Ring 3, returning
  invalid candidates to the runqueue without state mutation. Fixes interactive keyboard
  input being dropped because the consumer (`neoshell`) was left `Running` without ever
  being dispatched.
- **SMP AP bring-up** — ICR offset `0x300`, `patch_trampoline` invocation, per-CPU
  KPRCB/stack/APIC-ID fill, `ap_entry` ordering with early `AP_READY_COUNT`, 32→64
  far-jump fix, low-memory trampoline backup, MADT/MCFG/HPET packed `read_unaligned`
  (undefined-behaviour fix).

### Added

- **`SCHED_TEST_MODE`** — test isolation for the k18/k19 work-stealing suite (RAII guard)
  plus a no-leak assertion in the test harness, keeping 716/716 green with APs online.

### Changed

- High-frequency scheduler/syscall/keyboard logs gated to `LogLevel::Trace`.
- Diagnostics (gated): scheduler `consistency_check`/`SCHED_WARN`, `KBD_IRQ` ring,
  `VT_DIAG`/`VT_EV`, `IOAPIC_ROUTE`, `SCHED_DUMP`.

## v0.50.0-dev — Unreleased

### Added (Sistema de Logging Configurable)

- **Módulo `log`** (`src/log/mod.rs`) — Sistema centralizado de registro de eventos con 5 niveles (ERROR, WARN, INFO, DEBUG, TRACE) y 46 subsistemas con filtrado independiente.
  - **Macros:** `kerror!`, `kwarn!`, `kinfo!`, `kdebug!`, `ktrace!`, `klog_raw!` — disponibles en toda la crate via `#[macro_use] pub mod log;`.
  - **Compile-time filtering:** `build.rs` lee variables de entorno (`LOG_DEFAULT`, `LOG_NET`, `LOG_DRIVER`, etc.) y genera constantes `BUILD_*_LEVEL`. El compilador elimina como dead code las ramas por debajo del umbral (zero-cost en release).
  - **Runtime filtering:** `log::set_level(subsys, level)` / `log::reset_level(subsys)` via `AtomicU8` lock-free.
  - **Formato:** `[TAG] mensaje\r\n` para INFO, `[TAG] NIVEL: mensaje\r\n` para el resto.
- **`ktrace!` implementado** en rutas calientes: `schedule()`, `net_tick()`, NVMe SQ doorbell, ARP cache, ICMP echo, DNS cache, hot reload, demand paging, page splitting.
- **~400 `serial_println!` migrados** a las nuevas macros en todos los subsistemas (net, scheduler, drivers, power, services, syscall, object, cm, kbd, virtio, timers, interrupts, exception, security, slab, elf, nxl, memory, usermode, watchdog, boot_benchmark, crash, arch/x64).
- **`neodev.toml`** — Config file para NeoDev (VM: VirtualBox, 1 CPU, 512 MB, red bridge).
- **`docs/logging.md`** — Especificacion completa del sistema de logging (arquitectura, niveles, subsistemas, API, buenas practicas, ejemplos, estado actual).

### Added (Driver Manager — carga selectiva de drivers)

- **Driver Manager (`src/drivers/driver_manager.rs`)** — Sistema centralizado de carga de drivers basado en hardware detectado.
  - **Device Discovery** (`src/drivers/device/`): escaneo PCI completo con trait `BusScanner` extensible a futuros buses (USB, ISA).
  - **Driver Manifest** (`src/drivers/manifest.rs`): registro central declarativo con vendor/device IDs, clase, prioridad.
  - **Matching**: solo se cargan drivers cuyo hardware está presente (ej: e1000 solo si NIC Intel detectada). Dispositivos sin driver listados como `UNMATCHED`.
  - **Platform drivers**: ACPI, PS2KBD, PS2MOUSE, SERIAL, RTC cargados incondicionalmente (sin PCI matching).
  - **Resultado**: 7/7 drivers activos en AHCI mode, 7/7 en ATA mode. Eliminada la carga indiscriminada de todos los `.NEM`.
- **Driver de red detectado**: ATA (PIIX4 IDE controller 0x8086:0x7111), AHCI (ICH9 0x8086:0x2829).
- **`tools/nem-pack.py` restaurado**: recuperado de git history (borrado por error en 9f9c67a). Compila `.o` → `.nem` via ELF parsing.

### Added (GitHub SSOT — roadmap sync)

- **GitHub Issues como Source of Truth**: `scripts/sync-roadmap.sh` sincroniza el roadmap local (`roadmap/improvements.md`) con GitHub Issues. Crea labels, milestones e issues automáticamente. Idempotente.

### Added (B-tree persistente COW)

- **B-tree COW (Copy-on-Write)**: nuevo `src/fs/btree.rs` con B-tree persistente para NeoFS. Operaciones atómicas con journaling de metadatos.

### Changed

- **NeoInit duplicate spawn fix**: corregido race condition donde NeoInit podía spawnear el shell dos veces.
- **Progress bar/spinner API unificada**: `console.nxl` refactorizado con API común para barras de progreso y spinners.
- **`scripts/` → `data/`**: directorio renombrado; todas las referencias actualizadas.
- **Port de scripts a Rust**: `gen-hiv`, `crashdump`, `check-deps` migrados de Python a Rust en `tools/`.

### Changed (NeoDev extraído a repositorio independiente)

- **NeoDev separado de NeoDOS**: La herramienta de desarrollo se ha extraído a un repositorio independiente en `github.com/NeoDOS-Project/NeoDev`.
- **CLI actualizada**: Todos los comandos cambian de `cargo run --manifest-path tools/neodev/Cargo.toml -- <cmd>` a `neodev <cmd>`. Instalar con `cargo install --git https://github.com/NeoDOS-Project/NeoDev.git`.
- **tools/neodev/ eliminado**: El directorio `tools/neodev/` ya no forma parte de este repositorio.
- **Documentación actualizada**: AGENTS.md, skills/, .opencode/ y opencode.json actualizados para reflejar el nuevo comando `neodev`.
- **Compatibilidad mantenida**: NeoDev 0.2+ sigue siendo completamente compatible con la estructura de proyecto de NeoDOS.

### Changed (Boot/init hardening — AUDIT-33)

- **Panic→graceful halt**: All boot-time `panic!()` calls replaced with diagnostic `kerror!()` / `kwarn!()` + `hal::halt()`. Affected paths: boot magic mismatch (LED signal), block device missing, superblock read failure, FS mount failure, user slot exhaustion, NeoInit/NeoShell not found, spawn_usermode failure, NeoInit exit.
- **Registry tolerance**: New `cm::init::ensure_boot_defaults()` creates critical boot defaults (Language, DefaultShell, EnableVT, WaitForNetwork) if missing from empty/corrupted hive. `ensure_language_default()` now sets `en-US` if absent.
- **Service fallback**: New `register_default_services()` registers built-in NeoInit service when registry is empty. `sm_init()` calls it when `sm_reg_load_all()` returns 0. `spawn_process()` returns `Result` instead of panicking.
- **Tests added**: `boot_missing_registry_defaults`, `boot_missing_service_fallback`, `boot_service_startup_recovery`, `boot_register_default_services` (665 total, up from 625).

### Added (Scheduler P0 — runqueue correctness, v0.50.2+ unreleased)

- **Scheduler P0 audit fixes** (`docs/scheduler_audit.md`, `fix/p0-scheduler-runqueue-correctness`): 6 invariant violations addressed. See git log `fix(sched)` series:
  - **P0-1/P0-2**: New `make_thread_ready()` centralizes Ready transition + runqueue enqueue; fixes direct `Blocked→Ready` without enqueue.
  - **P0-3**: Deduplication + stale-entry elimination for runqueue: `runqueue_enqueue` checks `contains()` (no duplicates), `remove` before `Running` scan, `eliminate_stale_entries()` on context switch.
  - **P0-4**: Documented as by-design (work-stealing migrates ownership without extra notification).
  - **P0-5/6**: Resolved via P0-1 and VT matching limitation documented.
- **Timer diagnostics** (`src/arch/x64/idt.rs`, `src/trace.rs`): lock-free timer diagnostic ring buffer (`timer_diag`) + frame state tracking for scheduler debugging; dumped at `POST_NETD` with 500-tick delay in `main.rs`.
- **Graphify integration** (`graphify-out/`, `.opencode/skills/graphify/`): Graphify MCP skill/plugin, forensic dbg capture, knowledge-graph artifacts (`graph.json`, `graph.html`, `GRAPH_REPORT.md`) for AI agents.
- **Scheduler preemption hardening**: `fix: validate kernel stack top` prevents triple faults on context switch; `fix: scheduler preemption for kernel threads` + `sched_debug` trace events (`b6c875e`..`5e756e1`).
- **AHCI stability** (`fix: AHCI stability with port reset/retry, timer Ring0 preemption guard, lock diag infrastructure`): port reset/retry, Ring 0 preemption guard, `LOCK_DIAG` infrastructure.
- **Keyboard dispatch single-path** (`fix/keyboard-investigation` → develop): prevent duplicate keyboard dispatch — IRQ now single-path via Event Bus/direct dispatch (`e0f1b73`).
- **Kernel thread IRETQ fix**: `fix(scheduler): complete ring0 IRETQ frame to 5 fields (RIP/CS/RFLAGS/RSP/SS)` (`98439e9`).

## v0.50.0 — 2026-07-13

### Added (NXE/NXP Ecosystem)

- **NXE metadata note (.note.neodos)** — Los ejecutables NXE pueden incluir metadatos en un ELF note section (producto, versión, descripción, dependencias). El kernel ELF loader lo ignora; las herramientas lo leen.
  - **Formato**: TLV (tag, length, value) dentro de una nota ELF PT_NOTE.
  - **Tags**: producto, versión, descripción, autor, licencia, arquitectura, subsistema, idioma, kernel mínimo, dependencias, flags de manifiesto.
  - **Linker script** (`libneodos/user.ld`): añadida sección `.note`.
- **`tools/nxeinfo/`** — Inspector de ejecutables NXE. Subcomandos: --brief, --metadata, --sections, --headers, --json, --check.
- **`tools/nxpkg/`** — Creador/gestor de paquetes NXP. Subcomandos: create, extract, list, info, verify.
  - **Formato NXP1**: header 32B + manifest TLV + file table + string pool + file data + espacio para firmas.
  - CRC32 de header y por archivo. Sin compresión en v1.
- **`tools/nxdump/`** — Volcado técnico de ELF/NXE/NEM: hex dump, ELF structures, relocations, strings, memory map.
- **libneodos Resource API** (`libneodos/src/res.rs`) — Acceso a recursos de aplicaciones empaquetadas.
  - `res_open(path)`, `res_open_app(app, path)`, `res_open_locale(app, path)` con cadena de fallback.
  - `res_read(fd, buf)`, `res_size(fd)`, `res_read_all(fd, buf)`.
- **libneodos i18n extensions** — Nuevas funciones de internacionalización:
  - `i18n_set_app_name(name)` / `current_app_name()` — seguimiento de app activa.
  - `i18n_load_from_package()` — carga NLTv2 desde recursos del paquete.
  - `i18n_available_locales()` — enumera `C:\System\Locale\`.
  - `i18n_format(id, args)` — sustitución de placeholders `{0}`, `{1}`.
- **`userbin/nxres/`** — Explorador de recursos Ring 3: list, cat, locale.
- **`userbin/nxlocale/`** — Gestor de idiomas Ring 3: list, current, set, stats, show.
- **`userbin/nxverify/`** — Verificador de integridad Ring 3: file, app, all, package (CRC32).
- **NeoDev integration** — Nueva subcomando `neodev nxpkg` para construir paquetes NXP.
  - `build_nxp_packages()`: descubre proyectos con `neopkg.toml` y genera .nxp.
  - Image builder actualizado para incluir nxres, nxlocale, nxverify.
- **Documentación técnica** — `docs/nxe-ecosystem-design.md`, `docs/nxe-format.md`, `docs/nxp-format.md`.

### Added (i18n)

- **NLTv2 (Neo Language Table v2)** — Sistema de internacionalización completamente rediseñado con IDs numéricos.
  - **Formato NLTv2**: magic `NLT2`, version=2, header 32B con LanguageID/ApplicationID/Flags/CRC32.
  - Búsqueda binaria O(log n). Sin compatibilidad con NLTv1 (string-key).
  - **Runtime** (`libneodos/src/i18n.rs`): `i18n_get_id(id)`, `i18n_try_get_id()`, `i18n_unload()`, `i18n_reload_all()`, `i18n_active_locale()`.
  - **Macro** `tr_id!(ID)` para lookup por ID numérico. `tr!()` ahora es no-op (devuelve literal).
- **`tools/nltc/`** — Compilador NLT oficial: TOML → NLTv2 binario.
  - Subcomandos: compile, --check, --generate-ids, --generate-rust, --scaffold, --list-langs, --info, --generate-all.
  - Tablas de LanguageID (25 idiomas estándar) y ApplicationID (40 apps estándar).
- **Fuentes TOML** — `data/locale/*/*.toml` (7 en-US + 7 es-ES) con IDs numéricos.
  - `scripts/gen_nlt_toml.py`: genera TOML desde tablas de traducción.
- **neolocale tool** (`userbin/neolocale/`) — Actualizado a NLTv2: validate (CRC32, IDs duplicados), stats, diff, check, create.
- **Integración NeoDev** — `neodev build` y `neodev image` compilan automáticamente .toml → .nlt.
- **Documentación** — `docs/nlt.md`: formato, API, herramientas, flujo de trabajo.

### Changed

- **`libneodos/src/i18n.rs`**: Reescrito para NLTv2. Eliminados `i18n_get()`, `try_get()` (string-key).
- **`libneodos/src/macros.rs`**: `tr!()` → no-op (devuelve literal). Nuevo `tr_id!()` para IDs.
- **`data/locale/*/.nlt`**: Todos los archivos regenerados como NLTv2.
- **`docs/IMPROVEMENTS.md`**: I18N section actualizada con NLTv2 y futuros items.
- **`docs/IMPROVEMENTS_COMPLETED.md`**: I18N subsections reorganizadas.

## v0.50.1 — 2026-07-15

### Added

- **sys_ob_snapshot (RAX=48)** — New syscall for NeoFS snapshot operations: CREATE, RESTORE, LIST, PURGE.
  - `handler_ob_snapshot` in `syscall/ob.rs` with handle-based drive resolution.
  - Tests: `syscall_ob_snapshot_create`, `syscall_ob_snapshot_list`, `syscall_ob_snapshot_restore`, `syscall_ob_snapshot_purge`.
- **L2 write-back cache** — `IoStack::write_sectors` now caches single-sector writes through `PAGE_CACHE` with `NEED_CACHE_FLUSH` dirty tracking.
- **PM-PHASE2: Power Manager kernel core** — `src/power/mod.rs`, `src/power/plan.rs`, `src/power/coordinator.rs`
  - `PowerManager` struct with `POWER_MANAGER: Mutex<PowerManager>` global singleton.
  - `PowerPlan`, `PowerPolicies`, `CpuPolicy`, `PowerAction` enums and data structures.
  - `PowerManager::load_plan_from_registry()` / `save_plan_to_registry()` — Registry persistence for Balanced, Performance, PowerSaver plans.
  - `power::init_power_manager()` — PHASE 3.883 initialization in `src/main.rs`.
  - `power::coordinator::shutdown()` / `reboot()` — HAL chain with hive flush and event bus dispatch.
  - 12 kernel test cases (`pm_*`): plan defaults, set/get, registry persistence, policy validation.
- **Power plan defaults in SYSTEM.HIV** — `scripts/gen_system_hiv.py` now generates `Power\*` keys with 3 power plans (Balanced, Performance, PowerSaver), each with 6 policy values + `ActivePlan` root value (51 cells total).
- **ROADMAP.md** — New root-level roadmap replacing `docs/roadmap.md`. Roadmap completamente reorganizado en fases (v0.50–v4.x).

### Changed

- **Internacionalización completa de todos los User-Bin (42/42)** — Todos los User-Bin de NeoDOS ahora usan NLT para mensajes visibles.
  - 35 nuevos paquetes de recursos NLT (.toml + .nlt) × 3 idiomas (en-US, es-ES, ca-ES).
  - Todas las cadenas visibles hardcodeadas reemplazadas por `tr_id!(IDS_*)`.
  - Docs NLT actualizadas con lista completa de apps y normas de desarrollo.
  - Ver: `docs/nlt.md`, `docs/IMPROVEMENTS.md`.
- **docs/IMPROVEMENTS.md** — Roadmap items reorganized by phases and milestones. Deuda técnica grouped into TD.1–TD.6.
- **docs/roadmap.md** — Now points to `/ROADMAP.md` as canonical source.
- **docs/syscalls.md** — Added RAX 48 entry for `sys_ob_snapshot`.
- **docs/neofs_v2_design.md** — RAX reference corrected from 77 to 48.
- **VFS trait** — Added snapshot methods with default `NotImplemented` impl.

### Removed

- **GDB stub (`debugger/mod.rs`)** — Dead code removed (438 lines). The serial-based GDB stub was never reliable and duplicated existing HAL debug output.
- **ISO9660 driver (`drivers/iso9660.rs`)** — Dead code removed (352 lines). Filesystem type was never used; FAT32 and NeoFS cover all use cases.
- **VirtIO orphan tests (`virtio/mod.rs`)** — `register_tests()` removed (never called from testing harness).
- **`unregister_all()` in NEM driver** — No-op method removed.
- **`Iso9660` variant from `FilesystemType` enum** and mount test updated.

### Cleanup

- **`#![allow(dead_code)]`** removed from `main.rs`, `globals.rs`, `vfs/io.rs`.
- **`CryptoContext` stub** removed from `vfs/io.rs`.

### Fixed

- **libnet-nxl syscall ABI** — Syscall number now passed via `r10` instead of direct `rax`, matching x86_64 `syscall` instruction convention (rcx/r11 clobber-safe). Fixes potential corruption on syscalls with many arguments.
- **REG_SZ null-terminator** — `ValueCell::as_str()` now strips trailing null byte from REG_SZ registry values.
- **Network deadlock** — `net_handle_incoming_packet()` receives `&mut dyn NetworkInterface` directly instead of re-acquiring `NIC_REGISTRY.lock()`, eliminating the reentrant spinlock deadlock in packet dispatch.
- **IP/mask propagation** — `nic_set_ip()` and `nic_set_mask()` now propagate values to all registered NICs (multiple drivers may share the same hardware).
- **Triple fault on Ring 3 transition (#245)** — `static mut TSS` was placed by LTO in a read-only (`r-x`) ELF segment. `set_kernel_stack()` writes to `TSS.privilege_stack_table[0]` were silently discarded, leaving RSP0=0. The CPU then triple-faulted on the first Ring-3→Ring-0 interrupt (page fault → double fault → CPU reset). Fixed by adding `#[link_section = ".data"]` to guarantee the TSS resides in writable memory.

### Added

- **Gratuitous ARP** — `send_gratuitous_arp()` called automatically on `nic_set_ip()`, announcing the new IP to the network.
- **Network counters** — New `src/net/counters.rs` module: per-protocol packet/byte counters (RX/TX/ARP/ICMP) with periodic dump every 1000 ticks.
- **Test: `net_handle_incoming_no_deadlock`** — Validates that ARP request/reply dispatch does not deadlock when NIC_REGISTRY lock is already held.

## v0.50.2 — 2026-07-17

### Fixed

- **Triple Fault / NeoShell Reset (AUDIT-TF)** — Resuelto el reinicio intermitente por triple fault en NeoShell tras el arranque.
  - **handler_read Blocked State**: Reemplazada la espera activa con `sti; hlt; cli` en Ring 0 por un bloqueo atómico a `ThreadState::Blocked { waiting_for: 0xFFFFFFFF }` en la tabla de hilos y retorno de `-EAGAIN` (`-8`) a Ring 3.
  - **Reintento en Userland (`libconsole-nxl`)**: `read_byte()` procesa `-EAGAIN`, cede ciclo via `sys_yield` y reintenta la lectura sin bloquear ni corromper el contexto.
  - **Stack Canary Defense**: Implementado `STACK_CANARY` (`0xDEAD_BEEF_CAFE_BABE`) en la base de `AlignedKStack` y validación estricta (`check_kernel_stack_canary`) en `syscall_try_resched` previa a cada retorno `iretq` a Ring 3.

### Added

- **Hostname infrastructure** — Full system hostname implementation with Registry persistence, kernel API, user-library wrappers, and user-facing commands.
  - **Registry**: `\Registry\Machine\System\CurrentControlSet\Control\ComputerName\ComputerName = "NeoDOS-PC"` (REG_SZ, null-terminated). Generated by `scripts/gen_system_hiv.py` at boot, persisted via NEOHv1 hive.
  - **ObInfoClass::Hostname = 38** — Queries the hostname from the kernel. Reads from Registry, returns null-terminated string. Works on any Ob object handle.
  - **ObSetInfoClass::SetHostname = 49** — Sets the hostname in the Registry (admin-only). Validates max length (63 bytes), creates ComputerName key path if missing.
  - **libneodos wrappers**: `sys_get_hostname(buf) -> Result<usize>` via `sys_ob_query_info`, `sys_set_hostname(name) -> Result<()>` via `sys_ob_set_info`.
  - **`userbin/hostname/`** — New `.NXE` binary. Displays the system hostname. i18n via NLT locales (en-US, es-ES, ca-ES).
  - **Ipconfig integration** — `ipconfig` now reads hostname via `sys_get_hostname()` instead of hardcoded `"NeoDOS-PC"`. All infinite-loop error exits replaced with `sys_exit(0)`.
  - **libnet-nxl**: `net_get_hostname(buf, len)` implemented (signature changed from `fn(u32)->u32` placeholder).
  - **NLT locales** — `hostname.toml` and `.nlt` in 3 languages: en-US, es-ES, ca-ES.
  - **Docs**: `docs/objects.md` (+Hostname/SetHostname classes), `docs/registry.md` (+ComputerName path), `docs/IMPROVEMENTS.md` (+5 future improvements: HN-01..HN-05).

## v0.49.2 — 2026-07-12

### Added

- **NeoKBD kernel module** — New `src/kbd/` subsystem (6 files): core keyboard manager with layout engine, Unicode composition, dead key support, hotkey dispatch (Ctrl+Alt+Del → poweroff, Alt+F1-F8 → VT switch), auto-repeat, and Registry-backed config.
  - `ObType::KeyboardDevice = 22` in `src/object/types.rs`.
  - 3 new `ObInfoClass` (35=KeyboardInfo, 36=KeyboardCaps, 37=KeyboardLayouts).
  - 5 new `ObSetInfoClass` (43=KeyboardSetLayout, 44=KeyboardSetRepeatDelay, 45=KeyboardSetRepeatRate, 46=KeyboardSetLeds, 47=KeyboardSetModifier).
  - 5 new Event Bus types: `EVENT_KEYDOWN=27`, `EVENT_KEYUP=28`, `EVENT_KEY_CHAR=29`, `EVENT_KBD_MODIFIER=30`, `EVENT_KBD_REPEAT=31`.
  - Initialization at PHASE 3.875: `kbd::kbd_init()` — creates `\Device\Keyboard`, loads `.kbd` layouts from `C:\System\Keyboard\`, reads config from Registry, registers event handler.
- **ACPI Power Management** — New `src/power/acpi.rs` module: RSDP discovery (EBDA, BIOS areas, bootloader pointer), RSDT/XSDT parsing, FADT extraction, S5 sleep (soft-off) via PM1a/b control registers, reset register support (IO/MMIO). 7 tests.
  - HAL `poweroff()`: ACPI S5 → QEMU debug ports → PS/2 (fallback chain).
  - HAL `reboot()`: ACPI reset register → 0xCF9 → PS/2 (fallback chain).
- **`libneodos/src/keyboard.rs`** — New public module: user-mode keyboard API (`kbd_get_layout`, `kbd_set_layout`, `kbd_list_layouts`, `kbd_get_state`, `kbd_set_leds`, `kbd_get_repeat`, `kbd_set_repeat`, `KbdState`, `KbdLayoutInfo` structs, modifier constants).
- **`userbin/neokey/`** — New `.NXE` binary replacing `keyb.nxe`. Commands: `NEOKEY show`, `NEOKEY layout <name>`, `NEOKEY layouts`, `NEOKEY repeat <cps>`, `NEOKEY delay <ms>`, `NEOKEY leds`.
- **`tools/kbdcompile/`** — New layout compiler: converts `.klc` (Microsoft KLC format) to binary `.kbd` format. Compiles US and Spanish layouts.
- **`data/keyboard/`** — Layout files directory: `KBDUS.klc`, `KBDSP.klc` (source), `US.kbd`, `Spanish.kbd` (compiled).
- **Registry keyboard defaults** — `\Registry\Machine\System\Keyboard\*`: Layout, RepeatDelay, RepeatRate, NumLockOnBoot, CapsLockOnBoot.
- **`neodev image` keyboard layout support** — `.kbd` files copied to `C:\System\Keyboard\` in disk image.
- **`docs/HISTORY.md`** — NeoKBD + ACPI Power Management milestones added.

### Changed

- **ps2kbd NEM driver simplified** — Removed ~150 lines of layout translation logic (`translate_scancode`, `encode_utf8_first`, `klc_layout` module, `LAYOUT`/`DEAD_KEY`/`OUTPUT_PENDING` atomics). Now emits raw scancodes only; NeoKBD handles translation.
- **PS/2 IRQ handler** — Ctrl+Alt+Del and Alt+F1-F4 checks moved from `idt.rs` to `kbd/hotkey.rs`. Handler pushes raw scancode to Event Bus for NeoKBD processing.
- **HAL poweroff/reboot** — ACPI S5/reset register integration with fallback chain.
- **`ObInfoClass`/`ObSetInfoClass` enums** — Keyboard info/set classes added to both kernel and `libneodos`.

### Fixed

- **Ctrl+Alt+Del poweroff** — Now goes through NeoKBD hotkey dispatcher (was directly in IRQ handler).
- **NET-ICMP-CKSUM: ICMP checksum byte order** — `icmp_ping()` almacenaba el checksum ICMP en little-endian (x86 nativo) en lugar de network byte order. El receptor (Linux, routers) validaba y descartaba el paquete silenciosamente. DHCP seguía funcionando porque su checksum UDP sí se almacenaba correctamente. Añadido `.to_be()` en field assignment.
- **NET-ROUTE: Routing hardcoded a QEMU** — `next_hop_mac()` en `nic.rs` usaba máscara fija `0xFFFFFF00` contra `0x0A000200` (10.0.2.0/24). Cambiado a usar máscara real de la NIC. `icmp_ping()` también ignoraba gateway para destinos fuera de subred.
- **NET-E1000-BARRIER: Memory barriers en e1000** — Faltaban barreras de memoria entre escritura de descriptores TX/RX y actualización de los registros doorbell TDT/RDT. En VirtualBox (emulación multi-thread), el hardware podía leer descriptores stale. Añadido `core::sync::atomic::fence(Ordering::Release)` en ambas rutas.
- **NET-E1000-RA: MAC address en RA register** — El registro RA (Receive Address) del e1000 no se programaba explícitamente con la MAC. Algunos emuladores requieren RA[0] con AV bit para filtrar correctamente el tráfico unicast, incluso con RCTL_UPE activo.
- **NET-VBOX-PROMISC: VirtualBox bridge promiscuous** — Añadido `--nicpromisc1 allow-all` en la configuración de VirtualBox bridge para asegurar que todo el tráfico de red llega a la VM.

### Changed

- **Default backend: virtualbox** — NeoDev cambia de QEMU a VirtualBox como backend predeterminado (`tools/neodev/src/config.rs`).
- **Default network: bridged** — El modo de red predeterminado pasa de NAT/USER a Bridged, para que la VM obtenga IP directamente del router físico (`tools/neodev/src/vmm/mod.rs`, `tools/neodev/src/config.rs`).

### Tests

- New power/acpi tests: `pm_acpi_fadt_valid_parses_s5`, `pm_acpi_fadt_reset_register`, `pm_hal_s5_write_correct_slp_typ`, etc.
- Total: 664 kernel tests (666 with new net tests).

## v0.49.1 — 2026-07-11

### Added

- **NeoDev** — New unified development tool (`tools/neodev/`) written in Rust. Replaces `build.sh`, `qemu-debug.sh`, `auto_test.py`, `create_ne2_image.py`, `create_gpt_image.py`. Modules: build, image, run, test, clean, config, report, discovery. Auto-discovers all 36 NXE, 4 NXL, 10 NEM drivers with zero manual lists. Run with `cargo run --manifest-path tools/neodev/Cargo.toml -- <cmd>`.
- **PowerManager Ob object** — New `ObType::PowerManager(21)` at `\System\PowerManager`. Operations via `ObSetInfoClass::PowerShutdown(37)` and `PowerReboot(38)`. Accessible via `sys_ob_open` + `sys_ob_set_info`. No dedicated syscall.
- **HAL `reboot()`** — New CPU primitive: `outb(0xCF9, 0x06)` + PS/2 reset, then halt.
- **`userbin/reboot`** — New `.NXE` binary using Ob API for system reboot.
- **`ob_power_shutdown()`, `ob_power_reboot()`** — libneodos wrappers using Ob API.
- **`\System` namespace directory** — Protected root directory for system objects.

### Removed

- **`SYS_POWEROFF` (RAX=42)** — Syscall, handler, and wrapper removed. Power management fully migrated to Object Manager.
- **`handler_poweroff()`** — Deleted from `syscall/handlers.rs`.
- **`sys_poweroff()`** — Deleted from `libneodos`.
- **Poweroff from SSDT** — `t[42]` entry removed from `syscall/mod.rs`.
- **`SYS_GETPID` (RAX=3)** — Syscall, handler removed. Use `ob_open(\Global\Info\Process)` + `ob_query_info(ProcessId=34)`.
- **`handler_getpid()`** — Deleted from `syscall/handlers.rs`.
- **`nxl_sys_getpid()`** — Migrated to Ob API (open + query + close).
- **Getpid from SSDT** — `t[3]` entry removed from `syscall/mod.rs`.
- **`SYS_FSCK` (RAX=55)** — Syscall, handler removed. Use `ob_query_info(FsckStatus=33)` / `ob_set_info(FsckRepair=39)` on a Filesystem handle.
- **Fsck from SSDT** — `t[55]` entry removed from `syscall/mod.rs`.

### Added

- **`\Global\Info\Process`** — New virtual Key object (native_id=12) for PID queries via Ob API.
- **`ObInfoClass::ProcessId = 34`** — New info class returning PID as u32 LE.

### Fixed

- **fsck path panic** — `copy_from_slice` hardcoded length 22 vs actual 19 bytes caused abort in `ob_open` path.
- **poweroff/reboot `hlt` GPF** — `hlt` is privileged (ring 0); replaced with `loop {}` in `ob_power_shutdown`/`ob_power_reboot`.
- **build artifact path** — `build_user_bins` copied binaries to project subdir but image builder read from root `userbin/`.
- **`-no-reboot` removed** — `neodev run` no longer passes `-no-reboot`; reboot command works in QEMU.

### Fixed

- **Watchdog system reset** — Now calls `power_reboot()` (was incorrectly using `poweroff()`).
- **Ctrl+Alt+Del handler** — Now calls `power_shutdown()` with proper flush + event dispatch (was direct `hal::poweroff()` without flush).

- **Console ANSI 256-color + truecolor** — `ESC[38;5;Nm`/`48;5;Nm` (256-color) and `ESC[38;2;R;G;Bm`/`48;2;R;G;Bm` (truecolor) now parsed in kernel console. New getter `get_fg()`/`get_bg()` types changed to `u32` with color encoding (mode + value). New exports in libconsole-nxl and libneodos: `console_set_color_256()`, `console_set_truecolor()`, `set_color_256()`, `set_truecolor()`. Tests: `ansi_256_color`, `ansi_truecolor`.
- **Shell redirection (SH-REDIR)** — New `userbin/neoshell/src/redir.rs` module: `parse_line()` handles `>`, `<`, `>>`, `2>`, `2>>` redirection syntax. Integrated into `execute_line()` and `run_pipeline()` for both simple commands and pipelines. Supports pipe + redirect combinations.
- **File write via sys_write (RAX 1)** — `handler_write()` now supports Filesystem-type handles: writes to file at current offset, advances offset automatically.
- **Socket ephemeral port (NET-1.7)** — `SocketManager::allocate_ephemeral_port()` allocates ports in IANA dynamic range (49152–65535). `socket_bind()` auto-assigns ephemeral port when port 0 is requested. Auto-assigns default NIC via `socket_assign_default_nic()`. Test: `socket_auto_port_assign`.
- **colors userbin** — New `.NXE` binary in `userbin/colors/` for testing console color capabilities.
- **Power Manager design doc** — `docs/power-manager.md` with full architecture, audit, phased implementation plan.
- **NeoCfg design doc** — `docs/design/neocfg-design.md` with panel de control specification.
- **NeoKBD design doc** — `docs/design/neokbd-design.md` with keyboard manager architecture.

### Changed

- **Pipe Ob refactoring** — Pipe creation in `handler_ob_create` now uses Ob reference counting instead of direct HandleEntry constructors. Pipes managed as proper Ob objects with `PIPE_OPS`.
- **Test binary migration** — Moved `run_user_test_binary()` from kernel to NeoInit. CMDTEST and SHTEST now run as user-mode Ring 3 processes via `try_spawn_test()` in `neoinit/src/main.rs`.
- **Shell prompt and FD handling** — Prompt now uses a single `write_str` call. Pipeline FD handling refactored to use `RedirFds` from `redir.rs`. Built-in commands call `fds.close_all()`.
- **IMPROVEMENTS.md** — Updated roadmap with KBD-PHASE1, KBD-PHASE2, ADM-NEOKEY, PM-PHASE2 through PM-PHASE5 roadmap items.

### Fixed

- **socket_bind ephemeral port check** — Fixed bug where `socket_bind()` incorrectly checked socket's existing port instead of caller's requested port, causing explicit port 8080 to be overridden with an ephemeral port.

### Tests

- 628 kernel tests pass (3 new: `socket_auto_port_assign`, `ansi_256_color`, `ansi_truecolor`; `syscall_table_validation_boot` updated for removed syscalls).

## v0.49.0 — 2026-07-08

### Removed (NeoFS v1 obsolescence)

- **NeoFS v1 (NEOD) officially obsolete** — Legacy NeoFS v1 support has been completely removed:
  - Deleted `src/fs/neodos_fs.rs` (NeoFS v1 driver)
  - Deleted `src/fs/fsck.rs` (v1 fsck)
  - Deleted `src/fs/journal.rs` (v1 journal)
  - Deleted `scripts/create_neodos_image.py` (v1 image builder)
  - Deleted `scripts/mcp_server/parsers/neodos_fs.py` (v1 parser)
  - Removed ~1900 lines of NeoFS v1 tests from `testing.rs`
  - Removed obsolete doc files: `NEOFS_AUDIT.md`, `NEOFS_ROADMAP.md`, `NEOFS_TESTS.md`
  - Kernel mount now rejects NEOD superblocks with a clear error message
  - VFS mount simplified to single NeoFS v2 path
  - FAT32 compatibility driver remains untouched and fully supported

### Added

- **SM-001. Service Manager** — Nuevo subsistema kernel para gestionar el ciclo de vida de servicios Ring 3:
  - `ObType::Service = 20` en `src/object/types.rs`
  - 3 nuevos `ObInfoClass` (29=ServiceState, 30=ServiceConfig, 31=ServiceStatus)
  - 4 nuevos `ObSetInfoClass` (33=ServiceStart, 34=ServiceStop, 35=ServiceRestart, 36=ServiceSetConfig)
  - RAX 77 `sys_ob_service` en SSDT (handler_ob_service)
  - `SERVICE_MANAGER: Mutex<ServiceManager>` global en `src/services/mod.rs`
  - Máquina de 5 estados (Stopped→Starting→Running→Stopping→Failed) con restart policy (Never/OnCrash/Always)
  - Dependencias entre servicios con orden topológico (Kahn)
  - `\Service\<Name>` en namespace Ob
  - Backend Registry: `\Registry\Machine\System\CurrentControlSet\Services\<Name>`
  - `sm_init()` en Phase 3.882, `sm_start_auto_services()` en Phase 4 (tras NeoInit)
  - 22 tests unitarios
- **FS-3. Indirect blocks** — Archivos >48 KB ahora soportados mediante bloque indirecto (1024 entradas, ~4 MB máx). `get_inode_block_ptr()`, `inode_data_block_count()`, `write_file()`, `add_directory_entry()`, `delete_file_by_inode()`, `rebuild_bitmap()` actualizados. Helper `allocate_indirect_block()`, `read_indirect_pointers()`, `write_indirect_pointer()`.
- **FS-5. Journaling (WAL)** — Nuevo módulo `src/fs/journal.rs`: estructura `Journal` con `begin_transaction()`, `commit_transaction()`, `recover()` (replay/rollback al montar), `rollback_transaction()`. Entradas CRC32-protegidas. Área de journal reservable al final de la partición.
- **FS-6. Metadata checksums** — CRC32 en Superblock (verificado al montar), CRC32 en Inode (nuevo campo `checksum`, verificado en `load_inode()`), XOR checksum en DirectoryEntry (verificado en lectura). `FsError::ChecksumMismatch` si falla.
- **NS-3. ResourceRegistry extendido** — `ResourceType::ObNamespace=2` para rastrear entradas Ob por driver. `track_ob_entry()`/`untrack_ob_entry()`. Limpieza automática en hot-unload vía `ob_remove_by_id()`.
- **DOS name reservation** — `is_reserved_dos_name()` bloquea CON/PRN/AUX/NUL/COM1-9/LPT1-9 en `create_file_at()`, `create_directory_at()`, `rename_file()`.
- **VFS-3.1. `\Global\FileSystem\` enumera via VFS** — `ob_enum_directory()` delega paths `\Global\FileSystem\` al VFS en vez del namespace Ob. Enumera drives (A-Z) y contenidos de directorios vía `vfs.readdir()`. Test: `vfs_namespace_filesystem_isolation`.
- **VFS-3.3. Proteger paths del namespace** — `ob_create(Directory)` bajo `\Global\FileSystem\` es rechazado con `ObError::InvalidParam`. Test: `vfs_namespace_protected_paths`.
- **VFS-5.2. InodeCache invalidation** — Nuevo campo `InodeCache.version` con `check_version()` que invalida el caché cuando el superblock cambia. Campo `Superblock.version` incrementado en `set_volume_label()`. Test: `vfs_cache_inode_invalidation`.
- **Registry SYSTEM.HIV en imagen** — Nuevo script `scripts/gen_system_hiv.py` genera `SYSTEM.HIV` con valores por defecto. `create_neodos_image.py` lo incluye en `C:\System\Registry\`. `build.sh` lo genera automáticamente.
- **MCP registry tools** — 4 nuevas herramientas MCP: `registry_list`, `registry_query`, `registry_tree`, `registry_hive_info`. Parser de hive en `scripts/mcp_server/parsers/registry_hive.py`.
- **Design docs** — `docs/design/registry-improvements.md` (CM-FIX/CM-SEC/CM-DIRTY/CM-MULTI/CM-WAL/CM-LIB/CM-REGEDIT), `docs/design/shell-improvements.md` (SH-ALL overhaul).
- **Skills/registry** — Nueva skill de Registry con checklist procedural.
- **Shell roadmap** — 11 nuevos items SH-* en `docs/IMPROVEMENTS.md`: quoting, redirection, editor, history, env, completion, pipes, batch, tokenizer, separator.

### Changed

- **VFS-2.3. Eliminar acceso directo a NeoFS desde shell** — Verificada la migración completa: todos los comandos shell (userbin/*) usan syscalls Ob (RAX 60-66) → VFS + handles, sin acceso directo a `NeoDosFs`. Los handlers legacy (`handler_open`, `handler_readfile`, `handler_writefile`, `handler_readdir`, `handler_mkdir`, `handler_unlink`, `handler_rmdir`, `handler_rename`) ya no están en la SSDT (código inactivo, no invocable).
- **VFS-5.1. Cache unificado** — `BlockCache` eliminado, `PageCache` unificado como única capa de caché. `BLOCK_CACHE` global reemplazado por `PAGE_CACHE`. Todos los métodos de `NeoDosFs` migrados de `&mut BlockCache` a `&mut PageCache`. `mark_dirty()` ahora es implícito en `get_sector_mut()`. `flush_cache_if_needed()` simplificado. `IoStack::read_sectors()` usa `PageCache` en vez de `BlockCache`.
- Inode struct: nuevo campo `checksum: u32`, padding reducido de 160 → 156 bytes (tamaño total 256 bytes inalterado).
- DirectoryEntry struct: nuevo campo `checksum: u8`, name reducido de 249 → 248 bytes (total 256 bytes inalterado).
- Superblock: `reserved[0..4]` almacena CRC32 del superblock. Nuevo campo `version: u32`, reservado reducido 464→460 bytes.
- `get_inode_block_ptr()` ahora requiere `cache`/`dev` para resolver bloques indirectos.
- `read_file_to_buf()` y `write_file()` reciben solo `&mut PageCache` (eliminado segundo parámetro `&mut BlockCache`).
- `NeoDosFs` FileSystem trait impl: todas las funciones usan `PAGE_CACHE` en vez de `BLOCK_CACHE`.
- `globals.rs`: eliminados `BLOCK_CACHE`, `NEED_PAGE_CACHE_FLUSH`, `with_cache()`. `NEED_CACHE_FLUSH` unificado.
- PageCache: `peek()` renombrado a `peek_inode()`.
- Journal: métodos `recover()`, `checkpoint_internal()`, transacciones aceptan `&mut PageCache` en vez de `&mut BlockCache`. Eliminados `cache.mark_dirty()` redundantes.
- FSCK handler: usa `PageCache` en vez de `BlockCache`.

### Tests

- 19 tests nuevos: `vfs_cache_coherency`, `vfs_cache_inode_invalidation`, `vfs_namespace_filesystem_isolation`, `vfs_namespace_protected_paths` + 15 de v0.49 previos.
- Tests actualizados: `page_cache_peek_miss` → `page_cache_peek_inode_miss`, `page_cache_empty_peek` → `page_cache_empty_peek_inode`.
- **B4.11. NeoInit auto-start services** — 5 tests nuevos: `cm_neoinit_autostart_set_read`, `cm_neoinit_autostart_empty`, `cm_neoinit_autostart_single`, `cm_neoinit_autostart_parse_edge_cases`, `cm_neoinit_autostart_ob_path`. Validan almacenamiento/lectura de AutoStartServices en Registry, parsing (split/trim/skip-vacío) y construcción de Ob path `\Global\FileSystem\`.
- Total: 597 → 602 tests.
- **SM-001. Service Manager** — 22 tests nuevos: state machine (valid/disbaled/stop-stopped/restart-failed/exhaust-failures/restart-on-crash), dependency resolution (no-deps/simple-chain/cycle/fan-out), registry backend (config-clone/find-by-name/set-config/register-duplicate/remove-stopped/remove-running-fails), error codes, process exit handling (stopping/running-never-restart), state enum values.

### Fixed

- **CM-FIX Registry bugfixes** — Varias correcciones en el subsistema de Registry:
  - **Free list**: Reemplazado `free_head`/`scan_next_free` por next-fit linear scan con `next_alloc_hint`. Ahora reusa slots libres de forma determinista.
  - **Soft max cells**: Cambiado límite fijo de 2048 celdas a `Vec` dinámico (crece bajo demanda). Toda comprobación usa `cells.len()` en vez de `MAX_CELLS`.
  - **`Hive::delete_value()`**: Nuevo método que desenlaza un valor de la lista enlazada y libera la celda.
  - **`RegistryDeleteValue` handler**: Reemplazado el hack `REG_NONE` por llamada a `cm_delete_value()`.
  - **`cm_unload_hive()`**: Ahora hace flush de datos sucios antes de desmontar.
  - **`cm_flush_key()` deadlock**: Eliminada doble adquisición del lock `CM_MANAGER` que causaba deadlock.
  - **`delete_key()` iterativo**: Reemplazada recursión por pila explícita `Vec<(u32, bool)>`.
- Tests: 7 nuevos (`cm_free_list_next_fit`, `cm_delete_value`, `cm_delete_value_persist`, `cm_unmount_flush`, `cm_deep_key_deletion_iterative`, `cm_key_deletion_preserves_siblings`).

### Changed

- **RegistryDeleteValue** (`ObSetInfoClass::RegistryDeleteValue = 26`): Cambiado de `cm_set_value` con `REG_NONE` a `cm_delete_value` genuino.

### Docs

- **AUDIT-36..46, AUDIT-53..54 completados** — 11 auditorías de documentación corregidas: ARCHITECTURE.md (HAL ABI, kernel heap, event types, MEM binary, ObType count, test count), syscalls.md (removed syscalls), ipc.md (event struct, pipe storage), memory.md (nxl_region address), objects.md (SetInfoClass count), filesystem.md (page cache capacity). Movidas de IMPROVEMENTS.md a IMPROVEMENTS_COMPLETED.md.
- AGENTS.md: añadida fila Registry en tabla de Skills.

## v0.48.9 — 2026-07-06

### Added

- **NET-2.1. hst_virt_to_phys() HST export** — Nueva función de kernel `hst_virt_to_phys(virt) -> phys` que camina las page tables para traducir direcciones virtuales a físicas. Necesario para DMA en drivers NEM cargados en región aislada (0x30000000) donde virt ≠ phys.
- **NET-2.2. Polling de red en handler_yield y socket_recv** — `crate::net::network_poll_all()` añadido en `handler_yield` (syscall RAX=2) y en `socket_recv()` para que el NIC se sondee antes de leer el buffer de socket.
- **test_dhcp_bridge.sh, test_dhcp_tap.sh** — Scripts de prueba para DHCP con bridge y TAP.

### Changed

- **NET-2.3. default_nic_id() ahora prefiere último NIC** — Iteración inversa (último registrado = kernel e1000). Así el driver NEM se carga pero el kernel e1000 es el activo.
- **dhcpd.nxe: muestra IP actual al arrancar** — `[dhcpd] NIC IP=...` muestra la IP de la NIC al iniciar.
- **Tests:** 648 → 656 (8 tests nuevos: timers, semáforos, seh_teb, section, ahci_ncq, etc.).

### Fixed

- **NET-2.4. GPF en e1000_send del NEM driver** — Causa raíz: `core::ptr::copy_nonoverlapping` generaba `call memcpy` en la región aislada del driver NEM, pero la relocación producía un salto a dirección no canónica (0xca3948c931f88948 = bytes de `memcpy` interpretados como u64). Fix: reemplazar con bucles `for` manuales.
- **NET-2.5. DMA apuntando a memoria física incorrecta** — El driver NEM e1000 usaba direcciones virtuales (0x30700000) en los registros MMIO del NIC (RDBAL, TDBAL, descriptors). En región aislada virt ≠ phys. Fix: `hst_virt_to_phys()` en todas las direcciones DMA.
- **NET-2.6. Doble inicialización del e1000** — El kernel volvía a inicializar el hardware tras el driver NEM, causando conflictos en los rings de descriptores. Fix: el kernel siempre sondea e1000; `default_nic_id()` prefiere el kernel (NIC 1) sobre el NEM (NIC 0).
- **NET-2.7. Recibir paquetes nunca se ejecutaba** — `network_poll_all()` estaba definido pero nunca llamado. Fix: añadido a `handler_yield` y `socket_recv`.
- **OB-FIX-002: Socket create fallaba con error -10** — `ob_create_directory` requiere que el padre exista. DHCP necesitaba `\Socket\DHCP\0` pero `\Socket\DHCP` no existía. Fix: usar `ob_create_directory_tree` que hace mkdir -p recursivo.

## v0.48.8 — 2026-07-05

### Added

- **NET-1.5. libneodos SOCKET constants + wrappers** — `ob_type::SOCKET = 18`, `ObInfoClass::SocketRecv = 23`, wrappers `ob_socket_create/connect/bind/listen/send/recv/close`, `SocketAddrV4` struct.
- **NET-1.6. Kernel SocketRecv (class 23)** — Handler `ob_query_info` copia `socket.recv_buf`, retorna `-EAGAIN` si vacío. Tests: `net_socket_recv_data`, `net_socket_recv_empty`.
- **NET-1.8. net.nxl userland network library** — `libnet-nxl/` (slot 3, `0x1e0c0000`) + `libnet/` (wrapper static). API: 16 funciones de interface/socket/config.
- **NET-1.15. netcfg.nxe network service** — `userbin/netcfg/`. Auto-iniciado por NeoInit. DHCP o IP estática desde Registry. APIPA (169.254.1.1) si DHCP falla.
- **Kernel: ObSetInfoClass::SetNicIp (class 27)** — Permite a userspace configurar IP vía `sys_ob_set_info`. Handler llama `nic_set_ip()`.
- **libneodos: sys_cm_set_value (RAX=70)** — Nueva macro `ob_syscall_5!` + wrapper para escribir valores Registry.
- **libneodos: ob_syscall_5! macro** — Soportar 5 argumentos en syscalls (necesario para CmSetValue).

### Changed

- **NeoInit: spawn_service() helper** — Refactorizado bucle de auto-start. Siempre arranca `netcfg.nxe` aunque `AutoStartServices` esté vacío.
- **Build: scripts/build.sh** — Añadido build de `libnet-nxl` (net.nxl) y `netcfg` como userbin.
- **Image: create_neodos_image.py** — Incluye `net.nxl` (System\Libraries) y `netcfg.nxe` (Programs).
- **Tests:** 646 → 648. Tests de socket recv añadidos.

### Fixed

- **OB-FIX-001: Ob Socket object_id perdido en SocketConnect/SocketBind** — Causa raíz: `SocketConnect` y primer brazo `SocketBind` usaban `entry.offset` para obtener `socket_id`, pero `HandleEntry::ob_object()` descarta el segundo parámetro (socket_id se pasa como `_access_mask` que se ignora, `offset` siempre 0). Corregido: ambos ahora usan `ob_lookup(entry.object_id).native_id`. Brazo duplicado de `SocketBind` eliminado.
- **UDP send path** — `socket_send()` para UDP solo acumulaba datos en `send_buf` sin transmitir. Corregido: extrae `local`/`remote`, suelta el lock, llama `socket_send_udp_raw()`.
- **SetNicIp mask** — Handler ahora también persiste la máscara de subred vía `nic_set_mask()`.
- **dhcpd.nxe** — Habilitado flujo DORA (crea socket UDP, bind, connect a broadcast, ejecuta `DhcpClient::run()`).
- **NIC registry** — Añadido campo `mask` a `NicSlot`, funciones `nic_get_mask`/`nic_set_mask`.

## v0.48.7 — 2026-07-04

### Added

- **B4.10 NeoInit Registry-driven config** — `userbin/neoinit/`: lee DefaultShell, EnableVT, WaitForNetwork, AutoStartServices desde `\Registry\Machine\System\CurrentControlSet\Services\NeoInit`.
- **AUDIT-1. Registry Ob info classes** — `handler_ob_query_info`/`handler_ob_set_info` ahora soportan RegistryKey, RegistryValue, RegistryCreateKey, RegistryDeleteKey, RegistrySetValue, RegistryDeleteValue.
- **AUDIT-2. libneodos Ob enum sync** — `ObInfoClass` completo (22 variantes, derives), `ObSetInfoClass` como enum (27 variantes), `sys_ob_set_info` tipado.
- **AUDIT-10. Security descriptor via ObSetInfo** — Handler para `ObSetInfoClass::Security` parsea ACL desde buffer y llama `ob_set_security`.
- **AUDIT-4. DPC overflow tracking** — `DPC_DROPPED_COUNT` global, 2 nuevos tests de cobertura.

### Changed

- **AUDIT-3. MAX_MOUNTS rename** — `fs/vfs.rs`: `MAX_MOUNTS` → `MAX_SUBDIR_MOUNTS` para eliminar ambigüedad.
- **AUDIT-9. Doc fixes** — Corregidas direcciones de kernel link en 4 docs (`0x200000` → `0x4000000`).
- **AGENTS.md** — ToC actualizado, versión y test count actualizados.
- **Tests:** 645 → 646. Fixes: `ahci_ncq_out_of_order` (iterator bug) y `net_arp_cache_static_survives_eviction` (evict_oldest skip static entries).
- Version bumps: libneodos 0.2.1, neoinit 0.3.1, cpuinfo/pri/kill/keyb/coreren/cmdtest 0.1.1.

## v0.48.6 — 2026-07-02

### Added

- **A5.2 VirtIO Block driver (BOOT_DRIVER)** — `src/drivers/virtio_blk.rs` (322 lines) + `src/virtio/` VIO-ARCH layer (`vring.rs` + `transport.rs`). PCI detection 0x1AF4:0x1001 (legacy I/O) and 0x1AF4:0x1042 (modern MMIO, detected but requires MMIO mapping). Legacy virtqueue I/O BAR interface, 256-entry split vring, read/write/flush via virtio-blk protocol, BlockDevice trait. Storage priority: NVMe > VirtIO > AHCI > ATA. 9 tests (4 unit + 5 integration stubs). `-drive if=virtio` / `--virtio` flag for QEMU. I/O verified via QEMU TCG (pending KVM bugfix for PAGE_TABLE_CORRUPTION).

## v0.48.5 — 2026-07-01

### Added

- **VFS-4.1 Device IDs estables** — `BlockDeviceManager.register()` ahora escanea slots libres (índices estables). `find_by_name()` permite búsqueda por nombre. `device_name()` en el trait `BlockDevice`.
- **VFS-4.2 Hot-unload safety** — `IoStack.stale` flag. `read_sectors()`/`write_sectors()`/`with_device()` fallan si `stale`. `mark_stale()` para invalidación externa. `is_valid()` verifica device alive.
- **VFS-4.3 Refcount block devices** — `refcounts[u32; MAX]` en `BlockDeviceManager`. `acquire()`/`release()`/`refcount()`. `remove()` solo si refcount=0. `force_remove()` bypass.
- **OBF-07** — Ya implementado: `ob_err_to_syscall()` en `syscall/mod.rs` con test `ob_err_to_syscall_mapping`.

### Changed

- `IoStack` struct: añadidos `stale: bool`, `acquire_ref()`/`release_ref()`/`is_valid()`. `IoStack::with_partition()` ya no adquiere lock automáticamente (evita deadlock en boot).
- `unregister_nem_block_device()` ahora verifica refcount antes de remover.
- `BlockDeviceManager`: register escanea slots libres (índices estables).

## v0.48.4 — 2026-07-01

### Added

- **NET-1 F1: Ethernet/UDP/ARP TX helpers** — `build_ethernet_frame()` en `ethernet.rs`, `build_udp_datagram()` en `udp.rs`, `arp_resolve()` en `arp.rs` (cache lookup + broadcast ARP request).
- **NET-1 F2: UDP dispatch + ICMP Port Unreachable** — `udp_dispatch()` en `socket.rs` para rutear UDP recibido a sockets. `build_port_unreachable()` en `icmp.rs` (Type 3/Code 3).
- **NET-1 F3: TCP receive dispatch** — `tcp_dispatch()` en `socket.rs`, `parse_tcp_segment()` en `tcp.rs`, handler para TCP en `net_handle_incoming_packet()`.
- **NET-1 F4: TCP real three-way handshake** — `build_tcp_segment()`, `send_tcp_segment()`, `tcp_send_syn_ack()`, `tcp_handle_ack()` en `tcp.rs`. SYN→SYN-ACK→ACK con I/O real sobre NIC.
- **DHCP client** — `dhcp.rs`: cliente DHCP (RFC 2131) con Discover/Offer/Request/Ack. Arranque automático al boot. Renovación de lease.
- **No hardcoded IPs** — kernel arranca desde `0.0.0.0`, DHCP asigna IP automáticamente.

## v0.48.3 — 2026-07-01

### Added

- **VFS-2.4 PageCache drive context** — `make_key()` ahora incluye `drive_id: u8` en bits 56-63 de la clave. Todos los métodos públicos (`read_page`, `get_page_mut`, `peek`, `mark_dirty`, `flush_inode`, `invalidate_inode`, `prefetch`) aceptan `drive_id`. Dos FS (C: y D:) con mismo inode_num ya no colisionan en PageCache.

### Changed

- **VFS-2.1 NeoFS encapsulation** — 5 métodos cambiados de `pub` a `pub(crate)`: `rebuild_bitmap_with_io`, `rebuild_bitmap`, `inode_data_block_count`, `get_inode_block_ptr`, `find_entry_in_directory`. Solo accesibles a través del trait `FileSystem`.
- `NeoDosFs.drive_id` añadido para identificar cada instancia de FS en PageCache.

## v0.48.2 — 2026-07-01

### Added

- **FS-1.1 Dynamic inode allocator** — `InodeCache.inodes` reemplazado de `[Option<Inode>; 256]` a `Vec<Option<Inode>>`. `load_inode()` extiende el Vec según demanda. `find_free_inode()` itera hasta `num_inodes` del superblock. Sin límite fijo de 256 inodos.
- **FS-1.2 Dynamic block bitmap** — `BlockBitmap.bits` reemplazado de `[u8; 320]` a `Vec<u8>` con tamaño = `ceil(num_blocks/8)`. Soportan FS de hasta 40+ MB.
- **FS-1.3 Hardcoded sector offsets eliminados** — Añadido `data_start_sector()` con fórmula `1 + ceil(num_inodes*256/512)`. Reemplazados todos los `200` literales (12 en kernel, 1 en fsck.rs, 19 en create_neodos_image.py, 1 en neodos_fs.py del MCP).
- **NS-1.1 Namespace ownership tracking** — `DirectoryObject.protected` flag y `set_protected()`. `ob_insert_object_checked()` y `ob_create_directory_checked()` verifican protección parental.
- **NS-1.2 Protected root directories** — `\Device`, `\Global`, `\Driver`, `\FileSystem`, `\Ob`, `\Registry`, `\Process`, `\DosDevices` marcados como protegidos en `init_object_namespace()`.
- **CAP_NS_WRITE** — Nueva capability flag (bit 12) para operaciones de namespace write. Añadida a `cap_name()` y `all_cap_names()`.
- **11 new tests** — 7 namespace (protected flag, subdir inheritance, set/clear, internal bypass) + 4 mod.rs (insert_checked rejects protected parent, allows normal, create_directory_checked).

### Changed

- AGENTS.md version bump: v0.48.1 → v0.48.2.

## v0.48.1 — 2026-07-01

### Added

- **VFS-1.3 Stale namespace entry cleanup** — `ob_remove_by_id()` en `src/object/namespace.rs`: busca y elimina namespace entries por ObId. `ob_destroy_object()` y `ob_close_object()` llaman `ob_remove_by_id()` al destruir un ObObject, garantizando que no queden entries huérfanas en el namespace. 3 tests: `vfs_namespace_cleanup_on_destroy`, `vfs_namespace_cleanup_on_close`, `vfs_namespace_no_orphan_on_close_with_refs`.
- **VFS-1.4 HandleTable → ObObject consistency** — `is_valid()` e `is_open_and_valid()` en `HandleEntry` (`src/handle.rs`): verifican que el ObId referenciado sigue vivo en el Object Manager. `close()` solo llama `ob_close_object` si `is_valid()`. Corregido `has_ob_object()` que falsamente trataba STDIN/STDOUT (sentinels) como ObObjects reales. 5 tests: `vfs_ownership_is_valid`, `vfs_ownership_is_valid_after_obj_destroyed`, `vfs_ownership_double_close_safe`, `vfs_ownership_stdio_always_valid`, `vfs_ownership_closed_not_valid`.

### Changed

- Kernel test count: 580 → 588.
- AGENTS.md version bump: v0.48.0 → v0.48.1.
- docs/IMPROVEMENTS.md: VFS-1.3 y VFS-1.4 marcados como completados.

## v0.48.0 — 2026-07-01

### Added

- **Userland Networking Architecture** — `docs/NETWORK_USERLAND_ARCHITECTURE.md`: diseño completo de net.nxl (API userland de red), herramientas NXE (ipconfig, ping, dhcp), migración de NeoInit a Registry, modelo de configuración Registry+NeoFS, sistema de paquetes NeoPkg, y roadmap de implementación (19 tareas pre-1.0, 9 post-1.0). Incluye especificación detallada de gaps del kernel TCP/IP, plan de implementación por fases (transmit path → receive path → UDP → TCP real), y respaldo arquitectónico para la integración Ob + networking userland.

## v0.47.1 — 2026-06-30

### Added

- **USR-001 SAM database** — `src/security/sam.rs`: `SamDatabase` + `SamEntry` con username, SID, flags (admin/disabled/locked), full_name, comment. Formato binario (cabecera 16B + entries de longitud variable). `parse_sam()`/`serialize_sam()` para persistencia. 11 tests (roundtrip, max 64 entries, case-insensitive lookup, flags, errores).
- **USR-002 Token NT extendido** — `src/security/token.rs`: `Token` ahora incluye `groups: Vec<Sid>`, `privileges: u64` (12 flags SE_*_PRIVILEGE), `session_id: u32`. Métodos `add_group()`, `is_in_group()`, `has_privilege()`, `enable_privilege()`, `disable_privilege()`, `inherit_from()`. Admin token recibe `SE_ADMIN_PRIVILEGES`, user token solo `SE_CHANGE_NOTIFY`. `Token::inherit_from()` clona SID/groups/privileges/session_id del padre en procesos hijo.
- **test_false! macro** — Nueva macro de testing en `src/testing.rs`.
- **SAM docs** — `AGENTS.md` actualizado con tabla SAM y Token extendido.

### Changed

- `Token` ya no implementa `Copy` (solo `Clone`) por `Vec<Sid>`.
- 6 call sites actualizados: `*DEFAULT_ADMIN_TOKEN` → `.clone()`, `ep.token` → `.clone()`.
- Security tests: 12 → 23.

## v0.47.0 — 2026-06-28

### Added

- **B3.1 D9 Network I/O** — `\Device\Tcp` y `\Device\Udp` como objetos de dispositivo en el namespace NT5. `ObType::Socket=18` con creación vía `ob_create(Socket)` y operaciones vía `ob_set_info` (SocketConnect/Bind/Listen/Send/Close) y `ob_query_info` (SocketInfo/SocketAddr/TcpStatus/NicInfo).
- **B3.2 E3 TCP/IP stack** — Stack completo en kernel: Ethernet (14B header, FCS), ARP (64-entry cache, 300s timeout, static entries, request/reply), IPv4 (20B header, checksum, TTL), ICMP (echo request/reply con checksum), UDP (pseudo-header checksum), TCP (11-state machine, conn lifecycle, send/recv buffers).
- **e1000 NIC driver (kernel stub)** — Intel e1000 (82540EM/82543GC/82545EM/82574L) con detección PCI, MMIO BAR0, ring buffers RX(32)/TX(16), DMA polling, init en Phase 3.88.
- **e1000.nem (NEM v3 standalone driver)** — `drivers/e1000/` —  SYSTEM driver con PCI probe, MMIO init, registro via `hst_register_network_device`, callbacks send/poll para integración con kernel NIC registry. Compilación en `build.sh` y empaquetado en `create_neodos_image.py`.
- **hst_register_network_device/hst_unregister_network_device** — Nuevas HST exports para que drivers NEM registren NICs en el kernel via callbacks C ABI. Incluye bridge `NemNetworkDevice` que implementa `NetworkInterface`.
- **KWait network reasons** — `WaitReason::SocketRead/SocketConnect/SocketAccept` con magics `0x0009_*` para bloqueo en operaciones de red.
- **17 kernel tests** — MAC/IPv4 addr, ARP cache, TCP lifecycle, ICMP echo reply, socket manager, UDP header, NIC registry.
- **EVENT_NETWORK_PACKET=17** — Nuevo tipo de evento para notificar paquetes de red recibidos.

### Changed

- **ObType::Socket=18** añadido al Object Manager.
- **ObInfoClass** — SocketInfo(17), SocketAddr(18), TcpStatus(19), NicInfo(20).
- **ObSetInfoClass** — SocketConnect(18), SocketBind(19), SocketListen(20), SocketSend(21), SocketClose(22).
- **Kernel version bump** — v0.46.2 → v0.47.0.
- **Hotreload ResourceType** — añadido NetworkDevice=1.
- **AGENTS.md** — v0.47 con documentación completa del subsistema de red.

## v0.46.2 — 2026-06-27

### Added

- **A5.3 AHCI NCQ** — Native Command Queuing en AHCI: FPDMA QUEUED READ (0x60) / WRITE (0x61), tag-based dispatch con 32 slots, batch issue concurrente, fallback a legacy DMA EXT sin NCQ.

### Removed

- **`driver_loader.rs` (128 líneas)** — Eliminado del kernel. LOADNEM/UNLOADNEM ya estaban migrados a `loadnem.nxe` (Ring 3, `ob_create(Driver)`/`sys_driver_unload`). NEMLIST migrado a `ndreg.nxe LIST` (Ring 3, `ob_query_info(Drivers)`). La lógica de carga manual ya residía en `nem/loader.rs` + `boot_loader/` + `hotreload.rs`. Todas las funciones eran dead code sin callers.
  - `irp::IrpTagMap`: per-device [Option<IrpId>; 32] con alloc_tag/free/lookup para dispatch out-of-order.
  - `boot_ahci.rs`: detección NCQ vía IDENTIFY DEVICE word 76 bit 8, `ncq_batch_xfer()` batch de 32 comandos, `ncq_submit_irp_batch()` batch IRP, tag-based `poll_irp()`.
  - `drivers/ahci/src/lib.rs` (NEM): per-slot buffers (32×2), NCQ path en read/write, `ahci_ncq_batch_read` export, detección NCQ por puerto.
  - 5 tests: 32 concurrent dispatch, tag-based completion, fallback, out-of-order, stress 100 cycles.

## v0.46.1 — 2026-06-27

### Added

- **NeoMem v0.1** — Nueva herramienta de diagnóstico de memoria (`neomem.nxe`) que reemplaza `mem.nxe`. Muestra memoria física, kernel heap, memoria de usuario y estadísticas de paginación.
- **MemoryStats extendido** — `MemoryStats` struct ampliado de 6 a 15 campos: kernel_heap_total/used/free, user_memory_total/used/free, total/free/used_pages. Backward compatible via size-based dispatch en handler.
- **Slab allocator stats** — `SlabAllocator::usage()` expone páginas, capacidad, objetos asignados y bytes usados.
- **Buddy allocator total_frames()** — Nueva API pública para obtener el total de frames gestionados.
- **used_heap_slots()** — Contador de slots de heap de usuario activos en `paging.rs`.
- **System Tools roadmap** — Nueva sección en `docs/IMPROVEMENTS.md` con hoja de ruta completa del ecosistema de herramientas administrativas (NeoMem, NeoTop, NeoTask, NeoCfg, NeoLog, NeoStat, NeoFS, NeocCtl, NeoDebug).

### Fixed

- **GPF handler** — Añadida detección de `cs=0x8 rip=user` (contexto corrompido en salida de proceso). Si el RIP está en la ventana de usuario (0x400000-0x2400000), se trata como excepción de usuario y se mata el proceso en lugar de panic del kernel. El fix previene el kernel panic cuando el scheduler restaura un CS incorrecto tras `sys_exit`.
- **OB-046 process lifecycle** — `cleanup_terminated_process(pid)` era llamado en `handler_ob_wait` inmediatamente tras `kwait_block()`, pero `kwait_block` retorna antes del context switch — el hijo (recién creado, Ready en run queue) era destruido antes de ejecutarse. Fix: handler_exit difiere reciclaje del EPROCESS vía work_queue; handler_ob_wait hace check-and-block atómico bajo scheduler lock para evitar race condition.
- **handler_close pipe ref leak** — `handler_close` no decrementaba `PIPE_MANAGER.dec_read_ref`/`dec_write_ref` para pipe handles, causando leak de buffers al hacer close normal. Fix: añadidos decrementos de ref antes de marcar handle como closed.
- **Thread ObType::Process → ObType::Thread** — `add_ring3_process` y `add_thread_to_process` registraban kthread como `ObType::Process` en vez de `ObType::Thread`.
- **Stress test** — `scripts/stress_300.py` añadido: 300 comandos variados sobre NeoShell sin crash.

### Changed

- **userbin/mem/** → **userbin/neomem/** — El directorio del binario se renombró. `mem.nxe` reemplazado por `neomem.nxe`.

## v0.46.0 — 2026-06-27

### Added

- **Timer Object (OBF-10)** — `ObType::Timer=15` completado. `ob_create(Timer, period_ms)` via RAX 61, `ob_set_info(TimerStart/TimerCancel)` via RAX 63, `ob_wait(Timer)` via RAX 65. Timer manager con soporte oneshot y periódico, integrado con el tick del timer (HPET/PIT a 1 KHz). 6 tests.
- **Semaphore Object (OBF-11)** — `ObType::Semaphore=14` completado. `ob_create(Semaphore, initial_count, max_count)` via RAX 61, `ob_set_info(SemaphoreRelease)` via RAX 63, `ob_wait(Semaphore)` via RAX 65. Semaphore manager con wait decrement y release con wake de waiters. 8 tests.
- **Section Object (OBF-12)** — `ObType::Section=17` completado. `ob_create(Section, size, prot)` via RAX 61, `ob_set_info(SectionMapView/SectionUnmapView)` via RAX 63. Mapea vistas en la región mmap (0x21000000+), con split de 2 MB pages y cleanup automático en destroy. 5 tests.
- **KWait Semaphore variant** — `WaitReason::Semaphore { sem_id }` con `MAGIC_SEMAPHORE_BASE=0x0008_0000`. Timer variant cambiada de `timeout_ms` a `timer_id` para soporte multi-instancia.
- **ObSetInfoClass extensions** — `TimerStart=10`, `TimerCancel=11`, `SemaphoreRelease=12`, `SectionMapView=13`, `SectionUnmapView=14`.
- **32 nuevos tests** — timer (6), semaphore (8), section (5), kwait timer+semaphore (4), ob init (1). Total: 560 tests.
- **Section mapped pages** — usa `mmap_alloc_page()` en región 0x21000000+ con split de 2 MB pages automático.

### Changed

- **pipe.rs movido** — de `src/pipe.rs` a `src/object/pipe.rs` como submodule de `object/`. Todas las referencias actualizadas de `crate::pipe::` a `crate::object::pipe::`.
- **Tres nuevos módulos** — `src/object/timer.rs`, `src/object/semaphore.rs`, `src/object/section.rs` con managers + ObOperations + test suites.
- **Kernel version bump** — v0.44.0 → v0.46.0.
- **MAX_TESTS** — 530 → 560.
- **ObSetInfoClass** — añadidos 5 nuevos valores enum (TimerStart, TimerCancel, SemaphoreRelease, SectionMapView, SectionUnmapView).

### Architecture

- **Fase 2 Objectification completada** — Timer, Semaphore, Section como ObObjects con lifecycle gestionado por el Object Manager (ObOperations::on_destroy para cleanup automático).
- **Timer integrado con timer tick** — `object::timer::tick()` llamado desde `timer_handler_inner` en cada interrupción de timer.
- **Sección mapea en mmap region** — las vistas de sección se alojan en la región mmap compartida, con soporte de split de páginas de 2 MB y TLB shootdown.

## v0.44.7 — 2026-06-27

### Added

- **ObInfoClass enums completados** — `CpuInfo=7`, `ReadContent=15`, `VolumeLabel=16` añadidos a `ObInfoClass` (kernel + libneodos).
- **ObSetInfoClass enums completados** — `ProcessTerminate=4`, `VfsRename=6`, `WriteContent=7`, `SetCwd=8`, `SetVolumeLabel=9` añadidos.
- **KWait integration in waitpid** — `handler_waitpid` now uses `kwait_block(ChildExit)` instead of busy-loop `sti; hlt`, enabling proper blocking and wake via `ChildExit` magic.
- **SSDT ABI v7 cleanup** — Removed dead syscall slots (RAX 14, 15, 50) from SSDT and `SyscallNum` enum. `validate_abi()` simplified — no more reserved slot checks. 32 active handlers down from 40.
- **Exit-to-kernel wakes KWait waiters** — `handler_exit` now broadcasts `WaitReason::ChildExit` to any thread blocking on the exiting PID, enabling proper process join.

### Changed

- **Kernel handlers use enum variants** — `handler_ob_query_info` and `handler_ob_set_info` match arms replaced from raw `0..16` literals to `_ if info_class == ObInfoClass::Name as u32 =>` pattern guards.
- **libneodos ABI_VERSION 6→7** — Dead wrappers removed: `sys_writefile`, `sys_chdir`, `sys_chdir_parent`, `sys_readdir`, `sys_mkdir`, `sys_unlink`, `sys_rmdir`, `sys_rename`, `sys_waitpid`. AbiTable struct trimmed from 62→46 fields.
- **libneodos-nxl modularized** — `libneodos-nxl/src/main.rs` split into separate modules (`syscall.rs`, `io.rs`, `fs.rs`, `process.rs`, `mem.rs`, `error.rs`). Dead nxl_sys_* function stubs removed.
- **NXL AbiTable v7** — Mirrors libneodos: removed dead syscall entries (`sys_writefile`, `sys_pipe`, `sys_dup2`, `sys_waitpid`, `sys_chdir`, `sys_chdir_parent`, `sys_readdir`, `sys_mkdir`, `sys_unlink`, `sys_rmdir`, `sys_rename`). Fields trimmed from 62→46.
- **AGENTS.md** — Syscall table updated with "Estado" column. "Estado Objectification" table added. User binaries descriptions updated to Ob API.
- **docs/ARCHITECTURE.md** — KOBJ, LOADNEM, NDREG descriptions updated to Ob API.
- **docs/IMPROVEMENTS.md** — Items 117-121 updated. AI-5 marked completed. "Objectification Roadmap" section added (~190 lines).
- **docs/syscalls.md** — ABI v7: removed dead syscalls, documented all remaining with correct ABI.

### Removed

- **Dead syscall handlers** — `handler_ndreg` (RAX 50), `Ioctl` (RAX 14), `RegisterDevice` (RAX 15) removed from SSDT.
- **Dead structs** — `KObjEntryRaw`, `DriveInfoRaw`, `DriverInfoRaw` moved to local scope near their sole users in `handler_ob_query_info`.
- **libneodos wrappers (9)** — `sys_writefile`, `sys_chdir`, `sys_chdir_parent`, `sys_readdir`, `sys_mkdir`, `sys_unlink`, `sys_rmdir`, `sys_rename`, `sys_waitpid`.
- **Thread Object via Ob API** — `ob_create(Thread)` crea KTHREAD, `ob_wait(Thread)` via KWait, `ob_set_info(ThreadPriority)` para thread específico. RAX 22/23 eliminados del SSDT. `libneodos::ob_thread_create/join/set_priority` wrappers.
- **cpuinfo.nxe** — ahora muestra PROCESS INFORMATION (PID, PPID, prioridad, threads, estado) via `ob_open("\Ob\Process\{pid}")`.
- **neotop.nxe** — monitor de sistema Ring 3: lista procesos con PID/PPID/prioridad/threads/estado + barra de memoria vía console.nxl. Modo `/W` watch con refresco cada ~1s. Inode 67.
- **libmath-nxl modularizado** — `src/main.rs` dividido en `main.rs` (entry+export table) + `math.rs` (funciones puras + `MathAbiTable`). Misma ABI, mismo binario.

## v0.44.5 — 2026-06-26

### Added

- **libconsole-nxl** (`console.nxl`, inode 64) — reusable Ring 3 console library: readline, history (32-entry circular buffer), TAB completion handler registry, progress bars. Export table v2.
- **libneodos::console** — lazy-loaded wrapper (`libneodos/src/console.rs`) for console.nxl. Provides `read_byte()`, `history_add/prev/next/reset/get_count/get_entry`, `register_completion`, `progress_*`.
- **progress.nxe** — standalone progress bar demo binary (inode 65).
- **ANSI escape support** — CUU (ESC[A), CUD (ESC[B), CUF (ESC[C), CUB (ESC[D), CHA (ESC[G) in kernel console (`neodos-kernel/src/console.rs`).
- **NXL reuse check** — `nxl_load()` returns existing base if NXL already loaded, preventing double-load on repeated `sys_loadlib`.
- **Serial flush()** — `SerialPort::flush()` waits for transmitter empty (LSR bit 6). Called after every `write_str`.
- **Syscalls 67–76 documented** — `sys_ob_logon` through `sys_ob_consent_response` with architecture rule in AGENTS.md.

### Changed

- **neoshell refactored** — history (↑/↓) and TAB completion migrated from inline code to `console.nxl`. Shell still handles echo/display directly (proven reliable). Internal `history` arrays removed.
- **Serial FIFO disabled** — FCR set to 0x06 (disable FIFO, clear TX+RX) instead of 0xC7 (14-byte threshold) to prevent serial output buffering loss in QEMU.
- **Scheduler aging** — `serial_println!` removed from timer ISR to eliminate `[SCHED]` serial log interleaving.

### Fixed

- **Serial output loss in QEMU** — small writes (<150 bytes) no longer lost due to FIFO buffering. `flush()` ensures transmitter is empty before releasing lock.

## v0.44.3 — 2026-06-26

### Added

- **A4.4 Input Subsystem Redesign** — `src/input/` directory with `InputManager`, 4 VT queues (`VtInputQueue`), per-VT input routing. `switch_vt()` via Alt+F1-F4 keyboard handler. Per-process `vt_num` in EPROCESS, inherited from parent.
- **B4.5 Virtual Terminals** — Console state save/restore per VT (`ConsoleState`), framebuffer shadow redraw on switch (`VtShadowBuffer`). `\Global\Info\VtInfo` Ob object for reading/setting VT number.
- **Syscall 11 (readfile) restored** — Re-registered in SSDT for NXL `sys_readfile` compatibility.
- **8 VT tests** — input_vt_switch_framebuffer, input_vt_independent_queues, input_vt_rapid_switching, input_4vt_concurrent_stress, input_event_bus_dispatch_vt, vt_switch_alt_f1_f2, vt_independent_input, vt_framebuffer_swap.
- **docs/AUDIT_REPORT.md** — Comprehensive architectural audit covering 11 areas: architecture, kernel core, syscalls, Ob, URN, userland, drivers, VFS, documentation, testing. Identifies 3 critical SMP-unsafe bugs, 7 architectural issues, and 4 documentation gaps.

### Changed

- **`src/input.rs`** → `src/input/` directory (mod.rs, vt.rs, manager.rs)
- **`handler_read`** reads from per-VT queue based on process's `vt_num`
- **Banner shows `[VTn]`** — NeoShell version display includes current VT number

## v0.44.2 — 2026-06-26

### Fixed

- **exit_to_kernel race** — `request_exit_to_kernel()` ahora solo se activa cuando `pid == current_wait_pid()`. Evita que procesos hijo (ej. help.nxe, ndreg.nxe) al hacer `sys_exit` activen `exit_to_kernel` y hagan creer a NeoInit que el shell terminó. El shell ya no respawnea tras cada comando.
- **handler_ob_create(PROCESS) path** — Se añadió `strip_prefix("\\Global\\FileSystem\\")` antes de llamar `vfs.resolve_path()`. Los comandos .NXE ya no daban "Bad command or file name" cuando el shell los invocaba con paths Ob completos.
- **ob_set_info(VfsRename) namespace** — Al renombrar, ahora limpia la entrada namespace anterior y crea la nueva. Usa `buf_size` en vez de `copy_user_string` (sin null terminator). Previene entradas huérfanas en `\Global\FileSystem\`.
- **handler_ob_destroy stale namespace** — Remueve la entrada namespace después de destruir un objeto VFS. `dir_exists`/`file_exists` ya no encuentran entradas obsoletas.
- **create_directory no auto-crea padres** — Si un directorio padre no existe, retorna `OB_NOT_FOUND` en vez de crearlo automáticamente.
- **vfs::rename leaf extraction** — Extrae solo el nombre de archivo (leaf) del `new_name`, en vez de pasar el path completo al FS subyacente.
- **rename_file OOB bounds** — Los límites `min(255)` cambiados a `min(DIR_ENTRY_SIZE - 7)`. Previene `range end index 518 out of range for slice of length 512` al renombrar archivos.
- **ObType::Driver queryable** — `handler_ob_query_info(class=12)` ahora acepta `ObType::Driver` individual (no solo el bulk `\Global\Info\Drivers`).
- **Test corrections** — `syscall_table_validation_boot` actualizado con ASSIGNED/RESERVED correctos. `ob_set_info_name_too_long` espera 64 (OB_NAME_LEN=128).

## v0.44.2 — 2026-06-23

### Added

- **OB-015 (legacy paths via Ob)** — `sys_open` ahora convierte `C:\...` paths a `\Global\FileSystem\C:\...` y resuelve mediante `ob_open_path`, aplicando SeAccessCheck.
- **OB-018 (URN todos schemes via Ob)** — `urn_open` implementado para todos los 4 schemes (file, device, registry, kobj) mediante `ob_open_path`. Namespace `\Registry` creado en `init_object_namespace`.
- **OB-020 (ObWait multi-type)** — `handler_ob_wait` extendido para soportar `PipeRead`, `Event`, `Timer` además de `ChildExit`. Quick non-blocking peek para pipes.
- **OB-025 (URN frontend completo)** — File scheme migrado de VFS directo a `ob_open_path("\Global\FileSystem\...")`. Registry/kobj schemes implementados via Ob namespace.
- **OB-030 (SeAccessCheck en todas las rutas)** — `check_legacy_path_access()` helper añadido. Security checks en `sys_spawn` (ACCESS_EXECUTE), `sys_mkdir` (ACCESS_WRITE), `sys_unlink`/`sys_rmdir` (ACCESS_DELETE), `sys_rename` (ACCESS_WRITE|DELETE).
- **OB-031 (KWait full integration)** — Pipe blocking (`block_current_for_pipe`, `wake_pipe_readers`) y ThreadJoin (`block_current_for_thread`, `wake_thread_joiner`) migrados de ad-hoc magic numbers a KWait. `handler_thread_join` refactorizado.
- **OB-046 (processes as ObObjects)** — `Eprocess.ob_id` añadido. Procesos registrados como `ObType::Process` en `\Process\<pid>`. Cleanup en `recycle_terminated` y `kill_pid`.

### Changed

- **URN file scheme** — Ya no usa VFS directamente; todo resuelve via `ob_open_path` con security checks.
- **Scheduler** — `add_ring3_process` registra EPROCESS en Ob namespace. `recycle_terminated`/`kill_pid` limpian ObObject.
- **Pipe blocking** — Usa `kwait_block/kwait_wake` con `WaitReason::PipeRead` en vez de ad-hoc `0xFFFF_0000` magic.
- **Thread join** — Usa `kwait_block/kwait_wake` con `WaitReason::ThreadJoin` en vez de ad-hoc `0x8000_0000` magic.
- **Syscall table test** — Actualizado: RAX 48, 51, 52 marcados como RESERVED (migrados a Ob).
- **Test count** — `pipe_block_current_wake` → `pipe_block_current_wake_kwait` (usa KWait magic).

## v0.44.1 — 2026-06-23

### Added

- **OB-020 (sys_ob_wait RAX=65)** — `handler_ob_wait` con integración KWait. Soporta wait simple sobre objetos Process (ChildExit). `kwait_wake` llamado desde scheduler `wake_waiters`.
- **libneodos sys_ob_wait** + NXL export.

### Changed

- **OB-024 (HandleEntry cleanup)** — Eliminados campos `kind`, `id`, `extra` de `HandleEntry`. Stdio fds usan ObId sentinel. Pipe read/write discriminados via offset (0=read, 1=write). Drive index almacenado en flags del ObObject. Todos los consumidores migrados a métodos helper (`is_pipe_read()`, `obj_type()`, `native_id()`, `drive()`).
- **OB-001/OB-010/OB-011/OB-012/OB-013/OB-014 (Object Manager syscalls)** — `sys_ob_open` (RAX=60), `sys_ob_create` (61), `sys_ob_query_info` (62), `sys_ob_set_info` (63), `sys_ob_enum` (64) fully implemented and callable from user mode.
- **libneodos Ob API** — `ObBasicInfo`, `ObEnumEntry`, `ObProcessInfo` structs + `sys_ob_open/create/query/set/enum` wrappers + `ob_access` constants.
- **libneodos-nxl Ob exports** — 5 new AbiTable entries + version 5.
- **`ob_open_path` auto-create directories** — `src/object/mod.rs`: when a namespace path is a valid directory without an object entry, an `ObObject` is created on-the-fly and inserted, enabling `ObOpen` on namespace directories.
- **`ob_is_directory()`** — `src/kobj/namespace.rs`: public method to check if a namespace path exists as a directory node.
- **ProcessTerminate info class** — `handler_ob_set_info` class 4 terminates a process via `ObSetInfo(fd, ProcessTerminate)`.
- **`ps.nxe` migrado a Ob** — usa `ObOpen("\Ob\Process")` + `ObEnum` + `ObQueryInfo(Process)` para mostrar datos reales (PID, PPID, prioridad, thread_count, estado).
- **`kobj.nxe` migrado a Ob** — usa `ObOpen("\Ob")` + `ObEnum` para mostrar el namespace Ob jerárquico.
- **`pri.nxe` migrado a Ob** — usa `ObOpen("\Ob\Process\eproc/<pid>")` + `ObSetInfo(ProcessPriority)`.
- **`kill.nxe` migrado a Ob** — usa `ObOpen(...)` + `ObSetInfo(ProcessTerminate)`.

### Changed

- `libneodos/src/syscall.rs`: all Ob wrappers use safe asm macros with temp register copy to prevent register overlap in PIE mode.

## v0.44.0 — 2026-06-23

### Added

- **ASLR v1 (Address Space Layout Randomization)** — PIE user binaries (ET_DYN) loaded at random slot base addresses within the user window (0x400000..0x2400000, 32 slots × 128 KB).
- **RDRAND entropy source** — `src/hal/raw/cpu.rs`: `raw_rdrand()` + `raw_has_rdrand()` inline asm. Safe wrapper `hal::rdrand()` with 10-retry loop and TSC fallback.
- **PIE ELF loading** — `src/elf.rs`: `load_offset: u64` parameter on `load_elf()`, `Elf64Dyn`/`Elf64Rela` structs, `find_rela_dyn()`/`apply_rela_relocations()` helpers, `R_X86_64_RELATIVE` relocation support (3 entries in neoshell binary).
- **ASLR slot allocator** — `src/arch/x64/paging.rs`: `alloc_user_slot()` picks random free slot via RDRAND/TSC, `free_user_slot()` for error cleanup.
- **PIE user binaries** — All 30+ user binaries compiled as position-independent (`. = 0` in linker script, `relocation-model=pie`, `-pie` flag). `user.ld` base address changed from 0x400000 to 0.
- **Per-slot process loading** — NeoInit and `handler_spawn` allocate random slots; no save/restore needed (each process lives in its own slot).
- **5 new ELF tests** — 4 PIE-specific (load with offset, accept zero vaddr with offset, offset out of user window, overlapping segments with offset) + 1 additional coverage.

### Changed

- **ELF loader** — `load_elf()` now takes `load_offset: u64` parameter (backward compatible, existing callers pass 0).
- **User window slot allocation** — `alloc_user_slot()` uses RDRAND (entropy) with TSC fallback instead of first-fit sequential.
- **Shell `spawn` flow** — `handler_spawn` allocates slot before loading, passes `slot.code_base` as load_offset, applies RELA relocations at load time.
- **Cmdtest loading** — `main.rs` loads cmdtest via slot instead of raw offset 0, fixing PIE loading for user-mode tests.

### ABI Notes

- ASLR v1 uses shared identity-mapped page table (single CR3) — no per-process page tables in v1.
- User window: 0x400000..0x2400000 (32 MB), 32 slots of 128 KB each (64 KB code + 64 KB stack).
- Heap slots extend from 0x10000000 (16 × 2 MB), unchanged.

---

## v0.43.0 — 2026-06-23

### Added

- **SeAccessCheck NT-compatible (ACE order NT-correct)** — `src/security/access.rs`: `check_dacl()` two-pass: Deny ACEs evaluated first, Allow ACEs second. `src/security/acl.rs`: `insert_ace_canonical()` maintains canonical deny-first order. 3 new tests.
- **sys_poll (RAX=59)** — `handler_poll()` with PollFd struct (fd, events, revents). POLLIN/POLLOUT/POLLHUP/POLLERR. Supports stdin, stdout/stderr, pipes, files, dirs. User-level syscall.
- **Pipe/IRP protocol freeze** — FROZEN ABI v0.43 markers in `pipe.rs` and `irp/mod.rs` with documented protocol invariants.
- **Pipe poll helpers** — `pipe_peek_read_ready()`, `pipe_peek_write_closed()`, `pipe_peek_read_closed()` public functions for non-blocking pipe state inspection.
- **509 kernel tests** (+8 from v0.42: 3 security, 5 frozen ABI).

### Changed

- **SeAccessCheck**: ACE iteration now NT-correct — all Deny ACEs processed first regardless of position in ACL.

### ABI Freeze (v0.43)

- Pipe protocol: alloc/read/write/refcount/blocking magic (0xFFFF_0000)
- IRP protocol: pool (64 slots), completion/dispatch/blocking magic (0xAAAA_0000)
- Driver error codes (12 existing codes frozen)
- Pipe refcount protocol (dup2/close behavior)

---

## v0.42.0 — 2026-06-22

### Added

- **B9.9 FSCK syscall (RAX=55)** — `sys_fsck`: Run filesystem integrity check from Ring 3 via `userbin/fsck/` → `fsck.nxe`. Wrapper en `libneodos::syscall::sys_fsck()`. Retorna `FsckStats` struct.
- **B9.11 NDREG syscall (RAX=56)** — `sys_driver_enum`: Enumerate registered NEM drivers from Ring 3 via `userbin/ndreg/` → `ndreg.nxe`. Soporta LIST, SHOW, QUERY, RUNTIME.
- **B9.12 LOADNEM syscalls** — `sys_driver_load` (RAX=57) + `sys_driver_unload` (RAX=58, admin): Load/unload NEM drivers from Ring 3 via `userbin/loadnem/` → `loadnem.nxe`.
- **Ring 0 cleanup**: Eliminados comandos CALL, NDREG, LOADNEM, NEMLIST, FSCK del kernel shell. Solo RUN y CRASH permanecen en Ring 0.
- **Unified Wait Engine (KWait)** — `src/kwait/mod.rs`: Nueva abstracción de espera bloqueante que unifica todos los mecanismos ad-hoc. `WaitReason` enum con 7 variantes (PipeRead, IrpComplete, ThreadJoin, ChildExit, Event, Timer, Alertable). `kwait_block(reason)` / `kwait_wake(reason)` API. Magic encoding único por tipo. 10 tests.
- **ABI Freeze v0.42** — `src/abi_freeze.rs`: Sistema de verificación de interfaces congeladas. Verifica valores de 15 event types (0–15), 12 capability flags (bits 0–11), y KWait magic tags. Llamado en boot Phase 3.9 (panic si hay violación). 4 tests.
- **ABI freeze markers** — `src/eventbus/mod.rs`: Event types 0–15 marcados FROZEN v0.42. `src/drivers/caps.rs`: Capability flags bits 0–11 marcados FROZEN v0.42. `src/interrupts/ioapic.rs`: API pública marcada FROZEN v0.42.
- **HandleEntry full Object Manager integration** — `src/handle.rs`: Todos los constructores de HandleEntry (`pipe_read`, `pipe_write`, `file`, `device`, `event`, `dir`) ahora crean objetos en el Object Manager via `ob_create_object()`. Nuevo método `HandleEntry::close()` que llama `ob_close_object()`. Helper methods `is_open()`, `is_pipe()`, `is_file()`, `is_dir()`, etc.
- **pci.nem ECAM MMIO** — `drivers/pci/src/lib.rs`: Migrado de legacy PIO (0xCF8/0xCFC) a ECAM MMIO. 3 nuevas exportaciones `hst_ecam_is_active/read_dword/write_dword` en `v3loader.rs` con check `CAP_MMIO`. `driver_init()` detecta ECAM al arranque, fallback PIO transparente. QEMU actualizado a `-machine q35` para ECAM real. Tests de máquina actualizados para Q35.

### Changed

- `Cargo.toml`: version `0.40.0` → `0.42.0`
- `src/handle.rs`: HandleEntry.set_object_id() añadido para migración progresiva. Todos los constructores establecen `object_id` automáticamente.
- `src/eventbus/mod.rs`: Comentarios ABI FROZEN, valores 0–15 protegidos.
- `src/drivers/caps.rs`: Comentarios ABI FROZEN, bits 0–11 protegidos.
- `src/interrupts/ioapic.rs`: Comentarios ABI FROZEN en cabecera del módulo.

### ABI Freeze (v0.42)

| Interfaz | Estado | Notas |
| ---------- | -------- | ------- |
| Event types 0–15 | FROZEN | No reasignar. Añadir nuevos en 16+. |
| Event struct (56 bytes) | FROZEN | No cambiar layout repr(C). |
| Capability flags (bits 0–11) | FROZEN | No reasignar bits. Añadir en bit 12+. |
| IOAPIC public API | FROZEN | init, is_active, mask/unmask_irq, route_pci_vector, eoi_irq. |
| KWait WaitReason variants | FROZEN | No reordenar/eliminar. Añadir al final. |

## v0.41.0 — 2026-06-22

### Added

- **OB-001. Módulo base Object Manager** — `src/object/mod.rs`, `src/object/types.rs`: `ObObject`, `ObObjectTable`, `ObOperations` trait, `ObType` (16 tipos), `ObId`, `ObError`. API: `ob_create_object`, `ob_destroy_object`, `ob_lookup`, `ob_open_object`, `ob_close_object`, `ob_reference`, `ob_dereference`, `ob_enum_snapshot`. 10 tests.
- **OB-002. HandleEntry object_id** — `src/handle.rs`: nuevo campo `object_id: u64` en `HandleEntry`. Inicializado a 0 en todos los constructores. Migración progresiva hacia Object Manager.
- **OB-003. KOBJ → ObObjectTable** — `src/kobj/mod.rs`: refactorizado para delegar en `ObObjectTable` internamente. `kobj_register()` crea `ObObject`, `kobj_unregister()` lo destruye. API pública sin cambios. 8 tests legacy intactos.
- **OB-004. sys_close como primer wrapper Ob** — `src/syscall/mod.rs`: `handler_close` refactorizado para llamar a `ob_close_object(handle.object_id)` eliminando el `match entry.kind`. `ob_close_object` auto-destroy al llegar a refcount 0. Tests: 4 (ob_close_object_auto_destroy, ob_close_object_keeps_alive_with_refs, handler_close_file, handler_close_pipe).
- **OB-005. init_object_manager en boot phase** — `src/object/mod.rs`: `init_object_manager()` ahora crea el directorio raíz `\` y 9 entradas de tipo base en el Object Manager. Llamado desde Phase 2.759. Tests: 2 (ob_init_root_directory, ob_init_type_entries).

### Changed

- `src/object/mod.rs`: re-exporta `ObError`, `ObId`, `ObType`, `OB_NAME_LEN`, `ObObjectSnapshot`.
- `src/kobj/mod.rs`: `KObjType` convertido a `ObType` internamente; `KObjEntry` es wrapper snapshot de `ObObject`; `KObjId = ObId`.
- **Slab&lt;T&gt; contenedor** — `src/slab_container.rs`: nuevo, generic slab container con `insert`, `get_by_idx`, `remove_by_idx`, `set`, `iter`. 5 tests.
- **Scheduler Vec dinámico** — `src/scheduler/mod.rs`: `eprocesses` y `kthreads` cambiados de `[Option<...>; N]` a `Vec<Option<...>>`. Sin límites fijos (antes 16/32). `alloc_eprocess_slot`/`alloc_kthread_slot` crecen el Vec si lleno.
- **Pipe buffers dinámicos + MAX_PIPES** — `src/pipe.rs`: `PipeInner.buf` es `Box<[u8; 4096]>` (heap). `PipeManager.pipes` es `Vec<Option<Mutex<PipeInner>>>`. Añadido `MAX_PIPES = 16` para evitar heap exhaustion. Fix reentrancy deadlock en `alloc()` y `maybe_free_pipe()`.
- **Shell pipeline (pipe operator `|`)** — `userbin/neoshell/src/main.rs`: soporte para pipelines `cmd1 | cmd2 | cmd3` con pipes nativos, redirección de stdin/stdout, hasta 16 comandos encadenados.

## v0.40.3 — 2026-06-22

### Fixed

- **AHCI reclaim** — `boot_ahci.rs`: guarda `clb`/`fb` en `BOOT_AHCI_INFO` y los restaura en `reclaim_ahci_port()`. El driver NEM AHCI (Phase 3.85) sobrescribía PORT_CLB/PORT_FB, rompiendo el DMA de BootAhci para la carga del NXL en Phase 3.87.

### Changed

- **Ring 0 → Ring 3**: Eliminados de la shell Ring 0 los comandos `KEYB`, `PS`, `PRI`, `DRIVES`, `KILL`, `HELP`, `LABEL`. Todos tienen equivalentes Ring 3 (`keyb.nxe`, `ps.nxe`, `pri.nxe`, `drives.nxe`, `kill.nxe`, `corehelp.nxe`, `label.nxe`).
- **Syscall `SetVolumeLabel` (RAX=54)**: Nueva syscall para cambiar la etiqueta del volumen desde Ring 3. Wrapper en `libneodos`.

### Added

- **label.nxe**: Nuevo binario Ring 3 para el comando `LABEL` (muestra y cambia etiqueta del volumen). Incluido en la imagen del FS.
- **Test `ring0_call_still_dispatched`, `ring0_run_still_dispatched`, `ring0_ndreg_still_dispatched`**: Reemplazan los tests de HELP eliminados.

## v0.40.0 — 2026-06-22

### Added

- **Buddy bitmap dinámico (>4GB)** — `src/memory/buddy.rs`: bitmap dinámico (heap allocated) en vez de `[u64; 16384]`. Calcula tamaño de `phys_max`. Fallback a 4GB tracking si no hay páginas contiguas. `LEGACY_BITMAP_WORDS=16384`.
- **User window 32MB** — `USER_LIMIT` expandido de `0x0080_0000` a `0x0240_0000` (4MB→32MB). Slot count: 32→256. Kernel heap reubicado a `0x0240_0000` (36MB). Kernel load address movida a `0x4000000` (64MB) para evitar solapamiento con user window.
- **Static buffers→heap** — `BootAhci` búferes DMA (`cmd_list`, `recv_fis`, `cmd_table`, `dma_buf`) ahora heap-allocados via `alloc_zeroed`. `main.rs` CMD_BUF/BIN_BUF convertidos a `alloc::vec!`. Implementación `Drop` para liberación.

### Changed

- `src/memory/buddy.rs`: `BITMAP_WORDS` eliminado, `bitmap` es `*mut u64`, `init_bitmap()` separado de `init_from_regions()`
- `src/memory/mod.rs`: calcula y reserva páginas para bitmap dinámico desde la memory map UEFI
- `src/arch/x64/paging.rs`, `src/scheduler/address_space.rs`: USER_LIMIT=0x2400000
- `src/memory/layout.rs`, `src/allocator.rs`: kernel_heap en 0x2400000
- `kernel.ld`: kernel en 0x4000000
- `src/drivers/isolation.rs`: rangos de validación ajustados
- `src/syscall/mod.rs`: `is_user_ptr_valid()` y `handler_thread_create()` usan USER_LIMIT
- `src/elf.rs`: tests actualizados con nuevas direcciones
- `src/drivers/boot_ahci.rs`: búferes heap-allocados con alineación 1024/256/128
- `src/panic_classification.rs`, `src/testing.rs`: direcciones kernel actualizadas

### Tests

- 479 kernel tests (de 469) + 14 command tests

## v0.40.2 — 2026-06-22

### Added

- **X7. NeoDOS Object Manager (Ob)** — Documento de arquitectura y roadmap de implementación:
  - `docs/OBJECT_MANAGER_ARCHITECTURE.md`: Diseño completo del Object Manager que unifica Handles, KOBJ, URN y Security bajo una sola abstracción. Define ObObject, ObHandle, ObDirectory, ObOperations, integración con seguridad, y 6 nuevas syscalls (RAX 60–65).
  - `docs/IMPROVEMENTS.md`: Nueva sección X7 con 40 tests planificados, análisis de dependencias, impacto en archivos, métricas objetivo y riesgos.
  - Plan de implementación detallado dividido en 23 issues organizados en 4 versiones (v0.41→v1.0), con ~1920 líneas nuevas estimadas y 69 tests.

### Changed

- **AGENTS.md**: Updated priorities to include Ob milestones (v0.41–v1.0). Added reference to `OBJECT_MANAGER_ARCHITECTURE.md`.
- **IMPROVEMENTS.md**: Updated progress to 132/160 items. Added X7 section and Ob milestones to v0.41/v0.42/v0.50/v1.0 roadmap phases.

### Added

- **B9.4 PS** (`userbin/ps/`): Ring 3 `ps.nxe` — process listing via `sys_kobj_enum` (RAX=48). Shows PID, TID, name.
- **B9.5 KILL** (`userbin/kill/`): Ring 3 `kill.nxe` — terminate process by PID via `sys_kill_process` (RAX=52, admin).
- **B9.6 PRI** (`userbin/pri/`): Ring 3 `pri.nxe` — set process priority via `sys_set_priority` (RAX=51, admin).
- **B9.10 KEYB** (`userbin/keyb/`): Ring 3 `keyb.nxe` — change keyboard layout via `sys_set_keyboard_layout` (RAX=49).
- **B9.13 CALL**: Built-in batch execution in neoshell. Reads `.BAT` files via `sys_open`/`sys_readfile`, executes lines sequentially.
- **Syscall 49** (`handler_set_keyboard_layout`): Push `EVENT_KEYB_LAYOUT` event to Event Bus from Ring 3.
- **Syscall 51** (`handler_set_priority`, admin): Set process scheduling priority (0–3) from Ring 3.
- **Syscall 52** (`handler_kill_process`, admin): Terminate a process by PID from Ring 3.

### Changed

- **nEX**: `execute()` refactored into `execute_line()` for reuse by CALL batch execution.
- **AGENTS.md**: Updated syscall table with RAX 49, 51, 52, 53.
- **IMPROVEMENTS.md**: Marked B9.4, B9.5, B9.6, B9.10, B9.13 as completed (136/145 items).

## v0.40.1 — 2026-06-21

### Added

- **Cursor blink** (`neodos-kernel/src/console.rs`, `arch/x64/idt.rs`): Autoblink driven by the 1 KHz timer IRQ. Toggles `_` cursor every 18 ticks (~55 Hz) while enabled.
- **Syscall 53** (`sys_cursor_blink`): Enable/disable cursor blinking from Ring 3.
- **neoshell**: Calls `sys_cursor_blink(true)` on readline entry, `false` on exit.

### Fixed

- **Prompt** `C:>` → `C:\>`: `sys_getcwd` returns `n` bytes (no null), but `buf[..n-1]` stripped the trailing `\`. Fixed to `buf[..n]`.
- **Inode conflict**: NXE files at 37-40 collided with Packages/Users dirs. Moved to 56-59.

## v0.39.11 — 2026-06-21

### Removed

- **B9.2 SET command from Ring 0**: Deleted `neodos-kernel/src/shell/commands/set.rs`. Ring 0 no longer responds to SET. Ring 3 `neoshell.nxe` handles SET as built-in.
- **B9.3 EXIT/SHUTDOWN from Ring 0**: Deleted `neodos-kernel/src/shell/commands/shutdown.rs`. Ring 0 no longer responds to EXIT. Ring 3 `neoshell.nxe` handles EXIT and POWEROFF as built-ins invoking `sys_poweroff` (RAX=42).

### Added

- **Tests**: `ring0_set_removed` and `ring0_exit_removed` verify Ring 0 no longer dispatches SET/EXIT.

### Changed

- **AGENTS.md**: Updated test count to 469. Updated KERNEL.md to reflect Ring 3-only EXIT/POWEROFF.
- **IMPROVEMENTS.md**: Marked B9.2 and B9.3 as completed.

## v0.39.10 — 2026-06-21

### Added

- **B9.1 HELP command (Ring 0→Ring 3)** (`neodos-kernel/src/shell/commands/help.rs`, `userbin/corehelp/`):
  - Ring 0 HELP → stub que redirige a neoshell.
  - Ring 3 HELP NT-style: cada `.NXE` embebe descripción en `.rodata` entre `::HELP::`/`::END::` y responde a `/?`.
  - `HELP` escanea `C:\Programs\*.NXE` buscando `::HELP::`, extrae descripciones y lista comandos.
  - `HELP <cmd>` spawnea `<cmd>.NXE /?` via sys_spawn con pipe y captura la salida.
  - 17 `.NXE` actualizados con `/?` flag handling y `::HELP::` markers.
  - 4 kernel tests: `help_ring0_stub_output`, `help_ring0_stub_output_detail`, `help_ring0_stub_no_old_behavior`, `help_ring0_slash_question`.
- **B9.8 DRIVES syscall + user binary** (`neodos-kernel/src/syscall/mod.rs`, `userbin/drives/`):
  - `sys_get_drives` (RAX=33) handler: enumera unidades montadas con tipo de FS, etiqueta y tamaño.
  - `DriveInfo` struct ABI-stable en kernel y libneodos.
  - `FileSystem` trait extendido con `fs_type()` / `total_sectors()` (FAT32, NeoDOS, ISO9660, KDrive).
  - `drives.nxe`: Ring 3 DRIVES command que lista letra, FS type, label y tamaño.
- **libneodos wrappers**: `sys_pipe()` (RAX=5) y `sys_dup2()` (RAX=6) añadidos a `libneodos/src/syscall.rs`.

### Changed

- **AGENTS.md**: Updated to 467 tests in 46 suites. Added HELP (4), DRIVES binary. Updated corehelp description.
- **IMPROVEMENTS.md**: Marked B9.1 HELP and B9.8 DRIVES as completed.
- **testing.rs**: Registered 4 help tests.

## v0.39.9 — 2026-06-21

### Added

- **NT5.5 Unified Resource Namespace (URN)** (`neodos-kernel/src/urn/mod.rs`): Abstracción sobre NT5 Ob que unifica acceso a recursos heterogéneos bajo esquema `neodos://<scheme>/<path>`. Soporta schemas `device` (ObNamespace), `file` (VFS), `registry` y `kobj` (stubs). API: `urn_open()`, `urn_read()`, `urn_write()`, `urn_seek()`. 11 tests.
- **NT5.6 Virtual K:\ drive** (`neodos-kernel/src/vfs/kdrive.rs`): Drive virtual `K:\` que expone objetos NT5 internos como archivos de solo lectura via VFS. Directorios: `K:\Processes\` (info de PIDs), `K:\Drivers\` (info de NEM drivers), `K:\Memory\` (estadísticas), `K:\Interrupts\` (contadores). 12 tests.

### Changed

- **AGENTS.md**: Updated test count to 463 in 45 suites. Added URN and KDrive sections.
- **IMPROVEMENTS.md**: Marked NT5.5 y NT5.6 as completed.
- **testing.rs**: Registered URN (11 tests) + KDrive (12 tests).

## v0.39.8 — 2026-06-21

### Fixed

- **sys_exit GPF on `exit` command** (`neodos-kernel/src/syscall/mod.rs`, `neodos-kernel/src/arch/x64/idt.rs`):
  - `handler_exit` only called `request_exit_to_kernel()` when `pid == current_wait_pid()` (someone waiting via `sys_waitpid`). When no process was waiting, the asm trampoline returned to user mode via `iretq`, and the NXL's `nxl_sys_exit` executed the privileged `HLT` instruction, causing a GPF (error=0x0) at RIP in the DLL region.
  - **Fix 1**: Always call `request_exit_to_kernel()` when the last thread exits, regardless of `sys_waitpid` state. This ensures the asm handler always takes the `exit_to_kernel` path on `sys_exit`.
  - **Fix 2**: Added `is_thread_terminated()` check in the asm handler for non-last thread exits. When a non-last thread is terminated, `syscall_try_resched` is called to switch to the next runnable thread instead of returning to user mode.

### Changed

- **AGENTS.md**: Version bumped to v0.39.8. Clarified that neoshell Ring 3 TAB completion only covers built-in commands (CWD, SET, EXIT, POWEROFF), not PATH scanning for `.NXE` files.

### Removed

- **builtin_drivers.rs** (`neodos-kernel/src/drivers/builtin_drivers.rs`): Removed legacy stub built-in driver callbacks (null, echo, timer_listener). These were development stubs from the early NEM driver model. All actual drivers are now loaded as `.nem` files from NeoDOS FS.

## v0.39.7 — 2026-06-21

### Changed

- **IMPROVEMENTS.md**: Complete rewrite of NT alignment section. Restructured formatting and improved readability.

## v0.39.6 — 2026-06-21

### Changed

- **NeoDOS LSP refinements** (`neodos-lsp/src/cache.rs`, `database.rs`, `indexer.rs`):
  - `NeodosItemKind` enum replaces raw string type tags for better type safety.
  - Removed `ImportInfo` struct (unused).
  - Fixed whitespace and minor cleanup.
  - `main.rs`: Reduced dependency on `unwrap()`, improved fault tolerance.

## v0.39.5 — 2026-06-21

### Added

- **NeoDOS LSP** (`neodos-lsp/`): Language Server Protocol implementation for NeoDOS. See v0.39.4 entry for full description (merged concurrently).

## v0.39.4 — 2026-06-21

### Added

- **A2.1 — PCIe ECAM config space** (`src/hal/pci.rs`, `src/drivers/pci.rs`, `src/timers/hpet.rs`):
  - **MMIO ECAM**: Enhanced Configuration Access Mechanism (ECAM) based on ACPI MCFG table. Addressing: `ECAM_BASE + (bus<<20) + (dev<<15) + (func<<12) + offset`.
  - **MCFG table parsing**: Extended ACPI scanner in `hpet.rs` to locate MCFG table via RSDP → RSDT/XSDT. `get_ecam_info()` returns ECAM base address, segment, bus range.
  - **ECAM mapping**: `drivers::pci::init_ecam()` maps ECAM region as UC- (uncacheable) in page tables at Phase 2.3. Splits 2 MB huge pages into 4 KB PTEs for precise MMIO caching control.
  - **Dual path**: `drivers::pci::pci_config_read/write_*()` auto-select ECAM MMIO or legacy PIO (0xCF8/0xCFC) via `ecam_is_active()`. No MCFG → silent fallback with log warning.
  - **BAR utilities**: `read_bar()`, `read_bar64()`, `map_bar_mmio()` for PCI BAR MMIO mapping with size detection.
  - **Tests**: `ecam_base_default`, `ecam_address_calc`, `ecam_mcfg_table_parse`, `ecam_fallback_to_pio_if_no_mcfg`, `ecam_read_match_legacy_pio` (5 integration + 2 unit).
- **A2.2 — I/O APIC + MSI-X** (`src/interrupts/ioapic.rs`, `src/interrupts/msi.rs`, `src/hal/x64/irq.rs`):
  - **I/O APIC init**: Detects I/O APIC from ACPI MADT table. Reads IOAPICID/IOAPICVER for version and pin count. Masks all redirection entries initially.
  - **ISA IRQ routing**: Routes timer (IRQ0→vec32), keyboard (IRQ1→vec33), serial (IRQ4→vec36), PS/2 mouse (IRQ12→vec44) via IOAPIC pins. Respects MADT ISA interrupt source overrides (polarity, trigger mode). Unused IRQs stay masked.
  - **PIC disable**: On IOAPIC init success, masks all PIC IRQs via ports 0x21/0xA1. `ack_irq()` uses APIC EOI (via Local APIC MMIO) for all vectors when IOAPIC is active, skipping PIC PIO EOI.
  - **MSI-X per-entry table**: `configure_msix_entry()` reads MSI-X capability (BAR index + table offset from BIR), maps BAR MMIO as UC-, writes per-entry message address/data/vector_control. `configure_msix_entries()` configures N entries with vector allocation and handler registration.
  - **Integration**: IOAPIC init at Phase 2.91 (after heap, before SMP). Toggle in main.rs log message.
  - **Tests**: `ioapic_has_valid_pin_count`, `ioapic_resolve_gsi_no_override`, `ioapic_resolve_gsi_with_override`, `ioapic_mask_unmask_safe`, `ioapic_pic_disabled_when_ioapic_active` (5 tests).

- **NeoDOS LSP** (`neodos-lsp/`):
  - **LSP server**: Full Language Server Protocol implementation for NeoDOS development. Written in Rust, runs as stdio LSP server. Supports completion (symbols + syscalls + shell commands + capabilities), go-to-definition, find references, hover (type signatures + NeoDOS annotations), diagnostics (unbalanced delimiters, missing semicolons), rename, and document symbols.
  - **Background indexing**: Discovers and indexes all `.rs` files in the workspace via rayon-based parallel parsing. Polling-based file change detection.
  - **NeoDOS-aware parsing**: Detects syscall handlers by naming convention (`sys_*`) and attributes (`#[syscall(num)]`). Recognizes boot phase functions, capability constants (`CAP_*`), shell command entries, driver state enums, and `impl FileSystem` patterns.
  - **Database**: `dashmap`-backed in-memory database with symbol IDs, file index, name prefix index, reference edges, and NeoDOS-specific registries (syscalls, shell commands, drivers).
  - **LSP MCP tools**: 8 new MCP tools (`lsp_list_symbols`, `lsp_search_symbol`, `lsp_get_syscalls`, `lsp_get_shell_commands`, `lsp_get_capabilities`, `lsp_get_diagnostics`, `lsp_get_driver_states`, `lsp_get_kernel_modules`) for AI-level code analysis without needing the LSP server running.
  - **opencode.json integration**: Registers `neodos-lsp` for `.rs` files with workspace root and log level configuration.
  - **Tests**: 34 unit tests (cache, database, handlers, indexer, workspace). All tests pass.

## v0.39.3 — 2026-06-21

### Added

- **NT6 Security Reference Monitor** (`src/security/`):
  - **NT6.1 — SID + Access Token**: `Sid` struct (S-R-I-S* format, `sid_builtin_admin`/`sid_builtin_user`), `Token` struct with `is_admin` flag. Token field added to `Eprocess`. Token inheritance in `add_ring3_process()` from parent PID. Boot processes get admin token by default.
  - **NT6.2 — ACL/ACE on objects**: `Ace` (allow/deny, access_mask, SID), `Acl` (revision + ACE vector), `SecurityDescriptor` (owner, group, DACL). Programmatic creation of ACLs with fine-grained access masks (READ/WRITE/EXECUTE/DELETE/ALL).
  - **NT6.3 — Access check on open**: `se_access_check()` compares caller token SID against object DACL. Admin bypass. No SD/ACL → allow. No match → deny by default. Infrastructure ready for sys_open integration when objects carry SDs.
  - **NT6.4 — Admin vs user token**: `is_current_admin()` now uses `ep.token.is_admin_token()` replacing PID-based check. Syscall 50 (ndreg) enforced via token. 12 unit tests across all 4 sub-phases.
  - **Files**: `src/security/mod.rs`, `sid.rs`, `token.rs`, `acl.rs`, `access.rs`.
  - **Integration**: Phase 2.77 at boot. Token inherited via scheduler's `add_ring3_process`. `is_current_admin()` token-based in `syscall/mod.rs`.

### Fixed

- **libneodos inline asm register clobber** (`libneodos/src/syscall.rs`): `sys_open_with_flags`, `sys_get_volume_label`, `sys_kobj_enum` used direct `int 0x80` inline asm that wrote to `rbx`/`rcx`/`rdx` without saving them. The Rust compiler, unaware of the clobber, reused those registers for local variables, corrupting fd values (e.g. fd=5 became fd=216). Fixed by adding explicit `push`/`pop` around `int 0x80`.
- **NeoDOS FS write sets inode.size prematurely** (`neodos_fs.rs`): `write_file` set `inode.size = BLOCK_SIZE` (4096) during block allocation, before data was written. A 33-byte write left size=4096, causing reads to return garbage after EOF. Removed premature size assignment.
- **Page cache evicts unnecessarily** (`buffer/page_cache.rs`): `evict_lru()` always evicted the LRU tail even when free slots existed, discarding in-use pages and causing writes to be lost on subsequent reads. Fixed by checking for free slots first.
- **Handle leaks in cmdtest** (`userbin/cmdtest/src/main.rs`): `file_exists`/`dir_exists` opened fds via `sys_open` without closing them. Fixed to close fds after checking existence.

### Changed

- **Debug traces removed** from kernel syscall handlers (`syscall/mod.rs`), page cache (`page_cache.rs`), and NeoDOS FS (`neodos_fs.rs`).

## v0.39.2 — 2026-06-21

### Added

- **B4.4 B2. ANSI terminal emulator** — `console.rs` + `font.rs`: ANSI escape sequence parser in kernel console driver. Supports `\x1b[Nm` (SGR: 16 fg/bg colors, bold, reset), `\x1b[H`/`\x1b[row;colH`/`\x1b[f` (cursor position), `\x1b[2J` (clear screen w/ current bg), `\x1b[K` (erase to EOL). 16-color ANSI palette. `font::draw_char()` takes fg+bg colors. `print_str()` now decodes UTF-8 via `chars()`. Box-drawing glyphs (U+2500/2502/2514/251C) added to 8×16 font at slots 0x82-0x85. 3 tests: `ansi_color_foreground`, `ansi_cursor_position`, `ansi_clear_screen`.
- **LOADLIB command removed from Ring 0 shell** — `cmd_loadlib` and `loadlib.rs` removed; LOADLIB functionality was already migrated to user-mode LOAD.NXE.

## v0.39.1 — 2026-06-21

### Added

- **TREE.NXE** — `userbin/tree/`: Ring 3 TREE command showing directory tree with `├──`/`└──` connectors. Recursive up to 6 levels, directories first, case-insensitive alphabetical sort. Optional path argument (default: CWD).

### Changed

- **Shell commands removed from Ring 0**: TYPE, LOAD, TEST commands removed from kernel shell (`handler.rs`), migrated to Ring 3 as `type.nxe`, `run.nxe`, and auto-run from NeoInit respectively.
- **userbin/coretype/**: New Ring 3 TYPE command replacing the built-in kernel TYPE.

## v0.39.0 — 2026-06-20

### Added

- **NT5.1 — Object directory tree**: Dynamic Vec-based KObj registry (replaces 64-slot fixed array). Root `\` and standard directories (`\Device`, `\DosDevices`, `\Global`, `\Driver`, `\FileSystem`, `\Ob`) created at boot. Added `KObjType::Symlink`, `KObjType::MountPoint`, `KObjType::Directory` variants.
- **NT5.2 — Symbolic links**: `SymlinkEntry` with name/target, `insert_symlink()`, `lookup_symlink()`, `remove_symlink()`. Resolution follows up to 10 hops; loop detection.
- **NT5.3 — Path resolution API**: `ob_lookup_by_path()` with path normalization (`.`, `..`, trailing `\` strip). Case-insensitive name comparison via lowercased keys.
- **NT5.4 — VFS mount points**: `src/vfs/mount.rs` with `MountManager`, `MountPoint`, `FilesystemType` (NeoDosFs, Fat32, Iso9660). Mount creates KObj + `\DosDevices\{letter}:` symlink. Real mounts at boot register C: and A: in the namespace.
- **sys_kobj_enum (RAX=48)** — `handler_kobj_enum`: enumerates kernel objects into user buffer. Returns array of `KObjEntryRaw`. Accessible from Ring 3.
- **KOBJ.NXE** — `userbin/kobj/`: Ring 3 KOBJ command migrated from Ring 0. Lists all kernel objects (ID, type, name, refcount, native ID) via `sys_kobj_enum`.
- **libneodos wrapper** — `sys_kobj_enum(buf)`, `KObjEntryRaw` struct in `libneodos/src/syscall.rs`.

### Fixed

- **Test KObj leaks**: All 38 leaking tests fixed (21 driver_runtime, 2 boot_loader, 4 hotreload, 5 mount, 6 namespace). Added `rt.remove(id)` cleanup for local `DriverRuntime` tests, `DRIVER_RUNTIME.lock().remove(id)` for global tests, and unmount at end of mount tests.
- **Deadlock in init_object_namespace**: Split into two loops — first creates namespace directories, then registers KObjs (outside the namespace lock).

### Changed

- **KObjRegistry**: Dynamic `Vec<Option<KObjEntry>>` instead of fixed 64-slot array. No hard limit.
- **kobj_register**: Auto-inserts into namespace via `ob_insert_object_auto()`.
- **kobj_unregister**: Auto-removes from namespace via `ob_remove_object_auto()`.
- **MountManager::mount()**: Now takes `drive_letter: char` instead of `volume_name: &str`. Derives `{letter}:` for name, `\Device\{letter}:` for device path, `\DosDevices\{letter}:` for DosDevices symlink.
- **Tests**: 416 total (403 original + 8 new namespace + 5 new mount). 41 test suites.

## v0.38.2 — 2026-06-20

### Added

- **sys_get_meminfo (RAX=45)** — `handler_get_meminfo`: fills `MemInfo` struct from memory stats.
- **sys_get_volume_label (RAX=46)** — `handler_get_volume_label`: obtiene la etiqueta del volumen desde VFS.
- **sys_chdir_parent (RAX=47)** — `handler_chdir_parent`: cambia el CWD del proceso padre (usado por CD.NXE).
- **CD.NXE** — `userbin/cd/`: migrado de Ring 0 a Ring 3. Resuelve rutas absolutas/relativas con `..`/`.` normalization, valida el directorio, comunica el resultado al shell padre vía buffer compartido.
- **ECHO.NXE** — `userbin/echo/`: migrado de Ring 0 a Ring 3. Imprime texto recibido como argumento.
- **MEM.NXE** — `userbin/mem/`: migrado de Ring 0 a Ring 3. Muestra uso de memoria vía sys_get_meminfo.
- **VOL.NXE** — `userbin/vol/`: migrado de Ring 0 a Ring 3. Muestra etiqueta del volumen vía sys_get_volume_label.
- **libneodos wrappers** — `sys_get_meminfo(info)`, `sys_get_volume_label(drive, buf)`, `sys_chdir_parent(path)` en `libneodos/src/syscall.rs`. `MemInfo` struct en API pública.
- **AbiTable v4** — nuevos campos `sys_chdir_parent`, `sys_get_meminfo`. ABI_VERSION bump de 2 a 4.

### Changed

- **neoshell** — CD y ECHO quitados de built-ins; ahora se ejecutan como .NXE externos via PATH. El fallthrough dispatch escribe args en buffer compartido 0x41F000 antes de spawn. CD.NXE usa el buffer para devolver el path resuelto al shell.
- **coredir.nxe** — refactorizado: parsea argumentos (/W, /P, path) desde el buffer compartido, muestra permisos RWXSD, resuelve path relativo contra CWD.
- Updated `scripts/build.sh` y `scripts/create_neodos_image.py` para compilar e incluir `cd.nxe`, `echo.nxe`, `mem.nxe`, `vol.nxe` en NeoDOS FS image.
- **CD/ECHO/MEM/VOL commands** — eliminados de Ring 0 (handler.rs, commands/*.rs, commands/mod.rs).

## v0.38.1 — 2026-06-19

### Fixed

- **LBA translation in file data reads** — `read_file_to_buf`, `read_file`, and `write_file` in `neodos_fs.rs` computed partition-relative LBAs but bypassed `abs_lba()` (which adds partition base via IoStack). Directory operations correctly used `abs_lba()`, so file data read from the wrong absolute disk location, returning garbage. This caused NEOINIT.NXE and libneodos.nxl to fail with `InvalidMagic`.
- **Driver isolation pointer validation** — `validate_driver_ptr` in `isolation.rs` only allowed kernel heap (`0x01000000..0x02000000`) but the boot stack lives at `0x1FFFF000` (above heap), causing `[ISO] DENIED: hst_log with invalid pointer` when NEM drivers passed stack-allocated buffers to `hst_log`.

## v0.38.0 — 2026-06-16

### Added

- **sys_get_version (RAX=43)** — `handler_get_version`: copies kernel version string to user buffer.
- **sys_get_datetime (RAX=44)** — `handler_get_datetime`: fills `SysDateTime` struct from RTC bridge.
- **VER.NXE** — `userbin/ver/`: standalone user-mode binary that displays kernel version via sys_get_version.
- **DATETIME.NXE** — `userbin/datetime/`: standalone user-mode binary that displays RTC date and time via sys_get_datetime, with `/D` (date only) and `/T` (time only) flags.
- **libneodos wrappers** — `sys_get_version(buf)` and `sys_get_datetime(dt)` in `libneodos/src/syscall.rs`. `DateTime` struct in public API.

### Changed

- Updated `scripts/build.sh` and `scripts/create_neodos_image.py` to build and include `datetime.nxe` and `ver.nxe` in NeoDOS FS image.
- Removed stale test binaries (`hello.nxe`, `systest.nxe`, `filetest.nxe`, `alltest.nxe`, `cputest.nxe`, `test.nxe`) from build and image creation.
- `spawn_hello_binary_path_resolve` test uses `dir.nxe` instead of removed `hello.nxe`.

## v0.37.0 — 2026-06-15

### Changed

- **Directory structure reorganized** — New NeoDOS FS layout:
  - `\System\Kernel\boot.cfg` (was `\SYSTEM\BOOT.CFG`)
  - `\System\Config\system.cfg` (was `\SYSTEM\CONFIG.SYS`)
  - `\System\Config\input.cfg` (new)
  - `\System\Drivers\` (flat, was `\SYSTEM\DRIVERS\BOOT\` + `\SYSTEM\DRIVERS\SYSTEM\`)
  - `\System\Libraries\` (was `\SYSTEM\LIB\`)
  - `\System\Layouts\` (new: es-ES.nkb, en-US.nkb)
  - `\Programs\` (was `\BIN\` + `\SYSTEM\BIN\` + root .NXE files)
  - `\Packages\`, `\Users\`, `\Temp\`, `\Data\`, `\Logs\` (new empty dirs)
  - All paths updated in kernel (nxl.rs, shell.rs, handler.rs, boot_loader, ndreg, etc.), user-mode binaries (neoshell, neoinit, cpuinfo, test, corehelp, filetest, alltest), and docs.
- **PATH** default: `\Programs` (was `\BIN;\SYSTEM`)
- Kernel loads config from `C:\System\Config\system.cfg` (was `C:\CONFIG.SYS` + `C:\SYSTEM\CONFIG.SYS`)
- Drivers: flattened into single `C:\System\Drivers` — category determined by NEM header, not directory.
- NEM driver renaming: `ps2kbd.nem` → `keyboard.nem`, `ata.nem` → `disk.nem`
- Libraries: `libneodos.nxl` stored as `fs.nxl`, `io.nxl`, and `process.nxl` (same binary)

### Added

- **B8.6 HELP.NXE (corehelp)** — Standalone user-mode help utility (`userbin/corehelp/`):
  - Scans `C:\BIN\*.NXE` via `sys_open` (directory handle) + `sys_readdir`
  - Lists available core tools with count
  - Embedded `::HELP::` text for neoshell's HELP display
- **B8.1 DIR.NXE (coredir)** — Standalone user-mode directory listing utility (`userbin/coredir/`):
  - Lists directory contents via `sys_open` (directory handle) + `sys_readdir`
  - Multi-column output (3 columns with `<DIR>` markers for directories)
  - `/W` (wide) mode: 5-column compact listing
  - `/P` (pause) mode: pauses after each screenful
- **A4.7. neoshell (Ring 3 shell)** — Full-featured interactive shell running at Ring 3:
  - Built-in commands: HELP, CLS, ECHO, VER, CD, CWD, DIR, SET, POWEROFF, EXIT
  - DIR uses sys_open + sys_readdir to list directories with entry counts
  - External command dispatch: scans PATH dirs (\\Programs) for `CMD.NXE`, spawns via sys_spawn + sys_waitpid
  - TAB completion: matches built-in commands (single match replaces word cleanly, multiple lists all)
  - Command history: circular 32-entry buffer with ↑/↓ navigation
  - Drive change: `C:`, `D:`, etc. via sys_chdir
  - Environment variables: `SET` built-in with `SET VAR=VAL` and `SET VAR` display
  - Prompt shows current working directory: `C:\>`

### Changed

- **neoshell binary** — Grew from ~15 KB to ~27 KB with all new features
- **NeoInit spawn** — Fixed stdin_fd/stdout_fd/stderr_fd to use 0xFF (inherit) instead of 0 (explicit fd 0), allowing neoshell output to appear on console
- **AGENTS.md** — Updated to v0.37.0

## v0.36.0 — 2026-06-15

### Added

- **A4.6. Syscalls para shell Ring 3** — 6 new syscalls for Ring 3 shell FS/process operations:
  - `sys_spawn (RAX=7)`: Now supports fd redirection (RBX=path, RCX=stdin_fd, RDX=stdout_fd, R8=stderr_fd). `0xFF` = inherit default. Child handle table customized for redirected fds.
  - `sys_readdir (RAX=8)`: Read directory entries from HANDLE_DIR handles. Returns `DirEntryRaw` struct (inode, mode, size, name[260]).
  - `sys_mkdir (RAX=25)`: Create directory via VFS.
  - `sys_unlink (RAX=26)`: Delete file via VFS.
  - `sys_rmdir (RAX=27)`: Remove empty directory via VFS.
  - `sys_rename (RAX=28)`: Rename file/directory via VFS. Extracts leaf name from new path.
- **HANDLE_DIR (type 9)** — New handle type for directory handles. `sys_open` now accepts directories and returns HANDLE_DIR.
- **libneodos v0.2.0 / libneodos-nxl v0.2.0** — New NXL ABI table entries: `sys_spawn`, `sys_readdir`, `sys_mkdir`, `sys_unlink`, `sys_rmdir`, `sys_rename`. Safe Rust wrappers in `syscall.rs`. `DirEntry` struct for readdir.
- **6 new syscall tests** — `spawn_hello_binary_path_resolve`, `spawn_with_fd_redirection_helpers`, `readdir_list_root`, `mkdir_rmdir_roundtrip`, `unlink_file`, `rename_file`.

### Changed

- **handler_spawn** — Rewritten to accept stdin_fd/stdout_fd/stderr_fd parameters (RBX=path, RCX=stdin_fd, RDX=stdout_fd, R8=stderr_fd). 0xFF = inherit default. Redirected fds increment pipe refcounts.
- **handler_open** — Now accepts directories: returns HANDLE_DIR (type 9) instead of E_ISDIR.
- **ABI table version** — Updated to version 2 with 6 new function pointer slots.

## v0.35.0 — 2026-06-13

### Added

- **NeoInit (PID 1) init process** — `userbin/neoinit/` is a Ring 3 init process that spawns NEOSHELL.NXE via sys_spawn (RAX=7). When the shell exits, NeoInit respawns it. Uses a save/restore mechanism in the kernel to preserve NeoInit's code+stack at 0x400000 while the child binary runs.
- **`sys_spawn` (RAX=7)** — handler_spawn saves NeoInit's slot (0x400000..0x420000) to a kernel heap buffer, loads the child ELF at 0x400000, enters it via execute_usermode, restores TSS.RSP0 on exit, restores NeoInit's code+stack, and returns the child PID. Handles TSS.RSP0 switching, scheduler current_tid save/restore, WAIT_PID setting.
- **`cmd_poweroff` in neoshell** — New POWEROFF command in the Ring 3 shell that calls sys_poweroff (RAX=42) to shut down the machine.
- **`sys_poweroff` (RAX=42)** — handler_poweroff flushes caches, sends EVENT_SHUTDOWN, and calls hal::poweroff() (QEMU debug port + ACPI S5 + PS/2 reset).
- **`set_wait_pid(pid)`** — New public function in `usermode.rs` for setting WAIT_PID externally (needed by handler_spawn).
- **BOOT.CFG `NEOINIT` flag** — `NEOINIT=0` in `C:\SYSTEM\BOOT.CFG` skips NeoInit and boots directly into kernel shell for testing. `NEOINIT=1` (default) loads NeoInit as PID 1.

### Changed

- **main.rs PHASE 4** — Replaced kernel-mode respawn loop with NeoInit init process loading. Falls back to kernel shell if NEOINIT.NXE not found or when NEOINIT=0 in BOOT.CFG.
- **Removed INV-10 panic** — PID 1 is no longer blocked from exiting (former INV-10 invariant removed). NeoInit manages itself via sys_spawn loop.
- **`create_neodos_image.py`** — Updated BOOT.CFG with NEOINIT setting; removed SHELL.NXE alias (inode 18); added NEOINIT.NXE (inode 17).
- **`build.sh`** — Builds and copies neoinit binary to kernel.elf ESP directory.

### Fixed

### A4.5 APC engine — Asynchronous Procedure Calls

#### Added

- **`src/apc/mod.rs`** — Per-thread APC queues (kernel + user, 64 entries each). `queue_kernel_apc()`, `queue_user_apc()`, `dispatch_kernel_apcs()`, `dispatch_one_user_apc()`, `has_pending_user_apcs()`, `irp_complete_with_apc()`, `irp_queue_apc_dpc_completion()`.
- **`irp_complete_with_apc(irp_id, tid)`** — New IRP completion path: DIRQL → DPC (DISPATCH) → user APC (PASSIVE). Device ISR enqueues DPC via `irp_queue_apc_dpc_completion()`, DPC calls `irp_complete_with_apc()` which queues user APC to target thread.
- **`sys_wait_alertable` (RAX=40)** — Alertable wait: if APC pending, dispatches it and returns `APC_ALERTED` (1). Otherwise blocks thread in alertable state.
- **`sys_sleep_ex` (RAX=41)** — Yield CPU with alertable APCs: checks for pending APCs before/after yield.
- **`apc_dispatch_on_syscall_return()`** — Called from syscall handler assembly before IRETQ to Ring 3. Dispatches pending kernel APCs (cleanup, post-I/O) and one user APC on every syscall return.
- **Kthread** — Added `kernel_apc_queue`, `user_apc_queue`, `apc_pending` fields to `Kthread` struct.

#### Changed

- `src/arch/x64/idt.rs` — Added `call apc_dispatch_on_syscall_return` in `syscall_handler_asm` before IRETQ.
- `src/syscall/mod.rs` — Added `WaitAlertable = 40`, `SleepEx = 41` to `SyscallNum` enum, SSDT entries, and permission table.
- `src/irp/mod.rs` — `IrpPool::inner` and `IrpPoolInner::get_mut` made `pub(crate)` for APC integration.

#### Tests

- 5 APC tests: `apc_kernel_dispatch_during_cleanup`, `apc_user_alertable_wait_receives`, `apc_queue_overflow_handling`, `irp_completion_dispatches_apc`, `apc_stress_100_concurrent_irps` (386 total kernel tests).

## v0.33.0 — 2026-06-11

### A2.3 HAL v0.4 — raw/safe split

#### Added

- **`src/hal/raw/`** — Bare asm primitives: `raw_read_msr`, `raw_write_msr`, `raw_read_tsc`, `raw_cpuid`, `raw_sti`, `raw_cli`, `raw_halt`, `raw_read_cr2/3/4`, `raw_write_cr3`, `raw_invlpg`, `raw_invpcid`, `raw_read_rflags`, `raw_lgdt`, `raw_lidt`, `raw_ltr`, `raw_pause`, `raw_set_segment_regs`, `raw_gs_read/write_u64/u32/u16/u8`, `raw_inb/outb/inw/outw/inl/outl`, `raw_rep_stosd`, `raw_debug_port_write`, plus GPR readers for crash dump.
- **`src/hal/safe/`** — Type-safe wrappers: `Msr` trait with `read_msr<T: Msr>()` / `write_msr<T: Msr>()`, MSR constants (`GS_BASE`, `KERNEL_GS_BASE`, `FS_BASE`, `APIC_BASE_MSR`, `EFER`, etc.) with `IsSafe` flag. `read_cr2()` safe wrapper. `GdtDescriptor`/`IdtDescriptor` types.
- **Audit constraint:** `grep -rn 'asm!(' src/ --exclude-dir=hal/` returns 0. All 55 inline asm calls confined to `hal/`.

#### Changed

- `src/hal/x64/` — All extern "C" ABI functions now delegate to `hal::raw` primitives.
- `src/arch/x64/msr.rs` — `rdmsr`/`wrmsr` use `hal::raw::raw_read_msr`/`raw_write_msr`.
- `src/cpu.rs` — `cpuid()` delegates to `hal::raw::raw_cpuid`.
- `src/boot_benchmark.rs` — `rdtsc()` delegates to `hal::raw::raw_read_tsc`.
- `src/arch/x64/gdt.rs` — Segment register loading via `raw_set_segment_regs`/`raw_set_gs`/`raw_set_fs`.
- `src/arch/x64/smp.rs` — Pause/lidt/hlt via `hal::raw`.
- `src/arch/x64/ipi.rs` — Pause via `hal::raw`.
- `src/arch/x64/cpu_local.rs` — GS-segment reads/writes via `hal::raw`.
- `src/timers/apic.rs` — MSR read/write via `hal::raw`.
- `src/timers/hpet.rs` — Pause via `hal::raw`.
- `src/graphics.rs` — `rep stosd` via `hal::raw`.
- `src/drivers/nvme.rs` — Debug port write via `hal::raw`.
- `src/drivers/usb_hid/` — `nop` delay replaced with `spin_loop()`.
- `src/processes.rs` — `nop` delay replaced with `spin_loop()`.
- `src/crash/mod.rs` — GPR/CR reads via `hal::raw`.
- `src/main.rs` — RSP read via `hal::raw`.

#### Tests

- 5 HAL v0.4 tests: `hal_v04_abi_msr_safe`, `hal_msr_read_write_consistency`, `hal_no_asm_outside_hal_dir`, `hal_cr2_page_fault_addr`, `hal_invpcid_tlb_invalidation`.

## v0.32.0 — 2026-06-11

### A3.1 Crash Dump Framework

#### Added

- **`src/crash/mod.rs`** — Crash dump subsystem with ring buffer, serial dump at panic, 16 KB `CrashDumpHeader` (magic, version, cause, stack trace, GPRs, CR registers, scheduler state, PML4 snapshot, trace events). Functions: `fill_header()`, `dump_to_serial()`. Recursion guard via `CRASH_DUMP_OCCURRED` atomic.
- **`src/shell/commands/crash.rs`** — Shell commands: `CRASH` (show crash status), `CRASH DUMP` (dump to serial). Crash dump area @ `0x0F000000` (16 MB), initialized at boot.
- **`scripts/crash_analyzer.py`** — Python script to parse crash dump output from serial log.

#### Tests

- 5 crash dump tests: `crash_dump_header_size`, `crash_dump_new_zeroed`, `crash_dump_header_layout`, `crash_dump_fill_and_serialize`, `crash_dump_no_recursion`.

### sys_getcpuinfo (RAX=24)

#### Added

- **`src/cpu.rs`** — `CpuInfoFull` struct with vendor, brand, family/model/stepping, features (30 flags), SMP topology, timers. `get_cpu_info_full()` returns all CPUID data.
- **`src/syscall/mod.rs`** — `handler_get_cpuinfo()` (RAX=24): reads RBX=buf_ptr, RCX=buf_size, copies `CpuInfoFull` to user buffer.
- **`libneodos/src/syscall.rs`** — `sys_getcpuinfo(buf)` wrapper for user-mode.
- **`libneodos/src/export.rs`** — Export table updated.

### cpuinfo — User-mode CPU Info

#### Added

- **`userbin/cpuinfo/`** — `cpuinfo.nxe` user-mode binary that loads `cpuinfo.nxl` via `sys_loadlib` and displays vendor, brand, family/model/stepping, features, topology, timers.
- **`libcpu-nxl/`** — `cpuinfo.nxl` NXL library with `CpuInfoAbiTable` (46 function pointers) in `.export_table`. Null-terminated feature names.
- **`scripts/build.sh`** — Build support for `cpuinfo.nxl` + `cpuinfo.nxe`.
- **`scripts/create_neodos_image.py`** — Include `cpuinfo.nxl` and `cpuinfo.nxe` in NeoDOS FS image.

### NXL Loader Improvements

#### Changed

- **`src/nxl.rs`** — `find_slot_for_base(compiled_base)` replaces `find_free_slot()`: parses ELF header PT_LOAD vaddr and selects slot matching compiled address. `mark_segment_user_accessible()` sets `WRITABLE` on segments with `PF_W` (2) in `p_flags`.
- **`src/elf.rs`** — `SegmentInfo` gains `flags: u32` field. `load_elf()` passes segment flags.
- **`src/scheduler/address_space.rs`** — `SegmentInfo.flags` field.
- **`src/syscall/mod.rs`** — `is_user_ptr_valid()` extended to include NXL region (`0x1E000000..0x1E200000`), allowing NXL functions to pass buffers to syscalls.

### TLB Shootdown Deadlock Fix

#### Fixed

- **`src/arch/x64/paging.rs`** — `heap_free_range()` and `mmap_free_range()` now track `freed_first`/`freed_last` only when `phys != addr` (actual free), preventing unnecessary `shootdown_range()` calls that tried to acquire the scheduler lock while `handler_exit` already holds it.

### Test command extended

#### Changed

- **`src/shell/commands/test.rs`** — `test` command now runs all 7 user-mode binaries: HELLO, SYSTEST, FILETEST, ALLTEST, CPUTEST, TEST, CPUINFO.

### Cleanup

#### Changed

- Deleted obsolete scripts: `auto_test_ahci.py`, `test_cputest.py`, `test_disks.py`.

#### Tests

- 5 new crash dump tests.
- Total: 376 kernel tests (371 + 5 new).
- 7 user-mode binaries (6 + 1 new: CPUINFO.NXE).

## v0.31.0 — 2026-06-10

### A2.4. IRQL Framework

#### Added

- **`hal/x64/irql.rs`** — Per-CPU IRQL (Interrupt Request Level) mechanism replacing blanket `cli`/`sti`. Levels: PASSIVE(0), APC(1), DISPATCH(2), DIRQL(3–11), HIGH(15). `raise_irql()`/`lower_irql()` with automatic CLI/STI at DISPATCH+. `IrqMutex<T>` wrapper for spinlocks with automatic IRQL raise/lower. `at_dispatch()` closure helper. Constants: `PASSIVE_LEVEL`, `APC_LEVEL`, `DISPATCH_LEVEL`, `DIRQL_BASE`, `HIGH_LEVEL`.
- **`arch/x64/cpu_local.rs`** — Replaced `in_dispatch_level` bool with `current_irql: u8` at GS offset 0x016. Added `this_cpu_irql()`, `this_cpu_set_irql()`, `this_cpu_in_dispatch_level()` accessors. `OFFSET_CURRENT_IRQL` constant with compile-time assertion.
- **`arch/x64/idt.rs`** — INV-14: Page fault handler now checks `current_irql()` at entry. If >= DISPATCH_LEVEL, panics with `BUGCHECK KI_EXCEPTION_ACCESS_VIOLATION`.

#### Changed

- **`work_queue.rs`** — `process_high_safe()`/`process_low_safe()` now use `raise_irql(DISPATCH)` + `lower_irql` instead of `without_interrupts`.
- **`scheduler/mod.rs`** — All global helpers (`current_pid`, `current_tid`, `get_current_cwd`, `set_current_cwd`, `current_process_heap_range`, `set_current_heap_break`, `current_process_mmap_regions`, `add_current_mmap_region`, `remove_current_mmap_region`, `current_teb_base`, `block_current_for_thread`, `wake_thread_joiner`, `cleanup_terminated_process`) migrated from `without_interrupts` to `raise_irql(DISPATCH)` + `lower_irql`.
- **`pipe.rs`** — `wake_pipe_readers()`, `block_current_for_pipe()` migrated from `without_interrupts` to `raise_irql(DISPATCH)` + `lower_irql`.

#### Tests

- 5 new IRQL tests: `irql_raise_lower_passive_dispatch`, `irql_page_fault_at_dispatch_panics`, `irql_spinlock_implicit_raise`, `irql_nesting_stack`, `irql_preemption_threshold`.
- Total: 366 kernel tests (361 + 5 new).

### A2.5. DPC Engine

#### Added

- **`src/dpc/mod.rs`** — Deferred Procedure Call engine with per-CPU queues (128 entries, SPSC ring buffer). Functions: `insert_queue_dpc()` (enqueue from DIRQL), `dpc_dispatch_pending()` (drain at DISPATCH), `dpc_has_pending()`. Nesting limit `MAX_DPC_DEPTH=10` prevents infinite recursion.
- **`arch/x64/cpu_local.rs`** — Removed inline `DpcQueue` from KPRCB (would exceed 4096-byte limit); stored in separate `DPC_QUEUES[16]` static array. Removed `OFFSET_DPC_QUEUE` constant.
- **`arch/x64/idt.rs`** — `timer_handler_inner()` calls `dpc_dispatch_pending()` for DIRQL→DISPATCH transition.
- **`syscall/mod.rs`** — `clear_need_resched()` calls `dpc_dispatch_pending()` for syscall-return dispatch.

#### Changed

- **`work_queue.rs`** — DPC engine complements existing work queue; no code changes needed.

#### Tests

- 5 new DPC tests: `dpc_enqueue_dispatch_level`, `dpc_irq_to_dispatch_transition`, `dpc_nesting_depth_limit`, `dpc_callback_execution_order`, `dpc_stress_100_irqs`.
- Total: 371 kernel tests (366 + 5 new).

## v0.30.1 — 2026-06-09

### A1.3. Per-CPU Slab Allocator

#### Added

- **`src/slab.rs`** — Complete rewrite with per-CPU fast path: 32-object hot caches in KPRCB via GS-segment for O(1) alloc/free without locks. `refill_from_global()` / `drain_to_global()` with global `spin::Mutex` for cross-CPU replenishment. Batch size = 32 objects. Fallback to `LockedHeap` for >2KB or >16-byte alignment.
- **`arch/x64/cpu_local.rs`** — Per-CPU slab accessor functions: `this_cpu_slab_alloc_local()`, `this_cpu_slab_free_local()`, `this_cpu_slab_head()`, `this_cpu_set_slab_head()`. GS-segment helpers: `gs_read_u16()`, `gs_write_u16()`. Layout constants for `PerCpuSlabCache` fields (head, free_list, free_count, slot_size, total_allocated, total_freed).

### A1.4. IPI Infrastructure + TLB Shootdown

#### Added

- **`arch/x64/ipi.rs`** — Unified IPI module: `send_ipi()`, `send_ipi_all()`, `send_ipi_all_excl_self()`, `send_ipi_mask()` via Local APIC ICR. Three IPI vectors: `IPI_RESCHEDULE` (0xF0), `IPI_TLB_SHOOTDOWN` (0xF1), `IPI_CALL_FUNCTION` (0xF2). Synchronous TLB shootdown with `TlbShootdownPayload` (start, end, target_mask, ack_count, done). Cross-CPU function call with `CallFunctionPayload` and `CallFunctionCb` dispatch. IDT handlers for vectors 0xF1 and 0xF2.
- **`arch/x64/paging.rs`** — TLB shootdown coordination: `build_tlb_target_mask()` scans scheduler for active threads on remote CPUs. `shootdown_single_page()` and `shootdown_range()` called from `heap_free_page()`, `heap_free_range()`, `mmap_free_page()`, `mmap_free_range()`, `set_page_user_accessible()`.

#### Changed

- **`hal/x64/irq.rs`** — `ack_irq()` rewritten with proper vector routing: IPI vectors (0xF0–0xF2) always use APIC EOI; timer vector 32 uses APIC EOI when APIC timer active; legacy device IRQs (32–47) always use PIC EOI. Fixed bug where APIC EOI was sent for keyboard IRQ (33), causing input to hang.
- **`scheduler.rs`** — `enqueue_to_cpu_run_queue()` sends `IPI_RESCHEDULE` to remote CPU when thread is enqueued on another CPU's run queue.
- **`main.rs`** — Added PHASE 2.9: IPI subsystem initialization after SMP init.

#### Tests

- 5 new per-CPU slab tests: `per_cpu_slab_alloc_free_concurrent`, `per_cpu_refill_drain_batching`, `slab_scaling_8cpu`, `slab_under_irql_dispatch`, `slab_stress_100k`.
- 5 new IPI tests: `ipi_constants`, `ipi_tlb_shootdown_struct`, `ipi_call_function_struct`, `ipi_tlb_shootdown_local_only`, `ipi_call_function_no_targets`.
- Total: 353 kernel tests (343 + 10 new).

## v0.30.0 — 2026-06-08

### A1.1/A1.2. Per-CPU Data Structures + SMP + Run Queues

#### Added

- **`arch/x64/cpu_local.rs`** — `Kprcb` struct (4 KB page per CPU, `#[repr(C, align(4096))]`): cpu_id, apic_id, current_thread, current_pid, idle, need_resched, in_dispatch_level, `CpuRunQueue` (64-entry ring buffer), `PerCpuSlabCache[9]` (32-object hot lists), interrupt/context_switch/timer_tick counters, exit trampoline (exit_rsp/exit_rip/exit_rbx/exit_r12-r15/exit_rbp via GS), exit_now.
- **`arch/x64/cpu_local.rs`** — GS-segment accessors: `gs_read_u64/u32/u8()`, `gs_write_u64/u8()` (inline asm `gs:[offset]`). High-level: `this_cpu_id()`, `this_cpu_current_thread()`, `this_cpu_need_resched()`, `this_cpu_set_need_resched()`, run queue accessors.
- **`arch/x64/cpu_local.rs`** — 20 compile-time `offset_of!` assertions enforcing KPRCB layout consistency.
- **`arch/x64/msr.rs`** — Centralized MSR access: `rdmsr()`/`wrmsr()`, typed accessors for `IA32_GS_BASE`, `IA32_KERNEL_GS_BASE`, `read_gs_base()`, `write_gs_base()`, `is_bsp()`, `rdtsc()`, `rdtscp()`.
- **`arch/x64/smp.rs`** — SMP boot via INIT-SIPI-SIPI: AP trampoline (16→32→64-bit), `init_smp()`, `ap_entry()`, per-CPU GS base setup, AP readiness detection.
- **Per-CPU run queues**: `CpuRunQueue` in KPRCB (64-entry ring buffer). `enqueue_to_cpu_run_queue()`, `try_dequeue_local()`, `try_work_steal()`. Scheduler tries local queue → work stealing → global fallback.
- **IPI infrastructure**: `send_ipi()`, `send_ipi_all()`, `send_ipi_all_excl_self()` via Local APIC ICR. IPI_RESCHEDULE vector 0xF0 with IDT handler. `ipi_reschedule_handler` sets per-CPU `need_resched` via GS.
- **Per-CPU `need_resched`**: Hot path in `syscall_handler_asm` reads GS:0x015 before falling back to global `NEED_RESCHED` AtomicBool. Timer handler uses per-CPU flag.
- **Per-CPU exit trampoline**: `execute_usermode_asm` and `exit_to_kernel` now read/write exit context (RSP, RIP, RBX, R12-R15, RBP) via GS segment offsets in KPRCB.
- **8 new kernel tests**: `cpu_local_kprcb_size`, `cpu_local_slab_cache_count`, `cpu_local_run_queue_ops`, `cpu_local_kprcb_init`, `cpu_local_offset_sanity`, `smp_constants`, `smp_trampoline_size`, `smp_bsp_is_cpu0`.

#### Fixed

- **Deadlock in `handler_exit`** — double-locking `SCHEDULER` mutex when calling `wake_thread_joiner()`. Inlined the wake call to use the already-held lock.
- **`request_exit_to_kernel()` bug** — read value at GS offset as pointer instead of using `gs_write_u8`. Fixed to use direct GS write.
- **Stale KPRCB offset constants** — 13 offsets after `slab_caches` were 2 bytes too low due to CpuRunQueue alignment (262→264 bytes). Fixed all constants and added compile-time assertions.

## v0.29.0 — 2026-06-07

### A1.5. EPROCESS/KTHREAD — Process/Thread Split

- **Añadido**: `src/scheduler.rs` — `Eprocess` struct (shared resources: handle table, CWD, heap, mmap, thread_count)
- **Añadido**: `src/scheduler.rs` — `Kthread` struct (per-thread CPU context, state, priority, kernel stack, TEB)
- **Añadido**: `ThreadState` enum (`Ready`, `Running`, `Blocked{waiting_for}`, `Terminated`) reemplazando `ProcessState`
- **Añadido**: `sys_thread_create` (RAX=22) — crea nuevo thread en EPROCESS existente
- **Añadido**: `sys_thread_join` (RAX=23) — espera a que un thread termine
- **Añadido**: `Kthread::new_ring3()` / `Eprocess::new_ring3()` / `Scheduler::add_ring3_process()` constructores
- **Añadido**: `add_thread_to_process()` para crear threads adicionales
- **Modificado**: `Scheduler` — `processes[16]` → `eprocesses[16]` + `kthreads[32]`
- **Modificado**: `schedule()` retorna `*mut Kthread` en lugar de `*mut Process`
- **Modificado**: Pipe blocking — `ThreadState::Blocked` + `Scheduler::kthreads` en lugar de `ProcessState`
- **Modificado**: IRP blocking — `current_kthread_mut()` en lugar de `current_process_mut()`
- **Modificado**: `cleanup_terminated_process()` recycles EPROCESS solo cuando último thread termina
- **Modificado**: `find_eprocess`, `find_kthread`, `alloc_*_slot` — ahora son `pub` (acceso externo)
- **Eliminado**: `Process` struct, `ProcessState` enum, `current_process_mut()` — API removed
- **Eliminado**: `scheduler.processes` field — reemplazado por `eprocesses`/`kthreads`
- **Tests**: 4 nuevos tests de Kthread/Eprocess + 9 tests de scheduler adaptados
- **Total**: 330 kernel tests (antes 329)

### A4.2. Syscall dispatch table (SSDT)

- **Añadido**: `src/syscall/table.rs` — `Registers` struct, `SyscallFn` type alias, `MAX_SYSCALL` constant
- **Añadido**: `src/syscall/permission.rs` — `SyscallPermission` struct (caps, ring_min, admin), `CAP_ADMIN` constant
- **Añadido**: `src/syscall/mod.rs` — SSDT `[Option<SyscallFn>; 256]` via `lazy_static!` con 23 handlers + admin stub
- **Añadido**: `src/syscall/mod.rs` — SYSCALL_PERMISSIONS `[SyscallPermission; 256]` tabla paralela de permisos
- **Añadido**: `sys_ndreg` (RAX=50) — admin-only stub para operaciones NDREG desde user-space
- **Añadido**: `check_syscall_permission()` — validación de permisos antes de cada dispatch
- **Modificado**: `syscall_dispatch()` — table-based lookup reemplaza match monolítico
- **Modificado**: `validate_abi()` — itera SSDT para verificar integridad de entradas y permisos
- **Modificado**: `src/syscall.rs` → `src/syscall/mod.rs` — reestructuración a módulo con submódulos
- **Tests**: 5 nuevos tests: `syscall_table_sparse_dispatch`, `syscall_permission_admin_check`, `syscall_enosys_unknown`, `syscall_table_validation_boot`, `syscall_add_new_easy`
- **Total**: 335 kernel tests (antes 330)

## v0.28.0 — 2026-06-06

### MCP Server — Kernel Introspection & VFS Analysis

- **Añadido**: `scripts/mcp_server/` — MCP server completo con 18 tools, 3 resources, 3 prompts.
- **Añadido**: `parsers/neodos_fs.py` — Parser offline de NeoDOS FS (superblock, inodes, directory tree).
- **Añadido**: `parsers/nem_parser.py` — Parser offline de NEM v3 drivers (80B header, relocs, symbols, ABI check).
- **Añadido**: `parsers/elf_parser.py` — Parser ELF64 para DLLs y user binaries (segments, exports, symbols).
- **Añadido**: `tools/kernel_tools.py` — Introspection de kernel (source index, symbol search, build verification).
- **Añadido**: `tools/vfs_tools.py` — Análisis VFS (list, read, stat, tree, superblock, inodes).
- **Añadido**: `tools/module_tools.py` — Análisis de módulos runtime (NEM drivers, DLLs, sys_loadlib sim).
- **Añadido**: `tools/libneodos_tools.py` — Análisis de API libneodos (AbiTable, coverage, ABI check).
- **Añadido**: `tools/system_tools.py` — Consistency checker, invariants, system resource.
- **Añadido**: `scripts/mcp-server.sh` — Launch script con soporte stdio y one-shot --tool.

### A0.1–A0.4. Memory Architecture Rewrite

- **Añadido**: `src/memory/buddy.rs` — Buddy system frame allocator con 11 órdenes (4 KB → 4 MB). `alloc_frames(order)`/`free_frames(addr, order)` — O(log n). Free lists intrusivas en memoria libre. Bitmap como validación secundaria.
- **Añadido**: `src/memory/layout.rs` — MemoryLayout manager dinámico con 32 slots de región. `reserve_region(size, align, flags)` y `reserve_at(base, size, name, flags)` con verificación de solapamiento. `init_default()` replica el layout legacy.
- **Añadido**: `src/memory/mod.rs` — Módulo de memoria unificado. `MemoryMap { total_phys, highest_page }` detectado dinámicamente del memory map UEFI. `validate_layout_consistency()` verifica constantes vs layout en boot.
- **Modificado**: `src/memory.rs` → `src/memory/mod.rs` — Reestructuración a módulo con sub-módulos.
- **Modificado**: `src/handle.rs` — `HandleTable` reescrita con `Vec<HandleEntry>` interno. Sin límite fijo. `Index`/`IndexMut` para compatibilidad con código existente. `MAX_HANDLES` eliminado.
- **Modificado**: `src/scheduler.rs` — Adaptado a nueva `HandleTable` (Vec-based).
- **Modificado**: `src/syscall.rs` — Eliminados bounds checks de `MAX_HANDLES`. Toda la tabla crece dinámicamente.
- **Añadido**: 6 nuevos tests de stress: buddy allocator (4) + handle table (2).
- **Modificado**: `src/testing.rs` — `MAX_TESTS` aumentado de 320 a 400. Stress suite de 8 → 14 tests.
- **Total**: 329 kernel tests + 5 user-mode binaries.

## v0.27.0 — 2026-06-06

### C3. HPET / APIC Timers — Añadido

- **Añadido**: `src/timers/hpet.rs` — HPET driver: detección vía ACPI RSDP/RSDT table scanning (legacy BIOS, EBDA, option ROM, boot-provided address), MMIO register definitions, `init_hpet()` configura timer 0 en modo periódico a 1 KHz con legacy replacement routing a IRQ0.
- **Añadido**: `src/timers/apic.rs` — Local APIC timer driver: detección via `IA32_APIC_BASE` MSR, calibración contra HPET (1 ms one-shot, divider 16), LVT timer en modo periódico, APIC EOI, `init_apic_timer()` deshabilita HPET legacy y enmascara PIC IRQ0 al activarse.
- **Añadido**: `src/timers/mod.rs` — Timer subsystem: `TimerSource` enum, `init()` que prueba HPET → APIC → PIT fallback.
- **Añadido**: `neodos-bootloader/src/main.rs` — RSDP lookup en UEFI configuration tables antes de ExitBootServices; pasa `acpi_rsdp_addr` en BootInfo.
- **Modificado**: `src/hal/x64/time.rs` — `init_system_timer()`, `get_tick_rate()`, `sleep_hint()` con HPET para delays de µs.
- **Modificado**: `src/hal/x64/irq.rs` — `ack_irq()` envía APIC EOI para vector 32 cuando APIC timer activo.
- **Modificado**: `src/scheduler.rs` — `AGING_INTERVAL_TICKS`=500, `MAX_STARVATION_TICKS`=5000 para scheduler a 1 KHz.
- **Modificado**: `src/testing.rs` — `sched_aging_boosts_starved` usa constantes importadas.
- **Total**: 320 kernel tests + 5 user-mode binaries.

## v0.26.0 — 2026-06-05

### W2. Hot reload drivers — Añadido

- **Añadido**: `src/drivers/hotreload.rs` — Nuevo sistema de recarga en caliente de drivers NEM sin reinicio. Sigue el diseño W2.
- **Añadido**: Estado `Unloading = 7` en `DriverState` con transiciones `Active → Unloading → Unloaded → Loaded` (reload path).
- **Añadido**: `EVENT_DRIVER_UNLOAD = 13` y `EVENT_DRIVER_UNLOAD_ACK = 14` en Event Bus.
- **Añadido**: Resource tracking — `ResourceRegistry` global que rastrea bloqueos de dispositivos por driver_id. Hooks en `hst_register_block_device()` y `hst_unregister_block_device()`.
- **Añadido**: Graceful drain — `unload_driver()` llama a `driver_fini()`, envía `EVENT_DRIVER_UNLOAD`, espera ACK con timeout de 100 ticks. Force mode (`/F`) salta espera.
- **Añadido**: `reload_driver()` — lectura de nuevo binario, ABI compatibility check via `negociate_default()`, unload del anterior, load + init + activate del nuevo.
- **Añadido**: `NDREG UNLOAD <name> [/F]` y `NDREG RELOAD <path>` comandos de shell.
- **Añadido**: `init_hot_reload()` en PHASE 3.87 de `main.rs` — registra handler de `EVENT_DRIVER_UNLOAD_ACK`.
- **Añadido**: `register_load_result()` en boot loader y loader para persistir `entry_fini` info.
- **Añadido**: `BlockDeviceManager::remove()` en `block.rs` y `unregister_nem_block_device()` funcional.
- **Añadido**: Errores `ERR_UNLOAD_FAILED = 10` y `ERR_UNLOAD_TIMEOUT = 11` en driver_runtime.
- **Total**: 323 kernel tests + 5 user-mode binaries.

## v0.25.2 — 2026-06-05

### TEST.EXE — libmath.nxl self-test user binary

- **Añadido**: `math_add`, `math_sub`, `math_mul` en `libmath-nxl/src/main.rs` — tres nuevas funciones aritméticas con sus correspondientes entradas en `MathAbiTable`.
- **Añadido**: `userbin/test/` — nuevo proyecto userland (`TEST.EXE`) que carga `libmath.nxl` dinámicamente vía `sys_loadlib` y ejecuta 5 fases: LOAD TEST (carga + resolución de símbolos), BASIC ARITHMETIC TESTS (add, sub, mul, div), EDGE CASES (ceros, negativos, overflow), STRESS TEST (1M iteraciones add(i, i+1)), DETERMINISM (1000 iteraciones idénticas), e INTEGRITY CHECKS (ABI stability cross-call). Imprime reporte PASS/FAIL.
- **Actualizado**: `scripts/build.sh` — añadido `test` a la lista de bins a compilar.
- **Actualizado**: `scripts/create_neodos_image.py` — incluye `TEST.NXE` como inode 12, entry en root directory.
- **Total**: 312 kernel tests + 5 user-mode binaries.

## v0.25.1 — 2026-06-05

### Default file permissions by context — Añadido

- **Añadido**: `NeoDosFs::default_perms_for_filename()` asigna permisos RWXSD según la extensión del archivo al crearse: `.NXE/.COM/.EXE` → `R|X`, `.NEM` → `R`, `.NXL` → `R|X`, `.BAT/.CMD` → `R|X`, `.SYS` → `R`, `.CFG/.INI` → `R|W`, `.TXT/.MD/.LOG` → `R|W`, otros → `R|W`.
- **Modificado**: `create_file_at()` usa `default_perms_for_filename()` en vez de `MODE_FILE` sin permisos.
- **Modificado**: `create_directory_at()` establece `MODE_DIR | PERM_R | PERM_W | PERM_X | PERM_D` (permisos completos para directorios).
- **Actualizado**: `scripts/create_neodos_image.py` — la imagen inicial del FS usa los mismos criterios de permisos por extensión (`.nxe` → `R|X`, `.nem` → `R`, `.nxl` → `R|X`, `.sys` → `R`, `.bat` → `R|X`, `.cfg` → `R|W`, `.txt` → `R|W`, directorios → `RWXD`).

## v0.25.0 — 2026-06-05

### X4. Driver Isolation Layer — Añadido

- **Añadido**: `src/drivers/isolation.rs` — Nuevo módulo de aislamiento de drivers con región de 16 MB (0x30000000–0x31000000, 16 slots × 1 MB). Inicialización divide páginas enormes 2 MB en page tables de 4 KB, elimina identity mapping durante init.
- **Añadido**: `allocate_driver_slot()`/`free_driver_slot()` con `DriverMemoryRegion` tracking (driver_id, base, size, isolation_mode). `alloc_isolated_page()`/`free_isolated_page()` para mapeo bajo demanda de páginas 4K en la región aislada.
- **Añadido**: `validate_driver_ptr()`/`validate_driver_str_ptr()` — validación de punteros en export table: acepta región del driver, kernel heap (0x01000000–0x02000000), kernel .rodata/.text (0x00100000–0x01000000), user heap (0x10000000–0x12000000), mmap (0x20000000–0x22000000). Rechaza direcciones fuera de estos rangos.
- **Añadido**: `handle_isolated_page_fault()` — integración con page fault handler para sandbox opcional (DEMAND drivers → FAULTED).
- **Añadido**: `CAP_ISOLATION` (bit 11) en `src/drivers/caps.rs`.
- **Añadido**: Isolation mode por driver (Basic para BOOT/SYSTEM, Sandbox para DEMAND). Set desde `register_driver_ext()` en driver_runtime.
- **Modificado**: `v3loader.rs` — `alloc_driver_memory()` usa región aislada con fallback a heap. `bind_isolated_driver()` asocia driver con slot. `hst_log` y `hst_register_block_device` validan punteros.
- **Modificado**: `boot_loader/mod.rs` — llama a `bind_isolated_driver()` tras registro.
- **Modificado**: `ndreg.rs` — `NDREG SHOW` y `NDREG RUNTIME` muestran isolation mode y región.
- **Modificado**: `testing.rs` — MAX_TESTS incrementado de 300 a 320 para acomodar nuevos tests.
- **Añadido**: 12 tests de isolation (constantes, bounds, alloc/free, driver_id lookup, layout, pointer validation, overflow, max slots, str ptr, mode for category, mode str).
- **Total**: 312 kernel tests, 4 user-mode binaries.

## v0.24.6 — 2026-06-05

### Fixed

- **AHCI port reclaim after NEM AHCI driver init** — NEM AHCI driver's `port_init()` overwrites HBA PORT_CLB/PORT_FB registers with its own buffer addresses, breaking BootAhci DMA for any subsequent uncached filesystem read (DLL loading at PHASE 3.87, DIR, TYPE, etc.). Added `BootAhci::reclaim_ahci_port()` (PHASE 3.86) that stops the port, restores BootAhci's static buffer pointers, clears error status, and restarts the port — called between `boot_load_all()` and DLL loading.
- **stress_syscall_invalid_numbers test** — Updated to test syscall number 22 (instead of 21) since `LoadLib` (RAX=21) is now a valid syscall. All 300 kernel tests pass.

### Total

- 300 kernel tests, 4 user-mode binaries.

## v0.24.5 — 2026-06-05

### Multi-DLL System

- **Añadido**: `sys_loadlib` (RAX=21) — Nueva syscall que carga un DLL desde NeoFS en un slot libre de la región de DLLs (0x1e000000..0x1e200000). Devuelve la dirección base del DLL cargado.
- **Añadido**: `LOADLIB <path>` — Nuevo comando del shell que carga un DLL desde el filesystem usando `dll_load()`.
- **Añadido**: `libmath-nxl/` — Nueva crate que compila una librería de matemáticas como DLL standalone en `0x1e040000` (slot 1). Exporta 17 funciones: `abs`, `abs_f64`, `min`, `max`, `clamp`, `pow`, `modulo`, `div`, `sqrt_int`, `sqrt_f64`, `sin`, `cos`, `tan`, `log2`, `log`, `exp`.
- **Añadido**: `libneodos/src/lib.rs` — Función `loadlib(path)` que invoca `sys_loadlib` y devuelve la dirección base del DLL.
- **Añadido**: `libneodos-nxl/src/main.rs` — `nxl_sys_loadlib` wrapper y campo `sys_loadlib` en `AbiTable`.
- **Modificado**: `scripts/build.sh` — Añadido build step para libmath-nxl.
- **Modificado**: `scripts/create_neodos_image.py` — Añadido `libmath.nxl` al directorio `LIB` en la imagen NeoDOS FS (inode 30).
- **Total**: 301 kernel tests.

## v0.24.4 — 2026-06-04

### X3. Capability System — Añadido

- **Añadido**: `src/drivers/caps.rs` — Nuevo módulo de capabilities con 11 flags (CAP_IRQ=1, CAP_DMA=2, CAP_MMIO=4, CAP_PORTIO=8, CAP_ALLOC_PAGE=16, CAP_BLOCK_DEVICE=32, CAP_EVENT_BUS=64, CAP_INPUT=128, CAP_LOG=256, CAP_TIMING=512, CAP_MEMORY=1024).
- **Añadido**: `CapabilitySet` wrapper con `has()`, `add()`, `remove()`, `format()`, `count()`.
- **Añadido**: `capability_for_category()` — herencia por categoría: BOOT→todas, SYSTEM→PORTIO|IRQ|MMIO|DMA|EVENT_BUS|INPUT|LOG|TIMING, DEMAND→EVENT_BUS|LOG|TIMING.
- **Añadido**: Capability checking en runtime en cada `hst_*` export function (v3loader.rs y hst.rs). Las funciones rechazan la ejecución si el driver no tiene la capability requerida.
- **Añadido**: `current_driver_id()` en `driver.rs` — tracking del driver activo para capability checks.
- **Añadido**: `caps: u64` field en `DriverInstance` + `set_capabilities()`/`get_capabilities()` en driver_runtime.
- **Añadido**: `ERR_CAPABILITY_DENIED=9` — nuevo código de error para denegaciones de capability.
- **Añadido**: `EVENT_CAP_ESCALATION` (type `0x2000`) — escalation policy: SYSTEM puede pedir CAP_ALLOC_PAGE|BLOCK_DEVICE|MEMORY; DEMAND no puede escalar.
- **Añadido**: `NDREG SHOW` ahora muestra capabilities del driver en hex y formato legible.
- **Añadido**: 11 tests de capability system (flags, CapabilitySet, category defaults, check/enforce, escalation policy).
- **Modificado**: `boot_loader/mod.rs` — establece current driver context antes de llamar entry points.
- **Modificado**: `register_v3_event_bus_handler()` — ahora recibe `driver_id` para establecer contexto en dispatch de eventos.
- **Modificado**: `V3HandlerEntry` — incluye `driver_id` para capability checks en event bridge.
- **Total**: 301 kernel tests (+11).

### Chore: DEVICESEND eliminado

- **Eliminado**: `src/shell/commands/devicesend.rs` — comando legacy obsoleto que solo señalaba un flag atómico sin protocolo real. El Event Bus v2 cubre toda la comunicación con dispositivos.

## v0.24.3 — 2026-06-04

### B6b. Shared library system (libneodos DLL) — COMPLETED

- **Añadido**: `libneodos-nxl/` — Nueva crate que compila libneodos como binario standalone (DLL) con tabla de exportación `AbiTable` en sección `.export_table` en dirección fija `0x1e000000`.
- **Añadido**: `neodos-kernel/src/dll.rs` — Subsistema de carga de DLLs: `init_dll_region()` divide páginas enormes 2MB para región de DLL, `dll_load()` carga ELF, `load_dll()` carga `libneodos.nxl` al arrancar (PHASE 3.86). 8 slots de 256 KB cada uno.
- **Añadido**: `neodos-kernel/src/arch/x64/paging.rs` — `set_pd_user_accessible()` para marcar entradas PD como USER_ACCESSIBLE en regiones no-heap/mmap.
- **Modificado**: `libneodos/` — Refactor completo: todas las llamadas a syscall ahora pasan por la export table del DLL (`export::get_table().*`) en lugar de inline asm directo.
- **Añadido**: `libneodos/src/export.rs` — Estructura `AbiTable` mirror del DLL para acceso a funciones exportadas.
- **Añadido**: `sys_chdir` y `sys_getcwd` — wrappers en DLL y thin lib, conectados al kernel vía AbiTable (syscall 16 y 17).
- **Modificado**: `scripts/build.sh` — Añadido build step para libneodos-nxl.
- **Modificado**: `scripts/create_neodos_image.py` — Añadido directorio `LIB` con `libneodos.nxl` en la imagen NeoDOS FS.
- **Modificado**: `.gitignore` — Ignorar `*.nxl`.

## v0.24.2 — 2026-06-04

### V1. Global Page Cache (advanced) — Reescritura completa

- **Reescrito**: `src/buffer/page_cache.rs` — Reemplazado el page cache de 512 entradas con array plano por un sistema avanzado con hash map O(1) + LRU doubly-linked list O(1).
- **Añadido**: Tabla hash open-addressing personalizada (128 slots, FNV-1a, linear probing, tombstones) — búsqueda O(1) por `(inode, block_num)` sin dependencias externas.
- **Añadido**: LRU doubly-linked list — move-to-head O(1) en acceso, evict-from-tail O(1). Reemplaza el scan lineal de 512 entradas.
- **Añadido**: `flush_batch()` — flush asíncrono por lotes (máx 8 páginas por batch), evita flush síncrono completo.
- **Añadido**: `needs_async_flush()` — dirty threshold al 10% de capacidad para trigger automático.
- **Añadido**: `prefetch()` — pre-lectura explícita de bloques contiguos.
- **Añadido**: `stats()` / `hit_rate()` — estadísticas de hit rate, dirty count, pending writes.
- **Añadido**: Readahead adaptativo — detección de acceso secuencial con ventana exponencial (4→32 bloques).
- **Modificado**: `globals.rs` — `flush_cache_if_needed()` usa `flush_batch()` en vez de `flush()` para write-back asíncrono.
- **Modificado**: `main.rs` — Mensaje de init actualizado a "128 × 4 KB = 512 KB, hash + LRU".
- **Modificado**: `testing.rs` — 13 tests de page cache (create, peek, dirty, invalidate, capacity, stats, hit_rate).
- **Mejora**: Reducción de uso de memoria: 512 KB (128 × 4 KB) vs 2 MB (512 × 4 KB) anteriores.
- **Mejora**: Búsqueda O(1) vs O(n) anterior — rendimiento constante independiente del tamaño del cache.

## v0.24.1 — 2026-06-02

### Boot Benchmark & AHCI Performance Fix

- **Añadido**: `boot_benchmark.rs` — Nuevo sistema de profiling de boot con precisión sub-milisegundo (TSC calibrado contra PIT). Registra `KernelEntry`, `StorageInit`, `StorageReady`, `FirstRead`, `FsMounted`, `ShellReady`.
- **Añadido**: Watchdog de boot integrado en el benchmark (timeout global de 60s, per-stage de 15s) para detectar y loggear cuelgues durante la fase crítica de inicialización sin pánicos crípticos.
- **Modificado**: `boot_ahci.rs` — Añadida instrumentación (comandos, tiempo de espera medio/máximo, iteraciones de polling, timeouts, errores DMA).
- **Corregido**: **AHCI Performance Fix** — Se cambió `hlt_once()` por `spin_loop()` en el bucle de polling de DMA (`dma_xfer`) y port reset. `hlt_once` bloqueaba artificialmente la CPU hasta el siguiente tick del sistema (50ms) por cada comando rápido de AHCI, ralentizando el boot drásticamente. El boot en AHCI pasó de ~15 segundos a **~76 ms**.
- **Corregido**: El timeout de polling en AHCI ahora comprueba el tiempo real `elapsed_ms` (cada 10.000 vueltas del spin_loop) en lugar de un contador de iteraciones estático, evitando falsos timeouts tras cargar el SO.
- **Modificado**: `qemu-debug.sh` y `auto_test.py` ahora aceptan los argumentos `--ahci` (por defecto) y `--ata`.
- **Modificado**: `boot_loader/mod.rs` — El boot loader de drivers NEM ahora descarta intentar cargar la inicialización completa de `ahci.nem` si el benchmark detectó que el boot se completó en modo ATA, evitando warnings confusos en el log.

## v0.24.0 — 2026-06-02

### A11. AHCI NEM standalone driver — Añadido

- **Añadido**: `drivers/ahci/` — Nuevo driver NEM v3 standalone AHCI (SYSTEM category). Inicializa HBA, detecta puertos ATA/ATAPI, registra block devices. DMA polling con PRDT.
- **Eliminado**: `neodos-kernel/src/drivers/ahci.rs` — AHCI driver built-in eliminado (reemplazado por NEM standalone).
- **Modificado**: `boot_loader/mod.rs` — Añadido filtro por `DriverCategory` en `collect_driver_data()`: solo carga drivers con category coincidente (BOOT→Boot, SYSTEM→System).
- **Añadido**: `boot_ahci.rs` — BootAhci stub built-in (DMA polling, single port) para early-boot en fase 3. Prioridad: NVMe > BootAhci > BootAta PIO.

### X6. Async I/O (IRP system) — Añadido

- **Añadido**: `src/irp/mod.rs` — Sistema de I/O Request Packets con `IrpOp` (Read/Write/Flush/IoCtl), `IrpStatus` (Pending/Completed/Error), pool global de 64 slots protegido por `Mutex`, IDs únicos por `AtomicU32`.
- **Añadido**: `irp_alloc()`/`irp_free()`/`irp_get_params()`/`irp_complete()` — API completa de ciclo de vida de IRPs. `irp_get_params()` evita doble-lock devolviendo snapshot de parámetros.
- **Añadido**: `irp_complete()` con soporte de: (a) wake-up de proceso vía scheduler integration con `IRP_WAIT_MAGIC`, (b) completion callback diferido a `WORK_QUEUE` high-priority mediante `Box<IrpCbDispatch>`, (c) chaining via `chain_next` field.
- **Añadido**: `IrpQueue` — cola FIFO circular de 32 IrpId para que dispositivos asíncronos encolen operaciones pendientes.
- **Añadido**: BlockDevice trait extendido con `submit_irp()` e `poll_irp()`. `read_blocks`/`write_blocks` se mantienen como métodos abstractos. Todos los drivers (RamDisk, BootAta, AhciDriver, NvmeDriver, NemBlockDevice) implementan `submit_irp`.
- **Añadido**: `irp_block_current()`/`irp_wake_waiter()` — integración con scheduler: procesos se bloquean en un IRP específico con `waiting_for: IRP_WAIT_MAGIC | irp_id` y son despertados por `irp_complete()`.
- **Añadido**: `irp_sync_read()`/`irp_sync_write()` — helpers síncronos que usan IRPs internamente (útiles para código nuevo que quiera el path IRP).
- **Añadido**: 11 tests (alloc/free, status update, error codes, unique IDs, reuse, queue FIFO, queue wraparound, callback dispatch, Flush op, IoCtl op, params extraction). Total: 284 tests.

### X7. Event Bus v2 — Añadido

- **Añadido**: Event Bus v2 unificado con colas separadas por prioridad: cola de alta prioridad (16 slots, lock-free SPSC) para eventos críticos (timers, IRQ completions) y cola de prioridad normal (64 slots) para eventos de sistema.
- **Añadido**: Suscripción con filtro (`EventFilter`) — los handlers se registran con filtro por event_type, source_mask bitfield y device_id. `register_handler_v2()` con filtro estricto; `register_handler()` crea filtro por tipo automáticamente (backward compatible).
- **Añadido**: Backpressure — ambas colas retornan `Err(())` cuando están llenas (productor no sobrescribe). Nueva constante `ERR_EVENT_BUS_FULL` (−16) para drivers NEM.
- **Añadido**: Eventos con payload dinámico (`push_event_with_dyn_payload()`) — copia del payload en heap, puntero almacenado en data0/data1, auto-liberado tras dispatch.
- **Añadido**: Dispatch en `clear_need_resched()` — eventos procesados en cada retorno de syscall (syscall boundary), garantizando dispatch incluso con sistema en carga.
- **Modificado**: `src/eventbus/mod.rs` — eliminada la separación v1/v2. Arquitectura unificada: cola alta (16 slots) + cola normal (64 slots) + tabla de handlers con filtros (64 entradas). Backward compatible: todas las APIs v1 existentes (`push_event`, `register_handler`, `unregister_handler`, `dispatch_pending`, `dispatch_one`) mantienen su firma.
- **Modificado**: `src/eventbus/v2.rs` — eliminado (contenido migrado a mod.rs).
- **Modificado**: `src/syscall.rs::clear_need_resched()` — añadido `EVENT_BUS.dispatch_pending()` para procesar eventos en cada syscall return.
- **Modificado**: Event struct sin cambios (ABI-stable para drivers NEM v3).
- **Añadido**: 8 nuevos tests: priority_order, filter_by_type, strict_filter, unregister_by_name, high_queue_overflow, dyn_payload_lifecycle, filter_wildcard, filter_source_mask.
- **Total**: 273 kernel tests + 4 user-mode binaries.

## v0.23.2 — 2026-06-02

### X5. Deferred work queues — Añadido

- **Añadido**: Sistema de bottom-half (work queues) para ejecución diferida de trabajo fuera del contexto de IRQ.
  Dos niveles de prioridad: (1) **High-priority** procesada en `clear_need_resched()` (syscall return path), y
  (2) **Low-priority** procesada en el idle loop del scheduler.
- **Añadido**: `src/work_queue.rs` — implementación lock-free SPSC ring buffer (64 slots por nivel)
  con `WorkQueueManager` global y API `push_high()`/`push_low()`/`process_high()`/`process_low()`.
- **Modificado**: `scheduler.rs` idle loop — procesa high-priority y low-priority work queues
  antes de `EVENT_BUS.dispatch_pending()`.
- **Modificado**: `syscall.rs::clear_need_resched()` — procesa high-priority work queue en cada
  retorno de syscall (interruptores ya deshabilitados en handler int 0x80).
- **Añadido**: 6 tests de work queue: push/pop, FIFO order, empty, overflow, high/low isolation,
  pending flag.
- **Total**: 265 kernel tests + 4 user-mode binaries.

## v0.23.1 — 2026-06-02

### Bugfix: User-mode callee-saved register corruption

- **Corregido**: `exit_to_kernel` ahora restaura registros callee-saved (rbx, r12-r15, rbp) que el proceso usuario pisaba, corrompiendo las variables locales del shell (PID, filename). Fix: guardar/restaurar en `execute_usermode_asm`/`exit_to_kernel` (`usermode.rs`).
- **Corregido**: Race condition en `sys_exit`: `request_exit_to_kernel()` se llamaba fuera de `without_interrupts`, permitiendo que un timer IRQ se disparara antes de que `EXIT_NOW=1`, causando GPF en la cadena de retorno. Fix: mover la llamada dentro del closure (`syscall.rs`).
- **Total**: 259 kernel tests + 4 user-mode binaries.

## v0.23.0 — 2026-05-29

### A2. Priority Scheduler — Añadido

- **Añadido**: Sistema de 4 niveles de prioridad (`PRIORITY_HIGH`, `PRIORITY_ABOVE_NORMAL`, `PRIORITY_NORMAL`, `PRIORITY_IDLE`) con time-slicing dinámico (400/200/100/50 ticks).
- **Añadido**: `schedule()` ahora selecciona procesos por nivel de prioridad (HIGH→IDLE), round-robin dentro del mismo nivel.
- **Añadido**: `on_timer_tick()` decrementa `time_slice_remaining` cada tick; al expirar, marca el proceso Ready y dispara `NEED_RESCHED`.
- **Añadido**: Preemption desde Ring 3 en `timer_handler_inner`: detecta CS=0x1B, guarda RSP, llama `schedule()`, cambia TSS.RSP0, retorna nuevo RSP.
- **Añadido**: Aging cada 100 ticks: procesos Ready sin ejecutar por >= 1000 ticks reciben boost de prioridad (evita starvation).
- **Añadido**: `sys_yield` (RAX=2) implementado correctamente: Running→Ready + reseteo de time slice + `NEED_RESCHED`.
- **Añadido**: 7 tests de scheduler: prioridad, round-robin, time-slice, aging.
- **Modificado**: `Process` struct: nuevos campos `priority`, `time_slice_remaining`, `ticks_since_scheduled`.
- **Modificado**: `Process::new_ring3()` asigna `PRIORITY_NORMAL` por defecto.
- **Añadido**: `PRI` shell command — cambia la prioridad de un proceso en tiempo de ejecución.
- **Añadido**: `sched_set_process_priority()` en `Scheduler` (validación de rango, reseteo de time slice).
- **Añadido**: Columna `PRI` en salida de `PS` (H/AN/N/I para niveles de prioridad).
- **Añadido**: `CPUTEST.NXE` — binary user-mode para tests de prioridad (CPU-bound, cuenta hasta 200M).
- **Añadido**: Test `sched_set_process_priority` en suite de scheduler.
- **Total**: 256 kernel tests + 4 user-mode binaries.

## v0.22.0 — 2026-05-29

### ATA NEM Standalone Driver — Añadido

- **Añadido**: `drivers/ata/` — NEM v3 standalone driver for ATA storage (SYSTEM category). Scans PCI for IDE controller with bus-master DMA capability, initializes primary + secondary channels, supports DMA read/write (via PRDT) and PIO multi-sector fallback. Each active channel registers a `NemBlockDevice` via `hst_register_block_device()`.
- **Añadido**: `drivers/block.rs` — `NemBlockDevice` struct wrapping NEM driver callbacks as a `BlockDevice` trait. `register_nem_block_device()` / `unregister_nem_block_device()` public API.
- **Añadido**: `v3loader.rs` — kernel export `hst_register_block_device()` and `hst_unregister_block_device()` for NEM drivers to register block devices with the kernel's `BlockDeviceManager`.
- **Modificado**: `ata.rs` (kernel) — reducido a `BootAta` PIO-only boot stub (primary channel only, no DMA). Used during early boot for GPT parsing, superblock read, and block cache warmup before NEM drivers load.
- **Modificado**: `storage_manager.rs` — simplificado: NVMe → AHCI → ATA boot stub priority. Removed legacy `find_ide_controller()` and `enable_bus_master()` inline PCI scan (now handled by the standalone NEM ATA driver).
- **Modificado**: `block.rs` — removed `AtaWithAhciFallback` wrapper. `BootAta` directly implements `BlockDevice`.
- **Modificado**: `scripts/build.sh` — añadida compilación de `ata.nem` via `build_nem.py`.
- **Modificado**: `scripts/create_neodos_image.py` — añadido `ata.nem` a la imagen del sistema de archivos NeoDOS.
- **Modificado**: `scripts/qemu-debug.sh` — cambiado `-machine q35` a `-machine pc` (PIIX3) para compatibilidad con controlador IDE.
- **Eliminado**: ATA bus-master DMA inline code (DMA buffers, PRDT, PCI scan) — movido al standalone NEM driver.
- **Categoría**: SYSTEM (cargado desde `C:\SYSTEM\DRIVERS\SYSTEM\`).
- **Total**: 248 kernel tests + 4 user-mode binaries.

## v0.21.0 — 2026-05-28

### PCI NEM Driver — Añadido

- **Añadido**: `drivers/pci/` — NEM v3 standalone driver para configuración PCI. Escanea el bus 0 al iniciar y lista todos los dispositivos encontrados (vendor, device, clase, subclass, prog-if, revisión).
- **Añadido**: Servicio Event Bus para otros drivers NEM: `EVENT_PCI_READ_CONFIG` (0x1000) y `EVENT_PCI_WRITE_CONFIG` (0x1001) con respuestas `EVENT_PCI_READ_RESULT` (0x1002) y `EVENT_PCI_WRITE_DONE` (0x1003).
- **Modificado**: `drivers/pci.rs` (kernel) — reducido a solo 4 primitivas de acceso al espacio de configuración PCI (`pci_config_read/write_dword/word`).
- **Modificado**: `storage_manager.rs` — `find_ide_controller()` y `enable_bus_master()` movidos inline desde el módulo PCI.
- **Modificado**: `nvme.rs` — `find_nvme_controller()` y `nvme_enable()` movidos inline.
- **Eliminado**: `pci::find_acpi_pm1_cnt_port()` — código muerto (ACPI NEM driver ya tiene su propia detección PCI).
- **Categoría**: SYSTEM (cargado desde `C:\SYSTEM\DRIVERS\SYSTEM\`), Lifecycle type (2).
- **Total**: 245 kernel tests + 4 user-mode binaries.

## v0.20.0 — 2026-05-28

### A5. Global Page Cache — Añadido

- **Añadido**: `src/buffer/page_cache.rs` — Central 4 KB page cache (512 entries × 4 KB = 2 MB) for filesystem file data I/O.
- **LRU eviction**: `find_lru()` scans for oldest `last_access` entry; prefers invalid slots.
- **Dirty write-back**: `flush()` writes all dirty pages via `dev.write_blocks()`. `flush_inode()` flushes one inode.
- **Read/write integration**: NeoFS `read_file_to_buf()`, `read_file()`, and `write_file()` now take `&mut PageCache` and go through the cache (8 sectors at a time via `read_page()`/`get_page_mut()`).
- **`with_page_cache()`**: Public accessor in `globals.rs` — `PAGE_CACHE` global behind `spin::Mutex`.
- **Timer-driven flush**: `NEED_PAGE_CACHE_FLUSH` atomic set every 180 ticks in timer IRQ, flushed in `flush_cache_if_needed()` alongside existing `NEED_CACHE_FLUSH`.
- **mmap integration**: `load_file_mmap_page()` checks PageCache first before falling back to VFS read.
- **Optimización**: Hizo `PageCache::new()` un `const fn` para evitar un temporal de 2 MB en la pila de `rust_start`, que causaba un page fault al arrancar.
- **Tests**: 8 unit tests (create_empty, peek_miss, mark_dirty, invalidate_noop, invalidate_multiple, entry_count_bounds, dirty_count, peek_returns_none).
- **Total**: 245 kernel tests + 4 user-mode binaries.

## v0.19.0 — 2026-05-28

### ACPI Poweroff Driver — Añadido

- **Añadido**: `drivers/acpi/` — NEM v3 standalone driver for ACPI S5 poweroff. Scans PCI for PIIX4 (0x7113) / ICH9 (0x2918/0x2916) LPC bridges, detects PM1a port via GPIO/ABASE registers, and writes `SLP_TYP_S5 | SLP_EN` to trigger soft-off.
- **Añadido**: Fallback poweroff ports — QEMU Bochs (0x604, 0x2000) and PS/2 keyboard reset (0x64, 0xFE) in cascade after ACPI S5.
- **Añadido**: `EVENT_SHUTDOWN = 12` to event bus constants. `POWEROFF`/`SHUTDOWN`/`EXIT` shell command pushes event → ACPI driver dispatches → HAL poweroff fallback.
- **Añadido**: `-no-reboot` flag to `scripts/qemu-debug.sh` so QEMU exits on guest shutdown.
- **Añadido**: ACPI match arm in boot loader (`register_v3_event_bus_handler` for `EVENT_SHUTDOWN`).
- **Modificado**: `shell/commands/shutdown.rs` — calls `hal::poweroff()` after event dispatch as final fallback (replaced bare HLT loop).
- **Eliminado**: `neodos-kernel/src/drivers/acpi.rs` — legacy RSDP/RSDT/FADT parser (replaced by NEM driver PCI-based detection).
- **Tests**: 237 kernel tests + 4 user-mode binaries (previous count before v0.20.0).

### PS/2 Double-Character Fix — Corregido

- **Corregido**: Boot loader fallthrough `_` arm registered `v3_event_bridge` for `EVENT_KEYBOARD_INPUT` with unknown drivers' `driver_on_event`. This created a duplicate event bus handler that called `process_scancode` twice per keystroke → every character appeared doubled (e.g. `tteesstt`).
- **Fix**: Changed `_` arm to `true` (bind without registering any handler). Known drivers (PS2KBD, SERIAL, RTC, ACPI) have explicit match arms.

## v0.18.0 — 2026-05-27

### X1. Kernel Object Manager (KOBJ) — Añadido

- **Añadido**: `src/kobj/mod.rs` — KOBJ core module. Unified kernel object system with reference counting, type identification, and metadata tracking.
- **KObjType**: Enum with 9 types (Unknown, Process, Driver, Device, Pipe, EventBus, BlockDevice, Filesystem, MemoryRegion).
- **KObjEntry**: Per-object metadata (KObjId, refcount, type, 24-byte name, flags, creation tick, native_id).
- **KObjRegistry**: 64-slot thread-safe registry protected by `spin::Mutex`. Register, unregister, lookup, ref_inc, ref_dec, iteration.
- **Public API**: `kobj_register()`, `kobj_unregister()`, `kobj_ref()`, `kobj_unref()`, `kobj_lookup()`, `kobj_count()`, `kobj_iter_snapshot()`.
- **Integración**: Processes registered on creation (`scheduler.rs`), unregistered on kill/exit. Drivers registered on load (`driver_runtime.rs`), unregistered on remove. Pipes registered on alloc (`pipe.rs`), unregistered on free.
- **Shell**: `KOBJ` command lists all registered kernel objects (ID, type, name, refcount, native ID).
- **Tests**: 8 tests (register/unregister, refcount, type enum, entry name, registry full, lookup, double unregister, count).
- **Total**: 237 kernel tests + 4 user-mode binaries.

## v0.17.2 — 2026-05-27

### X2. Unified Handle Table — Añadido

- **Añadido**: `src/handle.rs` — Unified handle table module. Per-process resource abstraction replacing `FdEntry`/`FdTable`.
- **Handle types**: CLOSED, STDIN, STDOUT, STDERR, PIPE_READ, PIPE_WRITE, FILE, DEVICE, EVENT.
- **File handles**: store drive+inode+per-open offset cursor for independent read/write positioning.
- **sys_open**: now returns a small integer fd (handle index) instead of packed `(drive<<32)|inode`.
- **sys_readfile / sys_writefile**: take fd instead of packed handle; respect per-handle offset.
- **sys_close**: handles all resource types (pipes, files, devices, events).
- **sys_mmap** (file-backed): takes fd instead of packed handle.
- **Modificado**: `scheduler.rs` — `Process.fd_table` → `Process.handle_table`.
- **Modificado**: `pipe.rs` — removed `FdEntry`, `FdTable`, FD_* constants (moved to handle.rs).
- **Modificado**: `libneodos` — `File` struct uses `u8` fd, `sys_open` returns `u8`.
- **Modificado**: user binaries `filetest`, `systest`, `alltest` — use fd-based API.
- **Total**: 233+ kernel tests + 4 user-mode binaries.

## v0.17.1 — 2026-05-26

### Device Model + TSR Removal — Eliminado

- **Eliminado**: `src/devices/mod.rs` — Device Model + HAL Binding Layer v0.3 (replaced by direct NEM v3 driver model + Event Bus + HAL ABI v0.3)
- **Eliminado**: `src/tsr/mod.rs` — TSR (Terminate-and-Stay-Resident) module system (legacy, superseded by NEM v3 driver framework)
- **Eliminado**: `src/shell/commands/devices.rs` — DEVICES shell command
- **Eliminado**: `src/shell/commands/tsr.rs` — TSR shell command
- **Modificado**: `globals.rs` — removed `DEVICE_REGISTRY` global
- **Modificado**: `main.rs` — removed `devices::register_boot_devices()` call
- **Modificado**: `handler.rs` — removed TSR and DEVICES command entries
- **Modificado**: `idt.rs` — removed `tsr::dispatch_interrupt(0x1C)` from timer handler
- **Total**: 229 kernel tests + 4 user-mode binaries (unchanged)

## v0.17.0 — 2026-05-26

### W1. ABI Negotiation Layer — Añadido

- **Añadido**: `src/drivers/abi/mod.rs` — ABI version negotiation formalizada entre kernel y drivers NEM. `AbiVersion` struct, `NegotiationResult` enum (Compatible/CompatibleWithWarnings/Incompatible), `negotiate()` con overlap window check y niveles de warning.
- **Integrado**: v3loader `validate_v3_abi()` ahora delega en `drivers::abi::negotiate_default()`.
- **Tests**: 10 tests unitarios (válido, demasiado nuevo, demasiado antiguo, campos cero, out-of-order, warnings).

### W4. Driver Dependency Resolver — Añadido

- **Añadido**: `src/drivers/dependency/mod.rs` — Resolución automática de dependencias entre drivers NEM. `DependencyGraph` con topological sort DFS y detección de ciclos.
- **Convención**: Drivers declaran dependencias mediante símbolos `__dep_DRIVERNAME` en la symbol table NEM. `resolve_nem_symbol_dependencies()` extrae deps automáticamente.
- **Integrado**: Boot loader v2 escanea drivers, construye grafo de dependencias y carga en orden topológico por categoría.
- **Tests**: 13 tests unitarios (empty, simple, chain, diamond, ciclo, missing dep, case insensitivity, multi-driver).

### Boot Loader v2

- **Actualizado**: `src/drivers/boot_loader/mod.rs` — `boot_load_all()` v2 usa `DependencyGraph` para ordenar carga dentro de cada categoría (BOOT/SYSTEM). ABI validation delegada al módulo ABI negotiation.
- **Tests**: +2 tests (collect_driver_data_empty, build_dep_graph_empty).

### Total

- **Nuevos tests**: 25 (10 ABI + 13 dependency + 2 boot loader)
- **Total**: 229 kernel tests + 4 user-mode binaries
- **Bump**: v0.17.0

## v0.16.8 — 2026-05-26

### Kernel Slab Allocator (A3) — Añadido

- **Añadido**: `src/slab.rs` — slab allocator con 9 size classes (8, 16, 32, 64, 128, 256, 512, 1024, 2048 bytes). O(1) alloc/free mediante free list de u16 indices dentro de páginas de 4 KB. Cada SlabPage tiene header de 32 bytes con magic "SLAB" + metadatos de lista libre.
- **Añadido**: `allocator.rs` reescrito para usar `SlabAllocator` como `#[global_allocator]`, con `linked_list_allocator::LockedHeap` como fallback para objetos >2 KB o alineación >16 bytes.
- **Añadido**: `memory::reserve_range()` — función pública para marcar rangos de frames como usados, evitando colisiones entre slab pages y el heap del fallback.
- **Añadido**: 9 tests slab: `slab_box_u8`, `slab_box_u64`, `slab_box_many_small`, `slab_box_many_64`, `slab_box_large_fallback`, `slab_string_heap`, `slab_vec_u32`, `slab_mix_sizes`, `slab_free_reuse`.
- **Total**: 204 kernel tests + 4 user-mode binaries

## v0.16.7 — 2026-05-25

### libneodos (S6) — Añadido

- **Añadido**: `libneodos/` — standard library para procesos Ring 3 en Rust
- **Añadido**: `libneodos/src/syscall.rs` — wrappers seguros para todas las syscalls (exit, write, read, open, readfile, writefile, close, brk, mmap, munmap, yield, getpid) con inline asm `int 0x80`
- **Añadido**: `libneodos/src/io.rs` — módulo IO con Stdout/Stdin/Stderr, implementación `core::fmt::Write` para formatted output, funciones `_print`/`_eprint` con buffer stack de 1024 bytes
- **Añadido**: `libneodos/src/fs.rs` — módulo FS con `File::open()`, `File::read()`, `File::write()` sobre handles devueltos por sys_open
- **Añadido**: `libneodos/src/mem.rs` — módulo memoria con `brk()`, `sbrk()`, `mmap()`, `munmap()`, constantes `PROT_READ`, `PROT_WRITE`, `MAP_ANONYMOUS`
- **Añadido**: `libneodos/src/macros.rs` — macros `print!`, `println!`, `eprint!`, `eprintln!` con soporte CRLF
- **Añadido**: `libneodos/src/lib.rs` — panic handler que llama `sys_exit(1)`
- **Añadido**: `libneodos/user.ld` — linker script de referencia para compilar ELF64 a 0x400000
- **Añadido**: `userbin/hello_lib/` — sample user binary en Rust que demuestra el uso de libneodos (print, getpid, yield, file read, sys_exit)
- **Total**: 196 kernel tests + 4 user-mode binaries + libneodos compilado

## v0.16.6 — 2026-05-25

### NEM v3 Serial Driver (COM1 IRQ4) — Añadido

- **Añadido**: `drivers/serial/` — NEM v3 serial driver para COM1 con soporte IRQ4 (RX data vía Event Bus `EVENT_SERIAL_DATA`). driver_init() reconfigura UART 16550A (38400 baud, 8N1, FIFO 14 bytes, RDA interrupt habilitado). driver_on_event() recibe bytes seriales y hace loopback por THR.
- **Añadido**: `scripts/build.sh` — compila serial driver a `SYSTEM/serial.nem` en el paso `--neodos-image`
- **Añadido**: `scripts/create_neodos_image.py` — inodo 22 para serial.nem, data blocks en bloque 23+, entrada en directorio SYSTEM
- **Modificado**: `arch/x64/pic.rs` — master PIC mask cambiado de 0xF8 a 0xE8 (IRQ4 desenmascarado)
- **Modificado**: `arch/x64/idt.rs` — añadido `serial_handler` en IDT[36] (IRQ4) con while-loop que drena FIFO y envía `EVENT_SERIAL_DATA` al Event Bus. `ack_irq(36)` envía EOI al master PIC.
- **Modificado**: `devices/mod.rs` — com1 registrado con `CAP_IRQ` y `irq=Some(36)`
- **Modificado**: `drivers/boot_loader/mod.rs` — serial driver registrado en Event Bus para `EVENT_SERIAL_DATA` durante boot
- **Corregido**: `drivers/nem/v3loader.rs` — **BUG CRÍTICO**: `V3_EVENT_FN` era un único AtomicUsize global sobrescrito al cargar el segundo driver v3 (serial), causando que todos los eventos de teclado se enrutaran al driver serial y se perdieran silenciosamente. Reemplazado por una tabla de dispatch (`V3_HANDLERS` con `MAX_V3_HANDLERS=8` entradas) que busca el handler correcto por `event_type`. El bug existía desde la implementación de v3 bridge (v0.16.0) pero era invisible con un solo driver.
- **Total**: 195 tests kernel + 4 user-mode binaries

## v0.16.4 — 2026-05-23

### FSCK utility (S5) — Añadido

- **Añadido**: `src/fs/fsck.rs` — módulo de verificación de integridad NeoDOS
- **Añadido**: Superblock validation (magic, block_size, num_blocks, num_inodes, label length)
- **Añadido**: Inode table integrity checks (mode bits, inode_num mismatch, block pointer bounds)
- **Añadido**: Cross-linked block detection via block ownership map
- **Añadido**: Directory tree walk with cycle protection (MAX_DIR_DEPTH=32)
- **Añadido**: Orphan inode detection (inodes not reachable from root)
- **Añadido**: Dangling directory entry detection and entry-type vs mode mismatch
- **Añadido**: Repair mode (`FSCK /F`) — restores superblock, clears invalid modes, removes cross-links, frees orphans, deletes dangling entries, flushes cache
- **Añadido**: `cmd_fsck` — shell command `FSCK` with `[drive:]` and `/F` support
- **Añadido**: 6 unit tests for validation helpers (mode, block ptr, block count, is_used, range)
- **Total**: 196 tests kernel + 4 user-mode binaries

## v0.16.3 — 2026-05-23

### Process exit full cleanup (S7) — Modificado

- **Añadido**: `Process::take_kernel_stack()` — método público para tomar y liberar `Box<AlignedKStack>`
- **Añadido**: `Scheduler::recycle_terminated(pid)` — remueve proceso Terminated de la tabla, liberando kernel stack, cwd_path y demás owned resources
- **Añadido**: `scheduler::cleanup_terminated_process(pid)` — wrapper público con `without_interrupts`
- **Modificado**: `kill_pid()` — ahora libera heap, mmap, pipes, user slot y kernel stack, y recicla el slot inmediatamente
- **Modificado**: `cmd_run()` — llama a `cleanup_terminated_process()` tras `wait_for_process()` para reciclar slot y kernel stack al salir
- **Modificado**: `sys_waitpid` — recicla slot del proceso esperado tras detectar Terminated
- **Total**: 190 tests kernel + 4 user-mode binaries

## v0.16.2 — 2026-05-23

### IPC / Pipes (S2) — Añadido

- **Añadido**: `src/pipe.rs` — PipeManager con 16 buffers de 4 KB + refcounting automático
- **Añadido**: Per-process `fd_table[16]` en Process, con FdEntry (stdin/stdout/pipe reader/pipe writer)
- **Añadido**: `sys_pipe` (RAX=5) — crea pipe, devuelve [read_fd, write_fd]
- **Añadido**: `sys_dup2` (RAX=6) — duplica fd para redirección stdin/stdout
- **Modificado**: `sys_read` (RAX=4) — soporta pipe reader fds, bloquea con -EAGAIN vía scheduler
- **Modificado**: `sys_write` (RAX=1) — soporta pipe writer fds y fd como primer argumento
- **Modificado**: `sys_close` (RAX=13) — cierra pipe fds (decrementa refcount, libera pipe si refs=0)
- **Modificado**: `syscall_try_resched` — ya no sobreescribe estado Blocked
- **Añadido**: 13 pipe tests: alloc/free, write/read, EOF, EPIPE, blocking, fd table
- **Total**: 190 tests kernel + 4 user-mode binaries

## v0.16.1 — 2026-05-23

### Memory-mapped files (A4) — Añadido

- **Añadido**: `MmapRegion` struct + VMA list per-process en `scheduler.rs`
- **Añadido**: `sys_mmap` (RAX=19) — lazy mapping: solo registra VMA, páginas al page fault
- **Añadido**: `sys_munmap` (RAX=20) — libera páginas físicas y elimina VMA
- **Añadido**: Región mmap dedicada 0x20000000..0x22000000 (32 MB) con demand paging
- **Añadido**: Soportes: anónimo (zero-filled lazy) y file-backed (lazy loading desde NeoFS)
- **Añadido**: `handle_mmap_page_fault()` en page fault handler para resolución on-demand
- **Añadido**: `Vfs::stat()` wrapper público, `Vfs` ahora exporta `stat(drive, inode)`
- **Añadido**: `is_user_ptr_valid()` extendido para cubrir regiones mmap
- **Añadido**: 6 tests mmap: estructura, flags, direcciones, VMA add/remove
- **Añadido**: sys_exit ahora libera todas las regiones mmap del proceso
- **Modificado**: syscall trampoline pasa R8/R9 como arg4/arg5 (nuevos parámetros mmap)
- **Modificado**: `syscall_dispatch` firma: 6 argumentos (rax, rbx, rcx, rdx, r8, r9)
- **Total**: 177 tests kernel + 4 user-mode binaries

## v0.16.0 — 2026-05-23

### Driver Certification Pipeline v1

- **Añadido**: State machine de 7 estados: Loaded → Initialized → Registered → Bound → Active + Faulted + Unloaded
- **Añadido**: `try_transition()` con validación estricta — solo transiciones secuenciales permitidas
- **Añadido**: `certify_and_activate()` — solo activa driver si completó todas las 5 etapas
- **Añadido**: `last_error: u32` + `certification_step: u8` en `DriverInstance` (9 códigos de error)
- **Añadido**: `inactive_reason()` — diagnóstico humano de por qué un driver no es ACTIVE
- **Añadido**: `pipeline_progress()` — array de 5 bools mostrando progreso del pipeline
- **Añadido**: `PipelineStep` enum — tracking de qué etapa falló (LOAD/INIT/REGISTER/BIND/CERTIFY)
- **Añadido**: `state_counts()`, `loaded_count()`, `faulted_count()` — desglose por estado
- **Modificado**: `active_count()` ahora solo cuenta ACTIVE (no "not Unloaded")
- **Modificado**: `drivers/nem/loader.rs` — pipeline completo con transiciones en cada etapa
- **Modificado**: `drivers/driver_loader.rs` — legacy loader deja driver en LOADED (no init)
- **Añadido**: `NDREG DEBUG <name>` — checklist de 5 pasos diagnósticos LOADED≠ACTIVE
- **Añadido**: Pipeline visual `█████` en NDREG LIST/RUNTIME (progreso L-I-R-B-A)
- **Añadido**: 21 tests de state machine: transiciones válidas/inválidas, certify, error tracking, counts, pipeline_progress
- **Total**: 171 tests kernel + 4 user-mode binaries

## v0.15.0 — 2026-05-21

### ELF64 Loader — Añadido

- **Añadido**: `src/elf.rs` — ELF64 loader (header validation, PT_LOAD segment loading, .bss zero-fill)
- **Añadido**: Auto-detección ELF vs flat binary en `cmd_run` (por magic `\x7fELF`)
- **Añadido**: 7 tests ELF64 (header validation, invalid magic/class/machine, truncated header, segment loading, bad phentsize)
- **Añadido**: `userbin/generate_hello_elf.py` — genera `hello.elf` (ELF64 equivalente a `hello.nxe`)
- **Añadido**: `hello.elf` incluido en imagen NeoDOS FS
- **Total**: 150 tests kernel + 4 user-mode binaries

### Syscall ABI Stabilization (S1)

- **Añadido**: `SyscallNum` enum con `from_u64()` — mapeo declarativo de números a syscalls
- **Añadido**: `SyscallError` enum (16 códigos: Inval, NoEnt, NoMem, Acces, BadF, Fault, NoSys, Again, Pipe, Exist, NotDir, IsDir, Io, NoDev, Busy)
- **Añadido**: `err_to_u64()` — codifica errores como u64 negativo (NoEnt→`0xFFFF_FFFF_FFFF_FFFE`)
- **Añadido**: `syserr!` macro — retorno limpio de errores desde handlers
- **Añadido**: `validate_abi()` — assert boot-time de todos los números y codificaciones
- **Modificado**: `syscall_dispatch` reescrito como `match num { SyscallNum::Xxx => ...}` en lugar de `match rax`
- **Modificado**: `sys_read` usa `input::pop_byte()` en vez del buffer interno del teclado
- **Eliminado**: `[SYS]` debug logs redundantes de paths exitosos
- **Eliminado**: doble-print (`[user]` prefix) en sys_write
- **Total**: 150 tests kernel + 4 user-mode binaries

## v0.14.0 — 2026-05-21

### Event Bus v1 + 9 tests + 143 total

- **Añadido**: `src/eventbus/mod.rs` — Event Bus v1 subsystem
- **Añadido**: `Event` structure (`#[repr(C)]`, event_id, type, source, timestamp, device_id, data0/data1, flags) — 56 bytes, monotonic ID
- **Añadido**: Lock-free SPSC ring buffer (64 slots) for IRQ-safe event injection
- **Añadido**: 11 event types (TIMER_TICK, KEYBOARD_INPUT, SERIAL_DATA, DISK_IO_COMPLETE, PROCESS_EXIT, DRIVER_LOADED, DRIVER_CRASH, POLICY_VIOLATION, FS_MOUNTED, USER)
- **Añadido**: 4 event sources (HAL, DRIVER, KERNEL, USERLAND)
- **Añadido**: `register_handler()` / `unregister_handler()` — driver callback registration (max 32)
- **Añadido**: `dispatch_one()` / `dispatch_pending()` — scheduler-controlled dispatch
- **Añadido**: `push_event()` in IRQ handlers (TimerTick→PIT IRQ, KeyboardInput→PS/2 IRQ)
- **Añadido**: `EVENT_BUS.dispatch_pending()` in idle loop (scheduler integration)
- **Añadido**: 9 Event Bus tests: create, push/pop, ordering, overflow, monotonic ID, handler register/dispatch, type filter, unregister, empty queue
- **Total**: 143 tests kernel + 4 user-mode binaries

### Command history + HELP system + NeoFS tests + Bugfixes

- **Añadido**: Historial de comandos — ↑/↓ navegan historial circular (32 entradas). Flechas emitidas como 0x01/0x02 desde el driver PS/2
- **Añadido**: `usage` field en `CommandEntry` con texto detallado por comando
- **Añadido**: `HELP <comando>` muestra ayuda detallada (ej: `HELP DIR`)
- **Añadido**: `DIR /?`, `TYPE -h`, `CD --help` etc. — `/?, -h, --help` funciona en todos los comandos automáticamente
- **Añadido**: 21 nuevos tests NeoFS (75 total): permission rendering (7), all 32 5-bit combinations, upper-bit isolation, timestamp boundaries/independence, DirectoryEntry max name/all attrs/inode_num edge cases, Inode all-fields-max/mixed, corruption byte-flip (Inode + DirectoryEntry), deterministic LCG serialization stress (500 iter each), mode field full u16 cycle
- **Añadido**: `PERM_R/W/X/S/D` constantes públicas en `neodos_fs.rs` (test-local copies eliminadas)
- **Añadido**: Comando `DIR` muestra permisos `RWXSD` vía `fmt_perms()` en `dir.rs`
- **Añadido**: `normalize_path()` en `cd.rs` — resuelve `..`, `.`, separadores duplicados
- **Corregido**: `neofs_dirent_all_attribute_bits` — `copy_from_slice` con 3-byte source en slice de 4 bytes
- **Corregido**: `neofs_perm_render_with_file_mode` — esperaba `--XSD` pero no incluía `PERM_D`
- **Corregido**: `neofs_corrupt_inode_flip_byte` — flip en byte 2 corrompía `inode_num`, cambiado a padding
- **Corregido**: `0..65536u16` → `0..=65535u16` (u16 overflow)
- **Total**: 120 tests kernel + 4 user-mode binaries

## v0.15.2 — 2026-05-20

### DIR permissions display + NeoFS test constants públicas

- **Añadido**: Constantes `PERM_R`/`PERM_W`/`PERM_X`/`PERM_S`/`PERM_D` en `neodos_fs.rs` (bits 0-4 del campo `mode`, coexisten con MODE_DIR/MODE_FILE)
- **Añadido**: El comando `DIR` muestra permisos en formato `RWXSD` (guión por permiso ausente)
- **Migrado**: Tests de permisos NeoFS usan las constantes públicas de `neodos_fs.rs` en vez de locales
- **Corregido**: Test `neofs_dirent_invalid_entry_type` — `copy_from_slice` fallaba por mismatch de longitud (3-byte "BAD" en slice de 4 bytes)
- **Total**: 99 tests kernel + 4 user-mode binaries

## v0.15.1 — 2026-05-20

### NeoFS Metadata Validation Test Suite

- **Añadido**: 36 tests de metadatos NeoFS en testing.rs (10 categorías)
- **Cubierto**: mode (FILE/DIR), timestamps (atime/mtime/ctime), serialización round-trip
- **Cubierto**: DirectoryEntry attributes (DOS attrs: R, H, S, V, D, A)
- **Cubierto**: inode_block_count pure function (edge cases: empty, cross-block, max, root dir)
- **Cubierto**: corruption/edge cases (zero-length name, max values, extra bits en mode)
- **Cubierto**: stress (toggle mode, uid cycle, timestamp churn)
- **Total**: 81 tests kernel + 4 user-mode binaries

## v0.15.0 — 2026-05-20

### Storage Manager — init estructurado + limpieza de globals legacy

- **Añadido**: `drivers/storage_manager.rs` — orquestador de inicialización de almacenamiento
- **Refactorizado**: `main.rs` init de ATA/AHCI/PCI reemplazado por `storage_manager::init_storage()`
- **Migrado**: `iso9660.rs` de `ATA_DRIVER.lock()` → `BLOCK_DEVICES.lock().get(0)`
- **Migrado**: `fat32.rs` de `ATA_DRIVER.lock()` → `BLOCK_DEVICES.lock().get(0)`
- **Eliminado**: `globals::ATA_DRIVER`, `globals::ATA_DRIVER_SECONDARY`, `globals::AHCI_DRIVER` (legacy)
- **Eliminada**: dependencia directa de FAT32/ISO9660 en globals legacy

## v0.14.0 — 2026-05-19

### HAL ABI v0.3 — KCR Compliance Fix

- **Añadido** (HAL): `inw`/`outw`/`inl`/`outl` — I/O de 16 y 32 bits para ATA, PCI, UHCI
- **Añadido** (HAL): `read_cr2`/`read_cr3`/`write_cr3` — registros de control de x86_64
- **Añadido** (HAL): `flush_tlb(virt)` — invlpg público
- **Añadido** (HAL): `interrupts_enabled()` — lectura de RFLAGS.IF vía pushfq
- **Añadido** (HAL): `hlt_once()` — HLT individual (retorna tras la próxima IRQ)
- **Añadido** (HAL): `increment_ticks()` — incremento atómico del contador de ticks
- **Añadido** (HAL): `without_interrupts(||{})` — helper con save/restore de IF
- **Movido**: `walk_ptes_4k` de `arch/x64/paging.rs` a `hal/x64/mem.rs` — elimina dependencia circular HAL→arch
- **Eliminada**: dependencia de HAL en `crate::arch::x64::paging::walk_ptes_4k` — HAL es self-contained
- **Eliminado**: código duplicado `flush_tlb_entry` en `paging.rs` — usa `hal::flush_tlb`
- **Migrado**: 8 drivers (ATA, PCI, keyboard, RTC, UHCI, USB HID, serial, PIC) de `x86_64::Port`/`asm!()` a `hal::inb/outb/inw/outw/inl/outl`
- **Migrado**: 12 usos de `without_interrupts()` del crate `x86_64` a `hal::without_interrupts()`
- **Migrado**: 5 `asm!("hlt")` a `hal::hlt_once()` en shell, scheduler, syscall, shutdown
- **Migrado**: 5 accesos directos a `TIMER_TICKS` a `hal::get_ticks()`, escritura a `hal::increment_ticks()`
- **Migrado**: frame allocator en `paging.rs` usa `hal::alloc_page/free_page`
- **Migrado**: page table ops en `paging.rs` usa `hal::map_page/unmap_page`
- **Migrado**: CR accesos en `idt.rs`/`paging.rs` a `hal::read_cr2/read_cr3/write_cr3`
- **Actualizado**: `docs/HAL_ABI.md` a v0.3 (26 funciones extern "C")
- **Actualizado**: `docs/KCR_COMPLIANCE.md` — FAIL→PASS, verificación completa
- **Validado**: 45 tests kernel + 4 user-mode PASS, nm con 26 símbolos T globales

## v0.13.0 — 2026-05-19

### HAL v0 + NDM Removal

- **Añadido**: `src/hal/` — Hardware Abstraction Layer v0 con ABI v0.2. 14 primitivas: enable/disable_interrupts, halt, poweroff, inb/outb, alloc_page/free_page, map_page/unmap_page, register_irq, ack_irq, get_ticks, sleep_hint, memory_barrier. Implementación x86_64 en `hal/x64/`.
- **Eliminado**: `src/module_abi.rs` (NDM). Se elimina todo el sistema de módulos `.ndm`: header parser, KernelServiceTableV1, init_kernel_service_table(), driver.ndm, generate_driver.py, ndm_builder.py, docs/MODULE_ABI.md.
- **Migrado**: kernel code ahora usa `hal::enable_interrupts()`, `hal::halt()`, `hal::ack_irq()`, `hal::poweroff()` en vez de `arch::x64::*`.
- **Simplificado**: `arch/mod.rs` pierde el trait `Platform` (reemplazado por HAL). `arch/x64/` queda solo para init (GDT, IDT, PIC, serial, paging) y policy (user slots, heap pages).
- **Refactorizado**: PIC EOI reemplazado por `hal::ack_irq()` (port I/O directo en vez de `PICS.lock()`).

## v0.12.0 — 2026-05-19

### BlockDevice Abstraction

- **Añadido**: `BlockDeviceManager` en `drivers/block.rs` — registro dinámico de hasta 8 dispositivos de bloque. Métodos `register()`, `get()`, `swap()`, `count()`.
- **Añadido**: `BLOCK_DEVICES` global en `globals.rs` — reemplaza el acceso directo a ATA/AHCI para nuevas rutas de código.
- **Simplificado**: `main.rs` — la inicialización del storage stack registra el mejor dispositivo (AHCI si existe, ATA si no) en el `BlockDeviceManager` y lo usa para GPT scan, NeoDOS FS mount y FAT32 init. Se elimina la compleja coreografía de `AtaWithAhciFallback`.
- **Actualizado**: `flush_cache_if_needed()` usa `BLOCK_DEVICES.get(0)` en vez de `ATA_DRIVER`.

## v0.11.0 — 2026-05-19

### Eliminación de Panic Paths

- **Eliminados**: todos los `.unwrap()` del kernel (13 calls) reemplazados por: `.expect("msg")` en boot paths, pattern matching (`if let`/`match`) en runtime, y acceso directo a bytes (`as_bytes()[0]`) en lugar de `chars().next().unwrap()` para extraer drive letters.

### Archivos modificados

- `src/main.rs`: ATA DMA init usa `if let`, mount falla con `panic!("...")` descriptivo
- `src/shell/shell.rs`: `parts.next()` → `match`, `chars().next()` → `as_bytes()[0]`
- `src/shell/commands/cd.rs`: `chars().next()` → `as_bytes()[0]`
- `src/fs/vfs.rs`: `chars().next()` → `as_bytes()[0]`
- `src/drivers/ahci.rs`: `result[0].as_mut().unwrap()` → `match` con `continue`
- `src/scheduler.rs`: `.unwrap()` → `.expect("msg")`

## v0.10.5 — 2026-05-19

### Fixes

- **Corregido**: Version mismatch bootloader/kernel — bootloader actualizado de v0.10.3 a v0.10.5 (`Cargo.toml` + `BOOT_VERSION`).
- **Corregido**: Kernel panic "Failed to read superblock" en Q35 (AHCI) — el kernel usaba ATA PIO para leer el disco ignorando el driver AHCI. Se reemplazó el `BlockDevice` directo por `AtaWithAhciFallback`, que prueba AHCI primero (Q35) y cae a ATA (PIIX3). También se aplicó el mismo fallback a la inicialización FAT32.
- **Corregido**: FAT32 también usaba ATA PIO en vez de AHCI cuando estaba disponible.

## v0.10.5 — 2026-05-18

### Architecture refactoring (subsystem decoupling)

- **Creado**: `KERNEL_SUBSYSTEMS.md` — documento arquitectónico con 16 subsistemas definidos, responsabilidades, APIs, dependencias prohibidas, ciclo de vida y sincronización.
- **Añadido**: Trait `Platform` en `arch/mod.rs` — abstracción de plataforma (`halt`, `poweroff`, `enable_interrupts`, `disable_interrupts`, `cpu_info`). Implementado por `X64Platform`. El código genérico del kernel usa `Platform::halt()` en vez de `arch::x64::halt()`.
- **Eliminado**: `AtaDriver::ahci_fallback` — el driver ATA ya no conoce AHCI. El fallback se maneja mediante composición en `drivers/block.rs` con `AtaWithAhciFallback` que prueba AHCI primero, luego ATA.
- **Eliminado**: Acceso a RAM disk desde `AtaDriver` — la RAM disk ahora es un `BlockDevice` separado (`RamDisk` en `drivers/block.rs`).
- **Movido**: `RAM_DISK_BASE/SIZE` de `globals.rs` a `drivers/block.rs`.
- **Simplificado**: `globals.rs` eliminadas funciones `ram_disk_buf()` y `with_ata()`.

### Module ABI (Phase 7)

- **Añadido**: `src/module_abi.rs` — procesado del header NDM v1 (`NdModuleHeader`, `ParsedModule`), tabla de servicios del kernel (`KernelServiceTableV1`) en `0x4FFFF00` para módulos Ring 0 con funciones de I/O, consola, frame allocator y block device.
- **Añadido**: `docs/MODULE_ABI.md` — especificación completa del formato `.ndm`, estructura del header, tabla de servicios, compatibilidad de versiones, ciclo de vida del módulo y dispatch de TSR.
- **Actualizado**: `LOAD` command (`shell/commands/load.rs`) — valida el header NDM v1 antes de cargar; soporta módulos con secciones code+data separadas y entry point explícito; fallback a binario raw para `.nxe` legacy.
- **Actualizado**: `generate_driver.py` — produce `driver.ndm` con header NDM v1 (64 bytes) + code + data.
- **Inicializado**: `module_abi::init_kernel_service_table()` en `main.rs` (Phase 2.75, tras heap allocator).

### Estabilidad del scheduler

- **Corregido**: `schedule()` ya no selecciona idle (PID 0) cuando hay procesos no-idle listos. El round-robin ahora escanea todos los PIDs > 0 antes de caer en idle.
- **Corregido**: `timer_handler_inner` ya no guarda `current.rsp`. El timer puede dispararse durante ejecución en Ring 0 (syscalls) generando un frame IRETQ de 3 items. Solo `syscall_try_resched` guarda RSP porque INT 0x80 siempre viene de Ring 3 con frame de 5 items.
- **Consecuencia**: `ALLTEST.NXE` pasa completo por primera vez (yield, getpid, open, readfile, close, chdir, getcwd, brk → ALL_TESTS_PASSED).

### Herramientas

- **Añadido**: `scripts/check_deps.py` — validador de dependencias entre subsistemas. Detecta imports prohibidos (ej: scheduler → drivers, VFS → arch).

### Validation & Regression Infrastructure

- **Añadido**: `src/trace.rs` — Ring-buffer de eventos lock-free (1024 entradas) para reconstrucción post-mortem. Eventos: context switch, syscall enter/exit, IRQ timer tick, scheduler decisions, panic. Dump automático en panic.
- **Añadido**: `src/panic_classification.rs` — Sistema de clasificación de panics con 14 categorías (STACK_CORRUPTION, INVALID_IRETQ, IRQ_REENTRANCY, ABI_MISMATCH, etc.). Clasificación por vector de excepción + RIP + error code. Dump forense con trace buffer + estado del scheduler.
- **Añadido**: `src/invariants.rs` — Capa de validación de invariantes en runtime: contador de nesting IRQ, guarda de context switch desde timer IRQ, verificación de alineación de stack, macros `kern_assert!` (solo con feature `validation`).
- **Añadido**: `docs/KERNEL_VALIDATION.md` — Filosofía de validación, 25 invariantes documentadas (scheduler, IRQ, syscall, memoria, block device), política de regresión zero-tolerance, formato de dump forense.
- **Añadido**: `scripts/regression_runner.py` — Test runner determinista de 100+ iteraciones con detección de fallos intermitentes, clasificación de panics, informe estructurado (pass/fail, crash frequency, panic signatures).
- **Añadido**: `userbin/ndm_builder.py` — Biblioteca Python compartida para generar headers NDM v1.
- **Ampliado**: `src/testing.rs` — 8 nuevos tests de stress (scheduler: rapid yield, state transitions; syscall: rapid getpid, invalid number fuzzing, pointer validation; memory: alloc/free storm, vec churn, string churn). Total: 45 tests.
- **Ampliado**: `src/arch/x64/idt.rs` — Todos los exception handlers clasifican panics antes de llamar a `panic!()`. Timer handler integra trace events + invariant checks (IRQ nesting, contexto válido).
- **Ampliado**: `src/syscall.rs` — `syscall_dispatch` valida ABI (rechaza números de syscall > 19 con u64::MAX). `syscall_try_resched` con invariantes (no llamar desde timer IRQ, verificar Running state). Trace points en dispatch y context switch.
- **Ampliado**: `src/scheduler.rs` — Trace points en `schedule()`, `add_ring3_process()`, `kill_pid()`. Invariant: no llamar `schedule()` desde timer IRQ context.
- **Ampliado**: `src/main.rs` — Panic handler mejorado: muestra clase de panic, dump forense (trace buffer + scheduler state) a serial.
- **Añadido**: `Cargo.toml` features `validation` y `stress` — perfiles de build con aserciones extra (cfg-gated).
- **Actualizado**: `src/module_abi.rs` — Assertions de layout en compile-time (`NdModuleHeader` = 64 bytes, `KernelServiceTableV1` = 168 bytes).

## v0.10.4 — 2026-05-16

### Procesos en Ring 3

- **Corregido**: `timer_handler_inner` ya no sobrescribe el estado `Terminated` de un proceso que salió. Previene que el timer reactive procesos muertos o cambie el contexto prematuramente cuando el shell corre en Ring 0 fuera del scheduler.
- **Corregido**: `syscall_try_resched` solo marca `Ready` si el proceso estaba `Running` (no `Terminated`).
- **Corregido**: `EXIT_NOW` cambiado a `AtomicU8` con `SeqCst` store. El compilador podía eliminar el `= 1` con LTO `opt-level=3`, haciendo que `sys_exit` hiciera `IRETQ` al espacio de usuario en vez de saltar a `exit_to_kernel`, ejecutando datos como código (page fault en RIP=0x4002ad).
- **Añadido**: `ALLTEST.NXE` — test exhaustivo de syscalls (open, readfile, close, chdir, getcwd, brk, yield, getpid, exit). Incluido en la imagen NeoDOS FS.

### Estabilidad en arranque

- **Corregido**: `allocator::init()` ahora se ejecuta **antes** de `enable_interrupts()`. El timer IRQ0 podía dispararse en la ventana entre STI y la inicialización del heap, causando un panic por allocación fallida (`LockedHeap::empty()`). Síntoma: `ALLOCATION ERROR size: 1, align: 1` en `src/allocator.rs:25`, intermitente según timing de TCG.

### Excepciones del CPU

- **Corregido**: `DOUBLE_FAULT_IST_INDEX` cambiado de 0 (reservado, no usable como IST) a 1, con índice correcto en el array `interrupt_stack_table` (`IST - 1`) y stack dedicado de 20 KB. Sin esto, un doble fault durante el manejo de otra excepción causaba triple fault y reboot.

### Versiones

- Bump kernel a v0.10.4 (Cargo.toml + KERNEL_VERSION_CODE).
