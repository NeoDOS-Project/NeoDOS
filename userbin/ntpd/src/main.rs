//! ntpd — NeoDOS NTP/SNTP synchronization daemon.
//!
//! Architecture (see `docs/services/ntpd.md`):
//!
//! ```text
//!   neocfg / Registry          ntpd (this daemon)             System Clock
//!   Ntpd\Parameters   ───────► load config, resolve servers   \Global\Info\DateTime
//!                              query NTP/SNTP (UDP 123)  ───► ob_set_datetime()
//!                              publish status to Registry
//! ```
//!
//! ntpd is a persistent Ring 3 service started by the kernel Service Manager
//! (service key `Services\Ntpd`, StartType=Auto), exactly like `dhcpd`. It never
//! configures the system: it only reads the Registry and applies time. It
//! tolerates missing network/DNS/servers and retries with exponential backoff.
//!
//! Known limitations (tracked as Issues):
//! * the clock is applied with a direct step; there is no slew/drift discipline
//!   and no smoothing.
//! * backoff/interval waits use bounded `sys_sleep_ms` chunks; only the shared
//!   bounded UDP reply poll (libnet) runs between network queries.
//! * the RTC has one-second resolution, which bounds offset accuracy.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};

use libneodos::syscall::{self, DateTime, ObInfoClass, ObSetInfoClass, REG_DWORD, REG_SZ};
use libneodos::{i18n, mem, tr_id};

const APP_NAME: &str = "ntpd";
const IDS_STARTUP: u32 = i18n::key_id("ntpd.startup");
const IDS_AUTH_ENABLED: u32 = i18n::key_id("ntpd.auth.enabled");
const IDS_DISABLED: u32 = i18n::key_id("ntpd.disabled");
const IDS_NETWORK_WAITING: u32 = i18n::key_id("ntpd.network.waiting");
const IDS_ONCE_NETWORK: u32 = i18n::key_id("ntpd.once.network");
const IDS_RESOLVE_FAILED: u32 = i18n::key_id("ntpd.resolve.failed");
const IDS_QUERYING: u32 = i18n::key_id("ntpd.querying");
const IDS_COLD_START: u32 = i18n::key_id("ntpd.cold.start");
const IDS_SYNCED: u32 = i18n::key_id("ntpd.synced");
const IDS_MS_DELAY: u32 = i18n::key_id("ntpd.ms.delay");
const IDS_MS_STRATUM: u32 = i18n::key_id("ntpd.ms.stratum");
const IDS_CLOCK_SET_FAILED: u32 = i18n::key_id("ntpd.clock.set.failed");
const IDS_SYNC_FAILED: u32 = i18n::key_id("ntpd.sync.failed");
const IDS_ONCE_OK: u32 = i18n::key_id("ntpd.once.ok");
const IDS_BACKOFF: u32 = i18n::key_id("ntpd.backoff");
const IDS_BACKOFF_SUFFIX: u32 = i18n::key_id("ntpd.backoff.suffix");
const IDS_ONCE_FAILED: u32 = i18n::key_id("ntpd.once.failed");
const IDS_SHUTDOWN: u32 = i18n::key_id("ntpd.shutdown");
const IDS_ERR_TIMEOUT: u32 = i18n::key_id("ntpd.err.timeout");
const IDS_ERR_SEND: u32 = i18n::key_id("ntpd.err.send");
const IDS_ERR_AUTH_MISSING: u32 = i18n::key_id("ntpd.err.auth.missing");
const IDS_ERR_AUTH_KEY: u32 = i18n::key_id("ntpd.err.auth.key");
const IDS_ERR_AUTH_BADMAC: u32 = i18n::key_id("ntpd.err.auth.badmac");
const IDS_ERR_INVALID: u32 = i18n::key_id("ntpd.err.invalid");
const IDS_ERR_DELAY: u32 = i18n::key_id("ntpd.err.delay");
const IDS_ERR_TIME: u32 = i18n::key_id("ntpd.err.time");
const IDS_ERR_RANGE: u32 = i18n::key_id("ntpd.err.range");
const IDS_ERR_CLOCK: u32 = i18n::key_id("ntpd.err.clock");
const IDS_ERR_DNS_CONFIG: u32 = i18n::key_id("ntpd.err.dns.config");
const IDS_ERR_DNS_SERVER: u32 = i18n::key_id("ntpd.err.dns.server");
const IDS_ERR_DNS_HOSTNAME: u32 = i18n::key_id("ntpd.err.dns.hostname");
const IDS_ERR_DNS_TIMEOUT: u32 = i18n::key_id("ntpd.err.dns.timeout");
const IDS_ERR_DNS_UNREACHABLE: u32 = i18n::key_id("ntpd.err.dns.unreachable");
const IDS_ERR_DNS_NXDOMAIN: u32 = i18n::key_id("ntpd.err.dns.nxdomain");
const IDS_ERR_DNS_MALFORMED: u32 = i18n::key_id("ntpd.err.dns.malformed");
const IDS_ERR_DNS_TRUNCATED: u32 = i18n::key_id("ntpd.err.dns.truncated");
const IDS_ERR_DNS_FAILURE: u32 = i18n::key_id("ntpd.err.dns.failure");
const IDS_ERR_DNS_NOA: u32 = i18n::key_id("ntpd.err.dns.noa");
const IDS_ERR_DNS_NETWORK: u32 = i18n::key_id("ntpd.err.dns.network");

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

