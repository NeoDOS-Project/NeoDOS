use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::bundle::{self, BundleArtifact};
use crate::crypto::{key_id, public_from_seed, sha256};
use crate::engine::{Engine, InstallOptions};
use crate::error::Error;
use crate::fsio::{FileSystem, MemoryDownloader, MemoryFs};
use crate::index::{self, IndexEntry};
use crate::meta::{DepEntry, PackageKind};
use crate::nxp::{self, BuildFile, BuildSpec};
use crate::resolve::{self, InstalledPkg, ResolveRequest};
use crate::store::{MemoryStore, PackageStore};
use crate::trust::TrustStore;
use crate::version::{Version, VersionReq};

pub(crate) const SEED: [u8; 32] = [42u8; 32];

fn signed_trust() -> (TrustStore, [u8; 32]) {
    let pk = public_from_seed(&SEED).unwrap();
    let mut trust = TrustStore::new();
    trust.add_key(pk);
    (trust, pk)
}

pub(crate) fn build_pkg(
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
        description: "test package",
        author: "tests",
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
    let mut buf = vec![0u8; 256 * 1024];
    let n = nxp::build_package_into(&mut buf, &spec).unwrap();
    buf.truncate(n);
    buf
}

pub(crate) fn sample_pkg() -> Vec<u8> {
    build_pkg(
        "org.neodos/Demo",
        "1.0.0",
        PackageKind::App,
        &[("demo.nxe", b"binary-1", 1), ("readme.txt", b"hello", 0)],
        &[],
        1,
        Some(SEED),
    )
}

pub(crate) fn engine<'a>(
    store: &'a mut MemoryStore,
    fs: &'a mut MemoryFs,
    dl: &'a mut MemoryDownloader,
) -> Engine<'a> {
    Engine::new(store, fs, dl, Version::parse("0.58.0").unwrap())
}

// ── Container format ──

#[test]
fn nxp_roundtrip_hashes_and_signature() {
    let data = sample_pkg();
    let parsed = nxp::parse(&data).unwrap();
    let meta = parsed.meta().unwrap();
    assert_eq!(meta.name, "org.neodos/Demo");
    assert_eq!(meta.version, Version::parse("1.0.0").unwrap());
    assert_eq!(meta.kind, PackageKind::App);
    assert_eq!(meta.hashes.len(), 2);
    assert!(meta.payload_sha256.is_some());
    assert!(parsed.verify().is_ok());
    let (trust, pk) = signed_trust();
    assert_eq!(parsed.verify_trusted(&trust).unwrap(), Some(key_id(&pk)));
    let files: Vec<_> = parsed.files().collect();
    assert_eq!(files[0].path, "demo.nxe");
    assert_eq!(files[0].data, b"binary-1");
}

fn build_legacy_v1_0() -> Vec<u8> {
    // Minimal legacy container matching the pilot layout.
    let name = b"app.old";
    let manifest = {
        let mut m = Vec::new();
        for (tag, value) in [
            (b"NAME", &name[..]),
            (b"VER ", &b"1.0.0"[..]),
            (b"DESC", &b"legacy"[..]),
            (b"ARCH", &b"x86_64"[..]),
        ] {
            m.extend_from_slice(tag);
            m.extend_from_slice(&(value.len() as u32).to_le_bytes());
            m.extend_from_slice(value);
        }
        m
    };
    let path = b"old.nxe";
    let file = b"legacy-payload";
    let mut out = Vec::new();
    let manifest_off = 32usize;
    let entries_off = manifest_off + manifest.len();
    let strings_off = entries_off + 32;
    let data_off = strings_off + path.len() + 1;
    let total = data_off + file.len();
    out.resize(total, 0);
    out[0..4].copy_from_slice(&nxp::MAGIC.to_le_bytes());
    out[8..10].copy_from_slice(&1u16.to_le_bytes());
    out[10..12].copy_from_slice(&0u16.to_le_bytes());
    out[12..16].copy_from_slice(&0u32.to_le_bytes());
    out[16..20].copy_from_slice(&(manifest_off as u32).to_le_bytes());
    out[20..24].copy_from_slice(&(manifest.len() as u32).to_le_bytes());
    out[24..28].copy_from_slice(&1u32.to_le_bytes());
    out[28..32].copy_from_slice(&0u32.to_le_bytes());
    let hcrc = crate::crypto::crc32(&out[8..32]);
    out[4..8].copy_from_slice(&hcrc.to_le_bytes());
    out[manifest_off..manifest_off + manifest.len()].copy_from_slice(&manifest);
    let e = &mut out[entries_off..entries_off + 32];
    e[0..4].copy_from_slice(&(strings_off as u32).to_le_bytes());
    e[4..8].copy_from_slice(&(data_off as u32).to_le_bytes());
    e[8..12].copy_from_slice(&(file.len() as u32).to_le_bytes());
    e[12..16].copy_from_slice(&crate::crypto::crc32(file).to_le_bytes());
    out[strings_off..strings_off + path.len()].copy_from_slice(path);
    out[data_off..data_off + file.len()].copy_from_slice(file);
    out
}

