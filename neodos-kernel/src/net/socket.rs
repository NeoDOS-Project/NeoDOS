use super::types::{Ipv4Addr, MacAddr, SocketAddrV4, SocketType, SocketDirection, MAX_SOCKETS};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use crate::scheduler::PreemptMutex;
use crate::net::ethernet::{ETH_TYPE_IPV4, build_ethernet_frame};
use crate::net::ipv4::{IPV4_HDR_MIN_LEN, IPV4_PROTO_UDP, build_ipv4_header, Ipv4Header};
use crate::net::nic::{nic_default_id, nic_get_ip, nic_mac, nic_next_hop, nic_send_packet};
use crate::net::arp::arp_resolve;

/// Per-socket UDP receive cap. TCP uses `TCP_RECV_BUF`; without a cap a
/// remote flood grows the kernel heap until OOM (#818).
pub const UDP_RECV_BUF: usize = 16384;

pub struct Socket {
    pub id: u32,
    pub socket_type: SocketType,
    pub direction: SocketDirection,
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
    pub tcp_conn_id: Option<u32>,
    pub recv_buf: Vec<u8>,
    pub send_buf: Vec<u8>,
    pub nic_id: Option<u32>,
    /// Listening sockets only: socket ids of completed incoming connections
    /// awaiting `accept`.
    pub accept_backlog: Vec<u32>,
    /// Accepted connections only: the listener that owns them (woken on
    /// establishment / reset so `accept` waiters can proceed).
    pub listener_id: Option<u32>,
    /// Set atomically when destruction begins; hides the socket from new
    /// operations/dispatch while TCP close runs outside SOCKET_MANAGER.
    pub destroyed: bool,
    /// Serializes TCP connect attempts on this socket while SOCKET_MANAGER is
    /// released around port reservation/SYN transmission.
    connect_in_progress: bool,
}

pub struct SocketManager {
    pub sockets: Vec<Option<Socket>>,
    next_id: u32,
    next_ephemeral_port: u16,
}

/// Lock-free mirror of live public socket ids, indexed by manager slot. Used
/// by the scheduler's deferred-wake overflow reconciliation under SCHEDULER
/// without taking SOCKET_MANAGER (avoids lock-order inversion).
static ACTIVE_SOCKET_IDS: [AtomicU32; MAX_SOCKETS] =
    [const { AtomicU32::new(0) }; MAX_SOCKETS];

/// Lock-free liveness probe for a public socket id.
pub fn socket_exists_public(id: u32) -> bool {
    if id == 0 { return false; }
    ACTIVE_SOCKET_IDS.iter().any(|a| a.load(Ordering::Acquire) == id)
}

impl SocketManager {
    pub const fn new() -> Self {
        SocketManager {
            sockets: Vec::new(),
            next_id: 1,
            next_ephemeral_port: 0,
        }
    }

    /// Allocate an ephemeral port in the IANA dynamic range 49152–65535,
    /// skipping ports currently held by live sockets.
    fn allocate_ephemeral_port_mode(&mut self, udp_fallback: bool) -> Option<u16> {
        let last = self.next_ephemeral_port;
        for _ in 0..8192u32 {
            let port = if udp_fallback {
                crate::net::tcp::tcp_random_udp_bind_port()
            } else {
                crate::net::tcp::tcp_random_bind_port()
            }?;
            if port == last {
                continue;
            }
            if !self.sockets.iter().flatten().any(|s| s.local.port == port)
                && !crate::net::tcp::tcp_port_in_use(port)
            {
                self.next_ephemeral_port = port;
                return Some(port);
            }
        }
        None
    }

    pub fn allocate_ephemeral_port(&mut self) -> Option<u16> {
        self.allocate_ephemeral_port_mode(false)
    }

    pub fn allocate_ephemeral_port_udp(&mut self) -> Option<u16> {
        self.allocate_ephemeral_port_mode(true)
    }

    pub fn alloc_socket(&mut self, socket_type: SocketType) -> Option<u32> {
        let id = self.next_id;
        if id == 0 {
            return None;
        }
        self.next_id = id.checked_add(1).unwrap_or(0);
        let new_socket = || Socket {
            id, socket_type,
            direction: SocketDirection::None,
            local: SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
            remote: SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
            tcp_conn_id: None,
            recv_buf: Vec::new(),
            send_buf: Vec::new(),
            nic_id: None,
            accept_backlog: Vec::new(),
            listener_id: None,
            destroyed: false,
            connect_in_progress: false,
        };
        for idx in 0..self.sockets.len() {
            if self.sockets[idx].is_none() {
                self.sockets[idx] = Some(new_socket());
                ACTIVE_SOCKET_IDS[idx].store(id, Ordering::Release);
                return Some(id);
            }
        }
        if self.sockets.len() < MAX_SOCKETS {
            let idx = self.sockets.len();
            self.sockets.push(Some(new_socket()));
            ACTIVE_SOCKET_IDS[idx].store(id, Ordering::Release);
            Some(id)
        } else {
            None
        }
    }

    pub fn free_socket(&mut self, id: u32) {
        let mut freed = alloc::vec::Vec::new();
        self.free_socket_collect(id, &mut freed);
    }

    /// Free `id` and any accepted children, appending every removed socket id
    /// so the caller can wake waiters after dropping SOCKET_MANAGER.
    pub fn free_socket_collect(&mut self, id: u32, freed: &mut alloc::vec::Vec<u32>) {
        if let Some(idx) = self.sockets.iter().position(|s| {
            s.as_ref().is_some_and(|s| s.id == id)
        }) {
            let (tcp_id, backlog, listener_id, nic_id) = {
                let s = self.sockets[idx].as_ref().unwrap();
                (s.tcp_conn_id, s.accept_backlog.clone(), s.listener_id, s.nic_id)
            };
            // Detach from the owning listener's backlog.
            if let Some(lid) = listener_id {
                if let Some(l) = self.get_socket_mut(lid) {
                    l.accept_backlog.retain(|&x| x != id);
                }
            }
            self.sockets[idx] = None;
            ACTIVE_SOCKET_IDS[idx].store(0, Ordering::Release);
            freed.push(id);
            if let Some(tcp_id) = tcp_id {
                // Preserve the interface binding on the orphan TCB (#960).
                crate::net::tcp::tcp_set_nic(tcp_id, nic_id);
                // Drain-then-free: unsent data/FIN are transmitted by
                // tcp_tick before the connection is reaped.
                crate::net::tcp::tcp_release_connection(tcp_id);
            }
            // A destroyed listener releases its pending connections.
            for child in backlog {
                self.free_socket_collect(child, freed);
            }
        }
    }

    /// Atomically mark `id` and its current accepted children destroyed:
    /// close their directions, detach children from listener backlogs, and
    /// collect socket ids plus TCP ids that still need `tcp_close` outside
    /// SOCKET_MANAGER. Marking Closed under this lock prevents new accepts/SYNs
    /// from claiming a child while `tcp_close` transmits.
    pub fn prepare_destroy_tree(
        &mut self,
        id: u32,
        tree: &mut alloc::vec::Vec<u32>,
        close_tcp: &mut alloc::vec::Vec<u32>,
    ) {
        let mut stack = alloc::vec![id];
        while let Some(cur) = stack.pop() {
            if tree.contains(&cur) {
                continue;
            }
            let Some(idx) = self.sockets.iter().position(|s| {
                s.as_ref().is_some_and(|s| s.id == cur)
            }) else {
                continue;
            };
            let (tcp_id, children, listener_id) = {
                let s = self.sockets[idx].as_mut().unwrap();
                let was_open = s.direction != SocketDirection::Closed;
                s.direction = SocketDirection::Closed;
                s.destroyed = true;
                let tcp_id = if was_open { s.tcp_conn_id } else { None };
                let children = core::mem::take(&mut s.accept_backlog);
                (tcp_id, children, s.listener_id)
            };
            // Publish destruction immediately: wait-style probes and deferred
            // overflow reconciliation must see the socket as dead before the
            // unlocked TCP close/free phase finishes.
            ACTIVE_SOCKET_IDS[idx].store(0, Ordering::Release);
            if let Some(lid) = listener_id {
                if let Some(lidx) = self.sockets.iter().position(|s| {
                    s.as_ref().is_some_and(|s| s.id == lid)
                }) {
                    if lidx != idx {
                        if let Some(l) = self.sockets[lidx].as_mut() {
                            l.accept_backlog.retain(|&x| x != cur);
                        }
                    }
                }
            }
            tree.push(cur);
            if let Some(tcp_id) = tcp_id {
                if !close_tcp.contains(&tcp_id) {
                    close_tcp.push(tcp_id);
                }
            }
            for child in children {
                stack.push(child);
            }
        }
    }

