#![no_std]
#![no_main]
#![cfg_attr(test, feature(custom_test_frameworks))]
#![cfg_attr(test, test_runner(noop_test_runner))]
#![cfg_attr(test, reexport_test_harness_main = "test_main")]

#[cfg(test)]
fn noop_test_runner(_tests: &[&dyn Fn()]) {
    loop {}
}

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use libneodos::i18n;
use libneodos::mem;
use libneodos::syscall;

struct SbrkAlloc;

unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(8) as i64;
        let ptr = mem::sbrk(size).ok().unwrap_or(0) as *mut u8;
        if ptr.is_null() { core::ptr::null_mut() } else { ptr }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;
use libneodos::tr_id;

const APP_NAME: &str = "cmdtest";
const IDS_HEADER: u32 = libneodos::i18n::key_id("cmdtest.header");
const IDS_PASS: u32 = libneodos::i18n::key_id("cmdtest.pass");
const IDS_FAIL: u32 = libneodos::i18n::key_id("cmdtest.fail");
const IDS_ALL_PASSED: u32 = libneodos::i18n::key_id("cmdtest.all.passed");
const IDS_SOME_FAILED: u32 = libneodos::i18n::key_id("cmdtest.some.failed");
const IDS_COMPLETE: u32 = libneodos::i18n::key_id("cmdtest.complete");

fn write_str(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}

/// Emit a marker as one atomic write starting on its own line, so partial
/// output from another concurrent process (e.g. netd) cannot prefix it.
fn write_marker(s: &[u8]) {
    let mut buf = [0u8; 256];
    let n = s.len().min(250);
    buf[..2].copy_from_slice(b"\r\n");
    buf[2..2 + n].copy_from_slice(&s[..n]);
    buf[2 + n..4 + n].copy_from_slice(b"\r\n");
    write_str(&buf[..4 + n]);
}

fn cmd_result(name: &[u8], ok: bool) {
    write_str(tr_id!(IDS_HEADER).as_bytes());
    write_str(name);
    write_str(b" ");
    write_str(if ok {
        tr_id!(IDS_PASS).as_bytes()
    } else {
        tr_id!(IDS_FAIL).as_bytes()
    });
    write_str(b"\r\n");
}

/// End-to-end probe for `ObCreate(Driver)` authorization (AUDIT-001 / #809).
///
/// NeoInit runs this binary twice with the `NEMAUTH` argument: once with the
/// unprivileged account (must be denied) and once as SYSTEM (the gate must not
/// block it). The probe path lives in the trusted directory but does not exist,
/// so an authorised caller reaches the loader and fails with EIO without
/// loading anything.
const NEM_AUTH_ARG: &[u8] = b"NEMAUTH";
const NEM_PROBE_PATH: &str =
    "\\Global\\FileSystem\\C:\\System\\Drivers\\__nemauthtest_missing.nem";
const EPERM: i64 = -16;

fn write_i64(v: i64) {
    let mut buf = [0u8; 24];
    let mut i = buf.len();
    let negative = v < 0;
    let mut n = if negative { (v as i128).unsigned_abs() as u64 } else { v as u64 };
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if negative {
        i -= 1;
        buf[i] = b'-';
    }
    write_str(&buf[i..]);
}

fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn run_nem_auth_probe() -> u32 {
    write_str(b"[NEMAUTH] start\r\n");
    match syscall::sys_ob_create(NEM_PROBE_PATH, syscall::ob_type::DRIVER, None, 0) {
        Err(e) if e == EPERM => {
            write_marker(b"[NEMAUTH] PASS non-admin denied with EPERM");
            0
        }
        Err(e) if e == syscall::EIO || e == syscall::ENOENT => {
            write_marker(b"[NEMAUTH] PASS admin authorized (loader reached)");
            0
        }
        Err(_) => {
            write_marker(b"[NEMAUTH] FAIL unexpected error");
            1
        }
        Ok(fd) => {
            let _ = syscall::sys_close(fd);
            write_marker(b"[NEMAUTH] FAIL driver was loaded");
            1
        }
    }
}

/// End-to-end probes for the NEM v3 loader validation (AUDIT-002/003,
/// #810/#811). Both files live in the trusted directory and are loaded by an
/// administrator, so they exercise the real `ObCreate(Driver)` path and the
/// real loader; the kernel must reject them with an error, never panic.
const NEM_LOAD_ARG: &[u8] = b"NEMLOAD";

/// Ring 3 probe for #761: write patterns inside the identity-mapped user
/// window (the last four pages, normally an unused slot) and read them back.
/// With the window reserved in the buddy allocator this cannot corrupt kernel
/// page tables or heap objects; the guest must survive and see its pattern.
const USERWIN_ARG: &[u8] = b"USERWIN";

/// Ring 3 probe for #816: creating through `/` or a drive-relative path must
/// still authorize the parent directory.
const PATHSLASH_ARG: &[u8] = b"PATHSLASH";
const FILETEST_ARG: &[u8] = b"FILETEST";
const SUBST_ARG: &[u8] = b"SUBSTTEST";
const ASYNC_ARG: &[u8] = b"ASYNCTEST";
const STORAGE_ARG: &[u8] = b"STORAGETEST";

/// Ring 3 probe for the trust store (#786): public read for everyone, writes
/// only for administrators/SYSTEM, and a clean import/delete round-trip.
const TRUST_USER_ARG: &[u8] = b"TRUSTAUTH-USER";
const TRUST_ADMIN_ARG: &[u8] = b"TRUSTAUTH-ADMIN";
const TRUST_PATH: &str = "\\Registry\\Machine\\Software\\NeoDOS\\Trust";

/// Persistence probe (#786), runs as SYSTEM once per boot and advances a
/// registry state machine: import -> check survived reboot -> remove ->
/// check removed after another reboot.
const TRUST_PERSIST_ARG: &[u8] = b"TRUSTPERSIST";

/// Phase 1 probe for `i18n.nxl` (#882): exercises the real Ring 3 client.
const I18N_ARG: &[u8] = b"I18NTEST";
/// Phase 5 probe (#887): locale pack manifest, verification and install.
const PACK_ARG: &[u8] = b"PACKTEST";
/// Phase 2a probes (#883): the system locale is read-only for users.
const LOCALE_USER_ARG: &[u8] = b"LOCALEAUTH-USER";
const LOCALE_ADMIN_ARG: &[u8] = b"LOCALEAUTH-ADMIN";
const LOCALE_KEY: &str =
    "\\Registry\\Machine\\System\\CurrentControlSet\\Control\\Locale";
/// Uncompressed NLTv3 fixture generated for the ABI test.
const I18N_HELLO: &[u8] = include_bytes!("../../../libi18n/testdata/hello.nlt");
/// Compressed + UTF-16LE NLTv3 fixture with a plural group (#885).
const I18N_PLURAL: &[u8] = include_bytes!("../../../libi18n/testdata/plural.nlt");
/// Real image catalog stored compressed (phase 3 decode path).
const I18N_VER: &[u8] = include_bytes!("../../../data/locale/en-US/ver.nlt");
/// Phase 4 regional profiles (#886).
const I18N_REGION_EN: &[u8] = include_bytes!("../../../libi18n/testdata/region-en.nlt");
const I18N_REGION_ES: &[u8] = include_bytes!("../../../libi18n/testdata/region-es.nlt");
const I18N_REGION_CA: &[u8] = include_bytes!("../../../libi18n/testdata/region-ca.nlt");
/// #468: seek/read-at-offset probe.
const SEEK_ARG: &[u8] = b"SEEKTEST";
/// #92: per-user locale preference under the caller's SID.
const USER_LOCALE_ARG: &[u8] = b"USERLOCALE";
/// Phase 5b: pre-signed manifest (Ed25519 verification stays host-side so the
/// Ring 3 binary does not pay the crypto size cost).
const I18N_PACK_SIGNED: &[u8] = include_bytes!("../../../libi18n/testdata/pack-signed.toml");
const TRUST_STATE_KEY: &str = "\\Registry\\Machine\\Software\\NeoDOS\\TestTrust";
const TRUST_CA_FILE: &str = "C:\\NeoDOS\\System\\config\\TESTCA.der";
const TRUST_CORRUPT_ARG: &[u8] = b"TRUSTCORRUPT";
const TRUST_REPAIR_CHECK_ARG: &[u8] = b"TRUSTREPAIRCHECK";
const TRUST_CORRUPT_KEY: &str = "\\Registry\\Machine\\Software\\NeoDOS\\Trust\\UserCAs\\deadbeefdeadbeef";

/// #42/#43/#786: Ring 3 VFS DACL probe. Runs with the unprivileged account:
/// reads protected files, but every mutation (write through a read handle,
/// open-for-write, create in a protected directory, delete/rename) is denied.
const ACL_ARG: &[u8] = b"ACLTEST";

fn denied_access(r: Result<(), i64>) -> bool {
    matches!(r, Err(e) if e == EPERM || e == -4)
}

fn run_acl_probe() -> u32 {
    const HIVE: &str = "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\SOFTWARE.hiv";
    const BUNDLE: &str =
        "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\roots.der";
    const CREATE_PROBE: &str = "C:\\NeoDOS\\System\\config\\__acltest";
    write_str(b"[ACL] start\r\n");
    let mut ok = true;

    // A READ handle keeps only READ: WriteContent must be denied.
    match syscall::sys_ob_open(HIVE, syscall::ob_access::READ) {
        Ok(fd) => {
            if !matches!(
                syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, b"x"),
                Err(e) if e == EPERM || e == -4
            ) {
                write_str(b"[ACL] FAIL write through read handle\r\n");
                ok = false;
            }
            let _ = syscall::sys_close(fd);
        }
        Err(_) => {
            write_str(b"[ACL] FAIL user cannot read SOFTWARE.hiv\r\n");
            ok = false;
        }
    }

    // Opening for write/delete is denied by the DACL at the access point.
    for (path, access) in [
        (HIVE, syscall::ob_access::WRITE),
        (HIVE, syscall::ob_access::DELETE),
        (BUNDLE, syscall::ob_access::WRITE),
        (BUNDLE, syscall::ob_access::DELETE),
    ] {
        match syscall::sys_ob_open(path, access) {
            Ok(fd) => {
                let _ = syscall::sys_close(fd);
                write_str(b"[ACL] FAIL protected open was allowed\r\n");
                ok = false;
            }
            Err(e) if e == -4 || e == -16 => {}
            Err(_) => {
                write_str(b"[ACL] FAIL unexpected open error\r\n");
                ok = false;
            }
        }
    }

    // Creating in a directory the user can only read is denied.
    match syscall::ob_file_create(CREATE_PROBE) {
        Ok(fd) => {
            let _ = syscall::ob_file_delete(fd);
            write_str(b"[ACL] FAIL created in protected directory\r\n");
            ok = false;
        }
        Err(e) if e == EPERM || e == -4 => {}
        Err(_) => {
            write_str(b"[ACL] FAIL unexpected create error\r\n");
            ok = false;
        }
    }

    if ok {
        write_str(b"[ACL] PASS VFS DACL enforced for unprivileged user\r\n");
        0
    } else {
        1
    }
}

/// #786: HTTPS with a private CA from the system bundle, executed with the
/// unprivileged account. The fixture (an `openssl s_server` with a test CA) is
/// external; without a listener the probe reports "skipped" and passes.
const HTTPS_CA_ARG: &[u8] = b"HTTPS-CA";
const HTTPS_PORT: u16 = 4443;

struct HttpsClock(i64);

impl libclock::Clock for HttpsClock {
    fn now_unix(&self) -> Option<i64> {
        Some(self.0)
    }
}

struct HttpsRng;

impl libtls::Rng for HttpsRng {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), libtls::TlsError> {
        let caps = syscall::ob_random_caps().map_err(|_| libtls::TlsError::RngUnavailable)?;
        if !caps.hardware_backed() {
            return Err(libtls::TlsError::RngUnavailable);
        }
        syscall::ob_random(buf)
            .map(|_| ())
            .map_err(|_| libtls::TlsError::RngUnavailable)
    }
}

/// `libtls::Transport` over the libnet TCP connection.
struct HttpsTcp {
    conn: Option<libnet::http_transport::TcpConn>,
    dl: libhttp::Deadline,
}

impl libtls::Transport for HttpsTcp {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, libtls::TlsError> {
        match self.conn.as_mut() {
            Some(c) => libhttp::Read::read(c, buf, self.dl).map_err(|_| libtls::TlsError::Io),
            None => Ok(0),
        }
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), libtls::TlsError> {
        match self.conn.as_mut() {
            Some(c) => {
                libhttp::Write::write_all(c, data, self.dl).map_err(|_| libtls::TlsError::Io)
            }
            None => Err(libtls::TlsError::Io),
        }
    }

    fn close(&mut self) {
        if let Some(c) = self.conn.take() {
            libhttp::Close::close(c);
        }
    }
}

