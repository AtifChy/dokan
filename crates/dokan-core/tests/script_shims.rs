#![cfg(windows)]
use std::{
    env, fs,
    io::{Cursor, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

use dokan_core::{
    Architecture, CancellationToken, InstallOptions, InstallStore, PortableInstaller, ProxyPolicy,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Find only engines explicitly present in the test caller's search path.
fn engines() -> Vec<PathBuf> {
    let path = env::var_os("PATH").unwrap();
    let found: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|name| {
            env::split_paths(&path)
                .map(|directory| directory.join(name))
                .find(|path| path.is_file())
        })
        .collect();
    assert!(!found.is_empty());
    found
}

/// Keep all generated paths literal in PowerShell command source.
fn literal(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

/// Exercise script wrappers through both shells and retain external files after removal.
#[tokio::test]
async fn owned_script_shims_forward_pipeline_arguments_exit_codes_and_external_references() {
    let ps = r#"param()
$Values = @($args)
[IO.File]::WriteAllText($env:DOKAN_WRAPPER_REPORT, (ConvertTo-Json -InputObject @{ arguments=@($Values); input=@($input) } -Compress -Depth 10))
[Console]::WriteLine('wrapper output')
exit 37
"#;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("tools/script.ps1", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(ps.as_bytes()).unwrap();
    zip.start_file("tools/script.cmd", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"@echo off\r\n@echo batch output\r\n@exit /b 29\r\n")
        .unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let body = bytes.clone();
    let router = axum::Router::new().fallback(move || {
        let body = body.clone();
        async move { body }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for engine in engines() {
        let fixture = tempfile::Builder::new()
            .prefix("dokan wrappers 日本語 ")
            .tempdir()
            .unwrap();
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let outside = fixture.path().join("external");
        fs::create_dir(&outside).unwrap();
        let external = outside.join("external.ps1");
        fs::write(&external, ps).unwrap();
        let source = fixture.path().join("wrappers.json");
        fs::write(&source, serde_json::to_vec(&json!({"version":"1", "url":format!("http://{address}/app.zip"), "hash":hex::encode(Sha256::digest(&bytes)),
            "bin":[["tools/script.ps1","payload-alias","\"fixed words\" \"\" \"$persist_dir\""], ["tools/script.cmd","batch-alias"], [external,"absolute-alias"], ["external.ps1","search-alias"]]
        })).unwrap()).unwrap();
        let mut options = InstallOptions::new(Architecture::X64);
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.powershell = Some(engine.clone());
        options.shim_launcher = env::current_exe()
            .unwrap()
            .ancestors()
            .skip(1)
            .map(|directory| directory.join("dokan-shim.exe"))
            .find(|candidate| candidate.is_file());
        assert!(
            options.shim_launcher.is_some(),
            "build the workspace before running script_shims"
        );
        options.environment = env::vars_os()
            .filter(|(key, _)| !key.eq_ignore_ascii_case("PATH"))
            .collect();
        let mut paths = vec![outside];
        paths.extend(env::split_paths(&env::var_os("PATH").unwrap()));
        options
            .environment
            .push(("PATH".into(), env::join_paths(paths).unwrap()));
        let mut runner = PortableInstaller::new(options).unwrap();
        let installed = runner
            .install(&root, vec![source.clone()], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            installed
                .record
                .shims
                .iter()
                .map(|shim| shim.external)
                .collect::<Vec<_>>(),
            [false, false, true, true]
        );
        for shim in &installed.record.shims {
            assert_eq!(shim.wrappers.len(), 2);
        }
        let report = fixture.path().join("report.json");
        let output = Command::new(&engine)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(format!(
                "@('pipe-one', '日本語') | & {} 'tail' 'two words'; exit $LASTEXITCODE",
                literal(&root.shims().join("payload-alias.ps1"))
            ))
            .env("DOKAN_WRAPPER_REPORT", &report)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(37), "{output:?}");
        let values: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert_eq!(
            values["arguments"],
            json!([
                "fixed words",
                "",
                dunce::simplified(&root.persist().join("wrappers")).to_string_lossy(),
                "tail",
                "two words"
            ])
        );
        assert_eq!(values["input"], json!(["pipe-one", "日本語"]));
        for alias in [
            "payload-alias",
            "absolute-alias",
            "search-alias",
            "batch-alias",
        ] {
            let output = Command::new(env::var_os("COMSPEC").unwrap())
                .raw_arg(format!(
                    "/d /s /c \"\"{}\" tail \"two words\"\"",
                    dunce::simplified(&root.shims().join(format!("{alias}.cmd"))).display()
                ))
                .env("DOKAN_WRAPPER_REPORT", &report)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(if alias == "batch-alias" { 29 } else { 37 }),
                "{alias}: {output:?}"
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(if alias == "batch-alias" {
                    "batch output"
                } else {
                    "wrapper output"
                })
            );
            if alias == "absolute-alias" || alias == "search-alias" {
                let values: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
                assert_eq!(values["arguments"], json!(["tail", "two words"]));
            }
        }
        let foreign = root.shims().join("payload-alias.cmd");
        let backup = fixture.path().join("owned-wrapper.cmd");
        fs::rename(&foreign, &backup).unwrap();
        fs::write(&foreign, b"foreign replacement").unwrap();
        assert!(
            runner
                .uninstall(&root, "wrappers", false, &CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign replacement");
        assert!(root.shims().join("absolute-alias.exe").is_file());
        fs::remove_file(&foreign).unwrap();
        fs::rename(backup, foreign).unwrap();
        let mut document: Value = serde_json::from_slice(&fs::read(&source).unwrap()).unwrap();
        document["version"] = json!("2");
        document["bin"] = json!([["tools/script.ps1", "updated-alias"]]);
        fs::write(&source, serde_json::to_vec(&document).unwrap()).unwrap();
        let update = runner
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::Package(
                    "wrappers".parse().unwrap(),
                )],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(update.failed_requests(), 0, "{update:?}");
        assert!(!root.shims().join("payload-alias.cmd").exists());
        assert!(!root.shims().join("absolute-alias.exe").exists());
        assert!(root.shims().join("updated-alias.ps1").is_file());
        runner
            .uninstall(&root, "wrappers", false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(external).unwrap(), ps);
        assert_eq!(fs::read_dir(root.shims()).unwrap().count(), 0);
    }
    server.abort();
}
