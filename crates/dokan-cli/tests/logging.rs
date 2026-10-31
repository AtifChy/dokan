use std::process::{Command, Output};

fn search(root: &std::path::Path, filter: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dokan"));
    command.args([
        "--root".as_ref(),
        root.as_os_str(),
        "search".as_ref(),
        "--json".as_ref(),
    ]);
    command.env_remove("RUST_LOG");
    if let Some(filter) = filter {
        command.env("RUST_LOG", filter);
    }
    command.output().unwrap()
}

#[test]
fn plain_levels_and_module_filters_keep_json_clean_and_show_the_source() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    for (filter, cli, core) in [
        (None, false, false),
        (Some(""), false, false),
        (Some("off"), false, false),
        (Some("error"), false, false),
        (Some("warn"), false, false),
        (Some("info"), false, true),
        (Some("debug"), true, true),
        (Some("trace"), true, true),
        (Some("dokan=debug"), true, true),
        (Some("dokan=debug,dokan_core=off"), true, false),
        (Some("dokan_core=info"), false, true),
        (Some("warn,dokan=info"), false, true),
        (Some("dokan_core=debug"), false, true),
        (Some("dokan=debug,dokan_core=debug"), true, true),
    ] {
        let output = search(&root, filter);
        assert!(output.status.success(), "{:?}", output);
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(json["matches"].as_array().unwrap().is_empty());
        let logs = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            logs.contains("dokan: Running command"),
            cli,
            "{filter:?}: {logs}"
        );
        assert_eq!(
            logs.contains("dokan_core::catalog::persistent:"),
            core,
            "{filter:?}: {logs}"
        );
        assert!(!logs.contains('\u{1b}'));
    }
    assert!(!root.exists());
}

#[test]
fn invalid_filters_fail_before_work_but_help_and_version_need_no_logger() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let output = search(&root, Some("dokan=invalid-level"));
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("invalid RUST_LOG")
    );
    assert!(!root.exists());
    for option in ["--help", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .arg(option)
            .env("RUST_LOG", "dokan=invalid-level")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
    }
    for filter in ["off", "warn", "info", "debug"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args([
                "--root".as_ref(),
                root.as_os_str(),
                "prefix".as_ref(),
                "missing".as_ref(),
            ])
            .env("RUST_LOG", filter)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let logs = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            logs.lines()
                .filter(|line| line.starts_with("error: "))
                .count(),
            1,
            "{filter}: {logs}"
        );
        if filter == "off" {
            assert!(logs.starts_with("error: "));
        }
    }
}
