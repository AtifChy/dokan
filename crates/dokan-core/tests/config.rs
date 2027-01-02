use std::{fs, num::NonZeroUsize};

use dokan_core::config::{CONFIG_FILE, Config, ConfigError, ConfigStore};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn empty_resolves_to_defaults_and_read_does_not_create_storage() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("missing");
    let store = ConfigStore::new(&root);
    assert_eq!(store.path(), root.join(CONFIG_FILE));
    assert_eq!(store.load().unwrap(), Config::default());
    assert!(!root.exists());
    let resolved = Config::default().resolve();
    assert_eq!(resolved.bucket_update_interval, 15);
    assert_eq!(resolved.bucket_update_workers.get(), 4);
    assert_eq!(resolved.download_max_active_files.get(), 10);
    assert_eq!(resolved.download_max_segments.get(), 5);
    assert!(resolved.header_gap);
    assert!(resolved.use_dokan_path);

    let mut downloads = dokan_core::DownloadOptions::default();
    resolved.apply_download_options(&mut downloads);
    assert_eq!(downloads.max_active_files, 10);
    assert_eq!(downloads.max_segments, 5);
    assert_eq!(downloads.max_requests_per_host, 5);
}

#[test]
fn setting_names_match_resolved_config_keys() {
    use dokan_core::config::Setting;

    let resolved = serde_json::to_value(Config::default().resolve()).unwrap();
    let keys: std::collections::BTreeSet<_> = resolved
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let listed: std::collections::BTreeSet<_> =
        Setting::ALL.iter().map(|setting| setting.name()).collect();
    assert_eq!(listed, keys);
    assert_eq!(listed.len(), Setting::ALL.len());
    for &setting in Setting::ALL {
        assert_eq!(Setting::parse(setting.name()).unwrap(), setting);
        assert_eq!(Config::default().value(setting), None);
    }
}

#[test]
fn typed_config_validates_ranges_and_rejects_null() {
    for text in [
        r#"{"bucket_update_interval":null}"#,
        r#"{"bucket_update_interval":10081}"#,
        r#"{"bucket_update_interval":-1}"#,
        r#"{"bucket_update_workers":null}"#,
        r#"{"bucket_update_workers":0}"#,
        r#"{"bucket_update_workers":33}"#,
        r#"{"download_max_active_files":null}"#,
        r#"{"download_max_active_files":0}"#,
        r#"{"download_max_active_files":65}"#,
        r#"{"download_max_segments":null}"#,
        r#"{"download_max_segments":0}"#,
        r#"{"download_max_segments":17}"#,
        r#"{"header_gap":null}"#,
        r#"{"header_gap":0}"#,
        r#"{"header_gap":"true"}"#,
        r#"{"use_dokan_path":null}"#,
        r#"{"use_dokan_path":0}"#,
        r#"{"use_dokan_path":"true"}"#,
    ] {
        assert!(serde_json::from_str::<Config>(text).is_err(), "{text}");
    }
    for text in ["[]", "[15,4]"] {
        assert!(serde_json::from_str::<Config>(text).is_err(), "{text}");
    }
    let config: Config = serde_json::from_value(json!({
        "bucket_update_interval": 0,
        "bucket_update_workers": 32,
        "download_max_active_files": 64,
        "download_max_segments": 16,
        "header_gap": false,
        "use_dokan_path": false,
        "extension": "ignored"
    }))
    .unwrap();
    assert_eq!(config.bucket_update_interval, Some(0));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(32));
    assert_eq!(config.download_max_active_files, NonZeroUsize::new(64));
    assert_eq!(config.download_max_segments, NonZeroUsize::new(16));
    assert_eq!(config.header_gap, Some(false));
    assert_eq!(config.use_dokan_path, Some(false));
    assert_eq!(config.get("header_gap").unwrap(), Some(0));
    assert_eq!(config.get("use_dokan_path").unwrap(), Some(0));
    assert_eq!(config.get("bucket_update_workers").unwrap(), Some(32));
    assert_eq!(config.get("download_max_active_files").unwrap(), Some(64));
    assert_eq!(config.get("download_max_segments").unwrap(), Some(16));

    let resolved = config.resolve();
    let mut downloads = dokan_core::DownloadOptions {
        max_requests_per_host: 12,
        ..Default::default()
    };
    resolved.apply_download_options(&mut downloads);
    assert_eq!(downloads.max_active_files, 64);
    assert_eq!(downloads.max_segments, 16);
    assert_eq!(downloads.max_requests_per_host, 12);

    let mut downloads = dokan_core::DownloadOptions::default();
    resolved.apply_download_options(&mut downloads);
    assert_eq!(downloads.max_requests_per_host, 5);
    assert!(matches!(
        config.get("not-a-setting"),
        Err(ConfigError::UnknownSetting(_))
    ));
}

