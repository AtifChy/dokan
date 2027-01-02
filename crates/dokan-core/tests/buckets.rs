use std::{fs, path::Path};

use dokan_core::{
    BucketBatchEvent, BucketError, BucketEvent, BucketLimits, BucketSource, BucketStore,
    BucketUpdateOptions, CancellationToken, Error,
};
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
    options.initial_head("trunk").unwrap();
    let repo = Repository::init_opts(path, &options).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    repo
}

#[test]
fn registered_git_bucket_loads_an_exact_bounded_historical_manifest() {
    let fixture = TempDir::new().unwrap();
    let source = upstream(&fixture.path().join("source"));
    commit(&source, "1.0");
    let store = BucketStore::new(fixture.path().join("dokan"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: source.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    commit(&source, "2.0");
    store.update("main").unwrap();

    let package: dokan_core::PackageSpec = "main/app".parse().unwrap();
    let historical = store.load_version(&package, "1.0").unwrap();
    assert_eq!(historical.name(), "app");
    assert_eq!(historical.manifest().version, "1.0");
    assert!(matches!(
        store.load_version(&package, "missing"),
        Err(BucketError::HistoricalVersionNotFound { .. })
    ));
}

/// Two real refreshes overlap, publication stays locked and result order follows the input.
#[test]
fn batch_refresh_bounds_overlap_and_preserves_order_under_one_lease() {
    use std::sync::{
        Arc, Barrier, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let names = ["first", "second", "third", "fourth"].map(String::from);
    for name in &names {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
            )
            .unwrap();
    }
    let revision = commit(&repo, "2");
    let rendezvous = Arc::new(Barrier::new(2));
    let published = Arc::new((Mutex::new(false), Condvar::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let (rendezvous, published, active, peak, completed) = (
            rendezvous,
            published,
            active.clone(),
            peak.clone(),
            completed.clone(),
        );
        let root = store.root().to_owned();
        Arc::new(move |event: BucketBatchEvent<'_>| match event {
            BucketBatchEvent::Queued { .. } => {}
            BucketBatchEvent::Started { .. } => {
                let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(count, Ordering::SeqCst);
            }
            BucketBatchEvent::Progress {
                index,
                event: BucketEvent::Connecting,
                ..
            } if index < 2 => {
                let other = BucketStore::new(&root);
                assert!(matches!(
                    other.remove("first"),
                    Err(BucketError::Busy { .. })
                ));
                assert!(matches!(
                    other.update("second"),
                    Err(BucketError::Busy { .. })
                ));
                assert!(matches!(
                    other.add("extra", BucketSource::Local { path: root.clone() }),
                    Err(BucketError::Busy { .. })
                ));
                rendezvous.wait();
                if index == 0 {
                    let (lock, ready) = &*published;
                    let (done, timeout) = ready
                        .wait_timeout_while(
                            lock.lock().unwrap(),
                            std::time::Duration::from_secs(10),
                            |done| !*done,
                        )
                        .unwrap();
                    assert!(
                        *done && !timeout.timed_out(),
                        "second bucket must publish while first is active"
                    );
                }
            }
            BucketBatchEvent::Completed {
                index,
                name,
                result,
            } => {
                let record = result.as_ref().unwrap();
                let saved = BucketStore::new(&root)
                    .list()
                    .unwrap()
                    .into_iter()
                    .find(|record| record.name == name)
                    .unwrap();
                assert_eq!(saved.revision, record.revision);
                active.fetch_sub(1, Ordering::SeqCst);
                completed.lock().unwrap().push(index);
                if index == 1 {
                    let (lock, ready) = &*published;
                    *lock.lock().unwrap() = true;
                    ready.notify_all();
                }
            }
            _ => {}
        })
    };
    let results = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                max_parallel_buckets: std::num::NonZeroUsize::new(2).unwrap(),
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(completed.lock().unwrap()[0], 1);
    assert_eq!(
        results
            .iter()
            .map(|result| &result.name)
            .collect::<Vec<_>>(),
        names.iter().collect::<Vec<_>>()
    );
    for outcome in results {
        assert_eq!(
            outcome.result.unwrap().revision.as_deref(),
            Some(revision.as_str())
        );
    }
    assert_eq!(store.list().unwrap().len(), 4);
    store.update("first").unwrap();
}

/// Status fetches upstream refs without changing the managed bucket checkout or record.
#[test]
fn remote_status_reports_ahead_bucket_without_checking_it_out() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    let initial_revision = commit(&repo, "1");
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
    let before = Repository::open(&checkout)
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap();

    commit(&repo, "2");
    let checked = store
        .check_remote_status(&CancellationToken::new())
        .unwrap();

    assert_eq!(checked.len(), 1);
    assert_eq!(checked[0].name, "main");
    assert!(checked[0].result.as_ref().unwrap());
    assert_eq!(
        Repository::open(&checkout)
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap(),
        before
    );
    assert_eq!(
        fs::read_to_string(checkout.join("bucket/app.json")).unwrap(),
        r#"{"version":"1","bin":"app.exe","post_install":"throw 'never run'"}"#
    );
    assert_eq!(
        store.list().unwrap()[0].revision.as_deref(),
        Some(initial_revision.as_str())
    );
}

/// Setup validation happens before storage creation, including canonical duplicate detection.
#[test]
fn batch_refresh_validates_targets_before_mutation() {
    let fixture = TempDir::new().unwrap();
    let store = BucketStore::new(fixture.path().join("dokan"));
    for names in [
        vec!["main".into(), "MAIN".into()],
        vec!["main".into(), "../escape".into()],
    ] {
        assert!(
            store
                .update_many_observed(
                    &names,
                    BucketUpdateOptions::default(),
                    &CancellationToken::new(),
                    None
                )
                .is_err()
        );
        assert!(!store.root().exists());
    }
    assert!(
        store
            .update_many_observed(
                &[],
                BucketUpdateOptions::default(),
                &CancellationToken::new(),
                None
            )
            .unwrap()
            .is_empty()
    );
    let token = CancellationToken::new();
    token.cancel();
    let results = store
        .update_many_observed(
            &["MAIN".into(), "other".into()],
            BucketUpdateOptions::default(),
            &token,
            None,
        )
        .unwrap();
    assert_eq!(results[0].name, "main");
    assert!(
        results
            .iter()
            .all(|result| matches!(result.result, Err(BucketError::Cancelled)))
    );
    assert!(!store.root().exists());
}

/// Failures stay independent and one worker retains sequential start and completion order.
#[test]
fn sequential_batch_keeps_successes_alongside_unknown_local_and_dirty_targets() {
    use std::sync::{Arc, Mutex};
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    for name in ["good", "dirty"] {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
            )
            .unwrap();
    }
    store
        .add(
            "local",
            BucketSource::Local {
                path: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    fs::write(store.root().join("buckets/dirty/bucket/app.json"), "dirty").unwrap();
    let revision = commit(&repo, "2");
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = events.clone();
        Arc::new(move |event: BucketBatchEvent<'_>| match event {
            BucketBatchEvent::Started { index, .. } => events.lock().unwrap().push((index, false)),
            BucketBatchEvent::Completed { index, .. } => events.lock().unwrap().push((index, true)),
            _ => {}
        })
    };
    let results = store
        .update_many_observed(
            &[
                "missing".into(),
                "local".into(),
                "dirty".into(),
                "good".into(),
            ],
            BucketUpdateOptions {
                max_parallel_buckets: std::num::NonZeroUsize::MIN,
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert!(matches!(
        &results[0].result,
        Err(BucketError::Source(Error::UnknownBucket { .. }))
    ));
    assert!(matches!(
        &results[1].result,
        Err(BucketError::LocalUpdate { .. })
    ));
    assert!(matches!(&results[2].result, Err(BucketError::Dirty { .. })));
    assert_eq!(
        results[3].result.as_ref().unwrap().revision.as_deref(),
        Some(revision.as_str())
    );
    assert_eq!(
        *events.lock().unwrap(),
        [
            (0, false),
            (0, true),
            (1, false),
            (1, true),
            (2, false),
            (2, true),
            (3, false),
            (3, true)
        ]
    );
}

/// Late cancellation retains a published result and never starts the queued bucket.
#[test]
fn batch_cancellation_joins_active_work_and_reports_unstarted_targets() {
    use std::sync::{Arc, Mutex};
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let names = ["first", "second"].map(String::from);
    for name in &names {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
            )
            .unwrap();
    }
    let revision = commit(&repo, "2");
    let cancel = CancellationToken::new();
    let started = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let (cancel, started) = (cancel.clone(), started.clone());
        Arc::new(move |event: BucketBatchEvent<'_>| match event {
            BucketBatchEvent::Started { index, .. } => started.lock().unwrap().push(index),
            BucketBatchEvent::Progress {
                index: 0,
                event: BucketEvent::Checkout { .. },
                ..
            } => cancel.cancel(),
            _ => {}
        })
    };
    let results = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                max_parallel_buckets: std::num::NonZeroUsize::MIN,
                ..BucketUpdateOptions::default()
            },
            &cancel,
            Some(observer),
        )
        .unwrap();
    assert!(cancel.is_cancelled());
    assert_eq!(
        results[0].result.as_ref().unwrap().revision.as_deref(),
        Some(revision.as_str())
    );
    assert!(matches!(results[1].result, Err(BucketError::Cancelled)));
    assert_eq!(*started.lock().unwrap(), [0]);
    store.update("second").unwrap();
}

