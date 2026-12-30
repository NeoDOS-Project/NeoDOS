# NXE Format Reference

> **Container:** ELF64 (ET_DYN / PIE)
> **Extension:** `.NXE` (on disk: `.nxe`)
> **Kernel loader:** `neodos-kernel/src/infra/elf.rs`

---

## 1. Base Format

NXE binaries are standard ELF64 `ET_DYN` (Position-Independent Executable) for x86_64, compiled with `relocation-model=pie`, linked at address `0`, and loaded with ASLR into a dynamically sized code/data range inside the user window `0x700000..0x23C0000` (`USER_CODE_BASE..USER_STACK_BASE`).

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
| Max binary size | No fixed cap; sized from the ELF `PT_LOAD` span, bounded by the user window (max contiguous span 28.75 MiB) and free memory |
| Load address | Random page-aligned base in `[0x700000, 0x23C0000 - span]` (ASLR) |
| Code/data range | Dynamic (`span` rounded up to 4 KiB) per process |
| Stack size | 256 KiB at `0x23C0000..0x2400000`, decoupled from code; first 4 KiB guard page (252 KiB usable) |
| Heap | 12 MB per process, at `0x10000000` |
| Linker script | `libneodos/user.ld` |
| Build target | `x86_64-unknown-none` |

---

## 2. NeoDOS Metadata Note

The `.note.neodos` ELF note section (type `PT_NOTE` / `SHT_NOTE`) carries metadata about the NXE binary. Since #88 the kernel validates it before execution (see §2.1); tools read it for display and validation.

### Note header (ELF note format)

| Offset | Size | Field | Value |
|--------|------|-------|-------|
| 0 | 4 | `namesz` | 7 (`"NeoDOS\0"`), padded to 8 (legacy `8` accepted) |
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

Entries are packed back-to-back until the descriptor is consumed; the
descriptor itself is not padded. Unknown tags are skipped, so new tags remain
forward-compatible.

### Kernel validation (#88)

`neodos-kernel/src/infra/nxe.rs` validates every NXE before it is mapped, in
two layers:

#### ELF layer (always required)

| Check | Rejection reason |
|-------|------------------|
| `\x7fELF`, `ELFCLASS64`, `ELFDATA2LSB` | not an ELF64 little-endian image |
| `e_version == 1` (`EV_CURRENT`) | unsupported ELF version |
| `e_machine == 62`, `e_type ∈ {ET_EXEC, ET_DYN}` | wrong machine/type |
| `e_ehsize == 64`, `e_phentsize == 56` | unexpected header layout |
| Program-header table inside the file | truncated image |
| At least one `PT_LOAD`, `p_filesz ≤ p_memsz`, data inside the file | missing/truncated loadable sections |
| `e_entry` inside a `PT_LOAD` (a link-time entry of 0 is valid: the loader adds the slot base) | missing/invalid entry point |

#### Metadata layer (only when a `NeoDOS` note is present)

| Check | Rejection reason |
|-------|------------------|
| Note header (`namesz`/`descsz`/`type`) and padded name fit the segment | truncated note |
| `namesz` 7 or legacy 8, name `"NeoDOS\0"`, `type == 1` (`NT_NEODOS_META`) | malformed or wrong note type |
| Each TLV header fits the descriptor | truncated TLV |
| Each `length` stays inside the descriptor | TLV length overflow |
| `NEM_SUBSYSTEM` / `NEM_MANIFEST_FLAGS` = 4 bytes, `NEM_BUILD_TIMESTAMP` = 8 bytes | invalid tag length |
| `NEM_PRODUCT_NAME` and `NEM_PRODUCT_VER` present and non-empty | missing required tag |

Notes without a `NeoDOS` name (for example GNU build-id) are skipped. An image
with **no** metadata note is still valid: metadata is optional, so previously
built `.nxe` binaries keep loading unchanged. Rejections are reported through
`kwarn!(LogSubsys::Elf, ...)` at most once every 5 seconds, with the number of
suppressed errors, so a spawn loop cannot flood the serial log.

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
| `NEM_SIGNATURE` | 0x0011 | blob (64) | Ed25519 signature over the canonical range (§5) |
| `NEM_ICON` | 0x0012 | blob | Application icon: 48x48 32-bpp uncompressed Windows ICO (BMP DIB) |

`NEM_PRODUCT_NAME` and `NEM_PRODUCT_VER` are required when the note is
present; every other tag is optional. Images without the note remain valid.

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
icon = "resources/icons/app.ico" # embedded NEM_ICON (0x0012) blob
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
| `icon` | path (relative to `Cargo.toml`) | 0x0012 (raw ICO blob) |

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

The signature is the one tag that is normally added **after** the build. The
official tool is `tools/nxesig`; it appends (or rewrites) `.note.neodos` and
signs the file. It requires the section-header table, so images built with
`strip --strip-section-headers` cannot be signed.

---

## 5. Digital signatures

`NEM_SIGNATURE` (`0x0011`) carries an Ed25519 signature (RFC 8032) over a
canonical byte range defined as:

```text
message = "NeoDOS-NXE-Signature-v1\0"        (24-byte domain separator)
        || file[0 .. signature_offset]
        || file[signature_offset + 64 .. file.len()]
```

That is, the whole file with the 64 signature bytes removed, prefixed with the
domain separator. Every ELF header, program header, `PT_LOAD` byte, note field,
section header and string table byte is covered. The signature value itself is
the only excluded range; its location is derived from the signed section
table.

| Field | Value |
|-------|-------|
| Tag | `0x0011` |
| Length | exactly 64 |
| Algorithm | Ed25519 |
| Public key | 32 bytes (embedded at build time or in the Registry key store) |
| Secret input | 32-byte seed, never stored in the image |
| Verification | kernel, before `load_elf` (`infra/nxe_sign.rs`) |

Verification is policy-controlled by
`\Registry\Machine\Software\NeoDOS\Security\NxeSignaturePolicy` (`off` default,
`warn`, `enforce`). Unsigned images keep loading under `off`/`warn`; under
`enforce` they are rejected with `EPERM`. Malformed tags (wrong length,
duplicates, broken note) are rejected under every policy.

```bash
tools/nxesig keygen
tools/nxesig sign   app.nxe --key <64-hex-seed>
tools/nxesig verify app.nxe --key <64-hex-public-key>
tools/nxesig info   app.nxe
```

Full design, key provisioning, policy behaviour, tests and limitations:
[`docs/security/nxe-signatures.md`](../security/nxe-signatures.md).
