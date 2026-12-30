use super::types::{Ipv4Addr, SocketAddrV4, TcpState};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use crate::scheduler::PreemptMutex;
use crate::net::ipv4::{Ipv4Header, IPV4_HDR_MIN_LEN, IPV4_PROTO_TCP};

pub const TCP_HDR_MIN_LEN: usize = 20;
pub const TCP_DEFAULT_WINDOW: u16 = 65535;
pub const TCP_MSS: usize = 1460;
pub const TCP_SEND_BUF: usize = 16384;
pub const TCP_RECV_BUF: usize = 65535;
/// Largest receive window this stack can advertise: there is no window
/// scaling, so it is capped by the receive buffer.
pub const TCP_WINDOW_MAX: u16 =
    if TCP_RECV_BUF < TCP_DEFAULT_WINDOW as usize { TCP_RECV_BUF as u16 } else { TCP_DEFAULT_WINDOW };
pub const TCP_MAX_CONNECTIONS: usize = 32;
/// Retransmission timeout for data/SYN/FIN (#486).
pub const TCP_RTO_US: u64 = 200_000;
/// Give up (Closed) after this many unanswered retransmits.
pub const TCP_MAX_RETRIES: u32 = 8;
/// Retry interval for an ACK that could not be transmitted (no next-hop MAC).
pub const TCP_ACK_RETRY_US: u64 = 100_000;
/// Orphan TIME_WAIT retention: enough for a peer to retransmit its FIN after
/// the final ACK was lost in transit, while keeping cleanup bounded.
pub const TCP_TIMEWAIT_LINGER_US: u64 = TCP_RTO_US * (TCP_MAX_RETRIES as u64 + 2);

/// Cryptographically random u32 for TCP ISNs. Fails closed when the CSPRNG
/// has no hardware-seeded entropy (never uses a predictable TSC fallback).
pub fn tcp_random_u32() -> Option<u32> {
    let mut bytes = [0u8; 4];
    crate::random::fill_cryptographic(&mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Disjoint ephemeral ranges prevent concurrent bind(0) vs connect port races:
/// binds use the lower half, connect() allocates from the upper half.
pub const SOCKET_EPHEMERAL_PORT_START: u16 = 49152;
pub const SOCKET_EPHEMERAL_PORT_END: u16 = 57343;
pub const TCP_EPHEMERAL_PORT_START: u16 = 57344;
pub const TCP_EPHEMERAL_PORT_END: u16 = 65535;

/// Random ephemeral port in the upper half of the IANA dynamic range.
pub fn tcp_random_port() -> Option<u16> {
    tcp_random_u32().map(|r| {
        TCP_EPHEMERAL_PORT_START
            + (r % (TCP_EPHEMERAL_PORT_END - TCP_EPHEMERAL_PORT_START + 1) as u32) as u16
    })
}

/// Random ephemeral port in the lower half used by bind(0).
pub fn tcp_random_bind_port() -> Option<u16> {
    tcp_random_u32().map(|r| {
        SOCKET_EPHEMERAL_PORT_START
            + (r % (SOCKET_EPHEMERAL_PORT_END - SOCKET_EPHEMERAL_PORT_START + 1) as u32) as u16
    })
}

/// UDP bind(0) fallback: normal CSPRNG selection when hardware entropy is
/// available, otherwise the kernel DRBG's non-cryptographic TSC-seeded output
/// so DHCP/DNS/UDP services keep working on CPUs without RDRAND/RDSEED.
pub fn tcp_random_udp_bind_port() -> Option<u16> {
    if let Some(port) = tcp_random_bind_port() {
        return Some(port);
    }
    let mut bytes = [0u8; 2];
    crate::random::fill(&mut bytes).ok()?;
    let r = u16::from_le_bytes(bytes) as u32;
    Some(
        SOCKET_EPHEMERAL_PORT_START
            + (r % (SOCKET_EPHEMERAL_PORT_END - SOCKET_EPHEMERAL_PORT_START + 1) as u32) as u16
    )
}

#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct TcpHeader {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq_num: u32,
    pub ack_num: u32,
    pub data_offset_reserved_flags: u16,
    pub window: u16,
    pub checksum: u16,
    pub urgent_ptr: u16,
}

impl TcpHeader {
    pub fn new(src_port: u16, dst_port: u16, seq: u32, ack: u32, flags: u8, window: u16) -> Self {
        let data_offset = (TCP_HDR_MIN_LEN / 4) as u16;
        TcpHeader {
            src_port: src_port.to_be(),
            dst_port: dst_port.to_be(),
            seq_num: seq.to_be(),
            ack_num: ack.to_be(),
            data_offset_reserved_flags: ((data_offset << 12) | flags as u16).to_be(),
            window: window.to_be(),
            checksum: 0,
            urgent_ptr: 0,
        }
    }

    pub fn src_port(&self) -> u16 { u16::from_be(self.src_port) }
    pub fn dst_port(&self) -> u16 { u16::from_be(self.dst_port) }
    pub fn seq(&self) -> u32 { u32::from_be(self.seq_num) }
    pub fn ack(&self) -> u32 { u32::from_be(self.ack_num) }
    pub fn data_offset(&self) -> usize {
        ((u16::from_be(self.data_offset_reserved_flags) >> 12) as usize) * 4
    }
    pub fn flags(&self) -> u8 {
        (u16::from_be(self.data_offset_reserved_flags) & 0xFF) as u8
    }
    pub fn window_size(&self) -> u16 { u16::from_be(self.window) }

    pub fn has_flag(&self, flag: u8) -> bool { self.flags() & flag != 0 }
    pub fn is_syn(&self) -> bool { self.has_flag(TCP_SYN) }
    pub fn is_ack(&self) -> bool { self.has_flag(TCP_ACK) }
    pub fn is_fin(&self) -> bool { self.has_flag(TCP_FIN) }
    pub fn is_rst(&self) -> bool { self.has_flag(TCP_RST) }
    pub fn is_psh(&self) -> bool { self.has_flag(TCP_PSH) }
}

pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_PSH: u8 = 0x08;
pub const TCP_ACK: u8 = 0x10;
pub const TCP_SYN_ACK: u8 = 0x12;

pub const TCP_FLAG_FIN: u8 = TCP_FIN;
pub const TCP_FLAG_SYN: u8 = TCP_SYN;
pub const TCP_FLAG_RST: u8 = TCP_RST;
pub const TCP_FLAG_PSH: u8 = TCP_PSH;
pub const TCP_FLAG_ACK: u8 = TCP_ACK;

pub fn compute_tcp_checksum(header: &TcpHeader, src_ip: [u8; 4], dst_ip: [u8; 4], payload: &[u8]) -> u16 {
    let mut sum = 0u32;

    sum = sum.wrapping_add((src_ip[0] as u32) << 8 | src_ip[1] as u32);
    sum = sum.wrapping_add((src_ip[2] as u32) << 8 | src_ip[3] as u32);
    sum = sum.wrapping_add((dst_ip[0] as u32) << 8 | dst_ip[1] as u32);
    sum = sum.wrapping_add((dst_ip[2] as u32) << 8 | dst_ip[3] as u32);
    sum = sum.wrapping_add(6u32);
    let tcp_len = (header.data_offset() + payload.len()) as u16;
    sum = sum.wrapping_add(tcp_len as u32);

    let hdr_len = header.data_offset();
    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(
            header as *const TcpHeader as *const u8,
            hdr_len,
        )
    };
    let mut i = 0;
    while i + 1 < hdr_bytes.len() {
        let word = u16::from_be_bytes([hdr_bytes[i], hdr_bytes[i + 1]]);
        sum = sum.wrapping_add(word as u32);
        i += 2;
    }
    if i < hdr_bytes.len() {
        sum = sum.wrapping_add((hdr_bytes[i] as u32) << 8);
    }
    i = 0;
    while i + 1 < payload.len() {
        let word = u16::from_be_bytes([payload[i], payload[i + 1]]);
        sum = sum.wrapping_add(word as u32);
        i += 2;
    }
    if i < payload.len() {
        sum = sum.wrapping_add((payload[i] as u32) << 8);
    }

    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }

    let cs = !(sum as u16);
    if cs == 0 { 0xFFFF } else { cs }
}

#[derive(Clone)]
pub struct TcpConnection {
    pub id: u32,
    pub state: TcpState,
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
    pub send_seq: u32,
    pub recv_seq: u32,
    pub send_ack: u32,
    /// Oldest unacknowledged sequence number (#486).
    pub send_base: u32,
    /// TSC of the last transmit carrying unacked data (RTO base).
    pub last_tx_tsc: u64,
    /// Consecutive unanswered retransmits (abort at TCP_MAX_RETRIES).
    pub retries: u32,
    /// App closed with unsent data: emit FIN once caught up (#486).
    pub fin_pending: bool,
    /// True while a prepared ephemeral port is reserved in Closed state before
    /// socket_connect publishes SynSent; bind checks must treat it as in use.
    pub port_reserved: bool,
    pub send_buf: VecDeque<u8>,
    pub recv_buf: VecDeque<u8>,
    pub window: u16,
    pub retransmit_count: u32,
    pub ob_id: u64,
    /// NIC this connection is bound to (survives socket destruction so an
    /// orphan still flushes data/FIN on the right interface, #960).
    pub nic_id: Option<u32>,
    /// Set when retry exhaustion aborts the connection so readers observe an
    /// error instead of a clean EOF (#960).
    pub failed: bool,
    /// Peer ISN from the original SYN/SYN-ACK, used to distinguish a
    /// retransmitted SYN from a new connection reusing the same 4-tuple.
    pub peer_isn: u32,
    /// Owner socket destroyed while data was still draining: `tcp_tick` may
    /// free this connection once it reaches `Closed`. Never set for a
    /// connection that is merely unreferenced during allocation.
    pub reap_pending: bool,
    /// Receive window advertised in the last ACK we sent. Used to detect that
    /// the peer still believes the window is (nearly) closed (#721).
    pub last_adv_window: u16,
    /// A pure ACK (data/EOF/window update) could not be transmitted yet —
    /// no next-hop MAC or no NIC. `tcp_tick` keeps retrying it: an ACK must
    /// never be dropped silently, or the peer stalls until its own retransmit
    /// timer and the download dies (#721).
    pub ack_pending: bool,
    /// TSC of the last pending-ACK attempt (retry rate limit).
    pub ack_retry_tsc: u64,
}

pub struct TcpControlBlock {
    pub connections: Vec<Option<TcpConnection>>,
    pub next_id: u32,
    pub next_ephemeral_port: u16,
    pub next_ip_id: u16,
}