    pub fn get_socket(&self, id: u32) -> Option<&Socket> {
        self.sockets.iter().flatten().find(|s| s.id == id && !s.destroyed)
    }

    pub fn get_socket_mut(&mut self, id: u32) -> Option<&mut Socket> {
        self.sockets.iter_mut().flatten().find(|s| s.id == id && !s.destroyed)
    }

    pub fn socket_count(&self) -> usize {
        self.sockets.iter().flatten().count()
    }

    // Real wake paths rely on Scheduler::wake_blocked_on_magic clearing each
    // woken waiter's exact generation deadline under the scheduler lock. Do
    // not cancel deadlines before acquiring the scheduler lock: that could
    // cancel a deadline re-armed by a new wait on the same magic (ABA).
    pub fn wake_socket_readers(&mut self, socket_id: u32) {
        wake_socket_waiters_kind(socket_id, SocketWake::Read);
    }

    pub fn wake_socket_writers(&mut self, socket_id: u32) {
        wake_socket_waiters_kind(socket_id, SocketWake::Write);
    }

    pub fn wake_socket_connect_waiters(&mut self, socket_id: u32) {
        wake_socket_waiters_kind(socket_id, SocketWake::Connect);
    }

    pub fn wake_socket_accept_waiters(&mut self, socket_id: u32) {
        wake_socket_waiters_kind(socket_id, SocketWake::Accept);
    }
}

#[derive(Clone, Copy)]
enum SocketWake { Read, Write, Connect, Accept }

fn wake_socket_waiters_kind(socket_id: u32, kind: SocketWake) {
    let reason = match kind {
        SocketWake::Read => crate::kwait::WaitReason::SocketRead { socket_id },
        SocketWake::Write => crate::kwait::WaitReason::SocketWrite { socket_id },
        SocketWake::Connect => crate::kwait::WaitReason::SocketConnect { socket_id },
        SocketWake::Accept => crate::kwait::WaitReason::SocketAccept { socket_id },
    };
    let magic = reason.encode_magic();
    // A normal readiness wake must never revive a socket already in its
    // destruction window: surface it as an abort instead.
    if !socket_exists_public(socket_id) {
        crate::scheduler::abort_or_defer_wait(
            magic, crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE,
        );
        return;
    }
    // Non-blocking scheduler hand-off: callers may hold SOCKET_MANAGER or
    // already hold SCHEDULER (teardown/on_destroy). If contended the normal
    // wake is queued in the scheduler's deferred ring and drained under lock.
    crate::scheduler::wake_or_defer_magic(magic);
}

/// Wake every wait class on `socket_id` without taking SOCKET_MANAGER. Intended
/// for close/free paths after the manager lock is released.
pub fn wake_socket_all(socket_id: u32) {
    for kind in [SocketWake::Read, SocketWake::Write, SocketWake::Connect, SocketWake::Accept] {
        wake_socket_waiters_kind(socket_id, kind);
    }
}

/// Socket object table. `PreemptMutex`: syscalls hold it with IF=0 (int 0x80
/// gate), so a plain spinlock holder descheduled by the timer would deadlock
/// the only vCPU. Preemption is disabled while held; interrupts stay enabled.
pub static SOCKET_MANAGER: PreemptMutex<SocketManager> = PreemptMutex::new(SocketManager::new());

/// Object Manager destructor for `ObType::Socket`. Final reference release
/// (generic handle close, ObClose, or process teardown) closes any open TCP
/// connection, releases the native socket and aborts pending waiters; explicit
/// SocketClose remains idempotent.
pub struct SocketObOps;

impl crate::object::ObOperations for SocketObOps {
    fn on_destroy(&self, _id: crate::object::ObId, native_id: u64) {
        socket_free(native_id as u32);
    }
}

pub static SOCKET_OPS: SocketObOps = SocketObOps;

pub fn socket_alloc(socket_type: SocketType) -> Option<u32> {
    SOCKET_MANAGER.lock().alloc_socket(socket_type)
}

/// If `socket_id` still sits in its listener's accept backlog, detach and
/// free it (including its TCP connection). Returns true when handled so caller
/// does not treat a never-accepted child as a live user socket.
pub fn detach_backlog_child(socket_id: u32) -> bool {
    let detached = {
        let mut mgr = SOCKET_MANAGER.lock();
        let Some(lid) = mgr.get_socket(socket_id).and_then(|s| s.listener_id) else {
            return false;
        };
        let Some(l) = mgr.get_socket_mut(lid) else {
            return false;
        };
        let before = l.accept_backlog.len();
        l.accept_backlog.retain(|&x| x != socket_id);
        l.accept_backlog.len() != before
    };
    if detached {
        socket_free(socket_id);
    }
    detached
}

/// Abort blocked waits for a destroyed socket with a staged error result
/// (never synthesize success). Uses the deferred ring when SCHEDULER is held.
fn abort_socket_all(socket_id: u32, result: u64) {
    for kind in [SocketWake::Read, SocketWake::Write, SocketWake::Connect, SocketWake::Accept] {
        let reason = match kind {
            SocketWake::Read => crate::kwait::WaitReason::SocketRead { socket_id },
            SocketWake::Write => crate::kwait::WaitReason::SocketWrite { socket_id },
            SocketWake::Connect => crate::kwait::WaitReason::SocketConnect { socket_id },
            SocketWake::Accept => crate::kwait::WaitReason::SocketAccept { socket_id },
        };
        crate::scheduler::abort_or_defer_wait(
            reason.encode_magic(),
            result,
        );
    }
}

pub fn socket_free(id: u32) {
    // Atomically mark the socket + current accepted children Closed and detach
    // them from backlogs before closing TCP outside the manager lock.
    let (tree, close_ids) = {
        let mut mgr = SOCKET_MANAGER.lock();
        let mut tree = alloc::vec::Vec::new();
        let mut close_ids = alloc::vec::Vec::new();
        mgr.prepare_destroy_tree(id, &mut tree, &mut close_ids);
        // Mark before releasing SOCKET_MANAGER so concurrent bind checks see
        // these TCBs as draining/in-use during the destruction window.
        for tcp_id in &close_ids {
            crate::net::tcp::tcp_mark_reap_pending(*tcp_id);
        }
        (tree, close_ids)
    };
    for tcp_id in close_ids {
        crate::net::tcp::tcp_close(tcp_id);
    }
    let freed = {
        let mut mgr = SOCKET_MANAGER.lock();
        let mut freed = alloc::vec::Vec::new();
        for sid in &tree {
            mgr.free_socket_collect(*sid, &mut freed);
        }
        freed
    };
    // Abort waiters for the destroyed socket and any accepted children after
    // releasing SOCKET_MANAGER, so a race with probe->block self-wake or a
    // failure exits instead of parking forever with synthetic success.
    for sid in freed {
        abort_socket_all(sid, crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE);
    }
}