// ── Registry paths ──

const REG_PARAM: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Services\\Ntpd\\Parameters";
const REG_SVC: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Services\\Ntpd";
const REG_STATUS: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Services\\Ntpd\\Status";

// ── Defaults (used when the Parameters key is absent) ──

const DEFAULT_SERVER: &str = "pool.ntp.org";
const DEFAULT_INTERVAL: u32 = 3600;
const DEFAULT_TIMEOUT_MS: u32 = 3000;
const MIN_INTERVAL: u32 = 16;
const INITIAL_BACKOFF_SECS: u32 = 5;
const MAX_BACKOFF_SECS: u32 = 300;
/// Conservative TSC ticks-per-millisecond budget for the UDP receive window.
/// The exact frequency is not exposed to userland; this under-estimates on
/// typical 2–3 GHz parts, so the exchange timeout is slightly short (#283/#307).
const TICKS_PER_MS: u64 = 2_000_000;

// ── Output helpers ──

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

/// Translate an internal error string for console output.
///
/// The canonical English text is still what `publish` stores in the Registry
/// (`LastError`), so the status contract does not depend on the locale.
fn err_tr(e: &str) -> &str {
    let id = match e {
        "timeout" => IDS_ERR_TIMEOUT,
        "send failed" => IDS_ERR_SEND,
        "unauthenticated reply" => IDS_ERR_AUTH_MISSING,
        "key id mismatch" => IDS_ERR_AUTH_KEY,
        "bad MAC" => IDS_ERR_AUTH_BADMAC,
        "invalid NTP response" => IDS_ERR_INVALID,
        "unusable round-trip delay" => IDS_ERR_DELAY,
        "implausible server time" => IDS_ERR_TIME,
        "time out of representable range" => IDS_ERR_RANGE,
        "clock set denied" => IDS_ERR_CLOCK,
        "dns: no config" => IDS_ERR_DNS_CONFIG,
        "dns: no server" => IDS_ERR_DNS_SERVER,
        "dns: invalid hostname" => IDS_ERR_DNS_HOSTNAME,
        "dns: timeout" => IDS_ERR_DNS_TIMEOUT,
        "dns: server unreachable" => IDS_ERR_DNS_UNREACHABLE,
        "dns: nxdomain" => IDS_ERR_DNS_NXDOMAIN,
        "dns: malformed response" => IDS_ERR_DNS_MALFORMED,
        "dns: truncated response" => IDS_ERR_DNS_TRUNCATED,
        "dns: server failure" => IDS_ERR_DNS_FAILURE,
        "dns: no A record" => IDS_ERR_DNS_NOA,
        "dns: network unavailable" => IDS_ERR_DNS_NETWORK,
        _ => return e,
    };
    tr_id!(id)
}

