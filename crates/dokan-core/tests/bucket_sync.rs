use std::{
    fs,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

use dokan_core::{
    BucketError, BucketEvent, BucketSource, BucketStore, BucketUpdateOptions, CancellationToken,
};
use git2::{IndexAddOption, Repository, RepositoryInitOptions, Signature};
use tempfile::TempDir;
use tracing_subscriber::prelude::*;

#[derive(Clone, Default)]
struct Messages(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Messages {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0.lock().unwrap().push(message.0);
    }
}

/// Capture worker diagnostics without installing a process-global subscriber.
fn capture<T>(operation: impl FnOnce() -> T) -> (T, Vec<String>) {
    let messages = Messages::default();
    let result = tracing::subscriber::with_default(
        tracing_subscriber::registry().with(messages.clone()),
        operation,
    );
    let events = messages.0.lock().unwrap().clone();
    (result, events)
}

/// Commit all fixture files without executing Git or consulting a user's identity.
fn commit(repo: &Repository, version: usize) -> String {
    fs::write(
        repo.workdir().unwrap().join("app.json"),
        format!(r#"{{"version":"{version}"}}"#),
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
    index.update_all(["*"], None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
    let signature = Signature::now("fixture", "fixture@example.invalid").unwrap();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "fixture",
        &tree,
        &parent.iter().collect::<Vec<_>>(),
    )
    .unwrap()
    .to_string()
}

/// Create only owned local repositories, keeping network and user buckets out of tests.
fn fixture() -> (TempDir, Repository, BucketStore) {
    let temp = tempfile::tempdir().unwrap();
    let mut options = RepositoryInitOptions::new();
    options.initial_head("trunk");
    let repo = Repository::init_opts(temp.path().join("source"), &options).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    commit(&repo, 1);
    let store = BucketStore::new(temp.path().join("root"));
    (temp, repo, store)
}

/// Register the same independent source under the requested bucket name.
fn add(store: &BucketStore, repo: &Repository, name: &str) {
    store
        .add(
            name,
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
}

/// Compare all source bytes, including Git metadata, across a read-only remote check.
fn snapshot(path: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut pending = vec![path.to_owned()];
    let mut files = Vec::new();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else {
            files.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    files.sort();
    files
}

#[test]
fn unchanged_remote_is_checked_before_creating_a_candidate() {
    let (_temp, repo, store) = fixture();
    add(&store, &repo, "main");
    let before = fs::read(store.root().join("state/buckets.json")).unwrap();
    let source_before = snapshot(&store.root().join("buckets/main"));
    let root = store.root().to_owned();
    let (result, events) = capture(|| {
        store.update_observed(
            "main",
            &CancellationToken::new(),
            Some(Arc::new(move |event| {
                if matches!(event, BucketEvent::Connecting) {
                    assert_eq!(fs::read_dir(root.join("temp/buckets")).unwrap().count(), 0);
                } else {
                    panic!("unchanged bucket unexpectedly performed Git work: {event:?}");
                }
            })),
        )
    });
    result.unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event == "Bucket workspace fingerprinted")
    );
    assert_eq!(
        fs::read(store.root().join("state/buckets.json")).unwrap(),
        before
    );
    assert_eq!(snapshot(&store.root().join("buckets/main")), source_before);
}

#[cfg(windows)]
#[test]
fn unchanged_checks_reject_nested_junctions_without_touching_external_data() {
    let (temp, repo, store) = fixture();
    add(&store, &repo, "main");
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"untouched").unwrap();
    let link = store.root().join("buckets/main/.git/objects/foreign");
    junction::create(&outside, &link).unwrap();
    assert!(matches!(
        store.update("main"),
        Err(BucketError::UnsafePath { .. })
    ));
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"untouched");
    junction::delete(link).unwrap();
}

#[test]
fn changed_refresh_keeps_verification_without_redundant_fingerprint_passes() {
    let (_temp, repo, store) = fixture();
    fs::write(
        repo.workdir().unwrap().join("removed.json"),
        r#"{"version":"1"}"#,
    )
    .unwrap();
    commit(&repo, 1);
    add(&store, &repo, "main");
    fs::remove_file(repo.workdir().unwrap().join("removed.json")).unwrap();
    fs::write(
        repo.workdir().unwrap().join("added.json"),
        r#"{"version":"2"}"#,
    )
    .unwrap();
    let revision = commit(&repo, 2);
    let (result, events) = capture(|| store.update("main"));
    assert_eq!(result.unwrap().revision.as_deref(), Some(revision.as_str()));
    assert_eq!(
        events
            .iter()
            .filter(|event| *event == "Bucket workspace fingerprinted")
            .count(),
        6,
        "{events:?}"
    );
    let active = store.root().join("buckets/main");
    assert!(!active.join("removed.json").exists());
    assert!(active.join("added.json").exists());
    assert_eq!(
        fs::read_to_string(active.join("app.json")).unwrap(),
        r#"{"version":"2"}"#
    );
}

#[test]
fn custom_upstream_fetch_mapping_uses_the_advertised_source_ref() {
    let (_temp, repo, store) = fixture();
    add(&store, &repo, "main");
    let active = Repository::open(store.root().join("buckets/main")).unwrap();
    let target = active.head().unwrap().target().unwrap();
    active
        .reference("refs/remotes/origin/selected", target, true, "fixture")
        .unwrap();
    active
        .config()
        .unwrap()
        .set_str(
            "remote.origin.fetch",
            "+refs/heads/trunk:refs/remotes/origin/selected",
        )
        .unwrap();
    active
        .find_reference("refs/remotes/origin/trunk")
        .unwrap()
        .delete()
        .unwrap();
    drop(active);
    let (result, events) = capture(|| store.update("main"));
    result.unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event == "Bucket refresh prepared")
    );
    let revision = commit(&repo, 2);
    assert_eq!(
        store.update("main").unwrap().revision.as_deref(),
        Some(revision.as_str())
    );
}

