use dokan_core::{
    Architecture, CacheMode, CancellationToken, InstallError, InstallOptions, InstallStore,
    PortableInstaller, ProxyPolicy, StateError, UnverifiedReason, VerificationPolicy,
};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Server {
    url: String,
    requests: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn start(zip: Vec<u8>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&requests);
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            hits.fetch_add(1, Ordering::SeqCst);
            let zip = zip.clone();
            async move {
                match request.uri().path() {
                    "/app.zip" => zip,
                    "/bad.txt" => b"abd".to_vec(),
                    "/other.txt" => b"xyz".to_vec(),
                    _ => b"abc".to_vec(),
                }
            }
        });
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            url,
            requests,
            task,
        }
    }
    fn url(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.url)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort()
    }
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

fn manifest(parent: &Path, name: &str, document: Value) -> PathBuf {
    let path = parent.join(format!("{name}.json"));
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    path
}

fn installer(cache: CacheMode) -> PortableInstaller {
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.cache = cache;
    PortableInstaller::new(options).unwrap()
}

fn zip() -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("release/tool.exe", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"inert portable payload").unwrap();
    writer.finish().unwrap().into_inner()
}

#[tokio::test]
async fn already_loaded_manifest_is_moved_without_rereading_changed_recipe() {
    let server = Server::start(Vec::new()).await;
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("state")).unwrap();
    let path = manifest(
        fixture.path(),
        "captured",
        json!({"version":"captured-version", "url":server.url("/data.txt"), "hash":hash(b"abc")}),
    );
    let loaded = dokan_core::LoadedManifest::from_path(&path).unwrap();
    fs::write(
        &path,
        r#"{"version":"changed","post_install":"throw 'must not run'"}"#,
    )
    .unwrap();
    let results = installer(CacheMode::Use)
        .install_loaded(&root, vec![(path, loaded)], &CancellationToken::new())
        .await
        .unwrap();
    let package = results[0].result.as_ref().unwrap();
    assert_eq!(package.record.version, "captured-version");
    assert_eq!(fs::read(package.prefix.join("data.txt")).unwrap(), b"abc");
    let captured: Value = serde_json::from_slice(
        &fs::read(package.payload.parent().unwrap().join("manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(captured["version"], "captured-version");
    assert!(captured.get("post_install").is_none());
}

#[tokio::test]
async fn installs_lists_finds_uninstalls_and_reinstalls_a_cached_zip_offline() {
    let zip = zip();
    let server = Server::start(zip.clone()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "portable",
        json!({"version":"release/2026:stable", "url":server.url("/app.zip"), "hash":hash(&zip), "extract_dir":"release"}),
    );
    let mut installer = installer(CacheMode::Use);
    let results = installer
        .install(&root, vec![source.clone()], &CancellationToken::new())
        .await
        .unwrap();
    let installed = results[0].result.as_ref().unwrap();
    assert_eq!(
        fs::read(installed.prefix.join("tool.exe")).unwrap(),
        b"inert portable payload"
    );
    assert!(installed.record.unverified_artifacts.is_empty());
    assert_eq!(root.list().unwrap().len(), 1);
    let first_generation = installed.record.generation.clone();
    let old_prefix = installed.prefix.clone();
    root.uninstall("portable").unwrap();
    assert!(!old_prefix.exists());
    assert!(root.list().unwrap().is_empty());
    server.task.abort();
    tokio::task::yield_now().await;
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_ne!(result.record.generation, first_generation);
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        root.find("portable").unwrap().unwrap().prefix,
        result.prefix
    );
    root.uninstall("portable").unwrap();
}

#[tokio::test]
async fn a_failed_artifact_blocks_its_package_but_independent_packages_and_cache_work_survive() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let bad = manifest(
        fixtures.path(),
        "blocked",
        json!({"version":"1","url":[server.url("/first.txt"),server.url("/bad.txt")],"hash":[hash(b"abc"),hash(b"abc")]}),
    );
    let good = manifest(
        fixtures.path(),
        "independent",
        json!({"version":"1","url":server.url("/other.txt"),"hash":hash(b"xyz")}),
    );
    let results = installer(CacheMode::Use)
        .install(&root, vec![bad, good], &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        results[0].result,
        Err(InstallError::Download { artifact: 1, .. })
    ));
    assert!(results[1].result.is_ok());
    assert!(root.find("blocked").unwrap().is_none());
    assert!(root.find("independent").unwrap().is_some());
    assert!(
        root_dir
            .path()
            .join(format!(".dokan/cache/artifacts/sha256-{}", hash(b"abc")))
            .exists()
    );
    assert_eq!(server.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
/// Reject unsupported fields before transfer and retain the precise field names.
async fn unsupported_required_behavior_and_extensions_fail_before_requests() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let requirements = [
        (json!({"depends":"dependency"}), Some("depends")),
        (json!({"bin":"tool.exe"}), None),
        (json!({"persist":"data"}), Some("persist")),
        (
            json!({"post_install":"throw 'must never execute'"}),
            Some("post_install"),
        ),
        (
            json!({"pre_uninstall":"throw 'must never execute'"}),
            Some("pre_uninstall"),
        ),
        (json!({"env_add_path":"bin"}), Some("env_add_path")),
        (json!({"cookie":{"secret":"value"}}), Some("cookie")),
        (json!({"notes":"$dir"}), Some("notes")),
        (
            json!({"custom_required_action":true}),
            Some("custom_required_action"),
        ),
    ];
    let mut paths = Vec::new();
    for (index, (requirement, _)) in requirements.iter().enumerate() {
        let mut doc = json!({"version":"1","url":server.url("/tool.exe")});
        doc.as_object_mut()
            .unwrap()
            .extend(requirement.as_object().unwrap().clone());
        paths.push(manifest(
            fixtures.path(),
            &format!("unsupported-{index}"),
            doc,
        ));
    }
    let results = installer(CacheMode::Use)
        .install(&root, paths, &CancellationToken::new())
        .await
        .unwrap();
    for (result, (_, field)) in results.into_iter().zip(requirements) {
        if let Some(field) = field {
            assert!(
                matches!(result.result, Err(InstallError::UnsupportedFeatures { fields }) if fields == [field])
            );
        } else {
            assert!(matches!(
                result.result,
                Err(InstallError::Unsupported { .. })
            ));
        }
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    assert!(root.list().unwrap().is_empty());
}

/// Combine actual recipe blockers while honoring selected-architecture property fallback.
#[tokio::test]
async fn unsupported_features_follow_effective_fields_without_other_architecture_requirements() {
    let server = Server::start(Vec::new()).await;
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("state")).unwrap();
    let path = manifest(
        fixture.path(),
        "bat",
        json!({
            "version":"1", "url":server.url("/tool.exe"), "bin":"bat.exe",
            "pre_install":"throw 'private-hook'", "persist":["config", "themes"],
            "env_set":{"BAT_CONFIG_DIR":"$dir"}, "innosetup":true,
            "architecture":{
                "64bit":{"innosetup":false, "env_set":{}},
                "32bit":{"post_install":"throw 'unselected'", "installer":{"script":"throw 'unselected'"}}
            }
        }),
    );
    let results = installer(CacheMode::Use)
        .install(&root, vec![path], &CancellationToken::new())
        .await
        .unwrap();
    let error = results.into_iter().next().unwrap().result.unwrap_err();
    assert_eq!(
        error.to_string(),
        "unsupported features: pre_install, persist, env_set"
    );
    assert!(
        matches!(error, InstallError::UnsupportedFeatures { fields } if fields == ["pre_install", "persist", "env_set"])
    );
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    assert!(root.list().unwrap().is_empty());
}

