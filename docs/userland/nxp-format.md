# NXP Format Reference

> **Container:** `.nxp` (NXP1), `.nxi` (NXI1 repository index), `.nxb` (NXB1 bundle)
> **Library:** `libneopkg` — parser, verifier, builder, resolver and engine
> **Tools:** `tools/nxpbuild` (NeoDOS), `nxpkg` (NeoTools, `libneopkg`-backed)
> **Status:** v1.1 implemented (strict parser, SHA-256, Ed25519, footer)

---

## 1. Container Layout (NXP1 v1.1)

```text
┌──────────────────────────────────────────────┐
│ Magic "NXP1" (4 bytes)                        │
├──────────────────────────────────────────────┤
│ Header (32 bytes)                            │
├──────────────────────────────────────────────┤
│ Manifest (TLV entries)                       │
├──────────────────────────────────────────────┤
│ File Entry Table (32 bytes × N)              │
├──────────────────────────────────────────────┤
│ String Pool (null-terminated UTF-8 paths)    │
├──────────────────────────────────────────────┤
│ File Data (raw blobs)                        │
├──────────────────────────────────────────────┤
│ Footer (12 bytes, v1.1)                      │
├──────────────────────────────────────────────┤
│ Optional: Signature Block (78 bytes)         │
└──────────────────────────────────────────────┘
```

Legacy v1.0 pilot containers (minor version 0, CRC32 only, no footer or
signature block) remain readable. New builds always emit v1.1 with per-file
SHA-256, payload SHA-256 and the footer.

### Header (32 bytes)

| Offset | Size | Field |
|--------|------|-------|
| 0 | 4 | `magic` = `0x3150584E` (`"NXP1"`) |
| 4 | 4 | `header_crc32` (CRC32 of bytes 8..32) |
| 8 | 2 | `version_major` (1) |
| 10 | 2 | `version_minor` (1; 0 = legacy) |
| 12 | 4 | `flags` (bit 0 = `SIGNED`, bit 1 = `COMPRESSED` rejected) |
| 16 | 4 | `manifest_offset` (32) |
| 20 | 4 | `manifest_size` |
| 24 | 4 | `entry_count` |
| 28 | 4 | `signature_offset` (0 if unsigned; offset of the signature block) |

### Manifest TLV tags

Tags are exactly 4 ASCII bytes, followed by a little-endian `u32` length and
the value bytes. Unknown tags are ignored for forward compatibility;
duplicate singleton tags are rejected.

| Tag | Multi | Value | Meaning |
|-----|-------|-------|---------|
| `NAME` | No | UTF-8 | Qualified name (`org.neodos/NeoTop` or `app.foo`) |
| `VER` | No | Semver | Package version |
| `DESC` | No | UTF-8 | Description |
| `AUTH` | No | UTF-8 | Author |
| `LICE` | No | UTF-8 | SPDX license |
| `ARCH` | No | UTF-8 | `x86_64` (or `any`) |
| `KIND` | No | `app`/`locale`/`lib`/`data`/`trust.bundle` | Formal install kind |
| `CORE` | No | `0`/`1` | Critical package (remove requires `/FORCE`) |
| `BOOT` | No | `0`/`1` | Boot-critical flag |
| `NOKR` | No | `0`/`1` | No kernel dependency |
| `MINO` | No | Semver | Minimum OS version |
| `REL` | No | decimal u64 | Release counter (anti-rollback) |
| `DEP` | Yes | `name:version_req` | Required dependency |
| `DEPO` | Yes | `name:version_req` | Optional dependency |
| `CONF` | Yes | `name:version_req` | Conflict |
| `REPL` | Yes | `name:version_req` | Replaces (uninstall old package) |
| `PROV` | Yes | name | Virtual package provides |
| `PREI` | No | path | Pre-install script metadata (not auto-executed) |
| `POIN` | No | path | Post-install script metadata |
| `PRER` | No | path | Pre-remove script metadata |
| `PORE` | No | path | Post-remove script metadata |
| `HASH` | Yes | `u16 path_len, path, sha256[32]` | Per-file SHA-256 (v1.1) |
| `PSHA` | No | SHA-256[32] | SHA-256 of concatenated file data (v1.1) |

`HASH` must cover every file exactly once and match its path. `PSHA` hashes the
concatenation of the file data blobs in entry-table order. v1.1 verification
rejects missing or mismatching hashes.

### File Entry (32 bytes each)

| Offset | Size | Field |
|--------|------|-------|
| 0 | 4 | `path_offset` (into string pool) |
| 4 | 4 | `data_offset` (from file start) |
| 8 | 4 | `data_size` (bytes) |
| 12 | 4 | `crc32` (fast corruption check only) |
| 16 | 4 | `flags` (1=`EXEC`, 2=`CONFIG`, 4=`LOCALE`) |
| 20 | 4 | `mode` (reserved) |
| 24 | 8 | reserved |

