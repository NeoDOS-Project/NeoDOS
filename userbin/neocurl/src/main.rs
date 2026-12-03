#![no_std]
#![no_main]

//! `neocurl` — HTTP/1.1 client for NeoDOS.
//!
//! The CLI only parses flags, chooses an output sink and reports errors: all
//! protocol work lives in `libhttp`, and all networking in `libnet`.
//!
//! ```text
//! neocurl URL                    GET; body to stdout
//! neocurl /HEAD URL              HEAD; response headers to stdout
//! neocurl /INCLUDE URL           include response headers before the body
//! neocurl /DATA:<data> URL       POST (application/x-www-form-urlencoded)
//! neocurl /DATA:@- URL           POST with the body read from stdin
//! neocurl /OUT:<file> URL        stream the body to a file
//! neocurl /MAX-TIME:<ms> URL     total deadline in milliseconds
//! neocurl /MAX-BYTES:<n> URL     body limit (0 = unlimited)
//! neocurl /CA:<file> URL         HTTPS trust anchor (DER; test fixture only)
//! neocurl /SILENT URL            no status summary on stderr
//! ```
//!
//! Exit codes: `0` success, `1` transfer/parse error, `2` usage error.

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};

use libhttp::{execute, BodySink, Deadline, HttpError, Limits, ResponseHead, Scheme, Url};
use libneodos::{args, mem, syscall};
use libnet::http_transport::{HttpsTransport, TcpTransport};

/// Size-class recycling allocator over `sbrk`.
///
/// `sbrk` only grows, so a pure bump allocator permanently loses every freed
/// block. Crypto verification allocates heavily per operation (the ECDSA
/// scalar multiplication makes tens of thousands of small big-integer
/// buffers), which exhausted the 2 MiB userland heap mid-handshake. Freed
/// blocks are therefore kept in per-class free lists and reused, so peak usage
/// — not total churn — is what matters.
///
/// Layout: `sbrk` returns `size + 24` bytes; the payload starts at the next
/// 16-byte boundary after an 8-byte slot that stores the original base, so
/// `dealloc` can push the payload back without knowing the padding.
struct SbrkAlloc;

/// Free lists: 16, 32, … 32 KiB classes.
const CLASSES: usize = 12;
const CLASS_MIN: usize = 16;
/// Bytes added around a payload: 8 for the base pointer, 15 for alignment,
/// 1 to stay inside the block.
const SLACK: usize = 24;

static FREE: [AtomicPtr<u8>; CLASSES] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; CLASSES];

fn class_of(size: usize) -> Option<usize> {
    let mut class = CLASS_MIN;
    let mut index = 0;
    while index < CLASSES {
        if size <= class {
            return Some(index);
        }
        class *= 2;
        index += 1;
    }
    None
}

/// Capacity of every block in `index`, so a block freed for one request can
/// serve any later request of the same class.
fn class_size(index: usize) -> usize {
    CLASS_MIN << index
}

