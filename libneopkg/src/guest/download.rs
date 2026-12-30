//! HTTP(S) and `file://` downloader for the package engine.

use alloc::string::String;
use alloc::vec::Vec;

use libhttp::{BodySink, Deadline, HttpError, Limits, Request, ResponseHead, Scheme, Url};
use libneodos::syscall;
use libnet::http_transport::{HttpsTransport, TcpTransport};

use crate::error::Error;
use crate::fsio::Downloader;
use crate::guest::vfs::GuestFs;

struct BoundedSink {
    buf: Vec<u8>,
    max: usize,
}

impl BodySink for BoundedSink {
    fn write(&mut self, chunk: &[u8]) -> Result<(), HttpError> {
        if self.buf.len().saturating_add(chunk.len()) > self.max {
            return Err(HttpError::BodyTooLarge);
        }
        self.buf.extend_from_slice(chunk);
        Ok(())
    }
    fn start(&mut self, head: &ResponseHead) {
        // Reserve the exact Content-Length up front when known: growing a
        // multi-MB package buffer by doubling would double the peak heap use
        // (old + new block alive during reallocation).
        if let Some(len) = head
            .headers
            .get("Content-Length")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            if len <= self.max {
                self.buf.reserve_exact(len);
            }
        }
    }
}

fn file_path(url: &str) -> String {
    let mut rest = url.strip_prefix("file://").unwrap_or(url);
    if rest.starts_with('/') {
        rest = &rest[1..];
    }
    let mut out = String::with_capacity(rest.len());
    for c in rest.chars() {
        if c == '/' {
            out.push('\\');
        } else {
            out.push(c);
        }
    }
    out
}

/// Downloader backed by `libhttp` + `libnet` (HTTP/HTTPS) and VFS (`file://`).
pub struct GuestDownloader;

impl GuestDownloader {
    pub fn new() -> Self {
        GuestDownloader
    }
}

impl Downloader for GuestDownloader {
    fn fetch(&mut self, url: &str, max_bytes: usize) -> Result<Vec<u8>, Error> {
        if url.starts_with("file://") {
            let path = file_path(url);
            let mut fs = GuestFs::new();
            use crate::fsio::FileSystem;
            let data = fs.read(&path)?;
            if data.len() > max_bytes {
                return Err(Error::TooLarge);
            }
            return Ok(data);
        }
        let parsed = Url::parse(url).map_err(|_| Error::Unsupported)?;
        let mut limits = Limits::default();
        limits.max_body_bytes = max_bytes as u64;
        limits.connect_timeout_ms = 15_000;
        limits.read_timeout_ms = 30_000;
        limits.write_timeout_ms = 30_000;
        limits.total_timeout_ms = 180_000;
        let now = syscall::ob_uptime_ms().unwrap_or(0);
        let deadline = Deadline::after(now, limits.total_timeout_ms);
        let request = Request::get(parsed.clone());
        let mut sink = BoundedSink {
            buf: Vec::new(),
            max: max_bytes,
        };
        let result = if parsed.scheme == Scheme::Https {
            let now_unix = libclock::system::trusted_now_unix().map_err(|_| Error::Io)?;
            let roots = libnet::http_transport::system_roots(now_unix);
            if roots.is_empty() {
                return Err(Error::Io);
            }
            let mut transport = HttpsTransport::new(limits, roots);
            libhttp::execute(&mut transport, &request, &limits, deadline, &mut sink)
        } else {
            let mut transport = TcpTransport::new(limits);
            libhttp::execute(&mut transport, &request, &limits, deadline, &mut sink)
        };
        match result {
            Ok(head) if (200..300).contains(&head.status) => Ok(sink.buf),
            Ok(_) => Err(Error::Io),
            Err(HttpError::BodyTooLarge) => Err(Error::TooLarge),
            Err(_) => Err(Error::Io),
        }
    }
}
