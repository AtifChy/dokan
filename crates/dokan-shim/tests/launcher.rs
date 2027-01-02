#![cfg(windows)]
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Seek, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use dokan_shim::encode_config;
use windows::{
    Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0},
        System::Threading::{
            CREATE_NO_WINDOW, CreateProcessW, DETACHED_PROCESS, GetExitCodeProcess,
            GetStartupInfoW, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES,
            STARTUPINFOW, WaitForSingleObject,
        },
    },
    core::PCWSTR,
};
use windows_sys::Win32::System::{
    Console::GetConsoleWindow,
    Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE},
};

const REPORT_ENV: &str = "DOKAN_SHIM_TEST_REPORT";
const CHECK_STDIN: &str = "expect-eof-on-stdin";
const CHECK_CONSOLE_WINDOW: &str = "check-no-console-window";
const CHECK_HIDDEN_STARTUP: &str = "check-hidden-startup";
const SPAWN_DETACHED: &str = "spawn-detached";
const WAIT_FOR_INPUT: &str = "wait-for-input";
const WAIT_AFTER_PARENT_EXIT: &str = "wait-after-parent-exit";

/// Run the same tests against a packaged launcher when one is supplied.
fn launcher() -> OsString {
    env::var_os("DOKAN_SHIM_TEST_LAUNCHER")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_dokan-shim").into())
}

/// Act as the installed executable only in explicitly launched fixture children.
#[test]
fn target_fixture() {
    if env::args_os()
        .last()
        .is_some_and(|arg| arg == WAIT_FOR_INPUT)
    {
        let mut byte = [0];
        io::stdin().read_exact(&mut byte).unwrap();
        return;
    }
    if env::args_os()
        .last()
        .is_some_and(|arg| arg == WAIT_AFTER_PARENT_EXIT)
    {
        let ready = env::var_os("DOKAN_SHIM_TEST_READY").unwrap();
        fs::write(ready, std::process::id().to_le_bytes()).unwrap();
        let mut byte = [0];
        io::stdin().read_exact(&mut byte).unwrap();
        std::process::exit(37);
    }
    if env::args_os()
        .last()
        .is_some_and(|arg| arg == SPAWN_DETACHED)
    {
        // Model a runtime that excludes its standard output streams from inheritance.
        for stream in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
            // SAFETY: Both streams are live and only their inheritance flags change.
            unsafe {
                SetHandleInformation(HANDLE(stream), HANDLE_FLAG_INHERIT.0, Default::default())
                    .unwrap();
            }
        }
        let descendant = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "target_fixture",
                "--nocapture",
                "--",
                WAIT_FOR_INPUT,
            ])
            .creation_flags(DETACHED_PROCESS.0)
            .stdin(Stdio::inherit())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        drop(descendant);
        std::process::exit(37);
    }
    if env::args_os()
        .last()
        .is_some_and(|arg| arg == CHECK_CONSOLE_WINDOW)
    {
        // SAFETY: GetConsoleWindow queries the calling process and takes no arguments.
        assert!(unsafe { GetConsoleWindow() }.is_null());
        std::process::exit(37);
    }
    if env::args_os()
        .last()
        .is_some_and(|arg| arg == CHECK_HIDDEN_STARTUP)
    {
        let mut startup = STARTUPINFOW::default();
        // SAFETY: Windows fills this initialized structure.
        unsafe { GetStartupInfoW(&mut startup) };
        assert_eq!(startup.dwFlags & STARTF_USESHOWWINDOW, STARTF_USESHOWWINDOW);
        assert_eq!(startup.wShowWindow, 0);
        std::process::exit(37);
    }
    if env::args_os().last().is_some_and(|arg| arg == CHECK_STDIN) {
        assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
        std::process::exit(37);
    }
    let Some(report) = env::var_os(REPORT_ENV) else {
        return;
    };
    let arguments: Vec<Vec<u16>> = env::args_os()
        .skip(1)
        .map(|arg| arg.encode_wide().collect())
        .collect();
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    fs::write(report, serde_json::to_vec(&serde_json::json!({
        "args": arguments, "cwd": env::current_dir().unwrap(), "value": env::var("DOKAN_SHIM_TEST_VALUE").unwrap(),
        "input": input
    })).unwrap()).unwrap();
    println!("fixture stdout");
    eprintln!("fixture stderr");
    std::process::exit(37);
}

