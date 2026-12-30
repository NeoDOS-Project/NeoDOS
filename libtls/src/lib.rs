//! Minimal TLS 1.3 client for NeoDOS (#712 / M10).
//!
//! Client only, TLS 1.3 only, one cipher suite (`TLS_CHACHA20_POLY1305_SHA256`),
//! X25519 key exchange, and a compiled-in trust anchor list. Server
//! authentication is mandatory: the chain, validity window, key signatures and
//! hostname are always checked, and the wall clock must be trusted (M7). There
//! is no "insecure" mode.
//!
//! The transport is a trait so the same code runs over `net.nxl` sockets in the
//! guest and over `std::net` in the host tests.

#![cfg_attr(not(test), no_std)]

extern crate alloc;
#[cfg(feature = "debug-log")]
extern crate std;

#[cfg(feature = "debug-log")]
macro_rules! probe {
    ($($arg:tt)*) => { std::eprintln!($($arg)*) };
}
#[cfg(not(feature = "debug-log"))]
macro_rules! probe {
    // Keep the arguments referenced so inputs that only feed the log do not
    // warn as unused in normal builds.
    ($($arg:tt)*) => {{
        let _ = core::format_args!($($arg)*);
    }};
}

pub mod der;
pub mod handshake;
pub mod pem;
pub mod record;
pub mod x509;

use alloc::vec::Vec;

use libcrypto::{x25519, Sha256};

use crate::handshake::{
    derive_handshake_secret, derive_secret, extract_zero_salt, handshake_message,
    hkdf_expand_label, master_secret, parse_server_hello, traffic_keys, HandshakeReader,
    HS_CERTIFICATE, HS_CERTIFICATE_VERIFY, HS_ENCRYPTED_EXTENSIONS, HS_FINISHED,
    HS_KEY_UPDATE, HS_NEW_SESSION_TICKET, HS_SERVER_HELLO,
    EXT_ALPN, EXT_SERVER_NAME, SUITE_CHACHA20_POLY1305_SHA256,
};
use crate::record::{
    record_header, Keys, CT_ALERT, CT_APPLICATION_DATA, CT_HANDSHAKE, MAX_RECORD,
};
use crate::x509::{parse_certificate, verify_chain, Certificate};

/// TLS failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsError {
    /// The transport failed.
    Io,
    /// The peer violated the protocol.
    Protocol,
    /// The server did not negotiate TLS 1.3.
    UnsupportedVersion,
    /// No shared cipher suite.
    NoSharedCipher,
    /// The certificate signature algorithm is not supported.
    UnsupportedSignature,
    /// A record failed authentication.
    BadRecord,
    /// A record exceeded the size limit.
    RecordLimit,
    /// The certificate chain is not anchored in the trust store.
    NotTrusted,
    /// The certificate does not match the requested host.
    HostnameMismatch,
    /// A certificate is expired.
    Expired,
    /// A certificate is not yet valid.
    NotYetValid,
    /// The wall clock is not trusted (M7).
    ClockUnsynced,
    /// The kernel CSPRNG is not backed by hardware (M8).
    RngUnavailable,
    /// The peer sent an alert.
    Alert,
    /// The peer closed the connection.
    Closed,
    /// The certificate chain was rejected; carries the exact X.509 reason.
    Certificate(x509::X509Error),
}

impl TlsError {
    /// Short, stable description for diagnostics and CLI messages.
    pub fn as_str(self) -> &'static str {
        match self {
            TlsError::Io => "transport error",
            TlsError::Protocol => "protocol error",
            TlsError::UnsupportedVersion => "server is not TLS 1.3",
            TlsError::NoSharedCipher => "no shared cipher/key share",
            TlsError::UnsupportedSignature => "unsupported signature algorithm",
            TlsError::BadRecord => "record authentication failed",
            TlsError::RecordLimit => "record too large",
            TlsError::NotTrusted => "untrusted certificate chain",
            TlsError::HostnameMismatch => "hostname mismatch",
            TlsError::Expired => "certificate expired",
            TlsError::NotYetValid => "certificate not yet valid",
            TlsError::ClockUnsynced => "system clock not trusted",
            TlsError::RngUnavailable => "kernel CSPRNG unavailable",
            TlsError::Alert => "peer sent an alert",
            TlsError::Closed => "peer closed the connection",
            TlsError::Certificate(e) => e.as_str(),
        }
    }
}

/// Byte-stream transport used by the handshake and the record layer.
pub trait Transport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TlsError>;
    fn write_all(&mut self, data: &[u8]) -> Result<(), TlsError>;
    fn close(&mut self);
}

/// Random source. The production implementation must check `RandomCaps`.
pub trait Rng {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), TlsError>;
}

/// Client configuration for one connection.
pub struct ClientConfig<'a> {
    /// DER-encoded trust anchors.
    pub roots: &'a [Vec<u8>],
    /// Trusted wall clock (M7).
    pub clock: &'a dyn Clock,
    /// CSPRNG (M8).
    pub rng: &'a mut dyn Rng,
    /// SNI name; `None` for IP literals (RFC 6066 forbids IP SNI).
    pub server_name: Option<&'a str>,
    /// Identity to verify against the leaf SAN.
    pub host: x509::Host<'a>,
}

/// An established TLS connection.
pub struct TlsStream<T: Transport> {
    transport: T,
    read_keys: Keys,
    write_keys: Keys,
    /// Current application traffic secrets, kept for KeyUpdate (RFC 8446 §7.2).
    read_secret: [u8; 32],
    write_secret: [u8; 32],
    read_buf: Vec<u8>,
    closed: bool,
}

const X25519_BASE: [u8; 32] = [
    9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0,
];

