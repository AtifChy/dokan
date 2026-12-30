use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Barrier},
};

use dokan_core::{
    Architecture, ArtifactCache, CacheBypassReason, CacheError, CacheKey, CacheLookup, CacheMode,
    CacheOptions, CachePublication, CancellationToken, DownloadOptions, DownloadRequest,
    DownloadedArtifact, Downloader, LoadedManifest, ProxyPolicy, UnverifiedReason,
    VerificationError, VerificationPolicy,
};

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn manifest(url: &str, hash: Option<&str>, version: &str) -> LoadedManifest {
    let mut json = serde_json::json!({ "version": version, "url": url });
    if let Some(hash) = hash {
        json["hash"] = serde_json::json!(hash)
    }
    LoadedManifest::from_slice("test", &serde_json::to_vec(&json).unwrap()).unwrap()
}

fn open(root: &Path) -> ArtifactCache {
    ArtifactCache::open(root, CacheOptions::default()).unwrap()
}

fn entry(root: &Path, manifest: &LoadedManifest) -> std::path::PathBuf {
    let plan = manifest.plan(Architecture::X64).unwrap();
    root.join("artifacts").join(
        CacheKey::from_requirement(&plan.downloads[0].verification)
            .unwrap()
            .to_string(),
    )
}

async fn download(
    body: Vec<u8>,
    hash: Option<&str>,
    version: &str,
    policy: VerificationPolicy,
) -> (LoadedManifest, DownloadedArtifact, tempfile::TempDir) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.zip", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(move || {
        let body = body.clone();
        async move { body }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let manifest = manifest(&url, hash, version);
    let plan = manifest
        .plan_with_policy(Architecture::X64, policy)
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let result = Downloader::new(DownloadOptions {
        proxy: ProxyPolicy::Disabled,
        ..Default::default()
    })
    .unwrap()
    .download_batch(
        &[DownloadRequest::new(&plan.downloads[0])],
        root.path(),
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .pop()
    .unwrap()
    .result
    .unwrap();
    server.abort();
    let _ = server.await;
    (manifest, result, root)
}

#[tokio::test]
async fn published_entries_survive_download_and_cache_owners_and_return_rewound_readers() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let (manifest, download, download_root) =
        download(b"abc".to_vec(), Some(ABC), "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Use).unwrap(),
        CacheLookup::Miss
    ));
    assert_eq!(
        cache.publish(artifact, &download, CacheMode::Use).unwrap(),
        CachePublication::Published
    );
    let original = download.path().to_owned();
    assert!(original.exists());
    drop(download);
    assert!(!original.exists());
    drop(download_root);
    drop(cache);
    let cache = open(root.path());
    let CacheLookup::Hit(mut hit) = cache.lookup(artifact, CacheMode::Use).unwrap() else {
        panic!("expected hit")
    };
    assert_eq!(hit.filename(), "app.zip");
    assert_eq!(hit.verification().bytes_processed(), 3);
    let mut bytes = Vec::new();
    hit.reader().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"abc");
    assert!(
        hit.reader().write_all(b"x").is_err(),
        "cache reader must be read-only"
    );
    assert!(entry(root.path(), &manifest).exists());
}

