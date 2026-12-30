//! DHCP client state machine.
#![allow(dead_code)]

use super::*;
use dhcpd_lib::{valid_ack, valid_offer};
use libneodos::{syscall, tr_id};
use libnet::config;

impl DhcpClient {
    pub(super) fn new(xid: u32, socket_fd: i32, mac: [u8; 6]) -> Self {
        DhcpClient {
            xid,
            socket_fd,
            mac,
            state: DhcpState::Init,
            server_ip: 0,
            offered_ip: 0,
            subnet_mask: 0xFFFFFF00, // 255.255.255.0 (big-endian, #367)
            gateway: 0,
            dns: [0; MAX_DHCP_DNS],
            dns_count: 0,
            lease_time: 86400,
            t1: 0,
            t2: 0,
            domain: [0; 64],
            broadcast: 0,
            ntp: [0; MAX_DHCP_NTP],
            ntp_count: 0,
            mtu: 0,
            hostname: [0; MAX_HOSTNAME],
            hostname_len: 0,
            nak_count: 0,
            obtained: 0,
            renew_interval: 43200,
            ticks_in_state: 0,
            retry_count: 0,
        }
    }

    pub(super) fn send_dhcp(&self, msg_type: u8, request_ip: Option<u32>) {
        let ciaddr = if msg_type == DHCP_REQUEST && self.offered_ip != 0 {
            self.offered_ip
        } else {
            0
        };
        let packet = build_dhcp_packet(msg_type, self.xid, &self.mac, ciaddr, request_ip, self.server_ip);
        let len = dhcp_payload_length();
        let _ = syscall::ob_socket_send(self.socket_fd as u8, &packet[..len]);
    }

