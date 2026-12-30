//! DHCP wire constants, packet construction and option parsing.
#![allow(dead_code)]

use libnet::config;

// ── DHCP constants ──

#[allow(dead_code)]
pub(crate) const DHCP_SERVER_PORT: u16 = 67;
#[allow(dead_code)]
pub(crate) const DHCP_CLIENT_PORT: u16 = 68;
pub(crate) const APP_NAME: &str = "dhcpd";
pub(crate) const IDS_PREFIX: u32 = libneodos::i18n::key_id("dhcpd.prefix");

pub(crate) const DHCP_MAGIC_COOKIE: u32 = 0x63825363;
pub(crate) const DHCP_OP_REQUEST: u8 = 1;
pub(crate) const DHCP_OP_REPLY: u8 = 2;
pub(crate) const DHCP_DISCOVER: u8 = 1;
pub(crate) const DHCP_OFFER: u8 = 2;
pub(crate) const DHCP_REQUEST: u8 = 3;
pub(crate) const DHCP_ACK: u8 = 5;
pub(crate) const DHCP_NAK: u8 = 6;
pub(crate) const DHCP_OPTION_SUBNET_MASK: u8 = 1;
pub(crate) const DHCP_OPTION_ROUTER: u8 = 3;
pub(crate) const DHCP_OPTION_HOSTNAME: u8 = 12;
#[allow(dead_code)]
pub(crate) const DHCP_OPTION_DNS: u8 = 6;
pub(crate) const DHCP_OPTION_DOMAIN: u8 = 15;
pub(crate) const DHCP_OPTION_MTU: u8 = 26;
pub(crate) const DHCP_OPTION_BROADCAST: u8 = 28;
pub(crate) const DHCP_OPTION_NTP: u8 = 42;
pub(crate) const DHCP_OPTION_LEASE_TIME: u8 = 51;
pub(crate) const DHCP_OPTION_T1: u8 = 58;
pub(crate) const DHCP_OPTION_T2: u8 = 59;
pub(crate) const DHCP_OPTION_DHCP_MSG_TYPE: u8 = 53;
pub(crate) const DHCP_OPTION_SERVER_ID: u8 = 54;
pub(crate) const DHCP_OPTION_REQUEST_LIST: u8 = 55;
pub(crate) const DHCP_OPTION_END: u8 = 255;
pub(crate) const DHCP_BROADCAST_FLAG: u16 = 0x8000;
pub(crate) const MAX_RETRIES: u8 = 3;
pub(crate) const TIMEOUT_ITERATIONS: u32 = 200;
pub(crate) const LEASE_RENEW_DIVISOR: u64 = 2;
pub(crate) const YIELD_BATCH: u32 = 100;
/// Maximum DNS servers taken from DHCP option 6 (it is a list of IPv4 addrs).
pub(crate) const MAX_DHCP_DNS: usize = 3;
/// DHCP hostname buffer size (option 12 / derived from MAC, #487).
pub(crate) const MAX_HOSTNAME: usize = config::HOSTNAME_MAX;

#[repr(C, packed)]
pub(crate) struct DhcpHeader {
    pub(crate) op: u8,
    pub(crate) htype: u8,
    pub(crate) hlen: u8,
    pub(crate) hops: u8,
    pub(crate) xid: u32,
    pub(crate) secs: u16,
    pub(crate) flags: u16,
    pub(crate) ciaddr: [u8; 4],
    pub(crate) yiaddr: [u8; 4],
    pub(crate) siaddr: [u8; 4],
    pub(crate) giaddr: [u8; 4],
    pub(crate) chaddr: [u8; 16],
    pub(crate) sname: [u8; 64],
    pub(crate) file: [u8; 128],
    pub(crate) magic: u32,
}

pub(crate) const DHCP_HDR_LEN: usize = 240;

// ── DHCP packet construction ──