#[test]
fn legacy_metadata_and_other_upstream_remotes_use_staging() {
    for legacy in [true, false] {
        let (_temp, repo, store) = fixture();
        add(&store, &repo, "main");
        if legacy {
            let path = store.root().join("state/buckets.json");
            let mut registry: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            registry["buckets"][0]
                .as_object_mut()
                .unwrap()
                .remove("updated_at");
            fs::write(path, serde_json::to_vec(&registry).unwrap()).unwrap();
        } else {
            let active = Repository::open(store.root().join("buckets/main")).unwrap();
            let url = active
                .find_remote("origin")
                .unwrap()
                .url()
                .unwrap()
                .to_owned();
            active.remote("mirror", &url).unwrap();
            let target = active.head().unwrap().target().unwrap();
            active
                .reference("refs/remotes/mirror/trunk", target, true, "fixture")
                .unwrap();
            active
                .find_branch("trunk", git2::BranchType::Local)
                .unwrap()
                .set_upstream(Some("mirror/trunk"))
                .unwrap();
        }
        let (result, events) = capture(|| store.update("main"));
        assert!(result.unwrap().updated_at.is_some());
        assert!(
            events
                .iter()
                .any(|event| event == "Bucket refresh prepared"),
            "{events:?}"
        );
    }
}