/// A worker panic is a contextual failure, and another bucket still publishes successfully.
#[test]
fn batch_worker_failure_does_not_discard_other_results() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    for name in ["broken", "good"] {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
            )
            .unwrap();
    }
    let observer = std::sync::Arc::new(|event: BucketBatchEvent<'_>| {
        if matches!(event, BucketBatchEvent::Started { index: 0, .. }) {
            panic!("synthetic worker failure");
        }
    });
    let results = store
        .update_many_observed(
            &["broken".into(), "good".into()],
            BucketUpdateOptions::default(),
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert!(
        matches!(&results[0].result, Err(BucketError::WorkerPanicked { name }) if name == "broken")
    );
    assert!(results[1].result.is_ok());
    store.update("broken").unwrap();
}

/// Cancelling both active fetches leaves their revisions intact and never dispatches queued work.
#[test]
fn batch_cancellation_before_checkout_preserves_all_registered_revisions() {
    use std::sync::{Arc, Barrier, Mutex};
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    let previous = commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let names = ["first", "second", "queued"].map(String::from);
    for name in &names {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
            )
            .unwrap();
    }
    commit(&repo, "2");
    let cancel = CancellationToken::new();
    let started = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let (cancel, started, barrier) = (cancel.clone(), started.clone(), Barrier::new(2));
        Arc::new(move |event: BucketBatchEvent<'_>| match event {
            BucketBatchEvent::Started { index, .. } => started.lock().unwrap().push(index),
            BucketBatchEvent::Progress {
                event: BucketEvent::Connecting,
                ..
            } => {
                barrier.wait();
                cancel.cancel();
            }
            _ => {}
        })
    };
    let results = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                max_parallel_buckets: std::num::NonZeroUsize::new(2).unwrap(),
                ..BucketUpdateOptions::default()
            },
            &cancel,
            Some(observer),
        )
        .unwrap();
    assert!(
        results
            .iter()
            .all(|result| matches!(result.result, Err(BucketError::Cancelled)))
    );
    assert_eq!(started.lock().unwrap().len(), 2);
    assert!(
        store
            .list()
            .unwrap()
            .iter()
            .all(|record| record.revision.as_deref() == Some(previous.as_str()))
    );
    store.update("queued").unwrap();
}

