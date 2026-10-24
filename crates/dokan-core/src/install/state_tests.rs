use super::*;
use crate::{CancellationToken, StagingLimits, stage_package};
use std::io;

fn prepared(root: &InstallStore, name: &str) -> Prepared {
    let loaded = LoadedManifest::from_slice(
        name,
        br#"{"version":"release/with:opaque-version","url":"https://example.test/tool.exe"}"#,
    )
    .unwrap();
    let input = root.work().join("input");
    fs::write(&input, b"portable").unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    let stage = stage_package(
        &plan,
        vec![File::open(&input).unwrap()],
        &root.work(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    root.prepare(
        stage,
        &loaded,
        PathBuf::from("source.json"),
        Architecture::X64,
    )
    .unwrap()
}
fn interrupt() -> StateError {
    error(
        "injected interruption",
        Path::new("test"),
        io::Error::other("interrupted"),
    )
}

#[test]
fn activation_listing_prefix_and_removal_preserve_opaque_versions() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "Tool")).unwrap();
    assert_eq!(installed.record.name, "tool");
    assert_eq!(installed.record.version, "release/with:opaque-version");
    assert_eq!(
        fs::read(installed.prefix.join("tool.exe")).unwrap(),
        b"portable"
    );
    assert_eq!(root.find("TOOL").unwrap().unwrap().prefix, installed.prefix);
    assert_eq!(root.list().unwrap().len(), 1);
    assert!(!root.recover().unwrap());
    root.uninstall("TOOL").unwrap();
    assert!(root.list().unwrap().is_empty());
    assert!(!installed.prefix.exists());
    assert!(matches!(
        root.uninstall("tool"),
        Err(StateError::NotInstalled { .. })
    ));
}

#[test]
fn foreign_roots_names_and_unrecognized_entries_are_preserved() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("keep"), b"user").unwrap();
    assert!(InstallStore::initialize(directory.path()).is_err());
    assert_eq!(fs::read(directory.path().join("keep")).unwrap(), b"user");
    fs::remove_file(directory.path().join("keep")).unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    for name in ["../escape", "C:bad", "NUL", "a/b", ""] {
        assert!(root.find(name).is_err());
        assert!(root.uninstall(name).is_err());
    }
    fs::create_dir(root.apps().join("foreign")).unwrap();
    fs::write(root.apps().join("foreign/keep"), b"user").unwrap();
    assert!(root.list().is_err());
    assert!(root.uninstall("foreign").is_err());
    assert!(root.apps().join("foreign/keep").exists());
}

#[test]
fn activation_does_not_replace_existing_packages_or_cross_roots() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(first.path()).unwrap();
    let other = InstallStore::initialize(second.path()).unwrap();
    let package = root.activate(prepared(&root, "tool")).unwrap();
    assert!(matches!(
        root.activate(prepared(&root, "tool")),
        Err(StateError::AlreadyInstalled { .. })
    ));
    assert_eq!(
        fs::read(package.prefix.join("tool.exe")).unwrap(),
        b"portable"
    );
    assert!(other.activate(prepared(&root, "different")).is_err());
    assert!(other.list().unwrap().is_empty());
}

#[test]
fn record_and_manifest_corruption_fail_without_deleting_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    let manifest = root.apps().join("tool/manifest.json");
    fs::write(&manifest, b"{}").unwrap();
    assert!(root.find("tool").is_err());
    assert!(root.uninstall("tool").is_err());
    assert!(installed.prefix.join("tool.exe").exists());
}

#[test]
fn unknown_record_data_is_read_and_retained_but_future_versions_fail() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate(prepared(&root, "tool")).unwrap();
    let path = root.apps().join("tool/install.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["custom"] = serde_json::json!({"data":"preserved"});
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(
        root.find("tool").unwrap().unwrap().record.extensions["custom"]["data"],
        "preserved"
    );
    record["schema_version"] = serde_json::json!(999);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(root.uninstall("tool").is_err());
    assert!(path.exists());
}

#[test]
fn interrupted_install_and_uninstall_roll_forward_and_recovery_is_idempotent() {
    for stop in [
        Boundary::InstallIntent,
        Boundary::InstallRenamed,
        Boundary::UninstallIntent,
        Boundary::UninstallRenamed,
        Boundary::UninstallPurged,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let result = if matches!(stop, Boundary::InstallIntent | Boundary::InstallRenamed) {
            root.activate_with(prepared(&root, "tool"), |point| {
                if point == stop {
                    Err(interrupt())
                } else {
                    Ok(())
                }
            })
            .map(|_| ())
        } else {
            root.activate(prepared(&root, "tool")).unwrap();
            root.uninstall_with("tool", |point| {
                if point == stop {
                    Err(interrupt())
                } else {
                    Ok(())
                }
            })
        };
        assert!(result.is_err());
        assert!(root.journal().exists());
        assert!(root.recover().unwrap());
        assert!(!root.recover().unwrap());
        let installed = matches!(stop, Boundary::InstallIntent | Boundary::InstallRenamed);
        assert_eq!(root.find("tool").unwrap().is_some(), installed);
    }
}

