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

#[path = "session_tests.rs"]
mod tests;
pub use tests::register_session_tests;
