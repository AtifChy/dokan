use std::{
    fs,
    sync::{Arc, Mutex},
};

use dokan_core::{
    Architecture, CancellationToken, InstallOptions, InstallPackageEvent, InstallPhase,
    InstallRequest, LocalRepository, PortableInstaller, ProxyPolicy, UpdateOptions,
    UpdatePackageOutcome, UpdateRequest,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "support/install_fixture.rs"]
mod install_fixture;

use install_fixture::Fixture;

#[cfg(windows)]
fn installer_with_shims(fixture: &Fixture) -> PortableInstaller {
    let launcher = fixture.directory.path().join("launcher.exe");
    fs::write(&launcher, b"MZ fixture launcher").unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.cache = dokan_core::CacheMode::Bypass;
    options.shim_launcher = Some(launcher);
    PortableInstaller::new(options).unwrap()
}

/// Install fixture roots before exercising update-only admission.
async fn install(f: &Fixture, names: &[&str]) {
    let report = f
        .installer()
        .install_requests(
            &f.root,
            f.repository(&["main"]),
            names
                .iter()
                .map(|n| InstallRequest::Package(n.parse().unwrap()))
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0, "{report:?}");
}

#[cfg(windows)]
#[tokio::test]
async fn updates_preserve_selected_shim_providers_and_promote_on_alias_removal() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    f.write("main", "alt", Value::Null);
    for name in ["app", "alt"] {
        f.edit("main", name, "url", json!(format!("{}/{name}.exe", f.url)));
        f.edit(
            "main",
            name,
            "bin",
            json!([[format!("{name}.exe"), "shared"]]),
        );
    }
    let mut installer = installer_with_shims(&f);
    let report = installer
        .install_requests(
            &f.root,
            f.repository(&["main"]),
            ["app", "alt"]
                .into_iter()
                .map(|name| InstallRequest::Package(name.parse().unwrap()))
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    assert_eq!(
        f.root.selected_shim_provider("shared").unwrap().as_deref(),
        Some("alt")
    );

    f.edit("main", "app", "version", json!("2.0"));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(
        f.root.selected_shim_provider("shared").unwrap().as_deref(),
        Some("alt")
    );

    f.edit("main", "alt", "version", json!("2.0"));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("alt".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(
        f.root.selected_shim_provider("shared").unwrap().as_deref(),
        Some("alt")
    );

    f.edit("main", "alt", "version", json!("3.0"));
    f.edit("main", "alt", "bin", json!([["alt.exe", "unique"]]));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("alt".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(
        f.root.selected_shim_provider("shared").unwrap().as_deref(),
        Some("app")
    );
    assert_eq!(
        f.root.selected_shim_provider("unique").unwrap().as_deref(),
        Some("alt")
    );

    f.edit("main", "alt", "version", json!("4.0"));
    f.edit("main", "alt", "bin", Value::Null);
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("alt".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(
        f.root.selected_shim_provider("shared").unwrap().as_deref(),
        Some("app")
    );
    assert_eq!(f.root.selected_shim_provider("unique").unwrap(), None);
}

#[cfg(windows)]
#[tokio::test]
async fn selecting_a_retained_generation_restores_its_owned_command_provider() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    f.edit("main", "app", "url", json!(format!("{}/app.exe", f.url)));
    f.edit("main", "app", "bin", json!([["app.exe", "app-command"]]));
    let mut installer = installer_with_shims(&f);
    let report = installer
        .install_requests(
            &f.root,
            f.repository(&["main"]),
            vec![InstallRequest::Package("app".parse().unwrap())],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    f.edit("main", "app", "version", json!("2.0"));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");

    assert_eq!(
        f.root
            .select_generation("app", "1.0")
            .unwrap()
            .record
            .version,
        "1.0"
    );
    assert_eq!(
        f.root
            .selected_shim_provider("app-command")
            .unwrap()
            .as_deref(),
        Some("app")
    );
    assert_eq!(
        f.root
            .select_generation("app", "2.0")
            .unwrap()
            .record
            .version,
        "2.0"
    );
    assert_eq!(
        f.root
            .selected_shim_provider("app-command")
            .unwrap()
            .as_deref(),
        Some("app")
    );
}

/// Discovery-only updates keep their outcomes and verification without claiming package work.
#[tokio::test]
async fn unchanged_and_rejected_updates_emit_no_work_phases_but_changed_updates_do() {
    use dokan_core::InstallPhase;
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    let initial = f.root.find("app").unwrap().unwrap();
    let requests = f.requests.lock().unwrap().len();
    let phases = Arc::new(Mutex::new(Vec::new()));
    let mut installer = f.installer();
    installer.set_phase_observer(Some({
        let phases = phases.clone();
        Arc::new(move |phase| phases.lock().unwrap().push(phase))
    }));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::All],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.unchanged_count(), 1);
    assert_eq!(report.failed_requests(), 0);
    assert!(phases.lock().unwrap().is_empty());
    assert_eq!(f.requests.lock().unwrap().len(), requests);
    let unchanged = report.packages[0].outcome.package().unwrap();
    assert_eq!(unchanged.record.generation, initial.record.generation);
    assert_eq!(unchanged.record.updated_at, initial.record.updated_at);

    let mut unavailable = LocalRepository::new();
    unavailable.add_unavailable_bucket("main").unwrap();
    let report = installer
        .update_requests(
            &f.root,
            unavailable,
            vec![UpdateRequest::All],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert_eq!(report.unchanged_count(), 0);
    assert!(phases.lock().unwrap().is_empty());

    f.edit("main", "app", "version", json!("2.0"));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::All],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1);
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(
        *phases.lock().unwrap(),
        [
            InstallPhase::Preparing,
            InstallPhase::Fetching,
            InstallPhase::Installing
        ]
    );
}