#[tokio::test]
async fn unverified_downloads_are_retained_separately_and_removed_by_app() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let (manifest, download, _download_root) =
        download(b"abc".to_vec(), None, "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    let reference = dokan_core::CacheReference {
        app: "test".to_owned(),
        version: "1".to_owned(),
        filename: "app.zip".to_owned(),
    };
    assert!(matches!(
        download.verification(),
        dokan_core::VerificationOutcome::Unverified {
            reason: UnverifiedReason::MissingHash,
            ..
        }
    ));
    cache
        .publish_unverified(reference, UnverifiedReason::MissingHash, &download)
        .unwrap();
    assert!(
        matches!(
            cache.lookup(&plan.downloads[0], CacheMode::Use).unwrap(),
            CacheLookup::Bypassed(CacheBypassReason::Unverified(UnverifiedReason::MissingHash))
        ),
        "unverified cache files must never satisfy a download cache lookup"
    );
    drop(cache);

    let entries = ArtifactCache::show_unverified(root.path(), &[]).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].reason, UnverifiedReason::MissingHash);
    assert_eq!(entries[0].bytes, 3);
    let stored = root
        .path()
        .join("artifacts/unverified")
        .join(&entries[0].key);
    assert_eq!(fs::read(stored).unwrap(), b"abc");
    let other = ArtifactCache::remove_unverified_for_apps(root.path(), Some(&["other".to_owned()]))
        .unwrap();
    assert_eq!(other.references, 0);
    assert_eq!(other.files, 0);
    assert_eq!(other.bytes, 0);
    let removed =
        ArtifactCache::remove_unverified_for_apps(root.path(), Some(&["test".to_owned()])).unwrap();
    assert_eq!(removed.references, 1);
    assert_eq!(removed.files, 1);
    assert_eq!(removed.bytes, 3);
    assert_eq!(removed.per_app["test"].bytes, 3);
    assert!(
        ArtifactCache::show_unverified(root.path(), &[])
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn every_supported_algorithm_can_publish_and_reverify() {
    for hash in [
        "md5:900150983cd24fb0d6963f7d28e17f72",
        "sha1:a9993e364706816aba3e25717850c26c9cd0d89d",
        ABC,
        "sha512:ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
    ] {
        let root = tempfile::tempdir().unwrap();
        let cache = open(root.path());
        let (manifest, downloaded, _download_root) =
            download(b"abc".to_vec(), Some(hash), "1", VerificationPolicy::Check).await;
        let plan = manifest.plan(Architecture::X64).unwrap();
        cache
            .publish(&plan.downloads[0], &downloaded, CacheMode::Use)
            .unwrap();
        assert!(matches!(
            cache.lookup(&plan.downloads[0], CacheMode::Use).unwrap(),
            CacheLookup::Hit(_)
        ));
    }
}

#[test]
fn keys_use_typed_digest_bytes_and_ignore_source_names_and_secrets() {
    let first = manifest(
        "https://first.test/private?token=secret#/one.zip",
        Some(ABC),
        "arbitrary-version",
    );
    let second = manifest(
        "https://other.test/another.zip",
        Some(&format!("SHA256:{}", ABC.to_uppercase())),
        "2",
    );
    let first = first.plan(Architecture::X64).unwrap();
    let second = second.plan(Architecture::X64).unwrap();
    let a = CacheKey::from_requirement(&first.downloads[0].verification).unwrap();
    let b = CacheKey::from_requirement(&second.downloads[0].verification).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.to_string(), format!("sha256-{ABC}"));
    assert!(!a.to_string().contains("secret"));
    assert!(!a.to_string().contains(':'));
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    fs::write(root.path().join("artifacts").join(a.to_string()), b"abc").unwrap();
    let CacheLookup::Hit(hit) = cache.lookup(&second.downloads[0], CacheMode::Use).unwrap() else {
        panic!()
    };
    assert_eq!(hit.filename(), "another.zip");
}

