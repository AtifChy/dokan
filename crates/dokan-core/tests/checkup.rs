use std::{fs, path::Path};

use dokan_core::{
    Architecture, BucketSource, BucketStore, CancellationToken, CheckupInput, CheckupSeverity,
    InstallOptions, InstallStore, PortableInstaller, ProxyPolicy, run_checkup,
};
use git2::{IndexAddOption, Repository, RepositoryInitOptions, Signature};
use serde_json::json;
use sha2::{Digest, Sha256};

fn item<'a>(report: &'a dokan_core::CheckupReport, id: &str) -> &'a dokan_core::CheckupItem {
    report.items.iter().find(|entry| entry.id == id).unwrap()
}

fn commit(repo: &Repository, file: &str, content: &str) {
    let path = repo.workdir().unwrap().join(file);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, content).unwrap();
    let mut index = repo.index().unwrap();
    index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
    let parents: Vec<_> = parent.iter().collect();
    let sig = Signature::now("Fixture", "fixture@example.invalid").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "fixture", &tree, &parents)
        .unwrap();
}

#[test]
fn fresh_absent_root_stays_absent_after_checkup() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("absent");
    let launcher = fixture.path().join("dokan-shim.exe");
    fs::write(&launcher, b"shim").unwrap();
    let ps = fixture.path().join("pwsh.exe");
    fs::write(&ps, b"ps").unwrap();

    let report = run_checkup(&CheckupInput {
        user_root: root.clone(),
        global_root: None,
        shim_launcher: Some(launcher),
        powershell: Some(ps),
        search_path: None,
        user_environment: None,
        machine_environment: None,
    });
    assert!(!root.exists());
    assert_eq!(item(&report, "root.layout").severity, CheckupSeverity::Ok);
    assert_eq!(item(&report, "shims.path").severity, CheckupSeverity::Ok);
    assert_eq!(
        item(&report, "packages.integrity").severity,
        CheckupSeverity::Ok
    );
    assert_eq!(
        item(&report, "buckets.registry").severity,
        CheckupSeverity::Warning
    );
    assert!(!report.has_errors());
}

