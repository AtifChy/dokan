use std::process::Command;

use super::*;

fn root() -> (tempfile::TempDir, InstallStore) {
    let temp = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(temp.path()).unwrap();
    (temp, root)
}

fn child(root: &InstallStore, mode: &str, boundary: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "install::work::tests::crash_child",
            "--nocapture",
        ])
        .env("DOKAN_WORK_TEST_ROOT", root.path())
        .env("DOKAN_WORK_TEST_MODE", mode)
        .env("DOKAN_WORK_CRASH", boundary)
        .output()
        .unwrap()
}

#[test]
fn crash_child() {
    let Some(path) = std::env::var_os("DOKAN_WORK_TEST_ROOT") else {
        return;
    };
    let root = InstallStore::open(Path::new(&path)).unwrap();
    let mode = std::env::var("DOKAN_WORK_TEST_MODE").unwrap();
    if mode == "recover" {
        root.recover().unwrap();
        return;
    }
    let workspace = Workspace::create(&root, mode == "preparation").unwrap();
    fs::create_dir(workspace.path().join("payload")).unwrap();
    fs::write(workspace.path().join("payload/file"), b"unfinished").unwrap();
    if mode == "live" {
        fs::write(
            root.path().join("ready"),
            workspace.path().as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        let start = std::time::Instant::now();
        while !root.path().join("release").exists()
            && start.elapsed() < std::time::Duration::from_secs(10)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    std::process::exit(87);
}

#[test]
fn another_process_cannot_reclaim_a_live_download_workspace() {
    let (_temp, root) = root();
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "install::work::tests::crash_child"])
        .env("DOKAN_WORK_TEST_ROOT", root.path())
        .env("DOKAN_WORK_TEST_MODE", "live")
        .env_remove("DOKAN_WORK_CRASH")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !root.path().join("ready").exists() && start.elapsed() < std::time::Duration::from_secs(5)
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(root.path().join("ready").exists());
    assert!(!root.recover().unwrap());
    assert_eq!(fs::read_dir(root.state().join(CLAIMS)).unwrap().count(), 2);
    fs::write(root.path().join("release"), b"done").unwrap();
    assert_eq!(process.wait().unwrap().code(), Some(87));
    assert!(root.recover().unwrap());
    assert_eq!(fs::read_dir(root.state().join(CLAIMS)).unwrap().count(), 0);
}

#[test]
fn live_operations_and_preparations_survive_read_recovery() {
    let (_temp, root) = root();
    let operation = Workspace::create(&root, false).unwrap();
    let preparation = Workspace::create(&root, true).unwrap();
    fs::write(operation.path().join("live"), b"download").unwrap();
    fs::write(preparation.path().join("live"), b"prepared").unwrap();
    assert!(!root.recover().unwrap());
    assert!(root.list().unwrap().is_empty());
    assert_eq!(
        fs::read(operation.path().join("live")).unwrap(),
        b"download"
    );
    assert_eq!(
        fs::read(preparation.path().join("live")).unwrap(),
        b"prepared"
    );
}

#[test]
fn abrupt_workspaces_and_interrupted_cleanup_are_reclaimed_idempotently() {
    for mode in ["operation", "preparation"] {
        for boundary in ["claimed", "payload"] {
            let (_temp, root) = root();
            let output = child(&root, mode, boundary);
            assert_eq!(output.status.code(), Some(87), "{output:?}");
            let output = child(&root, "recover", "cleanup");
            assert_eq!(output.status.code(), Some(87), "{output:?}");
            let output = child(&root, "recover", "removed");
            assert_eq!(output.status.code(), Some(87), "{output:?}");
            assert!(root.recover().unwrap());
            assert!(!root.recover().unwrap());
            assert_eq!(fs::read_dir(root.state().join(CLAIMS)).unwrap().count(), 0);
            assert_eq!(fs::read_dir(root.transactions()).unwrap().count(), 0);
            assert_eq!(fs::read_dir(root.work()).unwrap().count(), 0);
        }
    }
}

#[test]
fn abandoned_preparation_claim_survives_partial_payload_deletion() {
    let (_temp, root) = root();
    let workspace = Workspace::create(&root, true).unwrap();
    let path = workspace.path().to_owned();
    fs::create_dir(path.join("payload")).unwrap();
    fs::write(path.join("payload/keep"), b"owned").unwrap();
    let _retained = workspace.keep();
    let output = child(&root, "recover", "cleanup");
    assert_eq!(output.status.code(), Some(87), "{output:?}");
    fs::remove_file(path.join("payload/keep")).unwrap();
    assert!(root.recover().unwrap());
    assert!(!path.exists());
}

#[test]
fn corrupt_claim_and_legacy_work_are_preserved() {
    let (_temp, root) = root();
    let legacy = root.work().join("operation-legacy");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("keep"), b"foreign").unwrap();
    let workspace = Workspace::create(&root, true).unwrap();
    let path = workspace.path().to_owned();
    fs::write(path.join("keep"), b"owned").unwrap();
    let claim = workspace.claim.clone();
    let _retained = workspace.keep();
    fs::write(
        &claim,
        br#"{"schema":1,"id":"../outside","preparation":true,"cleaning":false}"#,
    )
    .unwrap();
    assert!(root.recover().is_err());
    assert_eq!(fs::read(path.join("keep")).unwrap(), b"owned");
    fs::remove_file(&claim).unwrap();
    root.recover().unwrap();
    assert_eq!(fs::read(legacy.join("keep")).unwrap(), b"foreign");
    assert_eq!(fs::read(path.join("keep")).unwrap(), b"owned");
}

#[cfg(windows)]
#[test]
fn workspace_links_fail_closed_and_locked_files_can_be_retried() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_temp, root) = root();
    let workspace = Workspace::create(&root, false).unwrap();
    let path = workspace.path().to_owned();
    fs::write(path.join("keep"), b"owned").unwrap();
    let _retained = workspace.keep();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"foreign").unwrap();
    junction::create(&outside, path.join("link")).unwrap();
    assert!(root.recover().is_err());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"foreign");
    junction::delete(path.join("link")).unwrap();
    let handle = File::options()
        .read(true)
        .share_mode(0)
        .open(path.join("keep"))
        .unwrap();
    assert!(root.recover().is_err());
    drop(handle);
    assert!(root.recover().unwrap());
    assert!(!path.exists());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"foreign");
}