fn write_u32(mut v: u32) {
    let mut buf = [0u8; 10];
    let mut i = 9;
    if v == 0 {
        write_str(b"0");
        return;
    }
    // The buffer must fit every digit the type can hold.
    while v > 0 {
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    write_str(&buf[i..=9]);
}

fn write_i64(mut v: i64) {
    if v < 0 {
        write_str(b"-");
        v = -v;
    }
    let mut buf = [0u8; 20];
    let mut i = 19;
    if v == 0 {
        write_str(b"0");
        return;
    }
    // The buffer must fit every digit the type can hold.
    while v > 0 {
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    write_str(&buf[i..=19]);
}

// Shared IPv4 formatting (#592); only the console shim.
fn write_ip(ip: [u8; 4]) {
    let mut buf = [0u8; 16];
    let n = libnet::config::format_ip(libnet::config::ip_from_octets(ip), &mut buf);
    write_str(&buf[..n]);
}

// ── Timing ──

/// Wait approximately `secs` seconds using bounded blocking sleeps.
///
/// #358: the wait stays responsive to graceful shutdown by checking between
/// short sleep slices; it returns `true` when shutdown was requested so the
/// caller can clean up and exit voluntarily. The process stays blocked between
/// checks instead of consuming a CPU with yield/spin loops.
const WAIT_SLICE_MS: u64 = 100;

fn wait_seconds(secs: u32) -> bool {
    let total_ms = (secs as u64).saturating_mul(1000);
    let started = syscall::ob_uptime_ms().ok();
    let mut fallback_remaining = total_ms;
    loop {
        if libneodos::service::shutdown_requested() {
            return true;
        }
        let now = syscall::ob_uptime_ms().ok();
        let remaining = match (started, now) {
            (Some(start), Some(now)) => total_ms.saturating_sub(now.saturating_sub(start)),
            _ => fallback_remaining,
        };
        if remaining == 0 {
            break;
        }
        let slice = remaining.min(WAIT_SLICE_MS);
        match syscall::sys_sleep_ms(slice) {
            Ok(()) => {
                // sys_sleep_ms returns Ok also on early APC alert; when the
                // monotonic clock is unavailable only then consume budget.
                if started.is_none() || now.is_none() {
                    fallback_remaining = fallback_remaining.saturating_sub(slice);
                }
            }
            Err(_) => {
                // Full deadline table: yield to let timers drain; keep the
                // requested backoff governed by the monotonic clock.
                for _ in 0..16 {
                    let _ = syscall::sys_yield();
                }
                if started.is_none() || now.is_none() {
                    fallback_remaining = fallback_remaining.saturating_sub(1);
                }
            }
        }
    }
    libneodos::service::shutdown_requested()
}

/// Finish a voluntary shutdown: publish final state and exit Ring 3.
///
/// Only resources that actually exist are released. ntpd holds no long-lived
/// handles (each operation opens and closes its own), so the cleanup is the
/// status flush plus the final `sys_exit`.
fn graceful_exit() -> ! {
    write_str(tr_id!(IDS_SHUTDOWN).as_bytes());
    publish("Stopped", "", 0, 0, 0, 0, "", 0);
    syscall::sys_exit(0);
}

// ── Clock ──

/// Read the current system time as nanoseconds since the Unix epoch.
fn rtc_now_ns() -> Option<i128> {
    let fd = syscall::sys_ob_open("\\Global\\Info\\DateTime", 1).ok()?;
    let mut dt = DateTime {
        second: 0, minute: 0, hour: 0,
        day: 0, month: 0, year: 0, valid: 0,
    };
    let sz = core::mem::size_of::<DateTime>();
    let buf = unsafe { core::slice::from_raw_parts_mut(&mut dt as *mut DateTime as *mut u8, sz) };
    let n = syscall::sys_ob_query_info(fd, ObInfoClass::DateTime, buf);
    let _ = syscall::sys_close(fd);
    if n.ok()? < sz || dt.valid == 0 {
        return None;
    }
    let utc = libntp::UtcDateTime {
        second: dt.second, minute: dt.minute, hour: dt.hour,
        day: dt.day, month: dt.month, year: dt.year,
    };
    Some(libntp::utc_to_unix_secs(&utc) as i128 * 1_000_000_000)
}

/// Apply an absolute UTC time (Unix seconds) to the system clock.
fn apply_time(secs: i64) -> Result<(), &'static str> {
    let utc = libntp::unix_secs_to_utc(secs).ok_or("time out of representable range")?;
    let dt = DateTime {
        second: utc.second, minute: utc.minute, hour: utc.hour,
        day: utc.day, month: utc.month, year: utc.year, valid: 1,
    };
    syscall::ob_set_datetime(&dt).map_err(|_| "clock set denied")
}

// ── Registry helpers ──

fn read_reg_dword(fd: u8, name: &str) -> Option<u32> {
    let mut buf = [0u8; 12];
    let total = syscall::sys_cm_query_value(fd, name, &mut buf).ok()?;
    if total < 12 {
        return None;
    }
    let value_type = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if value_type != REG_DWORD {
        return None;
    }
    Some(u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]))
}

