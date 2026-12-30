//! Regression test for TCP peer-window enforcement (#961).
#![allow(unused_imports)]
use crate::test_case;
use crate::test_eq;
use crate::test_true;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;

use super::super::nic::{nic_register, nic_unregister, NIC_REGISTRY};
use super::super::socket::{socket_alloc, socket_free, socket_set_tcp_conn, SOCKET_MANAGER};
use super::super::tcp::{
    tcp_alloc_connection, tcp_free_connection, tcp_tick, TCP, TCP_FLAG_ACK,
};
use super::super::types::{
    Ipv4Addr, MacAddr, SocketAddrV4, SocketDirection, SocketType, TcpState,
};
use super::CaptureNic;

pub fn register() {
    test_case!("net_tcp_send_respects_peer_window_in_flight", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x70, 0x01]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x70, 0x02]);
        let our_ip = Ipv4Addr::new([10, 0, 70, 1]);
        let peer_ip = Ipv4Addr::new([10, 0, 70, 2]);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let nic = nic_register(alloc::boxed::Box::new(CaptureNic {
            mac: our_mac,
            ip: our_ip,
            sent: sent.clone(),
        }))
        .expect("register capture NIC");
        {
            let mut reg = NIC_REGISTRY.lock();
            reg.set_ip(nic, our_ip);
            reg.set_mask(nic, Ipv4Addr::new([255, 255, 255, 0]));
        }
        super::super::arp::arp_insert(peer_ip, peer_mac);

        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(our_ip, 48900);
        let remote = SocketAddrV4::new(peer_ip, 58900);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        test_true!(super::super::socket::socket_set_nic(sid, nic));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 1000;
            c.send_seq = 1000;
            c.recv_seq = 500;
            c.window = 2048;
            c.retries = 0;
            c.last_tx_tsc = crate::net::tcp::tcp_now_tsc();
            c.send_buf.extend((0..8192u32).map(|i| (i % 251) as u8));
        }

        // Several ticks without any ACK must never put more than the 2048-byte
        // advertised window in flight.
        for _ in 0..6 {
            tcp_tick();
        }
        {
            let tcp = TCP.lock();
            let c = tcp.get_connection(tid).unwrap();
            let in_flight = c.send_seq.wrapping_sub(c.send_base) as usize;
            test_true!(in_flight <= 2048);
            test_eq!(in_flight, 2048);
        }

        // Zero window: no new data may be sent, even with queued bytes. (A
        // zero-window probe may retransmit an already-sent byte at seq-1 but
        // must never advance SND.NXT.)
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.window = 0;
            c.send_base = 5000;
            c.send_seq = 5000;
            c.send_buf.clear();
            c.send_buf.extend((0..8192u32).map(|i| (i % 251) as u8));
            c.ack_pending = false;
            c.last_tx_tsc = crate::net::tcp::tcp_now_tsc();
        }
        let before_frames = sent.lock().len();
        tcp_tick();
        {
            let tcp = TCP.lock();
            let c = tcp.get_connection(tid).unwrap();
            test_eq!(c.send_seq, 5000);
            test_eq!(c.send_base, 5000);
        }
        // If a zero-window probe fired, it only retransmits the preceding byte;
        // no data segment beyond the window can appear.
        {
            let frames = sent.lock();
            for frame in &frames[before_frames..] {
                test_true!(frame.len() <= 14 + 20 + 20 + 1);
            }
        }

        socket_free(sid);
        tcp_free_connection(tid);
        super::super::arp::ARP_CACHE.lock().remove(peer_ip);
        nic_unregister(nic);
    });
}
