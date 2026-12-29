#![allow(unused_imports)]
use crate::test_case;
use crate::test_eq;
use crate::test_true;
use alloc::format;
use alloc::vec;
use super::super::types::{TcpState, MacAddr, Ipv4Addr, SocketType, SocketDirection, SocketAddrV4};
use super::super::arp::ArpCache;
use super::super::socket::{
    SocketManager, SOCKET_MANAGER, SendError, MAX_ACCEPT_BACKLOG,
    socket_accept_take, socket_alloc, socket_bind, socket_close, socket_connect,
    socket_free, socket_listen, socket_poll_writable, socket_recv, socket_send,
    socket_set_tcp_conn, socket_write_wait_reason,
};
use super::super::tcp::{
    tcp_alloc_connection, tcp_bind, tcp_listen, tcp_connect, tcp_close,
    tcp_get_state, tcp_free_connection, tcp_send, tcp_send_space, tcp_recv, tcp_tick,
    TCP, TCP_SEND_BUF,
};
use super::super::nic::NicRegistry;
use super::super::ipv4::{compute_ip_checksum, build_ipv4_header, Ipv4Header};
use super::super::icmp::IcmpHeader;
use super::super::udp::UdpHeader;

use super::{CaptureNic, LinkNic, capture_nic};
pub fn register() {
    test_case!("socket_auto_port_assign", {
        // Test 1: SocketManager's ephemeral port allocator (direct unit test)
        let mut mgr = SocketManager::new();
        let port1 = mgr.allocate_ephemeral_port();
        test_true!(port1 >= 49152);
        let port2 = mgr.allocate_ephemeral_port();
        test_true!(port2 >= 49152);
        // Sequential allocator gives unique values
        test_true!(port2 != port1 || port1 == 65535);

        // Test 2: socket_bind with port 0 → auto-assign ephemeral
        let id = {
            let mut mgr = SOCKET_MANAGER.lock();
            mgr.alloc_socket(SocketType::Udp).unwrap()
        };
        test_true!(socket_bind(id, SocketAddrV4::new(Ipv4Addr::unspecified(), 0)));
        let port = {
            let mgr = SOCKET_MANAGER.lock();
            mgr.get_socket(id).unwrap().local.port
        };
        test_true!(port >= 49152);
        test_true!(port != 0);

        // Test 3: Explicit port is preserved (not overwritten)
        let id2 = {
            let mut mgr = SOCKET_MANAGER.lock();
            mgr.alloc_socket(SocketType::Udp).unwrap()
        };
        test_true!(socket_bind(id2, SocketAddrV4::new(Ipv4Addr::new([10, 0, 2, 15]), 8080)));
        {
            let mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket(id2).unwrap();
            test_eq!(s.local.port, 8080);
            test_eq!(s.local.ip, Ipv4Addr::new([10, 0, 2, 15]));
        }

        // Cleanup
        SOCKET_MANAGER.lock().free_socket(id);
        SOCKET_MANAGER.lock().free_socket(id2);
    });

    test_case!("net_socket_poll_readiness", {
        // sys_poll readiness helpers (#307).
        let sock = SOCKET_MANAGER.lock().alloc_socket(SocketType::Udp).unwrap();
        test_true!(!super::super::socket::socket_poll_readable(sock));
        test_true!(!super::super::socket::socket_poll_writable(sock));
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sock).unwrap();
            s.recv_buf.extend_from_slice(b"x");
            s.direction = SocketDirection::Connected;
        }
        test_true!(super::super::socket::socket_poll_readable(sock));
        test_true!(super::super::socket::socket_poll_writable(sock));
        test_true!(!super::super::socket::socket_poll_hup(sock));
        SOCKET_MANAGER.lock().get_socket_mut(sock).unwrap().direction = SocketDirection::Closed;
        test_true!(super::super::socket::socket_poll_hup(sock));
        SOCKET_MANAGER.lock().free_socket(sock);
    });

    // ── Write wait + EOF (#712 / D5) ──

    /// Socket + TCP connection in `Established`, ready to send/recv.
    fn tcp_socket_established() -> (u32, u32) {
        let sid = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 40000);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 80);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
        }
        (sid, tcp_id)
    }

    /// Pretend every unacknowledged byte was ACKed.
    fn drain_send_buffer(tcp_id: u32) {
        let mut tcp = TCP.lock();
        let c = tcp.get_connection_mut(tcp_id).unwrap();
        c.send_buf.clear();
        c.send_base = c.send_seq;
    }

    test_case!("tcp_send_space_tracks_buffer", {
        let id = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            tcp.get_connection_mut(id).unwrap().state = TcpState::Established;
        }
        test_eq!(tcp_send_space(id), TCP_SEND_BUF);
        test_eq!(tcp_send(id, &vec![0u8; 100]).unwrap(), 100);
        test_eq!(tcp_send_space(id), TCP_SEND_BUF - 100);
        tcp_free_connection(id);
    });

    test_case!("socket_send_full_buffer_is_again", {
        let (sid, tcp_id) = tcp_socket_established();
        test_eq!(socket_send(sid, &vec![0u8; TCP_SEND_BUF]), Ok(TCP_SEND_BUF));
        test_eq!(socket_send(sid, b"x"), Err(SendError::Full));
        drain_send_buffer(tcp_id);
        test_eq!(socket_send(sid, b"x"), Ok(1));
        SOCKET_MANAGER.lock().free_socket(sid);
        tcp_free_connection(tcp_id);
    });

    test_case!("socket_recv_reports_eof", {
        let (sid, tcp_id) = tcp_socket_established();
        let mut buf = [0u8; 8];
        // Nothing arrived yet and the connection is open: retryable.
        test_true!(socket_recv(sid, &mut buf).is_err());
        // Peer FIN consumed: EOF.
        {
            let mut tcp = TCP.lock();
            tcp.get_connection_mut(tcp_id).unwrap().state = TcpState::CloseWait;
        }
        test_eq!(socket_recv(sid, &mut buf), Ok(0));
        // Application closed and the connection object is reaped: still EOF.
        socket_close(sid);
        tcp_free_connection(tcp_id);
        test_eq!(socket_recv(sid, &mut buf), Ok(0));
        SOCKET_MANAGER.lock().free_socket(sid);
    });

    test_case!("socket_write_wait_reason_tracks_space", {
        let (sid, tcp_id) = tcp_socket_established();
        test_eq!(socket_write_wait_reason(sid), Ok(None));
        test_eq!(socket_send(sid, &vec![0u8; TCP_SEND_BUF]), Ok(TCP_SEND_BUF));
        test_eq!(
            socket_write_wait_reason(sid),
            Ok(Some(crate::kwait::WaitReason::SocketWrite { socket_id: sid }))
        );
        drain_send_buffer(tcp_id);
        test_eq!(socket_write_wait_reason(sid), Ok(None));
        SOCKET_MANAGER.lock().free_socket(sid);
        tcp_free_connection(tcp_id);
    });

    test_case!("socket_poll_writable_requires_space", {
        let (sid, tcp_id) = tcp_socket_established();
        test_true!(socket_poll_writable(sid));
        test_eq!(socket_send(sid, &vec![0u8; TCP_SEND_BUF]), Ok(TCP_SEND_BUF));
        test_true!(!socket_poll_writable(sid));
        drain_send_buffer(tcp_id);
        test_true!(socket_poll_writable(sid));
        SOCKET_MANAGER.lock().free_socket(sid);
        tcp_free_connection(tcp_id);
    });

    test_case!("socket_write_wait_reason_magic_roundtrip", {
        let reason = crate::kwait::WaitReason::SocketWrite { socket_id: 42 };
        test_eq!(
            crate::kwait::WaitReason::decode_magic(reason.encode_magic()),
            Some(reason)
        );
    });

    test_case!("socket_ob_destroy_releases_native_socket", {
        let sid = crate::net::socket::socket_alloc(SocketType::Udp).unwrap();
        test_true!(crate::net::socket::socket_exists_public(sid));
        let name = alloc::format!("SOCKOB{}", sid);
        let ob_id = crate::object::ob_create_object(
            crate::object::ObType::Socket, &name, sid as u64, 0,
            Some(&crate::net::socket::SOCKET_OPS),
        ).unwrap();
        crate::object::ob_close_object(ob_id).unwrap();
        test_true!(!crate::net::socket::socket_exists_public(sid));
        test_true!(SOCKET_MANAGER.lock().get_socket(sid).is_none());
    });

    test_case!("socket_ob_destroy_closes_tcp_connection", {
        let (sid, tcp_id) = tcp_socket_established();
        let name = alloc::format!("SOCKTCP{}", sid);
        let ob_id = crate::object::ob_create_object(
            crate::object::ObType::Socket, &name, sid as u64, 0,
            Some(&crate::net::socket::SOCKET_OPS),
        ).unwrap();
        crate::object::ob_close_object(ob_id).unwrap();
        test_true!(!crate::net::socket::socket_exists_public(sid));
        test_true!(SOCKET_MANAGER.lock().get_socket(sid).is_none());
        // The connection must leave Established via FIN and be marked for
        // orphan reaping instead of leaking forever.
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::FinWait1));
        test_true!(TCP.lock().get_connection(tcp_id).unwrap().reap_pending);
        tcp_free_connection(tcp_id);
    });

    test_case!("socket_free_removes_listener_backlog_and_closes_children", {
        let listener = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        test_true!(socket_listen(listener));
        let (child, tcp_id) = tcp_socket_established();
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let l = mgr.get_socket_mut(listener).unwrap();
            l.accept_backlog.push(child);
            let c = mgr.get_socket_mut(child).unwrap();
            c.listener_id = Some(listener);
        }
        socket_free(listener);
        test_true!(SOCKET_MANAGER.lock().get_socket(listener).is_none());
        test_true!(SOCKET_MANAGER.lock().get_socket(child).is_none());
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::FinWait1));
        test_true!(TCP.lock().get_connection(tcp_id).unwrap().reap_pending);
        tcp_free_connection(tcp_id);
    });

    test_case!("tcp_tick_flushes_closewait_orphan", {
        let tcp_id = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::CloseWait;
            c.local = SocketAddrV4::new(Ipv4Addr::localhost(), 40010);
            c.remote = SocketAddrV4::new(Ipv4Addr::localhost(), 50010);
            c.send_base = 10;
            c.send_seq = 10;
            c.send_buf.extend(b"abc".iter().copied());
        }
        tcp_close(tcp_id);
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::CloseWait));
        test_true!(TCP.lock().get_connection(tcp_id).unwrap().fin_pending);
        tcp_tick();
        // The CloseWait job was scheduled and transmitted the buffered bytes;
        // without the snapshot fix send_seq would still be 10.
        let tcp = TCP.lock();
        let c = tcp.get_connection(tcp_id).unwrap();
        test_eq!(c.send_seq, 13);
        drop(c);
        drop(tcp);
        super::super::loopback::loopback_pump();
        tcp_free_connection(tcp_id);
    });

    test_case!("tcp_tick_reaps_finwait2_orphan", {
        let tcp_id = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::FinWait2;
            c.reap_pending = true;
        }
        tcp_tick();
        test_eq!(tcp_get_state(tcp_id), None);
    });

    test_case!("socket_wait_abort_result_tracks_liveness", {
        let sid = socket_alloc(SocketType::Udp).unwrap();
        let magic = crate::kwait::WaitReason::SocketRead { socket_id: sid }.encode_magic();
        test_eq!(crate::object::wait_target_abort_result(magic), None);
        socket_free(sid);
        test_eq!(
            crate::object::wait_target_abort_result(magic),
            Some(crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE)
        );
    });

    test_case!("tcp_closewait_retransmit_does_not_add_fin", {
        use alloc::sync::Arc;
        let our_mac = MacAddr::new([0x02, 0, 0, 0, 0x71, 1]);
        let peer_mac = MacAddr::new([0x02, 0, 0, 0, 0x71, 2]);
        let our_ip = Ipv4Addr::new([10, 0, 71, 1]);
        let peer_ip = Ipv4Addr::new([10, 0, 71, 2]);
        let sent = Arc::new(spin::Mutex::new(alloc::vec::Vec::new()));
        let nic_id = crate::net::nic::nic_register(alloc::boxed::Box::new(CaptureNic {
            mac: our_mac, ip: our_ip, sent: sent.clone(),
        })).expect("register capture nic");
        crate::net::nic::nic_set_ip(nic_id, our_ip);
        crate::net::arp::arp_insert(peer_ip, peer_mac);

        let sock = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sock, tcp_id);
        let local = SocketAddrV4::new(our_ip, 40171);
        let remote = SocketAddrV4::new(peer_ip, 50171);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sock).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
            s.nic_id = Some(nic_id);
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::CloseWait;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 103;
            c.send_buf.extend(b"xyz".iter().copied());
            c.last_tx_tsc = 0;
            c.retries = 0;
        }
        tcp_tick();
        let frames = sent.lock();
        let mut retransmits = 0;
        for f in frames.iter() {
            let off = crate::net::ethernet::ETH_HDR_LEN
                + crate::net::ipv4::IPV4_HDR_MIN_LEN;
            if f.len() < off + crate::net::tcp::TCP_HDR_MIN_LEN { continue; }
            let t = unsafe { &*(f.as_ptr().add(off) as *const crate::net::tcp::TcpHeader) };
            if t.dst_port() != 50171 { continue; }
            retransmits += 1;
            test_true!(!t.is_fin());
        }
        test_true!(retransmits > 0);
        drop(frames);
        tcp_free_connection(tcp_id);
        SOCKET_MANAGER.lock().free_socket(sock);
        crate::net::nic::nic_unregister(nic_id);
        crate::net::arp::ARP_CACHE.lock().remove(peer_ip);
    });

    test_case!("socket_deferred_abort_overrides_queued_normal_wake", {
        use crate::scheduler::ThreadState;
        let sid = socket_alloc(SocketType::Udp).unwrap();
        let magic = crate::kwait::WaitReason::SocketRead { socket_id: sid }.encode_magic();
        let saved = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (
                k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
            );
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = ThreadState::Blocked { waiting_for: magic };
            k.waiting_for = Some(magic);

            // While SCHEDULER is held, first queue a normal wake then the
            // destruction abort for the same magic. The abort must win.
            crate::scheduler::wake_or_defer_magic(magic);
            socket_free(sid);
            s.drain_deferred_wakes();
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Ready);
            assert_eq!(k.waiting_for, None);
            assert!(k.timed_out.load(core::sync::atomic::Ordering::Relaxed));
            assert_eq!(
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
                crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE
            );
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = saved.0;
            k.waiting_for = saved.1;
            k.wait_generation = saved.2;
            k.timed_out.store(saved.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(saved.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved_tid;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });

    test_case!("tcp_reset_aborts_backlog_child_and_frees_slot", {
        let listener = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        test_true!(socket_listen(listener));
        let child = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(child, tcp_id);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::SynReceived;
            c.send_base = 2000;
            c.send_seq = 2001;
        }
        {
            let mut mgr = SOCKET_MANAGER.lock();
            mgr.get_socket_mut(child).unwrap().listener_id = Some(listener);
            mgr.get_socket_mut(listener).unwrap().accept_backlog.push(child);
        }
        crate::net::tcp::tcp_handle_reset(tcp_id);
        let mgr = SOCKET_MANAGER.lock();
        test_true!(mgr.get_socket(child).is_none());
        test_true!(mgr.get_socket(listener).unwrap().accept_backlog.is_empty());
        drop(mgr);
        test_eq!(tcp_get_state(tcp_id), None);
        socket_free(listener);
    });

    test_case!("tcp_ack_requires_exact_socket_tcp_pair", {
        let sock_a = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_a = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sock_a, tcp_a);
        let sock_b = socket_alloc(SocketType::Udp).unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_a).unwrap();
            c.state = TcpState::SynSent;
            c.send_base = 100;
            c.send_seq = 101;
        }
        // Wrong public socket id paired with tcp_a must be ignored.
        crate::net::tcp::tcp_handle_ack(sock_b, tcp_a, 0, 101, 65535);
        test_eq!(tcp_get_state(tcp_a), Some(TcpState::SynSent));
        // Correct pair completes the handshake.
        crate::net::tcp::tcp_handle_ack(sock_a, tcp_a, 0, 101, 65535);
        test_eq!(tcp_get_state(tcp_a), Some(TcpState::Established));
        tcp_free_connection(tcp_a);
        socket_free(sock_a);
        socket_free(sock_b);
    });

    test_case!("tcp_dead_connection_releases_orphan_after_retry_exhaustion", {
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::FinWait1;
            c.local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 72, 1]), 40172);
            c.remote = SocketAddrV4::new(Ipv4Addr::new([10, 0, 72, 2]), 50172);
            c.send_base = 100;
            c.send_seq = 105;
            c.send_buf.extend(b"hello".iter().copied());
            c.last_tx_tsc = 0;
            c.retries = crate::net::tcp::TCP_MAX_RETRIES;
        }
        tcp_tick();
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::Closed));
        test_true!(TCP.lock().get_connection(tcp_id).unwrap().send_buf.is_empty());
        socket_free(sid);
        test_eq!(tcp_get_state(tcp_id), None);
    });

    test_case!("tcp_retry_exhaustion_removes_backlog_child", {
        let listener = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        test_true!(socket_listen(listener));
        let child = SOCKET_MANAGER.lock().alloc_socket(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(child, tcp_id);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::SynReceived;
            c.send_base = 2000;
            c.send_seq = 2001;
            c.last_tx_tsc = 0;
            c.retries = crate::net::tcp::TCP_MAX_RETRIES;
        }
        {
            let mut mgr = SOCKET_MANAGER.lock();
            mgr.get_socket_mut(child).unwrap().listener_id = Some(listener);
            mgr.get_socket_mut(listener).unwrap().accept_backlog.push(child);
        }
        tcp_tick();
        let mgr = SOCKET_MANAGER.lock();
        test_true!(mgr.get_socket(child).is_none());
        test_true!(mgr.get_socket(listener).unwrap().accept_backlog.is_empty());
        drop(mgr);
        test_eq!(tcp_get_state(tcp_id), None);
        socket_free(listener);
    });

    test_case!("tcp_orphan_ack_keeps_finwait2_for_peer_fin", {
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 40173);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 50173);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        let fin_seq;
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 100;
            c.recv_seq = 500;
        }
        socket_free(sid);
        {
            let tcp = TCP.lock();
            let c = tcp.get_connection(tcp_id).unwrap();
            test_eq!(c.state, TcpState::FinWait1);
            test_true!(c.reap_pending);
            fin_seq = c.send_seq;
        }
        let ack = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, fin_seq, crate::net::tcp::TCP_FLAG_ACK, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &ack);
        // Pure ACK of our FIN moves to FinWait2; keep it briefly so a later
        // peer FIN can still be ACKed instead of retransmitting forever.
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::FinWait2));
        let fin = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, fin_seq, crate::net::tcp::TCP_FLAG_FIN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &fin);
        test_eq!(tcp_get_state(tcp_id), None);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_orphan_fin_ack_combined_reaps_after_fin", {
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 40174);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 50174);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid).unwrap();
            s.direction = SocketDirection::Connected;
            s.local = local;
            s.remote = remote;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::Established;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 100;
            c.recv_seq = 500;
        }
        socket_free(sid);
        let fin_seq = TCP.lock().get_connection(tcp_id).unwrap().send_seq;
        let seg = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, fin_seq,
            crate::net::tcp::TCP_FLAG_ACK
                | crate::net::tcp::TCP_FLAG_PSH
                | crate::net::tcp::TCP_FLAG_FIN,
            65535, b"x",
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &seg);
        test_eq!(tcp_get_state(tcp_id), None);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_orphan_fin_before_data_ack_reaps", {
        let tcp_id = tcp_alloc_connection().unwrap();
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 40175);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 50175);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp_id).unwrap();
            c.state = TcpState::FinWait1;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 105;
            c.recv_seq = 500;
            c.send_buf.extend(b"hello".iter().copied());
            c.reap_pending = true;
        }
        let seg = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, 100, crate::net::tcp::TCP_FLAG_FIN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &seg);
        test_eq!(tcp_get_state(tcp_id), None);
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

    test_case!("tcp_full_4tuple_isolates_peers_with_same_source_port", {
        let local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 1]), 48000);
        let peer1 = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 2]), 58000);
        let peer2 = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 3]), 58000);
        let mut made = alloc::vec::Vec::new();
        for remote in [peer1, peer2] {
            let sid = socket_alloc(SocketType::Tcp).unwrap();
            let tcp_id = tcp_alloc_connection().unwrap();
            socket_set_tcp_conn(sid, tcp_id);
            {
                let mut mgr = SOCKET_MANAGER.lock();
                let s = mgr.get_socket_mut(sid).unwrap();
                s.direction = SocketDirection::Connected;
                s.local = local;
                s.remote = remote;
            }
            {
                let mut tcp = TCP.lock();
                let c = tcp.get_connection_mut(tcp_id).unwrap();
                c.state = TcpState::Established;
                c.local = local;
                c.remote = remote;
                c.send_base = 100;
                c.send_seq = 105;
                c.send_buf.extend(b"hello".iter().copied());
            }
            made.push((sid, tcp_id));
        }
        let ack = crate::net::tcp::build_tcp_segment(
            peer1.ip.0, local.ip.0, peer1.port, local.port,
            1, 105, crate::net::tcp::TCP_FLAG_ACK, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer1.ip, local.ip, &ack);
        {
            let tcp = TCP.lock();
            let c1 = tcp.get_connection(made[0].1).unwrap();
            let c2 = tcp.get_connection(made[1].1).unwrap();
            test_eq!(c1.send_base, 105);
            test_eq!(c1.send_buf.len(), 0);
            test_eq!(c2.send_base, 100);
            test_eq!(c2.send_buf.len(), 5);
        }
        // Wrong peer IP with same source port must not reset conn 1.
        let other = SocketAddrV4::new(Ipv4Addr::new([10, 0, 80, 9]), 58000);
        let rst_bad = crate::net::tcp::build_tcp_segment(
            other.ip.0, local.ip.0, other.port, local.port,
            1, 105, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(other.ip, local.ip, &rst_bad);
        test_eq!(tcp_get_state(made[0].1), Some(TcpState::Established));
        // Correct peer reset closes only conn 2.
        let rst2 = crate::net::tcp::build_tcp_segment(
            peer2.ip.0, local.ip.0, peer2.port, local.port,
            1, 105, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer2.ip, local.ip, &rst2);
        test_eq!(tcp_get_state(made[0].1), Some(TcpState::Established));
        test_eq!(tcp_get_state(made[1].1), Some(TcpState::Closed));
        for (sid, _) in made { socket_free(sid); }
    });

    test_case!("tcp_wildcard_listener_priority_dedup_and_backlog_cap", {
        let wildcard = socket_alloc(SocketType::Tcp).unwrap();
        let wild_tcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(wildcard, wild_tcp);
        test_true!(socket_bind(wildcard, SocketAddrV4::new(Ipv4Addr::unspecified(), 48100)));
        test_true!(socket_listen(wildcard));
        let specific = socket_alloc(SocketType::Tcp).unwrap();
        let spec_tcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(specific, spec_tcp);
        test_true!(socket_bind(specific, SocketAddrV4::new(Ipv4Addr::new([10, 0, 81, 2]), 48100)));
        test_true!(socket_listen(specific));

        // SYN to the specific local IP must prefer the specific listener.
        let syn = crate::net::tcp::build_tcp_segment(
            [10, 0, 81, 1], [10, 0, 81, 2], 59000, 48100,
            1, 0, crate::net::tcp::TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(
            Ipv4Addr::new([10, 0, 81, 1]), Ipv4Addr::new([10, 0, 81, 2]), &syn,
        );
        {
            let mgr = SOCKET_MANAGER.lock();
            test_eq!(mgr.get_socket(wildcard).unwrap().accept_backlog.len(), 0);
            test_eq!(mgr.get_socket(specific).unwrap().accept_backlog.len(), 1);
        }
        // Duplicate SYN (same 4-tuple) does not consume another backlog slot.
        crate::net::socket::tcp_dispatch(
            Ipv4Addr::new([10, 0, 81, 1]), Ipv4Addr::new([10, 0, 81, 2]), &syn,
        );
        test_eq!(SOCKET_MANAGER.lock().get_socket(specific).unwrap().accept_backlog.len(), 1);
        // Different peer ports up to cap are accepted; extra SYNs are dropped.
        for p in 0..(MAX_ACCEPT_BACKLOG + 3) as u16 {
            let src_port = 60000 + p;
            let s = crate::net::tcp::build_tcp_segment(
                [10, 0, 81, 1], [10, 0, 81, 2], src_port, 48100,
                1, 0, crate::net::tcp::TCP_FLAG_SYN, 65535, &[],
            );
            crate::net::socket::tcp_dispatch(
                Ipv4Addr::new([10, 0, 81, 1]), Ipv4Addr::new([10, 0, 81, 2]), &s,
            );
        }
        test_eq!(
            SOCKET_MANAGER.lock().get_socket(specific).unwrap().accept_backlog.len(),
            MAX_ACCEPT_BACKLOG
        );
        socket_free(specific);
        socket_free(wildcard);
    });

    test_case!("tcp_fin_before_accept_still_delivered", {
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let listen_tcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, listen_tcp);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 48200);
        let peer = SocketAddrV4::new(Ipv4Addr::localhost(), 59200);
        test_true!(socket_bind(listener, local));
        test_true!(socket_listen(listener));
        let syn = crate::net::tcp::build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            500, 0, crate::net::tcp::TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &syn);
        let child = {
            let mgr = SOCKET_MANAGER.lock();
            let l = mgr.get_socket(listener).unwrap();
            l.accept_backlog[0]
        };
        // Complete handshake then send FIN before accept.
        let ack = crate::net::tcp::build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            501, 2001, crate::net::tcp::TCP_FLAG_ACK, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &ack);
        let fin = crate::net::tcp::build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            501, 2001, crate::net::tcp::TCP_FLAG_FIN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &fin);
        // accept must treat CloseWait children as pending (no lost wake).
        test_eq!(
            crate::net::socket::socket_wait_reason(listener),
            Ok(None)
        );
        test_eq!(socket_accept_take(listener), Some(child));
        socket_free(child);
        socket_free(listener);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_connect_without_bind_completes_loopback_handshake", {
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let ltcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, ltcp);
        let local = SocketAddrV4::new(Ipv4Addr::localhost(), 59998);
        test_true!(socket_bind(listener, local));
        test_true!(socket_listen(listener));
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let remote = SocketAddrV4::new(Ipv4Addr::localhost(), 59998);
        test_true!(socket_connect(sid, remote));
        let (sock_local, state) = {
            let mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket(sid).unwrap();
            (s.local, crate::net::tcp::tcp_get_state(tcp_id))
        };
        test_true!(sock_local.port != 0);
        test_eq!(sock_local.ip, Ipv4Addr::localhost());
        test_eq!(state, Some(TcpState::Established));
        socket_free(sid);
        socket_free(listener);
        super::super::loopback::loopback_pump();
    });

    test_case!("socket_free_defers_abort_under_scheduler_lock", {
        use crate::scheduler::ThreadState;
        let sid = crate::net::socket::socket_alloc(SocketType::Udp).unwrap();
        let magic = crate::kwait::WaitReason::SocketRead { socket_id: sid }.encode_magic();
        let saved = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (
                k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
            );
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = ThreadState::Blocked { waiting_for: magic };
            k.waiting_for = Some(magic);
            (saved, saved_tid)
        });
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Blocked { waiting_for: magic });
            socket_free(sid);
            // Scheduler lock is held by this CPU: wake must be deferred, not
            // deadlock and not dropped.
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Blocked { waiting_for: magic });
            s.drain_deferred_wakes();
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Ready);
            assert_eq!(k.waiting_for, None);
            assert!(k.timed_out.load(core::sync::atomic::Ordering::Relaxed));
            assert_eq!(
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
                crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE
            );
            // Restore the test harness thread.
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = saved.0.0;
            k.waiting_for = saved.0.1;
            k.wait_generation = saved.0.2;
            k.timed_out.store(saved.0.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(saved.0.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });


    test_case!("socket_overflow_reconciles_live_normal_wake", {
        use crate::scheduler::ThreadState;
        crate::object::register_socket_liveness_hook(
            crate::net::socket::socket_exists_public);
        let sid = crate::net::socket::socket_alloc(SocketType::Udp).unwrap();
        let magic = crate::kwait::WaitReason::SocketRead { socket_id: sid }.encode_magic();
        let saved = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (
                k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
            );
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = ThreadState::Blocked { waiting_for: magic };
            k.waiting_for = Some(magic);
            (saved, saved_tid)
        });
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.drain_deferred_wakes();
            crate::scheduler::deferred_wake_fill_for_test(
                0x9200_0000_0000_0000, crate::scheduler::MAX_KTHREADS);
            // Live socket: liveness reconciliation cannot help; the normal
            // wake obligation must be recovered even after ring overflow.
            crate::scheduler::wake_or_defer_magic(magic);
            let (overflow, _) = crate::scheduler::deferred_wake_overflow_stats();
            assert!(overflow);
            assert_eq!(
                s.kthreads[0].as_ref().unwrap().state,
                ThreadState::Blocked { waiting_for: magic }
            );
            s.drain_deferred_wakes();
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Ready);
            assert_eq!(k.waiting_for, None);
            assert!(!k.timed_out.load(core::sync::atomic::Ordering::Relaxed));
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = saved.0.0;
            k.waiting_for = saved.0.1;
            k.wait_generation = saved.0.2;
            k.timed_out.store(saved.0.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(saved.0.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
        socket_free(sid);
    });

    test_case!("socket_overflow_aborts_destroyed_waiter", {
        use crate::scheduler::ThreadState;
        crate::object::register_socket_liveness_hook(
            crate::net::socket::socket_exists_public);
        let sid = crate::net::socket::socket_alloc(SocketType::Udp).unwrap();
        let magic = crate::kwait::WaitReason::SocketRead { socket_id: sid }.encode_magic();
        let saved = crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (
                k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
            );
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = ThreadState::Blocked { waiting_for: magic };
            k.waiting_for = Some(magic);
            (saved, saved_tid)
        });
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.drain_deferred_wakes();
            crate::scheduler::deferred_wake_fill_for_test(
                0x9100_0000_0000_0000, crate::scheduler::MAX_KTHREADS);
            socket_free(sid);
            let (overflow, _) = crate::scheduler::deferred_wake_overflow_stats();
            assert!(overflow);
            assert_eq!(
                s.kthreads[0].as_ref().unwrap().state,
                ThreadState::Blocked { waiting_for: magic }
            );
            s.drain_deferred_wakes();
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Ready);
            assert_eq!(k.waiting_for, None);
            assert!(k.timed_out.load(core::sync::atomic::Ordering::Relaxed));
            assert_eq!(
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
                crate::kwait::WAIT_ABORT_RESULT_BAD_HANDLE
            );
            let k = s.kthreads[0].as_mut().unwrap();
            k.state = saved.0.0;
            k.waiting_for = saved.0.1;
            k.wait_generation = saved.0.2;
            k.timed_out.store(saved.0.3, core::sync::atomic::Ordering::Relaxed);
            k.wait_timeout_result.store(saved.0.4, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved.1;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });

}
