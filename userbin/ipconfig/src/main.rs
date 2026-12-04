#![no_std]
#![no_main]

//! `ipconfig` — read-only network interface state / diagnostics.
//!
//! Reads the Registry-backed configuration through the shared `libnet::config`
//! backend (#363) and the runtime NIC state through `net.nxl`. It never writes
//! configuration: that is `netcfg`/`neocfg` (and the `NetApplier` service).

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use libneodos::i18n;
use libneodos::syscall;
use libneodos::tr_id;
use libnet::config::{self, NetConfig};

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = libneodos::mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

const APP_NAME: &str = "ipconfig";
const IDS_HEADER: u32 = libneodos::i18n::key_id("ipconfig.header");
const IDS_HOSTNAME: u32 = libneodos::i18n::key_id("ipconfig.hostname");
const IDS_ETHERNET: u32 = libneodos::i18n::key_id("ipconfig.ethernet");
const IDS_DESCRIPTION: u32 = libneodos::i18n::key_id("ipconfig.description");
const IDS_DRIVER: u32 = libneodos::i18n::key_id("ipconfig.driver");
const IDS_PCI_DEVICE: u32 = libneodos::i18n::key_id("ipconfig.pci.device");
const IDS_LINK_STATUS: u32 = libneodos::i18n::key_id("ipconfig.link.status");
const IDS_MAC: u32 = libneodos::i18n::key_id("ipconfig.mac");
const IDS_IPV4: u32 = libneodos::i18n::key_id("ipconfig.ipv4");
const IDS_SUBNET_MASK: u32 = libneodos::i18n::key_id("ipconfig.subnet.mask");
const IDS_GATEWAY: u32 = libneodos::i18n::key_id("ipconfig.gateway");
const IDS_DNS: u32 = libneodos::i18n::key_id("ipconfig.dns");
const IDS_DHCP_ENABLED: u32 = libneodos::i18n::key_id("ipconfig.dhcp.enabled");
const IDS_CONFIG_SOURCE: u32 = libneodos::i18n::key_id("ipconfig.config.source");
const IDS_LEASE_TIME: u32 = libneodos::i18n::key_id("ipconfig.lease.time");
const IDS_UP: u32 = libneodos::i18n::key_id("ipconfig.up");
const IDS_DOWN: u32 = libneodos::i18n::key_id("ipconfig.down");
const IDS_DHCP: u32 = libneodos::i18n::key_id("ipconfig.dhcp");
const IDS_STATIC: u32 = libneodos::i18n::key_id("ipconfig.static");
const IDS_NONE: u32 = libneodos::i18n::key_id("ipconfig.none");
const IDS_YES: u32 = libneodos::i18n::key_id("ipconfig.yes");
const IDS_NO: u32 = libneodos::i18n::key_id("ipconfig.no");
const IDS_ERR_NXL: u32 = libneodos::i18n::key_id("ipconfig.err.nxl");
const IDS_NO_IFACES: u32 = libneodos::i18n::key_id("ipconfig.no.ifaces");
const IDS_STATS_RX: u32 = libneodos::i18n::key_id("ipconfig.stats.rx");
const IDS_STATS_TX: u32 = libneodos::i18n::key_id("ipconfig.stats.tx");
const IDS_STATS_RX_BYTES: u32 = libneodos::i18n::key_id("ipconfig.stats.rx.bytes");
const IDS_STATS_TX_BYTES: u32 = libneodos::i18n::key_id("ipconfig.stats.tx.bytes");
const IDS_LOOPBACK: u32 = libneodos::i18n::key_id("ipconfig.loopback");
const IDS_DHCP_SERVER: u32 = libneodos::i18n::key_id("ipconfig.dhcp.server");
const IDS_AUTOCONFIG: u32 = libneodos::i18n::key_id("ipconfig.autoconfig");
const IDS_LEASE_OBTAINED: u32 = libneodos::i18n::key_id("ipconfig.lease.obtained");
const IDS_LEASE_EXPIRES: u32 = libneodos::i18n::key_id("ipconfig.lease.expires");
const IDS_DOMAIN: u32 = libneodos::i18n::key_id("ipconfig.domain");
const IDS_RENEW: u32 = libneodos::i18n::key_id("ipconfig.renew");
const IDS_REBIND: u32 = libneodos::i18n::key_id("ipconfig.rebind");
const IDS_USAGE: u32 = libneodos::i18n::key_id("ipconfig.usage");
const IDS_USAGE_OPTS: u32 = libneodos::i18n::key_id("ipconfig.usage.opts");
const IDS_MISMATCH: u32 = libneodos::i18n::key_id("ipconfig.mismatch");
const IDS_GW_WARN: u32 = libneodos::i18n::key_id("ipconfig.gw.warn");
const IDS_LEASE_EXPIRED: u32 = libneodos::i18n::key_id("ipconfig.lease.expired");

