use std::io;

use super::*;
use crate::{CancellationToken, InstallScope, StagingLimits, stage_package};

/// Stage an integration-free payload with an opaque upstream version.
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
        None,
    )
    .unwrap()
}
/// Inject a recoverable failure at a filesystem publication boundary.
fn interrupt() -> StateError {
    error(
        "injected interruption",
        Path::new("test"),
        io::Error::other("interrupted"),
    )
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Update discovery neither initializes a missing root nor runs update recovery.
#[test]
fn readonly_listing_does_not_initialize_or_recover_install_state() {
    let directory = tempfile::tempdir().unwrap();
    let absent = directory.path().join("absent");
    assert!(InstallStore::list_readonly(&absent).unwrap().is_empty());
    assert!(!absent.exists());

    let root = InstallStore::initialize(&directory.path().join("root")).unwrap();
    let updates = root.state().join("updates");
    assert!(!updates.exists());
    let journal = root.state().join("update.json");
    fs::write(&journal, b"not a valid recovery journal").unwrap();
    assert!(InstallStore::list_readonly(root.path()).unwrap().is_empty());
    assert!(!updates.exists());
    assert_eq!(fs::read(journal).unwrap(), b"not a valid recovery journal");
}

#[test]
fn optional_open_leaves_fresh_roots_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let absent = directory.path().join("absent");
    assert!(
        InstallStore::open_if_initialized(&absent)
            .unwrap()
            .is_none()
    );
    assert!(!absent.exists());

    let empty = directory.path().join("empty");
    fs::create_dir(&empty).unwrap();
    assert!(InstallStore::open_if_initialized(&empty).unwrap().is_none());
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);

    for (name, relative_file) in [
        ("bootstrap", "bin/dokan.exe"),
        ("buckets", "buckets/main/bucket/tool.json"),
        ("registry", "state/buckets.json"),
        ("cache", "cache/catalog/main"),
        ("workspace", "temp/buckets/checkout"),
    ] {
        let root = directory.path().join(name);
        let file = root.join(relative_file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"keep").unwrap();

        assert!(InstallStore::open_if_initialized(&root).unwrap().is_none());
        assert!(InstallStore::list_readonly(&root).unwrap().is_empty());
        assert!(
            InstallStore::custom_shims_readonly(&root)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            InstallStore::selected_shim_provider_readonly(&root, "tool").unwrap(),
            None
        );
        assert!(InstallStore::open(&root).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(fs::read(file).unwrap(), b"keep");
    }
}

#[test]
fn optional_open_leaves_legacy_recovery_to_a_store_operation() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&directory.path().join("established")).unwrap();
    root.activate_with(prepared(&root, "tool"), |point| {
        if point == Boundary::InstallIntent {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    fs::rename(root.activation_journal("tool"), root.journal()).unwrap();
    fs::remove_dir(root.activations()).unwrap();
    fs::remove_dir(root.removals()).unwrap();
    let opened = InstallStore::open_if_initialized(root.path())
        .unwrap()
        .unwrap();
    assert!(!root.activations().exists());
    assert!(!root.removals().exists());
    assert!(root.journal().exists());

    InstallStore::open(root.path()).unwrap();
    assert!(root.activations().is_dir());
    assert!(root.removals().is_dir());
    assert!(opened.recover().unwrap());
    assert!(!root.journal().exists());
    assert!(opened.find("tool").unwrap().is_some());
}

#[test]
fn readonly_store_detection_accepts_minimal_established_layout() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir(root.join("state")).unwrap();
    fs::create_dir(root.join("state/install")).unwrap();
    fs::write(root.join("state/install/legacy-marker"), b"existing").unwrap();
    fs::create_dir(root.join("apps")).unwrap();
    assert!(InstallStore::open_if_initialized(root).is_err());
    assert!(InstallStore::list_readonly(root).unwrap().is_empty());
    assert!(
        InstallStore::selected_shim_provider_readonly(root, "tool")
            .unwrap()
            .is_none()
    );
    assert!(
        InstallStore::custom_shims_readonly(root)
            .unwrap()
            .is_empty()
    );
    assert!(!root.join("temp").exists());
    assert!(!root.join("cache").exists());
    assert!(!root.join("shims").exists());
    assert!(!root.join("state/install/lock").exists());
    assert!(!root.join("state/install/operation.lock").exists());
}

#[test]
fn optional_open_rejects_partial_and_unsafe_install_layouts() {
    let directory = tempfile::tempdir().unwrap();
    for child in ["apps", "shims", "persist", "temp/install", "state/install"] {
        let root = directory.path().join(child.replace('/', "_"));
        fs::create_dir(&root).unwrap();
        let occupied = root.join(child);
        fs::create_dir_all(&occupied).unwrap();
        assert!(InstallStore::open_if_initialized(&root).is_err(), "{child}");
    }
    let conflict = directory.path().join("conflict");
    fs::create_dir(&conflict).unwrap();
    fs::write(conflict.join("state"), b"keep").unwrap();
    assert!(InstallStore::open_if_initialized(&conflict).is_err());
    assert_eq!(fs::read(conflict.join("state")).unwrap(), b"keep");

    let unsafe_root = directory.path().join("unsafe");
    fs::create_dir(&unsafe_root).unwrap();
    let outside = directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, unsafe_root.join("state")).unwrap();
    #[cfg(windows)]
    junction::create(&outside, unsafe_root.join("state")).unwrap();
    assert!(InstallStore::open_if_initialized(&unsafe_root).is_err());
    assert!(InstallStore::list_readonly(&unsafe_root).is_err());
}