/// Perform the TLS 1.3 handshake over `transport`.
pub fn connect<T: Transport>(
    mut transport: T,
    cfg: ClientConfig<'_>,
) -> Result<TlsStream<T>, TlsError> {
    let now = cfg.clock.now_unix().ok_or(TlsError::ClockUnsynced)?;
    let mut client_private = [0u8; 32];
    let mut random = [0u8; 32];
    let mut session_id = [0u8; 32];
    cfg.rng.fill(&mut client_private)?;
    cfg.rng.fill(&mut random)?;
    cfg.rng.fill(&mut session_id)?;
    let client_public = x25519(&client_private, &X25519_BASE);

    let client_hello = handshake::build_client_hello(
        &random,
        &session_id,
        &client_public,
        cfg.server_name,
    );
    let mut transcript = Sha256::new();
    transcript.update(&client_hello);
    send_handshake(&mut transport, &client_hello)?;

    // ── ServerHello (plaintext) ──
    let (content_type, payload) = read_record(&mut transport)?;
    probe!("probe: first record ct={content_type} len={} data={:02x?}", payload.len(), &payload[..payload.len().min(8)]);
    if content_type != CT_HANDSHAKE {
        return Err(close_with(&mut transport, TlsError::Protocol));
    }
    let mut reader = HandshakeReader::new();
    reader.push(&payload)?;
    let (msg_type, body) = match reader.next_message()? {
        Some(msg) => msg,
        None => return Err(close_with(&mut transport, TlsError::Protocol)),
    };
    if msg_type != HS_SERVER_HELLO {
        return Err(close_with(&mut transport, TlsError::Protocol));
    }
    probe!("probe: server hello record ct={content_type} body={}", body.len());
    let server_hello = match parse_server_hello(&body) {
        Ok(sh) => sh,
        Err(e) => return Err(close_with(&mut transport, e)),
    };
    probe!("probe: suite={:#06x} keyshare={:?}", server_hello.cipher_suite, server_hello.server_key_share.is_some());
    if server_hello.session_id.as_slice() != session_id {
        // TLS 1.3 servers echo the client legacy_session_id (RFC 8446 §4.1.3).
        probe!("probe: session_id mismatch {:?} vs {:?}", server_hello.session_id, session_id);
        return Err(close_with(&mut transport, TlsError::Protocol));
    }
    if server_hello.cipher_suite != SUITE_CHACHA20_POLY1305_SHA256 {
        return Err(close_with(&mut transport, TlsError::NoSharedCipher));
    }
    let server_public = match server_hello.server_key_share {
        Some(k) => k,
        None => return Err(close_with(&mut transport, TlsError::NoSharedCipher)),
    };
    let mut sh_message = Vec::with_capacity(4 + body.len());
    sh_message.extend_from_slice(&handshake_message(HS_SERVER_HELLO, &body));
    transcript.update(&sh_message);

    // ── Handshake keys ──
    let shared = x25519(&client_private, &server_public);
    let early = extract_zero_salt(&[0u8; 32]);
    let handshake_secret = derive_handshake_secret(&early, &shared);
    let th = transcript.clone().finalize();
    let client_hs = derive_secret(&handshake_secret, b"c hs traffic", &th);
    let server_hs = derive_secret(&handshake_secret, b"s hs traffic", &th);
    let (ck, civ) = traffic_keys(&client_hs);
    let (sk, siv) = traffic_keys(&server_hs);
    let mut client_hs_keys = Keys::new(ck, civ);
    let mut server_hs_keys = Keys::new(sk, siv);

    // ── Encrypted handshake ──
    let mut encrypted = Vec::new();
    let mut cert_chain: Option<Vec<Vec<u8>>> = None;
    let mut cert_verify: Option<(u16, Vec<u8>)> = None;
    let mut server_finished = false;
    let mut encrypted_extensions_seen = false;

    while !server_finished {
        let (content_type, payload) = read_record(&mut transport)?;
        if content_type == CT_ALERT {
            return Err(close_with(&mut transport, TlsError::Alert));
        }
        if content_type == record::CT_CHANGE_CIPHER_SPEC {
            continue;
        }
        if content_type != CT_APPLICATION_DATA {
            return Err(close_with(&mut transport, TlsError::Protocol));
        }
        let (inner_type, plaintext) = match server_hs_keys.open(&last_header(&payload), &payload) {
            Ok(v) => v,
            Err(e) => return Err(close_with(&mut transport, e)),
        };
        if inner_type != CT_HANDSHAKE {
            return Err(close_with(&mut transport, TlsError::Protocol));
        }
        reader.push(&plaintext)?;
        while let Some((msg_type, body)) = reader.next_message()? {
            probe!("probe: handshake msg type={msg_type} len={}", body.len());
            match msg_type {
                HS_ENCRYPTED_EXTENSIONS => {
                    if encrypted_extensions_seen {
                        return Err(close_with(&mut transport, TlsError::Protocol));
                    }
                    parse_encrypted_extensions(&body)?;
                    encrypted_extensions_seen = true;
                    encrypted.extend_from_slice(&handshake_message(msg_type, &body));
                    transcript.update(&handshake_message(msg_type, &body));
                }
                HS_CERTIFICATE => {
                    cert_chain = Some(parse_certificate_message(&body)?);
                    encrypted.extend_from_slice(&handshake_message(msg_type, &body));
                    transcript.update(&handshake_message(msg_type, &body));
                }
                HS_CERTIFICATE_VERIFY => {
                    cert_verify = Some(parse_certificate_verify(&body)?);
                    transcript.update(&handshake_message(msg_type, &body));
                }
                HS_FINISHED => {
                    // Verify against the transcript *before* the server's
                    // Finished, then add it.
                    let th = transcript.clone().finalize();
                    let mut finished_key = [0u8; 32];
                    hkdf_expand_label(&server_hs, b"finished", &[], &mut finished_key)?;
                    let expected = libcrypto::hmac_sha256(&finished_key, &th);
                    if body.len() != 32 || expected != body[..] {
                        return Err(close_with(&mut transport, TlsError::BadRecord));
                    }
                    transcript.update(&handshake_message(msg_type, &body));
                    server_finished = true;
                    break;
                }
                _ => return Err(close_with(&mut transport, TlsError::Protocol)),
            }
        }
    }

    // Authentication: chain, validity, hostname.
    let chain = cert_chain.ok_or(TlsError::NotTrusted)?;
    let certs: Vec<Certificate<'_>> = {
        let mut v = Vec::with_capacity(chain.len());
        for der in &chain {
            v.push(parse_certificate(der).map_err(|err| {
                probe!("probe: parse cert len={} err={:?}", der.len(), err);
                TlsError::NotTrusted
            })?);
        }
        v
    };
    if certs.is_empty() {
        return Err(close_with(&mut transport, TlsError::NotTrusted));
    }
    if let Err(e) = verify_chain(&certs, cfg.roots, cfg.host, now) {
        probe!("probe: verify_chain err={:?}", e);
        let mapped = match e {
            x509::X509Error::HostnameMismatch => TlsError::HostnameMismatch,
            x509::X509Error::Expired => TlsError::Expired,
            x509::X509Error::NotYetValid => TlsError::NotYetValid,
            x509::X509Error::NotTrusted => TlsError::NotTrusted,
            other => TlsError::Certificate(other),
        };
        return Err(close_with(&mut transport, mapped));
    }

    // CertificateVerify over the transcript through Certificate.
    let (scheme, signature) = match cert_verify {
        Some(v) => v,
        None => return Err(close_with(&mut transport, TlsError::NotTrusted)),
    };
    let mut cv_transcript = Sha256::new();
    cv_transcript.update(&client_hello);
    cv_transcript.update(&sh_message);
    cv_transcript.update(&encrypted[..encrypted.len().saturating_sub(0)]);
    let cv_th = cv_transcript.finalize();
    if let Err(e) = verify_certificate_verify(&certs[0], scheme, &signature, &cv_th) {
        return Err(close_with(&mut transport, e));
    }

    // ── Application keys from the transcript through server Finished ──
    let master = master_secret(&handshake_secret);
    let th_app = transcript.clone().finalize();
    let client_ap = derive_secret(&master, b"c ap traffic", &th_app);
    let server_ap = derive_secret(&master, b"s ap traffic", &th_app);
    let (cak, caiv) = traffic_keys(&client_ap);
    let (sak, saiv) = traffic_keys(&server_ap);
    let client_ap_keys = Keys::new(cak, caiv);
    let server_ap_keys = Keys::new(sak, saiv);

    // ── Client Finished ──
    let th_fin = transcript.clone().finalize();
    let mut client_finished_key = [0u8; 32];
    hkdf_expand_label(&client_hs, b"finished", &[], &mut client_finished_key)?;
    let verify_data = libcrypto::hmac_sha256(&client_finished_key, &th_fin);
    let finished = handshake_message(HS_FINISHED, &verify_data);
    transcript.update(&finished);
    let mut out = Vec::new();
    client_hs_keys.seal(CT_HANDSHAKE, &finished, &mut out)?;
    transport.write_all(&out)?;

    // Middlebox compatibility: a ChangeCipherSpec is allowed/ignored.
    let _ = client_hs_keys;

    Ok(TlsStream {
        transport,
        read_keys: server_ap_keys,
        write_keys: client_ap_keys,
        read_secret: server_ap,
        write_secret: client_ap,
        read_buf: Vec::new(),
        closed: false,
    })
}