/// Sentinel nic_id of the loopback `NicInfo` entry (see
/// `net::loopback::LOOPBACK_NIC_ID`). Never a real `NicRegistry` slot.
const LOOPBACK_NIC_ID: u32 = 0xFFFF_FFFF;

/// Fixed 255.0.0.0 as big-endian u32 for `config::format_ip`.
const LOOPBACK_MASK_BE: u32 = 0xFF00_0000;

fn write_str(s: &[u8]) { let _ = syscall::sys_write(1, s); }

fn write_label(id: u32) { write_str(tr_id!(id).as_bytes()); }

fn fmt_u32(v: u32, buf: &mut [u8]) -> usize {
    if v == 0 { buf[0] = b'0'; return 1; }
    let mut tmp = [0u8; 12];
    let mut i = 12;
    let mut n = v;
    while n > 0 { i -= 1; tmp[i] = b'0' + (n % 10) as u8; n /= 10; }
    let len = 12 - i;
    buf[..len].copy_from_slice(&tmp[i..12]);
    len
}

fn write_ip_label(id: u32, ip: u32) {
    write_label(id);
    let mut b = [0u8; 16];
    let n = config::format_ip(ip, &mut b);
    write_str(&b[..n]);
    write_str(b"\r\n");
}

fn write_val_label(id: u32, val: u32, suffix: &[u8]) {
    write_label(id);
    let mut b = [0u8; 16];
    let n = fmt_u32(val, &mut b);
    write_str(&b[..n]);
    if suffix.len() > 0 { write_str(suffix); }
    write_str(b"\r\n");
}

fn fmt_hex16(v: u16, buf: &mut [u8]) -> usize {
    fn hex(b: u8) -> u8 { b"0123456789ABCDEF"[b as usize] }
    buf[0] = hex((v >> 12) as u8 & 0xF);
    buf[1] = hex((v >> 8) as u8 & 0xF);
    buf[2] = hex((v >> 4) as u8 & 0xF);
    buf[3] = hex(v as u8 & 0xF);
    4
}

fn write_mac(mac: &[u8; 6]) {
    for (i, &b) in mac.iter().enumerate() {
        let h = b"0123456789ABCDEF"[((b >> 4) & 0xF) as usize];
        let l = b"0123456789ABCDEF"[(b & 0xF) as usize];
        write_str(&[h, l]);
        if i < 5 { write_str(b":"); }
    }
    write_str(b"\r\n");
}

fn write_u64(mut v: u64) {
    if v == 0 { write_str(b"0"); return; }
    let mut tmp = [0u8; 20];
    let mut i = 20;
    while v > 0 { i -= 1; tmp[i] = b'0' + (v % 10) as u8; v /= 10; }
    write_str(&tmp[i..20]);
}

fn write_stat_line(id: u32, val: u64, suffix: &[u8]) {
    write_label(id);
    write_u64(val);
    if suffix.len() > 0 { write_str(suffix); }
    write_str(b"\r\n");
}

fn print_stats(idx: u32) {
    let mut st = libnet::NetIfaceStats {
        rx_packets: 0, tx_packets: 0, rx_bytes: 0, tx_bytes: 0,
        rx_errors: 0, tx_errors: 0,
    };
    if libnet::iface_stats(idx, &mut st) != 0 { return; }
    write_stat_line(IDS_STATS_RX, st.rx_packets, b" packets");
    write_stat_line(IDS_STATS_TX, st.tx_packets, b" packets");
    write_stat_line(IDS_STATS_RX_BYTES, st.rx_bytes, b" bytes");
    write_stat_line(IDS_STATS_TX_BYTES, st.tx_bytes, b" bytes");
    write_str(b"\r\n");
}

fn write_padded_str(buf: &[u8]) {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    if end > 0 { write_str(&buf[..end]); }
}

fn write_ip_text(ip: u32) {
    let mut b = [0u8; 16];
    let n = config::format_ip(ip, &mut b);
    write_str(&b[..n]);
}

fn print_usage() {
    write_str(b"\r\n");
    write_label(IDS_USAGE);
    write_str(b"\r\n");
    write_label(IDS_USAGE_OPTS);
    write_str(b"\r\n");
}

