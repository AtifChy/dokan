#![cfg(windows)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use dokan_core::{
    CancellationToken, PowerShellError, PowerShellExecutionPolicy, PowerShellScript,
    ProcessFailure, ProcessLimits, run_powershell,
};
use tempfile::TempDir;
use tokio::{io::AsyncReadExt, net::TcpListener};

const SCRIPT_FILE: &str = "fixture with spaces 日本語.ps1";
const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];

fn engines() -> Vec<PathBuf> {
    let path = env::var_os("PATH").expect("PowerShell tests require PATH");
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .into_iter()
        .filter_map(|name| {
            env::split_paths(&path)
                .map(|directory| directory.join(name))
                .find(|candidate| candidate.is_file())
                .map(|candidate| {
                    fs::canonicalize(candidate).expect("resolve PowerShell executable")
                })
        })
        .collect();
    assert!(
        !engines.is_empty(),
        "PowerShell tests require powershell.exe or pwsh.exe on PATH"
    );
    engines
}

fn script(engine: &Path, root: &Path, source: &str) -> PowerShellScript {
    let path = root.join(SCRIPT_FILE);
    let mut bytes = UTF8_BOM.to_vec();
    bytes.extend_from_slice(source.as_bytes());
    fs::write(&path, bytes).unwrap();
    let mut script = PowerShellScript::new(engine.to_owned(), path, root.to_owned());
    script.environment = env::vars_os().collect();
    script.execution_policy = PowerShellExecutionPolicy::Bypass;
    script
}

fn limits() -> ProcessLimits {
    ProcessLimits {
        timeout: Duration::from_secs(30),
        ..ProcessLimits::default()
    }
}

#[tokio::test]
async fn powershell_file_arguments_and_unicode_paths_are_literal() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let mut script = script(
            &engine,
            root.path(),
            r#"param([string] $Text)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$report = @{
    value = $Text
    directory = (Get-Location).ProviderPath
    custom = $env:DOKAN_TEST_VALUE
    edition = $PSVersionTable.PSEdition
}
[Console]::WriteLine(($report | ConvertTo-Json -Compress))
"#,
        );
        let value = "spaces 日本語 $version $(throw 'data') \"quoted\"";
        script.args.push(value.into());
        script
            .environment
            .push(("DOKAN_TEST_VALUE".into(), "explicit value".into()));
        let output = run_powershell(script, limits(), &CancellationToken::new())
            .await
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout.tail).unwrap();
        assert_eq!(report["value"], value);
        assert_eq!(report["custom"], "explicit value");
        assert!(matches!(
            report["edition"].as_str(),
            Some("Desktop" | "Core")
        ));
        assert_eq!(
            fs::canonicalize(report["directory"].as_str().unwrap()).unwrap(),
            fs::canonicalize(root.path()).unwrap(),
        );
    }
}

#[tokio::test]
async fn powershell_executes_whole_multiline_files_without_expanding_literal_text() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let script = script(
            &engine,
            root.path(),
            r#"[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$value = @'
first line
literal $version $(throw 'not evaluated')
日本語
'@
[Console]::Write($value)
"#,
        );
        let output = run_powershell(script, limits(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout.tail)
                .unwrap()
                .replace("\r\n", "\n"),
            "first line\nliteral $version $(throw 'not evaluated')\n日本語",
        );
    }
}

#[tokio::test]
async fn powershell_terminating_errors_and_explicit_exit_codes_remain_failures() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        for (source, code) in [("throw 'synthetic failure'", 1), ("exit 23", 23)] {
            let error = run_powershell(
                script(&engine, root.path(), source),
                limits(),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
            let PowerShellError::Process(error) = error else {
                panic!("expected a process failure")
            };
            assert!(
                matches!(error.failure, ProcessFailure::Exit { status } if status.code() == Some(code))
            );
            assert_eq!(error.output.status.unwrap().code(), Some(code));
            assert!(error.cleanup_failures.is_empty());
            if code == 1 {
                assert!(!error.output.stderr.tail.is_empty());
            }
        }
    }
}

#[tokio::test]
async fn powershell_cancellation_terminates_a_running_script() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut script = script(
            &engine,
            root.path(),
            r#"$client = [System.Net.Sockets.TcpClient]::new('127.0.0.1', [int]$env:DOKAN_TEST_PORT)
$stream = $client.GetStream()
$stream.WriteByte(1)
[System.Threading.Thread]::Sleep([System.Threading.Timeout]::Infinite)
"#,
        );
        script.environment.push((
            "DOKAN_TEST_PORT".into(),
            listener.local_addr().unwrap().port().to_string().into(),
        ));
        let cancel = CancellationToken::new();
        let mut running = Box::pin(run_powershell(script, limits(), &cancel));
        let (mut connection, _) = tokio::select! {
            ready = listener.accept() => ready.unwrap(),
            result = &mut running => panic!("PowerShell exited before readiness: {result:?}"),
        };
        assert_eq!(connection.read_u8().await.unwrap(), 1);
        cancel.cancel();
        let PowerShellError::Process(error) = running.await.unwrap_err() else {
            panic!("expected process cancellation")
        };
        assert!(matches!(error.failure, ProcessFailure::Cancelled));
        assert!(error.cleanup_failures.is_empty(), "{error:?}");
    }
}
