use std::{
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::json;
use sha2::Digest;

#[path = "support/output.rs"]
mod support_output;
#[path = "support/path.rs"]
mod support_path;
#[path = "support/table.rs"]
mod support_table;

use support_output::success;
use support_path::resolved;
use support_table::table_rows;

fn cli(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(args)
        // Child-only standard proxy inputs leave this test's environment unchanged.
        .env("NO_PROXY", "*")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("DOKAN_ROOT")
        .env_remove("DOKAN_GLOBAL_ROOT")
        .env_remove("ProgramData")
        .env_remove("LOCALAPPDATA")
        .env_remove("USERPROFILE")
        .env_remove("RUST_LOG")
        .env("TZ", "UTC")
        .output()
        .unwrap()
}

/// Redirect CLI profile destinations into an owned fixture and exercise supported recipe fields end to end.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_installs_cookie_notes_and_shortcut_recipes_and_removes_owned_shortcuts() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tool.exe", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        seen.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            request.headers().get("cookie").unwrap(),
            "token=fixture-token"
        );
        async { b"inert shortcut target" }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let roaming = fixture.path().join("roaming");
    let local = fixture.path().join("local");
    let manifest = source(
        fixture.path(),
        "common",
        json!({"version":"1", "url":url, "hash":hex::encode(sha2::Sha256::digest(b"inert shortcut target")), "cookie":{"token":"fixture-token"}, "shortcuts":[["tool.exe","Group/CLI Tool","--example"]], "notes":["installed=$app", "prefix=$dir", "", "last"]}),
    );
    let run = |action: &str, operand: &std::ffi::OsStr| {
        Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args([
                "--root".as_ref(),
                root.as_os_str(),
                action.as_ref(),
                operand,
            ])
            .env("APPDATA", &roaming)
            .env("LOCALAPPDATA", &local)
            .env("NO_PROXY", "*")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("RUST_LOG")
            .output()
            .unwrap()
    };
    let output = success(run("install", manifest.as_os_str()));
    assert!(output.contains("installed=common"), "{output}");
    assert!(
        output.contains("prefix=") && output.contains("\r\n\r\nlast"),
        "{output}"
    );
    let shortcut =
        roaming.join(r"Microsoft\Windows\Start Menu\Programs\dokan Apps\Group\CLI Tool.lnk");
    assert!(shortcut.is_file());
    assert!(
        !local.join("dokan/modules").exists(),
        "a shortcut-only recipe must not initialize module storage"
    );
    success(run("uninstall", "common".as_ref()));
    assert!(!shortcut.exists());
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    server.abort();
}

/// Standalone download checks, caches and reuses artifacts without installing a package.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_download_uses_checked_cache_and_force_refetches_without_installing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tool.zip", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = axum::Router::new().fallback(move |_request: axum::extract::Request| {
        seen.fetch_add(1, Ordering::SeqCst);
        async { b"download-only payload" }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let manifest = source(
        fixture.path(),
        "standalone",
        json!({
            "version":"1.0",
            "url":url,
            "hash":hex::encode(sha2::Sha256::digest(b"download-only payload")),
            "depends":["missing-dependency"],
            "pre_install":["throw 'must not run'"]
        }),
    );
    let run = |force: bool| {
        let mut args: Vec<&std::ffi::OsStr> =
            vec!["--root".as_ref(), root.as_os_str(), "download".as_ref()];
        if force {
            args.push("--force".as_ref());
        }
        args.extend([manifest.as_os_str(), "-n".as_ref()]);
        cli(&args)
    };

    let first = run(false);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(!root.join("apps/standalone").exists());
    assert!(!root.join("state/install").exists());

    let second = run(false);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let forced = run(true);
    assert!(
        forced.status.success(),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    server.abort();
}

/// Missing hashes remain explicitly unverified and are fetched on every invocation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_download_does_not_mislabel_unverified_artifacts_as_cached() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tool.exe", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = axum::Router::new().fallback(move |_request: axum::extract::Request| {
        seen.fetch_add(1, Ordering::SeqCst);
        async { b"unverified payload" }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let manifest = source(
        fixture.path(),
        "unverified",
        json!({"version":"1", "url":url}),
    );
    let run = || {
        cli(&[
            "--root".as_ref(),
            root.as_os_str(),
            "download".as_ref(),
            manifest.as_os_str(),
            "-u".as_ref(),
        ])
    };

    for _ in 0..2 {
        let output = run();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("(0 cached)"));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    let shown = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "cache".as_ref(),
        "show".as_ref(),
        "unverified".as_ref(),
    ]);
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.contains("Unverified downloads:"), "{shown}");
    assert!(shown.contains("MissingHash"), "{shown}");
    let removed = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "cache".as_ref(),
        "rm".as_ref(),
        "unverified".as_ref(),
    ]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(String::from_utf8_lossy(&removed.stdout).contains("1 unverified download"));
    server.abort();
}

