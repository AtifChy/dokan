#![cfg(windows)]

use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use dokan_core::{CancellationToken, ProcessCommand, ProcessFailure, ProcessLimits, run_process};
use tempfile::TempDir;
use tokio::{io::AsyncReadExt, net::TcpListener};

const MODE: &str = "DOKAN_PROCESS_FIXTURE";
const ADDRESS: &str = "DOKAN_PROCESS_READY";
const GUARD: &str = "DOKAN_PROCESS_GUARD";
const WORKER: &str = "process_worker_fixture";
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

fn request(directory: &Path, mode: &str) -> ProcessCommand {
    let mut request = ProcessCommand::new(env::current_exe().unwrap(), directory.to_owned());
    request.args = ["--exact", WORKER, "--nocapture", "--quiet"]
        .map(Into::into)
        .into();
    request.environment.push((MODE.into(), mode.into()));
    request
        .environment
        .push(("SystemRoot".into(), env::var_os("SystemRoot").unwrap()));
    request
}

fn limits() -> ProcessLimits {
    ProcessLimits {
        timeout: TEST_TIMEOUT,
        ..ProcessLimits::default()
    }
}

#[test]
fn process_worker_fixture() {
    let Ok(mode) = env::var(MODE) else {
        return;
    };
    match mode.as_str() {
        "report" => {
            let mut input = [0; 1];
            let report = serde_json::json!({
                "args": env::args().skip(1).collect::<Vec<_>>(),
                "directory": env::current_dir().unwrap(),
                "custom": env::var("CUSTOM").unwrap(),
                "inherited_path": env::var_os("PATH").is_some(),
                "stdin_closed": std::io::stdin().read(&mut input).unwrap() == 0,
            });
            println!("{report}");
            eprintln!("worker stderr");
            std::process::exit(0);
        }
        "flood" => {
            let mut out = std::io::stdout().lock();
            let mut err = std::io::stderr().lock();
            for _ in 0..128 {
                out.write_all(&[b'o'; 1024]).unwrap();
                err.write_all(&[b'e'; 1024]).unwrap();
            }
            out.write_all(b"stdout-end").unwrap();
            err.write_all(b"stderr-end").unwrap();
            std::process::exit(0);
        }
        "failure" => {
            eprintln!("failure details");
            std::process::exit(23);
        }
        "tree" => {
            let _child = Command::new(env::current_exe().unwrap())
                .args(["--exact", WORKER, "--nocapture", "--quiet"])
                .env_clear()
                .env(MODE, "hold")
                .env(ADDRESS, env::var_os(ADDRESS).unwrap())
                .env(GUARD, env::var_os(GUARD).unwrap())
                .env("SystemRoot", env::var_os("SystemRoot").unwrap())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            std::process::exit(0);
        }
        "hold" => {
            let _guard = env::var_os(GUARD).map(|path| {
                let guard = File::open(path).unwrap();
                guard.lock().unwrap();
                guard
            });
            let _connection = env::var(ADDRESS).ok().map(|address| {
                let mut connection = std::net::TcpStream::connect(address).unwrap();
                connection.write_all(b"ready").unwrap();
                connection
            });
            loop {
                std::thread::park();
            }
        }
        _ => panic!("unknown process fixture"),
    }
}