impl TcpControlBlock {
    pub const fn new() -> Self {
        TcpControlBlock {
            connections: Vec::new(),
            next_id: 1,
            next_ephemeral_port: 0,
            next_ip_id: 1,
        }
    }

    pub fn alloc_connection(&mut self) -> Option<u32> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        for slot in self.connections.iter_mut() {
            if slot.is_none() {
                *slot = Some(TcpConnection {
                    id, state: TcpState::Closed,
                    local: SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
                    remote: SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
                    send_seq: 0, recv_seq: 0, send_ack: 0,
                    send_base: 0, last_tx_tsc: 0, retries: 0, fin_pending: false, port_reserved: false,
                    send_buf: VecDeque::new(),
                    recv_buf: VecDeque::new(),
                    window: TCP_DEFAULT_WINDOW,
                    retransmit_count: 0,
                    ob_id: 0, nic_id: None, failed: false, peer_isn: 0, reap_pending: false,
                    last_adv_window: TCP_WINDOW_MAX,
                    ack_pending: false, ack_retry_tsc: 0,
                });
                return Some(id);
            }
        }
        if self.connections.len() < TCP_MAX_CONNECTIONS {
            self.connections.push(Some(TcpConnection {
                id, state: TcpState::Closed,
                local: SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
                remote: SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
                send_seq: 0, recv_seq: 0, send_ack: 0,
                send_base: 0, last_tx_tsc: 0, retries: 0, fin_pending: false, port_reserved: false,
                send_buf: VecDeque::new(),
                recv_buf: VecDeque::new(),
                window: TCP_DEFAULT_WINDOW,
                retransmit_count: 0,
                ob_id: 0, nic_id: None, failed: false, peer_isn: 0, reap_pending: false,
                last_adv_window: TCP_WINDOW_MAX,
                ack_pending: false, ack_retry_tsc: 0,
            }));
            Some(id)
        } else {
            None
        }
    }

    pub fn get_connection(&self, id: u32) -> Option<&TcpConnection> {
        self.connections.iter().flatten().find(|c| c.id == id)
    }

    pub fn get_connection_mut(&mut self, id: u32) -> Option<&mut TcpConnection> {
        self.connections.iter_mut().flatten().find(|c| c.id == id)
    }

    pub fn free_connection(&mut self, id: u32) {
        if let Some(idx) = self.connections.iter().position(|s| {
            s.as_ref().is_some_and(|c| c.id == id)
        }) {
            self.connections[idx] = None;
        }
    }

    pub fn allocate_ephemeral_port(&mut self) -> Option<u16> {
        // Draw every ephemeral port from the CSPRNG, skipping the immediately
        // previous port and any port held by a live TCB.
        let last = self.next_ephemeral_port;
        for _ in 0..8192u32 {
            let Some(port) = tcp_random_port() else { return None; };
            if port == last {
                continue;
            }
            if !self.connections.iter().flatten().any(|c| c.local.port == port) {
                self.next_ephemeral_port = port;
                return Some(port);
            }
        }
        None
    }

    pub fn next_ip_id(&mut self) -> u16 {
        let id = self.next_ip_id;
        self.next_ip_id = self.next_ip_id.wrapping_add(1);
        id
    }

    pub fn find_connection_by_addr(&self, local: SocketAddrV4, remote: SocketAddrV4) -> Option<u32> {
        self.connections.iter().flatten().find(|c| {
            c.local == local && c.remote == remote && c.state != TcpState::Closed
        }).map(|c| c.id)
    }

    pub fn find_listener(&self, port: u16) -> Option<u32> {
        self.connections.iter().flatten().find(|c| {
            c.state == TcpState::Listen && c.local.port == port
        }).map(|c| c.id)
    }
}

/// TCP connection table. `PreemptMutex` for the same reason as the socket
/// table: a syscall (IF=0) must not spin forever on a descheduled holder.
pub static TCP: PreemptMutex<TcpControlBlock> = PreemptMutex::new(TcpControlBlock::new());

/// Serialize transmitters: snapshot/send/commit must not interleave across
/// CPUs. Leaf-first lock (never held while taking others in reverse order).
static FLUSH_LOCK: PreemptMutex<()> = PreemptMutex::new(());

fn tsc_per_us() -> u64 {
    (crate::hal::tsc_khz() / 1000).max(1)
}

/// Current TSC, for modules that are not allowed to depend on
/// `boot_benchmark` directly (dependency-graph isolation).
pub fn tcp_now_tsc() -> u64 {
    crate::hal::rdtsc()
}

/// Convert a millisecond timeout into absolute TSC ticks (`ms * 1000µs *
/// cycles/µs`), saturating on overflow. Pure helper so the scale is testable.
pub fn tsc_ticks_from_ms(ms: u64, tsc_per_us: u64) -> u64 {
    ms.saturating_mul(1000).saturating_mul(tsc_per_us)
}

/// High-resolution monotonic time `(tsc, tsc_khz)` (#467).
///
/// Routed through this (baselined) module because `boot_benchmark` may not be
/// imported by `hal`/`syscall` directly (dependency-graph isolation), same
/// precedent as `tcp_deadline_from_ms`. Derive sub-millisecond deltas as
/// `(tsc2 - tsc1) / tsc_khz` ms.
pub fn tcp_high_res_time() -> (u64, u32) {
    let khz = crate::hal::tsc_khz();
    (crate::hal::rdtsc(), khz.min(u32::MAX as u64) as u32)
}

/// TSC ticks in `ms`, for net modules that must not import `boot_benchmark`.
pub fn tcp_ticks_from_ms(ms: u64) -> u64 {
    tsc_ticks_from_ms(ms, tsc_per_us())
}

/// Absolute TSC deadline for a millisecond timeout.
pub fn tcp_deadline_from_ms(ms: u64) -> u64 {
    crate::hal::rdtsc().saturating_add(tsc_ticks_from_ms(ms, tsc_per_us()))
}

/// Resolve the source IP for an outgoing segment.
/// The NIC a TCP connection should send on: its owning socket's bound NIC,
/// else the default NIC (#317).
fn tcp_nic_for(tcp_id: u32) -> Option<u32> {
    let bound = {
        let mgr = crate::net::socket::SOCKET_MANAGER.lock();
        mgr.sockets
            .iter()
            .flatten()
            .find(|s| s.tcp_conn_id == Some(tcp_id))
            .and_then(|s| s.nic_id)
    };
    let stored = if bound.is_none() {
        TCP.lock().get_connection(tcp_id).and_then(|c| c.nic_id)
    } else {
        None
    };
    bound.or(stored).or_else(crate::net::nic::nic_default_id)
}

/// Bind a TCP connection to a NIC choice so orphaned TCBs retain their
/// interface after the owning socket is destroyed.
pub fn tcp_set_nic(tcp_id: u32, nic_id: Option<u32>) {
    if let Some(conn) = TCP.lock().get_connection_mut(tcp_id) {
        conn.nic_id = nic_id;
    }
}


fn resolve_src_ip(remote: Ipv4Addr, local: Ipv4Addr, nic: Option<u32>) -> Ipv4Addr {
    if !local.is_unspecified() {
        return local;
    }
    if remote.is_loopback() {
        return Ipv4Addr::localhost();
    }
    match nic {
        Some(id) => crate::net::nic::nic_get_ip(id).unwrap_or(Ipv4Addr::unspecified()),
        None => Ipv4Addr::unspecified(),
    }
}

/// MAC for a TCP reply/send on `nic`: loopback is synthetic, otherwise the ARP
/// entry for the next hop (gateway-aware, same rule as ICMP), resolved on the
/// same interface (#317).
fn tcp_mac_for(dst: Ipv4Addr, nic: Option<u32>) -> Option<[u8; 6]> {
    if dst.is_loopback() {
        return Some(crate::net::types::MacAddr::loopback().0);
    }
    let id = nic?;
    let target = crate::net::nic::nic_next_hop_for(id, dst)?;
    crate::net::arp::arp_resolve_on(id, target).map(|m| m.0)
}

/// Advertised window from free receive space.
fn adv_window(used: usize) -> u16 {
    TCP_WINDOW_MAX.saturating_sub(used.min(TCP_WINDOW_MAX as usize) as u16)
}

pub fn tcp_alloc_connection() -> Option<u32> {
    TCP.lock().alloc_connection()
}

pub fn tcp_free_connection(id: u32) {
    TCP.lock().free_connection(id);
}

/// Called when the owning socket is destroyed. Free the connection immediately
/// only when it has fully drained (Closed with no buffered/unacked data);
/// otherwise leave it for `tcp_tick` so the still-buffered payload and the FIN
/// are transmitted. Freeing unconditionally silently dropped the last write
/// when an application closed right after `send`.
/// Mark a TCB as owner-destroyed before sending the closing FIN, so a
/// synchronous loopback ACK arriving while the socket is already hidden is
/// still accepted by the orphan path.
pub fn tcp_mark_reap_pending(id: u32) {
    if let Some(c) = TCP.lock().get_connection_mut(id) {
        c.reap_pending = true;
    }
}

pub fn tcp_release_connection(id: u32) {
    let mut tcp = TCP.lock();
    let done = match tcp.get_connection(id) {
        Some(c) => {
            c.state == TcpState::Closed
                && c.send_buf.is_empty()
                && c.send_seq == c.send_base
        }
        None => return,
    };
    if done {
        tcp.free_connection(id);
    } else if let Some(c) = tcp.get_connection_mut(id) {
        // Still draining: let tcp_tick finish transmitting the payload/FIN and
        // reap the connection once it reaches Closed. No application socket
        // can read recv_buf anymore; clear it so orphan ACKs advertise a full
        // receive window instead of a permanently closed one.
        c.recv_buf.clear();
        c.reap_pending = true;
    }
}

/// Reap connections whose owner socket is gone and that have finished closing.
/// Only connections explicitly released with pending data are candidates, so a
/// connection between `tcp_alloc_connection` and `socket_set_tcp_conn` (still
/// unowned, but active) is never touched.
fn orphan_reapable(c: &TcpConnection, now: u64, per_us: u64) -> bool {
    if !c.reap_pending || !c.send_buf.is_empty() {
        return false;
    }
    let finwait2_linger = TCP_RTO_US
        .saturating_mul(TCP_MAX_RETRIES as u64 + 2)
        .saturating_mul(per_us);
    let timewait_linger = TCP_TIMEWAIT_LINGER_US.saturating_mul(per_us);
    match c.state {
        TcpState::Closed => true,
        TcpState::TimeWait => {
            !c.ack_pending
                && now.wrapping_sub(c.last_tx_tsc) >= timewait_linger
        }
        TcpState::FinWait2 => {
            now.wrapping_sub(c.last_tx_tsc) >= finwait2_linger
        }
        _ => false,
    }
}