/// A remote manifest is bounded-loaded, planned and downloaded without installation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_download_accepts_remote_manifest_urls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let manifest = serde_json::to_vec(&json!({
        "version":"1",
        "url":format!("http://{address}/payload.zip"),
        "hash":hex::encode(sha2::Sha256::digest(b"remote payload")),
    }))
    .unwrap();
    let app = axum::Router::new()
        .route(
            "/remote.json",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, "/manifest-final")],
                )
            }),
        )
        .route(
            "/manifest-final",
            axum::routing::get(move || {
                let manifest = manifest.clone();
                async move { manifest }
            }),
        )
        .route(
            "/payload.zip",
            axum::routing::get(|| async { b"remote payload" }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let remote_url = format!("http://{address}/remote.json");
    let output = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "download".as_ref(),
        remote_url.as_ref(),
        "-n".as_ref(),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("cache/artifacts").is_dir());
    assert!(!root.join("apps/remote").exists());
    assert!(!root.join("state/install").exists());
    server.abort();
}

/// A version-pinned bucket request reads the exact older Git manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_download_accepts_bucket_app_at_version() {
    use git2::{IndexAddOption, Repository, Signature};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = axum::Router::new().route(
        "/v1.zip",
        axum::routing::get(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            async { b"version one" }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("bucket-source");
    let repository = Repository::init(&source).unwrap();
    fs::create_dir_all(source.join("bucket")).unwrap();
    let manifest_path = source.join("bucket/app.json");
    let write_version = |version: &str, url: &str, hash: &str| {
        fs::write(
            &manifest_path,
            serde_json::to_vec(&json!({
                "version": version,
                "url": url,
                "hash": hash,
            }))
            .unwrap(),
        )
        .unwrap();
        let mut index = repository.index().unwrap();
        index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repository.find_tree(index.write_tree().unwrap()).unwrap();
        let parent = repository
            .head()
            .ok()
            .map(|head| head.peel_to_commit().unwrap());
        let parents: Vec<_> = parent.iter().collect();
        let signature = Signature::now("Dokan fixture", "fixture@example.invalid").unwrap();
        repository
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                "fixture",
                &tree,
                &parents,
            )
            .unwrap();
    };
    let url = format!("http://{address}/v1.zip");
    let hash = hex::encode(sha2::Sha256::digest(b"version one"));
    write_version("1.0", &url, &hash);
    write_version("2.0", "http://127.0.0.1:1/unused.zip", &hash);

    let root = fixture.path().join("root");
    let added = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "main".as_ref(),
        source.as_os_str(),
    ]);
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let downloaded = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "download".as_ref(),
        "main/app@1.0".as_ref(),
        "-n".as_ref(),
    ]);
    assert!(
        downloaded.status.success(),
        "{}",
        String::from_utf8_lossy(&downloaded.stderr)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(root.join("cache/artifacts").is_dir());
    server.abort();
}

fn source(parent: &Path, name: &str, doc: serde_json::Value) -> PathBuf {
    let path = parent.join(format!("{name}.json"));
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    path
}

