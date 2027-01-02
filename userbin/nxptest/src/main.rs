#![no_std]
#![no_main]

//! NXPTEST — Ring 3 probe for the NXP/NXI/NMSI stack.
//!
//! Self-contained mode builds packages, indexes and bundles in memory and
//! exercises install/tamper/path-traversal/rollback without external files.
//! `/E2E` additionally installs the image's `neoedit.nxp` through the real
//! Registry/VFS backend and removes it again.

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};

use libneodos::syscall;
use libneopkg::crypto::{key_id, public_from_seed};
use libneopkg::guest::{GuestFs, RegistryStore};
use libneopkg::{
    bundle, index, nxp, resolve, BuildFile, BuildSpec, Downloader, Engine, Error, FileSystem,
    IndexEntry, InstallOptions, MemoryDownloader, MemoryFs, MemoryStore, PackageKind, PackageStore,
    ResolveRequest, TrustStore, Version, VersionReq,
};

struct SbrkAlloc;
const CLASSES: usize = 12;
const CLASS_MIN: usize = 16;
const SLACK: usize = 24;
static FREE: [AtomicPtr<u8>; CLASSES] = [const { AtomicPtr::new(core::ptr::null_mut()) }; CLASSES];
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
fn class_size(index: usize) -> usize {
    CLASS_MIN << index
}
unsafe impl GlobalAlloc for SbrkAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            let base = libneodos::mem::sbrk((size + layout.align() + 8) as i64)
                .ok()
                .unwrap_or(0) as *mut u8;
            if base.is_null() {
                return core::ptr::null_mut();
            }
            let payload =
                ((base as usize + 8 + layout.align() - 1) & !(layout.align() - 1)) as *mut u8;
            (payload as *mut usize).sub(1).write(base as usize);
            return payload;
        }
        let Some(index) = class_of(size) else {
            let base = libneodos::mem::sbrk((size + 32) as i64).ok().unwrap_or(0) as *mut u8;
            if base.is_null() {
                return core::ptr::null_mut();
            }
            let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
            (payload as *mut usize).sub(1).write(base as usize);
            return payload;
        };
        let head = FREE[index].load(Ordering::Relaxed);
        if !head.is_null() {
            let next = (head as *mut *mut u8).read() as *mut u8;
            FREE[index].store(next, Ordering::Relaxed);
            return head;
        }
        let base = libneodos::mem::sbrk((class_size(index) + SLACK + 16) as i64)
            .ok()
            .unwrap_or(0) as *mut u8;
        if base.is_null() {
            return core::ptr::null_mut();
        }
        let payload = ((base as usize + 8 + 15) & !15) as *mut u8;
        (payload as *mut usize).sub(1).write(base as usize);
        payload
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let size = layout.size().max(1);
        if layout.align() > 16 {
            return;
        }
        let Some(index) = class_of(size) else { return };
        let head = FREE[index].load(Ordering::Relaxed);
        (ptr as *mut *mut u8).write(head);
        FREE[index].store(ptr, Ordering::Relaxed);
    }
}
#[global_allocator]
static ALLOC: SbrkAlloc = SbrkAlloc;

const SEED: [u8; 32] = [0x5Au8; 32];
const OTHER_SEED: [u8; 32] = [0xA5u8; 32];

// NLT string IDs (must match locale/<lang>.toml). Protocol markers stay
// byte-identical in every locale because host tooling greps the serial log.
const IDS_TAG: u32 = libneodos::i18n::key_id("nxptest.tag");
const IDS_PASS: u32 = libneodos::i18n::key_id("nxptest.pass");
const IDS_FAIL: u32 = libneodos::i18n::key_id("nxptest.fail");
const IDS_PASSED: u32 = libneodos::i18n::key_id("nxptest.passed");
const IDS_FAILURES_PREFIX: u32 = libneodos::i18n::key_id("nxptest.failures_prefix");
const IDS_SOME_FAILED: u32 = libneodos::i18n::key_id("nxptest.some_failed");
const IDS_COMPLETE: u32 = libneodos::i18n::key_id("nxptest.complete");
const IDS_E2E_FAILED_PREFIX: u32 = libneodos::i18n::key_id("nxptest.e2e_failed_prefix");