fn read_reg_string(fd: u8, name: &str) -> Option<String> {
    let mut buf = [0u8; 256];
    let total = syscall::sys_cm_query_value(fd, name, &mut buf).ok()?;
    if total < 8 {
        return None;
    }
    let data_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let available = total.saturating_sub(8).min(buf.len() - 8);
    let data_len = data_len.min(available);
    let data = &buf[8..8 + data_len];
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    core::str::from_utf8(&data[..end]).ok().map(String::from)
}

fn write_reg_dword(fd: u8, name: &str, val: u32) {
    let _ = syscall::sys_cm_set_value(fd, name, REG_DWORD, &val.to_le_bytes());
}

fn write_reg_string(fd: u8, name: &str, val: &str) {
    let _ = syscall::sys_cm_set_value(fd, name, REG_SZ, val.as_bytes());
}

// ── Configuration ──

struct NtpConfig {
    enabled: bool,
    servers: Vec<String>,
    interval: u32,
    timeout_ms: u32,
    /// RFC 5905 symmetric-key authentication: key id + pre-shared key (empty =
    /// unauthenticated).
    key_id: u32,
    key: Vec<u8>,
}

fn load_config() -> NtpConfig {
    let mut cfg = NtpConfig {
        enabled: true,
        servers: alloc::vec![String::from(DEFAULT_SERVER)],
        interval: DEFAULT_INTERVAL,
        timeout_ms: DEFAULT_TIMEOUT_MS,
        key_id: 0,
        key: Vec::new(),
    };

    if let Ok(fd) = syscall::sys_cm_open_key(REG_PARAM) {
        if let Some(v) = read_reg_dword(fd, "Enabled") {
            cfg.enabled = v != 0;
        }
        if let Some(s) = read_reg_string(fd, "Servers") {
            let servers = libntp::parse_servers_owned(&s);
            if !servers.is_empty() {
                cfg.servers = servers;
            }
        }
        if let Some(v) = read_reg_dword(fd, "Interval") {
            cfg.interval = v.max(MIN_INTERVAL);
        }
        if let Some(v) = read_reg_dword(fd, "Timeout") {
            cfg.timeout_ms = v.max(100);
        }
        // RFC 5905 symmetric-key authentication (#361). `Key` is hex; `Mac=off`
        // disables it even when a key is present.
        if let Some(v) = read_reg_dword(fd, "KeyId") {
            cfg.key_id = v;
        }
        if let Some(s) = read_reg_string(fd, "Key") {
            if let Some(k) = libntp::parse_key_hex(&s) {
                cfg.key = k;
            }
        }
        if let Some(m) = read_reg_string(fd, "Mac") {
            if m.eq_ignore_ascii_case("off") {
                cfg.key.clear();
            }
        }
        let _ = syscall::sys_close(fd);
    }

    cfg
}

