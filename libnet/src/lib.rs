#![no_std]
#![allow(static_mut_refs)]

extern crate alloc;

pub mod config;
pub mod dns;
pub mod http_transport;
pub mod udp;

use core::sync::atomic::{AtomicU64, Ordering};
use libneodos::loadlib;

const EXPORT_TABLE_OFFSET: u64 = 0x00;
pub const NET_ABI_VERSION: u32 = 1;

static NET_BASE: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
pub struct NetIfaceInfo {
    pub nic_id: u32,
    pub mac: [u8; 6],
    pub ip: [u8; 4],
    pub link_up: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub name: [u8; 16],
    pub description: [u8; 48],
}

#[repr(C)]
pub struct NetIfaceStats {
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_errors: u32,
    pub tx_errors: u32,
}

#[repr(C)]
pub struct NetAbiTable {
    pub version: u32,
    pub iface_count: extern "C" fn() -> u32,
    pub iface_info: unsafe extern "C" fn(u32, *mut NetIfaceInfo) -> i32,
    pub iface_stats: extern "C" fn(u32, *mut NetIfaceStats) -> i32,
    pub socket_create: extern "C" fn(u32) -> i32,
    pub socket_bind: extern "C" fn(i32, u32, u16) -> i32,
    pub socket_connect: extern "C" fn(i32, u32, u16) -> i32,
    pub socket_listen: extern "C" fn(i32) -> i32,
    pub socket_send: unsafe extern "C" fn(i32, *const u8, u32) -> i32,
    pub socket_recv: unsafe extern "C" fn(i32, *mut u8, u32) -> i32,
    pub socket_close: extern "C" fn(i32) -> i32,
    pub set_ip: extern "C" fn(u32, u32, u32) -> i32,
    pub set_gateway: extern "C" fn(u32, u32) -> i32,
    pub get_ip: extern "C" fn(u32) -> u32,
    pub get_gateway: extern "C" fn(u32) -> u32,
    pub get_mask: extern "C" fn(u32) -> u32,
    pub get_dhcp_bound: extern "C" fn() -> i32,
    pub get_dns: extern "C" fn(u32) -> u32,
    pub get_dhcp_enabled: extern "C" fn(u32) -> i32,
    pub get_lease_seconds: extern "C" fn(u32) -> u32,
    pub get_hostname: unsafe extern "C" fn(*mut u8, u32) -> u32,
    _reserved: [u64; 3],
}

fn table_at(base: u64) -> Option<&'static NetAbiTable> {
    let table = unsafe { &*((base + EXPORT_TABLE_OFFSET) as *const NetAbiTable) };
    if table.version == NET_ABI_VERSION {
        Some(table)
    } else {
        None
    }
}

pub(crate) fn get_table() -> Option<&'static NetAbiTable> {
    let base = NET_BASE.load(Ordering::Relaxed);
    if base != 0 {
        return table_at(base);
    }
    // Path from the Registry (KnownDlls-style) with fallback (libneodos::nxl).
    let mut pbuf = [0u8; 260];
    let n = libneodos::nxl::library_path("net", &mut pbuf)?;
    let path = core::str::from_utf8(&pbuf[..n]).ok()?;
    match loadlib(path) {
        Ok(base) => match table_at(base) {
            Some(table) => {
                NET_BASE.store(base, Ordering::Relaxed);
                Some(table)
            }
            None => None,
        },
        Err(_) => None,
    }
}

pub fn is_loaded() -> bool {
    NET_BASE.load(Ordering::Relaxed) != 0
}

pub fn iface_count() -> u32 {
    match get_table() {
        Some(t) => (t.iface_count)(),
        None => 0,
    }
}

pub fn iface_info(idx: u32, info: &mut NetIfaceInfo) -> i32 {
    match get_table() {
        Some(t) => unsafe { (t.iface_info)(idx, info as *mut NetIfaceInfo) },
        None => -1,
    }
}