/// Preparation has no completion date, and activation persists its time across reads.
#[test]
fn updated_at_is_recorded_only_at_activation_and_survives_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let staged = prepared(&root, "tool");
    assert_eq!(staged.record.updated_at, None);
    let before = crate::Timestamp::now();
    root.activate_with(staged, |point| {
        if point == Boundary::InstallIntent {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    let after = crate::Timestamp::now();
    let journal: Journal = owned::json(&root.activation_journal("tool"), RECORD_LIMIT).unwrap();
    let path = root
        .transactions()
        .join(&journal.generation)
        .join(RECORD_FILE);
    let record: InstalledRecord = owned::json(&path, RECORD_LIMIT).unwrap();
    let stamp = record.updated_at.unwrap();
    assert!(before <= stamp && stamp <= after);
    assert!(root.recover().unwrap());
    assert_eq!(
        root.find("tool").unwrap().unwrap().record.updated_at,
        Some(stamp)
    );
    assert_eq!(root.list().unwrap()[0].record.updated_at, Some(stamp));
    assert!(!root.recover().unwrap());

    let installed = root.find("tool").unwrap().unwrap();
    let path = installed.payload.parent().unwrap().join(RECORD_FILE);
    let mut legacy = serde_json::to_value(&installed.record).unwrap();
    legacy.as_object_mut().unwrap().remove("updated_at");
    fs::write(path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(root.find("tool").unwrap().unwrap().record.updated_at, None);
}

/// Late values are durable before registry publication and candidate recovery undoes them.
#[cfg(windows)]
#[test]
fn late_environment_values_are_recorded_before_apply_and_undone_from_candidate() {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    use crate::EnvironmentTarget;

    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let manifest = LoadedManifest::from_slice(
        "late-env",
        br#"{"version":"1","url":"https://example.test/tool.exe"}"#,
    )
    .unwrap();
    let input = root.work().join("late-env-input");
    fs::write(&input, b"portable").unwrap();
    let stage = stage_package(
        &manifest.plan(Architecture::X64).unwrap(),
        vec![File::open(&input).unwrap()],
        &root.work(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    let (_operation, mut record, base) = root
        .begin_lifecycle(
            stage,
            &manifest,
            PathBuf::from("source.json"),
            Architecture::X64,
        )
        .unwrap();
    let key_path = format!(
        r"Software\dokan\Tests\late-env-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let target = EnvironmentTarget::at_key(key_path.clone()).unwrap();
    let record_path = base.join(RECORD_FILE);
    owned::replace_bytes(
        &record_path,
        &serde_json::to_vec(&record).unwrap(),
        &root.work(),
    )
    .unwrap();

    let journal_path = root.activation_journal(&record.name);
    let mut journal: Journal = owned::json(&journal_path, RECORD_LIMIT).unwrap();
    journal.operation = Operation::InstallIntegrationsStarted;
    owned::replace_json(&journal_path, &journal, &root.work()).unwrap();
    root.add_late_environment_values(
        &mut record,
        &base,
        Some(&target),
        BTreeMap::from([("DOKAN_LATE_TEST".to_owned(), "literal-value".to_owned())]),
    )
    .unwrap();
    let durable: InstalledRecord = owned::json(&record_path, RECORD_LIMIT).unwrap();
    assert_eq!(durable.environment, record.environment);
    assert_eq!(
        target.read_raw_text("DOKAN_LATE_TEST").unwrap().as_deref(),
        Some("literal-value")
    );

    root.abandon_lifecycle(&record.name).unwrap();
    assert_eq!(target.read_raw_text("DOKAN_LATE_TEST").unwrap(), None);
    RegKey::predef(HKEY_CURRENT_USER)
        .delete_subkey_all(&key_path)
        .unwrap();
}

/// Finish a retained-generation switch after interruption immediately following current publication.
#[test]
fn interrupted_retained_generation_selection_recovers_the_complete_integration_set() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let active = root.activate(prepared(&root, "tool")).unwrap();
    let old_generation = "txn-0000000000000001";
    let old_path = root.generation_path("tool", old_generation);
    copy_tree(active.payload.parent().unwrap(), &old_path);
    let manifest_path = old_path.join(MANIFEST_FILE);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["version"] = serde_json::Value::String("older".to_owned());
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    fs::write(&manifest_path, &manifest_bytes).unwrap();
    let record_path = old_path.join(RECORD_FILE);
    let mut record: InstalledRecord =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record.generation = old_generation.to_owned();
    record.version = "older".to_owned();
    record.manifest_sha256 = owned::digest(&manifest_bytes);
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();

    root.select_generation_with("tool", "older", |point| {
        if point == Boundary::SelectGenerationCurrentPublished {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    assert_eq!(
        root.read_package(&root.apps().join("tool"), "tool")
            .unwrap()
            .record
            .version,
        "older"
    );
    assert!(root.recover().unwrap());
    assert_eq!(root.find("tool").unwrap().unwrap().record.version, "older");
    assert!(!root.activation_journal("tool").exists());
    assert!(!root.recover().unwrap());
}

/// Script lifecycle timestamps are assigned after preparation and survive final commit.
#[test]
fn lifecycle_updated_at_is_recorded_at_final_commit() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let manifest = LoadedManifest::from_slice(
        "hook",
        br#"{"version":"1","url":"https://example.test/data.txt"}"#,
    )
    .unwrap();
    let (lease, mut record, base) = root
        .begin_lifecycle(
            lifecycle_stage(&root, &manifest),
            &manifest,
            PathBuf::from("source.json"),
            Architecture::X64,
        )
        .unwrap();
    assert_eq!(record.updated_at, None);
    root.integrate_lifecycle(&mut record, &base, &manifest, None, None, BTreeMap::new())
        .unwrap();
    assert_eq!(record.updated_at, None);
    let before = crate::Timestamp::now();
    let installed = root.finish_lifecycle(record, &base, &manifest).unwrap();
    let stamp = installed.record.updated_at.unwrap();
    assert!(before <= stamp && stamp <= crate::Timestamp::now());
    drop(lease);
    assert_eq!(
        root.find("hook").unwrap().unwrap().record.updated_at,
        Some(stamp)
    );
}

/// Prepare a dependent with a captured prerequisite generation and a retained source identity.
fn prepared_dependent(root: &InstallStore, dependency: &InstalledPackage) -> Prepared {
    let manifest = LoadedManifest::from_slice("dependent", br#"{"version":"opaque","url":"https://example.test/data.txt","depends":"main/dependency"}"#).unwrap();
    let path = root.work().join("dependency-input");
    fs::write(&path, b"data").unwrap();
    let stage = stage_package(
        &manifest.plan(Architecture::X64).unwrap(),
        vec![File::open(path).unwrap()],
        &root.work(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    let mut prepared = root
        .prepare(
            stage,
            &manifest,
            PathBuf::from("dependent.json"),
            Architecture::X64,
            None,
        )
        .unwrap();
    root.contextualize(
        &mut prepared,
        InstallContext {
            scope: InstallScope::User,
            bucket: Some("main"),
            bucket_root: None,
            revision: None,
            dependencies: &[DependencySnapshot {
                id: PackageId {
                    bucket: "main".into(),
                    name: "dependency".into(),
                },
                generation: dependency.record.generation.clone(),
                source: dependency.record.source_manifest.clone(),
            }],
            independent: false,
        },
    )
    .unwrap();
    prepared
}

/// Replacing a prerequisite generation invalidates a preparation before it publishes intent.
#[test]
fn dependency_generation_replacement_blocks_prepared_activation() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let mut first = prepared(&root, "dependency");
    root.contextualize(
        &mut first,
        InstallContext {
            scope: InstallScope::User,
            bucket: Some("main"),
            bucket_root: None,
            revision: None,
            dependencies: &[],
            independent: false,
        },
    )
    .unwrap();
    let dependency = root.activate(first).unwrap();
    let parent = prepared_dependent(&root, &dependency);
    root.uninstall("dependency").unwrap();
    let mut second = prepared(&root, "dependency");
    root.contextualize(
        &mut second,
        InstallContext {
            scope: InstallScope::User,
            bucket: Some("main"),
            bucket_root: None,
            revision: None,
            dependencies: &[],
            independent: false,
        },
    )
    .unwrap();
    let replacement = root.activate(second).unwrap();
    assert_ne!(dependency.record.generation, replacement.record.generation);
    assert!(matches!(
        root.activate(parent),
        Err(StateError::DependencyChanged { .. })
    ));
    assert!(root.find("dependent").unwrap().is_none());
    assert!(!root.journal().exists());
}

/// A dependent crash at each publication boundary retains its edges and protects the prerequisite after recovery.
#[test]
fn dependency_ownership_recovers_after_abrupt_activation_exit() {
    const ROOT: &str = "DOKAN_DEPENDENCY_CRASH_ROOT";
    const POINT: &str = "DOKAN_DEPENDENCY_CRASH_POINT";
    if let Some(directory) = std::env::var_os(ROOT) {
        let root = InstallStore::open(Path::new(&directory)).unwrap();
        let dependency = root.find("dependency").unwrap().unwrap();
        let stop = std::env::var(POINT).unwrap();
        root.activate_with(prepared_dependent(&root, &dependency), |point| {
            if format!("{point:?}") == stop {
                std::process::exit(76);
            }
            Ok(())
        })
        .unwrap();
        panic!("fixture did not reach the requested boundary");
    }
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::dependency_ownership_recovers_after_abrupt_activation_exit");
    for point in [
        Boundary::InstallIntent,
        Boundary::InstallRenamed,
        Boundary::InstallLinked,
        Boundary::InstallShimsPublished,
        Boundary::InstallEnvironmentApplied,
        Boundary::InstallPersistenceApplied,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let mut dependency = prepared(&root, "dependency");
        root.contextualize(
            &mut dependency,
            InstallContext {
                scope: InstallScope::User,
                bucket: Some("main"),
                bucket_root: None,
                revision: None,
                dependencies: &[],
                independent: false,
            },
        )
        .unwrap();
        root.activate(dependency).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env(ROOT, directory.path())
            .env(POINT, format!("{point:?}"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(76), "{output:?}");
        assert!(root.recover().unwrap());
        assert!(!root.recover().unwrap());
        assert_eq!(
            root.find("dependent").unwrap().unwrap().record.dependencies[0].to_string(),
            "main/dependency"
        );
        assert!(matches!(
            root.uninstall("dependency"),
            Err(StateError::RequiredBy { .. })
        ));
        root.uninstall("dependent").unwrap();
        root.uninstall("dependency").unwrap();
    }
}

/// Prepare native command metadata without running the inert launcher fixture.
#[cfg(windows)]
fn prepared_commands(root: &InstallStore, name: &str) -> Prepared {
    let loaded = LoadedManifest::from_slice(
        name,
        br#"{
        "version":"opaque/release", "url":"https://example.test/tool.exe",
        "bin":[["tool.exe","tool","\"$dir\" \"$original_dir\" $DIR"],["tool.exe","tool-alias"]]
    }"#,
    )
    .unwrap();
    let input = root.work().join("input");
    fs::write(&input, b"portable").unwrap();
    let launcher = root.work().join("launcher.exe");
    fs::write(&launcher, b"MZ inert state fixture").unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    let stage = stage_package(
        &plan,
        vec![File::open(input).unwrap()],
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
        Some(launcher.as_path()),
    )
    .unwrap()
}

/// Retain the portable recovery checks on platforms without native shims.
#[cfg(not(windows))]
fn prepared_commands(root: &InstallStore, name: &str) -> Prepared {
    prepared(root, name)
}

/// Verify the sidecar uses current and stable original paths with literal substitution.
#[cfg(windows)]
#[test]
fn native_commands_capture_paths_and_reject_foreign_aliases_before_intent() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let package = root.activate(prepared_commands(&root, "tool")).unwrap();
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let bytes = fs::read(root.shims().join("tool.shim")).unwrap();
    let (pairs, remainder) = bytes.as_chunks::<2>();
    assert!(remainder.is_empty());
    let units: Vec<_> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let config = dokan_shim::parse_config(&units).unwrap();
    assert_eq!(
        PathBuf::from(OsString::from_wide(config.target)),
        package.prefix.join("tool.exe")
    );
    assert_eq!(
        String::from_utf16(config.prefix).unwrap(),
        format!(
            "\"{}\" \"{}\" $DIR",
            package.prefix.display(),
            package.payload.display()
        )
    );
    assert!(config.suffix.is_empty());
    root.activate(prepared_commands(&root, "other")).unwrap();
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("other")
    );
    root.uninstall("other").unwrap();
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("tool")
    );
    root.uninstall("tool").unwrap();
    fs::write(root.shims().join("tool.shim"), b"foreign config").unwrap();
    assert!(root.activate(prepared_commands(&root, "other")).is_err());
    assert_eq!(
        fs::read(root.shims().join("tool.shim")).unwrap(),
        b"foreign config"
    );
    assert!(!root.journal().exists());
}

/// Restore a missing selected shim while leaving a different package provider active.
#[cfg(windows)]
#[test]
fn reset_repairs_missing_commands_without_taking_over_another_provider() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate(prepared_commands(&root, "tool")).unwrap();
    root.activate(prepared_commands(&root, "other")).unwrap();
    fs::remove_file(root.shims().join("tool.exe")).unwrap();

    root.reset("other").unwrap();
    assert!(root.shims().join("tool.exe").exists());
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("other")
    );

    root.reset("tool").unwrap();
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("other")
    );
}

/// Recover a reset intent after a selected command disappeared before repair.
#[cfg(windows)]
#[test]
fn interrupted_reset_recovers_selected_commands() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let package = root.activate(prepared_commands(&root, "tool")).unwrap();
    fs::remove_file(root.shims().join("tool.exe")).unwrap();
    let journal = Journal {
        schema_version: STATE_SCHEMA,
        operation: Operation::Reset,
        name: "tool".to_owned(),
        generation: package.record.generation,
        previous_generation: None,
        selected_shims: None,
        purge: false,
        hook: None,
        reset_migration: None,
    };
    owned::publish_json(&root.activation_journal("tool"), &journal, &root.work()).unwrap();

    assert!(root.recover().unwrap());
    assert!(root.shims().join("tool.exe").exists());
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("tool")
    );
    assert!(!root.recover().unwrap());
}

/// Recover an interrupted `Reset` migration journal idempotently without losing commands or PATH.
#[cfg(windows)]
#[test]
fn interrupted_reset_migration_recovers_shims_and_environment() {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    struct RegistryCleanup(String);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let key_path = format!(
        r"Software\dokan\Tests\reset-mig-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let _cleanup = RegistryCleanup(key_path.clone());
    let target = super::super::EnvironmentTarget::at_key(key_path.clone()).unwrap();
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(&key_path)
        .unwrap()
        .0;
    key.set_value("PATH", &r"C:\Original").unwrap();

    let mut prepared = prepared_commands(&root, "tool");
    let old_env = target
        .prepare_paths("PATH", vec![r"C:\ToolDir".to_owned()])
        .unwrap()
        .unwrap();
    target.apply(std::slice::from_ref(&old_env)).unwrap();
    let new_env = target
        .prepare_paths(super::super::DOKAN_PATH_ENV, vec![r"C:\ToolDir".to_owned()])
        .unwrap()
        .unwrap();
    prepared.record.environment_target = Some(target);
    prepared.record.environment = vec![old_env.clone()];
    let record_path = prepared.directory.path().join(RECORD_FILE);
    fs::write(&record_path, serde_json::to_vec(&prepared.record).unwrap()).unwrap();
    let package = root.activate(prepared).unwrap();

    // Journal a migration that removes `old_env` and the recorded shim, settling via `recover()`.
    let journal = Journal {
        schema_version: STATE_SCHEMA,
        operation: Operation::Reset,
        name: "tool".to_owned(),
        generation: package.record.generation.clone(),
        previous_generation: None,
        selected_shims: None,
        purge: false,
        hook: None,
        reset_migration: Some(ResetMigration {
            removed_shims: package.record.shims.clone(),
            removed_launcher_sha256: package.record.shim_launcher_sha256.clone(),
            removed_environment: vec![old_env],
            new_shims: Vec::new(),
            new_launcher_sha256: None,
            new_environment: vec![new_env],
        }),
    };
    owned::publish_json(&root.activation_journal("tool"), &journal, &root.work()).unwrap();

    assert!(root.recover().unwrap());
    assert!(!root.shims().join("tool.shim").exists());
    assert!(!root.shims().join("tool.exe").exists());
    assert_eq!(
        key.get_value::<String, _>(super::super::DOKAN_PATH_ENV)
            .unwrap(),
        r"C:\ToolDir"
    );
    assert_eq!(
        key.get_value::<String, _>("PATH").unwrap(),
        r"%DOKAN_PATH%;C:\Original"
    );
    let settled = root.find("tool").unwrap().unwrap();
    assert!(settled.record.shims.is_empty());
    assert!(settled.record.shim_launcher_sha256.is_none());
    assert!(!root.activation_journal("tool").exists());
    assert!(!root.recover().unwrap());
}

/// Do not replace an unowned command or leave reset intent for a preflight conflict.
#[cfg(windows)]
#[test]
fn reset_rejects_foreign_command_files_before_journaling() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate(prepared_commands(&root, "tool")).unwrap();
    let foreign = root.shims().join("tool.shim");
    fs::write(&foreign, b"foreign config").unwrap();

    assert!(root.reset("tool").is_err());
    assert_eq!(fs::read(foreign).unwrap(), b"foreign config");
    assert!(!root.activation_journal("tool").exists());
}

/// Prepare a lifecycle takeover fixture with an explicit manifest and shim launcher.
#[cfg(windows)]
fn lifecycle_takeover_fixture(
    root: &InstallStore,
) -> (LoadedManifest, PathBuf, File, InstalledRecord, PathBuf) {
    let manifest = LoadedManifest::from_slice(
        "new",
        br#"{"version":"1","url":"https://example.test/tool.exe","bin":[["tool.exe","tool"]]}"#,
    )
    .unwrap();
    let launcher = root.work().join("lifecycle-launcher.exe");
    fs::write(&launcher, b"MZ lifecycle fixture").unwrap();
    let (lease, record, base) = root
        .begin_lifecycle(
            lifecycle_stage(root, &manifest),
            &manifest,
            PathBuf::from("source.json"),
            Architecture::X64,
        )
        .unwrap();
    (manifest, launcher, lease, record, base)
}

/// Recheck lifecycle takeover under the writer lock and leave foreign files untouched.
#[cfg(windows)]
#[test]
fn lifecycle_takeover_revalidates_effective_shims_before_publication() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate(prepared_commands(&root, "old")).unwrap();

    let (manifest, launcher, _lease, mut record, base) = lifecycle_takeover_fixture(&root);
    root.lifecycle_commands(&mut record, &base, &manifest, Some(launcher.as_path()))
        .unwrap();
    root.environment_scope(&record).unwrap();
    root.integrate_lifecycle(
        &mut record,
        &base,
        &manifest,
        Some(launcher.as_path()),
        None,
        BTreeMap::new(),
    )
    .unwrap();
    root.finish_lifecycle(record, &base, &manifest).unwrap();
    drop(_lease);
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("new")
    );
    root.uninstall("new").unwrap();
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("old")
    );
}

