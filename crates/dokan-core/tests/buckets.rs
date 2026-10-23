use std::{fs, path::Path};

use dokan_core::{BucketError, BucketLimits, BucketSource, BucketStore, Error};
use git2::{IndexAddOption, Repository, RepositoryInitOptions, Signature};
use tempfile::TempDir;

fn commit(repo: &Repository, version: &str) -> String {
    let root = repo.workdir().unwrap();
    fs::create_dir_all(root.join("bucket")).unwrap();
    fs::write(
        root.join("bucket/app.json"),
        format!(r#"{{"version":"{version}","bin":"app.exe","post_install":"throw 'never run'"}}"#),
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|h| h.peel_to_commit().unwrap());
    let parents: Vec<_> = parent.iter().collect();
    let signature = Signature::now("Dokan fixture", "fixture@example.invalid").unwrap();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "fixture",
        &tree,
        &parents,
    )
    .unwrap()
    .to_string()
}

fn upstream(path: &Path) -> Repository {
    let mut options = RepositoryInitOptions::new();
    options.initial_head("trunk");
    let repo = Repository::init_opts(path, &options).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    repo
}

#[test]
fn read_only_empty_store_does_not_initialize_storage() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("absent");
    let store = BucketStore::new(&root);
    assert!(store.list().unwrap().is_empty());
    assert!(store.repository().unwrap().buckets().is_empty());
    assert!(!root.exists());
}

#[cfg(windows)]
#[test]
fn bucket_layout_junction_is_rejected_before_mutation() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let outside = fixture.path().join("outside");
    let source = fixture.path().join("local");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&source).unwrap();
    fs::write(outside.join("keep"), b"untouched").unwrap();
    junction::create(&outside, root.join("buckets")).unwrap();
    let store = BucketStore::new(&root);
    assert!(matches!(
        store.add("main", BucketSource::Local { path: source }),
        Err(BucketError::UnsafePath { .. })
    ));
    assert!(!root.join("buckets.json").exists());
    assert!(!root.join("buckets.lock").exists());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    junction::delete(root.join("buckets")).unwrap();
}

#[test]
fn local_registrations_persist_order_and_removal_preserves_source() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let local = fixture.path().join("local source");
    fs::create_dir_all(local.join("bucket")).unwrap();
    fs::write(
        local.join("bucket/app.json"),
        r#"{"version":"opaque-2026"}"#,
    )
    .unwrap();
    let store = BucketStore::new(&root);
    store
        .add(
            "Extras",
            BucketSource::Local {
                path: local.clone(),
            },
        )
        .unwrap();
    store
        .add(
            "main",
            BucketSource::Local {
                path: local.clone(),
            },
        )
        .unwrap();
    let reopened = BucketStore::new(&root);
    assert_eq!(
        reopened
            .list()
            .unwrap()
            .iter()
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>(),
        ["extras", "main"]
    );
    assert_eq!(
        reopened
            .repository()
            .unwrap()
            .load(&"app".parse().unwrap())
            .unwrap()
            .id()
            .to_string(),
        "extras/app"
    );
    assert!(matches!(
        reopened.update("extras"),
        Err(BucketError::LocalUpdate { .. })
    ));
    reopened.remove("EXTRAS").unwrap();
    assert!(local.join("bucket/app.json").exists());
    assert_eq!(reopened.list().unwrap()[0].name, "main");
}

#[test]
fn native_clone_refresh_and_remove_work_without_a_git_executable() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream with spaces"));
    let first = commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let record = store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    assert_eq!(record.revision.as_deref(), Some(first.as_str()));
    let checkout = store.path(&record);
    assert!(checkout.join(".git").is_dir());
    let second = commit(&repo, "2");
    let updated = store.update("MAIN").unwrap();
    assert_eq!(updated.revision.as_deref(), Some(second.as_str()));
    assert_eq!(
        store
            .repository()
            .unwrap()
            .load(&"main/app".parse().unwrap())
            .unwrap()
            .manifest()
            .manifest()
            .version,
        "2"
    );
    assert_eq!(store.update("main").unwrap().revision, updated.revision);
    store.remove("main").unwrap();
    assert!(!checkout.exists());
    assert!(store.list().unwrap().is_empty());
    assert!(repo.workdir().unwrap().join("bucket/app.json").exists());
}