#[tokio::test]
async fn all_unverified_reasons_bypass_lookup_and_publication() {
    for (hash, version, policy, reason) in [
        (
            None,
            "1",
            VerificationPolicy::Check,
            UnverifiedReason::MissingHash,
        ),
        (
            Some("bad"),
            "nightly",
            VerificationPolicy::Check,
            UnverifiedReason::Nightly,
        ),
        (
            Some(ABC),
            "1",
            VerificationPolicy::Skip,
            UnverifiedReason::ExplicitSkip,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let cache = open(root.path());
        let (manifest, downloaded, _download_root) =
            download(b"abc".to_vec(), hash, version, policy).await;
        let plan = manifest
            .plan_with_policy(Architecture::X64, policy)
            .unwrap();
        let artifact = &plan.downloads[0];
        assert!(CacheKey::from_requirement(&artifact.verification).is_none());
        assert!(
            matches!(cache.lookup(artifact, CacheMode::Use).unwrap(), CacheLookup::Bypassed(CacheBypassReason::Unverified(r)) if r == reason)
        );
        assert_eq!(
            cache
                .publish(artifact, &downloaded, CacheMode::Use)
                .unwrap(),
            CachePublication::Bypassed(CacheBypassReason::Unverified(reason))
        );
        assert_eq!(
            fs::read_dir(root.path().join("artifacts")).unwrap().count(),
            1
        ); // lease only
        assert!(downloaded.path().exists());
    }
}

#[tokio::test]
async fn refresh_skips_hits_but_publishes_and_bypass_neither_reads_nor_writes_entries() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let (manifest, downloaded, _download_root) =
        download(b"abc".to_vec(), Some(ABC), "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    assert_eq!(
        cache
            .publish(artifact, &downloaded, CacheMode::Bypass)
            .unwrap(),
        CachePublication::Bypassed(CacheBypassReason::Policy)
    );
    assert!(!entry(root.path(), &manifest).exists());
    assert_eq!(
        cache
            .publish(artifact, &downloaded, CacheMode::Refresh)
            .unwrap(),
        CachePublication::Published
    );
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Refresh).unwrap(),
        CacheLookup::Miss
    ));
    fs::write(entry(root.path(), &manifest), b"corrupt").unwrap();
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Bypass).unwrap(),
        CacheLookup::Bypassed(CacheBypassReason::Policy)
    ));
    assert_eq!(
        cache
            .publish(artifact, &downloaded, CacheMode::Bypass)
            .unwrap(),
        CachePublication::Bypassed(CacheBypassReason::Policy)
    );
    assert_eq!(fs::read(entry(root.path(), &manifest)).unwrap(), b"corrupt");
}

#[test]
fn corrupt_hits_are_errors_and_explicit_eviction_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let manifest = manifest("https://example.test/a.zip", Some(ABC), "1");
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let key = CacheKey::from_requirement(&artifact.verification).unwrap();
    fs::write(entry(root.path(), &manifest), b"abd").unwrap();
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Use),
        Err(CacheError::Integrity {
            source: VerificationError::DigestMismatch { .. },
            ..
        })
    ));
    assert_eq!(fs::read(entry(root.path(), &manifest)).unwrap(), b"abd");
    assert!(cache.remove(&key).unwrap());
    assert!(!cache.remove(&key).unwrap());
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Use).unwrap(),
        CacheLookup::Miss
    ));
}

#[tokio::test]
async fn publication_revalidates_changed_downloads_and_preserves_them_on_failure() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let (manifest, downloaded, _download_root) =
        download(b"abc".to_vec(), Some(ABC), "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    fs::write(downloaded.path(), b"abd").unwrap();
    assert!(matches!(
        cache.publish(&plan.downloads[0], &downloaded, CacheMode::Use),
        Err(CacheError::Integrity { .. })
    ));
    assert!(downloaded.path().exists());
    assert!(!entry(root.path(), &manifest).exists());
    assert_eq!(
        fs::read_dir(root.path().join("artifacts")).unwrap().count(),
        1
    );
}

#[tokio::test]
async fn unverified_transfers_cannot_be_promoted_by_a_new_checked_plan() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let (manifest, downloaded, _download_root) =
        download(b"abc".to_vec(), Some(ABC), "1", VerificationPolicy::Skip).await;
    let checked = manifest.plan(Architecture::X64).unwrap();
    assert!(matches!(
        cache.publish(&checked.downloads[0], &downloaded, CacheMode::Use),
        Err(CacheError::DownloadProvenance { .. })
    ));
    assert!(!entry(root.path(), &manifest).exists());
}

