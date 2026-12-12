#![cfg(windows)]
use std::{
    env,
    ffi::OsString,
    fs,
    io::{Cursor, Write},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};
use sha2::Digest;

const LOG: &str = "DOKAN_CLI_INSTALL_FEATURE_LOG";

/// Run only the explicitly selected inert installer child, never another test suite.
#[test]
fn native_installer_fixture() {
    let Some(log) = env::var_os(LOG) else { return };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    file.write_all(b"native-file|").unwrap();
    std::process::exit(0);
}

/// Test every available supported engine without changing the parent's search path.
fn engines() -> Vec<PathBuf> {
    let path = env::var_os("PATH").unwrap();
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|name| {
            env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|path| path.is_absolute() && path.is_file())
        })
        .collect();
    assert!(!engines.is_empty());
    engines
}

/// Invoke the real CLI with an explicit engine, temporary root and child-only configuration.
fn cli(root: &Path, engine: &Path, log: &Path, args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(root)
        .arg("--powershell")
        .arg(engine)
        .args(args)
        .env(LOG, log)
        .env("NO_PROXY", "*")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("RUST_LOG")
        .env_remove("DOKAN_ROOT")
        .output()
        .unwrap()
}

/// Keep a failed binary operation's captured diagnostics in the assertion.
fn success(output: Output) {
    assert!(output.status.success(), "{output:?}");
}

/// Exercise native and PowerShell installer files, explicit engines and owned wrappers through the CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_installs_updates_and_removes_installer_files_and_script_external_shims() {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let files:Vec<(&str,Vec<u8>)> = vec![
        ("setup.exe", fs::read(env::current_exe().unwrap()).unwrap()),
        ("setup.ps1", br#"param($requestedVersion, $directory)
if ($requestedVersion -ne $version -or $directory -ne $dir) { throw 'installer substitutions failed' }
[IO.File]::AppendAllText($env:DOKAN_CLI_INSTALL_FEATURE_LOG, "ps-file-$requestedVersion|")
"#.to_vec()),
        ("remove.ps1", br#"param($requestedVersion)
[IO.File]::AppendAllText($env:DOKAN_CLI_INSTALL_FEATURE_LOG, "remove-file-$requestedVersion|")
"#.to_vec()),
        ("tool.ps1", br#"param()
[IO.File]::WriteAllText($env:DOKAN_WRAPPER_REPORT, (ConvertTo-Json -InputObject @{arguments=@($args); input=@($input)} -Depth 8 -Compress))
exit 37
"#.to_vec()),
        ("tool.cmd", b"@echo off\r\n@exit /b 29\r\n".to_vec()),
    ];
    for (name, bytes) in files {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(&bytes).unwrap();
    }
    let bytes = archive.finish().unwrap().into_inner();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.zip", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(move || {
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for engine in engines() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("root");
        let log = fixture.path().join("order.txt");
        let report = fixture.path().join("arguments.json");
        let external = fixture.path().join("external.ps1");
        fs::write(&external, "exit 43").unwrap();
        let manifest = fixture.path().join("app.json");
        let edition = if engine.file_name().unwrap().eq_ignore_ascii_case("pwsh.exe") {
            "Core"
        } else {
            "Desktop"
        };
        let mut document = json!({"version":"1", "url":url, "hash":hash,
            "pre_install":format!("if ($PSVersionTable.PSEdition -ne '{edition}') {{ throw 'wrong selected engine' }}"),
            "installer":{"file":"setup.exe", "args":["--exact", "native_installer_fixture", "--nocapture"],
                "script":"[IO.File]::AppendAllText($env:DOKAN_CLI_INSTALL_FEATURE_LOG, \"install-script-$version|\")"},
            "uninstaller":{"file":"remove.ps1", "args":"$version", "script":"[IO.File]::AppendAllText($env:DOKAN_CLI_INSTALL_FEATURE_LOG, \"remove-script-$version|\")"},
            "bin":[["tool.ps1","script-alias","\"fixed words\""],["tool.cmd","batch-alias"],[external,"external-alias"]]
        });
        fs::write(&manifest, serde_json::to_vec(&document).unwrap()).unwrap();
        success(cli(
            &root,
            &engine,
            &log,
            &["install".as_ref(), manifest.as_os_str()],
        ));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "native-file|install-script-1|"
        );
        assert!(!root.join("apps/app/current/setup.exe").exists());
        let bytes = fs::read(root.join("shims/script-alias.shim")).unwrap();
        assert_eq!(bytes.len() % 2, 0);
        let (pairs, remainder) = bytes.as_chunks::<2>();
        assert!(remainder.is_empty());
        let units: Vec<_> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        let config = dokan_shim::parse_config(&units).unwrap();
        assert_eq!(
            PathBuf::from(OsString::from_wide(config.target)),
            fs::canonicalize(&engine).unwrap()
        );
        let wrapper = root
            .join("shims/script-alias.ps1")
            .display()
            .to_string()
            .replace('\'', "''");
        let result = Command::new(&engine)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(format!(
                "@('one', 'two') | & '{wrapper}' 'three'; exit $LASTEXITCODE"
            ))
            .env("DOKAN_WRAPPER_REPORT", &report)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(37), "{result:?}");
        let forwarded: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert_eq!(forwarded["arguments"], json!(["fixed words", "three"]));
        assert_eq!(forwarded["input"], json!(["one", "two"]));
        for (alias, code) in [
            ("script-alias", 37),
            ("batch-alias", 29),
            ("external-alias", 43),
        ] {
            let output = Command::new(env::var_os("COMSPEC").unwrap())
                .raw_arg(format!(
                    "/d /s /c \"\"{}\"\"",
                    root.join(format!("shims/{alias}.cmd")).display()
                ))
                .env("DOKAN_WRAPPER_REPORT", &report)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(code), "{alias}: {output:?}");
        }
        document["version"] = json!("2");
        document["installer"]["file"] = json!("setup.ps1");
        document["installer"]["args"] = json!(["$version", "$dir"]);
        fs::write(&manifest, serde_json::to_vec(&document).unwrap()).unwrap();
        success(cli(
            &root,
            &engine,
            &log,
            &["update".as_ref(), "app".as_ref()],
        ));
        success(cli(
            &root,
            &engine,
            &log,
            &["uninstall".as_ref(), "app".as_ref()],
        ));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "native-file|install-script-1|remove-file-1|remove-script-1|ps-file-2|install-script-2|remove-file-2|remove-script-2|"
        );
        assert_eq!(fs::read_to_string(&external).unwrap(), "exit 43");
        assert_eq!(fs::read_dir(root.join("shims")).unwrap().count(), 0);
    }
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_file_path_uses_validated_installed_payload_and_rejects_payload_links() {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    archive
        .start_file("known.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    archive.write_all(b"known").unwrap();
    archive
        .start_file("7z.exe", zip::write::SimpleFileOptions::default())
        .unwrap();
    archive.write_all(b"7zip").unwrap();
    let bytes = archive.finish().unwrap().into_inner();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/payload.zip", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(move || {
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for engine in engines() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("root");
        let log = fixture.path().join("order.txt");
        let first = fixture.path().join("7zip.json");
        fs::write(
            &first,
            serde_json::to_vec(&json!({
                "version": "1",
                "url": url.clone(),
                "hash": hash.clone()
            }))
            .unwrap(),
        )
        .unwrap();
        success(cli(
            &root,
            &engine,
            &log,
            &["install".as_ref(), first.as_os_str()],
        ));

        let outside = fixture.path().join("outside");
        fs::create_dir(&outside).unwrap();
        junction::create(&outside, root.join("apps/7zip/current/escape")).unwrap();
        let report = fixture.path().join("paths.txt");
        let report_literal = report.display().to_string().replace('\'', "''");
        let second = fixture.path().join("second.json");
        fs::write(
            &second,
            serde_json::to_vec(&json!({
                "version": "1",
                "url": url.clone(),
                "hash": hash.clone(),
                "pre_install": format!(
                    "$known = Get-AppFilePath '7zip' 'known.txt'; $escaped = Get-AppFilePath '7zip' 'escape/secret.txt'; $helpers = @('7zip', 'Aria2', '7zip') | Get-HelperPath; $missing = Get-HelperPath 'Aria2'; [IO.File]::WriteAllLines('{report_literal}', @($known, [string]$escaped) + @($helpers) + @([string]$missing))"
                )
            }))
            .unwrap(),
        )
        .unwrap();
        success(cli(
            &root,
            &engine,
            &log,
            &["install".as_ref(), second.as_os_str()],
        ));
        let paths: Vec<_> = fs::read_to_string(report)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert!(Path::new(&paths[0]).is_file(), "{}", paths[0]);
        assert!(paths[0].contains("generations"));
        assert!(paths[1].is_empty(), "{}", paths[1]);
        assert!(paths[2].trim_end().ends_with("7z.exe"), "{:?}", paths);
        assert_eq!(paths[3], paths[2], "{paths:?}");
        assert!(paths[4].is_empty(), "{paths:?}");
        junction::delete(root.join("apps/7zip/current/escape")).unwrap();
        let current = root.join("apps/7zip/current");
        junction::delete(&current).unwrap();
        fs::remove_dir(&current).unwrap();
        junction::create(&outside, &current).unwrap();
        let rejected = cli(&root, &engine, &log, &["list".as_ref()]);
        assert!(!rejected.status.success(), "{rejected:?}");
        junction::delete(current).unwrap();
    }
    server.abort();
}