#[tokio::test]
async fn detects_dirty_bucket_missing_local_journal_quarantine_and_corrupt_package() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.txt", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(|| async { b"abc".as_slice() });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let git_src = fixture.path().join("git-src");
    let mut init = RepositoryInitOptions::new();
    init.initial_head("main").unwrap();
    let repo = Repository::init_opts(&git_src, &init).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    commit(&repo, "bucket/demo.json", r#"{"version":"1"}"#);

    let local_src = fixture.path().join("local-src");
    fs::create_dir_all(&local_src).unwrap();
    fs::write(local_src.join("tool.json"), r#"{"version":"1"}"#).unwrap();

    let buckets = BucketStore::new(&root);
    buckets
        .add(
            "main",
            BucketSource::Git {
                repository: git_src,
            },
        )
        .unwrap();
    buckets
        .add(
            "local",
            BucketSource::Local {
                path: local_src.clone(),
            },
        )
        .unwrap();

    let store = InstallStore::initialize(&root).unwrap();
    let manifest_path = fixture.path().join("app.json");
    fs::write(
        &manifest_path,
        serde_json::to_vec(&json!({
            "version": "1",
            "url": url,
            "hash": hex::encode(Sha256::digest(b"abc")),
        }))
        .unwrap(),
    )
    .unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    PortableInstaller::new(options)
        .unwrap()
        .install(&store, vec![manifest_path], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();

    let launcher = fixture.path().join("dokan-shim.exe");
    fs::write(&launcher, b"shim").unwrap();
    let ps = fixture.path().join("pwsh.exe");
    fs::write(&ps, b"ps").unwrap();
    let shims_dir = root.join("shims");

    let clean = run_checkup(&CheckupInput {
        user_root: root.clone(),
        global_root: None,
        shim_launcher: Some(launcher.clone()),
        powershell: Some(ps.clone()),
        search_path: Some(shims_dir.as_os_str().to_owned()),
        user_environment: None,
        machine_environment: None,
    });
    assert_eq!(item(&clean, "root.layout").severity, CheckupSeverity::Ok);
    assert_eq!(item(&clean, "shims.path").severity, CheckupSeverity::Ok);
    assert_eq!(
        item(&clean, "buckets.registry").severity,
        CheckupSeverity::Ok
    );
    assert_eq!(
        item(&clean, "buckets.checkout").severity,
        CheckupSeverity::Ok
    );
    assert_eq!(
        item(&clean, "packages.integrity").severity,
        CheckupSeverity::Ok
    );
    assert_eq!(item(&clean, "state.recovery").severity, CheckupSeverity::Ok);
    assert_eq!(
        item(&clean, "cache.search_quarantine").severity,
        CheckupSeverity::Ok
    );

    // Introduce one problem of each kind and verify checkup reports them all read-only.
    let installed = store.find("app").unwrap().unwrap();
    fs::write(root.join("buckets/main/stray.txt"), b"dirty").unwrap();
    fs::remove_dir_all(&local_src).unwrap();
    let activation = root.join("state/install/journals/activations/app.json");
    fs::create_dir_all(activation.parent().unwrap()).unwrap();
    fs::write(activation, b"{}").unwrap();
    let search_dir = root.join("cache/search");
    fs::create_dir_all(&search_dir).unwrap();
    fs::write(search_dir.join("corrupt-main-1.idx"), b"bad").unwrap();
    let manifest_in_gen = Path::new(&installed.payload)
        .parent()
        .unwrap()
        .join("manifest.json");
    fs::write(manifest_in_gen, b"{}").unwrap();

    let broken = run_checkup(&CheckupInput {
        user_root: root,
        global_root: None,
        shim_launcher: Some(launcher),
        powershell: Some(ps),
        search_path: None,
        user_environment: None,
        machine_environment: None,
    });
    assert_eq!(
        item(&broken, "shims.path").severity,
        CheckupSeverity::Warning
    );
    assert_eq!(
        item(&broken, "state.recovery").severity,
        CheckupSeverity::Warning
    );
    assert_eq!(
        item(&broken, "cache.search_quarantine").severity,
        CheckupSeverity::Warning
    );
    let checkout = item(&broken, "buckets.checkout");
    assert_eq!(checkout.severity, CheckupSeverity::Error);
    assert!(checkout.message.contains("local"), "{checkout:?}");
    assert!(checkout.message.contains("main"), "{checkout:?}");
    let pkg = item(&broken, "packages.integrity");
    assert_eq!(pkg.severity, CheckupSeverity::Error);
    assert!(pkg.message.contains("app"), "{pkg:?}");
    server.abort();
}

#[cfg(windows)]
#[test]
fn shims_path_recognizes_dokan_path_and_requires_expandable_path() {
    use winreg::{
        RegKey, RegValue,
        enums::{HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ},
    };

    struct RegistryCleanup(String);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let _store = InstallStore::initialize(&root).unwrap();
    let shims = root.join("shims");
    fs::create_dir_all(&shims).unwrap();
    let shims_text = dunce::simplified(&shims).to_string_lossy().into_owned();
    let launcher = fixture.path().join("dokan-shim.exe");
    fs::write(&launcher, b"shim").unwrap();
    let ps = fixture.path().join("pwsh.exe");
    fs::write(&ps, b"ps").unwrap();

    let key_path = format!(
        r"Software\dokan\Tests\checkup-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let _cleanup = RegistryCleanup(key_path.clone());
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(&key_path)
        .unwrap()
        .0;
    let target = dokan_core::EnvironmentTarget::at_key(key_path).unwrap();
    let run = || {
        run_checkup(&CheckupInput {
            user_root: root.clone(),
            global_root: None,
            shim_launcher: Some(launcher.clone()),
            powershell: Some(ps.clone()),
            search_path: None,
            user_environment: Some(target.clone()),
            machine_environment: None,
        })
    };
    let set_raw = |name: &str, value: &str, vtype| {
        key.set_raw_value(
            name,
            &RegValue {
                vtype,
                bytes: value
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            },
        )
        .unwrap();
    };

    // Valid `DOKAN_PATH` referenced by expandable `PATH`.
    set_raw(dokan_core::DOKAN_PATH_ENV, &shims_text, REG_SZ);
    set_raw("PATH", "%DOKAN_PATH%", REG_EXPAND_SZ);
    assert_eq!(item(&run(), "shims.path").severity, CheckupSeverity::Ok);

    // Non-expandable `PATH` cannot expand `%DOKAN_PATH%`.
    set_raw("PATH", "%DOKAN_PATH%", REG_SZ);
    let non_expand = run();
    let entry = item(&non_expand, "shims.path");
    assert_eq!(entry.severity, CheckupSeverity::Warning);
    assert!(entry.message.contains("REG_EXPAND_SZ"), "{entry:?}");

    // Missing `%DOKAN_PATH%` reference in `PATH`.
    set_raw("PATH", r"C:\Existing", REG_EXPAND_SZ);
    let missing_ref = run();
    let entry = item(&missing_ref, "shims.path");
    assert_eq!(entry.severity, CheckupSeverity::Warning);
    assert!(entry.message.contains("%DOKAN_PATH%"), "{entry:?}");

    // Direct shims directory in `PATH`.
    key.delete_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    set_raw("PATH", &shims_text, REG_SZ);
    assert_eq!(item(&run(), "shims.path").severity, CheckupSeverity::Ok);
}