pub fn socket_bind(id: u32, local: SocketAddrV4) -> bool {
    // Fetch default NIC before locking SOCKET_MANAGER (lock order: NIC_REGISTRY
    // must not be acquired after SOCKET_MANAGER — see socket_send_udp_raw).
    let default_nic = nic_default_id();
    let mut mgr = SOCKET_MANAGER.lock();
    // Binding an already connecting/connected/listening TCP socket would
    // silently rewire its live TCB tuple; reject it before allocating ports.
    if let Some(s) = mgr.get_socket(id) {
        if s.socket_type == SocketType::Tcp && s.direction != SocketDirection::None {
            return false;
        }
    } else {
        return false;
    }
    let (self_type, self_tcp) = mgr.get_socket(id)
        .map(|s| (s.socket_type, s.tcp_conn_id))
        .unwrap_or((SocketType::Raw, None));
    let needs_port = local.port == 0;
    let port = if needs_port {
        let allocated = if self_type == SocketType::Udp {
            mgr.allocate_ephemeral_port_udp()
        } else {
            mgr.allocate_ephemeral_port()
        };
        match allocated {
            Some(p) => Some(p),
            None => return false,
        }
    } else {
        // Explicit bind rejects only the same protocol + exact local IP/port
        // (wildcard listeners and distinct specific addresses may coexist).
        let socket_conflict = mgr.sockets.iter().flatten().any(|s| {
            if s.id == id || s.destroyed || s.socket_type != self_type
                || s.local.port != local.port
            {
                return false;
            }
            if s.local.ip == local.ip {
                return true;
            }
            if self_type == SocketType::Tcp {
                // A specific listener's accepted child belongs to that
                // listening port and must not prevent adding a wildcard
                // listener on the same port. Otherwise non-listener wildcard
                // endpoints (e.g. connecting ephemeral reservations) conflict.
                if local.ip.is_unspecified() && s.listener_id.is_some() && !s.local.ip.is_unspecified() {
                    return false;
                }
                (s.local.ip.is_unspecified() && s.direction != SocketDirection::Listening)
                    || (local.ip.is_unspecified() && s.direction != SocketDirection::Listening)
            } else {
                false
            }
        });
        if socket_conflict
            || (self_type == SocketType::Tcp
                && crate::net::tcp::tcp_local_in_use_except(local, self_tcp))
        {
            return false;
        }
        None
    };
    let socket = match mgr.get_socket_mut(id) {
        Some(s) => s,
        None => return false,
    };
    let mut local = local;
    if let Some(p) = port {
        local.port = p;
    }
    socket.local = local;
    if socket.nic_id.is_none() {
        socket.nic_id = default_nic;
    }
    if socket.socket_type == SocketType::Tcp {
        if let Some(tcp_id) = socket.tcp_conn_id {
            crate::net::tcp::tcp_bind(tcp_id, local);
            crate::net::tcp::tcp_set_nic(tcp_id, socket.nic_id);
        }
    }
    true
}

pub fn socket_listen(id: u32) -> bool {
    let mut mgr = SOCKET_MANAGER.lock();
    let socket = match mgr.get_socket_mut(id) {
        Some(s) => s,
        None => return false,
    };
    socket.direction = SocketDirection::Listening;
    if socket.socket_type == SocketType::Tcp {
        if let Some(tcp_id) = socket.tcp_conn_id {
            crate::net::tcp::tcp_listen(tcp_id);
        }
    }
    true
}

pub fn socket_connect(id: u32, remote: SocketAddrV4) -> bool {
    // Snapshot under lock, then act without holding SOCKET_MANAGER:
    // tcp_connect() transmits the SYN, whose dispatch path takes this lock
    // again (#486).
    let (old_remote, old_local, old_direction, tcp_id, socket_nic) = {
        let mut mgr = SOCKET_MANAGER.lock();
        let socket = match mgr.get_socket_mut(id) {
            Some(s) => s,
            None => return false,
        };
        let old_remote = socket.remote;
        let old_local = socket.local;
        let old_direction = socket.direction;
        let socket_nic = socket.nic_id;
        if socket.socket_type != SocketType::Tcp {
            socket.remote = remote;
            socket.direction = SocketDirection::Connecting;
            return true;
        }
        let Some(tcp_id) = socket.tcp_conn_id else {
            // TCP socket without a connection object cannot handshake.
            return false;
        };
        // Refuse connect on an already-active/established TCB, a closed
        // socket, or a concurrent connect claim before touching socket fields.
        if socket.direction == SocketDirection::Closed
            || socket.connect_in_progress
            || crate::net::tcp::tcp_get_state(tcp_id)
                != Some(crate::net::types::TcpState::Closed)
        {
            return false;
        }
        socket.connect_in_progress = true;
        socket.remote = remote;
        socket.direction = SocketDirection::Connecting;
        (old_remote, old_local, old_direction, tcp_id, socket_nic)
    };
    // Release this call's connect claim and roll back the fields it owned.
    let rollback_connect = |local_to_restore: Option<SocketAddrV4>| {
        if let Some(s) = SOCKET_MANAGER.lock().get_socket_mut(id) {
            s.connect_in_progress = false;
            if s.direction == SocketDirection::Connecting && s.remote == remote {
                s.direction = old_direction;
                s.remote = old_remote;
                if let Some(local) = local_to_restore {
                    s.local = local;
                }
            }
        }
    };
    // Reserve and publish the local ephemeral port before tcp_connect sends
    // SYN: loopback delivery is synchronous and needs the full tuple ready.
    let Some(prepared) = crate::net::tcp::tcp_prepare_local_port(tcp_id) else {
        rollback_connect(None);
        return false;
    };
    let prepared_published = {
        let mut mgr = SOCKET_MANAGER.lock();
        match mgr.get_socket_mut(id) {
            Some(s) if s.direction == SocketDirection::Connecting && s.remote == remote => {
                s.local = prepared;
                true
            }
            _ => false,
        }
    };
    if !prepared_published {
        crate::net::tcp::tcp_cancel_prepared_port(tcp_id, prepared);
        rollback_connect(None);
        return false;
    }
    crate::net::tcp::tcp_set_nic(tcp_id, socket_nic);
    if !crate::net::tcp::tcp_connect(tcp_id, remote) {
        crate::net::tcp::tcp_cancel_prepared_port(tcp_id, prepared);
        rollback_connect(Some(old_local));
        return false;
    }
    // tcp_connect may resolve the local source address; publish the final
    // local tuple so incoming SYN-ACK/data always matches, then release the
    // connect claim.
    let final_local = crate::net::tcp::tcp_local_addr(tcp_id);
    let published = {
        let mut mgr = SOCKET_MANAGER.lock();
        if let Some(s) = mgr.get_socket_mut(id) {
            // socket_close() marks direction Closed without destroying the
            // socket; never publish/resurrect a concurrently closed socket.
            let live = s.direction == SocketDirection::Connecting
                || (s.direction == SocketDirection::Connected && s.remote == remote);
            if live && s.remote == remote {
                if let Some(local) = final_local {
                    s.local = local;
                }
            }
            s.connect_in_progress = false;
            live
        } else {
            false
        }
    };
    if !published {
        // Socket was destroyed concurrently while we released the manager
        // lock. Tear down the TCB we just started so no SynSent/connected
        // orphan leaks after the socket object is gone.
        crate::net::tcp::tcp_close(tcp_id);
        crate::net::tcp::tcp_release_connection(tcp_id);
        return false;
    }
    true
}

/// User-facing connect (`ObSetInfoClass::SocketConnect`).
///
/// TCP initiates the handshake (`SYN`): the socket moves to `Connecting` and
/// `tcp_handle_ack` flips it to `Connected` on completion. UDP/raw have no
/// handshake, so the peer is recorded and the socket is marked `Connected`
/// immediately. Returns false if the socket does not exist.
pub fn socket_connect_user(id: u32, remote: SocketAddrV4) -> bool {
    match socket_get_type(id) {
        Some(SocketType::Tcp) => socket_connect(id, remote),
        Some(_) => {
            let mut mgr = SOCKET_MANAGER.lock();
            match mgr.get_socket_mut(id) {
                Some(s) => {
                    s.remote = remote;
                    s.direction = SocketDirection::Connected;
                    true
                }
                None => false,
            }
        }
        None => false,
    }
}

/// Why a socket send failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// The TCP send buffer is full; wait for space and retry.
    Full,
    /// The socket cannot send (not connected, gone, or the network failed).
    Io,
}

