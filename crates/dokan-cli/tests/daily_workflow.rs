#![cfg(windows)]

use std::{
    fs,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Output},
    sync::{Arc, RwLock},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[path = "support/output.rs"]
mod support_output;
use support_output::success;

/// Run every invocation with explicit local and global roots.
fn cli(root: &Path, global: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("DOKAN_GLOBAL_ROOT", global)
        .env("NO_PROXY", "*")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("DOKAN_ROOT")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

/// Invoke the published wrapper through cmd with AutoRun disabled.
fn run_shim(path: &Path) -> Output {
    Command::new(std::env::var_os("COMSPEC").unwrap())
        .raw_arg(format!("/d /s /c \"\"{}\"\"", path.display()))
        .output()
        .unwrap()
}

/// Serve only the current harmless batch-script payload on loopback.
async fn script_handler(
    axum::extract::State(script): axum::extract::State<Arc<RwLock<Vec<u8>>>>,
) -> Vec<u8> {
    script.read().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deterministic_release_gate_workflow() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let imported_root = fixture.path().join("imported-root");
    let global = fixture.path().join("global");
    let imported_global = fixture.path().join("imported-global");
    let bucket = fixture.path().join("bucket");
    fs::create_dir_all(&bucket).unwrap();

    let v1 = b"@echo off\r\necho v1\r\n";
    let script = Arc::new(RwLock::new(v1.to_vec()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.cmd", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(script_handler)
        .with_state(Arc::clone(&script));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let manifest = bucket.join("app.json");
    let write_manifest = |version: &str, body: &[u8]| {
        fs::write(
            &manifest,
            serde_json::to_vec(&json!({
                "version": version,
                "url": url,
                "hash": hex::encode(Sha256::digest(body)),
                "bin": [["app.cmd", "app"]]
            }))
            .unwrap(),
        )
        .unwrap();
    };
    write_manifest("1", v1);

    success(cli(
        &root,
        &global,
        &[
            "bucket",
            "add",
            "local",
            bucket.to_str().unwrap(),
            "--local",
        ],
    ));
    assert!(success(cli(&root, &global, &["search", "^APP$"])).contains("local/app"));
    success(cli(&root, &global, &["install", "local/app"]));
    let shim = root.join("shims/app.cmd");
    let output = run_shim(&shim);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "v1");

    let v2 = b"@echo off\r\necho v2\r\n";
    *script.write().unwrap() = v2.to_vec();
    write_manifest("2", v2);
    success(cli(&root, &global, &["update", "app"]));
    let output = run_shim(&shim);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "v2");

    let listed = success(cli(&root, &global, &["list", "^APP$"]));
    assert_eq!(listed, success(cli(&root, &global, &["list"])));
    assert!(listed.contains("local"), "{listed}");
    assert!(!cli(&root, &global, &["list", "["]).status.success());
    success(cli(
        &root,
        &global,
        &["config", "bucket_update_interval", "37"],
    ));
    success(cli(&root, &global, &["config", "header_gap", "false"]));
    success(cli(&root, &global, &["hold", "app"]));
    let exported: Value =
        serde_json::from_str(&success(cli(&root, &global, &["export", "--config"]))).unwrap();
    let scoopfile = fixture.path().join("release.json");
    fs::write(&scoopfile, serde_json::to_vec(&exported).unwrap()).unwrap();
    success(cli(
        &imported_root,
        &imported_global,
        &["import", scoopfile.to_str().unwrap()],
    ));

    assert!(imported_root.join("shims/app.cmd").is_file());
    let output = run_shim(&imported_root.join("shims/app.cmd"));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "v2");
    assert_eq!(
        success(cli(
            &imported_root,
            &imported_global,
            &["config", "bucket_update_interval"]
        ))
        .trim(),
        "37"
    );
    assert_eq!(
        success(cli(
            &imported_root,
            &imported_global,
            &["config", "header_gap"]
        ))
        .trim(),
        "false"
    );
    assert!(success(cli(&imported_root, &imported_global, &["list"])).contains("Held"));
    success(cli(&imported_root, &imported_global, &["uninstall", "app"]));
    assert!(!imported_root.join("shims/app.cmd").exists());
    assert!(!imported_root.join("apps/app/current").exists());
    assert!(shim.exists());

    server.abort();
}
