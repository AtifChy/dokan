use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use dokan_core::{BucketSource, BucketStore, InstallStore};
use git2::{Repository, RepositoryInitOptions, Signature};
use serde_json::json;
use sha2::{Digest, Sha256};

#[path = "support/bucket_sync.rs"]
mod support_bucket_sync;
#[path = "support/output.rs"]
mod support_output;

use support_bucket_sync::expire_bucket_sync;
use support_output::success;

/// Run the active binary with isolated root and child-only networking inputs.
fn cli(root: &Path, args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("NO_PROXY", "*")
        .env("DOKAN_GLOBAL_ROOT", root.with_file_name(".dokan-no-global"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

/// Match a rendered cache row without depending on table column padding.
fn has_cache_row(text: &str, app: &str, version: &str, size: &str) -> bool {
    text.lines().any(|line| {
        let cells = line.split('|').map(str::trim).collect::<Vec<_>>();
        cells.len() == 5 && cells[1] == app && cells[2] == version && cells[3] == size
    })
}

#[test]
fn reset_accepts_opaque_retained_version_operands() {
    let fixture = tempfile::tempdir().unwrap();
    InstallStore::initialize(fixture.path()).unwrap();
    let output = cli(
        fixture.path(),
        &["reset".as_ref(), "my-app@opaque+release".as_ref()],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("'my-app' is not installed"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Commit only local fixture recipes, without a Git executable or live remote.
fn commit(repo: &Repository) {
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.update_all(["*"], None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|h| h.peel_to_commit().unwrap());
    let signature = Signature::now("Fixture", "fixture@example.invalid").unwrap();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "fixture",
        &tree,
        &parent.iter().collect::<Vec<_>>(),
    )
    .unwrap();
}
/// Write an HTTP recipe while retaining the selected source and literal dependency declarations.
fn recipe(
    directory: &Path,
    name: &str,
    version: &str,
    url: &str,
    depends: serde_json::Value,
) -> PathBuf {
    let path = directory.join(format!("{name}.json"));
    fs::write(&path,serde_json::to_vec(&json!({"version":version,"url":format!("{url}/{name}.txt"),"hash":hex::encode(Sha256::digest(b"abc")),"depends":depends})).unwrap()).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_cli_refreshes_then_updates_named_all_and_wildcard_with_truthful_quiet_counts() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let app = axum::Router::new().fallback(move || {
        requests.fetch_add(1, Ordering::SeqCst);
        async { b"abc".as_slice() }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let managed = fixture.path().join("managed");
    let local = fixture.path().join("local");
    fs::create_dir(&local).unwrap();
    let repo = Repository::init(&managed).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    recipe(&managed, "dep", "1", &url, json!(null));
    recipe(&managed, "app", "1", &url, json!("dep"));
    commit(&repo);
    recipe(&local, "good", "1", &url, json!(null));
    let store = BucketStore::new(&root);
    store
        .add(
            "main",
            BucketSource::Git {
                repository: managed.clone(),
            },
        )
        .unwrap();
    store
        .add(
            "local",
            BucketSource::Local {
                path: local.clone(),
            },
        )
        .unwrap();
    success(cli(
        &root,
        &["install".as_ref(), "app".as_ref(), "local/good".as_ref()],
    ));
    recipe(&managed, "dep", "2", &url, json!(null));
    recipe(&managed, "new", "1", &url, json!(null));
    recipe(&managed, "app", "2", &url, json!(["dep", "new"]));
    commit(&repo);
    let status = cli(&root, &["status".as_ref()]);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(status.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&status.stdout).trim(),
        "1 bucket out of date\nNo available updates"
    );
    assert_eq!(
        InstallStore::open(&root)
            .unwrap()
            .find("app")
            .unwrap()
            .unwrap()
            .record
            .version,
        "1"
    );
    let before_preview = count.load(Ordering::SeqCst);
    expire_bucket_sync(&root);
    let preview = success(cli(&root, &["update".as_ref()]));
    assert!(preview.contains("app"), "{preview}");
    assert!(preview.contains("dep"), "{preview}");
    assert!(preview.contains("Update available"), "{preview}");
    assert_eq!(count.load(Ordering::SeqCst), before_preview);
    let installed = InstallStore::open(&root).unwrap();
    assert_eq!(installed.find("app").unwrap().unwrap().record.version, "1");
    assert_eq!(installed.find("dep").unwrap().unwrap().record.version, "1");
    let text = success(cli(
        &root,
        &["update".as_ref(), "app".as_ref(), "app".as_ref()],
    ));
    assert_eq!(text.matches("Updated dep 1 -> 2").count(), 1, "{text}");
    assert_eq!(text.matches("Updated app 1 -> 2").count(), 1, "{text}");
    assert!(text.contains("Installed dependency new 1"), "{text}");
    assert!(
        text.contains("Updated 2 packages (1 new dependency)"),
        "{text}"
    );
    assert!(!text.contains('\u{1b}'));
    assert_eq!(
        success(cli(&root, &["reset".as_ref(), "app@1".as_ref()])),
        "Reset app to 1\n"
    );
    assert_eq!(
        InstallStore::open(&root)
            .unwrap()
            .find("app")
            .unwrap()
            .unwrap()
            .record
            .version,
        "1"
    );
    assert_eq!(
        success(cli(&root, &["reset".as_ref(), "app@2".as_ref()])),
        "Reset app to 2\n"
    );
    let reset_all = success(cli(&root, &["reset".as_ref(), "*".as_ref()]));
    assert!(reset_all.contains("Reset app"), "{reset_all}");
    assert!(reset_all.contains("Reset dep"), "{reset_all}");
    assert_eq!(
        InstallStore::open(&root).unwrap().list().unwrap().len(),
        4,
        "reset * must keep all installed packages"
    );
    let before = count.load(Ordering::SeqCst);
    let text = success(cli(&root, &["update".as_ref(), "*".as_ref()]));
    assert_eq!(text, "Everything is up to date\n");
    assert!(!text.contains("is unchanged"));
    assert_eq!(count.load(Ordering::SeqCst), before);
    let text = success(cli(&root, &["update".as_ref(), "app".as_ref()]));
    assert_eq!(text, "Everything is up to date\n");
    assert_eq!(count.load(Ordering::SeqCst), before);
    let text = success(cli(
        &root,
        &[
            "update".as_ref(),
            "--all".as_ref(),
            "--force".as_ref(),
            "--no-cache".as_ref(),
            "--quiet".as_ref(),
        ],
    ));
    assert_eq!(text, "Updated 4 packages\n");
    assert_eq!(count.load(Ordering::SeqCst), before + 4);

    // Keep the origin path valid while making the repository unreachable to Git.
    drop(repo);
    let parked = fixture.path().join("parked");
    fs::rename(&managed, &parked).unwrap();
    fs::create_dir(&managed).unwrap();
    expire_bucket_sync(&root);
    let output = cli(&root, &["update".as_ref()]);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    let incomplete = "Update check incomplete (1 bucket failed, 3 apps skipped)";
    assert_eq!(text.trim_end(), incomplete);
    assert_eq!(errors.matches("error: main:").count(), 1, "{errors}");
    assert!(errors.contains("Git fetch failed"), "{errors}");
    assert!(!errors.contains("unavailable after refresh"), "{errors}");

    recipe(&local, "good", "2", &url, json!(null));
    expire_bucket_sync(&root);
    let output = cli(&root, &["update".as_ref(), "--quiet".as_ref()]);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("good") && text.contains("Update available"),
        "{text}"
    );
    assert!(text.trim_end().ends_with(incomplete), "{text}");
    assert_eq!(count.load(Ordering::SeqCst), before + 4);
    fs::remove_dir(&managed).unwrap();
    fs::rename(&parked, &managed).unwrap();

    fs::write(root.join("buckets/main/dirty"), b"keep local edit").unwrap();
    expire_bucket_sync(&root);
    let output = cli(&root, &["update".as_ref(), "--all".as_ref()]);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Updated good 1 -> 2"), "{text}");
    assert!(
        text.contains("Updated 1 package (3 failed, 1 bucket failed)"),
        "{text}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("unavailable"));
    let installed = InstallStore::open(&root).unwrap();
    assert_eq!(installed.find("app").unwrap().unwrap().record.version, "2");
    let cached = success(cli(
        &root,
        &["cache".as_ref(), "show".as_ref(), "app".as_ref()],
    ));
    assert!(cached.contains("| Name") && cached.contains("| Version") && cached.contains("| Size"));
    assert!(has_cache_row(&cached, "app", "2, 1", "3 B"), "{cached}");
    assert!(has_cache_row(
        &success(cli(&root, &["cache".as_ref()])),
        "app",
        "2, 1",
        "3 B"
    ));
    assert!(cached.contains("Total: 1 cached file, 3 B"), "{cached}");
    let cleaned = success(cli(
        &root,
        &["cleanup".as_ref(), "app".as_ref(), "--cache".as_ref()],
    ));
    assert!(
        cleaned.contains("Removed app:") && (cleaned.contains(" B)") || cleaned.contains(" KiB)")),
        "{cleaned}"
    );
    assert!(cleaned.contains("outdated cached reference"), "{cleaned}");
    assert!(
        InstallStore::open(&root)
            .unwrap()
            .find("app")
            .unwrap()
            .unwrap()
            .payload
            .is_dir()
    );
    let cached = success(cli(
        &root,
        &["cache".as_ref(), "show".as_ref(), "app".as_ref()],
    ));
    assert!(has_cache_row(&cached, "app", "2", "3 B"), "{cached}");
    assert!(!has_cache_row(&cached, "app", "2, 1", "3 B"), "{cached}");
    let all_cached = success(cli(
        &root,
        &["cache".as_ref(), "show".as_ref(), "*".as_ref()],
    ));
    assert!(
        has_cache_row(&all_cached, "app", "2", "3 B"),
        "{all_cached}"
    );
    assert!(
        has_cache_row(&all_cached, "dep", "2, 1", "3 B"),
        "{all_cached}"
    );
    assert!(all_cached.contains("Total:"), "{all_cached}");

    for args in [
        vec!["reset", "app", "*"],
        vec!["reset", "--all", "app"],
        vec!["cleanup", "app", "*"],
        vec!["cache", "show", "app", "*"],
        vec!["cache", "rm", "app", "*"],
    ] {
        let output = cli(&root, &args.iter().map(OsStr::new).collect::<Vec<_>>());
        assert!(!output.status.success(), "{args:?}");
    }
    assert_eq!(
        success(cli(&root, &["cache".as_ref(), "show".as_ref()])),
        all_cached
    );
    let removed = success(cli(&root, &["cache".as_ref(), "rm".as_ref(), "*".as_ref()]));
    assert!(!removed.trim().is_empty(), "{removed:?}");
    let all_cached = success(cli(
        &root,
        &["cache".as_ref(), "show".as_ref(), "*".as_ref()],
    ));
    assert!(
        !has_cache_row(&all_cached, "app", "2", "3 B"),
        "{all_cached}"
    );
    assert!(all_cached.contains("0 cached files"), "{all_cached}");
    let cleaned_all = success(cli(&root, &["cleanup".as_ref(), "*".as_ref()]));
    assert!(!cleaned_all.trim().is_empty(), "{cleaned_all:?}");
    assert!(
        InstallStore::open(&root)
            .unwrap()
            .find("app")
            .unwrap()
            .unwrap()
            .payload
            .is_dir(),
        "cleanup * must retain the active installation"
    );
    for args in [
        vec!["update", "--all", "app"],
        vec!["update", "*", "app"],
        vec!["update", "--global", "app"],
        vec!["update", ""],
    ] {
        let output = cli(&root, &args.iter().map(OsStr::new).collect::<Vec<_>>());
        assert!(!output.status.success(), "{args:?}");
    }
    for args in [
        vec!["cache", "rm"],
        vec!["cache", "rm", "--all", "app"],
        vec!["cleanup", "--all", "app"],
        vec!["cleanup", "--global", "app"],
    ] {
        let output = cli(&root, &args.iter().map(OsStr::new).collect::<Vec<_>>());
        assert!(!output.status.success(), "{args:?}");
    }
    server.abort();
}

/// Bare cleanup lists inactive generations, outdated cache, and stays read-only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bare_cleanup_lists_available_cleanup_read_only() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route(
            "/v1.txt",
            axum::routing::get(|| async { b"version one".as_slice() }),
        )
        .route(
            "/v2.txt",
            axum::routing::get(|| async { b"version two payload".as_slice() }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let bucket = fixture.path().join("bucket");
    fs::create_dir_all(&bucket).unwrap();
    let v1_hash = hex::encode(Sha256::digest(b"version one"));
    let v2_hash = hex::encode(Sha256::digest(b"version two payload"));

    // Absent root reports clean without creating storage.
    let empty = success(cli(&root, &["cleanup".as_ref()]));
    assert!(empty.contains("Everything is already clean"), "{empty}");
    assert!(!root.exists());

    fs::write(
        bucket.join("app.json"),
        serde_json::to_vec(&json!({
            "version": "1",
            "url": format!("{url}/v1.txt"),
            "hash": v1_hash,
        }))
        .unwrap(),
    )
    .unwrap();
    BucketStore::new(&root)
        .add(
            "main",
            BucketSource::Local {
                path: bucket.clone(),
            },
        )
        .unwrap();
    success(cli(&root, &["install".as_ref(), "app".as_ref()]));
    let old_generation = InstallStore::open(&root)
        .unwrap()
        .find("app")
        .unwrap()
        .unwrap()
        .record
        .generation;
    fs::write(
        bucket.join("app.json"),
        serde_json::to_vec(&json!({
            "version": "2",
            "url": format!("{url}/v2.txt"),
            "hash": v2_hash,
        }))
        .unwrap(),
    )
    .unwrap();
    success(cli(&root, &["update".as_ref(), "app".as_ref()]));
    let current_generation = InstallStore::open(&root)
        .unwrap()
        .find("app")
        .unwrap()
        .unwrap()
        .record
        .generation;

    // A valid pending retirement references generations from this real install.
    let retirement = root.join("state/install/journals/retirements/app.json");
    fs::create_dir_all(retirement.parent().unwrap()).unwrap();
    fs::write(
        &retirement,
        serde_json::to_vec(&json!({
            "schema": 1,
            "name": "app",
            "generation": current_generation,
            "remove": [old_generation],
            "restore": null,
            "workspaces": [],
        }))
        .unwrap(),
    )
    .unwrap();

    let journal = fs::read(&retirement).unwrap();
    let checkup = || cli(&root, &["checkup".as_ref(), "--json".as_ref()]);
    let report: serde_json::Value = serde_json::from_slice(&checkup().stdout).unwrap();
    let deferred = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "state.deferred")
        .unwrap();
    assert_eq!(deferred["severity"], "warning");
    let rows = report["deferred_cleanup"].as_array().unwrap();
    let row = rows.iter().find(|row| row["name"] == "app").unwrap();
    assert_eq!(row["global"], false);
    assert_eq!(row["generations"], 1);
    assert_eq!(row["generation_limit"], 3);
    assert_eq!(row["workspaces"], 0);
    assert_eq!(row["workspace_limit"], 4);
    assert_eq!(row["restore"], false);
    assert_eq!(row["at_limit"], false);
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "state.recovery" && item["severity"] == "ok"),
        "{report}"
    );
    assert!(retirement.exists(), "checkup must not mutate the journal");

    let text = cli(&root, &["checkup".as_ref()]);
    let checkup_text = String::from_utf8_lossy(&text.stdout);
    for label in [
        "Deferred cleanup",
        "Generations",
        "Workspaces",
        "1/3",
        "0/4",
        "Pending retry",
    ] {
        assert!(checkup_text.contains(label), "{checkup_text}");
    }

    let listing = success(cli(&root, &["cleanup".as_ref()]));
    assert!(
        listing.contains("Pending retry") && listing.contains("1/3 generations"),
        "{listing}"
    );
    assert!(listing.contains("app"), "{listing}");
    assert!(
        listing.contains("Inactive versions: 1 package"),
        "{listing}"
    );
    assert!(listing.contains("Outdated cache: 1 file"), "{listing}");
    assert!(listing.contains("Run 'dokan cleanup --all'"), "{listing}");

    let cache_detail = success(cli(&root, &["cleanup".as_ref(), "--cache".as_ref()]));
    assert!(cache_detail.contains("Outdated cache:"), "{cache_detail}");
    assert!(cache_detail.contains("1 file"), "{cache_detail}");

    // Read-only listing must not remove the old generation or cached file.
    let still_pending = success(cli(&root, &["cleanup".as_ref()]));
    assert!(
        still_pending.contains("Inactive versions: 1 package"),
        "{still_pending}"
    );

    assert_eq!(fs::read(&retirement).unwrap(), journal);
    let retry = success(cli(&root, &["cleanup".as_ref(), "app".as_ref()]));
    assert!(retry.contains("deferred cleanup completed"), "{retry}");
    assert!(!retirement.exists(), "named cleanup must clear its journal");
    let report: serde_json::Value = serde_json::from_slice(&checkup().stdout).unwrap();
    assert_eq!(report["deferred_cleanup"], json!([]));
    success(cli(
        &root,
        &["cleanup".as_ref(), "--all".as_ref(), "--cache".as_ref()],
    ));
    let clean = success(cli(&root, &["cleanup".as_ref()]));
    assert!(clean.contains("Everything is already clean"), "{clean}");
    fs::write(&retirement, b"{").unwrap();
    let invalid = cli(&root, &["checkup".as_ref(), "--json".as_ref()]);
    assert!(!invalid.status.success());
    let report: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "state.deferred" && item["severity"] == "error"),
        "{report}"
    );
    assert!(retirement.exists());
    server.abort();
}

/// Status probes managed bucket remotes without checking out their newer revisions.
#[test]
fn status_checks_remote_bucket_state_and_local_skips_remote() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let upstream = fixture.path().join("upstream");
    let mut options = RepositoryInitOptions::new();
    options.initial_head("main").unwrap();
    let repository = Repository::init_opts(&upstream, &options).unwrap();
    fs::write(
        upstream.join("app.json"),
        br#"{"version":"1","url":"https://example.invalid/app.zip","hash":"00"}"#,
    )
    .unwrap();
    commit(&repository);

    let buckets = BucketStore::new(&root);
    let record = buckets
        .add(
            "main",
            BucketSource::Git {
                repository: upstream.clone(),
            },
        )
        .unwrap();
    InstallStore::initialize(&root).unwrap();
    let checkout = buckets.path(&record);
    let installed_revision = Repository::open(&checkout)
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap();

    fs::write(
        upstream.join("app.json"),
        br#"{"version":"2","url":"https://example.invalid/app.zip","hash":"00"}"#,
    )
    .unwrap();
    commit(&repository);

    let output = cli(&root, &["status".as_ref()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "1 bucket out of date\nNo apps installed"
    );
    assert_eq!(
        Repository::open(&checkout)
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap(),
        installed_revision
    );
    assert_eq!(buckets.list().unwrap()[0].revision, record.revision);

    Repository::open(&checkout)
        .unwrap()
        .remote_set_url(
            "origin",
            fixture.path().join("missing-remote").to_str().unwrap(),
        )
        .unwrap();
    let local = cli(&root, &["status".as_ref(), "--local".as_ref()]);
    assert!(
        local.status.success(),
        "{}",
        String::from_utf8_lossy(&local.stderr)
    );
}

/// An unavailable external local source remains a failure even when no package failed.
#[test]
fn update_all_reports_unavailable_local_bucket_sources() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("local");
    fs::create_dir(&source).unwrap();
    BucketStore::new(&root)
        .add(
            "local",
            BucketSource::Local {
                path: source.clone(),
            },
        )
        .unwrap();
    InstallStore::initialize(&root).unwrap();
    fs::remove_dir(&source).unwrap();

    let output = cli(&root, &["update".as_ref(), "--all".as_ref()]);
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Everything is up to date (1 bucket failed)\n"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("local:"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Quiet update preserves both sessions' recipe output on failure and on success.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quiet_updates_preserve_recipe_output_without_routine_hook_notices() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { b"abc".as_slice() }),
        )
        .await
        .unwrap()
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let local = fixture.path().join("recipes");
    fs::create_dir(&local).unwrap();
    let path = recipe(&local, "app", "1", &url, json!(null));
    let mut document: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    document["pre_uninstall"] = json!("if ($cmd -eq 'update') {Write-Output 'old recipe output'}");
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    BucketStore::new(&root)
        .add("main", BucketSource::Local { path: local })
        .unwrap();
    success(cli(&root, &["install".as_ref(), "app".as_ref()]));
    let before = InstallStore::open(&root)
        .unwrap()
        .find("app")
        .unwrap()
        .unwrap();
    document["version"] = json!("2");
    document["pre_install"] = json!("Write-Output 'new recipe output'");
    document["post_install"] =
        json!("Write-Output 'failed recipe output'\nthrow 'intentional update failure'");
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    let output = cli(
        &root,
        &["update".as_ref(), "app".as_ref(), "--quiet".as_ref()],
    );
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    for line in [
        "old recipe output",
        "new recipe output",
        "failed recipe output",
    ] {
        assert!(text.contains(line), "{text}");
    }
    assert!(!text.contains("Running pre_install"));
    assert!(!text.contains("Updated app"));
    let after = InstallStore::open(&root)
        .unwrap()
        .find("app")
        .unwrap()
        .unwrap();
    assert_eq!(after.record.generation, before.record.generation);
    assert_eq!(after.record.updated_at, before.record.updated_at);
    document["post_install"] = serde_json::Value::Null;
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    let text = success(cli(
        &root,
        &["update".as_ref(), "app".as_ref(), "--quiet".as_ref()],
    ));
    assert!(text.contains("old recipe output"));
    assert!(text.contains("new recipe output"));
    assert!(text.contains("Updated 1 package"), "{text}");
    assert!(!text.contains("Updated app"));
    server.abort();
}