/// Exercise active dependency wiring, reuse, duplicate roots, failure isolation and removal protection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_installs_dependency_graphs_reuses_existing_packages_and_protects_removal() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        seen.fetch_add(1, Ordering::SeqCst);
        let bad = request.uri().path() == "/bad.txt";
        async move {
            if bad {
                b"bad".as_slice()
            } else {
                b"abc".as_slice()
            }
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let bucket = fixture.path().join("recipes");
    fs::create_dir(&bucket).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(b"abc"));
    for (name, depends) in [
        ("shared", json!(null)),
        ("left", json!("shared")),
        ("right", json!("main/shared")),
        ("app", json!(["left", "right"])),
        ("addon", json!("shared")),
        ("bad", json!("shared")),
        ("good", json!(null)),
    ] {
        source(
            &bucket,
            name,
            json!({"version":"opaque-release", "url":format!("{url}/{name}.txt"), "hash":hash, "depends":depends}),
        );
    }
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "main".as_ref(),
        bucket.as_os_str(),
        "--local".as_ref(),
    ]));
    let output = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "app".as_ref(),
        "main/app".as_ref(),
    ]));
    for name in ["shared", "left", "right", "app"] {
        assert_eq!(
            output
                .matches(&format!("Installed {name} opaque-release"))
                .count(),
            1,
            "{output}"
        );
    }
    // Complete against the real installation without running a removal.
    let no_global = fixture.path().join("no-global");
    let complete = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(args)
            .env("DOKAN_ROOT", &root)
            .env("DOKAN_GLOBAL_ROOT", &no_global)
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        success(output)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        complete(&["__complete", "2", "uninstall", "LEFT", ""]),
        ["app", "right", "shared"]
    );
    assert_eq!(
        complete(&["__complete", "1", "install", ""]),
        ["addon", "bad", "good"]
    );
    assert_eq!(
        complete(&["__complete", "1", "install", "main/"]),
        ["main/addon", "main/bad", "main/good"]
    );
    assert_eq!(
        complete(&["__complete", "2", "install", "-g", ""]),
        ["addon", "app", "bad", "good", "left", "right", "shared"]
    );
    for cmd in ["info", "search"] {
        assert_eq!(
            complete(&["__complete", "1", cmd, ""]),
            ["addon", "app", "bad", "good", "left", "right", "shared"],
            "{cmd}"
        );
    }
    for cmd in ["list", "prefix", "cleanup", "reset"] {
        assert_eq!(
            complete(&["__complete", "1", cmd, ""]),
            ["app", "left", "right", "shared"],
            "{cmd}"
        );
    }
    for sub in ["show", "rm"] {
        assert_eq!(
            complete(&["__complete", "2", "cache", sub, ""]),
            ["app", "left", "right", "shared"],
            "cache {sub}"
        );
    }
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "hold".as_ref(),
        "left".as_ref(),
    ]));
    assert_eq!(
        complete(&["__complete", "1", "hold", ""]),
        ["app", "right", "shared"]
    );
    assert_eq!(
        complete(&["__complete", "1", "update", ""]),
        ["app", "right", "shared"]
    );
    assert_eq!(complete(&["__complete", "1", "unhold", ""]), ["left"]);
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "unhold".as_ref(),
        "left".as_ref(),
    ]));
    let demo_script = fixture.path().join("demo.bat");
    fs::write(&demo_script, "@echo off\r\n").unwrap();
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "shim".as_ref(),
        "add".as_ref(),
        "demo-alias".as_ref(),
        demo_script.as_os_str(),
    ]));
    assert_eq!(
        complete(&["__complete", "2", "shim", "info", "demo"]),
        ["demo-alias"]
    );
    assert_eq!(
        complete(&["__complete", "2", "shim", "list", "demo"]),
        ["demo-alias"]
    );
    assert_eq!(
        complete(&["__complete", "2", "shim", "rm", "demo"]),
        ["demo-alias"]
    );
    assert_eq!(
        complete(&["__complete", "1", "which", "demo"]),
        ["demo-alias"]
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "shim".as_ref(),
        "rm".as_ref(),
        "demo-alias".as_ref(),
    ]));
    let blocked = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "shared".as_ref(),
        "--purge".as_ref(),
    ]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("required by left, right"));
    let partial = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "bad".as_ref(),
        "good".as_ref(),
        "--no-cache".as_ref(),
    ]);
    assert!(!partial.status.success());
    assert!(String::from_utf8_lossy(&partial.stdout).contains("Installed good opaque-release"));
    assert!(!root.join("apps/bad/current").exists());
    let count = requests.load(Ordering::SeqCst);
    server.abort();
    let output = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "addon".as_ref(),
    ]));
    assert!(
        output.contains("shared opaque-release is already installed"),
        "{output}"
    );
    assert!(
        output.contains("Installed addon opaque-release"),
        "{output}"
    );
    assert!(!output.contains("Installed shared"), "{output}");
    assert_eq!(requests.load(Ordering::SeqCst), count);
    let existing = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "shared".as_ref(),
    ]);
    assert!(!existing.status.success());
    assert_eq!(
        String::from_utf8_lossy(&existing.stderr)
            .matches("already installed")
            .count(),
        1
    );
    let removed = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "shared".as_ref(),
        "good".as_ref(),
        "right".as_ref(),
        "left".as_ref(),
        "addon".as_ref(),
        "app".as_ref(),
        "SHARED".as_ref(),
    ]);
    assert!(!removed.status.success());
    assert_eq!(
        String::from_utf8_lossy(&removed.stderr)
            .matches("duplicate uninstall target")
            .count(),
        1
    );
    for name in ["app", "left", "right", "addon", "shared", "good"] {
        assert!(String::from_utf8_lossy(&removed.stdout).contains(&format!("Uninstalled {name}")));
        assert!(!root.join("apps").join(name).exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
/// Install beside bucket data and preserve it through removal and offline cache reuse.
async fn cli_install_list_prefix_uninstall_and_offline_reinstall_complete_the_portable_path() {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("release/tool.exe", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"inert payload").unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.zip", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&count);
    let app = axum::Router::new().fallback(move || {
        hits.fetch_add(1, Ordering::SeqCst);
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let manifest = source(
        fixture.path(),
        "portable",
        json!({"version":"1","url":url,"hash":hash,"extract_dir":"release"}),
    );
    let recipes = fixture.path().join("recipes");
    fs::create_dir(&recipes).unwrap();
    fs::copy(&manifest, recipes.join("portable.json")).unwrap();
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for file in ["dokan.exe", "dokan-shim.exe", "installed.json"] {
        fs::write(bin.join(file), file).unwrap();
    }
    let check_empty = || {
        for command in ["list", "status"] {
            assert_eq!(
                success(cli(&[
                    "--root".as_ref(),
                    root.as_os_str(),
                    command.as_ref()
                ])),
                "No apps installed\n"
            );
        }
    };
    check_empty();
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "local".as_ref(),
        recipes.as_os_str(),
        "--local".as_ref(),
    ]));
    let catalog = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "search".as_ref(),
        "portable".as_ref(),
        "--json".as_ref(),
    ]));
    assert!(catalog.contains("portable"));
    check_empty();
    assert!(!root.join("state/install").exists());
    assert!(!root.join("apps").exists());
    let installed = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "local/portable".as_ref(),
        "--arch".as_ref(),
        "64bit".as_ref(),
    ]));
    assert!(installed.contains("Installed portable 1"));
    let store = dokan_core::InstallStore::open(&root).unwrap();
    let package = store.find("portable").unwrap().unwrap();
    assert!(package.record.updated_at.is_some());
    let summary = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "info".as_ref(),
        "local/portable".as_ref(),
    ]));
    assert!(summary.contains("Installed"), "{summary}");
    assert!(summary.contains("1 (64bit)"), "{summary}");
    assert!(!summary.contains("Update to"), "{summary}");
    let verbose = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "info".as_ref(),
        "local/portable".as_ref(),
        "-v".as_ref(),
    ]));
    assert!(verbose.contains("Cached downloads"), "{verbose}");
    assert!(verbose.contains("Install path"), "{verbose}");
    let recipe_path = recipes.join("portable.json");
    let recipe_bytes = fs::read(&recipe_path).unwrap();
    let newer = String::from_utf8(recipe_bytes.clone())
        .unwrap()
        .replace("\"version\":\"1\"", "\"version\":\"2\"");
    fs::write(&recipe_path, newer).unwrap();
    let summary = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "info".as_ref(),
        "local/portable".as_ref(),
    ]));
    assert!(summary.contains("Update to 2 available"), "{summary}");
    fs::write(&recipe_path, recipe_bytes).unwrap();
    let record_path = package.payload.parent().unwrap().join("install.json");
    let mut record = serde_json::to_value(&package.record).unwrap();
    // A known recorded date must win over payload filesystem timestamps.
    record["updated_at"] = json!("2000-01-02T03:04:05Z");
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let listing = success(cli(&["list".as_ref(), "--root".as_ref(), root.as_os_str()]));
    assert_eq!(
        table_rows(&listing),
        [
            vec!["Name", "Version", "Source", "Updated", "Info"],
            vec!["portable", "1", "local", "2000-01-02 03:04", ""],
        ]
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "hold".as_ref(),
        "portable".as_ref(),
    ]));
    let listing = success(cli(&["list".as_ref(), "--root".as_ref(), root.as_os_str()]));
    assert_eq!(table_rows(&listing)[1][4], "Held package");
    let exported: serde_json::Value = serde_json::from_str(&success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "export".as_ref(),
    ])))
    .unwrap();
    assert_eq!(exported["apps"][0]["Info"], "Held package");
    let scoopfile = fixture.path().join("held-scoopfile.json");
    fs::write(&scoopfile, serde_json::to_vec(&exported).unwrap()).unwrap();
    let import_held = || {
        let output = cli(&[
            "--root".as_ref(),
            root.as_os_str(),
            "import".as_ref(),
            scoopfile.as_os_str(),
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("does not restore holds"), "{stderr}");
        success(output);
        assert!(store.find("portable").unwrap().unwrap().record.held);
    };
    store.set_held("portable", false).unwrap();
    import_held();
    assert_eq!(
        table_rows(&success(cli(&[
            "list".as_ref(),
            "--root".as_ref(),
            root.as_os_str()
        ])))[1][4],
        "Held package"
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "unhold".as_ref(),
        "portable".as_ref(),
    ]));
    record.as_object_mut().unwrap().remove("updated_at");
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let listing = success(cli(&["list".as_ref(), "--root".as_ref(), root.as_os_str()]));
    assert_eq!(
        table_rows(&listing),
        [
            vec!["Name", "Version", "Source", "Updated", "Info"],
            vec!["portable", "1", "local", "-", ""],
        ]
    );
    assert_eq!(
        success(cli(&[
            "--root".as_ref(),
            root.as_os_str(),
            "list".as_ref(),
            "nonmatching".as_ref()
        ])),
        "No matching apps installed\n"
    );
    let prefix = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "prefix".as_ref(),
        "portable".as_ref(),
    ]));
    let prefix = PathBuf::from(prefix.trim());
    assert_eq!(
        resolved(&prefix),
        resolved(&root.join("apps/portable/current"))
    );
    assert!(!prefix.as_os_str().to_string_lossy().starts_with(r"\\?\"));
    assert!(!root.join(".dokan-root").exists());
    assert!(!root.join("apps/apps").exists());
    assert_eq!(fs::read(prefix.join("tool.exe")).unwrap(), b"inert payload");
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "portable".as_ref(),
        "--purge".as_ref(),
    ]));
    assert!(!prefix.exists());
    server.abort();
    let _ = server.await;
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "local/portable".as_ref(),
    ]));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "portable".as_ref(),
    ]));
    import_held();
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "portable".as_ref(),
    ]));
    check_empty();
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "cleanup".as_ref(),
        "--all".as_ref(),
        "--cache".as_ref(),
    ]));
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "cache".as_ref(),
        "rm".as_ref(),
        "--all".as_ref(),
    ]));
    if let Some(store) = dokan_core::InstallStore::open_if_initialized(&root).unwrap() {
        store.recover().unwrap();
    }
    dokan_core::BucketStore::new(&root).recover().unwrap();
    let mut bin_entries: Vec<_> = fs::read_dir(&bin)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    bin_entries.sort();
    assert_eq!(
        bin_entries,
        ["dokan-shim.exe", "dokan.exe", "installed.json"]
    );
    for file in ["dokan.exe", "dokan-shim.exe", "installed.json"] {
        assert_eq!(fs::read(bin.join(file)).unwrap(), file.as_bytes());
    }
    assert!(
        success(cli(&[
            "--root".as_ref(),
            root.as_os_str(),
            "bucket".as_ref(),
            "list".as_ref()
        ]))
        .contains("local")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_reports_partial_failure_and_preserves_independent_installations() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/a.txt", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(|| async { b"abc" }))
            .await
            .unwrap()
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let bad = source(
        fixture.path(),
        "bad",
        json!({"version":"1","url":url,"hash":"0".repeat(64)}),
    );
    let good = source(fixture.path(), "good", json!({"version":"1","url":url}));
    let output = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        bad.as_os_str(),
        good.as_os_str(),
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Installed good"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unverified"));
    let listing = success(cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()]));
    let rows = table_rows(&listing);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], ["Name", "Version", "Source", "Updated", "Info"]);
    let cells = &rows[1];
    assert_eq!(cells.len(), 5);
    assert_eq!(&cells[..3], ["good", "1", "local"]);
    assert_eq!(cells[3].len(), 16);
    assert!(
        cells[3]
            .as_bytes()
            .iter()
            .enumerate()
            .all(|(i, b)| match i {
                4 | 7 => *b == b'-',
                10 => *b == b' ',
                13 => *b == b':',
                _ => b.is_ascii_digit(),
            })
    );
    let output = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "missing".as_ref(),
        "good".as_ref(),
    ]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Uninstalled good"));
    assert_eq!(
        success(cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()])),
        "No apps installed\n"
    );
    server.abort();
}

