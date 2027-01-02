use std::{
    ffi::OsStr,
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};

use git2::{IndexAddOption, Repository, RepositoryInitOptions, Signature};
use serde_json::Value;
use tempfile::TempDir;

#[path = "support/bucket_sync.rs"]
mod support_bucket_sync;
#[path = "support/output.rs"]
mod support_output;
#[path = "support/path.rs"]
mod support_path;
#[path = "support/table.rs"]
mod support_table;

use support_bucket_sync::expire_bucket_sync;
use support_output::success;
use support_path::resolved;
use support_table::table_rows;

fn run(root: &Path, args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .args(args)
        // Native bucket operations must work without Git installed/on PATH.
        .env("PATH", "")
        .env("DOKAN_GLOBAL_ROOT", root.with_file_name(".dokan-no-global"))
        .env_remove("RUST_LOG")
        .env("TZ", "UTC")
        .output()
        .unwrap()
}

fn cli(root: &Path, args: &[&str]) -> Output {
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    run(root, &args)
}

fn closed_stdout(root: &Path, args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("PATH", "")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child.wait_with_output().unwrap()
}

/// Keep Windows paths readable in text/errors without rewriting stored or recipe data.
#[cfg(windows)]
#[test]
fn windows_paths_are_readable_without_changing_recipe_or_machine_paths() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("bucket 日本語");
    fs::create_dir(&source).unwrap();
    let manifest = source.join("tool.json");
    let literal = r"\\?\C:\keep\literal";
    fs::write(
        &manifest,
        serde_json::to_vec(&serde_json::json!({
            "version":"1", "url":"http://127.0.0.1:1/tool.exe",
            "post_install":"throw 'not executed'", "literal":literal
        }))
        .unwrap(),
    )
    .unwrap();
    let added = success(run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            source.as_os_str(),
            "--local".as_ref(),
        ],
    ));
    assert!(added.contains(&resolved(&source)), "{added}");
    assert!(!added.contains(r"\\?\"));
    let info = success(cli(&root, &["info", "local/tool"]));
    assert!(info.contains("Name"), "{info}");
    assert!(info.contains("Source"), "{info}");
    assert!(info.contains("local"), "{info}");
    assert!(!info.contains(&resolved(&manifest)), "{info}");
    assert!(!info.contains(r"\\?\"));
    let verbose = success(cli(&root, &["info", "local/tool", "--verbose"]));
    assert!(verbose.contains(&resolved(&manifest)), "{verbose}");
    let machine: Value =
        serde_json::from_str(&success(cli(&root, &["info", "local/tool", "--json"]))).unwrap();
    assert_eq!(
        machine["source"]["path"],
        manifest.canonicalize().unwrap().to_str().unwrap()
    );
    let cat: Value = serde_json::from_str(&success(cli(&root, &["cat", "local/tool"]))).unwrap();
    assert_eq!(cat["literal"], literal);
    let installed = cli(&root, &["install", "local/tool"]);
    assert!(!installed.status.success());
    let error = String::from_utf8(installed.stderr).unwrap();
    assert!(
        error.contains("local/tool: unsupported features: literal"),
        "{error}"
    );
    assert!(!error.contains(&manifest.display().to_string()), "{error}");
    assert!(!error.contains(r"\\?\"));
    let missing = source.canonicalize().unwrap().join("missing.json");
    let rejected = run(&root, &["install".as_ref(), missing.as_os_str()]);
    assert!(!rejected.status.success());
    let error = String::from_utf8(rejected.stderr).unwrap();
    assert!(error.contains("missing.json"), "{error}");
    assert!(
        error.starts_with(&format!("{}:", missing.display())),
        "{error}"
    );
}

fn commit(repo: &Repository, version: &str) {
    let root = repo.workdir().unwrap();
    fs::create_dir_all(root.join("bucket/r")).unwrap();
    fs::write(root.join("bucket/r/ripgrep.json"), format!(r#"{{"version":"{version}","description":"Fast text search","homepage":"https://example.invalid","license":"MIT","depends":["regex"],"bin":[["rg.exe","find-text","--config \"$persist_dir\\config.toml\""]],"env_set":{{"RG_CONFIG":"$dir\\config.toml"}},"suggest":{{"extras":["less"]}},"post_install":"throw 'not executed'","extension":{{"literal":"$version"}}}}"#)).unwrap();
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
    .unwrap();
}

#[test]
fn native_bucket_to_search_info_cat_refresh_and_remove_workflow() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let source = fixture.path().join("upstream repo");
    let repo = Repository::init_opts(
        &source,
        RepositoryInitOptions::new().initial_head("trunk").unwrap(),
    )
    .unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    commit(&repo, "1");
    success(run(
        &root,
        &[
            OsStr::new("bucket"),
            OsStr::new("add"),
            OsStr::new("main"),
            source.as_os_str(),
        ],
    ));
    let listing = success(cli(&root, &["bucket", "list"]));
    let stamp = dokan_core::Timestamp::from_second(
        repo.head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .time()
            .seconds(),
    )
    .unwrap()
    .format_offset_minute(0);
    let rows = table_rows(&listing);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], ["Name", "Source", "Manifests", "Updated"]);
    assert_eq!(rows[1].len(), 4);
    assert_eq!(rows[1][0], "main");
    assert_eq!(rows[1][3], stamp);
    assert_eq!(rows[1][2], "1");
    assert!(root.join("cache/search/main.idx").is_file());
    let result: Value =
        serde_json::from_str(&success(cli(&root, &["search", "^rg$", "--json"]))).unwrap();
    assert_eq!(result["matches"][0]["id"]["bucket"], "main");
    assert_eq!(result["matches"][0]["id"]["name"], "ripgrep");
    assert_eq!(result["errors"], serde_json::json!([]));
    let text = success(cli(&root, &["search", "^rg$"]));
    assert!(text.contains("main/ripgrep 1"), "{text}");
    assert!(text.contains("(rg.exe)"), "{text}");
    assert!(!text.contains("(Installed)"), "{text}");
    let info: Value =
        serde_json::from_str(&success(cli(&root, &["info", "main/ripgrep", "--json"]))).unwrap();
    assert_eq!(info["source"]["bucket"], "main");
    assert_eq!(info["manifest"]["version"], "1");
    assert_eq!(info["manifest"]["schema_version"], 1);
    assert_eq!(
        info["manifest"]["installation"]["default"]["binaries"][0]["arguments"],
        "--config \"$persist_dir\\config.toml\""
    );
    let summary = success(cli(&root, &["info", "main/ripgrep"]));
    for field in [
        "Name",
        "Description",
        "Version",
        "Source",
        "Website",
        "License",
        "Binaries",
        "Environment",
        "Dependencies",
        "Suggestions",
        "Script hooks",
    ] {
        assert!(summary.contains(field), "missing {field}: {summary}");
    }
    assert!(summary.contains("find-text.exe"), "{summary}");
    assert!(
        summary.contains("RG_CONFIG = <root>\\config.toml"),
        "{summary}"
    );
    assert!(summary.contains("less"), "{summary}");
    assert!(
        !summary.contains(&resolved(&source.join("bucket/r/ripgrep.json"))),
        "{summary}"
    );
    let verbose = success(cli(&root, &["info", "ripgrep", "-v"]));
    assert!(
        verbose.contains("License") && verbose.contains("MIT"),
        "{verbose}"
    );
    assert!(verbose.contains("Manifest"));
    assert!(
        verbose.contains("Script hooks") && verbose.contains("post_install"),
        "{verbose}"
    );
    assert!(
        verbose.contains(&format!("{}\\apps\\ripgrep\\current", root.display())),
        "{verbose}"
    );
    assert!(!verbose.contains("throw 'not executed'"));
    let recipe: Value =
        serde_json::from_str(&success(cli(&root, &["cat", "main/ripgrep"]))).unwrap();
    assert_eq!(recipe["extension"]["literal"], "$version");
    assert_eq!(recipe["post_install"], "throw 'not executed'");
    assert_eq!(
        recipe["bin"][0][2],
        "--config \"$persist_dir\\config.toml\""
    );
    commit(&repo, "2");
    expire_bucket_sync(&root);
    success(cli(&root, &["update"]));
    let updated: Value =
        serde_json::from_str(&success(cli(&root, &["info", "ripgrep", "--json"]))).unwrap();
    assert_eq!(updated["manifest"]["version"], "2");
    let search: Value =
        serde_json::from_str(&success(cli(&root, &["search", "ripgrep", "--json"]))).unwrap();
    assert_eq!(search["matches"][0]["version"], "2");
    success(cli(&root, &["bucket", "update", "main"]));
    assert!(!cli(&root, &["update", "ripgrep"]).status.success());
    success(cli(&root, &["bucket", "rm", "main"]));
    assert!(source.join("bucket/r/ripgrep.json").exists());
    assert!(!root.join("buckets/main").exists());
    assert!(!root.join("cache/search/main.idx").exists());
    assert!(!cli(&root, &["info", "ripgrep"]).status.success());
}

/// Exercise saved refresh policy across both command paths using a local Git remote.
#[test]
fn bucket_interval_and_force_control_when_new_commits_become_visible() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let source = fixture.path().join("upstream");
    let repo = Repository::init_opts(
        &source,
        RepositoryInitOptions::new().initial_head("trunk").unwrap(),
    )
    .unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    commit(&repo, "1");
    success(run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "main".as_ref(),
            source.as_os_str(),
        ],
    ));
    let version = || {
        let info: Value =
            serde_json::from_str(&success(cli(&root, &["info", "ripgrep", "--json"]))).unwrap();
        info["manifest"]["version"].clone()
    };
    success(cli(&root, &["config", "bucket_update_interval", "10080"]));
    success(cli(&root, &["update", "--force"]));
    commit(&repo, "2");
    success(cli(&root, &["bucket", "update", "main"]));
    assert_eq!(version(), "1");
    success(cli(&root, &["update", "--force"]));
    assert_eq!(version(), "2");
    commit(&repo, "3");
    success(cli(&root, &["config", "bucket_update_interval", "0"]));
    success(cli(&root, &["update"]));
    assert_eq!(version(), "3");
}

#[test]
fn depends_resolves_transitive_packages_in_install_order_and_home_reports_missing_url() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let source = fixture.path().join("bucket");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("app.json"),
        r#"{"version":"1","depends":["beta"]}"#,
    )
    .unwrap();
    fs::write(
        source.join("beta.json"),
        r#"{"version":"1","depends":["gamma"]}"#,
    )
    .unwrap();
    fs::write(source.join("gamma.json"), r#"{"version":"1"}"#).unwrap();
    success(run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            source.as_os_str(),
            "--local".as_ref(),
        ],
    ));

    let dependencies = success(cli(&root, &["depends", "local/app"]));
    let rows = table_rows(&dependencies);
    assert_eq!(rows[0], ["Source", "Name"]);
    assert_eq!(rows[1], ["local", "gamma"]);
    assert_eq!(rows[2], ["local", "beta"]);
    let architecture_dependencies =
        success(cli(&root, &["depends", "local/app", "--arch", "64bit"]));
    assert_eq!(architecture_dependencies, dependencies);
    let error = cli(&root, &["home", "local/app"]);
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("does not declare a homepage"));
}

