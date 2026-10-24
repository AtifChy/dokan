use std::{path::PathBuf, process::Command};

#[test]
fn inspection_uses_typed_installation_fields_and_reports_hooks_without_execution() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../dokan-core/tests/fixtures/schema-fields.json");
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["inspect", "--manifest"])
        .arg(&fixture)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 2);
    assert_eq!(report["installation"]["64bit"]["extract_dir"][0], "x64");
    assert_eq!(report["installation"]["64bit"]["extract_to"][0], "tools");
    assert_eq!(report["license"]["identifier"], "MIT");
    assert_eq!(report["unknown_fields"], serde_json::json!([]));
    assert!(report.get("extraction").is_none());
    assert!(report.get("unmodeled_fields").is_none());
    let text = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["inspect", "--manifest"])
        .arg(fixture)
        .output()
        .unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("License: MIT"));
    assert!(text.contains("Binary [64bit]: x64.exe"));
    assert!(text.contains("Script hooks (not executed)"));
}
