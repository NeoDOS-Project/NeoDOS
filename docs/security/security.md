# Security Reference Monitor

NT6-style security subsystem: SID, Token, SAM, ACL, and SeAccessCheck.

## SID

File: `src/security/sid.rs`. Format: `S-R-I-S*` (revision, identifier authority, sub-authorities).

```rust
pub struct Sid {
    pub revision: u8,                    // typically 1 (SID_REVISION)
    pub sub_authority_count: u8,         // number of sub-authorities (1-8)
    pub identifier_authority: [u8; 6],   // big-endian 48-bit authority value
    pub sub_authorities: [u32; 8],       // sub-authority values (RID)
}
```

### Built-in SIDs

| Name | SID String | Usage |
|------|------------|-------|
| `sid_builtin_system()` | `S-1-5-18` | NT AUTHORITY\SYSTEM (kernel/Idle/NeoInit) |
| `sid_builtin_administrator()` | `S-1-5-21-0-0-0-500` | Built-in Administrator account |
| `sid_builtin_guest()` | `S-1-5-21-0-0-0-501` | Built-in Guest account |
| `sid_builtin_user()` | `S-1-5-21-0-0-0-1000` | Default domain user |
| `sid_builtin_administrators()` | `S-1-5-32-544` | Built-in Administrators group |
| `sid_interactive()` | `S-1-5-4` | `NT AUTHORITY\INTERACTIVE`: tokens with a live interactive session |
| `sid_world()` | `S-1-1-0` | `Everyone`: read-only trustee for public data |

`WELL_KNOWN_SIDS` (the `SeWellKnownSids` table) maps the canonical names
(`SYSTEM`, `Administrator`, `Guest`, `Users`, `Interactive`) to SIDs; look them up with
`well_known_sid(name)` (case-insensitive). Domain RIDs are exposed as
`RID_ADMINISTRATOR(500)`, `RID_GUEST(501)`, `RID_USER(1000)`, with
`sid_builtin_domain()` = `S-1-5-21-0-0-0`.

`format_string()` produces the human-readable `S-R-I-S*` format. `from_parts()` constructs a Sid from raw components.

## Token chain (v0.54)

- Kernel/Idle/services/NeoInit use SYSTEM (`S-1-5-18`) via `Token::new_system()`.
- The built-in `Administrator` account (`-500`) gets `new_admin()` with
  `Users` + `Administrators` groups.
- `Token::from_sam(entry, session_id)` issues a token from a SAM account;
  ordinary accounts get `Users`; admin accounts also get `Administrators`.
  Any non-zero `session_id` adds the `Interactive` group (`S-1-5-4`);
  `Token::new_user()` (the phase-1 interactive token, session 1) also carries
  it. Child tokens inherit the group via `inherit_from`.
- The default interactive account is `NeoDOS` (`-1000`, non-admin). `NeoInit`
  spawns the shell with this token through the `ObCreate(Process)` attrs
  bit 32; only an admin/SYSTEM caller may request it.
- Child processes inherit the parent token (`Token::inherit_from`), so shell
  commands run unprivileged.
- `ObInfoClass::TokenInfo` (51) exposes SID, groups, session and integrity.
- Profiles (`C:\Users\<user>`) get an NT DACL: owner full, Administrators/
  SYSTEM full, no Everyone access. New files inherit the parent DACL. The
  shared `C:\Users` container stays owned by Administrators with `Users`
  limited to read/traverse, so no account controls another's tree.