#[test]
fn scoopfile_config_import_and_export_only_expose_supported_settings() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("config.json"),
        br#"{"gh_token":"prior-secret","custom_setting":"preserve-me","bucket_update_workers":2}"#,
    )
    .unwrap();
    let source = fixture.path().join("bucket");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("tool.json"), r#"{"version":"1"}"#).unwrap();
    let scoopfile = fixture.path().join("scoopfile.json");
    fs::write(
        &scoopfile,
        serde_json::to_vec(&serde_json::json!({
            "config": {
                "bucket_update_interval": 37,
                "download_max_active_files": 6,
                "download_max_segments": 3,
                "gh_token": "ignored-test-secret"
            },
            "buckets": [{"Name": "local", "Source": source, "Updated": "", "Manifests": 1}],
            "apps": []
        }))
        .unwrap(),
    )
    .unwrap();
    success(run(&root, &["import".as_ref(), scoopfile.as_os_str()]));
    success(run(&root, &["import".as_ref(), scoopfile.as_os_str()]));
    let disk_config: Value =
        serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
    assert_eq!(disk_config["gh_token"], "prior-secret");
    assert_eq!(disk_config["custom_setting"], "preserve-me");

    let exported: Value = serde_json::from_str(&success(cli(&root, &["export"]))).unwrap();
    assert!(exported.get("config").is_none());
    let configured: Value =
        serde_json::from_str(&success(cli(&root, &["export", "--config"]))).unwrap();
    assert_eq!(
        configured["config"],
        serde_json::json!({
            "bucket_update_interval": 37,
            "bucket_update_workers": 2,
            "download_max_active_files": 6,
            "download_max_segments": 3
        })
    );
    assert!(!configured.to_string().contains("ignored-test-secret"));
    assert!(!configured.to_string().contains("prior-secret"));
    assert_eq!(
        exported["buckets"],
        serde_json::json!([{
            "Name": "local",
            "Source": source.canonicalize().unwrap().to_string_lossy(),
            "Updated": "",
            "Manifests": 1
        }])
    );
    assert_eq!(exported["apps"], serde_json::json!([]));
}

