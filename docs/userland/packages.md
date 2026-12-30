# NeoGet — Package Manager

> **Binary:** `userbin/neoget/` → `C:\NeoDOS\System\neoget.nxe` (also installed as `C:\Programs\neoget\neoget.nxe`)
> **Library:** `libneopkg/` — `no_std` engine + optional `guest` Ring 3 backend
> **Container:** `.nxp` (NXP1 v1.1), repository index `.nxi` (NXI1), bundle `.nxb` (NXB1)
> **Registry DB:** `\Registry\Machine\Software\NeoDOS\Security\Packages\`
> **Install root:** `C:\Programs\<name>\` (apps), `C:\NeoDOS\System\Globalization` (locales)
> **Cache:** `C:\Packages\cache\` · **Recovery:** `C:\System\Recovery\`
> **Design:** [`../architecture/package-manager-arch.md`](../architecture/package-manager-arch.md)

NeoGet is an **APT-style, userland-only** package manager. It runs entirely in
Ring 3 over the existing Object Manager, Registry (Cm) and VFS APIs; the
kernel has no package logic and no new syscalls or ObTypes.

---

## Architecture

| Layer | Location | Notes |
|-------|----------|-------|
| Format/verifier | `libneopkg` | NXP/NXI/NXB1 parse/build, SHA-256, Ed25519, strict paths/limits |
| Resolver | `libneopkg::resolve` | Semver requirements, transitive deps, conflicts, replaces, provides, optional deps |
| Engine | `libneopkg::engine` | install/remove/repair/upgrade/verify, resolution, transactions, doctor |
| Guest backend (`guest` feature) | `libneopkg::guest` | Registry store, VFS I/O, HTTP(S)/`file://` downloader |
| CLI | `userbin/neoget` | NT-style switches (rule 17) |

### State and paths

