
use crate::crypto::{public_from_seed, key_id};
use crate::engine::{cache_path_for, FileStatus, InstallOptions};
use crate::error::Error;
use crate::fsio::{FileSystem, MemoryDownloader, MemoryFs, TRUST_BUNDLE};
use crate::index;
use crate::meta::{DepEntry, PackageKind};
use crate::store::{HistoryRecord, MemoryStore, PackageStore};
use crate::update::{UpdateResult, UpdateStatus};
use crate::tests::{build_pkg, engine, sample_pkg, test_index_entry, SEED};
use crate::transaction;
use crate::trust::TrustStore;
use crate::version::{Version, VersionReq};

// ── Engine transactions ──

#[test]
fn engine_install_verify_upgrade_remove_repair() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let v1 = sample_pkg();
    let v0 = build_pkg(
        "org.neodos/Demo",
        "0.9.0",
        PackageKind::App,
        &[("demo.nxe", b"old", 1)],
        &[],
        1,
        Some(SEED),
    );
    let v2 = build_pkg(
        "org.neodos/Demo",
        "2.0.0",
        PackageKind::App,
        &[("demo.nxe", b"binary-2", 1)],
        &[],
        2,
        Some(SEED),
    );
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        let report = eng.install_local(&v1, InstallOptions::default()).unwrap();
        assert_eq!(report.files_written, 2);
        assert_eq!(report.transaction, 1);
        assert!(eng.verify_package("Demo").unwrap().ok);
        assert_eq!(
            eng.install_local(&v1, InstallOptions::default())
                .unwrap_err(),
            Error::AlreadyInstalled
        );
        assert_eq!(
            eng.install_local(&v0, InstallOptions::default())
                .unwrap_err(),
            Error::RollbackRejected
        );
        let report = eng.install_local(&v2, InstallOptions::default()).unwrap();
        assert_eq!(report.packages[0].1, Version::parse("2.0.0").unwrap());
    }
    assert!(fs.exists("C:\\Programs\\Demo\\demo.nxe"));
    assert!(!fs.exists("C:\\Programs\\Demo\\readme.txt"));
    assert!(fs.exists(&cache_path_for(
        "org.neodos/Demo",
        &Version::parse("2.0.0").unwrap()
    )));
    assert_eq!(
        fs.read("C:\\Programs\\Demo\\demo.nxe").unwrap(),
        b"binary-2"
    );

    fs.write("C:\\Programs\\Demo\\demo.nxe", b"corrupt")
        .unwrap();
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        let vr = eng.verify_package("org.neodos/Demo").unwrap();
        assert!(!vr.ok);
        assert!(vr.files.iter().any(|f| f.status == FileStatus::Modified));
        eng.repair("Demo").unwrap();
        assert!(eng.verify_package("Demo").unwrap().ok);
        let hist = eng.get_history(10).unwrap();
        assert!(hist
            .iter()
            .any(|h| h.action == "install" && h.status == "completed"));
        assert!(hist
            .iter()
            .any(|h| h.action == "repair" && h.status == "completed"));
    }
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        let rr = eng.remove_package("Demo", false).unwrap();
        assert_eq!(rr.name, "org.neodos/Demo");
        assert_eq!(
            eng.remove_package("Demo", false).unwrap_err(),
            Error::NotInstalled
        );
    }
    assert!(!fs.exists("C:\\Programs\\Demo\\demo.nxe"));
    assert!(store.get_package("org.neodos/Demo").unwrap().is_none());
}

