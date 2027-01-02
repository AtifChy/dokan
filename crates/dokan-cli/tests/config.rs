use std::{fs, path::Path, process::Command};

/// Exercise the CLI against an isolated user root.
fn run(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

/// Read-only configuration commands leave a missing root untouched.
#[test]
fn config_reads_do_not_create_storage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("missing-root");

    let output = run(&root, &["config"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!root.exists());

    let output = run(&root, &["config", "bucket_update_interval"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    for args in [
        &["config", "--default"][..],
        &["config", "--effective"][..],
        &["config", "--path"][..],
    ] {
        let output = run(&root, args);
        assert!(output.status.success(), "{output:?}");
    }
    assert!(!root.exists());
}

/// List and get explicit values, update them, and remove them through the CLI.
#[test]
fn config_lists_gets_sets_and_removes_stored_values() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("config.json"),
        br#"{"bucket_update_interval":30}"#,
    )
    .unwrap();

    let output = run(&root, &["config"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "bucket_update_interval: 30\n"
    );

    let output = run(&root, &["config", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({"bucket_update_interval": 30})
    );

    let output = run(&root, &["config", "bucket_update_interval"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "30\n");

    let output = run(&root, &["config", "bucket_update_workers", "--default"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "4\n");

    let output = run(&root, &["config", "bucket_update_workers", "--effective"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "4\n");

    let output = run(&root, &["config", "bucket_update_workers", "8"]);
    assert!(output.status.success(), "{output:?}");
    let output = run(&root, &["config", "bucket_update_workers"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "8\n");

    let output = run(&root, &["config", "download_max_active_files", "6"]);
    assert!(output.status.success(), "{output:?}");
    let output = run(&root, &["config", "download_max_segments", "3"]);
    assert!(output.status.success(), "{output:?}");
    let output = run(&root, &["config", "--effective", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "bucket_update_interval": 30,
            "bucket_update_workers": 8,
            "download_max_active_files": 6,
            "download_max_segments": 3,
            "header_gap": true,
            "use_dokan_path": true
        })
    );

    let output = run(&root, &["config", "header_gap", "false"]);
    assert!(output.status.success(), "{output:?}");
    let output = run(&root, &["config", "header_gap"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "false\n");
    let output = run(&root, &["config", "--effective", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["header_gap"],
        false
    );
    let output = run(&root, &["config", "header_gap", "not-a-bool"]);
    assert!(!output.status.success(), "{output:?}");

    let output = run(&root, &["config", "rm", "bucket_update_interval"]);
    assert!(output.status.success(), "{output:?}");
    let output = run(&root, &["config", "rm", "download_max_segments"]);
    assert!(output.status.success(), "{output:?}");
    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
    assert_eq!(
        stored,
        serde_json::json!({
            "bucket_update_workers": 8,
            "download_max_active_files": 6,
            "header_gap": false
        })
    );
}

/// Default and effective output expose all supported settings and their built-in values.
#[test]
fn config_default_effective_and_path_modes_work() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");

    let output = run(&root, &["config", "--default", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "bucket_update_interval": 15,
            "bucket_update_workers": 4,
            "download_max_active_files": 10,
            "download_max_segments": 5,
            "header_gap": true,
            "use_dokan_path": true
        })
    );

    let output = run(&root, &["config", "--effective"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("bucket_update_interval: 15"), "{text}");
    assert!(text.contains("bucket_update_workers: 4"), "{text}");
    assert!(text.contains("download_max_active_files: 10"), "{text}");
    assert!(text.contains("download_max_segments: 5"), "{text}");
    assert!(text.contains("header_gap: true"), "{text}");
    assert!(text.contains("use_dokan_path: true"), "{text}");

    let output = run(&root, &["config", "--path"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        root.join("config.json").display().to_string()
    );
}

/// Clap rejects mixed read modes and invalid setting values are not persisted.
#[test]
fn config_rejects_conflicting_modes_and_invalid_values() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    for args in [
        &["config", "--default", "--effective"][..],
        &["config", "--path", "--json"][..],
        &["config", "bucket_update_workers", "8", "--json"][..],
        &["config", "--json", "rm", "bucket_update_interval"][..],
        &["config", "bucket_update_workers", "33"][..],
        &["config", "download_max_active_files", "65"][..],
        &["config", "download_max_segments", "17"][..],
        &["config", "unknown"][..],
        &["config", "rm"][..],
    ] {
        let output = run(&root, args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
    }
    assert!(!root.join("config.json").exists());
}

/// Configuration help describes the boolean terminal preference.
#[test]
fn config_help_documents_header_gap() {
    let output = run(Path::new("."), &["config", "--help"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("header_gap"), "{text}");
    assert!(text.contains("use_dokan_path"), "{text}");
    assert!(text.contains("true") && text.contains("false"), "{text}");
}

/// An explicit root takes precedence over DOKAN_ROOT even for writes.
#[test]
fn config_is_isolated_by_selected_root() {
    let temp = tempfile::tempdir().unwrap();
    let selected = temp.path().join("selected");
    let other = temp.path().join("other");
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .env("DOKAN_ROOT", &other)
        .arg("--root")
        .arg(&selected)
        .args(["config", "bucket_update_workers", "7"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!other.exists());
    let output = run(&selected, &["config", "--effective", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "bucket_update_interval": 15,
            "bucket_update_workers": 7,
            "download_max_active_files": 10,
            "download_max_segments": 5,
            "header_gap": true,
            "use_dokan_path": true
        })
    );
}

/// Default values are available even when the stored configuration is malformed.
#[test]
fn config_default_does_not_read_malformed_storage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("config.json"), b"{not-json").unwrap();

    let output = run(&root, &["config", "--default", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "bucket_update_interval": 15,
            "bucket_update_workers": 4,
            "download_max_active_files": 10,
            "download_max_segments": 5,
            "header_gap": true,
            "use_dokan_path": true
        })
    );

    let output = run(&root, &["config", "header_gap", "--default"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "true\n");

    let output = run(&root, &["list"]);
    assert!(output.status.success(), "{output:?}");
}
