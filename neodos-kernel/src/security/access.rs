use crate::security::acl::{
    Acl, Ace, SecurityDescriptor, ACE_TYPE_ACCESS_ALLOWED, ACE_TYPE_ACCESS_DENIED,
    ACE_TYPE_SYSTEM_AUDIT,
};
use crate::security::token::Token;
use crate::security::sid::Sid;
use crate::log::LogSubsys;
use core::sync::atomic::{AtomicBool, Ordering};

/// Serializes audit pushes: the Event Bus queues are SPSC, and access
/// violations can be reported from any CPU.
static AUDIT_PUSH_LOCK: spin::Mutex<()> = spin::Mutex::new(());

/// Global audit switch. When enabled, `se_audit()` emits a record for every
/// matching SYSTEM_AUDIT ACE in a descriptor's SACL. Disabled by default, so
/// the common path pays only one atomic load.
static SECURITY_AUDITING: AtomicBool = AtomicBool::new(false);

pub fn set_auditing(enabled: bool) {
    SECURITY_AUDITING.store(enabled, Ordering::SeqCst);
}

pub fn auditing_enabled() -> bool {
    SECURITY_AUDITING.load(Ordering::SeqCst)
}

/// True when `ace_sid` is the token's primary SID or one of its group SIDs.
///
/// `Everyone` (`S-1-1-0`) is implicitly present in every token, as in NT.
fn trustee_matches(ace_sid: &Sid, token_sid: &Sid, groups: &[Sid]) -> bool {
    ace_sid == &crate::security::sid::sid_world()
        || ace_sid == token_sid
        || groups.iter().any(|g| g == ace_sid)
}

/// NT-correct DACL evaluation.
///
/// All Deny ACEs are evaluated first (in order), then all Allow ACEs. An ACE
/// matches when its trustee SID equals the token's primary SID **or any group
/// SID**. Returns `true` only when a matching Allow ACE covers the requested
/// access and no matching Deny ACE does.
///
/// An empty DACL denies all access (handled by the caller); a NULL DACL grants
/// full access (also handled by the caller).
fn check_dacl(dacl: &Acl, token_sid: &Sid, groups: &[Sid], desired_access: u32) -> bool {
    // ── Phase 1: check all Deny ACEs first ──
    // A Deny ACE matching ANY requested bit denies the whole request (NT
    // deny-first semantics); requiring it to cover all bits let a partial
    // Deny(WRITE) be bypassed by requesting READ|WRITE (#955).
    for ace in &dacl.aces {
        if ace.ace_type == ACE_TYPE_ACCESS_DENIED
            && trustee_matches(&ace.sid, token_sid, groups)
            && (ace.access_mask & desired_access) != 0
        {
            return false;
        }
    }
    // ── Phase 2: accumulate all matching Allow ACEs ──
    // Separate Allow(READ) + Allow(WRITE) ACEs must combine to grant
    // READ|WRITE (#955).
    let mut granted = 0u32;
    for ace in &dacl.aces {
        if ace.ace_type == ACE_TYPE_ACCESS_ALLOWED
            && trustee_matches(&ace.sid, token_sid, groups)
        {
            granted |= ace.access_mask;
        }
    }
    (granted & desired_access) == desired_access
}

/// Full access check against a token (primary SID + group SIDs).
///
/// Semantics (NT):
/// - Admin token → grant.
/// - Absent descriptor (`None`) → unprotected, grant.
/// - NULL DACL (`dacl == None`) → full access, grant.
/// - Empty DACL (`Some` with no ACEs) → deny all.
/// - Otherwise → deny-first evaluation over the token's SID and groups.
///
/// Also emits a SACL audit record via `se_audit()` before returning.
pub fn se_access_check(
    token: &Token,
    sd: Option<&SecurityDescriptor>,
    desired_access: u32,
) -> bool {
    let granted = se_access_check_inner(token, sd, desired_access);
    se_audit(token, sd, desired_access, granted);
    granted
}