fn print_compact(info: &libnet::NetIfaceInfo, cfg: &config::NetConfig) {
    if info.nic_id == LOOPBACK_NIC_ID {
        write_label(IDS_LOOPBACK);
    } else {
        write_label(IDS_ETHERNET);
        write_str(b" ");
        let mut ib = [0u8; 4];
        let il = fmt_u32(info.nic_id, &mut ib);
        write_str(&ib[..il]);
    }
    write_str(b": ");
    write_ip_text(u32::from_be_bytes(info.ip));
    write_str(b"/");
    let mask = if info.nic_id == LOOPBACK_NIC_ID {
        LOOPBACK_MASK_BE
    } else if cfg.mask != 0 {
        cfg.mask
    } else {
        config::DEFAULT_MASK
    };
    match config::mask_to_prefix(mask) {
        Some(prefix) => {
            let mut pb = [0u8; 3];
            let n = fmt_u32(prefix as u32, &mut pb);
            write_str(&pb[..n]);
        }
        None => write_ip_text(mask),
    }
    if info.nic_id != LOOPBACK_NIC_ID && cfg.gateway != 0 {
        write_str(b" gw ");
        write_ip_text(cfg.gateway);
    }
    write_str(b"\r\n");
}

/// Write Unix seconds as `DD/MM/YYYY HH:MM:SS` (UTC).
fn write_datetime(secs: u32) {
    let Some(dt) = libntp::unix_secs_to_utc(secs as i64) else { return };
    let mut buf = [0u8; 24];
    let n = libntp::format_datetime(&dt, &mut buf);
    write_str(&buf[..n]);
    write_str(b"\r\n");
}

fn print_iface(iface_idx: u32, info: &libnet::NetIfaceInfo, cfg: &NetConfig, has_cfg: bool) {
    let _ = iface_idx;
    write_str(b"\r\n");
    write_label(IDS_ETHERNET);
    write_str(b" ");
    let mut ib = [0u8; 4];
    let il = fmt_u32(info.nic_id, &mut ib);
    write_str(&ib[..il]);
    write_str(b":\r\n\r\n");

    write_label(IDS_DESCRIPTION);
    write_padded_str(&info.description);
    write_str(b"\r\n");

    write_label(IDS_DRIVER);
    write_padded_str(&info.name);
    write_str(b"\r\n");

    write_label(IDS_PCI_DEVICE);
    let mut hb = [0u8; 10];
    let hl = fmt_hex16(info.vendor_id, &mut hb);
    write_str(&hb[..hl]);
    write_str(b":");
    let hl = fmt_hex16(info.device_id, &mut hb);
    write_str(&hb[..hl]);
    write_str(b"\r\n");

    write_label(IDS_LINK_STATUS);
    if info.link_up != 0 { write_label(IDS_UP); } else { write_label(IDS_DOWN); }
    write_str(b"\r\n\r\n");

    let ip_u32 = u32::from_be_bytes(info.ip);
    let mask = cfg.mask;
    let gw = cfg.gateway;
    let dns1 = cfg.dns[0];
    let dns2 = cfg.dns[1];
    let dns3 = cfg.dns[2];

    write_label(IDS_MAC);
    write_mac(&info.mac);

    write_ip_label(IDS_IPV4, ip_u32);
    write_ip_label(IDS_SUBNET_MASK, if mask != 0 { mask } else { config::DEFAULT_MASK });
    write_ip_label(IDS_GATEWAY, gw);
    if cfg.dhcp_server != 0 { write_ip_label(IDS_DHCP_SERVER, cfg.dhcp_server); }
    write_ip_label(IDS_DNS, dns1);
    write_ip_label(IDS_DNS, dns2);
    write_ip_label(IDS_DNS, dns3);

    // Registry-vs-runtime divergence (Registry `cfg` vs NIC `info`).
    let nic_ip = u32::from_be_bytes(info.ip);
    if cfg.ip != 0 && nic_ip != 0 && cfg.ip != nic_ip {
        write_label(IDS_MISMATCH);
        write_str(b"Registry: ");
        write_ip_text(cfg.ip);
        write_str(b" / NIC: ");
        write_ip_text(nic_ip);
        write_str(b"\r\n");
    }
    if gw != 0 && ip_u32 != 0 && !cfg.gateway_on_subnet() {
        write_label(IDS_GW_WARN);
        write_str(b"\r\n");
    }
    write_str(b"\r\n");

    write_label(IDS_DHCP_ENABLED);
    if cfg.dhcp_enabled { write_label(IDS_YES); } else { write_label(IDS_NO); }
    write_str(b"\r\n");

    write_label(IDS_CONFIG_SOURCE);
    if !has_cfg { write_label(IDS_NONE); }
    else if config::is_apipa(ip_u32) { write_label(IDS_AUTOCONFIG); }
    else if cfg.dhcp_bound { write_label(IDS_DHCP); }
    else if ip_u32 != 0 { write_label(IDS_STATIC); }
    else { write_label(IDS_NONE); }
    write_str(b"\r\n");

    if cfg.lease_obtained != 0 {
        write_label(IDS_LEASE_OBTAINED);
        write_datetime(cfg.lease_obtained);
        if cfg.lease_time > 0 {
            let exp = cfg.lease_obtained.saturating_add(cfg.lease_time);
            let now = config::now_unix();
            if now != 0 && exp < now {
                write_label(IDS_LEASE_EXPIRED);
            } else {
                write_label(IDS_LEASE_EXPIRES);
            }
            write_datetime(exp);
        }
        if cfg.t1_renew != 0 {
            write_label(IDS_RENEW);
            write_datetime(cfg.lease_obtained.saturating_add(cfg.t1_renew));
        }
        if cfg.t2_rebind != 0 {
            write_label(IDS_REBIND);
            write_datetime(cfg.lease_obtained.saturating_add(cfg.t2_rebind));
        }
    }
    let dlen = config::domain_len(&cfg.domain);
    if dlen > 0 {
        write_label(IDS_DOMAIN);
        write_str(&cfg.domain[..dlen]);
        write_str(b"\r\n");
    }

    if cfg.dhcp_bound {
        let lease = cfg.lease_time;
        if lease > 0 {
            write_val_label(IDS_LEASE_TIME, lease, b" s");
        }
    }

    write_str(b"\r\n");
}

