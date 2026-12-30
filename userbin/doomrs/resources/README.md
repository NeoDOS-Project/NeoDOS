# DoomRS resources

- `doom1.wad` — DOOM Shareware Episode 1 IWAD (id Software, 1993). It is
  distributed as shareware and is not part of the GPL engine source. The image
  builder installs it under `C:\NeoDOS\System\Tools\doomrs\resources\`; the NXP
  app package intentionally omits multi-megabyte IWAD files (use `/IWAD:<path>`
  or place `doom1.wad` in `C:\ProgramData\doomrs\` for package-only installs).
- `icons/app.ico`, `icons/app.svg` — DoomRS application icon designed with the
  Codex CLI (48x48, 32-bit uncompressed ICO embedded as `NEM_ICON`).

The Rust engine in `src/` is a no_std port derived from
[`terrarich2004/doom-rs`](https://github.com/terrarich2004/doom-rs) (GPL-2.0-only),
itself a port of id Software's `linuxdoom-1.10` source release. See `LICENSE`.