fn se_access_check_inner(
    token: &Token,
    sd: Option<&SecurityDescriptor>,
    desired_access: u32,
) -> bool {
    // A logged-off session invalidates every token already handed out, even for
    // administrators: the identity no longer exists (#39).
    if !super::session::token_session_valid(token) {
        return false;
    }
    if token.is_admin_token() {
        return true;
    }
    let sd = match sd {
        Some(s) => s,
        None => return true, // no descriptor → unprotected
    };
    let dacl = match &sd.dacl {
        Some(a) => a,
        None => return true, // NULL DACL → full access
    };
    if dacl.is_empty() {
        return false; // empty DACL → deny all
    }
    check_dacl(dacl, &token.sid, &token.groups, desired_access)
}

/// Emit SACL audit records for an access attempt.
///
/// No-op unless auditing is enabled and the descriptor carries a SACL with a
/// `SYSTEM_AUDIT` ACE matching the trustee and the requested access. This is a
/// logging hook only: it never changes the access decision, and an absent SACL
/// is handled gracefully.
pub fn se_audit(
    token: &Token,
    sd: Option<&SecurityDescriptor>,
    desired_access: u32,
    granted: bool,
) {
    if !auditing_enabled() {
        return;
    }
    let sd = match sd {
        Some(s) => s,
        None => return,
    };
    let sacl = match &sd.sacl {
        Some(s) => s,
        None => return, // absent SACL is fine
    };
    for ace in &sacl.aces {
        if ace.ace_type == ACE_TYPE_SYSTEM_AUDIT
            && trustee_matches(&ace.sid, &token.sid, &token.groups)
            && (ace.access_mask & desired_access) == desired_access
        {
            kinfo!(
                LogSubsys::Security,
                "AUDIT sid={} access={:#x} granted={}",
                token.sid,
                desired_access,
                granted
            );
        }
    }
}

/// Emit an audit event when a VFS DACL/traversal check denies a request.
///
/// Uses the frozen `EVENT_POLICY_VIOLATION` type (no new ABI slot): `data0`
/// is the requested access mask, `data1` an FNV-1a hash of the path (bounded
/// payload, no allocation) and `device_id` the caller's session. The event is
/// best-effort: a full queue never changes the access decision (#44).
pub fn audit_vfs_denied(token: &Token, access: u32, path: &str) {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in path.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let _guard = AUDIT_PUSH_LOCK.lock();
    let _ = crate::eventbus::push_event(
        crate::eventbus::EVENT_POLICY_VIOLATION,
        crate::eventbus::SOURCE_KERNEL,
        token.session_id,
        access as u64,
        hash,
        crate::eventbus::EVENT_FLAG_URGENT,
    );
}

// ── Filesystem (VFS) descriptors ───────────────────────────────────

/// Default descriptor for entries without a persisted `security_id`
/// (old images, or files whose descriptor was never set):
/// SYSTEM/Administrators full, Everyone read.
pub fn default_vfs_descriptor() -> SecurityDescriptor {
    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(crate::security::sid::sid_builtin_system(), super::acl::ACCESS_ALL));
    dacl.insert_ace_canonical(Ace::allow(crate::security::sid::sid_builtin_administrators(), super::acl::ACCESS_ALL));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_world(),
        super::acl::ACCESS_READ | super::acl::ACCESS_EXECUTE,
    ));
    let mut sd = SecurityDescriptor::new().with_dacl(dacl);
    sd.owner = Some(crate::security::sid::sid_builtin_system());
    sd.group = Some(crate::security::sid::sid_builtin_administrators());
    sd
}

/// Built-in POSIX-style mode for a new file extension (#45).
///
/// Returns `None` for extensions without a default, so the caller falls back
/// to inheriting the parent directory descriptor. The Registry override is
/// handled by the syscall layer (it owns the Cm dependency).
pub fn default_mode_for_extension(ext: &str) -> Option<u32> {
    match ext {
        "nxe" => Some(0o755),
        "txt" | "toml" => Some(0o644),
        _ => None,
    }
}

fn mode_bits(bits: u32) -> u32 {
    let mut access = 0;
    if bits & 0o4 != 0 { access |= super::acl::ACCESS_READ; }
    if bits & 0o2 != 0 { access |= super::acl::ACCESS_WRITE; }
    if bits & 0o1 != 0 { access |= super::acl::ACCESS_EXECUTE; }
    access
}