fn reap_orphans() {
    let mut orphans: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
    let per_us = tsc_per_us();
    {
        let tcp = TCP.lock();
        // Read the clock AFTER acquiring TCP so last_tx_tsc updated by another
        // CPU cannot appear in the future relative to `now` (which wrapping_sub
        // would misread as an expired linger).
        let now = crate::hal::rdtsc();
        for c in tcp.connections.iter().flatten() {
            if orphan_reapable(c, now, per_us) {
                orphans.push(c.id);
            }
        }
    }
    if orphans.is_empty() {
        return;
    }
    let mgr = crate::net::socket::SOCKET_MANAGER.lock();
    for id in orphans {
        let owned = mgr
            .sockets
            .iter()
            .flatten()
            .any(|s| s.tcp_conn_id == Some(id));
        if owned {
            continue;
        }
        // Revalidate under the canonical SOCKET_MANAGER -> TCP order: another
        // CPU may have updated state/deadline after the scan.
        let now = crate::hal::rdtsc();
        let mut tcp = TCP.lock();
        if let Some(c) = tcp.get_connection(id) {
            if orphan_reapable(c, now, per_us) {
                tcp.free_connection(id);
            }
        }
    }
}

pub fn tcp_bind(id: u32, local: SocketAddrV4) -> bool {
    let mut tcp = TCP.lock();
    if let Some(conn) = tcp.get_connection_mut(id) {
        conn.local = local;
        true
    } else {
        false
    }
}

pub fn tcp_listen(id: u32) -> bool {
    let mut tcp = TCP.lock();
    if let Some(conn) = tcp.get_connection_mut(id) {
        if conn.state == TcpState::Closed {
            conn.state = TcpState::Listen;
            return true;
        }
    }
    false
}

/// Validate connect preconditions and reserve the local ephemeral port before
/// the caller publishes the socket tuple / transmits SYN. This avoids losing a
/// synchronous loopback SYN-ACK because socket.local.port was still 0.
pub fn tcp_prepare_local_port(id: u32) -> Option<SocketAddrV4> {
    let mut tcp = TCP.lock();
    let needs_port = {
        let conn = tcp.get_connection(id)?;
        if conn.state != TcpState::Closed {
            return None;
        }
        conn.local.port == 0
    };
    let port = if needs_port { Some(tcp.allocate_ephemeral_port()?) } else { None };
    let conn = tcp.get_connection_mut(id)?;
    if let Some(p) = port {
        conn.local.port = p;
        conn.port_reserved = true;
    }
    Some(conn.local)
}

/// Release a port reserved by `tcp_prepare_local_port` after a failed connect.
/// Only clears the TCB local port while the connection is still Closed and
/// still holds exactly the prepared tuple; never disturbs a handshake won by
/// another thread.
pub fn tcp_cancel_prepared_port(id: u32, prepared: SocketAddrV4) {
    let mut tcp = TCP.lock();
    if let Some(conn) = tcp.get_connection_mut(id) {
        if conn.state == TcpState::Closed && conn.local == prepared {
            conn.local.port = 0;
            conn.port_reserved = false;
        }
    }
}

pub fn tcp_connect(id: u32, remote: SocketAddrV4) -> bool {
    let (local, syn_seq) = {
        let mut tcp = TCP.lock();
        let needs_port = {
            match tcp.get_connection(id) {
                Some(conn) if conn.state == TcpState::Closed => conn.local.port == 0,
                _ => return false,
            }
        };
        let port = if needs_port {
            match tcp.allocate_ephemeral_port() {
                Some(p) => Some(p),
                None => return false,
            }
        } else { None };
        let Some(iss) = tcp_random_u32() else { return false; };
        if let Some(conn) = tcp.get_connection_mut(id) {
            if conn.state != TcpState::Closed { return false; }
            conn.remote = remote;
            if let Some(p) = port {
                conn.local.port = p;
            }
            conn.state = TcpState::SynSent;
            conn.port_reserved = false;
            // Random RFC 6528-style ISN: the SYN below consumes it, so
            // send_seq points past it and the RTO clock starts now.
            conn.send_base = iss;
            conn.send_seq = iss.wrapping_add(1);
            conn.recv_seq = 0;
            conn.send_ack = 0;
            conn.retries = 0;
            conn.fin_pending = false;
            conn.last_tx_tsc = crate::hal::rdtsc();
            (conn.local, conn.send_base)
        } else {
            return false;
        }
    };
    // Best effort: tcp_tick retransmits the SYN on RTO (#486).
    // The SYN consumes send_base; send_seq already points past it.
    send_syn_segment(id, local, remote, syn_seq);
    true
}

/// Transmit a SYN for `id` (initial or retransmit). Returns false when there
/// is no route/MAC yet; the tick retries.
fn send_syn_segment(id: u32, local: SocketAddrV4, remote: SocketAddrV4, seq: u32) -> bool {
    let nic = tcp_nic_for(id);
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return false;
    }
    // Publish the resolved source IP before ARP/MAC resolution: even if the
    // first SYN waits for ARP, the owning socket must match this local IP.
    let mut local = local;
    local.ip = src_ip;
    let changed = {
        let mut tcp = TCP.lock();
        if let Some(conn) = tcp.get_connection_mut(id) {
            let changed = conn.local.ip != src_ip;
            conn.local.ip = src_ip;
            changed
        } else {
            false
        }
    };
    if changed {
        let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
        if let Some(s) = mgr.sockets.iter_mut().flatten()
            .find(|s| s.tcp_conn_id == Some(id))
        {
            if s.local.port == 0 || s.local.port == local.port {
                s.local.ip = src_ip;
            }
        }
    }
    let dst_mac = match tcp_mac_for(remote.ip, nic) {
        Some(m) => m,
        None => return false,
    };
    send_tcp_segment(
        dst_mac, src_ip.0, remote.ip.0,
        local.port, remote.port, seq, 0,
        TCP_FLAG_SYN, adv_window(0), &[], nic,
    )
}

/// Retransmit a SYN-ACK for a server-side connection in `SynReceived`.
/// `seq` is the SYN's sequence (send_base), `ack` the expected client next seq.
pub fn send_synack_segment(local: SocketAddrV4, remote: SocketAddrV4, seq: u32, ack: u32, nic: Option<u32>) -> bool {
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return false;
    }
    let dst_mac = match tcp_mac_for(remote.ip, nic) {
        Some(m) => m,
        None => return false,
    };
    send_tcp_segment(
        dst_mac, src_ip.0, remote.ip.0,
        local.port, remote.port, seq, ack,
        TCP_FLAG_SYN | TCP_FLAG_ACK, adv_window(0), &[], nic,
    )
}

pub fn tcp_send(id: u32, data: &[u8]) -> Result<usize, ()> {
    let mut tcp = TCP.lock();
    let conn = tcp.get_connection_mut(id).ok_or(())?;
    if !matches!(conn.state, TcpState::Established | TcpState::CloseWait) {
        return Err(());
    }
    let available = TCP_SEND_BUF.saturating_sub(conn.send_buf.len());
    let to_send = data.len().min(available);
    if to_send == 0 {
        return Err(());
    }
    conn.send_buf.extend(&data[..to_send]);
    Ok(to_send)
}

pub fn tcp_recv(id: u32, buf: &mut [u8]) -> Result<usize, ()> {
    let mut tcp = TCP.lock();
    let conn = tcp.get_connection_mut(id).ok_or(())?;
    let available = conn.recv_buf.len().min(buf.len());
    if available == 0 {
        // No buffered data: a failed connection reports an error, a peer FIN
        // is EOF (`Ok(0)`), and otherwise nothing has arrived yet (`EAGAIN`).
        if conn.failed {
            return Err(());
        }
        return if read_side_closed(conn.state) { Ok(0) } else { Err(()) };
    }
    for item in buf.iter_mut().take(available) {
        *item = conn.recv_buf.pop_front().unwrap_or(0);
    }
    // Window update: the peer was told the window was (nearly) closed and the
    // application just made room for another full segment. Queue the ACK for
    // `tcp_tick`, which sends it and retries if address resolution is not
    // ready — otherwise the peer only learns from its zero-window probe timer
    // and a bulk download stalls (#721).
    let current_window = adv_window(conn.recv_buf.len());
    if current_window >= TCP_MSS as u16
        && current_window.saturating_sub(conn.last_adv_window) >= TCP_MSS as u16
    {
        conn.ack_pending = true;
    }
    Ok(available)
}

/// True when any TCP TCB (including listeners and draining orphans) owns
/// `port` as its local port. Caller must follow SOCKET_MANAGER -> TCP order.
pub fn tcp_port_in_use(port: u16) -> bool {
    TCP.lock().connections.iter().flatten().any(|c| c.local.port == port)
}

/// True when another TCP TCB binds the exact same local endpoint (IP+port).
pub fn tcp_local_in_use_except(local: SocketAddrV4, exclude_id: Option<u32>) -> bool {
    TCP.lock().connections.iter().flatten().any(|c| {
        if c.local.port != local.port || Some(c.id) == exclude_id {
            return false;
        }
        // Live socket-owned TCBs are covered by the SocketManager check. Only
        // TCBs invisible there (reserved pre-publish ports and draining
        // orphans) need checking here.
        if !(c.port_reserved || c.reap_pending) {
            return false;
        }
        c.local.ip == local.ip
            || (!local.ip.is_unspecified() && c.local.ip.is_unspecified())
            || local.ip.is_unspecified()
    })
}

/// Current local address/port of a TCP connection (port may have been
/// allocated by tcp_connect or resolved during SYN transmission).
pub fn tcp_local_addr(id: u32) -> Option<SocketAddrV4> {
    TCP.lock().get_connection(id).map(|c| c.local)
}

pub fn tcp_get_state(id: u32) -> Option<TcpState> {
    TCP.lock().get_connection(id).map(|c| c.state)
}

/// True once no more payload can arrive for the application: the peer's FIN
/// was consumed, or the connection is gone. Buffered data is read first.
fn read_side_closed(state: TcpState) -> bool {
    // Only the peer's FIN (CloseWait) or a dead connection ends the read side.
    // FinWait1/FinWait2 mean *we* sent FIN; the peer may still send data, and a
    // closed socket reports EOF at the socket layer anyway.
    matches!(
        state,
        TcpState::CloseWait
            | TcpState::Closing
            | TcpState::LastAck
            | TcpState::TimeWait
            | TcpState::Closed
    )
}

