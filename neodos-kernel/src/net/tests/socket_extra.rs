#![allow(unused_imports)]
use crate::test_case;
use crate::test_eq;
use crate::test_true;
use alloc::vec;
use super::super::types::{
    Ipv4Addr, MacAddr, SocketAddrV4, SocketDirection, SocketType, TcpState,
};
use super::super::socket::{
    SOCKET_MANAGER, listener_has_pending, socket_accept_take, socket_alloc,
    socket_bind, socket_connect, socket_free, socket_listen, socket_recv,
    socket_set_tcp_conn,
};
use super::super::tcp::{
    TCP, TCP_FLAG_ACK, TCP_FLAG_FIN, TCP_FLAG_RST, TCP_FLAG_SYN, build_tcp_segment,
    send_tcp_segment, tcp_alloc_connection, tcp_close, tcp_free_connection,
    tcp_get_state, tcp_handle_reset_checked, tcp_recv, tcp_send, tcp_tick,
};
use super::super::loopback::{loopback_pump, loopback_send};

fn loopback_tcp_frame(
    src_ip: [u8; 4], dst_ip: [u8; 4],
    src_port: u16, dst_port: u16,
    seq: u32, ack: u32, flags: u8, window: u16, payload: &[u8],
) {
    let segment = build_tcp_segment(
        src_ip, dst_ip, src_port, dst_port, seq, ack, flags, window, payload,
    );
    let ip_hdr = super::super::ipv4::build_ipv4_header(
        Ipv4Addr(src_ip), Ipv4Addr(dst_ip),
        super::super::ipv4::IPV4_PROTO_TCP, segment.len(), 0,
    );
    let ip_bytes = unsafe {
        core::slice::from_raw_parts(
            &ip_hdr as *const super::super::ipv4::Ipv4Header as *const u8,
            super::super::ipv4::IPV4_HDR_MIN_LEN,
        )
    };
    let mut ip_pkt = alloc::vec::Vec::with_capacity(ip_bytes.len() + segment.len());
    ip_pkt.extend_from_slice(ip_bytes);
    ip_pkt.extend_from_slice(&segment);
    let frame = super::super::ethernet::build_ethernet_frame(
        MacAddr::loopback(), MacAddr::loopback(),
        super::super::ethernet::ETH_TYPE_IPV4, &ip_pkt,
    );
    loopback_send(&frame).expect("queue loopback TCP frame");
    loopback_pump();
}

