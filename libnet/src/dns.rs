//! Userland DNS resolver.
//!
//! The wire format and resolver core live in the shared `libdns` crate. This
//! module adds what is specific to the userland environment:
//!
//! * the UDP socket transport (`net.nxl`, via `NetTransport`),
//! * DNS server configuration read from the Registry (`DnsServer`, `DnsServer2`,
//!   `DnsServer3`),
//! * a small bounded answer cache.
//!
//! `nslookup` and `ping` both resolve names through this API; no tool implements
//! its own DNS client. See `docs/networking/userland.md`.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use libdns::{is_local_name, is_localhost, is_unspecified, validate_hostname};
use libneodos::registry::RegistryKey;
use libneodos::syscall;
use libdns::AnswerCache;
use libnet_config::{build_interface_path, VALUE_DNS1, VALUE_DNS2, VALUE_DNS3};

pub use libdns::{
    build_query, decode_name, encode_name, parse_dotted_ip, parse_response, parse_response_for,
    query_server,
    query_server_with_retries, resolve_with_servers, DnsAnswer, DnsError, DnsTransport,
    DNS_CLASS_IN, DNS_MAX_CNAME_HOPS, DNS_PORT, DNS_TYPE_A, DNS_TYPE_CNAME,
};

/// Maximum number of configured DNS servers consulted (server 1..N).
pub const DNS_MAX_SERVERS: usize = 3;
/// Bounded resolver cache entries.
pub const DNS_CACHE_SIZE: usize = 16;
/// Longest TTL kept in the cache, in seconds.
pub const DNS_CACHE_MAX_TTL_S: u32 = libdns::DEFAULT_MAX_TTL_S;
/// Extra retries per server (total attempts = DNS_MAX_RETRIES + 1).
pub const DNS_MAX_RETRIES: usize = 1;
/// How many `socket_recv` + `sys_yield` polls before a server times out.
pub const DNS_RECV_POLLS: usize = 200;
/// RDTSC budget for waiting for a DNS reply (roughly 0.7–2 s depending on TSC).
pub const DNS_RECV_TICKS: u64 = 2_000_000_000;
/// Safety cap on the receive wait loop iterations (shared; #593).
pub const DNS_RECV_MAX_SPINS: u32 = crate::udp::RECV_MAX_SPINS;
/// How many times to retry the UDP send while waiting for ARP resolution
/// (shared; #593).
pub const DNS_SEND_ATTEMPTS: usize = crate::udp::SEND_ATTEMPTS;

/// Registry value names holding DNS servers, in preference order (canonical
/// names from the `libnet-config` contract; `0.0.0.0` = unset).
const DNS_VALUE_NAMES: [&str; DNS_MAX_SERVERS] = [VALUE_DNS1, VALUE_DNS2, VALUE_DNS3];

// ── Result ──

/// A successful resolution.
#[derive(Debug, Clone)]
pub struct DnsResult {
    /// The DNS server that produced the answer. `[0, 0, 0, 0]` means the answer
    /// was synthesized locally (e.g. `localhost`) and no server was queried.
    pub server: [u8; 4],
    /// All A records for the resolved name, in response order.
    pub addresses: Vec<[u8; 4]>,
    /// Smallest TTL among the returned A records (seconds; 0 if unknown).
    pub ttl: u32,
}

impl DnsResult {
    pub fn first(&self) -> Option<[u8; 4]> {
        self.addresses.first().copied()
    }
}

// ── Transport ──

/// UDP transport backed by the kernel sockets exposed through `net.nxl`.
pub struct NetTransport;

impl DnsTransport for NetTransport {
    fn exchange(
        &mut self,
        server: [u8; 4],
        query: &[u8],
        resp: &mut [u8],
    ) -> Result<usize, DnsError> {
        use crate::udp::UdpError;
        // Shared UDP exchange (#593): create → bind → connect → send with ARP
        // retry → timed receive → close.
        match crate::udp::exchange(
            u32::from_be_bytes(server),
            DNS_PORT,
            query,
            resp,
            DNS_RECV_TICKS,
        ) {
            Ok(n) => Ok(n),
            Err(UdpError::Create) => Err(DnsError::Network),
            Err(UdpError::Timeout) => Err(DnsError::Timeout),
            Err(_) => Err(DnsError::ServerUnreachable),
        }
    }

    fn next_query_id(&mut self) -> u16 {
        let mut bytes = [0u8; 2];
        if syscall::ob_random(&mut bytes).is_ok() {
            let id = u16::from_be_bytes(bytes);
            if id != 0 {
                return id;
            }
        }
        // Kernel CSPRNG unavailable: still avoid a predictable constant.
        let mut fallback = [0u8; 2];
        let _ = syscall::ob_random(&mut fallback);
        u16::from_be_bytes(fallback).max(1)
    }
}

// ── Configuration ──

/// Read the configured DNS servers from the Registry, in preference order.
///
/// Never returns `0.0.0.0`: unspecified entries are treated as "unset" and
/// skipped, so a query is never sent to the unspecified address.
pub fn configured_servers() -> Vec<[u8; 4]> {
    read_servers().unwrap_or_default()
}