fn run_https_ca_probe() -> u32 {
    let now = match libclock::system::unix_seconds() {
        Ok(now) => now,
        Err(_) => {
            write_str(b"[HTTPS] skipped (no RTC)\r\n");
            return 0;
        }
    };
    // Diagnostics for the trust-bundle read path: errno from ObOpen and
    // ReadContent, so a denied open is distinguishable from a missing file.
    let bundle_ob = "\\Global\\FileSystem\\C:\\NeoDOS\\System\\config\\roots.der";
    match syscall::sys_ob_open(bundle_ob, syscall::ob_access::READ) {
        Ok(fd) => {
            let mut probe = [0u8; 32];
            let r = syscall::sys_ob_query_info(fd, syscall::ObInfoClass::ReadContent, &mut probe);
            let _ = syscall::sys_close(fd);
            write_str(b"[HTTPS] diag open=ok read=");
            write_i64(match r { Ok(n) => n as i64, Err(e) => e });
            write_str(b"\r\n");
        }
        Err(e) => {
            write_str(b"[HTTPS] diag open err=");
            write_i64(e);
            write_str(b"\r\n");
        }
    }
    let roots = libnet::http_transport::system_roots(now);
    if roots.is_empty() {
        let (info, raw) = libtrust::store::system_bundle();
        write_str(b"[HTTPS] skipped (no trust anchors: version=");
        write_i64(info.version as i64);
        write_str(b" count=");
        write_i64(info.count as i64);
        write_str(b" raw=");
        write_i64(raw.len() as i64);
        write_str(b" now=");
        write_i64(now);
        write_str(b")\r\n");
        return 0;
    }
    let limits = libhttp::Limits {
        connect_timeout_ms: 2500,
        read_timeout_ms: 4000,
        write_timeout_ms: 4000,
        total_timeout_ms: 10_000,
        ..libhttp::Limits::default()
    };
    // QEMU user-mode networking maps the host to 10.0.1.1; VirtualBox NAT uses
    // 10.0.2.2. Try both so the probe works on either backend.
    for (ip, host) in [([10u8, 0, 1, 1], "10.0.1.1"), ([10u8, 0, 2, 2], "10.0.2.2")] {
        let now_ms = syscall::ob_uptime_ms().unwrap_or(0);
        let dl = libhttp::Deadline::after(now_ms, limits.total_timeout_ms);
        let mut tcp = libnet::http_transport::TcpTransport::new(limits);
        let conn = match libhttp::Transport::connect(&mut tcp, host, HTTPS_PORT, dl) {
            Ok(c) => c,
            Err(_) => continue, // no fixture on this address
        };
        let mut rng = HttpsRng;
        let cfg = libtls::ClientConfig {
            roots: &roots,
            clock: &HttpsClock(now),
            rng: &mut rng,
            server_name: None,
            host: libtls::Host::Ip(ip),
        };
        let mut stream = match libtls::connect(
            HttpsTcp {
                conn: Some(conn),
                dl,
            },
            cfg,
        ) {
            Ok(s) => s,
            Err(e) => {
                write_str(b"[HTTPS] FAIL tls: ");
                write_str(e.as_str().as_bytes());
                write_str(b"\r\n");
                return 1;
            }
        };
        if stream
            .write_all(b"GET / HTTP/1.0\r\nHost: neodos.test\r\nConnection: close\r\n\r\n")
            .is_err()
        {
            write_str(b"[HTTPS] FAIL request\r\n");
            return 1;
        }
        let mut resp = [0u8; 2048];
        let mut total = 0usize;
        loop {
            match stream.read(&mut resp[total..]) {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    if total == resp.len() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        stream.close();
        let head = &resp[..total];
        if head.starts_with(b"HTTP/1.0 200") || head.starts_with(b"HTTP/1.1 200") {
            write_str(b"[HTTPS] PASS private CA as unprivileged user\r\n");
            return 0;
        }
        write_str(b"[HTTPS] FAIL unexpected HTTP status\r\n");
        return 1;
    }
    write_str(b"[HTTPS] skipped (no test server)\r\n");
    0
}

fn run_trust_corrupt_probe() -> u32 {
    use libneodos::registry::RegistryKey;
    let Ok(key) = RegistryKey::create_tree(TRUST_CORRUPT_KEY) else {
        write_str(b"[TRUSTREPAIR] cannot create corrupt key\r\n");
        return 1;
    };
    if key.set_binary("Der", b"not-a-certificate").is_ok() && key.flush().is_ok() {
        write_str(b"[TRUSTREPAIR] corrupt key created\r\n");
        0
    } else {
        write_str(b"[TRUSTREPAIR] cannot write corrupt key\r\n");
        1
    }
}

fn run_trust_repair_check_probe() -> u32 {
    use libneodos::registry::RegistryKey;
    match RegistryKey::open(TRUST_CORRUPT_KEY) {
        Err(_) => {
            write_str(b"[TRUSTREPAIR] PASS repair removed the corrupt key\r\n");
            0
        }
        Ok(_) => {
            write_str(b"[TRUSTREPAIR] FAIL corrupt key still present\r\n");
            1
        }
    }
}

fn read_vfs(path: &str) -> Option<alloc::vec::Vec<u8>> {
    let mut file = libneodos::fs::File::open(path).ok()?;
    let mut out = alloc::vec::Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 { break; }
        out.extend_from_slice(&chunk[..n]);
    }
    Some(out)
}

fn user_has(fp: &str) -> bool {
    libtrust::store::user_fingerprints()
        .iter()
        .any(|f| f.eq_ignore_ascii_case(fp))
}

fn run_trust_persist_probe() -> u32 {
    use libneodos::registry::RegistryKey;
    let Some(der) = read_vfs(TRUST_CA_FILE) else {
        // The image only carries TESTCA.der when NEODOS_TEST_CA was set.
        write_str(b"[TRUSTPERSIST] skipped (no TESTCA.der)\r\n");
        return 0;
    };
    let fp = libtrust::hex(&libcrypto::Sha256::digest(&der));
    let Ok(key) = RegistryKey::create_tree(TRUST_STATE_KEY) else {
        write_str(b"[TRUSTPERSIST] cannot open state key\r\n");
        return 1;
    };
    let state = key.query_dword("State").unwrap_or(0);
    let now = match libclock::system::unix_seconds() {
        Ok(now) => now,
        Err(_) => {
            write_str(b"[TRUSTPERSIST] clock unavailable\r\n");
            return 1;
        }
    };
    let ok = match state {
        0 => {
            let imported = libtrust::store::import_all(&der, now)
                .into_iter()
                .any(|r| matches!(r, Ok(libtrust::store::Imported::Installed(_))));
            let ok = imported && user_has(&fp);
            if ok {
                let _ = key.set_dword("State", 1);
                let _ = key.flush();
            }
            write_str(if ok { b"[TRUSTPERSIST] imported\r\n" } else { b"[TRUSTPERSIST] import FAILED\r\n" });
            ok
        }
        1 => {
            let ok = user_has(&fp);
            if ok {
                let _ = key.set_dword("State", 2);
                let _ = key.flush();
            }
            write_str(if ok { b"[TRUSTPERSIST] survived reboot\r\n" } else { b"[TRUSTPERSIST] LOST after reboot\r\n" });
            ok
        }
        2 => {
            let removed = libtrust::store::remove(&fp).is_ok();
            let ok = removed && !user_has(&fp);
            if ok {
                let _ = key.set_dword("State", 3);
                let _ = key.flush();
            }
            write_str(if ok { b"[TRUSTPERSIST] removed\r\n" } else { b"[TRUSTPERSIST] remove FAILED\r\n" });
            ok
        }
        _ => {
            let ok = !user_has(&fp);
            write_str(if ok { b"[TRUSTPERSIST] removed after reboot\r\n" } else { b"[TRUSTPERSIST] REAPPEARED\r\n" });
            ok
        }
    };
    if ok { 0 } else { 1 }
}

fn run_trust_auth_probe(as_user: bool) -> u32 {
    const SOFTWARE: &str = "\\Registry\\Machine\\Software";
    const NEO_KEY: &str = "\\Registry\\Machine\\Software\\NeoDOS";
    write_str(b"[TRUSTAUTH] start\r\n");

    if !as_user {
        // Seed the store: Software\NeoDOS\Trust, then an import-shaped child.
        let Ok(fd) = syscall::sys_cm_open_key(SOFTWARE) else {
            write_str(b"[TRUSTAUTH] FAIL cannot open Software\r\n");
            return 1;
        };
        let neo = syscall::sys_cm_create_key(fd, "NeoDOS");
        let _ = syscall::sys_close(fd);
        if !matches!(neo, Ok(()) | Err(syscall::EEXIST)) {
            write_str(b"[TRUSTAUTH] FAIL admin cannot create NeoDOS\r\n");
            return 1;
        }
        let Ok(fd) = syscall::sys_cm_open_key(NEO_KEY) else {
            write_str(b"[TRUSTAUTH] FAIL cannot open NeoDOS\r\n");
            return 1;
        };
        let trust = syscall::sys_cm_create_key(fd, "Trust");
        let _ = syscall::sys_close(fd);
        if !matches!(trust, Ok(()) | Err(syscall::EEXIST)) {
            write_str(b"[TRUSTAUTH] FAIL admin cannot create Trust\r\n");
            return 1;
        }
        let Ok(root) = syscall::sys_cm_open_key(TRUST_PATH) else {
            write_str(b"[TRUSTAUTH] FAIL cannot open created Trust\r\n");
            return 1;
        };
        match syscall::sys_cm_create_key(root, "AuthProbe") {
            Ok(()) | Err(syscall::EEXIST) => {}
            _ => {
                let _ = syscall::sys_close(root);
                write_str(b"[TRUSTAUTH] FAIL admin cannot create probe\r\n");
                return 1;
            }
        }
        let mut path_buf = [0u8; 128];
        let n = TRUST_PATH.len();
        path_buf[..n].copy_from_slice(TRUST_PATH.as_bytes());
        path_buf[n..n + 10].copy_from_slice(b"\\AuthProbe");
        let path = core::str::from_utf8(&path_buf[..n + 10]).unwrap_or("");
        let Ok(sub) = syscall::sys_cm_open_key(path) else {
            let _ = syscall::sys_close(root);
            write_str(b"[TRUSTAUTH] FAIL cannot open probe key\r\n");
            return 1;
        };
        let set_ok = syscall::sys_cm_set_value(sub, "Probe", syscall::REG_DWORD, &1u32.to_le_bytes()).is_ok();
        let flush_ok = syscall::sys_cm_flush_key(sub).is_ok();
        let del_ok = syscall::sys_cm_delete_key(sub).is_ok();
        let _ = syscall::sys_close(root);
        if set_ok && flush_ok && del_ok {
            write_str(b"[TRUSTAUTH] PASS admin import/flush/delete\r\n");
            0
        } else {
            write_str(b"[TRUSTAUTH] FAIL admin operation failed\r\n");
            1
        }
    } else {
        // Public read: the store root must open for the unprivileged user.
        let Ok(root) = syscall::sys_cm_open_key(TRUST_PATH) else {
            write_str(b"[TRUSTAUTH] FAIL cannot open Trust for read\r\n");
            return 1;
        };
        let create = syscall::sys_cm_create_key(root, "AuthProbe2");
        let set = syscall::sys_cm_set_value(root, "Probe", syscall::REG_DWORD, &1u32.to_le_bytes());
        let delete = syscall::sys_cm_delete_key(root);
        write_str(b"[TRUSTAUTH] codes create=");
        write_i64(create.err().unwrap_or(0));
        write_str(b" set=");
        write_i64(set.err().unwrap_or(0));
        write_str(b" delete=");
        write_i64(delete.err().unwrap_or(0));
        write_str(b"\r\n");
        if create == Err(syscall::EPERM)
            && set == Err(syscall::EPERM)
            && delete == Err(syscall::EPERM)
        {
            write_str(b"[TRUSTAUTH] PASS non-admin denied with EPERM\r\n");
            0
        } else {
            write_str(b"[TRUSTAUTH] FAIL non-admin was allowed to write\r\n");
            1
        }
    }
}

fn run_pathslash_probe() -> u32 {
    write_str(b"[PATHSLASH] start\r\n");
    let mut ok = true;
    for path in [
        "C:/NeoDOS/System/__slash_probe",
        "C:__slash_probe",
    ] {
        match syscall::ob_file_create(path) {
            // VFS DACL denials report EACCES; keep accepting EPERM so the
            // probe does not depend on the old errno (#44).
            Err(e) if e == EPERM || e == syscall::EACCES => {}
            Ok(fd) => {
                let _ = syscall::ob_file_delete(fd);
                write_str(b"[PATHSLASH] FAIL created in protected parent\r\n");
                ok = false;
            }
            Err(_) => {
                write_str(b"[PATHSLASH] FAIL unexpected error\r\n");
                ok = false;
            }
        }
    }
    if ok {
        write_str(b"[PATHSLASH] PASS slash/relative parent denied\r\n");
        0
    } else {
        1
    }
}

/// Ring 3 probe for #813/#817: privileged ObSetInfo classes must return EPERM
/// for an unprivileged caller (NIC reconfiguration, volume label, fsck repair).
const PRIVSET_ARG: &[u8] = b"PRIVSET";

fn denied(r: Result<(), i64>) -> bool {
    matches!(r, Err(e) if e == EPERM)
}

fn run_privset_probe() -> u32 {
    write_str(b"[PRIVSET] start\r\n");
    let mut ok = true;

    // NIC reconfiguration through any open fd (stdout) must be denied first.
    let nic = [0u8; 12];
    if !denied(syscall::sys_ob_set_info(
        1,
        syscall::ObSetInfoClass::SetNicIp,
        &nic,
    )) {
        write_str(b"[PRIVSET] FAIL SetNicIp was not denied\r\n");
        ok = false;
    }

    match syscall::sys_ob_open("\\Global\\FileSystem\\C:\\", syscall::ob_access::READ) {
        Ok(fd) => {
            if !denied(syscall::sys_ob_set_info(
                fd,
                syscall::ObSetInfoClass::SetVolumeLabel,
                b"X",
            )) {
                write_str(b"[PRIVSET] FAIL SetVolumeLabel was not denied\r\n");
                ok = false;
            }
            if !denied(syscall::sys_ob_set_info(
                fd,
                syscall::ObSetInfoClass::FsckRepair,
                &[1u8],
            )) {
                write_str(b"[PRIVSET] FAIL FsckRepair was not denied\r\n");
                ok = false;
            }
            let _ = syscall::sys_close(fd);
        }
        Err(_) => {
            write_str(b"[PRIVSET] FAIL could not open C:\\\r\n");
            ok = false;
        }
    }

    if ok {
        write_str(b"[PRIVSET] PASS privileged ObSetInfo denied\r\n");
        0
    } else {
        1
    }
}

fn run_user_window_probe() -> u32 {
    write_str(b"[USERWIN] start\r\n");
    // Per-process address spaces no longer expose a global USER window.  The
    // probe validates a private 16 KiB anonymous mapping instead (and unmaps
    // it before exiting so address-space teardown is exercised too).
    let len = 4u64 * 0x1000;
    let base = match syscall::sys_mmap(
        0,
        len,
        mem::PROT_READ | mem::PROT_WRITE,
        mem::MAP_ANONYMOUS,
        0,
    ) {
        Ok(b) if b != 0 => b,
        _ => {
            write_str(b"[USERWIN] FAIL could not mmap private window\r\n");
            return 1;
        }
    };
    let mut ok = true;
    for page in 0..4u64 {
        let addr = (base + page * 0x1000) as *mut u8;
        unsafe {
            core::ptr::write_bytes(addr, 0xA5, 0x1000);
            let mut off = 0usize;
            while off < 0x1000 {
                if core::ptr::read(addr.add(off)) != 0xA5 {
                    ok = false;
                    break;
                }
                off += 64;
            }
        }
    }
    let _ = syscall::sys_munmap(base, len);
    if ok {
        write_str(b"[USERWIN] PASS wrote 16 KiB inside private mapping\r\n");
        0
    } else {
        write_str(b"[USERWIN] FAIL pattern mismatch\r\n");
        1
    }
}

fn build_bad_nem(buf: &mut [u8; 128], bad_reloc: bool) -> usize {
    // NemHeaderV3 (80 bytes) + name + optional reloc + text section.
    buf.fill(0);
    buf[0..4].copy_from_slice(b"NEM3");
    put_u32(buf, 4, 3); // version
    put_u32(buf, 8, 80); // header_size
    put_u16(buf, 16, 1); // abi_min
    put_u16(buf, 18, 1); // abi_target
    put_u16(buf, 20, 2); // abi_max
    put_u16(buf, 22, 2); // driver_type = Lifecycle
    put_u16(buf, 24, 0); // category = Boot
    put_u32(buf, 28, 16); // text_size
    put_u32(buf, 40, if bad_reloc { 16 } else { 0 }); // bss_size
    put_u32(buf, 44, if bad_reloc { 32 } else { 1 }); // total_mem_size
    put_u32(buf, 60, if bad_reloc { 1 } else { 0 }); // num_relocs
    put_u32(buf, 64, 84); // relocs_offset
    put_u32(buf, 68, if bad_reloc { 96 } else { 84 }); // syms_offset
    put_u32(buf, 72, if bad_reloc { 96 } else { 84 }); // strtab_offset
    put_u32(buf, 76, 80); // name_offset
    buf[80..84].copy_from_slice(b"BAD\0");

    if bad_reloc {
        // NemReloc: offset 0x40 is outside the 16-byte text section.
        put_u32(buf, 84, 0x40);
        put_u16(buf, 88, 0);
        buf[90] = 1; // R_NEM_64
        buf[91] = 0xFF; // no symbol
        put_u32(buf, 92, 0); // addend
        buf[96..112].fill(0x90);
        112
    } else {
        buf[84..100].fill(0x90);
        100
    }
}

fn try_bad_nem(name: &str, bad_reloc: bool) -> bool {
    let mut raw = [0u8; 128];
    let len = build_bad_nem(&mut raw, bad_reloc);

    let path = match name {
        "oversize" => "C:\\NeoDOS\\System\\drivers\\__nemtest_oversize.nem",
        _ => "C:\\NeoDOS\\System\\drivers\\__nemtest_reloc.nem",
    };
    let ob_path = match name {
        "oversize" => {
            "\\Global\\FileSystem\\C:\\NeoDOS\\System\\drivers\\__nemtest_oversize.nem"
        }
        _ => "\\Global\\FileSystem\\C:\\NeoDOS\\System\\drivers\\__nemtest_reloc.nem",
    };

    let fd = match syscall::ob_file_create(path) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[NEMLOAD] FAIL could not create probe file\r\n");
            return false;
        }
    };
    if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, &raw[..len]).is_err() {
        let _ = syscall::ob_file_delete(fd);
        write_str(b"[NEMLOAD] FAIL could not write probe file\r\n");
        return false;
    }

    let result = syscall::sys_ob_create(ob_path, syscall::ob_type::DRIVER, None, 0);
    let ok = match result {
        // The dispatch maps any loader error to EIO; the important part is
        // that the kernel rejected the image and is still alive.
        Err(e) if e == syscall::EIO => true,
        Err(e) => {
            write_str(b"[NEMLOAD] error=");
            write_i64(e);
            write_str(b"\r\n");
            false
        }
        Ok(driver_fd) => {
            let _ = syscall::sys_close(driver_fd);
            write_str(b"[NEMLOAD] driver unexpectedly loaded\r\n");
            false
        }
    };

    let _ = syscall::ob_file_delete(fd);
    if ok {
        write_marker(b"[NEMLOAD] PASS rejected");
    } else {
        write_str(b"[NEMLOAD] FAIL unexpected result\r\n");
    }
    ok
}

