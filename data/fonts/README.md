# NeoDOS System Fonts

Bitmap PSF2 fonts derived from the DOS System Font
(CC-BY-SA 3.0, krystman, <https://fontstruct.com/fontstructions/show/87372>).

| Name | File | Size | Glyphs |
|---|---|---|---|
| Vga8x8 | `vga8x8.psf` | 8x8 | 256 |
| Vga8x16 | `vga8x16.psf` | 8x16 | 256 |
| Vga16x32 | `vga16x32.psf` | 16x32 | 256 |

`fonts.list` is the development manifest (`name file width height glyphs`).
NeoDev packs every `.psf` file in this directory into
`/NeoDOS/System/Fonts/`; the kernel Font Manager enumerates that directory
using `FontPath` from `\Registry\Machine\System\CurrentControlSet\Services\FontManager`.
