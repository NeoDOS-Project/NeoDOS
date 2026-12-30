//! Multi-NIC discovery and lease supervision.
#![allow(dead_code)]

use super::*;
use libneodos::{syscall, tr_id};
use libnet::config;

// ── Multi-NIC discovery + supervision ──

/// Run DORA for one NIC and fill its lease slot. Publishes to
/// `Interfaces\\<ifidx>` (created when missing); APIPA fallback for that
/// interface on failure.
pub(super) fn discover_lease(
    sock_fd: i32,
    xid: u32,
    nic_id: u32,
    ifidx: u32,
    mac: [u8; 6],
    lease: &mut NicLease,
) {
    use config::{rebind_at, renew_at};
    let _ = config::ensure_interface(ifidx);
    let _ = syscall::ob_socket_bind_nic(sock_fd as u8, nic_id);
    // Fresh broadcast direction (a previous renew may have left the shared
    // socket pointed at a unicast server).
    reconnect(sock_fd, 0xFFFF_FFFF);
    let mut client = DhcpClient::new(xid, sock_fd, mac);
    let ip = client.run();
    apply_hostname(&client.hostname[..client.hostname_len], &mac);
    *lease = NicLease::empty();
    lease.active = true;
    lease.nic_id = nic_id;
    lease.ifidx = ifidx;
    lease.mac = mac;
    if ip == 0 {
        publish_apipa_iface(ifidx);
        return;
    }
    lease.bound = true;
    lease.offered_ip = client.offered_ip;
    lease.server_ip = client.server_ip;
    lease.subnet_mask = client.subnet_mask;
    lease.gateway = client.gateway;
    lease.dns = client.dns;
    lease.dns_count = client.dns_count;
    lease.lease_time = client.lease_time;
    lease.t1 = client.t1;
    lease.t2 = client.t2;
    lease.domain = client.domain;
    lease.broadcast = client.broadcast;
    lease.ntp = client.ntp;
    lease.mtu = client.mtu;
    lease.obtained = client.publish_current_lease(ifidx);
    lease.state = DhcpState::Bound;
    client.log_schedule();
    write_str(b"[dhcpd] NIC ");
    write_dec_u32(nic_id);
    write_str(b" bound: IP=");
    write_ip(ip);
    write_str(b"\r\n");
    let _ = renew_at(lease.lease_time, lease.t1);
    let _ = rebind_at(lease.lease_time, lease.t2);
}

/// Attribute a renewal response to a lease slot: server match first,
/// then yiaddr. Index-based so callers can reborrow mutably.
fn find_lease_idx(leases: &[NicLease; MAX_LEASES], server: u32, ip: u32) -> Option<usize> {
    if server != 0 {
        if let Some(i) = leases
            .iter()
            .position(|l| l.active && l.bound && l.server_ip == server)
        {
            return Some(i);
        }
    }
    if ip != 0 && ip != 0xFFFF_FFFF {
        if let Some(i) = leases
            .iter()
            .position(|l| l.active && l.bound && l.offered_ip == ip)
        {
            return Some(i);
        }
    }
    None
}