/// Reject a foreign command that appears after hook preparation but before integration intent.
#[cfg(windows)]
#[test]
fn lifecycle_takeover_rejects_foreign_shim_files_before_intent() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let (manifest, launcher, _lease, mut record, base) = lifecycle_takeover_fixture(&root);
    root.lifecycle_commands(&mut record, &base, &manifest, Some(launcher.as_path()))
        .unwrap();
    root.environment_scope(&record).unwrap();
    let foreign = root.shims().join("tool.cmd");
    fs::write(&foreign, b"foreign command").unwrap();

    assert!(
        root.integrate_lifecycle(
            &mut record,
            &base,
            &manifest,
            Some(launcher.as_path()),
            None,
            BTreeMap::new(),
        )
        .is_err()
    );
    let journal: Journal = owned::json(&root.activation_journal("new"), RECORD_LIMIT).unwrap();
    assert!(matches!(journal.operation, Operation::PreInstallCompleted));
    assert_eq!(fs::read(foreign).unwrap(), b"foreign command");
}

/// Revalidate shim ownership after hooks and before writing final install intent.
#[cfg(windows)]
#[test]
fn lifecycle_takeover_revalidates_shims_at_final_commit() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let (manifest, launcher, _lease, mut record, base) = lifecycle_takeover_fixture(&root);
    root.lifecycle_commands(&mut record, &base, &manifest, Some(launcher.as_path()))
        .unwrap();
    root.environment_scope(&record).unwrap();
    root.integrate_lifecycle(
        &mut record,
        &base,
        &manifest,
        Some(launcher.as_path()),
        None,
        BTreeMap::new(),
    )
    .unwrap();
    let foreign = root.shims().join("tool.cmd");
    fs::write(&foreign, b"foreign command").unwrap();

    assert!(root.finish_lifecycle(record, &base, &manifest).is_err());
    let journal: Journal = owned::json(&root.activation_journal("new"), RECORD_LIMIT).unwrap();
    assert!(matches!(
        journal.operation,
        Operation::InstallIntegrationsStarted
    ));
    assert_eq!(fs::read(foreign).unwrap(), b"foreign command");
}

