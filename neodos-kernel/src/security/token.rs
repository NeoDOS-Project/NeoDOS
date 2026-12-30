use crate::security::sid::{
    sid_builtin_administrator, sid_builtin_administrators, sid_builtin_system,
    sid_builtin_user, sid_builtin_users, sid_interactive, Sid,
};
use crate::security::sam::SamEntry;
use alloc::vec::Vec;

// ── Privilege flags ─────────────────────────────────────────────────

#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_CREATE_TOKEN_PRIVILEGE: u64 = 1 << 0;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_TCB_PRIVILEGE: u64 = 1 << 1;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_LOAD_DRIVER_PRIVILEGE: u64 = 1 << 2;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_SHUTDOWN_PRIVILEGE: u64 = 1 << 3;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_DEBUG_PRIVILEGE: u64 = 1 << 4;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_SYSTEM_ENVIRONMENT_PRIVILEGE: u64 = 1 << 5;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_CHANGE_NOTIFY_PRIVILEGE: u64 = 1 << 6;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_BACKUP_PRIVILEGE: u64 = 1 << 7;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_RESTORE_PRIVILEGE: u64 = 1 << 8;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_TAKE_OWNERSHIP_PRIVILEGE: u64 = 1 << 9;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_INCREASE_QUOTA_PRIVILEGE: u64 = 1 << 10;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_MANAGE_VOLUME_PRIVILEGE: u64 = 1 << 11;
/// Impersonate another user's session (e.g. a trusted logon service opening a
/// session it does not own). Granted to administrators/SYSTEM by default.
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_IMPERSONATE_PRIVILEGE: u64 = 1 << 12;

#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_ADMIN_PRIVILEGES: u64 = 0xFFFF;
#[allow(dead_code)] // reserved for privilege enforcement (#56)
pub const SE_USER_PRIVILEGES: u64 = SE_CHANGE_NOTIFY_PRIVILEGE;

/// True when `caller` may impersonate a session owned by `owner_pid`
/// (`caller_pid` is the current process).  The privilege is evaluated on the
/// CALLER token, never on the target session's token (#936).
pub fn token_may_impersonate_session(
    caller: &Token,
    caller_pid: u32,
    owner_pid: u32,
) -> bool {
    if !crate::security::session::token_session_valid(caller) {
        return false;
    }
    caller.is_admin_token()
        || caller_pid == owner_pid
        || (caller.privileges & SE_IMPERSONATE_PRIVILEGE) != 0
}

// ── Integrity levels (NT Mandatory Integrity Control) ───────────────

/// NT Mandatory Integrity Control (MIC) level. Higher levels may write to
/// lower or equal levels; a lower-integrity token cannot write up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum IntegrityLevel {
    Untrusted = 0,
    Low = 1,
    Medium = 2,
    High = 3,
    System = 4,
}

impl IntegrityLevel {
    pub fn to_str(self) -> &'static str {
        match self {
            IntegrityLevel::Untrusted => "UNTRUSTED",
            IntegrityLevel::Low => "LOW",
            IntegrityLevel::Medium => "MEDIUM",
            IntegrityLevel::High => "HIGH",
            IntegrityLevel::System => "SYSTEM",
        }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(IntegrityLevel::Untrusted),
            1 => Some(IntegrityLevel::Low),
            2 => Some(IntegrityLevel::Medium),
            3 => Some(IntegrityLevel::High),
            4 => Some(IntegrityLevel::System),
            _ => None,
        }
    }
}

/// Monotonic system timestamp (TSC ticks) used for `Token::creation_time`.
fn token_timestamp() -> u64 {
    // SAFETY: `rdtsc` is a baseline, side-effect-free x86_64 instruction; the
    // kernel always runs on x86_64.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

// ── Token ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub sid: Sid,
    pub is_admin: bool,
    pub groups: Vec<Sid>,
    pub privileges: u64,
    pub session_id: u32,
    /// Monotonic session-lifetime generation (0 = unbound legacy/SYSTEM
    /// sessions 0/1). Bound tokens are valid only while the session slot
    /// atomically publishes this exact generation and Active state.
    pub session_generation: u64,
    /// Mandatory Integrity Control level (admin = System, user = Medium).
    pub integrity_level: IntegrityLevel,
    /// System timestamp (TSC ticks) at token creation.
    pub creation_time: u64,
}

impl Token {
    /// Integrity level implied by a token's admin flag (NT convention:
    /// administrators run at System, standard users at Medium).
    fn default_integrity(is_admin: bool) -> IntegrityLevel {
        if is_admin { IntegrityLevel::System } else { IntegrityLevel::Medium }
    }