#[test]
fn uninstall_recovery_handles_a_partially_deleted_trash_directory() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    root.uninstall_with("tool", |point| {
        if point == Boundary::UninstallRenamed {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    let trash = root.transactions().join(installed.record.generation);
    fs::remove_file(trash.join("install.json")).unwrap();
    fs::remove_file(trash.join("payload/tool.exe")).unwrap();
    assert!(root.recover().unwrap());
    assert!(!trash.exists());
    assert!(root.find("tool").unwrap().is_none());
}

#[test]
fn invalid_journal_paths_and_oversized_records_never_trigger_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    for (name, generation) in [
        ("../escape", "txn-1234567890abcdef"),
        ("tool", "../outside"),
        ("tool", "txn-short"),
    ] {
        fs::write(root.journal(), serde_json::to_vec(&serde_json::json!({"schema_version":1,"operation":"uninstall","name":name,"generation":generation})).unwrap()).unwrap();
        assert!(root.recover().is_err());
        assert!(installed.prefix.exists());
        fs::remove_file(root.journal()).unwrap();
    }
    fs::write(
        root.apps().join("tool/install.json"),
        vec![b' '; RECORD_LIMIT as usize + 1],
    )
    .unwrap();
    assert!(root.uninstall("tool").is_err());
    assert!(installed.prefix.exists());
}

#[test]
fn root_lock_excludes_other_instances_without_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let other = InstallStore::open(directory.path()).unwrap();
    let guard = root.lock().unwrap();
    assert!(matches!(other.list(), Err(StateError::Busy)));
    assert!(matches!(other.recover(), Err(StateError::Busy)));
    drop(guard);
    assert!(other.list().unwrap().is_empty());
}

#[test]
fn recovery_preserves_conflicting_active_and_transaction_paths() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate_with(prepared(&root, "tool"), |point| {
        if point == Boundary::InstallIntent {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    let journal: Journal = owned::json(&root.journal(), RECORD_LIMIT).unwrap();
    let active = root.apps().join("tool");
    fs::create_dir(&active).unwrap();
    fs::write(active.join("keep"), b"foreign").unwrap();
    assert!(root.recover().is_err());
    assert!(root.journal().exists());
    assert!(
        root.transactions()
            .join(&journal.generation)
            .join("payload/tool.exe")
            .exists()
    );
    assert_eq!(fs::read(active.join("keep")).unwrap(), b"foreign");
    fs::remove_file(active.join("keep")).unwrap();
    fs::remove_dir(active).unwrap();
    fs::remove_file(root.journal()).unwrap();
    owned::publish_json(
        &root.journal(),
        &Journal {
            schema_version: 1,
            operation: Operation::Uninstall,
            name: "other".to_owned(),
            generation: journal.generation.clone(),
        },
    )
    .unwrap();
    assert!(root.recover().is_err());
    assert!(
        root.transactions()
            .join(journal.generation)
            .join("payload/tool.exe")
            .exists()
    );
}

#[cfg(windows)]
#[test]
fn locked_payload_removal_fails_safely_and_recovers_after_the_handle_closes() {
    use std::os::windows::fs::OpenOptionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let package = root.activate(prepared(&root, "tool")).unwrap();
    let guard = File::options()
        .read(true)
        .share_mode(0)
        .open(package.prefix.join("tool.exe"))
        .unwrap();
    assert!(root.uninstall("tool").is_err());
    assert!(package.prefix.exists());
    drop(guard);
    if root.journal().exists() {
        assert!(root.recover().unwrap());
    } else {
        root.uninstall("tool").unwrap();
    }
    assert!(root.find("tool").unwrap().is_none());
}

#[test]
fn activation_recovers_after_abrupt_exit_at_each_boundary() {
    const ROOT: &str = "DOKAN_ACTIVATION_TEST_ROOT";
    const POINT: &str = "DOKAN_ACTIVATION_TEST_POINT";
    if let Some(path) = std::env::var_os(ROOT) {
        let root = InstallStore::initialize(Path::new(&path)).unwrap();
        let stop = std::env::var(POINT).unwrap();
        let checkpoint = |point: Boundary| {
            if format!("{point:?}") == stop {
                std::process::exit(86)
            }
            Ok(())
        };
        if stop.starts_with("Install") {
            root.activate_with(prepared(&root, "tool"), checkpoint)
                .unwrap();
        } else {
            root.activate(prepared(&root, "tool")).unwrap();
            root.uninstall_with("tool", checkpoint).unwrap();
        }
        panic!("boundary did not exit");
    }
    // The test harness omits the crate name from fully qualified test names.
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::activation_recovers_after_abrupt_exit_at_each_boundary");
    for stop in [
        Boundary::InstallIntent,
        Boundary::InstallRenamed,
        Boundary::UninstallIntent,
        Boundary::UninstallRenamed,
        Boundary::UninstallPurged,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test])
            .env(ROOT, directory.path())
            .env(POINT, format!("{stop:?}"))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let root = InstallStore::open(directory.path()).unwrap();
        assert!(root.recover().unwrap());
        assert_eq!(
            root.find("tool").unwrap().is_some(),
            matches!(stop, Boundary::InstallIntent | Boundary::InstallRenamed)
        );
    }
}

#[cfg(windows)]
#[test]
fn junction_payload_and_control_paths_cannot_escape_or_be_deleted() {
    let directory = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep"), b"user").unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    let link = installed.prefix.join("link");
    junction::create(outside.path(), &link).unwrap();
    assert!(root.uninstall("tool").is_err());
    assert!(!root.journal().exists());
    junction::delete(&link).unwrap();
    fs::remove_dir(link).unwrap();
    root.uninstall("tool").unwrap();
    fs::remove_dir(root.transactions()).unwrap();
    junction::create(outside.path(), root.transactions()).unwrap();
    assert!(root.recover().is_err());
    junction::delete(root.transactions()).unwrap();
    fs::remove_dir(root.transactions()).unwrap();
    assert_eq!(fs::read(outside.path().join("keep")).unwrap(), b"user");
}
