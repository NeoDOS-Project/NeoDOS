//! Login sessions (#37) and their token binding (#39).
//!
//! A session groups the processes that belong to one authenticated identity.
//! It is an Object Manager object (`ObType::Session`, `\Session\{id}`) whose
//! lifetime owns the token: logging on authenticates against SAM and binds the
//! issued token, logging off drops it and invalidates every token already
//! handed to the session's processes.
//!
//! The manager lives in `security/` (not `syscall/`) so the access check can
//! validate the token's session without depending on the syscall layer.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::security::sam::SamError;
use crate::security::SAM_DB;
use crate::security::sid::Sid;
use crate::security::token::Token;

/// Maximum number of concurrent login sessions. Session ids are slot indexes
/// (`1..=MAX_SESSIONS`) so validity can be tracked in lock-free bitmaps that
/// the access check can consult from any context, including IRQs.
pub const MAX_SESSIONS: usize = 16;
/// First usable session id. Id 1 is the legacy phase-1 interactive token
/// (`Token::new_user()`), which has no registered session, so real sessions
/// start at 2 and can never collide with it.
pub const SESSION_ID_MIN: u32 = 2;

/// Bit `id` is set while `\Session\{id}` exists.
static SESSION_REGISTERED: AtomicU64 = AtomicU64::new(0);
/// Bit `id` is set while the session is `Active` (token usable).
static SESSION_ACTIVE: AtomicU64 = AtomicU64::new(0);

/// Lock-free authoritative lifetime record per slot, packed as
/// `(generation << 1) | active`. Readers load once with Acquire; writers
/// publish state+generation in one Release store. Generation 0/inactive means
/// no bound token can be valid for that slot.
static SESSION_SLOT_STATE: [AtomicU64; MAX_SESSIONS + 1] =
    [const { AtomicU64::new(0) }; MAX_SESSIONS + 1];
/// Monotonic lifetime generation source (never reused across destroy/rebind).
static NEXT_SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);

fn alloc_session_generation() -> Option<u64> {
    // Keep generation in 1..=(u64::MAX >> 1) so `gen << 1 | active` fits.
    NEXT_SESSION_GENERATION
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |g| {
            if g == 0 || g >= (u64::MAX >> 1) { None } else { Some(g + 1) }
        })
        .ok()
        .map(|g| g.max(1))
}

fn publish_slot(id: u32, generation: u64, active: bool) {
    if id as usize <= MAX_SESSIONS && generation <= (u64::MAX >> 1) {
        let v = (generation << 1) | u64::from(active);
        SESSION_SLOT_STATE[id as usize].store(v, Ordering::Release);
    }
}

fn clear_slot(id: u32) {
    if id as usize <= MAX_SESSIONS {
        SESSION_SLOT_STATE[id as usize].store(0, Ordering::Release);
    }
}

fn bit(id: u32) -> u64 {
    1u64 << id
}

/// Session state machine documented in `docs/design/users-security-design.md`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Active = 0,
    Locked = 1,
    Disconnected = 2,
    LoggedOff = 3,
}

impl SessionState {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Active),
            1 => Some(Self::Locked),
            2 => Some(Self::Disconnected),
            3 => Some(Self::LoggedOff),
            _ => None,
        }
    }
}

/// One login session.
#[derive(Clone, Debug)]
pub struct Session {
    pub id: u32,
    /// Stable lifetime generation for this session incarnation/logon.
    pub generation: u64,
    /// Object Manager id of the backing `ObType::Session` object.
    pub ob_id: u64,
    pub state: SessionState,
    pub vt_num: u8,
    /// Process that created the session (capability to spawn into it without
    /// `SE_IMPERSONATE_PRIVILEGE`).
    pub owner_pid: u32,
    pub username: String,
    pub user_sid: Option<Sid>,
    /// Token bound by the last successful logon. Dropped on logoff.
    pub token: Option<Token>,
    /// Monotonic logon sequence (0 until the first logon).
    pub login_tick: u64,
    /// Monotonic state-transition counter used to reject stale unlock
    /// authentications that raced with a subsequent lock.
    pub state_epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    NotFound,
    AlreadyExists,
    AlreadyActive,
    NotActive,
    AccessDenied,
    Auth(SamError),
}

