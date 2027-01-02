# NLT (Neo Language Table) — Reference

> Binary internationalization format of NeoDOS. Shared format library:
> `libnlt`. Compiler: `tools/nltc`. Runtime: `libneodos/src/i18n.rs`.
>
> **Supersedes:** the former `docs/design/i18n-design.md` (NLTv1/string-key),
> removed when the numeric-ID NLTv2 format landed. This document is the single
> source of truth for the format.

---

## 1. TOML Source Format

Developers edit `.toml` sources. `nltc` compiles them to the `.nlt` binary.

```toml
[meta]
app = "neoshell"
language = "es-ES"

[ids]
IDS_OK = 1001
IDS_FILES = 1002

[strings]
IDS_OK = "Aceptar"
IDS_DATE = "Fecha: {0}"

# Optional: plural groups (CLDR categories: zero/one/two/few/many/other)
[plural.IDS_FILES]
one = "{0} archivo"
other = "{0} archivos"

# Optional: regional formats (dates, numbers, currency)
[region]
decimal_separator = ","
thousands_separator = "."
currency_symbol = "€"
date_short = "dd/MM/yyyy"
date_long = "d 'de' MMMM 'de' yyyy"
time_pattern = "HH:mm:ss"
time_24h = true
currency_before = false
group_thousands = true
```

### Rules

- `[meta]` requires `app` and `language` (IETF tag).
- `[ids]` maps symbolic names to numeric IDs. If omitted, IDs are auto-assigned
  from 1001 in sorted order. IDs must not collide.
- `[strings]` maps names to single strings.
- `[plural.<NAME>]` defines a plural group; an `other` form is mandatory.
- `[region]` is optional and applies per locale.
- Source files may be UTF-8 or UTF-16LE; a BOM is detected automatically.
- Placeholders: `{0}` (string), `{0:d}` (signed decimal), `{0:u}` (unsigned),
  `{0:x}` / `{0:X}` (hex). Literal braces: `{{` and `}}`.

---

## 2. Binary Format

### 2.1 NLTv3 (current)

```text
Offset  Size  Field
──────  ────  ──────────────────────────────────────
0       4     Magic: "NLT3"
4       2     Version: u16 = 3
6       2     HeaderSize: u16 = 64
8       4     LanguageID: u32 LE
12      4     ApplicationID: u32 LE
16      4     EntryCount: u32 LE (= N)
20      4     Flags: u32 LE
24      4     PayloadOffset: u32 LE (= 64)
28      4     PayloadSize: u32 LE (uncompressed)
32      4     PayloadStored: u32 LE (in-file size)
36      4     PayloadCRC32: u32 LE (over uncompressed payload)
40      4     RegionOffset: u32 LE (0 if absent)
44      4     RegionSize: u32 LE
48      4     SignatureOffset: u32 LE (0 if absent)
52      4     SignatureSize: u32 LE (0 or 64)
56      8     Reserved
64      12*N  IndexTable: { id: u32, offset: u32, flags: u32 }[N]
64+12*N ~     Payload: UTF-8 (or UTF-16LE) string blob
              [Region block]
              [Ed25519 signature (64 bytes)]
```

- The index is sorted by ID and searched with binary search (O(log n)).
- `offset` is relative to the start of the **payload** (the index).
- Flags: `0x01` compressed, `0x02` UTF-16LE, `0x04` RTL, `0x08` signed,
  `0x10` region block present, `0x20` plural entries present.
- Entry flags: `0x01` plural group.
- Compression (LZSS) covers **only** the payload; the region block and
  signature are stored verbatim.
- The signature covers every byte before `SignatureOffset` (header + stored
  payload + region block).

### 2.2 Plural group entry

```text
u8 count                 (categories stored, usually 6)
u8 rel[count]            (offset of each category string, from group start)
UTF-8 strings…           (category order: zero, one, two, few, many, other)
```

Empty categories are stored as an empty NUL-terminated string.

### 2.3 NLTv2 (legacy, read-only)