pub fn socket_send(id: u32, data: &[u8]) -> Result<usize, SendError> {
    let (local, remote, bound_nic) = {
        let mut mgr = SOCKET_MANAGER.lock();
        let socket = match mgr.get_socket_mut(id) {
            Some(s) => s,
            None => return Err(SendError::Io),
        };
        if socket.direction != SocketDirection::Connected {
            return Err(SendError::Io);
        }
        if socket.socket_type == SocketType::Tcp {
            if let Some(tcp_id) = socket.tcp_conn_id {
                return match crate::net::tcp::tcp_send(tcp_id, data) {
                    Ok(n) => Ok(n),
                    // Only a full buffer on an established connection is
                    // retryable; a closed/failed connection is an I/O error.
                    Err(())
                        if matches!(
                            crate::net::tcp::tcp_get_state(tcp_id),
                            Some(crate::net::types::TcpState::Established)
                                | Some(crate::net::types::TcpState::CloseWait)
                        ) && crate::net::tcp::tcp_send_space(tcp_id) == 0 =>
                    {
                        Err(SendError::Full)
                    }
                    Err(()) => Err(SendError::Io),
                };
            }
            return Err(SendError::Io);
        }
        (socket.local, socket.remote, socket.nic_id)
    };
    // Drop SOCKET_MANAGER lock before transmitting to avoid lock inversion
    // with NIC_REGISTRY (incoming path locks NIC_REGISTRY then SOCKET_MANAGER).
    socket_send_udp_raw_on(local, remote, data, bound_nic).map_err(|_| SendError::Io)
}

pub fn socket_recv(id: u32, buf: &mut [u8]) -> Result<usize, ()> {
    // Network polling is driven by netd (net_tick), not by individual
    // socket operations.  Calling network_poll_all() here would
    // re-enter the NIC driver (e1000 NEM) while holding SOCKET_MANAGER,
    // creating a lock ordering hazard and potential GPF when the
    // hardware descriptor rings are not in a poll-safe state.
    let mut mgr = SOCKET_MANAGER.lock();
    let socket = match mgr.get_socket_mut(id) {
        Some(s) => s,
        None => return Err(()),
    };
    let closed = socket.direction == SocketDirection::Closed;
    if socket.direction != SocketDirection::Connected && !closed {
        return Err(());
    }
    if socket.socket_type == SocketType::Tcp {
        if let Some(tcp_id) = socket.tcp_conn_id {
            return match crate::net::tcp::tcp_recv(tcp_id, buf) {
                // The connection object may already be reaped by the time the
                // application drains a closed socket: that is still EOF.
                // A failed connection reports an error instead (#960).
                Err(()) if closed && !crate::net::tcp::tcp_failed(tcp_id) => Ok(0),
                other => other,
            };
        }
        if closed {
            return Ok(0);
        }
        // No TCP connection attached (diagnostics/tests use the generic
        // receive buffer): fall through instead of failing.
    }
    let available = socket.recv_buf.len().min(buf.len());
    if available == 0 {
        return Err(());
    }
    buf[..available].copy_from_slice(&socket.recv_buf[..available]);
    socket.recv_buf.drain(..available);
    Ok(available)
}

/// True when the socket's TCP connection failed permanently (retry
/// exhaustion), so SocketRecv can report I/O error instead of would-block.
pub fn socket_failed(id: u32) -> bool {
    let tcp_id = SOCKET_MANAGER.lock()
        .get_socket(id)
        .and_then(|s| s.tcp_conn_id);
    tcp_id.is_some_and(crate::net::tcp::tcp_failed)
}

pub fn socket_close(id: u32) {
    // Snapshot under lock, then act unlocked: tcp_close() may transmit a
    // FIN, whose send path must never run under SOCKET_MANAGER (#486).
    // The direction is only flipped when the socket still exists below.
    let tcp_id = {
        let mgr = SOCKET_MANAGER.lock();
        match mgr.get_socket(id) {
            Some(s) if s.socket_type == SocketType::Tcp => s.tcp_conn_id,
            Some(_) => None,
            None => return,
        }
    };
    if let Some(tcp_id) = tcp_id {
        crate::net::tcp::tcp_close(tcp_id);
    }
    {
        let mut mgr = SOCKET_MANAGER.lock();
        if let Some(socket) = mgr.get_socket_mut(id) {
            socket.direction = SocketDirection::Closed;
        }
    }
    // Wake anyone parked on this socket so they observe EOF/failure instead of
    // hanging; wake outside SOCKET_MANAGER to avoid nesting it with SCHEDULER.
    wake_socket_all(id);
}

pub fn socket_next_accept_id(_id: u32) -> Option<u32> {
    None
}

/// Maximum completed connections queued on a listener before new SYNs are
/// dropped (the listener remains usable).
pub const MAX_ACCEPT_BACKLOG: usize = 8;

/// True if the listener has at least one established connection waiting.
pub fn listener_has_pending(listener_id: u32) -> bool {
    let ids: alloc::vec::Vec<u32> = {
        let mgr = SOCKET_MANAGER.lock();
        match mgr.get_socket(listener_id) {
            Some(s) => s.accept_backlog.clone(),
            None => return false,
        }
    };
    ids.into_iter().any(|sid| {
        match SOCKET_MANAGER.lock().get_socket(sid).and_then(|s| s.tcp_conn_id) {
            Some(t) => tcp_accept_ready(t),
            None => false,
        }
    })
}

/// Pop an established connection from a listener's backlog, returning its
/// socket id. Connections still handshaking are left for a later `accept`.
/// Selection and removal are atomic under SOCKET_MANAGER so a concurrent
/// listener destruction cannot close a connection already handed to accept().
pub fn socket_accept_take(listener_id: u32) -> Option<u32> {
    let mut mgr = SOCKET_MANAGER.lock();
    let lidx = mgr.sockets.iter().position(|s| {
        s.as_ref().is_some_and(|s| s.id == listener_id)
    })?;
    let (direction, ids) = {
        let l = mgr.sockets[lidx].as_ref()?;
        (l.direction, l.accept_backlog.clone())
    };
    if direction != SocketDirection::Listening {
        return None;
    }
    let chosen = ids.into_iter().find(|sid| {
        mgr.get_socket(*sid)
            .and_then(|s| s.tcp_conn_id)
            .is_some_and(tcp_accept_ready)
    })?;
    if let Some(l) = mgr.get_socket_mut(listener_id) {
        l.accept_backlog.retain(|&x| x != chosen);
    }
    Some(chosen)
}

