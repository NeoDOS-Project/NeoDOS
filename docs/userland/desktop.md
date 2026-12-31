# Desktop

`desktop.nxe` (`userbin/desktop/`) is the Ring 3 Win95-style graphical shell.
It is built on the `\Device\Display` surface API and the shared `ui-kit`
components, runs as a regular user-mode process, and has no special kernel
privileges.

## Startup and lifecycle

- The kernel and NeoInit fallback for `CurrentControlSet\Services\NeoInit\DefaultShell`
  points to `C:\NeoDOS\System\desktop.nxe`; `gen-hiv` instead defaults to
  `C:\Programs\desktop.nxe` unless a shell path is supplied. `desktop` is part of
  `system_bins` in `neodev.toml`, so NeoInit starts it directly instead of
  `neoshell.nxe`.
- On startup the desktop opens `\Device\Display`, maps a 1024x768 XRGB8888
  surface, dismisses the boot splash, installs the software cursor, loads the
  application icons from NXE metadata and paints the desktop.
- The event loop combines mouse motion/buttons, keyboard input for the shell
  window, pipe frames from NeoTop, periodic taskbar clock refresh once per
  second (`LocalDateTime`) and a short sleep between frames.

## Desktop icons and launchers

The left icon column contains My Documents, NeoShell, Studio, Recycle Bin,
NeoTop and DoomRS. A single click selects an icon; a double click within
500 ms launches it.

- **NeoShell:** opens (or restores) the desktop terminal window described
  below. Re-clicking the icon or the taskbar button restores a minimized
  window.
- **NeoTop:** opens the independent `neotop.nxe` process. NeoTop streams RLE
  client frames over a named pipe and the desktop draws them inside a shared
  Win95 frame with drag, minimize, maximize/restore and close controls.
- **DoomRS:** see the full-screen handoff below.

The NeoShell, NeoTop and DoomRS shortcuts load their 48x48 icons from the
`NEM_ICON` (`0x0012`) TLV in the NXE `.note.neodos` PT_NOTE segment through
`ui-kit/icon.rs` (`extract_nxe_icon` + `decode_ico_48`). If an NXE has no
embedded icon, the desktop falls back to the procedural glyphs.

NeoShell is a system binary and does not have an NXP package; its icon is
embedded in `neoshell.nxe` via `[package.metadata.nxe] icon`, and NeoDev copies
the crate's `resources/**` beside the image binary at
`C:\NeoDOS\System\neoshell\resources\`.

## NeoShell terminal window

Double-clicking NeoShell creates two anonymous pipes and spawns
`C:\NeoDOS\System\neoshell.nxe` with stdin/stdout connected to them. The
terminal window is an 80x24 cell grid (`ui-kit/term.rs`) rendered with the
system font:

- ANSI/VT parsing handles CR/LF, backspace, tab, scrolling, UTF-8, cursor
  movement (`A`–`H`, `f`), erase (`J`, `K`) and 16/256/true-color SGR.
- Keyboard bytes read from the VT input are forwarded to the shell's stdin
  pipe while the window is visible.
- The Win95 frame supports dragging, minimize, maximize/restore and close; the
  taskbar shows a NeoShell task button. Closing the window terminates the
  shell process and releases the pipes; launching again starts a fresh shell.

## NeoTop window

NeoTop runs as its own process with stdout on a pipe. Its client frames are
decoded by the desktop window manager (`wm.rs`) and presented inside the
NeoTop window. The window can be dragged, minimized/restored from the taskbar,
maximized and closed; closing terminates/reaps the child process.

## DoomRS full-screen handoff

Inspecting the DoomRS icon double-click runs DoomRS full-screen on the same
graphics VT:

1. The desktop breaks out of its draw loop and frees its display buffer.
2. It spawns `C:\NeoDOS\System\Tools\doomrs.nxe` and waits for it. DoomRS maps
   its own Display surface, runs menus/gameplay with raw keyboard and mouse,
   and exits normally.
3. The desktop remaps its surface, redraws the desktop and logs
   `[desktop] desktop restored`, preserving any open windows.

The game's WAD is an image resource rather than part of the NXP package; see
[DoomRS](doomrs.md).

## Input and cursor

- **PS/2 mouse:** the desktop consumes `\Device\Mouse` events and coalesces all
  events in a frame into a single pointer update. The kernel's IRQ1 handler
  ignores bytes whose controller status has the AUX bit set, and PS/2 mouse
  initialization flushes stray keyboard ACKs and tolerates interleaved bytes
  so the mouse stream is not corrupted at boot.
- **RDP/VRDE pointer:** the cursor starts at `(0, 0)` and applies relative
  motion 1:1 with no acceleration, which matches the absolute-to-relative
  coordinates delivered by VRDE and keeps the guest pointer aligned with the
  host pointer.
- **Keyboard:** raw keyboard input is forwarded only to the focused visible
  NeoShell window; DoomRS reads the keyboard itself while it owns the display.
  Ctrl+C is never decoded as the letter `c`: when NeoShell declares a
  foreground command the kernel interrupts that child, and otherwise it
  delivers `ETX` (`0x03`) to the VT, which the shell ignores at an empty
  prompt. Ctrl+C does not terminate or close the desktop.

## Window focus and stacking

The desktop keeps focus, hit-testing and stacking in the generic
`focus.rs` registry: each open window has an opaque `WindowId`, a rectangle,
a minimized flag, whether it accepts keyboard input and a position in the
stacking order. It has no knowledge of NeoShell, NeoTop or any application
type; adding another GUI program only registers its window and provides a
content/input adapter.

- Clicking anywhere in a window raises it to the top and makes it the active
  window; the active title bar is blue and inactive windows use a gray bar.
- Clicking the desktop, an icon or the taskbar outside a task button clears
  focus. Clicking an inactive taskbar button raises/focuses it; clicking the
  active taskbar button minimizes it; clicking a minimized button restores
  and focuses it.
- Launching or restoring a window focuses it. Minimizing or closing the focused
  window moves focus to the topmost remaining visible window, or to the
  desktop when none is open.
- The desktop drains the VT keyboard queue every frame and forwards bytes only
  to the focused visible window that accepts keyboard input (NeoShell).
  Bytes typed while the desktop or a non-keyboard window has focus are
  discarded instead of queuing for later, and pending input is flushed after
  a DoomRS full-screen handoff returns.

## Limitations

- The desktop is single-threaded and owns a fixed 1024x768 surface.
- Applications still use desktop-owned adapters (NeoShell pipes, NeoTop RLE
  frames) and windows cannot be resized arbitrarily; only maximize/restore.
- The taskbar Start button is decorative; there is no start menu yet.
