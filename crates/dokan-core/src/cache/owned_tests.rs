use super::*;
use crate::{
    Architecture, CancellationToken, LoadedManifest, StagingLimits, owned_artifact::OwnedArtifact,
};

/// Create a protected artifact with the same proof/ownership contract as internal transfers.
fn input(root: &Path, bytes: &[u8], requirement: &ArtifactVerification) -> OwnedArtifact {
    let temp = tempfile::Builder::new()
        .make_in(root, |path| {
            let mut options = std::fs::OpenOptions::new();
            options.read(true).write(true).create_new(true);
            crate::owned_artifact::protect(&mut options);
            options.open(path)
        })
        .unwrap();
    let (mut file, path) = temp.into_parts();
    file.write_all(bytes).unwrap();
    let mut verifier = ArtifactVerifier::new(requirement, bytes.len() as u64);
    verifier.update(bytes).unwrap();
    OwnedArtifact {
        file,
        guard: None,
        temporary: Some(path),
        expected: requirement.expected_digest().cloned(),
        verification: verifier.finish().unwrap(),
    }
}
fn manifest() -> LoadedManifest {
    LoadedManifest::from_slice("app", br#"{"version":"1","url":"https://example.invalid/app.exe","hash":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}"#).unwrap()
}

#[test]
fn move_publication_retains_reader_and_existing_winner() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let mut first = input(root.path(), b"abc", &artifact.verification);
    let old = first.temporary.as_ref().unwrap().to_path_buf();
    assert!(matches!(
        cache
            .publish_owned(artifact, &mut first, CacheMode::Use)
            .unwrap(),
        CachePublication::Published
    ));
    assert!(!old.exists());
    assert!(first.temporary.is_none());
    let mut second = input(root.path(), b"abc", &artifact.verification);
    assert!(matches!(
        cache
            .publish_owned(artifact, &mut second, CacheMode::Use)
            .unwrap(),
        CachePublication::AlreadyPresent
    ));
    let staged = crate::staging::stage_owned(
        &plan,
        vec![second],
        root.path(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    drop(staged);
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Use).unwrap(),
        CacheLookup::Hit(_)
    ));
}

/// Check each count independently with compact entries below the byte limit.
#[test]
fn index_count_limits_preserve_the_last_valid_index() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path();
    let path = directory.join(INDEX_FILE);
    let mut index = read_index(directory).unwrap();
    for i in 0..MAX_INDEX_ENTRIES {
        index.entries.insert(format!("sha256-{i:064x}"), vec![]);
    }
    write_index(directory, &index).unwrap();
    let prior = std::fs::read(&path).unwrap();
    let key = format!("sha256-{MAX_INDEX_ENTRIES:064x}");
    index.entries.insert(key.clone(), vec![]);
    assert!(write_index(directory, &index).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), prior);

    index.entries.clear();
    let reference = |i: usize| CacheReference {
        app: "app".into(),
        version: i.to_string(),
        filename: "app.exe".into(),
    };
    index
        .entries
        .insert(key.clone(), (0..MAX_INDEX_ENTRIES).map(reference).collect());
    write_index(directory, &index).unwrap();
    let prior = std::fs::read(&path).unwrap();
    index
        .entries
        .get_mut(&key)
        .unwrap()
        .push(reference(MAX_INDEX_ENTRIES));
    assert!(write_index(directory, &index).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), prior);
}

