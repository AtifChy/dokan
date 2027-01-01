use super::*;

/// A bootstrap-style record and two inert binaries, all under a disposable root.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join(BIN);
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join(CLI), b"old cli").unwrap();
    fs::write(bin.join(SHIM), b"old shim").unwrap();
    let marker = serde_json::json!({
        "schema_version": 1, "source": "github-release", "repository": REPOSITORY,
        "version": "0.0.20", "tag": "v0.0.20", "target": TARGET, "commit": "a".repeat(40),
        "installed_at": "2026-12-01T00:00:00Z", "root": root.path(), "files": hashes(&bin).unwrap()
    });
    fs::write(bin.join(MARKER), marker.to_string()).unwrap();
    (root, bin)
}

#[test]
fn release_order_matches_the_bootstrap_installer() {
    let versions = [
        "0.0.20",
        "0.1.0-rc1",
        "0.1.0-rc2",
        "0.1.0-rc10",
        "0.1.0",
        "0.1.1",
    ];
    let ordered = versions.map(|v| v.parse::<Version>().unwrap());
    assert!(ordered.windows(2).all(|v| v[0] < v[1]));
    assert_eq!(ordered.map(|v| v.to_string()), versions);
    for invalid in [
        "0.1",
        "0.1.2.3",
        "0.01.0",
        "v0.1.0",
        "0.1.0-rc0",
        "0.1.0-rc01",
        "0.1.0-RC1",
        "0.1.0-rc1+build",
    ] {
        assert!(invalid.parse::<Version>().is_err(), "{invalid}");
    }
}

#[test]
fn validates_the_invoked_copy_and_both_file_digests() {
    let (_root, bin) = fixture();
    assert_eq!(installation(&bin.join(CLI), false).unwrap(), bin);
    assert!(installation(&bin.join(SHIM), false).is_err());
    let original = owned(&bin, "0.0.20").unwrap();
    assert!(owned(&bin, "0.0.19").is_err());
    for name in [CLI, SHIM] {
        let bytes = fs::read(bin.join(name)).unwrap();
        fs::write(bin.join(name), b"modified").unwrap();
        assert!(owned(&bin, "0.0.20").is_err());
        fs::write(bin.join(name), bytes).unwrap();
    }
    let mut foreign = original;
    foreign.repository = "other/dokan".into();
    fs::write(bin.join(MARKER), serde_json::to_vec(&foreign).unwrap()).unwrap();
    assert!(owned(&bin, "0.0.20").is_err());
}

#[cfg(windows)]
#[test]
fn update_lease_is_exclusive_and_released_on_close() {
    let (_root, bin) = fixture();
    let lease = acquire(&bin).unwrap();
    assert!(acquire(&bin).is_err());
    drop(lease);
    assert!(!bin.join(LOCK).exists());
    drop(acquire(&bin).unwrap());
}

/// Write the two staged release executables into a temporary staging directory.
fn write_stage_binaries(stage: &Path) {
    fs::write(stage.join(CLI), b"new cli").unwrap();
    fs::write(stage.join(SHIM), b"new shim").unwrap();
}

#[test]
fn staged_upgrade_preserves_bootstrap_ownership_and_package_data() {
    let (root, bin) = fixture();
    let unrelated = root.path().join("apps");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("sentinel"), b"keep").unwrap();
    let stage = tempfile::tempdir_in(&bin).unwrap();
    write_stage_binaries(stage.path());
    let version = "0.1.0-rc1";
    prepare(
        stage.path(),
        owned(&bin, "0.0.20").unwrap(),
        version.into(),
        "b".repeat(40),
    )
    .unwrap();
    activation::activate(&bin, stage.path()).unwrap();
    activation::recover_owned(&bin, version).unwrap();
    let installed = owned(&bin, version).unwrap();
    assert_eq!(installed.commit, "b".repeat(40));
    assert_eq!(fs::read(bin.join(CLI)).unwrap(), b"new cli");
    assert_eq!(fs::read(bin.join(SHIM)).unwrap(), b"new shim");
    assert_eq!(fs::read(unrelated.join("sentinel")).unwrap(), b"keep");
}

#[cfg(windows)]
#[tokio::test]
async fn recover_from_the_renamed_cli_when_publication_was_interrupted() {
    let (_root, bin) = fixture();
    let stage = tempfile::tempdir_in(&bin).unwrap();
    write_stage_binaries(stage.path());
    prepare(
        stage.path(),
        owned(&bin, "0.0.20").unwrap(),
        "0.1.0".into(),
        "b".repeat(40),
    )
    .unwrap();
    activation::activate(&bin, stage.path()).unwrap();
    // Recreate the state immediately before the last rename.
    fs::remove_file(bin.join(CLI)).unwrap();
    let mut events = Vec::new();
    let result = run_with_progress(
        &bin.join(activation::CLI_BACKUP),
        "0.0.20",
        Options {
            recover: true,
            ..Default::default()
        },
        |event| events.push(event),
    )
    .await
    .unwrap();
    assert_eq!(result, Outcome::Recovered);
    assert_eq!(events, [Event::Recovering]);
    assert_eq!(fs::read(bin.join(CLI)).unwrap(), b"old cli");
    assert_eq!(fs::read(bin.join(SHIM)).unwrap(), b"old shim");
    assert!(!bin.join(activation::JOURNAL).exists());
    owned(&bin, "0.0.20").unwrap();
}

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
#[tokio::test]
async fn local_validation_failure_emits_no_network_events() {
    let (_root, bin) = fixture();
    fs::write(bin.join(SHIM), b"foreign").unwrap();
    let mut events = Vec::new();
    assert!(
        run_with_progress(&bin.join(CLI), "0.0.20", Options::default(), |event| {
            events.push(event)
        })
        .await
        .is_err()
    );
    assert_eq!(events, [Event::CheckingInstallation]);
}

#[cfg(windows)]
#[tokio::test]
async fn even_force_rejects_changed_files_before_network_access() {
    let (_root, bin) = fixture();
    fs::write(bin.join(SHIM), b"foreign").unwrap();
    for options in [
        Options {
            force: true,
            ..Default::default()
        },
        Options {
            check: true,
            ..Default::default()
        },
    ] {
        let error = run(&bin.join(CLI), "0.0.20", options).await.unwrap_err();
        assert!(
            error.to_string().contains("binaries have changed"),
            "{error}"
        );
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 3);
    }
}
