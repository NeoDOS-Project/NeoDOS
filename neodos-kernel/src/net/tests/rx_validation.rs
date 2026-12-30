//! Regression tests for IPv4 destination validation (#1031) and UDP length /
//! checksum validation (#963).
#![allow(unused_imports)]
use crate::test_case;
use crate::test_eq;
use crate::test_true;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use super::super::ethernet::{build_ethernet_frame, ETH_HDR_LEN, ETH_TYPE_IPV4};
use super::super::icmp::{compute_icmp_checksum, IcmpHeader};
use super::super::ipv4::{
    build_ipv4_header, Ipv4Header, IPV4_HDR_MIN_LEN, IPV4_PROTO_ICMP, IPV4_PROTO_TCP,
    IPV4_PROTO_UDP,
};
use super::super::nic::{nic_register, nic_unregister, NIC_REGISTRY};
use super::super::socket::{
    socket_alloc, socket_bind, socket_connect_user, socket_free, socket_listen,
    socket_set_tcp_conn, SOCKET_MANAGER,
};
use super::super::tcp::{
    build_tcp_segment, tcp_alloc_connection, tcp_free_connection, TcpHeader, TCP_FLAG_ACK,
    TCP_FLAG_SYN, TCP,
};
use super::super::types::{
    Ipv4Addr, MacAddr, SocketAddrV4, SocketDirection, SocketType, TcpState,
};
use super::super::udp::{build_udp_datagram, udp_checksum_valid, UDP_HDR_LEN};
use super::CaptureNic;

fn register_capture_nic(
    mac: MacAddr,
    ip: Ipv4Addr,
) -> (u32, Arc<Mutex<Vec<Vec<u8>>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let nic = nic_register(alloc::boxed::Box::new(CaptureNic {
        mac,
        ip,
        sent: sent.clone(),
    }))
    .expect("register capture NIC");
    {
        let mut reg = NIC_REGISTRY.lock();
        reg.set_ip(nic, ip);
        reg.set_mask(nic, Ipv4Addr::new([255, 255, 255, 0]));
    }
    (nic, sent)
}

fn ipv4_frame(
    src_mac: MacAddr,
    dst_mac: MacAddr,
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    protocol: u8,
    payload: &[u8],
) -> Vec<u8> {
    let ip = build_ipv4_header(src_ip, dst_ip, protocol, payload.len(), 0);
    let ip_bytes = unsafe {
        core::slice::from_raw_parts(&ip as *const Ipv4Header as *const u8, IPV4_HDR_MIN_LEN)
    };
    let mut pkt = Vec::with_capacity(IPV4_HDR_MIN_LEN + payload.len());
    pkt.extend_from_slice(ip_bytes);
    pkt.extend_from_slice(payload);
    build_ethernet_frame(dst_mac, src_mac, ETH_TYPE_IPV4, &pkt)
}

fn tcp_ipv4_frame(
    src_mac: MacAddr,
    dst_mac: MacAddr,
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    flags: u8,
) -> Vec<u8> {
    let seg = build_tcp_segment(
        src_ip.0,
        dst_ip.0,
        src_port,
        dst_port,
        seq,
        0,
        flags,
        65535,
        &[],
    );
    ipv4_frame(src_mac, dst_mac, src_ip, dst_ip, IPV4_PROTO_TCP, &seg)
}

fn icmp_echo_request_bytes(id: u16, seq: u16) -> Vec<u8> {
    let mut hdr = IcmpHeader::echo_request(id, seq);
    let data = b"ping";
    hdr.checksum = compute_icmp_checksum(&hdr, data).to_be();
    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(
            &hdr as *const IcmpHeader as *const u8,
            core::mem::size_of::<IcmpHeader>(),
        )
    };
    let mut v = Vec::with_capacity(hdr_bytes.len() + data.len());
    v.extend_from_slice(hdr_bytes);
    v.extend_from_slice(data);
    v
}

