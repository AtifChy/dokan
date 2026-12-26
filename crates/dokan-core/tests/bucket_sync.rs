use std::{
    fs,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

use dokan_core::{BucketSource, BucketStore, BucketUpdateOptions, CancellationToken};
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
    options.initial_head("trunk").unwrap();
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

/// Refresh changes tracked files without copying or fingerprinting repositories.
#[test]
fn refresh_updates_in_place_without_staging() {
    let (_temp, repo, store) = fixture();
    fs::write(repo.workdir().unwrap().join("obsolete.json"), "{}").unwrap();
    commit(&repo, 1);
    add(&store, &repo, "main");
    fs::remove_file(repo.workdir().unwrap().join("obsolete.json")).unwrap();
    let expected = commit(&repo, 2);
    let (result, events) = capture(|| store.update("main"));
    assert_eq!(result.unwrap().revision.as_deref(), Some(expected.as_str()));
    assert!(!store.root().join("buckets/main/obsolete.json").exists());
    assert!(!events.iter().any(|event| event.contains("fingerprinted")
        || event.contains("refresh prepared")
        || event.contains("publication finished")));
    assert_eq!(
        fs::read_dir(store.root().join("temp/buckets"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        fs::read_dir(store.root().join("state/bucket-transactions"))
            .unwrap()
            .count(),
        0
    );
    let (result, events) = capture(|| store.update("main"));
    assert_eq!(result.unwrap().revision.as_deref(), Some(expected.as_str()));
    assert!(!events.iter().any(|event| event.contains("fingerprinted")));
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
                                ..BucketUpdateOptions::default()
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