/// A Scoopfile with only third-party preferences should not create Dokan settings.
#[test]
fn importing_unknown_settings_leaves_a_fresh_root_unconfigured() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let scoopfile = fixture.path().join("scoopfile.json");
    fs::write(&scoopfile, br#"{"config":{"gh_token":"private"}}"#).unwrap();
    success(run(&root, &["import".as_ref(), scoopfile.as_os_str()]));
    assert!(!root.join("config.json").exists());
}

/// Import URLs accept extensionless Scoopfiles and reject unsafe inputs without touching the root.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_url_handles_scoopfiles_and_rejects_unsafe_urls() {
    use axum::{Router, response::Redirect, routing::get};

    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let app = Router::new()
        .route(
            "/start",
            get(|| async { Redirect::temporary("/extensionless") }),
        )
        .route(
            "/extensionless",
            get(|| async { r#"{"config":{"bucket_update_interval":37},"buckets":[],"apps":[]}"# }),
        )
        .route("/invalid", get(|| async { "not JSON" }))
        .route(
            "/redirect",
            get(|| async { Redirect::temporary("file:///secret-scoopfile") }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let import = |url: &str| {
        Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(["--root", root.to_str().unwrap(), "import", url])
            .env("DOKAN_GLOBAL_ROOT", fixture.path().join("global"))
            .env("NO_PROXY", "*")
            .env_remove("RUST_LOG")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .output()
            .unwrap()
    };

    let imported = import(&format!("http://{address}/start"));
    success(imported);
    let config: Value =
        serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
    assert_eq!(config["bucket_update_interval"], 37);

    fs::remove_dir_all(&root).unwrap();
    for url in [
        format!("http://{address}/invalid?token=url-password"),
        format!("http://{address}/redirect"),
        format!("http://url-user:url-password@{address}/extensionless"),
    ] {
        let output = import(&url);
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!text.contains("url-user"), "{text}");
        assert!(!text.contains("url-password"), "{text}");
        assert!(!root.exists(), "{url}");
    }

    server.abort();
}

/// Reject invalid preferences before registering sources or installing apps.
#[test]
fn invalid_scoopfile_config_is_rejected_before_root_mutation() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let scoopfile = fixture.path().join("invalid-scoopfile.json");
    fs::write(
        &scoopfile,
        br#"{"config":{"bucket_update_interval":10081},"buckets":[],"apps":[]}"#,
    )
    .unwrap();

    let output = run(&root, &["import".as_ref(), scoopfile.as_os_str()]);
    assert!(!output.status.success());
    assert!(!root.exists());
}

#[test]
fn bucket_list_counts_manifest_files_without_parsing_them() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan root");
    let source = fixture.path().join("local bucket");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("valid.json"), br#"{"version":"1"}"#).unwrap();
    fs::write(source.join("invalid.json"), "not JSON").unwrap();
    fs::write(source.join("notes.txt"), "not a manifest").unwrap();
    success(run(
        &root,
        &[
            OsStr::new("bucket"),
            OsStr::new("add"),
            OsStr::new("local"),
            source.as_os_str(),
            OsStr::new("--local"),
        ],
    ));

    let listing = success(cli(&root, &["bucket", "list"]));
    let rows = table_rows(&listing);
    assert_eq!(rows[0], ["Name", "Source", "Manifests", "Updated"]);
    assert_eq!(rows[1][0], "local");
    assert_eq!(rows[1][2], "2");
}