fn send_handshake<T: Transport>(transport: &mut T, message: &[u8]) -> Result<(), TlsError> {
    let header = record_header(CT_HANDSHAKE, message.len());
    transport.write_all(&header)?;
    transport.write_all(message)
}

fn read_record<T: Transport>(transport: &mut T) -> Result<(u8, Vec<u8>), TlsError> {
    let mut header = [0u8; 5];
    read_exact(transport, &mut header)?;
    let len = u16::from_be_bytes([header[3], header[4]]) as usize;
    if len == 0 || len > MAX_RECORD {
        return Err(TlsError::RecordLimit);
    }
    let mut payload = alloc::vec![0u8; len];
    read_exact(transport, &mut payload)?;
    Ok((header[0], payload))
}

fn read_exact<T: Transport>(transport: &mut T, buf: &mut [u8]) -> Result<(), TlsError> {
    let mut off = 0usize;
    while off < buf.len() {
        match transport.read(&mut buf[off..])? {
            0 => return Err(TlsError::Closed),
            n => off += n,
        }
    }
    Ok(())
}

/// `close_notify` is the only alert that means a clean end of stream (#771).
fn is_close_notify(alert: &[u8]) -> bool {
    alert.len() >= 2 && alert[0] == 1 && alert[1] == 0
}

/// The record header of the record just read; `open` needs it as AAD. The
/// caller passes the payload, so rebuild the header from its length.
fn last_header(payload: &[u8]) -> [u8; 5] {
    record_header(CT_APPLICATION_DATA, payload.len())
}

/// `traffic upd` step for a TLS 1.3 application secret (RFC 8446 §7.2).
fn update_traffic_secret(secret: &mut [u8; 32], keys: &mut Keys) -> Result<(), TlsError> {
    let mut next = [0u8; 32];
    hkdf_expand_label(secret, b"traffic upd", &[], &mut next)?;
    *secret = next;
    let (key, iv) = traffic_keys(secret);
    *keys = Keys::new(key, iv);
    Ok(())
}

/// Validate EncryptedExtensions: only the empty `server_name` acknowledgment
/// and an ALPN selection of `http/1.1` (the only protocol we offer) are
/// accepted; anything unsolicited is a protocol error (RFC 8446 §4.2).
fn parse_encrypted_extensions(body: &[u8]) -> Result<(), TlsError> {
    if body.len() < 2 {
        return Err(TlsError::Protocol);
    }
    let len = u16::from_be_bytes([body[0], body[1]]) as usize;
    if body.len() != 2 + len {
        return Err(TlsError::Protocol);
    }
    let end = 2 + len;
    let mut pos = 2usize;
    while pos < end {
        if pos + 4 > end {
            return Err(TlsError::Protocol);
        }
        let ext_type = u16::from_be_bytes([body[pos], body[pos + 1]]);
        let ext_len = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        if pos + ext_len > end {
            return Err(TlsError::Protocol);
        }
        let data = &body[pos..pos + ext_len];
        match ext_type {
            EXT_SERVER_NAME => {
                if !data.is_empty() {
                    return Err(TlsError::Protocol);
                }
            }
            // RFC 8446 §4.2.7: the server may advertise the groups it
            // supports in EncryptedExtensions.
            0x000a => {
                if data.len() < 2 || !data.len().is_multiple_of(2) {
                    return Err(TlsError::Protocol);
                }
                let list_len = u16::from_be_bytes([data[0], data[1]]) as usize;
                if list_len != data.len() - 2 {
                    return Err(TlsError::Protocol);
                }
            }
            EXT_ALPN => {
                if data.len() < 3 {
                    return Err(TlsError::Protocol);
                }
                let list_len = u16::from_be_bytes([data[0], data[1]]) as usize;
                let name_len = data[2] as usize;
                if list_len != data.len() - 2 || name_len == 0 || 3 + name_len != data.len() {
                    return Err(TlsError::Protocol);
                }
                if &data[3..] != b"http/1.1" {
                    return Err(TlsError::Protocol);
                }
            }
            _ => {
                probe!("probe: EE unsolicited extension {:#06x}", ext_type);
                return Err(TlsError::Protocol);
            }
        }
        pos += ext_len;
    }
    Ok(())
}