/// A detached descendant with redirected output must not keep the caller's pipes open.
#[test]
fn detached_descendant_does_not_delay_output_eof() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("alias.exe");
    fs::copy(launcher(), &alias).unwrap();
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            &env::current_exe().unwrap(),
            Some(&format!(
                "--exact target_fixture --nocapture -- {SPAWN_DETACHED}"
            )),
            None,
        )
        .unwrap(),
    )
    .unwrap();
    let mut child = Command::new(alias)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Keep the descendant blocked on stdin until both readers have observed EOF.
    let mut release = child.stdin.take().unwrap();
    let (send, recv) = mpsc::channel();
    let reader = thread::spawn(move || {
        let _ = send.send(child.wait_with_output());
    });
    let eof = recv.recv_timeout(Duration::from_secs(5));
    release.write_all(&[1]).unwrap();
    let output = eof
        .expect("detached descendant held an output pipe open")
        .unwrap();
    reader.join().unwrap();
    assert_eq!(output.status.code(), Some(37), "{output:?}");
}

/// Keep detached targets windowless and forward explicit hidden startup requests.
#[test]
fn launcher_preserves_hidden_and_detached_launches() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("alias.exe");
    fs::copy(launcher(), &alias).unwrap();
    let executable: Vec<u16> = alias.as_os_str().encode_wide().chain([0]).collect();
    let target = env::current_exe().unwrap();
    for (check, flags, show_window) in [
        (CHECK_HIDDEN_STARTUP, CREATE_NO_WINDOW, STARTF_USESHOWWINDOW),
        (CHECK_CONSOLE_WINDOW, DETACHED_PROCESS, Default::default()),
    ] {
        fs::write(
            alias.with_extension("shim"),
            encode_config(
                &target,
                Some(&format!("--exact target_fixture --nocapture -- {check}")),
                None,
            )
            .unwrap(),
        )
        .unwrap();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: show_window,
            wShowWindow: 0,
            ..Default::default()
        };
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: The strings and structures remain valid through process creation.
        let code = unsafe {
            CreateProcessW(
                PCWSTR(executable.as_ptr()),
                None,
                None,
                None,
                false,
                flags,
                None,
                PCWSTR::null(),
                &startup,
                &mut child,
            )
            .unwrap();
            let _process = OwnedHandle::from_raw_handle(child.hProcess.0);
            let _thread = OwnedHandle::from_raw_handle(child.hThread.0);
            assert_eq!(WaitForSingleObject(child.hProcess, 10_000), WAIT_OBJECT_0);
            let mut code = 0;
            GetExitCodeProcess(child.hProcess, &mut code).unwrap();
            code
        };
        assert_eq!(code, 37, "{check}");
    }
}

/// Exercise the built launcher through a renamed copy with literal argument values.
#[test]
fn launcher_preserves_arguments_environment_directory_streams_and_exit_code() {
    let root = tempfile::Builder::new()
        .prefix("dokan shim 日本語 ")
        .tempdir()
        .unwrap();
    let alias = root.path().join("alias with spaces.exe");
    fs::copy(launcher(), &alias).unwrap();
    let target = root.path().join("target 日本語.exe");
    fs::copy(env::current_exe().unwrap(), &target).unwrap();
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            &target,
            Some("--exact target_fixture --nocapture --"),
            Some("\"suffix text\""),
        )
        .unwrap(),
    )
    .unwrap();
    let report = root.path().join("report.json");
    let arguments: Vec<OsString> = [
        "",
        "spaces inside",
        "日本語",
        "𠮷野家🦀",
        "a\"b",
        "trailing\\",
        "$literal",
    ]
    .map(Into::into)
    .into();
    let mut child = Command::new(&alias)
        .args(&arguments)
        .env(REPORT_ENV, &report)
        .env("DOKAN_SHIM_TEST_VALUE", "inherited")
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"piped stdin")
        .unwrap();
    let output = child.wait_with_output().unwrap();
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
        .chain([OsString::from("suffix text")])
        .map(|arg| arg.encode_wide().collect())
        .collect();
    assert_eq!(actual, expected);
    assert_eq!(
        fs::canonicalize(report["cwd"].as_str().unwrap()).unwrap(),
        fs::canonicalize(root.path()).unwrap()
    );
    assert_eq!(report["value"], "inherited");
    assert_eq!(report["input"], "piped stdin");
}