#[test]
fn help_empty_reads_local_recipes_and_known_names_do_not_create_storage() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("absent");
    for args in [
        &["--help"][..],
        &["--version"],
        &["bucket", "known"],
        &["bucket", "list"],
        &["search", "--json"],
    ] {
        success(cli(&root, args));
        assert!(!root.exists());
    }
    let known = success(cli(&root, &["bucket", "known"]));
    let rows = table_rows(&known);
    assert_eq!(rows.len(), dokan_core::KNOWN_BUCKETS.len() + 1);
    assert_eq!(rows[0], ["Name", "Source"]);
    assert_eq!(rows[1], ["main", "https://github.com/ScoopInstaller/Main"]);
    success(closed_stdout(&root, &["bucket", "known"]));
    assert!(!root.exists());
    assert!(
        !cli(&root, &["bucket", "add", "example", "--local"])
            .status
            .success()
    );
    let recipe = fixture.path().join("local.json");
    fs::write(&recipe, r#"{"version":"opaque","post_install":"exit 99"}"#).unwrap();
    success(run(&root, &[OsStr::new("info"), recipe.as_os_str()]));
    success(run(&root, &[OsStr::new("cat"), recipe.as_os_str()]));
    assert!(!root.exists());
    let remote = cli(&root, &["info", "https://example.invalid/app.json"]);
    assert!(!remote.status.success());
    assert!(String::from_utf8_lossy(&remote.stderr).contains("remote manifest URLs"));
}