/// Build the descriptor for a new file from a POSIX mode.
///
/// Owner/group/other read/write/execute map to the NT access bits. When the
/// owner has write permission it also gets DELETE, because NeoFS authorizes
/// file removal on the file's own DACL (a 0644 file would otherwise be
/// undeletable by its creator). The group ACE is emitted once per token
/// group; with no groups the owner and Everyone ACEs carry the policy.
pub fn descriptor_for_mode(token: &Token, mode: u32) -> SecurityDescriptor {
    let mut owner_access = mode_bits((mode >> 6) & 0o7);
    if owner_access & super::acl::ACCESS_WRITE != 0 {
        owner_access |= super::acl::ACCESS_DELETE;
    }
    let group_access = mode_bits((mode >> 3) & 0o7);
    let world_access = mode_bits(mode & 0o7);

    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(token.sid, owner_access));
    for group in &token.groups {
        if group_access != 0 {
            dacl.insert_ace_canonical(Ace::allow(*group, group_access));
        }
    }
    if world_access != 0 {
        dacl.insert_ace_canonical(Ace::allow(crate::security::sid::sid_world(), world_access));
    }

    let group = token
        .groups
        .first()
        .copied()
        .unwrap_or_else(crate::security::sid::sid_builtin_administrators);
    SecurityDescriptor {
        revision: 1,
        owner: Some(token.sid),
        group: Some(group),
        dacl: Some(dacl),
        sacl: None,
    }
}

fn descriptor_for_token_with_world(token: &Token, world_access: u32) -> SecurityDescriptor {
    let group = token
        .groups
        .first()
        .copied()
        .unwrap_or_else(crate::security::sid::sid_builtin_administrators);
    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(token.sid, super::acl::ACCESS_ALL));
    dacl.insert_ace_canonical(Ace::allow(crate::security::sid::sid_world(), world_access));
    SecurityDescriptor {
        revision: 1,
        owner: Some(token.sid),
        group: Some(group),
        dacl: Some(dacl),
        sacl: None,
    }
}

/// Descriptor for a newly created file/directory: the caller owns it; the
/// owner gets full access and Everyone can read.
pub fn descriptor_for_token(token: &Token) -> SecurityDescriptor {
    descriptor_for_token_with_world(token, super::acl::ACCESS_READ)
}

/// Descriptor for a newly created directory: same as [`descriptor_for_token`]
/// plus Everyone traverse/execute rights so regular users can enter it (a
/// package installed by an administrator must be usable by all users).
pub fn descriptor_for_directory_token(token: &Token) -> SecurityDescriptor {
    descriptor_for_token_with_world(token, super::acl::ACCESS_READ | super::acl::ACCESS_EXECUTE)
}

/// Descriptor for a newly created process object.
///
/// SYSTEM and Administrators always have full control. The creating token and
/// the child's final token get full control over the process object so the
/// creator can activate/terminate/wait on its child and the child keeps access
/// to itself. Ordinary Users get read/query access only; a process created by
/// SYSTEM/Administrators cannot be activated or terminated by a regular user.
pub fn descriptor_for_process(creator: &Token, child: &Token) -> SecurityDescriptor {
    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_system(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_administrators(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(creator.sid, super::acl::ACCESS_ALL));
    if child.sid != creator.sid {
        dacl.insert_ace_canonical(Ace::allow(child.sid, super::acl::ACCESS_ALL));
    }
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_users(),
        super::acl::ACCESS_READ,
    ));
    let mut sd = SecurityDescriptor::new().with_dacl(dacl);
    sd.owner = Some(creator.sid);
    sd.group = Some(crate::security::sid::sid_builtin_users());
    sd
}

/// Descriptor for a user's private profile tree: owner full, Administrators
/// and SYSTEM full, no Everyone access.
pub fn descriptor_for_account(sid: crate::security::sid::Sid) -> SecurityDescriptor {
    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(sid, super::acl::ACCESS_ALL));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_administrators(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_system(),
        super::acl::ACCESS_ALL,
    ));
    let mut sd = SecurityDescriptor::new().with_dacl(dacl);
    sd.owner = Some(sid);
    sd.group = Some(crate::security::sid::sid_builtin_users());
    sd
}