/// Handle an incoming SYN for a listening socket: allocate a distinct socket
/// and TCP connection for it (leaving the listener in `Listen`), send the
/// SYN-ACK and queue the connection for `accept`.
///
/// Parameters are named from the SYN's perspective: `our_ip`/`our_port` are the
/// listener's address, `peer_*` the client's, `their_seq` the client ISN.
pub fn socket_accept_incoming(
    listener_id: u32,
    our_ip: Ipv4Addr,
    our_port: u16,
    peer_ip: Ipv4Addr,
    peer_port: u16,
    their_seq: u32,
) -> bool {
    let Some(srv_iss) = crate::net::tcp::tcp_random_u32() else { return false; };
    let local = SocketAddrV4::new(our_ip, our_port);
    let remote = SocketAddrV4::new(peer_ip, peer_port);

    // One critical section checks listener + tuple + backlog capacity and
    // publishes the child only after all resources exist, so concurrent SYNs
    // can never overfill the backlog or duplicate the same 4-tuple.
    let result = {
        let mut mgr = SOCKET_MANAGER.lock();
        let (listener_nic, listener_ok) = match mgr.get_socket(listener_id) {
            Some(l) if l.direction == SocketDirection::Listening
                && l.local.port == our_port
                && tcp_ip_match(l.local.ip, our_ip) => (l.nic_id, true),
            _ => (None, false),
        };
        if !listener_ok {
            return false;
        }
        // Reject/absorb duplicate 4-tuples before allocating a child.
        let listener_backlog = mgr.get_socket(listener_id)
            .map(|l| l.accept_backlog.clone())
            .unwrap_or_default();
        let mut duplicate_seen = false;
        let mut duplicate_resend = None;
        for slot in mgr.sockets.iter() {
            let s = match slot {
                Some(s) if !s.destroyed => s,
                _ => continue,
            };
            if s.id == listener_id || s.socket_type != SocketType::Tcp {
                continue;
            }
            if s.direction == SocketDirection::Listening
                || s.direction == SocketDirection::None
            {
                continue;
            }
            if tcp_tuple_score(
                s.local, s.remote,
                our_ip, our_port, peer_ip, peer_port,
            ).is_none() {
                continue;
            }
            let Some(tcp_id) = s.tcp_conn_id else { continue };
            let mut tcp = crate::net::tcp::TCP.lock();
            let Some(c) = tcp.get_connection(tcp_id) else { continue };
            match c.state {
                crate::net::types::TcpState::SynReceived => {
                    duplicate_seen = true;
                    duplicate_resend = Some((
                        c.local, c.remote, c.send_base, c.recv_seq,
                        s.nic_id.or(listener_nic),
                    ));
                }
                crate::net::types::TcpState::CloseWait
                    if listener_backlog.contains(&s.id) || c.peer_isn == their_seq =>
                {
                    // Half-closed child still waiting in accept backlog, or an
                    // accepted child whose original SYN/ISN is retransmitted:
                    // duplicate, not a new connection.
                    duplicate_seen = true;
                }
                crate::net::types::TcpState::Established
                | crate::net::types::TcpState::FinWait1
                | crate::net::types::TcpState::FinWait2
                | crate::net::types::TcpState::Closing
                | crate::net::types::TcpState::LastAck => {
                    duplicate_seen = true;
                }
                // Closed/CloseWait(accepted)/SynSent entries must not swallow
                // a fresh SYN from a peer reusing the same source port.
                _ => {}
            }
            if duplicate_seen {
                break;
            }
        }
        if !duplicate_seen {
            // A delayed original SYN can arrive while the previous accepted
            // connection's orphan TCB is still in TIME_WAIT (no owning socket).
            let tcp = crate::net::tcp::TCP.lock();
            for c in tcp.connections.iter().flatten() {
                if c.state == crate::net::types::TcpState::TimeWait
                    && c.peer_isn == their_seq
                    && tcp_tuple_score(
                        c.local, c.remote,
                        our_ip, our_port, peer_ip, peer_port,
                    ).is_some()
                {
                    duplicate_seen = true;
                    break;
                }
            }
        }
        if duplicate_seen {
            drop(mgr);
            if let Some((loc, rem, seq, ack, nic)) = duplicate_resend {
                let _ = crate::net::tcp::send_synack_segment(loc, rem, seq, ack, nic);
            }
            return true;
        }
        if mgr.get_socket(listener_id)
            .is_some_and(|l| l.accept_backlog.len() >= MAX_ACCEPT_BACKLOG)
        {
            return false;
        }
        let Some(new_id) = mgr.alloc_socket(SocketType::Tcp) else {
            return false;
        };
        let tcp_id = match crate::net::tcp::tcp_alloc_connection() {
            Some(id) => id,
            None => {
                let mut freed = alloc::vec::Vec::new();
                mgr.free_socket_collect(new_id, &mut freed);
                return false;
            }
        };
        {
            let mut tcp = crate::net::tcp::TCP.lock();
            let Some(c) = tcp.get_connection_mut(tcp_id) else {
                drop(tcp);
                let mut freed = alloc::vec::Vec::new();
                mgr.free_socket_collect(new_id, &mut freed);
                return false;
            };
            c.state = crate::net::types::TcpState::SynReceived;
            c.local = local;
            c.remote = remote;
            c.recv_seq = their_seq.wrapping_add(1);
            c.send_base = srv_iss;
            c.send_seq = srv_iss.wrapping_add(1);
            c.retries = 0;
            c.peer_isn = their_seq;
            c.nic_id = listener_nic;
            c.last_tx_tsc = crate::net::tcp::tcp_now_tsc();
        }
        if let Some(s) = mgr.get_socket_mut(new_id) {
            s.direction = SocketDirection::Connecting;
            s.local = local;
            s.remote = remote;
            s.tcp_conn_id = Some(tcp_id);
            s.nic_id = listener_nic;
            s.listener_id = Some(listener_id);
        }
        if let Some(l) = mgr.get_socket_mut(listener_id) {
            l.accept_backlog.push(new_id);
        }
        (new_id, listener_nic)
    };
    let (new_id, nic) = result;
    let _ = crate::net::tcp::send_synack_segment(
        local, remote, srv_iss, their_seq.wrapping_add(1), nic,
    );
    // The listener/child may have been destroyed while SYN-ACK was on the
    // wire. Reset the peer if the child is gone so the half-open connection
    // does not linger until timeout.
    if SOCKET_MANAGER.lock().get_socket(new_id).is_none() {
        crate::net::tcp::tcp_send_reset(
            local, remote, srv_iss.wrapping_add(1),
            their_seq.wrapping_add(1), nic,
        );
        return false;
    }
    SOCKET_MANAGER.lock().wake_socket_accept_waiters(listener_id);
    true
}

/// Poll-readiness helpers for `sys_poll` (#307). A socket is readable when it
/// has buffered data or is at EOF (half/fully closed); writable when connected;
/// hung up when closed.
pub fn socket_poll_readable(id: u32) -> bool {
    use crate::net::types::{SocketType, TcpState};
    let mgr = SOCKET_MANAGER.lock();
    let s = match mgr.get_socket(id) {
        Some(s) => s,
        None => return true,
    };
    match s.socket_type {
        SocketType::Tcp => match s.tcp_conn_id {
            Some(t) => {
                crate::net::tcp::tcp_recv_pending(t)
                    || matches!(
                        crate::net::tcp::tcp_get_state(t),
                        Some(TcpState::CloseWait)
                            | Some(TcpState::Closed)
                            | Some(TcpState::LastAck)
                            | Some(TcpState::FinWait1)
                            | Some(TcpState::FinWait2)
                    )
            }
            None => true,
        },
        _ => !s.recv_buf.is_empty(),
    }
}

pub fn socket_poll_writable(id: u32) -> bool {
    let mgr = SOCKET_MANAGER.lock();
    match mgr.get_socket(id) {
        Some(s) if s.direction == SocketDirection::Connected => match s.socket_type {
            SocketType::Tcp => s
                .tcp_conn_id
                .map(|t| crate::net::tcp::tcp_send_space(t) > 0)
                .unwrap_or(false),
            // Datagram sends do not queue in a kernel buffer.
            _ => true,
        },
        _ => false,
    }
}

pub fn socket_poll_hup(id: u32) -> bool {
    match SOCKET_MANAGER.lock().get_socket(id) {
        Some(s) => s.direction == SocketDirection::Closed,
        None => true,
    }
}