    pub(super) fn run(&mut self) -> u32 {
        loop {
            match self.state {
                DhcpState::Init => {
                    self.xid = random_xid();
                    write_str(b"\r\n[dhcpd] DISCOVER xid=");
                    write_hex(self.xid);
                    write_str(b"\r\n");
                    self.send_dhcp(DHCP_DISCOVER, None);
                    self.state = DhcpState::Selecting;
                    self.ticks_in_state = 0;
                    self.retry_count = 0;
                }

                DhcpState::Selecting => {
                    if let Some((ip, _)) = self.poll_response() {
                        self.offered_ip = ip;
                        write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"OFFER from ");
                        write_ip(self.server_ip);
                        write_str(b": IP=");
                        write_ip(self.offered_ip);
                        write_str(b"\r\n");
                        self.state = DhcpState::Requesting;
                        self.ticks_in_state = 0;
                        self.retry_count = 0;
                        continue;
                    }
                    self.ticks_in_state += 1;
                    if self.ticks_in_state % 10 == 0 {
                        write_str(b".");
                    }
                    if self.ticks_in_state >= TIMEOUT_ITERATIONS as u64 {
                        self.retry_count += 1;
                        if self.retry_count > MAX_RETRIES {
                            write_str(b"\r\n[dhcpd] No OFFER after retries\r\n");
                            return 0;
                        }
                        write_str(b"\r\n[dhcpd] Retry DISCOVER\r\n");
                        self.xid = random_xid();
                        self.send_dhcp(DHCP_DISCOVER, None);
                        self.ticks_in_state = 0;
                    } else {
                        yield_for(1);
                    }
                }

                DhcpState::Requesting => {
                    self.send_dhcp(DHCP_REQUEST, Some(self.offered_ip));
                    self.ticks_in_state = 0;
                    self.retry_count = 0;

                    loop {
                        if let Some((ip, _)) = self.poll_response() {
                            write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"ACK: IP=");
                            write_ip(ip);
                            write_str(b" mask=");
                            write_ip(self.subnet_mask);
                            write_str(b" gw=");
                            write_ip(self.gateway);
                            write_str(b" lease=");
                            write_dec_u32(self.lease_time);
                            write_str(b"s\r\n");
                            return ip;
                        }
                        self.ticks_in_state += 1;
                        if self.ticks_in_state >= TIMEOUT_ITERATIONS as u64 {
                            self.retry_count += 1;
                            if self.retry_count > MAX_RETRIES {
                                write_str(b"\r\n[dhcpd] No ACK after retries\r\n");
                                return 0;
                            }
                            write_str(b"\r\n[dhcpd] Retry REQUEST\r\n");
                            self.xid = random_xid();
                            self.send_dhcp(DHCP_REQUEST, Some(self.offered_ip));
                            self.ticks_in_state = 0;
                        } else {
                            yield_for(1);
                        }
                    }
                }

                DhcpState::Bound | DhcpState::Renewing | DhcpState::Rebinding => {
                    // This state is handled in the outer loop after run() returns
                    return self.offered_ip;
                }
            }
        }
    }

    /// Poll one datagram; returns (ip, server_id) for attribution across leases.
    pub(super) fn poll_response(&mut self) -> Option<(u32, u32)> {
        let mut buf = [0u8; 1024];
        let ret = syscall::ob_socket_recv(self.socket_fd as u8, &mut buf);
        let len = match ret {
            Ok(n) => n,
            Err(_) => return None,
        };
        if len >= DHCP_HDR_LEN + 4 {
            let data = &buf[..len];

            let hdr: &DhcpHeader = unsafe { &*(data.as_ptr() as *const DhcpHeader) };
            let chaddr = core::ptr::addr_of!(hdr.chaddr).cast::<u8>();
            let chaddr_slice = unsafe { core::slice::from_raw_parts(chaddr, 16) };
            if !valid_reply_header(
                hdr.op,
                hdr.htype,
                hdr.hlen,
                u32::from_be(hdr.xid),
                self.xid,
                &self.mac,
                chaddr_slice,
            ) {
                return None;
            }

            let opts = parse_dhcp_options(data)?;

            match opts.msg_type {
                DHCP_OFFER => {
                    if self.server_ip == 0 && self.offered_ip == 0 {
                        let offered = u32::from_be_bytes(hdr.yiaddr);
                        if !valid_offer(offered, opts.server_id) {
                            return None;
                        }
                        self.server_ip = opts.server_id;
                        self.offered_ip = offered;
                        self.subnet_mask = opts.subnet_mask;
                        if opts.gateway != 0 { self.gateway = opts.gateway; }
                        if opts.dns_count > 0 { self.dns = opts.dns; self.dns_count = opts.dns_count; }
                        self.lease_time = opts.lease_time;
                        self.copy_extra_options(&opts);
                        self.renew_interval = (opts.lease_time as u64 / LEASE_RENEW_DIVISOR).max(60);
                        return Some((self.offered_ip, self.server_ip));
                    }
                }
                DHCP_ACK => {
                    let yiaddr = u32::from_be_bytes(hdr.yiaddr);
                    let enforce_server = self.server_ip != 0
                        && (self.state == DhcpState::Requesting
                            || self.state == DhcpState::Renewing);
                    if !valid_ack(
                        self.offered_ip,
                        yiaddr,
                        opts.server_id,
                        self.server_ip,
                        enforce_server,
                    ) {
                        return None;
                    }
                    let ip = if yiaddr != 0 { yiaddr } else { self.offered_ip };
                    self.offered_ip = ip;
                    self.server_ip = opts.server_id;
                    if opts.subnet_mask != 0 { self.subnet_mask = opts.subnet_mask; }
                    if opts.gateway != 0 { self.gateway = opts.gateway; }
                    if opts.dns_count > 0 { self.dns = opts.dns; self.dns_count = opts.dns_count; }
                    self.lease_time = opts.lease_time;
                    self.copy_extra_options(&opts);
                    self.renew_interval = (opts.lease_time as u64 / LEASE_RENEW_DIVISOR).max(60);
                    return Some((ip, self.server_ip));
                }
                DHCP_NAK => {
                    self.nak_count += 1;
                    write_str(b"\r\n[dhcpd] NAK received (count=");
                    write_dec_u32(self.nak_count);
                    write_str(b")\r\n");
                    self.state = DhcpState::Init;
                    return Some((0xFFFF_FFFF, opts.server_id));
                }
                _ => {}
            }
        }
        None
    }

    /// Copy the #532 extra options (T1/T2/domain/broadcast/NTP/MTU) and the
    /// #487 hostname (option 12).
    pub(super) fn copy_extra_options(&mut self, opts: &DhcpOptions) {
        self.t1 = opts.t1;
        self.t2 = opts.t2;
        self.domain = opts.domain;
        self.broadcast = opts.broadcast;
        self.ntp = opts.ntp;
        self.ntp_count = opts.ntp_count;
        self.mtu = opts.mtu;
        self.hostname = opts.hostname;
        self.hostname_len = opts.hostname_len;
    }


    /// Publish the in-memory lease (DORA or renewal ACK) through the shared
    /// config backend. Returns the stamped `obtained` time.
    pub(super) fn publish_current_lease(&self, ifidx: u32) -> u32 {
        let _ = config::ensure_interface(ifidx);
        let mut cfg = config::load(ifidx).unwrap_or_default();
        cfg.ip = self.offered_ip;
        cfg.mask = self.subnet_mask;
        cfg.gateway = self.gateway;
        let mut dns = [0u32; MAX_DHCP_DNS];
        let n = self.dns_count.min(MAX_DHCP_DNS);
        for i in 0..n { dns[i] = self.dns[i]; }
        cfg.dns = dns;
        cfg.lease_time = self.lease_time;
        cfg.dhcp_server = self.server_ip;
        cfg.dhcp_bound = true;
        cfg.lease_obtained = config::now_unix();
        cfg.t1_renew = self.t1;
        cfg.t2_rebind = self.t2;
        cfg.domain = self.domain;
        cfg.broadcast = self.broadcast;
        cfg.ntp = self.ntp;
        cfg.mtu = self.mtu;
        let _ = config::publish_lease(ifidx, &cfg);
        cfg.lease_obtained
    }

    /// Log the renewal schedule once per bound lease (#316).
    pub(super) fn log_schedule(&self) {
        use config::{rebind_at, renew_at};
        write_str(b"[dhcpd] Renew in ");
        write_dec_u32(renew_at(self.lease_time, self.t1).min(u32::MAX as u64) as u32);
        write_str(b"s, rebind in ");
        write_dec_u32(rebind_at(self.lease_time, self.t2).min(u32::MAX as u64) as u32);
        write_str(b"s\r\n");
    }

}