impl SbrkAlloc {
    /// Bump-allocate `size` bytes without recycling (large or over-aligned).
    unsafe fn bump(size: usize, align: usize) -> *mut u8 {
        let total = size + align.max(1) + 8;
        let base = mem::sbrk(total as i64).ok().unwrap_or(0) as *mut u8;
        if base.is_null() {
            return core::ptr::null_mut();
        }
        let payload = ((base as usize + 8 + align - 1) & !(align - 1)) as *mut u8;
        (payload as *mut usize).sub(1).write(base as usize);
        payload
    }
}

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            return Self::bump(size, layout.align());
        }
        let Some(index) = class_of(size) else {
            return Self::bump(size, 16);
        };
        let head = FREE[index].load(Ordering::Relaxed);
        if !head.is_null() {
            let next = (head as *mut *mut u8).read() as *mut u8;
            FREE[index].store(next, Ordering::Relaxed);
            return head;
        }
        // Allocate the whole class: a block freed by a 20-byte request must
        // still hold 32 bytes when it serves the next 32-byte one, otherwise
        // the reuse silently overflows the block.
        let total = class_size(index) + SLACK;
        let base = mem::sbrk(total as i64).ok().unwrap_or(0) as *mut u8;
        if base.is_null() {
            return core::ptr::null_mut();
        }
        let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
        (payload as *mut usize).sub(1).write(base as usize);
        payload
    }

    /// Kept for over-aligned/large allocations, which are not recycled.
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            return;
        }
        let Some(index) = class_of(size) else {
            return;
        };
        let head = FREE[index].load(Ordering::Relaxed);
        (ptr as *mut *mut u8).write(head);
        FREE[index].store(ptr, Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

const USAGE: &[u8] = b"usage: neocurl [/HEAD] [/INCLUDE] [/SILENT] [/DATA:<data> | /DATA:@-] [/OUT:<file>] [/MAX-TIME:<ms>] [/MAX-BYTES:<n>] URL\r\n";
const MAX_STDIN_BODY: usize = 256 * 1024;
const WRITE_CHUNK: usize = 4096;

#[derive(Default)]
struct Options<'a> {
    url: Option<&'a [u8]>,
    head: bool,
    include: bool,
    silent: bool,
    data: Option<&'a [u8]>,
    data_stdin: bool,
    out: Option<&'a [u8]>,
    max_time_ms: Option<u32>,
    max_bytes: Option<u64>,
    ca: Option<&'a [u8]>,
}

