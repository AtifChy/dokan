use std::process::{Command, Output};

use git2::{IndexAddOption, Repository, RepositoryInitOptions, Signature};

use super::{super::BucketStore, *};
use crate::buckets::git;

fn commit(repo: &Repository, version: &str) -> String {
    fs::write(
        repo.workdir().unwrap().join("app.json"),
        format!(r#"{{"version":"{version}"}}"#),
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|h| h.peel_to_commit().unwrap());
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

fn fixture() -> (TempDir, Repository, BucketStore) {
    let temp = tempfile::tempdir().unwrap();
    let mut options = RepositoryInitOptions::new();
    options.initial_head("trunk").unwrap();
    let repo = Repository::init_opts(temp.path().join("source"), &options).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    commit(&repo, "1");
    let store = BucketStore::new(temp.path().join("root"));
    (temp, repo, store)
}

fn add(store: &BucketStore, repo: &Repository) {
    store
        .add(
            "main",
            BucketSource::Git {
                repository: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
}

fn child(store: &BucketStore, repo: &Repository, mode: &str, boundary: &str) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "buckets::transaction::tests::crash_child",
            "--nocapture",
        ])
        .env("DOKAN_BUCKET_TEST_ROOT", store.root())
        .env("DOKAN_BUCKET_TEST_SOURCE", repo.workdir().unwrap())
        .env("DOKAN_BUCKET_TEST_MODE", mode)
        .env("DOKAN_BUCKET_CRASH", boundary)
        .output()
        .unwrap()
}

/// Construct a legacy replacement journal to keep pre-upgrade recovery covered.
fn legacy_update(store: &BucketStore) -> Result<(), BucketError> {
    let lease = storage::writer(store.root())?;
    let mut registry = storage::read(&lease.root)?;
    let before = registry.buckets[0].clone();
    let candidate = tempfile::Builder::new()
        .prefix(work::ADD_PREFIX)
        .rand_bytes(work::RANDOM_LENGTH)
        .tempdir_in(&lease.temp)
        .unwrap();
    let source = lease.root.join(BUCKETS_DIR).join("main");
    let destination = candidate.path().join(CHECKOUT);
    for relative in inventory(
        &source,
        &limits(BucketLimits::default()),
        &CancellationToken::new(),
    )? {
        let input = source.join(&relative);
        let output = destination.join(&relative);
        if input.is_dir() {
            fs::create_dir_all(output).unwrap();
        } else {
            fs::copy(input, output).unwrap();
        }
    }
    git::update(
        "main",
        &destination.canonicalize().unwrap(),
        BucketLimits::default(),
        &CancellationToken::new(),
        None,
    )?;
    let (revision, updated_at) = git::head_metadata("main", &destination.canonicalize().unwrap())?;
    let after = BucketRecord {
        revision: Some(revision),
        updated_at: Some(updated_at),
        synced_at: Some(crate::Timestamp::now()),
        ..before.clone()
    };
    publish(
        &lease,
        &mut registry,
        Some(before),
        Some(after),
        Some(candidate),
        BucketLimits::default(),
    )
}

#[test]
fn crash_child() {
    let Some(root) = std::env::var_os("DOKAN_BUCKET_TEST_ROOT") else {
        return;
    };
    let store = BucketStore::new(root);
    match std::env::var("DOKAN_BUCKET_TEST_MODE").unwrap().as_str() {
        "add" => {
            store
                .add(
                    "main",
                    BucketSource::Git {
                        repository: std::env::var_os("DOKAN_BUCKET_TEST_SOURCE").unwrap().into(),
                    },
                )
                .unwrap();
        }
        "update" => {
            legacy_update(&store).unwrap();
        }
        "failed-update" => {
            assert!(matches!(
                legacy_update(&store),
                Err(BucketError::Io {
                    operation: "injected bucket failure",
                    ..
                })
            ));
        }
        "remove" => {
            store.remove("main").unwrap();
        }
        "recover" => {
            store.recover().unwrap();
        }
        _ => panic!("unknown child mode"),
    }
}

#[test]
fn ordinary_move_and_registry_failures_restore_the_previous_checkout() {
    for boundary in ["error-retire", "error-publish", "error-registry"] {
        let (_temp, repo, store) = fixture();
        add(&store, &repo);
        let before = store.list().unwrap();
        commit(&repo, "2");
        let output = child(&store, &repo, "failed-update", boundary);
        assert!(output.status.success(), "{boundary}: {output:?}");
        assert_eq!(store.list().unwrap(), before);
        assert!(!store.recover().unwrap());
        assert_eq!(
            fs::read(store.root().join("buckets/main/app.json")).unwrap(),
            br#"{"version":"1"}"#
        );
    }
}

/// All checkout/registry gaps resolve to the registry's selected version after a real process exit.
#[test]
fn abrupt_publication_and_removal_recover_at_every_boundary() {
    for mode in ["add", "update", "remove"] {
        for boundary in [
            "intent",
            "retired",
            "published",
            "registry",
            "committed",
            "cleanup",
        ] {
            let (_temp, repo, store) = fixture();
            if mode != "add" {
                add(&store, &repo);
            }
            if mode == "update" {
                commit(&repo, "2");
            }
            let output = child(&store, &repo, mode, boundary);
            assert_eq!(
                output.status.code(),
                Some(86),
                "{mode}/{boundary}: {output:?}"
            );
            let committed = matches!(boundary, "registry" | "committed" | "cleanup");
            if !committed {
                assert!(matches!(store.list(), Err(BucketError::Recovery { .. })));
            }
            assert!(store.recover().unwrap());
            assert!(!store.recover().unwrap());
            let installed = store.list().unwrap();
            let present = match mode {
                "add" => committed,
                "remove" => !committed,
                _ => true,
            };
            assert_eq!(!installed.is_empty(), present, "{mode}/{boundary}");
            let active = store.root().join("buckets/main");
            assert_eq!(active.exists(), present);
            if present {
                let version = if mode == "update" && committed {
                    "2"
                } else {
                    "1"
                };
                assert_eq!(
                    fs::read_to_string(active.join("app.json")).unwrap(),
                    format!(r#"{{"version":"{version}"}}"#)
                );
                assert_eq!(
                    git::head_metadata("main", &active.canonicalize().unwrap())
                        .unwrap()
                        .0,
                    installed[0].revision.as_ref().unwrap().as_str()
                );
            }
            assert_eq!(
                fs::read_dir(store.root().join("temp/buckets"))
                    .unwrap()
                    .count(),
                0
            );
        }
    }
}

#[test]
fn recovery_itself_can_crash_during_rollback_and_cleanup() {
    for mode in ["add", "update", "remove"] {
        let (_temp, repo, store) = fixture();
        if mode != "add" {
            add(&store, &repo);
        }
        if mode == "update" {
            commit(&repo, "2");
        }
        assert_eq!(
            child(&store, &repo, mode, "published").status.code(),
            Some(86)
        );
        assert_eq!(
            child(&store, &repo, "recover", "cleanup").status.code(),
            Some(86)
        );
        // Cleanup is resumable even when the private workspace itself is already gone.
        let workspace = parent(store.root()).join("main");
        if workspace.exists() {
            fs::remove_dir_all(&workspace).unwrap();
        }
        assert!(store.recover().unwrap());
        assert!(!store.recover().unwrap());
        assert_eq!(store.list().unwrap().len(), usize::from(mode != "add"));
    }
}

#[test]
fn rollback_can_restart_between_each_checkout_rename() {
    for boundary in ["rollback", "unpublished", "restored"] {
        let (_temp, repo, store) = fixture();
        add(&store, &repo);
        commit(&repo, "2");
        assert_eq!(
            child(&store, &repo, "update", "published").status.code(),
            Some(86)
        );
        let output = child(&store, &repo, "recover", boundary);
        assert_eq!(output.status.code(), Some(86), "{boundary}: {output:?}");
        assert!(store.recover().unwrap());
        assert!(!store.recover().unwrap());
        assert_eq!(
            fs::read(store.root().join("buckets/main/app.json")).unwrap(),
            br#"{"version":"1"}"#
        );
    }
}

#[test]
fn foreign_checkout_edits_and_corrupt_intent_are_preserved() {
    let (_temp, repo, store) = fixture();
    add(&store, &repo);
    commit(&repo, "2");
    assert_eq!(
        child(&store, &repo, "update", "published").status.code(),
        Some(86)
    );
    let active = store.root().join("buckets/main/app.json");
    fs::write(&active, b"foreign edit").unwrap();
    assert!(matches!(store.recover(), Err(BucketError::Recovery { .. })));
    assert_eq!(fs::read(&active).unwrap(), b"foreign edit");
    assert!(parent(store.root()).join("main/retired/app.json").exists());
    let journal = parent(store.root()).join("main.json");
    fs::write(&journal, br#"{"schema":999}"#).unwrap();
    assert!(store.recover().is_err());
    assert_eq!(fs::read(&active).unwrap(), b"foreign edit");
}

#[test]
fn locked_retirement_preserves_commit_and_allows_unrelated_mutations() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_temp, repo, store) = fixture();
    add(&store, &repo);
    commit(&repo, "2");
    assert_eq!(
        child(&store, &repo, "update", "committed").status.code(),
        Some(86)
    );
    let retired = parent(store.root()).join("main/retired/app.json");
    let handle = File::options()
        .read(true)
        .share_mode(0)
        .open(&retired)
        .unwrap();
    store.recover().unwrap();
    assert_eq!(
        store.list().unwrap()[0].revision,
        Some(
            git::head_metadata(
                "main",
                &store.root().join("buckets/main").canonicalize().unwrap()
            )
            .unwrap()
            .0
        )
    );
    assert!(store.update("main").is_err());
    store
        .add(
            "other",
            BucketSource::Local {
                path: repo.workdir().unwrap().to_owned(),
            },
        )
        .unwrap();
    drop(handle);
    assert!(store.recover().unwrap());
    assert!(store.update("main").is_ok());
}
