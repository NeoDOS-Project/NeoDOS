# NXE signatures

Ed25519 signatures for `.NXE` binaries (`NXE-ECO-15`, #89), verified by the
kernel **before** the image is mapped into a user slot.

| Aspect | Value |
|--------|-------|
| Algorithm | Ed25519 (RFC 8032), deterministic |
| Location | `.note.neodos` ELF note, TLV tag `NEM_SIGNATURE` = `0x0011` |
| Signature size | 64 bytes |
| Key size | 32-byte public key, 32-byte secret seed |
| Kernel code | `neodos-kernel/src/infra/nxe_sign.rs` |
| Host tool | `tools/nxesig` (`nxesig sign`, `verify`, `info`, `keygen`) |
| Primitive | `libcrypto::ed25519` (feature `ed25519`) |
| Format reference | `docs/userland/nxe-format.md` |

The verification is real: the loader parses the ELF section table, extracts
the TLV, rebuilds the exact signed byte string and calls the same Ed25519
verifier the host tool uses to sign. An unsigned or tampered image is rejected
under `enforce`.

## Signed byte range

The signed message is the concatenation of:

1. the 24-byte domain separator `NeoDOS-NXE-Signature-v1\0`;
2. every byte of the file **before** the 64 signature bytes;
3. every byte of the file **after** the 64 signature bytes.

Equivalently: the whole file with the signature value removed, prefixed with
the domain separator. The signature is therefore bound to:

- `e_ident`, the ELF header and the program headers;
- every `PT_LOAD` segment (the code that will actually run);
- the metadata note itself — note name, `descsz`, the TLV tags and lengths, so
  a signature cannot be reinterpreted as another tag or replayed on another
  file;
- the section-header table and the section-name string table.

The signature value is the only excluded range. It is located through the
section table, which is itself signed; moving it changes the message and
invalidates the signature.

## Wire format

The note follows the existing NXE metadata format (see
`docs/userland/nxe-format.md`):

```text
namesz = 8 ("NeoDOS\0\0")
descsz = N
type   = 1 (NT_NEODOS_META)
name   = "NeoDOS\0\0"
desc   = TLV entries, one of which is:
         tag = 0x0011, length = 64, value = Ed25519 signature
```

Rules enforced by the kernel:

| Condition | Result |
|-----------|--------|
| No `.note.neodos`, or no `0x0011` tag | unsigned → policy |
| `0x0011` with `length != 64` | `MalformedSignature` (always rejected) |
| Two `0x0011` tags | `DuplicateSignature` (always rejected) |
| Broken note header / truncated TLV | `MalformedMetadata` (always rejected) |
| Signature present, no trusted key verifies | `UntrustedKey` → policy |
| Signature present and verifies | accepted |

A structurally malformed signature is treated like a malformed ELF, not like
an unsigned binary: it is rejected under every policy. Only absence and key
mismatch are policy-controlled.

## Policy

Registry value (SOFTWARE hive):

```text
\Registry\Machine\Software\NeoDOS\Security
    NxeSignaturePolicy   REG_SZ: "off" | "warn" | "enforce"
```

`REG_DWORD` is also accepted for convenience: `0` = off, `1` = warn,
`2` = enforce. Values are case-insensitive; anything unrecognised (or a
missing key) means `off`.

| Policy | Unsigned / invalid | Valid |
|--------|--------------------|-------|
| `off` (default) | loads, debug-logged | loads |
| `warn` | loads, one warning per image path | loads |
| `enforce` | rejected with `STATUS_PERMISSION_DENIED` / `SmError` | loads |

Default `off` keeps the current unsigned image bootable. Switching to
`enforce` requires every NXE that runs after the policy is set to be signed
with a key in the trust store — including `neoshell`, `neoinit`, services and
`cmdtest`; otherwise boot stops at the first unsigned spawn. `enforce` with
only the development key embedded logs a one-time warning, because that key is
public and proves nothing about the author.

The policy is read on every process creation, so changing the Registry value
takes effect for the next launch without a reboot. `warn` remembers the image
paths it already warned about (bounded cache of 64) so a shell loop does not
flood the log.

## Trusted keys

Verification succeeds when **any** of these keys matches:

1. the **embedded key**: build-time `NXE_PUBLIC_KEY` (64 hex characters), or
   the deterministic development key when unset;
2. every 32-byte `REG_BINARY` value under
   `\Registry\Machine\Software\NeoDOS\Security\NxeKeys`.

Value names are free-form; the convention is the SHA-256 fingerprint of the
public key in lowercase hex. Values with another type or length are ignored
with a warning.

### Development key (do not ship)

```text
seed:   NeoDOS-NXE-dev-seed-000000000001   (32 ASCII bytes)
public: ada53e67243e946b44263dadf65358febcb1913f4352ad28e537d7868229b0fc
```

The seed is public, so a signature made with it proves integrity only against
accidental corruption — not against an attacker. Production images must set
`NXE_PUBLIC_KEY` at build time (NeoDev passes it to the kernel build):

```bash
NXE_PUBLIC_KEY=<64 hex chars> neodev build --image
```

and keep the secret seed outside the repository.

### Provisioning keys in the Registry

The `NxeKeys` subkey is provisioned offline in the image (the same place that
seeds `NeoDOS\Trust`, see `docs/security/trust-store.md`) or at runtime by an
administrator:

```text
key:  \Registry\Machine\Software\NeoDOS\Security\NxeKeys
name: <sha256-hex>
type: REG_BINARY
data: 32-byte Ed25519 public key
```

Authorization is enforced by the Registry DACL. `...\NeoDOS\Security` uses the
same DACL as the TLS trust store: `Everyone` reads (the loader needs it,
services run as SYSTEM), only SYSTEM and Administrators write or delete. The
key store is **not** writable by ordinary users; a writable anchor store would
let any user sign malware.

Rotation = add the new public key, sign and ship the binaries, switch the
policy to `enforce`, then delete the old key. Removing a key does not
retroactively invalidate a running process, only future loads.

## Signing workflow

```bash
# Build the NXE normally (no metadata note is required)
neodev build --image

# Generate a fresh release seed (OS randomness, never the public dev seed)
tools/nxesig keygen

# Sign with a release seed (64 hex chars) and keep the original
tools/nxesig sign app.nxe --key "$NXE_SEED" --output app.signed.nxe

# Local development only: explicitly opt into the public development seed
tools/nxesig sign C:\path\app.nxe --dev-key

# Verify with one or more public keys
tools/nxesig verify app.nxe --key <hex-pubkey>

# Inspect the note and tags
tools/nxesig info app.nxe

# Derive the public key from a known seed
tools/nxesig keygen --seed "$NXE_SEED"
```

`sign` requires an explicit key (`--key`, `--key-file`, or `--dev-key`); it
never falls back to the development seed silently. The 64-byte signature hole
must lie outside every `PT_LOAD` file range, otherwise verification rejects the
image as structurally malformed (`SignatureInsideLoad`) even under `off`/`warn`
policy. Provisioning the public development key under `NxeKeys` logs a warning.

`sign` appends the note when it is missing or rewrites the existing
`.note.neodos` section header, then writes the 64 signature bytes. The input
file must keep its section-header table; a fully stripped ELF cannot be signed.
Signing is idempotent in content: the same input and seed produce the same
bytes; re-signing an already signed file replaces the old tag (the previous
note bytes remain as unreferenced file padding and stay inside the signed
range).

The image grows by the note (88 bytes: 20-byte note header + 68-byte TLV) plus
4-byte alignment. This must stay under the 192 KiB NXE slot limit; reserve it
in the link budget for very large binaries.

## Verification order

`create_process_from_ob_path` (`neodos-kernel/src/syscall/usermode.rs`) reads
the image, calls `nxe_sign::check_image`, and only then allocates a user slot
and calls `load_elf`. A rejected image never occupies a slot, is never mapped
and never gets a PID. The boot-time NeoInit image goes through the same check
in `boot/mod.rs` after the VFS read and before `load_elf`; under `enforce` an
unsigned NeoInit halts the boot by design. The rejection is logged as
`[SEC] NXE '<path>' rejected: <reason>` and surfaces as:

- `ObCreate(Process)` → `SyscallError::Perm` (`-16`);
- Service Manager → `SmError::InvalidTransition` (service fails to start).

## Tests

| Test | Covers |
|------|--------|
| `nxe_sig_embedded_key_matches_dev_seed` | tool/kernel dev key agreement |
| `nxe_sig_valid_accepted` | valid signature accepted under `enforce` |
| `nxe_sig_tampered_rejected` | one flipped byte in the signed range |
| `nxe_sig_mismatched_key_rejected` | signature present, untrusted key |
| `nxe_sig_missing_policy` | unsigned under off/warn accepted, enforce rejected |
| `nxe_sig_malformed_tag_rejected` | wrong TLV length and broken note header |
| `nxe_sig_duplicate_tag_rejected` | two signature tags |
| `nxe_sig_policy_parsing` | `off`/`warn`/`enforce`, case and whitespace |
| `cm_nxe_signing_acl` | users cannot write the key store or policy |
| `nxesig` unit tests | roundtrip, determinism, tamper, malformed, re-sign |

Kernel tests run in the boot suite (`neodev test`); `tools/nxesig` and
`libcrypto` tests run with `cargo test`.

## Limitations and follow-ups

- **No X.509 chain.** This is a flat Ed25519 key store, not a PKI hierarchy;
  there is no intermediate CA, validity window, name constraints or revocation
  (OCSP/CRL). An X.509/Secure Boot chain would be a separate design that can
  reuse the `libtrust` anchor store.
- **No Secure Boot integration.** The kernel does not validate the bootloader
  or its own image; `NXE` signatures only cover Ring 3 images loaded through
  `create_process_from_ob_path`.
- **NXL and NEM are unsigned.** Only `.NXE` process images are verified.
  `load_elf` calls for NXL libraries and NEM drivers keep their current
  integrity checks.
- **Registry policy is not itself signed.** An attacker with administrator
  access can set the policy to `off` or add a key; that is the same trust
  boundary as any other privileged Registry write.
- **Provisioning is manual.** There is no `reg`-style guest command to add a
  key; keys are seeded in the SOFTWARE hive by image tooling or written by an
  administrator through the Registry API.
- **No signing of NXP packages.** `libneopkg` reserves an NXP signature block;
  it is not implemented here.