#[tokio::test]
async fn held_packages_skip_named_all_and_forced_updates_until_unheld() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    let original = f.root.find("app").unwrap().unwrap();
    f.root.set_held("app", true).unwrap();

    let mut unavailable = LocalRepository::new();
    unavailable.add_unavailable_bucket("main").unwrap();
    let report = f
        .installer()
        .update_requests(
            &f.root,
            unavailable,
            vec![UpdateRequest::All],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(report.unchanged_count(), 1);

    f.edit("main", "app", "version", json!("2.0"));

    for (requests, force) in [
        (vec![UpdateRequest::All], false),
        (vec![UpdateRequest::Package("app".parse().unwrap())], true),
    ] {
        let report = f
            .installer()
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                requests,
                UpdateOptions {
                    force,
                    ..UpdateOptions::default()
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 0);
        assert_eq!(report.unchanged_count(), 1);
        assert!(matches!(
            report.packages[0].outcome,
            dokan_core::UpdatePackageOutcome::Unchanged {
                reason: dokan_core::UpdateSkipReason::Held,
                ..
            }
        ));
        let active = f.root.find("app").unwrap().unwrap();
        assert_eq!(active.record.generation, original.record.generation);
        assert!(active.record.held);
    }

    f.root.set_held("app", false).unwrap();
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.updated_count(), 1);
    assert!(!f.root.find("app").unwrap().unwrap().record.held);
}

/// Both roots share the installed held dependency even after its recipe disappears.
#[tokio::test]
async fn shared_held_dependency_is_reported_once_without_a_live_manifest() {
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "a", json!("dep"));
    f.write("main", "b", json!("dep"));
    install(&f, &["a", "b"]).await;
    f.root.set_held("dep", true).unwrap();
    fs::remove_file(f.directory.path().join("main/dep.json")).unwrap();

    let report = update(&f, &["a", "b"], false).await;
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    assert_eq!(report.packages.len(), 3);
    let mut deps = report.packages.iter().filter(|p| p.name == "dep");
    assert!(matches!(
        deps.next().map(|p| &p.outcome),
        Some(UpdatePackageOutcome::Unchanged {
            reason: dokan_core::UpdateSkipReason::Held,
            ..
        })
    ));
    assert!(deps.next().is_none());
}

/// A held dependency still consumes a slot in the update graph.
#[tokio::test]
async fn held_dependency_cannot_exceed_the_package_limit() {
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "app", json!("dep"));
    install(&f, &["app"]).await;
    f.root.set_held("dep", true).unwrap();
    fs::remove_file(f.directory.path().join("main/dep.json")).unwrap();

    let mut options = UpdateOptions::default();
    options.limits.max_packages = 1;
    let report = f
        .installer()
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            options,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert_eq!(report.packages.len(), 1);
    assert!(matches!(
        report.packages[0].outcome.error(),
        Some(dokan_core::InstallError::Manifest(error))
            if matches!(error.as_ref(), dokan_core::Error::ResolutionLimit { resource: "packages", limit: 1 })
    ));
}

/// Conflicting bucket qualifications fail both requests against the same held node.
#[tokio::test]
async fn conflicting_held_requests_fail_in_either_order() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    f.root.set_held("app", true).unwrap();
    fs::remove_file(f.directory.path().join("main/app.json")).unwrap();

    for names in [["main/app", "other/app"], ["other/app", "main/app"]] {
        let report = update(&f, &names, false).await;
        assert_eq!(report.failed_requests(), 2, "{report:?}");
        assert_eq!(report.packages.len(), 1);
        assert!(matches!(report.requests.as_slice(), [Ok(0), Ok(0)]));
        assert!(matches!(
            report.packages[0].outcome.error(),
            Some(dokan_core::InstallError::DependencyMismatch { .. })
        ));
    }
}

/// Resolve every operand from the explicit fixture repository.
async fn update(f: &Fixture, names: &[&str], force: bool) -> dokan_core::UpdateBatchReport {
    f.installer()
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            names
                .iter()
                .map(|n| UpdateRequest::Package(n.parse().unwrap()))
                .collect(),
            UpdateOptions {
                force,
                ..Default::default()
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn newer_versions_replace_and_retain_one_previous_generation() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    let initial = f.root.find("app").unwrap().unwrap();
    let mut updated_at = initial.record.updated_at.unwrap();
    for version in ["2.0", "3.0"] {
        f.edit("main", "app", "version", json!(version));
        let report = update(&f, &["app"], false).await;
        assert_eq!(report.failed_requests(), 0, "{report:?}");
        assert_eq!(report.updated_count(), 1);
        assert_eq!(report.installed_count(), 0);
        let package = report.packages[0].outcome.package().unwrap();
        assert_eq!(package.record.version, version);
        assert!(
            package
                .record
                .updated_at
                .is_some_and(|time| time > updated_at)
        );
        updated_at = package.record.updated_at.unwrap();
        assert_eq!(
            fs::read_dir(package.payload.parent().unwrap().parent().unwrap())
                .unwrap()
                .count(),
            2
        );
    }
    let unchanged = update(&f, &["app"], false).await;
    assert_eq!(
        unchanged.packages[0]
            .outcome
            .package()
            .unwrap()
            .record
            .updated_at,
        Some(updated_at)
    );
    assert!(!initial.payload.exists());
    f.root.uninstall("app").unwrap();
}

#[tokio::test]
async fn selecting_a_retained_generation_restores_its_version_and_saved_data() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    f.edit("main", "app", "persist", json!("app.txt"));
    install(&f, &["app"]).await;
    let saved = f.root.persist().join("app/app.txt");
    fs::write(&saved, b"keep saved data").unwrap();
    f.edit("main", "app", "version", json!("2.0"));
    assert_eq!(update(&f, &["app"], false).await.failed_requests(), 0);

    let selected = f.root.select_generation("app", "1.0").unwrap();
    assert_eq!(selected.record.version, "1.0");
    assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "1.0");
    assert_eq!(fs::read(saved).unwrap(), b"keep saved data");
    f.root.uninstall("app").unwrap();
}