#[test]
fn nxp_unsigned_policy_and_legacy_parse() {
    let data = build_pkg(
        "app.plain",
        "1.0.0",
        PackageKind::App,
        &[("plain.nxe", b"x", 1)],
        &[],
        0,
        None,
    );
    let parsed = nxp::parse(&data).unwrap();
    let mut trust = TrustStore::new();
    assert_eq!(parsed.verify_trusted(&trust), Err(Error::UnsignedPackage));
    trust.allow_unsigned = true;
    assert_eq!(parsed.verify_trusted(&trust), Ok(None));
    // Legacy v1.0 pilot packages remain readable (header 1.0, CRC-only).
    let legacy = build_legacy_v1_0();
    let p = nxp::parse(&legacy).unwrap();
    assert!(!p.has_hashes());
    p.verify().unwrap();
}

#[test]
fn nxp_rejects_tampering() {
    let data = sample_pkg();
    // Flip a data byte (footer covers metadata only; verify catches CRC/SHA).
    let parsed = nxp::parse(&data).unwrap();
    let off = parsed.files().next().unwrap().data.as_ptr() as usize - data.as_ptr() as usize;
    let mut bad = data.clone();
    bad[off] ^= 0x55;
    let parsed = nxp::parse(&bad).unwrap();
    assert_eq!(parsed.verify(), Err(Error::BadCrc));

    // Footer corruption is rejected structurally (use an unsigned package:
    // a signed package's last bytes are the signature block).
    let unsigned = build_pkg(
        "app.footer",
        "1.0.0",
        PackageKind::App,
        &[("f.nxe", b"x", 1)],
        &[],
        0,
        None,
    );
    let footer_pos = unsigned.len() - 1;
    let mut bad_footer = unsigned.clone();
    bad_footer[footer_pos] ^= 1;
    assert_eq!(nxp::parse(&bad_footer).unwrap_err(), Error::BadFooter);

    // Signature tampering fails Ed25519 verification.
    let mut bad_sig = data.clone();
    let last = bad_sig.len() - 1;
    bad_sig[last] ^= 1;
    let parsed = nxp::parse(&bad_sig).unwrap();
    let (trust, _) = signed_trust();
    assert_eq!(parsed.verify_trusted(&trust), Err(Error::BadSignature));

    // Untrusted key and revocation.
    let other = TrustStore::new();
    assert_eq!(parsed.verify_trusted(&other), Err(Error::UntrustedKey));
    let (mut revoked, pk) = signed_trust();
    revoked.revoke(key_id(&pk));
    let good = nxp::parse(&data).unwrap();
    assert_eq!(good.verify_trusted(&revoked), Err(Error::RevokedKey));
}