fn out(s: &[u8]) {
    let _ = syscall::sys_write(1, s);
}
fn line(s: &str) {
    out(b"\r\n");
    out(libneodos::tr_id!(IDS_TAG).as_bytes());
    out(s.as_bytes());
    out(b"\r\n");
}
fn result(name: &str, ok: bool, failures: &mut u32) {
    out(libneodos::tr_id!(IDS_TAG).as_bytes());
    out(name.as_bytes());
    out(b": ");
    out(if ok {
        libneodos::tr_id!(IDS_PASS).as_bytes()
    } else {
        libneodos::tr_id!(IDS_FAIL).as_bytes()
    });
    out(b"\r\n");
    if !ok {
        *failures += 1;
    }
}

fn build_pkg(
    name: &str,
    version: &str,
    kind: PackageKind,
    files: &[(&str, &[u8], u32)],
    deps: &[&str],
    release: u64,
    sign: Option<[u8; 32]>,
) -> Vec<u8> {
    let owned: Vec<BuildFile<'_>> = files
        .iter()
        .map(|(p, d, f)| BuildFile {
            path: p,
            data: d,
            flags: *f,
        })
        .collect();
    let spec = BuildSpec {
        name,
        version,
        description: "nxptest package",
        author: "nxptest",
        license: "MIT",
        arch: "x86_64",
        kind,
        core: false,
        boot: false,
        no_kernel: true,
        min_os: "",
        release_counter: release,
        deps,
        optional_deps: &[],
        conflicts: &[],
        replaces: &[],
        provides: &[],
        scripts: ["", "", "", ""],
        files: &owned,
        sign_seed: sign,
    };
    let mut buf = vec![0u8; 128 * 1024];
    let n = nxp::build_package_into(&mut buf, &spec).expect("build package");
    buf.truncate(n);
    buf
}