#[test]
fn dirty_and_locally_committed_checkouts_are_preserved() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let record = store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    let checkout = store.path(&record);
    fs::write(checkout.join("untracked.txt"), "keep this").unwrap();
    assert!(matches!(
        store.remove("main"),
        Err(BucketError::Dirty { .. })
    ));
    fs::remove_file(checkout.join("untracked.txt")).unwrap();
    fs::write(checkout.join("bucket/app.json"), "local edit").unwrap();
    assert!(matches!(
        store.update("main"),
        Err(BucketError::Dirty { .. })
    ));
    assert!(matches!(
        store.remove("main"),
        Err(BucketError::Dirty { .. })
    ));
    assert_eq!(
        fs::read_to_string(checkout.join("bucket/app.json")).unwrap(),
        "local edit"
    );
    let local = Repository::open(&checkout).unwrap();
    commit(&local, "local-commit");
    assert!(matches!(
        store.remove("main"),
        Err(BucketError::Dirty { .. })
    ));
    assert!(matches!(
        store.update("main"),
        Err(BucketError::Dirty { .. })
    ));
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn rewritten_remote_history_does_not_replace_a_managed_checkout() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    let first = commit(&repo, "1");
    let second = commit(&repo, "2");
    let store = BucketStore::new(fixture.path().join("dokan"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    let old = repo.find_object(first.parse().unwrap(), None).unwrap();
    repo.reset(&old, git2::ResetType::Hard, None).unwrap();
    commit(&repo, "rewritten");
    assert!(store.update("main").is_err());
    assert_eq!(
        store.list().unwrap()[0].revision.as_deref(),
        Some(second.as_str())
    );
    assert_eq!(
        store
            .repository()
            .unwrap()
            .load(&"app".parse().unwrap())
            .unwrap()
            .manifest()
            .manifest()
            .version,
        "2"
    );
}

#[test]
fn unsupported_git_tree_links_fail_before_checkout_or_registration() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    let mut builder = repo.treebuilder(Some(&parent.tree().unwrap())).unwrap();
    let link = repo.blob(b"../outside").unwrap();
    builder.insert("escape", link, 0o120000).unwrap();
    let tree = repo.find_tree(builder.write().unwrap()).unwrap();
    let signature = Signature::now("Dokan fixture", "fixture@example.invalid").unwrap();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "link fixture",
        &tree,
        &[&parent],
    )
    .unwrap();
    let store = BucketStore::new(fixture.path().join("dokan"));
    assert!(matches!(
        store.add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned()
            }
        ),
        Err(BucketError::UnsupportedTreeEntry)
    ));
    assert!(store.list().unwrap().is_empty());
    assert!(!store.root().join("buckets/main").exists());
}

#[test]
fn failed_clone_never_publishes_a_registration_or_checkout() {
    let fixture = TempDir::new().unwrap();
    let source = fixture.path().join("not a repo");
    fs::create_dir(&source).unwrap();
    let store = BucketStore::new(fixture.path().join("dokan"));
    assert!(matches!(
        store.add("broken", BucketSource::Git { repository: source }),
        Err(BucketError::Git { .. })
    ));
    assert!(store.list().unwrap().is_empty());
    assert!(!store.root().join("buckets/broken").exists());
    assert_eq!(
        fs::read_dir(store.root().join("buckets")).unwrap().count(),
        0
    );
}