#[tokio::test]
async fn explicit_arguments_environment_and_directory_are_preserved() {
    let directory = TempDir::new().unwrap();
    let mut command = request(directory.path(), "report");
    let arguments = [
        "argument with spaces",
        "quotes\"and'",
        "日本語",
        "line\nfeed",
        "",
    ];
    command.args.extend(arguments.map(Into::into));
    command
        .environment
        .push(("CUSTOM".into(), "a value".into()));
    let output = run_process(&command, limits(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(output.status.unwrap().success());
    let text = String::from_utf8(output.stdout.tail).unwrap();
    let report: serde_json::Value = serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
    let args = report["args"].as_array().unwrap();
    assert_eq!(
        &args[args.len() - arguments.len()..],
        arguments.map(serde_json::Value::from)
    );
    assert_eq!(report["custom"], "a value");
    assert_eq!(report["inherited_path"], false);
    assert_eq!(report["stdin_closed"], true);
    assert_eq!(
        fs::canonicalize(report["directory"].as_str().unwrap()).unwrap(),
        fs::canonicalize(directory.path()).unwrap(),
    );
    assert_eq!(output.stderr.tail, b"worker stderr\n");
}

#[tokio::test]
async fn nonzero_success_codes_and_literal_windows_arguments_are_explicit() {
    let directory = TempDir::new().unwrap();
    let mut command = request(directory.path(), "failure");
    command.success_codes.push(23);
    let output = run_process(&command, limits(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(output.status.unwrap().code(), Some(23));
    assert_eq!(output.stderr.tail, b"failure details\n");
    let mut command = request(directory.path(), "report");
    command
        .environment
        .push(("CUSTOM".into(), "literal".into()));
    command.args.clear();
    command.raw_args = Some(
        format!("--exact {WORKER} --nocapture --quiet \"argument with spaces\" \"\" 日本語").into(),
    );
    let output = run_process(&command, limits(), &CancellationToken::new())
        .await
        .unwrap();
    let text = String::from_utf8(output.stdout.tail).unwrap();
    let report: serde_json::Value = serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
    let args = report["args"].as_array().unwrap();
    assert_eq!(
        &args[args.len() - 3..],
        [
            serde_json::json!("argument with spaces"),
            serde_json::json!(""),
            serde_json::json!("日本語")
        ]
    );
    command.args.push("ambiguous".into());
    assert!(matches!(
        run_process(&command, limits(), &CancellationToken::new())
            .await
            .unwrap_err()
            .failure,
        ProcessFailure::Options { .. }
    ));
}

#[tokio::test]
async fn both_streams_are_drained_with_bounded_suffixes() {
    let directory = TempDir::new().unwrap();
    let command = request(directory.path(), "flood");
    let output = run_process(
        &command,
        ProcessLimits {
            tail_bytes: 10,
            ..limits()
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(output.stdout.tail, b"stdout-end");
    assert_eq!(output.stderr.tail, b"stderr-end");
    assert!(output.stdout.bytes_read >= 128 * 1024 + 10);
    assert_eq!(output.stderr.bytes_read, 128 * 1024 + 10);
    assert!(output.stdout.truncated());
    assert!(output.stderr.truncated());
}

#[tokio::test]
async fn failure_exit_codes_and_output_are_retained() {
    let directory = TempDir::new().unwrap();
    let error = run_process(
        &request(directory.path(), "failure"),
        limits(),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error.failure, ProcessFailure::Exit { status } if status.code() == Some(23)));
    assert_eq!(error.output.stderr.tail, b"failure details\n");
    assert_eq!(error.output.status.unwrap().code(), Some(23));
    assert!(error.cleanup_failures.is_empty());
}

#[tokio::test]
async fn output_budget_failure_terminates_the_worker_and_keeps_bounded_tails() {
    let directory = TempDir::new().unwrap();
    let error = run_process(
        &request(directory.path(), "flood"),
        ProcessLimits {
            max_output_bytes: 1024,
            tail_bytes: 32,
            ..limits()
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error.failure,
        ProcessFailure::OutputLimit { limit: 1024 }
    ));
    assert!(error.output.stdout.tail.len() <= 32);
    assert!(error.output.stderr.tail.len() <= 32);
    assert!(error.cleanup_failures.is_empty(), "{error:?}");
}

#[tokio::test]
async fn timeout_terminates_the_worker_and_preserves_its_reason() {
    let directory = TempDir::new().unwrap();
    let error = run_process(
        &request(directory.path(), "hold"),
        ProcessLimits {
            timeout: Duration::from_secs(1),
            ..limits()
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error.failure, ProcessFailure::Timeout));
    assert!(error.cleanup_failures.is_empty(), "{error:?}");
    assert!(error.output.status.is_some());
}

#[tokio::test]
async fn cancellation_cleans_descendants_after_the_parent_exits() {
    let directory = TempDir::new().unwrap();
    let guard = directory.path().join("child.lock");
    File::create(&guard).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut command = request(directory.path(), "tree");
    command.environment.extend([
        (
            ADDRESS.into(),
            listener.local_addr().unwrap().to_string().into(),
        ),
        (GUARD.into(), guard.as_os_str().to_owned()),
    ]);
    let cancel = CancellationToken::new();
    let mut running = Box::pin(run_process(&command, limits(), &cancel));
    let (mut connection, _) = tokio::select! {
        ready = listener.accept() => ready.unwrap(),
        result = &mut running => panic!("worker exited before descendant readiness: {result:?}"),
    };
    let mut ready = [0; 5];
    connection.read_exact(&mut ready).await.unwrap();
    assert_eq!(&ready, b"ready");
    assert!(File::open(&guard).unwrap().try_lock().is_err());
    cancel.cancel();
    let error = running.await.unwrap_err();
    assert!(matches!(error.failure, ProcessFailure::Cancelled));
    assert!(error.cleanup_failures.is_empty(), "{error:?}");
    let mut remaining = Vec::new();
    let _ = tokio::time::timeout(TEST_TIMEOUT, connection.read_to_end(&mut remaining))
        .await
        .unwrap();
    File::open(&guard).unwrap().try_lock().unwrap();
}

#[tokio::test]
async fn dropping_execution_kills_the_owned_worker() {
    let directory = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut command = request(directory.path(), "hold");
    command.environment.push((
        ADDRESS.into(),
        listener.local_addr().unwrap().to_string().into(),
    ));
    let cancel = CancellationToken::new();
    let mut running = Box::pin(run_process(&command, limits(), &cancel));
    let (mut connection, _) = tokio::select! {
        ready = listener.accept() => ready.unwrap(),
        result = &mut running => panic!("worker exited before readiness: {result:?}"),
    };
    let mut ready = [0; 5];
    connection.read_exact(&mut ready).await.unwrap();
    drop(running);
    let mut remaining = Vec::new();
    let _ = tokio::time::timeout(TEST_TIMEOUT, connection.read_to_end(&mut remaining))
        .await
        .unwrap();
}

#[tokio::test]
async fn validation_precancellation_and_spawn_failures_do_not_execute_the_worker() {
    let directory = TempDir::new().unwrap();
    let mut command = request(directory.path(), "hold");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = run_process(&command, limits(), &cancel).await.unwrap_err();
    assert!(matches!(error.failure, ProcessFailure::Cancelled));
    command.executable = "relative.exe".into();
    let error = run_process(&command, limits(), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error.failure, ProcessFailure::Options { .. }));
    command.executable = directory.path().join("missing.exe");
    let error = run_process(&command, limits(), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error.failure, ProcessFailure::Spawn { .. }));
    assert!(error.output.status.is_none());
}