const MAX_CERT_CHAIN: usize = 8;
const MAX_CERTIFICATE_BYTES: usize = 48 * 1024;
const MAX_CERT_CHAIN_BYTES: usize = 128 * 1024;

fn parse_certificate_message(body: &[u8]) -> Result<Vec<Vec<u8>>, TlsError> {
    // context (u8 len, must be 0 for the server), certificate_list (u24 len),
    // entries: cert_data (u24 len) + extensions (u16 len).
    if body.len() < 4 || body[0] != 0 {
        return Err(TlsError::Protocol);
    }
    let list_len = ((body[1] as usize) << 16) | ((body[2] as usize) << 8) | body[3] as usize;
    if list_len > MAX_CERTIFICATE_BYTES || body.len() < 4 + list_len {
        return Err(TlsError::Protocol);
    }
    let mut pos = 4usize;
    let end = 4 + list_len;
    let mut chain = Vec::new();
    let mut total_bytes = 0usize;
    while pos < end {
        if chain.len() >= MAX_CERT_CHAIN || pos + 3 > end {
            return Err(TlsError::Protocol);
        }
        let len = ((body[pos] as usize) << 16)
            | ((body[pos + 1] as usize) << 8)
            | body[pos + 2] as usize;
        pos += 3;
        if len == 0 || len > MAX_CERTIFICATE_BYTES || pos + len > end {
            return Err(TlsError::Protocol);
        }
        total_bytes += len;
        if total_bytes > MAX_CERT_CHAIN_BYTES {
            return Err(TlsError::Protocol);
        }
        chain.push(body[pos..pos + len].to_vec());
        pos += len;
        // TLS 1.3 always carries the per-certificate extensions field.
        if pos + 2 > end {
            return Err(TlsError::Protocol);
        }
        let ext_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
        pos += 2;
        if pos + ext_len > end {
            return Err(TlsError::Protocol);
        }
        pos += ext_len;
    }
    Ok(chain)
}

/// Parse a CertificateVerify body, rejecting truncated or oversized lengths
/// before touching the slice (#769).
fn parse_certificate_verify(body: &[u8]) -> Result<(u16, Vec<u8>), TlsError> {
    if body.len() < 4 {
        return Err(TlsError::Protocol);
    }
    let scheme = u16::from_be_bytes([body[0], body[1]]);
    let len = u16::from_be_bytes([body[2], body[3]]) as usize;
    if len == 0 || body.len() != 4 + len {
        return Err(TlsError::Protocol);
    }
    Ok((scheme, body[4..].to_vec()))
}

fn verify_certificate_verify(
    leaf: &Certificate<'_>,
    scheme: u16,
    signature: &[u8],
    transcript_hash: &[u8],
) -> Result<(), TlsError> {
    let mut content = Vec::with_capacity(64 + 34 + 1 + 32);
    content.extend_from_slice(&[0x20u8; 64]);
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(transcript_hash);

    // The leaf SPKI is re-parsed by the x509 module.
    match scheme {
        handshake::SIG_RSA_PSS_RSAE_SHA256 => {
            let key = x509::rsa_public_key(leaf.spki).map_err(|_| TlsError::UnsupportedSignature)?;
            key.verify_pss_sha256(&content, signature, 32)
                .map_err(|_| TlsError::NotTrusted)
        }
        handshake::SIG_ECDSA_SECP256R1_SHA256 | handshake::SIG_ECDSA_SECP384R1_SHA384 => {
            let (x, y) = if scheme == handshake::SIG_ECDSA_SECP384R1_SHA384 {
                x509::p384_public_key(leaf.spki)
            } else {
                x509::p256_public_key(leaf.spki)
            }
            .map_err(|_| TlsError::UnsupportedSignature)?;
            let mut der = der::Der::new(signature);
            let mut seq = der.expect_sequence().map_err(|_| TlsError::BadRecord)?;
            let r = der::integer_bytes(&seq.next_tlv().map_err(|_| TlsError::BadRecord)?)
                .map_err(|_| TlsError::BadRecord)?;
            let s = der::integer_bytes(&seq.next_tlv().map_err(|_| TlsError::BadRecord)?)
                .map_err(|_| TlsError::BadRecord)?;
            let result = if scheme == handshake::SIG_ECDSA_SECP384R1_SHA384 {
                libcrypto::verify_p384_sha384(&x, &y, &content, r, s)
            } else {
                libcrypto::verify_p256_sha256(&x, &y, &content, r, s)
            };
            result.map_err(|_| TlsError::NotTrusted)
        }
        _ => Err(TlsError::UnsupportedSignature),
    }
}

fn close_with<T: Transport>(transport: &mut T, err: TlsError) -> TlsError {
    transport.close();
    err
}