fn self_tests(failures: &mut u32) {
    // 1. Build/parse/verify/signature.
    let pkg = build_pkg(
        "org.neodos/Probe",
        "1.0.0",
        PackageKind::App,
        &[
            ("probe.nxe", b"probe-binary", 1),
            ("readme.txt", b"hello", 0),
        ],
        &[],
        1,
        Some(SEED),
    );
    let parsed = match nxp::parse(&pkg) {
        Ok(p) => p,
        Err(_) => {
            result("build_parse", false, failures);
            return;
        }
    };
    let meta = match parsed.meta() {
        Ok(m) => m,
        Err(_) => {
            result("manifest", false, failures);
            return;
        }
    };
    let trust = {
        let mut t = TrustStore::new();
        t.add_key(public_from_seed(&SEED).unwrap());
        t
    };
    let signed_ok = parsed.verify().is_ok()
        && parsed.verify_trusted(&trust).ok().flatten()
            == Some(key_id(&public_from_seed(&SEED).unwrap()));
    result(
        "build_parse_verify_signature",
        signed_ok && meta.hashes.len() == 2,
        failures,
    );

    // 2. Tamper detection (data and signature).
    let off = parsed.files().next().unwrap().data.as_ptr() as usize - pkg.as_ptr() as usize;
    let mut bad_data = pkg.clone();
    bad_data[off] ^= 0x40;
    let tamper_data = nxp::parse(&bad_data).map(|p| p.verify()).ok();
    result(
        "tamper_data_rejected",
        matches!(
            tamper_data,
            Some(Err(Error::BadCrc)) | Some(Err(Error::BadHash))
        ),
        failures,
    );
    let mut bad_sig = pkg.clone();
    let last = bad_sig.len() - 1;
    bad_sig[last] ^= 1;
    let sig_res = nxp::parse(&bad_sig).and_then(|p| p.verify_trusted(&trust).map(|_| ()));
    result(
        "tamper_signature_rejected",
        sig_res == Err(Error::BadSignature),
        failures,
    );

    // 3. Unsigned policy and untrusted key.
    let unsigned = build_pkg(
        "org.neodos/Unsigned",
        "1.0.0",
        PackageKind::App,
        &[("u.nxe", b"u", 1)],
        &[],
        0,
        None,
    );
    let mut allow = TrustStore::new();
    allow.allow_unsigned = true;
    let unsigned_rejected = nxp::parse(&unsigned)
        .and_then(|p| p.verify_trusted(&TrustStore::new()))
        == Err(Error::UnsignedPackage);
    let unsigned_allowed = nxp::parse(&unsigned)
        .and_then(|p| p.verify_trusted(&allow))
        .is_ok();
    result(
        "unsigned_policy",
        unsigned_rejected && unsigned_allowed,
        failures,
    );

    // 4. Path traversal / case collisions rejected by the builder.
    let mut path_bad = false;
    for path in ["../evil", "/abs", "a\\b", "a/../../b"] {
        let files = [BuildFile {
            path,
            data: b"x",
            flags: 0,
        }];
        let spec = BuildSpec {
            name: "app.x",
            version: "1.0.0",
            description: "",
            author: "",
            license: "",
            arch: "x86_64",
            kind: PackageKind::App,
            core: false,
            boot: false,
            no_kernel: false,
            min_os: "",
            release_counter: 0,
            deps: &[],
            optional_deps: &[],
            conflicts: &[],
            replaces: &[],
            provides: &[],
            scripts: ["", "", "", ""],
            files: &files,
            sign_seed: None,
        };
        let mut b = [0u8; 1024];
        if nxp::build_package_into(&mut b, &spec) != Err(Error::BadPath) {
            path_bad = true;
        }
    }
    let files = [
        BuildFile {
            path: "A/x.nxe",
            data: b"1",
            flags: 0,
        },
        BuildFile {
            path: "a/X.NXE",
            data: b"2",
            flags: 0,
        },
    ];
    let spec = BuildSpec {
        name: "app.x",
        version: "1.0.0",
        description: "",
        author: "",
        license: "",
        arch: "x86_64",
        kind: PackageKind::App,
        core: false,
        boot: false,
        no_kernel: false,
        min_os: "",
        release_counter: 0,
        deps: &[],
        optional_deps: &[],
        conflicts: &[],
        replaces: &[],
        provides: &[],
        scripts: ["", "", "", ""],
        files: &files,
        sign_seed: None,
    };
    let mut b = [0u8; 1024];
    let case_bad = nxp::build_package_into(&mut b, &spec) == Err(Error::CaseCollision);
    result("path_traversal_and_case", !path_bad && case_bad, failures);

    // 5. Resolver with dependency + version requirement.
    let mut available = Vec::new();
    let mut app_entry = IndexEntry {
        name: "org.neodos/Probe".into(),
        version: Version::parse("1.0.0").unwrap(),
        kind: PackageKind::App,
        path: "probe.nxp".into(),
        size: pkg.len() as u32,
        crc32: libneopkg::crc32(&pkg),
        sha256: libneopkg::sha256(&pkg),
        release_counter: 1,
        min_os: None,
        arch: "x86_64".into(),
        deps: vec![libneopkg::DepEntry::parse("org.neodos/Dep:^1.0", false).unwrap()],
        conflicts: vec![],
        replaces: vec![],
        provides: vec![],
        repo: "probe".into(),
    };
    let dep_pkg = build_pkg(
        "org.neodos/Dep",
        "1.1.0",
        PackageKind::App,
        &[("dep.nxe", b"dep", 1)],
        &[],
        1,
        Some(SEED),
    );
    let dep_entry = IndexEntry {
        name: "org.neodos/Dep".into(),
        version: Version::parse("1.1.0").unwrap(),
        kind: PackageKind::App,
        path: "dep.nxp".into(),
        size: dep_pkg.len() as u32,
        crc32: libneopkg::crc32(&dep_pkg),
        sha256: libneopkg::sha256(&dep_pkg),
        release_counter: 1,
        min_os: None,
        arch: "x86_64".into(),
        deps: vec![],
        conflicts: vec![],
        replaces: vec![],
        provides: vec![],
        repo: "probe".into(),
    };
    app_entry.repo = "probe".into();
    available.push(app_entry);
    available.push(dep_entry);
    let plan = resolve::resolve(
        &[ResolveRequest::new("org.neodos/Probe", VersionReq::any())],
        &[],
        &available,
    );
    let resolve_ok = plan
        .map(|p| p.install.len() == 2 && p.install[0].name == "org.neodos/Dep")
        .unwrap_or(false);
    result("resolver_transitive", resolve_ok, failures);

    // 6. Index and bundle format roundtrip.
    let mut ibuf = vec![0u8; 64 * 1024];
    let idx_len = index::build_into(&mut ibuf, 42, &available, Some(SEED)).unwrap_or(0);
    let index_ok = idx_len > 0
        && match index::parse(&ibuf[..idx_len]) {
            Ok(parsed) => parsed.verify_signature(&ibuf[..idx_len], &trust).is_ok(),
            Err(_) => false,
        };
    result("index_roundtrip", index_ok, failures);

    let arts = [
        bundle::BundleArtifact {
            name: "probe.nxp",
            data: &pkg,
        },
        bundle::BundleArtifact {
            name: "dep.nxp",
            data: &dep_pkg,
        },
    ];
    let mut bbuf = vec![0u8; 512 * 1024];
    let blen = bundle::build_into(
        &mut bbuf,
        "ProbeSuite",
        "1.0.0",
        "suite",
        "0.50.0",
        "x86_64",
        1,
        &arts,
        Some(SEED),
    )
    .unwrap_or(0);
    let bundle_ok = blen > 0
        && match bundle::parse(&bbuf[..blen]) {
            Ok(b) => b.verify_signature(&trust).is_ok() && b.artifacts().len() == 2,
            Err(_) => false,
        };
    result("bundle_roundtrip", bundle_ok, failures);

    // 7. In-memory engine: install, verify, rollback, remove.
    let mut store = MemoryStore::new();
    let mut mfs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let install_ok = {
        let mut eng = Engine::new(
            &mut store,
            &mut mfs,
            &mut dl,
            Version::parse("0.58.0").unwrap(),
        );
        eng.install_local(&pkg, InstallOptions::default()).is_ok()
            && eng.verify_package("Probe").map(|r| r.ok).unwrap_or(false)
    };
    let v2 = build_pkg(
        "org.neodos/Probe",
        "2.0.0",
        PackageKind::App,
        &[("probe.nxe", b"probe-v2", 1)],
        &[],
        2,
        Some(SEED),
    );
    mfs.fail_replace_for = Some("C:\\Programs\\Probe\\probe.nxe".into());
    let rollback_ok = {
        let mut eng = Engine::new(
            &mut store,
            &mut mfs,
            &mut dl,
            Version::parse("0.58.0").unwrap(),
        );
        eng.install_local(&v2, InstallOptions::default()).is_err()
            && eng.verify_package("Probe").map(|r| r.ok).unwrap_or(false)
    };
    mfs.fail_replace_for = None;
    let remove_ok = {
        let mut eng = Engine::new(
            &mut store,
            &mut mfs,
            &mut dl,
            Version::parse("0.58.0").unwrap(),
        );
        eng.remove_package("Probe", false).is_ok()
            && eng.find_installed("Probe").ok().flatten().is_none()
    };
    result(
        "engine_install_rollback_remove",
        install_ok && rollback_ok && remove_ok,
        failures,
    );

    // 8. Real VFS chunked >64 KiB write/read (cleanup afterwards).
    let big: Vec<u8> = (0..80_000u32).map(|i| (i % 251) as u8).collect();
    let path = "C:\\Temp\\nxptest_big.bin";
    let mut gfs = GuestFs::new();
    let write_ok = gfs.write(path, &big).is_ok();
    let read_data = gfs.read(path).ok();
    let read_ok = read_data.as_ref().map(|d| *d == big).unwrap_or(false);
    if !read_ok {
        if let Some(d) = &read_data {
            let mut msg = String::from("len=");
            {
                use core::fmt::Write;
                let _ = write!(msg, "{} expected={}", d.len(), big.len());
            }
            line(&msg);
        }
    }
    let remove_ok = gfs.remove_file(path).is_ok();
    result(
        "vfs_chunked_over_64k",
        write_ok && read_ok && remove_ok,
        failures,
    );
    if !write_ok {
        result("vfs_write_80k", false, failures);
    }
    if !read_ok {
        result("vfs_read_80k", false, failures);
    }
    if !remove_ok {
        result("vfs_remove_big", false, failures);
    }
}