/// A later successful save must not accidentally publish metadata from an earlier failed save.
#[test]
fn batch_registry_save_failure_restores_the_entry_before_later_publication() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    let previous = commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let names = ["first", "second"].map(String::from);
    for name in &names {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
            )
            .unwrap();
    }
    let revision = commit(&repo, "2");
    let observer = {
        let root = store.root().to_owned();
        let replaced = AtomicBool::new(false);
        Arc::new(move |event: BucketBatchEvent<'_>| {
            let registry = root.join("state/buckets.json");
            let backup = root.join("state/registry-test-backup.json");
            match event {
                BucketBatchEvent::Progress {
                    index: 0,
                    event: BucketEvent::Checkout { .. },
                    ..
                } if !replaced.swap(true, Ordering::SeqCst) => {
                    fs::rename(&registry, &backup).unwrap();
                    fs::create_dir(&registry).unwrap();
                }
                BucketBatchEvent::Completed {
                    index: 0, result, ..
                } => {
                    assert!(result.is_err());
                    fs::remove_dir(&registry).unwrap();
                    fs::rename(&backup, &registry).unwrap();
                }
                _ => {}
            }
        })
    };
    let results = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                max_parallel_buckets: std::num::NonZeroUsize::MIN,
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert!(matches!(
        results[0].result,
        Err(BucketError::Io {
            operation: "replace registry",
            ..
        })
    ));
    assert!(results[1].result.is_ok());
    store.recover().unwrap();
    let saved = store.list().unwrap();
    assert_eq!(saved[0].revision.as_deref(), Some(previous.as_str()));
    assert_eq!(saved[1].revision.as_deref(), Some(revision.as_str()));
    assert_eq!(
        Repository::open(store.root().join("buckets/first"))
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap()
            .to_string(),
        revision
    );
    store.update("first").unwrap();
    assert_eq!(
        store.list().unwrap()[0].revision.as_deref(),
        Some(revision.as_str())
    );
}

/// Bucket dates follow committer time, including unchanged refreshes and legacy records.
#[test]
fn updated_at_tracks_the_recorded_commit_instead_of_refresh_time() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let root = fixture.path().join("dokan");
    let store = BucketStore::new(&root);
    let mut expected = None;
    for (index, seconds) in [1_600_000_000, 1_500_000_000].into_iter().enumerate() {
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        let author = Signature::new(
            "Author",
            "author@example.invalid",
            &git2::Time::new(1_000_000_000, -300),
        )
        .unwrap();
        let committer = Signature::new(
            "Committer",
            "committer@example.invalid",
            &git2::Time::new(seconds, 360),
        )
        .unwrap();
        let oid = head
            .amend(
                Some("HEAD"),
                Some(&author),
                Some(&committer),
                None,
                None,
                None,
            )
            .unwrap();
        let record = if index == 0 {
            store
                .add(
                    "main",
                    BucketSource::Git {
                        repository: repo.workdir().unwrap().to_owned(),
                    },
                )
                .unwrap()
        } else {
            store.update("main").unwrap()
        };
        expected = Some(dokan_core::Timestamp::from_second(seconds).unwrap());
        assert_eq!(record.updated_at, expected);
        assert_eq!(record.revision, Some(oid.to_string()));
        assert_eq!(store.list().unwrap()[0].updated_at, expected);
        assert_eq!(store.update("main").unwrap().updated_at, expected);
        if index == 0 {
            commit(&repo, "2");
        }
    }
    let path = root.join("state/buckets.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy["buckets"][0]
        .as_object_mut()
        .unwrap()
        .remove("updated_at");
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(store.list().unwrap()[0].updated_at, None);
    assert_eq!(store.update("main").unwrap().updated_at, expected);
    let recorded = store.list().unwrap().remove(0);
    fs::write(store.path(&recorded).join("bucket/app.json"), b"local edit").unwrap();
    assert!(matches!(
        store.update("main"),
        Err(BucketError::Dirty { .. })
    ));
    let unchanged = store.list().unwrap().remove(0);
    assert_eq!(unchanged.revision, recorded.revision);
    assert_eq!(unchanged.updated_at, recorded.updated_at);
}