#[test]
fn edits_preserve_unknown_keys_and_can_repair_invalid_known_values() {
    let temp = tempdir().unwrap();
    let store = ConfigStore::new(temp.path());
    fs::write(
        store.path(),
        r#"{"extension":{"x":1},"bucket_update_interval":null}"#,
    )
    .unwrap();
    assert!(store.load().is_err());
    store.set("bucket_update_interval", "60").unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
    assert_eq!(value["extension"]["x"], 1);
    assert_eq!(value["bucket_update_interval"], 60);

    fs::write(
        store.path(),
        r#"{"extension":{"x":1},"bucket_update_workers":99}"#,
    )
    .unwrap();
    store.remove("bucket_update_workers").unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
    assert_eq!(value, json!({"extension":{"x":1}}));
}

#[test]
fn set_and_merge_validate_and_update_only_known_fields() {
    let temp = tempdir().unwrap();
    let store = ConfigStore::new(temp.path());
    store.set("bucket_update_interval", "0").unwrap();
    store.set("bucket_update_workers", "32").unwrap();
    store.set("download_max_active_files", "6").unwrap();
    store.set("download_max_segments", "3").unwrap();
    store.set("header_gap", "false").unwrap();
    store.set("use_dokan_path", "false").unwrap();
    assert!(store.set("bucket_update_workers", "0").is_err());
    assert!(store.set("download_max_active_files", "65").is_err());
    assert!(store.set("download_max_segments", "17").is_err());
    assert!(store.set("header_gap", "no").is_err());
    assert!(store.set("use_dokan_path", "no").is_err());

    store
        .merge(&Config {
            bucket_update_interval: Some(15),
            bucket_update_workers: None,
            download_max_active_files: None,
            download_max_segments: NonZeroUsize::new(8),
            header_gap: Some(true),
            use_dokan_path: Some(true),
        })
        .unwrap();
    let config = store.load().unwrap();
    assert_eq!(config.bucket_update_interval, Some(15));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(32));
    assert_eq!(config.download_max_active_files, NonZeroUsize::new(6));
    assert_eq!(config.download_max_segments, NonZeroUsize::new(8));
    assert_eq!(config.header_gap, Some(true));
    assert_eq!(config.use_dokan_path, Some(true));
    assert!(config.resolve().header_gap);
    assert!(config.resolve().use_dokan_path);

    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
    assert_eq!(stored["header_gap"], true);
    assert_eq!(stored["use_dokan_path"], true);
    store.remove("header_gap").unwrap();
    store.remove("use_dokan_path").unwrap();
    let cleared = store.load().unwrap();
    assert_eq!(cleared.header_gap, None);
    assert_eq!(cleared.use_dokan_path, None);
}

#[test]
fn empty_merge_is_noop_and_partial_merge_preserves_other_values() {
    let temp = tempdir().unwrap();
    let missing = temp.path().join("not-created");
    let store = ConfigStore::new(&missing);
    store.merge(&Config::default()).unwrap();
    assert!(!missing.exists());

    let store = ConfigStore::new(temp.path());
    store.set("bucket_update_interval", "90").unwrap();
    store.set("bucket_update_workers", "7").unwrap();
    store.set("download_max_active_files", "12").unwrap();
    store.set("download_max_segments", "2").unwrap();
    store.set("header_gap", "false").unwrap();
    store
        .merge(&Config {
            bucket_update_interval: Some(12),
            bucket_update_workers: None,
            ..Config::default()
        })
        .unwrap();
    let config = store.load().unwrap();
    assert_eq!(config.bucket_update_interval, Some(12));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(7));
    assert_eq!(config.download_max_active_files, NonZeroUsize::new(12));
    assert_eq!(config.download_max_segments, NonZeroUsize::new(2));
    assert_eq!(config.header_gap, Some(false));
}