#[tokio::test]
async fn cleanup_removes_inactive_generations_and_preserves_current_generation() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    f.edit("main", "app", "persist", json!("app.txt"));
    install(&f, &["app"]).await;
    let saved = f.root.persist().join("app/app.txt");
    fs::write(&saved, b"keep saved data").unwrap();
    for version in ["2.0", "3.0"] {
        f.edit("main", "app", "version", json!(version));
        assert_eq!(update(&f, &["app"], false).await.failed_requests(), 0);
    }
    let active = f.root.find("app").unwrap().unwrap();
    let result = f.root.cleanup(Some(&["app".to_owned()])).unwrap();
    assert_eq!(result.packages.len(), 1);
    assert_eq!(result.packages[0].active_version, "3.0");
    assert_eq!(result.packages[0].removed_versions, ["2.0"]);
    assert!(result.packages[0].removed_bytes > 0);
    let clean = f.root.cleanup(Some(&["app".to_owned()])).unwrap();
    assert_eq!(clean.packages[0].removed_bytes, 0);
    assert_eq!(fs::read(&saved).unwrap(), b"keep saved data");
    assert!(active.payload.is_dir());
    assert_eq!(
        fs::read_dir(active.payload.parent().unwrap().parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        f.root.find("app").unwrap().unwrap().record.generation,
        active.record.generation
    );
    f.root.uninstall("app").unwrap();
}

#[tokio::test]
async fn unchanged_roots_check_retained_edges_and_shared_updates_are_deduplicated() {
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "a", json!("dep"));
    f.write("main", "b", json!("dep"));
    install(&f, &["a", "b"]).await;
    f.edit("main", "a", "depends", json!("missing"));
    f.edit("main", "dep", "version", json!("2"));
    let report = update(&f, &["a", "b", "a"], false).await;
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    assert_eq!(report.updated_count(), 1);
    assert_eq!(report.unchanged_count(), 2);
    assert_eq!(report.packages[0].name, "dep");
    assert_eq!(f.requests.lock().unwrap().len(), 4);
    assert!(f.root.uninstall("dep").is_err());
}

#[tokio::test]
async fn force_never_downgrades_and_changed_roots_install_new_dependencies() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    assert_eq!(update(&f, &["app"], false).await.unchanged_count(), 1);
    assert_eq!(update(&f, &["app"], true).await.updated_count(), 1);
    f.edit("main", "app", "version", json!("0.9"));
    assert_eq!(update(&f, &["app"], false).await.unchanged_count(), 1);
    assert_eq!(update(&f, &["app"], true).await.failed_requests(), 1);
    f.write("main", "new", Value::Null);
    f.edit("main", "app", "version", json!("2"));
    f.edit("main", "app", "depends", json!("new"));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    assert_eq!(report.updated_count(), 1);
    assert_eq!(report.installed_count(), 1);
}

#[tokio::test]
async fn root_transfer_failure_prevents_unused_dependency_updates_and_continues_independent_roots()
{
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "app", json!("dep"));
    f.write("main", "good", Value::Null);
    install(&f, &["app", "good"]).await;
    for name in ["dep", "app", "good"] {
        f.edit("main", name, "version", json!("2"));
    }
    f.edit("main", "app", "url", json!(format!("{}/bad.txt", f.url)));
    let report = update(&f, &["app", "good"], false).await;
    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert_eq!(report.updated_count(), 1);
    assert_eq!(f.root.find("dep").unwrap().unwrap().record.version, "1.0");
    assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "1.0");
    assert!(matches!(
        report.packages[0].outcome,
        UpdatePackageOutcome::Blocked(_)
    ));
}

#[tokio::test]
async fn update_all_exceeds_install_batch_size_and_keeps_disjoint_architectures() {
    let f = Fixture::new("1.0").await;
    let packages = [
        ("first", Architecture::X64),
        ("second", Architecture::X64),
        ("arm", Architecture::Arm64),
    ];
    for (name, _) in packages {
        f.write("main", name, Value::Null);
    }
    // Cross the install limit even within the x64 group without staging dozens of apps.
    let installer = |architecture| {
        let mut options = InstallOptions::new(architecture);
        options.max_packages = 1;
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.cache = dokan_core::CacheMode::Bypass;
        PortableInstaller::new(options).unwrap()
    };
    let cancel = CancellationToken::new();
    for (name, architecture) in packages {
        let report = installer(architecture)
            .install_requests(
                &f.root,
                f.repository(&["main"]),
                vec![InstallRequest::Package(name.parse().unwrap())],
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 0, "{report:?}");
        f.edit("main", name, "version", json!("2"));
    }
    let report = installer(Architecture::X64)
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::All],
            UpdateOptions::default(),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    assert_eq!(report.updated_count(), packages.len());
    for (name, architecture) in packages {
        let record = f.root.find(name).unwrap().unwrap().record;
        assert_eq!(record.architecture, architecture, "{name}");
        assert_eq!(record.version, "2", "{name}");
    }
}