#[test]
fn edits_and_configuration_changes_during_remote_check_are_rejected() {
    for edit in ["manifest", "config", "head"] {
        let (_temp, repo, store) = fixture();
        add(&store, &repo, "main");
        let root = store.root().to_owned();
        let original = store.list().unwrap();
        let result = store.update_observed(
            "main",
            &CancellationToken::new(),
            Some(Arc::new(move |event| {
                if matches!(event, BucketEvent::Connecting) {
                    let path = root.join("buckets/main");
                    match edit {
                        "manifest" => fs::write(path.join("app.json"), b"foreign edit").unwrap(),
                        "config" => Repository::open(path)
                            .unwrap()
                            .config()
                            .unwrap()
                            .set_str(
                                "remote.origin.fetch",
                                "+refs/heads/trunk:refs/remotes/origin/other",
                            )
                            .unwrap(),
                        _ => {
                            let repo = Repository::open(path).unwrap();
                            repo.branch(
                                "other",
                                &repo.head().unwrap().peel_to_commit().unwrap(),
                                false,
                            )
                            .unwrap();
                            repo.set_head("refs/heads/other").unwrap();
                        }
                    }
                }
            })),
        );
        assert!(result.is_err(), "{edit}");
        assert_eq!(store.list().unwrap(), original);
        assert_eq!(
            fs::read_dir(store.root().join("temp/buckets"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn unchanged_checks_preserve_cancellation_transport_and_workspace_limits() {
    let (_temp, repo, store) = fixture();
    add(&store, &repo, "main");
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    assert!(matches!(
        store.update_observed("main", &cancel, Some(Arc::new(move |_| token.cancel()))),
        Err(BucketError::Cancelled)
    ));
    let limited = BucketStore::with_limits(
        store.root(),
        dokan_core::BucketLimits {
            max_workspace_bytes: 1,
            ..dokan_core::BucketLimits::default()
        },
    );
    assert!(limited.update("main").is_err());
    let path = store.root().join("buckets/main");
    let active = Repository::open(&path).unwrap();
    active
        .remote_set_url("origin", "ssh://example.invalid/bucket")
        .unwrap();
    assert!(matches!(
        store.update("main"),
        Err(BucketError::InvalidRepository)
    ));
    active
        .remote_set_url("origin", "file:///nonexistent-dokan-fixture")
        .unwrap();
    assert!(matches!(
        store.update("main"),
        Err(BucketError::Git {
            operation: "check remote",
            ..
        })
    ));
    assert_eq!(
        fs::read_dir(store.root().join("temp/buckets"))
            .unwrap()
            .count(),
        0
    );
}

/// Populate either many small files or one incompressible object for manual measurements.
fn populate(path: &Path, files: usize, bytes: usize) {
    let mut state = 73u64;
    let data: Vec<_> = (0..bytes)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    for index in 0..files {
        fs::write(path.join(format!("payload-{index}")), &data).unwrap();
    }
}

/// Compare warm unchanged and changed four-bucket batches without asserting wall-clock speed.
#[test]
#[ignore = "manual local disk benchmark, run with --release --ignored --nocapture"]
fn sync_disk_benchmark() {
    for (label, files, bytes) in [
        ("small-files", 500, 8192),
        ("large-object", 1, 8 * 1024 * 1024),
    ] {
        for workers in [1, 4] {
            let (_temp, repo, store) = fixture();
            populate(repo.workdir().unwrap(), files, bytes);
            commit(&repo, 2);
            let names: Vec<_> = (0..4).map(|index| format!("bucket-{index}")).collect();
            for name in &names {
                add(&store, &repo, name);
            }
            for changed in [false, true] {
                let mut samples = Vec::new();
                for sample in 0..3 {
                    if changed {
                        commit(&repo, sample + 3);
                    }
                    let start = Instant::now();
                    let results = store
                        .update_many_observed(
                            &names,
                            BucketUpdateOptions {
                                max_parallel_buckets: NonZeroUsize::new(workers).unwrap(),
                            },
                            &CancellationToken::new(),
                            None,
                        )
                        .unwrap();
                    samples.push(start.elapsed().as_secs_f64());
                    for result in results {
                        result.result.unwrap();
                    }
                }
                samples.sort_by(f64::total_cmp);
                println!(
                    "{label}, workers={workers}, changed={changed}, median={:.3}s, samples={samples:?}",
                    samples[1]
                );
            }
        }
    }
}
