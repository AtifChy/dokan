use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use dokan_core::InstallStore;

fn cli(root: &Path, global_root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("DOKAN_GLOBAL_ROOT", global_root)
        .env_remove("DOKAN_ROOT")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_not_installed(output: &Output) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("is not installed"),
        "expected not-installed diagnostic, got: {stderr}"
    );
}

#[test]
fn absent_root_list_and_read_only_or_all_commands_are_empty_and_do_not_create_storage() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("absent");
    let global = fixture.path().join("global");

    let output = cli(&root, &global, &["list"]);
    assert_success(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("No apps installed"));

    let output = cli(&root, &global, &["list", "missing"]);
    assert_success(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("No matching apps installed"));

    for command in [
        &["status"][..],
        &["update"][..],
        &["update", "--all"][..],
        &["cleanup", "--all"][..],
        &["cache", "show"],
        &["cache", "rm", "--all"],
        &["shim", "list"],
        &["export"],
    ] {
        assert_success(&cli(&root, &global, command));
    }
    assert!(
        !root.exists(),
        "empty-root commands created install storage"
    );
}

#[test]
fn bin_only_root_behaves_as_empty_without_mutating_install_storage() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let global = fixture.path().join("global");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(root.join("bin/keep"), b"existing user file").unwrap();

    for args in [["bucket", "list"], ["search", "git"]] {
        let result = cli(&root, &global, &args);
        assert_success(&result);
        assert!(String::from_utf8_lossy(&result.stdout).contains("dokan bucket add main"));
    }
    let json = cli(&root, &global, &["search", "git", "--json"]);
    assert_success(&json);
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["matches"], serde_json::json!([]));
    let cache = cli(&root, &global, &["cache", "show"]);
    assert_success(&cache);
    assert_eq!(cache.stdout, b"Total: 0 cached files, 0 B\n");

    for command in [
        &["list"][..],
        &["list", "missing"][..],
        &["status"][..],
        &["update"][..],
        &["update", "--all"][..],
        &["cleanup", "--all"][..],
    ] {
        assert_success(&cli(&root, &global, command));
    }

    assert_eq!(
        fs::read(root.join("bin/keep")).unwrap(),
        b"existing user file"
    );
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
}

#[test]
fn absent_named_package_operations_report_not_installed() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let global = fixture.path().join("global");

    for command in [
        &["uninstall", "missing"][..],
        &["update", "missing"][..],
        &["hold", "missing"][..],
        &["unhold", "missing"][..],
        &["reset", "missing"][..],
        &["prefix", "missing"][..],
        &["cleanup", "missing"][..],
    ] {
        assert_not_installed(&cli(&root, &global, command));
    }
    assert!(
        !root.exists(),
        "failed package operations created install storage"
    );
}

#[test]
fn malformed_local_layout_fails_even_when_global_root_is_readable() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let global = fixture.path().join("global");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("apps"), b"not a directory").unwrap();
    InstallStore::initialize(&global).unwrap();

    let output = cli(&root, &global, &["list"]);
    assert!(!output.status.success());
    assert!(
        !String::from_utf8_lossy(&output.stderr).trim().is_empty(),
        "malformed local layout should produce a diagnostic"
    );
}

#[test]
fn local_manifest_install_on_fresh_root_does_not_create_buckets() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let global = fixture.path().join("global");
    let manifest = fixture.path().join("local.json");
    // Missing url fails before any network call while still exercising operand classification.
    fs::write(&manifest, br#"{"version":"1"}"#).unwrap();

    let output = cli(&root, &global, &["install", manifest.to_str().unwrap()]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("Could not add the main bucket"),
        "local manifest must not trigger default bucket setup: {stderr}"
    );
    assert!(!root.join("buckets").exists());
    assert!(!root.join("state").join("buckets").exists());
}