/// Supervise all bound leases (#316, multi-NIC): T1 unicast renew, T2
/// broadcast rebind, inline re-discovery on NAK/expiry. Never returns.
pub(super) fn supervise_all(sock_fd: i32, xid: u32, leases: &mut [NicLease; MAX_LEASES]) -> ! {
    use config::{rebind_at, renew_at};
    let _ = xid;
    let mut tmp = DhcpClient::new(random_xid(), sock_fd, [0; 6]);
    let mut tick = 0u32;
    loop {
        tick = tick.wrapping_add(1);
        if tick % 1024 == 0 {
            let now = config::now_unix();
            if now != 0 {
                for lease in leases.iter_mut().filter(|l| l.active && l.bound) {
                    let elapsed = now.saturating_sub(lease.obtained) as u64;
                    let t1 = renew_at(lease.lease_time, lease.t1);
                    let t2 = rebind_at(lease.lease_time, lease.t2);
                    if lease.lease_time != 0 && elapsed >= lease.lease_time as u64 {
                        write_str(b"[dhcpd] Lease expired on NIC ");
                        write_dec_u32(lease.nic_id);
                        write_str(b", rediscovering\r\n");
                        let (nic_id, ifidx, mac) = (lease.nic_id, lease.ifidx, lease.mac);
                        discover_lease(sock_fd, xid, nic_id, ifidx, mac, lease);
                    } else if lease.state == DhcpState::Bound && elapsed >= t1 {
                        write_str(b"[dhcpd] T1 on NIC ");
                        write_dec_u32(lease.nic_id);
                        write_str(b", unicast renew\r\n");
                        let _ = syscall::ob_socket_bind_nic(sock_fd as u8, lease.nic_id);
                        reconnect(sock_fd, lease.server_ip);
                        tmp.mac = lease.mac;
                        tmp.offered_ip = lease.offered_ip;
                        tmp.server_ip = lease.server_ip;
                        tmp.state = DhcpState::Renewing;
                        tmp.xid = random_xid();
                        tmp.send_dhcp(DHCP_REQUEST, None);
                        lease.state = DhcpState::Renewing;
                        lease.last_send = tick;
                    } else if lease.state == DhcpState::Renewing && elapsed >= t2 {
                        write_str(b"[dhcpd] T2 on NIC ");
                        write_dec_u32(lease.nic_id);
                        write_str(b", broadcast rebind\r\n");
                        let _ = syscall::ob_socket_bind_nic(sock_fd as u8, lease.nic_id);
                        reconnect(sock_fd, 0xFFFF_FFFF);
                        tmp.mac = lease.mac;
                        tmp.offered_ip = lease.offered_ip;
                        tmp.server_ip = lease.server_ip;
                        tmp.state = DhcpState::Rebinding;
                        tmp.xid = random_xid();
                        tmp.send_dhcp(DHCP_REQUEST, None);
                        lease.state = DhcpState::Rebinding;
                        lease.last_send = tick;
                    }
                }
            }
        }
        let awaiting = leases.iter().any(|l| {
            l.active && l.bound
                && (l.state == DhcpState::Renewing || l.state == DhcpState::Rebinding)
        });
        if awaiting {
            // Resend periodically (ARP race on idle servers).
            for lease in leases.iter_mut().filter(|l| {
                l.active && l.bound
                    && (l.state == DhcpState::Renewing || l.state == DhcpState::Rebinding)
                    && tick.wrapping_sub(l.last_send) >= 512
            }) {
                let _ = syscall::ob_socket_bind_nic(sock_fd as u8, lease.nic_id);
                if lease.state == DhcpState::Renewing {
                    reconnect(sock_fd, lease.server_ip);
                } else {
                    reconnect(sock_fd, 0xFFFF_FFFF);
                }
                tmp.mac = lease.mac;
                tmp.offered_ip = lease.offered_ip;
                tmp.server_ip = lease.server_ip;
                tmp.state = lease.state;
                tmp.xid = random_xid();
                tmp.send_dhcp(DHCP_REQUEST, None);
                lease.last_send = tick;
            }
            if let Some((ip, server)) = tmp.poll_response() {
                if ip == 0xFFFF_FFFF {
                    write_str(b"[dhcpd] NAK during renewal, rediscovering\r\n");
                    if let Some(i) = find_lease_idx(leases, server, 0) {
                        let (nic_id, ifidx, mac) =
                            (leases[i].nic_id, leases[i].ifidx, leases[i].mac);
                        discover_lease(sock_fd, xid, nic_id, ifidx, mac, &mut leases[i]);
                    }
                } else if let Some(i) = find_lease_idx(leases, server, ip) {
                    let lease = &mut leases[i];
                    lease.offered_ip = tmp.offered_ip;
                    lease.server_ip = tmp.server_ip;
                    if tmp.subnet_mask != 0 { lease.subnet_mask = tmp.subnet_mask; }
                    if tmp.gateway != 0 { lease.gateway = tmp.gateway; }
                    if tmp.dns_count > 0 {
                        lease.dns = tmp.dns;
                        lease.dns_count = tmp.dns_count;
                    }
                    lease.lease_time = tmp.lease_time;
                    lease.t1 = tmp.t1;
                    lease.t2 = tmp.t2;
                    lease.domain = tmp.domain;
                    lease.broadcast = tmp.broadcast;
                    lease.ntp = tmp.ntp;
                    lease.mtu = tmp.mtu;
                    lease.obtained = {
                        let _ = config::ensure_interface(lease.ifidx);
                        let mut cfg = config::load(lease.ifidx).unwrap_or_default();
                        cfg.ip = lease.offered_ip;
                        cfg.mask = lease.subnet_mask;
                        cfg.gateway = lease.gateway;
                        cfg.dns = lease.dns;
                        cfg.lease_time = lease.lease_time;
                        cfg.dhcp_server = lease.server_ip;
                        cfg.dhcp_bound = true;
                        cfg.lease_obtained = config::now_unix();
                        cfg.t1_renew = lease.t1;
                        cfg.t2_rebind = lease.t2;
                        cfg.domain = lease.domain;
                        cfg.broadcast = lease.broadcast;
                        cfg.ntp = lease.ntp;
                        cfg.mtu = lease.mtu;
                        let _ = config::publish_lease(lease.ifidx, &cfg);
                        cfg.lease_obtained
                    };
                    lease.state = DhcpState::Bound;
                    write_str(b"[dhcpd] Renewal OK on NIC ");
                    write_dec_u32(lease.nic_id);
                    write_str(b": IP=");
                    write_ip(ip);
                    write_str(b"\r\n");
                }
            }
        }
        syscall::sys_yield();
    }
}

/// Reconnect the shared DHCP socket: unicast to a server (renew) or
/// broadcast (discover/rebind). Best effort; a failed unicast connect
/// just falls back to broadcast delivery.
fn reconnect(sock_fd: i32, server: u32) {
    let _ = syscall::ob_socket_connect(
        sock_fd as u8,
        server.to_be_bytes(),
        67,
    );
}

