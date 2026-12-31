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
    ] {
        assert!(serde_json::from_str::<Config>(text).is_err(), "{text}");
    }
    for text in ["[]", "[15,4]"] {
        assert!(serde_json::from_str::<Config>(text).is_err(), "{text}");
    }
    let config: Config = serde_json::from_value(json!({
        "bucket_update_interval": 0,
        "bucket_update_workers": 32,
        "extension": "ignored"
    }))
    .unwrap();
    assert_eq!(config.bucket_update_interval, Some(0));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(32));
    assert_eq!(config.get("bucket_update_workers").unwrap(), Some(32));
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
    assert!(store.set("bucket_update_workers", "0").is_err());

    store
        .merge(&Config {
            bucket_update_interval: Some(15),
            bucket_update_workers: None,
        })
        .unwrap();
    let config = store.load().unwrap();
    assert_eq!(config.bucket_update_interval, Some(15));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(32));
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
    store
        .merge(&Config {
            bucket_update_interval: Some(12),
            bucket_update_workers: None,
        })
        .unwrap();
    let config = store.load().unwrap();
    assert_eq!(config.bucket_update_interval, Some(12));
    assert_eq!(config.bucket_update_workers, NonZeroUsize::new(7));
}

#[test]
fn invalid_public_config_cannot_be_persisted() {
    let temp = tempdir().unwrap();
    let store = ConfigStore::new(temp.path());
    let invalid = Config {
        bucket_update_interval: Some(10081),
        bucket_update_workers: NonZeroUsize::new(4),
    };
    assert!(matches!(
        store.merge(&invalid),
        Err(ConfigError::InvalidValue { name, .. }) if name == "bucket_update_interval"
    ));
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