enum ParseError {
    Help,
    Message(&'static str),
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let raw = args::read_args();
    let code = match run(args::trim_ascii(&raw)) {
        Ok(()) => 0,
        Err(code) => code,
    };
    syscall::sys_exit(code)
}

fn run(raw: &[u8]) -> Result<(), u32> {
    let opts = match parse_args(raw) {
        Ok(opts) => opts,
        Err(ParseError::Help) => {
            let _ = syscall::sys_write(1, USAGE);
            return Ok(());
        }
        Err(ParseError::Message(msg)) => {
            err(b"neocurl: ");
            err(msg.as_bytes());
            err(b"\r\n");
            let _ = syscall::sys_write(2, USAGE);
            return Err(2);
        }
    };

    let Some(url_bytes) = opts.url else {
        let _ = syscall::sys_write(2, USAGE);
        return Err(2);
    };
    let url_str = match core::str::from_utf8(url_bytes) {
        Ok(s) => s,
        Err(_) => {
            fail("invalid URL");
            return Err(1);
        }
    };
    let url = match Url::parse(url_str) {
        Ok(url) => url,
        Err(err) => {
            fail(err.as_str());
            return Err(1);
        }
    };
    let is_https = url.scheme == Scheme::Https;
    // D8: `--ca` overrides the system trust store; without it the image's
    // bundle (`\NeoDOS\System\config\roots.der`) is used.
    let (ca_der, roots) = match opts.ca {
        Some(path) => {
            let Ok(path) = core::str::from_utf8(path) else {
                fail("invalid --ca path");
                return Err(1);
            };
            match read_ob_file(path) {
                Ok(data) => (Some(data.clone()), alloc::vec![data]),
                Err(()) => {
                    fail("cannot read --ca file");
                    return Err(1);
                }
            }
        }
        None => {
            // The trust store is revalidated against the trusted clock before
            // it is handed to TLS. Without a trusted clock the validation
            // cannot be answered, and the handshake would fail anyway.
            let now = match libclock::system::trusted_now_unix() {
                Ok(now) => now,
                Err(_) => {
                    fail("system clock not trusted; sync it (ntpd) and retry");
                    return Err(1);
                }
            };
            // D8: the image's bundle. A stale or future-dated one is worth
            // saying out loud, but it does not change what we trust: the
            // anchors themselves are what get verified.
            match libnet::http_transport::trust_status() {
                libnet::http_transport::TrustStatus::Missing => {}
                libnet::http_transport::TrustStatus::Ok => {}
                libnet::http_transport::TrustStatus::Future => {
                    if !opts.silent {
                        fail("warning: trust bundle is dated in the future");
                    }
                }
                libnet::http_transport::TrustStatus::Stale { days } => {
                    if !opts.silent {
                        err(b"neocurl: warning: trust bundle is ");
                        write_u64(2, days.max(0) as u64);
                        err(b" days old; rebuild the image to refresh it\r\n");
                    }
                }
            }
            let roots = libnet::http_transport::system_roots(now);
            (None, roots)
        }
    };
    if is_https && roots.is_empty() {
        fail("no trust anchors: system bundle missing (see --ca)");
        return Err(1);
    }

    let mut limits = Limits::default();
    if let Some(ms) = opts.max_time_ms {
        limits.total_timeout_ms = ms;
    }
    if let Some(bytes) = opts.max_bytes {
        limits.max_body_bytes = bytes;
    }

    // Request body (POST) either from the CLI or from stdin.
    let mut stdin_body: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    if opts.data_stdin {
        if let Err(msg) = read_stdin(&mut stdin_body) {
            fail(msg);
            return Err(1);
        }
    }

    let request = if opts.head {
        if opts.data.is_some() || opts.data_stdin {
            let _ = syscall::sys_write(2, USAGE);
            return Err(2);
        }
        libhttp::Request::head(url)
    } else if opts.data_stdin {
        libhttp::Request::post(url, &stdin_body)
    } else if let Some(data) = opts.data {
        libhttp::Request::post(url, data)
    } else {
        libhttp::Request::get(url)
    };

    // Output sink: stdout or a freshly created file.
    let mut out_fd = 1u8;
    if let Some(path) = opts.out {
        let Ok(path) = core::str::from_utf8(path) else {
            fail("invalid output path");
            return Err(1);
        };
        match syscall::ob_file_create(path) {
            Ok(fd) => out_fd = fd,
            Err(_) => {
                fail("cannot create output file");
                return Err(1);
            }
        }
    }

    let now = syscall::ob_uptime_ms().unwrap_or(0);
    let deadline = Deadline::after(now, limits.total_timeout_ms);

    let mut sink = WriteSink {
        fd: out_fd,
        print_headers: opts.include || opts.head,
        count: 0,
    };
    let result = if is_https {
        let mut transport = HttpsTransport::new(limits, roots);
        execute(&mut transport, &request, &limits, deadline, &mut sink)
    } else {
        let mut transport = TcpTransport::new(limits);
        execute(&mut transport, &request, &limits, deadline, &mut sink)
    };

    match result {
        Ok(head) => {
            if !opts.silent {
                err(b"neocurl: ");
                write_dec(2, head.status as u32);
                err(b" ");
                write_u64(2, sink.count);
                err(b" bytes\r\n");
            }
            if out_fd != 1 {
                let _ = syscall::ob_flush_file(out_fd);
                let _ = syscall::sys_close(out_fd);
            }
            Ok(())
        }
        Err(http_err) => {
            if out_fd != 1 {
                // A fatal TLS alert can truncate a close-delimited body; do
                // not leave a partial file behind (#771).
                let _ = syscall::ob_file_delete(out_fd);
                let _ = syscall::sys_close(out_fd);
            }
            fail(http_err.as_str());
            // The HTTP core does not depend on `libtls`, so the TLS reason
            // (clock, trust, cipher, RNG) is reported by the transport.
            let detail = libnet::http_transport::last_tls_error();
            if !detail.is_empty() {
                fail(detail);
            }
            // `--ca` bytes actually handed to libtls: the first four say whether
            // a DER (30 82 ..) reached the parser or the file came back
            // truncated/shifted (#748, #753).
            if let Some(ca) = ca_der.as_deref() {
                err(b"neocurl: ca ");
                write_u64(2, ca.len() as u64);
                err(b" bytes [");
                for b in ca.iter().take(4) {
                    write_hex_byte(2, *b);
                }
                err(b"]\r\n");
            }
            Err(1)
        }
    }
}

/// Read a whole file through the Ob `ReadContent` query (fixture trust
/// anchors are a few KiB; 64 KiB is plenty).
fn read_ob_file(path: &str) -> Result<alloc::vec::Vec<u8>, ()> {
    let mut ob_path = [0u8; 256];
    let mut len = 0usize;
    if !path.starts_with('\\') {
        let prefix = b"\\Global\\FileSystem\\";
        ob_path[..prefix.len()].copy_from_slice(prefix);
        len = prefix.len();
    }
    let bytes = path.as_bytes();
    if len + bytes.len() > ob_path.len() {
        return Err(());
    }
    ob_path[len..len + bytes.len()].copy_from_slice(bytes);
    len += bytes.len();
    let Ok(path) = core::str::from_utf8(&ob_path[..len]) else {
        return Err(());
    };
    let fd = syscall::sys_ob_open(path, syscall::ob_access::READ).map_err(|_| ())?;
    let mut buf = alloc::vec![0u8; 64 * 1024];
    let n = syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut buf);
    let _ = syscall::sys_close(fd);
    let n = n.map_err(|_| ())? as usize;
    buf.truncate(n);
    Ok(buf)
}

