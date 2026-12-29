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
    socket_set_tcp_conn, socket_wait_reason, socket_write_wait_reason,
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
                c.recv_seq = 500;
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
            500, 105, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(other.ip, local.ip, &rst_bad);
        test_eq!(tcp_get_state(made[0].1), Some(TcpState::Established));
        // Correct peer reset closes only conn 2.
        let rst2 = crate::net::tcp::build_tcp_segment(
            peer2.ip.0, local.ip.0, peer2.port, local.port,
            500, 105, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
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
        let child_tcp = SOCKET_MANAGER
            .lock()
            .get_socket(child)
            .unwrap()
            .tcp_conn_id
            .unwrap();
        let server_seq = {
            let tcp = TCP.lock();
            tcp.get_connection(child_tcp).unwrap().send_seq
        };
        // Complete handshake then send FIN before accept.
        let ack = crate::net::tcp::build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            501, server_seq, crate::net::tcp::TCP_FLAG_ACK, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &ack);
        let fin = crate::net::tcp::build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            501, server_seq, crate::net::tcp::TCP_FLAG_FIN, 65535, &[],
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


    test_case!("tcp_rst_window_and_synsent_forged_ack_rejected", {
        // Established connection: out-of-window RST must not close it.
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tcp_id = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tcp_id);
        let local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 84, 2]), 48400);
        let remote = SocketAddrV4::new(Ipv4Addr::new([10, 0, 84, 1]), 58400);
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
            c.recv_seq = 500;
            c.send_base = 100;
            c.send_seq = 101;
        }
        let bad_rst = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            30_500, 101, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &bad_rst);
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::Established));
        // In-window but non-exact seq must also be ignored (RFC 5961 exact match).
        let off_seq_rst = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            501, 101, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &off_seq_rst);
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::Established));
        let good_rst = crate::net::tcp::build_tcp_segment(
            remote.ip.0, local.ip.0, remote.port, local.port,
            500, 101, crate::net::tcp::TCP_FLAG_RST, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote.ip, local.ip, &good_rst);
        test_eq!(tcp_get_state(tcp_id), Some(TcpState::Closed));
        socket_free(sid);

        // SynSent: a plain ACK must not complete the handshake; SYN|ACK does.
        let sid2 = socket_alloc(SocketType::Tcp).unwrap();
        let tcp2 = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid2, tcp2);
        let local2 = SocketAddrV4::new(Ipv4Addr::new([10, 0, 84, 2]), 48401);
        let remote2 = SocketAddrV4::new(Ipv4Addr::new([10, 0, 84, 1]), 58401);
        {
            let mut mgr = SOCKET_MANAGER.lock();
            let s = mgr.get_socket_mut(sid2).unwrap();
            s.direction = SocketDirection::Connecting;
            s.local = local2;
            s.remote = remote2;
        }
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tcp2).unwrap();
            c.state = TcpState::SynSent;
            c.local = local2;
            c.remote = remote2;
            c.send_base = 1000;
            c.send_seq = 1001;
        }
        let forged_ack = crate::net::tcp::build_tcp_segment(
            remote2.ip.0, local2.ip.0, remote2.port, local2.port,
            123, 1001, crate::net::tcp::TCP_FLAG_ACK, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote2.ip, local2.ip, &forged_ack);
        test_eq!(tcp_get_state(tcp2), Some(TcpState::SynSent));
        let synack = crate::net::tcp::build_tcp_segment(
            remote2.ip.0, local2.ip.0, remote2.port, local2.port,
            5000, 1001,
            crate::net::tcp::TCP_FLAG_SYN | crate::net::tcp::TCP_FLAG_ACK,
            65535, &[],
        );
        crate::net::socket::tcp_dispatch(remote2.ip, local2.ip, &synack);
        test_eq!(tcp_get_state(tcp2), Some(TcpState::Established));
        socket_free(sid2);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_backlog_recovers_after_eight_failed_handshakes", {
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let ltcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, ltcp);
        let local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 83, 2]), 48300);
        test_true!(socket_bind(listener, local));
        test_true!(socket_listen(listener));
        let peer_ip = Ipv4Addr::new([10, 0, 83, 1]);
        for i in 0..MAX_ACCEPT_BACKLOG {
            let syn = crate::net::tcp::build_tcp_segment(
                peer_ip.0, local.ip.0, 61000 + i as u16, local.port,
                100 + i as u32 * 100, 0, crate::net::tcp::TCP_FLAG_SYN, 65535, &[],
            );
            crate::net::socket::tcp_dispatch(peer_ip, local.ip, &syn);
        }
        let children = SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.clone();
        test_eq!(children.len(), MAX_ACCEPT_BACKLOG);
        for sid in &children {
            let tid = SOCKET_MANAGER.lock().get_socket(*sid).unwrap().tcp_conn_id.unwrap();
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.retries = crate::net::tcp::TCP_MAX_RETRIES;
            c.last_tx_tsc = 0;
        }
        // All 8 half-open handshakes time out and must leave the backlog.
        tcp_tick();
        test_eq!(SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(), 0);
        for sid in &children {
            test_true!(SOCKET_MANAGER.lock().get_socket(*sid).is_none());
        }
        // The listener must accept the next SYN after the 8 failures.
        let syn9 = crate::net::tcp::build_tcp_segment(
            peer_ip.0, local.ip.0, 61009, local.port,
            999, 0, crate::net::tcp::TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer_ip, local.ip, &syn9);
        test_eq!(SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(), 1);
        socket_free(listener);
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_random_ephemeral_ports_stay_in_range", {
        let mut mgr = SocketManager::new();
        let p1 = mgr.allocate_ephemeral_port().unwrap();
        let p2 = mgr.allocate_ephemeral_port().unwrap();
        test_true!(p1 >= 49152 && p1 <= 57343);
        test_true!(p2 >= 49152 && p2 <= 57343);
        test_true!(p2 != p1);
        let rp = crate::net::tcp::tcp_random_port().unwrap();
        test_true!(rp >= 57344 && rp <= 65535);
    });

    test_case!("tcp_new_syn_not_suppressed_by_closed_or_closewait_tuple", {
        for state in [TcpState::Closed, TcpState::CloseWait] {
            let listener = socket_alloc(SocketType::Tcp).unwrap();
            let ltcp = tcp_alloc_connection().unwrap();
            socket_set_tcp_conn(listener, ltcp);
            let local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 85, 2]), 48210);
            test_true!(socket_bind(listener, local));
            test_true!(socket_listen(listener));
            let peer = SocketAddrV4::new(Ipv4Addr::new([10, 0, 85, 1]), 59210);
            let old = socket_alloc(SocketType::Tcp).unwrap();
            let old_tcp = tcp_alloc_connection().unwrap();
            socket_set_tcp_conn(old, old_tcp);
            {
                let mut mgr = SOCKET_MANAGER.lock();
                let s = mgr.get_socket_mut(old).unwrap();
                s.direction = SocketDirection::Connected;
                s.local = local;
                s.remote = peer;
                s.listener_id = Some(listener);
            }
            {
                let mut tcp = TCP.lock();
                let c = tcp.get_connection_mut(old_tcp).unwrap();
                c.state = state;
                c.local = local;
                c.remote = peer;
            }
            let syn = crate::net::tcp::build_tcp_segment(
                peer.ip.0, local.ip.0, peer.port, local.port,
                777, 0, crate::net::tcp::TCP_FLAG_SYN, 65535, &[],
            );
            crate::net::socket::tcp_dispatch(peer.ip, local.ip, &syn);
            let backlog = SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.clone();
            test_true!(backlog.iter().any(|&sid| sid != old));
            socket_free(listener);
            socket_free(old);
        }
        super::super::loopback::loopback_pump();
    });

    test_case!("tcp_close_terminal_state_clears_buffered_data", {
        let sid = socket_alloc(SocketType::Tcp).unwrap();
        let tid = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(sid, tid);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::FinWait1;
            c.send_base = 100;
            c.send_seq = 105;
            c.send_buf.extend(b"hello".iter().copied());
            c.fin_pending = true;
        }
        tcp_close(tid);
        let tcp = TCP.lock();
        let c = tcp.get_connection(tid).unwrap();
        test_eq!(c.state, TcpState::Closed);
        test_true!(c.send_buf.is_empty());
        test_eq!(c.send_base, c.send_seq);
        test_true!(!c.fin_pending);
        drop(tcp);
        socket_free(sid);
        test_eq!(tcp_get_state(tid), None);
    });
}