/// Local directory registrations have no commit timestamp.
#[test]
fn local_bucket_updated_at_is_unknown() {
    let fixture = TempDir::new().unwrap();
    let local = fixture.path().join("local");
    fs::create_dir(&local).unwrap();
    let store = BucketStore::new(fixture.path().join("dokan"));
    let record = store
        .add("local", BucketSource::Local { path: local })
        .unwrap();
    assert_eq!(record.updated_at, None);
    assert_eq!(store.list().unwrap()[0].updated_at, None);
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

/// Cancellation interrupts fetched-tree validation, while checkout publication completes its registry commit.
#[test]
fn observable_refresh_cancels_before_publication_and_finishes_after_checkout_begins() {
    use std::sync::{Arc, Mutex};

    use dokan_core::{BucketEvent, CancellationToken};
    let fixture = TempDir::new().unwrap();
    let source = upstream(&fixture.path().join("source"));
    let initial = commit(&source, "1");
    let store = BucketStore::new(fixture.path().join("root"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: source.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    let next = commit(&source, "2");
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    assert!(matches!(
        store.update_observed(
            "main",
            &cancel,
            Some(Arc::new(move |event| {
                if matches!(event, BucketEvent::Validating { .. }) {
                    token.cancel();
                }
            }))
        ),
        Err(BucketError::Cancelled)
    ));
    assert_eq!(
        store.list().unwrap()[0].revision.as_deref(),
        Some(initial.as_str())
    );
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = seen.clone();
    let result = store
        .update_observed(
            "main",
            &cancel,
            Some(Arc::new(move |event| {
                events.lock().unwrap().push(event);
                if matches!(event, BucketEvent::Checkout { .. }) {
                    token.cancel();
                }
            })),
        )
        .unwrap();
    assert!(cancel.is_cancelled());
    assert_eq!(result.revision.as_deref(), Some(next.as_str()));
    assert_eq!(store.list().unwrap()[0].revision, result.revision);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, BucketEvent::Validating { complete: true, .. }))
    );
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
    assert!(!root.join("state/buckets.json").exists());
    assert!(!root.join("state/buckets/buckets.lock").exists());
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

/// Real checkout callbacks retain their initial and final counts through throttling.
#[test]
fn observed_clone_preserves_checkout_boundaries() {
    use std::sync::{Arc, Mutex};

    use dokan_core::{BucketEvent, CancellationToken};

    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = events.clone();
        Arc::new(move |event| events.lock().unwrap().push(event))
    };
    let store = BucketStore::new(fixture.path().join("dokan"));
    let record = store
        .add_observed(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert!(store.path(&record).join("bucket/app.json").is_file());
    let events = events.lock().unwrap();
    assert_eq!(events.first(), Some(&BucketEvent::Connecting));
    let checkout: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            BucketEvent::Checkout { completed, total } => Some((*completed, *total)),
            _ => None,
        })
        .collect();
    assert_eq!(checkout.first().map(|(completed, _)| *completed), Some(0));
    let &(completed, total) = checkout.last().expect("final checkout event");
    assert!(total > 0);
    assert_eq!(completed, total);
}

/// Cancelling before transport starts unwinds staging without entering Git transfer.
#[test]
fn connecting_observer_can_cancel_before_transport_starts() {
    use std::sync::Arc;

    use dokan_core::{BucketEvent, CancellationToken};

    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let cancel = CancellationToken::new();
    let observer = {
        let cancel = cancel.clone();
        Arc::new(move |event| {
            assert_eq!(event, BucketEvent::Connecting);
            cancel.cancel();
        })
    };
    let result = store.add_observed(
        "main",
        BucketSource::Git {
            repository: repo.workdir().unwrap().to_owned(),
        },
        &cancel,
        Some(observer),
    );
    assert!(matches!(result, Err(BucketError::Cancelled)));
    assert!(store.list().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(store.root().join("temp/buckets"))
            .unwrap()
            .count(),
        0
    );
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

/// Transfer runs before the working-tree scan, so a dirty refresh still fetches and then
/// rejects the checkout without moving HEAD or rewriting local edits.
#[test]
fn dirty_refresh_fetches_before_rejecting_and_preserves_the_checkout() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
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
    let checkout = store.path(&record);
    fs::write(checkout.join("bucket/app.json"), "local edit").unwrap();
    let second = commit(&repo, "2");

    assert!(matches!(
        store.update("main"),
        Err(BucketError::Dirty { .. })
    ));

    let opened = Repository::open(&checkout).unwrap();
    assert!(
        opened.revparse_single(&second).is_ok(),
        "the fetched upstream commit must exist before the dirty rejection"
    );
    assert_eq!(
        opened.head().unwrap().target().unwrap().to_string(),
        first,
        "a rejected refresh must not move HEAD"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("bucket/app.json")).unwrap(),
        "local edit"
    );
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
        fs::read_dir(store.root().join("temp/buckets"))
            .unwrap()
            .count(),
        0
    );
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
        .open(store.root().join("state/buckets/buckets.lock"))
        .unwrap();
    lease.try_lock().unwrap();
    assert!(matches!(
        store.add("extras", source),
        Err(BucketError::Busy { .. })
    ));
    assert_eq!(store.list().unwrap().len(), 1);
    drop(lease);
    fs::write(
        store.root().join("state/buckets.json"),
        r#"{"schema_version":99,"buckets":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        store.list(),
        Err(BucketError::InvalidRegistry { .. })
    ));
    fs::write(store.root().join("state/buckets.json"), "invalid JSON").unwrap();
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
    fs::create_dir_all(root.join("state")).unwrap();
    fs::write(root.join("state/buckets.json"), r#"{"schema_version":1,"buckets":[{"name":"main","source":{"kind":"git","repository":"https://example.invalid/repo"},"revision":null}]}"#).unwrap();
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

const INTERRUPTED_CLONE_ROOT: &str = "DOKAN_TEST_INTERRUPTED_CLONE_ROOT";
const INTERRUPTED_CLONE_PHASE: &str = "DOKAN_TEST_INTERRUPTED_CLONE_PHASE";

/// Keep INFO callsites enabled when scoped subscribers are installed in parallel tests.
fn enable_info_callsites() {
    use tracing_subscriber::prelude::*;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let global =
            tracing_subscriber::registry().with(tracing_subscriber::filter::LevelFilter::INFO);
        let _ = tracing::subscriber::set_global_default(global);
    });
}