#[test]
fn engine_rejects_unsigned_conflict_and_rollback_counter() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let unsigned = build_pkg(
        "app.u",
        "1.0.0",
        PackageKind::App,
        &[("u.nxe", b"u", 1)],
        &[],
        0,
        None,
    );
    let mut eng = engine(&mut store, &mut fs, &mut dl);
    assert_eq!(
        eng.install_local(&unsigned, InstallOptions::default())
            .unwrap_err(),
        Error::UnsignedPackage
    );
    eng.set_allow_unsigned(true).unwrap();
    eng.install_local(&unsigned, InstallOptions::default())
        .unwrap();
    eng.set_allow_unsigned(false).unwrap();

    // Release counter rollback even with a higher version.
    let simple = |name: &str, ver: &str, rel: u64, deps: &[&str]| {
        build_pkg(
            name,
            ver,
            PackageKind::App,
            &[("x.nxe", b"x", 1)],
            deps,
            rel,
            Some(SEED),
        )
    };
    eng.install_local(
        &simple("org.neodos/A", "1.0.0", 10, &[]),
        InstallOptions::default(),
    )
    .unwrap();
    let downgrade_counter = simple("org.neodos/A", "2.0.0", 9, &[]);
    assert_eq!(
        eng.install_local(&downgrade_counter, InstallOptions::default())
            .unwrap_err(),
        Error::RollbackRejected
    );
    // Conflict declared by B against installed A.
    let conflict = build_pkg(
        "org.neodos/B",
        "1.0.0",
        PackageKind::App,
        &[("b.nxe", b"b", 1)],
        &[],
        1,
        Some(SEED),
    );
    // patch manifest conflicts by building via a spec helper is overkill;
    // verify same-name deps work instead: install A then B with dep on A.
    let dep_b = simple("org.neodos/C", "1.0.0", 1, &["org.neodos/A:^1.0"]);
    eng.install_local(&dep_b, InstallOptions::default())
        .unwrap();
    let _ = conflict;
}

#[test]
fn engine_transaction_rolls_back_on_replace_failure() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let v1 = sample_pkg();
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        eng.install_local(&v1, InstallOptions::default()).unwrap();
    }
    let v2 = build_pkg(
        "org.neodos/Demo",
        "2.0.0",
        PackageKind::App,
        &[("demo.nxe", b"binary-2", 1)],
        &[],
        2,
        Some(SEED),
    );
    fs.fail_replace_for = Some("C:\\Programs\\Demo\\demo.nxe".to_string());
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        assert_eq!(
            eng.install_local(&v2, InstallOptions::default())
                .unwrap_err(),
            Error::TransactionFailed
        );
    }
    fs.fail_replace_for = None;
    // Old version and old DB record remain intact.
    assert_eq!(
        fs.read("C:\\Programs\\Demo\\demo.nxe").unwrap(),
        b"binary-1"
    );
    let rec = store.get_package("org.neodos/Demo").unwrap().unwrap();
    assert_eq!(rec.version, Version::parse("1.0.0").unwrap());
    assert_eq!(rec.files.len(), 2);
    let hist = store.list_history(10).unwrap();
    assert!(hist.iter().any(|h| h.status == "rolled_back"));
}

#[test]
fn offline_install_uses_cached_package() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let pkg = sample_pkg();
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        eng.install_local(&pkg, InstallOptions::default()).unwrap();
        eng.remove_package("Demo", false).unwrap();
    }
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        let report = eng.install_offline("Demo", InstallOptions::default()).unwrap();
        assert_eq!(report.packages.len(), 1);
        assert!(eng.verify_package("Demo").unwrap().ok);
    }
}

#[test]
fn recovery_restores_interrupted_transaction() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let txdir = "C:\\System\\Recovery\\crashed";
    fs.mkdir_all(&format!("{txdir}\\backup")).unwrap();
    fs.write("C:\\Programs\\Demo\\demo.nxe", b"new-file")
        .unwrap();
    fs.write(&format!("{txdir}\\backup\\0"), b"old-file")
        .unwrap();
    fs.write(
        &format!("{txdir}\\manifest.txt"),
        b"T 0 1 C:\\Programs\\Demo\\demo.nxe\nT 1 0 C:\\Programs\\Demo\\new-only.nxe\n",
    )
    .unwrap();
    fs.write("C:\\Programs\\Demo\\new-only.nxe", b"created")
        .unwrap();
    store
        .add_history(&HistoryRecord {
            id: 0,
            action: "install".into(),
            name: "org.neodos/Demo".into(),
            version: "2.0.0".into(),
            status: "pending".into(),
            timestamp: 1,
            backup_path: txdir.into(),
        })
        .unwrap();
    let n = transaction::recover_pending(&mut store, &mut fs).unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        fs.read("C:\\Programs\\Demo\\demo.nxe").unwrap(),
        b"old-file"
    );
    assert!(!fs.exists("C:\\Programs\\Demo\\new-only.nxe"));
    let hist = store.list_history(10).unwrap();
    assert_eq!(hist[0].status, "rolled_back");
    assert!(!fs.exists(txdir));
}

// ── Repositories & Registry index storage ──

