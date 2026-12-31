# DoomRS

DoomRS is a no_std Rust port of DOOM (`linuxdoom-1.10`) for NeoDOS, derived from
`terrarich2004/doom-rs`. It runs in Ring 3 over the user-mode Display, raw
Keyboard, Mouse, monotonic uptime and VFS APIs introduced by #465–#471.

## Running

```text
doomrs [/IWAD:<path>] [/SKILL:<1-5>] [/WARP:<ep>:<map>] [/TICS:<n>] [/HELP]
```

- Default IWAD search order: `C:\Programs\doomrs\resources\doom1.wad`,
  `C:\Programs\doomrs\doom1.wad`, `C:\ProgramData\doomrs\doom1.wad`,
  `C:\NeoDOS\System\Tools\doomrs\resources\doom1.wad`,
  `C:\NeoDOS\System\Tools\resources\doom1.wad`, `C:\NeoDOS\System\doom1.wad`,
  `C:\doom1.wad`.
- `/TICS:<n>` runs `n` headless simulation tics (used by QEMU smoke tests).
- Controls: WASD/arrows move/turn, mouse turns, Ctrl/F/left mouse fires,
  E/Space/right mouse uses, Shift runs, Alt strafes, 1–7 select weapons, Q
  cycles weapons, Tab toggles automap, Esc opens the menu.

![DoomRS title screen](screenshots/doomrs-title-1024x768.png)
![DoomRS E1M1](screenshots/doomrs-e1m1-1024x768.png)

## Implementation notes

- The engine uses a fixed 11.5 MiB arena reserved once with `sbrk` plus a
  free-list allocator; sprite texture/patch parsing is initialised in ~20 ms
  instead of doing thousands of small `sbrk` calls.
- The WAD is mapped through 1 MiB anonymous `mmap` chunks and filled with bulk
  `ObQueryInfo(ReadContent)` transfers (file size is read once via
  `ObInfoClass::File`); lumps are then copied from user memory without per-lump
  VFS round-trips. This keeps the 12 MiB process heap free for parsed assets.
- The 320×200 indexed framebuffer is expanded with
  `libneodos::display::blit_indexed8` into the caller's Display surface and
  presented directly; `DisplayMapBuffer` scales it to the GOP framebuffer.
- Raw keyboard scancodes are polled for held/edge state (layout independent
  WASD) and `MousePoll` supplies relative turn movement.

## Desktop integration

`desktop.nxe` shows a DoomRS shortcut whose icon is decoded from the NXE
`NEM_ICON` metadata. Double-clicking it releases the desktop display surface
and spawns `C:\NeoDOS\System\Tools\doomrs.nxe` on the same graphics VT; DoomRS
runs full-screen and uses the raw keyboard and mouse directly. When the game
exits, the desktop remaps its surface, redraws and logs `desktop restored`.
See [Desktop](desktop.md) for the desktop window model.

## NXP package

`userbin/doomrs/neopkg.toml` builds `org.neodos/doomrs` (kind `app`,
`doomrs.nxe` + icon resources) signed by `neodev build --image`; the package
declares `org.neodos/nxl-fs`. Install from an elevated shell:

```text
neoget /INSTALL C:\Temp\Packages\nxl-fs.nxp
neoget /INSTALL C:\Temp\Packages\doomrs.nxp
```

The shareware `doom1.wad` is not included in the NXP archive (multi-megabyte
data assets are skipped by the package builder) and remains an image resource;
use `/IWAD:<path>` or `C:\ProgramData\doomrs\doom1.wad` on package-only systems.

## License

GPL-2.0-only (engine and port); DOOM is a trademark of ZeniMax/id Software.
See `userbin/doomrs/LICENSE` and `userbin/doomrs/resources/README.md`.