- New files created through `FileCreate` get extension defaults (#45):
  `.nxe` → 0755 and `.txt`/`.toml` → 0644, mapped to owner/group/Everyone
  ACEs. A `REG_DWORD` value named after the extension (without the dot) under
  `\Registry\Machine\Software\NeoDOS\Security\FilePermissions`
  overrides the built-in map (e.g. `nxe` = 493 = 0o755). Unknown extensions
  and recreated files keep the inherited descriptor.
- Logon binds a token to an `ObType::Session` object; `LOGON`/`RUNAS` spawn a
  shell with that session token (bit 33). See "Sessions and logon" below.
- `\Global\Info\VtInfo` has an explicit descriptor
  (`access::descriptor_for_vt_info()`): SYSTEM and Administrators full,
  `Interactive` read/write, `Users` read-only. `DismissBootSplash` and
  `SetProcessVt` require a WRITE handle **and** revalidate
  `ob_check_access(..., ACCESS_WRITE)` with the caller's token on every call;
  there is no name/PID bypass. Offline/logged-off sessions fail the access
  check even before the DACL is consulted.

## Sessions and logon (v0.55)

`security/session.rs` owns `SESSION_MANAGER`, a bounded table (16 slots) of
login sessions. Real session ids start at 2: id 1 belongs to the phase-1
interactive token (`Token::new_user()`), which has no registered session, so a
logoff can never invalidate the wrong processes. `ObCreate(Session)` creates `\Session\{id}` (id auto-assigned
when the path is `\Session`) in `LoggedOff` and returns a handle.

- **Logon** — `ObSetInfo(SessionLogon)` with `ObSessionCredentials`
  (`username[32]`, `password[64]`, NUL-terminated UTF-8) authenticates against
  SAM and binds `Token::from_sam(entry, session_id)` to the session
  (`Active`). Wrong credentials return `EPERM`; an already-active session
  returns `EEXIST`.
- **Lock / unlock / logoff** — `SessionLock`/`SessionLogoff` are restricted to
  an administrator or the session's own identity. Logoff drops the token and
  invalidates every copy already handed to processes: `SeAccessCheck` denies a
  token whose session incarnation is no longer `Active`; legacy tokens with
  session id 0/1 remain valid, while destroyed/reused ids are tracked by
  generation and never fall back to legacy acceptance. `SessionUnlock` (59) re-authenticates the
  session user's password and restores `Active` while keeping the token. A
  logged-off session invalidates its tokens; a session-bound NeoShell notices
  the closed session before its next command and exits, returning to the
  previous shell.
- **Process identity** — `ObCreate(Process)` bit 33 spawns the child with the
  active token of the session in attrs bits 40..47; bit 32 keeps the phase-1
  default-account path. Both bits together are rejected. Spawning into a
  session requires being its creator (`Session.owner_pid`), an administrator,
  or holding `SE_IMPERSONATE_PRIVILEGE` (bit 12).
- **Query** — `ObInfoClass::SessionInfo` (52) returns id, state, VT, admin flag,
  login sequence, username, user SID and the live process count.
- **Credentials** — SAM stores `SHA-256(salt || password)` with a per-entry
  salt; comparison is constant-time. SAM is RAM-only, so the demo credentials
  are installed lazily on the first logon: `amartinper` / `neodos`
  (non-admin, `-1001`) and `Administrator` / `neodos` (admin, `-500`).
  `NeoDOS` (`-1000`) has no password and accepts the empty string. Change these
  defaults before any real deployment.
- **Account management** — `NET USER` (NT-style, `net.nxe`) lists and shows
  accounts, creates them with `/ADD`, changes password/group, and deletes them
  with `/DELETE`. The kernel exposes it as `ObInfoClass::SamUsers = 53` and
  `ObSetInfoClass::{SamCreateUser=60, SamDeleteUser=61, SamSetUser=62}` on
  `\Security\Sam`. Mutations require an administrator token; listing is
  readable. New accounts get local RIDs from 1002 upwards with the
  Administrators group when `/ADMIN` is used. Accounts below RID 1002 and
  `SYSTEM` cannot be deleted or demoted. Changes are RAM-only until SAM gains
  persistence.
- **Userland** — `neologon.nxe` implements `LOGON` (any account) and
  `RUNAS` (administrator only), then opens a shell in the new session.

## Token

File: `src/security/token.rs`. Attached to every `EPROCESS` via the `token: Token` field.

```rust
pub struct Token {
    pub sid: Sid,
    pub is_admin: bool,          // admin bypass flag
    pub groups: Vec<Sid>,        // group memberships
    pub privileges: u64,         // 12-bit privilege bitmap
    pub session_id: u32,         // terminal session identifier
    pub integrity_level: IntegrityLevel, // Mandatory Integrity Control
    pub creation_time: u64,      // TSC ticks at creation
}
```

### Integrity levels (`IntegrityLevel`, `#[repr(u8)]`)

| Level | Value | Typical |
| ------- | ------- | --------- |
| `Untrusted` | 0 | untrusted |
| `Low` | 1 | sandboxed |
| `Medium` | 2 | standard user |
| `High` | 3 | elevated |
| `System` | 4 | admin / kernel |

Admin tokens default to `System`, user tokens to `Medium`; `inherit_from` keeps
the parent's level, and each token gets a fresh `creation_time`. (Enforcement in
`SeAccessCheck` is USR-P5a.)