/// Descriptor for the shared profile root (`C:\\Users`): Administrators and
/// SYSTEM own it, while `Users` may only read/traverse. Per-user trees carry
/// their own owner; no account gets control of the container.
pub fn descriptor_for_profile_root() -> SecurityDescriptor {
    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_administrators(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_system(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_users(),
        super::acl::ACCESS_READ | super::acl::ACCESS_EXECUTE,
    ));
    let mut sd = SecurityDescriptor::new().with_dacl(dacl);
    sd.owner = Some(crate::security::sid::sid_builtin_administrators());
    sd.group = Some(crate::security::sid::sid_builtin_users());
    sd
}

/// Descriptor for `\Global\Info\VtInfo`.
///
/// SYSTEM and Administrators have full control; interactive logon sessions
/// (`Interactive`, `S-1-5-4`) may write (dismiss splash / set process VT);
/// ordinary `Users` get read-only access. The DACL is explicit so the object
/// is never governed by the old "absent descriptor => allow" path.
pub fn descriptor_for_vt_info() -> SecurityDescriptor {
    let mut dacl = Acl::new();
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_system(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_administrators(),
        super::acl::ACCESS_ALL,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_interactive(),
        super::acl::ACCESS_READ | super::acl::ACCESS_WRITE,
    ));
    dacl.insert_ace_canonical(Ace::allow(
        crate::security::sid::sid_builtin_users(),
        super::acl::ACCESS_READ,
    ));
    let mut sd = SecurityDescriptor::new().with_dacl(dacl);
    sd.owner = Some(crate::security::sid::sid_builtin_system());
    sd.group = Some(crate::security::sid::sid_builtin_administrators());
    sd
}

/// Descriptor for a new child: inherit the parent DACL/group when present,
/// otherwise use the normal new-file descriptor.
pub fn child_descriptor(
    parent: Option<&[u8]>,
    token: &Token,
) -> SecurityDescriptor {
    if let Some(bytes) = parent {
        if let Some(mut sd) = super::acl::deserialize_security_descriptor(bytes) {
            sd.owner = Some(token.sid);
            return sd;
        }
    }
    descriptor_for_token(token)
}

/// Check `access` against an on-disk descriptor. `None` means the entry has
/// no persisted descriptor (security_id == 0) and gets the safe default.
/// A malformed persisted descriptor fails closed.
pub fn vfs_access_check(token: &Token, descriptor: Option<&[u8]>, access: u32) -> bool {
    match descriptor {
        None => {
            let sd = default_vfs_descriptor();
            se_access_check(token, Some(&sd), access)
        }
        Some(bytes) => match super::acl::deserialize_security_descriptor(bytes) {
            Some(sd) => se_access_check(token, Some(&sd), access),
            None => false,
        },
    }
}

