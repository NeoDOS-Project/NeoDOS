use crate::test_case;
use crate::test_eq;
use crate::test_true;
use alloc::format;
use alloc::vec;
use super::types::{TcpState, MacAddr, Ipv4Addr, SocketType, SocketDirection, SocketAddrV4};
use super::arp::ArpCache;
use super::socket::{
    SocketManager, SOCKET_MANAGER, socket_bind, socket_connect,
    socket_listen, socket_set_tcp_conn,
};
use super::tcp::{
    tcp_alloc_connection, tcp_bind, tcp_listen, tcp_connect, tcp_close,
    tcp_get_state, tcp_free_connection, tcp_send, tcp_recv, tcp_tick,
};
use super::nic::NicRegistry;
use super::ipv4::{compute_ip_checksum, build_ipv4_header, Ipv4Header};
use super::icmp::IcmpHeader;
use super::udp::UdpHeader;

/// Minimal test NIC used by the IPv4 gateway/next-hop tests. It only records
/// transmitted frames (optionally) and never receives.
struct CaptureNic {
    mac: MacAddr,
    ip: Ipv4Addr,
    sent: alloc::sync::Arc<spin::Mutex<alloc::vec::Vec<alloc::vec::Vec<u8>>>>,
}

impl super::nic::NetworkInterface for CaptureNic {
    fn mac_address(&self) -> MacAddr { self.mac }
    fn name(&self) -> &str { "capture-nic" }
    fn send_packet(&mut self, packet: &[u8]) -> Result<(), ()> {
        self.sent.lock().push(packet.to_vec());
        Ok(())
    }
    fn poll_packet(&mut self, _buf: &mut [u8]) -> Option<usize> { None }
    fn set_ip_address(&mut self, ip: Ipv4Addr) { self.ip = ip; }
    fn ip_address(&self) -> Ipv4Addr { self.ip }
}

/// Test NIC with a controllable link state, used by the #339 regression tests.
struct LinkNic {
    mac: MacAddr,
    ip: Ipv4Addr,
    up: alloc::sync::Arc<core::sync::atomic::AtomicBool>,
}

impl super::nic::NetworkInterface for LinkNic {
    fn mac_address(&self) -> MacAddr { self.mac }
    fn name(&self) -> &str { "link-nic" }
    fn send_packet(&mut self, _packet: &[u8]) -> Result<(), ()> { Ok(()) }
    fn poll_packet(&mut self, _buf: &mut [u8]) -> Option<usize> { None }
    fn set_ip_address(&mut self, ip: Ipv4Addr) { self.ip = ip; }
    fn ip_address(&self) -> Ipv4Addr { self.ip }
    fn is_link_up(&self) -> bool {
        self.up.load(core::sync::atomic::Ordering::Acquire)
    }
}

/// Test NIC that answers ARP requests by populating the cache (simulates a
/// peer/gateway reply) while recording every transmitted frame (#311).
pub struct RespondingNic {
    pub mac: MacAddr,
    pub ip: Ipv4Addr,
    pub reply_mac: MacAddr,
    pub sent: alloc::sync::Arc<spin::Mutex<alloc::vec::Vec<alloc::vec::Vec<u8>>>>,
}

impl super::nic::NetworkInterface for RespondingNic {
    fn mac_address(&self) -> MacAddr { self.mac }
    fn name(&self) -> &str { "responding-nic" }
    fn send_packet(&mut self, packet: &[u8]) -> Result<(), ()> {
        self.sent.lock().push(packet.to_vec());
        if packet.len() >= crate::net::ethernet::ETH_HDR_LEN + core::mem::size_of::<super::arp::ArpPacket>() {
            let eth: &super::ethernet::EthernetHeader =
                unsafe { &*(packet.as_ptr() as *const super::ethernet::EthernetHeader) };
            if eth.ethertype() == super::ethernet::ETH_TYPE_ARP {
                let arp: &super::arp::ArpPacket = unsafe {
                    &*(packet.as_ptr().add(crate::net::ethernet::ETH_HDR_LEN)
                        as *const super::arp::ArpPacket)
                };
                if arp.operation() == super::arp::ARP_OP_REQUEST {
                    super::arp::arp_insert(arp.target_ip_addr(), self.reply_mac);
                }
            }
        }
        Ok(())
    }
    fn poll_packet(&mut self, _buf: &mut [u8]) -> Option<usize> { None }
    fn set_ip_address(&mut self, ip: Ipv4Addr) { self.ip = ip; }
    fn ip_address(&self) -> Ipv4Addr { self.ip }
}

fn capture_nic(mac_last: u8) -> CaptureNic {
    CaptureNic {
        mac: MacAddr::new([0x02, 0, 0, 0, 0, mac_last]),
        ip: Ipv4Addr::unspecified(),
        sent: alloc::sync::Arc::new(spin::Mutex::new(alloc::vec::Vec::new())),
    }
}


mod net;
mod socket;
mod socket_tcp;
mod socket_scripted;
mod socket_extra;
mod socket_edge;
mod nictcp;
mod rx_validation;
mod tcp_window;

pub fn register_net_tests() {
















    // #339: a freshly registered NIC must not be advertised as link-up until
    // its driver reports a real link, and the registry must follow the driver
    // once polled (netd's `network_poll_all` path).









    // ── DNS tests ──











    // ── Loopback (#484) tests ──






    // ── #917: network locks must disable preemption ──
    // A syscall holds these locks with IF=0 (`int 0x80` gate). If a plain
    // spinlock holder is descheduled, the only vCPU spins forever. TCP, the
    // socket table and the ARP cache are `PreemptMutex`, so the timer cannot
    // switch a lock holder away while interrupts stay enabled (2-vCPU progress).
    test_case!("net_locks_disable_preemption", {
        use crate::scheduler::preempt_disabled;
        test_true!(!preempt_disabled());
        {
            let _tcp = super::tcp::TCP.lock();
            test_true!(preempt_disabled());
        }
        test_true!(!preempt_disabled());
        {
            let _sockets = SOCKET_MANAGER.lock();
            test_true!(preempt_disabled());
        }
        test_true!(!preempt_disabled());
        {
            let _arp = super::arp::ARP_CACHE.lock();
            test_true!(preempt_disabled());
        }
        test_true!(!preempt_disabled());
    });

    net::register();
    socket::register();
    socket_tcp::register();
    socket_scripted::register();
    socket_extra::register();
    socket_edge::register();
    nictcp::register();
    rx_validation::register();
    tcp_window::register();
}
