//! Scripted-NIC regressions for TCP backlog recovery and forged segment
//! rejection. Frames travel through the full Ethernet/IPv4/TCP RX path.
#![allow(unused_imports)]
use crate::test_case;
use crate::test_eq;
use crate::test_true;
use alloc::sync::Arc;
use alloc::vec;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use alloc::vec::Vec;
use spin::Mutex;

use super::super::nic::{nic_register, nic_unregister, NetworkInterface, NIC_REGISTRY};
use super::super::socket::{
    socket_alloc, socket_bind, socket_close, socket_free, socket_listen,
    socket_set_tcp_conn, SOCKET_MANAGER, MAX_ACCEPT_BACKLOG,
};
use super::super::tcp::{
    tcp_alloc_connection, tcp_free_connection, tcp_get_state, tcp_tick,
    TCP_FLAG_ACK, TCP_FLAG_RST, TCP_FLAG_SYN, TCP,
};
use super::super::types::{
    Ipv4Addr, MacAddr, SocketAddrV4, SocketDirection, SocketType, TcpState,
};

struct ScriptedNic {
    mac: MacAddr,
    ip: Ipv4Addr,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    rx: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl NetworkInterface for ScriptedNic {
    fn mac_address(&self) -> MacAddr { self.mac }
    fn name(&self) -> &str { "scripted-nic" }
    fn send_packet(&mut self, packet: &[u8]) -> Result<(), ()> {
        self.sent.lock().push(packet.to_vec());
        Ok(())
    }
    fn poll_packet(&mut self, buf: &mut [u8]) -> Option<usize> {
        let mut q = self.rx.lock();
        if q.is_empty() { return None; }
        let pkt = q.remove(0);
        let len = pkt.len().min(buf.len());
        buf[..len].copy_from_slice(&pkt[..len]);
        Some(len)
    }
    fn set_ip_address(&mut self, ip: Ipv4Addr) { self.ip = ip; }
    fn ip_address(&self) -> Ipv4Addr { self.ip }
}

#[allow(clippy::too_many_arguments)]
fn tcp_frame(
    src_mac: MacAddr,
    dst_mac: MacAddr,
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
) -> Vec<u8> {
    let segment = super::super::tcp::build_tcp_segment(
        src_ip, dst_ip, src_port, dst_port, seq, ack, flags, window, payload,
    );
    let ip_hdr = super::super::ipv4::build_ipv4_header(
        Ipv4Addr(src_ip),
        Ipv4Addr(dst_ip),
        super::super::ipv4::IPV4_PROTO_TCP,
        segment.len(),
        0,
    );
    let ip_bytes = unsafe {
        core::slice::from_raw_parts(
            &ip_hdr as *const super::super::ipv4::Ipv4Header as *const u8,
            super::super::ipv4::IPV4_HDR_MIN_LEN,
        )
    };
    let mut ip_pkt = Vec::with_capacity(super::super::ipv4::IPV4_HDR_MIN_LEN + segment.len());
    ip_pkt.extend_from_slice(ip_bytes);
    ip_pkt.extend_from_slice(&segment);
    super::super::ethernet::build_ethernet_frame(
        dst_mac,
        src_mac,
        super::super::ethernet::ETH_TYPE_IPV4,
        &ip_pkt,
    )
}

fn register_scripted_nic(
    our_mac: MacAddr,
    our_ip: Ipv4Addr,
    peer_ip: Ipv4Addr,
    peer_mac: MacAddr,
) -> (u32, Arc<Mutex<Vec<Vec<u8>>>>, Arc<Mutex<Vec<Vec<u8>>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let rx = Arc::new(Mutex::new(Vec::new()));
    let nic_id = nic_register(alloc::boxed::Box::new(ScriptedNic {
        mac: our_mac,
        ip: our_ip,
        sent: sent.clone(),
        rx: rx.clone(),
    })).expect("register scripted NIC");
    {
        let mut reg = NIC_REGISTRY.lock();
        reg.set_ip(nic_id, our_ip);
        reg.set_mask(nic_id, Ipv4Addr::new([255, 255, 255, 0]));
    }
    super::super::arp::arp_insert(our_ip, our_mac);
    super::super::arp::arp_insert(peer_ip, peer_mac);
    (nic_id, sent, rx)
}

pub fn register() {
    test_case!("net_tcp_scripted_backlog_after_eight_timeouts", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x33, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x33, 2]);
        let our_ip = Ipv4Addr::new([10, 7, 0, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 0, 2]);
        let (nic_id, sent, rx) = register_scripted_nic(our_mac, our_ip, peer_ip, peer_mac);
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let ltcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, ltcp);
        let local = SocketAddrV4::new(our_ip, 48700);
        test_true!(socket_bind(listener, local));
        test_true!(socket_listen(listener));
        for i in 0..MAX_ACCEPT_BACKLOG {
            rx.lock().push(tcp_frame(
                peer_mac, our_mac, peer_ip.0, our_ip.0,
                62000 + i as u16, local.port,
                1000 + i as u32 * 10, 0, TCP_FLAG_SYN, 65535, &[],
            ));
        }
        super::super::network_poll_all();
        let children = SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.clone();
        test_eq!(children.len(), MAX_ACCEPT_BACKLOG);
        for sid in &children {
            let tid = SOCKET_MANAGER.lock().get_socket(*sid).unwrap().tcp_conn_id.unwrap();
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.retries = crate::net::tcp::TCP_MAX_RETRIES;
            c.last_tx_tsc = 0;
        }
        tcp_tick();
        test_eq!(SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(), 0);
        for sid in &children {
            test_true!(SOCKET_MANAGER.lock().get_socket(*sid).is_none());
        }
        let sent_before = sent.lock().len();
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            62009, local.port, 9999, 0, TCP_FLAG_SYN, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(), 1);
        test_true!(sent.lock().len() > sent_before);
        socket_free(listener);
        nic_unregister(nic_id);
    });

    test_case!("net_tcp_scripted_negative_rst_and_forged_ack", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x34, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x34, 2]);
        let our_ip = Ipv4Addr::new([10, 7, 1, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 1, 2]);
        let (nic_id, sent, rx) = register_scripted_nic(our_mac, our_ip, peer_ip, peer_mac);
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip, 49001);
        let remote = SocketAddrV4::new(peer_ip, 55001);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connecting;
            s.local = local;
            s.remote = remote;
            s.nic_id = Some(nic_id);
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::SynSent;
            c.local = local;
            c.remote = remote;
            c.send_base = 1000;
            c.send_seq = 1001;
        }
        // Plain ACK in SynSent must not complete the handshake.
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 123, 1001, TCP_FLAG_ACK, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(tcp_get_state(tid), Some(TcpState::SynSent));
        // Real SYN|ACK completes it.
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 5000, 1001,
            TCP_FLAG_SYN | TCP_FLAG_ACK, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(tcp_get_state(tid), Some(TcpState::Established));
        // RST far outside the receive window must be ignored.
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 40_000, 1001, TCP_FLAG_RST, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(tcp_get_state(tid), Some(TcpState::Established));
        // In-window RST closes it.
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 5001, 1001, TCP_FLAG_RST, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(tcp_get_state(tid), Some(TcpState::Closed));
        test_true!(!sent.lock().is_empty());
        socket_free(sid);
        nic_unregister(nic_id);
    });
    test_case!("net_nic_callback_metadata_and_unregister_lifecycle", {
        struct CallbackMetaNic {
            mac: MacAddr,
            ip: Ipv4Addr,
            id: Arc<AtomicU32>,
            dropped: Arc<AtomicUsize>,
            seen_ip: Arc<Mutex<Option<Ipv4Addr>>>,
            seen_default: Arc<Mutex<Option<u32>>>,
            seen_wait: Arc<Mutex<Option<bool>>>,
            seen_preempt: Arc<Mutex<Option<bool>>>,
            unregister_self: bool,
        }
        impl NetworkInterface for CallbackMetaNic {
            fn mac_address(&self) -> MacAddr { self.mac }
            fn name(&self) -> &str { "callback-meta-nic" }
            fn description(&self) -> &str { "callback metadata regression NIC" }
            fn send_packet(&mut self, _packet: &[u8]) -> Result<(), ()> {
                let id = self.id.load(Ordering::Acquire);
                if id != u32::MAX {
                    *self.seen_ip.lock() = crate::net::nic::nic_get_ip(id);
                    *self.seen_default.lock() = crate::net::nic::nic_default_id();
                    *self.seen_wait.lock() = Some(crate::net::nic::nic_wait_for_callbacks());
                    *self.seen_preempt.lock() = Some(crate::scheduler::preempt_disabled());
                    if self.unregister_self {
                        crate::net::nic::nic_unregister(id);
                    }
                }
                Ok(())
            }
            fn poll_packet(&mut self, _buf: &mut [u8]) -> Option<usize> { None }
            fn set_ip_address(&mut self, ip: Ipv4Addr) { self.ip = ip; }
            fn ip_address(&self) -> Ipv4Addr { self.ip }
        }
        impl Drop for CallbackMetaNic {
            fn drop(&mut self) {
                self.dropped.fetch_add(1, Ordering::AcqRel);
            }
        }

        for unregister_self in [false, true] {
            let id = Arc::new(AtomicU32::new(u32::MAX));
            let dropped = Arc::new(AtomicUsize::new(0));
            let seen_ip = Arc::new(Mutex::new(None));
            let seen_default = Arc::new(Mutex::new(None));
            let seen_wait = Arc::new(Mutex::new(None));
            let seen_preempt = Arc::new(Mutex::new(None));
            let ip = if unregister_self {
                Ipv4Addr::new([10, 7, 9, 2])
            } else {
                Ipv4Addr::new([10, 7, 9, 1])
            };
            let mac = MacAddr::new([0x02, 0, 0, 0, 0x35, if unregister_self { 2 } else { 1 }]);
            let nic_id = nic_register(alloc::boxed::Box::new(CallbackMetaNic {
                mac,
                ip,
                id: id.clone(),
                dropped: dropped.clone(),
                seen_ip: seen_ip.clone(),
                seen_default: seen_default.clone(),
                seen_wait: seen_wait.clone(),
                seen_preempt: seen_preempt.clone(),
                unregister_self,
            })).expect("register callback metadata NIC");
            id.store(nic_id, Ordering::Release);
            {
                let mut reg = crate::net::nic::nic_registry();
                reg.set_ip(nic_id, ip);
                reg.set_mask(nic_id, Ipv4Addr::new([255, 255, 255, 0]));
            }
            let expected_default = crate::net::nic::nic_default_id();
            test_eq!(crate::net::nic::nic_get_ip(nic_id), Some(ip));
            test_eq!(crate::net::nic::nic_mac(nic_id), Some(mac));
            test_true!(expected_default.is_some());
            test_true!(crate::net::nic::nic_send_packet(nic_id, &[0xAA]).is_ok());
            test_eq!(*seen_ip.lock(), Some(ip));
            test_eq!(*seen_default.lock(), expected_default);
            test_eq!(*seen_wait.lock(), Some(false));
            // TX callback runs pinned (preemption disabled) so NEM's per-CPU
            // current-driver context cannot migrate mid-callback.
            test_eq!(*seen_preempt.lock(), Some(true));
            test_true!(crate::net::nic::nic_wait_for_callbacks());
            if unregister_self {
                test_eq!(crate::net::nic::nic_get_ip(nic_id), None);
                test_eq!(dropped.load(Ordering::Acquire), 1);
                test_true!(crate::net::nic::nic_default_id() != Some(nic_id));
                // Re-unregistering must not drop the borrowed interface twice.
                crate::net::nic::nic_unregister(nic_id);
                test_eq!(dropped.load(Ordering::Acquire), 1);
            } else {
                test_eq!(crate::net::nic::nic_get_ip(nic_id), Some(ip));
                test_eq!(dropped.load(Ordering::Acquire), 0);
                crate::net::nic::nic_unregister(nic_id);
                test_eq!(crate::net::nic::nic_get_ip(nic_id), None);
                test_eq!(dropped.load(Ordering::Acquire), 1);
            }
        }
    });

    test_case!("net_tcp_orphan_flush_keeps_bound_nic_across_close", {
        let our_mac_a = MacAddr::new([0x02, 0, 0, 0, 0x36, 1]);
        let peer_mac_a = MacAddr::new([0x02, 0, 0, 0, 0x36, 2]);
        let our_ip_a = Ipv4Addr::new([10, 7, 4, 1]);
        let peer_ip_a = Ipv4Addr::new([10, 7, 4, 2]);
        let (nic_a, sent_a, _rx_a) = register_scripted_nic(
            our_mac_a, our_ip_a, peer_ip_a, peer_mac_a,
        );
        let our_mac_b = MacAddr::new([0x02, 0, 0, 0, 0x37, 1]);
        let peer_mac_b = MacAddr::new([0x02, 0, 0, 0, 0x37, 2]);
        let our_ip_b = Ipv4Addr::new([10, 7, 5, 1]);
        let peer_ip_b = Ipv4Addr::new([10, 7, 5, 2]);
        let (nic_b, sent_b, _rx_b) = register_scripted_nic(
            our_mac_b, our_ip_b, peer_ip_b, peer_mac_b,
        );
        test_eq!(crate::net::nic::nic_default_id(), Some(nic_b));

        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip_a, 48810);
        let remote = SocketAddrV4::new(peer_ip_a, 58810);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        test_true!(crate::net::socket::socket_set_nic(sid, nic_a));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 100;
            c.recv_seq = 500;
            c.window = 65535;
            c.send_buf.extend(b"hi".iter().copied());
            c.nic_id = Some(nic_a);
        }
        let before_a = sent_a.lock().len();
        let before_b = sent_b.lock().len();
        socket_free(sid);
        tcp_tick();
        test_eq!(sent_a.lock().len(), before_a + 1);
        test_eq!(sent_b.lock().len(), before_b);
        // Simulate peer ACK of the data so the orphan emits its deferred FIN.
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.send_buf.clear();
            c.send_base = c.send_seq;
        }
        tcp_tick();
        test_eq!(sent_a.lock().len(), before_a + 2);
        test_eq!(sent_b.lock().len(), before_b);
        tcp_free_connection(tid);
        nic_unregister(nic_a);
        nic_unregister(nic_b);
        super::super::loopback::loopback_pump();
    });

    test_case!("net_tcp_zero_window_probe_reopens_on_ack", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x38, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x38, 2]);
        let our_ip = Ipv4Addr::new([10, 7, 6, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 6, 2]);
        let (nic_id, sent, rx) = register_scripted_nic(
            our_mac, our_ip, peer_ip, peer_mac,
        );
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip, 48820);
        let remote = SocketAddrV4::new(peer_ip, 58820);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        test_true!(crate::net::socket::socket_set_nic(sid, nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            // 'A' is already in flight (unacked), 'B' is still unsent, so
            // the zero-window probe must duplicate 'A' rather than inventing
            // a zero byte at SND.NXT-1.
            c.send_base = 99;
            c.send_seq = 100;
            c.recv_seq = 500;
            c.window = 0;
            c.send_buf.extend(b"AB".iter().copied());
            c.retries = 0;
            c.last_tx_tsc = 0;
        }
        let before = sent.lock().len();
        tcp_tick();
        test_eq!(sent.lock().len(), before + 1);
        {
            let frames = sent.lock();
            let probe = &frames[before];
            test_true!(probe.len() > 54);
            test_eq!(probe[54], b'A');
        }
        // Peer ACKs the in-flight byte and reopens its window; B must flush.
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 500, 100, TCP_FLAG_ACK, 65535, &[],
        ));
        super::super::network_poll_all();
        tcp_tick();
        test_true!(sent.lock().len() >= before + 2);
        {
            let frames = sent.lock();
            let data = &frames[before + 1];
            test_true!(data.len() > 54);
            test_eq!(data[54], b'B');
        }
        {
            let tcp = TCP.lock();
            let c = tcp.get_connection(tid).unwrap();
            test_eq!(c.window, 65535);
            test_eq!(c.send_seq, 101);
        }
        tcp_free_connection(tid);
        socket_free(sid);
        nic_unregister(nic_id);
    });

    test_case!("net_tcp_established_reacks_retransmitted_synack", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x39, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x39, 2]);
        let our_ip = Ipv4Addr::new([10, 7, 8, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 8, 2]);
        let (nic_id, sent, rx) = register_scripted_nic(
            our_mac, our_ip, peer_ip, peer_mac,
        );
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip, 48830);
        let remote = SocketAddrV4::new(peer_ip, 58830);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        test_true!(crate::net::socket::socket_set_nic(sid, nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
        }
        let before = sent.lock().len();
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 700, 101,
            TCP_FLAG_SYN | TCP_FLAG_ACK, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(tcp_get_state(tid), Some(TcpState::Established));
        {
            let frames = sent.lock();
            test_eq!(frames.len(), before + 1);
            let ack = &frames[before];
            // Ethernet(14)+IPv4(20) -> TCP flags at offset 47/ack at 42.
            test_true!(ack.len() >= 54);
            test_eq!(ack[47] & TCP_FLAG_SYN, 0);
            test_true!(ack[47] & TCP_FLAG_ACK != 0);
        }
        tcp_free_connection(tid);
        socket_free(sid);
        nic_unregister(nic_id);
    });

    test_case!("net_tcp_retransmit_uses_post_ack_sequence_and_bytes", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x3a, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x3a, 2]);
        let our_ip = Ipv4Addr::new([10, 7, 9, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 9, 2]);
        let (nic_id, sent, rx) = register_scripted_nic(
            our_mac, our_ip, peer_ip, peer_mac,
        );
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip, 48840);
        let remote = SocketAddrV4::new(peer_ip, 58840);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        test_true!(crate::net::socket::socket_set_nic(sid, nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 104;
            c.recv_seq = 500;
            c.window = 65535;
            c.send_buf.extend(b"ABCD".iter().copied());
        }
        // Partial ACK drains 'AB', leaving 'CD' in flight at base 102.
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote.port, local.port, 500, 102, TCP_FLAG_ACK, 65535, &[],
        ));
        super::super::network_poll_all();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            test_eq!(c.send_base, 102);
            test_true!(c.send_buf == b"CD".as_slice());
            c.last_tx_tsc = 0;
            c.retries = 0;
        }
        let before = sent.lock().len();
        tcp_tick();
        let frames = sent.lock();
        test_true!(frames.len() > before);
        let retrans = &frames[before];
        test_true!(retrans.len() >= 56);
        test_eq!(&retrans[38..42], &102u32.to_be_bytes());
        test_eq!(&retrans[54..56], b"CD");
        drop(frames);
        tcp_free_connection(tid);
        socket_free(sid);
        nic_unregister(nic_id);
    });

    test_case!("net_tcp_flush_skips_inflight_prefix_across_wrapped_deque", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x3b, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x3b, 2]);
        let our_ip = Ipv4Addr::new([10, 7, 12, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 12, 2]);
        let (nic_id, sent, _rx) = register_scripted_nic(
            our_mac, our_ip, peer_ip, peer_mac,
        );
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip, 48860);
        let remote = SocketAddrV4::new(peer_ip, 58860);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        test_true!(crate::net::socket::socket_set_nic(sid, nic_id));
        // Force VecDeque split: first slice len 1 ('A'), second 'B'..'H'.
        let mut q = alloc::collections::VecDeque::with_capacity(8);
        for _ in 0..8 { q.push_back(0u8); }
        for _ in 0..7 { q.pop_front(); }
        q[0] = b'A';
        for b in b"BCDEFGH" { q.push_back(*b); }
        let (a, b) = q.as_slices();
        test_eq!(a.len(), 1);
        test_eq!(b.len(), 7);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 103; // A,B,C in flight; D..H unsent
            c.recv_seq = 500;
            c.window = 65535;
            c.send_buf = q;
            c.last_tx_tsc = crate::net::tcp::tcp_now_tsc();
        }
        let before = sent.lock().len();
        tcp_tick();
        {
            let frames = sent.lock();
            test_eq!(frames.len(), before + 1);
            let frame = &frames[before];
            test_true!(frame.len() >= 59);
            test_eq!(&frame[38..42], &103u32.to_be_bytes());
            test_eq!(&frame[54..59], b"DEFGH");
        }
        tcp_free_connection(tid);
        socket_free(sid);
        nic_unregister(nic_id);
    });

    test_case!("net_tcp_timewait_ack_retry_and_fin_retransmit", {
        let our_ip = Ipv4Addr::new([10, 7, 13, 1]);
        let peer_ip = Ipv4Addr::new([10, 7, 13, 2]);
        let local = SocketAddrV4::new(our_ip, 48870);
        let remote = SocketAddrV4::new(peer_ip, 58870);
        // No NIC/ARP yet: entering TimeWait cannot send the final ACK, so it
        // must stay pending instead of closing silently.
        let tid = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::FinWait2;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.last_tx_tsc = 0;
            c.retries = 0;
        }
        crate::net::tcp::tcp_handle_fin(
            tid, 500, peer_ip, our_ip, remote.port, local.port,
        );
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        test_true!(TCP.lock().get_connection(tid).unwrap().ack_pending);
        tcp_tick();
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        // Bring up the NIC and retry: pending ACK is sent, then the connection
        // closes cleanly (not as a failure).
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x3c, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x3c, 2]);
        let (nic_id, sent, rx) = register_scripted_nic(
            our_mac, our_ip, peer_ip, peer_mac,
        );
        crate::net::tcp::tcp_set_nic(tid, Some(nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.ack_retry_tsc = 0;
        }
        let before = sent.lock().len();
        tcp_tick();
        {
            let frames = sent.lock();
            test_eq!(frames.len(), before + 1);
            let ack = &frames[before];
            test_true!(ack.len() >= 54);
            test_true!(ack[47] & TCP_FLAG_ACK != 0);
            test_eq!(&ack[42..46], &501u32.to_be_bytes());
        }
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        test_true!(!crate::net::tcp::tcp_failed(tid));
        if let Some(c) = TCP.lock().get_connection_mut(tid) {
            c.last_tx_tsc = 0;
        }
        tcp_tick();
        test_eq!(tcp_get_state(tid), Some(TcpState::Closed));

        // A duplicate FIN in TimeWait still elicits an ACK.
        let tid_dup = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid_dup).unwrap();
            c.state = TcpState::TimeWait;
            c.local = SocketAddrV4::new(our_ip, 48871);
            c.remote = SocketAddrV4::new(peer_ip, 58871);
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.nic_id = Some(nic_id);
        }
        let before_dup = sent.lock().len();
        crate::net::tcp::tcp_handle_fin(
            tid_dup, 500, peer_ip, our_ip, 58871, 48871,
        );
        test_eq!(sent.lock().len(), before_dup + 1);
        test_eq!(tcp_get_state(tid_dup), Some(TcpState::TimeWait));
        tcp_free_connection(tid_dup);

        // Lost FIN ACK: LastAck retransmits the FIN (off-by-one seq), then the
        // peer ACK closes and socket_free releases the TCP slot.
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid_fin = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid_fin);
        let local_fin = SocketAddrV4::new(our_ip, 48872);
        let remote_fin = SocketAddrV4::new(peer_ip, 58872);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local_fin;
            s.remote = remote_fin;
        }
        test_true!(crate::net::socket::socket_set_nic(sid, nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid_fin).unwrap();
            c.state = TcpState::LastAck;
            c.local = local_fin;
            c.remote = remote_fin;
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.last_tx_tsc = 0;
            c.retries = 0;
        }
        let before_fin = sent.lock().len();
        tcp_tick();
        {
            let frames = sent.lock();
            test_true!(frames.len() > before_fin);
            let fin = frames.last().unwrap();
            test_true!(fin.len() >= 54);
            test_true!(fin[47] & TCP_FLAG_ACK != 0);
            test_true!(fin[47] & 0x01 != 0); // FIN
            test_eq!(&fin[38..42], &100u32.to_be_bytes());
        }
        rx.lock().push(tcp_frame(
            peer_mac, our_mac, peer_ip.0, our_ip.0,
            remote_fin.port, local_fin.port, 500, 101, TCP_FLAG_ACK, 65535, &[],
        ));
        super::super::network_poll_all();
        test_eq!(tcp_get_state(tid_fin), Some(TcpState::Closed));
        socket_free(sid);
        test_eq!(tcp_get_state(tid_fin), None);
        tcp_free_connection(tid);
        nic_unregister(nic_id);
    });

}