/// Report requested names and exact blockers without transfer or repeated failure summaries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_reports_recipe_blockers_by_operand_and_keeps_manifest_paths_in_debug_logs() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/bat.zip?private-token",
        listener.local_addr().unwrap()
    );
    let requests = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&requests);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(move || {
                hits.fetch_add(1, Ordering::SeqCst);
                async { "must not download" }
            }),
        )
        .await
        .unwrap()
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let recipes = fixture.path().join("private recipes");
    fs::create_dir(&recipes).unwrap();
    let manifest = source(
        &recipes,
        "bat",
        json!({
            "version":"1", "url":url, "bin":"bat.exe", "custom_required_action":true,
            "post_install":"throw 'private-hook'", "shortcuts":[["tool.exe", "Tool"]], "persist":["config", "themes"],
            "env_set":{"BAT_CONFIG_DIR":"$dir"}
        }),
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "main".as_ref(),
        recipes.as_os_str(),
        "--local".as_ref(),
    ]));
    for label in ["bat", "main/bat"] {
        let output = cli(&[
            "--root".as_ref(),
            root.as_os_str(),
            "install".as_ref(),
            label.as_ref(),
        ]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim(),
            format!("{label}: unsupported features: custom_required_action")
        );
    }
    let output = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "bat".as_ref(),
        "main/bat".as_ref(),
    ]);
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "bat: unsupported features: custom_required_action",
            "main/bat: unsupported features: custom_required_action",
        ]
    );
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args([
            "--root".as_ref(),
            root.as_os_str(),
            "install".as_ref(),
            "bat".as_ref(),
        ])
        .env("RUST_LOG", "debug")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let logs = String::from_utf8(output.stderr).unwrap();
    assert!(
        logs.contains(&format!("manifest={}", resolved(&manifest))),
        "{logs}"
    );
    assert!(logs.contains("Installation finished"), "{logs}");
    assert!(
        logs.contains("succeeded=0") && logs.contains("failed=1"),
        "{logs}"
    );
    for absent in [
        "Starting downloads",
        "Installation complete",
        "package operations failed",
        "private-token",
        "private-hook",
    ] {
        assert!(!logs.contains(absent), "{absent}: {logs}");
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(
        success(cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()])),
        "No apps installed\n"
    );
    server.abort();
}