### Footer (12 bytes, v1.1)

| Offset | Size | Field |
|--------|------|-------|
| 0 | 4 | `manifest_crc32` |
| 4 | 4 | `file_table_crc32` |
| 8 | 4 | `footer_crc32` (CRC32 of bytes 0..8) |

The footer sits immediately after file data and before the optional signature
block. CRC32 uses polynomial `0xEDB88320` with initial/final XOR.

### Signature Block (78 bytes)

```text
offset 0  u32 signature_size = 78
offset 4  u16 key_algorithm = 0 (Ed25519)
offset 6  u32 key_id = CRC32(public_key[32])
offset 10 u32 signature_offset = 14
offset 14 u8[64] Ed25519 signature
```

The signature covers every byte from offset 0 up to the start of the signature
block (`header || manifest || table || strings || data || footer`). The key is
looked up in the package manager trust store by `key_id`; revoked keys are
rejected.

### Strict Validation and Limits

- Paths: relative ASCII only; reject absolute paths, drive letters, `\`, `:`,
  `//`, `.`/`..` components, empty components, trailing `/`; max 128 bytes,
  48 bytes per component, 8 components deep.
- Duplicate paths and case-insensitive collisions are rejected.
- Limits: 2048 entries, 64 KiB manifest, 64 MiB per file, 256 MiB total.
- Compression is not implemented; the `COMPRESSED` flag is rejected (no
  decompression bombs are possible).
- All offsets/lengths are bounds-checked with arithmetic overflow checks.

---

## 2. Repository Index (NXI1, `.nxi`)

```text
Header (32 bytes)
  "NXI1" | header_crc32 | ver 1.0 | flags(SIGNED) | timestamp u64
  entry_count u32 | signature_offset u32
Entries: [rec_len u32][TLV NAME VER KIND PATH SIZE CRC SHA2 REL MINO ARCH DEP DEPO CONF REPL PROV]
Optional signature block (same 78-byte format)
```

`PATH` is relative to the repository base URL; `SIZE`, `CRC`, `SHA2` describe
the `.nxp` artifact. The signature covers all bytes before the signature
block. The package engine stores the synchronized index bytes in the Registry
(`\Registry\Machine\Software\NeoDOS\Security\Packages\.Repositories\<name>`),
not as a loose file.

## 3. Deployment Bundle (NXB1, `.nxb`)

NeoDOS `.nxb` is a NeoDOS-specific signed deployment bundle, **not** Microsoft
Windows Installer.

```text
Header (32 bytes)
  "NXB1" | header_crc32 | ver 1.0 | flags(SIGNED) | meta_len | artifact_count
  signature_offset | reserved
Metadata TLV: NAME VER DESC MINO ARCH REL
Artifacts: repeated [name_len u16][name bytes][data_len u32][data bytes]
Optional signature block (same 78-byte format)
```

The bundle embeds ordered `.nxp` artifacts. Every artifact is still verified
(package signature, SHA-256, CRC32, compatibility) by `libneopkg` before
installation; the bundle signature authenticates the set and order.

---

## 4. Commands

Host tools:

```bash
# Build a signed package (neopkg.toml read from the directory)
nxpbuild app/ org.neodos/MyApp 1.0.0 build/myapp.nxp --sign-key @key.hex

# Include specific files and locale resources
nxpbuild userbin org.neodos/neoget 0.2.0 data/packages/neoget.nxp \
  --manifest userbin/neoget/neopkg.toml --include neoget.nxe \
  --add resources/locale/en-US/neoget.nlt=data/locale/en-US/neoget.nlt

# Repository index and bundle
nxpbuild index repo/index.nxi repo/a.nxp repo/b.nxp --sign-key @key.hex
nxpbuild bundle suite.nxb Suite 1.0.0 repo/a.nxp repo/b.nxp --sign-key @key.hex

# Inspect / verify (host)
nxpbuild verify build/myapp.nxp --key @key.hex
nxpbuild info build/myapp.nxp
nxpbuild list build/myapp.nxp
nxpbuild extract build/myapp.nxp out/
```

Guest (`neoget`) uses NT-style switches: `/INSTALL`, `/REMOVE`, `/LIST`,
`/VERIFY`, `/UPDATE`, `/UPGRADE`, `/SEARCH`, `/INFO`, `/REPO`, `/TRUST`,
`/DOCTOR`, `/HISTORY`, `/?` (see `docs/userland/packages.md`).
