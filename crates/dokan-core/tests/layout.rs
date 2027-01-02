use std::fs;

use dokan_core::{BucketSource, BucketStore, CatalogLimits, InstallStore};

/// Bucket and installation initialization share the same seven top-level directories in either order.
#[test]
fn bucket_and_installation_storage_use_the_requested_layout_in_either_order() {
    for bucket_first in [true, false] {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("dokan");
        let source = fixture.path().join("recipes");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("tool.json"), br#"{"version":"1"}"#).unwrap();
        let buckets = BucketStore::new(&path);
        if !bucket_first {
            InstallStore::initialize(&path).unwrap();
        }
        buckets
            .add("local", BucketSource::Local { path: source })
            .unwrap();
        let search = buckets
            .search_cached(None, CatalogLimits::default())
            .unwrap();
        assert_eq!(search.report.matches.len(), 1);
        let registry = fs::read(path.join("state/buckets.json")).unwrap();
        let root = InstallStore::initialize(&path).unwrap();
        assert!(root.list().unwrap().is_empty());
        assert!(
            InstallStore::open(&path)
                .unwrap()
                .list()
                .unwrap()
                .is_empty()
        );
        assert_eq!(buckets.list().unwrap().len(), 1);
        let mut names: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "apps", "buckets", "cache", "persist", "shims", "state", "temp"
            ]
        );
        assert!(path.join("state/buckets/buckets.lock").is_file());
        assert!(path.join("state/install/locks/state.lock").is_file());
        assert!(path.join("state/install/journals").is_dir());
        assert!(path.join("state/install/transactions").is_dir());
        assert!(path.join("temp/install").is_dir());
        assert!(path.join("temp/buckets").is_dir());
        assert!(path.join("cache/search/local.idx").is_file());
        assert_eq!(fs::read(path.join("state/buckets.json")).unwrap(), registry);
    }
}

/// Shared parent directories must never redirect installation or bucket work outside the root.
#[cfg(windows)]
#[test]
fn shared_storage_parents_reject_junctions_without_touching_external_data() {
    for child in ["state", "cache", "temp"] {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("dokan");
        let outside = fixture.path().join("outside");
        fs::create_dir(&path).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"untouched").unwrap();
        let link = path.join(child);
        junction::create(&outside, &link).unwrap();
        assert!(InstallStore::initialize(&path).is_err(), "{child}");
        if child == "state" || child == "temp" {
            assert!(
                BucketStore::new(&path)
                    .add(
                        "local",
                        BucketSource::Local {
                            path: outside.clone()
                        }
                    )
                    .is_err()
            );
        }
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        junction::delete(&link).unwrap();
    }
}