#[tokio::test]
async fn local_sources_nightly_and_opaque_extension_data_survive_updates() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    let path = f.directory.path().join("main/app.json");
    let report = f
        .installer()
        .install_requests(
            &f.root,
            LocalRepository::new(),
            vec![InstallRequest::Manifest(path)],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let package = report.packages[0].outcome.package().unwrap();
    let record = package.payload.parent().unwrap().join("install.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    document["future_data"] = json!({"unchanged":[1,2,3]});
    fs::write(record, serde_json::to_vec(&document).unwrap()).unwrap();
    f.edit("main", "app", "version", json!("2"));
    let report = f
        .installer()
        .update_requests(
            &f.root,
            LocalRepository::new(),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(
        report.packages[0]
            .outcome
            .package()
            .unwrap()
            .record
            .extensions["future_data"],
        json!({"unchanged":[1,2,3]})
    );
    f.write("main", "night", Value::Null);
    f.edit("main", "night", "version", json!("nightly"));
    install(&f, &["night"]).await;
    let count = f.requests.lock().unwrap().len();
    for _ in 0..2 {
        assert_eq!(
            update(&f, &["night", "night"], false).await.updated_count(),
            1
        );
    }
    assert_eq!(f.requests.lock().unwrap().len(), count + 2);
    f.edit("main", "night", "version", json!("2"));
    assert_eq!(update(&f, &["night"], false).await.failed_requests(), 1);
}

#[tokio::test]
async fn unavailable_sources_cannot_fall_back_and_limits_are_operation_wide() {
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "app", json!("dep"));
    install(&f, &["app"]).await;
    f.write("other", "app", Value::Null);
    f.write("other", "dep", Value::Null);
    let mut repo = LocalRepository::new();
    repo.add_unavailable_bucket("main").unwrap();
    repo.add_bucket("other", f.directory.path().join("other"))
        .unwrap();
    let report = f
        .installer()
        .update_requests(
            &f.root,
            repo,
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert!(
        report.packages[0]
            .outcome
            .error()
            .unwrap()
            .to_string()
            .contains("unavailable")
    );
    let options = UpdateOptions {
        limits: dokan_core::ResolutionLimits {
            max_packages: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let report = f
        .installer()
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            options,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
}

#[tokio::test]
async fn cycles_conflicting_new_sources_and_removed_dependencies_keep_independent_work() {
    let f = Fixture::new("1.0").await;
    for name in ["left", "right", "good"] {
        f.write("main", name, Value::Null);
    }
    install(&f, &["left", "right", "good"]).await;
    for name in ["left", "right", "good"] {
        f.edit("main", name, "version", json!("2"));
    }
    f.write("main", "shared", Value::Null);
    f.write("other", "shared", Value::Null);
    f.edit("main", "left", "depends", json!("shared"));
    f.edit("main", "right", "depends", json!("other/shared"));
    let report = f
        .installer()
        .update_requests(
            &f.root,
            f.repository(&["main", "other"]),
            ["left", "right", "good"]
                .map(|s| UpdateRequest::Package(s.parse().unwrap()))
                .to_vec(),
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 2, "{report:?}");
    assert_eq!(report.updated_count(), 1);
    assert!(f.root.find("shared").unwrap().is_none());
    f.edit("main", "left", "depends", json!("right"));
    f.edit("main", "right", "depends", json!("left"));
    assert_eq!(update(&f, &["left"], false).await.failed_requests(), 1);
    f.edit("main", "right", "depends", Value::Null);
    assert_eq!(update(&f, &["left"], false).await.updated_count(), 2);
    f.edit("main", "left", "depends", Value::Null);
    f.edit("main", "left", "version", json!("3"));
    assert_eq!(update(&f, &["left"], false).await.updated_count(), 1);
    assert!(f.root.find("right").unwrap().is_some());
    f.root.uninstall("right").unwrap();
}

#[tokio::test]
async fn cancellation_keeps_completed_dependency_updates_and_cached_inputs() {
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "app", json!("dep"));
    install(&f, &["app"]).await;
    for name in ["dep", "app"] {
        f.edit("main", name, "version", json!("2"));
    }
    let token = CancellationToken::new();
    let signal = token.clone();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    let mut installer = PortableInstaller::new(options).unwrap();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Installed { name: "dep" }
        ) {
            signal.cancel();
        }
    })));
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(report.failed_requests(), 1);
    assert_eq!(f.root.find("dep").unwrap().unwrap().record.version, "2");
    assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "1.0");
    f.server.abort();
    let count = f.requests.lock().unwrap().len();
    installer.set_package_observer(None);
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert_eq!(report.unchanged_count(), 1);
    assert_eq!(f.requests.lock().unwrap().len(), count);
}

#[tokio::test]
async fn cancellation_during_fetch_does_not_report_unchanged_dependencies_as_blocked() {
    let f = Fixture::new("1.0").await;
    f.write("main", "lua", Value::Null);
    f.write("main", "luarocks", json!("lua"));
    install(&f, &["luarocks"]).await;
    f.edit("main", "luarocks", "version", json!("2"));

    let token = CancellationToken::new();
    let signal = token.clone();
    let phases = Arc::new(Mutex::new(Vec::new()));
    let observed_phases = phases.clone();
    let package_events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = package_events.clone();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    let mut installer = PortableInstaller::new(options).unwrap();
    installer.set_phase_observer(Some(Arc::new(move |phase| {
        observed_phases.lock().unwrap().push(phase);
    })));
    installer.set_package_observer(Some(Arc::new(move |event| {
        let label = match event {
            InstallPackageEvent::Fetched {
                name: "luarocks", ..
            } => {
                signal.cancel();
                "fetched"
            }
            InstallPackageEvent::Fetched { .. } => "fetched-other",
            InstallPackageEvent::Updating { .. } => "updating",
            InstallPackageEvent::Installing { .. } => "installing",
            InstallPackageEvent::Report { .. } => "report",
            InstallPackageEvent::Failed { .. } => "failed",
            _ => "other",
        };
        observed_events.lock().unwrap().push(label);
    })));

    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("luarocks".parse().unwrap())],
            UpdateOptions::default(),
            &token,
        )
        .await
        .unwrap();

    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert_eq!(
        *package_events.lock().unwrap(),
        ["fetched"],
        "{:?}",
        *package_events.lock().unwrap()
    );
    assert!(
        report
            .packages
            .iter()
            .all(|package| !matches!(package.outcome, UpdatePackageOutcome::Blocked(_))),
        "{report:?}"
    );
    assert!(
        !phases.lock().unwrap().contains(&InstallPhase::Installing),
        "{:?}",
        *phases.lock().unwrap()
    );
    assert_eq!(f.root.find("lua").unwrap().unwrap().record.version, "1.0");
    f.server.abort();
}

#[tokio::test]
async fn staging_failure_keeps_old_generation_and_blocks_dependents() {
    let f = Fixture::new("1.0").await;
    f.write("main", "dep", Value::Null);
    f.write("main", "app", json!("dep"));
    install(&f, &["app"]).await;
    for name in ["app", "dep"] {
        f.edit("main", name, "version", json!("2"));
    }
    let bytes = b"not a zip archive".to_vec();
    f.bodies
        .lock()
        .unwrap()
        .insert("/broken.zip".into(), bytes.clone());
    f.edit("main", "dep", "url", json!(format!("{}/broken.zip", f.url)));
    f.edit(
        "main",
        "dep",
        "hash",
        json!(hex::encode(Sha256::digest(&bytes))),
    );
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert_eq!(report.updated_count(), 0);
    assert_eq!(f.root.find("dep").unwrap().unwrap().record.version, "1.0");
    assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "1.0");
}