impl<T: Transport> TlsStream<T> {
    /// Read application data (decrypting records as needed).
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, TlsError> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.read_buf.is_empty() {
                let n = self.read_buf.len().min(out.len());
                out[..n].copy_from_slice(&self.read_buf[..n]);
                self.read_buf.drain(..n);
                return Ok(n);
            }
            if self.closed {
                return Ok(0);
            }
            let (content_type, payload) = read_record(&mut self.transport)?;
            match content_type {
                CT_ALERT => {
                    if is_close_notify(&payload) {
                        self.closed = true;
                        self.transport.close();
                        return Ok(0);
                    }
                    return Err(self.abort());
                }
                CT_APPLICATION_DATA => {}
                record::CT_CHANGE_CIPHER_SPEC => continue,
                _ => return Err(TlsError::Protocol),
            }
            let (inner_type, plaintext) =
                self.read_keys.open(&last_header(&payload), &payload)?;
            match inner_type {
                CT_ALERT => {
                    if is_close_notify(&plaintext) {
                        self.closed = true;
                        self.transport.close();
                        return Ok(0);
                    }
                    return Err(self.abort());
                }
                CT_HANDSHAKE => {
                    let mut hs = HandshakeReader::new();
                    hs.push(&plaintext)?;
                    while let Some((msg_type, body)) = hs.next_message()? {
                        match msg_type {
                            HS_KEY_UPDATE => {
                                if body.len() != 1 || body[0] > 1 {
                                    return Err(TlsError::Protocol);
                                }
                                update_traffic_secret(&mut self.read_secret, &mut self.read_keys)?;
                                if body[0] == 1 {
                                    // RFC 8446 §4.6.3: the KeyUpdate response is
                                    // protected with the current write keys; only
                                    // subsequent records use the next generation.
                                    let msg = handshake_message(HS_KEY_UPDATE, &[0]);
                                    let mut out = Vec::new();
                                    self.write_keys.seal(CT_HANDSHAKE, &msg, &mut out)?;
                                    self.transport.write_all(&out)?;
                                    update_traffic_secret(
                                        &mut self.write_secret,
                                        &mut self.write_keys,
                                    )?;
                                }
                            }
                            // Resumption is not implemented.
                            HS_NEW_SESSION_TICKET => {}
                            _ => return Err(TlsError::Protocol),
                        }
                    }
                    continue;
                }
                CT_APPLICATION_DATA => self.read_buf = plaintext,
                _ => return Err(TlsError::Protocol),
            }
        }
    }

    /// Answer a fatal alert with `close_notify` and surface the failure.
    fn abort(&mut self) -> TlsError {
        let mut out = Vec::new();
        if self.write_keys.seal(CT_ALERT, &[0x01, 0x00], &mut out).is_ok() {
            let _ = self.transport.write_all(&out);
        }
        self.closed = true;
        self.transport.close();
        TlsError::Alert
    }

    /// Encrypt and send application data, splitting it into records of at
    /// most [`record::MAX_PLAINTEXT`] bytes (#770).
    pub fn write_all(&mut self, data: &[u8]) -> Result<(), TlsError> {
        for chunk in data.chunks(record::MAX_PLAINTEXT) {
            let mut out = Vec::with_capacity(chunk.len() + 64);
            self.write_keys.seal(CT_APPLICATION_DATA, chunk, &mut out)?;
            self.transport.write_all(&out)?;
        }
        Ok(())
    }

    /// Send `close_notify` and close the transport.
    pub fn close(mut self) {
        let mut out = Vec::new();
        if self.write_keys.seal(CT_ALERT, &[0x01, 0x00], &mut out).is_ok() {
            let _ = self.transport.write_all(&out);
        }
        self.transport.close();
    }
}

