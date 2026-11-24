#![cfg(windows)]
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Seek, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    process::{Command, Stdio},
};

use dokan_shim::ShimConfig;
use windows::{
    Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0},
        System::Threading::{
            CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION,
            STARTF_USESTDHANDLES, STARTUPINFOW, WaitForSingleObject,
        },
    },
    core::PCWSTR,
};

const REPORT_ENV: &str = "DOKAN_SHIM_TEST_REPORT";
const CHECK_STDIN: &str = "expect-eof-on-stdin";

/// Act as the installed executable only in explicitly launched fixture children.
#[test]
fn target_fixture() {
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

/// Reproduce a launcher whose parent supplies a stale stdin handle.
#[test]
fn launcher_starts_with_invalid_stdin() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("invalid-stdin.exe");
    fs::copy(env!("CARGO_BIN_EXE_dokan-shim"), &alias).unwrap();
    fs::write(
        alias.with_extension("shim"),
        serde_json::to_vec(&ShimConfig {
            schema_version: 2,
            package: "fixture".into(),
            generation: "fixture".into(),
            target: env::current_exe().unwrap(),
            arguments: Some(format!(
                "--exact target_fixture --nocapture -- {CHECK_STDIN}"
            )),
            argument_suffix: None,
        })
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