pub(crate) fn build_dhcp_packet(
    msg_type: u8,
    xid: u32,
    mac: &[u8; 6],
    ciaddr: u32,
    request_ip: Option<u32>,
    server_ip: u32,
) -> [u8; 548] {
    let mut buf = [0u8; 548];
    let mut chaddr = [0u8; 16];
    chaddr[..6].copy_from_slice(mac);

    let yiaddr = match request_ip {
        Some(ip) => ip.to_be_bytes(),
        None => [0u8; 4],
    };

    let hdr = DhcpHeader {
        op: DHCP_OP_REQUEST,
        htype: 1,
        hlen: 6,
        hops: 0,
        xid: xid.to_be(),
        secs: 0,
        flags: DHCP_BROADCAST_FLAG.to_be(),
        ciaddr: ciaddr.to_be_bytes(),
        yiaddr,
        siaddr: [0u8; 4],
        giaddr: [0u8; 4],
        chaddr,
        sname: [0u8; 64],
        file: [0u8; 128],
        magic: DHCP_MAGIC_COOKIE.to_be(),
    };

    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(
            &hdr as *const DhcpHeader as *const u8,
            DHCP_HDR_LEN,
        )
    };
    buf[..DHCP_HDR_LEN].copy_from_slice(hdr_bytes);

    let mut opt = DHCP_HDR_LEN;

    // Message type option
    buf[opt] = DHCP_OPTION_DHCP_MSG_TYPE; opt += 1;
    buf[opt] = 1; opt += 1;
    buf[opt] = msg_type; opt += 1;

    // Parameter request list
    buf[opt] = DHCP_OPTION_REQUEST_LIST; opt += 1;
    buf[opt] = 11; opt += 1;
    buf[opt] = 1; opt += 1;   // subnet mask
    buf[opt] = 3; opt += 1;   // router
    buf[opt] = 6; opt += 1;   // dns
    buf[opt] = 12; opt += 1;  // host name (#487)
    buf[opt] = 15; opt += 1;  // domain name
    buf[opt] = 26; opt += 1;  // interface MTU
    buf[opt] = 28; opt += 1;  // broadcast
    buf[opt] = 42; opt += 1;  // NTP servers
    buf[opt] = 51; opt += 1;  // lease time
    buf[opt] = 58; opt += 1;  // T1 renew
    buf[opt] = 59; opt += 1;  // T2 rebind

    // Server identifier (for REQUEST)
    if server_ip != 0 {
        let sip = server_ip.to_be_bytes();
        buf[opt] = DHCP_OPTION_SERVER_ID; opt += 1;
        buf[opt] = 4; opt += 1;
        buf[opt..opt + 4].copy_from_slice(&sip);
        opt += 4;
    }

    // End marker
    buf[opt] = DHCP_OPTION_END; opt += 1;

    // Pad to minimum option length
    while opt < DHCP_HDR_LEN + 64 {
        buf[opt] = 0;
        opt += 1;
    }

    buf
}

pub(crate) fn dhcp_payload_length() -> usize {
    DHCP_HDR_LEN + 64
}

// ── DHCP option parsing ──

/// Maximum NTP servers taken from DHCP option 42.
pub(crate) const MAX_DHCP_NTP: usize = 3;

pub(crate) struct DhcpOptions {
    pub(crate) msg_type: u8,
    pub(crate) server_id: u32,
    pub(crate) subnet_mask: u32,
    pub(crate) gateway: u32,
    pub(crate) dns: [u32; MAX_DHCP_DNS],
    pub(crate) dns_count: usize,
    pub(crate) lease_time: u32,
    pub(crate) t1: u32,
    pub(crate) t2: u32,
    pub(crate) domain: [u8; 64],
    pub(crate) broadcast: u32,
    pub(crate) ntp: [u32; MAX_DHCP_NTP],
    pub(crate) ntp_count: usize,
    pub(crate) mtu: u32,
    pub(crate) hostname: [u8; MAX_HOSTNAME],
    pub(crate) hostname_len: usize,
}

