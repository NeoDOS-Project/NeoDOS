#![no_std]
#![no_main]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use libneodos::{i18n, mem, syscall, tr_id};
use libnet::config;

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {
        // bump allocator cannot free; memory is reclaimed on process exit
    }
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

// ── DHCP constants ──

#[allow(dead_code)]
const DHCP_SERVER_PORT: u16 = 67;
#[allow(dead_code)]
const DHCP_CLIENT_PORT: u16 = 68;
const APP_NAME: &str = "dhcpd";
const IDS_PREFIX: u32 = libneodos::i18n::key_id("dhcpd.prefix");

const DHCP_MAGIC_COOKIE: u32 = 0x63825363;
const DHCP_OP_REQUEST: u8 = 1;
const DHCP_OP_REPLY: u8 = 2;
const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_ACK: u8 = 5;
const DHCP_NAK: u8 = 6;
const DHCP_OPTION_SUBNET_MASK: u8 = 1;
const DHCP_OPTION_ROUTER: u8 = 3;
const DHCP_OPTION_HOSTNAME: u8 = 12;
#[allow(dead_code)]
const DHCP_OPTION_DNS: u8 = 6;
const DHCP_OPTION_DOMAIN: u8 = 15;
const DHCP_OPTION_MTU: u8 = 26;
const DHCP_OPTION_BROADCAST: u8 = 28;
const DHCP_OPTION_NTP: u8 = 42;
const DHCP_OPTION_LEASE_TIME: u8 = 51;
const DHCP_OPTION_T1: u8 = 58;
const DHCP_OPTION_T2: u8 = 59;
const DHCP_OPTION_DHCP_MSG_TYPE: u8 = 53;
const DHCP_OPTION_SERVER_ID: u8 = 54;
const DHCP_OPTION_REQUEST_LIST: u8 = 55;
const DHCP_OPTION_END: u8 = 255;
const DHCP_BROADCAST_FLAG: u16 = 0x8000;
const MAX_RETRIES: u8 = 3;
const TIMEOUT_ITERATIONS: u32 = 200;
const LEASE_RENEW_DIVISOR: u64 = 2;
const YIELD_BATCH: u32 = 100;
/// Maximum DNS servers taken from DHCP option 6 (it is a list of IPv4 addrs).
const MAX_DHCP_DNS: usize = 3;
/// DHCP hostname buffer size (option 12 / derived from MAC, #487).
const MAX_HOSTNAME: usize = config::HOSTNAME_MAX;

#[repr(C, packed)]
struct DhcpHeader {
    op: u8,
    htype: u8,
    hlen: u8,
    hops: u8,
    xid: u32,
    secs: u16,
    flags: u16,
    ciaddr: [u8; 4],
    yiaddr: [u8; 4],
    siaddr: [u8; 4],
    giaddr: [u8; 4],
    chaddr: [u8; 16],
    sname: [u8; 64],
    file: [u8; 128],
    magic: u32,
}

const DHCP_HDR_LEN: usize = 240;

#[derive(PartialEq, Eq, Clone, Copy)]
enum DhcpState {
    Init,
    Selecting,
    Requesting,
    Bound,
    Renewing,
    Rebinding,
}

/// Max supervised DHCP leases (one per NIC slot).
const MAX_LEASES: usize = 4;
/// Kernel NicInfo sentinel for the loopback entry: never DHCP-managed.
const LOOPBACK_NIC_ID: u32 = 0xFFFF_FFFF;

/// Per-NIC lease state for discovery + supervision (multi-NIC DHCP).
struct NicLease {
    active: bool,
    bound: bool,
    nic_id: u32,
    ifidx: u32,
    mac: [u8; 6],
    offered_ip: u32,
    server_ip: u32,
    subnet_mask: u32,
    gateway: u32,
    dns: [u32; MAX_DHCP_DNS],
    dns_count: usize,
    lease_time: u32,
    t1: u32,
    t2: u32,
    obtained: u32,
    domain: [u8; 64],
    broadcast: u32,
    ntp: [u32; MAX_DHCP_NTP],
    mtu: u32,
    state: DhcpState,
    last_send: u32,
}

impl NicLease {
    const fn empty() -> Self {
        NicLease {
            active: false, bound: false, nic_id: 0, ifidx: 0,
            mac: [0; 6], offered_ip: 0, server_ip: 0,
            subnet_mask: 0, gateway: 0, dns: [0; MAX_DHCP_DNS], dns_count: 0,
            lease_time: 0, t1: 0, t2: 0, obtained: 0,
            domain: [0; 64], broadcast: 0, ntp: [0; MAX_DHCP_NTP], mtu: 0,
            state: DhcpState::Init, last_send: 0,
        }
    }
}

