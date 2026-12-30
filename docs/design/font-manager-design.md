# Font Manager — Design Document

> **Version:** v1.0
> **Status:** Implemented
> **ABI Impact:** `ObType::Font = 26`; `ObInfoClass::FontMetrics = 67`,
> `FontGlyph = 68`; `ObSetInfoClass::FontLoad = 77`, `FontSetDefault = 78`

## 1. Overview

NeoDOS uses a PSF1/PSF2 bitmap Font Manager in both Ring 0 and Ring 3. There
is no hardcoded glyph array: every renderer consumes parsed PSF data, and the
system fonts are loaded from the image's `C:\NeoDOS\System\Fonts` directory
according to the Registry.

| Layer | Location | Responsibility |
| --- | --- | --- |
| Kernel Font Manager | `neodos-kernel/src/graphics/font.rs` | PSF1/PSF2 parsing, embedded fallback, Registry-driven loading, `\Font\` objects, metrics/glyph queries, console cell size and glyph blitting |
| Kernel syscall handlers | `neodos-kernel/src/syscall/ob/query/font.rs`, `set/font.rs` | `FontMetrics`/`FontGlyph` queries and admin-only `FontLoad`/`FontSetDefault` |
| Userland Font Manager | `userbin/ui-kit/font.rs`, `userbin/ui-kit/gfx.rs` | PSF parsing for the GUI, embedded faces (`Small`, `Normal`, `Large`), Registry default face, `Canvas::draw_text_face` |
| Userland API | `libneodos/src/font.rs` | Safe wrapper over `\Font\<name>` objects |
| Assets | `data/fonts/` | PSF2 fonts, manifest, license attribution |
| Image packaging | NeoDev `src/image.rs` | Packs `data/fonts/*.psf` into `/NeoDOS/System/Fonts` |

## 2. Kernel Font Manager

`FontHandle::parse(data)` accepts:

- **PSF1** (`0x36 0x04` magic): 8-pixel-wide glyphs, 256 or 512 glyphs
  (`mode & 1`), `charsize` bytes per glyph, optional Unicode table
  (`mode & 2`).
- **PSF2** (`0x72 0xB5 0x4A 0x86` magic): 32-byte header (version, header
  size, flags, glyph count, bytes per glyph, height, width), arbitrary
  width/height, optional Unicode table (`flags & 1`).

The parser validates sizes and rejects unknown/corrupt data with
`FontError::{InvalidFormat, UnsupportedVersion, CorruptData}`. Fixed-width
metrics are derived from `width`/`height`; `ascent` is `height * 4 / 5`
(minimum 1) and `descent = height - ascent`. Without a Unicode table glyph
lookup is by code point/index; with one, the table maps code points to glyph
indices (`FontHandle::glyph`).

The kernel keeps up to `MAX_FONTS = 8` registered fonts protected by an
IRQ-safe mutex. Index `0` is the embedded 8x16 PSF2 fallback from
`data/fonts/vga8x16.psf`, loaded before VFS is available (`init_embedded`).
The embedded fallback is a PSF asset compiled into the kernel binary, not a
hardcoded glyph table.

### Boot sequence

1. `font::init_embedded()` before VFS (early console fallback).
2. `font::init_objects()` creates `\Font`, `\Font\Cascade`, `\Font\Default`
   and `\Font\Vga8x16`.
3. After `cm::init_cm()` and `cm::init::ensure_boot_defaults()`,
   `font::load_system_fonts()` reads `FontPath` and `DefaultFont` from the
   Registry, enumerates every `.psf` file in `FontPath` through VFS
   `readdir`, registers each as `\Font\<file-stem>`, and selects
   `DefaultFont` if loaded.

### Console integration

The console (`neodos-kernel/src/console/`) uses `font::cell_width()` /
`font::cell_height()` for layout, scrolling, cursor placement and redraws,
and `font::draw_char_on(&Renderer, ...)` to blit glyphs from the current
default font. VT shadow buffers remain character grids and adapt their
visible row/column limits to the active cell size.

## 3. Registry Configuration

`tools/gen-hiv` seeds the SYSTEM hive; `cm::init::ensure_boot_defaults`
recreates missing values on an empty or older hive.

```text
\Registry\Machine\System\CurrentControlSet\Services\FontManager
    DefaultFont  REG_SZ  "Vga8x16"
    FontPath     REG_SZ  "C:\NeoDOS\System\Fonts"
```

`FontPath` is a VFS directory; every `*.psf` file there is eligible for
loading. Changing `DefaultFont` to an installed font stem (for example
`Vga8x8` or `Vga16x32`) or calling `FontSetDefault` switches the console
font. If the key or a value is absent, the kernel falls back to
`C:\NeoDOS\System\Fonts` and `Vga8x16`. Userland (`ui-kit`) reads
`DefaultFont` to pick the GUI default face.

## 4. Object Model and ABI

### `ObType::Font` (26)

Font resources are kernel-created only; user-mode cannot create them via
`ob_create`. The namespace layout is:

```text
\Font\
├── Default          — sentinel object (`FONT_DEFAULT_ID`) resolving to the
│                      currently selected default font
├── Cascade\         — reserved for a future fallback chain
└── <font_name>      — loaded fonts (for example `Vga8x8`, `Vga8x16`,
                       `Vga16x32`), `native_id` = kernel font index
```

### `ObInfoClass::FontMetrics` (67)

Returns a 24-byte `FontMetricsInfo`:

```rust
#[repr(C)]
pub struct FontMetricsInfo {
    pub height: u32,
    pub width: u32,
    pub ascent: u32,
    pub descent: u32,
    pub num_glyphs: u32,
    pub is_fixed_width: u8,
    pub _pad: [u8; 3],
}
```

Requires a READ handle on a `Font` object.

### `ObInfoClass::FontGlyph` (68)

Input (`FontGlyphQuery`, 16 bytes): `codepoint: u32`, `buf_size: u32`,
`_pad: [u8; 8]`. The same buffer is overwritten with `FontGlyphResult`
(16 bytes): `width`, `height`, `row_stride`, `data_size`, followed by
`row_stride * height` bitmap bytes. Returns `NoEnt` for an unmapped code
point and `Inval` when the buffer is too small. Requires a READ handle.

### `ObSetInfoClass::FontLoad` (77) — admin only

Input (`FontLoadInfo`, 324 bytes): `path: [u8; 256]`, `name: [u8; 64]`
(both NUL-terminated) and `flags: u32` (bit 0 = make default). Target is
`\Font` (directory) or a `Font` object. The kernel validates the path,
reads the file from VFS (up to 256 KiB), parses the PSF data, registers the
font and creates `\Font\<name>`.

### `ObSetInfoClass::FontSetDefault` (78) — admin only

Input: NUL-terminated font name up to 64 bytes. Selects an existing loaded
font as the console default and redraws the active VT when it is in text
mode.

## 5. Userland UI (`ui-kit`)

`userbin/ui-kit/font.rs` implements the same PSF1/PSF2 parser for Ring 3
and compiles the shared assets into the UI binaries:

- `FontFace::Small` — `vga8x8.psf` (8x8)
- `FontFace::Normal` — `vga8x16.psf` (8x16)
- `FontFace::Large` — `vga16x32.psf` (16x32)

`font(face)` returns a parsed face, `face_from_name` maps Registry/object
names (`Vga8x8`, `Vga8x16`, `Vga16x32` or `Small`/`Normal`/`Large`),
`default_face()` reads `FontManager\DefaultFont` from the Registry (cached)
and falls back to `Normal`. `face_for_scale(scale)` selects `Large` for
`scale >= 2` and the default face otherwise. `Canvas` exposes
`draw_glyph_face`, `draw_text_face`, `draw_text` and `draw_text_centered`;
the desktop and NeoTop share these helpers.

`libneodos::font` exposes `Font::open(name)`, `metrics()`, `glyph()`,
`load_font(path, name, set_default)` and `set_default(name)` over the ABI
classes above.

## 6. Assets, Packaging and Licenses

`data/fonts/` contains:

| Name | File | Size | Glyphs | License |
| --- | --- | --- | --- | --- |
| Vga8x8 | `vga8x8.psf` | 8x8 | 256 | CC-BY-SA 3.0 (derived from DOS System Font, krystman) |
| Vga8x16 | `vga8x16.psf` | 8x16 | 256 | CC-BY-SA 3.0 (derived from DOS System Font, krystman) |
| Vga16x32 | `vga16x32.psf` | 16x32 | 256 | CC-BY-SA 3.0 (derived from DOS System Font, krystman) |

See `data/fonts/README.md` for the attribution and `fonts.list` for a plain
manifest. NeoDev packages every `.psf` in `data/fonts/` into
`/NeoDOS/System/Fonts/`; the runtime enumerates that directory, so no
manifest is required in the image.

## 7. Tests

- Kernel: PSF2 embedded parse, corrupt PSF rejection, PSF1 parse, embedded
  manager/metrics/glyph data, Registry defaults (`FontPath`/`DefaultFont`),
  and `load_system_fonts` loading `Vga8x8` (8x8) and `Vga16x32` (16x32)
  from the image.
- Hive generator: `default_hive_has_font_manager` verifies the
  `FontManager` key and values.
- UI: PSF parse and embedded face dimension tests in `ui-kit/font.rs`.

## 8. Future Work

- Fallback/cascade chain through `\Font\Cascade\`.
- Glyph cache and dynamic console cell-size transitions for arbitrary PSF
  dimensions in the fixed VT shadow grid.
- Additional providers (BDF, PCF, TrueType/OpenType).
- GUI font picker/settings UI and software font installation.