// ── Status ──

/// Open the `\Status` subkey, creating it on first use.
fn status_key() -> Option<u8> {
    if let Ok(fd) = syscall::sys_cm_open_key(REG_STATUS) {
        return Some(fd);
    }
    let svc = syscall::sys_cm_open_key(REG_SVC).ok()?;
    let _ = syscall::sys_ob_set_info(svc, ObSetInfoClass::RegistryCreateKey, b"Status\0");
    let _ = syscall::sys_close(svc);
    syscall::sys_cm_open_key(REG_STATUS).ok()
}

#[allow(clippy::too_many_arguments)]
fn publish(
    state: &str,
    server: &str,
    offset_ms: i64,
    delay_ms: i64,
    stratum: u8,
    last_sync: i64,
    last_error: &str,
    sync_count: u32,
) {
    let Some(fd) = status_key() else { return };
    write_reg_string(fd, "State", state);
    write_reg_string(fd, "Server", server);
    write_reg_dword(fd, "OffsetMs", offset_ms as i32 as u32);
    write_reg_dword(fd, "DelayMs", delay_ms.max(0) as u32);
    write_reg_dword(fd, "Stratum", stratum as u32);
    write_reg_dword(fd, "LastSync", last_sync.max(0) as u32);
    write_reg_string(fd, "LastError", last_error);
    write_reg_dword(fd, "SyncCount", sync_count);
    let _ = syscall::sys_cm_flush_key(fd);
    let _ = syscall::sys_close(fd);
}

// ── Server resolution ──

fn dns_err_str(e: libnet::dns::DnsError) -> &'static str {
    use libnet::dns::DnsError::*;
    match e {
        NoConfig => "dns: no config",
        NoServer => "dns: no server",
        InvalidHostname => "dns: invalid hostname",
        Timeout => "dns: timeout",
        ServerUnreachable => "dns: server unreachable",
        NxDomain => "dns: nxdomain",
        MalformedResponse => "dns: malformed response",
        Truncated => "dns: truncated response",
        ServerFailure => "dns: server failure",
        NoARecord => "dns: no A record",
        Network => "dns: network unavailable",
    }
}

fn resolve_server(name: &str) -> Result<[u8; 4], &'static str> {
    if let Some(ip) = libnet::dns::parse_dotted_ip(name) {
        return Ok(ip);
    }
    match libnet::dns::resolve(name) {
        Ok(r) => r.first().ok_or("dns: no A record"),
        Err(e) => Err(dns_err_str(e)),
    }
}

// ── NTP exchange ──

struct SyncResult {
    offset_ns: i128,
    delay_ns: i128,
    stratum: u8,
    server: [u8; 4],
    /// Corrected absolute UTC time (Unix seconds).
    unix_secs: i64,
    /// The local RTC was unset, so this is a cold step from the server time.
    cold: bool,
}

