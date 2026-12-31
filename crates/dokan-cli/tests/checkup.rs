use std::process::Command;

fn dokan(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(args)
        .env_remove("DOKAN_ROOT")
        .env_remove("DOKAN_GLOBAL_ROOT")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

#[test]
fn checkup_json_is_read_only_and_reports_schema() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("absent");
    let root_text = root.to_str().unwrap();

    let output = dokan(&["--root", root_text, "checkup", "--json"]);
    assert!(!root.exists());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert!(doc["checks"].is_array());
    assert!(doc["checks"].as_array().unwrap().len() >= 10);
    assert!(doc["warnings"].is_u64());
    assert!(doc["errors"].is_u64());
}

#[test]
fn checkup_exit_code_reflects_errors_and_rejects_conflicting_flags() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("absent");
    let root_text = root.to_str().unwrap();

    let conflict = dokan(&["--root", root_text, "checkup", "-v", "--json"]);
    assert_eq!(conflict.status.code(), Some(2));

    let missing_ps = fixture.path().join("missing-pwsh.exe");
    let bad_ps = dokan(&[
        "--root",
        root_text,
        "--powershell",
        missing_ps.to_str().unwrap(),
        "checkup",
    ]);
    assert_eq!(bad_ps.status.code(), Some(1));
    assert!(!root.exists());
    let stdout = String::from_utf8(bad_ps.stdout).unwrap();
    assert!(stdout.contains("ERROR PowerShell engine"), "{stdout}");

    let verbose = dokan(&["--root", root_text, "checkup", "-v"]);
    let verbose_stdout = String::from_utf8(verbose.stdout).unwrap();
    assert!(
        verbose_stdout.contains("User root layout"),
        "{verbose_stdout}"
    );
}

#[test]
fn cleanup_and_cache_rm_clear_search_cache_quarantine_and_silence_checkup() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let root_text = root.to_str().unwrap();
    let search_dir = root.join("cache/search");
    std::fs::create_dir_all(&search_dir).unwrap();
    let live = search_dir.join("main.idx");
    let corrupt_one = search_dir.join("corrupt-main-1.idx");
    let corrupt_two = search_dir.join("corrupt-main-2.idx");
    std::fs::write(&live, b"live").unwrap();
    std::fs::write(&corrupt_one, b"bad").unwrap();

    let before = dokan(&["--root", root_text, "checkup", "--json"]);
    let before_doc: serde_json::Value = serde_json::from_slice(&before.stdout).unwrap();
    let quarantine = before_doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "cache.search_quarantine")
        .unwrap();
    assert_eq!(quarantine["severity"], "warning");
    assert!(
        quarantine["remediation"]
            .as_str()
            .unwrap()
            .contains("dokan cleanup --all --cache"),
        "{quarantine}"
    );

    let cleaned = dokan(&["--root", root_text, "cleanup", "--all", "--cache"]);
    assert!(cleaned.status.success(), "{cleaned:?}");
    assert!(!corrupt_one.exists());
    assert!(live.is_file());

    let after = dokan(&["--root", root_text, "checkup", "--json"]);
    let after_doc: serde_json::Value = serde_json::from_slice(&after.stdout).unwrap();
    let quarantine = after_doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "cache.search_quarantine")
        .unwrap();
    assert_eq!(quarantine["severity"], "ok");

    std::fs::write(&corrupt_two, b"bad-again").unwrap();
    let cleared = dokan(&["--root", root_text, "cache", "rm", "--all"]);
    assert!(cleared.status.success(), "{cleared:?}");
    assert!(!corrupt_two.exists());
    assert!(live.is_file());
}