### Factory Methods

| Method | Privileges | Integrity | Description |
| -------- | ----------- | ----------- | ------------- |
| `new_admin()` | `SE_ADMIN_PRIVILEGES` (0xFFFF) | System | Full-privilege token for SYSTEM |
| `new_user()` | `SE_CHANGE_NOTIFY` only | Medium | Restricted user token |
| `new(sid, is_admin)` | by flag | System/Medium | Simple construction |
| `new_full(sid, is_admin, groups, privs, session_id)` | Custom | System/Medium | Complete construction |
| `inherit_from(parent)` | Inherited | Inherited | Copies identity; fresh `creation_time` |

`is_admin_token()` returns `is_admin`.

## SAM (Security Account Manager)

File: `src/security/sam.rs`. Flat-file database of user accounts.

```rust
pub struct SamDatabase {
    pub entries: Vec<SamEntry>,    // max 64 entries
}

pub struct SamEntry {
    pub username: [u8; 32],       // null-terminated, case-insensitive lookup
    pub sid: Sid,                  // user's security identifier
    pub flags: u32,                // SAM_FLAG_ADMIN(1), SAM_FLAG_DISABLED(2), SAM_FLAG_LOCKED(4)
    pub full_name: [u8; 64],      // display name
    pub comment: [u8; 64],        // description
}
```

### Binary Format

```text
Header:
  magic:    "SAM\0" (4 bytes)
  version:  u32 LE
  count:    u32 LE

Entry (repeated count times):
  username_len:  u16 LE
  username:      [u8; username_len]  + padding to 4 bytes
  sid_revision:  u8
  sid_count:     u8
  sid_auth:      [u8; 6]
  sid_subs:      [u32; sid_count]    + padding to 4 bytes
  flags:         u32 LE
  fullname_len:  u16 LE
  fullname:      [u8; fullname_len]  + padding to 4 bytes
  comment_len:   u16 LE
  comment:       [u8; comment_len]   + padding to 4 bytes
```

`parse_sam(data)` deserializes from bytes. `serialize_sam(db)` produces bytes for disk persistence.

### Built-in accounts

`SamDatabase::with_builtins()` seeds the NT built-in accounts:

| Account | SID | Flags |
| --------- | ----- | ------- |
| `Administrator` | `S-1-5-21-0-0-0-500` | admin, enabled |
| `Guest` | `S-1-5-21-0-0-0-501` | disabled |
| `SYSTEM` | `S-1-5-18` | admin |

At boot, `init_security()` (Phase 2.77) creates the global `SAM_DB`
(`spin::Mutex<SamDatabase>`) with these built-ins. Persistence to
`\Registry\Machine\SAM` is USR-P1c.

## ACL (Access Control List)

File: `src/security/acl.rs`.