fn read_servers() -> Result<Vec<[u8; 4]>, DnsError> {
    let mut pbuf = [0u8; 128];
    let n = build_interface_path(0, &mut pbuf);
    let path = core::str::from_utf8(&pbuf[..n]).map_err(|_| DnsError::NoConfig)?;
    let key = RegistryKey::open(path).map_err(|_| DnsError::NoConfig)?;

    let mut servers: Vec<[u8; 4]> = Vec::new();
    for value_name in DNS_VALUE_NAMES {
        if let Some(ip) = read_server_value(&key, value_name) {
            if !is_unspecified(ip) && !servers.contains(&ip) {
                servers.push(ip);
            }
        }
    }
    Ok(servers)
}

fn read_server_value(key: &RegistryKey, name: &str) -> Option<[u8; 4]> {
    // REG_DWORD: IP stored as a big-endian value in a little-endian DWORD.
    if let Some(v) = key.query_dword(name) {
        return Some(v.to_be_bytes());
    }
    // Fallback: REG_SZ dotted-decimal string.
    let mut s = [0u8; 64];
    let n = key.query_string(name, &mut s);
    if n > 0 {
        if let Ok(text) = core::str::from_utf8(&s[..n]) {
            return parse_dotted_ip(text.trim());
        }
    }
    None
}

// ── Resolver ──

fn localhost_result() -> DnsResult {
    DnsResult {
        server: [0, 0, 0, 0],
        addresses: alloc::vec![[127, 0, 0, 1]],
        ttl: 0,
    }
}

/// The local machine's hostname, or `None` when it is empty or still the
/// registry default placeholder. Used to resolve the machine's own name
/// locally without querying DNS (#485).
fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 128];
    let n = libneodos::sys_get_hostname(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    // The kernel copies the name NUL-terminated; trim the terminator.
    let end = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
    let name = core::str::from_utf8(&buf[..end]).ok()?;
    if name.is_empty() || name.eq_ignore_ascii_case(crate::DEFAULT_HOSTNAME) {
        return None;
    }
    Some(name.to_string())
}

/// Resolve `hostname` using the configured DNS servers, in preference order.
///
/// `localhost` and the machine's own hostname resolve locally. `NXDOMAIN` from
/// any server is returned immediately. Other per-server failures fall through to
/// the next server; if all servers fail, the last error is returned.
pub fn resolve(hostname: &str) -> Result<DnsResult, DnsError> {
    validate_hostname(hostname)?;

    if is_localhost(hostname) {
        return Ok(localhost_result());
    }

    if let Some(local) = local_hostname() {
        if is_local_name(hostname, &local) {
            return Ok(localhost_result());
        }
    }

    let servers = read_servers()?;
    if servers.is_empty() {
        return Err(DnsError::NoServer);
    }

    // Cache hit for any configured server?
    for &server in &servers {
        if let Some((addr, ttl)) = cache_lookup(hostname, server) {
            return Ok(DnsResult {
                server,
                addresses: alloc::vec![addr],
                ttl,
            });
        }
    }

    let mut transport = NetTransport;
    let (answer, server) =
        resolve_with_servers(&mut transport, hostname, &servers, DNS_MAX_RETRIES)?;
    cache_answer(hostname, server, &answer);

    Ok(DnsResult {
        server,
        addresses: answer.addresses,
        ttl: answer.ttl,
    })
}

/// Resolve `hostname` using an explicit DNS server.
///
/// The unspecified address (`0.0.0.0`) is rejected with [`DnsError::NoServer`];
/// a query is never sent to it. `localhost` and the machine's own hostname
/// resolve locally.
pub fn resolve_with_server(hostname: &str, server: [u8; 4]) -> Result<DnsResult, DnsError> {
    validate_hostname(hostname)?;

    if is_unspecified(server) {
        return Err(DnsError::NoServer);
    }

    if is_localhost(hostname) {
        return Ok(localhost_result());
    }

    if let Some(local) = local_hostname() {
        if is_local_name(hostname, &local) {
            return Ok(localhost_result());
        }
    }

    if let Some((addr, ttl)) = cache_lookup(hostname, server) {
        return Ok(DnsResult {
            server,
            addresses: alloc::vec![addr],
            ttl,
        });
    }

    let mut transport = NetTransport;
    let (answer, _) = resolve_with_servers(&mut transport, hostname, &[server], DNS_MAX_RETRIES)?;
    cache_answer(hostname, server, &answer);

    Ok(DnsResult {
        server,
        addresses: answer.addresses,
        ttl: answer.ttl,
    })
}

// ── Cache ──

/// Bounded cache of resolver answers, keyed by `(hostname, server)` and
/// expired by the answer's TTL.
static mut CACHE: AnswerCache = AnswerCache::new(DNS_CACHE_SIZE, DNS_CACHE_MAX_TTL_S);

fn cache_lookup(host: &str, server: [u8; 4]) -> Option<([u8; 4], u32)> {
    let now = syscall::ob_uptime_ms().ok()?;
    // SAFETY: userland tools are single-threaded and the resolver is not reentrant.
    unsafe { CACHE.lookup(host, server, now) }
}

fn cache_answer(host: &str, server: [u8; 4], answer: &DnsAnswer) {
    let Ok(now) = syscall::ob_uptime_ms() else { return };
    let Some(addr) = answer.first() else {
        // A successful answer without an A record invalidates any stale entry.
        unsafe { CACHE.remove(host, server) };
        return;
    };
    // SAFETY: see `cache_lookup`. `insert` ignores a zero TTL.
    unsafe { CACHE.insert(host, server, addr, answer.ttl, now) };
}

/// Drop all cached resolver entries.
pub fn clear_cache() {
    // SAFETY: see `cache_lookup`.
    unsafe { CACHE.clear() }
}
