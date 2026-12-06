# NXE Format Reference

> **Container:** ELF64 (ET_DYN / PIE)
> **Extension:** `.NXE` (on disk: `.nxe`)
> **Kernel loader:** `neodos-kernel/src/infra/elf.rs`

---

## 1. Base Format

NXE binaries are standard ELF64 `ET_DYN` (Position-Independent Executable) for x86_64, compiled with `relocation-model=pie`, linked at address `0`, and loaded with ASLR into the user slot window `0x400000..0x2400000`.

| Aspect | Detail |
|--------|--------|
| File format | ELF64 |
| Magic | `\x7fELF` |
| Type | `ET_DYN` (3) |
| Machine | `EM_X86_64` (62) |
| Endianness | Little-endian |
| Entry point | `_start` (no arguments, no return) |
| Link address | `0` (PIE, resolved at load time) |
| Relocation model | `pie` |
| Max binary size | 192 KB (196608 bytes) |
| Load address | Random slot in `[0x400000, 0x2400000)` (ASLR) |
| Slot size | 256 KB per process (192 KB code + 64 KB stack) |
| Stack size | 64 KB, grows downward from slot top |
| Heap | 2 MB per process, at `0x10000000` |
| Linker script | `libneodos/user.ld` |
| Build target | `x86_64-unknown-none` |

---

## 2. NeoDOS Metadata Note

The `.note.neodos` ELF note section (type `PT_NOTE` / `SHT_NOTE`) carries metadata about the NXE binary. The kernel ELF loader ignores it. Tools read it for display and validation.

### Note header (ELF note format)

| Offset | Size | Field | Value |
|--------|------|-------|-------|
| 0 | 4 | `namesz` | 7 (`"NeoDOS\0"`) |
| 4 | 4 | `descsz` | N (metadata block size) |
| 8 | 4 | `type` | 1 (`NT_NEODOS_META`) |
| 12 | 7 | `name` | `"NeoDOS\0"` |
| 19 | 1 | pad | Zero (name padded to 8 bytes) |
| 20 | N | `desc` | TLV entries |