/// Free space in the send buffer for `id` (0 when the connection is unknown).
pub fn tcp_send_space(id: u32) -> usize {
    TCP.lock()
        .get_connection(id)
        .map(|c| TCP_SEND_BUF.saturating_sub(c.send_buf.len()))
        .unwrap_or(0)
}

/// True when `id` has application data buffered for reading. Used by the
/// socket wait primitive to avoid blocking on data that already arrived.
pub fn tcp_recv_pending(id: u32) -> bool {
    TCP.lock()
        .get_connection(id)
        .map(|c| !c.recv_buf.is_empty())
        .unwrap_or(false)
}

/// True when retry exhaustion aborted the connection (readers get an error,
/// not a clean EOF).
pub fn tcp_failed(id: u32) -> bool {
    TCP.lock().get_connection(id).is_some_and(|c| c.failed)
}

pub fn tcp_close(id: u32) {
    // Decide under lock, transmit without holding TCP (lock order).
    enum CloseOp {
        None,
        FinNow(SocketAddrV4, SocketAddrV4, u32, u32, u16, TcpState),
        FinLater,
        RstNow(SocketAddrV4, SocketAddrV4, u32, u32),
    }
    let op = {
        let mut tcp = TCP.lock();
        match tcp.get_connection_mut(id) {
            Some(conn) => match conn.state {
                TcpState::Established | TcpState::CloseWait => {
                    let next = if conn.state == TcpState::Established {
                        TcpState::FinWait1
                    } else {
                        TcpState::LastAck
                    };
                    let unsent = conn.send_buf.len().saturating_sub(
                        conn.send_seq.wrapping_sub(conn.send_base) as usize,
                    );
                    if unsent == 0 {
                        let op = CloseOp::FinNow(
                            conn.local, conn.remote,
                            conn.send_seq, conn.recv_seq,
                            adv_window(conn.recv_buf.len()), next,
                        );
                        conn.send_seq = conn.send_seq.wrapping_add(1);
                        conn.state = next;
                        op
                    } else {
                        conn.fin_pending = true;
                        CloseOp::FinLater
                    }
                }
                TcpState::SynReceived => {
                    conn.state = TcpState::Closed;
                    conn.send_buf.clear();
                    conn.send_base = conn.send_seq;
                    conn.fin_pending = false;
                    conn.ack_pending = false;
                    CloseOp::RstNow(
                        conn.local, conn.remote, conn.send_seq, conn.recv_seq,
                    )
                }
                TcpState::SynSent | TcpState::Listen => {
                    conn.state = TcpState::Closed;
                    conn.send_buf.clear();
                    conn.send_base = conn.send_seq;
                    conn.fin_pending = false;
                    conn.ack_pending = false;
                    CloseOp::None
                }
                _ => {
                    conn.state = TcpState::Closed;
                    conn.send_buf.clear();
                    conn.send_base = conn.send_seq;
                    conn.fin_pending = false;
                    conn.ack_pending = false;
                    CloseOp::None
                }
            },
            None => CloseOp::None,
        }
    };
    match op {
        CloseOp::FinNow(local, remote, seq, ack, window, _next) => {
            send_fin_segment(local, remote, seq, ack, window, tcp_nic_for(id));
        }
        CloseOp::RstNow(local, remote, seq, ack) => {
            tcp_send_reset(local, remote, seq, ack, tcp_nic_for(id));
        }
        CloseOp::FinLater | CloseOp::None => {}
    }
}

/// Transmit a FIN for an established/closing connection.
fn send_fin_segment(local: SocketAddrV4, remote: SocketAddrV4, seq: u32, ack: u32, window: u16, nic: Option<u32>) -> bool {
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return false;
    }
    let dst_mac = match tcp_mac_for(remote.ip, nic) {
        Some(m) => m,
        None => return false,
    };
    send_tcp_segment(
        dst_mac, src_ip.0, remote.ip.0,
        local.port, remote.port, seq, ack,
        TCP_FLAG_FIN | TCP_FLAG_ACK, window, &[], nic,
    )
}

/// Transmit an RST for a half-open connection being torn down before/around
/// its SYN-ACK, so the peer does not keep retransmitting to a dead listener.
pub fn tcp_send_reset(
    local: SocketAddrV4,
    remote: SocketAddrV4,
    seq: u32,
    ack: u32,
    nic: Option<u32>,
) -> bool {
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return false;
    }
    let dst_mac = match tcp_mac_for(remote.ip, nic) {
        Some(m) => m,
        None => return false,
    };
    send_tcp_segment(
        dst_mac, src_ip.0, remote.ip.0,
        local.port, remote.port, seq, ack,
        TCP_FLAG_RST | TCP_FLAG_ACK, 0, &[], nic,
    )
}

/// Drive transmits + retransmits for all connections (#486).
/// Called from `net_tick`; safe to call from tests directly.
///
/// Locking: serializes transmitters on FLUSH_LOCK (leaf-first). The TCP table
/// lock is only held for snapshots/commits, never across a send, so the
/// NIC_REGISTRY-first order of the RX path can never deadlock against this.
pub fn tcp_tick() {
    let _flush = FLUSH_LOCK.lock();
    let now = crate::hal::rdtsc();
    let per_us = tsc_per_us();
    struct Work {
        id: u32,
        state: TcpState,
        local: SocketAddrV4,
        remote: SocketAddrV4,
        base: u32,
        next: u32,
        rack: u32,
        rused: usize,
        window: u16,
        unsent_bytes: usize,
        unacked_span: usize,
        retries: u32,
        last_tx: u64,
        fin_pending: bool,
        ack_pending: bool,
        ack_retry: u64,
    }
    // Snapshot (TCP lock held briefly, never across sends).
    let mut jobs: alloc::vec::Vec<Work> = alloc::vec::Vec::new();
    let mut payloads: alloc::vec::Vec<alloc::vec::Vec<u8>> = alloc::vec::Vec::new();
    {
        let tcp = TCP.lock();
        for conn in tcp.connections.iter().flatten() {
            match conn.state {
                TcpState::Established
                | TcpState::CloseWait
                | TcpState::SynSent
                | TcpState::SynReceived
                | TcpState::FinWait1
                | TcpState::FinWait2
                | TcpState::Closing
                | TcpState::LastAck
                | TcpState::TimeWait => {
                    let in_flight =
                        conn.send_seq.wrapping_sub(conn.send_base) as usize;
                    let total = conn.send_buf.len();
                    let unsent = total.saturating_sub(in_flight.min(total));
                    let mut chunk = alloc::vec::Vec::new();
                    if matches!(conn.state, TcpState::Established | TcpState::CloseWait)
                        && unsent > 0
                    {
                        // The peer's advertised window bounds total
                        // unacknowledged bytes, not just this segment (#961).
                        let usable = (conn.window as usize).saturating_sub(in_flight);
                        let n = unsent
                            .min(TCP_MSS)
                            .min(usable);
                        // Copy the first `n` unsent bytes (send_buf holds
                        // unsent + unacked; unacked prefix length = in_flight).
                        let skip = in_flight.min(total);
                        let (a, b) = conn.send_buf.as_slices();
                        let mut left = n;
                        let a_from = skip.min(a.len());
                        let a_take = (a.len() - a_from).min(left);
                        chunk.extend_from_slice(&a[a_from..a_from + a_take]);
                        left -= a_take;
                        if left > 0 {
                            let b_from = skip.saturating_sub(a.len()).min(b.len());
                            let b_take = (b.len() - b_from).min(left);
                            chunk.extend_from_slice(&b[b_from..b_from + b_take]);
                        }
                    }
                    jobs.push(Work {
                        id: conn.id,
                        state: conn.state,
                        local: conn.local,
                        remote: conn.remote,
                        base: conn.send_base,
                        next: conn.send_seq,
                        rack: conn.recv_seq,
                        rused: conn.recv_buf.len(),
                        window: conn.window,
                        unsent_bytes: unsent,
                        unacked_span: conn
                            .send_seq
                            .wrapping_sub(conn.send_base)
                            as usize,
                        retries: conn.retries,
                        last_tx: conn.last_tx_tsc,
                        fin_pending: conn.fin_pending,
                        ack_pending: conn.ack_pending,
                        ack_retry: conn.ack_retry_tsc,
                    });
                    payloads.push(chunk);
                }
                _ => {}
            }
        }
    }
    let rto_ticks = TCP_RTO_US.saturating_mul(per_us);
    for (job, chunk) in jobs.iter().zip(payloads.iter()) {
        let expired = now.wrapping_sub(job.last_tx) >= rto_ticks;
        // Bound interface for this connection (#317).
        let nic = tcp_nic_for(job.id);
        if job.state == TcpState::TimeWait {
            if job.ack_pending {
                // Retry the final ACK to the peer's FIN within a bounded budget.
                if job.retries >= TCP_MAX_RETRIES {
                    let _ = close_quiet_if_unchanged(
                        job.id, job.state, job.last_tx, job.retries,
                    );
                    continue;
                }
                if now.wrapping_sub(job.ack_retry)
                    >= TCP_ACK_RETRY_US.saturating_mul(per_us)
                {
                    if send_window_ack(job.id) {
                        // Start the TIME_WAIT linger after the ACK is sent.
                        touch_tx(job.id, now, 0);
                    } else {
                        touch_ack_retry(job.id, now);
                        touch_tx(job.id, now, job.retries + 1);
                    }
                }
                continue;
            }
            if now.wrapping_sub(job.last_tx)
                >= TCP_TIMEWAIT_LINGER_US.saturating_mul(per_us)
            {
                let _ = close_quiet_if_unchanged(
                    job.id, job.state, job.last_tx, job.retries,
                );
            }
            continue;
        }
        // SYN (re)transmit while unanswered.
        if job.state == TcpState::SynSent {
            if job.unacked_span > 0 && expired {
                if job.retries >= TCP_MAX_RETRIES {
                    let _ = close_dead_if_unchanged(job.id, job.state, job.last_tx, job.retries);
                    continue;
                }
                let _ = send_syn_segment(job.id, job.local, job.remote, job.base);
                touch_tx(job.id, now, job.retries + 1);
            }
            continue;
        }
        // SYN-ACK (re)transmit while the final ACK is missing. Without this a
        // server whose SYN-ACK was lost parks in SynReceived forever and any
        // accept/read waiter never wakes.
        if job.state == TcpState::SynReceived {
            if job.unacked_span > 0 && expired {
                if job.retries >= TCP_MAX_RETRIES {
                    let _ = close_dead_if_unchanged(job.id, job.state, job.last_tx, job.retries);
                    continue;
                }
                let _ = send_synack_segment(job.local, job.remote, job.base, job.rack, nic);
                touch_tx(job.id, now, job.retries + 1);
            }
            continue;
        }
        // Fresh data flush.
        if !chunk.is_empty() {
            let src_ip = resolve_src_ip(job.remote.ip, job.local.ip, nic);
            let sent = if !src_ip.is_unspecified() {
                if let Some(dst_mac) = tcp_mac_for(job.remote.ip, nic) {
                    let win = adv_window(job.rused);
                    let len = chunk.len() as u32;
                    let after = job.next.wrapping_add(len);
                    if begin_sent(job.id, job.next, len) {
                        let ok = send_tcp_segment(
                            dst_mac, src_ip.0, job.remote.ip.0,
                            job.local.port, job.remote.port,
                            job.next, job.rack,
                            TCP_FLAG_PSH | TCP_FLAG_ACK, win,
                            chunk, nic,
                        );
                        if ok {
                            confirm_sent(job.id, after, now);
                        } else {
                            rollback_sent(job.id, after, job.next);
                        }
                        ok
                    } else { false }
                } else { false }
            } else { false };
            if !sent && expired {
                if job.retries >= TCP_MAX_RETRIES {
                    let _ = close_dead_if_unchanged(job.id, job.state, job.last_tx, job.retries);
                    continue;
                }
                touch_tx(job.id, now, job.retries + 1);
            }
        } else if job.unsent_bytes > 0
            && job.window == 0
            && job.unacked_span == 0
            && expired
        {
            // Zero-window peer: probe once per RTO to elicit a window update,
            // with the same bounded retry budget as data retransmission.
            if job.retries >= TCP_MAX_RETRIES {
                let _ = close_dead_if_unchanged(job.id, job.state, job.last_tx, job.retries);
                continue;
            }
            let _ = send_zero_window_probe(
                job.local, job.remote, job.next, job.rack,
                adv_window(job.rused), nic,
            );
            touch_tx(job.id, now, job.retries + 1);
        }
        // FIN once all data is out. Advance SND.NXT/state BEFORE transmitting
        // so a synchronous loopback ACK is accepted, and let RTO retransmit
        // the FIN if the initial transmission fails.
        if job.fin_pending && job.unsent_bytes == 0 {
            let next_state = if job.state == TcpState::Established {
                Some(TcpState::FinWait1)
            } else if job.state == TcpState::CloseWait {
                Some(TcpState::LastAck)
            } else {
                None
            };
            if let Some(next_state) = next_state {
                if let Some((local, remote, seq, ack, window)) = begin_fin(
                    job.id, job.state, job.next, next_state, now,
                ) {
                    let _ = send_fin_segment(
                        local, remote, seq, ack, window, nic,
                    );
                }
            }
        }
        // RTO retransmit of the oldest unacked span (data and/or FIN).
        if job.unacked_span > 0 && expired {
            if job.retries >= TCP_MAX_RETRIES {
                let _ = close_dead_if_unchanged(job.id, job.state, job.last_tx, job.retries);
                continue;
            }
            retransmit_oldest(job.id, job.retries, now);
        }
        // Pending ACK / window update: keep retrying until it is on the wire.
        // Losing it silently stalled bulk downloads (#721).
        if job.ack_pending
            && matches!(
                job.state,
                TcpState::Established
                    | TcpState::CloseWait
                    | TcpState::FinWait1
                    | TcpState::FinWait2
            )
            && now.wrapping_sub(job.ack_retry) >= TCP_ACK_RETRY_US.saturating_mul(per_us)
        {
            if !send_window_ack(job.id) {
                touch_ack_retry(job.id, now);
            }
        }
    }
    // Free connections that drained after their socket was destroyed.
    reap_orphans();
}