/// Empty all selections remain successful, while explicitly missing roots remain update errors.
#[test]
fn empty_all_selection_and_missing_named_roots_have_distinct_outcomes() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    InstallStore::initialize(&root).unwrap();
    let text = success(cli(&root, &["update".as_ref(), "--all".as_ref()]));
    assert_eq!(text, "Everything is up to date\n");
    let output = cli(&root, &["update".as_ref(), "missing".as_ref()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not installed"));
    assert!(
        InstallStore::open(&root)
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
}

/// All bucket-refresh entry points retain ordered plain output and independent failure counts.
#[test]
fn every_update_form_publishes_changed_git_and_local_indexes_before_returning() {
    use dokan_core::CatalogLimits;
    for args in [
        vec!["update"],
        vec!["update", "--all"],
        vec!["bucket", "update"],
        vec!["bucket", "update", "main"],
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("root");
        let source = fixture.path().join("upstream");
        let repo = Repository::init(&source).unwrap();
        fs::create_dir(source.join("bucket")).unwrap();
        for name in ["changed", "removed"] {
            fs::write(
                source.join(format!("bucket/{name}.json")),
                br#"{"version":"1"}"#,
            )
            .unwrap();
        }
        commit(&repo);
        InstallStore::initialize(&root).unwrap();
        let store = BucketStore::new(&root);
        store
            .add(
                "main",
                BucketSource::Git {
                    repository: source.clone(),
                },
            )
            .unwrap();
        let local = fixture.path().join("local");
        fs::create_dir(&local).unwrap();
        fs::write(local.join("local.json"), br#"{"version":"old"}"#).unwrap();
        if args.len() != 3 {
            store
                .add(
                    "local",
                    BucketSource::Local {
                        path: local.clone(),
                    },
                )
                .unwrap();
        }
        store.search_cached(None, CatalogLimits::default()).unwrap();
        fs::write(
            source.join("bucket/changed.json"),
            br#"{"version":"new-version"}"#,
        )
        .unwrap();
        fs::remove_file(source.join("bucket/removed.json")).unwrap();
        fs::write(
            source.join("bucket/added.json"),
            br#"{"version":"new-package"}"#,
        )
        .unwrap();
        fs::write(
            local.join("local.json"),
            br#"{"version":"local-new-version"}"#,
        )
        .unwrap();
        commit(&repo);
        expire_bucket_sync(&root);
        let operands = args.iter().map(OsStr::new).collect::<Vec<_>>();
        success(cli(&root, &operands));
        // A stale cache would parse here, so these assertions cannot pass via lazy search repair.
        let probe = store.search_cached(None, CatalogLimits::default()).unwrap();
        assert_eq!(probe.stats.parsed, 0, "{args:?}");
        assert_eq!(probe.stats.rebuilds, 0, "{args:?}");
        assert_eq!(probe.stats.hits, store.list().unwrap().len(), "{args:?}");
        assert!(
            probe
                .report
                .matches
                .iter()
                .any(|item| item.id.name() == "changed" && item.version == "new-version")
        );
        assert!(
            probe
                .report
                .matches
                .iter()
                .any(|item| item.id.name() == "added")
        );
        assert!(
            !probe
                .report
                .matches
                .iter()
                .any(|item| item.id.name() == "removed")
        );
        if store.list().unwrap().len() == 2 {
            assert!(
                probe
                    .report
                    .matches
                    .iter()
                    .any(|item| item.version == "local-new-version")
            );
        }
        store.remove_search_cache("main").unwrap();
        let dirty = root.join("buckets/main/dirty");
        fs::write(&dirty, b"preserve local edit").unwrap();
        expire_bucket_sync(&root);
        let failed = cli(&root, &operands);
        assert!(!failed.status.success(), "{args:?}");
        assert!(
            !root.join("cache/search/main.idx").exists(),
            "failed refresh must not index stale sources"
        );
        fs::remove_file(dirty).unwrap();
        expire_bucket_sync(&root);
        success(cli(&root, &operands));
        let repaired = store.search_cached(None, CatalogLimits::default()).unwrap();
        assert_eq!(
            repaired.stats.parsed, 0,
            "missing index was not repaired by {args:?}"
        );
        assert_eq!(repaired.stats.hits, store.list().unwrap().len());
        fs::write(root.join("cache/search/main.idx"), b"corrupt index").unwrap();
        success(cli(&root, &operands));
        let repaired = store.search_cached(None, CatalogLimits::default()).unwrap();
        assert_eq!(
            repaired.stats.parsed, 0,
            "corrupt index was not repaired by {args:?}"
        );
        assert_eq!(repaired.stats.rebuilds, 0);
        assert_eq!(repaired.stats.hits, store.list().unwrap().len());
    }
}

/// All bucket-refresh entry points retain ordered plain output and independent failure counts.
#[test]
fn bucket_refresh_batches_share_plain_quiet_and_selected_behavior() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("upstream");
    let repo = Repository::init(&source).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    fs::create_dir(source.join("bucket")).unwrap();
    fs::write(source.join("bucket/app.json"), br#"{"version":"1"}"#).unwrap();
    commit(&repo);
    let store = BucketStore::new(&root);
    for name in ["first", "second", "third", "fourth", "fifth"] {
        store
            .add(
                name,
                BucketSource::Git {
                    repository: source.clone(),
                },
            )
            .unwrap();
    }
    store
        .add(
            "local",
            BucketSource::Local {
                path: source.clone(),
            },
        )
        .unwrap();
    fs::write(source.join("bucket/app.json"), br#"{"version":"2"}"#).unwrap();
    commit(&repo);
    expire_bucket_sync(&root);
    let args = ["bucket", "update"];
    let text = success(cli(&root, &args.iter().map(OsStr::new).collect::<Vec<_>>()));
    let names = text
        .lines()
        .map(|line| line.split_whitespace().nth(1).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["first", "second", "third", "fourth", "fifth"]);
    assert!(!text.contains('\u{1b}'));
    assert_eq!(
        success(cli(&root, &["update".as_ref()])),
        "No apps installed\n"
    );
    fs::write(root.join("buckets/second/dirty"), b"keep local edits").unwrap();
    expire_bucket_sync(&root);
    let output = cli(&root, &["update".as_ref(), "--quiet".as_ref()]);
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "No apps installed\n"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("second"));
    expire_bucket_sync(&root);
    let text = success(cli(
        &root,
        &["bucket".as_ref(), "update".as_ref(), "third".as_ref()],
    ));
    assert!(text.starts_with("Refreshed third at "), "{text}");
    assert_eq!(text.lines().count(), 1);
    InstallStore::initialize(&root).unwrap();
    expire_bucket_sync(&root);
    let output = cli(&root, &["update".as_ref(), "--all".as_ref()]);
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Everything is up to date (1 bucket failed)\n"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("second"));
    assert_eq!(
        fs::read(root.join("buckets/second/dirty")).unwrap(),
        b"keep local edits"
    );
}

/// Non-elevated global management mutations fail with admin guidance without creating the global root.
#[cfg(windows)]
#[test]
fn global_management_commands_require_elevation_and_leave_root_absent() {
    if dokan_core::process_is_elevated().unwrap_or(false) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let user_root = fixture.path().join("user");
    let global_root = fixture.path().join("global");
    InstallStore::initialize(&user_root).unwrap();
    for args in [
        vec!["update", "-g", "app"],
        vec!["cleanup", "-g", "app"],
        vec!["hold", "-g", "app"],
        vec!["unhold", "-g", "app"],
        vec![
            "shim",
            "-g",
            "add",
            "myalias",
            "C:\\Windows\\System32\\cmd.exe",
        ],
        vec!["shim", "-g", "rm", "myalias"],
        vec!["shim", "-g", "alter", "myalias", "--provider", "app"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(["--root", user_root.to_str().unwrap()])
            .args(&args)
            .env("DOKAN_GLOBAL_ROOT", &global_root)
            .env_remove("DOKAN_ROOT")
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("you need admin rights"),
            "{args:?}: {stderr}"
        );
        assert!(!global_root.exists(), "{args:?}");
    }

    let list_output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["--root", user_root.to_str().unwrap(), "shim", "-g", "list"])
        .env("DOKAN_GLOBAL_ROOT", &global_root)
        .env_remove("DOKAN_ROOT")
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert!(
        list_output.status.success(),
        "{}",
        String::from_utf8_lossy(&list_output.stderr)
    );
    assert!(!global_root.exists());
}

/// Non-elevated update --all warns and skips global apps while hints guide global-only commands.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_all_skips_global_apps_and_hints_guide_global_only_commands() {
    if dokan_core::process_is_elevated().unwrap_or(false) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let user_root = fixture.path().join("user");
    let global_root = fixture.path().join("global");
    let bucket_dir = fixture.path().join("bucket");
    fs::create_dir_all(&bucket_dir).unwrap();
    let payload = b"payload";
    let digest = hex::encode(sha2::Sha256::digest(payload));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tool.txt", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let router = axum::Router::new().fallback(|| async { b"payload".to_vec() });
        axum::serve(listener, router).await.unwrap();
    });
    let recipe_path = bucket_dir.join("gapp.json");
    fs::write(
        &recipe_path,
        serde_json::to_vec(&serde_json::json!({
            "version": "1.0",
            "url": url,
            "hash": digest
        }))
        .unwrap(),
    )
    .unwrap();
    InstallStore::initialize(&user_root).unwrap();
    let global_store = InstallStore::initialize(&global_root).unwrap();
    let key = format!(
        r"Software\dokan\Tests\CliGlobalMgmt\{}",
        fixture.path().file_name().unwrap().to_string_lossy()
    );
    let mut options = dokan_core::InstallOptions::new(dokan_core::Architecture::X64);
    options.scope = dokan_core::InstallScope::Global;
    options.environment_target = Some(dokan_core::EnvironmentTarget::at_key(key).unwrap());
    dokan_core::PortableInstaller::new(options)
        .unwrap()
        .install(
            &global_store,
            vec![recipe_path],
            &dokan_core::CancellationToken::new(),
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(["--root", user_root.to_str().unwrap()])
            .args(args)
            .env("DOKAN_GLOBAL_ROOT", &global_root)
            .env_remove("DOKAN_ROOT")
            .env_remove("RUST_LOG")
            .output()
            .unwrap()
    };

    let update_out = run(&["update", "--all"]);
    assert!(
        update_out.status.success(),
        "{}",
        String::from_utf8_lossy(&update_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&update_out.stderr)
            .contains("Skipping global apps. You need admin rights to update them."),
        "{}",
        String::from_utf8_lossy(&update_out.stderr)
    );

    for args in [
        vec!["cleanup", "gapp"],
        vec!["hold", "gapp"],
        vec!["unhold", "gapp"],
    ] {
        let out = run(&args);
        assert!(!out.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("'gapp' is installed globally. Try again with --global"),
            "{args:?}: {stderr}"
        );
    }

    let reset_out = run(&["reset", "gapp"]);
    assert!(!reset_out.status.success());
    assert!(
        String::from_utf8_lossy(&reset_out.stderr).contains("you need admin rights to reset"),
        "{}",
        String::from_utf8_lossy(&reset_out.stderr)
    );

    let bare_update = run(&["update"]);
    assert!(
        bare_update.status.success(),
        "{}",
        String::from_utf8_lossy(&bare_update.stderr)
    );
    server.abort();
}