#[test]
fn invalid_public_config_cannot_be_persisted() {
    let temp = tempdir().unwrap();
    let store = ConfigStore::new(temp.path());
    let invalid = Config {
        bucket_update_interval: Some(10081),
        bucket_update_workers: NonZeroUsize::new(4),
        ..Config::default()
    };
    assert!(matches!(
        store.merge(&invalid),
        Err(ConfigError::InvalidValue { name, .. }) if name == "bucket_update_interval"
    ));
    for invalid in [
        Config {
            download_max_active_files: NonZeroUsize::new(65),
            ..Config::default()
        },
        Config {
            download_max_segments: NonZeroUsize::new(17),
            ..Config::default()
        },
    ] {
        assert!(matches!(
            store.merge(&invalid),
            Err(ConfigError::InvalidValue { .. })
        ));
    }
    assert!(!store.path().exists());
}

#[test]
fn concurrent_writers_keep_both_partial_updates() {
    let temp = tempdir().unwrap();
    let root = temp.path().to_owned();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let worker_barrier = barrier.clone();
    let workers = std::thread::spawn(move || {
        worker_barrier.wait();
        ConfigStore::new(root)
            .set("bucket_update_workers", "9")
            .unwrap();
    });
    barrier.wait();
    ConfigStore::new(temp.path())
        .set("bucket_update_interval", "42")
        .unwrap();
    workers.join().unwrap();

    let config = ConfigStore::new(temp.path()).load().unwrap();
    assert_eq!(config.bucket_update_interval, Some(42));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(9));
}

#[test]
fn malformed_file_is_not_overwritten_and_oversized_file_is_rejected() {
    let temp = tempdir().unwrap();
    let store = ConfigStore::new(temp.path());
    fs::create_dir_all(temp.path()).unwrap();
    fs::write(store.path(), b"{").unwrap();
    assert!(store.set("bucket_update_interval", "20").is_err());
    assert_eq!(fs::read(store.path()).unwrap(), b"{");

    fs::write(store.path(), vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert!(matches!(store.load(), Err(ConfigError::TooLarge)));
}

#[test]
fn nonordinary_config_and_lock_paths_are_rejected() {
    let temp = tempdir().unwrap();
    let config_dir = temp.path().join("config-root");
    fs::create_dir_all(config_dir.join(CONFIG_FILE)).unwrap();
    assert!(ConfigStore::new(&config_dir).load().is_err());

    let lock_dir = temp.path().join("lock-root");
    fs::create_dir_all(lock_dir.join("config.lock")).unwrap();
    assert!(
        ConfigStore::new(&lock_dir)
            .set("bucket_update_interval", "2")
            .is_err()
    );

    let root_file = temp.path().join("root-file");
    fs::write(&root_file, b"not a directory").unwrap();
    assert!(ConfigStore::new(root_file).load().is_err());
}

#[cfg(unix)]
#[test]
fn symlinked_root_config_and_lock_paths_are_rejected() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().unwrap();
    let actual = temp.path().join("actual");
    fs::create_dir(&actual).unwrap();
    let root_link = temp.path().join("root-link");
    symlink(&actual, &root_link).unwrap();
    assert!(ConfigStore::new(&root_link).load().is_err());

    let config_root = temp.path().join("config-link-root");
    fs::create_dir(&config_root).unwrap();
    let config_target = temp.path().join("config-target");
    fs::write(&config_target, b"{}").unwrap();
    symlink(&config_target, config_root.join(CONFIG_FILE)).unwrap();
    assert!(ConfigStore::new(&config_root).load().is_err());

    let lock_root = temp.path().join("lock-link-root");
    fs::create_dir(&lock_root).unwrap();
    symlink(&config_target, lock_root.join("config.lock")).unwrap();
    assert!(
        ConfigStore::new(&lock_root)
            .set("bucket_update_interval", "2")
            .is_err()
    );
}