/// Snapshot helpers: brief TCP critical sections (FLUSH_LOCK already held).
/// Advance SND.NXT for a data segment before transmitting it so a synchronous
/// loopback ACK observes the correct in-flight range.
fn begin_sent(id: u32, expect_next: u32, len: u32) -> bool {
    let mut tcp = TCP.lock();
    let Some(conn) = tcp.get_connection_mut(id) else { return false; };
    if conn.send_seq != expect_next {
        return false;
    }
    conn.send_seq = conn.send_seq.wrapping_add(len);
    true
}

fn confirm_sent(id: u32, expected_after: u32, now: u64) {
    let mut tcp = TCP.lock();
    if let Some(conn) = tcp.get_connection_mut(id) {
        if conn.send_seq == expected_after {
            conn.last_tx_tsc = now;
            conn.retries = 0;
        }
    }
}

fn rollback_sent(id: u32, expected_after: u32, expected_before: u32) {
    let mut tcp = TCP.lock();
    if let Some(conn) = tcp.get_connection_mut(id) {
        if conn.send_seq == expected_after {
            conn.send_seq = expected_before;
        }
    }
}

/// Atomically advance SND.NXT/state for a deferred FIN before transmitting it.
/// Revalidates against concurrent FIN/close transitions; if the peer's FIN
/// arrived after the snapshot, our FIN moves CloseWait to LastAck.
pub(crate) fn begin_fin(
    id: u32,
    expected_state: TcpState,
    expected_next: u32,
    next_state: TcpState,
    now: u64,
) -> Option<(SocketAddrV4, SocketAddrV4, u32, u32, u16)> {
    let mut tcp = TCP.lock();
    let conn = tcp.get_connection_mut(id)?;
    if !conn.fin_pending || conn.send_seq != expected_next {
        return None;
    }
    let target = if conn.state == expected_state {
        next_state
    } else if expected_state == TcpState::Established && conn.state == TcpState::CloseWait {
        TcpState::LastAck
    } else {
        return None;
    };
    let coords = (
        conn.local,
        conn.remote,
        conn.send_seq,
        conn.recv_seq,
        adv_window(conn.recv_buf.len()),
    );
    conn.send_seq = conn.send_seq.wrapping_add(1);
    conn.state = target;
    conn.fin_pending = false;
    conn.last_tx_tsc = now;
    conn.retries = 0;
    Some(coords)
}

/// Record the receive window carried by an ACK we just transmitted.
///
/// The application may drain more data while the ACK is being transmitted.
/// Re-check the current receive window against the advertised one so a stale
/// data ACK never clears a pending window update; otherwise the peer can stay
/// parked on a small/zero window until its zero-window probe timer fires.
pub(crate) fn commit_adv_window(id: u32, window: u16) {
    if let Some(conn) = TCP.lock().get_connection_mut(id) {
        conn.last_adv_window = window;
        let current = adv_window(conn.recv_buf.len());
        let need_update = current >= TCP_MSS as u16
            && current.saturating_sub(window) >= TCP_MSS as u16;
        conn.ack_pending = need_update;
        if need_update {
            conn.ack_retry_tsc = 0;
        }
    }
}

/// Queue a pure ACK (data ACK or window update) that could not be sent yet.
fn mark_ack_pending(id: u32) {
    if let Some(conn) = TCP.lock().get_connection_mut(id) {
        conn.ack_pending = true;
        conn.ack_retry_tsc = 0;
    }
}

fn touch_ack_retry(id: u32, now: u64) {
    if let Some(conn) = TCP.lock().get_connection_mut(id) {
        conn.ack_retry_tsc = now;
    }
}

/// Transmit a pure ACK advertising the current receive window. Returns false
/// when it cannot be sent yet (no MAC/NIC); the caller keeps it pending.
fn send_window_ack(id: u32) -> bool {
    let (local, remote, seq, ack, window, state) = {
        let tcp = TCP.lock();
        let Some(conn) = tcp.get_connection(id) else { return true };
        (
            conn.local,
            conn.remote,
            conn.send_seq,
            conn.recv_seq,
            adv_window(conn.recv_buf.len()),
            conn.state,
        )
    };
    // Nothing to advertise once the connection is gone or fully closed.
    if !matches!(
        state,
        TcpState::Established
            | TcpState::CloseWait
            | TcpState::FinWait1
            | TcpState::FinWait2
            | TcpState::TimeWait
    ) {
        if let Some(conn) = TCP.lock().get_connection_mut(id) {
            conn.ack_pending = false;
        }
        return true;
    }
    let nic = tcp_nic_for(id);
    let Some(dst_mac) = tcp_mac_for(remote.ip, nic) else { return false };
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return false;
    }
    if send_tcp_segment(
        dst_mac, src_ip.0, remote.ip.0,
        local.port, remote.port, seq, ack,
        TCP_FLAG_ACK, window, &[], nic,
    ) {
        commit_adv_window(id, window);
        true
    } else {
        false
    }
}

/// Retransmit a pure ACK for the current connection state (e.g. answer a
/// retransmitted SYN-ACK after the client already entered Established).
pub fn tcp_resend_ack(id: u32) {
    if !send_window_ack(id) {
        mark_ack_pending(id);
    }
}

/// Send a zero-window probe (one duplicate byte at SND.NXT-1) so the peer
/// re-announces its window instead of silently stalling pending data.
fn send_zero_window_probe(
    local: SocketAddrV4,
    remote: SocketAddrV4,
    seq: u32,
    ack: u32,
    window: u16,
    nic: Option<u32>,
) -> bool {
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return false;
    }
    let Some(dst_mac) = tcp_mac_for(remote.ip, nic) else { return false; };
    send_tcp_segment(
        dst_mac, src_ip.0, remote.ip.0,
        local.port, remote.port, seq.wrapping_sub(1), ack,
        TCP_FLAG_ACK, window, b"\0", nic,
    )
}

fn touch_tx(id: u32, now: u64, retries: u32) {
    let mut tcp = TCP.lock();
    if let Some(conn) = tcp.get_connection_mut(id) {
        conn.last_tx_tsc = now;
        conn.retries = retries;
    }
}