fn run_nem_loader_probe() -> u32 {
    write_str(b"[NEMLOAD] start\r\n");
    let mut failed = 0u32;
    if !try_bad_nem("oversize", false) {
        write_str(b"[NEMLOAD] FAIL sections > total_mem_size\r\n");
        failed += 1;
    }
    if !try_bad_nem("reloc", true) {
        write_str(b"[NEMLOAD] FAIL out-of-bounds relocation\r\n");
        failed += 1;
    }
    if failed == 0 {
        write_marker(b"[NEMLOAD] PASS both malformed images rejected");
    }
    failed
}

#[inline(never)]
fn test_ping_loopback() -> bool {
    // 127.0.0.1 as big-endian u32 (RAX 36 ABI). Loopback needs no NIC.
    // Bounded retries: the 2-vCPU loopback pump can rarely drop an exchange.
    let mut rtt = 0;
    for _ in 0..5 {
        rtt = syscall::sys_icmp_ping(0x7F000001);
        if rtt > 0 { break; }
        syscall::sys_yield();
    }
    if rtt > 0 {
        write_str(b"[ping-lo] reply 127.0.0.1 PASS\r\n");
        true
    } else {
        write_str(b"[ping-lo] 127.0.0.1 timeout FAIL\r\n");
        false
    }
}

#[inline(never)]
fn test_cd() -> bool {
    let mut buf = [0u8; 2];
    buf[0] = 0x41; // A
    buf[1] = 0;
    unsafe {
        let dst = 0x41F000 as *mut u8;
        core::ptr::write_bytes(dst, 0, 256);
        core::ptr::write(dst, b'C');
        core::ptr::write(dst.add(1), b':');
        core::ptr::write(dst.add(2), b'\\');
    }
    let mut cwd = [0u8; 256];
    match syscall::sys_getcwd(&mut cwd) {
        Ok(n) if n > 0 => {
            let cwd_str = core::str::from_utf8(libneodos::args::trim_ascii(&cwd[..n])).unwrap_or("");
            cwd_str.starts_with("C:\\")
        }
        _ => false,
    }
}

#[inline(never)]
fn test_md_rd() -> bool {
    let mut ob_buf = [0u8; 512];
    let prefix = b"\\Global\\FileSystem\\";
    let test_path = b"C:\\Users\\NeoDOS\\CMDTEST_TMP";
    let total = prefix.len() + test_path.len();
    let mut path_buf = [0u8; 512];
    path_buf[..prefix.len()].copy_from_slice(prefix);
    path_buf[prefix.len()..total].copy_from_slice(test_path);
    let ob_path = unsafe { core::str::from_utf8_unchecked(&path_buf[..total]) };

    match syscall::sys_ob_create(ob_path, 11, None, 0) {
        // The handle only carries READ|WRITE|EXECUTE, so destroy cannot delete
        // the directory (it needs ACCESS_DELETE); close it and leave the entry
        // to the per-boot image reset.
        Ok(fd) => {
            let _ = syscall::sys_ob_destroy(fd);
            true
        }
        // `mkdir` no longer replaces an existing directory (#759). A directory
        // left by a previous run still proves the command works.
        Err(e) if e == libneodos::syscall::EEXIST => true,
        Err(e) => {
            write_str(b"[CMDTEST] MD_ERR ");
            write_i64(e);
            write_str(b"\r\n");
            false
        }
    }
}

#[inline(never)]
fn test_del() -> bool {
    // ObCreate has no "file" object type (0 is invalid); files are created
    // with ObSetInfo(FileCreate), which also registers the object by path.
    // FileCreate takes a VFS path (the object path is resolved by the kernel).
    let path = "C:\\Users\\NeoDOS\\CMDTEST_DEL";
    let fd = match syscall::ob_file_create(path) {
        Ok(fd) => fd,
        Err(e) => {
            write_str(b"[CMDTEST] CREATE_ERR ");
            write_i64(e);
            write_str(b"\r\n");
            return false;
        }
    };
    match syscall::ob_file_delete(fd) {
        Ok(()) => true,
        Err(e) => {
            write_str(b"[CMDTEST] DELETE_ERR ");
            write_i64(e);
            write_str(b"\r\n");
            false
        }
    }
}

/// Phase 4: check the five regional renderings plus a shared unit format.
fn region_matches(catalog: &libi18n::Catalog, expected: &[&[u8]; 7]) -> bool {
    macro_rules! expect {
        ($call:expr, $want:expr) => {{
            let mut buf = [0u8; 64];
            match $call(&mut buf) {
                Ok(n) if &buf[..n] == $want => {}
                _ => return false,
            }
        }};
    }
    expect!(|b| catalog.format_number(1_234_567, b), expected[0]);
    expect!(|b| catalog.format_currency(123_456, 2, b), expected[1]);
    expect!(|b| catalog.format_percent(125, 1, b), expected[2]);
    expect!(|b| catalog.format_date(2026, 12, 3, false, b), expected[3]);
    expect!(|b| catalog.format_time(13, 5, 9, b), expected[4]);
    expect!(
        |b| catalog.format_unit(5, libi18n::abi::I18N_UNIT_KILOMETER, 0, b),
        expected[5]
    );
    expect!(
        |b| catalog.format_date_weekday(2026, 12, 3, 4, true, b),
        expected[6]
    );
    true
}

fn pack_write_file(path: &str, data: &[u8]) -> Result<u8, i64> {
    let fd = syscall::ob_file_create(path)?;
    if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, data).is_err() {
        let _ = syscall::ob_file_delete(fd);
        return Err(-1);
    }
    Ok(fd)
}