#[test]
fn missing_roots_unsupported_options_and_help_do_not_initialize_state() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let output = cli(&["install".as_ref(), "unused.json".as_ref()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--root"));
    let output = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "unused.json".as_ref(),
        "--independent".as_ref(),
    ]);
    assert!(!output.status.success());
    assert!(!root.exists());
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "--help".as_ref(),
    ]));
    success(cli(&["--version".as_ref()]));
    let help = success(cli(&["install".as_ref(), "--help".as_ref()]));
    assert!(help.contains("PowerShell hooks"), "{help}");
    assert!(help.contains("native and script shims"), "{help}");
    assert!(help.contains("installer and uninstaller files"), "{help}");
    assert!(help.contains("--powershell"), "{help}");
    assert!(help.contains("Install globally"), "{help}");
    assert!(!help.contains("Install globally (pending)"), "{help}");
    assert!(
        help.contains("Skip automatic dependency installation"),
        "{help}"
    );
    assert!(
        !help.contains("Skip automatic dependency installation (pending)"),
        "{help}"
    );
    assert!(
        !help.contains("Hooks, shims and other integration remain unsupported"),
        "{help}"
    );
    assert!(!root.exists());
    let output = cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "No apps installed\n"
    );
    assert!(!root.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_hash_skip_and_no_cache_flags_have_observable_effects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/a.txt", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(|| async { b"abc" }))
            .await
            .unwrap()
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let manifest = source(
        fixture.path(),
        "skipped",
        json!({"version":"1","url":url,"hash":"invalid"}),
    );
    let output = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        manifest.as_os_str(),
        "--skip-hash-check".as_ref(),
        "--no-cache".as_ref(),
        "--no-update-scoop".as_ref(),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("explicitly skipped"));
    let prefix = PathBuf::from(
        success(cli(&[
            "--root".as_ref(),
            root.as_os_str(),
            "prefix".as_ref(),
            "skipped".as_ref(),
        ]))
        .trim(),
    );
    assert!(prefix.is_dir());
    let install_root = prefix.parent().unwrap().parent().unwrap().parent().unwrap();
    assert!(!install_root.join("cache/artifacts").exists());
    // A closed success-output pipe must not turn partial removal failure into
    // exit status zero. All authorized removals still finish first.
    let mut child = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args([
            "--root".as_ref(),
            root.as_os_str(),
            "uninstall".as_ref(),
            "missing".as_ref(),
            "skipped".as_ref(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(!prefix.parent().unwrap().exists());
    server.abort();
}

/// Run a bucket hook through the CLI, preserve its saved file and honor explicit purge.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_connects_bucket_pre_install_persistence_and_purge() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/data.txt", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { "defaults" }),
        )
        .await
        .unwrap()
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let bucket = fixture.path().join("recipes");
    fs::create_dir(&bucket).unwrap();
    source(
        &bucket,
        "scripted",
        json!({"version":"1", "url":url, "hash":hex::encode(sha2::Sha256::digest(b"defaults")), "post_install":"Write-Output 'post install ran'",
            "pre_uninstall":"Write-Output 'pre uninstall ran'",
            "uninstaller":{"script":"Write-Output 'uninstaller ran'"},
            "post_uninstall":["if (Test-Path $dir) { throw 'payload still present' }", "Write-Output 'post uninstall ran'"],
            "pre_install":[
            "if ($bucket -ne 'local' -or $null -ne $url -or $cmd -ne 'install') { throw 'incorrect source context' }",
            "$DokanPersistInput = @{ persist = 'config' }; persist_data $DokanPersistInput $original_dir $persist_dir",
            "if (!(Test-Path \"$persist_dir\\config\")) { [IO.File]::WriteAllText(\"$dir\\config\", 'created before persistence') }",
            "Write-Host 'fixture hook ran'"
        ]}),
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "local".as_ref(),
        bucket.as_os_str(),
        "--local".as_ref(),
    ]));
    let output = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "local/scripted".as_ref(),
    ]));
    assert!(output.contains("fixture hook ran"), "{output}");
    assert!(output.contains("post install ran"), "{output}");
    assert!(output.contains("Installed scripted 1"), "{output}");
    assert_eq!(
        fs::read(root.join("persist/scripted/config")).unwrap(),
        b"created before persistence"
    );
    fs::write(root.join("apps/scripted/current/config"), b"user edit").unwrap();
    let removed = success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "scripted".as_ref(),
    ]));
    for message in ["pre uninstall ran", "uninstaller ran", "post uninstall ran"] {
        assert!(removed.contains(message), "{removed}");
    }
    assert_eq!(
        fs::read(root.join("persist/scripted/config")).unwrap(),
        b"user edit"
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "local/scripted".as_ref(),
    ]));
    assert_eq!(
        fs::read(root.join("apps/scripted/current/config")).unwrap(),
        b"user edit"
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "uninstall".as_ref(),
        "scripted".as_ref(),
        "--purge".as_ref(),
    ]));
    assert!(!root.join("persist/scripted").exists());
    assert!(!root.join(".dokan-root").exists());
    server.abort();
}