```rust
pub struct Ace {
    pub ace_type: u8,         // 0=ALLOW, 1=DENY, 2=SYSTEM_AUDIT
    pub flags: u8,            // inheritance flags
    pub access_mask: u32,     // rights bitmap
    pub sid: Sid,             // trustee
}

pub struct Acl {
    pub revision: u8,         // ACL_REVISION (2)
    pub aces: Vec<Ace>,       // ordered list
}

pub struct SecurityDescriptor {
    pub revision: u8,
    pub owner: Option<Sid>,
    pub group: Option<Sid>,
    pub dacl: Option<Acl>,    // discretionary ACL (None = NULL DACL = full access)
    pub sacl: Option<Acl>,    // system ACL (audit ACEs only; None = no auditing)
}
```

### Access Constants

| Constant | Value | Bit |
| ---------- | ------- | ----- |
| `ACCESS_READ` | 1 | 0 |
| `ACCESS_WRITE` | 2 | 1 |
| `ACCESS_EXECUTE` | 4 | 2 |
| `ACCESS_DELETE` | 8 | 3 |
| `ACCESS_ALL` | 0xFFFF | All lower 16 bits |

`insert_ace_canonical()` enforces NT canonical order: all Deny ACEs before Allow ACEs.

## SeAccessCheck

File: `src/security/access.rs`. Access validation logic.

### Algorithm

`se_access_check(token, sd, desired_access) -> bool`:

1. **Admin bypass**: if `token.is_admin_token()`, grant immediately.
2. **Absent descriptor** (`sd == None`): unprotected → grant.
3. **NULL DACL** (`sd.dacl == None`): full access → grant.
4. **Empty DACL** (`Some` with zero ACEs): **deny all**.
5. **Deny-first**: evaluate all Deny ACEs first. An ACE matches when its trustee
   SID equals `token.sid` **or any SID in `token.groups`**; a matching Deny that
   covers the requested access → deny.
6. **Allow**: a matching Allow ACE covering all requested bits → grant.
7. **Fallback**: no matching Allow → deny.

Signatures:

```rust
pub fn se_access_check(
    token: &Token,
    sd: Option<&SecurityDescriptor>,
    desired_access: u32,
) -> bool
```

### Cm keys (Registry)

Cm keys are persisted in hives, not held as long-lived Ob objects: every open
creates a fresh `ObType::Key`, so `OB_SECURITY` cannot protect them. The
authorization point is `cm/security.rs`:

- `\Registry\Machine\Software\NeoDOS\Trust` has a DACL: `Everyone` reads,
  Administrators/SYSTEM write.