/// Output sink that streams the body and optionally prints the head first.
struct WriteSink {
    fd: u8,
    print_headers: bool,
    count: u64,
}

impl BodySink for WriteSink {
    fn start(&mut self, head: &ResponseHead) {
        if self.print_headers {
            print_head(self.fd, head);
        }
    }

    fn write(&mut self, chunk: &[u8]) -> Result<(), HttpError> {
        let mut off = 0usize;
        while off < chunk.len() {
            let end = (off + WRITE_CHUNK).min(chunk.len());
            match syscall::sys_write(self.fd, &chunk[off..end]) {
                Ok(n) if n > 0 => off += n,
                _ => return Err(HttpError::Io),
            }
        }
        self.count += chunk.len() as u64;
        Ok(())
    }
}

fn parse_args(raw: &[u8]) -> Result<Options<'_>, ParseError> {
    let mut tokens: [&[u8]; 32] = [&[]; 32];
    let mut count = 0usize;
    for token in raw.split(|b| *b == b' ' || *b == b'\t') {
        if token.is_empty() {
            continue;
        }
        if count == tokens.len() {
            return Err(ParseError::Message("too many arguments"));
        }
        tokens[count] = token;
        count += 1;
    }

    let mut opts = Options::default();
    let mut i = 0usize;
    while i < count {
        let token = tokens[i];
        if token == b"/?" {
            return Err(ParseError::Help);
        } else if token.eq_ignore_ascii_case(b"/HEAD") {
            opts.head = true;
        } else if token.eq_ignore_ascii_case(b"/INCLUDE") {
            opts.include = true;
        } else if token.eq_ignore_ascii_case(b"/SILENT") {
            opts.silent = true;
        } else if token.eq_ignore_ascii_case(b"/DATA") {
            i += 1;
            let value = *tokens
                .get(i)
                .ok_or(ParseError::Message("/DATA needs a value"))?;
            if value == b"@-" {
                opts.data_stdin = true;
            } else {
                opts.data = Some(value);
            }
        } else if let Some(value) = flag_value(token, b"/DATA") {
            if value == b"@-" {
                opts.data_stdin = true;
            } else {
                opts.data = Some(value);
            }
        } else if token.eq_ignore_ascii_case(b"/OUT") {
            i += 1;
            let value = *tokens
                .get(i)
                .ok_or(ParseError::Message("/OUT needs a file"))?;
            opts.out = Some(value);
        } else if let Some(value) = flag_value(token, b"/OUT") {
            opts.out = Some(value);
        } else if token.eq_ignore_ascii_case(b"/MAX-TIME") {
            i += 1;
            let value = tokens
                .get(i)
                .ok_or(ParseError::Message("/MAX-TIME needs milliseconds"))?;
            opts.max_time_ms =
                Some(parse_u32(value).ok_or(ParseError::Message("invalid /MAX-TIME"))?);
        } else if let Some(value) = flag_value(token, b"/MAX-TIME") {
            opts.max_time_ms =
                Some(parse_u32(value).ok_or(ParseError::Message("invalid /MAX-TIME"))?);
        } else if token.eq_ignore_ascii_case(b"/CA") {
            i += 1;
            let value = *tokens
                .get(i)
                .ok_or(ParseError::Message("/CA needs a certificate file"))?;
            opts.ca = Some(value);
        } else if let Some(value) = flag_value(token, b"/CA") {
            opts.ca = Some(value);
        } else if token.eq_ignore_ascii_case(b"/MAX-BYTES") {
            i += 1;
            let value = tokens
                .get(i)
                .ok_or(ParseError::Message("/MAX-BYTES needs a number"))?;
            opts.max_bytes =
                Some(parse_u64(value).ok_or(ParseError::Message("invalid /MAX-BYTES"))?);
        } else if let Some(value) = flag_value(token, b"/MAX-BYTES") {
            opts.max_bytes =
                Some(parse_u64(value).ok_or(ParseError::Message("invalid /MAX-BYTES"))?);
        } else if token.first() == Some(&b'/') || token.first() == Some(&b'-') {
            return Err(ParseError::Message("unknown option"));
        } else if opts.url.is_some() {
            return Err(ParseError::Message("only one URL is supported"));
        } else {
            opts.url = Some(token);
        }
        i += 1;
    }

    Ok(opts)
}