pub fn register() {
    test_case!("tcp_begin_fin_handles_concurrent_peer_fin", {
        let tcp_id = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::Established;
            c.local = SocketAddrV4::new(Ipv4Addr::localhost(), 40176);
            c.remote = SocketAddrV4::new(Ipv4Addr::localhost(), 50176);
            c.send_base = 100;
            c.send_seq = 105;
            c.recv_seq = 500;
            c.fin_pending = true;
        }
        // Peer FIN arrives after the tick snapshot but before begin_fin.
        crate::net::tcp::tcp_handle_fin(
            tcp_id, 500,
            Ipv4Addr::localhost(), Ipv4Addr::localhost(), 50176, 40176,
        );
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::CloseWait));
        // Advancing for the deferred FIN must move CloseWait -> LastAck, not
        // overwrite it with FinWait1, and must only advance once.
        let now = crate::net::tcp::tcp_now_tsc();
        test_true!(crate::net::tcp::begin_fin(
            tcp_id, TcpState::Established, 105, TcpState::FinWait1, now,
        ).is_some());
        {
            let tcp = TCP.lock();
            let c = tcp.get_connection(tcp_id).unwrap();
            test_eq!(c.state, TcpState::LastAck);
            test_eq!(c.send_seq, 106);
            test_true!(!c.fin_pending);
        }
        // A stale duplicate begin must be rejected.
        test_eq!(crate::net::tcp::begin_fin(
            tcp_id, TcpState::CloseWait, 105, TcpState::LastAck, now,
        ), None);
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::LastAck));
        tcp_free_connection(tcp_id);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_close_synreceived_releases_tcp_slot_immediately", {
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 40176);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 50176);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connecting;
            s.local = local;
            s.remote = remote;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::SynReceived;
            c.local = local;
            c.remote = remote;
            c.recv_seq = 500;
            c.send_base = 2000;
            c.send_seq = 2001;
        }
        socket_free(sid);
        test_eq!(tcp_get_state(tcp_id), None);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_connect_on_active_socket_preserves_state", {
        let old_remote = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 2]), 8080);
        let new_remote = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 3]), 9090);
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let old_local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 1]), 40000);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.local = old_local;
            c.remote = old_remote;
            c.state = TcpState::Established;
        }
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let sock = mgr.get_socket_mut(sid).unwrap();
            sock.local = old_local;
            sock.remote = old_remote;
            sock.direction = SocketDirection::Connected;
        }
        test_eq!(socket_connect(sid, new_remote), false);
        {
            let mgr = SOCKET_MANAGER.lock();
            let sock = mgr.get_socket(sid).unwrap();
            test_eq!(sock.local, old_local);
            test_eq!(sock.remote, old_remote);
            test_eq!(sock.direction, SocketDirection::Connected);
        }
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::Established));
        socket_free(sid);
    });


    test_case!("tcp_loopback_rst_negative_and_forged_ack", {
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 48900);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 58900);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.recv_seq = 500;
            c.send_base = 100;
            c.send_seq = 101;
        }
        // Out-of-sequence RST via the loopback RX path must not close it.
        loopback_tcp_frame(
            remote.ip.0, local.ip.0, remote.port, local.port,
            505, 101, TCP_FLAG_RST, 65535, &[],
        );
        test_eq!(tcp_get_state(tid), Some(TcpState::Established));
        // Correct sequence from the wrong source IP is also ignored.
        loopback_tcp_frame(
            [127, 0, 0, 2], local.ip.0, remote.port, local.port,
            500, 101, TCP_FLAG_RST, 65535, &[],
        );
        test_eq!(tcp_get_state(tid), Some(TcpState::Established));
        // A forged ACK in SynSent must not complete the handshake.
        let sid2 = socket_alloc(SocketType::Tcp).unwrap();
        let tid2 = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid2, tid2);
        let local2 = SocketAddrV4::new(Ipv4Addr::localhost(), 48901);
        let remote2 = SocketAddrV4::new(Ipv4Addr::localhost(), 58901);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid2).unwrap();
            s.direction = SocketDirection::Connecting;
            s.local = local2;
            s.remote = remote2;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid2).unwrap();
            c.state = TcpState::SynSent;
            c.local = local2;
            c.remote = remote2;
            c.send_base = 1000;
            c.send_seq = 1001;
        }
        loopback_tcp_frame(
            remote2.ip.0, local2.ip.0, remote2.port, local2.port,
            123, 1001, TCP_FLAG_ACK, 65535, &[],
        );
        test_eq!(tcp_get_state(tid2), Some(TcpState::SynSent));
        loopback_tcp_frame(
            remote2.ip.0, local2.ip.0, remote2.port, local2.port,
            5000, 1001, TCP_FLAG_SYN | TCP_FLAG_ACK, 65535, &[],
        );
        test_eq!(tcp_get_state(tid2), Some(TcpState::Established));
        // In-order data advances recv_seq to 501. A RST carrying the stale
        // pre-advance sequence 500 must still be rejected; only 501 closes.
        loopback_tcp_frame(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, 101, TCP_FLAG_ACK | 0x08, 65535, b"x",
        );
        test_eq!(TCP.lock().get_connection(tid).unwrap().recv_seq, 501);
        loopback_tcp_frame(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, 101, TCP_FLAG_RST, 65535, &[],
        );
        test_eq!(tcp_get_state(tid), Some(TcpState::Established));
        loopback_tcp_frame(
            remote.ip.0, local.ip.0, remote.port, local.port,
            501, 101, TCP_FLAG_RST, 65535, &[],
        );
        test_eq!(tcp_get_state(tid), Some(TcpState::Closed));
        test_true!(crate::net::tcp::tcp_failed(tid));
        test_true!(crate::net::socket::socket_failed(sid));
        test_true!(socket_recv(sid, &mut [0u8; 4]).is_err());
        tcp_free_connection(tid);
        tcp_free_connection(tid2);
        socket_free(sid);
        socket_free(sid2);
        loopback_pump();
    });

    test_case!("tcp_loopback_half_close_delivers_data_and_fin", {
        let cli_sid = socket_alloc(SocketType::Tcp).unwrap();
        let cli_tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(cli_sid, cli_tid);
        let srv_sid = socket_alloc(SocketType::Tcp).unwrap();
        let srv_tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(srv_sid, srv_tid);
        let cli_local = SocketAddrV4::new(Ipv4Addr::localhost(), 49000);
        let srv_local = SocketAddrV4::new(Ipv4Addr::localhost(), 59000);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let c = mgr.get_socket_mut(cli_sid).unwrap();
            c.direction = SocketDirection::Connected;
            c.local = cli_local;
            c.remote = srv_local;
            let s = mgr.get_socket_mut(srv_sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = srv_local;
            s.remote = cli_local;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(cli_tid).unwrap();
            c.state = TcpState::Established;
            c.local = cli_local;
            c.remote = srv_local;
            c.send_base = 1000;
            c.send_seq = 1000;
            c.recv_seq = 2000;
            let s = tcp.get_connection_mut(srv_tid).unwrap();
            s.state = TcpState::Established;
            s.local = srv_local;
            s.remote = cli_local;
            s.send_base = 2000;
            s.send_seq = 2000;
            s.recv_seq = 1000;
        }
        // Client half-closes: its FIN reaches the server; the server remains
        // in CloseWait and sends data back while the client is FinWait2.
        tcp_close(cli_tid);
        loopback_pump();
        test_eq!(tcp_get_state(cli_tid), Some(TcpState::FinWait2));
        test_eq!(tcp_get_state(srv_tid), Some(TcpState::CloseWait));
        // No data yet: SocketRecv reports would-block.
        test_true!(socket_recv(cli_sid, &mut [0u8; 4]).is_err());
        test_eq!(tcp_send(srv_tid, b"after-fin"), Ok(9));
        let mut got_after_fin = false;
        for _ in 0..16 {
            tcp_tick();
            loopback_pump();
            let mut buf = [0u8; 16];
            if let Ok(n) = tcp_recv(cli_tid, &mut buf) {
                test_eq!(n, 9);
                test_eq!(&buf[..n], b"after-fin");
                got_after_fin = true;
                break;
            }
        }
        test_true!(got_after_fin);
        test_eq!(TCP.lock().get_connection(cli_tid).unwrap().recv_buf.len(), 0);
        test_eq!(tcp_get_state(cli_tid), Some(TcpState::FinWait2));
        // Server closes too; client completes TIME_WAIT/Closed and both slots
        // are released by their owning sockets.
        tcp_close(srv_tid);
        for _ in 0..32 {
            tcp_tick();
            loopback_pump();
            if matches!(
                tcp_get_state(cli_tid),
                Some(TcpState::TimeWait) | Some(TcpState::Closed)
            ) && tcp_get_state(srv_tid) == Some(TcpState::Closed)
            {
                break;
            }
        }
        if tcp_get_state(cli_tid) == Some(TcpState::TimeWait) {
            if let Some(c) = TCP.lock().get_connection_mut(cli_tid) {
                c.last_tx_tsc = 0;
            }
            tcp_tick();
            loopback_pump();
        }
        test_eq!(tcp_get_state(cli_tid), Some(TcpState::Closed));
        test_eq!(tcp_get_state(srv_tid), Some(TcpState::Closed));
        // Graceful close remains EOF (not a failure/would-block) through the
        // public socket API.
        test_eq!(socket_recv(cli_sid, &mut [0u8; 4]), Ok(0));
        socket_free(cli_sid);
        socket_free(srv_sid);
        test_eq!(tcp_get_state(cli_tid), None);
        test_eq!(tcp_get_state(srv_tid), None);
        loopback_pump();
    });
    test_case!("tcp_resolved_local_ip_rejects_wrong_destination", {
        use super::super::socket::{socket_connect, socket_listen};
        // Listener on 127.0.0.1:59060.
        let srv_sock = socket_alloc(SocketType::Tcp).unwrap();
        let srv_listen_tcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(srv_sock, srv_listen_tcp);
        test_true!(socket_bind(
            srv_sock,
            SocketAddrV4::new(Ipv4Addr::localhost(), 59060),
        ));
        test_true!(socket_listen(srv_sock));
        // Client binds wildcard port 0; local IP is resolved during SYN/ARP.
        let cli_sock = socket_alloc(SocketType::Tcp).unwrap();
        let cli_tcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(cli_sock, cli_tcp);
        test_true!(socket_bind(
            cli_sock,
            SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
        ));
        test_true!(socket_connect(
            cli_sock,
            SocketAddrV4::new(Ipv4Addr::localhost(), 59060),
        ));
        for _ in 0..64 {
            tcp_tick();
            loopback_pump();
            if tcp_get_state(cli_tcp) == Some(TcpState::Established)
                && listener_has_pending(srv_sock)
            {
                break;
            }
        }
        let cli_local = SOCKET_MANAGER.lock().get_socket(cli_sock).unwrap().local;
        test_eq!(cli_local.ip, Ipv4Addr::localhost());
        test_eq!(tcp_get_state(cli_tcp), Some(TcpState::Established));
        let srv_conn = socket_accept_take(srv_sock).expect("accept");
        let srv_tcp = SOCKET_MANAGER.lock().get_socket(srv_conn).unwrap().tcp_conn_id.unwrap();
        let (recv_seq, send_seq) = {
            let tcp = TCP.lock();
            let c = tcp.get_connection(cli_tcp).unwrap();
            (c.recv_seq, c.send_seq)
        };
        // A precise RST aimed at another local IP on the same port must not
        // match the resolved 127.0.0.1 socket.
        loopback_tcp_frame(
            [127, 0, 0, 1], [127, 0, 0, 2],
            59060, cli_local.port, recv_seq, send_seq,
            TCP_FLAG_RST | TCP_FLAG_ACK, 65535, &[],
        );
        test_eq!(tcp_get_state(cli_tcp), Some(TcpState::Established));
        // The same RST addressed to the resolved local IP closes it.
        loopback_tcp_frame(
            [127, 0, 0, 1], [127, 0, 0, 1],
            59060, cli_local.port, recv_seq, send_seq,
            TCP_FLAG_RST | TCP_FLAG_ACK, 65535, &[],
        );
        test_eq!(tcp_get_state(cli_tcp), Some(TcpState::Closed));
        tcp_free_connection(cli_tcp);
        tcp_free_connection(srv_tcp);
        tcp_free_connection(srv_listen_tcp);
        socket_free(cli_sock);
        socket_free(srv_conn);
        socket_free(srv_sock);
        loopback_pump();
    });

    test_case!("tcp_closewait_backlog_dedups_syn_until_accepted", {
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let ltcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, ltcp);
        let local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 89, 2]), 48220);
        test_true!(socket_bind(listener, local));
        test_true!(socket_listen(listener));
        let peer = SocketAddrV4::new(Ipv4Addr::new([10, 0, 89, 1]), 59220);
        let syn = build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            500, 0, TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &syn);
        let child = SOCKET_MANAGER.lock().get_socket(listener)
            .unwrap().accept_backlog[0];
        let child_tcp = SOCKET_MANAGER.lock().get_socket(child)
            .unwrap().tcp_conn_id.unwrap();
        let server_seq = TCP.lock().get_connection(child_tcp).unwrap().send_seq;
        // Complete handshake, then peer FIN before accept -> CloseWait child.
        let ack = build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            501, server_seq, TCP_FLAG_ACK, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &ack);
        let fin = build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            501, server_seq, TCP_FLAG_FIN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &fin);
        test_eq!(tcp_get_state(child_tcp), Some(TcpState::CloseWait));
        // Retransmitted SYN while child still waits in backlog is absorbed.
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &syn);
        {
            let mgr = SOCKET_MANAGER.lock();
            let l = mgr.get_socket(listener).unwrap();
            test_eq!(l.accept_backlog.len(), 1);
            test_eq!(l.accept_backlog[0], child);
        }
        // After accept removes the child (still CloseWait), the same original
        // SYN/ISN is still a duplicate and must not create another child.
        test_eq!(socket_accept_take(listener), Some(child));
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &syn);
        test_eq!(
            SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(),
            0
        );
        // A fresh SYN with a new ISN on the recycled 4-tuple is a new
        // connection and gets its own child.
        let syn_new = build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            900, 0, TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &syn_new);
        {
            let mgr = SOCKET_MANAGER.lock();
            let l = mgr.get_socket(listener).unwrap();
            test_eq!(l.accept_backlog.len(), 1);
            test_true!(l.accept_backlog[0] != child);
        }
        socket_free(listener);
        socket_free(child);
        loopback_pump();
    });

    test_case!("tcp_loopback_deferred_fin_after_buffered_data_completes", {
        let cli_sid = socket_alloc(SocketType::Tcp).unwrap();
        let cli_tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(cli_sid, cli_tid);
        let srv_sid = socket_alloc(SocketType::Tcp).unwrap();
        let srv_tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(srv_sid, srv_tid);
        let cli_local = SocketAddrV4::new(Ipv4Addr::localhost(), 49010);
        let srv_local = SocketAddrV4::new(Ipv4Addr::localhost(), 59010);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let c = mgr.get_socket_mut(cli_sid).unwrap();
            c.direction = SocketDirection::Connected;
            c.local = cli_local;
            c.remote = srv_local;
            let s = mgr.get_socket_mut(srv_sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = srv_local;
            s.remote = cli_local;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(cli_tid).unwrap();
            c.state = TcpState::Established;
            c.local = cli_local;
            c.remote = srv_local;
            c.send_base = 1000;
            c.send_seq = 1000;
            c.recv_seq = 2000;
            let s = tcp.get_connection_mut(srv_tid).unwrap();
            s.state = TcpState::Established;
            s.local = srv_local;
            s.remote = cli_local;
            s.send_base = 2000;
            s.send_seq = 2000;
            s.recv_seq = 1000;
        }
        test_eq!(tcp_send(cli_tid, b"deferred"), Ok(8));
        // close with unsent data parks FIN pending; the next ticks flush data
        // then send FIN (with SND.NXT advanced before loopback delivery).
        tcp_close(cli_tid);
        let mut got_data = false;
        for _ in 0..64 {
            tcp_tick();
            loopback_pump();
            let mut buf = [0u8; 16];
            if !got_data {
                if let Ok(n) = tcp_recv(srv_tid, &mut buf) {
                    test_eq!(n, 8);
                    test_eq!(&buf[..n], b"deferred");
                    got_data = true;
                }
            }
            if tcp_get_state(cli_tid) == Some(TcpState::FinWait2)
                && tcp_get_state(srv_tid) == Some(TcpState::CloseWait)
            {
                break;
            }
        }
        test_true!(got_data);
        test_eq!(tcp_get_state(cli_tid), Some(TcpState::FinWait2));
        test_eq!(tcp_get_state(srv_tid), Some(TcpState::CloseWait));
        tcp_close(srv_tid);
        for _ in 0..32 {
            tcp_tick();
            loopback_pump();
            if matches!(
                tcp_get_state(cli_tid),
                Some(TcpState::TimeWait) | Some(TcpState::Closed)
            ) && tcp_get_state(srv_tid) == Some(TcpState::Closed)
            {
                break;
            }
        }
        if tcp_get_state(cli_tid) == Some(TcpState::TimeWait) {
            if let Some(c) = TCP.lock().get_connection_mut(cli_tid) {
                c.last_tx_tsc = 0;
            }
            tcp_tick();
            loopback_pump();
        }
        test_eq!(tcp_get_state(cli_tid), Some(TcpState::Closed));
        test_eq!(tcp_get_state(srv_tid), Some(TcpState::Closed));
        test_true!(!crate::net::tcp::tcp_failed(cli_tid));
        test_true!(!crate::net::tcp::tcp_failed(srv_tid));
        socket_free(cli_sid);
        socket_free(srv_sid);
        test_eq!(tcp_get_state(cli_tid), None);
        test_eq!(tcp_get_state(srv_tid), None);
        loopback_pump();
    });

    test_case!("tcp_loopback_single_block_acked_without_rto_retransmit", {
        let cli_sid = socket_alloc(SocketType::Tcp).unwrap();
        let cli_tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(cli_sid, cli_tid);
        let srv_sid = socket_alloc(SocketType::Tcp).unwrap();
        let srv_tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(srv_sid, srv_tid);
        let cli_local = SocketAddrV4::new(Ipv4Addr::localhost(), 49020);
        let srv_local = SocketAddrV4::new(Ipv4Addr::localhost(), 59020);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let c = mgr.get_socket_mut(cli_sid).unwrap();
            c.direction = SocketDirection::Connected;
            c.local = cli_local;
            c.remote = srv_local;
            let sv = mgr.get_socket_mut(srv_sid).unwrap();
            sv.direction = SocketDirection::Connected;
            sv.local = srv_local;
            sv.remote = cli_local;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(cli_tid).unwrap();
            c.state = TcpState::Established;
            c.local = cli_local;
            c.remote = srv_local;
            c.send_base = 1000;
            c.send_seq = 1000;
            c.recv_seq = 2000;
            c.window = 65535;
            let s = tcp.get_connection_mut(srv_tid).unwrap();
            s.state = TcpState::Established;
            s.local = srv_local;
            s.remote = cli_local;
            s.send_base = 2000;
            s.send_seq = 2000;
            s.recv_seq = 1000;
            s.window = 65535;
        }
        test_eq!(tcp_send(cli_tid, b"once"), Ok(4));
        // The first tick's synchronous loopback ACK must be accepted before
        // commit; the block is acknowledged immediately, not left for RTO.
        tcp_tick();
        loopback_pump();
        {
            let tcp = TCP.lock();
            let c = tcp.get_connection(cli_tid).unwrap();
            test_true!(c.send_buf.is_empty());
            test_eq!(c.send_base, 1004);
            test_eq!(c.send_seq, 1004);
            test_eq!(tcp.get_connection(srv_tid).unwrap().recv_buf.len(), 4);
        }
        // A second tick must not re-deliver the block.
        tcp_tick();
        loopback_pump();
        test_eq!(TCP.lock().get_connection(srv_tid).unwrap().recv_buf.len(), 4);
        tcp_free_connection(cli_tid);
        tcp_free_connection(srv_tid);
        socket_free(cli_sid);
        socket_free(srv_sid);
    });

    test_case!("tcp_orphan_timewait_keeps_pending_ack_until_retry", {
        use crate::net::nic::{nic_register, nic_registry, nic_unregister};
        let tid = tcp_alloc_connection().unwrap();
        let our_ip = Ipv4Addr::new([10, 0, 90, 1]);
        let peer_ip = Ipv4Addr::new([10, 0, 90, 2]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x90, 2]);
        let local = SocketAddrV4::new(our_ip, 48880);
        let remote = SocketAddrV4::new(peer_ip, 58880);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::FinWait2;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.reap_pending = true;
            c.last_tx_tsc = 0;
        }
        // No NIC: entering TimeWait cannot send the final ACK, and orphan
        // reaping must keep the TCB while ack_pending is set.
        crate::net::tcp::tcp_handle_fin(
            tid, 500, peer_ip, our_ip, remote.port, local.port,
        );
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        test_true!(TCP.lock().get_connection(tid).unwrap().ack_pending);
        crate::net::tcp::tcp_reap_orphans();
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        // Bring up a NIC; tick retries the pending ACK, closes cleanly, and
        // finally reaps the orphan TCB.
        let sent = alloc::sync::Arc::new(spin::Mutex::new(alloc::vec::Vec::new()));
        let nic_id = nic_register(alloc::boxed::Box::new(super::CaptureNic {
            mac: MacAddr::new([0x02, 0, 0, 0, 0x90, 1]),
            ip: our_ip,
            sent: sent.clone(),
        })).expect("register capture NIC");
        {
            let mut reg = nic_registry();
            reg.set_ip(nic_id, our_ip);
            reg.set_mask(nic_id, Ipv4Addr::new([255, 255, 255, 0]));
        }
        crate::net::arp::arp_insert(peer_ip, peer_mac);
        crate::net::tcp::tcp_set_nic(tid, Some(nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.ack_retry_tsc = 0;
        }
        tcp_tick();
        test_eq!(sent.lock().len(), 1);
        {
            let frames = sent.lock();
            let ack = &frames[0];
            test_true!(ack.len() >= 54);
            test_true!(ack[47] & TCP_FLAG_ACK != 0);
            test_eq!(&ack[42..46], &501u32.to_be_bytes());
        }
        // ACK sent but potentially lost in transit: TCB stays in TimeWait so
        // a retransmitted FIN is still answered.
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        crate::net::tcp::tcp_handle_fin(
            tid, 500, peer_ip, our_ip, remote.port, local.port,
        );
        test_eq!(sent.lock().len(), 2);
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        // After the bounded linger the orphan slot is released.
        if let Some(c) = TCP.lock().get_connection_mut(tid) {
            c.last_tx_tsc = 0;
        }
        tcp_tick();
        test_eq!(tcp_get_state(tid), None);
        nic_unregister(nic_id);
        loopback_pump();
    });

    test_case!("tcp_orphan_closing_timewait_and_reap_bounds", {
        use crate::net::nic::{nic_register, nic_registry, nic_unregister};
        // Closing + peer ACK moves to TimeWait so a retransmitted FIN after a
        // lost ACK is still answered; the orphan survives while ACK pending.
        let tid = tcp_alloc_connection().unwrap();
        let our_ip = Ipv4Addr::new([10, 0, 91, 1]);
        let peer_ip = Ipv4Addr::new([10, 0, 91, 2]);
        let local = SocketAddrV4::new(our_ip, 48890);
        let remote = SocketAddrV4::new(peer_ip, 58890);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::Closing;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.ack_pending = true;
            c.reap_pending = true;
            c.last_tx_tsc = 0;
        }
        crate::net::tcp::tcp_handle_ack_orphan(tid, 500, 101, 65535);
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        test_true!(TCP.lock().get_connection(tid).unwrap().ack_pending);
        crate::net::tcp::tcp_reap_orphans();
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        let sent = alloc::sync::Arc::new(spin::Mutex::new(alloc::vec::Vec::new()));
        let nic_id = nic_register(alloc::boxed::Box::new(super::CaptureNic {
            mac: MacAddr::new([0x02, 0, 0, 0, 0x91, 1]),
            ip: our_ip,
            sent: sent.clone(),
        })).expect("register capture NIC");
        {
            let mut reg = nic_registry();
            reg.set_ip(nic_id, our_ip);
            reg.set_mask(nic_id, Ipv4Addr::new([255, 255, 255, 0]));
        }
        crate::net::arp::arp_insert(peer_ip, MacAddr::new([0x02, 0, 0, 0, 0x91, 2]));
        crate::net::tcp::tcp_set_nic(tid, Some(nic_id));
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.ack_retry_tsc = 0;
        }
        tcp_tick();
        test_eq!(sent.lock().len(), 1);
        test_eq!(tcp_get_state(tid), Some(TcpState::TimeWait));
        crate::net::tcp::tcp_handle_fin(
            tid, 500, peer_ip, our_ip, remote.port, local.port,
        );
        test_eq!(sent.lock().len(), 2);
        if let Some(c) = TCP.lock().get_connection_mut(tid) {
            c.last_tx_tsc = 0;
        }
        tcp_tick();
        test_eq!(tcp_get_state(tid), None);
        nic_unregister(nic_id);

        // LastAck -> Closed clears a stale pending ACK and does not leak.
        let tid2 = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid2).unwrap();
            c.state = TcpState::LastAck;
            c.local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 91, 1]), 48891);
            c.remote = SocketAddrV4::new(Ipv4Addr::new([10, 0, 91, 2]), 58891);
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.ack_pending = true;
            c.reap_pending = true;
            c.last_tx_tsc = 0;
        }
        crate::net::tcp::tcp_handle_ack_orphan(tid2, 500, 101, 65535);
        test_eq!(tcp_get_state(tid2), Some(TcpState::Closed));
        test_true!(!TCP.lock().get_connection(tid2).unwrap().ack_pending);
        crate::net::tcp::tcp_reap_orphans();
        test_eq!(tcp_get_state(tid2), None);

        // FinWait2 linger bounds cleanup even with a stale pending ACK flag;
        // a recent timestamp is not reaped.
        let tid3 = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid3).unwrap();
            c.state = TcpState::FinWait2;
            c.local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 91, 1]), 48892);
            c.remote = SocketAddrV4::new(Ipv4Addr::new([10, 0, 91, 2]), 58892);
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
            c.ack_pending = true;
            c.reap_pending = true;
            c.last_tx_tsc = crate::net::tcp::tcp_now_tsc();
        }
        crate::net::tcp::tcp_reap_orphans();
        test_eq!(tcp_get_state(tid3), Some(TcpState::FinWait2));
        if let Some(c) = TCP.lock().get_connection_mut(tid3) {
            c.last_tx_tsc = 0;
        }
        crate::net::tcp::tcp_reap_orphans();
        test_eq!(tcp_get_state(tid3), None);
        loopback_pump();
    });

    test_case!("udp_bind_zero_falls_back_without_hardware_entropy", {
        struct HwRestore;
        impl Drop for HwRestore {
            fn drop(&mut self) {
                crate::random::set_hw_failure_for_test(false);
                crate::random::reset_for_test();
            }
        }
        let _restore = HwRestore;
        crate::random::set_hw_failure_for_test(true);
        crate::random::reset_for_test();
        // UDP bind(0) must still work (DNS/DHCP/ntpd) with a non-crypto
        // fallback port source, while TCP bind(0) remains fail-closed.
        let udp = socket_alloc(SocketType::Udp).unwrap();
        test_true!(socket_bind(
            udp, SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
        ));
        let port = SOCKET_MANAGER.lock().get_socket(udp).unwrap().local.port;
        test_true!(port >= 49152 && port <= 57343);
        socket_free(udp);
        let tcp = socket_alloc(SocketType::Tcp).unwrap();
        test_true!(!socket_bind(
            tcp, SocketAddrV4::new(Ipv4Addr::unspecified(), 0),
        ));
        socket_free(tcp);
    });

}