struct AtClonePhase {
    phase: &'static str,
    cancel: Option<dokan_core::CancellationToken>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for AtClonePhase {
    // Trigger cancellation or abrupt exit at a real Git progress boundary without sleeps.
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            // Capture only the message used to select the deterministic interruption phase.
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        let transfer = self.phase == "transfer"
            && (message.0.starts_with("Receiving objects:")
                || message.0.starts_with("Git transfer complete:"));
        if transfer || message.0.starts_with(self.phase) {
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            } else {
                std::process::exit(0);
            }
        }
    }
}

/// Run only in the parent's owned fixture and terminate without dropping the clone guard.
#[test]
fn interrupted_clone_child() {
    use tracing_subscriber::prelude::*;
    let Some(root) = std::env::var_os(INTERRUPTED_CLONE_ROOT) else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let source = root.parent().unwrap().join("upstream");
    let phase = std::env::var(INTERRUPTED_CLONE_PHASE).unwrap();
    let phase = match phase.as_str() {
        "transfer" => "transfer",
        "checkout" => "Checking out files:",
        "validated" => "Bucket clone complete",
        other => panic!("unexpected clone interruption phase: {other}"),
    };
    tracing::subscriber::with_default(
        tracing_subscriber::registry().with(AtClonePhase {
            phase,
            cancel: None,
        }),
        || {
            BucketStore::new(root)
                .add("main", BucketSource::Git { repository: source })
                .unwrap();
        },
    );
    panic!("clone interruption fixture did not exit");
}

/// Recover abruptly abandoned clones only under the next exclusive mutation lease.
#[test]
fn interrupted_clone_stays_in_temp_and_is_recovered_by_the_next_writer() {
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    for phase in ["transfer", "checkout", "validated"] {
        let store = BucketStore::new(fixture.path().join(format!("dokan-{phase}")));
        store
            .add(
                "keep",
                BucketSource::Local {
                    path: fixture.path().to_owned(),
                },
            )
            .unwrap();
        let registry = fs::read(store.root().join("state/buckets.json")).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "interrupted_clone_child"])
            .env(INTERRUPTED_CLONE_ROOT, store.root())
            .env(INTERRUPTED_CLONE_PHASE, phase)
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        assert_eq!(
            fs::read_dir(store.root().join("buckets")).unwrap().count(),
            0
        );
        let temp = store.root().join("temp/buckets");
        let abandoned: Vec<_> = fs::read_dir(&temp)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(abandoned.len(), 1);
        assert!(
            abandoned[0]
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("add-")
        );
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(abandoned[0].exists(), "readers must not mutate staging");

        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.root().join("state/buckets/buckets.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(matches!(
            store.remove("missing"),
            Err(BucketError::Busy { .. })
        ));
        assert!(
            abandoned[0].exists(),
            "another writer must not remove active staging"
        );
        drop(lock);

        fs::write(temp.join("keep.txt"), b"foreign temporary work").unwrap();
        let registry_partial = temp.join("registry-ABCDEFGHIJKLMNOP.tmp");
        fs::write(&registry_partial, b"unfinished JSON").unwrap();
        assert!(store.remove("missing").is_err());
        assert!(!registry_partial.exists());
        assert!(!abandoned[0].exists());
        assert_eq!(
            fs::read(temp.join("keep.txt")).unwrap(),
            b"foreign temporary work"
        );
        assert_eq!(
            fs::read(store.root().join("state/buckets.json")).unwrap(),
            registry
        );
        assert!(repo.workdir().unwrap().join("bucket/app.json").exists());
    }
}

/// Refuse links anywhere inside recognized clone work without deleting external contents.
#[cfg(windows)]
#[test]
fn temporary_bucket_junctions_are_rejected_without_touching_their_targets() {
    for nested in [false, true] {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path().join("dokan");
        let outside = fixture.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"untouched").unwrap();
        let parent = root.join("temp/buckets");
        fs::create_dir_all(&parent).unwrap();
        let link = if nested {
            let staging = parent.join("add-ABCDEFGHIJKLMNOP");
            fs::create_dir(&staging).unwrap();
            staging.join("redirected")
        } else {
            parent.join("add-ABCDEFGHIJKLMNOP")
        };
        junction::create(&outside, &link).unwrap();
        let store = BucketStore::new(&root);
        assert!(matches!(
            store.add(
                "local",
                BucketSource::Local {
                    path: outside.clone()
                }
            ),
            Err(BucketError::UnsafePath { .. })
        ));
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
        assert!(!root.join("state/buckets.json").exists());
        junction::delete(&link).unwrap();
    }
}

/// Cancellation before startup must not create or recover any storage.
#[test]
fn cancelled_bucket_add_does_not_initialize_storage() {
    let fixture = TempDir::new().unwrap();
    let store = BucketStore::new(fixture.path().join("absent"));
    let cancel = dokan_core::CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        store.add_with_cancel(
            "local",
            BucketSource::Local {
                path: fixture.path().to_owned(),
            },
            &cancel
        ),
        Err(BucketError::Cancelled)
    ));
    assert!(matches!(
        store.add_known_with_cancel("main", &cancel),
        Err(BucketError::Cancelled)
    ));
    assert!(!store.root().exists());
}