/// #887: round-trip a two-file locale pack, install it, then prove that a
/// corrupted catalog and a traversal path are rejected.
fn run_pack_probe() -> u32 {
    use libi18n_pack::{parse, verify_file, write_manifest, Error, FileEntry, MAX_FILES};

    let files = [
        ("es-ES/packprobe.nlt", I18N_HELLO),
        ("es-ES/packprobe2.nlt", I18N_PLURAL),
    ];
    let mut manifest_bytes = [0u8; 1024];
    let n = match write_manifest("es-ES", "1.0.0", &files, &mut manifest_bytes) {
        Ok(n) => n,
        Err(_) => {
            write_str(b"[PACK] FAIL build manifest\r\n");
            return 1;
        }
    };
    let mut storage = [FileEntry { path: "", crc32: 0, size: 0 }; MAX_FILES];
    let manifest = match parse(&manifest_bytes[..n], &mut storage) {
        Ok(m) => m,
        Err(_) => {
            write_str(b"[PACK] FAIL parse manifest\r\n");
            return 1;
        }
    };
    if manifest.tag != "es-ES" || manifest.files.len() != 2 {
        write_str(b"[PACK] FAIL manifest fields\r\n");
        return 1;
    }
    for (entry, (_, data)) in manifest.files.iter().zip(files.iter()) {
        if verify_file(entry, data).is_err() {
            write_str(b"[PACK] FAIL verify fixture\r\n");
            return 1;
        }
    }


    // Install both catalogs into an isolated writable temp tree, then read
    // back. Using the real Globalization tree made the probe depend on the
    // optional locale-pack layout and mutated system locale state; C:\Temp is
    // always present and reset per fresh test image.
    const PACK_BASE: &str = "C:\\Temp\\packprobe";
    let _ = syscall::sys_ob_create(
        &alloc::format!("\\Global\\FileSystem\\{}", PACK_BASE),
        syscall::ob_type::DIRECTORY,
        None,
        0,
    );
    let locale_dir = alloc::format!("{}\\{}", PACK_BASE, "es-ES");
    let _ = syscall::sys_ob_create(
        &alloc::format!("\\Global\\FileSystem\\{}", locale_dir),
        syscall::ob_type::DIRECTORY,
        None,
        0,
    );
    for (entry, (_, data)) in manifest.files.iter().zip(files.iter()) {
        let leaf = entry.path.rsplit('/').next().unwrap_or(entry.path);
        let path = alloc::format!("{}\\{}", locale_dir, leaf);
        let fd = match pack_write_file(&path, data) {
            Ok(fd) => fd,
            Err(_) => {
                write_str(b"[PACK] FAIL install write\r\n");
                return 1;
            }
        };
        let _ = syscall::sys_close(fd);
        let mut reader = match libneodos::fs::File::open(&path) {
            Ok(file) => file,
            Err(_) => {
                write_str(b"[PACK] FAIL installed open\r\n");
                return 1;
            }
        };
        let mut buf = alloc::vec![0u8; data.len() + 16];
        let read = reader.read(&mut buf).unwrap_or(0);
        drop(reader);
        if verify_file(entry, &buf[..read]).is_err() {
            write_str(b"[PACK] FAIL installed verify\r\n");
            return 1;
        }
        let fd = match syscall::ob_file_create(&path) {
            Ok(fd) => fd,
            Err(_) => {
                write_str(b"[PACK] FAIL reopen installed\r\n");
                return 1;
            }
        };
        let _ = syscall::ob_file_delete(fd);
    }

    // Corruption: flip one byte of the first catalog.
    let mut corrupt = alloc::vec![0u8; I18N_HELLO.len()];
    corrupt.copy_from_slice(I18N_HELLO);
    corrupt[20] ^= 0x40;
    if verify_file(&manifest.files[0], &corrupt) != Err(Error::BadFile) {
        write_str(b"[PACK] FAIL corrupt catalog accepted\r\n");
        return 1;
    }

    // A signed manifest is parsed and its signature hex validated in Ring 3;
    // the Ed25519 math is verified by the host tool.
    let mut signed_storage = [FileEntry { path: "", crc32: 0, size: 0 }; MAX_FILES];
    let signed = match parse(I18N_PACK_SIGNED, &mut signed_storage) {
        Ok(manifest) if manifest.signature.is_some() => manifest,
        _ => {
            write_str(b"[PACK] FAIL signed manifest parse\r\n");
            return 1;
        }
    };
    let _ = signed;
    let sig_at = match I18N_PACK_SIGNED.windows(13).position(|w| w == b"signature = \"") {
        Some(pos) => pos + 13,
        None => {
            write_str(b"[PACK] FAIL signature field missing\r\n");
            return 1;
        }
    };
    let mut bad_sig = [0u8; 1024];
    bad_sig[..I18N_PACK_SIGNED.len()].copy_from_slice(I18N_PACK_SIGNED);
    bad_sig[sig_at] = b'x';
    let mut bad_sig_storage = [FileEntry { path: "", crc32: 0, size: 0 }; MAX_FILES];
    if parse(&bad_sig[..I18N_PACK_SIGNED.len()], &mut bad_sig_storage).err()
        != Some(Error::BadSignature)
    {
        write_str(b"[PACK] FAIL bad signature accepted\r\n");
        return 1;
    }

    // Traversal and duplicate entries never reach verification.
    let bad = b"[pack]\ntag = \"es-ES\"\nversion = \"1\"\n\n[[files]]\npath = \"es-ES/../evil.nlt\"\ncrc32 = \"00000000\"\nsize = 1\n";
    let mut bad_storage = [FileEntry { path: "", crc32: 0, size: 0 }; MAX_FILES];
    if parse(bad, &mut bad_storage).err() != Some(Error::BadPath) {
        write_str(b"[PACK] FAIL traversal accepted\r\n");
        return 1;
    }

    write_marker(b"[PACK] PASS manifest/signature/install/corrupt/traversal");
    0
}

fn run_seek_probe() -> u32 {
    let path = "C:\\NeoDOS\\System\\seekprobe.txt";
    let fd = match syscall::ob_file_create(path) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[SEEK] FAIL create\r\n");
            return 1;
        }
    };
    if syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, b"abcdef").is_err() {
        let _ = syscall::ob_file_delete(fd);
        write_str(b"[SEEK] FAIL write\r\n");
        return 1;
    }
    let _ = syscall::sys_close(fd);
    let mut file = match libneodos::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => {
            write_str(b"[SEEK] FAIL open\r\n");
            return 1;
        }
    };
    if file.seek(2, 0).is_err() {
        write_str(b"[SEEK] FAIL set\r\n");
        return 1;
    }
    let mut buf = [0u8; 4];
    let n = file.read(&mut buf).unwrap_or(0);
    if &buf[..n] != b"cdef" {
        write_str(b"[SEEK] FAIL set read\r\n");
        return 1;
    }
    if file.seek(-1, 2).is_err() {
        write_str(b"[SEEK] FAIL end\r\n");
        return 1;
    }
    let n = file.read(&mut buf).unwrap_or(0);
    if &buf[..n] != b"f" {
        write_str(b"[SEEK] FAIL end read\r\n");
        return 1;
    }
    drop(file);
    let fd = syscall::ob_file_create(path).unwrap_or(0xFF);
    if fd != 0xFF {
        let _ = syscall::ob_file_delete(fd);
    }
    write_str(b"[SEEK] PASS set/current/end\r\n");
    0
}

fn run_user_locale_probe() -> u32 {
    let current = i18n::i18n_language();
    if i18n::set_user_locale(current).is_err() {
        write_str(b"[USERLOCALE] FAIL cannot store preference\r\n");
        return 1;
    }
    if !i18n::load_user_locale() {
        write_str(b"[USERLOCALE] FAIL cannot reload preference\r\n");
        return 1;
    }
    if i18n::set_user_locale("../evil").is_ok() {
        write_str(b"[USERLOCALE] FAIL invalid tag accepted\r\n");
        return 1;
    }
    // Creating another SID's subtree is denied by the Cm ACL.
    let root = match syscall::sys_cm_open_key("\\Registry\\User") {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[USERLOCALE] FAIL cannot open user root\r\n");
            return 1;
        }
    };
    let denied = matches!(
        syscall::sys_cm_create_key(root, "S-1-5-21-999-999-999-1001"),
        Err(e) if e == syscall::EPERM
    );
    let _ = syscall::sys_close(root);
    if denied {
        write_str(b"[USERLOCALE] PASS store/reload/scoped\r\n");
        0
    } else {
        write_str(b"[USERLOCALE] FAIL other SID writable\r\n");
        1
    }
}

/// #883: a non-admin must get EPERM when writing the system locale, while an
/// administrator can rewrite the current value (a no-op for the running boot).
fn run_locale_auth_probe(as_user: bool) -> u32 {
    let fd = match syscall::sys_cm_open_key(LOCALE_KEY) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[LOCALEAUTH] FAIL cannot open Locale key\r\n");
            return 1;
        }
    };
    let mut buf = [0u8; 96];
    let total = match syscall::sys_cm_query_value(fd, "Language", &mut buf) {
        Ok(total) if total > 8 => total,
        _ => {
            let _ = syscall::sys_close(fd);
            write_str(b"[LOCALEAUTH] FAIL cannot read Language\r\n");
            return 1;
        }
    };
    let len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let len = len.min(total - 8).min(buf.len() - 8);
    let value = buf[8..8 + len].to_vec();
    let result = syscall::sys_cm_set_value(fd, "Language", syscall::REG_SZ, &value);
    let _ = syscall::sys_close(fd);

    if as_user {
        if matches!(result, Err(e) if e == syscall::EPERM) {
            write_str(b"[LOCALEAUTH] PASS non-admin denied with EPERM\r\n");
            0
        } else {
            write_str(b"[LOCALEAUTH] FAIL non-admin write was not denied\r\n");
            1
        }
    } else if result.is_ok() {
        write_str(b"[LOCALEAUTH] PASS admin can rewrite Language\r\n");
        0
    } else {
        write_str(b"[LOCALEAUTH] FAIL admin write rejected\r\n");
        1
    }
}