- `\Registry\Machine\Software\NeoDOS\Security` (NXE signature policy and key
  store) has the same DACL: the loader reads it, only Administrators/SYSTEM
  write. A user-writable anchor store would let any user sign malware (#89).
- `cm_create_key`, `cm_set_value`, `cm_delete_value` and `cm_delete_key` resolve
  the full key path (`Hive::key_path`), call `se_access_check` and mutate the
  same cell **while `CM_MANAGER` is held**.
- The token is obtained before locking Cm; there is no authorization/mutation
  TOCTOU window.
- Deleting an ancestor of `Trust` is checked too, because `delete_key` is
  recursive.
- Denials map to `EPERM` and are logged with the path and SID.

End-to-end enforcement still depends on #767 (non-admin identity) and #42/#43
(VFS ACLs, so the hive file itself is not writable by unprivileged processes).

### VFS files (NeoFS security_id)

NeoFS stores a `security_id: u32` in the `DirEntryV2` padding (the entry stays
128 bytes). It references a persisted `SecurityDescriptor` in the filesystem
security table:

- `security_id = 0` means the safe default: Everyone read/execute,
  SYSTEM/Administrators full.
- `ObOpen` checks the descriptor and stores the granted mask in `HandleEntry`.
- `ReadContent`, `WriteContent`, `FileCreate`, `FileDelete`, `VfsRename` and
  directory destroy check the same DACL; traversal checks `EXECUTE` per parent.
- New files get an owner descriptor from the creating token.
- The image trust bundle (`C:\NeoDOS\System\config\roots.der`) is
  runtime-immutable: `ObOpen` for write/delete and every mutation handler
  reject it by path, including for administrators (#786).
- `\Global\FileSystem\` paths always resolve through the VFS before any
  namespace lookup; FS handles are no longer published as namespace objects,
  so a stale entry cannot skip the DACL. `ReadContent` revalidates the live
  path, and traversal splits both `\` and `/` (plus `.`/`..`), so
  `C:/Secret/f.txt` checks the same parents as `C:\Secret\f.txt`
  (#1001/#971).
- `is_runtime_immutable` normalizes separators, `.`/`..` and a trailing
  separator before comparing, so every equivalent spelling of the trust bundle
  is rejected for write/delete/rename, not just the canonical one (#985).
- Descriptor codec: `security/acl.rs` (`NDSD` v1), bounded to 1 KiB and 32 ACEs.
- Only NT DACLs are used; there are no UNIX owner/group/mode bits.

Ring 3 identity is no longer admin-only: NeoInit spawns the shell with the
unprivileged `NeoDOS` account (ObCreate bit 32) and logon sessions bind their
own tokens. Kernel tests still use synthetic SYSTEM/Administrators/user tokens
to exercise both sides of each check.

### SACL and auditing (`ACE_TYPE_SYSTEM_AUDIT = 2`)

A descriptor may carry a **SACL** (`SecurityDescriptor::sacl`) whose entries are
audit ACEs. `se_audit(token, sd, desired_access, granted)` emits a record when
auditing is enabled (`set_auditing(true)` / `auditing_enabled()`) and a
`SYSTEM_AUDIT` ACE matches the trustee and requested access. Auditing is a
logging hook only — it never changes the access decision, and an absent SACL is a
no-op.

VFS DACL and traversal denials are additionally reported to the Event Bus
(#44): `audit_vfs_denied(token, access, path)` pushes a
`EVENT_POLICY_VIOLATION` event (`SOURCE_KERNEL`, urgent) with the requested
access mask in `data0`, an FNV-1a hash of the path in `data1` and the caller
session in `device_id`. The event is best-effort and the denial is still
returned as `EACCES` (`SyscallError::Acces`) whether or not the queue accepted
it. Pushes are serialized because the Event Bus queues are SPSC.

## NXE binary signatures

NXE images can carry an Ed25519 signature in `.note.neodos`
(`NEM_SIGNATURE` = `0x0011`). The kernel verifies it in
`create_process_from_ob_path` **before** allocating a user slot or calling
`load_elf`; a rejected image never runs. The signed range is the whole file
minus the 64 signature bytes, prefixed with a domain separator. The policy is
`\Registry\Machine\Software\NeoDOS\Security\NxeSignaturePolicy`
(`off` default, `warn`, `enforce`); trusted keys are the build-time embedded
key plus `...\Security\NxeKeys` values. Malformed tags are rejected under every
policy. Host tooling: `tools/nxesig`.

Full format, provisioning, rotation, tests and limitations:
[`nxe-signatures.md`](nxe-signatures.md).

## Token Lifecycle

| PID | Process | Token Source | Privileges |
| ----- | --------- | ------------- | ----------- |
| 0 | Idle (kernel) | `Token::new_admin()` | Full (0xFFFF) |
| 1 | NeoInit | Inherits from PID 0 via `add_ring3_process()` | Full (0xFFFF) |
| N | Child processes | `inherit_from(parent)` at spawn | Parent's privileges |

Group membership: `add_group(sid)` appends to the `groups` vector. `is_in_group(sid)` performs a linear scan.

## Privilege Constants (12 flags, u64 bitmap)

| Bit | Constant | Description |
| ----- | ---------- | ------------- |
| 0 | `SE_CREATE_TOKEN_PRIVILEGE` | Create token objects |
| 1 | `SE_TCB_PRIVILEGE` | Act as part of the OS |
| 2 | `SE_LOAD_DRIVER_PRIVILEGE` | Load/unload device drivers |
| 3 | `SE_SHUTDOWN_PRIVILEGE` | Shut down the system |
| 4 | `SE_DEBUG_PRIVILEGE` | Debug processes |
| 5 | `SE_SYSTEM_ENVIRONMENT_PRIVILEGE` | Modify firmware environment |
| 6 | `SE_CHANGE_NOTIFY_PRIVILEGE` | Receive directory change notifications |
| 7 | `SE_BACKUP_PRIVILEGE` | Back up files/directories |
| 8 | `SE_RESTORE_PRIVILEGE` | Restore files/directories |
| 9 | `SE_TAKE_OWNERSHIP_PRIVILEGE` | Take ownership of objects |
| 10 | `SE_INCREASE_QUOTA_PRIVILEGE` | Increase process working set |
| 11 | `SE_MANAGE_VOLUME_PRIVILEGE` | Manage volume (defrag, etc.) |

Combined: `SE_ADMIN_PRIVILEGES = 0xFFFF` (all 12 bits set). `SE_USER_PRIVILEGES = 1 << 6` (SE_CHANGE_NOTIFY only).

## Source Files

| File | Responsibility |
| ------ | --------------- |
| `src/security/sid.rs` | SID construction, parsing, formatting |
| `src/security/token.rs` | Token creation, inheritance, privilege checks |
| `src/security/sam.rs` | SAM database, binary serialization |
| `src/security/acl.rs` | ACE, ACL, SecurityDescriptor, canonical ordering |
| `src/security/access.rs` | SeAccessCheck implementation |

## Tests

Kernel tests cover:

- SID format/parse, builtin construction, equality, **well-known SIDs**
  (`SYSTEM`, `Administrator`, `Guest`, `Users`)
- Token: new_admin, new_user, inherit, group membership, **integrity level**
  (admin = System, user = Medium) and **creation_time**
- ACL: insert canonical order, allow/deny evaluation
- SeAccessCheck: admin bypass, empty DACL (deny), NULL DACL / absent SD (grant),
  specific ACE matching, deny-first ordering, **group-SID** allow and deny
- SACL: audit hook is a no-op without a SACL and does not affect the decision
- SAM database: create, add/remove user, find by username/SID, flags, parse
  roundtrip, magic/truncation validation, max entries, **built-in accounts**
  (`Administrator`/`Guest`/`SYSTEM`) and the global `SAM_DB`

## v0.57.0 hardening baseline

- DACL NT-correct: cualquier Deny parcial bloquea el acceso solicitado y varios
  Allow se acumulan; los grupos y `Everyone` participan en la evaluación.
- `Session` y `Section` tienen DACL propia; `ObCreate(Process)` evalúa
  `SE_IMPERSONATE_PRIVILEGE` sobre el token llamante y exige `ACCESS_WRITE` en
  el handle de sesión. Las secciones comparten frames con `PTE_SW_SHARED` y
  respetan `PROT_READ`/`PROT_WRITE`.
- `Services` y `Control\Library` están protegidos (lectura pública, mutación,
  borrado y ancestros admin/SYSTEM); `CmFlushKey` y `ObCreate(Service)` exigen
  administrador.
- Clientes NXL validan la versión exacta del export table (fail-closed) y
  `verify_with_keys` rechaza huecos de firma NXE dentro de un `PT_LOAD`.
- `nxesig` no usa la semilla de desarrollo implícitamente; `keygen` sin
  argumentos toma entropía de `/dev/urandom` y el kernel avisa si `NxeKeys`
  contiene la clave de desarrollo.