/// Resolve the reserved Python target from quoted absolute PATH directories only.
#[test]
fn launcher_resolves_python_from_path_and_forwards_arguments() {
    let root = tempfile::Builder::new()
        .prefix("python path with spaces ")
        .tempdir()
        .unwrap();
    let alias = root.path().join("python-alias.exe");
    fs::copy(launcher(), &alias).unwrap();
    let python_dir = root.path().join("quoted; python dir");
    fs::create_dir(&python_dir).unwrap();
    fs::copy(env::current_exe().unwrap(), python_dir.join("python3.exe")).unwrap();
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            std::path::Path::new(":python3"),
            Some("--exact target_fixture --nocapture --"),
            None,
        )
        .unwrap(),
    )
    .unwrap();
    let report = root.path().join("python-report.json");
    let search_path = format!("relative;\"{}\"", python_dir.display());
    let output = Command::new(&alias)
        .env("PATH", search_path)
        .env(REPORT_ENV, &report)
        .env("DOKAN_SHIM_TEST_VALUE", "python")
        .args(["literal argument"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    let args: Vec<Vec<u16>> = serde_json::from_value(report["args"].clone()).unwrap();
    assert_eq!(
        args.last().unwrap(),
        &"literal argument".encode_utf16().collect::<Vec<_>>()
    );
}

/// A missing reserved runtime reports a clear diagnostic instead of running from cwd.
#[test]
fn launcher_reports_missing_python_without_searching_cwd() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("python-alias.exe");
    fs::copy(launcher(), &alias).unwrap();
    fs::copy(env::current_exe().unwrap(), root.path().join("python3.exe")).unwrap();
    fs::write(
        alias.with_extension("shim"),
        encode_config(std::path::Path::new(":python3"), None, None).unwrap(),
    )
    .unwrap();
    let output = Command::new(&alias)
        .current_dir(root.path())
        .env("PATH", "relative;")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Python was not found on PATH"));
}

/// Killing the shim must not kill its target or leave it blocked after release.
#[test]
fn target_outlives_killed_shim_and_exits_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("parent-exit.exe");
    fs::copy(launcher(), &alias).unwrap();
    let ready = root.path().join("target-ready");
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            &env::current_exe().unwrap(),
            Some(&format!(
                "--exact target_fixture --nocapture -- {WAIT_AFTER_PARENT_EXIT}"
            )),
            None,
        )
        .unwrap(),
    )
    .unwrap();
    let mut parent = Command::new(alias)
        .env("DOKAN_SHIM_TEST_READY", &ready)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut release = parent.stdin.take().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let pid = loop {
        if let Ok(bytes) = fs::read(&ready)
            && let Ok(id) = bytes.try_into()
        {
            break u32::from_le_bytes(id);
        }
        assert!(std::time::Instant::now() < deadline, "target did not start");
        thread::sleep(Duration::from_millis(10));
    };
    // SAFETY: The fixture reports its own PID. Take ownership only on success.
    let target = unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        assert!(!handle.is_null());
        OwnedHandle::from_raw_handle(handle)
    };

    parent.kill().unwrap();
    parent.wait().unwrap();
    release.write_all(&[1]).unwrap();
    drop(release);

    let mut code = 0;
    // SAFETY: The owned handle remains open for the wait and exit-code query.
    unsafe {
        let handle = HANDLE(target.as_raw_handle());
        assert_eq!(WaitForSingleObject(handle, 5000), WAIT_OBJECT_0);
        GetExitCodeProcess(handle, &mut code).unwrap();
    }
    assert_eq!(code, 37);
}