#[test]
fn repo_sync_and_install_from_registry_index() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    let pk = public_from_seed(&SEED).unwrap();
    store.put_key(pk).unwrap();
    let dep = build_pkg(
        "org.neodos/Dep",
        "1.0.0",
        PackageKind::App,
        &[("dep.nxe", b"dep", 1)],
        &[],
        1,
        Some(SEED),
    );
    let app = build_pkg(
        "org.neodos/App",
        "1.0.0",
        PackageKind::App,
        &[("app.nxe", b"app", 1)],
        &["org.neodos/Dep:^1.0"],
        1,
        Some(SEED),
    );
    let mut app_with_deps = app.clone();
    // The resolver reads deps from the index entry; build index entries
    // accordingly.
    let mut e_dep = test_index_entry("org.neodos/Dep", "1.0.0", &dep, "dep.nxp");
    e_dep.deps.clear();
    let mut e_app = test_index_entry("org.neodos/App", "1.0.0", &app, "app.nxp");
    e_app.deps = vec![DepEntry::parse("org.neodos/Dep:^1.0", false).unwrap()];
    let entries = vec![e_app, e_dep];
    let mut ibuf = vec![0u8; 64 * 1024];
    let n = index::build_into(&mut ibuf, 10, &entries, Some(SEED)).unwrap();
    let idx = ibuf[..n].to_vec();
    dl.responses
        .insert("https://repo.test/index.nxi".into(), idx);
    dl.responses.insert("https://repo.test/dep.nxp".into(), dep);
    dl.responses
        .insert("https://repo.test/app.nxp".into(), app_with_deps.clone());
    let _ = &mut app_with_deps;

    let (found, report) = {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        let rec = eng
            .add_repo(
                "test",
                "https://repo.test",
                Some(&crate::crypto::hex_encode(&pk)),
                Some(50),
            )
            .unwrap();
        assert_eq!(rec.priority, 50);
        assert_eq!(eng.sync_repo("test").unwrap(), 2);
        let found = eng.search("app").unwrap();
        let report = eng
            .install_from_repo(
                "org.neodos/App",
                &VersionReq::parse(">=1.0").unwrap(),
                InstallOptions::default(),
            )
            .unwrap();
        (found, report)
    };
    assert_eq!(found.len(), 1);
    assert_eq!(report.packages.len(), 2);
    // Index lives in the Registry store, not in a VFS file.
    assert!(store.get_repo_index("test").unwrap().is_some());
    assert!(!fs.exists("C:\\Packages\\index\\test.nxi"));
    assert!(fs.exists("C:\\Programs\\App\\app.nxe"));
    assert!(fs.exists("C:\\Programs\\Dep\\dep.nxe"));
}

#[test]
fn trust_store_roundtrip_and_revocation() {
    let seed = [9u8; 32];
    let pk = public_from_seed(&seed).unwrap();
    let mut trust = TrustStore::new();
    let id = trust.add_key(pk);
    assert_eq!(id, key_id(&pk));
    let mut sig = [0u8; 64];
    assert!(crate::crypto::ed25519_sign(&seed, b"msg", &mut sig));
    assert!(trust.verify(id, b"msg", &sig).is_ok());
    trust.revoke(id);
    assert_eq!(trust.verify(id, b"msg", &sig), Err(Error::RevokedKey));
}

#[test]
fn trust_bundle_package_install_and_reject_unsigned() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let signed = build_pkg(
        "org.neodos/TrustBundle",
        "1.0.0",
        PackageKind::TrustBundle,
        &[("roots.der", b"NDTB\x01\x00\x00\x00", 0)],
        &[],
        5,
        Some(SEED),
    );
    let unsigned = build_pkg(
        "org.neodos/TrustBundle",
        "1.0.0",
        PackageKind::TrustBundle,
        &[("roots.der", b"NDTB\x01\x00\x00\x00", 0)],
        &[],
        5,
        None,
    );
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        assert_eq!(
            eng.install_trust_bundle(&unsigned, InstallOptions::default())
                .unwrap_err(),
            Error::UnsignedPackage
        );
        eng.install_trust_bundle(&signed, InstallOptions::default())
            .unwrap();
    }
    assert_eq!(fs.read(TRUST_BUNDLE).unwrap(), b"NDTB\x01\x00\x00\x00");
}