#[cfg(windows)]
#[test]
fn interrupted_provider_switch_recovers_from_its_journal() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate(prepared_commands(&root, "tool")).unwrap();
    root.activate(prepared_commands(&root, "other")).unwrap();
    let other = root.find("other").unwrap().unwrap();
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("other")
    );

    owned::publish_json(
        &root.shim_switch_journal(),
        &ShimSwitchJournal {
            schema_version: STATE_SCHEMA,
            alias: "tool".to_owned(),
            provider: "tool".to_owned(),
        },
        &root.work(),
    )
    .unwrap();
    crate::install::shims::remove(
        &root.shims(),
        &other.record.shims,
        other.record.shim_launcher_sha256.as_deref(),
    )
    .unwrap();

    assert!(root.recover().unwrap());
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("tool")
    );
    assert!(!root.shim_switch_journal().exists());
}

/// Complete a provider handoff interrupted immediately after shim publication.
#[cfg(windows)]
#[test]
fn interrupted_install_provider_handoff_recovers_and_retains_the_previous_provider() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate(prepared_commands(&root, "tool")).unwrap();

    root.activate_with(prepared_commands(&root, "other"), |point| {
        if point == Boundary::InstallShimsPublished {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    assert!(root.recover().unwrap());
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("other")
    );
    root.uninstall("other").unwrap();
    assert_eq!(
        root.selected_shim_provider("tool").unwrap().as_deref(),
        Some("tool")
    );
}

/// Resume config-only publication and executable-first removal without losing ownership.
#[cfg(windows)]
#[test]
fn recovery_handles_partially_published_and_removed_native_pairs() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    root.activate_with(prepared_commands(&root, "tool"), |point| {
        if point == Boundary::InstallLinked {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    let journal: Journal = owned::json(&root.activation_journal("tool"), RECORD_LIMIT).unwrap();
    let generation = root.generation_path("tool", &journal.generation);
    fs::hard_link(
        generation.join("shims/tool.shim"),
        root.shims().join("tool.shim"),
    )
    .unwrap();
    assert!(root.recover().unwrap());
    assert!(!root.recover().unwrap());
    assert!(root.shims().join("tool.exe").exists());
    root.uninstall_with("tool", |point| {
        if point == Boundary::UninstallIntent {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    fs::remove_file(root.shims().join("tool.exe")).unwrap();
    assert!(root.recover().unwrap());
    assert!(root.list().unwrap().is_empty());
    assert_eq!(fs::read_dir(root.shims()).unwrap().count(), 0);
}

/// Preserve every command when any recorded command's bytes no longer match ownership.
#[cfg(windows)]
#[test]
fn changed_commands_block_removal_before_other_aliases_are_deleted() {
    for extension in ["exe", "shim"] {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let package = root.activate(prepared_commands(&root, "tool")).unwrap();
        let path = root.shims().join(format!("tool-alias.{extension}"));
        let saved = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"foreign replacement").unwrap();
        assert!(root.uninstall("tool").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"foreign replacement");
        assert!(root.shims().join("tool.exe").exists());
        assert!(root.shims().join("tool.shim").exists());
        assert!(package.prefix.join("tool.exe").exists());
        fs::write(path, saved).unwrap();
        assert!(!root.recover().unwrap());
        assert_eq!(root.list().unwrap().len(), 1);
        root.uninstall("tool").unwrap();
        assert!(root.list().unwrap().is_empty());
    }
}

/// Refuse redirected current links and resume an interrupted empty link directory.
#[cfg(windows)]
#[test]
fn current_recovery_preserves_foreign_targets_and_handles_partial_unlink() {
    let directory = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep"), b"user").unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let package = root.activate(prepared(&root, "tool")).unwrap();
    junction::delete(&package.prefix).unwrap();
    fs::remove_dir(&package.prefix).unwrap();
    junction::create(outside.path(), &package.prefix).unwrap();
    assert!(root.find("tool").is_err());
    assert!(root.uninstall("tool").is_err());
    assert!(!root.journal().exists());
    assert_eq!(fs::read(outside.path().join("keep")).unwrap(), b"user");
    junction::delete(&package.prefix).unwrap();
    fs::remove_dir(&package.prefix).unwrap();
    junction::create(&package.payload, &package.prefix).unwrap();
    root.uninstall_with("tool", |point| {
        if point == Boundary::UninstallIntent {
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    junction::delete(&package.prefix).unwrap();
    assert!(root.recover().unwrap());
    assert!(root.list().unwrap().is_empty());
    assert_eq!(fs::read(outside.path().join("keep")).unwrap(), b"user");
}

/// Reconcile a crash during temporary-link creation before its atomic rename.
#[cfg(windows)]
#[test]
fn current_publication_recovers_empty_and_complete_temporary_junctions() {
    for complete in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        root.activate_with(prepared(&root, "tool"), |point| {
            if point == Boundary::InstallRenamed {
                Err(interrupt())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        let journal: Journal = owned::json(&root.activation_journal("tool"), RECORD_LIMIT).unwrap();
        let temporary = root
            .apps()
            .join("tool")
            .join(format!("{CURRENT_PREFIX}{}", journal.generation));
        if complete {
            junction::create(
                root.generation_path("tool", &journal.generation)
                    .join(PAYLOAD_DIR),
                &temporary,
            )
            .unwrap();
        } else {
            fs::create_dir(&temporary).unwrap();
        }
        assert!(root.recover().unwrap());
        assert!(!temporary.exists());
        let package = root.find("tool").unwrap().unwrap();
        assert_eq!(
            fs::read(package.prefix.join("tool.exe")).unwrap(),
            b"portable"
        );
        root.uninstall("tool").unwrap();
    }
}

#[test]
/// Keep prefixes stable while recording upstream versions only as metadata.
fn activation_listing_prefix_and_removal_preserve_opaque_versions() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "Tool")).unwrap();
    assert_eq!(installed.record.name, "tool");
    assert_eq!(installed.record.version, "release/with:opaque-version");
    assert_eq!(installed.prefix, root.apps().join("tool/current"));
    assert_eq!(
        installed.payload,
        root.generation_path("tool", &installed.record.generation)
            .join(PAYLOAD_DIR)
    );
    assert_ne!(installed.prefix, installed.payload);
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
fn hold_updates_only_active_record_and_is_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "Tool")).unwrap();
    let generation = installed.record.generation.clone();
    let timestamp = installed.record.updated_at;

    assert!(root.set_held("TOOL", true).unwrap());
    assert!(!root.set_held("tool", true).unwrap());
    let held = root.find("tool").unwrap().unwrap();
    assert!(held.record.held);
    assert_eq!(held.record.generation, generation);
    assert_eq!(held.record.updated_at, timestamp);

    assert!(root.set_held("tool", false).unwrap());
    assert!(!root.find("tool").unwrap().unwrap().record.held);
    assert!(matches!(
        root.set_held("missing", true),
        Err(StateError::NotInstalled { .. })
    ));
}

#[test]
/// Reject foreign installation directories while preserving their contents.
fn foreign_roots_names_and_unrecognized_entries_are_preserved() {
    let directory = tempfile::tempdir().unwrap();
    let apps = directory.path().join(APPS_DIR);
    fs::create_dir(&apps).unwrap();
    fs::write(apps.join("keep"), b"user").unwrap();
    assert!(InstallStore::initialize(directory.path()).is_err());
    assert_eq!(fs::read(apps.join("keep")).unwrap(), b"user");
    assert!(!directory.path().join(".dokan-root").exists());
    fs::remove_file(apps.join("keep")).unwrap();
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

/// Share the selected root without adopting or modifying sibling bucket/user files.
#[test]
fn installation_claims_only_empty_reserved_namespaces_in_a_shared_root() {
    let directory = tempfile::tempdir().unwrap();
    for child in [
        APPS_DIR,
        "state/install",
        super::super::shims::SHIMS_DIR,
        "buckets",
    ] {
        fs::create_dir_all(directory.path().join(child)).unwrap();
    }
    fs::write(
        directory.path().join("state/buckets.json"),
        b"bucket registry contents",
    )
    .unwrap();
    fs::write(directory.path().join("keep"), b"unrelated file").unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let package = root.activate(prepared(&root, "tool")).unwrap();
    assert_eq!(package.prefix, root.path().join("apps/tool/current"));
    assert_eq!(root.shims(), root.path().join("shims"));
    assert!(!root.path().join("apps/apps").exists());
    root.uninstall("tool").unwrap();
    assert_eq!(
        fs::read(directory.path().join("keep")).unwrap(),
        b"unrelated file"
    );
    assert_eq!(
        fs::read(directory.path().join("state/buckets.json")).unwrap(),
        b"bucket registry contents"
    );
}

/// Refuse each occupied reserved namespace even when the parent contains valid bucket data.
#[test]
fn nonempty_reserved_directories_are_never_adopted_without_ownership() {
    for child in [APPS_DIR, "state/install", super::super::shims::SHIMS_DIR] {
        let directory = tempfile::tempdir().unwrap();
        let occupied = directory.path().join(child);
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("keep"), b"foreign").unwrap();
        assert!(InstallStore::initialize(directory.path()).is_err());
        assert!(!directory.path().join(".dokan-root").exists());
        assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"foreign");
    }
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
    let manifest = installed.payload.parent().unwrap().join(MANIFEST_FILE);
    fs::write(&manifest, b"{}").unwrap();
    assert!(root.find("tool").is_err());
    assert!(root.uninstall("tool").is_err());
    assert!(installed.prefix.join("tool.exe").exists());
}

#[test]
fn unknown_record_data_is_read_and_retained_but_future_versions_fail() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    let path = installed.payload.parent().unwrap().join(RECORD_FILE);
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["custom"] = serde_json::json!({"data":"preserved"});
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(
        root.find("tool").unwrap().unwrap().record.extensions["custom"]["data"],
        "preserved"
    );
    for schema in [3, 999] {
        record["schema_version"] = serde_json::json!(schema);
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(root.uninstall("tool").is_err());
        assert!(path.exists());
        assert_eq!(
            fs::read(installed.payload.join("tool.exe")).unwrap(),
            b"portable"
        );
    }
}

#[test]
/// Recover idempotently from each committed install and removal boundary.
fn interrupted_install_and_uninstall_roll_forward_and_recovery_is_idempotent() {
    for stop in [
        Boundary::InstallIntent,
        Boundary::InstallRenamed,
        Boundary::InstallLinked,
        Boundary::InstallShimsPublished,
        Boundary::InstallEnvironmentApplied,
        Boundary::InstallPersistenceApplied,
        Boundary::UninstallIntent,
        Boundary::UninstallShimsRemoved,
        Boundary::UninstallUnlinked,
        Boundary::UninstallRenamed,
        Boundary::UninstallPurged,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let result = if matches!(
            stop,
            Boundary::InstallIntent
                | Boundary::InstallRenamed
                | Boundary::InstallLinked
                | Boundary::InstallShimsPublished
                | Boundary::InstallEnvironmentApplied
                | Boundary::InstallPersistenceApplied
        ) {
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
        let journal = if matches!(
            stop,
            Boundary::InstallIntent
                | Boundary::InstallRenamed
                | Boundary::InstallLinked
                | Boundary::InstallShimsPublished
                | Boundary::InstallEnvironmentApplied
                | Boundary::InstallPersistenceApplied
        ) {
            root.activation_journal("tool")
        } else {
            root.removal_journal("tool")
        };
        assert!(journal.exists(), "journal missing at {stop:?}");
        assert!(root.recover().unwrap(), "recovery did not run at {stop:?}");
        assert!(!root.recover().unwrap());
        let installed = matches!(
            stop,
            Boundary::InstallIntent
                | Boundary::InstallRenamed
                | Boundary::InstallLinked
                | Boundary::InstallShimsPublished
                | Boundary::InstallEnvironmentApplied
                | Boundary::InstallPersistenceApplied
        );
        assert_eq!(root.find("tool").unwrap().is_some(), installed);
    }
}

#[test]
fn pending_activation_does_not_block_unrelated_install_and_retains_its_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let active = root.apps().join("broken");
    root.activate_with(prepared(&root, "broken"), |point| {
        if point == Boundary::InstallIntent {
            fs::create_dir(&active).unwrap();
            fs::write(active.join("foreign"), b"keep").unwrap();
            Err(interrupt())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    let journal: Journal = owned::json(&root.activation_journal("broken"), RECORD_LIMIT).unwrap();
    let workspace = root.transactions().join(&journal.generation);

    root.activate(prepared(&root, "independent")).unwrap();
    assert!(workspace.join(PAYLOAD_DIR).join("tool.exe").exists());
    assert!(matches!(
        root.find("broken"),
        Err(StateError::RecoveryPending { .. })
    ));
    assert_eq!(
        root.list()
            .unwrap()
            .iter()
            .map(|package| package.record.name.as_str())
            .collect::<Vec<_>>(),
        ["independent"]
    );

    fs::remove_dir_all(&active).unwrap();
    assert!(root.recover().unwrap());
    assert!(root.find("broken").unwrap().is_some());
    assert!(root.find("independent").unwrap().is_some());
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
    let trash = root.transactions().join(&installed.record.generation);
    let selected = trash
        .join(GENERATIONS_DIR)
        .join(&installed.record.generation);
    fs::remove_file(selected.join(RECORD_FILE)).unwrap();
    fs::remove_file(selected.join("payload/tool.exe")).unwrap();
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
        fs::write(root.journal(), serde_json::to_vec(&serde_json::json!({"schema_version":STATE_SCHEMA,"operation":"uninstall","name":name,"generation":generation})).unwrap()).unwrap();
        assert!(root.recover().is_err());
        assert!(installed.prefix.exists());
        fs::remove_file(root.journal()).unwrap();
    }
    fs::write(
        installed.payload.parent().unwrap().join(RECORD_FILE),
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
    let journal: Journal = owned::json(&root.activation_journal("tool"), RECORD_LIMIT).unwrap();
    let active = root.apps().join("tool");
    fs::create_dir(&active).unwrap();
    fs::write(active.join("keep"), b"foreign").unwrap();
    assert!(root.recover().is_ok());
    assert!(root.activation_journal("tool").exists());
    assert!(
        root.transactions().join(&journal.generation).exists()
            || root
                .generation_path("tool", &journal.generation)
                .join(PAYLOAD_DIR)
                .exists()
    );
    assert_eq!(fs::read(active.join("keep")).unwrap(), b"foreign");
    fs::remove_file(active.join("keep")).unwrap();
    fs::remove_dir(active).unwrap();
    fs::remove_file(root.activation_journal("tool")).unwrap();
    owned::publish_json(
        &root.journal(),
        &Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Uninstall,
            purge: false,
            hook: None,
            previous_generation: None,
            selected_shims: None,
            reset_migration: None,
            name: "other".to_owned(),
            generation: journal.generation,
        },
        &root.work(),
    )
    .unwrap();
    assert!(root.recover().is_ok());
    assert!(root.removal_journal("other").exists());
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
    let trash_payload = root
        .transactions()
        .join(&package.record.generation)
        .join(GENERATIONS_DIR)
        .join(&package.record.generation)
        .join("payload/tool.exe");
    assert!(package.payload.join("tool.exe").exists() || trash_payload.exists());
    drop(guard);
    if root.removal_journal("tool").exists() {
        assert!(root.recover().unwrap());
    } else {
        root.uninstall("tool").unwrap();
    }
    assert!(root.find("tool").unwrap().is_none());
}

#[cfg(windows)]
#[tokio::test]
async fn locked_removed_package_reports_cleanup_and_batch_recovery_completes_it() {
    use std::os::windows::fs::OpenOptionsExt;

    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    let transaction = root.transactions().join(&installed.record.generation);
    let payload = transaction
        .join(GENERATIONS_DIR)
        .join(&installed.record.generation)
        .join(PAYLOAD_DIR)
        .join("tool.exe");
    let mut guard = None;
    let error = root
        .uninstall_with("tool", |point| {
            if point == Boundary::UninstallRenamed {
                guard = Some(
                    File::options()
                        .read(true)
                        .share_mode(0)
                        .open(&payload)
                        .unwrap(),
                );
            }
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(
        error,
        StateError::UninstallCleanup { ref name, .. } if name == "tool"
    ));
    assert!(error.to_string().contains("cannot delete files"));
    assert!(error.to_string().contains("Close 'tool' if it is running"));
    assert!(root.removal_journal("tool").exists());

    drop(guard);
    let report = super::super::uninstall::run(
        crate::InstallOptions::new(Architecture::X64),
        None,
        &root,
        &["tool".to_owned()],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(report.results[0].result.is_ok());
    assert!(report.results[0].recovered);
    assert!(root.find("tool").unwrap().is_none());
    assert!(!root.removal_journal("tool").exists());

    let absent = super::super::uninstall::run(
        crate::InstallOptions::new(Architecture::X64),
        None,
        &root,
        &["tool".to_owned()],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!absent.results[0].recovered);
    assert!(matches!(
        absent.results[0].result,
        Err(crate::InstallError::State(StateError::NotInstalled { .. }))
    ));
}

#[test]
/// Use real process exits to prove recovery does not depend on Rust destructors.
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
            root.activate_with(prepared_commands(&root, "tool"), checkpoint)
                .unwrap();
        } else {
            root.activate(prepared_commands(&root, "tool")).unwrap();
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
        Boundary::InstallLinked,
        Boundary::InstallShimsPublished,
        Boundary::InstallEnvironmentApplied,
        Boundary::InstallPersistenceApplied,
        Boundary::UninstallIntent,
        Boundary::UninstallShimsRemoved,
        Boundary::UninstallUnlinked,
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
        let installed = matches!(
            stop,
            Boundary::InstallIntent
                | Boundary::InstallRenamed
                | Boundary::InstallLinked
                | Boundary::InstallShimsPublished
                | Boundary::InstallEnvironmentApplied
                | Boundary::InstallPersistenceApplied
        );
        assert_eq!(root.find("tool").unwrap().is_some(), installed);
        #[cfg(windows)]
        for alias in ["tool", "tool-alias"] {
            assert_eq!(
                root.shims().join(format!("{alias}.exe")).exists(),
                installed
            );
            assert_eq!(
                root.shims().join(format!("{alias}.shim")).exists(),
                installed
            );
        }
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

/// Build a stable lifecycle payload without a process or network request.
fn lifecycle_stage(root: &InstallStore, manifest: &LoadedManifest) -> StagedPackage {
    let input = root.work().join("lifecycle-input");
    fs::write(&input, b"defaults").unwrap();
    stage_package(
        &manifest.plan(Architecture::X64).unwrap(),
        vec![File::open(input).unwrap()],
        &root.work(),
        StagingLimits::default(),
        &CancellationToken::new(),
    )
    .unwrap()
}

/// A live operation blocks automatic recovery while leaving the short writer lease available.
#[test]
fn interrupted_hook_preparation_is_removed_without_replaying_scripts() {
    for published_current in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let manifest = LoadedManifest::from_slice("hook", br#"{"version":"1","url":"https://example.test/tool.txt","pre_install":"throw 'never replay'"}"#).unwrap();
        let (lease, record, base) = root
            .begin_lifecycle(
                lifecycle_stage(&root, &manifest),
                &manifest,
                PathBuf::from("source.json"),
                Architecture::X64,
            )
            .unwrap();
        assert!(matches!(root.recover(), Err(StateError::Busy)));
        assert!(matches!(root.list(), Err(StateError::Busy)));
        drop(root.lock().unwrap());
        if published_current {
            root.environment_scope(&record).unwrap();
        }
        fs::write(
            base.join(PAYLOAD_DIR).join("hook-once.txt"),
            b"completed once",
        )
        .unwrap();
        let saved = root.persist().join("keep.txt");
        fs::write(&saved, b"independent saved data").unwrap();
        drop(lease);
        assert!(root.recover().unwrap());
        assert!(!root.recover().unwrap());
        assert!(root.list().unwrap().is_empty());
        assert!(!base.exists());
        assert_eq!(fs::read(saved).unwrap(), b"independent saved data");
    }
}

/// Native recovery relinks persisted files and directories and finishes an interrupted purge.
#[test]
fn persistence_recovery_reconciles_partial_links_and_purge_without_deleting_saved_data() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let manifest = LoadedManifest::from_slice(
        "saved",
        br#"{"version":"1","url":"https://example.test/tool.txt","persist":["tool.txt","folder"]}"#,
    )
    .unwrap();
    let (lease, record, base) = root
        .begin_lifecycle(
            lifecycle_stage(&root, &manifest),
            &manifest,
            PathBuf::from("source.json"),
            Architecture::X64,
        )
        .unwrap();
    let installed = root
        .commit_lifecycle(record, &base, &manifest, None, None, BTreeMap::new())
        .unwrap();
    let data = root.persist().join("saved");
    let payload = installed.payload;
    super::super::persist::unlink(&payload, &data, &installed.record.persistence).unwrap();
    let journal = Journal {
        schema_version: STATE_SCHEMA,
        operation: Operation::Install,
        name: "saved".to_owned(),
        generation: installed.record.generation,
        previous_generation: None,
        selected_shims: None,
        purge: false,
        hook: None,
        reset_migration: None,
    };
    owned::publish_json(&root.activation_journal("saved"), &journal, &root.work()).unwrap();
    assert!(
        root.settle_at(&journal, &root.activation_journal("saved"), |point| {
            if point == Boundary::InstallPersistenceApplied {
                Err(interrupt())
            } else {
                Ok(())
            }
        })
        .is_err()
    );
    drop(lease);
    assert!(root.recover().unwrap());
    assert_eq!(fs::read(payload.join("tool.txt")).unwrap(), b"defaults");
    fs::write(payload.join("tool.txt"), b"edited").unwrap();
    assert_eq!(fs::read(data.join("tool.txt")).unwrap(), b"edited");
    assert!(
        root.uninstall_impl("saved", true, |point| {
            if point == Boundary::UninstallRenamed {
                Err(interrupt())
            } else {
                Ok(())
            }
        })
        .is_err()
    );
    assert!(data.exists());
    assert!(root.recover().unwrap());
    assert!(!data.exists());
    assert!(root.list().unwrap().is_empty());
}

/// Cleanup remains recoverable after preparation metadata was partly removed.
#[test]
fn interrupted_preparation_cleanup_does_not_require_deleted_record_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let manifest = LoadedManifest::from_slice(
        "hook",
        br#"{"version":"1","url":"https://example.test/tool.txt"}"#,
    )
    .unwrap();
    let (lease, record, base) = root
        .begin_lifecycle(
            lifecycle_stage(&root, &manifest),
            &manifest,
            PathBuf::from("source.json"),
            Architecture::X64,
        )
        .unwrap();
    root.environment_scope(&record).unwrap();
    let active = root.apps().join("hook");
    let current = active.join(CURRENT_DIR);
    super::super::current::unpublish(
        &current,
        &active.join(format!("{CURRENT_PREFIX}{}", record.generation)),
        &base.join(PAYLOAD_DIR),
    )
    .unwrap();
    owned::replace_json(
        &root.activation_journal("hook"),
        &Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::AbandonPreparation,
            name: record.name,
            generation: record.generation,
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        },
        &root.work(),
    )
    .unwrap();
    fs::remove_file(base.join(RECORD_FILE)).unwrap();
    fs::remove_file(base.join(MANIFEST_FILE)).unwrap();
    drop(lease);
    assert!(root.recover().unwrap());
    assert!(!active.exists());
    assert!(root.list().unwrap().is_empty());
}

/// Initialize a missing optional integration namespace in an established store.
#[test]
fn initialization_creates_missing_persist_directory_and_preserves_installed_data() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let installed = root.activate(prepared(&root, "tool")).unwrap();
    fs::remove_dir(root.persist()).unwrap();
    assert_eq!(
        InstallStore::open(directory.path())
            .unwrap()
            .list()
            .unwrap()
            .len(),
        1
    );
    assert!(!root.persist().exists());
    let root = InstallStore::initialize(directory.path()).unwrap();
    assert!(root.persist().is_dir());
    assert_eq!(
        root.find("tool").unwrap().unwrap().payload,
        installed.payload
    );
    assert_eq!(
        fs::read(installed.prefix.join("tool.exe")).unwrap(),
        b"portable"
    );
}

/// Preparation recovery must tolerate a crash between manifest and record replacement.
#[test]
fn interrupted_manifest_replacement_abandons_preparation_without_replaying_hooks() {
    let directory = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(directory.path()).unwrap();
    let original = LoadedManifest::from_slice(
        "single",
        br#"{"version":"1","url":"https://example.test/tool.txt"}"#,
    )
    .unwrap();
    let (lease, record, base) = root
        .begin_lifecycle(
            lifecycle_stage(&root, &original),
            &original,
            PathBuf::from("source.json"),
            Architecture::X64,
        )
        .unwrap();
    root.environment_scope(&record).unwrap();
    owned::replace_bytes(
        &base.join(MANIFEST_FILE),
        br#"{"version":"1","url":"https://example.test/tool.txt","description":"changed by hook"}"#,
        &root.work(),
    )
    .unwrap();
    drop(lease);
    assert!(root.recover().unwrap());
    assert!(!root.recover().unwrap());
    assert!(root.list().unwrap().is_empty());
    assert!(!base.exists());
}

/// Metadata temporaries belong to temp/install and survive an active lease until safe recovery.
#[test]
fn metadata_work_is_recovered_only_when_the_installation_operation_is_idle() {
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(fixture.path()).unwrap();
    let temporary = owned::metadata_temporary(&root.work()).unwrap();
    assert_eq!(temporary.path().parent(), Some(root.work().as_path()));
    let (file, abandoned) = temporary.keep().unwrap();
    drop(file);
    let unrelated = root.work().join("keep.txt");
    fs::write(&unrelated, b"unrelated").unwrap();
    let lease = root.operation_lock().unwrap();
    assert!(matches!(
        InstallStore::initialize(root.path()),
        Err(StateError::Busy)
    ));
    assert!(abandoned.exists());
    drop(lease);
    InstallStore::initialize(root.path()).unwrap();
    assert!(!abandoned.exists());
    assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(root.state()).unwrap().count(), 7);
    assert!(root.state().join("workspaces").is_dir());
}

/// Process termination at script boundaries must never replay hooks or accidentally honor deferred purge.
#[cfg(windows)]
#[test]
fn lifecycle_script_boundaries_recover_after_abrupt_process_exit() {
    const ROOT: &str = "DOKAN_LIFECYCLE_CRASH_ROOT";
    const PHASE: &str = "DOKAN_LIFECYCLE_CRASH_PHASE";
    if let Some(path) = std::env::var_os(ROOT) {
        let root = InstallStore::initialize(Path::new(&path)).unwrap();
        let phase = std::env::var(PHASE).unwrap();
        fs::create_dir_all(root.persist().join("hook")).unwrap();
        fs::write(root.persist().join("hook/count"), b"once").unwrap();
        if phase == "installer-file" {
            let manifest = LoadedManifest::from_slice(
                "hook",
                br#"{"version":"1","url":"https://example.test/tool.txt","installer":{"file":"setup.exe"}}"#,
            )
            .unwrap();
            let (_lease, record, _) = root
                .begin_lifecycle(
                    lifecycle_stage(&root, &manifest),
                    &manifest,
                    PathBuf::from("source.json"),
                    Architecture::X64,
                )
                .unwrap();
            root.lifecycle_hook(&record, crate::HookPhase::Installer, true)
                .unwrap();
            std::process::exit(86);
        }
        if phase == "integrations" {
            let manifest = LoadedManifest::from_slice(
                "hook",
                br#"{"version":"1","url":"https://example.test/tool.txt","persist":"tool.txt","env_add_path":".","shortcuts":[["tool.txt","Tool"]],"psmodule":{"name":"Fixture"}}"#,
            )
            .unwrap();
            let (_lease, mut record, base) = root
                .begin_lifecycle(
                    lifecycle_stage(&root, &manifest),
                    &manifest,
                    PathBuf::from("source.json"),
                    Architecture::X64,
                )
                .unwrap();
            let shortcuts = root.work().join("shortcuts");
            let modules = root.work().join("modules");
            fs::create_dir(&shortcuts).unwrap();
            fs::create_dir(&modules).unwrap();
            record.integration_targets = super::super::IntegrationTargets {
                shortcuts: Some(shortcuts),
                modules: Some(modules),
            };
            let target = super::super::EnvironmentTarget::at_key(format!(
                r"Software\dokan\Tests\{}-integrations",
                root.path().file_name().unwrap().to_string_lossy()
            ))
            .unwrap();
            root.integrate_lifecycle(
                &mut record,
                &base,
                &manifest,
                None,
                Some(target),
                BTreeMap::new(),
            )
            .unwrap();
            std::process::exit(86);
        }
        root.activate(prepared(&root, "hook")).unwrap();
        let (_lease, installed, _) = root.begin_uninstall("hook", InstallScope::User).unwrap();
        if phase == "native-removal" {
            let journal = Journal {
                schema_version: STATE_SCHEMA,
                operation: Operation::UninstallWithPostHook,
                name: "hook".into(),
                generation: installed.record.generation.clone(),
                previous_generation: None,
                selected_shims: None,
                purge: false,
                hook: None,
                reset_migration: None,
            };
            owned::replace_json(&root.removal_journal("hook"), &journal, &root.work()).unwrap();
            root.settle_at(&journal, &root.removal_journal("hook"), |boundary| {
                if boundary == Boundary::UninstallRenamed {
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        }
        if phase == "post-removal" {
            root.remove_for_hooks(&installed.record).unwrap();
        }
        std::process::exit(86);
    }
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::lifecycle_script_boundaries_recover_after_abrupt_process_exit");
    for phase in [
        "installer-file",
        "integrations",
        "pre-removal",
        "native-removal",
        "post-removal",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test])
            .env(ROOT, fixture.path())
            .env(PHASE, phase)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(86), "{phase}: {output:?}");
        let root = InstallStore::open(fixture.path()).unwrap();
        if phase == "installer-file" {
            let journal: Journal =
                owned::json(&root.activation_journal("hook"), RECORD_LIMIT).unwrap();
            assert_eq!(journal.hook, Some((crate::HookPhase::Installer, true)));
        }
        assert!(root.recover().unwrap());
        assert!(!root.recover().unwrap());
        assert_eq!(root.find("hook").unwrap().is_some(), phase == "pre-removal");
        assert_eq!(
            fs::read(root.persist().join("hook/count")).unwrap(),
            b"once"
        );
        if phase == "integrations" {
            assert!(!root.work().join("shortcuts/Tool.lnk").exists());
            assert!(fs::symlink_metadata(root.work().join("modules/hook/Fixture")).is_err());
            let key = format!(
                r"Software\dokan\Tests\{}-integrations",
                root.path().file_name().unwrap().to_string_lossy()
            );
            let registry = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                .open_subkey(&key)
                .unwrap();
            assert!(registry.get_value::<String, _>("PATH").is_err());
            assert!(
                registry
                    .get_value::<String, _>(super::super::DOKAN_PATH_ENV)
                    .is_err()
            );
            assert!(registry.get_value::<String, _>("PSModulePath").is_err());
            winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                .delete_subkey_all(key)
                .unwrap();
            assert_eq!(
                fs::read(root.persist().join("hook/tool.txt")).unwrap(),
                b"defaults"
            );
        }
    }
}
