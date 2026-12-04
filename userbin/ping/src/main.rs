#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

extern crate alloc;
use core::alloc::{GlobalAlloc, Layout};
use alloc::vec::Vec;
use libneodos::{i18n, mem, syscall, tr_id};

const APP_NAME: &str = "ping";
const IDS_USAGE: u32 = libneodos::i18n::key_id("ping.usage");
const IDS_USAGE_LINE2: u32 = libneodos::i18n::key_id("ping.usage.line2");
const IDS_USAGE_LINE3: u32 = libneodos::i18n::key_id("ping.usage.line3");
const IDS_ERR_INVALID_IP: u32 = libneodos::i18n::key_id("ping.err.invalid.ip");
const IDS_PINGING: u32 = libneodos::i18n::key_id("ping.pinging");
const IDS_REPLY: u32 = libneodos::i18n::key_id("ping.reply");
const IDS_TIMEOUT: u32 = libneodos::i18n::key_id("ping.timeout");
const IDS_COMPLETE: u32 = libneodos::i18n::key_id("ping.complete");
const IDS_ERR_DNS_NOCONFIG: u32 = libneodos::i18n::key_id("ping.err.dns.noconfig");
const IDS_ERR_DNS_NOSERVER: u32 = libneodos::i18n::key_id("ping.err.dns.noserver");
const IDS_ERR_DNS_INVALID_HOST: u32 = libneodos::i18n::key_id("ping.err.dns.invalid.host");
const IDS_ERR_DNS_TIMEOUT: u32 = libneodos::i18n::key_id("ping.err.dns.timeout");
const IDS_ERR_DNS_UNREACHABLE: u32 = libneodos::i18n::key_id("ping.err.dns.unreachable");
const IDS_ERR_DNS_NXDOMAIN: u32 = libneodos::i18n::key_id("ping.err.dns.nxdomain");
const IDS_ERR_DNS_MALFORMED: u32 = libneodos::i18n::key_id("ping.err.dns.malformed");
const IDS_ERR_DNS_TRUNCATED: u32 = libneodos::i18n::key_id("ping.err.dns.truncated");
const IDS_ERR_DNS_SERVER_FAILURE: u32 = libneodos::i18n::key_id("ping.err.dns.server.failure");
const IDS_ERR_DNS_NO_A: u32 = libneodos::i18n::key_id("ping.err.dns.no.a");
const IDS_ERR_DNS_NETWORK: u32 = libneodos::i18n::key_id("ping.err.dns.network");
const IDS_RESOLVED: u32 = libneodos::i18n::key_id("ping.resolved");

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {
    }
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

fn write_err(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

fn write_dec_u64(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut i = 19;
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
    write_str(&buf[i + 1..=19]);
}

// IPv4 formatting/parsing is shared: `libnet::config` re-exports the canonical
// `libnet-config` helpers (#592). This is only the console shim.
fn write_ip(ip: u32) {
    let mut buf = [0u8; 16];
    let n = libnet::config::format_ip(ip, &mut buf);
    write_str(&buf[..n]);
}

/// Heuristic: a token made only of digits and dots is a (possibly invalid)
/// numeric address, not a hostname.
fn looks_like_ip(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// Localized message for each distinct DNS resolver failure.
fn dns_error_message(err: libnet::dns::DnsError) -> &'static str {
    match err {
        libnet::dns::DnsError::NoConfig => tr_id!(IDS_ERR_DNS_NOCONFIG),
        libnet::dns::DnsError::NoServer => tr_id!(IDS_ERR_DNS_NOSERVER),
        libnet::dns::DnsError::InvalidHostname => tr_id!(IDS_ERR_DNS_INVALID_HOST),
        libnet::dns::DnsError::Timeout => tr_id!(IDS_ERR_DNS_TIMEOUT),
        libnet::dns::DnsError::ServerUnreachable => tr_id!(IDS_ERR_DNS_UNREACHABLE),
        libnet::dns::DnsError::NxDomain => tr_id!(IDS_ERR_DNS_NXDOMAIN),
        libnet::dns::DnsError::MalformedResponse => tr_id!(IDS_ERR_DNS_MALFORMED),
        libnet::dns::DnsError::Truncated => tr_id!(IDS_ERR_DNS_TRUNCATED),
        libnet::dns::DnsError::ServerFailure => tr_id!(IDS_ERR_DNS_SERVER_FAILURE),
        libnet::dns::DnsError::NoARecord => tr_id!(IDS_ERR_DNS_NO_A),
        libnet::dns::DnsError::Network => tr_id!(IDS_ERR_DNS_NETWORK),
    }
}

fn print_help() {
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE2).as_bytes());
    write_str(b"\r\n");
    write_str(tr_id!(IDS_USAGE_LINE3).as_bytes());
    write_str(b"\r\n\r\n");
}

