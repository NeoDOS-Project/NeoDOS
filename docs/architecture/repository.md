# NeoDOS Repository Architecture

> **Version:** v1.0
> **Date:** 2026-07-16
> **Status:** Proposal — no automatic changes yet.
>
> **Nota (post-migración):** la migración descrita ya se ejecutó. Las rutas `scripts/*`
> que aparecen abajo son históricas: `scripts/mcp_server/` vive ahora en
> `neodos-dev-server` (`neodos-mcp`), `scripts/check_deps.py` es `neodev check-deps`,
> `scripts/gen_nlt*.py` es `tools/nltc` y `scripts/gen_system_hiv.py` es `tools/gen-hiv`.
> `userbin/` se extrajo a [NeoUserland](https://github.com/NeoDOS-Project/NeoUserland)
> y se monta como submódulo en ese mismo path, de modo que las rutas relativas y
> NeoDev siguen funcionando sin cambios.

This document contains the complete audit of the NeoDOS monorepo and a proposal for
future multi-repository organization under the [NeoDOS-Project](https://github.com/NeoDOS-Project) organization.

---

## 1. Current Structure

```text
neodos/
├── neodos-kernel/          # Kernel (75,296 lines)
├── neodos-bootloader/      # UEFI bootloader
├── libneodos/              # Standard user library (syscall wrappers)
├── libneodos-nxl/          # NXL DLL — core runtime
├── libmath-nxl/            # NXL DLL — math
├── libconsole-nxl/         # NXL DLL — console/progress
├── libnet-nxl/             # NXL DLL — networking
├── libnet/                 # User-mode networking library
├── userbin/                # submódulo → NeoUserland (61 user binaries)
├── drivers/                # 10 standalone NEM drivers
├── tools/                  # Rust host tools (crash dump, hives, i18n, keyboard, HTTP E2E) + nem-pack.py
│   ├── crashdump/          # Crash dump decoder
│   ├── gen-hiv/            # Registry hive generator
│   ├── kbdcompile/         # Keyboard layout compiler (.klc → .kbd)
│   ├── xkbcompile/         # Keyboard layout compiler (XKB → .kbd)
│   └── nltc/               # NLT compiler
├── scripts/                # bash utilities (MCP server migrated → neodos-dev-server)
├── data/                   # Locale TOML (141 files) + keyboard layouts
├── docs/                   # 110 Markdown documentation files
├── skills/                 # 18 AI agent skill definitions
├── .opencode/              # AI dev environment config
└── opencode.json           # OpenCode configuration
```

### 1.1 By the numbers

| Metric | Value |
|--------|-------|
| Total `.rs` files | 470 |
| Total lines of Rust | 109,447 |
| Kernel lines | 75,296 (68.8%) |
| User binaries lines | 12,433 |
| Tools lines | 2,309 |
| Python scripts | 13 files |
| Documentation | 110 `.md` files |
| Locale files | 141 `.toml` files |
| Keyboard layouts | 4 files |
| Skills | 18 `.md` files |

---

## 2. Dependency & Coupling Analysis

### 2.1 Dependency graph

```text
neodos-bootloader ───→ kernel (BootInfo ABI)
kernel              ─── (no external deps beyond Rust std)
kernel (NEM ABI)    ←─── drivers/* (10 standalone)
kernel (syscall ABI) ←── libneodos
kernel (NXL ABI)    ←─── libneodos-nxl, libmath-nxl, libconsole-nxl, libnet-nxl
libneodos           ←─── userbin/* (61 binaries), libnet, libneodos-nxl
libnet-nxl          ───→ kernel (net subsystem)
libnet              ───→ libneodos, libnet-nxl
neodev (host)       ───→ build artifacts (read-only)
nltc (host)         ───→ data/locale (translation sources)
kbdcompile (host)   ───→ data/keyboard (layout sources)
```

### 2.2 Coupling classification

#### Tightly coupled (MUST stay together)

| Component | Reason |
|-----------|--------|
| `neodos-kernel` | The OS itself. No external deps. |
| `neodos-bootloader` | BootInfo ABI tied to kernel version. |
| `libneodos` | Syscall ABI, SSDT table, ObInfoClass — must match kernel exactly. |
| `libneodos-nxl` | NXL export table ABI tied to kernel. |
| `libmath-nxl` | Loaded by kernel NXL loader at fixed address. |
| `libconsole-nxl` | Loaded by kernel NXL loader at fixed address. |
| `libnet-nxl` | Tied to kernel networking ABI |
| `libnet` | Wraps libnet-nxl + libneodos |
| `userbin/*` | Each depends on libneodos syscall ABI |

#### Moderate coupling (could separate with ABI versioning)

| Component | Reason |
|-----------|--------|
| `drivers/*` | NEM ABI is versioned (currently v1/v2; the syscall ABI is v8). Already compile independently. Could publish ABI spec. |

#### Loose coupling (standalone already)

| Component | Reason |
|-----------|--------|
| `neodev` | Host-only tool, no kernel deps. Already has own Cargo.toml. |
| `neodos-lsp` | **Migrated** to [neodos-dev-server](https://github.com/NeoDOS-Project/neodos-dev-server) |
| `scripts/mcp_server/` | **Migrated** to [neodos-dev-server](https://github.com/NeoDOS-Project/neodos-dev-server) (rewritten in Rust as neodos-mcp) |
| `nltc` | Host tool, parses TOML → NLT binary. |
| `nxdump` | Host tool, reads ELF/NXE/NEM files. |
| `nxeinfo` | Host tool, reads NXE headers. |
| `nxpkg` | Host tool, creates/extracts NXP packages. |
| `kbdcompile` | Host tool, compiles keyboard layouts (`.klc` → `.kbd`). |
| `xkbcompile` | Host tool, converts XKB layouts → `.kbd`. |
| `scripts/mcp_server` | Python, completely independent. |
| `scripts/check_deps.py` | Python, standalone validation. |
| `scripts/gen_*` | Python, host-side data generation. |
| `data/locale/*` | Translation data, independent of code. |
| `docs/*` | Documentation, independent. |
| `skills/*` | AI agent config, independent. |
| `.opencode/` | AI dev environment config, independent. |

---

## 3. Classification

### 3.1 Permanecer en NeoDOS

| Component | Justification |
|-----------|---------------|
| `neodos-kernel` | Core OS. Cannot be separated. |
| `neodos-bootloader` | BootInfo ABI tied to kernel. One version = one bootloader. |
| `libneodos` | Syscall ABI lockstep with kernel. Version must match. |
| `libneodos-nxl` | Loaded by kernel, export ABI tied to kernel version. |
| `libmath-nxl` | Loaded by kernel at fixed address. |
| `libconsole-nxl` | Loaded by kernel at fixed address. |
| `libnet-nxl` | Loaded by kernel, net ABI tied to kernel. |
| `libnet` | Wraps libnet-nxl + libneodos. |
| `userbin/*` | **Moved to `NeoUserland`.** Every binary depends on libneodos, so the submodule pointer stays release-coupled. |

### 3.2 Candidato a repositorio independiente

| Component | Repository | Reasoning |
|-----------|-----------|-----------|
| `neodev` | [`NeoDev`](https://github.com/NeoDOS-Project/NeoDev) | Fully standalone host tool. Standard Rust deps (clap, anyhow, serde). Changes at own pace. Can version independently. Build/test/image creation for any repo. |
| `userbin/*` | [`NeoUserland`](https://github.com/NeoDOS-Project/NeoUserland) | **Migrated as submodule at `userbin/`.** Own CI/issues/PRs while keeping relative `../../libneodos` paths and NeoDev discovery; bump the submodule pointer in NeoDOS. |
| `neodos-lsp` + `scripts/mcp_server` | `NeoDOS Dev Server` (merged) | **Migrated.** LSP + MCP merged into single Rust workspace at [neodos-dev-server](https://github.com/NeoDOS-Project/neodos-dev-server). Shared toolkit (neodos-toolkit) + LSP binary + MCP binary. |
| `nltc, kbdcompile, xkbcompile` | `NeoToolchain` or separate | Host-side compilers for OS data formats. Can evolve independently of kernel version. |
| `nxdump, nxeinfo, nxpkg` | [`NeoTools`](https://github.com/NeoDOS-Project/NeoTools) | UX-focused analysis tools. Independent release cycle. Useful for OS analysis even without building kernel. |
| `scripts/mcp_server` | `NeoMCP` | Python MCP server for AI-assisted development. Completely independent of kernel. |
| `data/locale/*` | `NeoTranslations` | Translation data. Community contributions don't need kernel access. Can be translated entirely by non-developers. |

### 3.3 Mantener integrado por el momento

| Component | Reasoning |
|-----------|-----------|
| `drivers/*` | NEM ABI is stable (v1/v2), but drivers are still in active development. Separation would increase build complexity without clear benefit. Re-evaluate at v1.0. |
| `scripts/*` | Most scripts are tightly integrated with the build process. Only `mcp_server` and `check_deps.py` are independent. |
| `docs/*` | Documentation references kernel code directly. Separation would create maintenance overhead. Move to `NeoDocs` after v1.0 when docs are stable. |
| `skills/*` | Tied to AGENTS.md which lives in the main repo. Separation would require cross-repo sync. Keep integrated. |

---

## 4. Future Organization Proposal

### 4.1 Target structure

```text
NeoDOS-Project/
├── NeoDOS                    # Kernel, bootloader, libneodos, NXLs, drivers, scripts, docs
│                              # (core OS — tightly coupled components; userbin/ is a submodule)
├── NeoUserland               # .NXE user binaries, shared libs and resources (submodule userbin/)
├── NeoDev                    # Build/run/test toolchain (migrated → NeoDev repo)
├── neodos-dev-server         # LSP server + MCP server + shared toolkit (merged)
├── NeoTools                  # nxdump, nxeinfo, nxpkg (OS analysis tools)
├── NeoTranslations           # Locale data (NLT files) + translation tools (nltc)
├── .github                   # Community health files (already exists)
```

### 4.2 Repository details

#### `NeoDOS`

| Attribute | Value |
|-----------|-------|
| Contents | Kernel, bootloader, libneodos, all NXLs, drivers/, core scripts (build, check_deps), core docs; `userbin/` submodule → NeoUserland |
| Dependencies | None (self-contained) |
| Versioning | Semantic v0.x.x (current: v0.55.0) |
| Release strategy | Tagged releases, CHANGELOG-driven |
| CI | Build kernel + bootloader, run kernel tests, build userbin, build disk image |
| Artifacts | `kernel.elf`, `bootloader.efi`, `*.nxe`, `*.nxl`, `*.nem`, `disk_image.img` |
| Cadence | Active development, frequent releases (every 1-2 weeks pre-v1.0) |

#### `NeoDev`

| Attribute | Value |
|-----------|-------|
| Contents | Full neodev tool: build, image, run, test, clean, report, discovery, VMM helpers |
| Dependencies | None on NeoDOS source (reads build artifacts) |
| Versioning | Semantic v0.x.y, independent from kernel |
| Release strategy | Tagged releases per breaking changes |
| CI | Build, lint, integration test against latest NeoDOS release |
| Artifacts | Single `neodev` binary |
| Cadence | Changes only when dev workflow needs evolve |

#### `NeoDOS-LSP`

| Attribute | Value |
|-----------|-------|
| Contents | LSP server implementation (handlers, indexer, diagnostics, etc.) |
| Dependencies | 10+ host Rust crates |
| Versioning | Semantic v0.x.y, independent |
| Release strategy | Tagged releases |
| CI | Build, lint, unit tests |
| Artifacts | Single `neodos-lsp` binary |
| Cadence | Changes as language features are added |

#### `NeoTools`

| Attribute | Value |
|-----------|-------|
| Contents | `nxdump`, `nxeinfo`, `nxpkg` (each as subcrate or workspace members) |
| Dependencies | Minimal: serde_json, optionally clap |
| Versioning | Semantic v0.x.y, shared or per-tool |
| Release strategy | Tagged releases |
| CI | Build each tool, lint, smoke tests |
| Artifacts | `nxdump`, `nxeinfo`, `nxpkg` binaries |
| Cadence | Slow, only when OS formats change |

#### `NeoMCP`

| Attribute | Value |
|-----------|-------|
| Contents | MCP server Python package: server, parsers, tools |
| Dependencies | Python 3, `pyelftools` |
| Versioning | Semantic v0.x.y |
| Release strategy | Tagged releases |
| CI | Lint (ruff), pytest |
| Artifacts | Python package (PEP 621) |
| Cadence | Changes as analysis needs evolve |

#### `NeoTranslations`

| Attribute | Value |
|-----------|-------|
| Contents | `data/locale/*.toml` files, `nltc` compiler, `gen_nlt*.py` scripts |
| Dependencies | nltc (Rust, standalone), Python 3 |
| Versioning | Independent from kernel. Could track by locale version. |
| Release strategy | Tagged releases bundled with NeoDOS releases |
| CI | Compile all NLTs, validate format, check completeness |
| Artifacts | Compiled `.nlt` binary files |
| Cadence | Community-driven, as translations are contributed |

### 4.3 Dependency graph (target)

```text
NeoDOS (core)
├── NeoDev              [dev dependency: reads artifacts]
├── neodos-dev-server   [dev dependency: reads source / artifacts]
│   ├── neodos-lsp      [LSP server]
│   └── neodos-mcp      [MCP server]
├── NeoTools            [dev dependency: reads artifacts]

NeoTranslations   [independent, consumed by NeoDOS at build time]
```

No circular dependencies.

### 4.4 CI/CD strategy

| Repository | CI Triggers | Tests | Artifacts |
|-----------|-------------|-------|-----------|
| NeoDOS | push, PR | kernel tests, build, check_deps | kernel.elf, disk image |
| NeoDev | push, PR | build, lint, integration vs NeoDOS release | neodev binary |
| NeoDOS-LSP | push, PR | build, lint, unit tests | neodos-lsp binary |
| NeoTools | push, PR | build, lint, format validation | nxdump, nxeinfo, nxpkg |
| NeoMCP | push, PR | ruff, pytest | Python package |
| NeoTranslations | push, PR | nltc compile, completeness check | .nlt files |

NeoDOS CI would:

1. Build kernel + bootloader
2. Run kernel tests in QEMU
3. Build user binaries
4. Build disk image
5. Run `check_deps.py`

Sub-repo CI would trigger independently.

---

---

## 5. Branch Strategy (pre-v1.0)

While NeoDOS lives in a monorepo, a clear branch strategy keeps development organized:

```text
master         ← Stable. Only merges from develop via release PRs.
develop        ← Daily integration. Default branch for PRs.
├── feat/*     ← Features (feat/ob-namespace-v2, feat/ahci-msi)
├── fix/*      ← Bug fixes (fix/page-fault-leak)
├── refactor/* ← Code refactors (refactor/driver-abi)
└── release/*  ← Release preparation (release/v0.51.0)
```

### Rules

| Branch | Protected | Requires PR | Requires CI | Deletes after merge |
|--------|-----------|-------------|-------------|---------------------|
| `master` | Yes | Yes | Yes | — |
| `develop` | Yes | Yes (≥1 approval) | Yes | — |
| `feat/*`, `fix/*`, `refactor/*` | No | Yes → `develop` | Yes | Yes |
| `release/*` | No | Yes → `master` | Yes | Yes |

### Workflow

1. Create feature branch from `develop`: `feat/name`
2. Work, commit, push
3. Open PR → `develop` with label (`feat:`, `fix:`, `refactor:`)
4. CI must pass + 1 approval
5. Squash-merge to `develop`
6. Delete feature branch
7. When ready for release: `release/vX.Y.Z` from `develop` → PR → `master`
8. Tag `master` with version, create GitHub Release

### Hotfix flow (rare)

For critical bugs in `master`:

1. Branch `fix/critical-name` from `master`
2. Fix, PR → `master` (urgent, skip `develop`)
3. Cherry-pick to `develop` to keep sync

---

## 6. Migration Plan

No immediate migration. All proposals are for **post-v1.0** unless otherwise noted.

### Phase 1 (now — no action needed)

- Document the proposed architecture
- Add items to `roadmap/improvements.md`
- Ensure new components are written with separation in mind

### Phase 2 (v0.60+ — completed)

- Extract `neodev` to standalone repo ✅
- Merge `neodos-lsp` + `NeoMCP` into single `neodos-dev-server` Rust workspace ✅
- Rewrite MCP server from Python to Rust ✅
- Extract `userbin/` to `NeoUserland` as a submodule ✅

### Phase 3 (v1.0+ — major separation)

- Extract `NeoTranslations` for community translation contributions
- Extract `NeoTools` for independent release cadence
- Extract `NeoDOS-LSP` for editor integration distribution
- Move `docs/` to `NeoDocs` if documentation becomes stable

### What to never separate

- `neodos-kernel` — core OS, must stay
- `neodos-bootloader` — tied to kernel ABI
- `libneodos` — syscall API lockstep
- `lib*-nxl` — loaded by kernel at fixed addresses
- `userbin/` stays pinned as the NeoUserland submodule to keep syscall/NXL ABI lockstep

---

## 6. Benefits & Risks

### Benefits of separation

| Factor | NeoDev | NeoTools | NeoTranslations | NeoMCP | NeoDOS-LSP |
|--------|--------|----------|-----------------|--------|------------|
| Faster CI | ✓ | ✓ | ✓ | ✓ | ✓ |
| Independent versioning | ✓ | ✓ | ✓ | ✓ | ✓ |
| Community contributions | ✓ | ✓ | ✓ | ✓ | ✓ |
| Smaller clone | ✓ | ✓ | ✓ | ✓ | ✓ |
| Domain-specific issues/PRs | ✓ | ✓ | ✓ | ✓ | ✓ |
| Independent releases | ✓ | ✓ | ✓ | ✓ | ✓ |

### Risks of separation

| Risk | Severity | Mitigation |
|------|----------|------------|
| Cross-repo sync complexity | Medium | Use git submodules or release artifacts |
| Breaking changes across repos | Medium | Lockstep releases for critical ABI |
| Build coordination overhead | Medium | NeoDev pins NeoDOS release for CI |
| Contributor confusion | Low | Clear documentation in each repo |
| Loss of atomic commits | Low | Infrequent cross-repo changes |

---

## 7. Improvements detected for IMPROVEMENTS.md

- **REPO-SEP-001.** Extract NeoDev to separate repo (post-v1.0)
- **REPO-SEP-002.** Extract NeoTools (nxdump, nxeinfo, nxpkg) to separate repo
- **REPO-SEP-003.** Extract NeoMCP (Python MCP server) to separate repo
- **REPO-SEP-004.** Extract NeoTranslations (locale data + nltc) to separate repo
- **REPO-SEP-005.** Extract NeoDOS-LSP to separate repo
- **REPO-SEP-006.** Move docs/ to NeoDocs repo after v1.0 stability
- **REPO-SEP-007.** Re-evaluate drivers/ separation at v1.0 when NEM ABI is frozen

---

## 8. Dependency baseline reduction order (#823)

`neodev check-deps` fails on any new violation; the file
`check-deps-baseline.txt` lists the accepted ones (INV-1 exceptions).
`neodev check-deps` must keep the count decreasing, never growing. Reduction
order, smallest blast radius first:

1. **`arch → globals`** — done (#823): the file-backed `mmap` loader moved to
   `fs/vfs/mmap.rs` and is registered from `boot` via
   `paging::set_mmap_file_loader`; `arch` no longer imports `PAGE_CACHE`/VFS.
   Batch 1 also moved `abi_freeze` to `boot/`, `panic_classification` to
   `arch/x64/idt/`, the security syscall-gate tests to `syscall/tests`,
   `MODE_DIR` to local constants and the TSC helpers to `hal`
   (baseline 141 → 90).
   Batch 2 moved PCI config access to `hal::pci` (MSI/virtio) and benchmark
   counters to `hal::bench` hooks (AHCI/virtio-blk): 90 → 73.
   Batch 3 moved GPT parsing to `fs/vfs/gpt.rs`, replaced the remaining
   `drivers → fs` mode-bit imports with local constants, wired MSI's
   `pci.nem` probe and syscall's driver-unload/HST wake through hooks, and
   re-exported `PageCache` via `globals`: 73 → 60.
   Batch 4 moved `AddressSpace` to `memory`, `DateTime`/timer source to
   `hal`, the benchmark registry reader and foreground-clear hook to `boot`,
   and the driver isolation base to `memory/layout`: 60 → 48.
   Batch 5 finished the job: arch timer/TEB hooks, TEB/framebuffer
   initialization moved out of arch, the executive modules (`usermode`,
   `nxl`) moved under `syscall/`, and the remaining intentional edges
   (urn→security, watchdog→eventbus, globals→buffer/drivers, syscall→drivers,
   input/kbd→security/interrupts/drivers, …) declared as sanctioned in NeoDev
   (#57/#58/#59). Baseline: **0**.
2. **`drivers → fs`** — boot loader/hot reload read `.nem` via VFS; move the
   read helper behind a loader callback or into the boot layer.
3. **`fs → drivers`** — VFS partition/GPT and block-device glue; introduce a
   block-device trait boundary owned by `fs`.
4. **`scheduler → input`** — `wake.rs` foreground-pid cleanup; move it to an
   input callback or the syscall layer.
5. **`infra → scheduler`** — ELF/panic helpers consume scheduler types; split
   the shared types into a leaf module.
6. **HAL exceptions** — `timers`/`interrupts`/`power` (#436–#438) and PCI test
   `drivers` (#426) once their APIs are callback-based.

Each step keeps `cargo build` + `neodev test` green and removes its lines from
the baseline in the same PR. The baseline file is the ratchet: a PR that adds a
line is rejected by CI.