The note is generated at build time from the crate's `Cargo.toml` (see
[§4](#4-metadata-generation)); a hand-written note is accepted, but the
generator never duplicates it.

### TLV entry format

| Offset | Size | Field |
|--------|------|-------|
| 0 | 2 | `tag` (u16 LE) |
| 2 | 2 | `length` (u16 LE) |
| 4 | L | `value` |

### Defined tags

| Tag | ID | Type | Description |
|-----|-----|------|-------------|
| `NEM_PRODUCT_NAME` | 0x0001 | String | Human-readable product name |
| `NEM_PRODUCT_VER` | 0x0002 | String | Product version (semver) |
| `NEM_FILE_VERSION` | 0x0003 | String | File version (semver) |
| `NEM_DESCRIPTION` | 0x0004 | String | Short description |
| `NEM_AUTHOR` | 0x0005 | String | Author/maintainer |
| `NEM_LICENSE` | 0x0006 | String | SPDX license identifier |
| `NEM_ARCH` | 0x0007 | String | Target architecture |
| `NEM_SUBSYSTEM` | 0x0008 | u32 LE | 0=NATIVE, 1=CONSOLE, 2=GUI |
| `NEM_LANGUAGE` | 0x0009 | String | Default locale tag |
| `NEM_MIN_KERNEL` | 0x000A | String | Minimum kernel version |
| `NEM_DEPENDENCIES` | 0x000B | String | Semicolon-separated NXL deps |
| `NEM_RES_DIR` | 0x000C | String | Resource directory in package |
| `NEM_MANIFEST_FLAGS` | 0x000D | u32 LE | Flags bitmask |
| `NEM_ORIGINAL_FILENAME` | 0x000E | String | Original .NXE filename |
| `NEM_BUILD_TIMESTAMP` | 0x000F | u64 LE | Unix build timestamp |
| `NEM_GIT_HASH` | 0x0010 | String | Git commit hash |

### Manifest flags

| Bit | Name | Description |
|-----|------|-------------|
| 0 | `CORE` | Critical system component |
| 1 | `BOOT` | Loaded at boot time |
| 2 | `NOASLR` | Disable ASLR |
| 3 | `SINGLETON` | Only one instance allowed |

---

## 3. Tool Inspection

```markdown
# Display brief info
nxinfo ver.nxe

# Display full metadata
nxinfo ver.nxe --metadata

# Display all ELF headers
nxinfo ver.nxe --headers

# Display sections
nxinfo ver.nxe --sections

# JSON output
nxinfo ver.nxe --json

# Validate NXE format
nxinfo ver.nxe --check

# Technical dump
nxdump ver.nxe --segments
nxdump ver.nxe --relocs
```

---

## 4. Metadata Generation

`neodev build` generates the note for every user binary after linking, from the
crate's `Cargo.toml`. No version constant is hand-maintained.

### 4.1 Automatic fields

| Tag | Source |
|-----|--------|
| `NEM_PRODUCT_NAME` | `[package] name` (override: `product-name`) |
| `NEM_PRODUCT_VER` | `[package] version` (override: `product-version`) |
| `NEM_FILE_VERSION` | `[package] version` (override: `file-version`) |
| `NEM_DESCRIPTION` | `[package] description` (override: `description`) |
| `NEM_AUTHOR` | `[package] authors`, joined with a semicolon (override: `author`) |
| `NEM_LICENSE` | `[package] license` (override: `license`) |
| `NEM_ARCH` | Target architecture passed by the build (`x86_64`) |
| `NEM_SUBSYSTEM` | `1` (CONSOLE) unless overridden |
| `NEM_DEPENDENCIES` | `[dependencies]` keys, sorted and joined with `;` |
| `NEM_ORIGINAL_FILENAME` | `<package name>.NXE` |

Optional tags (`author`, `license`, `description`, `dependencies`, ...) are
omitted when the source value is empty. `NEM_BUILD_TIMESTAMP` is intentionally
never written: identical inputs must produce an identical note.

### 4.2 Custom fields: `[package.metadata.nxe]`

Keys are kebab-case (snake_case is accepted too). Unknown keys are a build
error, so typos never silently drop metadata.

```toml
[package]
name = "neotool"
version = "0.4.0"
description = "NeoDOS example tool"

[dependencies]
libneodos = { path = "../../libneodos" }

[package.metadata.nxe]
product-name = "Neo Tool"
subsystem = "console"          # native | console | gui | 0..2
language = "en-US"
min-kernel = "0.56.0"
manifest-flags = ["singleton"] # core | boot | noaslr | singleton
resource-dir = "resources"
enabled = true                 # false skips generation
```

| Key | Type | Tag |
|-----|------|-----|
| `product-name`, `product-version`, `file-version` | string | 0x0001/0x0002/0x0003 |
| `description`, `author`, `license`, `arch` | string | 0x0004/0x0005/0x0006/0x0007 |
| `subsystem` | string or integer | 0x0008 |
| `language`, `min-kernel`, `resource-dir` | string | 0x0009/0x000A/0x000C |
| `dependencies` | string or array | 0x000B |
| `manifest-flags` | array or integer | 0x000D |
| `original-filename` | string | 0x000E |

`package.name` and `package.version` are required and must be valid
`MAJOR.MINOR.PATCH`; generation fails with a path-qualified error otherwise.

### 4.3 Injection

The generator appends the note at the end of the ELF, adds a `PT_NOTE` segment
and a non-allocated `SHT_NOTE` section named `.note.neodos`, and copies the
section-name and section-header tables. No `PT_LOAD` segment, load address or
existing section is modified, so the kernel loader is unaffected and the image
layout does not change.

The operation is idempotent: the same descriptor injected twice leaves the file
byte-identical. A different pre-existing note with the same size is rewritten in
place; a different size is an error (rebuild the binary) so an NXE never carries
two competing notes. Crates that emit the note themselves (for example from
`build.rs`) keep working: the generator detects the existing note and only
skips or refreshes it.

### 4.4 Host tool

```bash
# Show the metadata that would be generated for a crate
neodev nxe-meta userbin/nxverify

# Write the raw ELF note blob
neodev nxe-meta userbin/nxverify --blob metadata.bin

# Inject or refresh the note in an existing .nxe
neodev nxe-meta userbin/nxverify --inject nxverify.nxe
```

`neodev build` performs the injection automatically for every user binary; the
command exists for inspection, tests and tooling that post-processes NXEs.