/// Parse `[host] [/n count] [/t]`. Accepts `/` (NT style) and `-` prefixes,
/// plus the legacy positional `ping <host> <count>`. Returns (host, count, on).
fn parse_args(arg_str: &str) -> (&str, u32, bool) {
    let mut host: &str = "";
    let mut count: u32 = 4;
    let mut continuous = false;
    let mut tokens = arg_str.split_ascii_whitespace();
    let mut positional_count_seen = false;
    while let Some(tok) = tokens.next() {
        if tok.eq_ignore_ascii_case("/n") || tok.eq_ignore_ascii_case("/c") {
            if let Some(v) = tokens.next() {
                count = v.parse().unwrap_or(count);
            }
        } else if tok.eq_ignore_ascii_case("/t") {
            continuous = true;
        } else if host.is_empty() {
            host = tok;
        } else if !positional_count_seen {
            // Legacy: second positional token is the count.
            count = tok.parse().unwrap_or(count);
            positional_count_seen = true;
        }
    }
    (host, count, continuous)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("ping");
    let _ = i18n::i18n_load(APP_NAME);
    let raw = libneodos::args::read_args();
    if libneodos::args::is_help_flag(&raw) {
        print_help();
        syscall::sys_exit(0);
    }

    let args = libneodos::args::trim_ascii(&raw);
    if args.is_empty() {
        print_help();
        syscall::sys_exit(1);
    }

    let arg_str = core::str::from_utf8(args).unwrap_or("");
    let (host, count, continuous) = parse_args(arg_str);
    if host.is_empty() {
        print_help();
        syscall::sys_exit(1);
    }

    let dest_ip = match libnet::config::parse_ip(host) {
        Some(ip) => ip,
        None => {
            // Not a numeric IPv4 address. Reject malformed numeric input, then
            // resolve a hostname through the shared DNS resolver.
            if looks_like_ip(host) {
                write_err(b"\r\n");
                write_err(tr_id!(IDS_ERR_INVALID_IP).as_bytes());
                write_err(host.as_bytes());
                write_err(b"\r\n");
                syscall::sys_exit(1);
            }

            match libnet::dns::resolve(host) {
                Ok(result) => match result.first() {
                    Some(addr) => {
                        let ip = u32::from_be_bytes(addr);
                        write_str(b"\r\n");
                        write_str(tr_id!(IDS_RESOLVED).as_bytes());
                        write_ip(ip);
                        write_str(b"\r\n");
                        ip
                    }
                    None => {
                        write_err(b"\r\n");
                        write_err(tr_id!(IDS_ERR_DNS_NO_A).as_bytes());
                        write_err(b"\r\n");
                        syscall::sys_exit(1);
                    }
                },
                Err(err) => {
                    write_err(b"\r\n");
                    write_err(dns_error_message(err).as_bytes());
                    write_err(b"\r\n");
                    syscall::sys_exit(1);
                }
            }
        }
    };

    write_str(b"\r\n");
    write_str(tr_id!(IDS_PINGING).as_bytes());
    write_ip(dest_ip);
    write_str(b" with 32 bytes of data:\r\n\r\n");

    let mut sent: u32 = 0;
    let mut received: u32 = 0;
    let mut rtt_min: u64 = u64::MAX;
    let mut rtt_max: u64 = 0;
    let mut rtt_sum: u64 = 0;
    loop {
        if !continuous && sent >= count {
            break;
        }
        sent += 1;
        let rtt = syscall::sys_icmp_ping(dest_ip);
        if rtt > 0 {
            received += 1;
            rtt_sum = rtt_sum.saturating_add(rtt);
            if rtt < rtt_min { rtt_min = rtt; }
            if rtt > rtt_max { rtt_max = rtt; }
            write_str(tr_id!(IDS_REPLY).as_bytes());
            write_ip(dest_ip);
            write_str(b": bytes=32 time=");
            write_dec_u64(rtt / 1000);
            write_str(b"ms TTL=64\r\n");
        } else {
            write_str(tr_id!(IDS_TIMEOUT).as_bytes());
            write_str(b"\r\n");
        }
    }

    write_str(b"\r\n");
    write_str(tr_id!(IDS_COMPLETE).as_bytes());
    write_str(b" ");
    write_dec_u64(sent as u64);
    write_str(b" sent, ");
    write_dec_u64(received as u64);
    write_str(b" received, ");
    let lost = sent.saturating_sub(received);
    let loss_pct = if sent == 0 { 0 } else { lost * 100 / sent };
    write_dec_u64(loss_pct as u64);
    write_str(b"% loss");
    if received > 0 {
        write_str(b" (min/avg/max ms=");
        write_dec_u64(rtt_min / 1000);
        write_str(b"/");
        write_dec_u64(rtt_sum / received as u64 / 1000);
        write_str(b"/");
        write_dec_u64(rtt_max / 1000);
        write_str(b")");
    }
    write_str(b"\r\n\r\n");
    syscall::sys_exit(0)
}