#[cfg(windows)]
#[tokio::test]
async fn locked_older_generation_defers_cleanup_without_blocking_reads_or_unbounded_updates() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    let lock = |pkg: &dokan_core::InstalledPackage| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(pkg.payload.join("app.txt"))
            .unwrap()
    };

    let first = f.root.find("app").unwrap().unwrap();
    let lock_first = lock(&first);

    f.edit("main", "app", "version", json!("2"));
    assert_eq!(update(&f, &["app"], false).await.updated_count(), 1);
    let second = f.root.find("app").unwrap().unwrap();

    f.edit("main", "app", "version", json!("3"));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert!(
        !report.packages[0]
            .outcome
            .package()
            .unwrap()
            .notices
            .is_empty()
    );
    let third = f.root.find("app").unwrap().unwrap();
    assert_eq!(third.record.version, "3");

    f.edit("main", "app", "version", json!("4"));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert!(
        !report.packages[0]
            .outcome
            .package()
            .unwrap()
            .notices
            .is_empty()
    );
    let fourth = f.root.find("app").unwrap().unwrap();
    assert_eq!(fourth.record.version, "4");
    assert!(!second.payload.exists());

    let lock_third = lock(&third);
    f.edit("main", "app", "version", json!("5"));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert!(
        !report.packages[0]
            .outcome
            .package()
            .unwrap()
            .notices
            .is_empty()
    );

    let lock_fourth = lock(&fourth);
    f.edit("main", "app", "version", json!("6"));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert!(
        !report.packages[0]
            .outcome
            .package()
            .unwrap()
            .notices
            .is_empty()
    );

    f.edit("main", "app", "version", json!("7"));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "6");
    let message = match &report.packages[0].outcome {
        dokan_core::UpdatePackageOutcome::Failed(error) => error.to_string(),
        other => panic!("expected failed update outcome, got {other:?}"),
    };
    assert!(
        message.contains("too many previous versions still in use"),
        "{message}"
    );

    drop(lock_first);
    drop(lock_third);
    drop(lock_fourth);
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.updated_count(), 1, "{report:?}");
    assert!(
        report.packages[0]
            .outcome
            .package()
            .unwrap()
            .notices
            .is_empty(),
        "{report:?}"
    );
    assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "7");
    assert!(!first.payload.exists());
    assert!(!third.payload.exists());
    assert!(!fourth.payload.exists());
}

#[cfg(windows)]
struct Registry(String);

/// Updating a root can add a closure larger than one legacy installation batch.
#[tokio::test]
async fn one_update_root_can_own_more_than_sixty_four_new_dependencies() {
    let f = Fixture::new("1.0").await;
    f.write("main", "app", Value::Null);
    install(&f, &["app"]).await;
    let names = (0..70).map(|i| format!("dep{i}")).collect::<Vec<_>>();
    for name in &names {
        f.write("main", name, Value::Null);
    }
    f.edit("main", "app", "version", json!("2"));
    f.edit("main", "app", "depends", json!(names));
    let report = update(&f, &["app"], false).await;
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    assert_eq!(report.updated_count(), 1);
    assert_eq!(report.installed_count(), 70);
    assert_eq!(
        f.root
            .find("app")
            .unwrap()
            .unwrap()
            .record
            .dependencies
            .len(),
        70
    );
    assert!(f.root.uninstall("dep0").is_err());
    f.root.uninstall("app").unwrap();
    f.root.uninstall("dep0").unwrap();
}

#[cfg(windows)]
impl Drop for Registry {
    fn drop(&mut self) {
        let _ = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).delete_subkey_all(&self.0);
    }
}

/// Dependency shims and committed environment are visible to new hooks, while edge mutation is rejected.
#[cfg(windows)]
#[tokio::test]
async fn updated_dependency_commands_and_environment_precede_dependent_hooks() {
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|name| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|p| p.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .collect();
    for engine in engines {
        let f = Fixture::new("1.0").await;
        let utility = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/where.exe");
        let body = fs::read(utility).unwrap();
        f.bodies
            .lock()
            .unwrap()
            .insert("/where.exe".into(), body.clone());
        f.write("main", "dep", Value::Null);
        f.write("main", "app", json!("dep"));
        f.edit("main", "dep", "url", json!(format!("{}/where.exe", f.url)));
        f.edit(
            "main",
            "dep",
            "hash",
            json!(hex::encode(Sha256::digest(body))),
        );
        f.edit(
            "main",
            "dep",
            "bin",
            json!([["where.exe", "update-dependency-command"]]),
        );
        f.edit(
            "main",
            "dep",
            "env_set",
            json!({"DOKAN_UPDATE_DEP_VALUE":"first"}),
        );
        let registry = Registry(format!(
            r"Software\dokan\Tests\{}",
            f.directory.path().file_name().unwrap().to_string_lossy()
        ));
        let mut options = InstallOptions::new(Architecture::X64);
        options.powershell = Some(engine);
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
        options.environment = std::env::vars_os().collect();
        options.environment_target =
            Some(dokan_core::EnvironmentTarget::at_key(registry.0.clone()).unwrap());
        options.shim_launcher = std::env::current_exe()
            .unwrap()
            .ancestors()
            .skip(1)
            .map(|directory| directory.join("dokan-shim.exe"))
            .find(|candidate| candidate.is_file());
        let mut installer = PortableInstaller::new(options).unwrap();
        let report = installer
            .install_requests(
                &f.root,
                f.repository(&["main"]),
                vec![InstallRequest::Package("app".parse().unwrap())],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 0, "{report:?}");
        for name in ["dep", "app"] {
            f.edit("main", name, "version", json!("2"));
        }
        f.edit(
            "main",
            "dep",
            "env_set",
            json!({"DOKAN_UPDATE_DEP_VALUE":"second"}),
        );
        f.edit("main","app","pre_install",json!(["if ($env:DOKAN_UPDATE_DEP_VALUE -ne 'second') {throw 'updated environment missing'}","$found = & update-dependency-command update-dependency-command","if ($LASTEXITCODE -ne 0 -or $found -notlike '*shims*') {throw 'updated dependency shim missing'}","Set-Content (Join-Path $dir 'observed.txt') $found"]));
        f.edit(
            "main",
            "app",
            "post_install",
            json!("Write-Output 'before mutation rejection'\n$manifest.depends = $null"),
        );
        let report = installer
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                vec![UpdateRequest::Package("app".parse().unwrap())],
                UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.updated_count(), 1, "{report:?}");
        assert_eq!(report.failed_requests(), 1);
        assert_eq!(f.root.find("app").unwrap().unwrap().record.version, "1.0");
        let error = report
            .packages
            .iter()
            .find(|p| p.name == "app")
            .unwrap()
            .outcome
            .error()
            .unwrap();
        assert!(
            error.to_string().contains("changed planned dependencies"),
            "{error}"
        );
        assert!(
            String::from_utf8_lossy(&error.output().unwrap().stdout.tail)
                .contains("before mutation rejection")
        );
        f.edit("main", "app", "post_install", Value::Null);
        let report = installer
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                vec![UpdateRequest::Package("app".parse().unwrap())],
                UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.updated_count(), 1, "{report:?}");
        assert_eq!(report.unchanged_count(), 1);
        let dependency = f.root.find("dep").unwrap().unwrap();
        let count = f.requests.lock().unwrap().len();
        let config = f.root.shims().join("update-dependency-command.shim");
        let saved = fs::read(&config).unwrap();
        fs::write(&config, b"foreign").unwrap();
        for name in ["dep", "app"] {
            f.edit("main", name, "version", json!("3"));
        }
        let report = installer
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                vec![UpdateRequest::Package("app".parse().unwrap())],
                UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 1);
        assert_eq!(f.requests.lock().unwrap().len(), count);
        assert_eq!(
            dependency.record.generation,
            f.root.find("dep").unwrap().unwrap().record.generation
        );
        fs::write(config, saved).unwrap();
    }
}