/// Non-elevated global install and uninstall fail before creating the global root.
#[cfg(windows)]
#[test]
fn global_install_and_uninstall_require_elevation_and_leave_root_absent() {
    if dokan_core::process_is_elevated().unwrap_or(false) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let user_root = fixture.path().join("user");
    let global_root = fixture.path().join("global");
    for command in ["install", "uninstall"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args([
                "--root",
                user_root.to_str().unwrap(),
                command,
                "-g",
                "sample",
            ])
            .env("DOKAN_GLOBAL_ROOT", &global_root)
            .env_remove("DOKAN_ROOT")
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{command}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("you need admin rights"),
            "{command}: {stderr}"
        );
        assert!(!global_root.exists(), "{command}");
        assert!(!user_root.exists(), "{command}");
    }
}

/// Uninstalling a global-only package without --global hints to retry with --global.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uninstall_without_global_suggests_global_flag_for_global_only_app() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tool.txt", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let router = axum::Router::new().fallback(|| async { b"payload".to_vec() });
        axum::serve(listener, router).await.unwrap();
    });
    let fixture = tempfile::tempdir().unwrap();
    let user_root = fixture.path().join("user");
    let global_root = fixture.path().join("global");
    fs::create_dir_all(user_root.join("bin")).unwrap();
    let store = dokan_core::InstallStore::initialize(&global_root).unwrap();
    let recipe_path = fixture.path().join("global-only.json");
    let digest = hex::encode(sha2::Sha256::digest(b"payload"));
    fs::write(
        &recipe_path,
        serde_json::to_vec(&json!({
            "version": "1.0",
            "url": url,
            "hash": digest
        }))
        .unwrap(),
    )
    .unwrap();
    let key = format!(
        r"Software\dokan\Tests\CliGlobalHint\{}",
        fixture.path().file_name().unwrap().to_string_lossy()
    );
    let mut options = dokan_core::InstallOptions::new(dokan_core::Architecture::X64);
    options.scope = dokan_core::InstallScope::Global;
    options.environment_target = Some(dokan_core::EnvironmentTarget::at_key(key.clone()).unwrap());
    dokan_core::PortableInstaller::new(options)
        .unwrap()
        .install(
            &store,
            vec![recipe_path],
            &dokan_core::CancellationToken::new(),
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();

    let suggestions = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["__complete", "2", "uninstall", "-g", "GLO"])
        .env("DOKAN_GLOBAL_ROOT", &global_root)
        .env("DOKAN_ROOT", &user_root)
        .output()
        .unwrap();
    assert_eq!(success(suggestions).trim(), "global-only");
    let listed = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("list")
        .env("DOKAN_GLOBAL_ROOT", &global_root)
        .env("DOKAN_ROOT", &user_root)
        .output()
        .unwrap();
    assert!(success(listed).contains("global-only"));
    assert_eq!(fs::read_dir(&user_root).unwrap().count(), 1);
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args([
            "--root",
            user_root.to_str().unwrap(),
            "uninstall",
            "global-only",
        ])
        .env("DOKAN_GLOBAL_ROOT", &global_root)
        .env_remove("DOKAN_ROOT")
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("'global-only' is installed globally. Try again with --global"),
        "{stderr}"
    );
    server.abort();
}