#[test]
fn search_lists_metadata_even_when_installation_fields_are_invalid() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let local = fixture.path().join("recipes");
    fs::create_dir(&local).unwrap();
    fs::write(local.join("tool.json"), r#"{"version":"1","bin":[["tool.exe","alias"]],"license":42,"installer":true,"persist":{}}"#).unwrap();
    success(run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            local.as_os_str(),
            "--local".as_ref(),
        ],
    ));
    let result: Value =
        serde_json::from_str(&success(cli(&root, &["search", "^alias$", "--json"]))).unwrap();
    assert_eq!(result["matches"][0]["id"]["name"], "tool");
    assert_eq!(result["errors"], serde_json::json!([]));
    // The full manifest boundary still rejects the incompatible recipe.
    assert!(!cli(&root, &["info", "local/tool"]).status.success());
}

#[cfg(windows)]
#[test]
fn concurrent_cli_searches_share_cached_metadata_without_opening_recipe_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let local = fixture.path().join("recipes");
    fs::create_dir(&local).unwrap();
    fs::write(
        local.join("tool.json"),
        r#"{"version":"1","bin":"tool.exe","installer":42}"#,
    )
    .unwrap();
    success(run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            local.as_os_str(),
            "--local".as_ref(),
        ],
    ));
    let _guard = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(local.join("tool.json"))
        .unwrap();
    let children: Vec<_> = (0..4)
        .map(|_| {
            Command::new(env!("CARGO_BIN_EXE_dokan"))
                .arg("--root")
                .arg(&root)
                .args(["search", "tool", "--json"])
                .env("PATH", "")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let result: Value =
            serde_json::from_str(&success(child.wait_with_output().unwrap())).unwrap();
        assert_eq!(result["matches"][0]["id"]["name"], "tool");
        assert_eq!(result["errors"], serde_json::json!([]));
    }
}