/// Decide how `ob_wait` should treat a socket.
///
/// * `Ok(None)` — the socket is already ready (or closed); the caller should
///   return success without blocking.
/// * `Ok(Some(reason))` — block the thread on this [`crate::kwait::WaitReason`].
/// * `Err(())` — no such socket.
///
/// Readiness mirrors what `socket_recv`/`socket_connect` would observe, so a
/// woken caller never blocks on data that is already buffered.
pub fn socket_wait_reason(socket_id: u32) -> Result<Option<crate::kwait::WaitReason>, ()> {
    use crate::net::types::{SocketDirection, SocketType, TcpState};
    let mgr = SOCKET_MANAGER.lock();
    let s = mgr.get_socket(socket_id).ok_or(())?;
    match s.socket_type {
        SocketType::Tcp => {
            if s.direction == SocketDirection::Closed {
                return Ok(None);
            }
            if s.direction == SocketDirection::Listening {
                // Check the backlog inline: `listener_has_pending` takes
                // SOCKET_MANAGER, which is already held here.
                let pending = s.accept_backlog.iter().any(|sid| {
                    mgr.sockets.iter().flatten().any(|cs| {
                        cs.id == *sid
                            && cs.tcp_conn_id.is_some_and(tcp_accept_ready)
                    })
                });
                return if pending {
                    Ok(None)
                } else {
                    Ok(Some(crate::kwait::WaitReason::SocketAccept { socket_id }))
                };
            }
            let Some(tcp_id) = s.tcp_conn_id else {
                // No connection object: handshake/read can never progress.
                return Ok(None);
            };
            let state = crate::net::tcp::tcp_get_state(tcp_id);
            match s.direction {
                SocketDirection::Connecting => match state {
                    // Handshake still running: wait for completion/reset.
                    Some(TcpState::SynSent) | Some(TcpState::SynReceived) => {
                        Ok(Some(crate::kwait::WaitReason::SocketConnect { socket_id }))
                    }
                    // Established but direction not yet published, or terminal:
                    // signal ready so the caller re-evaluates/returns.
                    _ => Ok(None),
                },
                SocketDirection::None => {
                    Ok(Some(crate::kwait::WaitReason::SocketRead { socket_id }))
                }
                SocketDirection::Connected => {
                    if crate::net::tcp::tcp_recv_pending(tcp_id) {
                        return Ok(None);
                    }
                    match state {
                        Some(TcpState::Established) => {
                            Ok(Some(crate::kwait::WaitReason::SocketRead { socket_id }))
                        }
                        // EOF / no more data can arrive.
                        Some(TcpState::CloseWait)
                        | Some(TcpState::Closed)
                        | Some(TcpState::LastAck)
                        | None => Ok(None),
                        // Handshake still in progress (listener flipped to
                        // Connected on SYN; wait for the completing ACK).
                        Some(TcpState::SynSent) | Some(TcpState::SynReceived) => {
                            Ok(Some(crate::kwait::WaitReason::SocketConnect { socket_id }))
                        }
                        // FinWait1/FinWait2: we sent FIN; peer may still send
                        // data or FIN, so wait for SocketRead.
                        Some(TcpState::FinWait1)
                        | Some(TcpState::FinWait2)
                        | Some(TcpState::Closing)
                        | Some(TcpState::Listen)
                        | Some(TcpState::TimeWait) => {
                            Ok(Some(crate::kwait::WaitReason::SocketRead { socket_id }))
                        }
                    }
                }
                // Closed handled above; keep exhaustive.
                SocketDirection::Closed => Ok(None),
                SocketDirection::Listening => unreachable!(),
            }
        }
        // UDP/raw: readable when a datagram is buffered.
        _ => {
            if s.recv_buf.is_empty() {
                Ok(Some(crate::kwait::WaitReason::SocketRead { socket_id }))
            } else {
                Ok(None)
            }
        }
    }
}

/// Decide whether a thread that was about to block on `blocked_on` must
/// self-wake after publishing Blocked: readiness became true, the wait reason
/// changed (e.g. SocketConnect -> SocketRead), or the socket disappeared.
pub fn socket_wait_needs_self_wake(
    socket_id: u32,
    write_intent: bool,
    blocked_on: crate::kwait::WaitReason,
) -> bool {
    let current = if write_intent {
        socket_write_wait_reason(socket_id)
    } else {
        socket_wait_reason(socket_id)
    };
    match current {
        Ok(None) | Err(()) => true,
        Ok(Some(now)) => now != blocked_on,
    }
}