/// Verify CLI install --independent and -i skip declared dependencies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_install_independent_skips_dependencies() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(|| async { b"abc".as_slice() });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let bucket = fixture.path().join("recipes");
    fs::create_dir(&bucket).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(b"abc"));
    source(
        &bucket,
        "dep",
        json!({"version":"1","url":format!("{url}/dep.txt"),"hash":hash}),
    );
    source(
        &bucket,
        "first",
        json!({"version":"1","url":format!("{url}/first.txt"),"hash":hash,"depends":"dep"}),
    );
    source(
        &bucket,
        "second",
        json!({"version":"1","url":format!("{url}/second.txt"),"hash":hash,"depends":"missing"}),
    );
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "main".as_ref(),
        bucket.as_os_str(),
        "--local".as_ref(),
    ]));
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "first".as_ref(),
        "--independent".as_ref(),
    ]));
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "second".as_ref(),
        "-i".as_ref(),
    ]));
    let store = dokan_core::InstallStore::open(&root).unwrap();
    assert!(store.find("dep").unwrap().is_none());
    let first = store.find("first").unwrap().unwrap();
    let second = store.find("second").unwrap().unwrap();
    assert!(first.record.dependencies.is_empty());
    assert!(second.record.dependencies.is_empty());
    server.abort();
}

