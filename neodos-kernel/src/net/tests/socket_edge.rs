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
    socket_bind, socket_free, socket_listen, socket_set_tcp_conn,
};
use super::super::tcp::{
    TCP, TCP_FLAG_ACK, TCP_FLAG_SYN, build_tcp_segment, tcp_alloc_connection,
    tcp_free_connection, tcp_get_state, tcp_handle_data, tcp_tick, tcp_now_tsc,
};
use super::super::loopback::loopback_pump;

pub fn register() {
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

    test_case!("tcp_finwait2_retries_pending_ack", {
        use crate::net::nic::{nic_register, nic_registry, nic_unregister};
        let tid = tcp_alloc_connection().unwrap();
        let our_ip = Ipv4Addr::new([10, 0, 92, 1]);
        let peer_ip = Ipv4Addr::new([10, 0, 92, 2]);
        let local = SocketAddrV4::new(our_ip, 48893);
        let remote = SocketAddrV4::new(peer_ip, 58893);
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(tid).unwrap();
            c.state = TcpState::FinWait2;
            c.local = local;
            c.remote = remote;
            c.send_base = 100;
            c.send_seq = 101;
            c.recv_seq = 500;
        }
        // Payload arrives in FinWait2 with no NIC/ARP: ACK cannot be sent yet.
        test_true!(tcp_handle_data(
            tid, 500, b"x", peer_ip, our_ip, remote.port, local.port,
        ));
        test_eq!(tcp_get_state(tid), Some(TcpState::FinWait2));
        test_true!(TCP.lock().get_connection(tid).unwrap().ack_pending);
        let sent = alloc::sync::Arc::new(spin::Mutex::new(alloc::vec::Vec::new()));
        let nic_id = nic_register(alloc::boxed::Box::new(super::CaptureNic {
            mac: MacAddr::new([0x02, 0, 0, 0, 0x92, 1]),
            ip: our_ip,
            sent: sent.clone(),
        })).expect("register capture NIC");
        {
            let mut reg = nic_registry();
            reg.set_ip(nic_id, our_ip);
            reg.set_mask(nic_id, Ipv4Addr::new([255, 255, 255, 0]));
        }
        crate::net::arp::arp_insert(peer_ip, MacAddr::new([0x02, 0, 0, 0, 0x92, 2]));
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
        test_true!(!TCP.lock().get_connection(tid).unwrap().ack_pending);
        tcp_free_connection(tid);
        nic_unregister(nic_id);
    });

    test_case!("tcp_listener_dedups_syn_during_orphan_timewait", {
        let listener = socket_alloc(SocketType::Tcp).unwrap();
        let ltcp = tcp_alloc_connection().unwrap();
        socket_set_tcp_conn(listener, ltcp);
        let local = SocketAddrV4::new(Ipv4Addr::new([10, 0, 92, 2]), 48240);
        test_true!(socket_bind(listener, local));
        test_true!(socket_listen(listener));
        let peer = SocketAddrV4::new(Ipv4Addr::new([10, 0, 92, 1]), 59240);
        let orphan = tcp_alloc_connection().unwrap();
        {
            let mut tcp = TCP.lock();
            let c = tcp.get_connection_mut(orphan).unwrap();
            c.state = TcpState::TimeWait;
            c.local = local;
            c.remote = peer;
            c.peer_isn = 500;
            c.reap_pending = true;
            c.last_tx_tsc = tcp_now_tsc();
        }
        let old_syn = build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            500, 0, TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &old_syn);
        test_eq!(
            SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(),
            0
        );
        // A new connection with a fresh ISN on the same tuple is accepted.
        let new_syn = build_tcp_segment(
            peer.ip.0, local.ip.0, peer.port, local.port,
            900, 0, TCP_FLAG_SYN, 65535, &[],
        );
        crate::net::socket::tcp_dispatch(peer.ip, local.ip, &new_syn);
        test_eq!(
            SOCKET_MANAGER.lock().get_socket(listener).unwrap().accept_backlog.len(),
            1
        );
        socket_free(listener);
        tcp_free_connection(orphan);
        loopback_pump();
    });

    test_case!("socket_deferred_abort_overflow_reconciles_ready_waiter", {
        use crate::scheduler::ThreadState;
        let sid = socket_alloc(SocketType::Udp).unwrap();
        let magic = crate::kwait::WaitReason::SocketRead { socket_id: sid }.encode_magic();
        crate::hal::without_interrupts(|| {
            let mut s = crate::scheduler::current_scheduler().lock();
            s.drain_deferred_wakes();
            let saved_tid = s.current_tid;
            s.current_tid = crate::scheduler::BOOT_TID;
            let k = s.kthreads[0].as_mut().unwrap();
            let saved = (
                k.state, k.waiting_for, k.wait_generation,
                k.timed_out.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_timeout_result.load(core::sync::atomic::Ordering::Relaxed),
                k.wait_wake_magic.load(core::sync::atomic::Ordering::Relaxed),
            );
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            k.state = ThreadState::Blocked { waiting_for: magic };
            k.waiting_for = Some(magic);
            // Apply a normal wake so the thread is Ready with a pending wake.
            s.wake_blocked_on_magic(magic);
            assert_eq!(s.kthreads[0].as_ref().unwrap().state, ThreadState::Ready);
            // Saturate the deferred ring with unrelated wakes, then destroy
            // the socket while SCHEDULER is held: the abort overflows the ring.
            for i in 0..crate::scheduler::MAX_KTHREADS {
                let dummy = crate::kwait::WaitReason::Sleep {
                    id: 0x7000_0000u32.wrapping_add(i as u32),
                }.encode_magic();
                crate::scheduler::wake_or_defer_magic(dummy);
            }
            socket_free(sid);
            s.drain_deferred_wakes();
            let k = s.kthreads[0].as_ref().unwrap();
            assert_eq!(k.state, ThreadState::Ready);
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
            k.wait_wake_magic.store(saved.5, core::sync::atomic::Ordering::Relaxed);
            crate::scheduler::Scheduler::remove_from_run_queue(k);
            s.current_tid = saved_tid;
        });
        crate::kwait::cancel_deadlines_for_tid(crate::scheduler::BOOT_TID);
    });

    test_case!("udp_connected_broadcast_accepts_server_reply", {
        let sid = socket_alloc(SocketType::Udp).unwrap();
        test_true!(socket_bind(sid, SocketAddrV4::new(Ipv4Addr::unspecified(), 68)));
        test_true!(crate::net::socket::socket_connect_user(
            sid,
            SocketAddrV4::new(Ipv4Addr::broadcast(), 67),
        ));
        crate::net::socket::udp_dispatch(
            Ipv4Addr::new([10, 0, 2, 2]),
            Ipv4Addr::broadcast(),
            67,
            68,
            b"offer",
        );
        let len = SOCKET_MANAGER.lock().get_socket(sid).unwrap().recv_buf.len();
        test_eq!(len, 5);
        socket_free(sid);
    });
}