#[test]
fn external_local_buckets_errors_and_root_precedence_are_observable() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("selected");
    let ignored_root = fixture.path().join("ignored env root");
    let local = fixture.path().join("local");
    fs::create_dir(&local).unwrap();
    fs::write(local.join("good.json"), r#"{"version":"1"}"#).unwrap();
    success(run(
        &root,
        &[
            OsStr::new("bucket"),
            OsStr::new("add"),
            OsStr::new("local"),
            local.as_os_str(),
            OsStr::new("--local"),
        ],
    ));
    let listing = success(cli(&root, &["bucket", "list"]));
    let rows = table_rows(&listing);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].len(), 4);
    assert_eq!(&rows[1][2..], ["1", "-"]);
    let env_output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .env("DOKAN_ROOT", &root)
        .args(["info", "local/good"])
        .output()
        .unwrap();
    success(env_output);
    success(
        Command::new(env!("CARGO_BIN_EXE_dokan"))
            .env("DOKAN_ROOT", &ignored_root)
            .arg("--root")
            .arg(&root)
            .args(["info", "good"])
            .output()
            .unwrap(),
    );
    assert!(!ignored_root.exists());
    assert!(!cli(&root, &["search", "["]).status.success());
    assert!(!cli(&root, &["info", "absent/good"]).status.success());
    fs::write(local.join("bad.json"), "invalid").unwrap();
    let result = cli(&root, &["search", "--json"]);
    assert!(!result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["matches"][0]["id"]["name"], "good");
    assert!(report["errors"][0].as_str().unwrap().contains("local/bad"));
    assert!(!closed_stdout(&root, &["search", "--json"]).status.success());
    success(cli(&root, &["bucket", "rm", "local"]));
    assert!(local.join("good.json").exists());
}

#[test]
fn bucket_refresh_reports_failures_and_keeps_independent_successes() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let source = fixture.path().join("upstream");
    let repo = Repository::init_opts(
        &source,
        RepositoryInitOptions::new().initial_head("trunk").unwrap(),
    )
    .unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    commit(&repo, "1");
    for name in ["broken", "healthy"] {
        success(run(
            &root,
            &[
                OsStr::new("bucket"),
                OsStr::new("add"),
                OsStr::new(name),
                source.as_os_str(),
            ],
        ));
    }
    let broken = Repository::open(root.join("buckets/broken")).unwrap();
    broken
        .remote_set_url(
            "origin",
            fixture.path().join("missing source").to_str().unwrap(),
        )
        .unwrap();
    commit(&repo, "2");
    expire_bucket_sync(&root);
    let result = cli(&root, &["bucket", "update"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("Refreshed healthy"));
    assert!(String::from_utf8_lossy(&result.stderr).contains("refreshes failed"));
    for (name, version) in [("healthy/ripgrep", "2"), ("broken/ripgrep", "1")] {
        let info: Value =
            serde_json::from_str(&success(cli(&root, &["info", name, "--json"]))).unwrap();
        assert_eq!(info["manifest"]["version"], version);
    }
    commit(&repo, "3");
    expire_bucket_sync(&root);
    assert!(!closed_stdout(&root, &["bucket", "update"]).status.success());
    let info: Value =
        serde_json::from_str(&success(cli(&root, &["info", "healthy/ripgrep", "--json"]))).unwrap();
    assert_eq!(info["manifest"]["version"], "3");
}

fn without_root_env() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dokan"));
    command
        .env_remove("DOKAN_ROOT")
        .env_remove("LOCALAPPDATA")
        .env_remove("USERPROFILE")
        .env("PATH", "");
    command
}

#[test]
fn root_fallbacks_are_cli_policy_and_local_reads_need_no_root() {
    let fixture = TempDir::new().unwrap();
    let recipes = fixture.path().join("recipes");
    fs::create_dir(&recipes).unwrap();
    let manifest = recipes.join("tool.json");
    fs::write(&manifest, r#"{"version":"opaque"}"#).unwrap();
    for (variable, directory, suffix) in [
        ("LOCALAPPDATA", "appdata", "dokan"),
        ("USERPROFILE", "profile", ".dokan"),
        ("DOKAN_ROOT", "explicit-env", ""),
    ] {
        let selected = fixture.path().join(directory);
        success(
            without_root_env()
                .env(variable, &selected)
                .args(["bucket", "add", "local"])
                .arg(&recipes)
                .arg("--local")
                .output()
                .unwrap(),
        );
        assert!(selected.join(suffix).join("state/buckets.json").is_file());
    }
    let missing = without_root_env()
        .args(["bucket", "list"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("could not determine"));
    for args in [&["bucket", "known"][..], &["--help"], &["--version"], &[]] {
        success(without_root_env().args(args).output().unwrap());
    }
    for verb in ["info", "cat"] {
        success(
            without_root_env()
                .arg(verb)
                .arg(&manifest)
                .output()
                .unwrap(),
        );
    }
    // A global Clap argument works after the subcommand as well.
    success(
        without_root_env()
            .args(["info", "local/tool", "--root"])
            .arg(fixture.path().join("explicit-env"))
            .output()
            .unwrap(),
    );
}

#[test]
fn clap_errors_and_update_admission_have_no_side_effects() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("absent");
    for args in [
        &["bucket", "add", "local", "--local"][..],
        &["info"],
        &["cat"],
        &["info", "tool", "-v", "--json"],
        &["SEARCH"],
        &["plan"],
    ] {
        assert_eq!(cli(&root, args).status.code(), Some(2), "{args:?}");
        assert!(!root.exists());
    }
    for operand in [
        "tool",
        "--global",
        "--independent",
        "--no-cache",
        "--skip-hash-check",
    ] {
        let output = cli(&root, &["update", operand]);
        assert_eq!(output.status.code(), Some(1), "{operand}");
        assert!(!output.stderr.is_empty(), "{operand}");
        if operand == "--global" {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("package options require APP or --all"),
                "{stderr}"
            );
        }
        assert!(!root.exists());
    }
    assert_eq!(
        success(cli(&root, &["update", "--all"])),
        "Everything is up to date\n"
    );
    assert_eq!(
        success(cli(&root, &["update", "--quiet"])),
        "No apps installed\n"
    );
    assert_eq!(
        success(cli(&root, &["update", "--force"])),
        "No apps installed\n"
    );
    assert!(!root.exists());
}