/// Removed dependency values follow committed registry state in subsequent child sessions.
#[cfg(windows)]
#[tokio::test]
async fn removed_dependency_environment_is_patched_into_later_hook_sessions() {
    let engine = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .flat_map(|p| [p.join("pwsh.exe"), p.join("powershell.exe")])
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap();
    for foreign in [false, true] {
        let f = Fixture::new("1.0").await;
        let registry = Registry(format!(
            r"Software\dokan\Tests\{}",
            f.directory.path().file_name().unwrap().to_string_lossy()
        ));
        let key = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(&registry.0)
            .unwrap()
            .0;
        let variable = "DOKAN_REMOVED_DEPENDENCY_VALUE";
        key.set_value(variable, &"baseline").unwrap();
        f.write("main", "dep", Value::Null);
        f.edit("main", "dep", "env_set", json!({variable:"owned"}));
        f.write("main", "app", json!("dep"));
        let mut options = InstallOptions::new(Architecture::X64);
        options.powershell = Some(engine.clone());
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
        options.environment_target =
            Some(dokan_core::EnvironmentTarget::at_key(registry.0.clone()).unwrap());
        options.environment = std::env::vars_os()
            .filter(|(n, _)| !n.eq_ignore_ascii_case(variable))
            .collect();
        options.environment.push((variable.into(), "owned".into()));
        let mut installer = PortableInstaller::new(options).unwrap();
        let report = installer
            .install_requests(
                &f.root,
                f.repository(&["main"]),
                vec![InstallRequest::Package("app".parse().unwrap())],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 0, "{report:?}");
        if foreign {
            key.set_value(variable, &"foreign edit").unwrap();
        }
        for name in ["dep", "app"] {
            f.edit("main", name, "version", json!("2"));
        }
        f.edit("main", "dep", "env_set", Value::Null);
        let expected = if foreign { "foreign edit" } else { "baseline" };
        f.edit("main","app","pre_install",json!(format!("if ($env:{variable} -ne '{expected}') {{throw 'stale removed dependency environment'}}")));
        let report = installer
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                vec![UpdateRequest::Package("app".parse().unwrap())],
                UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 0, "{report:?}");
        assert_eq!(report.updated_count(), 2);
        assert_eq!(key.get_value::<String, _>(variable).unwrap(), expected);
        assert!(
            f.root
                .find("dep")
                .unwrap()
                .unwrap()
                .record
                .environment
                .is_empty()
        );
    }
}

/// Required environment ownership is checked before old hooks and again after their native deactivation.
#[cfg(windows)]
#[tokio::test]
async fn foreign_environment_edits_are_preserved_and_block_replacement() {
    let engine = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .flat_map(|p| [p.join("pwsh.exe"), p.join("powershell.exe")])
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap();
    let f = Fixture::new("1.0").await;
    let registry = Registry(format!(
        r"Software\dokan\Tests\{}",
        f.directory.path().file_name().unwrap().to_string_lossy()
    ));
    let key = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(&registry.0)
        .unwrap()
        .0;
    let variable = "DOKAN_UPDATE_OWNERSHIP";
    key.set_value(variable, &"baseline").unwrap();
    let marker = f.directory.path().join("hook-ran.txt");
    let toggle = f.directory.path().join("change-in-hook.txt");
    let literal = |path: &std::path::Path| path.display().to_string().replace(char::from(39), "''");
    f.write("main", "app", Value::Null);
    f.edit("main", "app", "env_set", json!({variable:"owned"}));
    f.edit("main","app","pre_uninstall",json!(format!("if ($cmd -eq 'update') {{\nSet-Content -LiteralPath '{}' -Value 'ran'\nif (Test-Path -LiteralPath '{}') {{ Set-ItemProperty -LiteralPath 'HKCU:\\{}' -Name '{variable}' -Value 'hook edit' }}\n}}",literal(&marker),literal(&toggle),registry.0)));
    let mut options = InstallOptions::new(Architecture::X64);
    options.powershell = Some(engine);
    options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
    options.environment_target =
        Some(dokan_core::EnvironmentTarget::at_key(registry.0.clone()).unwrap());
    options.environment = std::env::vars_os().collect();
    options.downloads.proxy = ProxyPolicy::Disabled;
    let mut installer = PortableInstaller::new(options).unwrap();
    let report = installer
        .install_requests(
            &f.root,
            f.repository(&["main"]),
            vec![InstallRequest::Package("app".parse().unwrap())],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    let original = f.root.find("app").unwrap().unwrap();
    f.edit("main", "app", "version", json!("2"));
    f.edit("main", "app", "env_set", json!({variable:"updated"}));
    key.set_value(variable, &"foreign").unwrap();
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert!(!marker.exists());
    assert_eq!(key.get_value::<String, _>(variable).unwrap(), "foreign");
    key.set_value(variable, &"owned").unwrap();
    fs::write(&toggle, b"change value").unwrap();
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1, "{report:?}");
    assert!(marker.exists());
    assert_eq!(key.get_value::<String, _>(variable).unwrap(), "hook edit");
    assert_eq!(
        f.root.find("app").unwrap().unwrap().record.generation,
        original.record.generation
    );
    key.set_value(variable, &"owned").unwrap();
    fs::remove_file(toggle).unwrap();
    let report = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.updated_count(), 1, "{report:?}");
    installer
        .uninstall(&f.root, "app", false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(key.get_value::<String, _>(variable).unwrap(), "baseline");
}