The previous format (`"NLT2"`, 32-byte header, `{id, offset}` index, UTF-8
only, no compression) is still accepted by the runtime and tools. New files
are always written as NLTv3.

---

## 3. Compiler (`nltc`)

```text
nltc <input.toml> [output.nlt] [options]   Compile TOML → NLTv3
nltc --check <input.toml>                  Validate syntax and semantics
nltc --generate-ids <input.toml>           Assign IDs automatically
nltc --generate-rust <input.toml> [out.rs] Generate Rust constants
nltc --scaffold <app> <language>           Print a starter TOML
nltc --list-langs                          List known languages
nltc --lang-id <tag> / --app-id <name>     Show numeric IDs
nltc --info <file.nlt>                     Inspect a binary NLT
nltc --verify <file.nlt> [hex-pubkey]      Verify an Ed25519 signature
nltc --generate-all <locale-dir> [options] Compile a locale directory's TOMLs
nltc --check-coverage <locale-dir> [base]  Check locale key/id coverage
nltc --generate-keymap <dir> [out.rs]      Generate keymap from <dir>/*.toml
nltc --check-coverage --repo <root> [base] Check the per-app layout coverage
nltc --generate-keymap --repo <root> [out.rs] Generate the per-app keymap (en-US)
nltc --generate-all --repo <root> [out-dir]  Compile per-app sources to target/nlt

Options:
  --no-compress         Disable LZSS compression
  --utf16               Store the string blob as UTF-16LE
  --no-sign             Do not sign the output
  --sign-key <hex32>    Sign with a 32-byte hex seed
  --verbose             Print build statistics
```

### Source layout and NeoDev integration

Per-application TOML sources live next to each app's code:

- `userbin/<app>/locale/<lang>.toml` for the 61 user binaries with a catalog.
- `tools/<app>/locale/<lang>.toml` for host tools that own a catalog
  (`tools/neolocale/locale/` for `neolocale`).

`<lang>` is the BCP-47 tag (`en-US`, `es-ES`, `ca-ES`) and must match
`[meta].language`; `[meta].app` must match `<app>`. The old shared
`data/locale/` tree no longer exists.

`neodev build` / `neodev image` (NeoDev ≥ 0.14.0) discover these sources and
compile them with `nltc` into `target/nlt/<lang>/<app>.nlt` **before** building
the `.NXE` binaries and `.nxp` packages. `embed_catalogs!` (and `cmdtest`'s
`ver.nlt` fixture) include their `.nlt` bytes from `target/nlt/`, and `.nxp`
packages bundle them as `resources/locale/<lang>/<app>.nlt`.

Without NeoDev, generate `target/nlt` directly from the repository root:

```bash
nltc --generate-all --repo .
```

External language packs (out-of-tree `<pack-dir>/<lang>/<app>.toml` trees) keep
using the classic `<locale-dir>` modes:
`nltc --check-coverage <pack-dir>`,
`nltc --generate-all <pack-dir>/<lang>` and
`neolocale check <pack-dir> en-US`.

---

## 4. Runtime API (`libneodos/src/i18n.rs`)