#[test]
fn cache_failure_warns_without_undoing_registration_or_contaminating_json() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let recipes = fixture.path().join("recipes");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&recipes).unwrap();
    fs::create_dir_all(root.join("cache")).unwrap();
    fs::write(root.join("cache/search"), "occupied").unwrap();
    fs::write(
        recipes.join("tool.json"),
        r#"{"version":"1","bin":"tool.exe"}"#,
    )
    .unwrap();
    let added = run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            recipes.as_os_str(),
            "--local".as_ref(),
        ],
    );
    assert!(added.status.success());
    assert!(String::from_utf8_lossy(&added.stderr).contains("warning:"));
    assert!(root.join("state/buckets.json").is_file());
    let searched = cli(&root, &["search", "tool", "--json"]);
    assert!(searched.status.success());
    assert!(String::from_utf8_lossy(&searched.stderr).contains("warning:"));
    let report: Value = serde_json::from_slice(&searched.stdout).unwrap();
    assert_eq!(report["matches"][0]["id"]["name"], "tool");
    assert_eq!(report["errors"], serde_json::json!([]));
    success(closed_stdout(&root, &["search", "--json"]));
    assert_eq!(
        fs::read_to_string(root.join("cache/search")).unwrap(),
        "occupied"
    );
}

/// Readers leave staging alone while the next bucket writer reclaims only owned temporary work.
#[test]
fn bucket_mutation_cleans_abandoned_work_and_failed_clones_leave_no_staging() {
    let fixture = TempDir::new().unwrap();
    let root = fixture.path().join("dokan");
    let source = fixture.path().join("local");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("app.json"), r#"{"version":"1"}"#).unwrap();
    success(run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            source.as_os_str(),
            "--local".as_ref(),
        ],
    ));
    let registry = fs::read(root.join("state/buckets.json")).unwrap();
    let temp = root.join("temp/buckets");
    let abandoned = temp.join("add-ABCDEFGHIJKLMNOP");
    fs::create_dir_all(abandoned.join("checkout/.git/objects")).unwrap();
    fs::write(
        abandoned.join("checkout/.git/objects/partial"),
        b"unfinished clone",
    )
    .unwrap();
    fs::write(temp.join("keep.txt"), b"unrelated").unwrap();
    success(cli(&root, &["bucket", "list"]));
    assert!(abandoned.exists());
    let duplicate = run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            source.as_os_str(),
            "--local".as_ref(),
        ],
    );
    assert!(!duplicate.status.success());
    assert!(!abandoned.exists());
    assert_eq!(fs::read(root.join("state/buckets.json")).unwrap(), registry);
    let failed = run(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "broken".as_ref(),
            source.as_os_str(),
        ],
    );
    assert!(!failed.status.success());
    assert_eq!(fs::read_dir(root.join("buckets")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 1);
    assert_eq!(fs::read(temp.join("keep.txt")).unwrap(), b"unrelated");
    assert_eq!(
        fs::read(source.join("app.json")).unwrap(),
        br#"{"version":"1"}"#
    );
}