fn print_loopback(info: &libnet::NetIfaceInfo) {
    write_str(b"\r\n");
    write_label(IDS_LOOPBACK);
    write_str(b":\r\n\r\n");

    write_label(IDS_DESCRIPTION);
    write_padded_str(&info.description);
    write_str(b"\r\n");

    write_label(IDS_LINK_STATUS);
    write_label(IDS_UP);
    write_str(b"\r\n\r\n");

    write_label(IDS_MAC);
    write_mac(&info.mac);

    let ip_u32 = u32::from_be_bytes(info.ip);
    write_ip_label(IDS_IPV4, ip_u32);
    write_ip_label(IDS_SUBNET_MASK, LOOPBACK_MASK_BE);
    write_str(b"\r\n");
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("ipconfig");
    let _ = i18n::i18n_load(APP_NAME);

    write_str(b"\r\n");
    write_label(IDS_HEADER);
    write_str(b"\r\n\r\n");

    let raw = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw);
    let arg_str = core::str::from_utf8(args).unwrap_or("");
    let first = arg_str.split_ascii_whitespace().next().unwrap_or("");
    let cmd = first.strip_prefix('/').unwrap_or(first);
    let mode_all = if cmd.is_empty() {
        false
    } else if cmd.eq_ignore_ascii_case("ALL") {
        true
    } else {
        // "/?", "help" and anything unknown print usage (exit 0).
        print_usage();
        syscall::sys_exit(0);
    };

    write_label(IDS_HOSTNAME);
    let mut hn_buf = [0u8; 64];
    match syscall::sys_get_hostname(&mut hn_buf) {
        Ok(n) if n > 0 => {
            let end = hn_buf.iter().position(|&b| b == 0).unwrap_or(n);
            write_str(&hn_buf[..end]);
        }
        _ => {
            write_str(b"NeoDOS-PC");
        }
    }
    write_str(b"\r\n\r\n");

    let count = libnet::iface_count();
    if count == 0 {
        write_label(IDS_NO_IFACES);
        write_str(b"\r\n");
        syscall::sys_exit(0);
    }

    for i in 0..count {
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
        if libnet::iface_info(i, &mut info) != 0 {
            continue;
        }
        // Per-interface Registry config (loopback has no key: defaults).
        let loaded = config::load(i);
        let has_cfg = loaded.is_some();
        let cfg = loaded.unwrap_or_default();
        if mode_all {
            if info.nic_id == LOOPBACK_NIC_ID {
                print_loopback(&info);
            } else {
                print_iface(i, &info, &cfg, has_cfg);
            }
            print_stats(i);
        } else {
            print_compact(&info, &cfg);
        }
    }

    syscall::sys_exit(0);
}