/// Wait decision for a caller that wants to **write** (`ob_wait` wait_type 2).
///
/// * `Ok(None)` — the socket can accept more bytes now (or cannot send at all,
///   so the caller should attempt the write and get the error).
/// * `Ok(Some(SocketWrite))` — the TCP send buffer is full; block until an ACK
///   frees space, the connection closes, or the timeout expires.
/// * `Ok(Some(SocketConnect))` — the handshake is still in progress.
/// * `Err(())` — no such socket.
pub fn socket_write_wait_reason(socket_id: u32) -> Result<Option<crate::kwait::WaitReason>, ()> {
    use crate::net::types::{SocketDirection, SocketType, TcpState};
    let mgr = SOCKET_MANAGER.lock();
    let s = mgr.get_socket(socket_id).ok_or(())?;
    if s.socket_type != SocketType::Tcp {
        return Ok(None);
    }
    if s.direction == SocketDirection::Closed {
        return Ok(None);
    }
    let Some(tcp_id) = s.tcp_conn_id else {
        return Ok(None);
    };
    match s.direction {
        SocketDirection::Connecting => match crate::net::tcp::tcp_get_state(tcp_id) {
            Some(TcpState::SynSent) | Some(TcpState::SynReceived) => {
                Ok(Some(crate::kwait::WaitReason::SocketConnect { socket_id }))
            }
            _ => Ok(None),
        },
        SocketDirection::Connected => match crate::net::tcp::tcp_get_state(tcp_id) {
            Some(TcpState::Established) | Some(TcpState::CloseWait) => {
                if crate::net::tcp::tcp_send_space(tcp_id) > 0 {
                    Ok(None)
                } else {
                    Ok(Some(crate::kwait::WaitReason::SocketWrite { socket_id }))
                }
            }
            // Closing, failed or gone: let the write fail immediately.
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

pub fn socket_get_type(id: u32) -> Option<SocketType> {
    SOCKET_MANAGER.lock().get_socket(id).map(|s| s.socket_type)
}

pub fn socket_get_direction(id: u32) -> Option<SocketDirection> {
    SOCKET_MANAGER.lock().get_socket(id).map(|s| s.direction)
}

/// Pin a socket to a NIC for send-interface selection (#536 follow-up).
/// Returns false when the socket does not exist or the NIC is not registered.
pub fn socket_set_nic(id: u32, nic_id: u32) -> bool {
    // Validate against registered NICs (loopback is not a registry NIC).
    {
        let reg = crate::net::nic::nic_registry();
        if !reg.slot_present(nic_id) {
            return false;
        }
    }
    let mut mgr = SOCKET_MANAGER.lock();
    if let Some(s) = mgr.get_socket_mut(id) {
        s.nic_id = Some(nic_id);
        if let Some(tcp_id) = s.tcp_conn_id {
            crate::net::tcp::tcp_set_nic(tcp_id, Some(nic_id));
        }
        true
    } else {
        false
    }
}

pub fn socket_set_tcp_conn(id: u32, tcp_id: u32) {
    let mut mgr = SOCKET_MANAGER.lock();
    if let Some(socket) = mgr.get_socket_mut(id) {
        socket.tcp_conn_id = Some(tcp_id);
        if let Some(nic_id) = socket.nic_id {
            crate::net::tcp::tcp_set_nic(tcp_id, Some(nic_id));
        }
    }
}

/// Assign the default NIC to a socket if none is set.
/// Caller must not hold SOCKET_MANAGER lock when calling this.
pub fn socket_assign_default_nic(id: u32) {
    if let Some(nic_id) = nic_default_id() {
        let mut mgr = SOCKET_MANAGER.lock();
        if let Some(s) = mgr.get_socket_mut(id) {
            if s.nic_id.is_none() {
                s.nic_id = Some(nic_id);
                if let Some(tcp_id) = s.tcp_conn_id {
                    crate::net::tcp::tcp_set_nic(tcp_id, Some(nic_id));
                }
            }
        }
    }
}

pub fn socket_set_local(id: u32, local: SocketAddrV4) {
    if let Some(socket) = SOCKET_MANAGER.lock().get_socket_mut(id) {
        socket.local = local;
    }
}

/// Send a UDP datagram using pre-extracted address info.
/// Caller must NOT hold SOCKET_MANAGER lock (lock order: SOCKET_MANAGER → NIC_REGISTRY
/// conflicts with incoming path NIC_REGISTRY → SOCKET_MANAGER).
pub fn socket_send_udp_raw(local: SocketAddrV4, remote: SocketAddrV4, data: &[u8]) -> Result<usize, ()> {
    socket_send_udp_raw_on(local, remote, data, None)
}

/// UDP send on an explicit NIC (#536 follow-up). `nic` overrides the default
/// NIC for interface/MAC selection only; next-hop/ARP stay default-based
/// (full bound-NIC routing is #317).
pub fn socket_send_udp_raw_on(
    local: SocketAddrV4,
    remote: SocketAddrV4,
    data: &[u8],
    nic: Option<u32>,
) -> Result<usize, ()> {
    // Loopback (#484): 127.0.0.0/8 never touches a NIC or ARP, works with
    // 0 NICs and leaves the default route untouched.
    if remote.ip.is_loopback() {
        return socket_send_udp_loopback(local, remote, data);
    }
    let nic_id = nic.or_else(nic_default_id).ok_or(())?;

    let src_mac = nic_mac(nic_id).ok_or(())?;

    let dst_ip = remote.ip;

    // A UDP socket bound to 0.0.0.0 (e.g. the DNS resolver) still needs a valid
    // source address on the wire. Fill it from the NIC, except for broadcast
    // datagrams (DHCP DISCOVER legitimately uses 0.0.0.0).
    let mut src_ip = local.ip;
    if src_ip.is_unspecified() && !dst_ip.is_broadcast() {
        if let Some(ip) = nic_get_ip(nic_id) {
            if !ip.is_unspecified() {
                src_ip = ip;
            }
        }
    }

    // Next hop on the socket's bound NIC (#317; single source of truth via
    // `nic_next_hop_for`): on-link -> the destination; off-link -> the
    // interface's gateway; off-link without a gateway -> clean failure.
    let arp_target = crate::net::nic::nic_next_hop_for(nic_id, dst_ip).ok_or(())?;

    let dst_mac = if dst_ip.is_broadcast() {
        MacAddr::broadcast()
    } else {
        // Wait (bounded) for the ARP reply so the first datagram to a new peer
        // is not dropped (#311). ARP on a LAN is sub-millisecond; 100 ms cap.
        crate::net::icmp::arp_resolve_wait(nic_id, arp_target, 100_000).ok_or(())?
    };

    let udp_data = crate::net::udp::build_udp_datagram(
        src_ip.0, dst_ip.0,
        local.port, remote.port,
        data,
    );
    let ip_hdr = build_ipv4_header(src_ip, dst_ip, IPV4_PROTO_UDP, udp_data.len(), 0);
    let ip_bytes = unsafe {
        core::slice::from_raw_parts(
            &ip_hdr as *const Ipv4Header as *const u8,
            IPV4_HDR_MIN_LEN,
        )
    };
    let mut ip_pkt = Vec::with_capacity(IPV4_HDR_MIN_LEN + udp_data.len());
    ip_pkt.extend_from_slice(ip_bytes);
    ip_pkt.extend_from_slice(&udp_data);

    let frame = build_ethernet_frame(dst_mac, src_mac, ETH_TYPE_IPV4, &ip_pkt);
    nic_send_packet(nic_id, &frame)?;
    Ok(data.len())
}

/// Loopback UDP send path (#484): no NIC, no ARP, no gateway lookup.
/// Builds the full Ethernet/IPv4/UDP frame with the synthetic loopback MAC
/// and delivers it synchronously via `loopback_pump()`, so a back-to-back
/// send+recv never observes `EAGAIN` for lack of scheduling.
pub fn socket_send_udp_loopback(local: SocketAddrV4, remote: SocketAddrV4, data: &[u8]) -> Result<usize, ()> {
    let mac = MacAddr::loopback();
    // A loopback datagram must carry a loopback source (RFC 1122 §3.2.1.3).
    let mut src_ip = local.ip;
    if !src_ip.is_loopback() {
        src_ip = Ipv4Addr::localhost();
    }
    let udp_data = crate::net::udp::build_udp_datagram(
        src_ip.0, remote.ip.0,
        local.port, remote.port,
        data,
    );
    let ip_hdr = build_ipv4_header(src_ip, remote.ip, IPV4_PROTO_UDP, udp_data.len(), 0);
    let ip_bytes = unsafe {
        core::slice::from_raw_parts(
            &ip_hdr as *const Ipv4Header as *const u8,
            IPV4_HDR_MIN_LEN,
        )
    };
    let mut ip_pkt = Vec::with_capacity(IPV4_HDR_MIN_LEN + udp_data.len());
    ip_pkt.extend_from_slice(ip_bytes);
    ip_pkt.extend_from_slice(&udp_data);

    let frame = build_ethernet_frame(mac, mac, ETH_TYPE_IPV4, &ip_pkt);
    crate::net::loopback::loopback_send(&frame)?;
    crate::net::loopback::loopback_pump();
    Ok(data.len())
}

/// Dispatch a received UDP datagram to a bound socket.
pub fn udp_dispatch(src_ip: Ipv4Addr, dst_ip: Ipv4Addr, src_port: u16, dst_port: u16, data: &[u8]) {
    let delivered_to = {
        let mut mgr = SOCKET_MANAGER.lock();
        let mut best: Option<(u16, usize)> = None;
        let limit = mgr.sockets.len().min(MAX_SOCKETS);
        for i in 0..limit {
            let Some(socket) = mgr.sockets[i].as_ref() else { continue };
            if socket.destroyed || socket.socket_type != SocketType::Udp { continue; }
            if socket.local.port == 0 || socket.local.port != dst_port { continue; }
            let Some(local_score) = tcp_ip_score(socket.local.ip, dst_ip) else { continue };
            let (connected, remote_score) = match socket.direction {
                SocketDirection::Connected => {
                    if socket.remote.port != 0 && socket.remote.port != src_port {
                        continue;
                    }
                    // A socket connected to the limited broadcast address (DHCP
                    // clients bind 0.0.0.0:68 and connect 255.255.255.255:67)
                    // accepts the server reply from its unicast source address.
                    let remote_score = if socket.remote.ip.is_broadcast() {
                        1u8
                    } else {
                        match tcp_ip_score(socket.remote.ip, src_ip) {
                            Some(score) => score,
                            None => continue,
                        }
                    };
                    (1u16, remote_score as u16)
                }
                SocketDirection::None => (0u16, 0u16),
                _ => continue,
            };
            // Local exact IP dominates wildcard+connected; within equal local
            // specificity prefer connected sockets with exact remote IP.
            let key = ((local_score as u16) << 8) | (connected << 4) | remote_score;
            if best.is_none_or(|(best_key, _)| key > best_key) {
                best = Some((key, i));
            }
        }
        if let Some((_, idx)) = best {
            if let Some(socket) = mgr.sockets[idx].as_mut() {
                let free = UDP_RECV_BUF.saturating_sub(socket.recv_buf.len());
                socket.recv_buf.extend_from_slice(&data[..data.len().min(free)]);
                Some(socket.id)
            } else { None }
        } else { None }
    };
    if let Some(sid) = delivered_to {
        wake_socket_waiters_kind(sid, SocketWake::Read);
    }
}

/// Match a bound IPv4 address against an incoming packet address, honouring
/// the wildcard `0.0.0.0` binding.
fn tcp_ip_match(bound: Ipv4Addr, actual: Ipv4Addr) -> bool {
    bound.is_unspecified() || bound == actual
}

fn tcp_ip_score(bound: Ipv4Addr, actual: Ipv4Addr) -> Option<u8> {
    if bound == actual {
        Some(2)
    } else if bound.is_unspecified() {
        Some(1)
    } else {
        None
    }
}

/// Score a full TCP 4-tuple match; higher scores prefer exact addresses over
/// wildcard bindings. `None` means no match.
fn tcp_tuple_score(
    locale: SocketAddrV4,
    remote: SocketAddrV4,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    src_ip: Ipv4Addr,
    src_port: u16,
) -> Option<u8> {
    if locale.port != dst_port || remote.port != src_port {
        return None;
    }
    Some(tcp_ip_score(locale.ip, dst_ip)? + tcp_ip_score(remote.ip, src_ip)?)
}

fn tcp_accept_ready(tcp_id: u32) -> bool {
    matches!(
        crate::net::tcp::tcp_get_state(tcp_id),
        Some(crate::net::types::TcpState::Established)
            | Some(crate::net::types::TcpState::CloseWait)
    )
}

/// Dispatch a received TCP segment to the matching connection.
///
/// Locking: the socket table is only held to LOCATE the socket. All protocol
/// actions run through `tcp_*` helpers that take locks briefly themselves;
/// holding SOCKET_MANAGER across them deadlocked SYN handling (#486), since
/// the reply path locks it again.
pub fn tcp_dispatch(src_ip: Ipv4Addr, dst_ip: Ipv4Addr, segment: &[u8]) {
    tcp_dispatch_local(src_ip, dst_ip, dst_ip, segment);
}

/// Like [`tcp_dispatch`], but with the interface's actual local IPv4 address
/// supplied separately. Listener matching still uses the packet destination
/// (`dst_ip`), while an accepted child connection is bound to `local_ip` so a
/// wildcard listener never adopts a broadcast/multicast/foreign destination
/// as its source address (#1031).
pub fn tcp_dispatch_local(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    local_ip: Ipv4Addr,
    segment: &[u8],
) {
    use super::types::TcpState;
    let parsed = crate::net::tcp::parse_tcp_segment(segment);
    let Some((src_port, dst_port, seq, ack, flags, window, payload)) = parsed else { return };
    let is_syn = flags & crate::net::tcp::TCP_FLAG_SYN != 0;
    // Only a *pure* SYN (SYN with no ACK) targets a listener; a SYN-ACK is part
    // of an existing connection's handshake and must reach that connection.
    let is_pure_syn = is_syn && (flags & crate::net::tcp::TCP_FLAG_ACK == 0);
    struct Hit {
        socket_id: u32,
        tcp_id: u32,
    }
    let hit = {
        let mgr = SOCKET_MANAGER.lock();
        let mut out: Option<(u8, u8, Hit)> = None;
        for slot in mgr.sockets.iter() {
            let socket = match slot {
                Some(s) if !s.destroyed => s,
                _ => continue,
            };
            if socket.socket_type != SocketType::Tcp {
                continue;
            }
            let mut priority = 1u8;
            let score = if is_pure_syn {
                // Listener match: local port + local address (wildcard allowed).
                if socket.direction != SocketDirection::Listening {
                    continue;
                }
                if socket.local.port != dst_port {
                    continue;
                }
                match tcp_ip_score(socket.local.ip, dst_ip) {
                    Some(v) => v,
                    None => continue,
                }
            } else {
                // Established/connecting match: full 4-tuple with wildcard
                // address semantics; listeners never catch non-SYN traffic.
                if socket.direction == SocketDirection::None
                    || socket.direction == SocketDirection::Listening
                {
                    continue;
                }
                match tcp_tuple_score(
                    socket.local, socket.remote,
                    dst_ip, dst_port, src_ip, src_port,
                ) {
                    Some(v) => v,
                    None => continue,
                }
            };
            if let Some(tcp_id) = socket.tcp_conn_id {
                if !is_pure_syn {
                    match crate::net::tcp::tcp_get_state(tcp_id) {
                        Some(TcpState::Closed) => continue,
                        Some(TcpState::CloseWait) => priority = 1,
                        Some(_) => priority = 2,
                        None => continue,
                    }
                }
                if out.as_ref().is_none_or(|(best_p, best_s, _)| (priority, score) > (*best_p, *best_s)) {
                    out = Some((priority, score, Hit { socket_id: socket.id, tcp_id }));
                }
            }
        }
        out.map(|(_, _, hit)| hit)
    };
    let Some(hit) = hit else {
        // Socket already destroyed: still deliver ACK/FIN/RST to its orphan
        // TCP connection so FIN/close completes and the slot is reaped.
        if is_pure_syn {
            return;
        }
        let orphan_tcp = {
            let tcp = crate::net::tcp::TCP.lock();
            let mut best: Option<(u8, u32)> = None;
            for c in tcp.connections.iter().flatten() {
                if !c.reap_pending {
                    continue;
                }
                if let Some(score) = tcp_tuple_score(
                    c.local, c.remote, dst_ip, dst_port, src_ip, src_port,
                ) {
                    if best.is_none_or(|(bs, _)| score > bs) {
                        best = Some((score, c.id));
                    }
                }
            }
            best.map(|(_, id)| id)
        };
        let Some(tcp_id) = orphan_tcp else { return };
        if flags & crate::net::tcp::TCP_FLAG_RST != 0 {
            let _ = crate::net::tcp::tcp_handle_reset_checked(
                tcp_id, seq, ack,
                flags & crate::net::tcp::TCP_FLAG_ACK != 0,
            );
            crate::net::tcp::tcp_reap_orphans();
            return;
        }
        if flags & crate::net::tcp::TCP_FLAG_ACK != 0 {
            crate::net::tcp::tcp_handle_ack_orphan(tcp_id, seq, ack, window);
        }
        if !payload.is_empty() {
            crate::net::tcp::tcp_orphan_consume_data(tcp_id, seq, payload.len());
        }
        if flags & crate::net::tcp::TCP_FLAG_FIN != 0 {
            crate::net::tcp::tcp_handle_fin(
                tcp_id,
                seq.wrapping_add(payload.len() as u32),
                src_ip, dst_ip, src_port, dst_port,
            );
        }
        // Reap only after both ACK and FIN of this segment were processed.
        crate::net::tcp::tcp_reap_orphans();
        return;
    };
    if is_pure_syn {
        // The listener stays in `Listen`; a distinct socket is created for the
        // incoming connection and queued for `accept`.
        socket_accept_incoming(hit.socket_id, local_ip, dst_port, src_ip, src_port, seq);
        return;
    }
    // A reset tears the connection down immediately; its sequence/ack fields
    // must not be mistaken for a handshake completion or data.
    if flags & crate::net::tcp::TCP_FLAG_RST != 0 {
        crate::net::tcp::tcp_handle_reset_checked(
            hit.tcp_id, seq, ack,
            flags & crate::net::tcp::TCP_FLAG_ACK != 0,
        );
        return;
    }
    let state = crate::net::tcp::tcp_get_state(hit.tcp_id);
    // SYN-SENT only accepts a real SYN|ACK completion; plain forged ACKs
    // must not establish the connection.
    if state == Some(TcpState::SynSent)
        && flags & (crate::net::tcp::TCP_FLAG_SYN | crate::net::tcp::TCP_FLAG_ACK)
            != (crate::net::tcp::TCP_FLAG_SYN | crate::net::tcp::TCP_FLAG_ACK)
    {
        return;
    }
    // A server may retransmit SYN-ACK because our final ACK was lost. Once
    // Established, answer it again instead of leaving the server to time out.
    if state == Some(TcpState::Established)
        && flags & (crate::net::tcp::TCP_FLAG_SYN | crate::net::tcp::TCP_FLAG_ACK)
            == (crate::net::tcp::TCP_FLAG_SYN | crate::net::tcp::TCP_FLAG_ACK)
    {
        crate::net::tcp::tcp_resend_ack(hit.tcp_id);
        return;
    }
    if flags & crate::net::tcp::TCP_FLAG_ACK != 0 {
        crate::net::tcp::tcp_handle_ack(hit.socket_id, hit.tcp_id, seq, ack, window);
    }
    // Pure ACKs (no payload) must not trigger data ACKs: that would
    // answer every ACK with another ACK.
    if !payload.is_empty()
        && matches!(
            state,
            Some(TcpState::Established)
                | Some(TcpState::FinWait1)
                | Some(TcpState::FinWait2)
        )
    {
        crate::net::tcp::tcp_handle_data(
            hit.tcp_id, seq, payload,
            src_ip, dst_ip, src_port, dst_port,
        );
    }
    if flags & crate::net::tcp::TCP_FLAG_FIN != 0 {
        // The FIN occupies the sequence number *after* this segment's payload.
        crate::net::tcp::tcp_handle_fin(
            hit.tcp_id,
            seq.wrapping_add(payload.len() as u32),
            src_ip, dst_ip, src_port, dst_port,
        );
    }
}