pub fn register_access_tests() {
    use crate::eventbus::{Event, EVENT_BUS, EVENT_POLICY_VIOLATION};
    use crate::security::sid::sid_world;
    use crate::security::token::Token;
    use core::sync::atomic::{AtomicU32, AtomicU64};

    static SEEN: AtomicU32 = AtomicU32::new(0);
    static LAST_ACCESS: AtomicU64 = AtomicU64::new(0);
    static LAST_HASH: AtomicU64 = AtomicU64::new(0);
    static LAST_SESSION: AtomicU32 = AtomicU32::new(0);
    static TARGET_HASH: AtomicU64 = AtomicU64::new(0);

    fn capture(e: &Event) {
        // Only count this test's event: other audit records may be queued.
        if e.event_type == EVENT_POLICY_VIOLATION
            && e.data1 == TARGET_HASH.load(Ordering::SeqCst)
        {
            SEEN.fetch_add(1, Ordering::SeqCst);
            LAST_ACCESS.store(e.data0, Ordering::SeqCst);
            LAST_HASH.store(e.data1, Ordering::SeqCst);
            LAST_SESSION.store(e.device_id, Ordering::SeqCst);
        }
    }

    fn fnv(path: &str) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for b in path.as_bytes() {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    crate::test_case!("vfs_denied_emits_policy_event", {
        let mut token = Token::new(sid_world(), false);
        token.session_id = 7;
        SEEN.store(0, Ordering::SeqCst);
        TARGET_HASH.store(fnv("C:\\Secret.TXT"), Ordering::SeqCst);
        // Drain any backlog so a full/queued boot event cannot make the push
        // fail before the assertion.
        let _ = EVENT_BUS.dispatch_pending();
        crate::test_true!(
            EVENT_BUS
                .register_handler(EVENT_POLICY_VIOLATION, capture, "audit-test")
                .is_ok()
        );
        audit_vfs_denied(&token, super::acl::ACCESS_WRITE, "C:\\Secret.TXT");
        crate::test_true!(EVENT_BUS.dispatch_pending() >= 1);
        crate::test_true!(EVENT_BUS.unregister_handler(capture));

        crate::test_eq!(SEEN.load(Ordering::SeqCst), 1);
        crate::test_eq!(LAST_ACCESS.load(Ordering::SeqCst), super::acl::ACCESS_WRITE as u64);
        crate::test_eq!(LAST_HASH.load(Ordering::SeqCst), fnv("C:\\Secret.TXT"));
        crate::test_eq!(LAST_SESSION.load(Ordering::SeqCst), 7);
    });

    crate::test_case!("vfs_denied_audit_does_not_change_decision", {
        // Auditing is advisory: a denied check still returns false and an
        // allowed one still returns true.
        let admin = Token::new(sid_world(), true);
        crate::test_true!(se_access_check_inner(
            &admin,
            Some(&default_vfs_descriptor()),
            super::acl::ACCESS_WRITE,
        ));
        let user = Token::new(sid_world(), false);
        let mut dacl = Acl::new();
        dacl.insert_ace_canonical(Ace::allow(sid_world(), super::acl::ACCESS_READ));
        let sd = SecurityDescriptor::new().with_dacl(dacl);
        crate::test_true!(se_access_check_inner(&user, Some(&sd), super::acl::ACCESS_READ));
        crate::test_false!(se_access_check_inner(&user, Some(&sd), super::acl::ACCESS_WRITE));
    });

    crate::test_case!("new_directory_descriptor_is_traversable_by_users", {
        let admin = Token::new(crate::security::sid::sid_builtin_administrators(), true);
        let user = Token::new(crate::security::sid::sid_builtin_users(), false);
        let sd = descriptor_for_directory_token(&admin);
        crate::test_true!(se_access_check_inner(
            &user,
            Some(&sd),
            super::acl::ACCESS_READ | super::acl::ACCESS_EXECUTE
        ));
        crate::test_false!(se_access_check_inner(
            &user,
            Some(&sd),
            super::acl::ACCESS_WRITE
        ));
        crate::test_false!(se_access_check_inner(
            &user,
            Some(&sd),
            super::acl::ACCESS_DELETE
        ));
    });

    crate::test_case!("default_file_modes_by_extension", {
        crate::test_eq!(default_mode_for_extension("nxe"), Some(0o755));
        crate::test_eq!(default_mode_for_extension("txt"), Some(0o644));
        crate::test_eq!(default_mode_for_extension("toml"), Some(0o644));
        crate::test_eq!(default_mode_for_extension("bin"), None);
        crate::test_eq!(default_mode_for_extension(""), None);
    });

    crate::test_case!("descriptor_for_mode_enforces_bits", {
        use crate::security::sid::{sid_builtin_guest, sid_builtin_user};
        let owner = Token::new(sid_builtin_user(), false);
        let guest = Token::new(sid_builtin_guest(), false);

        let text = descriptor_for_mode(&owner, 0o644);
        crate::test_true!(se_access_check_inner(
            &owner, Some(&text), super::acl::ACCESS_READ | super::acl::ACCESS_WRITE
        ));
        crate::test_true!(se_access_check_inner(
            &owner, Some(&text), super::acl::ACCESS_DELETE
        ));
        crate::test_false!(se_access_check_inner(
            &owner, Some(&text), super::acl::ACCESS_EXECUTE
        ));
        // Everyone: read only.
        crate::test_true!(se_access_check_inner(
            &guest, Some(&text), super::acl::ACCESS_READ
        ));
        crate::test_false!(se_access_check_inner(
            &guest, Some(&text), super::acl::ACCESS_WRITE
        ));

        let exe = descriptor_for_mode(&owner, 0o755);
        crate::test_true!(se_access_check_inner(
            &guest, Some(&exe), super::acl::ACCESS_READ | super::acl::ACCESS_EXECUTE
        ));
        crate::test_false!(se_access_check_inner(
            &guest, Some(&exe), super::acl::ACCESS_WRITE
        ));
    });
}