/// Exercise retained removal recipes and original registry undo on each locally available engine.
#[cfg(windows)]
#[tokio::test]
async fn hook_order_rollback_persistence_and_original_environment_restoration() {
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|name| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|p| p.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .collect();
    assert!(!engines.is_empty());
    for engine in engines {
        let f = Fixture::new("1.0").await;
        let registry = Registry(format!(
            r"Software\dokan\Tests\{}",
            f.directory.path().file_name().unwrap().to_string_lossy()
        ));
        let key = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(&registry.0)
            .unwrap()
            .0;
        key.set_value("DOKAN_UPDATE_VALUE", &"original").unwrap();
        let mut options = InstallOptions::new(Architecture::X64);
        options.powershell = Some(engine);
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.environment = std::env::vars_os()
            .filter(|(n, _)| !n.eq_ignore_ascii_case("DOKAN_UPDATE_VALUE"))
            .collect();
        options
            .environment
            .push(("DOKAN_UPDATE_VALUE".into(), "original".into()));
        options.environment_target =
            Some(dokan_core::EnvironmentTarget::at_key(registry.0.clone()).unwrap());
        let log = f.directory.path().join("phases.txt");
        let literal = log.display().to_string().replace(char::from(39), "''");
        f.write("main", "app", Value::Null);
        f.edit(
            "main",
            "app",
            "pre_install",
            json!([
                "New-Item -ItemType Directory -Force (Join-Path $dir 'data') | Out-Null",
                "Set-Content (Join-Path $dir 'data/default') 'packaged'"
            ]),
        );
        f.edit("main", "app", "persist", json!("data"));
        f.edit(
            "main",
            "app",
            "env_set",
            json!({"DOKAN_UPDATE_VALUE":"value1"}),
        );
        f.edit(
            "main",
            "app",
            "pre_uninstall",
            json!([
                format!(
                    "if ($cmd -eq 'update') {{ Add-Content -LiteralPath '{literal}' 'old-pre' }}"
                ),
                "Set-Content (Join-Path $dir 'app.txt') 'mutated'",
                "Set-Content (Join-Path $persist_dir 'data/user') 'kept'"
            ]),
        );
        f.edit("main","app","uninstaller",json!({"script":format!("if ($cmd -eq 'update') {{ Add-Content -LiteralPath '{literal}' 'old-uninstaller' }}")}));
        f.edit("main","app","post_uninstall",json!(format!("if ($cmd -eq 'update') {{ if ($env:DOKAN_UPDATE_VALUE -ne 'original') {{ throw 'baseline missing' }}\nAdd-Content -LiteralPath '{literal}' 'old-post' }}")));
        let mut installer = PortableInstaller::new(options.clone()).unwrap();
        let first = installer
            .install_requests(
                &f.root,
                f.repository(&["main"]),
                vec![InstallRequest::Package("app".parse().unwrap())],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(first.failed_requests(), 0, "{first:?}");
        let old = f.root.find("app").unwrap().unwrap();
        f.edit("main", "app", "version", json!("2"));
        f.edit(
            "main",
            "app",
            "env_set",
            json!({"DOKAN_UPDATE_VALUE":"value2"}),
        );
        f.edit("main","app","pre_install",json!(format!("if ($cmd -ne 'update') {{ throw 'wrong command' }}\nAdd-Content -LiteralPath '{literal}' 'new-pre'\nNew-Item -ItemType Directory -Force (Join-Path $dir 'data') | Out-Null")));
        f.edit(
            "main",
            "app",
            "installer",
            json!({"script":format!("Add-Content -LiteralPath '{literal}' 'new-installer'")}),
        );
        f.edit(
            "main",
            "app",
            "post_install",
            json!(format!(
                "Add-Content -LiteralPath '{literal}' 'new-post'\nthrow 'rollback please'"
            )),
        );
        let result = installer
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                vec![UpdateRequest::Package("app".parse().unwrap())],
                UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.failed_requests(), 1, "{result:?}");
        assert_eq!(
            f.root.find("app").unwrap().unwrap().record.generation,
            old.record.generation
        );
        assert_eq!(fs::read(old.payload.join("app.txt")).unwrap(), b"abc");
        assert_eq!(
            key.get_value::<String, _>("DOKAN_UPDATE_VALUE").unwrap(),
            "value1"
        );
        assert_eq!(
            fs::read_to_string(f.root.persist().join("app/data/user"))
                .unwrap()
                .trim(),
            "kept"
        );
        assert_eq!(
            fs::read_to_string(&log)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "old-pre",
                "old-uninstaller",
                "old-post",
                "new-pre",
                "new-installer",
                "new-post"
            ]
        );
        f.edit(
            "main",
            "app",
            "post_install",
            json!("if ($env:DOKAN_UPDATE_VALUE -ne 'value2') {throw 'new value missing'}"),
        );
        for version in ["2", "3"] {
            f.edit("main", "app", "version", json!(version));
            let report = installer
                .update_requests(
                    &f.root,
                    f.repository(&["main"]),
                    vec![UpdateRequest::Package("app".parse().unwrap())],
                    UpdateOptions::default(),
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(report.failed_requests(), 0, "{report:?}");
            assert_eq!(report.updated_count(), 1);
        }
        installer
            .uninstall(&f.root, "app", false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            key.get_value::<String, _>("DOKAN_UPDATE_VALUE").unwrap(),
            "original"
        );
    }
}