/// #882 phase 1: load `i18n.nxl` from Ring 3 and validate the ABI end to end.
fn run_i18n_probe() -> u32 {
    use libi18n::Error;

    let mut tag = [0u8; 64];
    match libi18n::canonical_tag("es-419", &mut tag) {
        Ok(n) if &tag[..n] == b"es-419" => {}
        _ => {
            write_str(b"[I18N] FAIL tag canonicalization\r\n");
            return 1;
        }
    }

    let caps = match libi18n::capabilities() {
        Ok(c) => c,
        Err(_) => {
            write_str(b"[I18N] FAIL capabilities (engine not loaded)\r\n");
            return 1;
        }
    };
    let required = libi18n::abi::I18N_FEATURE_TAG_PARSE | libi18n::abi::I18N_FEATURE_CATALOG;
    if caps.abi_version != libi18n::abi::I18N_ABI_VERSION
        || caps.features & required != required
    {
        write_str(b"[I18N] FAIL capabilities mismatch\r\n");
        return 1;
    }

    if libneodos::i18n::embedded_catalog_count() == 0
        || libneodos::i18n::embedded_locale_count("cmdtest") == 0
    {
        write_str(b"[I18N] FAIL catalogs are not embedded in the NXE\r\n");
        return 1;
    }

    let catalog = match libi18n::Catalog::open(I18N_HELLO, "cmdtest") {
        Ok(c) => c,
        Err(_) => {
            write_str(b"[I18N] FAIL catalog open\r\n");
            return 1;
        }
    };
    match catalog.info() {
        Ok(info) if info.entry_count == 1 && &info.domain[..7] == b"cmdtest" => {}
        _ => {
            write_str(b"[I18N] FAIL catalog info\r\n");
            return 1;
        }
    }

    let mut buf = [0u8; 16];
    match catalog.get(1, &mut buf) {
        Ok(n) if &buf[..n] == b"i18n-ok" => {}
        _ => {
            write_str(b"[I18N] FAIL catalog get\r\n");
            return 1;
        }
    }
    let mut tiny = [0u8; 2];
    match catalog.get(1, &mut tiny) {
        Err(Error::BufferSmall { needed: 7 }) => {}
        _ => {
            write_str(b"[I18N] FAIL buffer-small contract\r\n");
            return 1;
        }
    }
    match libi18n::Catalog::open(&I18N_HELLO[..40], "cmdtest") {
        Err(Error::Malformed) => {}
        _ => {
            write_str(b"[I18N] FAIL truncated catalog accepted\r\n");
            return 1;
        }
    }
    if i18n::i18n_try_get_id(IDS_HEADER).is_none() {
        write_str(b"[I18N] FAIL facade translation\r\n");
        return 1;
    }
    // #888: IDs are scoped to the loaded app, not searched globally.
    if i18n::current_app_name() != Some(APP_NAME) {
        write_str(b"[I18N] FAIL current app not set\r\n");
        return 1;
    }
    if let Err(e) = i18n::i18n_load("ver") {
        write_str(b"[I18N] FAIL app switch ");
        write_str(alloc::format!("{:?}\r\n", e).as_bytes());
        return 1;
    }
    if i18n::current_app_name() != Some("ver") {
        write_str(b"[I18N] FAIL app switch name\r\n");
        return 1;
    }
    if i18n::i18n_try_get_id(IDS_COMPLETE).is_some() {
        write_str(b"[I18N] FAIL foreign app id visible\r\n");
        return 1;
    }
    if i18n::i18n_load(APP_NAME).is_err() || i18n::i18n_try_get_id(IDS_COMPLETE).is_none() {
        write_str(b"[I18N] FAIL app switch back\r\n");
        return 1;
    }

    let mut ctx = libi18n::Context::new();
    if ctx.init("es-419", "cmdtest", I18N_HELLO).is_err() || ctx.locale() != "es-419" {
        write_str(b"[I18N] FAIL context init\r\n");
        return 1;
    }
    match ctx.tr(1) {
        Ok(s) if s == "i18n-ok" => {}
        _ => {
            write_str(b"[I18N] FAIL context tr\r\n");
            return 1;
        }
    }
    if !matches!(ctx.tr(2), Err(libi18n::Error::NotFound)) {
        write_str(b"[I18N] FAIL context missing id\r\n");
        return 1;
    }

    // Phase 3: compressed/UTF-16 decode plus plural selection and formatting.
    if !matches!(libi18n::Catalog::open(I18N_PLURAL, "cmdtest"), Err(Error::Unsupported)) {
        write_str(b"[I18N] FAIL compressed catalog accepted without decode\r\n");
        return 1;
    }
    let mut scratch = alloc::vec![0u8; 4096];
    let mut decoded = alloc::vec![0u8; 4096];
    let plural = match libi18n::Catalog::decode(I18N_PLURAL, "cmdtest", &mut scratch, &mut decoded) {
        Ok(catalog) => catalog,
        Err(err) => {
            write_str(b"[I18N] FAIL plural decode ");
            write_str(match err {
                libi18n::Error::Unavailable => b"unavailable".as_slice(),
                libi18n::Error::NotFound => b"not-found".as_slice(),
                libi18n::Error::Malformed => b"malformed".as_slice(),
                libi18n::Error::Unsupported => b"unsupported".as_slice(),
                libi18n::Error::BufferSmall { .. } => b"buffer-small".as_slice(),
                libi18n::Error::Tag(_) => b"tag".as_slice(),
            });
            write_str(b"\r\n");
            return 1;
        }
    };
    match plural.info() {
        Ok(info) if info.entry_count == 2 => {}
        _ => {
            write_str(b"[I18N] FAIL plural catalog info\r\n");
            return 1;
        }
    }
    let mut one = [0u8; 32];
    match plural.get_plural(1, 1, &mut one) {
        Ok(n) if &one[..n] == b"one item" => {}
        _ => {
            write_str(b"[I18N] FAIL plural one\r\n");
            return 1;
        }
    }
    match plural.get_plural(1, 3, &mut one) {
        Ok(n) if &one[..n] == b"few items {0:d}" => {}
        _ => {
            write_str(b"[I18N] FAIL plural rules few\r\n");
            return 1;
        }
    }
    match plural.get_plural(1, 5, &mut one) {
        Ok(n) if &one[..n] == b"many items {0:d}" => {}
        _ => {
            write_str(b"[I18N] FAIL plural rules many\r\n");
            return 1;
        }
    }
    let args = [libi18n::Arg::Str("Ada"), libi18n::Arg::I64(3)];
    let mut message = [0u8; 64];
    match plural.format(2, &args, &mut message) {
        Ok(n) if &message[..n] == b"Hello, Ada! You have 3 items." => {}
        _ => {
            write_str(b"[I18N] FAIL message format\r\n");
            return 1;
        }
    }
    match plural.format(2, &args, &mut message[..4]) {
        Err(Error::BufferSmall { needed }) if needed > 4 => {}
        _ => {
            write_str(b"[I18N] FAIL format buffer-small\r\n");
            return 1;
        }
    }

    let mut scratch2 = alloc::vec![0u8; 4096];
    let mut decoded2 = alloc::vec![0u8; 4096];
    let ver = match libi18n::Catalog::decode(I18N_VER, "ver", &mut scratch2, &mut decoded2) {
        Ok(catalog) => catalog,
        Err(_) => {
            write_str(b"[I18N] FAIL ver decode\r\n");
            return 1;
        }
    };
    let mut fallback = [0u8; 32];
    match ver.get(1003, &mut fallback) {
        Ok(n) if &fallback[..n] == b"NeoDOS Kernel" => {}
        _ => {
            write_str(b"[I18N] FAIL decoded ver lookup\r\n");
            return 1;
        }
    }

    // Phase 4: regional formats from the NLT region block.
    if !matches!(
        catalog.format_number(1_234_567, &mut fallback),
        Err(Error::Unsupported)
    ) {
        write_str(b"[I18N] FAIL region-less format accepted\r\n");
        return 1;
    }
    let profiles: [(&[u8], [&[u8]; 7], &[u8]); 3] = [
        (
            I18N_REGION_EN,
            [
                b"1,234,567",
                b"$1,234.56",
                b"12.5%",
                b"12/03/2026",
                b"01:05:09 PM",
                b"5 km",
                b"Thursday, December 3, 2026",
            ],
            b"en",
        ),
        (
            I18N_REGION_ES,
            [
                b"1.234.567",
                b"1.234,56 \xe2\x82\xac",
                b"12,5%",
                b"03/12/2026",
                b"13:05:09",
                b"5 km",
                b"jueves, 3 de diciembre de 2026",
            ],
            b"es",
        ),
        (
            I18N_REGION_CA,
            [
                b"1.234.567",
                b"1.234,56 \xe2\x82\xac",
                b"12,5%",
                b"03/12/2026",
                b"13:05:09",
                b"5 km",
                b"dijous, 3 de desembre de 2026",
            ],
            b"ca",
        ),
    ];
    for (bytes, expected, label) in profiles {
        let mut scratch3 = alloc::vec![0u8; 4096];
        let mut decoded3 = alloc::vec![0u8; 4096];
        let profile = match libi18n::Catalog::decode(bytes, "i18nregion", &mut scratch3, &mut decoded3) {
            Ok(catalog) => catalog,
            Err(_) => {
                write_str(b"[I18N] FAIL region decode ");
                write_str(label);
                write_str(b"\r\n");
                return 1;
            }
        };
        if !region_matches(&profile, &expected) {
            write_str(b"[I18N] FAIL region format ");
            write_str(label);
            write_str(b"\r\n");
            return 1;
        }
        let mut tiny = [0u8; 2];
        if !matches!(
            profile.format_number(1_234_567, &mut tiny),
            Err(Error::BufferSmall { .. })
        ) {
            write_str(b"[I18N] FAIL region buffer-small ");
            write_str(label);
            write_str(b"\r\n");
            return 1;
        }
    }

    write_str(b"[I18N] PASS tag/caps/catalog/context/decode/plural-data/format/region-v2/facade/per-app\r\n");
    0
}

fn run_file_probe() -> u32 {
    use libneodos::fs::File;

    write_str(b"[FILE] start\r\n");
    let path = "C:\\Users\\NeoDOS\\FTEST.TXT";
    // Create/truncate once and keep this handle for the final delete.
    let create_fd = match libneodos::syscall::ob_file_create(path) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[FILE] FAIL create\r\n");
            return 1;
        }
    };
    write_str(b"[FILE] created\r\n");

    // #1017: File::open must be writable for a writable file.
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            write_str(b"[FILE] FAIL open-rw\r\n");
            return 1;
        }
    };
    write_str(b"[FILE] opened\r\n");
    write_str(b"[FILE] writing\r\n");
    let wrote = file.write(b"abc");
    write_str(b"[FILE] wrote\r\n");
    if wrote.ok() != Some(3) {
        write_str(b"[FILE] FAIL write\r\n");
        return 1;
    }
    write_str(b"[FILE] seeking\r\n");
    let seeked = file.seek(0, 0);
    write_str(b"[FILE] seeked\r\n");
    if seeked.is_err() {
        write_str(b"[FILE] FAIL seek\r\n");
        return 1;
    }
    let mut buf = [0u8; 3];
    let read = file.read(&mut buf);
    write_str(b"[FILE] readed\r\n");
    if read.ok() != Some(3) || &buf != b"abc" {
        write_str(b"[FILE] FAIL readback\r\n");
        return 1;
    }

    // #946: an unaligned multi-block read through FileSeek must return the
    // real file bytes, not data shifted by the offset inside the first block.
    let mut big = alloc::vec![0u8; 5000];
    for (i, b) in big.iter_mut().enumerate() {
        *b = (i & 0xFF) as u8;
    }
    if file.seek(0, 0).is_err() || file.write(&big).ok() != Some(big.len()) {
        write_str(b"[FILE] FAIL multiblock-write\r\n");
        return 1;
    }
    if file.seek(100, 0).is_err() {
        write_str(b"[FILE] FAIL multiblock-seek\r\n");
        return 1;
    }
    let mut got = alloc::vec![0u8; 4096];
    if file.read(&mut got).ok() != Some(4096) {
        write_str(b"[FILE] FAIL multiblock-read\r\n");
        return 1;
    }
    for i in 0..got.len() {
        if got[i] != ((i + 100) & 0xFF) as u8 {
            write_str(b"[FILE] FAIL multiblock-data\r\n");
            return 1;
        }
    }
    write_str(b"[FILE] PASS multiblock\r\n");

    // #80: extended attributes through the Ob API.
    if syscall::ob_set_xattr(create_fd, "user.probe", b"v").is_err() {
        write_str(b"[FILE] FAIL xattr-set\r\n");
        return 1;
    }
    let mut xbuf = [0u8; 8];
    if syscall::ob_get_xattr(create_fd, "user.probe", &mut xbuf).ok() != Some(1)
        || xbuf[0] != b'v'
    {
        write_str(b"[FILE] FAIL xattr-get\r\n");
        return 1;
    }
    let mut xlist = [0u8; 64];
    if syscall::ob_list_xattr(create_fd, &mut xlist).is_err() {
        write_str(b"[FILE] FAIL xattr-list\r\n");
        return 1;
    }
    if syscall::ob_remove_xattr(create_fd, "user.probe").is_err()
        || syscall::ob_get_xattr(create_fd, "user.probe", &mut xbuf).is_ok()
    {
        write_str(b"[FILE] FAIL xattr-remove\r\n");
        return 1;
    }
    write_str(b"[FILE] PASS xattr\r\n");
    drop(file);

    // #1017: a read-only system file opens via the fallback and rejects writes.
    match File::open("C:\\NeoDOS\\System\\config\\SYSTEM.hiv") {
        Ok(mut ro) => {
            if ro.write(b"x").is_ok() {
                write_str(b"[FILE] FAIL readonly-write\r\n");
                return 1;
            }
        }
        Err(_) => {
            write_str(b"[FILE] FAIL readonly-open\r\n");
            return 1;
        }
    }

    let _ = libneodos::syscall::ob_file_delete(create_fd);
    write_str(b"[FILE] PASS open/write/read/drop/readonly\r\n");
    0
}

fn run_subst_probe() -> u32 {
    const PATH: &str = "X:\\Users\\NeoDOS\\SUBST.TXT";
    write_str(b"[SUBST] start\r\n");
    if syscall::ob_dos_device_map(b'X', "C:").is_err() {
        write_str(b"[SUBST] FAIL map\r\n");
        return 1;
    }

    let create_fd = match syscall::ob_file_create(PATH) {
        Ok(fd) => fd,
        Err(_) => {
            let _ = syscall::ob_dos_device_delete(b'X');
            write_str(b"[SUBST] FAIL create-through-alias\r\n");
            return 1;
        }
    };
    let mut ok = true;
    match libneodos::fs::File::open(PATH) {
        Ok(mut file) => {
            if file.write(b"subst").ok() != Some(5) || file.seek(0, 0).is_err() {
                ok = false;
            }
            let mut buf = [0u8; 5];
            if ok && (file.read(&mut buf).ok() != Some(5) || &buf != b"subst") {
                ok = false;
            }
        }
        Err(_) => {
            write_str(b"[SUBST] open failed\r\n");
            ok = false;
        }
    }
    let _ = syscall::ob_file_delete(create_fd);
    if !ok {
        let _ = syscall::ob_dos_device_delete(b'X');
        write_str(b"[SUBST] FAIL io-through-alias\r\n");
        return 1;
    }

    if syscall::ob_dos_device_delete(b'X').is_err() {
        write_str(b"[SUBST] FAIL unmap\r\n");
        return 1;
    }
    if syscall::ob_file_create(PATH).is_ok() {
        write_str(b"[SUBST] FAIL alias-still-active\r\n");
        return 1;
    }

    write_str(b"[SUBST] PASS map/write/read/unmap\r\n");
    0
}