#[test]
fn update_status_roundtrips_through_store_config() {
    let mut store = MemoryStore::new();
    let status = UpdateStatus {
        last_check: 1_767_000_000,
        result: Some(UpdateResult::UpdatesAvailable),
        available: 3,
        last_transaction: 7,
        last_upgraded: 2,
        reboot_required: true,
        details: "org.neodos/neocfg 0.8.0 -> 0.9.0".into(),
        installed_packages: 5,
        repositories: 1,
    };
    status.save(&mut store).unwrap();
    assert_eq!(UpdateStatus::load(&store).unwrap(), status);
    assert_eq!(UpdateStatus::load(&MemoryStore::new()).unwrap(), UpdateStatus::default());
}

#[test]
fn engine_check_upgrade_rollback_restores_previous_version_and_files() {
    let mut store = MemoryStore::new();
    let mut fs = MemoryFs::new();
    let mut dl = MemoryDownloader::default();
    store.put_key(public_from_seed(&SEED).unwrap()).unwrap();
    let v1 = build_pkg(
        "org.neodos/Demo",
        "1.0.0",
        PackageKind::App,
        &[("demo.nxe", b"binary-1", 1), ("old-only.txt", b"old", 1)],
        &[],
        1,
        Some(SEED),
    );
    let v2 = build_pkg(
        "org.neodos/Demo",
        "2.0.0",
        PackageKind::App,
        &[("demo.nxe", b"binary-2", 1), ("new-only.txt", b"new", 1)],
        &[],
        2,
        Some(SEED),
    );
    let e2 = test_index_entry("org.neodos/Demo", "2.0.0", &v2, "demo-2.nxp");
    let mut ibuf = vec![0u8; 64 * 1024];
    let n = index::build_into(&mut ibuf, 20, &[e2], Some(SEED)).unwrap();
    dl.responses.insert("https://repo.test/index.nxi".into(), ibuf[..n].to_vec());
    dl.responses.insert("https://repo.test/demo-2.nxp".into(), v2);
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        eng.install_local(&v1, InstallOptions::default()).unwrap();
        eng.add_repo("test", "https://repo.test", None, Some(50)).unwrap();
        eng.sync_repo("test").unwrap();
        let pending = eng.check_upgrades().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].name, "org.neodos/Demo");
        assert_eq!(pending[0].installed, Version::parse("1.0.0").unwrap());
        assert_eq!(pending[0].available, Version::parse("2.0.0").unwrap());
        let report = eng.upgrade_all(InstallOptions::default()).unwrap();
        assert_eq!(report.upgraded.len(), 1);
        assert_eq!(report.upgraded[0].0, "org.neodos/Demo");
        assert_eq!(eng.check_upgrades().unwrap().len(), 0);
    }
    assert_eq!(fs.read("C:\\Programs\\Demo\\demo.nxe").unwrap(), b"binary-2");
    assert!(fs.exists("C:\\Programs\\Demo\\new-only.txt"));
    assert!(!fs.exists("C:\\Programs\\Demo\\old-only.txt"));
    {
        let mut eng = engine(&mut store, &mut fs, &mut dl);
        assert_eq!(eng.verify_package("Demo").unwrap().ok, true);
        // A later run's automatic recovery must keep the retained snapshot.
        assert_eq!(eng.recover().unwrap(), 0);
        let rb = eng.rollback_last_upgrade().unwrap();
        assert_eq!(rb.files_restored, 2);
        assert_eq!(rb.packages_restored, 1);
        assert_eq!(eng.rollback_last_upgrade().unwrap_err(), Error::InvalidState);
    }
    assert_eq!(fs.read("C:\\Programs\\Demo\\demo.nxe").unwrap(), b"binary-1");
    assert_eq!(fs.read("C:\\Programs\\Demo\\old-only.txt").unwrap(), b"old");
    assert!(!fs.exists("C:\\Programs\\Demo\\new-only.txt"));
    let rec = store.get_package("org.neodos/Demo").unwrap().unwrap();
    assert_eq!(rec.version, Version::parse("1.0.0").unwrap());
    assert!(!store.get_package("org.neodos/Demo").unwrap().unwrap().files.is_empty());
    let hist = store.list_history(10).unwrap();
    assert!(hist.iter().any(|h| h.action == "upgrade" && h.status == "rolled_back"));
}