#[test]
fn cache_references_preserve_shared_blobs_and_app_removal_is_scoped() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let mut owned = input(root.path(), b"abc", &artifact.verification);
    assert!(matches!(
        cache
            .publish_owned(artifact, &mut owned, CacheMode::Use)
            .unwrap(),
        CachePublication::Published
    ));
    let key = CacheKey::from_requirement(&artifact.verification).unwrap();
    for (app, version) in [("first", "1"), ("second", "2")] {
        let reference = CacheReference {
            app: app.to_owned(),
            version: version.to_owned(),
            filename: artifact.source.filename().to_owned(),
        };
        cache.record_usage(&key, reference.clone()).unwrap();
        let path = cache.directory.join(INDEX_FILE);
        let before = File::open(&path).unwrap();
        cache.record_usage(&key, reference).unwrap();
        assert!(crate::owned_artifact::same_file(&before, &File::open(path).unwrap()).unwrap());
    }
    drop(owned);
    drop(cache);

    let entries = ArtifactCache::show(root.path(), &["first".to_owned()]).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].references[0].app, "first");
    let first =
        ArtifactCache::remove_for_apps(root.path(), Some(&["first".to_owned()]), None).unwrap();
    assert_eq!(first.references, 1);
    assert_eq!(first.files, 0);
    assert_eq!(first.bytes, 0);
    assert_eq!(first.per_app["first"].references, 1);
    assert_eq!(first.per_app["first"].files, 0);
    let entries = ArtifactCache::show(root.path(), &[]).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].references.len(), 1);
    assert_eq!(entries[0].references[0].app, "second");
    let second =
        ArtifactCache::remove_for_apps(root.path(), Some(&["second".to_owned()]), None).unwrap();
    assert_eq!(second.references, 1);
    assert_eq!(second.files, 1);
    assert!(second.bytes > 0);
    assert_eq!(second.per_app["second"].files, 1);
    assert_eq!(second.per_app["second"].bytes, second.bytes);
    assert!(ArtifactCache::show(root.path(), &[]).unwrap().is_empty());
}

#[test]
fn clearing_cache_removes_unattributed_digest_blobs() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let blob = cache.directory.join(format!("sha256-{}", "a".repeat(64)));
    std::fs::write(&blob, b"legacy").unwrap();
    drop(cache);
    let removed = ArtifactCache::remove_for_apps(root.path(), None, None).unwrap();
    assert_eq!(removed.files, 1);
    assert_eq!(removed.bytes, 6);
    assert!(!blob.exists());
}

#[test]
fn cross_device_copy_and_cache_failure_preserve_original_owner() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let mut owned = input(root.path(), b"abc", &artifact.verification);
    let original = owned.temporary.as_ref().unwrap().to_path_buf();
    assert!(
        cache
            .publish_owned_using(artifact, &mut owned, CacheMode::Use, |path, _| Err((
                io::Error::from(io::ErrorKind::PermissionDenied),
                path
            )))
            .is_err()
    );
    assert!(original.exists());
    assert!(matches!(
        cache
            .publish_owned_using(artifact, &mut owned, CacheMode::Use, |path, _| Err((
                io::Error::from(io::ErrorKind::CrossesDevices),
                path
            )))
            .unwrap(),
        CachePublication::Published
    ));
    assert!(original.exists());
    drop(owned);
    assert!(!original.exists());
    assert!(matches!(
        cache.lookup(artifact, CacheMode::Use).unwrap(),
        CacheLookup::Hit(_)
    ));
}

#[test]
fn owned_staging_rejects_changed_identity_length_and_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let mut owned = input(root.path(), b"abc", &plan.downloads[0].verification);
    owned.expected = None;
    assert!(
        crate::staging::stage_owned(
            &plan,
            vec![owned],
            root.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    let owned = input(root.path(), b"abc", &plan.downloads[0].verification);
    owned.file.set_len(2).unwrap();
    assert!(
        crate::staging::stage_owned(
            &plan,
            vec![owned],
            root.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_err()
    );
    let owned = input(root.path(), b"abc", &plan.downloads[0].verification);
    let old = owned.temporary.as_ref().unwrap().to_path_buf();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        crate::staging::stage_owned(
            &plan,
            vec![owned],
            root.path(),
            StagingLimits::default(),
            &cancel
        )
        .is_err()
    );
    assert!(!old.exists());
}

#[cfg(windows)]
#[test]
fn protected_inputs_exclude_external_writers() {
    let root = tempfile::tempdir().unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let owned = input(root.path(), b"abc", &plan.downloads[0].verification);
    assert!(
        std::fs::OpenOptions::new()
            .write(true)
            .open(owned.temporary.as_ref().unwrap())
            .is_err()
    );
}

/// Compare moving and copying the same verified payload without timing thresholds.
#[test]
#[ignore = "local release artifact publication benchmark"]
fn owned_publication_benchmark() {
    let bytes = vec![7; 16 * 1024 * 1024];
    use sha2::Digest;
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let manifest = LoadedManifest::from_slice("app", &serde_json::to_vec(&serde_json::json!({"version":"1", "url":"https://example.invalid/app.exe", "hash":hash})).unwrap()).unwrap();
    let plan = manifest.plan(Architecture::X64).unwrap();
    for copy in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
        let mut owned = input(root.path(), &bytes, &plan.downloads[0].verification);
        let started = std::time::Instant::now();
        if copy {
            cache
                .publish_owned_using(&plan.downloads[0], &mut owned, CacheMode::Use, |path, _| {
                    Err((io::Error::from(io::ErrorKind::CrossesDevices), path))
                })
                .unwrap();
        } else {
            cache
                .publish_owned(&plan.downloads[0], &mut owned, CacheMode::Use)
                .unwrap();
        }
        println!(
            "copy={copy}, elapsed={:?}, payload_bytes={}",
            started.elapsed(),
            bytes.len()
        );
    }
}