#[tokio::test]
async fn cache_caps_apply_to_copy_and_hits_and_zero_accepts_only_empty_files() {
    let root = tempfile::tempdir().unwrap();
    let limited = ArtifactCache::open(
        root.path(),
        CacheOptions {
            max_artifact_bytes: 2,
        },
    )
    .unwrap();
    let (manifest, downloaded, _download_root) =
        download(b"abc".to_vec(), Some(ABC), "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    assert!(matches!(
        limited.publish(&plan.downloads[0], &downloaded, CacheMode::Use),
        Err(CacheError::Integrity {
            source: VerificationError::SizeLimitExceeded { limit: 2 },
            ..
        })
    ));
    open(root.path())
        .publish(&plan.downloads[0], &downloaded, CacheMode::Use)
        .unwrap();
    assert!(matches!(
        limited.lookup(&plan.downloads[0], CacheMode::Use),
        Err(CacheError::Integrity {
            source: VerificationError::SizeLimitExceeded { .. },
            ..
        })
    ));

    let zero = ArtifactCache::open(
        root.path(),
        CacheOptions {
            max_artifact_bytes: 0,
        },
    )
    .unwrap();
    let (empty, downloaded, _empty_root) =
        download(Vec::new(), Some(EMPTY), "1", VerificationPolicy::Check).await;
    let empty = empty.plan(Architecture::X64).unwrap();
    assert_eq!(
        zero.publish(&empty.downloads[0], &downloaded, CacheMode::Use)
            .unwrap(),
        CachePublication::Published
    );
    let CacheLookup::Hit(hit) = zero.lookup(&empty.downloads[0], CacheMode::Use).unwrap() else {
        panic!()
    };
    assert_eq!(hit.verification().bytes_processed(), 0);
}

#[tokio::test]
async fn simultaneous_publishers_do_not_overwrite_and_leave_one_complete_entry() {
    let root = tempfile::tempdir().unwrap();
    let bytes: Vec<_> = (0..1_000_003).map(|i| (i % 251) as u8).collect();
    use sha2::Digest;
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let (manifest, downloaded, _download_root) =
        download(bytes.clone(), Some(&hash), "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    let gate = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        #[expect(
            clippy::needless_collect,
            reason = "spawn both publishers before joining. Joining a lazy iterator would deadlock at the barrier"
        )]
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let gate = Arc::clone(&gate);
                let plan = &plan;
                let downloaded = &downloaded;
                let root = root.path();
                scope.spawn(move || {
                    let cache = open(root);
                    gate.wait();
                    cache
                        .publish(&plan.downloads[0], downloaded, CacheMode::Use)
                        .unwrap()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        results
            .iter()
            .filter(|&&r| r == CachePublication::Published)
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|&&r| r == CachePublication::AlreadyPresent)
            .count(),
        1
    );
    assert_eq!(fs::read(entry(root.path(), &manifest)).unwrap(), bytes);
    assert_eq!(
        fs::read_dir(root.path().join("artifacts")).unwrap().count(),
        2
    );
}

#[tokio::test]
async fn corrupt_existing_entry_is_never_replaced_without_explicit_eviction() {
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let (manifest, downloaded, _download_root) =
        download(b"abc".to_vec(), Some(ABC), "1", VerificationPolicy::Check).await;
    let plan = manifest.plan(Architecture::X64).unwrap();
    fs::write(entry(root.path(), &manifest), b"corrupt").unwrap();
    assert!(matches!(
        cache.publish(&plan.downloads[0], &downloaded, CacheMode::Refresh),
        Err(CacheError::Integrity { .. })
    ));
    assert_eq!(fs::read(entry(root.path(), &manifest)).unwrap(), b"corrupt");
    cache
        .remove(&CacheKey::from_requirement(&plan.downloads[0].verification).unwrap())
        .unwrap();
    assert_eq!(
        cache
            .publish(&plan.downloads[0], &downloaded, CacheMode::Refresh)
            .unwrap(),
        CachePublication::Published
    );
}

