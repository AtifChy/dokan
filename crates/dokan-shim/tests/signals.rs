#![cfg(windows)]

use std::{
    env, fs,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use dokan_shim::encode_config;
use windows_sys::Win32::System::{
    Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler},
    Threading::CREATE_NEW_CONSOLE,
};

const DRIVER: &str = "dokan-shim-signal-driver";
const TARGET: &str = "dokan-shim-signal-target";
const SIGNAL_ENV: &str = "DOKAN_SHIM_SIGNAL_FILE";
static SIGNAL_SEEN: AtomicU32 = AtomicU32::new(u32::MAX);

/// Keep this fixture active after a console signal so the shim must wait for its exit.
unsafe extern "system" fn record_signal(event: u32) -> i32 {
    SIGNAL_SEEN.store(event, Ordering::SeqCst);
    1
}

/// Serve as the child-side driver or target when this test binary is re-executed.
#[test]
fn signal_fixture() {
    let Some(mode) = env::args().next_back() else {
        return;
    };
    if mode == DRIVER {
        run_driver();
        return;
    }
    if mode != TARGET {
        return;
    }

    // Re-enable CTRL+C in case the child inherited a disabled console-control state.
    // SAFETY: A null handler with FALSE asks Windows to restore CTRL+C processing.
    assert_ne!(unsafe { SetConsoleCtrlHandler(None, 0) }, 0);
    // SAFETY: The handler is static and remains valid until this fixture exits.
    assert_ne!(unsafe { SetConsoleCtrlHandler(Some(record_signal), 1) }, 0);
    fs::write(env::var_os(SIGNAL_ENV).unwrap(), b"ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while SIGNAL_SEEN.load(Ordering::SeqCst) == u32::MAX && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(SIGNAL_SEEN.load(Ordering::SeqCst), expected_event());
    std::process::exit(43);
}

/// Both processes must agree on which signal the driver sends.
fn expected_event() -> u32 {
    match env::var("DOKAN_SHIM_SIGNAL_KIND").unwrap().as_str() {
        "ctrl-c" => CTRL_C_EVENT,
        "ctrl-break" => CTRL_BREAK_EVENT,
        _ => panic!("unknown signal kind"),
    }
}

/// Send the event only after the target has installed its handler.
fn run_driver() {
    // SAFETY: The handler is static and remains valid until the isolated driver exits.
    assert_ne!(unsafe { SetConsoleCtrlHandler(Some(record_signal), 1) }, 0);
    let event = expected_event();
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("signal-alias.exe");
    fs::copy(launcher(), &alias).unwrap();
    let signal_file = root.path().join("target-ready");
    fs::write(
        alias.with_extension("shim"),
        encode_config(
            &env::current_exe().unwrap(),
            Some("--exact signal_fixture --nocapture -- dokan-shim-signal-target"),
            None,
        )
        .unwrap(),
    )
    .unwrap();
    let mut shim = Command::new(alias)
        .env(SIGNAL_ENV, &signal_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    while !signal_file.exists() && Instant::now() < deadline {
        if let Some(status) = shim.try_wait().unwrap() {
            panic!("shim exited before target was ready: {status}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(signal_file.exists(), "target did not become ready");

    // This driver owns a fresh console, so neither event can reach the test runner's console.
    // SAFETY: The isolated console is inherited by the shim and its target.
    assert_ne!(unsafe { GenerateConsoleCtrlEvent(event, 0) }, 0);

    let status = wait_bounded(&mut shim, Duration::from_secs(10));
    assert_eq!(
        status.code(),
        Some(43),
        "shim did not propagate target exit: {status}"
    );
}

/// Exercise the packaged release binary when supplied by CI.
fn launcher() -> std::ffi::OsString {
    env::var_os("DOKAN_SHIM_TEST_LAUNCHER")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_dokan-shim").into())
}

/// Reap an unresponsive fixture before failing the test.
fn wait_bounded(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child exceeded its {limit:?} timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Give the driver a private console so the test runner cannot receive its events.
fn run_isolated_driver(signal: &str) {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "signal_fixture", "--nocapture", "--", DRIVER])
        .env("DOKAN_SHIM_SIGNAL_KIND", signal)
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let status = wait_bounded(&mut child, Duration::from_secs(20));
    assert!(
        status.success(),
        "isolated {signal} driver failed: {status}"
    );
}

#[test]
fn ctrl_c_is_forwarded_and_shim_waits_for_target_exit() {
    run_isolated_driver("ctrl-c");
}

#[test]
fn ctrl_break_is_forwarded_and_shim_waits_for_target_exit() {
    run_isolated_driver("ctrl-break");
}
