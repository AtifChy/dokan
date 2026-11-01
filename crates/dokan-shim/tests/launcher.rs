#![cfg(windows)]
use std::{env, ffi::OsString, fs, os::windows::ffi::OsStrExt, process::Command};

use dokan_shim::ShimConfig;

const REPORT_ENV: &str = "DOKAN_SHIM_TEST_REPORT";

/// Act as the installed executable only in explicitly launched fixture children.
#[test]
fn target_fixture() {
    let Some(report) = env::var_os(REPORT_ENV) else {
        return;
    };
    let arguments: Vec<Vec<u16>> = env::args_os()
        .skip(1)
        .map(|arg| arg.encode_wide().collect())
        .collect();
    fs::write(report, serde_json::to_vec(&serde_json::json!({
        "args": arguments, "cwd": env::current_dir().unwrap(), "value": env::var("DOKAN_SHIM_TEST_VALUE").unwrap()
    })).unwrap()).unwrap();
    println!("fixture stdout");
    eprintln!("fixture stderr");
    std::process::exit(37);
}

/// Exercise the built launcher through a renamed copy with literal argument values.
#[test]
fn launcher_preserves_arguments_environment_directory_streams_and_exit_code() {
    let root = tempfile::Builder::new()
        .prefix("dokan shim 日本語 ")
        .tempdir()
        .unwrap();
    let alias = root.path().join("alias with spaces.exe");
    fs::copy(env!("CARGO_BIN_EXE_dokan-shim"), &alias).unwrap();
    let target = root.path().join("target 日本語.exe");
    fs::copy(env::current_exe().unwrap(), &target).unwrap();
    let config = ShimConfig {
        argument_suffix: None,
        schema_version: 1,
        package: "fixture".into(),
        generation: "fixture".into(),
        target,
        arguments: Some("--exact target_fixture --nocapture --".into()),
    };
    fs::write(
        alias.with_extension("shim"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let report = root.path().join("report.json");
    let arguments: Vec<OsString> = [
        "",
        "spaces inside",
        "日本語",
        "a\"b",
        "trailing\\",
        "$literal",
    ]
    .map(Into::into)
    .into();
    let output = Command::new(&alias)
        .args(&arguments)
        .env(REPORT_ENV, &report)
        .env("DOKAN_SHIM_TEST_VALUE", "inherited")
        .current_dir(root.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("fixture stdout"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("fixture stderr"));
    let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    let actual: Vec<Vec<u16>> = serde_json::from_value(report["args"].clone()).unwrap();
    let expected: Vec<Vec<u16>> = ["--exact", "target_fixture", "--nocapture", "--"]
        .into_iter()
        .map(OsString::from)
        .chain(arguments)
        .map(|arg| arg.encode_wide().collect())
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        fs::canonicalize(report["cwd"].as_str().unwrap()).unwrap(),
        fs::canonicalize(root.path()).unwrap()
    );
    assert_eq!(report["value"], "inherited");
}

/// Fail malformed sidecars before a target executable can be started.
#[test]
fn missing_oversized_or_invalid_configs_fail_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("invalid.exe");
    fs::copy(env!("CARGO_BIN_EXE_dokan-shim"), &alias).unwrap();
    for bytes in [None, Some(b"{}".to_vec()), Some(vec![b' '; 65537])] {
        if let Some(bytes) = bytes {
            fs::write(alias.with_extension("shim"), bytes).unwrap();
        }
        let output = Command::new(&alias).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("dokan-shim:"));
    }
    for (version, target) in [
        (999, root.path().join("never-run.exe")),
        (1, "relative.exe".into()),
        (1, alias.clone()),
        (1, root.path().join("script.cmd")),
    ] {
        fs::write(
            alias.with_extension("shim"),
            serde_json::to_vec(&ShimConfig {
                argument_suffix: None,
                schema_version: version,
                package: "fixture".into(),
                generation: "fixture".into(),
                target,
                arguments: None,
            })
            .unwrap(),
        )
        .unwrap();
        let output = Command::new(&alias).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid native shim config"));
    }
}
