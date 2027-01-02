#![cfg(windows)]
use std::{
    env, fs,
    io::{Cursor, Write},
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::json;
use sha2::Digest;

const REPORT_ENV: &str = "DOKAN_NATIVE_INSTALL_TEST_REPORT";

/// Serve as a downloaded native program only in explicitly launched children.
#[test]
fn installed_program_fixture() {
    let Some(report) = env::var_os(REPORT_ENV) else {
        return;
    };
    let args: Vec<_> = env::args().skip(1).collect();
    fs::write(report, serde_json::to_vec(&args).unwrap()).unwrap();
    println!("installed command ran");
    std::process::exit(37);
}

/// Run the real CLI with process-local proxy settings and an explicit owned root.
fn cli_command(root: &std::path::Path, args: &[&std::ffi::OsStr]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dokan"));
    command
        .arg("--root")
        .arg(root)
        .args(args)
        .env("NO_PROXY", "*")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("DOKAN_ROOT")
        .env_remove("RUST_LOG");
    command
}

fn cli(root: &std::path::Path, args: &[&std::ffi::OsStr]) -> std::process::Output {
    cli_command(root, args).output().unwrap()
}

/// Run the CLI with an isolated PATH so interpreter discovery cannot use the host environment.
fn cli_with_path(
    root: &std::path::Path,
    path: &std::path::Path,
    args: &[&std::ffi::OsStr],
) -> std::process::Output {
    cli_command(root, args).env("PATH", path).output().unwrap()
}

#[path = "support/output.rs"]
mod support_output;
#[path = "support/path.rs"]
mod support_path;

use support_output::success;
use support_path::resolved;

/// Locate the two-byte subsystem field in a known Windows test executable.
fn subsystem_field(bytes: &[u8]) -> std::ops::Range<usize> {
    assert_eq!(&bytes[..2], b"MZ");
    let pe = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0");
    let offset = pe + 24 + 68;
    offset..offset + 2
}

/// Prove bucket install, current activation, native aliases, conflicts and removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bucket_zip_install_run_aliases_conflict_and_uninstall_complete_the_native_path() {
    let launcher = PathBuf::from(env!("CARGO_BIN_EXE_dokan")).with_file_name("dokan-shim.exe");
    assert!(
        launcher.is_file(),
        "Build the workspace so dokan-shim.exe is beside dokan.exe"
    );
    let launcher_bytes = fs::read(&launcher).unwrap();
    let console = [3, 0];
    let gui = [2, 0];
    assert_eq!(launcher_bytes[subsystem_field(&launcher_bytes)], console);
    let program = fs::read(env::current_exe().unwrap()).unwrap();
    let mut gui_program = program.clone();
    gui_program[subsystem_field(&program)].copy_from_slice(&gui);
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (file, bytes) in [
        ("release/tool.exe", program),
        ("release/tool-gui.exe", gui_program),
    ] {
        zip.start_file(file, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&bytes).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.zip", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let requests = Arc::clone(&hits);
    let app = axum::Router::new().fallback(move || {
        requests.fetch_add(1, Ordering::SeqCst);
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = tempfile::Builder::new()
        .prefix("dokan native 日本語 ")
        .tempdir()
        .unwrap();
    let root = fixture.path().join("root");
    let recipes = fixture.path().join("recipes");
    fs::create_dir(&recipes).unwrap();
    let doc = json!({
        "version": "opaque+release", "url": url, "hash": hash, "extract_dir": "release",
        "bin": [["tool.exe", "demo", "--exact installed_program_fixture --nocapture --"], ["tool-gui.exe", "demo-alias", "--exact installed_program_fixture --nocapture --"]]
    });
    for name in ["demo", "conflict"] {
        fs::write(
            recipes.join(format!("{name}.json")),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
    }
    success(cli(
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            recipes.as_os_str(),
            "--local".as_ref(),
        ],
    ));
    assert!(success(cli(&root, &["shim".as_ref(), "list".as_ref()])).is_empty());
    let installed = cli(&root, &["install".as_ref(), "local/demo".as_ref()]);
    assert!(success(installed).contains("Installed demo opaque+release"));
    let search = success(cli(&root, &["search".as_ref(), "^demo$".as_ref()]));
    assert!(search.contains("local/demo opaque+release"), "{search}");
    assert!(search.contains("(Installed)"), "{search}");
    let search_json: serde_json::Value = serde_json::from_str(&success(cli(
        &root,
        &["search".as_ref(), "^demo$".as_ref(), "--json".as_ref()],
    )))
    .unwrap();
    assert_eq!(search_json["matches"][0]["version"], "opaque+release");
    assert!(search_json["matches"][0].get("installed").is_none());
    fs::remove_file(root.join("shims/demo.exe")).unwrap();
    fs::remove_file(root.join("shims/demo-alias.exe")).unwrap();
    assert_eq!(
        success(cli(&root, &["reset".as_ref(), "demo".as_ref()])),
        "Reset demo\n"
    );
    let shimdir = root.join("shims");
    for (name, expected) in [("demo", console), ("demo-alias", gui)] {
        let bytes = fs::read(shimdir.join(format!("{name}.exe"))).unwrap();
        assert_eq!(bytes[subsystem_field(&bytes)], expected, "{name}");
    }
    assert_eq!(fs::read(&launcher).unwrap(), launcher_bytes);
    let prefix = PathBuf::from(success(cli(&root, &["prefix".as_ref(), "demo".as_ref()])).trim());
    assert_eq!(resolved(&prefix), resolved(&root.join("apps/demo/current")));
    assert!(!prefix.as_os_str().to_string_lossy().starts_with(r"\\?\"));
    assert_eq!(prefix.file_name().unwrap(), "current");
    assert!(junction::exists(&prefix).unwrap());
    let listed = success(cli(
        &root,
        &["shim".as_ref(), "list".as_ref(), "^demo$".as_ref()],
    ));
    assert!(listed.contains("Name") && listed.contains("demo"));
    assert!(!listed.contains("demo-alias"));
    let details = success(cli(
        &root,
        &["shim".as_ref(), "info".as_ref(), "DEMO".as_ref()],
    ));
    assert!(details.contains("Name") && details.contains(": demo"));
    assert!(details.contains("Source") && details.contains(": demo"));
    assert!(details.contains("Type") && details.contains("Application"));
    assert!(details.contains("Target"));
    assert!(!details.contains("Arguments"));
    assert!(!details.contains("Launcher"));
    let located = success(cli(&root, &["which".as_ref(), "DEMO".as_ref()]));
    assert_eq!(
        resolved(std::path::Path::new(located.trim())),
        resolved(&prefix.join("tool.exe"))
    );
    let invalid_pattern = cli(&root, &["shim".as_ref(), "list".as_ref(), "[".as_ref()]);
    assert!(!invalid_pattern.status.success());
    assert!(String::from_utf8_lossy(&invalid_pattern.stderr).contains("invalid shim pattern"));
    let target = env::current_exe().unwrap();
    let gui_target = prefix.join("tool-gui.exe");
    let custom_add = cli(
        &root,
        &[
            "shim".as_ref(),
            "add".as_ref(),
            "custom-demo".as_ref(),
            gui_target.as_os_str(),
            "--".as_ref(),
            "--exact".as_ref(),
            "installed_program_fixture".as_ref(),
            "--nocapture".as_ref(),
        ],
    );
    assert!(success(custom_add).contains("Added custom shim 'custom-demo'"));
    let custom = cli(
        &root,
        &["shim".as_ref(), "list".as_ref(), "^custom-demo$".as_ref()],
    );
    assert!(success(custom).contains("External"));
    let custom_info = success(cli(
        &root,
        &["shim".as_ref(), "info".as_ref(), "custom-demo".as_ref()],
    ));
    assert!(custom_info.contains("Source") && custom_info.contains("External"));
    assert!(custom_info.contains("custom-demo.exe"));
    assert!(!custom_info.contains("Arguments"));
    assert!(!custom_info.contains("Launcher"));
    let custom_verbose = success(cli(
        &root,
        &[
            "shim".as_ref(),
            "info".as_ref(),
            "custom-demo".as_ref(),
            "-v".as_ref(),
        ],
    ));
    assert!(custom_verbose.contains("Arguments"), "{custom_verbose}");
    assert!(custom_verbose.contains("Launcher"), "{custom_verbose}");
    assert!(
        custom_verbose.contains(r#""--exact" "installed_program_fixture" "--nocapture""#),
        "{custom_verbose}"
    );
    let script_target = fixture.path().join("custom-target.cmd");
    fs::write(&script_target, "@echo off\r\nexit /b 0\r\n").unwrap();
    success(cli(
        &root,
        &[
            "shim".as_ref(),
            "add".as_ref(),
            "custom-script".as_ref(),
            script_target.as_os_str(),
        ],
    ));
    assert!(shimdir.join("custom-script.cmd").is_file());
    assert!(shimdir.join("custom-script.ps1").is_file());
    success(cli(
        &root,
        &["shim".as_ref(), "rm".as_ref(), "custom-script".as_ref()],
    ));
    assert!(!shimdir.join("custom-script.cmd").exists());
    assert!(!shimdir.join("custom-script.ps1").exists());
    let custom_path = shimdir.join("custom-demo.exe");
    let bytes = fs::read(&custom_path).unwrap();
    assert_eq!(bytes[subsystem_field(&bytes)], gui);
    let report = fixture.path().join("custom-args.json");
    let output = Command::new(&custom_path)
        .env(REPORT_ENV, &report)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37));
    let actual: Vec<String> = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert_eq!(
        actual,
        ["--exact", "installed_program_fixture", "--nocapture"]
    );
    let package_conflict = cli(
        &root,
        &[
            "shim".as_ref(),
            "add".as_ref(),
            "demo".as_ref(),
            target.as_os_str(),
        ],
    );
    assert!(!package_conflict.status.success());
    let partial_remove = cli(
        &root,
        &[
            "shim".as_ref(),
            "rm".as_ref(),
            "custom-demo".as_ref(),
            "missing-custom".as_ref(),
        ],
    );
    assert!(!partial_remove.status.success());
    assert!(String::from_utf8_lossy(&partial_remove.stdout).contains("Removed custom shim"));
    assert!(String::from_utf8_lossy(&partial_remove.stderr).contains("not registered"));
    assert!(!custom_path.exists());
    for alias in ["demo", "demo-alias"] {
        let report = fixture.path().join(format!("{alias}-args.json"));
        let arguments = ["", "space value", "日本語", "quote\"inside", "trailing\\"];
        let output = Command::new(shimdir.join(format!("{alias}.exe")))
            .args(arguments)
            .env(REPORT_ENV, &report)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(37),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("installed command ran"));
        let actual: Vec<String> = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(&actual[4..], arguments);
    }
    let conflict = cli(&root, &["install".as_ref(), "local/conflict".as_ref()]);
    assert!(success(conflict).contains("Installed conflict opaque+release"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(shimdir.join("demo.exe").exists());
    let located = success(cli(&root, &["which".as_ref(), "demo".as_ref()]));
    assert_eq!(
        resolved(std::path::Path::new(located.trim())),
        resolved(&root.join("apps/conflict/current/tool.exe"))
    );
    let details = success(cli(
        &root,
        &["shim".as_ref(), "info".as_ref(), "demo".as_ref()],
    ));
    assert!(details.contains("Source") && details.contains(": conflict"));
    assert!(details.contains("Alternatives") && details.contains("demo"));
    assert!(!details.contains("Arguments"));
    assert!(!details.contains("Launcher"));
    let verbose_details = success(cli(
        &root,
        &[
            "shim".as_ref(),
            "info".as_ref(),
            "demo".as_ref(),
            "--verbose".as_ref(),
        ],
    ));
    assert!(verbose_details.contains("Arguments"), "{verbose_details}");
    assert!(verbose_details.contains("Launcher"), "{verbose_details}");
    let choose = |answer: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .arg("--root")
            .arg(&root)
            .args(["shim", "alter", "demo"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(answer).unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(!choose(b"0\n").status.success());
    assert!(!choose(b"").status.success());
    assert!(success(choose(b"\n")).contains("already uses 'conflict'"));
    let output = choose(b"2\n");
    let choices = String::from_utf8_lossy(&output.stderr);
    assert!(
        choices.contains("1) conflict") && choices.contains("2) demo"),
        "{choices}"
    );
    success(output);
    let located = success(cli(&root, &["which".as_ref(), "demo".as_ref()]));
    assert_eq!(
        resolved(std::path::Path::new(located.trim())),
        resolved(&prefix.join("tool.exe"))
    );
    success(cli(
        &root,
        &[
            "shim".as_ref(),
            "alter".as_ref(),
            "demo".as_ref(),
            "--provider".as_ref(),
            "conflict".as_ref(),
        ],
    ));
    success(cli(&root, &["uninstall".as_ref(), "demo".as_ref()]));
    for alias in ["demo", "demo-alias"] {
        assert!(shimdir.join(format!("{alias}.exe")).exists());
        assert!(shimdir.join(format!("{alias}.shim")).exists());
    }
    assert!(!prefix.parent().unwrap().exists());
    success(cli(&root, &["uninstall".as_ref(), "conflict".as_ref()]));
    for alias in ["demo", "demo-alias"] {
        assert!(!shimdir.join(format!("{alias}.exe")).exists());
        assert!(!shimdir.join(format!("{alias}.shim")).exists());
    }
    assert_eq!(
        success(cli(&root, &["list".as_ref()])),
        "No apps installed\n"
    );
    assert!(root.join("cache/artifacts").exists());
    success(cli(&root, &["install".as_ref(), "local/conflict".as_ref()]));
    assert!(shimdir.join("demo.exe").exists());
    success(cli(&root, &["uninstall".as_ref(), "conflict".as_ref()]));
    server.abort();
    let foreign_add = cli(
        &root,
        &[
            "shim".as_ref(),
            "add".as_ref(),
            "custom-foreign".as_ref(),
            target.as_os_str(),
        ],
    );
    success(foreign_add);
    let foreign_config = shimdir.join("custom-foreign.shim");
    let owned_config = fs::read(&foreign_config).unwrap();
    fs::write(&foreign_config, b"foreign edit").unwrap();
    let foreign_remove = cli(
        &root,
        &["shim".as_ref(), "rm".as_ref(), "custom-foreign".as_ref()],
    );
    assert!(!foreign_remove.status.success());
    assert_eq!(fs::read(&foreign_config).unwrap(), b"foreign edit");
    assert!(shimdir.join("custom-foreign.exe").exists());
    fs::write(&foreign_config, owned_config).unwrap();
    success(cli(
        &root,
        &["shim".as_ref(), "rm".as_ref(), "custom-foreign".as_ref()],
    ));
    assert!(!shimdir.join("custom-foreign.exe").exists());
}

/// Extensionless Python bins defer interpreter lookup until the shim is launched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extensionless_python_bin_uses_native_shim_and_rejects_shebang_arguments() {
    let fixture = tempfile::Builder::new()
        .prefix("dokan python shims with spaces ")
        .tempdir()
        .unwrap();
    let root = fixture.path().join("root with spaces");
    let caller_bin = fixture.path().join("caller-bin");
    fs::create_dir(&caller_bin).unwrap();
    let cwd = fixture.path().join("cwd");
    fs::create_dir(&cwd).unwrap();
    fs::write(cwd.join("python3.exe"), b"fake interpreter").unwrap();
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in [
        ("tool", b"#!/usr/bin/env python3\n".as_slice()),
        ("unsupported", b"#!/usr/bin/env python3 -u\n".as_slice()),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.zip", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(move || {
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let recipes = fixture.path().join("recipes");
    fs::create_dir(&recipes).unwrap();
    for (name, bin) in [
        (
            "python-bin",
            json!([["tool", "python-alias", "\"fixed words\""]]),
        ),
        ("bad-python-bin", json!([["unsupported", "bad-alias"]])),
    ] {
        fs::write(
            recipes.join(format!("{name}.json")),
            serde_json::to_vec(&json!({
                "version":"1", "url":url, "hash":hash, "bin":bin
            }))
            .unwrap(),
        )
        .unwrap();
    }
    success(cli_with_path(
        &root,
        &caller_bin,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            recipes.as_os_str(),
            "--local".as_ref(),
        ],
    ));
    success(cli_with_path(
        &root,
        &caller_bin,
        &["install".as_ref(), "local/python-bin".as_ref()],
    ));
    let bytes = fs::read(root.join("shims/python-alias.shim")).unwrap();
    let (pairs, remainder) = bytes.as_chunks::<2>();
    assert!(remainder.is_empty());
    let units: Vec<_> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let config = dokan_shim::parse_config(&units).unwrap();
    assert_eq!(
        PathBuf::from(std::ffi::OsString::from_wide(config.target)),
        PathBuf::from(":python3")
    );
    let prefix = String::from_utf16(config.prefix).unwrap();
    let script = PathBuf::from(resolved(&root))
        .join("apps")
        .join("python-bin")
        .join("current")
        .join("tool");
    assert_eq!(prefix, format!("\"{}\" \"fixed words\"", script.display()));
    let shim = root.join("shims/python-alias.exe");
    let report = fixture.path().join("python-argv.json");
    let missing = Command::new(&shim)
        .current_dir(&cwd)
        .env("PATH", &caller_bin)
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let missing_error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        missing_error.contains("Python") && missing_error.contains("PATH"),
        "{missing_error}"
    );

    fs::write(caller_bin.join("python.exe"), b"invalid interpreter").unwrap();
    fs::copy(env::current_exe().unwrap(), caller_bin.join("python3.exe")).unwrap();
    let verify_runtime_python = || {
        let output = Command::new(&shim)
            .current_dir(&cwd)
            .env("PATH", &caller_bin)
            .env(REPORT_ENV, &report)
            .args(["--exact", "installed_program_fixture", "--nocapture"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(37), "{output:?}");
        let actual: Vec<String> = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        fs::remove_file(&report).unwrap();
        assert_eq!(actual[0], script.to_string_lossy().into_owned());
        assert_eq!(
            &actual[1..],
            [
                "fixed words",
                "--exact",
                "installed_program_fixture",
                "--nocapture"
            ]
        );
    };
    verify_runtime_python();

    fs::rename(
        caller_bin.join("python3.exe"),
        caller_bin.join("python.exe"),
    )
    .unwrap();
    verify_runtime_python();
    let rejected = cli_with_path(
        &root,
        &caller_bin,
        &["install".as_ref(), "local/bad-python-bin".as_ref()],
    );
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("unsupported resolved command extension"),
        "{rejected:?}"
    );
    assert!(!root.join("shims/bad-alias.exe").exists());
    server.abort();
}