struct FileDownloader;

impl Downloader for FileDownloader {
    fn fetch(&mut self, url: &str, max_bytes: usize) -> Result<Vec<u8>, Error> {
        let mut rest = url.strip_prefix("file://").unwrap_or(url);
        if rest.starts_with('/') {
            rest = &rest[1..];
        }
        let mut path = String::new();
        for c in rest.chars() {
            path.push(if c == '/' { '\\' } else { c });
        }
        let mut fs = GuestFs::new();
        let data = fs.read(&path)?;
        if data.len() > max_bytes {
            return Err(Error::TooLarge);
        }
        Ok(data)
    }
}

fn e2e_tests(failures: &mut u32) {
    let path = "C:\\Temp\\Packages\\neoedit.nxp";
    let mut store = RegistryStore::new();
    let mut fs = GuestFs::new();
    let mut dl = FileDownloader;
    let mut eng = Engine::new(&mut store, &mut fs, &mut dl, libneopkg::guest::os_version());
    let _ = eng.recover();
    let mut dep_error = None;
    for dep in [
        "C:\\Temp\\Packages\\nxl-fs.nxp",
        "C:\\Temp\\Packages\\nxl-i18n.nxp",
    ] {
        if let Err(e) = eng.install_target(dep, InstallOptions::default()) {
            dep_error = Some(e);
            break;
        }
    }
    let installed = if let Some(e) = dep_error {
        Err(e)
    } else {
        eng.install_target(path, InstallOptions::default())
    };
    match installed {
        Ok(report) => {
            let verify = eng.verify_package("neoedit").map(|r| r.ok).unwrap_or(false);
            let exists = eng.fs.exists("C:\\Programs\\neoedit\\neoedit.nxe");
            let resource_exists = eng
                .fs
                .exists("C:\\Programs\\neoedit\\resources\\locale\\en-US\\neoedit.nlt");
            let resource_open = libneodos::res::open("neoedit", "locale/en-US/neoedit.nlt").is_ok();
            let removed = eng.remove_package("neoedit", false).is_ok();
            let gone = !eng.fs.exists("C:\\Programs\\neoedit\\neoedit.nxe");
            result(
                "e2e_install_verify_remove",
                verify
                    && exists
                    && resource_exists
                    && resource_open
                    && removed
                    && gone
                    && !report.packages.is_empty(),
                failures,
            );
            // Repository flow from the image's local repo folder (`file://`).
            let repo_ok = eng
                .add_repo("local", "file://C:/Temp/Packages", None, Some(10))
                .and_then(|_| eng.sync_repo("local"))
                .map(|n| n >= 2)
                .unwrap_or(false);
            let repo_install = if repo_ok {
                eng.install_from_repo(
                    "org.neodos/neoedit",
                    &VersionReq::parse(">=0.1").unwrap(),
                    InstallOptions::default(),
                )
                .is_ok()
                    && eng.verify_package("neoedit").map(|r| r.ok).unwrap_or(false)
                    && eng.remove_package("neoedit", false).is_ok()
                    && eng.remove_repo("local").is_ok()
            } else {
                false
            };
            result(
                "e2e_repo_sync_install_remove",
                repo_ok && repo_install,
                failures,
            );
        }
        Err(e) => {
            let mut msg = String::from(libneodos::tr_id!(IDS_E2E_FAILED_PREFIX));
            msg.push_str(e.as_str());
            line(&msg);
            result("e2e_install_verify_remove", false, failures);
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    libneodos::i18n::i18n_init();
    libneodos::embed_catalogs!("nxptest");
    let _ = libneodos::i18n::i18n_load("nxptest");
    let raw = libneodos::args::read_args();
    let args = libneodos::args::trim_ascii(&raw);
    let e2e = libntargs::eq_switch(args, b"/E2E");
    let mut failures = 0u32;
    if e2e {
        e2e_tests(&mut failures);
    } else {
        self_tests(&mut failures);
    }
    if failures == 0 {
        line(libneodos::tr_id!(IDS_PASSED));
    } else {
        let mut buf = String::from(libneodos::tr_id!(IDS_FAILURES_PREFIX));
        {
            use core::fmt::Write;
            let _ = write!(buf, "{}", failures);
        }
        line(&buf);
        out(libneodos::tr_id!(IDS_SOME_FAILED).as_bytes());
    out(b"\r\n");
    }
    out(libneodos::tr_id!(IDS_COMPLETE).as_bytes());
    out(b"\r\n");
    syscall::sys_exit(if failures == 0 { 0 } else { 1 })
}