pub fn iface_stats(idx: u32, stats: &mut NetIfaceStats) -> i32 {
    match get_table() {
        Some(t) => (t.iface_stats)(idx, stats as *mut NetIfaceStats),
        None => -1,
    }
}

pub fn socket_create(sock_type: u32) -> i32 {
    match get_table() {
        Some(t) => (t.socket_create)(sock_type),
        None => -1,
    }
}

pub fn socket_bind(fd: i32, ip: u32, port: u16) -> i32 {
    match get_table() {
        Some(t) => (t.socket_bind)(fd, ip, port),
        None => -1,
    }
}

pub fn socket_connect(fd: i32, ip: u32, port: u16) -> i32 {
    match get_table() {
        Some(t) => (t.socket_connect)(fd, ip, port),
        None => -1,
    }
}

pub fn socket_listen(fd: i32) -> i32 {
    match get_table() {
        Some(t) => (t.socket_listen)(fd),
        None => -1,
    }
}

pub fn socket_send(fd: i32, data: &[u8]) -> i32 {
    match get_table() {
        Some(t) => unsafe { (t.socket_send)(fd, data.as_ptr(), data.len() as u32) },
        None => -1,
    }
}

pub fn socket_recv(fd: i32, buf: &mut [u8]) -> i32 {
    match get_table() {
        Some(t) => unsafe { (t.socket_recv)(fd, buf.as_mut_ptr(), buf.len() as u32) },
        None => -1,
    }
}

pub fn socket_close(fd: i32) -> i32 {
    match get_table() {
        Some(t) => (t.socket_close)(fd),
        None => -1,
    }
}

pub fn set_ip(iface: u32, ip: u32, mask: u32) -> i32 {
    match get_table() {
        Some(t) => (t.set_ip)(iface, ip, mask),
        None => -1,
    }
}

pub fn set_gateway(iface: u32, gw: u32) -> i32 {
    match get_table() {
        Some(t) => (t.set_gateway)(iface, gw),
        None => -1,
    }
}

pub fn get_ip(iface: u32) -> u32 {
    match get_table() {
        Some(t) => (t.get_ip)(iface),
        None => 0,
    }
}

pub fn get_gateway(iface: u32) -> u32 {
    match get_table() {
        Some(t) => (t.get_gateway)(iface),
        None => 0,
    }
}

pub fn get_mask(iface: u32) -> u32 {
    match get_table() {
        Some(t) => (t.get_mask)(iface),
        None => 0,
    }
}

pub fn get_dhcp_bound() -> i32 {
    match get_table() {
        Some(t) => (t.get_dhcp_bound)(),
        None => -1,
    }
}

pub fn get_dns(iface: u32) -> u32 {
    match get_table() {
        Some(t) => (t.get_dns)(iface),
        None => 0,
    }
}

pub fn get_dhcp_enabled(iface: u32) -> i32 {
    match get_table() {
        Some(t) => (t.get_dhcp_enabled)(iface),
        None => 0,
    }
}

pub fn get_lease_seconds(iface: u32) -> u32 {
    match get_table() {
        Some(t) => (t.get_lease_seconds)(iface),
        None => 0,
    }
}

pub fn get_hostname(buf: &mut [u8]) -> u32 {
    match get_table() {
        Some(t) => unsafe { (t.get_hostname)(buf.as_mut_ptr(), buf.len() as u32) },
        None => 0,
    }
}

/// Registry default computer name. The kernel reports it when `ComputerName`
/// was never stored, so it is treated as "not set" for local-name resolution
/// (#485) and for automatic hostname discovery (#487).
pub const DEFAULT_HOSTNAME: &str = "NeoDOS-PC";

// ── DNS resolution (shared resolver lives in `dns`) ──

/// Resolve a hostname to a single IPv4 address.
///
/// Compatibility wrapper around [`dns::resolve`]. New code should call the
/// resolver API directly to access the server used, all addresses and the
/// distinct [`dns::DnsError`] variants.
pub fn dns_resolve(hostname: &str) -> Option<[u8; 4]> {
    dns::resolve(hostname)
        .ok()
        .and_then(|result| result.first())
}