#[tokio::test]
async fn cache_bypass_and_skipped_verification_preserve_provenance_without_cache_setup() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "skipped",
        json!({"version":"1","url":server.url("/app.txt"),"hash":"invalid-but-explicitly-skipped"}),
    );
    let mut options = InstallOptions::new(Architecture::X64);
    options.cache = CacheMode::Bypass;
    options.verification = VerificationPolicy::Skip;
    options.downloads.proxy = ProxyPolicy::Disabled;
    let mut installer = PortableInstaller::new(options).unwrap();
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        result.record.unverified_artifacts,
        [(0, UnverifiedReason::ExplicitSkip)]
    );
    assert_eq!(
        root.find("skipped")
            .unwrap()
            .unwrap()
            .record
            .unverified_artifacts,
        result.record.unverified_artifacts
    );
    assert!(!root_dir.path().join(".dokan/cache/artifacts").exists());
}

#[tokio::test]
async fn duplicates_already_installed_and_malformed_sources_are_local_failures() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "good",
        json!({"version":"1","url":server.url("/a.txt")}),
    );
    let bad = fixtures.path().join("malformed.json");
    fs::write(&bad, b"{").unwrap();
    let mut installer = installer(CacheMode::Bypass);
    let results = installer
        .install(
            &root,
            vec![bad, source.clone(), source.clone()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(results[0].result, Err(InstallError::Manifest(_))));
    assert!(results[1].result.is_ok());
    assert!(matches!(
        results[2].result,
        Err(InstallError::Duplicate { .. })
    ));
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        result[0].result,
        Err(InstallError::State(StateError::AlreadyInstalled { .. }))
    ));
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancellation_and_bad_zip_leave_no_installed_or_staged_package() {
    let server = Server::start(b"not a zip".to_vec()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "badzip",
        json!({"version":"1","url":server.url("/app.zip")}),
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut installer = installer(CacheMode::Bypass);
    let result = installer
        .install(&root, vec![source.clone()], &cancel)
        .await
        .unwrap();
    assert!(matches!(result[0].result, Err(InstallError::Cancelled)));
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(result[0].result, Err(InstallError::Stage(_))));
    assert!(root.list().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(root_dir.path().join(".dokan/work"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        fs::read_dir(root_dir.path().join(".dokan/transactions"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn cache_corruption_refetches_and_publication_failure_does_not_discard_a_valid_download() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "good",
        json!({"version":"1","url":server.url("/a.txt"),"hash":hash(b"abc")}),
    );
    let mut installer = installer(CacheMode::Use);
    installer
        .install(&root, vec![source.clone()], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    root.uninstall("good").unwrap();
    let entry = root_dir
        .path()
        .join(format!(".dokan/cache/artifacts/sha256-{}", hash(b"abc")));
    fs::write(&entry, b"corrupt").unwrap();
    let result = installer
        .install(&root, vec![source.clone()], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert!(!result.notices.is_empty());
    assert_eq!(fs::read(&entry).unwrap(), b"abc");
    root.uninstall("good").unwrap();
    fs::remove_file(&entry).unwrap();
    fs::create_dir(&entry).unwrap();
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(fs::read(result.prefix.join("a.txt")).unwrap(), b"abc");
    assert!(!result.notices.is_empty());
    assert!(entry.is_dir());
}

#[tokio::test]
async fn activation_waits_for_the_entire_download_phase() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (server_gate, server_started) = (Arc::clone(&gate), Arc::clone(&started));
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (gate, started) = (Arc::clone(&server_gate), Arc::clone(&server_started));
        async move {
            if request.uri().path() == "/hold.txt" {
                started.notify_one();
                gate.acquire().await.unwrap().forget();
            }
            b"abc"
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let first = manifest(
        fixtures.path(),
        "fast",
        json!({"version":"1","url":format!("{url}/fast.txt")}),
    );
    let second = manifest(
        fixtures.path(),
        "slow",
        json!({"version":"1","url":format!("{url}/hold.txt")}),
    );
    let mut installer = installer(CacheMode::Bypass);
    let cancel = CancellationToken::new();
    let install = installer.install(&root, vec![first, second], &cancel);
    let observe = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        assert!(root.list().unwrap().is_empty());
        gate.add_permits(1);
    };
    let (result, ()) = tokio::join!(install, observe);
    assert!(result.unwrap().iter().all(|result| result.result.is_ok()));
    assert_eq!(root.list().unwrap().len(), 2);
    server.abort();
}