#[test]
fn nxp_strict_path_validation() {
    let mut buf = [0u8; 4096];
    for path in [
        "../evil", "a/../b", "/abs", "C:/x", "a\\b", "a//b", "a/./b", "", "a/",
    ] {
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
        let r = nxp::build_package_into(&mut buf, &spec);
        assert!(matches!(r, Err(Error::BadPath)), "path {path:?} -> {r:?}");
    }
    // Case-insensitive duplicate paths are rejected.
    let files = [
        BuildFile {
            path: "A/b.nxe",
            data: b"1",
            flags: 0,
        },
        BuildFile {
            path: "a/B.NXE",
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
    assert_eq!(
        nxp::build_package_into(&mut buf, &spec),
        Err(Error::CaseCollision)
    );
}

// ── Versions & resolver ──

#[test]
fn version_requirements() {
    let v = Version::parse("1.2.3").unwrap();
    assert!(VersionReq::parse("^1.2.0").unwrap().matches(&v));
    assert!(!VersionReq::parse("^2.0.0").unwrap().matches(&v));
    assert!(VersionReq::parse("~1.2.0").unwrap().matches(&v));
    assert!(!VersionReq::parse("~1.3.0").unwrap().matches(&v));
    assert!(VersionReq::parse(">=1.0, <2.0").unwrap().matches(&v));
    assert!(VersionReq::parse("=1.2.3").unwrap().matches(&v));
    assert!(VersionReq::parse("*").unwrap().matches(&v));
    assert!(Version::parse("2.0.0").unwrap() > Version::parse("1.9.9").unwrap());
    assert!(Version::parse("1.0.0-alpha").unwrap() < Version::parse("1.0.0").unwrap());
    assert!(Version::parse("bad").is_none());
}

fn entry(
    name: &str,
    ver: &str,
    deps: &[&str],
    conflicts: &[&str],
    provides: &[&str],
) -> IndexEntry {
    IndexEntry {
        name: String::from(name),
        version: Version::parse(ver).unwrap(),
        kind: PackageKind::App,
        path: String::from("pkg.nxp"),
        size: 1,
        crc32: 0,
        sha256: [0; 32],
        release_counter: 0,
        min_os: None,
        arch: String::from("x86_64"),
        deps: deps
            .iter()
            .map(|d| DepEntry::parse(d, false).unwrap())
            .collect(),
        conflicts: conflicts
            .iter()
            .map(|d| DepEntry::parse(d, false).unwrap())
            .collect(),
        replaces: vec![],
        provides: provides.iter().map(|p| String::from(*p)).collect(),
        repo: String::from("test"),
    }
}

#[test]
fn resolver_dependencies_conflicts_provides() {
    let available = vec![
        entry("app.a", "1.0.0", &["lib.b:^1.0"], &[], &[]),
        entry("lib.b", "1.0.0", &[], &[], &[]),
        entry("lib.b", "1.2.0", &[], &[], &[]),
        entry("lib.c", "1.0.0", &[], &["lib.b:<2.0"], &[]),
        entry("shell", "1.0.0", &[], &[], &["virtual.shell"]),
    ];
    let plan = resolve::resolve(
        &[ResolveRequest::new(
            "app.a",
            VersionReq::parse("^1.0").unwrap(),
        )],
        &[],
        &available,
    )
    .unwrap();
    let names: Vec<&str> = plan.install.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["lib.b", "app.a"]);
    assert_eq!(plan.install[0].version, Version::parse("1.2.0").unwrap());
    // Conflict against an installed package.
    let installed = vec![InstalledPkg {
        name: "lib.c".into(),
        version: Version::parse("1.0.0").unwrap(),
        provides: vec![],
        conflicts: vec![DepEntry::parse("lib.b:<2.0", false).unwrap()],
    }];
    let r = resolve::resolve(
        &[ResolveRequest::new("app.a", VersionReq::any())],
        &installed,
        &available,
    );
    assert_eq!(r.unwrap_err(), Error::Conflict);
    // Virtual provides satisfies a dependency.
    let available2 = vec![
        entry("app.x", "1.0.0", &["virtual.shell:>=1.0"], &[], &[]),
        entry("shell", "1.0.0", &[], &[], &["virtual.shell"]),
    ];
    let plan = resolve::resolve(
        &[ResolveRequest::new("app.x", VersionReq::any())],
        &[],
        &available2,
    )
    .unwrap();
    assert_eq!(plan.install.len(), 2);
}

// ── Index & bundle ──

pub(crate) fn test_index_entry(name: &str, ver: &str, data: &[u8], repo_path: &str) -> IndexEntry {
    IndexEntry {
        name: String::from(name),
        version: Version::parse(ver).unwrap(),
        kind: PackageKind::App,
        path: String::from(repo_path),
        size: data.len() as u32,
        crc32: crate::crypto::crc32(data),
        sha256: sha256(data),
        release_counter: 1,
        min_os: None,
        arch: String::from("x86_64"),
        deps: vec![],
        conflicts: vec![],
        replaces: vec![],
        provides: vec![],
        repo: String::new(),
    }
}

#[test]
fn index_build_parse_sign_and_tamper() {
    let pkg = sample_pkg();
    let entries = vec![test_index_entry(
        "org.neodos/Demo",
        "1.0.0",
        &pkg,
        "pkg/demo.nxp",
    )];
    let mut buf = vec![0u8; 64 * 1024];
    let n = index::build_into(&mut buf, 1234, &entries, Some(SEED)).unwrap();
    let raw = &buf[..n];
    let parsed = index::parse(raw).unwrap();
    assert_eq!(parsed.timestamp, 1234);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].sha256, sha256(&pkg));
    let (trust, _) = signed_trust();
    assert!(parsed.verify_signature(raw, &trust).unwrap().is_some());
    // Tamper an entry byte: structure still parses, signature fails.
    let mut bad = raw.to_vec();
    let pos = bad.len() - 100;
    bad[pos] ^= 1;
    if let Ok(p) = index::parse(&bad) {
        assert!(p.verify_signature(&bad, &trust).is_err());
    }
    // Header CRC catches metadata tampering.
    let mut bad = raw.to_vec();
    bad[16] ^= 1;
    assert_eq!(index::parse(&bad).unwrap_err(), Error::BadHeaderCrc);
}