pub(crate) fn parse_dhcp_options(data: &[u8]) -> Option<DhcpOptions> {
    if data.len() < DHCP_HDR_LEN + 4 { return None; }

    let hdr: &DhcpHeader = unsafe { &*(data.as_ptr() as *const DhcpHeader) };
    let magic = u32::from_be(hdr.magic);
    if magic != DHCP_MAGIC_COOKIE { return None; }

    let options = &data[DHCP_HDR_LEN..];
    let mut msg_type = 0;
    let mut server_id = 0u32;
    let mut subnet_mask = 0xFFFFFF00u32; // 255.255.255.0 (big-endian, #367)
    let mut gateway = 0u32;
    let mut dns = [0u32; MAX_DHCP_DNS];
    let mut dns_count = 0usize;
    let mut lease_time = 86400u32;
    let mut t1 = 0u32;
    let mut t2 = 0u32;
    let mut domain = [0u8; 64];
    let mut broadcast = 0u32;
    let mut ntp = [0u32; MAX_DHCP_NTP];
    let mut ntp_count = 0usize;
    let mut mtu = 0u32;
    let mut hostname = [0u8; MAX_HOSTNAME];
    let mut hostname_len = 0usize;

    let mut i = 0;
    while i < options.len() {
        match options[i] {
            DHCP_OPTION_END => break,
            DHCP_OPTION_DHCP_MSG_TYPE => {
                if i + 2 < options.len() { msg_type = options[i + 2]; }
                i += 3;
            }
            DHCP_OPTION_SERVER_ID => {
                if i + 5 < options.len() {
                    server_id = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                i += 6;
            }
            DHCP_OPTION_SUBNET_MASK => {
                if i + 5 < options.len() {
                    subnet_mask = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                i += 6;
            }
            DHCP_OPTION_ROUTER => {
                if i + 5 < options.len() {
                    gateway = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                if opt_len == 0 && options.get(i + 1).is_none() {
                    break;
                }
                i += opt_len + 2;
            }
            DHCP_OPTION_HOSTNAME => {
                // Option 12 is a plain host name string (not label-encoded).
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                let end = (i + 2 + opt_len).min(options.len());
                let start = (i + 2).min(end);
                let src = &options[start..end];
                let n = src.len().min(MAX_HOSTNAME - 1);
                hostname[..n].copy_from_slice(&src[..n]);
                hostname_len = n;
                i += opt_len + 2;
            }
            DHCP_OPTION_DNS => {
                // Option 6 is a list of 4-byte IPv4 addresses; take up to
                // MAX_DHCP_DNS of them.
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                let mut n = 0usize;
                let mut j = i + 2;
                while n < MAX_DHCP_DNS && j + 4 <= i + 2 + opt_len && j + 4 <= options.len() {
                    dns[n] = u32::from_be_bytes([
                        options[j], options[j + 1], options[j + 2], options[j + 3],
                    ]);
                    n += 1;
                    j += 4;
                }
                dns_count = n;
                i += opt_len + 2;
            }
            DHCP_OPTION_T1 => {
                if i + 5 < options.len() {
                    t1 = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                i += 6;
            }
            DHCP_OPTION_T2 => {
                if i + 5 < options.len() {
                    t2 = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                i += 6;
            }
            DHCP_OPTION_DOMAIN => {
                // Option 15 is a plain domain string (not label-encoded).
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                let end = (i + 2 + opt_len).min(options.len());
                let src = &options[i + 2..end.max(i + 2)];
                let n = src.len().min(63);
                domain[..n].copy_from_slice(&src[..n]);
                i += opt_len + 2;
            }
            DHCP_OPTION_BROADCAST => {
                if i + 5 < options.len() {
                    broadcast = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                i += 6;
            }
            DHCP_OPTION_MTU => {
                if i + 3 < options.len() {
                    mtu = u16::from_be_bytes([options[i + 2], options[i + 3]]) as u32;
                }
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                i += opt_len + 2;
            }
            DHCP_OPTION_NTP => {
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                let mut n = 0usize;
                let mut j = i + 2;
                while n < MAX_DHCP_NTP && j + 4 <= i + 2 + opt_len && j + 4 <= options.len() {
                    ntp[n] = u32::from_be_bytes([
                        options[j], options[j + 1], options[j + 2], options[j + 3],
                    ]);
                    n += 1;
                    j += 4;
                }
                ntp_count = n;
                i += opt_len + 2;
            }
            DHCP_OPTION_LEASE_TIME => {
                if i + 5 < options.len() {
                    lease_time = u32::from_be_bytes([
                        options[i + 2], options[i + 3], options[i + 4], options[i + 5],
                    ]);
                }
                i += 6;
            }
            _ => {
                let opt_len = options.get(i + 1).copied().unwrap_or(0) as usize;
                i += opt_len + 2;
            }
        }
    }

    if msg_type == 0 { return None; }

    Some(DhcpOptions {
        msg_type,
        server_id,
        subnet_mask,
        gateway,
        dns,
        dns_count,
        lease_time,
        t1,
        t2,
        domain,
        broadcast,
        ntp,
        ntp_count,
        mtu,
        hostname,
        hostname_len,
    })
}