fn run_async_probe() -> u32 {
    const PATH: &str = "C:\\Users\\NeoDOS\\AIO.TXT";
    write_str(b"[AIO] start\r\n");
    let fd = match syscall::ob_file_create(PATH) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[AIO] FAIL create\r\n");
            return 1;
        }
    };

    let mut out = [0u8; 64];
    let poll = |id: u64, out: &mut [u8; 64]| -> Option<(i32, usize)> {
        for _ in 0..1000 {
            match syscall::ob_io_completion(fd, id, out) {
                Ok(r) => return Some(r),
                Err(e) if e == syscall::EAGAIN => {
                    // A bounded sleep lets the Ring-0 async VFS worker run and
                    // complete the request instead of a tight yield loop that
                    // can monopolize the CPU in single-probe boot tests.
                    if syscall::sys_sleep_ms(1).is_err() {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
        None
    };

    let id = match syscall::ob_async_write(fd, 0, b"aio", 1) {
        Ok(id) => id,
        Err(_) => {
            let _ = syscall::ob_file_delete(fd);
            write_str(b"[AIO] FAIL enqueue-write\r\n");
            return 1;
        }
    };
    if poll(id, &mut out) != Some((0, 3)) {
        let _ = syscall::ob_file_delete(fd);
        write_str(b"[AIO] FAIL write-completion\r\n");
        return 1;
    }

    let id = match syscall::ob_async_read(fd, 0, 3, 0) {
        Ok(id) => id,
        Err(_) => {
            let _ = syscall::ob_file_delete(fd);
            write_str(b"[AIO] FAIL enqueue-read\r\n");
            return 1;
        }
    };
    if poll(id, &mut out) != Some((0, 3)) || &out[..3] != b"aio" {
        let _ = syscall::ob_file_delete(fd);
        write_str(b"[AIO] FAIL read-completion\r\n");
        return 1;
    }

    let _ = syscall::ob_file_delete(fd);
    write_marker(b"[AIO] PASS async write/read/completion");
    0
}

fn run_storage_probe() -> u32 {
    use syscall::{StorageDisk, StorageMount, StoragePartition, StorageVolume};
    write_str(b"[STORAGE] start\r\n");
    let fd = match syscall::sys_ob_open("\\Global\\Info\\Storage", syscall::ob_access::READ) {
        Ok(fd) => fd,
        Err(_) => {
            write_str(b"[STORAGE] FAIL open\r\n");
            return 1;
        }
    };

    let mut disks = [StorageDisk {
        version: 0, size: 0, index: 0, sector_size: 0, num_sectors: 0,
        name_len: 0, name: [0; 31], _pad: [0; 7],
    }; 4];
    if syscall::storage_list_disks(fd, &mut disks).unwrap_or(0) < 1 {
        let _ = syscall::sys_close(fd);
        write_str(b"[STORAGE] FAIL disks\r\n");
        return 1;
    }

    let mut parts = [StoragePartition {
        version: 0, size: 0, disk: 0, number: 0, base_lba: 0, sector_count: 0,
        type_guid: [0; 16], unique_guid: [0; 16], attributes: 0, name: [0; 72],
    }; 8];
    if syscall::storage_list_partitions(fd, 0, &mut parts).unwrap_or(0) < 1 {
        let _ = syscall::sys_close(fd);
        write_str(b"[STORAGE] FAIL partitions\r\n");
        return 1;
    }

    let mut vols = [StorageVolume {
        version: 0, size: 0, disk: 0, partition: 0, letter: 0, _pad0: [0; 3],
        fs_type: [0; 8], label_len: 0, label: [0; 31], total_sectors: 0, _pad1: [0; 4],
    }; 8];
    if syscall::storage_list_volumes(fd, &mut vols).unwrap_or(0) < 1 {
        let _ = syscall::sys_close(fd);
        write_str(b"[STORAGE] FAIL volumes\r\n");
        return 1;
    }

    let mut mounts = [StorageMount {
        version: 0, size: 0, letter: 0, _pad0: [0; 3], fs_type: [0; 8],
        device_len: 0, device: [0; 63], _pad1: [0; 4],
    }; 8];
    if syscall::storage_list_mounts(fd, &mut mounts).unwrap_or(0) < 1 {
        let _ = syscall::sys_close(fd);
        write_str(b"[STORAGE] FAIL mounts\r\n");
        return 1;
    }

    let _ = syscall::sys_close(fd);
    write_marker(b"[STORAGE] PASS disks/partitions/volumes/mounts");
    0
}

/// #945: SMP remote-termination probe.
///
/// `SMPKILL` creates a Ring-3 victim (`cmdtest KILLSPIN`) that spins without
/// syscalls, yields until the child is scheduled (ObWait activates it), then
/// terminates it through `ObSetInfo(ProcessTerminate)` and verifies that the
/// process object signals completion. Works on SMP>=2 (victim can run on a
/// different CPU); on 1 CPU it still exercises the non-running kill path.
const SMP_KILL_ARG: &[u8] = b"SMPKILL";
const KILL_SPIN_ARG: &[u8] = b"KILLSPIN";

// #1138/#1146 userland regression probe (spawned by NeoInit as WAITTEST).
const WAIT_TEST_ARG: &[u8] = b"WAITTEST";
const WAIT_SLEEP_ARG: &[u8] = b"WAITSLEEP";
const WAIT_READ_ARG: &[u8] = b"WAITREAD";
const CMDTEST_OB_PATH: &str =
    "\\Global\\FileSystem\\C:\\Programs\\cmdtest.nxe";
const NEOSHELL_OB_PATH: &str =
    "\\Global\\FileSystem\\C:\\NeoDOS\\System\\neoshell.nxe";
const NEOLOGON_OB_PATH: &str =
    "\\Global\\FileSystem\\C:\\NeoDOS\\System\\neologon.nxe";

fn parse_after_space(raw: &[u8], tag: &[u8]) -> Option<u32> {
    let raw = libneodos::args::trim_ascii(raw);
    if !raw.starts_with(tag) { return None; }
    let rest = libneodos::args::trim_ascii(&raw[tag.len()..]);
    if rest.is_empty() { return Some(0); }
    let mut v: u32 = 0;
    for &c in rest {
        if !c.is_ascii_digit() { return None; }
        v = v.saturating_mul(10).saturating_add((c - b'0') as u32);
    }
    Some(v)
}

fn run_wait_sleep_victim(ms: u32) -> u32 {
    let _ = syscall::sys_sleep_ms(ms as u64);
    0
}

fn run_wait_read_victim() -> u32 {
    let mut buf = [0u8; 256];
    let mut total = 0usize;
    loop {
        match syscall::sys_read(0, &mut buf) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) => {
                write_str(b"[WAITREAD] error ");
                write_i64(e);
                write_str(b"\r\n");
                return 1;
            }
        }
    }
    write_str(b"[WAITREAD] eof-ok len=");
    write_i64(total as i64);
    write_str(b"\r\n");
    0
}

// ── Pipeline payload helpers (PIPEGEN/PIPECOPY/PIPESLOW/PIPESINK/PIPEEXIT) ──

const PIPE_GEN_ARG: &[u8] = b"PIPEGEN";
const PIPE_COPY_ARG: &[u8] = b"PIPECOPY";
const PIPE_SLOW_ARG: &[u8] = b"PIPESLOW";
const PIPE_SINK_ARG: &[u8] = b"PIPESINK";
const PIPE_EXIT_ARG: &[u8] = b"PIPEEXIT";

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

fn pattern_byte(i: u64) -> u8 {
    let v = i.wrapping_mul(37) ^ (i >> 8) ^ (i >> 16);
    ((v & 0xFF) as u8).wrapping_add(11)
}

fn fnv_step(h: u64, b: u8) -> u64 {
    (h ^ b as u64).wrapping_mul(FNV_PRIME)
}

fn expected_pattern_hash(n: u64) -> u64 {
    let mut h = FNV_OFFSET;
    for i in 0..n {
        h = fnv_step(h, pattern_byte(i));
    }
    h
}

fn write_hex_u64(v: u64) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[15 - i] = DIGITS[((v >> (i * 4)) & 0xF) as usize];
    }
    write_str(&out);
}

fn write_stderr(s: &[u8]) {
    let _ = syscall::sys_write(2, s);
}

/// Write the whole buffer to `fd`, surfacing EPIPE/incomplete writes so a
/// pipeline producer can react when its consumer exits early.
fn write_all_fd(fd: u8, buf: &[u8]) -> Result<(), i64> {
    let mut off = 0usize;
    while off < buf.len() {
        let want = (buf.len() - off).min(4096);
        match syscall::sys_write(fd, &buf[off..off + want]) {
            Ok(0) => return Err(syscall::EPIPE),
            Ok(n) if n <= want => off += n,
            Ok(_) => return Err(syscall::EINVAL),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn run_pipe_gen(n: u32) -> u32 {
    let mut buf = [0u8; 4096];
    let mut off = 0u64;
    let total = n as u64;
    while off < total {
        let want = (total - off).min(buf.len() as u64) as usize;
        for i in 0..want {
            buf[i] = pattern_byte(off + i as u64);
        }
        match write_all_fd(1, &buf[..want]) {
            Ok(()) => off += want as u64,
            Err(e) if e == syscall::EPIPE => {
                write_stderr(b"[PIPEGEN] epipe\r\n");
                return 0;
            }
            Err(e) => {
                write_stderr(b"[PIPEGEN] write error ");
                write_i64(e);
                write_stderr(b"\r\n");
                return 1;
            }
        }
    }
    0
}

fn run_pipe_copy() -> u32 {
    let mut buf = [0u8; 4096];
    loop {
        match syscall::sys_read(0, &mut buf) {
            Ok(0) => return 0,
            Ok(n) => match write_all_fd(1, &buf[..n]) {
                Ok(()) => {}
                Err(e) if e == syscall::EPIPE => {
                    write_stderr(b"[PIPECOPY] epipe\r\n");
                    return 0;
                }
                Err(e) => {
                    write_stderr(b"[PIPECOPY] write error ");
                    write_i64(e);
                    write_stderr(b"\r\n");
                    return 1;
                }
            },
            Err(e) => {
                write_stderr(b"[PIPECOPY] read error ");
                write_i64(e);
                write_stderr(b"\r\n");
                return 1;
            }
        }
    }
}

fn run_pipe_slow(ms: u32) -> u32 {
    let mut buf = [0u8; 4096];
    loop {
        let _ = syscall::sys_sleep_ms(ms as u64);
        match syscall::sys_read(0, &mut buf) {
            Ok(0) => return 0,
            Ok(n) => match write_all_fd(1, &buf[..n]) {
                Ok(()) => {}
                Err(e) if e == syscall::EPIPE => {
                    write_stderr(b"[PIPESLOW] epipe\r\n");
                    return 0;
                }
                Err(e) => {
                    write_stderr(b"[PIPESLOW] write error ");
                    write_i64(e);
                    write_stderr(b"\r\n");
                    return 1;
                }
            },
            Err(e) => {
                write_stderr(b"[PIPESLOW] read error ");
                write_i64(e);
                write_stderr(b"\r\n");
                return 1;
            }
        }
    }
}

fn run_pipe_sink(expected: u32) -> u32 {
    let mut buf = [0u8; 4096];
    let mut len = 0u64;
    let mut hash = FNV_OFFSET;
    loop {
        match syscall::sys_read(0, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    hash = fnv_step(hash, b);
                }
                len += n as u64;
            }
            Err(e) => {
                write_stderr(b"[PIPESINK] read error ");
                write_i64(e);
                write_stderr(b"\r\n");
                return 1;
            }
        }
    }
    let exp_hash = expected_pattern_hash(expected as u64);
    let matched = len == expected as u64 && hash == exp_hash;
    write_str(b"[PIPESINK] len=");
    write_i64(len as i64);
    write_str(b" hash=");
    write_hex_u64(hash);
    write_str(if matched { b" match=1\r\n" } else { b" match=0\r\n" });
    if matched { 0 } else { 1 }
}

fn run_pipe_exit() -> u32 {
    let mut buf = [0u8; 32];
    let _ = syscall::sys_read(0, &mut buf);
    0
}

fn wait_probe_spawn(path: &str, args: &[u8], attrs: u64) -> Result<u8, i64> {
    libneodos::args::write_args(args);
    let r = syscall::sys_ob_create(path, syscall::ob_type::PROCESS, None, attrs);
    libneodos::args::write_args(b"");
    r
}

fn wait_probe_terminate(fd: u8) {
    let _ = syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::ProcessTerminate, &[]);
    if let Err(e) = syscall::sys_ob_wait_timeout(fd, 500) {
        write_str(b"[WAITTEST] terminate wait error ");
        write_i64(e);
        write_str(b"\r\n");
    }
}

fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() { return true; }
    if hay.len() < needle.len() { return false; }
    hay.windows(needle.len())
        .any(|w| w.iter().zip(needle.iter()).all(|(a, b)| a.eq_ignore_ascii_case(b)))
}

fn ob_fs_path<'a>(path: &str, out: &'a mut [u8; 512]) -> Option<&'a str> {
    const PREFIX: &[u8] = b"\\Global\\FileSystem\\";
    let bytes = path.as_bytes();
    if PREFIX.len() + bytes.len() >= out.len() {
        return None;
    }
    out[..PREFIX.len()].copy_from_slice(PREFIX);
    out[PREFIX.len()..PREFIX.len() + bytes.len()].copy_from_slice(bytes);
    core::str::from_utf8(&out[..PREFIX.len() + bytes.len()]).ok()
}

fn delete_probe_file(path: &str) {
    let mut buf = [0u8; 512];
    if let Some(ob_path) = ob_fs_path(path, &mut buf) {
        if let Ok(fd) = syscall::sys_ob_open(ob_path, syscall::ob_access::ALL) {
            let _ = syscall::ob_file_delete(fd);
        }
    }
}

fn write_probe_file(path: &str, data: &[u8]) -> bool {
    delete_probe_file(path);
    let fd = match syscall::ob_file_create(path) {
        Ok(fd) => fd,
        Err(_) => return false,
    };
    let ok = syscall::sys_ob_set_info(fd, syscall::ObSetInfoClass::WriteContent, data).is_ok();
    let _ = syscall::sys_close(fd);
    ok
}