#[test]
fn recovery_requires_all_users_to_close_and_preserves_complete_and_unrelated_files() {
    let root = tempfile::tempdir().unwrap();
    let first = open(root.path());
    let second = open(root.path());
    let partial = root
        .path()
        .join("artifacts/.dokan-cache-0123456789abcdef.part");
    fs::write(&partial, b"interrupted").unwrap();
    let other = root.path().join("artifacts/do-not-remove.txt");
    fs::write(&other, b"user").unwrap();
    let odd = root
        .path()
        .join("artifacts/.dokan-cache-not-generated.part");
    fs::write(&odd, b"user").unwrap();
    let manifest = manifest("https://example.test/app.zip", Some(ABC), "1");
    fs::write(entry(root.path(), &manifest), b"abc").unwrap();
    assert!(matches!(
        ArtifactCache::recover(root.path(), 100),
        Err(CacheError::Busy { .. })
    ));
    drop(first);
    assert!(matches!(
        ArtifactCache::recover(root.path(), 100),
        Err(CacheError::Busy { .. })
    ));
    assert!(partial.exists());
    drop(second);
    let recovery = ArtifactCache::recover(root.path(), 100).unwrap();
    assert_eq!(recovery.removed, 1);
    assert!(recovery.complete);
    assert!(!partial.exists());
    assert!(other.exists() && odd.exists() && entry(root.path(), &manifest).exists());
    assert_eq!(ArtifactCache::recover(root.path(), 100).unwrap().removed, 0);
}

#[test]
fn recovery_scan_is_bounded_and_zero_limit_is_invalid() {
    let root = tempfile::tempdir().unwrap();
    drop(open(root.path()));
    for i in 0..10 {
        fs::write(
            root.path()
                .join(format!("artifacts/.dokan-cache-{i:016}.part")),
            b"x",
        )
        .unwrap();
    }
    assert!(matches!(
        ArtifactCache::recover(root.path(), 0),
        Err(CacheError::InvalidRecoveryLimit)
    ));
    let limited = ArtifactCache::recover(root.path(), 1).unwrap();
    assert_eq!(limited.scanned, 1);
    assert!(limited.removed <= 1);
    assert!(!limited.complete);
    let remainder = ArtifactCache::recover(root.path(), 100).unwrap();
    assert_eq!(remainder.removed + limited.removed, 10);
    assert!(remainder.complete);
}