```rust
pub fn i18n_init();
pub fn i18n_language() -> &'static str;          // "es-ES"
pub fn i18n_active_locale() -> &'static str;
pub fn i18n_set_language(tag: &str);             // change + reload
pub fn i18n_is_rtl() -> bool;
pub fn i18n_load(app: &str) -> Result<(), LoadError>;   // NLTv2/v3 (#576)
pub fn locale_chain(tag: &str) -> ([&str; 4], usize);   // negotiation (#580)
pub fn i18n_get_id(id: u32) -> &'static str;     // "#<id>" marker on miss (#574)
pub fn i18n_try_get_id(id: u32) -> Option<&'static str>;
/// Compile-time symbolic key ("<app>.<NAME>") resolution (#578).
pub const fn key_id(key: &str) -> u32;           // unknown key = compile error
pub fn try_key_id(key: &str) -> Option<u32>;     // runtime lookup
pub fn i18n_plural(id: u32, n: u64) -> &'static str;
pub fn i18n_plural_format(id: u32, n: u64, args: &[&str]) -> &'static str; // (#579)
pub fn i18n_format(id: u32, args: &[&str]) -> &'static str;
pub fn i18n_format_into<'a>(id: u32, args: &[&str], out: &'a mut [u8]) -> &'a str; // (#575)
pub fn i18n_format_str(tmpl: &str, args: &[&str]) -> &'static str;
pub fn i18n_format_str_into<'a>(tmpl: &str, args: &[&str], out: &'a mut [u8]) -> &'a str; // (#575)
pub fn i18n_region() -> Option<Region<'static>>;
pub fn i18n_format_number(value: i64, out: &mut [u8]) -> &str;                 // (#579)
pub fn i18n_format_currency(minor_units: i64, out: &mut [u8]) -> &str;         // (#579)
pub fn i18n_format_date(y: i32, m: u8, d: u8, long: bool, out: &mut [u8]) -> &str; // (#579)
pub fn i18n_format_time(h: u8, m: u8, s: u8, out: &mut [u8]) -> &str;          // (#579)
pub fn i18n_reorder_visual(input: &str, out: &mut [u8]) -> usize;
pub fn i18n_locale_count() -> usize;             // structured locales (#577)
pub fn i18n_locale_at(index: usize) -> Option<&'static str>;
pub fn i18n_rescan_locales();                    // force re-scan (#577)
pub fn i18n_available_locales() -> &'static str; // compat ("a;b;c")
pub fn i18n_unload(app: &str);
pub fn i18n_reload_all();
pub fn i18n_load_from_package() -> Result<(), LoadError>;
pub fn i18n_capacity() -> (usize, usize);        // (max_tables, max_bytes) (#576)
pub fn i18n_verify_signature(data: &[u8], pk: &[u8;32]) -> bool; // feature

/// UI-agnostic translation seam (#581).
pub trait Translator { fn tr(&self, id: u32) -> &str; }
pub struct I18nTranslator;      // runtime-backed
pub struct I18nKeyTranslator;   // symbolic-key helper
```

Cargo features: `i18n-signatures` (verify Ed25519) and
`i18n-require-signed` (implies the former; **rejects** unsigned/rejected tables).
Both are **opt-in**: the system/loader budget is not ready for Ed25519 in every
Ring 3 binary, so the default build keeps the check for embedded signed packs
only when the feature is enabled. Release provisioning: set
`NLT_PUBLIC_KEY` to 64 hex characters at build time; without it the development
key (`NLT_DEV_PUBLIC_KEY`) is used. #582 tracks turning enforcement on by
default once the release key pipeline exists.

### Macros

```rust
tr_id!(IDS_OK)              // → i18n_get_id(IDS_OK)
tr_fmt!(IDS_DATE, &[&day])  // → i18n_format(IDS_DATE, &[&day])
plural_id!(IDS_FILES, n)    // → i18n_plural(IDS_FILES, n)

// String-key form (preferred when the keymap is present): the key is resolved
// at compile time, so a typo/missing key is a build error.
tr!("ver.IDS_OK")                 // → i18n_get_id(key_id("ver.IDS_OK"))
tr_key_fmt!("ver.IDS_DATE", &[&day])
tr_plural!("ver.IDS_FILES", n)
```

---

## 5. Constants in Code

Two authoring styles:

1. **Symbolic string keys (preferred).** The compiler emits a global keymap
   (`libneodos/src/i18n_keymap.rs`) with `"<app>.<NAME>" → id`; `tr!` resolves it
   at compile time.

   ```rust
   use libneodos::tr;
   write_str(tr!("ver.IDS_OK").as_bytes());
   ```

   **New keys use dotted contexts** (`menu.file.open`), so the generated
   keymap reads `"<app>.menu.file.open"`; the numeric id still comes from
   `[ids]` and never changes. **Migrated apps rename their keys too**
   (`ver.usage.line1`), keeping the same ids; apps that are not migrated keep
   their flat names (`IDS_USAGE_LINE2`).

   Regenerate after catalog changes:

   ```bash
   nltc --generate-keymap --repo . libneodos/src/i18n_keymap.rs
   scripts/check-i18n.sh      # fails on drift / missing / mismatched keys
   ```