    pub fn new(sid: Sid, is_admin: bool) -> Self {
        Token {
            sid,
            is_admin,
            groups: Vec::new(),
            privileges: if is_admin { SE_ADMIN_PRIVILEGES } else { SE_USER_PRIVILEGES },
            session_id: 0,
            session_generation: 0,
            integrity_level: Self::default_integrity(is_admin),
            creation_time: token_timestamp(),
        }
    }

    pub fn new_full(sid: Sid, is_admin: bool, groups: Vec<Sid>, privileges: u64, session_id: u32) -> Self {
        Token {
            sid,
            is_admin,
            groups,
            privileges,
            session_id,
            session_generation: 0,
            integrity_level: Self::default_integrity(is_admin),
            creation_time: token_timestamp(),
        }
    }

    /// Built-in Administrator account (`-500`) with Users/Administrators.
    pub fn new_admin() -> Self {
        Token {
            sid: sid_builtin_administrator(),
            is_admin: true,
            groups: alloc::vec![sid_builtin_users(), sid_builtin_administrators()],
            privileges: SE_ADMIN_PRIVILEGES,
            session_id: 0,
            session_generation: 0,
            integrity_level: IntegrityLevel::System,
            creation_time: token_timestamp(),
        }
    }

    /// Kernel/SYSTEM identity (`S-1-5-18`).
    pub fn new_system() -> Self {
        Token {
            sid: sid_builtin_system(),
            is_admin: true,
            groups: alloc::vec![sid_builtin_users(), sid_builtin_administrators()],
            privileges: SE_ADMIN_PRIVILEGES,
            session_id: 0,
            session_generation: 0,
            integrity_level: IntegrityLevel::System,
            creation_time: token_timestamp(),
        }
    }

    /// Ordinary user token, with the Users and Interactive groups populated.
    pub fn new_user() -> Self {
        Token {
            sid: sid_builtin_user(),
            is_admin: false,
            groups: alloc::vec![sid_builtin_users(), sid_interactive()],
            privileges: SE_USER_PRIVILEGES,
            session_id: 1,
            session_generation: 0,
            integrity_level: IntegrityLevel::Medium,
            creation_time: token_timestamp(),
        }
    }

    /// Build a token from a SAM account. `session_id` is assigned by the
    /// session/logon layer; interactive sessions carry the `Interactive`
    /// group (`S-1-5-4`) so DACLs can target logged-on users explicitly.
    pub fn from_sam(entry: &SamEntry, session_id: u32) -> Self {
        let is_admin = entry.is_admin();
        let mut groups = if is_admin {
            alloc::vec![sid_builtin_users(), sid_builtin_administrators()]
        } else {
            alloc::vec![sid_builtin_users()]
        };
        if session_id != 0 {
            groups.push(sid_interactive());
        }
        Token {
            sid: entry.sid,
            is_admin,
            groups,
            privileges: if is_admin { SE_ADMIN_PRIVILEGES } else { SE_USER_PRIVILEGES },
            session_id,
            session_generation: 0,
            integrity_level: Self::default_integrity(is_admin),
            creation_time: token_timestamp(),
        }
    }

    /// Build a token bound to a concrete session lifetime generation.
    pub fn from_sam_bound(entry: &SamEntry, session_id: u32, session_generation: u64) -> Self {
        let mut token = Self::from_sam(entry, session_id);
        token.session_generation = session_generation;
        token
    }

    pub fn is_admin_token(&self) -> bool {
        self.is_admin
    }

    /// Admin authority is effective only while the token's session lifetime
    /// has not been revoked (logoff/destroy/lock/reused id).
    pub fn is_effective_admin(&self) -> bool {
        self.is_admin && crate::security::session::token_session_valid(self)
    }

    pub fn add_group(&mut self, group_sid: Sid) {
        if !self.groups.contains(&group_sid) {
            self.groups.push(group_sid);
        }
    }

    pub fn is_in_group(&self, group_sid: &Sid) -> bool {
        self.groups.contains(group_sid)
    }

    pub fn has_privilege(&self, privilege: u64) -> bool {
        self.privileges & privilege != 0
    }

    pub fn enable_privilege(&mut self, privilege: u64) {
        self.privileges |= privilege;
    }

    pub fn disable_privilege(&mut self, privilege: u64) {
        self.privileges &= !privilege;
    }

    pub fn integrity_level(&self) -> IntegrityLevel {
        self.integrity_level
    }

    pub fn set_integrity_level(&mut self, level: IntegrityLevel) {
        self.integrity_level = level;
    }

    /// Create a child token inheriting the parent's identity, groups, privileges
    /// and integrity level, with a fresh creation timestamp.
    pub fn inherit_from(parent: &Token) -> Self {
        Token {
            sid: parent.sid,
            is_admin: parent.is_admin,
            groups: parent.groups.clone(),
            privileges: parent.privileges,
            session_id: parent.session_id,
            session_generation: parent.session_generation,
            integrity_level: parent.integrity_level,
            creation_time: token_timestamp(),
        }
    }
}