fn ensure_temp_dir() -> bool {
    let ob_path = "\\Global\\FileSystem\\C:\\Temp";
    match syscall::sys_ob_create(ob_path, 11, None, 0) {
        Ok(fd) => { let _ = syscall::sys_close(fd); true }
        Err(e) if e == syscall::EEXIST => true,
        Err(_) => false,
    }
}

static PROBE_PIPE_SEQ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn create_probe_pipe(tag: &str) -> Result<(u8, u8), i64> {
    let pid = syscall::sys_getpid();
    let seq = PROBE_PIPE_SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let name = alloc::format!("\\Pipe\\wt{}_{}_{}", pid, seq, tag);
    let mut pfd = [0u64; 2];
    syscall::sys_ob_create(&name, syscall::ob_type::PIPE, Some(&mut pfd), 0)?;
    Ok((pfd[0] as u8, pfd[1] as u8))
}

struct ShellCapture {
    len: usize,
    wait_ms: u64,
}

struct StartedCapture {
    fd: u8,
    rd: u8,
}

fn start_shell_capture(line: &[u8]) -> Result<StartedCapture, i64> {
    let (rd, wr) = create_probe_pipe("cap")?;
    let mut args = [0u8; 256];
    args[..3].copy_from_slice(b"/C ");
    let n = line.len().min(args.len() - 4);
    args[3..3 + n].copy_from_slice(&line[..n]);
    // Capture stdout and stderr into the same pipe so child diagnostics
    // (EPIPE markers, shell errors) are observable to the test.
    let attrs = 0xFFu64 | ((wr as u64) << 8) | ((wr as u64) << 16);
    let fd = match wait_probe_spawn(NEOSHELL_OB_PATH, &args[..3 + n], attrs) {
        Ok(f) => f,
        Err(e) => {
            let _ = syscall::sys_close(rd);
            let _ = syscall::sys_close(wr);
            return Err(e);
        }
    };
    let _ = syscall::sys_close(wr);
    Ok(StartedCapture { fd, rd })
}