/// Value of a `/FLAG:value` token, case-insensitive on the flag name.
fn flag_value<'a>(token: &'a [u8], flag: &[u8]) -> Option<&'a [u8]> {
    if token.len() > flag.len()
        && token[flag.len()] == b':'
        && token[..flag.len()].eq_ignore_ascii_case(flag)
    {
        Some(&token[flag.len() + 1..])
    } else {
        None
    }
}

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    bytes.iter().try_fold(0u32, |acc, b| {
        acc.checked_mul(10)?.checked_add((*b - b'0') as u32)
    })
}

fn parse_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    bytes.iter().try_fold(0u64, |acc, b| {
        acc.checked_mul(10)?.checked_add((*b - b'0') as u64)
    })
}

fn read_stdin(out: &mut alloc::vec::Vec<u8>) -> Result<(), &'static str> {
    let mut buf = [0u8; 1024];
    loop {
        match syscall::sys_read(0, &mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                if out.len() + n > MAX_STDIN_BODY {
                    return Err("request body too large");
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(_) => return Err("cannot read stdin"),
        }
    }
}

fn print_head(fd: u8, head: &ResponseHead) {
    let _ = syscall::sys_write(fd, head.version.as_str().as_bytes());
    let _ = syscall::sys_write(fd, b" ");
    write_dec(fd, head.status as u32);
    if !head.reason.is_empty() {
        let _ = syscall::sys_write(fd, b" ");
        let _ = syscall::sys_write(fd, head.reason.as_bytes());
    }
    let _ = syscall::sys_write(fd, b"\r\n");
    for (name, value) in head.headers.iter() {
        let _ = syscall::sys_write(fd, name.as_bytes());
        let _ = syscall::sys_write(fd, b": ");
        let _ = syscall::sys_write(fd, value.as_bytes());
        let _ = syscall::sys_write(fd, b"\r\n");
    }
    let _ = syscall::sys_write(fd, b"\r\n");
}

fn err(bytes: &[u8]) {
    let _ = syscall::sys_write(2, bytes);
}

fn fail(message: &str) {
    err(b"neocurl: ");
    err(message.as_bytes());
    err(b"\r\n");
}

fn write_dec(fd: u8, value: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    let mut value = value;
    if value == 0 {
        let _ = syscall::sys_write(fd, b"0");
        return;
    }
    while value > 0 && i > 0 {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    let _ = syscall::sys_write(fd, &buf[i..]);
}

fn write_hex_byte(fd: u8, value: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let _ = syscall::sys_write(fd, &[HEX[(value >> 4) as usize]]);
    let _ = syscall::sys_write(fd, &[HEX[(value & 0xF) as usize]]);
}

fn write_u64(fd: u8, mut value: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if value == 0 {
        let _ = syscall::sys_write(fd, b"0");
        return;
    }
    while value > 0 && i > 0 {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    let _ = syscall::sys_write(fd, &buf[i..]);
}