2. **Numeric constants.** Generate once from the TOML and commit:

   ```bash
   nltc --generate-rust neoshell.toml src/ids.rs
   ```

   ```rust
   mod ids;
   use ids::*;
   write_str(tr_id!(IDS_OK).as_bytes());
   ```

---

## 6. File Locations

```text
C:\System\Locale\
  en-US\
    neoshell.nlt
    neoinit.nlt
    ...
  es-ES\
  ca-ES\
```

### Fallback chain

1. `C:\System\Locale\{lang}\{app}.nlt`
2. `C:\System\Locale\{lang-only}\{app}.nlt` (e.g. `es`)
3. `C:\System\Locale\en-US\{app}.nlt`
4. On miss, `i18n_get_id()` returns `"?"`.

Apps may also ship `resources/locale/{lang}/{app}.nlt` and load them via
`i18n_load_from_package()`.

---

## 7. Registry

```text
HKLM\System\CurrentControlSet\Control\Locale
  Language   REG_SZ   "en-US"
```

`i18n_init()` reads this key; the kernel seeds `"en-US"` at boot
(`ensure_language_default()`). Change it at runtime with `nxlocale set <tag>`
or the shell built-in `LOCALE SET <tag>` (both trigger `i18n_reload_all()`).

Per-user preference (#92/#884):

```text
HKU\<SID>\Control Panel\International
  Language  REG_SZ   "ca-ES"   (canonical; legacy "Locale" is still read)
  Format    REG_SZ   "es-ES"   (optional; defaults to Language)
```

`libneodos::i18n::{load_user_locale,set_user_locale,set_user_locale_with_format,
clear_user_locale}` read/write it; `i18n_init` applies user over system and
`i18n_load` applies an optional per-app override
(`HKU\<SID>\Software\<app>\International`). Scope precedence is
app → user → system. `nxlocale set --user|--system|--app` and the NeoCfg
Locale module expose it; the Cm ACL keeps each SID to its own key.

## 7.1 Embedded catalogs

User binaries can ship their own catalogs:

```rust
i18n::i18n_init();
libneodos::embed_catalogs!("ver");   // en-US, es-ES, ca-ES .nlt in .rodata
let _ = i18n::i18n_load("ver");
```

`embed_catalogs!("app")` embeds `target/nlt/{en-US,es-ES,ca-ES}/app.nlt`, which
NeoDev (or `nltc --generate-all --repo .`) compiles from
`userbin/<app>/locale/<lang>.toml` before the NXE is built.

`i18n_load` prefers the embedded bytes (verified/decoded exactly like a file),
then falls back to `C:\NeoDOS\System\Globalization\<locale>\<app>.nlt` for
language packs. The image sets `[project] pack_locale_catalogs = false` because
the base catalogs live inside the NXEs; installed packs still go to
`Globalization`. `nxlocale list` unions embedded locales with installed packs.

The initial-mode loader keeps a 64 KiB read buffer, so `neoinit.nxe` must stay
below that; current NXEs with embedded catalogs do.

---

## 8. Standard Language IDs

| ID | Tag   | Language            |
|----|-------|---------------------|
| 1  | en-US | English             |
| 2  | es-ES | Español             |
| 3  | fr-FR | Français            |
| 4  | de-DE | Deutsch             |
| 5  | it-IT | Italiano            |
| 8  | ca-ES | Català              |
| 12 | ja-JP | 日本語              |
| 13 | zh-CN | 简体中文            |
| 14 | ru-RU | Русский             |
| 15 | ar-SA | العربية (RTL)       |

See `nltc --list-langs`. IDs `0x8000+` are CRC32-derived for unknown tags.

---

## 9. Standard Application IDs

| ID  | App      | ID   | App        |
|-----|----------|------|------------|
| 1   | neoshell | 15   | (unused)   |
| 2   | neoinit  | 16   | poweroff   |
| 3   | corehelp | 17   | reboot     |
| 7   | neolocale| 34   | dhcpd      |
| 8   | neokey   | 35   | netcfg     |
| 9   | neomem   | 36   | ipconfig   |

See `libnlt/src/lang.rs` for the full table. Unknown apps get a stable
CRC32-derived id (`0x8000 | (crc32(name) & 0x7FFF)`), so adding a known app is
optional and purely for readability. The table is shared by `nltc` and the
runtime (`libnlt`), and unit tests assert known ids are unique and stay below
`0x8000` (#583).

---

## 10. Tools

| Tool        | Purpose                                      |
|-------------|----------------------------------------------|
| `nltc`      | Compiler TOML → NLTv3 (host)                 |
| `neolocale` | validate, stats, diff, check, create (host)  |
| `nxlocale`  | list, current, region, set (Ring 3 .NXE)     |

```bash
nltc --scaffold miapp es-ES > userbin/miapp/locale/es-ES.toml
nltc --generate-rust userbin/miapp/locale/es-ES.toml src/ids.rs
nltc --generate-all --repo .
neolocale check <external-pack-dir> en-US   # external language packs only
```

---

## 11. Development Rule

**No hardcoded user-visible strings in User-Bin.** Every visible message must
live in the NLT system and be translated to:

- en-US
- es-ES
- ca-ES

---

## 12. Adding a Language

1. Add `<locale>.toml` (with `language = "<locale>"` in `[meta]`) under every
   existing `userbin/<app>/locale/` and `tools/neolocale/locale/` directory,
   using the same keys and frozen ids as `en-US` (`scripts/check-i18n.sh`
   enforces this).
2. Run `nltc --generate-all --repo .` (or `neodev build`) and
   `scripts/check-i18n.sh`.
3. Non-embedded locales are loaded from installed language packs
   (`C:\NeoDOS\System\Globalization\<locale>\`) and the VFS fallback paths; to
   also embed a new locale in the base NXEs, extend the `embed_catalogs!` macro.
4. Unknown tags fall back to a CRC32-hashed ID.

Apps without a `locale/` directory (standalone probes or games such as
`doomrs`) simply do not ship an NLT catalog and are absent from the keymap.
`desktop`, `neodisk` and `neoupdate` embed English, Spanish and Catalan
catalogs; NeoDisk's JSON and test markers and NeoUpdate's stored history
remain stable across languages.

## 13. Adding a Key

1. Add an explicit entry to `[ids]` and the matching value to `[strings]` in
   **all** locale sources (entry ids are a stable ABI — never auto-assigned).
2. Recompile: `nltc --generate-all --repo .` (or `neodev build`).
3. Regenerate the keymap: `nltc --generate-keymap --repo . libneodos/src/i18n_keymap.rs`.
4. Use the key: `tr!("myapp.IDS_NEW")`, or `tr_id!(IDS_NEW)` with a numeric const.
5. `scripts/check-i18n.sh` must pass (coverage, frozen ids, bindings, keymap).

---

## 14. Feature Status

| Feature                        | Status | Notes                                  |
|--------------------------------|--------|----------------------------------------|
| NLTv2 read compatibility       | Done   | `libnlt` parses v2 + v3                |
| NLTv3 numeric IDs, binary search | Done | runtime + compiler                    |
| LZSS compression               | Done   | kept only when it shrinks the payload  |
| UTF-16LE string storage        | Done   | transcoded to UTF-8 on load            |
| Plural forms                   | Done   | CLDR categories, `plural_id!`          |
| Regional formats               | Done   | numbers, currency, dates, times        |
| RTL / bidi                     | Done   | run reordering for console display     |
| Ed25519 signatures             | Done   | `libnlt/signatures`, optional at runtime |
| Per-user locale (#92/#884)     | Done   | `HKU\<SID>`, inheritance, `nxlocale --user` |
| Embedded catalogs               | Done   | `embed_catalogs!`, VFS fallback        |
| Signature enforcement (#582)    | Opt-in | `i18n-require-signed` + `NLT_PUBLIC_KEY` |