/// Re-exported for tests and callers that need the signature scheme names.
pub use handshake::{
    SIG_ECDSA_SECP256R1_SHA256, SIG_ECDSA_SECP384R1_SHA384, SIG_RSA_PKCS1_SHA256,
    SIG_RSA_PSS_RSAE_SHA256,
};
/// Re-exported clock trait (the design's `Clock`).
pub use libclock::Clock;
pub use x509::{Host, X509Error};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const X25519_BASE_TEST: [u8; 32] = [
        9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0,
    ];

    struct FixedRng;
    impl Rng for FixedRng {
        fn fill(&mut self, buf: &mut [u8]) -> Result<(), TlsError> {
            buf.fill(0x11);
            Ok(())
        }
    }

    struct FixedClock;
    impl Clock for FixedClock {
        fn now_unix(&self) -> Option<i64> {
            Some(1_700_000_000)
        }
    }

    #[derive(Clone, Copy)]
    enum Mode {
        TruncatedCv,
        OversizedCv,
        HugeCertificate,
        MessageFlood,
        SessionMismatch,
    }

    /// Scripted TLS server: builds a valid ServerHello for the client's
    /// key_share and then replays the requested malformed handshake (#769).
    struct Scripted {
        mode: Mode,
        responses: Vec<Vec<u8>>,
        index: usize,
        pending: Vec<u8>,
        built: bool,
    }

    impl Scripted {
        fn new(mode: Mode) -> Self {
            Scripted { mode, responses: Vec::new(), index: 0, pending: Vec::new(), built: false }
        }

        fn build(&mut self, client_hello: &[u8]) -> Result<(), TlsError> {
            let body = client_hello.get(4..).ok_or(TlsError::Protocol)?;
            let mut p = 2 + 32;
            let sid_len = *body.get(p).ok_or(TlsError::Protocol)? as usize;
            let sid = body.get(p + 1..p + 1 + sid_len).ok_or(TlsError::Protocol)?;
            p += 1 + sid_len;
            let cs_len = u16::from_be_bytes([*body.get(p).ok_or(TlsError::Protocol)?, *body.get(p + 1).ok_or(TlsError::Protocol)?]) as usize;
            p += 2 + cs_len;
            let comp_len = *body.get(p).ok_or(TlsError::Protocol)? as usize;
            p += 1 + comp_len;
            let ext_len = u16::from_be_bytes([*body.get(p).ok_or(TlsError::Protocol)?, *body.get(p + 1).ok_or(TlsError::Protocol)?]) as usize;
            p += 2;
            let ext = body.get(p..p + ext_len).ok_or(TlsError::Protocol)?;

            let mut client_public = None;
            let mut i = 0usize;
            while i + 4 <= ext.len() {
                let ty = u16::from_be_bytes([ext[i], ext[i + 1]]);
                let len = u16::from_be_bytes([ext[i + 2], ext[i + 3]]) as usize;
                i += 4;
                if i + len > ext.len() {
                    return Err(TlsError::Protocol);
                }
                if ty == 0x0033 && len >= 36 {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(&ext[i + 4..i + 36]);
                    client_public = Some(key);
                }
                i += len;
            }
            let client_public = client_public.ok_or(TlsError::Protocol)?;

            let server_private = [7u8; 32];
            let server_public = x25519(&server_private, &X25519_BASE_TEST);
            let shared = x25519(&server_private, &client_public);

            let mut sh = vec![0x03, 0x03];
            sh.extend_from_slice(&[0x5a; 32]);
            if matches!(self.mode, Mode::SessionMismatch) {
                sh.push(0);
            } else {
                sh.push(sid_len as u8);
                sh.extend_from_slice(sid);
            }
            sh.extend_from_slice(&SUITE_CHACHA20_POLY1305_SHA256.to_be_bytes());
            sh.push(0); // compression
            let mut exts = Vec::new();
            exts.extend_from_slice(&[0x00, 0x2b, 0x00, 0x02, 0x03, 0x04]);
            exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
            exts.extend_from_slice(&server_public);
            sh.extend_from_slice(&(exts.len() as u16).to_be_bytes());
            sh.extend_from_slice(&exts);

            let sh_msg = handshake_message(HS_SERVER_HELLO, &sh);
            let mut rec = Vec::new();
            rec.extend_from_slice(&record_header(CT_HANDSHAKE, sh_msg.len()));
            rec.extend_from_slice(&sh_msg);
            self.responses.push(rec);

            let mut transcript = Sha256::new();
            transcript.update(body);
            let th = transcript.finalize();
            let early = extract_zero_salt(&[0u8; 32]);
            let handshake_secret = derive_handshake_secret(&early, &shared);
            let server_hs = derive_secret(&handshake_secret, b"s hs traffic", &th);
            let (key, iv) = traffic_keys(&server_hs);
            let mut keys = Keys::new(key, iv);

            let send = |msg: Vec<u8>, keys: &mut Keys, out: &mut Vec<Vec<u8>>| -> Result<(), TlsError> {
                let mut rec = Vec::new();
                keys.seal(CT_HANDSHAKE, &msg, &mut rec)?;
                out.push(rec);
                Ok(())
            };

            match self.mode {
                Mode::TruncatedCv => {
                    send(handshake_message(HS_ENCRYPTED_EXTENSIONS, &[0, 0]), &mut keys, &mut self.responses)?;
                    send(handshake_message(HS_CERTIFICATE, &certificate_body(&[&[0x30, 0x00]])), &mut keys, &mut self.responses)?;
                    send(
                        handshake_message(HS_CERTIFICATE_VERIFY, &[0x08, 0x04, 0x00, 0x10, 0xaa, 0xbb]),
                        &mut keys,
                        &mut self.responses,
                    )?;
                }
                Mode::OversizedCv => {
                    send(handshake_message(HS_ENCRYPTED_EXTENSIONS, &[0, 0]), &mut keys, &mut self.responses)?;
                    send(handshake_message(HS_CERTIFICATE, &certificate_body(&[&[0x30, 0x00]])), &mut keys, &mut self.responses)?;
                    send(
                        handshake_message(HS_CERTIFICATE_VERIFY, &[0x08, 0x04, 0xff, 0xff, 0x00]),
                        &mut keys,
                        &mut self.responses,
                    )?;
                }
                Mode::HugeCertificate => {
                    send(handshake_message(HS_ENCRYPTED_EXTENSIONS, &[0, 0]), &mut keys, &mut self.responses)?;
                    // list_len = 1 MB but the body is tiny: the parser must
                    // reject the declared size before allocating.
                    let body = [0u8, 0x0f, 0x42, 0x40];
                    send(handshake_message(HS_CERTIFICATE, &body), &mut keys, &mut self.responses)?;
                }
                Mode::MessageFlood => {
                    for _ in 0..200 {
                        send(handshake_message(HS_ENCRYPTED_EXTENSIONS, &[0, 0]), &mut keys, &mut self.responses)?;
                    }
                }
                Mode::SessionMismatch => {
                    send(handshake_message(HS_ENCRYPTED_EXTENSIONS, &[0, 0]), &mut keys, &mut self.responses)?;
                }
            }
            Ok(())
        }
    }

    fn certificate_body(ders: &[&[u8]]) -> Vec<u8> {
        let mut list = Vec::new();
        for der in ders {
            let len = (der.len() as u32).to_be_bytes();
            list.extend_from_slice(&len[1..]);
            list.extend_from_slice(der);
            list.extend_from_slice(&[0, 0]);
        }
        let mut body = vec![0u8];
        let len = (list.len() as u32).to_be_bytes();
        body.extend_from_slice(&len[1..]);
        body.extend_from_slice(&list);
        body
    }

    impl Transport for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, TlsError> {
            if self.pending.is_empty() {
                if self.index >= self.responses.len() {
                    return Err(TlsError::Closed);
                }
                self.pending = self.responses[self.index].clone();
                self.index += 1;
            }
            let n = buf.len().min(self.pending.len());
            buf[..n].copy_from_slice(&self.pending[..n]);
            self.pending.drain(..n);
            Ok(n)
        }

        fn write_all(&mut self, data: &[u8]) -> Result<(), TlsError> {
            if !self.built {
                self.build(data)?;
                self.built = true;
            }
            Ok(())
        }

        fn close(&mut self) {}
    }

    fn run_scripted(mode: Mode) -> TlsError {
        let mut rng = FixedRng;
        let cfg = ClientConfig {
            roots: &[],
            clock: &FixedClock,
            rng: &mut rng,
            server_name: Some("localhost"),
            host: Host::Dns("localhost"),
        };
        match connect(Scripted::new(mode), cfg) {
            Ok(_) => panic!("handshake unexpectedly succeeded"),
            Err(e) => e,
        }
    }

    #[test]
    fn scripted_truncated_certificate_verify_is_protocol() {
        assert_eq!(run_scripted(Mode::TruncatedCv), TlsError::Protocol);
    }

    #[test]
    fn scripted_oversized_certificate_verify_is_protocol() {
        assert_eq!(run_scripted(Mode::OversizedCv), TlsError::Protocol);
    }

    #[test]
    fn scripted_huge_certificate_is_protocol() {
        assert_eq!(run_scripted(Mode::HugeCertificate), TlsError::Protocol);
    }

    #[test]
    fn scripted_session_id_mismatch_is_protocol() {
        assert_eq!(run_scripted(Mode::SessionMismatch), TlsError::Protocol);
    }

    #[test]
    fn scripted_message_flood_is_protocol() {
        assert_eq!(run_scripted(Mode::MessageFlood), TlsError::Protocol);
    }

    #[test]
    fn encrypted_extensions_accept_the_offered_alpn() {
        let mut body = vec![0, 15, 0x00, 0x10, 0, 11, 0, 9, 8];
        body.extend_from_slice(b"http/1.1");
        assert_eq!(parse_encrypted_extensions(&body), Ok(()));
        // Empty server_name acknowledgment.
        assert_eq!(parse_encrypted_extensions(&[0, 4, 0x00, 0x00, 0, 0]), Ok(()));
    }

    #[test]
    fn encrypted_extensions_reject_h2_and_unsolicited_extensions() {
        let mut h2 = vec![0, 9, 0x00, 0x10, 0, 5, 0, 3, 2];
        h2.extend_from_slice(b"h2");
        assert_eq!(parse_encrypted_extensions(&h2), Err(TlsError::Protocol));
        // Unknown extension type.
        assert_eq!(
            parse_encrypted_extensions(&[0, 4, 0x00, 0x2b, 0, 0]),
            Err(TlsError::Protocol)
        );
        // Truncated extension list.
        assert_eq!(parse_encrypted_extensions(&[0, 8, 0x00, 0x10]), Err(TlsError::Protocol));
    }

    #[test]
    fn rejects_pkcs1_certificate_verify_in_tls13() {
        let fixtures = x509_fixtures::fixtures();
        let leaf = x509::parse_certificate(&fixtures.leaf_rsa).expect("leaf");
        assert_eq!(
            verify_certificate_verify(&leaf, SIG_RSA_PKCS1_SHA256, &[], &[0u8; 32]),
            Err(TlsError::UnsupportedSignature)
        );
    }

    #[test]
    fn key_update_rotates_the_read_keys() {
        let secret = [5u8; 32];
        let (key, iv) = traffic_keys(&secret);
        let mut server = Keys::new(key, iv);
        let mut next = [0u8; 32];
        hkdf_expand_label(&secret, b"traffic upd", &[], &mut next).unwrap();
        let (next_key, next_iv) = traffic_keys(&next);
        let mut server_new = Keys::new(next_key, next_iv);

        let mut bytes = Vec::new();
        let update = handshake_message(HS_KEY_UPDATE, &[0]);
        server.seal(CT_HANDSHAKE, &update, &mut bytes).unwrap();
        server_new
            .seal(CT_APPLICATION_DATA, b"after upgrade", &mut bytes)
            .unwrap();

        let mut stream = TlsStream {
            transport: ReadTransport { input: bytes, pos: 0, out: Vec::new() },
            read_keys: Keys::new(key, iv),
            write_keys: Keys::new([3u8; 32], [3u8; 12]),
            read_secret: secret,
            write_secret: [3u8; 32],
            read_buf: Vec::new(),
            closed: false,
        };
        let mut buf = [0u8; 32];
        assert_eq!(stream.read(&mut buf), Ok(13));
        assert_eq!(&buf[..13], b"after upgrade");
    }

    #[test]
    fn key_update_response_uses_current_write_keys_then_rotates() {
        let read_secret = [5u8; 32];
        let write_secret = [7u8; 32];
        let (read_key, read_iv) = traffic_keys(&read_secret);
        let (write_key, write_iv) = traffic_keys(&write_secret);
        let mut server_write = Keys::new(read_key, read_iv);
        let mut bytes = Vec::new();
        let update = handshake_message(HS_KEY_UPDATE, &[1]);
        server_write.seal(CT_HANDSHAKE, &update, &mut bytes).unwrap();
        let mut next_read = [0u8; 32];
        hkdf_expand_label(&read_secret, b"traffic upd", &[], &mut next_read).unwrap();
        let (next_read_key, next_read_iv) = traffic_keys(&next_read);
        Keys::new(next_read_key, next_read_iv)
            .seal(CT_APPLICATION_DATA, b"x", &mut bytes)
            .unwrap();

        let mut stream = TlsStream {
            transport: ReadTransport { input: bytes, pos: 0, out: Vec::new() },
            read_keys: Keys::new(read_key, read_iv),
            write_keys: Keys::new(write_key, write_iv),
            read_secret,
            write_secret,
            read_buf: Vec::new(),
            closed: false,
        };
        let mut buf = [0u8; 32];
        assert_eq!(stream.read(&mut buf), Ok(1));
        assert_eq!(&buf[..1], b"x");
        let response = stream.transport.out.clone();
        assert!(!response.is_empty());
        let header: [u8; 5] = response[..5].try_into().unwrap();
        let mut server_read = Keys::new(write_key, write_iv);
        let (ct, plain) = server_read.open(&header, &response[5..]).unwrap();
        assert_eq!(ct, CT_HANDSHAKE);
        assert_eq!(plain, handshake_message(HS_KEY_UPDATE, &[0]));
        // Subsequent client records use the rotated generation.
        stream.write_all(b"next").unwrap();
        let rotated = &stream.transport.out[response.len()..];
        let mut next = [0u8; 32];
        hkdf_expand_label(&write_secret, b"traffic upd", &[], &mut next).unwrap();
        let (next_key, next_iv) = traffic_keys(&next);
        let header: [u8; 5] = rotated[..5].try_into().unwrap();
        let (ct, plain) = Keys::new(next_key, next_iv).open(&header, &rotated[5..]).unwrap();
        assert_eq!(ct, CT_APPLICATION_DATA);
        assert_eq!(plain, b"next");
    }

    #[test]
    fn certificate_chain_total_bytes_are_bounded() {
        // Three 45 KiB certificates exceed the 128 KiB chain budget while each
        // one is still under the per-certificate limit.
        let der = vec![0u8; 45 * 1024];
        let mut list = Vec::new();
        for _ in 0..3 {
            let len = (der.len() as u32).to_be_bytes();
            list.extend_from_slice(&len[1..]);
            list.extend_from_slice(&der);
            list.extend_from_slice(&[0, 0]);
        }
        let mut body = vec![0u8];
        let len = (list.len() as u32).to_be_bytes();
        body.extend_from_slice(&len[1..]);
        body.extend_from_slice(&list);
        assert_eq!(parse_certificate_message(&body), Err(TlsError::Protocol));
    }

    #[test]
    fn certificate_chain_is_bounded_while_parsing() {
        let mut certs: Vec<&[u8]> = Vec::new();
        let der = [0x30u8, 0x00];
        for _ in 0..9 {
            certs.push(&der);
        }
        assert_eq!(parse_certificate_message(&certificate_body(&certs)), Err(TlsError::Protocol));
    }

    #[derive(Default)]
    struct Capture {
        out: Vec<u8>,
    }

    impl Transport for Capture {
        fn read(&mut self, _buf: &mut [u8]) -> Result<usize, TlsError> {
            Err(TlsError::Closed)
        }

        fn write_all(&mut self, data: &[u8]) -> Result<(), TlsError> {
            self.out.extend_from_slice(data);
            Ok(())
        }

        fn close(&mut self) {}
    }

    struct ReadTransport {
        input: Vec<u8>,
        pos: usize,
        out: Vec<u8>,
    }

    impl Transport for ReadTransport {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, TlsError> {
            if self.pos >= self.input.len() {
                return Err(TlsError::Closed);
            }
            let n = buf.len().min(self.input.len() - self.pos);
            buf[..n].copy_from_slice(&self.input[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }

        fn write_all(&mut self, data: &[u8]) -> Result<(), TlsError> {
            self.out.extend_from_slice(data);
            Ok(())
        }

        fn close(&mut self) {}
    }

    fn server_record(content_type: u8, data: &[u8]) -> Vec<u8> {
        let mut keys = Keys::new([9u8; 32], [9u8; 12]);
        let mut out = Vec::new();
        keys.seal(content_type, data, &mut out).unwrap();
        out
    }

    fn alert_stream(bytes: Vec<u8>) -> TlsStream<ReadTransport> {
        TlsStream {
            transport: ReadTransport { input: bytes, pos: 0, out: Vec::new() },
            read_keys: Keys::new([9u8; 32], [9u8; 12]),
            write_keys: Keys::new([3u8; 32], [3u8; 12]),
            read_secret: [9u8; 32],
            write_secret: [3u8; 32],
            read_buf: Vec::new(),
            closed: false,
        }
    }

    #[test]
    fn fatal_alert_is_an_error_not_eof() {
        let bytes = server_record(CT_ALERT, &[2, 0x50]);
        let mut stream = alert_stream(bytes);
        assert_eq!(stream.read(&mut [0u8; 8]), Err(TlsError::Alert));
        // The client answers with close_notify before closing.
        assert!(!stream.transport.out.is_empty());
    }

    #[test]
    fn close_notify_is_clean_eof() {
        let bytes = server_record(CT_ALERT, &[1, 0x00]);
        let mut stream = alert_stream(bytes);
        assert_eq!(stream.read(&mut [0u8; 8]), Ok(0));
    }

    #[test]
    fn partial_body_then_fatal_alert_errors() {
        let mut keys = Keys::new([9u8; 32], [9u8; 12]);
        let mut bytes = Vec::new();
        keys.seal(CT_APPLICATION_DATA, b"hello", &mut bytes).unwrap();
        keys.seal(CT_ALERT, &[2, 0x50], &mut bytes).unwrap();
        let mut stream = alert_stream(bytes);
        let mut buf = [0u8; 8];
        assert_eq!(stream.read(&mut buf), Ok(5));
        assert_eq!(&buf[..5], b"hello");
        assert_eq!(stream.read(&mut buf), Err(TlsError::Alert));
    }

    #[test]
    fn write_all_fragments_application_data() {
        use crate::record::MAX_PLAINTEXT;

        let mut stream = TlsStream {
            transport: Capture::default(),
            read_keys: Keys::new([0u8; 32], [0u8; 12]),
            write_keys: Keys::new([1u8; 32], [2u8; 12]),
            read_secret: [0u8; 32],
            write_secret: [1u8; 32],
            read_buf: Vec::new(),
            closed: false,
        };
        let data = vec![0x5a; MAX_PLAINTEXT + 1];
        stream.write_all(&data).unwrap();

        let out = &stream.transport.out;
        let mut decrypt = Keys::new([1u8; 32], [2u8; 12]);
        let mut pos = 0usize;
        let mut records = 0usize;
        let mut plain = Vec::new();
        while pos + 5 <= out.len() {
            let len = u16::from_be_bytes([out[pos + 3], out[pos + 4]]) as usize;
            let end = pos + 5 + len;
            assert!(end <= out.len());
            let header: [u8; 5] = out[pos..pos + 5].try_into().unwrap();
            let (ct, mut body) = decrypt.open(&header, &out[pos + 5..end]).unwrap();
            assert_eq!(ct, CT_APPLICATION_DATA);
            plain.append(&mut body);
            records += 1;
            pos = end;
        }
        assert_eq!(pos, out.len());
        assert_eq!(records, 2);
        assert_eq!(plain, data);
    }

    #[test]
    fn handshake_reader_enforces_limits() {
        use crate::handshake::{MAX_HANDSHAKE_BYTES, MAX_HANDSHAKE_MESSAGES};
        let mut reader = HandshakeReader::new();
        assert_eq!(reader.push(&vec![0u8; MAX_HANDSHAKE_BYTES + 1]), Err(TlsError::Protocol));

        let mut reader = HandshakeReader::new();
        let mut flood = Vec::new();
        for _ in 0..=MAX_HANDSHAKE_MESSAGES {
            flood.extend_from_slice(&handshake_message(HS_ENCRYPTED_EXTENSIONS, &[]));
        }
        reader.push(&flood).unwrap();
        let mut seen = 0;
        loop {
            match reader.next_message() {
                Ok(Some(_)) => seen += 1,
                Ok(None) => panic!("messages ended early"),
                Err(e) => {
                    assert_eq!(e, TlsError::Protocol);
                    break;
                }
            }
        }
        assert_eq!(seen, MAX_HANDSHAKE_MESSAGES);
    }
}