/// Real transfer, traversal and checkout callbacks must unwind unpublished clone ownership.
#[test]
fn cancelled_clone_phases_remove_staging_and_never_publish_a_bucket() {
    use tracing_subscriber::prelude::*;
    enable_info_callsites();
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    for (index, phase) in [
        "transfer",
        "Checking bucket tree",
        "Checking out files:",
        "Bucket clone complete",
    ]
    .into_iter()
    .enumerate()
    {
        let store = BucketStore::new(fixture.path().join(format!("phase-{index}")));
        let cancel = dokan_core::CancellationToken::new();
        let subscriber = tracing_subscriber::registry().with(AtClonePhase {
            phase,
            cancel: Some(cancel.clone()),
        });
        let result = tracing::subscriber::with_default(subscriber, || {
            store.add_with_cancel(
                "main",
                BucketSource::Git {
                    repository: repo.workdir().unwrap().to_owned(),
                },
                &cancel,
            )
        });
        assert!(cancel.is_cancelled(), "phase was not reached: {phase}");
        assert!(
            matches!(result, Err(BucketError::Cancelled)),
            "{phase}: {result:?}"
        );
        assert!(store.list().unwrap().is_empty());
        assert_eq!(
            fs::read_dir(store.root().join("buckets")).unwrap().count(),
            0
        );
        assert_eq!(
            fs::read_dir(store.root().join("temp/buckets"))
                .unwrap()
                .count(),
            0
        );
    }
    assert!(repo.workdir().unwrap().join("bucket/app.json").exists());
}

/// A cancellation arriving after commit must not report a successfully registered bucket as failed.
#[test]
fn cancellation_after_bucket_commit_preserves_success() {
    use tracing_subscriber::prelude::*;
    enable_info_callsites();
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let cancel = dokan_core::CancellationToken::new();
    let subscriber = tracing_subscriber::registry().with(AtClonePhase {
        phase: "Bucket added",
        cancel: Some(cancel.clone()),
    });
    let record = tracing::subscriber::with_default(subscriber, || {
        store.add_with_cancel(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
            &cancel,
        )
    })
    .unwrap();
    assert!(cancel.is_cancelled());
    assert_eq!(store.list().unwrap()[0].name, record.name);
    assert!(store.path(&record).join("bucket/app.json").exists());
    assert_eq!(
        fs::read_dir(store.root().join("temp/buckets"))
            .unwrap()
            .count(),
        0
    );
}

/// Refuse redirected temporary parents before creating clone or registry files outside the root.
#[cfg(windows)]
#[test]
fn redirected_bucket_temporary_parents_are_rejected() {
    for nested in [false, true] {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path().join("dokan");
        let outside = fixture.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"untouched").unwrap();
        let parent = if nested {
            root.join("temp")
        } else {
            root.clone()
        };
        fs::create_dir_all(&parent).unwrap();
        let link = parent.join(if nested { "buckets" } else { "temp" });
        junction::create(&outside, &link).unwrap();
        let store = BucketStore::new(&root);
        assert!(matches!(
            store.add(
                "local",
                BucketSource::Local {
                    path: outside.clone()
                }
            ),
            Err(BucketError::UnsafePath { .. })
        ));
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
        junction::delete(&link).unwrap();
    }
}

/// A redirected removal workspace must not move or delete a registered checkout.
#[cfg(windows)]
#[test]
fn bucket_removal_workspace_rejects_redirected_storage() {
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
    let outside = fixture.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"untouched").unwrap();
    let link = store.root().join("state/buckets/transactions/main");
    junction::create(&outside, &link).unwrap();
    assert!(matches!(
        store.remove("main"),
        Err(BucketError::UnsafePath { .. })
    ));
    assert_eq!(store.list().unwrap()[0].name, "main");
    assert!(store.path(&record).join("bucket/app.json").exists());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
    junction::delete(&link).unwrap();
}