/// Read-only commands include global packages and Scoopfile import keeps user entries working without elevation.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_commands_and_scoopfile_handle_global_packages() {
    let fixture = TempDir::new().unwrap();
    let user_root = fixture.path().join("user");
    let global_root = fixture.path().join("global");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tool.txt", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let router = axum::Router::new().fallback(|| async { b"payload".to_vec() });
        axum::serve(listener, router).await.unwrap();
    });
    use sha2::Digest;
    let payload = b"payload";
    let digest = hex::encode(sha2::Sha256::digest(payload));
    let global_manifest = fixture.path().join("gtool.json");
    let user_manifest = fixture.path().join("utool.json");
    fs::write(
        &global_manifest,
        serde_json::to_vec(&serde_json::json!({
            "version": "1.0",
            "url": url,
            "hash": digest
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &user_manifest,
        serde_json::to_vec(&serde_json::json!({
            "version": "2.0",
            "url": url,
            "hash": digest
        }))
        .unwrap(),
    )
    .unwrap();

    dokan_core::InstallStore::initialize(&user_root).unwrap();
    let global_store = dokan_core::InstallStore::initialize(&global_root).unwrap();
    let key = format!(
        r"Software\dokan\Tests\CliGlobalRead\{}",
        fixture.path().file_name().unwrap().to_string_lossy()
    );
    let mut options = dokan_core::InstallOptions::new(dokan_core::Architecture::X64);
    options.scope = dokan_core::InstallScope::Global;
    options.environment_target = Some(dokan_core::EnvironmentTarget::at_key(key).unwrap());
    dokan_core::PortableInstaller::new(options)
        .unwrap()
        .install(
            &global_store,
            vec![global_manifest.clone()],
            &dokan_core::CancellationToken::new(),
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    global_store.set_held("gtool", true).unwrap();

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

    let list_out = run(&["list"]);
    assert!(list_out.status.success());
    let list_text = String::from_utf8(list_out.stdout).unwrap();
    assert!(list_text.contains("gtool"), "{list_text}");
    assert!(
        list_text.contains("Global install, Held package"),
        "{list_text}"
    );

    let prefix_out = run(&["prefix", "gtool"]);
    assert!(prefix_out.status.success());
    let prefix_text = String::from_utf8(prefix_out.stdout).unwrap();
    assert!(prefix_text.contains(r"apps\gtool\current"), "{prefix_text}");

    let info_out = run(&["info", global_manifest.to_str().unwrap()]);
    assert!(info_out.status.success());
    let info_text = String::from_utf8(info_out.stdout).unwrap();
    assert!(
        info_text.contains("1.0") && info_text.contains("(global)"),
        "{info_text}"
    );

    let export_out = run(&["export"]);
    assert!(export_out.status.success());
    let exported: serde_json::Value = serde_json::from_slice(&export_out.stdout).unwrap();
    let app = exported["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["Name"] == "gtool")
        .unwrap();
    assert!(
        app["Info"].as_str().unwrap().contains("Global install"),
        "{app}"
    );

    if !dokan_core::process_is_elevated().unwrap_or(false) {
        let scoopfile = fixture.path().join("scoopfile.json");
        fs::write(
            &scoopfile,
            serde_json::to_vec(&serde_json::json!({
                "buckets": [],
                "apps": [
                    {
                        "Name": "gnew",
                        "Version": "1.0",
                        "Source": global_manifest.to_str().unwrap(),
                        "Info": "Global install"
                    },
                    {
                        "Name": "utool",
                        "Version": "2.0",
                        "Source": user_manifest.to_str().unwrap(),
                        "Info": ""
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let import_out = run(&["import", scoopfile.to_str().unwrap()]);
        assert!(!import_out.status.success());
        let stderr = String::from_utf8_lossy(&import_out.stderr);
        assert!(stderr.contains("you need admin rights"), "{stderr}");
        let list_after = String::from_utf8(run(&["list"]).stdout).unwrap();
        assert!(list_after.contains("utool"), "{list_after}");
    }
    server.abort();
}