/// A successful callback can leave a different file at the destination.
#[test]
fn substituted_publication_preserves_the_verified_reader() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let mut owned = input(root.path(), b"abc", &artifact.verification);
    let result =
        cache.publish_owned_using(artifact, &mut owned, CacheMode::Use, |_, destination| {
            std::fs::write(destination, b"xyz").unwrap();
            Ok(())
        });
    assert!(result.is_err());
    owned.file.rewind().unwrap();
    let mut bytes = Vec::new();
    owned.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"abc");
}

#[test]
fn publication_race_winner_is_verified_and_original_is_discarded() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let mut owned = input(root.path(), b"abc", &artifact.verification);
    let original = owned.temporary.as_ref().unwrap().to_path_buf();
    let result = cache
        .publish_owned_using(artifact, &mut owned, CacheMode::Use, |path, destination| {
            std::fs::write(destination, b"abc").unwrap();
            Err((io::Error::from(io::ErrorKind::AlreadyExists), path))
        })
        .unwrap();
    assert!(matches!(result, CachePublication::AlreadyPresent));
    assert!(!original.exists());
    assert!(owned.temporary.is_none());
}

#[test]
fn cache_limits_retain_download_and_unverified_inputs_bypass_publication() {
    let root = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::open(
        root.path(),
        CacheOptions {
            max_artifact_bytes: 2,
        },
    )
    .unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let mut owned = input(root.path(), b"abc", &plan.downloads[0].verification);
    assert!(
        cache
            .publish_owned(&plan.downloads[0], &mut owned, CacheMode::Use)
            .is_err()
    );
    assert!(owned.temporary.as_ref().unwrap().exists());
    let skipped = manifest
        .plan_with_policy(Architecture::X64, crate::VerificationPolicy::Skip)
        .unwrap();
    let mut owned = input(root.path(), b"abc", &skipped.downloads[0].verification);
    assert!(matches!(
        cache
            .publish_owned(&skipped.downloads[0], &mut owned, CacheMode::Use)
            .unwrap(),
        CachePublication::Bypassed(_)
    ));
    assert!(
        crate::staging::stage_owned(
            &skipped,
            vec![owned],
            root.path(),
            StagingLimits::default(),
            &CancellationToken::new()
        )
        .is_ok()
    );
}

#[cfg(windows)]
#[test]
fn stale_owner_registry_does_not_weaken_replaced_entry_protection() {
    let root = tempfile::tempdir().unwrap();
    let first_cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let other_cache = ArtifactCache::open(root.path(), CacheOptions::default()).unwrap();
    let manifest = manifest();
    let plan = manifest.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    let key = CacheKey::from_requirement(&artifact.verification).unwrap();
    let mut original = input(root.path(), b"abc", &artifact.verification);
    first_cache
        .publish_owned(artifact, &mut original, CacheMode::Use)
        .unwrap();
    other_cache.remove(&key).unwrap();
    let mut replacement = input(root.path(), b"abc", &artifact.verification);
    other_cache
        .publish_owned(artifact, &mut replacement, CacheMode::Use)
        .unwrap();
    drop(replacement);
    let CacheLookup::Hit(hit) = first_cache.lookup_owned(artifact, CacheMode::Use).unwrap() else {
        panic!("expected replacement entry");
    };
    let path = root.path().join("artifacts").join(key.to_string());
    assert!(std::fs::OpenOptions::new().write(true).open(path).is_err());
    drop(hit);
}