/// Verify CLI installs historical APP@VERSION fresh and replaces non-retained versions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_installs_historical_version_and_replaces_non_retained_version() {
    use git2::{IndexAddOption, Repository, Signature};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(|request: axum::extract::Request| async move {
        if request.uri().path() == "/v1.txt" {
            b"version-one".as_slice()
        } else {
            b"version-two".as_slice()
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("source");
    let repository = Repository::init(&source).unwrap();
    fs::create_dir_all(source.join("bucket")).unwrap();
    let write_version = |version: &str, path: &str, body: &[u8]| {
        fs::write(
            source.join("bucket/app.json"),
            serde_json::to_vec(&json!({
                "version": version,
                "url": format!("http://{address}/{path}"),
                "hash": hex::encode(sha2::Sha256::digest(body)),
            }))
            .unwrap(),
        )
        .unwrap();
        let mut index = repository.index().unwrap();
        index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repository.find_tree(index.write_tree().unwrap()).unwrap();
        let parent = repository
            .head()
            .ok()
            .map(|head| head.peel_to_commit().unwrap());
        let parents: Vec<_> = parent.iter().collect();
        let sig = Signature::now("Dokan fixture", "fixture@example.invalid").unwrap();
        repository
            .commit(Some("HEAD"), &sig, &sig, version, &tree, &parents)
            .unwrap();
    };
    write_version("1.0", "v1.txt", b"version-one");
    write_version("2.0", "v2.txt", b"version-two");

    // Empty version fails without creating a fresh root.
    let bad = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "app@".as_ref(),
    ]);
    assert!(!bad.status.success());
    assert!(!root.exists());

    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "main".as_ref(),
        source.as_os_str(),
    ]));
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "main/app@1.0".as_ref(),
    ]));
    assert!(success(cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()])).contains("1.0"));

    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "update".as_ref(),
        "app".as_ref(),
    ]));
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "cleanup".as_ref(),
        "app".as_ref(),
    ]));
    let missing_retained = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "reset".as_ref(),
        "app@1.0".as_ref(),
    ]);
    assert!(!missing_retained.status.success());

    // Installing non-retained 1.0 replaces active 2.0 and retains 2.0.
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "app@1.0".as_ref(),
    ]));
    assert!(success(cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()])).contains("1.0"));
    success(cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "reset".as_ref(),
        "app@2.0".as_ref(),
    ]));
    assert!(success(cli(&["--root".as_ref(), root.as_os_str(), "list".as_ref()])).contains("2.0"));

    // Re-installing active 2.0 fails cleanly.
    let same = cli(&[
        "--root".as_ref(),
        root.as_os_str(),
        "install".as_ref(),
        "app@2.0".as_ref(),
    ]);
    assert!(!same.status.success());

    let imported_root = fixture.path().join("imported-root");
    success(cli(&[
        "--root".as_ref(),
        imported_root.as_os_str(),
        "bucket".as_ref(),
        "add".as_ref(),
        "main".as_ref(),
        source.as_os_str(),
    ]));
    let scoopfile = fixture.path().join("historical-scoopfile.json");
    fs::write(
        &scoopfile,
        serde_json::to_vec(&json!({
            "buckets": [{
                "Name": "main",
                "Source": source.to_string_lossy(),
            }],
            "apps": [{
                "Name": "app",
                "Version": "1.0",
                "Source": "<auto-generated>",
                "Updated": "",
                "Info": "Pinned, Held package",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let import = || {
        success(cli(&[
            "--root".as_ref(),
            imported_root.as_os_str(),
            "import".as_ref(),
            scoopfile.as_os_str(),
        ]));
        let store = dokan_core::InstallStore::open(&imported_root).unwrap();
        let package = store.find("app").unwrap().unwrap();
        assert_eq!(package.record.version, "1.0");
        assert!(package.record.held);
        assert_eq!(
            fs::read(package.payload.join("v1.txt")).unwrap(),
            b"version-one"
        );
    };
    import();
    import();
    server.abort();
}