- **Package DB / repos / keyring / history / policy** live in the Registry
  under `\Registry\Machine\Software\NeoDOS\Security\Packages\` (already
  protected by the existing `NeoDOS\Security` admin-write ACL):
  - `Packages\<namespace>\<name>\...` — version, state, install path, files,
    dependencies, conflicts, provides, release counter, Core/Boot flags
  - `Repositories\<name>\...` — URL, priority, enabled, fingerprint, timestamps
  - `Repositories\<name>\IndexChunk*` — synchronized `.nxi` bytes, chunked
    into `REG_BINARY` values (no loose index files)
  - `.Keyring\<key_id>\Key` — Ed25519 public keys; `Revoked\<key_id>` — revocations
  - `.Config\AllowUnsigned` — `0` enforce signatures (default), `1` dev policy
  - `.History\<id>\...` — append-only transaction log
- **Installed payloads** live on disk under the VFS (`C:\Programs\<short>`).
  `neoshell` resolves `<PATH>\<cmd>\<cmd>.nxe` before the flat system binary,
  so an installed app package (`neoedit`, `datetime`, `neoget`, ...) runs
  side-by-side until the next image rebuild.
- **Package cache** (`C:\Packages\cache\<name>-<version>.nxp`) enables repair
  and offline installs (`/INSTALL /OFFLINE <name>`).
- **Transactions** back up affected files under `C:\System\Recovery\<time>-<tx>\`
  with a manifest; staging happens in the destination directory so the
  existing atomic same-directory `VfsRename` replaces targets and `FlushFile`
  syncs them. Interrupted transactions are rolled back on the next `neoget`
  run (or `/RECOVER`).

### Language resources in packages

Application packages include their NLT catalogs as package resources:

```text
resources/locale/en-US/<app>.nlt
resources/locale/es-ES/<app>.nlt
resources/locale/ca-ES/<app>.nlt
```

Installed under `C:\Programs\<app>\resources\...`, they are reachable through
the read-only `\Resource\<app>\locale/<lang>/<app>.nlt` namespace. Apps try
package resources first (`i18n_load_from_package`) and fall back to embedded
catalogs when running unpackaged (e.g. directly from `/NeoDOS/System`). Other
app files under `userbin/<app>/resources/**` are also added to the NXP and
copied beside the image binary at `/NeoDOS/System[/Tools]/<app>/resources/`;
multi-megabyte data assets (>1 MiB, such as `doomrs/resources/doom1.wad`) stay
image-only to keep app packages small.

---

## CLI (NT switches)

```text
neoget /INSTALL <path|url|name>  [/REINSTALL] [/DOWNGRADE] [/OFFLINE] [/FORCE]
neoget /REMOVE <name> [/FORCE]
neoget /UPGRADE [/DOWNGRADE]
neoget /UPDATE [/NAME:<repo>]
neoget /SEARCH <query>
neoget /LIST [/CORE]
neoget /INFO <name|file.nxp>
neoget /VERIFY <name> | /VERIFY /ALL
neoget /FILES <name>
neoget /DEPENDS <name>
neoget /REPO /LIST
neoget /REPO /ADD /NAME:<n> /URL:<url> [/KEY:<pubkey-hex>] [/PRIORITY:<n>]
neoget /REPO /REMOVE /NAME:<n>
neoget /REPO /SYNC [/NAME:<n>]
neoget /REPO /PRIORITY /NAME:<n> /VALUE:<n>
neoget /CACHE /CLEAN        (alias /CLEAN)
neoget /HISTORY [/LIMIT:<n>]
neoget /TRUST /LIST | /TRUST /ADD:<pubkey-hex> | /TRUST /REMOVE:<id> | /REVOKE:<id>
neoget /POLICY [/ALLOW-UNSIGNED:<0|1>]
neoget /RECOVER
neoget /DOCTOR
neoget /VERSION
neoget /?
```

`/INSTALL` accepts a local `.nxp`/`.nxb` path, a `file://`/`http://`/`https://`
URL, a repository package name, or `/OFFLINE` to use the local cache.

### Signing and trust

- Packages, repository indexes and bundles carry the 78-byte Ed25519 signature
  block; v1.1 also carries SHA-256 per file and over the payload.
- Trusted public keys are provisioned in the Registry keyring (NeoDev signs
  packages and seeds `SOFTWARE.HIV` when `NEODOS_PACKAGE_KEY` is set) or added
  by an administrator with `/TRUST /ADD:<hex>`.
- Unsigned packages are rejected unless `/POLICY /ALLOW-UNSIGNED:1` is set.
  Development images built without a package key set `AllowUnsigned=1`.
- Release counters (`REL`) are monotonic per package; downgrades and lower
  counters are rejected unless `/DOWNGRADE` is passed.

### Build flow (NeoDev)

`neodev build --image` builds `tools/nxpbuild`, packages `userbin/*` projects
that have a `neopkg.toml` into `data/packages/<name>.nxp` (including their
`resources/locale/<lang>/<name>.nlt` catalogs) and `packages/*` projects (such
as `packages/tzdata`, whose `Zoneinfo/` becomes the payload of
`org.neodos/tzdata`), signs them when `NEODOS_PACKAGE_KEY` (64-hex seed or
`NEODOS_PACKAGE_KEY_FILE`) is present, builds the signed
`data/packages/index.nxi`, and packs `*.nxp`/`*.nxi` into `C:\Temp\Packages`.
Package binaries are generated artifacts and are not committed to Git.
`neopkg.toml` also supports `deps = ["org.neodos/nxl-...:^..."]` (passed to
`nxpbuild --dep`) and, for `packages/` projects, `artifact`/`file` to package a
built NXL from the repo root (used by `packages/nxl-*`).

Repo index verification uses the Registry keyring; repository fingerprints
pin a specific Ed25519 public key.

### Package kinds and install roots

| Kind | Install root |
|------|--------------|
| `app` | `C:\Programs\<short name>\` |
| `locale` | `C:\NeoDOS\System\Globalization\` |
| `lib` | `C:\NeoDOS\Libraries\` (versioned NXL packages: `nxl-fs 8.0.0`, `nxl-console 3.0.0`, `nxl-i18n 1.0.0`, `nxl-net 1.0.0`, `nxl-math 4.0.0`; `neocfg` and the other apps declare matching `deps`) |
| `data` | `C:\ProgramData\<short name>\` (`org.neodos/tzdata` installs to `C:\ProgramData\tzdata\Zoneinfo\` and overrides the image's timezone database) |
| `base` | Kernel A/B slot via `neoupdate /BASE` only (`neoget /INSTALL` rejects it with `unsupported`) |
| `trust.bundle` | signed trust-bundle payload (see #914; guest apply is planned) |

---

## NeoDOS Update (`neoupdate`)

> **Binary:** `userbin/neoupdate` → `C:\NeoDOS\System\Tools\neoupdate.nxe`
> **Package:** `org.neodos/neoupdate` (`core = true`, depends on `nxl-fs`/`nxl-i18n`/`nxl-net`)
> **Status:** `\Registry\Machine\Software\NeoDOS\Security\Packages\.Config`
> (`UpdateLastCheck`, `UpdateResult`, `UpdateAvailable`, `UpdateLastTransaction`,
> `UpdateLastUpgraded`, `UpdateRebootRequired`, `UpdateDetails`,
> `UpdateInstalled`, `UpdateRepositories`)

NeoDOS Update is the system-level front-end over `libneopkg`; it does not
duplicate package resolution, signature checks or transactions. It exposes
NT-style switches:

```text
neoupdate /CHECK           Sync repositories and list available updates
neoupdate /INSTALL         Sync and upgrade all installed packages
neoupdate /BASE            Stage the signed kernel base into the inactive A/B slot
neoupdate /BASE /ROLLBACK  Switch back to the other A/B kernel slot
neoupdate /ROLLBACK        Restore the previous package upgrade transaction
neoupdate /STATUS          Show the persisted update status (no network)
neoupdate /RECOVER         Roll back interrupted transactions
neoupdate /HISTORY         Show transaction history [/LIMIT:<n>]
neoupdate /VERSION         Show app and NeoDOS versions
neoupdate /?               Help
```

`/CHECK` and `/INSTALL` require Administrator, synchronize every enabled
repository, and persist the result for NeoCfg. `/INSTALL` runs one `upgrade`
transaction through the engine. Upgrade transactions keep their previous
files and package records in `C:\System\Recovery\` for `neoupdate /ROLLBACK`;
only the most recent upgrade snapshot is retained. Updated NXL libraries need
a restart to take effect, which sets `UpdateRebootRequired`.

### Kernel A/B slots and recovery

The image builds two preallocated 16 MiB kernel slots on the ESP:
`EFI\NeoDOS\kernel.elf` (slot A) and `EFI\NeoDOS\kernelb.elf` (slot B),
plus the fixed 64-byte `EFI\NeoDOS\slot.cfg` state
(`ACTIVE=A|B`, `TRIES=0..3`). The build strips DWARF from `kernel.elf`
(~5.5 MiB) while keeping `.neodos.boot`; the target ELF keeps symbols.

The kernel publishes the running bootloader metadata in
`\Registry\Machine\Software\NeoDOS\Boot` (`BootloaderVersion`,
`BootloaderReleaseCode`, `BootAbiVersion`, `BootInfoStructSize`), refreshed
from the validated `BootInfo` header on every boot. `/STATUS` and `/VERSION`
show the running bootloader version/ABI.

`/BASE` downloads and verifies `org.neodos/base` (an NXP package with
`kind = "base"`, populated from the stripped `kernel.elf`), reads the
candidate's `.neodos.boot` marker and validates its ELF structure, then checks
the marker's ABI version/struct size against the running bootloader metadata
(falling back to the compiled `BOOT_ABI_VERSION`/`BOOTINFO_STRUCT_SIZE` if the
registry values are absent) before touching the ESP. It overwrites the
inactive slot through the FAT32 in-place writer, reads it back to verify
byte-for-byte, and then sets `slot.cfg` to the new slot with `TRIES=3`.
`/BASE /ROLLBACK` selects the other slot. Restart is required.

The UEFI bootloader reads `slot.cfg`, decrements the attempt budget and boots
the selected slot. The kernel confirms a completed boot (after initialization
and self-tests) by resetting `TRIES=3` through VFS. If the active slot is
missing or fails the `.neodos.boot` marker/ELF validation, the bootloader
switches to the other slot immediately; if the new kernel panics or hangs
before confirmation, after three attempts the next boot switches to the other
slot. Kernel/rootfs base scope: kernel `.elf` via A/B and system files on
`C:` via signed packages. Bootloader self-update remains an image operation
(no recovery vector yet); a full `neodos.fs` ESP mirror is not used for runtime
boot and is not updated.

The NeoCfg **Updates** module reads that status (result, last check, available
count, last transaction/upgrade, reboot flag and details) and Enter runs
`neoupdate /CHECK`.

## Tests

- Host: `cargo test --manifest-path libneopkg/Cargo.toml --lib`
  (format, signatures, SHA-256, paths, resolver, index, bundle, engine
  transactions/rollback/recovery, repository sync using Registry-index store,
  update check/status and retained upgrade rollback).
- Guest: `NXPTEST` (`userbin/nxptest`) runs self-contained build/parse/verify/
  tamper/path-traversal/install/rollback tests plus a >64 KiB VFS round-trip,
  and `NXPTEST /E2E` installs the `nxl-fs`/`nxl-i18n` dependencies and
  `neoedit.nxp` from `C:\Temp\Packages`, checks its package resources, removes
  it, then syncs the local `file://` repository and installs/removes `neoedit`
  from it.

## Limitations

- `\Package`/`\Repository`/`\Transaction` Ob namespace projection is deferred
  (would require kernel ObType/namespace changes; kept userland-only per the
  APT-style design).
- `trust.bundle` guest application cannot bypass the kernel's runtime-immutable
  `roots.der` yet (#914).
- Compression is not implemented (rejected explicitly).
- Package lifecycle scripts are metadata only and never executed automatically.
- Interactive prompts / `--dry-run` preview are not implemented in the CLI yet.
