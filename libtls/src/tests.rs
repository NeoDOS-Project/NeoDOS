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
    AllZeroKeyShare,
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
        let server_public = if matches!(self.mode, Mode::AllZeroKeyShare) {
            [0u8; 32]
        } else {
            x25519(&server_private, &X25519_BASE_TEST)
        };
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
            Mode::AllZeroKeyShare => {
                // The client must abort after deriving the shared secret.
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
fn scripted_all_zero_key_share_is_protocol() {
    // RFC 8446 §7.4.2: all-zero X25519 shared secret must abort.
    assert_eq!(run_scripted(Mode::AllZeroKeyShare), TlsError::Protocol);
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