#[test]
fn invalid_root_layout_entries_and_partial_directories_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    assert!(ArtifactCache::open(&root.path().join("absent"), CacheOptions::default()).is_err());
    fs::write(root.path().join("file"), b"x").unwrap();
    assert!(matches!(
        ArtifactCache::open(&root.path().join("file"), CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    fs::write(root.path().join("artifacts"), b"x").unwrap();
    assert!(matches!(
        ArtifactCache::open(root.path(), CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    fs::remove_file(root.path().join("artifacts")).unwrap();
    let cache = open(root.path());
    let manifest = manifest("https://example.test/a.zip", Some(ABC), "1");
    let plan = manifest.plan(Architecture::X64).unwrap();
    fs::create_dir(entry(root.path(), &manifest)).unwrap();
    assert!(matches!(
        cache.lookup(&plan.downloads[0], CacheMode::Use),
        Err(CacheError::UnsafePath { .. })
    ));
    assert!(matches!(
        cache.remove(&CacheKey::from_requirement(&plan.downloads[0].verification).unwrap()),
        Err(CacheError::UnsafePath { .. })
    ));
    drop(cache);
    let partial = root
        .path()
        .join("artifacts/.dokan-cache-0123456789abcdef.part");
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("keep"), b"safe").unwrap();
    assert!(matches!(
        ArtifactCache::recover(root.path(), 100),
        Err(CacheError::UnsafePath { .. })
    ));
    assert!(partial.join("keep").exists());
}

#[test]
fn invalid_lease_file_is_rejected_and_exclusive_lease_blocks_new_users() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("artifacts")).unwrap();
    fs::create_dir(root.path().join("artifacts/.lease")).unwrap();
    assert!(matches!(
        ArtifactCache::open(root.path(), CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    fs::remove_dir(root.path().join("artifacts/.lease")).unwrap();
    let guard = fs::File::create(root.path().join("artifacts/.lease")).unwrap();
    guard.try_lock().unwrap();
    assert!(matches!(
        ArtifactCache::open(root.path(), CacheOptions::default()),
        Err(CacheError::Busy { .. })
    ));
    drop(guard);
    drop(open(root.path()));
}

#[test]
fn cache_leases_and_crash_recovery_work_across_processes() {
    const CHILD_ROOT: &str = "DOKAN_CACHE_TEST_CHILD_ROOT";
    const CHILD_ACTION: &str = "DOKAN_CACHE_TEST_CHILD_ACTION";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = Path::new(&root);
        match std::env::var(CHILD_ACTION).unwrap().as_str() {
            "busy" => assert!(matches!(
                ArtifactCache::recover(root, 100),
                Err(CacheError::Busy { .. })
            )),
            "crash" => {
                let _cache = open(root);
                let mut partial = tempfile::Builder::new()
                    .prefix(".dokan-cache-")
                    .suffix(".part")
                    .rand_bytes(16)
                    .tempfile_in(root.join("artifacts"))
                    .unwrap();
                partial.write_all(b"incomplete").unwrap();
                // Simulate abrupt process termination: no Rust destructors run.
                std::process::exit(0);
            }
            _ => panic!("unknown child action"),
        }
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let child = |action: &str| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cache_leases_and_crash_recovery_work_across_processes",
            ])
            .env(CHILD_ROOT, root.path())
            .env(CHILD_ACTION, action)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    child("busy");
    drop(cache);
    child("crash");
    assert_eq!(ArtifactCache::recover(root.path(), 100).unwrap().removed, 1);
    drop(open(root.path()));
}

#[cfg(unix)]
#[test]
fn links_are_rejected_without_touching_the_target() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), root.path().join("artifacts")).unwrap();
    assert!(matches!(
        ArtifactCache::open(root.path(), CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    fs::remove_file(root.path().join("artifacts")).unwrap();
    let cache = open(root.path());
    let manifest = manifest("https://example.test/a.zip", Some(ABC), "1");
    let target = outside.path().join("keep");
    fs::write(&target, b"abc").unwrap();
    symlink(&target, entry(root.path(), &manifest)).unwrap();
    assert!(matches!(
        cache.lookup(
            &manifest.plan(Architecture::X64).unwrap().downloads[0],
            CacheMode::Use
        ),
        Err(CacheError::UnsafePath { .. })
    ));
    drop(cache);
    symlink(
        &target,
        root.path()
            .join("artifacts/.dokan-cache-0123456789abcdef.part"),
    )
    .unwrap();
    assert!(matches!(
        ArtifactCache::recover(root.path(), 100),
        Err(CacheError::UnsafePath { .. })
    ));
    assert_eq!(fs::read(&target).unwrap(), b"abc");
}

#[cfg(windows)]
#[test]
fn junctions_in_layout_entry_partial_and_root_are_rejected_without_touching_targets() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("keep");
    fs::write(&sentinel, b"safe").unwrap();
    let layout = root.path().join("artifacts");
    junction::create(outside.path(), &layout).unwrap();
    assert!(matches!(
        ArtifactCache::open(root.path(), CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    junction::delete(&layout).unwrap();
    fs::remove_dir(&layout).unwrap();
    let cache = open(root.path());
    let manifest = manifest("https://example.test/a.zip", Some(ABC), "1");
    let plan = manifest.plan(Architecture::X64).unwrap();
    let path = entry(root.path(), &manifest);
    junction::create(outside.path(), &path).unwrap();
    assert!(matches!(
        cache.lookup(&plan.downloads[0], CacheMode::Use),
        Err(CacheError::UnsafePath { .. })
    ));
    assert!(matches!(
        cache.remove(&CacheKey::from_requirement(&plan.downloads[0].verification).unwrap()),
        Err(CacheError::UnsafePath { .. })
    ));
    drop(cache);
    let partial = layout.join(".dokan-cache-0123456789abcdef.part");
    junction::create(outside.path(), &partial).unwrap();
    assert!(matches!(
        ArtifactCache::recover(root.path(), 100),
        Err(CacheError::UnsafePath { .. })
    ));
    for path in [&path, &partial] {
        junction::delete(path).unwrap();
        fs::remove_dir(path).unwrap();
    }
    fs::remove_file(layout.join(".lease")).unwrap();
    junction::create(outside.path(), layout.join(".lease")).unwrap();
    assert!(matches!(
        ArtifactCache::open(root.path(), CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    junction::delete(layout.join(".lease")).unwrap();
    fs::remove_dir(layout.join(".lease")).unwrap();
    let root_link = root.path().join("root-link");
    junction::create(outside.path(), &root_link).unwrap();
    assert!(matches!(
        ArtifactCache::open(&root_link, CacheOptions::default()),
        Err(CacheError::UnsafePath { .. })
    ));
    junction::delete(&root_link).unwrap();
    fs::remove_dir(root_link).unwrap();
    assert_eq!(fs::read(sentinel).unwrap(), b"safe");
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
}

#[test]
fn prune_evicts_aged_and_over_quota_blobs_and_updates_indexes() {
    use std::time::{Duration, SystemTime};

    use dokan_core::CacheRetentionPolicy;

    let root = tempfile::tempdir().unwrap();
    let cache = open(root.path());
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
    let old_time = now - Duration::from_secs(3600);
    let mid_time = now - Duration::from_secs(600);
    let new_time = now - Duration::from_secs(60);

    let blobs = [
        (
            "sha256-0000000000000000000000000000000000000000000000000000000000000001",
            100u64,
            old_time,
        ),
        (
            "sha256-0000000000000000000000000000000000000000000000000000000000000002",
            100u64,
            mid_time,
        ),
        (
            "sha256-0000000000000000000000000000000000000000000000000000000000000003",
            100u64,
            new_time,
        ),
    ];
    let artifacts = root.path().join("artifacts");
    let mut entries = serde_json::Map::new();
    for (key, size, modified) in blobs {
        let path = artifacts.join(key);
        let file = fs::File::create(&path).unwrap();
        file.set_len(size).unwrap();
        file.set_modified(modified).unwrap();
        entries.insert(
            key.to_owned(),
            serde_json::json!([{ "app": "demo", "version": "1", "filename": "a.zip" }]),
        );
    }
    fs::write(
        artifacts.join(".index.json"),
        serde_json::to_vec(&serde_json::json!({ "schema": 1, "entries": entries })).unwrap(),
    )
    .unwrap();

    // Active shared lease blocks pruning.
    let busy = ArtifactCache::prune_at(
        root.path(),
        CacheRetentionPolicy {
            max_total_bytes: Some(100),
            max_age: Some(Duration::from_secs(1800)),
        },
        now,
    );
    assert!(matches!(busy, Err(CacheError::Busy { .. })));
    drop(cache);

    let report = ArtifactCache::prune_at(
        root.path(),
        CacheRetentionPolicy {
            max_total_bytes: Some(100),
            max_age: Some(Duration::from_secs(1800)),
        },
        now,
    )
    .unwrap();
    assert_eq!(report.scanned, 3);
    assert_eq!(report.removed_files, 2);
    assert_eq!(report.removed_bytes, 200);
    assert_eq!(report.removed_references, 2);
    assert!(!artifacts.join(blobs[0].0).exists());
    assert!(!artifacts.join(blobs[1].0).exists());
    assert!(artifacts.join(blobs[2].0).exists());
    let remaining = ArtifactCache::show(root.path(), &[]).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].key, blobs[2].0);
}