/// Session table. Kept small and fixed-purpose; one entry per live session.
pub struct SessionManager {
    sessions: Vec<Session>,
    logons: u64,
}

impl SessionManager {
    pub const fn new() -> Self {
        SessionManager {
            sessions: Vec::new(),
            logons: 0,
        }
    }

    /// First free slot id (1..=MAX_SESSIONS), if any.
    pub fn next_free_id(&self) -> Option<u32> {
        let used = SESSION_REGISTERED.load(Ordering::Relaxed);
        (SESSION_ID_MIN..=MAX_SESSIONS as u32)
            .find(|id| used & bit(*id) == 0 && self.get(*id).is_none())
    }

    pub fn get(&self, id: u32) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    pub fn find_by_ob(&self, ob_id: u64) -> Option<&Session> {
        self.sessions.iter().find(|s| s.ob_id == ob_id)
    }

    /// Register a freshly created session object. `requested_id == None` picks
    /// the next free id.
    pub fn register(
        &mut self,
        requested_id: Option<u32>,
        ob_id: u64,
        vt_num: u8,
        owner_pid: u32,
    ) -> Result<u32, SessionError> {
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(SessionError::AlreadyExists);
        }
        let id = match requested_id {
            Some(id) if id < SESSION_ID_MIN || id as usize > MAX_SESSIONS => {
                return Err(SessionError::AlreadyExists)
            }
            Some(id) => {
                if self.get(id).is_some() || SESSION_REGISTERED.load(Ordering::Relaxed) & bit(id) != 0 {
                    return Err(SessionError::AlreadyExists);
                }
                id
            }
            None => {
                let used = SESSION_REGISTERED.load(Ordering::Relaxed);
                (SESSION_ID_MIN..=MAX_SESSIONS as u32)
                    .find(|id| used & bit(*id) == 0 && self.get(*id).is_none())
                    .ok_or(SessionError::AlreadyExists)?
            }
        };
        let generation = alloc_session_generation().ok_or(SessionError::AlreadyExists)?;
        SESSION_REGISTERED.fetch_or(bit(id), Ordering::Release);
        publish_slot(id, generation, false);
        self.sessions.push(Session {
            id,
            generation,
            ob_id,
            state: SessionState::LoggedOff,
            vt_num,
            owner_pid,
            username: String::new(),
            user_sid: None,
            token: None,
            login_tick: 0,
            state_epoch: 0,
        });
        Ok(id)
    }

    fn bind_index(&mut self, idx: usize, entry: &crate::security::sam::SamEntry) -> Result<Token, SessionError> {
        let logons = self.logons + 1;
        if self.sessions[idx].state != SessionState::LoggedOff {
            return Err(SessionError::AlreadyActive);
        }
        let id = self.sessions[idx].id;
        let generation = alloc_session_generation().ok_or(SessionError::AlreadyExists)?;
        let token = Token::from_sam_bound(entry, id, generation);
        {
            let session = &mut self.sessions[idx];
            session.generation = generation;
            session.state = SessionState::Active;
            session.username = entry.username.clone();
            session.user_sid = Some(entry.sid);
            session.login_tick = logons;
            session.token = Some(token.clone());
            session.state_epoch = session.state_epoch.wrapping_add(1);
        }
        self.logons = logons;
        SESSION_ACTIVE.fetch_or(bit(id), Ordering::Release);
        publish_slot(id, generation, true);
        Ok(token)
    }

    /// Bind an authenticated entry to the session with a fresh lifetime
    /// generation; old tokens from any earlier logon/rebind never match again.
    pub fn bind(&mut self, id: u32, entry: &crate::security::sam::SamEntry) -> Result<Token, SessionError> {
        let idx = self.sessions.iter().position(|s| s.id == id).ok_or(SessionError::NotFound)?;
        self.bind_index(idx, entry)
    }

    /// Bind only if the session still belongs to the exact backing object and
    /// lifetime generation observed before authentication. Prevents a logon
    /// racing with destroy/recreate of the same numeric session id from
    /// binding the new incarnation.
    pub fn bind_for_ob(
        &mut self,
        ob_id: u64,
        id: u32,
        generation: u64,
        entry: &crate::security::sam::SamEntry,
    ) -> Result<Token, SessionError> {
        let idx = self.sessions.iter().position(|s| {
            s.ob_id == ob_id && s.id == id && s.generation == generation
        }).ok_or(SessionError::NotFound)?;
        self.bind_index(idx, entry)
    }

    fn authorize_control(&self, idx: usize, token: &Token, pid: u32) -> Result<(), SessionError> {
        let s = &self.sessions[idx];
        if !token_session_valid(token) {
            return Err(SessionError::AccessDenied);
        }
        if token.is_admin_token() {
            return Ok(());
        }
        if token.session_id == s.id
            && s.state == SessionState::Active
            && token.session_generation == s.generation
        {
            return Ok(());
        }
        if s.owner_pid == pid {
            return Ok(());
        }
        Err(SessionError::AccessDenied)
    }

    fn find_exact_index(&self, ob_id: u64, id: u32, generation: u64) -> Result<usize, SessionError> {
        self.sessions.iter().position(|s| {
            s.ob_id == ob_id && s.id == id && s.generation == generation
        }).ok_or(SessionError::NotFound)
    }

    /// Atomically authorize and lock the exact session incarnation.
    pub fn lock_for_caller(
        &mut self,
        ob_id: u64,
        id: u32,
        generation: u64,
        token: &Token,
        pid: u32,
    ) -> Result<(), SessionError> {
        let idx = self.find_exact_index(ob_id, id, generation)?;
        self.authorize_control(idx, token, pid)?;
        let session = &mut self.sessions[idx];
        if session.state == SessionState::LoggedOff {
            return Err(SessionError::NotActive);
        }
        session.state = SessionState::Locked;
        session.state_epoch = session.state_epoch.wrapping_add(1);
        SESSION_ACTIVE.fetch_and(!bit(id), Ordering::Release);
        publish_slot(id, session.generation, false);
        Ok(())
    }

    /// Atomically authorize and log off the exact session incarnation.
    pub fn logoff_for_caller(
        &mut self,
        ob_id: u64,
        id: u32,
        generation: u64,
        token: &Token,
        pid: u32,
    ) -> Result<(), SessionError> {
        let idx = self.find_exact_index(ob_id, id, generation)?;
        self.authorize_control(idx, token, pid)?;
        let new_generation = alloc_session_generation().ok_or(SessionError::AlreadyExists)?;
        let session = &mut self.sessions[idx];
        session.generation = new_generation;
        session.state = SessionState::LoggedOff;
        session.token = None;
        session.user_sid = None;
        session.login_tick = 0;
        session.state_epoch = session.state_epoch.wrapping_add(1);
        SESSION_ACTIVE.fetch_and(!bit(id), Ordering::Release);
        publish_slot(id, new_generation, false);
        Ok(())
    }

    /// Apply an unlock after authentication succeeded outside the lock,
    /// revalidating the exact object/id/generation and identity.
    pub fn apply_unlock_for_ob(
        &mut self,
        ob_id: u64,
        id: u32,
        generation: u64,
        expected_epoch: u64,
        username: &str,
    ) -> Result<(), SessionError> {
        let idx = self.find_exact_index(ob_id, id, generation)?;
        let session = &self.sessions[idx];
        if session.token.is_none()
            || session.state != SessionState::Locked
            || session.state_epoch != expected_epoch
            || session.username != username
        {
            return Err(SessionError::NotActive);
        }
        let session = &mut self.sessions[idx];
        session.state = SessionState::Active;
        session.state_epoch = session.state_epoch.wrapping_add(1);
        SESSION_ACTIVE.fetch_or(bit(id), Ordering::Release);
        publish_slot(id, session.generation, true);
        Ok(())
    }

    pub fn set_state(&mut self, id: u32, state: SessionState) -> Result<(), SessionError> {
        let session = self.get_mut(id).ok_or(SessionError::NotFound)?;
        if session.state == SessionState::LoggedOff && state != SessionState::LoggedOff {
            return Err(SessionError::NotActive);
        }
        session.state = state;
        session.state_epoch = session.state_epoch.wrapping_add(1);
        let generation = session.generation;
        if state == SessionState::Active {
            SESSION_ACTIVE.fetch_or(bit(id), Ordering::Release);
            publish_slot(id, generation, true);
        } else {
            SESSION_ACTIVE.fetch_and(!bit(id), Ordering::Release);
            publish_slot(id, generation, false);
        }
        Ok(())
    }

    /// Drop the bound token and invalidate every token already handed out for
    /// this session. The entry stays registered until the object is destroyed.
    pub fn logoff(&mut self, id: u32) -> Result<(), SessionError> {
        let generation = alloc_session_generation().ok_or(SessionError::AlreadyExists)?;
        let session = self.get_mut(id).ok_or(SessionError::NotFound)?;
        session.generation = generation;
        session.state = SessionState::LoggedOff;
        session.token = None;
        session.user_sid = None;
        session.login_tick = 0;
        SESSION_ACTIVE.fetch_and(!bit(id), Ordering::Release);
        publish_slot(id, generation, false);
        Ok(())
    }

    pub fn remove_by_ob(&mut self, ob_id: u64) -> bool {
        if let Some(idx) = self.sessions.iter().position(|s| s.ob_id == ob_id) {
            let id = self.sessions[idx].id;
            clear_slot(id);
            self.sessions.remove(idx);
            SESSION_ACTIVE.fetch_and(!bit(id), Ordering::Release);
            SESSION_REGISTERED.fetch_and(!bit(id), Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Check a token against the authoritative lifetime record.
    pub fn allows_token(&self, token: &Token) -> bool {
        allows_token(token)
    }

    pub fn lifetime_for_ob(&self, ob_id: u64) -> Option<(u32, u64)> {
        self.find_by_ob(ob_id).map(|s| (s.id, s.generation))
    }
}

/// Authenticate `username`/`password` and bind the issued token to `session_id`.
pub fn logon(session_id: u32, username: &str, password: &[u8]) -> Result<Token, SessionError> {
    let entry = {
        let mut db = SAM_DB.lock();
        db.ensure_default_credentials();
        db.authenticate(username, password)
            .map_err(SessionError::Auth)?
            .clone()
    };
    crate::security::SESSIONS.lock().bind(session_id, &entry)
}

/// Authenticate and bind only the exact backing session object/incarnation.
pub fn logon_for_ob(
    ob_id: u64,
    session_id: u32,
    generation: u64,
    username: &str,
    password: &[u8],
) -> Result<Token, SessionError> {
    let entry = {
        let mut db = SAM_DB.lock();
        db.ensure_default_credentials();
        db.authenticate(username, password)
            .map_err(SessionError::Auth)?
            .clone()
    };
    crate::security::SESSIONS
        .lock()
        .bind_for_ob(ob_id, session_id, generation, &entry)
}

/// Lock-free token validity bound to the exact session lifetime generation.
/// Generation 0 is accepted only for legacy unbound SYSTEM/session 0 and
/// legacy session 1; bound tokens require the slot to be Active with the exact
/// generation currently published. Destroyed, logged-off, locked or reused
/// slots never revalidate an older token.
pub fn allows_token(token: &Token) -> bool {
    if token.session_generation == 0 {
        return token.session_id <= 1;
    }
    let id = token.session_id;
    if id < SESSION_ID_MIN || id as usize > MAX_SESSIONS {
        return false;
    }
    let rec = SESSION_SLOT_STATE[id as usize].load(Ordering::Acquire);
    let active = rec & 1 != 0;
    let generation = rec >> 1;
    active && generation != 0 && generation == token.session_generation
}

/// True when the token's session lifetime is still the active incarnation.
pub fn token_session_valid(token: &Token) -> bool {
    allows_token(token)
}

/// Unlock a locked session by re-authenticating its user. The bound token is
/// kept; only the `Active` bit is restored.
pub fn unlock(session_id: u32, password: &[u8]) -> Result<(), SessionError> {
    let (username, generation, epoch) = {
        let mgr = crate::security::SESSIONS.lock();
        let session = mgr.get(session_id).ok_or(SessionError::NotFound)?;
        if session.token.is_none() || session.state != SessionState::Locked {
            return Err(SessionError::NotActive);
        }
        (session.username.clone(), session.generation, session.state_epoch)
    };
    if username.is_empty() {
        return Err(SessionError::NotActive);
    }
    {
        let mut db = SAM_DB.lock();
        db.ensure_default_credentials();
        db.authenticate(&username, password)
            .map_err(SessionError::Auth)?;
    }
    // Revalidate that the exact same session incarnation is still Locked
    // after releasing the lock for authentication.
    let mut mgr = crate::security::SESSIONS.lock();
    let session = mgr.get(session_id).ok_or(SessionError::NotFound)?;
    if session.generation != generation
        || session.state != SessionState::Locked
        || session.state_epoch != epoch
        || session.username != username
        || session.token.is_none()
    {
        return Err(SessionError::NotActive);
    }
    mgr.set_state(session_id, SessionState::Active)
}

/// Resolve an Ob handle to `(session_id, lifetime_generation)`.
pub fn lifetime_for_ob(ob_id: u64) -> Option<(u32, u64)> {
    crate::security::SESSIONS.lock().lifetime_for_ob(ob_id)
}

/// Atomically authorize + lock the exact session incarnation.
pub fn lock_for_caller(
    ob_id: u64,
    id: u32,
    generation: u64,
    token: &Token,
    pid: u32,
) -> Result<(), SessionError> {
    crate::security::SESSIONS
        .lock()
        .lock_for_caller(ob_id, id, generation, token, pid)
}

/// Atomically authorize + log off the exact session incarnation.
pub fn logoff_for_caller(
    ob_id: u64,
    id: u32,
    generation: u64,
    token: &Token,
    pid: u32,
) -> Result<(), SessionError> {
    crate::security::SESSIONS
        .lock()
        .logoff_for_caller(ob_id, id, generation, token, pid)
}

/// Unlock the exact backing session object/incarnation after re-authenticating
/// its current identity. Authentication is performed outside the session lock;
/// the incarnation and Locked state are revalidated before publishing Active.
pub fn unlock_for_ob(
    ob_id: u64,
    id: u32,
    generation: u64,
    password: &[u8],
) -> Result<(), SessionError> {
    let (username, epoch) = {
        let mgr = crate::security::SESSIONS.lock();
        let idx = mgr
            .sessions
            .iter()
            .position(|s| s.ob_id == ob_id && s.id == id && s.generation == generation)
            .ok_or(SessionError::NotFound)?;
        let s = &mgr.sessions[idx];
        if s.token.is_none() || s.state != SessionState::Locked {
            return Err(SessionError::NotActive);
        }
        (s.username.clone(), s.state_epoch)
    };
    if username.is_empty() {
        return Err(SessionError::NotActive);
    }
    {
        let mut db = SAM_DB.lock();
        db.ensure_default_credentials();
        db.authenticate(&username, password)
            .map_err(SessionError::Auth)?;
    }
    crate::security::SESSIONS
        .lock()
        .apply_unlock_for_ob(ob_id, id, generation, epoch, &username)
}

/// Cleanup hook for `\Session\{id}` object destruction.
pub fn destroy_session(ob_id: u64) {
    crate::security::SESSIONS.lock().remove_by_ob(ob_id);
}

pub fn register_session_tests() {
    use crate::{test_eq, test_false, test_ne, test_true};
    use crate::test_case;

    test_case!("sam_password_verification", {
        let mut db = crate::security::sam::SamDatabase::new();
        let mut entry = crate::security::sam::SamEntry::new(
            "amartinper",
            crate::security::sid::sid_builtin_account(1001),
            false,
        );
        // No password set: only the empty password authenticates.
        test_true!(entry.verify_password(b""));
        test_false!(entry.verify_password(b"neodos"));

        entry.set_password(b"neodos");
        test_true!(entry.has_password());
        test_false!(entry.password_hash == [0u8; 32]);
        test_true!(entry.verify_password(b"neodos"));
        test_false!(entry.verify_password(b""));
        test_false!(entry.verify_password(b"neodos2"));

        db.add_user(entry).unwrap();
        test_true!(db.authenticate("AMARTINPER", b"neodos").is_ok());
        test_eq!(
            db.authenticate("amartinper", b"bad").err(),
            Some(SamError::BadPassword)
        );
        test_eq!(
            db.authenticate("missing", b"x").err(),
            Some(SamError::EntryNotFound)
        );
    });

    test_case!("session_lifecycle_binds_token", {
        let mut mgr = SessionManager::new();
        let id = mgr.register(None, 900, 0, 0).unwrap();
        test_eq!(mgr.get(id).unwrap().state, SessionState::LoggedOff);

        let entry = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let token = mgr.bind(id, &entry).unwrap();
        test_eq!(token.session_id, id);
        test_true!(mgr.allows_token(&token));
        test_eq!(mgr.get(id).unwrap().state, SessionState::Active);

        mgr.logoff(id).unwrap();
        test_false!(mgr.allows_token(&token));
        // Unlock is only valid for a locked session with a live token.
        test_eq!(mgr.set_state(id, SessionState::Locked), Err(SessionError::NotActive));
        test_eq!(mgr.get(id).unwrap().state, SessionState::LoggedOff);
        test_true!(mgr.get(id).unwrap().token.is_none());

        test_true!(mgr.remove_by_ob(900));
        test_true!(mgr.get(id).is_none());
    });

    test_case!("session_logon_authenticates_sam", {
        let id = crate::security::SESSIONS
            .lock()
            .register(None, 901, 0, 0)
            .unwrap();
        // Bind through the production path: SAM lookup + token issuance.
        let token = logon(id, "NeoDOS", b"").unwrap();
        test_eq!(token.session_id, id);
        test_false!(token.is_admin_token());

        let admin = logon(id, "Administrator", b"neodos");
        test_eq!(
            admin,
            Err(SessionError::AlreadyActive)
        );

        crate::security::SESSIONS.lock().logoff(id).unwrap();
        test_eq!(
            logon(id, "NeoDOS", b"wrong"),
            Err(SessionError::Auth(SamError::BadPassword))
        );
        test_eq!(
            logon(id, "amartinper", b"neodos").map(|t| (t.sid, t.is_admin_token())),
            Ok((crate::security::sid::sid_builtin_account(1001), false))
        );
        crate::security::SESSIONS.lock().remove_by_ob(901);
    });

    test_case!("session_unlock_requires_password", {
        let id = crate::security::SESSIONS
            .lock()
            .register(None, 903, 0, 0)
            .unwrap();
        let token = logon(id, "amartinper", b"neodos").unwrap();
        crate::security::SESSIONS
            .lock()
            .set_state(id, SessionState::Locked)
            .unwrap();
        test_false!(token_session_valid(&token));

        test_eq!(
            unlock(id, b"bad").err(),
            Some(SessionError::Auth(SamError::BadPassword))
        );
        test_true!(unlock(id, b"neodos").is_ok());
        test_true!(token_session_valid(&token));

        crate::security::SESSIONS.lock().logoff(id).unwrap();
        test_eq!(unlock(id, b"neodos").err(), Some(SessionError::NotActive));
        crate::security::SESSIONS.lock().remove_by_ob(903);
    });

    test_case!("session_logoff_denies_access", {
        use crate::security::acl::ACCESS_READ;
        use crate::security::access::se_access_check;

        let id = crate::security::SESSIONS
            .lock()
            .register(None, 902, 0, 0)
            .unwrap();
        let entry = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let token = crate::security::SESSIONS.lock().bind(id, &entry).unwrap();
        crate::security::SESSIONS.lock().logoff(id).unwrap();

        // A NULL descriptor would otherwise grant access; a logged-off session
        // must deny before the descriptor is consulted.
        test_false!(se_access_check(&token, None, ACCESS_READ));
        crate::security::SESSIONS.lock().remove_by_ob(902);
    });


    test_case!("session_generation_id_reuse_and_stale_admin", {
        let mut mgr = SessionManager::new();
        let id = mgr.register(None, 910, 0, 0).unwrap();
        let admin = {
            let db = SAM_DB.lock();
            db.find_by_username("Administrator").unwrap().clone()
        };
        let token1 = mgr.bind(id, &admin).unwrap();
        test_true!(token1.is_admin_token());
        test_true!(token1.is_effective_admin());
        test_true!(mgr.allows_token(&token1));

        // Destroy the object and reuse the exact same numeric id: the old
        // admin token must never regain authority in the new incarnation.
        test_true!(mgr.remove_by_ob(910));
        test_false!(mgr.allows_token(&token1));
        test_false!(token1.is_effective_admin());
        let id2 = mgr.register(Some(id), 911, 0, 0).unwrap();
        test_eq!(id2, id);
        test_false!(mgr.allows_token(&token1));
        let token2 = mgr.bind(id2, &admin).unwrap();
        test_eq!(token2.session_id, id);
        test_ne!(token1.session_generation, token2.session_generation);
        test_true!(mgr.allows_token(&token2));
        test_false!(mgr.allows_token(&token1));
        test_false!(token1.is_effective_admin());
        test_true!(token2.is_effective_admin());

        // Logoff and rebind advance the generation again; stale token2 dies.
        mgr.logoff(id2).unwrap();
        test_false!(mgr.allows_token(&token2));
        test_false!(token2.is_effective_admin());
        let token3 = mgr.bind(id2, &admin).unwrap();
        test_ne!(token2.session_generation, token3.session_generation);
        test_true!(mgr.allows_token(&token3));
        test_false!(mgr.allows_token(&token2));

        // Inherited child tokens keep the same lifetime and are revoked with it.
        let inherited = Token::inherit_from(&token3);
        test_true!(mgr.allows_token(&inherited));
        mgr.remove_by_ob(911);
        test_false!(mgr.allows_token(&inherited));
        test_false!(mgr.allows_token(&token3));
    });

    test_case!("legacy_system_and_session_one_tokens_remain_valid", {
        let system = Token::new_system();
        test_true!(allows_token(&system));
        test_true!(system.is_effective_admin());
        let admin = Token::new_admin();
        test_true!(allows_token(&admin));
        let user = Token::new_user();
        test_true!(allows_token(&user));
        // A token claiming a generation without a live slot is rejected.
        let mut forged = Token::new_user();
        forged.session_id = 5;
        forged.session_generation = 12345;
        test_false!(allows_token(&forged));
        test_false!(forged.is_effective_admin());
        let mut forged_system = Token::new_system();
        forged_system.session_generation = 7;
        test_false!(allows_token(&forged_system));
    });

    test_case!("session_exact_incarnation_guards_stale_operations", {
        let mut mgr = SessionManager::new();
        let admin = {
            let db = SAM_DB.lock();
            db.find_by_username("Administrator").unwrap().clone()
        };
        let css = {
            let db = SAM_DB.lock();
            db.find_by_username("NeoDOS").unwrap().clone()
        };
        let id = mgr.register(None, 9200, 0, 7).unwrap();
        let old_gen = mgr.get(id).unwrap().generation;
        let old_ob = 9200u64;
        let old_token = mgr.bind(id, &admin).unwrap();

        // Destroy and recreate the exact numeric id with a new object.
        test_true!(mgr.remove_by_ob(old_ob));
        let id2 = mgr.register(Some(id), 9201, 0, 9).unwrap();
        test_eq!(id2, id);
        test_false!(mgr.allows_token(&old_token));

        // A logon racing past authentication with the old incarnation must not
        // bind the new one.
        test_eq!(
            mgr.bind_for_ob(old_ob, id, old_gen, &css),
            Err(SessionError::NotFound)
        );
        test_eq!(mgr.get(id).unwrap().state, SessionState::LoggedOff);

        // Authorized operations bound to the old object/generation must leave
        // the new incarnation untouched even for a valid admin token.
        let new_token = mgr.bind_for_ob(9201, id, mgr.get(id).unwrap().generation, &admin).unwrap();
        test_eq!(
            mgr.lock_for_caller(old_ob, id, old_gen, &new_token, 9),
            Err(SessionError::NotFound)
        );
        test_eq!(
            mgr.logoff_for_caller(old_ob, id, old_gen, &new_token, 9),
            Err(SessionError::NotFound)
        );
        test_eq!(mgr.get(id).unwrap().state, SessionState::Active);
        test_true!(mgr.allows_token(&new_token));

        // Exact-instance lock works, and stale unlock cannot reactivate after
        // logoff + rebind.
        let current_gen = mgr.get(id).unwrap().generation;
        let old_epoch = mgr.get(id).unwrap().state_epoch;
        mgr.lock_for_caller(9201, id, current_gen, &new_token, 9).unwrap();
        test_eq!(mgr.get(id).unwrap().state, SessionState::Locked);
        // Locking revokes token authorization while preserving the same
        // incarnation for a password re-authenticated unlock.
        test_false!(mgr.allows_token(&new_token));
        test_eq!(
            mgr.apply_unlock_for_ob(old_ob, id, old_gen, old_epoch, "NeoDOS"),
            Err(SessionError::NotFound)
        );
        test_eq!(
            mgr.apply_unlock_for_ob(9201, id, current_gen, old_epoch, "amartinper"),
            Err(SessionError::NotActive)
        );
        // Stale authentication epoch must not undo a newer Lock (ABA).
        mgr.apply_unlock_for_ob(9201, id, current_gen, mgr.get(id).unwrap().state_epoch, "Administrator").unwrap();
        let epoch_before_relock = mgr.get(id).unwrap().state_epoch;
        mgr.lock_for_caller(9201, id, current_gen, &new_token, 9).unwrap();
        test_eq!(
            mgr.apply_unlock_for_ob(9201, id, current_gen, epoch_before_relock, "Administrator"),
            Err(SessionError::NotActive)
        );
        test_eq!(mgr.get(id).unwrap().state, SessionState::Locked);
        mgr.apply_unlock_for_ob(
            9201, id, current_gen, mgr.get(id).unwrap().state_epoch, "Administrator",
        ).unwrap();
        test_eq!(mgr.get(id).unwrap().state, SessionState::Active);
        test_true!(mgr.allows_token(&new_token));
        mgr.logoff_for_caller(9201, id, current_gen, &new_token, 9).unwrap();
        test_false!(mgr.allows_token(&new_token));
        test_eq!(
            mgr.apply_unlock_for_ob(9201, id, current_gen, epoch_before_relock, "NeoDOS"),
            Err(SessionError::NotFound)
        );
        mgr.remove_by_ob(9201);
    });

}