/// Reject missing explicit engines before creating state or selecting a fallback engine.
#[test]
fn invalid_explicit_engine_fails_before_root_creation() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let output = cli(
        &root,
        &fixture.path().join("missing.exe"),
        &fixture.path().join("unused"),
        &["install".as_ref(), "missing-package".as_ref()],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot use PowerShell executable"));
    assert!(!root.exists());
}

/// Native Inno extraction installs verified payloads without launching setup or a script engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_extracts_inno_payload_without_powershell() {
    let bytes = hex::decode(
        include_str!("../../dokan-core/tests/fixtures/inno/solid.hex")
            .split_whitespace()
            .collect::<String>(),
    )
    .unwrap();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/setup.exe", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(move || {
        let bytes = bytes.clone();
        async move { bytes }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let manifest = fixture.path().join("inno.json");
    fs::write(
        &manifest,
        serde_json::to_vec(
            &json!({"version":"1","url":url,"hash":hash,"innosetup":true,"extract_dir":"bin"}),
        )
        .unwrap(),
    )
    .unwrap();
    let run = |action: &str, operand: &std::ffi::OsStr| {
        Command::new(env!("CARGO_BIN_EXE_dokan"))
            .arg("--root")
            .arg(&root)
            .arg(action)
            .arg(operand)
            .env("PATH", "")
            .env("NO_PROXY", "*")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("RUST_LOG")
            .env_remove("DOKAN_ROOT")
            .output()
            .unwrap()
    };
    success(run("install", manifest.as_os_str()));
    assert_eq!(
        fs::read(root.join("apps/inno/current/tool.txt")).unwrap(),
        b"dokan-inno-payload\n"
    );
    success(run("uninstall", "inno".as_ref()));
    assert!(!root.join("apps/inno").exists());
    server.abort();
}
