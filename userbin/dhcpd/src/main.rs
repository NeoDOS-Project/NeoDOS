#![no_std]
#![no_main]

extern crate alloc;

mod wire;
mod client;
mod supervise;

use wire::*;
use supervise::{discover_lease, supervise_all};

use core::alloc::{GlobalAlloc, Layout};
use libneodos::{i18n, mem, syscall, tr_id};
use libnet::config;
use dhcpd_lib::{valid_ack, valid_offer, valid_reply_header};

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

// ── DHCP state machine ──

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