/// Recently synced buckets skip Git refreshes until --force is supplied or the rest period expires.
#[test]
fn bucket_resync_rest_period_skips_fresh_buckets_until_force() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("upstream");
    let repo = Repository::init(&source).unwrap();
    fs::create_dir(source.join("bucket")).unwrap();
    fs::write(source.join("bucket/app.json"), br#"{"version":"1"}"#).unwrap();
    commit(&repo);
    InstallStore::initialize(&root).unwrap();
    let store = BucketStore::new(&root);
    store
        .add(
            "main",
            BucketSource::Git {
                repository: source.clone(),
            },
        )
        .unwrap();

    fs::write(source.join("bucket/app.json"), br#"{"version":"2"}"#).unwrap();
    commit(&repo);

    let fresh_all = success(cli(&root, &["bucket".as_ref(), "update".as_ref()]));
    assert_eq!(
        fresh_all,
        "All buckets synced recently (use --force to refresh).\n"
    );
    let fresh_named = success(cli(
        &root,
        &["bucket".as_ref(), "update".as_ref(), "main".as_ref()],
    ));
    assert_eq!(
        fresh_named,
        "Bucket 'main' was synced recently (use --force to refresh).\n"
    );
    let info_before: serde_json::Value = serde_json::from_str(&success(cli(
        &root,
        &["info".as_ref(), "app".as_ref(), "--json".as_ref()],
    )))
    .unwrap();
    assert_eq!(info_before["manifest"]["version"], "1");

    success(cli(&root, &["update".as_ref()]));
    let info_after_rest: serde_json::Value = serde_json::from_str(&success(cli(
        &root,
        &["info".as_ref(), "app".as_ref(), "--json".as_ref()],
    )))
    .unwrap();
    assert_eq!(info_after_rest["manifest"]["version"], "1");

    success(cli(&root, &["update".as_ref(), "--force".as_ref()]));
    let info_after_force: serde_json::Value = serde_json::from_str(&success(cli(
        &root,
        &["info".as_ref(), "app".as_ref(), "--json".as_ref()],
    )))
    .unwrap();
    assert_eq!(info_after_force["manifest"]["version"], "2");

    fs::write(source.join("bucket/app.json"), br#"{"version":"3"}"#).unwrap();
    commit(&repo);
    let forced_named = success(cli(
        &root,
        &[
            "bucket".as_ref(),
            "update".as_ref(),
            "main".as_ref(),
            "--force".as_ref(),
        ],
    ));
    assert!(
        forced_named.starts_with("Refreshed main at "),
        "{forced_named}"
    );
    let info_v3: serde_json::Value = serde_json::from_str(&success(cli(
        &root,
        &["info".as_ref(), "app".as_ref(), "--json".as_ref()],
    )))
    .unwrap();
    assert_eq!(info_v3["manifest"]["version"], "3");

    fs::write(source.join("bucket/app.json"), br#"{"version":"4"}"#).unwrap();
    commit(&repo);
    let forced_all = success(cli(
        &root,
        &["bucket".as_ref(), "update".as_ref(), "--force".as_ref()],
    ));
    assert!(forced_all.starts_with("Refreshed main at "), "{forced_all}");
    let info_v4: serde_json::Value = serde_json::from_str(&success(cli(
        &root,
        &["info".as_ref(), "app".as_ref(), "--json".as_ref()],
    )))
    .unwrap();
    assert_eq!(info_v4["manifest"]["version"], "4");
}

/// Verify CLI update --independent updates only the named app without touching dependencies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_update_independent_skips_dependency_updates() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(|| async { b"abc".as_slice() });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let local = fixture.path().join("local");
    fs::create_dir(&local).unwrap();
    recipe(&local, "dep", "1", &url, json!(null));
    recipe(&local, "app", "1", &url, json!("dep"));
    BucketStore::new(&root)
        .add(
            "main",
            BucketSource::Local {
                path: local.clone(),
            },
        )
        .unwrap();
    success(cli(&root, &["install".as_ref(), "app".as_ref()]));

    recipe(&local, "dep", "2", &url, json!(null));
    recipe(&local, "extra", "1", &url, json!(null));
    recipe(&local, "app", "2", &url, json!(["dep", "extra"]));
    let output = success(cli(
        &root,
        &["update".as_ref(), "app".as_ref(), "--independent".as_ref()],
    ));
    assert!(output.contains("Updated app 1 -> 2"), "{output}");
    let store = InstallStore::open(&root).unwrap();
    assert_eq!(store.find("app").unwrap().unwrap().record.version, "2");
    assert!(
        store
            .find("app")
            .unwrap()
            .unwrap()
            .record
            .dependencies
            .is_empty()
    );
    assert_eq!(store.find("dep").unwrap().unwrap().record.version, "1");
    assert!(store.find("extra").unwrap().is_none());
    server.abort();
}