struct DhcpClient {
    xid: u32,
    socket_fd: i32,
    mac: [u8; 6],
    state: DhcpState,
    server_ip: u32,
    offered_ip: u32,
    subnet_mask: u32,
    gateway: u32,
    dns: [u32; MAX_DHCP_DNS],
    dns_count: usize,
    lease_time: u32,
    t1: u32,
    t2: u32,
    domain: [u8; 64],
    broadcast: u32,
    ntp: [u32; MAX_DHCP_NTP],
    ntp_count: usize,
    mtu: u32,
    hostname: [u8; MAX_HOSTNAME],
    hostname_len: usize,
    nak_count: u32,
    obtained: u32,
    renew_interval: u64,
    ticks_in_state: u64,
    retry_count: u8,
}

// ── Helpers ──



fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_hex(v: u32) {
    let mut buf = [0u8; 10];
    buf[0] = b'0';
    buf[1] = b'x';
    for i in 0..8 {
        let nibble = ((v >> (28 - i * 4)) & 0xF) as u8;
        buf[2 + i] = if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 };
    }
    write_str(&buf);
}

fn write_dec_u32(mut v: u32) {
    let mut buf = [0u8; 10];
    let mut i = 9;
    if v == 0 {
        buf[i] = b'0';
        write_str(&buf[i..=i]);
        return;
    }
    while v > 0 && i > 0 {
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        i -= 1;
    }
    write_str(&buf[i + 1..=9]);
}

// Shared IPv4 formatting (#592); only the console shim.
fn write_ip(ip: u32) {
    let mut buf = [0u8; 16];
    let n = libnet::config::format_ip(ip, &mut buf);
    let _ = write_str(&buf[..n]);
}

fn random_xid() -> u32 {
    let mut bytes = [0u8; 4];
    if syscall::ob_random(&mut bytes).is_ok() {
        let value = u32::from_be_bytes(bytes);
        if value != 0 {
            return value;
        }
    }
    // CSPRNG unavailable: still derive a non-constant transaction id.
    let t = config::now_unix() as u32;
    let mixed = t ^ t.rotate_left(13) ^ 0xA5A5_5A5A;
    if mixed != 0 { mixed } else { 1 }
}

fn yield_for(batches: u32) {
    for _ in 0..batches {
        for _ in 0..YIELD_BATCH {
            let _ = syscall::sys_yield();
        }
    }
}

// ── DHCP packet construction ──