fn ntp_sync(ip: [u8; 4], timeout_ms: u32, key_id: u32, key: &[u8]) -> Result<SyncResult, &'static str> {
    let authed = !key.is_empty();
    // A transient RTC read failure used to become `t1 = 0` and, paired with a
    // successful read at `t4`, produced a ~56-year "delay" and a bogus step to
    // 2055. `clock_step` decides how to use the two readings.
    let local_before = rtc_now_ns();
    let t1 = local_before.unwrap_or(0);
    let t1_secs = (t1 / 1_000_000_000) as i64;
    let ntp_ts = libntp::unix_secs_to_ntp(t1_secs);

    // Request: plain 48 bytes, or header + key id + MD5 MAC (#361).
    let mut request = [0u8; libntp::NTP_AUTH_PACKET_SIZE];
    let req_len = if authed {
        let pkt = libntp::build_request_authed(ntp_ts, key_id);
        request.copy_from_slice(&pkt);
        libntp::sign_request_md5(&mut request, key);
        libntp::NTP_AUTH_PACKET_SIZE
    } else {
        request[..libntp::NTP_PACKET_SIZE].copy_from_slice(&libntp::build_request(ntp_ts));
        libntp::NTP_PACKET_SIZE
    };

    // Shared UDP exchange (#593): create → bind → connect → send with ARP retry
    // → timed receive → close.
    let mut buf = [0u8; libntp::NTP_AUTH_PACKET_SIZE];
    let budget = timeout_ms as u64 * TICKS_PER_MS;
    let received = match libnet::udp::exchange(
        u32::from_be_bytes(ip),
        libntp::NTP_PORT,
        &request[..req_len],
        &mut buf,
        budget,
    ) {
        Ok(n) => n,
        Err(libnet::udp::UdpError::Timeout) => return Err("timeout"),
        Err(_) => return Err("send failed"),
    };

    let reply = if authed {
        libntp::parse_reply_authed(&buf[..received], ntp_ts, key_id, key).map_err(|e| match e {
            libntp::NtpError::AuthMissing => "unauthenticated reply",
            libntp::NtpError::AuthKeyMismatch => "key id mismatch",
            libntp::NtpError::AuthFailed => "bad MAC",
            _ => "invalid NTP response",
        })?
    } else {
        libntp::parse_reply(&buf[..received], ntp_ts).map_err(|_| "invalid NTP response")?
    };
    let t2 = libntp::ntp_to_unix_ns(reply.receive_ts);
    let t3 = libntp::ntp_to_unix_ns(reply.transmit_ts);
    let local_after = rtc_now_ns();
    let step = libntp::clock_step(local_before, t2, t3, local_after).map_err(|e| match e {
        libntp::StepError::ImplausibleDelay => "unusable round-trip delay",
        libntp::StepError::ImplausibleTime => "implausible server time",
    })?;

    Ok(SyncResult {
        offset_ns: step.offset_ns,
        delay_ns: step.delay_ns,
        stratum: reply.stratum,
        server: ip,
        unix_secs: step.unix_secs,
        cold: step.cold,
    })
}

// ── Main ──

/// Whether the network is usable for an NTP exchange.
///
/// An applied, non-zero interface IP is the readiness signal: it means the
/// stack has a source address and a route. `link_up` is intentionally *not*
/// required — some virtual NICs (e.g. QEMU SLiRP) report link-down while the
/// interface is fully usable, and a genuinely dead link simply makes the
/// exchange fail and fall into backoff.
fn network_ready() -> bool {
    let mut iface = libnet::NetIfaceInfo {
        nic_id: 0,
        mac: [0u8; 6],
        ip: [0u8; 4],
        link_up: 0,
        vendor_id: 0,
        device_id: 0,
        name: [0u8; 16],
        description: [0u8; 48],
    };
    libnet::iface_info(0, &mut iface) == 0 && iface.ip != [0u8; 4]
}