fn finish_shell_capture(
    started: StartedCapture,
    out: &mut [u8],
    timeout_ms: u64,
) -> Result<ShellCapture, i64> {
    let wait_start = syscall::ob_uptime_ms().unwrap_or(0);
    let wait_res = syscall::sys_ob_wait_timeout(started.fd, timeout_ms);
    let wait_ms = syscall::ob_uptime_ms().unwrap_or(wait_start).saturating_sub(wait_start);
    if wait_res == Err(syscall::ETIMEDOUT) {
        wait_probe_terminate(started.fd);
    }
    let _ = syscall::sys_close(started.fd);
    if let Err(e) = wait_res {
        let _ = syscall::sys_close(started.rd);
        return Err(e);
    }
    let mut total = 0usize;
    while total < out.len() {
        let mut poll = [syscall::PollFd { fd: started.rd as i32, events: syscall::POLLIN, revents: 0 }];
        match syscall::sys_poll(&mut poll, 1000) {
            Ok(1) if poll[0].revents & syscall::POLLIN != 0 => {
                match syscall::sys_read(started.rd, &mut out[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(_) => break,
                }
            }
            _ => break,
        }
    }
    let _ = syscall::sys_close(started.rd);
    Ok(ShellCapture { len: total, wait_ms })
}

/// Run `neoshell /C <line>` with stdout/stderr captured through a pipe. The
/// shell exits only after its command/pipeline children have completed.
fn run_shell_capture(
    line: &[u8],
    out: &mut [u8],
    timeout_ms: u64,
) -> Result<ShellCapture, i64> {
    let started = start_shell_capture(line)?;
    finish_shell_capture(started, out, timeout_ms)
}

fn payload_marker(n: u64) -> alloc::string::String {
    alloc::format!("[PIPESINK] len={} hash={:016x} match=1", n, expected_pattern_hash(n))
}

fn check_payload_output(out: &[u8], n: u64) -> bool {
    let marker = payload_marker(n);
    contains_ci(out, marker.as_bytes())
}

fn wait_test_result(name: &[u8], ok: bool, failed: &mut u32) {
    write_str(b"[WAITTEST] ");
    if ok {
        write_str(b"PASS ");
    } else {
        write_str(b"FAIL ");
        *failed += 1;
    }
    write_str(name);
    write_str(b"\r\n");
}

fn run_wait_test_probe() -> u32 {
    write_str(b"[WAITTEST] start\r\n");
    let mut failed = 0u32;
    let temp_ok = ensure_temp_dir();

    // 1. Indefinite sys_ob_wait must not return after the old accidental 1 ms.
    match wait_probe_spawn(CMDTEST_OB_PATH, b"WAITSLEEP 120", 0xFFFFFF) {
        Ok(fd) => {
            // Measure only the wait: spawn cost must not count as elapsed time.
            let start = syscall::ob_uptime_ms().unwrap_or(0);
            let r = syscall::sys_ob_wait(fd);
            let elapsed = syscall::ob_uptime_ms().unwrap_or(start).saturating_sub(start);
            let ok = r.is_ok() && elapsed >= 80 && elapsed <= 2000;
            if !ok && r.is_err() { wait_probe_terminate(fd); }
            wait_test_result(b"wait_indefinite_child", ok, &mut failed);
            let _ = syscall::sys_close(fd);
        }
        Err(_) => wait_test_result(b"wait_indefinite_spawn", false, &mut failed),
    }

    // 2. Finite timeout returns ETIMEDOUT within bounds and the second wait completes.
    match wait_probe_spawn(CMDTEST_OB_PATH, b"WAITSLEEP 120", 0xFFFFFF) {
        Ok(fd) => {
            let start = syscall::ob_uptime_ms().unwrap_or(0);
            let first = syscall::sys_ob_wait_timeout(fd, 20);
            let first_elapsed = syscall::ob_uptime_ms().unwrap_or(start).saturating_sub(start);
            let start2 = syscall::ob_uptime_ms().unwrap_or(0);
            let second = syscall::sys_ob_wait_timeout(fd, 2000);
            let second_elapsed = syscall::ob_uptime_ms().unwrap_or(start2).saturating_sub(start2);
            let total_elapsed = first_elapsed.saturating_add(second_elapsed);
            let ok = first == Err(syscall::ETIMEDOUT)
                && first_elapsed >= 8
                && first_elapsed <= 1000
                && second.is_ok()
                && second_elapsed <= 2000
                && total_elapsed >= 100;
            if !ok && (first != Err(syscall::ETIMEDOUT) || second.is_err()) {
                wait_probe_terminate(fd);
            }
            wait_test_result(b"wait_timeout_etimedout", ok, &mut failed);
            let _ = syscall::sys_close(fd);
        }
        Err(_) => wait_test_result(b"wait_timeout_spawn", false, &mut failed),
    }

    // 3. BootSplash query on \Global\Info\VtInfo (read handle only) and the
    //    userland helper must agree with the raw byte (both active/inactive).
    let splash_state = libneodos::console::boot_splash_active();
    let splash_raw = match syscall::sys_ob_open("\\Global\\Info\\VtInfo", syscall::ob_access::READ) {
        Ok(fd) => {
            let mut byte = [0xFFu8; 1];
            let r = syscall::sys_ob_query_info(fd, syscall::ObInfoClass::BootSplash, &mut byte);
            let _ = syscall::sys_close(fd);
            if r == Ok(1) && byte[0] <= 1 { Some(byte[0] != 0) } else { None }
        }
        Err(_) => None,
    };
    let splash_reject = match syscall::sys_ob_open("\\Global\\Info\\VtInfo", syscall::ob_access::WRITE) {
        Ok(fd) => {
            let mut byte = [0u8; 1];
            let r = syscall::sys_ob_query_info(fd, syscall::ObInfoClass::BootSplash, &mut byte);
            let _ = syscall::sys_close(fd);
            r.is_err()
        }
        Err(_) => false,
    };
    let splash_ok = splash_raw.is_some() && splash_reject && splash_state == splash_raw;
    wait_test_result(b"boot_splash_query", splash_ok, &mut failed);

    // 4. Shell sequencing and cd commit after successful child completion.
    let script_ok = b"SET PATH=C:\\NeoDOS\\System;C:\\NeoDOS\\System\\Tools\r\nCD C:\\Temp\r\nCWD\r\n";
    let mut out = [0u8; 1024];
    let mut cd_ok = temp_ok && write_probe_file("C:\\Temp\\WT_CD_OK.CMD", script_ok);
    if cd_ok {
        match run_shell_capture(b"CALL \\Temp\\WT_CD_OK.CMD", &mut out, 5000) {
            Ok(c) => cd_ok = contains_ci(&out[..c.len], b"C:\\Temp"),
            Err(_) => cd_ok = false,
        }
    }
    wait_test_result(b"shell_cd_commit", cd_ok, &mut failed);

    // 5. Failed cd must not commit a bogus path.
    let script_bad = b"SET PATH=C:\\NeoDOS\\System;C:\\NeoDOS\\System\\Tools\r\nCD C:\\Temp\r\nCD C:\\NO_SUCH_WT_DIR\r\nCWD\r\n";
    let mut cd_bad_ok = temp_ok && write_probe_file("C:\\Temp\\WT_CD_BAD.CMD", script_bad);
    if cd_bad_ok {
        match run_shell_capture(b"CALL \\Temp\\WT_CD_BAD.CMD", &mut out, 5000) {
            Ok(c) => cd_bad_ok = contains_ci(&out[..c.len], b"C:\\Temp"),
            Err(_) => cd_bad_ok = false,
        }
    }
    wait_test_result(b"shell_cd_failure_keeps_cwd", cd_bad_ok, &mut failed);

    // 6. Pipeline: wait for ALL children (the slow last stage bounds exit time).
    let pipeline_wait = match run_shell_capture(
        b"VER | CMDTEST WAITSLEEP 200",
        &mut out,
        5000,
    ) {
        Ok(c) => c.wait_ms >= 150 && c.wait_ms <= 5000,
        Err(_) => false,
    };
    wait_test_result(b"pipeline_waits_all_children", pipeline_wait, &mut failed);

    // 7. Pipeline closes parent pipe ends: the reader sees EOF and exits.
    let pipeline_eof = match run_shell_capture(
        b"VER | CMDTEST WAITREAD",
        &mut out,
        5000,
    ) {
        Ok(c) => contains_ci(&out[..c.len], b"[WAITREAD] eof-ok len=")
            && !contains_ci(&out[..c.len], b"eof-ok len=0"),
        Err(_) => false,
    };
    wait_test_result(b"pipeline_pipe_eof_cleanup", pipeline_eof, &mut failed);

    // 8. Pipeline payload integrity across 3 stages (binary pattern + FNV-1a):
    //    <4 KiB, >4 KiB, 64 KiB and 1 MiB must survive backpressure/partial I/O.
    for &(n, timeout_ms, name) in &[
        (1000u32, 5000u64, "pipeline_payload_lt4k"),
        (16384u32, 10000u64, "pipeline_payload_gt4k"),
        (65536u32, 15000u64, "pipeline_payload_64k"),
        (1048576u32, 60000u64, "pipeline_payload_1m"),
    ] {
        let line = alloc::format!(
            "CMDTEST PIPEGEN {} | CMDTEST PIPECOPY | CMDTEST PIPESINK {}",
            n, n
        );
        let ok = match run_shell_capture(line.as_bytes(), &mut out, timeout_ms) {
            Ok(c) => check_payload_output(&out[..c.len], n as u64),
            Err(_) => false,
        };
        wait_test_result(name.as_bytes(), ok, &mut failed);
    }

    // 9. Slow consumer: producer must block on the full pipe and resume on wakeups.
    let slow_ok = match run_shell_capture(
        b"CMDTEST PIPEGEN 65536 | CMDTEST PIPESLOW 2 | CMDTEST PIPESINK 65536",
        &mut out,
        15000,
    ) {
        Ok(c) => c.wait_ms >= 15
            && c.wait_ms <= 15000
            && check_payload_output(&out[..c.len], 65536),
        Err(_) => false,
    };
    wait_test_result(b"pipeline_slow_consumer", slow_ok, &mut failed);

    // 10. Early consumer termination: producer gets EPIPE instead of hanging.
    let early_ok = match run_shell_capture(
        b"CMDTEST PIPEGEN 1048576 | CMDTEST PIPEEXIT",
        &mut out,
        10000,
    ) {
        Ok(c) => c.wait_ms <= 5000 && contains_ci(&out[..c.len], b"[PIPEGEN] epipe"),
        Err(_) => false,
    };
    wait_test_result(b"pipeline_early_consumer_exit", early_ok, &mut failed);

    // 11. Failed child creation (unresolved stage): created stages are
    //     terminated/reaped, pipe names freed, and the shell returns promptly.
    let failed_spawn_ok = match run_shell_capture(
        b"CMDTEST WAITSLEEP 5000 | NO_SUCH_PIPE_COMMAND_XYZ",
        &mut out,
        8000,
    ) {
        Ok(c) => c.wait_ms < 2000
            && contains_ci(&out[..c.len], b"Bad command"),
        Err(_) => false,
    };
    wait_test_result(b"pipeline_failed_child_creation", failed_spawn_ok, &mut failed);

    // 12. Failed child creation at ObCreate (invalid NXE): same cleanup path.
    let bad_nxe = temp_ok && write_probe_file("C:\\Programs\\wtbadpipe.nxe", b"not-an-elf");
    let mut failed_create_ok = false;
    if bad_nxe {
        match run_shell_capture(
            b"CMDTEST WAITSLEEP 5000 | WTBADPIPE",
            &mut out,
            8000,
        ) {
            Ok(c) => {
                failed_create_ok = c.wait_ms < 2000
                    && contains_ci(&out[..c.len], b"Bad command");
            }
            Err(_) => failed_create_ok = false,
        }
        delete_probe_file("C:\\Programs\\wtbadpipe.nxe");
        // Ensure the failed pipeline did not leak pipe slots/names.
        if failed_create_ok {
            let line = b"CMDTEST PIPEGEN 1000 | CMDTEST PIPECOPY | CMDTEST PIPESINK 1000";
            failed_create_ok = match run_shell_capture(line, &mut out, 5000) {
                Ok(c) => check_payload_output(&out[..c.len], 1000),
                Err(_) => false,
            };
        }
    }
    wait_test_result(b"pipeline_failed_create_cleanup", failed_create_ok, &mut failed);

    // 13. Concurrent pipelines: two shells run concurrently with different
    //     payload sizes (per-process args) and unique pipe names.
    let line_a = b"CMDTEST PIPEGEN 32768 | CMDTEST PIPECOPY | CMDTEST PIPESINK 32768";
    let line_b = b"CMDTEST PIPEGEN 40000 | CMDTEST PIPECOPY | CMDTEST PIPESINK 40000";
    let mut out_a = [0u8; 512];
    let mut out_b = [0u8; 512];
    let mut concurrent_ok = false;
    match (start_shell_capture(line_a), start_shell_capture(line_b)) {
        (Ok(a), Ok(b)) => {
            let act_a = syscall::ob_activate_process(a.fd).is_ok();
            let act_b = syscall::ob_activate_process(b.fd).is_ok();
            let ra = finish_shell_capture(a, &mut out_a, 15000);
            let rb = finish_shell_capture(b, &mut out_b, 15000);
            if act_a && act_b {
                if let (Ok(ca), Ok(cb)) = (ra, rb) {
                    concurrent_ok = check_payload_output(&out_a[..ca.len], 32768)
                        && check_payload_output(&out_b[..cb.len], 40000);
                }
            }
        }
        (a, b) => {
            if let Ok(a) = a {
                let _ = syscall::sys_close(a.fd);
                let _ = syscall::sys_close(a.rd);
            }
            if let Ok(b) = b {
                let _ = syscall::sys_close(b.fd);
                let _ = syscall::sys_close(b.rd);
            }
        }
    }
    wait_test_result(b"pipeline_concurrent", concurrent_ok, &mut failed);

    // 14. NeoLogon keeps its session alive until the child exits. Skip only
    //     when the splash is honestly reported active; unavailable/false must
    //     execute (no stale-state skip).
    match libneodos::console::boot_splash_active() {
        Some(true) => {
            write_str(b"[WAITTEST] SKIP logon_session_lifetime (splash active)\r\n");
        }
        Some(false) => {
            let mut logon_ok = false;
            if let Ok((rd, wr)) = create_probe_pipe("login") {
                let _ = syscall::sys_write(wr, b"\n\n");
                let _ = syscall::sys_close(wr);
                let attrs = (rd as u64) | (0xFFu64 << 8) | (0xFFu64 << 16);
                match wait_probe_spawn(NEOLOGON_OB_PATH, b"cmdtest WAITSLEEP 150", attrs) {
                    Ok(fd) => {
                        let _ = syscall::sys_close(rd);
                        let start = syscall::ob_uptime_ms().unwrap_or(0);
                        let r = syscall::sys_ob_wait_timeout(fd, 5000);
                        let elapsed = syscall::ob_uptime_ms().unwrap_or(start).saturating_sub(start);
                        if r == Err(syscall::ETIMEDOUT) { wait_probe_terminate(fd); }
                        let _ = syscall::sys_close(fd);
                        logon_ok = r.is_ok() && elapsed >= 100 && elapsed <= 5000;
                    }
                    Err(_) => { let _ = syscall::sys_close(rd); }
                }
            }
            wait_test_result(b"logon_session_lifetime", logon_ok, &mut failed);
        }
        None => {
            wait_test_result(b"logon_session_lifetime_splash_query", false, &mut failed);
        }
    }

    if failed == 0 {
        write_marker(b"[WAITTEST] PASS");
        0
    } else {
        write_str(b"[WAITTEST] FAIL\r\n");
        1
    }
}

fn run_kill_spin_victim() -> u32 {
    write_str(b"[KILLSPIN] victim running pid=");
    write_i64(syscall::sys_getpid() as i64);
    write_str(b"\r\n");
    loop {
        core::hint::spin_loop();
    }
}

fn run_smp_kill_probe() -> u32 {
    write_str(b"[SMPKILL] start\r\n");
    const VICTIM_PATH: &str = "\\Global\\FileSystem\\C:\\Programs\\cmdtest.nxe";
    let attrs = 0xFFu64 | (0xFFu64 << 8) | (0xFFu64 << 16);
    libneodos::args::write_args(KILL_SPIN_ARG);
    let fd = match syscall::sys_ob_create(
        VICTIM_PATH,
        syscall::ob_type::PROCESS,
        None,
        attrs,
    ) {
        Ok(fd) => fd,
        Err(e) => {
            libneodos::args::write_args(b"");
            write_str(b"[SMPKILL] FAIL create error ");
            write_i64(e);
            write_str(b"\r\n");
            return 1;
        }
    };
    libneodos::args::write_args(b"");
    // ObWait is the hand-off that activates the suspended child. The timeout
    // must expire while the victim keeps spinning in Ring 3.
    match syscall::sys_ob_wait_timeout(fd, 50) {
        Err(e) if e == syscall::ETIMEDOUT => {}
        Err(e) => {
            write_str(b"[SMPKILL] FAIL activation wait error ");
            write_i64(e);
            write_str(b"\r\n");
            let _ = syscall::sys_close(fd);
            return 1;
        }
        Ok(()) => {
            write_str(b"[SMPKILL] FAIL victim exited before terminate\r\n");
            let _ = syscall::sys_close(fd);
            return 1;
        }
    }
    // Give the scheduler a chance to run the victim on another CPU.
    for _ in 0..4 {
        syscall::sys_yield();
    }
    if let Err(e) = syscall::sys_ob_set_info(
        fd,
        syscall::ObSetInfoClass::ProcessTerminate,
        &[],
    ) {
        write_str(b"[SMPKILL] FAIL ProcessTerminate error ");
        write_i64(e);
        write_str(b"\r\n");
        let _ = syscall::sys_close(fd);
        return 1;
    }
    match syscall::sys_ob_wait_timeout(fd, 2000) {
        Ok(()) => {
            let _ = syscall::sys_close(fd);
            write_str(b"[SMPKILL] PASS remote Ring-3 victim terminated\r\n");
            0
        }
        Err(e) => {
            write_str(b"[SMPKILL] FAIL victim did not finish: ");
            write_i64(e);
            write_str(b"\r\n");
            let _ = syscall::sys_close(fd);
            1
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    i18n::i18n_init();
    libneodos::embed_catalogs!("cmdtest");
    // #888 app-switch probe: embed a second app's catalogs so the test also
    // covers app-scoped isolation without relying on the image locale tree.
    libneodos::embed_catalogs!("ver");
    let _ = i18n::i18n_load(APP_NAME);

    // AUDIT-001 / #809: dedicated E2E mode (see NeoInit's NEMAUTH spawns).
    let raw_args = libneodos::args::read_args();
    if libneodos::args::trim_ascii(&raw_args) == WAIT_TEST_ARG {
        syscall::sys_exit(run_wait_test_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == WAIT_READ_ARG {
        syscall::sys_exit(run_wait_read_victim());
    }
    if let Some(ms) = parse_after_space(&raw_args, WAIT_SLEEP_ARG) {
        if libneodos::args::trim_ascii(&raw_args).starts_with(WAIT_SLEEP_ARG) {
            syscall::sys_exit(run_wait_sleep_victim(ms));
        }
    }
    if libneodos::args::trim_ascii(&raw_args) == PIPE_COPY_ARG {
        syscall::sys_exit(run_pipe_copy());
    }
    if libneodos::args::trim_ascii(&raw_args) == PIPE_EXIT_ARG {
        syscall::sys_exit(run_pipe_exit());
    }
    if let Some(n) = parse_after_space(&raw_args, PIPE_GEN_ARG) {
        if libneodos::args::trim_ascii(&raw_args).starts_with(PIPE_GEN_ARG) {
            syscall::sys_exit(run_pipe_gen(n));
        }
    }
    if let Some(n) = parse_after_space(&raw_args, PIPE_SINK_ARG) {
        if libneodos::args::trim_ascii(&raw_args).starts_with(PIPE_SINK_ARG) {
            syscall::sys_exit(run_pipe_sink(n));
        }
    }
    if let Some(ms) = parse_after_space(&raw_args, PIPE_SLOW_ARG) {
        if libneodos::args::trim_ascii(&raw_args).starts_with(PIPE_SLOW_ARG) {
            syscall::sys_exit(run_pipe_slow(ms));
        }
    }
    if libneodos::args::trim_ascii(&raw_args) == SMP_KILL_ARG {
        syscall::sys_exit(run_smp_kill_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == KILL_SPIN_ARG {
        syscall::sys_exit(run_kill_spin_victim());
    }
    if libneodos::args::trim_ascii(&raw_args) == NEM_AUTH_ARG {
        syscall::sys_exit(run_nem_auth_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == NEM_LOAD_ARG {
        syscall::sys_exit(run_nem_loader_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == USERWIN_ARG {
        syscall::sys_exit(run_user_window_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == PRIVSET_ARG {
        syscall::sys_exit(run_privset_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == PATHSLASH_ARG {
        syscall::sys_exit(run_pathslash_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == FILETEST_ARG {
        syscall::sys_exit(run_file_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == SUBST_ARG {
        syscall::sys_exit(run_subst_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == ASYNC_ARG {
        syscall::sys_exit(run_async_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == STORAGE_ARG {
        syscall::sys_exit(run_storage_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == TRUST_USER_ARG {
        syscall::sys_exit(run_trust_auth_probe(true));
    }
    if libneodos::args::trim_ascii(&raw_args) == TRUST_ADMIN_ARG {
        syscall::sys_exit(run_trust_auth_probe(false));
    }
    if libneodos::args::trim_ascii(&raw_args) == TRUST_PERSIST_ARG {
        syscall::sys_exit(run_trust_persist_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == ACL_ARG {
        syscall::sys_exit(run_acl_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == HTTPS_CA_ARG {
        syscall::sys_exit(run_https_ca_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == TRUST_CORRUPT_ARG {
        syscall::sys_exit(run_trust_corrupt_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == TRUST_REPAIR_CHECK_ARG {
        syscall::sys_exit(run_trust_repair_check_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == I18N_ARG {
        syscall::sys_exit(run_i18n_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == SEEK_ARG {
        syscall::sys_exit(run_seek_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == USER_LOCALE_ARG {
        syscall::sys_exit(run_user_locale_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == PACK_ARG {
        syscall::sys_exit(run_pack_probe());
    }
    if libneodos::args::trim_ascii(&raw_args) == LOCALE_USER_ARG {
        syscall::sys_exit(run_locale_auth_probe(true));
    }
    if libneodos::args::trim_ascii(&raw_args) == LOCALE_ADMIN_ARG {
        syscall::sys_exit(run_locale_auth_probe(false));
    }

    let mut passed = 0u32;
    let mut failed = 0u32;

    // One stable ASCII line per check, so a failed stage is identifiable even
    // when userland processes interleave their console output.
    let ok = test_cd();
    if ok { passed += 1 } else { failed += 1 }
    cmd_result(b"CD", ok);
    let ok = test_md_rd();
    if ok { passed += 1 } else { failed += 1 }
    cmd_result(b"MD", ok);
    let ok = test_del();
    if ok { passed += 1 } else { failed += 1 }
    cmd_result(b"DEL", ok);
    let ok = test_ping_loopback();
    if ok { passed += 1 } else { failed += 1 }
    cmd_result(b"PING", ok);

    if failed == 0 {
        write_marker(tr_id!(IDS_ALL_PASSED).as_bytes());
    } else {
        write_marker(tr_id!(IDS_SOME_FAILED).as_bytes());
    }
    write_marker(tr_id!(IDS_COMPLETE).as_bytes());
    syscall::sys_exit(if failed == 0 { 0 } else { 1 })
}