pub fn register() {
    test_case!("net_rx_ipv4_dst_validation_drops_foreign_tcp_icmp", {
        use core::sync::atomic::Ordering;

        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x50, 0x10]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x50, 0x20]);
        let our_ip = Ipv4Addr::new([10, 0, 50, 10]);
        let peer_ip = Ipv4Addr::new([10, 0, 50, 20]);
        let foreign_ip = Ipv4Addr::new([10, 0, 50, 99]);

        let (nic, sent) = register_capture_nic(our_mac, our_ip);
        super::super::arp::arp_insert(peer_ip, peer_mac);

        // Foreign-destination ICMP echo request: dropped, no reply, counted
        // as a per-interface RX error and a global IPv4 destination drop.
        let req_before = super::super::counters::COUNTERS
            .icmp_requests_rx
            .load(Ordering::Relaxed);
        let drop_before = super::super::counters::COUNTERS
            .ipv4_dst_drops
            .load(Ordering::Relaxed);
        let err_before = super::super::counters::snapshot(nic as usize).4;
        let icmp = icmp_echo_request_bytes(7, 1);
        let frame = ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            foreign_ip,
            IPV4_PROTO_ICMP,
            &icmp,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        test_true!(sent.lock().is_empty());
        test_eq!(
            super::super::counters::COUNTERS
                .icmp_requests_rx
                .load(Ordering::Relaxed),
            req_before
        );
        test_eq!(
            super::super::counters::COUNTERS
                .ipv4_dst_drops
                .load(Ordering::Relaxed),
            drop_before + 1
        );
        test_eq!(
            super::super::counters::snapshot(nic as usize).4,
            err_before + 1
        );

        // Foreign-destination SYN to a wildcard listener: no child is created
        // and no SYN-ACK is emitted.
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let listener_tcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, listener_tcp);
        test_true!(socket_bind(
            listener,
            SocketAddrV4::new(Ipv4Addr::unspecified(), 47000),
        ));
        test_true!(socket_listen(listener));
        let syn = tcp_ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            foreign_ip,
            55000,
            47000,
            1000,
            TCP_FLAG_SYN,
        );
        super::super::net_handle_incoming_packet(nic, &syn);
        test_eq!(
            SOCKET_MANAGER
                .lock()
                .get_socket(listener)
                .unwrap()
                .accept_backlog
                .len(),
            0
        );
        test_true!(sent.lock().is_empty());

        // Broadcast SYN is allowed by the destination policy. A wildcard
        // listener accepts it, but the child local address and SYN-ACK source
        // must be the interface's real IP, never the broadcast destination.
        let bcast_syn = tcp_ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            Ipv4Addr::broadcast(),
            55001,
            47000,
            2000,
            TCP_FLAG_SYN,
        );
        super::super::net_handle_incoming_packet(nic, &bcast_syn);
        let (child_sid, child_tcp) = {
            let mgr = SOCKET_MANAGER.lock();
            let backlog = &mgr.get_socket(listener).unwrap().accept_backlog;
            test_eq!(backlog.len(), 1);
            let sid = backlog[0];
            let sock = mgr.get_socket(sid).unwrap();
            test_eq!(sock.local.ip, our_ip);
            (sid, sock.tcp_conn_id.unwrap())
        };
        {
            let tcp = TCP.lock();
            test_eq!(tcp.get_connection(child_tcp).unwrap().local.ip, our_ip);
        }
        {
            let frames = sent.lock();
            test_eq!(frames.len(), 1);
            let f = &frames[0];
            let ip: &Ipv4Header =
                unsafe { &*(f.as_ptr().add(ETH_HDR_LEN) as *const Ipv4Header) };
            test_eq!(ip.src_ip(), our_ip);
            test_eq!(ip.dst_ip(), peer_ip);
            let tcp: &TcpHeader = unsafe {
                &*(f.as_ptr().add(ETH_HDR_LEN + IPV4_HDR_MIN_LEN) as *const TcpHeader)
            };
            test_eq!(
                tcp.flags() & (TCP_FLAG_SYN | TCP_FLAG_ACK),
                TCP_FLAG_SYN | TCP_FLAG_ACK
            );
        }

        // Broadcast and multicast UDP are accepted for a bound wildcard socket.
        let udp = socket_alloc(SocketType::Udp).unwrap();
        test_true!(socket_bind(
            udp,
            SocketAddrV4::new(Ipv4Addr::unspecified(), 47001),
        ));
        let dg_bcast = build_udp_datagram(
            peer_ip.0,
            Ipv4Addr::broadcast().0,
            40000,
            47001,
            b"bc",
        );
        let frame = ipv4_frame(
            peer_mac,
            MacAddr::broadcast(),
            peer_ip,
            Ipv4Addr::broadcast(),
            IPV4_PROTO_UDP,
            &dg_bcast,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        let mcast_ip = Ipv4Addr::new([224, 0, 0, 1]);
        let dg_mcast = build_udp_datagram(peer_ip.0, mcast_ip.0, 40001, 47001, b"mc");
        let mcast_mac = MacAddr::new([0x01, 0x00, 0x5e, 0x00, 0x00, 0x01]);
        let frame = ipv4_frame(
            peer_mac,
            mcast_mac,
            peer_ip,
            mcast_ip,
            IPV4_PROTO_UDP,
            &dg_mcast,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        {
            let mgr = SOCKET_MANAGER.lock();
            let sock = mgr.get_socket(udp).unwrap();
            test_eq!(sock.recv_buf.len(), 4);
            let bytes: Vec<u8> = sock.recv_buf.iter().copied().collect();
            test_eq!(&bytes[..], b"bcmc");
        }

        socket_free(udp);
        socket_free(listener);
        tcp_free_connection(listener_tcp);
        tcp_free_connection(child_tcp);
        let _ = child_sid;
        super::super::arp::ARP_CACHE.lock().remove(peer_ip);
        nic_unregister(nic);
    });

    test_case!("net_udp_declared_length_truncates_padding", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x60, 0x10]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x60, 0x20]);
        let our_ip = Ipv4Addr::new([10, 0, 60, 10]);
        let peer_ip = Ipv4Addr::new([10, 0, 60, 20]);
        let port = 47100u16;

        let (nic, _sent) = register_capture_nic(our_mac, our_ip);
        let udp = socket_alloc(SocketType::Udp).unwrap();
        test_true!(socket_bind(
            udp,
            SocketAddrV4::new(Ipv4Addr::unspecified(), port),
        ));

        // Valid datagram for "HELLO" with trailing padding inside the IPv4
        // payload. Only the declared 5 payload bytes may be delivered; the
        // checksum is computed over the declared length and ignores padding.
        let dg = build_udp_datagram(peer_ip.0, our_ip.0, 40000, port, b"HELLO");
        let mut padded = dg.clone();
        padded.extend_from_slice(b"SPOOF");
        let frame = ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            our_ip,
            IPV4_PROTO_UDP,
            &padded,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        {
            let mgr = SOCKET_MANAGER.lock();
            let sock = mgr.get_socket(udp).unwrap();
            test_eq!(sock.recv_buf.len(), 5);
            let bytes: Vec<u8> = sock.recv_buf.iter().copied().collect();
            test_eq!(&bytes[..], b"HELLO");
        }

        // Declared length larger than the available IPv4 payload is dropped.
        let mut too_long = dg.clone();
        let bad_len = (dg.len() + 4) as u16;
        too_long[4] = (bad_len >> 8) as u8;
        too_long[5] = (bad_len & 0xFF) as u8;
        let frame = ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            our_ip,
            IPV4_PROTO_UDP,
            &too_long,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        // Declared length smaller than the UDP header is dropped too.
        let mut too_short = dg.clone();
        too_short[4] = 0;
        too_short[5] = (UDP_HDR_LEN - 1) as u8;
        let frame = ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            our_ip,
            IPV4_PROTO_UDP,
            &too_short,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        test_eq!(
            SOCKET_MANAGER.lock().get_socket(udp).unwrap().recv_buf.len(),
            5
        );

        socket_free(udp);
        nic_unregister(nic);
    });

    test_case!("net_udp_checksum_uses_declared_length", {
        let dg = build_udp_datagram([10, 0, 1, 10], [10, 0, 1, 20], 53, 5000, b"hello");
        let src = [10, 0, 1, 10];
        let dst = [10, 0, 1, 20];
        test_true!(udp_checksum_valid(src, dst, &dg));

        // Trailing IPv4 padding is outside the declared UDP length and must
        // not participate in checksum validation.
        let mut padded = dg.clone();
        padded.extend_from_slice(b"SPOOF");
        test_true!(udp_checksum_valid(src, dst, &padded));

        // Changing the declared length makes the checksum inconsistent.
        let mut shorter = dg.clone();
        let len = (dg.len() - 1) as u16;
        shorter[4] = (len >> 8) as u8;
        shorter[5] = (len & 0xFF) as u8;
        test_true!(!udp_checksum_valid(src, dst, &shorter));

        let mut longer = padded.clone();
        let len = (dg.len() + 4) as u16;
        longer[4] = (len >> 8) as u8;
        longer[5] = (len & 0xFF) as u8;
        test_true!(!udp_checksum_valid(src, dst, &longer));

        // Length bounds are enforced before the zero-checksum bypass.
        let mut absurd = dg.clone();
        absurd[6] = 0;
        absurd[7] = 0;
        absurd[4] = 0;
        absurd[5] = 100;
        test_true!(!udp_checksum_valid(src, dst, &absurd));
        let mut tiny = dg.clone();
        tiny[6] = 0;
        tiny[7] = 0;
        tiny[4] = 0;
        tiny[5] = 4;
        test_true!(!udp_checksum_valid(src, dst, &tiny));
    });

    test_case!("net_udp_connected_socket_rejects_spoofed_source", {
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x61, 0x10]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x61, 0x20]);
        let spoof_mac = MacAddr::new([0x02, 0, 0, 0, 0x61, 0x30]);
        let our_ip = Ipv4Addr::new([10, 0, 61, 10]);
        let peer_ip = Ipv4Addr::new([10, 0, 61, 20]);
        let spoof_ip = Ipv4Addr::new([10, 0, 61, 30]);
        let port = 47200u16;
        let remote_port = 5000u16;

        let (nic, _sent) = register_capture_nic(our_mac, our_ip);
        let udp = socket_alloc(SocketType::Udp).unwrap();
        test_true!(socket_bind(
            udp,
            SocketAddrV4::new(Ipv4Addr::unspecified(), port),
        ));
        test_true!(socket_connect_user(
            udp,
            SocketAddrV4::new(peer_ip, remote_port),
        ));

        // Wrong source IP on the connected socket's port must not be delivered.
        let dg = build_udp_datagram(spoof_ip.0, our_ip.0, remote_port, port, b"bad");
        let frame = ipv4_frame(
            spoof_mac,
            our_mac,
            spoof_ip,
            our_ip,
            IPV4_PROTO_UDP,
            &dg,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        test_eq!(
            SOCKET_MANAGER.lock().get_socket(udp).unwrap().recv_buf.len(),
            0
        );

        // The configured peer is accepted.
        let dg = build_udp_datagram(peer_ip.0, our_ip.0, remote_port, port, b"ok");
        let frame = ipv4_frame(
            peer_mac,
            our_mac,
            peer_ip,
            our_ip,
            IPV4_PROTO_UDP,
            &dg,
        );
        super::super::net_handle_incoming_packet(nic, &frame);
        {
            let mgr = SOCKET_MANAGER.lock();
            let sock = mgr.get_socket(udp).unwrap();
            test_eq!(sock.recv_buf.len(), 2);
            let bytes: Vec<u8> = sock.recv_buf.iter().copied().collect();
            test_eq!(&bytes[..], b"ok");
        }

        socket_free(udp);
        nic_unregister(nic);
    });
}