/// True when invoked as `ntpd once` / `-q` / `--once` (one-shot, `ntpdate` role).
fn arg_once() -> bool {
    let a = libneodos::args::read_args();
    for w in a.split(|&b| b == b' ' || b == b'\t' || b == b'\0' || b == b'\r' || b == b'\n') {
        if w.eq_ignore_ascii_case(b"once") || libntargs::eq_switch(w, b"/ONCE") {
            return true;
        }
    }
    false
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("ntpd");
    let _ = i18n::i18n_load(APP_NAME);
    write_str(tr_id!(IDS_STARTUP).as_bytes());

    // `ntpd once` (or `-q`): synchronize a single time and exit — the `ntpdate`
    // role. Without it the daemon runs the periodic loop.
    let once = arg_once();

    let cfg = load_config();
    if !cfg.key.is_empty() {
        write_str(tr_id!(IDS_AUTH_ENABLED).as_bytes());
        write_u32(cfg.key_id);
        write_str(b")\r\n");
    }
    if !cfg.enabled {
        write_str(tr_id!(IDS_DISABLED).as_bytes());
        if once {
            syscall::sys_exit(1);
        }
        publish("Disabled", "", 0, 0, 0, 0, "", 0);
        loop {
            // #358: observe graceful shutdown even while idling.
            if libneodos::service::shutdown_requested() {
                graceful_exit();
            }
            if syscall::sys_sleep_ms(WAIT_SLICE_MS).is_err() {
                // Full deadline table: yield and retry, then re-check shutdown.
                for _ in 0..16 {
                    let _ = syscall::sys_yield();
                }
            }
        }
    }

    let mut backoff = INITIAL_BACKOFF_SECS;
    let mut sync_count: u32 = 0;

    loop {
        if !network_ready() {
            write_str(tr_id!(IDS_NETWORK_WAITING).as_bytes());
            if once {
                write_str(tr_id!(IDS_ONCE_NETWORK).as_bytes());
                syscall::sys_exit(1);
            }
            publish("WaitingNetwork", "", 0, 0, 0, 0, "network unavailable", sync_count);
            if wait_seconds(backoff) {
                graceful_exit();
            }
            backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
            continue;
        }

        let mut synced = false;
        for server in &cfg.servers {
            let ip = match resolve_server(server) {
                Ok(ip) => ip,
                Err(e) => {
                    write_str(tr_id!(IDS_RESOLVE_FAILED).as_bytes());
                    write_str(err_tr(e).as_bytes());
                    write_str(b"\r\n");
                    publish("Error", server, 0, 0, 0, 0, e, sync_count);
                    continue;
                }
            };

            write_str(tr_id!(IDS_QUERYING).as_bytes());
            write_str(server.as_bytes());
            write_str(b" (");
            write_ip(ip);
            write_str(b")\r\n");

            match ntp_sync(ip, cfg.timeout_ms, cfg.key_id, &cfg.key) {
                Ok(r) => {
                    let offset_ms = (r.offset_ns / 1_000_000) as i64;
                    let delay_ms = (r.delay_ns / 1_000_000) as i64;
                    match apply_time(r.unix_secs) {
                        Ok(()) => {
                            sync_count += 1;
                            if r.cold {
                                // No offset is measurable against an unset RTC.
                                write_str(tr_id!(IDS_COLD_START).as_bytes());
                                write_u32(r.unix_secs.max(0) as u32);
                                write_str(b" stratum=");
                            } else {
                                write_str(tr_id!(IDS_SYNCED).as_bytes());
                                write_i64(offset_ms);
                                write_str(tr_id!(IDS_MS_DELAY).as_bytes());
                                write_i64(delay_ms);
                                write_str(tr_id!(IDS_MS_STRATUM).as_bytes());
                            }
                            write_u32(r.stratum as u32);
                            write_str(b"\r\n");
                            publish("Synced", server, offset_ms, delay_ms, r.stratum,
                                    r.unix_secs, "", sync_count);
                            let _ = r.server;
                            synced = true;
                            break;
                        }
                        Err(e) => {
                            write_str(tr_id!(IDS_CLOCK_SET_FAILED).as_bytes());
                            write_str(err_tr(e).as_bytes());
                            write_str(b"\r\n");
                            publish("Error", server, offset_ms, delay_ms, r.stratum,
                                    r.unix_secs, e, sync_count);
                        }
                    }
                }
                Err(e) => {
                    write_str(tr_id!(IDS_SYNC_FAILED).as_bytes());
                    write_str(err_tr(e).as_bytes());
                    write_str(b"\r\n");
                    publish("Error", server, 0, 0, 0, 0, e, sync_count);
                }
            }
        }

        if synced {
            backoff = INITIAL_BACKOFF_SECS;
            if once {
                write_str(tr_id!(IDS_ONCE_OK).as_bytes());
                syscall::sys_exit(0);
            }
            if wait_seconds(cfg.interval) {
                graceful_exit();
            }
        } else {
            write_str(tr_id!(IDS_BACKOFF).as_bytes());
            write_u32(backoff);
            write_str(tr_id!(IDS_BACKOFF_SUFFIX).as_bytes());
            if once {
                write_str(tr_id!(IDS_ONCE_FAILED).as_bytes());
                syscall::sys_exit(1);
            }
            if wait_seconds(backoff) {
                graceful_exit();
            }
            backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
        }
    }
}