/// Find and open a sidecar when the alias path exceeds the legacy Win32 limit.
#[test]
fn launcher_supports_long_alias_paths() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("a".repeat(150)).join("b".repeat(150));
    fs::create_dir_all(&directory).unwrap();
    let alias = directory.join("long-path.exe");
    fs::copy(launcher(), &alias).unwrap();
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            &env::current_exe().unwrap(),
            Some(&format!(
                "--exact target_fixture --nocapture -- {CHECK_STDIN}"
            )),
            None,
        )
        .unwrap(),
    )
    .unwrap();
    let result = Command::new(fs::canonicalize(alias).unwrap())
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// Reproduce a launcher whose parent supplies a stale stdin handle.
#[test]
fn launcher_starts_with_invalid_stdin() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("invalid-stdin.exe");
    fs::copy(launcher(), &alias).unwrap();
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            &env::current_exe().unwrap(),
            Some(&format!(
                "--exact target_fixture --nocapture -- {CHECK_STDIN}"
            )),
            None,
        )
        .unwrap(),
    )
    .unwrap();

    let executable: Vec<u16> = alias.as_os_str().encode_wide().chain([0]).collect();
    let mut log = tempfile::tempfile().unwrap();
    let output = HANDLE(log.as_raw_handle());
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: HANDLE(0x1234_usize as *mut _),
        hStdOutput: output,
        hStdError: output,
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: The paths and structures are valid for the call and log owns the output handle.
    // Windows copies the fake stdin value into the child without dereferencing it.
    let code = unsafe {
        SetHandleInformation(output, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT).unwrap();
        let result = CreateProcessW(
            PCWSTR(executable.as_ptr()),
            None,
            None,
            None,
            true,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &startup,
            &mut child,
        );
        let reset = SetHandleInformation(output, HANDLE_FLAG_INHERIT.0, Default::default());
        result.unwrap();
        let _process = OwnedHandle::from_raw_handle(child.hProcess.0);
        let _thread = OwnedHandle::from_raw_handle(child.hThread.0);
        reset.unwrap();
        assert_eq!(WaitForSingleObject(child.hProcess, 10_000), WAIT_OBJECT_0);
        let mut code = 0;
        GetExitCodeProcess(child.hProcess, &mut code).unwrap();
        code
    };
    log.rewind().unwrap();
    let mut diagnostic = String::new();
    log.read_to_string(&mut diagnostic).unwrap();
    assert_eq!(code, 37, "{diagnostic}");
}

/// Fail malformed sidecars before a target executable can be started.
#[test]
fn missing_oversized_or_invalid_configs_fail_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("invalid.exe");
    fs::copy(launcher(), &alias).unwrap();
    let config = encode_config(&root.path().join("never-run.exe"), None, None).unwrap();
    let mut unknown_version = config.clone();
    unknown_version[2] = 0xff;
    let mut trailing_bytes = config.clone();
    trailing_bytes.extend([0, 0]);
    for bytes in [
        None,
        Some(b"{}".to_vec()),
        Some(vec![b' '; 65537]),
        Some(unknown_version),
        Some(trailing_bytes),
        Some(config[..config.len() - 1].to_vec()),
        Some(config[..config.len() - 2].to_vec()),
    ] {
        if let Some(bytes) = bytes {
            fs::write(alias.with_extension("shim"), bytes).unwrap();
        }
        let output = Command::new(&alias).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("dokan-shim:"));
    }
    for target in [
        "relative.exe".into(),
        alias.clone(),
        root.path().join("script.cmd"),
    ] {
        fs::write(
            alias.with_extension("shim"),
            encode_config(&target, None, None).unwrap(),
        )
        .unwrap();
        let output = Command::new(&alias).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid native shim config"));
    }
}