#[test]
fn bundle_build_parse_sign_and_install() {
    let p1 = build_pkg(
        "org.neodos/One",
        "1.0.0",
        PackageKind::App,
        &[("one.nxe", b"one", 1)],
        &[],
        1,
        Some(SEED),
    );
    let p2 = build_pkg(
        "org.neodos/Two",
        "1.0.0",
        PackageKind::App,
        &[("two.nxe", b"two", 1)],
        &[],
        1,
        Some(SEED),
    );
    let arts = [
        BundleArtifact {
            name: "one.nxp",
            data: &p1,
        },
        BundleArtifact {
            name: "two.nxp",
            data: &p2,
        },
    ];
    let mut buf = vec![0u8; 512 * 1024];
    let n = bundle::build_into(
        &mut buf,
        "Suite",
        "1.0.0",
        "Test suite",
        "0.50.0",
        "x86_64",
        1,
        &arts,
        Some(SEED),
    )
    .unwrap();
    let raw = &buf[..n];
    let parsed = bundle::parse(raw).unwrap();
    assert_eq!(parsed.meta().name, "Suite");
    assert_eq!(parsed.artifacts().len(), 2);
    let (trust, _) = signed_trust();
    parsed.verify_signature(&trust).unwrap();
    let mut bad = raw.to_vec();
    bad[n / 2] ^= 1;
    let parsed_bad = bundle::parse(&bad).unwrap();
    assert_eq!(
        parsed_bad.verify_signature(&trust),
        Err(Error::BadSignature)
    );

    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let report = {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        let report = eng.install_bundle(raw, InstallOptions::default()).unwrap();
        let reports = eng.verify_all().unwrap();
        assert!(reports.iter().all(|r| r.ok));
        report
    };
    assert_eq!(report.packages.len(), 2);
    assert!(fs.exists("C:\\Programs\\One\\one.nxe"));
    assert!(fs.exists("C:\\Programs\\Two\\two.nxe"));
}