/// Rest interval skips fresh buckets without events and retries after legacy, rollback, or failed syncs.
#[test]
fn update_many_respects_min_interval_and_retries_missing_future_or_failed_syncs() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1");
    let store = BucketStore::new(fixture.path().join("dokan"));
    let added = store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    assert!(added.synced_at.is_some());
    commit(&repo, "2");

    let events = Arc::new(AtomicUsize::new(0));
    let seen = events.clone();
    let observer: dokan_core::BucketBatchObserver = Arc::new(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let names = vec!["main".to_owned()];
    let skipped = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                min_interval: Some(std::time::Duration::from_secs(900)),
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            Some(observer.clone()),
        )
        .unwrap();
    assert_eq!(skipped.len(), 1);
    assert!(skipped[0].skipped);
    assert_eq!(events.load(Ordering::SeqCst), 0);
    assert!(
        fs::read_to_string(store.path(&added).join("bucket/app.json"))
            .unwrap()
            .contains(r#""version":"1""#)
    );

    let forced = store
        .update_many_observed(
            &names,
            BucketUpdateOptions::default(),
            &CancellationToken::new(),
            Some(observer.clone()),
        )
        .unwrap();
    assert!(!forced[0].skipped);
    assert!(events.load(Ordering::SeqCst) > 0);
    assert!(
        fs::read_to_string(store.path(&added).join("bucket/app.json"))
            .unwrap()
            .contains(r#""version":"2""#)
    );

    // Missing synced_at (legacy registry entry) syncs immediately.
    let registry_path = store.root().join("state/buckets.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry["buckets"][0]
        .as_object_mut()
        .unwrap()
        .remove("synced_at");
    fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    commit(&repo, "3");
    let legacy = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                min_interval: Some(std::time::Duration::from_secs(900)),
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert!(!legacy[0].skipped);
    assert!(legacy[0].result.as_ref().unwrap().synced_at.is_some());
    assert!(
        fs::read_to_string(store.path(&added).join("bucket/app.json"))
            .unwrap()
            .contains(r#""version":"3""#)
    );

    // Future synced_at (clock rollback) syncs immediately.
    let mut registry: serde_json::Value =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry["buckets"][0]["synced_at"] = serde_json::json!("2999-01-01T00:00:00Z");
    fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    commit(&repo, "4");
    let future = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                min_interval: Some(std::time::Duration::from_secs(900)),
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert!(!future[0].skipped);
    assert!(
        fs::read_to_string(store.path(&added).join("bucket/app.json"))
            .unwrap()
            .contains(r#""version":"4""#)
    );

    // Failed sync does not update synced_at, so retrying succeeds immediately.
    let mut registry: serde_json::Value =
        serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    registry["buckets"][0]["synced_at"] = serde_json::json!("2020-01-01T00:00:00Z");
    fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    let parked = fixture.path().join("parked");
    let upstream_path = repo.workdir().unwrap().to_owned();
    drop(repo);
    fs::rename(&upstream_path, &parked).unwrap();
    let failed = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                min_interval: Some(std::time::Duration::from_secs(900)),
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert!(!failed[0].skipped);
    assert!(failed[0].result.is_err());
    assert_eq!(
        store.list().unwrap()[0].synced_at.unwrap().to_string(),
        "2020-01-01T00:00:00Z"
    );
    fs::rename(&parked, &upstream_path).unwrap();
    let retried = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                min_interval: Some(std::time::Duration::from_secs(900)),
                ..BucketUpdateOptions::default()
            },
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert!(!retried[0].skipped);
    assert!(retried[0].result.is_ok());
}

#[test]
fn refresh_sources_syncs_mixed_buckets_respects_interval_and_emits_events() {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use dokan_core::{SearchCacheEvent, SourceRefreshEvent, SourceRefreshOptions};

    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1.0");
    let local_dir = fixture.path().join("local-bucket");
    fs::create_dir_all(local_dir.join("bucket")).unwrap();
    fs::write(
        local_dir.join("bucket/local-tool.json"),
        r#"{"version":"0.1","bin":"local-tool.exe"}"#,
    )
    .unwrap();

    let store = BucketStore::new(fixture.path().join("dokan"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    store
        .add("local", BucketSource::Local { path: local_dir })
        .unwrap();
    commit(&repo, "2.0");

    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = events.clone();
        Arc::new(move |event: SourceRefreshEvent<'_>| {
            let mut log = events.lock().unwrap();
            match event {
                SourceRefreshEvent::ManagedTargets { names } => {
                    log.push(format!("targets:{}", names.join(",")));
                }
                SourceRefreshEvent::Bucket(BucketBatchEvent::Completed { name, .. }) => {
                    log.push(format!("bucket:{name}"));
                }
                SourceRefreshEvent::SearchCache(SearchCacheEvent::Started { bucket }) => {
                    log.push(format!("index-start:{bucket}"));
                }
                SourceRefreshEvent::IndexFinished { name, .. } => {
                    log.push(format!("index-done:{name}"));
                }
                SourceRefreshEvent::RegistrationFailed { name, .. } => {
                    log.push(format!("reg-fail:{name}"));
                }
                _ => (),
            }
        })
    };

    let report = store
        .refresh_sources(
            None,
            SourceRefreshOptions::default(),
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert!(!report.cancelled);
    assert!(report.index_started);
    assert_eq!(report.entries.len(), 2);
    assert_eq!(report.entries[0].name, "main");
    assert!(report.entries[0].managed);
    assert!(!report.entries[0].skipped);
    assert!(report.entries[0].result.is_ok());
    assert!(report.entries[0].index.as_ref().unwrap().is_ok());
    assert_eq!(report.entries[1].name, "local");
    assert!(!report.entries[1].managed);
    assert!(!report.entries[1].skipped);
    assert!(report.entries[1].result.is_ok());
    assert!(report.entries[1].index.as_ref().unwrap().is_ok());
    assert_eq!(report.repository.buckets().len(), 2);
    assert!(
        report
            .repository
            .buckets()
            .iter()
            .all(|b| !b.directory().as_os_str().is_empty())
    );

    let log = events.lock().unwrap();
    assert!(log.iter().any(|item| item == "targets:main"));
    assert!(log.iter().any(|item| item == "bucket:main"));
    assert!(log.iter().any(|item| item == "index-start:main"));
    assert!(log.iter().any(|item| item == "index-done:main"));
    assert!(log.iter().any(|item| item == "index-start:local"));
    assert!(log.iter().any(|item| item == "index-done:local"));
    assert!(!log.iter().any(|item| item.starts_with("reg-fail:")));
    drop(log);

    let second = store
        .refresh_sources(
            None,
            SourceRefreshOptions {
                update: BucketUpdateOptions {
                    min_interval: Some(Duration::from_secs(900)),
                    ..BucketUpdateOptions::default()
                },
                ..SourceRefreshOptions::default()
            },
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert!(!second.cancelled);
    assert_eq!(second.entries.len(), 2);
    assert!(second.entries[0].skipped);
    assert!(!second.entries[1].skipped);
}

#[test]
fn refresh_sources_handles_named_unknown_cancellation_and_late_registration_failure() {
    use std::sync::{Arc, Mutex};

    use dokan_core::{SourceRefreshEvent, SourceRefreshOptions};

    let fixture = TempDir::new().unwrap();
    let repo = upstream(&fixture.path().join("upstream"));
    commit(&repo, "1.0");
    let local_dir = fixture.path().join("local-bucket");
    fs::create_dir_all(local_dir.join("bucket")).unwrap();
    fs::write(
        local_dir.join("bucket/tool.json"),
        r#"{"version":"1.0","bin":"tool.exe"}"#,
    )
    .unwrap();

    let store = BucketStore::new(fixture.path().join("dokan"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    store
        .add(
            "local",
            BucketSource::Local {
                path: local_dir.clone(),
            },
        )
        .unwrap();

    // Unknown named target is reported as failed and unavailable in the repository.
    let unknown = store
        .refresh_sources(
            Some("missing"),
            SourceRefreshOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert_eq!(unknown.entries.len(), 1);
    assert_eq!(unknown.entries[0].name, "missing");
    assert!(unknown.entries[0].managed);
    assert!(unknown.entries[0].result.is_err());
    assert!(unknown.entries[0].index.is_none());
    assert!(!unknown.index_started);
    assert_eq!(unknown.repository.buckets().len(), 1);
    assert!(
        unknown.repository.buckets()[0]
            .directory()
            .as_os_str()
            .is_empty()
    );

    // Existing named local refresh stays scoped to that single bucket.
    let single = store
        .refresh_sources(
            Some("local"),
            SourceRefreshOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .unwrap();
    assert_eq!(single.entries.len(), 1);
    assert_eq!(single.entries[0].name, "local");
    assert!(single.entries[0].managed);
    assert!(single.entries[0].result.is_err());

    // Pre-cancelled refresh stops before any search-index maintenance starts.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancelled = store
        .refresh_sources(None, SourceRefreshOptions::default(), &cancel, None)
        .unwrap();
    assert!(cancelled.cancelled);
    assert!(!cancelled.index_started);
    assert!(cancelled.entries.iter().all(|entry| entry.index.is_none()));

    // Missing local bucket path fails during repository registration and emits the event.
    fs::remove_dir_all(&local_dir).unwrap();
    let failed_registrations = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let failed_registrations = failed_registrations.clone();
        Arc::new(move |event: SourceRefreshEvent<'_>| {
            if let SourceRefreshEvent::RegistrationFailed { name, .. } = event {
                failed_registrations.lock().unwrap().push(name.to_owned());
            }
        })
    };
    let late = store
        .refresh_sources(
            None,
            SourceRefreshOptions::default(),
            &CancellationToken::new(),
            Some(observer),
        )
        .unwrap();
    assert_eq!(*failed_registrations.lock().unwrap(), vec!["local"]);
    let local_entry = late
        .entries
        .iter()
        .find(|entry| entry.name == "local")
        .unwrap();
    assert!(local_entry.result.is_err());
    assert!(local_entry.index.is_none());
    let local_bucket = late
        .repository
        .buckets()
        .iter()
        .find(|bucket| bucket.name() == "local")
        .unwrap();
    assert!(local_bucket.directory().as_os_str().is_empty());
}

/// Verify historical manifest lookup returns provenance and handles missing, local, cancelled, and shallow file origins.
#[test]
fn load_historical_manifest_returns_provenance_and_handles_edge_cases() {
    let fixture = TempDir::new().unwrap();
    let empty_store = BucketStore::new(fixture.path().join("empty"));
    let package: dokan_core::PackageSpec = "main/app".parse().unwrap();
    assert!(matches!(
        empty_store.load_historical_manifest(&package, "1.0", &CancellationToken::new()),
        Err(BucketError::Source(Error::UnknownBucket { .. }))
    ));
    let bare: dokan_core::PackageSpec = "app".parse().unwrap();
    assert!(matches!(
        empty_store.load_historical_manifest(&bare, "1.0", &CancellationToken::new()),
        Err(BucketError::Source(Error::PackageNotFound { .. }))
    ));

    let source = upstream(&fixture.path().join("source"));
    let rev_v1 = commit(&source, "1.0");
    let local_dir = fixture.path().join("local");
    fs::create_dir_all(&local_dir).unwrap();
    fs::write(local_dir.join("localapp.json"), r#"{"version":"1.0"}"#).unwrap();

    let store = BucketStore::new(fixture.path().join("dokan"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: source.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    store
        .add("local", BucketSource::Local { path: local_dir })
        .unwrap();
    commit(&source, "2.0");
    store.update("main").unwrap();

    let historical = store
        .load_historical_manifest(&package, "1.0", &CancellationToken::new())
        .unwrap();
    assert_eq!(historical.bucket, "main");
    assert_eq!(historical.revision, rev_v1);
    assert_eq!(historical.manifest.manifest().version, "1.0");
    assert!(historical.path.ends_with("bucket/app.json"));

    let local_spec: dokan_core::PackageSpec = "local/localapp".parse().unwrap();
    assert!(matches!(
        store.load_historical_manifest(&local_spec, "1.0", &CancellationToken::new()),
        Err(BucketError::HistoricalVersionUnavailable { .. })
    ));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        store.load_historical_manifest(&package, "1.0", &cancelled),
        Err(BucketError::Cancelled)
    ));

    // A shallow checkout backed by a file:// remote skips unsupported depth fetches cleanly.
    let shallow_root = fixture.path().join("shallow-dokan");
    let shallow_store = BucketStore::new(&shallow_root);
    let shallow_source = upstream(&fixture.path().join("shallow-source"));
    let _p = commit(&shallow_source, "1.0");
    let tip = commit(&shallow_source, "2.0");
    shallow_store
        .add(
            "main",
            BucketSource::Git {
                repository: shallow_source.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    let checkout = shallow_root.join("buckets/main");
    fs::write(checkout.join(".git/shallow"), format!("{tip}\n")).unwrap();
    assert!(matches!(
        shallow_store.load_historical_manifest(&package, "1.0", &CancellationToken::new()),
        Err(BucketError::HistoricalVersionNotFound { .. })
    ));
}