/// Atomically mark a TCB closed if it still matches the optional snapshot.
fn mark_dead(
    id: u32,
    expected: Option<(TcpState, u64, u32)>,
    failed: bool,
) -> bool {
    let mut tcp = TCP.lock();
    let Some(conn) = tcp.get_connection_mut(id) else { return false; };
    if let Some((state, last_tx, retries)) = expected {
        if conn.state != state || conn.last_tx_tsc != last_tx || conn.retries != retries {
            return false;
        }
    }
    // Retry exhaustion discards the dead stream; clear buffered data and align
    // sequence state so an orphan can be released/reaped.
    conn.state = TcpState::Closed;
    conn.failed = failed;
    conn.send_buf.clear();
    conn.send_base = conn.send_seq;
    conn.fin_pending = false;
    conn.ack_pending = false;
    true
}

fn close_dead_if_unchanged(id: u32, state: TcpState, last_tx: u64, retries: u32) -> bool {
    let marked = mark_dead(id, Some((state, last_tx, retries)), true);
    if marked {
        close_dead_cleanup(id);
    }
    marked
}

/// Finish a gracefully completed TIME_WAIT connection without marking it as
/// failed, so readers still observe clean EOF.
fn close_quiet_if_unchanged(id: u32, state: TcpState, last_tx: u64, retries: u32) -> bool {
    let marked = mark_dead(id, Some((state, last_tx, retries)), false);
    if marked {
        close_dead_cleanup(id);
    }
    marked
}

fn close_dead_cleanup(id: u32) {
    let (dropped_children, wake) = {
        let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
        let ids: alloc::vec::Vec<u32> = mgr.sockets.iter().flatten()
            .filter(|s| s.tcp_conn_id == Some(id))
            .map(|s| s.id)
            .collect();
        let mut dropped = alloc::vec::Vec::new();
        let mut wake = alloc::vec::Vec::new();
        for sid in ids {
            let lid = mgr.get_socket(sid).and_then(|s| s.listener_id);
            let in_backlog = lid.is_some_and(|lid| {
                mgr.get_socket(lid)
                    .is_some_and(|l| l.accept_backlog.contains(&sid))
            });
            if in_backlog {
                if let Some(lid) = lid {
                    if let Some(l) = mgr.get_socket_mut(lid) {
                        l.accept_backlog.retain(|&x| x != sid);
                    }
                }
                dropped.push(sid);
            } else if let Some(slot) = mgr.get_socket_mut(sid) {
                slot.direction = crate::net::types::SocketDirection::Closed;
                wake.push(sid);
            }
        }
        (dropped, wake)
    };
    for sid in dropped_children {
        crate::net::socket::socket_free(sid);
    }
    if wake.is_empty() {
        return;
    }
    let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
    // A failed connection must surface (not hang) to any waiter.
    for sid in wake {
        if mgr.get_socket(sid).is_some() {
            mgr.wake_socket_connect_waiters(sid);
            mgr.wake_socket_accept_waiters(sid);
            mgr.wake_socket_readers(sid);
            mgr.wake_socket_writers(sid);
        }
    }
}

/// Retransmit the oldest unacked span (payload tail and/or FIN).
/// Reads sequence numbers and payload under one TCP lock so a concurrent
/// partial ACK cannot leave new bytes paired with a stale sequence number.
fn retransmit_oldest(id: u32, retries: u32, now: u64) {
    struct Snap {
        local: SocketAddrV4,
        remote: SocketAddrV4,
        base: u32,
        next: u32,
        rack: u32,
        rused: usize,
        state: TcpState,
        payload: Vec<u8>,
    }
    let snap = {
        let tcp = TCP.lock();
        let Some(conn) = tcp.get_connection(id) else { return; };
        let span = conn.send_seq.wrapping_sub(conn.send_base) as usize;
        if span == 0 {
            return;
        }
        let n = span.min(TCP_MSS).min(conn.send_buf.len());
        let payload: Vec<u8> = conn.send_buf.iter().take(n).copied().collect();
        Snap {
            local: conn.local,
            remote: conn.remote,
            base: conn.send_base,
            next: conn.send_seq,
            rack: conn.recv_seq,
            rused: conn.recv_buf.len(),
            state: conn.state,
            payload,
        }
    };
    // A FIN was transmitted iff we left a pre-FIN state; it occupies
    // [next - 1, next). CloseWait has not sent our FIN yet (only the peer's),
    // so retransmitting its data must never add FIN.
    let fin_here = matches!(
        snap.state,
        TcpState::FinWait1 | TcpState::Closing | TcpState::LastAck
    ) && snap.base
        .wrapping_add(snap.payload.len() as u32)
        .wrapping_add(1) == snap.next;
    let mut flags = TCP_FLAG_ACK;
    if !snap.payload.is_empty() {
        flags |= TCP_FLAG_PSH;
    }
    if fin_here {
        flags |= TCP_FLAG_FIN;
    }
    if snap.payload.is_empty() && !fin_here {
        return;
    }
    let nic = tcp_nic_for(id);
    let src_ip = resolve_src_ip(snap.remote.ip, snap.local.ip, nic);
    if src_ip.is_unspecified() {
        touch_tx(id, now, retries + 1);
        return;
    }
    let dst_mac = match tcp_mac_for(snap.remote.ip, nic) {
        Some(m) => m,
        None => {
            touch_tx(id, now, retries + 1);
            return;
        }
    };
    let _ = send_tcp_segment(
        dst_mac, src_ip.0, snap.remote.ip.0,
        snap.local.port, snap.remote.port, snap.base, snap.rack,
        flags, adv_window(snap.rused),
        &snap.payload, nic,
    );
    touch_tx(id, now, retries + 1);
}

#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct TcpPacket {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq_num: u32,
    pub ack_num: u32,
    pub data_offset: u8,
    pub flags: u8,
    pub window_size: u16,
    pub checksum: u16,
    pub urgent_ptr: u16,
}