fn build_dhcp_packet(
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

fn dhcp_payload_length() -> usize {
    DHCP_HDR_LEN + 64
}

// ── DHCP option parsing ──

/// Maximum NTP servers taken from DHCP option 42.
const MAX_DHCP_NTP: usize = 3;

struct DhcpOptions {
    msg_type: u8,
    server_id: u32,
    subnet_mask: u32,
    gateway: u32,
    dns: [u32; MAX_DHCP_DNS],
    dns_count: usize,
    lease_time: u32,
    t1: u32,
    t2: u32,
    domain: [u8; 64],
    broadcast: u32,
    ntp: [u32; MAX_DHCP_NTP],
    ntp_count: usize,
    mtu: u32,
    hostname: [u8; MAX_HOSTNAME],
    hostname_len: usize,
}

fn parse_dhcp_options(data: &[u8]) -> Option<DhcpOptions> {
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

// ── DHCP state machine ──

impl DhcpClient {
    fn new(xid: u32, socket_fd: i32, mac: [u8; 6]) -> Self {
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

    fn send_dhcp(&self, msg_type: u8, request_ip: Option<u32>) {
        let ciaddr = if msg_type == DHCP_REQUEST && self.offered_ip != 0 {
            self.offered_ip
        } else {
            0
        };
        let packet = build_dhcp_packet(msg_type, self.xid, &self.mac, ciaddr, request_ip, self.server_ip);
        let len = dhcp_payload_length();
        let _ = syscall::ob_socket_send(self.socket_fd as u8, &packet[..len]);
    }

    fn run(&mut self) -> u32 {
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
    fn poll_response(&mut self) -> Option<(u32, u32)> {
        let mut buf = [0u8; 1024];
        let ret = syscall::ob_socket_recv(self.socket_fd as u8, &mut buf);
        let len = match ret {
            Ok(n) => n,
            Err(_) => return None,
        };
        if len >= DHCP_HDR_LEN + 4 {
            let data = &buf[..len];

            let hdr: &DhcpHeader = unsafe { &*(data.as_ptr() as *const DhcpHeader) };
            if hdr.op != DHCP_OP_REPLY {
                return None;
            }
            let pkt_xid = u32::from_be(hdr.xid);
            if pkt_xid != self.xid {
                return None;
            }
            if hdr.htype != 1 || hdr.hlen != 6 {
                return None;
            }
            let chaddr = core::ptr::addr_of!(hdr.chaddr).cast::<u8>();
            for i in 0..6 {
                if unsafe { *chaddr.add(i) } != self.mac[i] {
                    return None;
                }
            }

            let opts = parse_dhcp_options(data)?;

            match opts.msg_type {
                DHCP_OFFER => {
                    if self.server_ip == 0 && self.offered_ip == 0 {
                        let offered = u32::from_be_bytes(hdr.yiaddr);
                        if offered == 0 || opts.server_id == 0 {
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
                    if yiaddr == 0 && self.offered_ip == 0 {
                        return None;
                    }
                    if yiaddr != 0 && self.offered_ip != 0 && yiaddr != self.offered_ip {
                        return None;
                    }
                    if opts.server_id == 0 {
                        return None;
                    }
                    if self.server_ip != 0
                        && (self.state == DhcpState::Requesting
                            || self.state == DhcpState::Renewing)
                        && opts.server_id != self.server_ip
                    {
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
    fn copy_extra_options(&mut self, opts: &DhcpOptions) {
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
    fn publish_current_lease(&self, ifidx: u32) -> u32 {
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
    fn log_schedule(&self) {
        use config::{rebind_at, renew_at};
        write_str(b"[dhcpd] Renew in ");
        write_dec_u32(renew_at(self.lease_time, self.t1).min(u32::MAX as u64) as u32);
        write_str(b"s, rebind in ");
        write_dec_u32(rebind_at(self.lease_time, self.t2).min(u32::MAX as u64) as u32);
        write_str(b"s\r\n");
    }

}

// ── Multi-NIC discovery + supervision ──

/// Run DORA for one NIC and fill its lease slot. Publishes to
/// `Interfaces\\<ifidx>` (created when missing); APIPA fallback for that
/// interface on failure.
fn discover_lease(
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
fn supervise_all(sock_fd: i32, xid: u32, leases: &mut [NicLease; MAX_LEASES]) -> ! {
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

// ── Main entry ──

/// Publish the APIPA fallback lease (169.254.1.1) through the shared config
/// backend. APIPA is 169.254.0.0/16 -> mask 255.255.0.0 (big-endian, #367).
fn publish_apipa() {
    publish_apipa_iface(0);
}

/// APIPA fallback for one interface (multi-NIC DHCP).
fn publish_apipa_iface(ifidx: u32) {
    let _ = config::ensure_interface(ifidx);
    let mut cfg = config::load(ifidx).unwrap_or_default();
    cfg.ip = 0xA9FE0101; // 169.254.1.1
    cfg.mask = 0xFFFF0000; // 255.255.0.0
    cfg.gateway = 0;
    cfg.dhcp_server = 0;
    cfg.dhcp_bound = true;
    cfg.lease_time = 0;
    cfg.lease_obtained = config::now_unix();
    cfg.t1_renew = 0;
    cfg.t2_rebind = 0;
    cfg.domain = [0; 64];
    cfg.broadcast = 0;
    cfg.ntp = [0; 3];
    cfg.mtu = 0;
    let _ = config::publish_lease(ifidx, &cfg);
}

// ── Hostname discovery (#487) ──

/// The current hostname is "unset" when empty or still the registry placeholder.
fn hostname_unset() -> bool {
    let mut buf = [0u8; MAX_HOSTNAME];
    match syscall::sys_get_hostname(&mut buf) {
        Ok(n) if n > 0 => {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(n);
            let name = &buf[..end];
            name.is_empty() || name.eq_ignore_ascii_case(libnet::DEFAULT_HOSTNAME.as_bytes())
        }
        _ => true,
    }
}

/// Publish the DHCP-discovered hostname (option 12) or a MAC-derived fallback
/// (#487), persisted via `SetHostname` and visible through `hostname` /
/// `sys_get_hostname`. Never overrides a hostname already set by the user.
/// The pure sanitize/derive logic lives in `libnet-config` (host-tested).
fn apply_hostname(dhcp_name: &[u8], mac: &[u8; 6]) {
    if !hostname_unset() {
        return;
    }
    let mut buf = [0u8; MAX_HOSTNAME];
    let len = match config::sanitize_hostname_into(dhcp_name, &mut buf) {
        Some(n) => n,
        None => config::derived_hostname_into(mac, &mut buf),
    };
    let name = match core::str::from_utf8(&buf[..len]) {
        Ok(s) if !s.is_empty() => s,
        _ => return,
    };
    match syscall::sys_set_hostname(name) {
        Ok(()) => {
            write_str(b"[dhcpd] hostname set to ");
            write_str(name.as_bytes());
            write_str(b"\r\n");
        }
        Err(e) => {
            write_str(b"[dhcpd] hostname set failed err=");
            write_hex(e as u32);
            write_str(b"\r\n");
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("dhcpd");
    let _ = i18n::i18n_load(APP_NAME);
    write_str(b"\r\n");
    write_str(tr_id!(IDS_PREFIX).as_bytes());
    write_str(b"NeoDOS DHCP Service v0.1\r\n");

    let dhcp_enabled = match config::load(0) {
        Some(cfg) => cfg.dhcp_enabled,
        None => {
            write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"ERROR: registry key not found\r\n");
            loop { syscall::sys_yield(); }
        }
    };

    if !dhcp_enabled {
        // Static mode: the `netapplier` service applies the Registry values.
        // dhcpd only publishes DHCP leases, so there is nothing to do.
        write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"DHCP disabled; static config handled by netapplier\r\n");
        loop { syscall::sys_yield(); }
    }

    // ── DHCP mode ──
    write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"DHCP enabled, starting DORA...\r\n");

    let sock_path = "\\Socket\\DHCP\\0";
    let sock_fd = match syscall::ob_socket_create(sock_path, 2, 0) {
        Ok(fd) => fd,
        Err(e) => {
            write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"ERROR: socket create err=");
            write_hex(e as u32);
            write_str(b"\r\n");
            write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"APIPA 169.254.1.1 (socket create failed)\r\n");
            publish_apipa();
            loop { syscall::sys_yield(); }
        }
    };

    // Bind to 0.0.0.0:68 (DHCP client port)
    if let Err(e) = syscall::ob_socket_bind(sock_fd, [0u8; 4], 68) {
        write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"ERROR: socket bind err=");
        write_hex(e as u32);
        write_str(b"\r\n");
        write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"APIPA 169.254.1.1 (bind failed)\r\n");
        publish_apipa();
        loop { syscall::sys_yield(); }
    }

    // Connect to broadcast 255.255.255.255:67 (DHCP server port)
    if let Err(e) = syscall::ob_socket_connect(sock_fd, [255u8; 4], 67) {
        write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"ERROR: socket connect err=");
        write_hex(e as u32);
        write_str(b"\r\n");
        write_str(b"");
                    write_str(tr_id!(IDS_PREFIX).as_bytes());
                    write_str(b"APIPA 169.254.1.1 (connect failed)\r\n");
        publish_apipa();
        loop { syscall::sys_yield(); }
    }

    let xid = random_xid();

    // Enumerate physical NICs (skip loopback) and run DORA on each.
    // One shared socket (port 68); the NIC is selected per round (#536).
    let count = libnet::iface_count();
    if count == 0 {
        publish_apipa();
        loop { syscall::sys_yield(); }
    }
    let mut leases = [
        NicLease::empty(),
        NicLease::empty(),
        NicLease::empty(),
        NicLease::empty(),
    ];
    let mut n = 0usize;
    let mut idx = 0u32;
    while idx < count && n < MAX_LEASES {
        let mut info = libnet::NetIfaceInfo {
            nic_id: 0,
            mac: [0u8; 6],
            ip: [0u8; 4],
            link_up: 0,
            vendor_id: 0,
            device_id: 0,
            name: [0u8; 16],
            description: [0u8; 48],
        };
        if libnet::iface_info(idx, &mut info) != 0 {
            idx += 1;
            continue;
        }
        if info.nic_id == LOOPBACK_NIC_ID {
            idx += 1;
            continue;
        }
        discover_lease(sock_fd as i32, xid, info.nic_id, idx, info.mac, &mut leases[n]);
        n += 1;
        idx += 1;
    }
    supervise_all(sock_fd as i32, xid, &mut leases);
}