#[test]
fn clone_limits_fail_before_publication_and_update_limits_preserve_the_old_tree() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    for (index, limits) in [
        BucketLimits {
            max_transfer_objects: 0,
            ..BucketLimits::default()
        },
        BucketLimits {
            max_transfer_bytes: 0,
            ..BucketLimits::default()
        },
        BucketLimits {
            max_checkout_entries: 0,
            ..BucketLimits::default()
        },
        BucketLimits {
            max_checkout_bytes: 0,
            ..BucketLimits::default()
        },
        BucketLimits {
            max_checkout_depth: 0,
            ..BucketLimits::default()
        },
    ]
    .into_iter()
    .enumerate()
    {
        let store =
            BucketStore::with_limits(fixture.path().join(format!("limited-{index}")), limits);
        assert!(
            store
                .add(
                    "main",
                    BucketSource::Git {
                        repository: repo.workdir().unwrap().to_owned()
                    }
                )
                .is_err()
        );
        assert!(store.list().unwrap().is_empty());
        assert!(!store.root().join("buckets/main").exists());
    }
    let store = BucketStore::new(fixture.path().join("ordinary"));
    let first = store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    commit(&repo, "much-larger-version-than-before");
    let restricted = BucketStore::with_limits(
        store.root(),
        BucketLimits {
            max_checkout_bytes: 1,
            ..BucketLimits::default()
        },
    );
    assert!(matches!(
        restricted.update("main"),
        Err(BucketError::GitLimit { .. })
    ));
    assert_eq!(store.list().unwrap()[0].revision, first.revision);
    assert_eq!(
        store
            .repository()
            .unwrap()
            .load(&"app".parse().unwrap())
            .unwrap()
            .manifest()
            .manifest()
            .version,
        "1"
    );
}

#[test]
fn names_registry_versions_and_writer_lock_are_validated() {
    let fixture = TempDir::new().unwrap();
    let store = BucketStore::new(fixture.path().join("dokan"));
    let source = BucketSource::Local {
        path: fixture.path().to_owned(),
    };
    assert!(matches!(
        store.add("../escape", source.clone()),
        Err(BucketError::Source(Error::InvalidBucketName { .. }))
    ));
    store.add("main", source.clone()).unwrap();
    assert!(matches!(
        store.add("MAIN", source.clone()),
        Err(BucketError::Source(Error::DuplicateBucket { .. }))
    ));
    let lease = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.root().join("buckets.lock"))
        .unwrap();
    lease.try_lock().unwrap();
    assert!(matches!(
        store.add("extras", source),
        Err(BucketError::Busy { .. })
    ));
    assert_eq!(store.list().unwrap().len(), 1);
    drop(lease);
    fs::write(
        store.root().join("buckets.json"),
        r#"{"schema_version":99,"buckets":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        store.list(),
        Err(BucketError::InvalidRegistry { .. })
    ));
    fs::write(store.root().join("buckets.json"), "invalid JSON").unwrap();
    assert!(matches!(
        store.remove("main"),
        Err(BucketError::Json { .. })
    ));
}

#[cfg(windows)]
#[test]
fn managed_bucket_junction_is_not_removed_or_read() {
    let fixture = TempDir::new().unwrap();
    let source = fixture.path().join("source");
    fs::create_dir(&source).unwrap();
    let root = fixture.path().join("dokan");
    fs::create_dir_all(root.join("buckets")).unwrap();
    fs::write(root.join("buckets.json"), r#"{"schema_version":1,"buckets":[{"name":"main","source":{"kind":"git","repository":"https://example.invalid/repo"},"revision":null}]}"#).unwrap();
    junction::create(&source, root.join("buckets/main")).unwrap();
    let store = BucketStore::new(&root);
    assert!(matches!(
        store.repository(),
        Err(BucketError::UnsafePath { .. })
    ));
    assert!(matches!(
        store.remove("main"),
        Err(BucketError::UnsafePath { .. })
    ));
    assert!(source.exists());
    junction::delete(root.join("buckets/main")).unwrap();
}