pub fn compute_tcp_checksum_raw(src: [u8; 4], dst: [u8; 4], segment: &[u8]) -> u16 {
    let mut sum = 0u32;
    sum = sum.wrapping_add((src[0] as u32) << 8 | src[1] as u32);
    sum = sum.wrapping_add((src[2] as u32) << 8 | src[3] as u32);
    sum = sum.wrapping_add((dst[0] as u32) << 8 | dst[1] as u32);
    sum = sum.wrapping_add((dst[2] as u32) << 8 | dst[3] as u32);
    sum = sum.wrapping_add(IPV4_PROTO_TCP as u32);
    sum = sum.wrapping_add(segment.len() as u32);
    let mut i = 0;
    while i + 1 < segment.len() {
        let word = u16::from_be_bytes([segment[i], segment[i + 1]]);
        sum = sum.wrapping_add(word as u32);
        i += 2;
    }
    if i < segment.len() {
        sum = sum.wrapping_add((segment[i] as u32) << 8);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let cs = !(sum as u16);
    if cs == 0 { 0xFFFF } else { cs }
}

/// Verify a received TCP segment's checksum (pseudo-header + header + payload).
/// `segment` is the TCP header and payload, bounded by the IPv4 total length.
pub fn tcp_checksum_valid(src_ip: [u8; 4], dst_ip: [u8; 4], segment: &[u8]) -> bool {
    let mut sum = 0u32;
    sum = sum.wrapping_add((src_ip[0] as u32) << 8 | src_ip[1] as u32);
    sum = sum.wrapping_add((src_ip[2] as u32) << 8 | src_ip[3] as u32);
    sum = sum.wrapping_add((dst_ip[0] as u32) << 8 | dst_ip[1] as u32);
    sum = sum.wrapping_add((dst_ip[2] as u32) << 8 | dst_ip[3] as u32);
    sum = sum.wrapping_add(IPV4_PROTO_TCP as u32);
    sum = sum.wrapping_add(segment.len() as u32);
    let mut i = 0;
    while i + 1 < segment.len() {
        sum = sum.wrapping_add(u16::from_be_bytes([segment[i], segment[i + 1]]) as u32);
        i += 2;
    }
    if i < segment.len() {
        sum = sum.wrapping_add((segment[i] as u32) << 8);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    (sum as u16) == 0xFFFF
}

pub fn build_tcp_segment(src_ip: [u8; 4], dst_ip: [u8; 4], src_port: u16, dst_port: u16,
    seq_num: u32, ack_num: u32, flags: u8, window_size: u16, payload: &[u8]) -> Vec<u8>
{
    let hdr_size = 20usize;
    let seg = TcpPacket {
        src_port: src_port.to_be(),
        dst_port: dst_port.to_be(),
        seq_num: seq_num.to_be(),
        ack_num: ack_num.to_be(),
        data_offset: ((hdr_size / 4) as u8) << 4,
        flags,
        window_size: window_size.to_be(),
        checksum: 0,
        urgent_ptr: 0,
    };
    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(
            &seg as *const TcpPacket as *const u8,
            hdr_size,
        )
    };
    let mut segment = Vec::with_capacity(hdr_size + payload.len());
    segment.extend_from_slice(hdr_bytes);
    segment.extend_from_slice(payload);
    let cs = compute_tcp_checksum_raw(src_ip, dst_ip, &segment);
    segment[16] = (cs >> 8) as u8;
    segment[17] = (cs & 0xFF) as u8;
    segment
}

pub fn send_tcp_segment(dst_mac: [u8; 6], src_ip: [u8; 4], dst_ip: [u8; 4],
    src_port: u16, dst_port: u16, seq: u32, ack: u32, flags: u8, win: u16, payload: &[u8],
    nic: Option<u32>) -> bool
{
    let segment = build_tcp_segment(src_ip, dst_ip, src_port, dst_port, seq, ack, flags, win, payload);
    let ip_payload_len = segment.len();
    let ip_hdr = crate::net::ipv4::build_ipv4_header(
        crate::net::types::Ipv4Addr(src_ip),
        crate::net::types::Ipv4Addr(dst_ip),
        IPV4_PROTO_TCP,
        ip_payload_len,
        0,
    );
    let ip_bytes = unsafe {
        core::slice::from_raw_parts(
            &ip_hdr as *const Ipv4Header as *const u8,
            IPV4_HDR_MIN_LEN,
        )
    };
    let mut ip_pkt = Vec::with_capacity(IPV4_HDR_MIN_LEN + ip_payload_len);
    ip_pkt.extend_from_slice(ip_bytes);
    ip_pkt.extend_from_slice(&segment);

    // Loopback (#484): 127/8 never resolves ARP nor touches a NIC. The frame
    // re-enters through the single dispatch path via loopback_pump().
    if crate::net::types::Ipv4Addr(dst_ip).is_loopback() {
        let mac = crate::net::types::MacAddr::loopback();
        let frame = crate::net::ethernet::build_ethernet_frame(
            mac, mac,
            crate::net::ethernet::ETH_TYPE_IPV4, &ip_pkt,
        );
        if crate::net::loopback::loopback_send(&frame).is_err() {
            return false;
        }
        crate::net::loopback::loopback_pump();
        return true;
    }

    let nic_id = match nic.or_else(crate::net::nic::nic_default_id) {
        Some(id) => id,
        None => return false,
    };
    let Some(src_mac) = crate::net::nic::nic_mac(nic_id) else { return false; };

    let frame = crate::net::ethernet::build_ethernet_frame(
        crate::net::types::MacAddr(dst_mac), src_mac,
        crate::net::ethernet::ETH_TYPE_IPV4, &ip_pkt,
    );
    crate::net::nic::nic_send_packet(nic_id, &frame).is_ok()
}

/// Parse a raw TCP segment (starting at the TCP header, no IP/ETH).
/// Returns (src_port, dst_port, seq, ack, flags, window, payload).
pub fn parse_tcp_segment(data: &[u8]) -> Option<(u16, u16, u32, u32, u8, u16, &[u8])> {
    if data.len() < 20 { return None; }
    let src_port = u16::from_be_bytes([data[0], data[1]]);
    let dst_port = u16::from_be_bytes([data[2], data[3]]);
    let seq = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let ack = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    let data_offset = (data[12] >> 4) as usize * 4;
    let flags = data[13];
    let window = u16::from_be_bytes([data[14], data[15]]);
    // AUDIT-006 / #814: the data-offset nibble is attacker-controlled and can
    // point past the captured segment. Validate it before slicing, otherwise a
    // single malformed packet panics the kernel (remote DoS).
    if data_offset < 20 || data_offset > data.len() {
        return None;
    }
    Some((src_port, dst_port, seq, ack, flags, window, &data[data_offset..]))
}

/// Send SYN-ACK in response to an incoming SYN on a listening socket.
/// Caller must NOT hold SOCKET_MANAGER (briefly taken inside). Sets the
/// connection to SynReceived; the completing ACK moves it to Established.
pub fn tcp_send_syn_ack(socket_id: usize, src_port: u16, dst_port: u16, their_seq: u32, src_ip: [u8; 4], dst_ip: [u8; 4]) {
    let Some(my_seq) = tcp_random_u32() else { return; };
    let tcp_id = {
        let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
        let sock = match mgr.sockets.get_mut(socket_id).and_then(|s| s.as_mut()) {
            Some(s) => s,
            None => return,
        };
        // Only answer SYNs on listening sockets with a live connection.
        let tcp_id = match sock.tcp_conn_id {
            Some(id) => id,
            None => return,
        };
        let listen = {
            let tcp = TCP.lock();
            matches!(
                tcp.get_connection(tcp_id).map(|c| c.state),
                Some(crate::net::types::TcpState::Listen)
            )
        };
        if !listen {
            return;
        }
        sock.local.port = src_port;
        sock.remote.port = dst_port;
        sock.direction = crate::net::types::SocketDirection::Connected;
        tcp_id
    };
    {
        let mut tcp = TCP.lock();
        if let Some(conn) = tcp.get_connection_mut(tcp_id) {
            conn.state = crate::net::types::TcpState::SynReceived;
            // Params come from the received SYN: src = peer, dst = us (#486:
            // without these the server side has no route back for data/FIN).
            conn.remote.ip = crate::net::types::Ipv4Addr(src_ip);
            conn.local.ip = crate::net::types::Ipv4Addr(dst_ip);
            // Handler params are named from the SYN's perspective: src_port
            // is our (server) port, dst_port the peer's.
            conn.local.port = src_port;
            conn.remote.port = dst_port;
            conn.peer_isn = their_seq;
            conn.recv_seq = their_seq.wrapping_add(1);
            conn.send_base = my_seq;
            conn.send_seq = my_seq.wrapping_add(1);
            conn.retries = 0;
            conn.last_tx_tsc = crate::hal::rdtsc();
        }
    }
    // The reply must travel us -> peer. `dst_ip` is our address (the SYN's
    // destination) and `src_ip` is the peer's; resolving the MAC of `dst_ip`
    // (us) would ARP our own address and silently drop the SYN-ACK. Loopback
    // masked this because both addresses are 127.0.0.1.
    let dst_mac = match tcp_mac_for(crate::net::types::Ipv4Addr(src_ip), None) {
        Some(m) => m,
        None => return,
    };
    send_tcp_segment(dst_mac, dst_ip, src_ip, src_port, dst_port,
        my_seq, their_seq.wrapping_add(1), TCP_FLAG_SYN | TCP_FLAG_ACK, adv_window(0), &[], None);
}

/// Apply ACK bookkeeping to one connection. Returns
/// `(became_established, space_freed, handshake_ack_coords)`.
fn apply_ack_state(
    conn: &mut TcpConnection,
    their_seq: u32,
    their_ack: u32,
    window: u16,
    now: u64,
) -> (bool, bool, Option<(SocketAddrV4, SocketAddrV4, u32, u32)>) {
    use crate::net::types::TcpState;
    let mut became_established = false;
    let mut space_freed = false;
    let mut hs_ack = None;
    match conn.state {
        TcpState::SynSent => {
            // Our SYN consumed send_base; expect its ACK.
            if their_ack == conn.send_seq {
                conn.send_base = their_ack;
                conn.peer_isn = their_seq;
                conn.recv_seq = their_seq.wrapping_add(1);
                conn.window = window;
                conn.state = TcpState::Established;
                became_established = true;
                hs_ack = Some((conn.local, conn.remote, conn.send_seq, conn.recv_seq));
            }
        }
        TcpState::SynReceived => {
            if their_ack == conn.send_seq {
                // Our SYN+ACK is acked: advance past it, like SynSent.
                // Otherwise a phantom in-flight byte corrupts the
                // unsent math for everything sent afterwards (#486).
                conn.send_base = their_ack;
                conn.state = TcpState::Established;
                became_established = true;
            }
            conn.window = window;
        }
        TcpState::Established
        | TcpState::FinWait1
        | TcpState::FinWait2
        | TcpState::CloseWait
        | TcpState::Closing
        | TcpState::LastAck => {
            // Wraparound-safe window check: `acked` must be in (0, in_flight].
            // Plain `>`/`<=` break once sequence numbers wrap past u32::MAX.
            let acked = their_ack.wrapping_sub(conn.send_base);
            let in_flight = conn.send_seq.wrapping_sub(conn.send_base);
            if acked != 0 && acked <= in_flight {
                let acked = acked as usize;
                let drop_n = acked.min(conn.send_buf.len());
                conn.send_buf.drain(..drop_n);
                conn.send_base = their_ack;
                conn.last_tx_tsc = now;
                conn.retries = 0;
                space_freed = true;
            }
            conn.window = window;
            if conn.state == TcpState::FinWait1 && their_ack == conn.send_seq {
                conn.state = TcpState::FinWait2;
            } else if conn.state == TcpState::LastAck && their_ack == conn.send_seq {
                conn.state = TcpState::Closed;
                conn.ack_pending = false;
            } else if conn.state == TcpState::Closing && their_ack == conn.send_seq {
                // Simultaneous close: keep TIME_WAIT so a retransmitted peer
                // FIN (if our ACK was lost) can still be answered.
                conn.state = TcpState::TimeWait;
                conn.last_tx_tsc = now;
            }
        }
        _ => {}
    }
    (became_established, space_freed, hs_ack)
}

/// Process an ACK for an orphaned TCP connection (owning socket already
/// destroyed, `reap_pending` set). Updates FIN state and reaps if complete.
pub fn tcp_handle_ack_orphan(
    tcp_id: u32,
    their_seq: u32,
    their_ack: u32,
    window: u16,
) {
    let now = crate::hal::rdtsc();
    {
        let mut tcp = TCP.lock();
        let Some(conn) = tcp.get_connection_mut(tcp_id) else { return };
        if !conn.reap_pending {
            return;
        }
        let _ = apply_ack_state(conn, their_seq, their_ack, window, now);
    }
    // Reaping is deferred to the caller after it processes any FIN carried in
    // the same segment (ACK|FIN must not free the connection before its FIN).
}

/// Advance an orphan's receive sequence for in-order payload and ACK it so a
/// FIN carried in the same segment can be consumed afterwards.
pub fn tcp_orphan_consume_data(tcp_id: u32, seq: u32, len: usize) {
    let reply = {
        let mut tcp = TCP.lock();
        let Some(conn) = tcp.get_connection_mut(tcp_id) else { return };
        if !conn.reap_pending {
            return;
        }
        if seq == conn.recv_seq {
            conn.recv_seq = conn.recv_seq.wrapping_add(len as u32);
        }
        (
            conn.local,
            conn.remote,
            conn.send_seq,
            conn.recv_seq,
            adv_window(conn.recv_buf.len()),
        )
    };
    let (local, remote, send_seq, recv_seq, window) = reply;
    let nic = tcp_nic_for(tcp_id);
    let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
    if src_ip.is_unspecified() {
        return;
    }
    if let Some(dst_mac) = tcp_mac_for(remote.ip, nic) {
        let _ = send_tcp_segment(
            dst_mac, src_ip.0, remote.ip.0,
            local.port, remote.port, send_seq, recv_seq,
            TCP_FLAG_ACK, window, &[], nic,
        );
    }
}

/// Reap any orphan connections whose FIN/close completed.
pub fn tcp_reap_orphans() {
    reap_orphans();
}

/// Handle an incoming ACK (#486). Caller must NOT hold SOCKET_MANAGER.
/// Advances the send window, completes handshakes, and steps FIN states.
/// Validates the exact socket public id + TCP id under SOCKET_MANAGER while
/// updating TCP state so slot reuse or destruction cannot redirect the ACK.
pub fn tcp_handle_ack(
    socket_id: u32,
    tcp_id: u32,
    their_seq: u32,
    their_ack: u32,
    window: u16,
) {
    let now = crate::hal::rdtsc();
    let (became_established, space_freed, hs_ack) = {
        // Canonical order: SOCKET_MANAGER -> TCP (also used by socket_free).
        let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
        let sid = match mgr.get_socket(socket_id) {
            Some(s) if s.tcp_conn_id == Some(tcp_id) => s.id,
            _ => return,
        };
        let (became_established, space_freed, hs_ack) = {
            let mut tcp = TCP.lock();
            let conn = match tcp.get_connection_mut(tcp_id) {
                Some(c) => c,
                None => return,
            };
            apply_ack_state(conn, their_seq, their_ack, window, now)
        };
        if became_established {
            if let Some(sock) = mgr.get_socket_mut(sid) {
                sock.direction = crate::net::types::SocketDirection::Connected;
            }
            mgr.wake_socket_connect_waiters(sid);
            mgr.wake_socket_accept_waiters(sid);
            mgr.wake_socket_readers(sid);
            // Accepted connections wake their listener's accept waiters so a
            // blocked `accept` can pick the now-established connection.
            if let Some(listener_id) = mgr.get_socket(sid).and_then(|s| s.listener_id) {
                mgr.wake_socket_accept_waiters(listener_id);
            }
        }
        if space_freed {
            mgr.wake_socket_writers(sid);
        }
        (became_established, space_freed, hs_ack)
    };
    let _ = (became_established, space_freed);
    // Completing handshake ACK (no locks held).
    if let Some((local, remote, seq, ack)) = hs_ack {
        let nic = tcp_nic_for(tcp_id);
        let src_ip = resolve_src_ip(remote.ip, local.ip, nic);
        if !src_ip.is_unspecified() {
            if let Some(dst_mac) = tcp_mac_for(remote.ip, nic) {
                send_tcp_segment(
                    dst_mac, src_ip.0, remote.ip.0,
                    local.port, remote.port, seq, ack,
                    TCP_FLAG_ACK, adv_window(0), &[], nic,
                );
            }
        }
    }
}

/// Handle incoming payload in Established state: store, ACK, wake readers.
/// Returns true when data was accepted. Caller must NOT hold SOCKET_MANAGER.
pub fn tcp_handle_data(
    tcp_id: u32,
    seq: u32,
    payload: &[u8],
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
) -> bool {
    // Store + snapshot reply coordinates (brief TCP critical section).
    // NOTE: the socket-id lookup runs AFTER the TCP guard is dropped:
    // socket_bind() takes SOCKET_MANAGER then TCP, so nesting the reverse
    // order here would deadlock. tcp_handle_data itself is only ever called
    // with no locks held (see tcp_dispatch).
    struct Reply {
        ack: u32,
        window: u16,
        accepted: bool,
    }
    let reply = {
        let mut tcp = TCP.lock();
        let conn = match tcp.get_connection_mut(tcp_id) {
            Some(c) => c,
            None => return false,
        };
        if !matches!(
            conn.state,
            crate::net::types::TcpState::Established
                | crate::net::types::TcpState::FinWait1
                | crate::net::types::TcpState::FinWait2
        ) {
            return false;
        }
        let mut accepted = false;
        if seq == conn.recv_seq && !payload.is_empty() {
            let free = TCP_RECV_BUF.saturating_sub(conn.recv_buf.len());
            let take = payload.len().min(free);
            conn.recv_buf.extend(&payload[..take]);
            conn.recv_seq = conn.recv_seq.wrapping_add(take as u32);
            accepted = take > 0;
        }
        let window = adv_window(conn.recv_buf.len());
        Reply {
            ack: conn.recv_seq,
            window,
            accepted,
        }
    };
    let sid = {
        let mgr = crate::net::socket::SOCKET_MANAGER.lock();
        mgr.sockets
            .iter()
            .flatten()
            .find(|s| s.tcp_conn_id == Some(tcp_id))
            .map(|s| s.id)
            .unwrap_or(0)
    };
    let nic = tcp_nic_for(tcp_id);
    match tcp_mac_for(src_ip, nic) {
        Some(dst_mac) => {
            if send_tcp_segment(
                dst_mac, dst_ip.0, src_ip.0,
                dst_port, src_port, conn_seq_for(tcp_id), reply.ack,
                TCP_FLAG_ACK, reply.window, &[], nic,
            ) {
                commit_adv_window(tcp_id, reply.window);
            } else {
                mark_ack_pending(tcp_id);
            }
        }
        // No next-hop MAC yet: keep the ACK pending and let `tcp_tick` retry.
        // Dropping it here used to lose the segment until the peer's own RTO.
        None => mark_ack_pending(tcp_id),
    }
    if reply.accepted && sid != 0 {
        let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
        mgr.wake_socket_readers(sid);
    }
    reply.accepted
}

/// Current send_seq for pure-ACK segments (brief read).
fn conn_seq_for(tcp_id: u32) -> u32 {
    TCP.lock()
        .get_connection(tcp_id)
        .map(|c| c.send_seq)
        .unwrap_or(0)
}

/// Handle an incoming FIN: ACK it and park the connection in CloseWait
/// (received data stays readable until the app closes). Caller must NOT
/// hold SOCKET_MANAGER.
pub fn tcp_handle_fin(tcp_id: u32, seq: u32, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, src_port: u16, dst_port: u16) {
    use crate::net::types::TcpState;
    let (ack, send_seq, window) = {
        let mut tcp = TCP.lock();
        let conn = match tcp.get_connection_mut(tcp_id) {
            Some(c) => c,
            None => return,
        };
        let window = adv_window(conn.recv_buf.len());
        match conn.state {
            TcpState::Established | TcpState::FinWait1 | TcpState::FinWait2 => {
                // Only an in-order FIN ends the read side. A FIN beyond a gap
                // (or a retransmitted one) must be ACKed but must not close the
                // connection: doing so discarded the retransmitted tail (#721).
                if seq == conn.recv_seq {
                    conn.recv_seq = conn.recv_seq.wrapping_add(1);
                    match conn.state {
                        TcpState::FinWait1 => {
                            // FIN crossing our in-flight FIN: keep unacked
                            // local data for retransmission and wait for our
                            // FIN to be acknowledged in Closing.
                            conn.state = TcpState::Closing;
                        }
                        TcpState::FinWait2 => {
                            // Our data/FIN were already acknowledged; peer FIN
                            // completes the close (TIME_WAIT, reaped as orphan).
                            conn.state = TcpState::TimeWait;
                            conn.send_buf.clear();
                            conn.send_base = conn.send_seq;
                            conn.fin_pending = false;
                            conn.last_tx_tsc = crate::hal::rdtsc();
                        }
                        _ => conn.state = TcpState::CloseWait,
                    }
                }
                (conn.recv_seq, conn.send_seq, window)
            }
            // Duplicate FIN after we already consumed it: re-ACK so the peer
            // stops retransmitting.
            TcpState::Closing
            | TcpState::CloseWait
            | TcpState::LastAck
            | TcpState::TimeWait
            | TcpState::Closed => {
                (conn.recv_seq, conn.send_seq, window)
            }
            _ => return,
        }
    };
    let nic = tcp_nic_for(tcp_id);
    match tcp_mac_for(src_ip, nic) {
        Some(dst_mac) => {
            if send_tcp_segment(
                dst_mac, dst_ip.0, src_ip.0,
                dst_port, src_port, send_seq, ack,
                TCP_FLAG_ACK, window, &[], nic,
            ) {
                commit_adv_window(tcp_id, window);
            } else {
                mark_ack_pending(tcp_id);
            }
        }
        None => mark_ack_pending(tcp_id),
    }
    // The peer's FIN is EOF for readers and a failure for pending writers; wake
    // both so nobody stays parked on a connection that can no longer progress.
    if let Some(socket_id) = socket_id_for_tcp(tcp_id) {
        let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
        mgr.wake_socket_readers(socket_id);
        mgr.wake_socket_writers(socket_id);
    }
}

/// Validate an incoming RST against the connection state/sequence per RFC
/// 5961 before tearing it down. Returns false for out-of-window/forged resets.
pub fn tcp_handle_reset_checked(
    tcp_id: u32,
    seq: u32,
    ack: u32,
    has_ack: bool,
) -> bool {
    // Validate and tear down under one TCP lock acquisition so a concurrent
    // receive cannot advance recv_seq between validation and reset.
    {
        let mut tcp = TCP.lock();
        let Some(conn) = tcp.get_connection_mut(tcp_id) else { return false; };
        let valid = match conn.state {
            TcpState::SynSent => has_ack && ack == conn.send_seq,
            TcpState::SynReceived => seq == conn.recv_seq,
            TcpState::Established
            | TcpState::CloseWait
            | TcpState::FinWait1
            | TcpState::FinWait2
            | TcpState::Closing
            | TcpState::LastAck
            | TcpState::TimeWait => seq == conn.recv_seq,
            TcpState::Listen | TcpState::Closed => false,
        };
        if !valid {
            return false;
        }
        mark_reset_locked(conn);
    }
    tcp_handle_reset_cleanup(tcp_id);
    true
}

fn mark_reset_locked(conn: &mut TcpConnection) {
    conn.state = TcpState::Closed;
    conn.failed = true;
    conn.send_buf.clear();
    conn.recv_buf.clear();
    conn.send_base = conn.send_seq;
    conn.fin_pending = false;
    conn.ack_pending = false;
}

/// Peer reset: the connection is dead. Buffered state is dropped and every
/// waiter is woken so `connect`/`read`/`write` fail instead of hanging until
/// their timeout.
pub fn tcp_handle_reset(tcp_id: u32) {
    {
        let mut tcp = TCP.lock();
        if let Some(conn) = tcp.get_connection_mut(tcp_id) {
            mark_reset_locked(conn);
        }
    }
    tcp_handle_reset_cleanup(tcp_id);
}

fn tcp_handle_reset_cleanup(tcp_id: u32) {
    let socket_id = socket_id_for_tcp(tcp_id);
    let Some(socket_id) = socket_id else { return };
    // A connection still sitting in its listener's backlog was never handed
    // to userland: remove and free it so aborted SYNs cannot fill the backlog.
    if crate::net::socket::detach_backlog_child(socket_id) {
        return;
    }
    let mut mgr = crate::net::socket::SOCKET_MANAGER.lock();
    if let Some(s) = mgr.get_socket_mut(socket_id) {
        s.direction = crate::net::types::SocketDirection::Closed;
    }
    mgr.wake_socket_connect_waiters(socket_id);
    mgr.wake_socket_readers(socket_id);
    mgr.wake_socket_writers(socket_id);
    mgr.wake_socket_accept_waiters(socket_id);
}

/// Socket that owns `tcp_id`, if any.
fn socket_id_for_tcp(tcp_id: u32) -> Option<u32> {
    crate::net::socket::SOCKET_MANAGER
        .lock()
        .sockets
        .iter()
        .flatten()
        .find(|s| s.tcp_conn_id == Some(tcp_id))
        .map(|s| s.id)
}

/// Get the TCP connection state for a socket (by TCP connection id).
pub fn tcp_get_connection(id: u32) -> Option<TcpConnection> {
    let tcp = TCP.lock();
    tcp.get_connection(id).cloned()
}