/// Update executes retained removal files and new installer files before their manifest scripts.
#[cfg(windows)]
#[tokio::test]
async fn installer_files_run_in_old_and_new_update_generations() {
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|name| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|p| p.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .collect();
    assert!(!engines.is_empty());
    for engine in engines {
        let f = Fixture::new("1.0").await;
        f.write("main", "app", Value::Null);
        let report = f.directory.path().join("files.txt");
        let literal = report.to_string_lossy().replace('\'', "''");
        f.edit("main", "app", "pre_install", json!(format!(
            "Set-Content -LiteralPath \"$dir/setup.ps1\" -Encoding UTF8 -Value 'param($v) Add-Content -LiteralPath ''{literal}'' -Value \"install-$v\"'\nSet-Content -LiteralPath \"$dir/remove.ps1\" -Encoding UTF8 -Value 'param($v) Add-Content -LiteralPath ''{literal}'' -Value \"remove-$v\"'"
        )));
        f.edit("main", "app", "installer", json!({"file":"setup.ps1", "args":"$version", "script":format!("Add-Content -LiteralPath '{literal}' -Value \"script-$version\"")}));
        f.edit(
            "main",
            "app",
            "uninstaller",
            json!({"file":"remove.ps1", "args":"$version"}),
        );
        let mut options = InstallOptions::new(Architecture::X64);
        options.powershell = Some(engine);
        options.environment = std::env::vars_os().collect();
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
        options.downloads.proxy = ProxyPolicy::Disabled;
        let mut runner = PortableInstaller::new(options).unwrap();
        let installed = runner
            .install_requests(
                &f.root,
                f.repository(&["main"]),
                vec![InstallRequest::Package("app".parse().unwrap())],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(installed.failed_requests(), 0, "{installed:?}");
        f.edit("main", "app", "version", json!("2.0"));
        let updated = runner
            .update_requests(
                &f.root,
                f.repository(&["main"]),
                vec![UpdateRequest::Package("app".parse().unwrap())],
                UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(updated.failed_requests(), 0, "{updated:?}");
        runner
            .uninstall(&f.root, "app", false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(report)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "install-1.0",
                "script-1.0",
                "remove-1.0",
                "install-2.0",
                "script-2.0",
                "remove-2.0"
            ]
        );
    }
}

/// Read-only cleanup inspection reports absent roots, retained generations, pending retries, and outdated cache.
#[tokio::test]
async fn inspect_cleanup_readonly_reports_retained_versions_and_outdated_cache() {
    let absent = tempfile::tempdir().unwrap();
    let absent_root = absent.path().join("missing");
    let (empty, cache) = dokan_core::InstallStore::inspect_cleanup_readonly(&absent_root).unwrap();
    assert!(empty.packages.is_empty());
    assert_eq!(cache.unwrap().files, 0);
    assert!(!absent_root.exists());

    let f = Fixture::new("1.0").await;
    let v1 = b"version one payload".to_vec();
    let v2 = b"version two payload data".to_vec();
    f.bodies
        .lock()
        .unwrap()
        .insert("/v1.txt".into(), v1.clone());
    f.bodies
        .lock()
        .unwrap()
        .insert("/v2.txt".into(), v2.clone());
    f.write("main", "app", Value::Null);
    f.edit("main", "app", "url", json!(format!("{}/v1.txt", f.url)));
    f.edit(
        "main",
        "app",
        "hash",
        json!(hex::encode(Sha256::digest(&v1))),
    );

    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.cache = dokan_core::CacheMode::Use;
    let mut installer = PortableInstaller::new(options).unwrap();
    installer
        .install_requests(
            &f.root,
            f.repository(&["main"]),
            vec![InstallRequest::Package("app".parse().unwrap())],
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    f.edit("main", "app", "version", json!("2.0"));
    f.edit("main", "app", "url", json!(format!("{}/v2.txt", f.url)));
    f.edit(
        "main",
        "app",
        "hash",
        json!(hex::encode(Sha256::digest(&v2))),
    );
    let updated = installer
        .update_requests(
            &f.root,
            f.repository(&["main"]),
            vec![UpdateRequest::Package("app".parse().unwrap())],
            UpdateOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(updated.updated_count(), 1);

    let (inspection, cache) =
        dokan_core::InstallStore::inspect_cleanup_readonly(f.root.path()).unwrap();
    assert_eq!(inspection.packages.len(), 1);
    let pkg = &inspection.packages[0];
    assert_eq!(pkg.name, "app");
    assert_eq!(pkg.active_version, "2.0");
    assert_eq!(pkg.old_versions, ["1.0"]);
    assert!(pkg.bytes > 0);
    assert!(!pkg.pending_retirement);
    let cache = cache.unwrap();
    assert_eq!(cache.files, 1);
    assert_eq!(cache.bytes, v1.len() as u64);

    // Invalid cleanup metadata must not be reported as a routine retry.
    let retirements_dir = f
        .root
        .path()
        .join("state")
        .join("install")
        .join("journals")
        .join("retirements");
    fs::create_dir_all(&retirements_dir).unwrap();
    let retirement = retirements_dir.join("app.json");
    fs::write(&retirement, b"{}").unwrap();
    assert!(dokan_core::InstallStore::inspect_cleanup_readonly(f.root.path()).is_err());
    assert_eq!(fs::read(&retirement).unwrap(), b"{}");
    fs::remove_file(&retirement).unwrap();

    // Inspection stays read-only so cleanup still removes the old generation and cached blob.
    let (report, removed_cache) = f.root.cleanup_with_cache(None).unwrap();
    assert_eq!(report.packages[0].removed_versions, ["1.0"]);
    assert_eq!(removed_cache.unwrap().files, 1);
}
