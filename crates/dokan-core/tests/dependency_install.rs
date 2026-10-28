use std::{
    collections::HashMap,
    fs,
    sync::{Arc, Mutex},
};

use dokan_core::{
    Architecture, CancellationToken, InstallOptions, InstallPackageOutcome, InstallRequest,
    InstallStore, LocalRepository, PortableInstaller, ProxyPolicy,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

struct Fixture {
    directory: tempfile::TempDir,
    root: InstallStore,
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    bodies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    /// Serve controlled artifacts and own every installation path used by the test.
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(&directory.path().join("root")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let bodies = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let served = bodies.clone();
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let path = request.uri().path().to_owned();
            seen.lock().unwrap().push(path.clone());
            let body = served.lock().unwrap().get(&path).cloned();
            async move {
                if let Some(body) = body {
                    body
                } else if path.contains("bad") {
                    b"bad".to_vec()
                } else {
                    b"abc".to_vec()
                }
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            directory,
            root,
            url,
            requests,
            bodies,
            server,
        }
    }

    /// Build a recipe whose checked artifact comes only from the loopback fixture.
    fn write(&self, bucket: &str, name: &str, depends: Value) {
        let path = self.directory.path().join(bucket);
        fs::create_dir_all(&path).unwrap();
        let mut value = json!({"version":"upstream-build", "url":format!("{}/{name}.txt", self.url),
            "hash":hex::encode(Sha256::digest(b"abc"))});
        if !depends.is_null() {
            value["depends"] = depends;
        }
        fs::write(
            path.join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    /// Preserve explicit bucket ordering without reading the user's registrations.
    fn repository(&self, buckets: &[&str]) -> LocalRepository {
        let mut repository = LocalRepository::new();
        for bucket in buckets {
            repository
                .add_bucket(bucket, self.directory.path().join(bucket))
                .unwrap();
        }
        repository
    }

    /// Disable proxies and caching unless the test specifically exercises cache reuse.
    fn installer(&self) -> PortableInstaller {
        let mut options = InstallOptions::new(Architecture::X64);
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.cache = dokan_core::CacheMode::Bypass;
        PortableInstaller::new(options).unwrap()
    }

    /// Change one fixture property without reconstructing its other execution inputs.
    fn edit(&self, bucket: &str, name: &str, field: &str, value: Value) {
        let path = self
            .directory
            .path()
            .join(bucket)
            .join(format!("{name}.json"));
        let mut document: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        document[field] = value;
        fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// Parse the same validated package operands accepted by the public source API.
fn request(name: &str) -> InstallRequest {
    InstallRequest::Package(name.parse().unwrap())
}

#[tokio::test]
async fn diamond_installs_dependencies_once_and_protects_removal() {
    let fixture = Fixture::new().await;
    fixture.write("main", "shared", Value::Null);
    fixture.write("main", "left", json!("shared"));
    fixture.write("main", "right", json!("main/shared"));
    fixture.write("main", "app", json!(["left", "right"]));
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app"), request("main/app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(report.installed_count(), 4);
    assert_eq!(
        report
            .packages
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["shared", "left", "right", "app"]
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), 4);
    let error = fixture.root.uninstall("shared").unwrap_err().to_string();
    assert!(error.contains("left") && error.contains("right"), "{error}");
    fixture.root.uninstall("app").unwrap();
    fixture.root.uninstall("left").unwrap();
    fixture.root.uninstall("right").unwrap();
    fixture.root.uninstall("shared").unwrap();
}

#[tokio::test]
async fn installed_dependency_uses_its_retained_version_and_edges() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "app", json!("dependency"));
    let first = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("dependency")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(first.installed_count(), 1);
    let installed_at = first.packages[0]
        .outcome
        .package()
        .unwrap()
        .record
        .updated_at;
    assert!(installed_at.is_some());
    fixture.write("main", "dependency", json!("missing-new-dependency"));
    fixture.edit(
        "main",
        "dependency",
        "version",
        json!("newer-but-not-semver"),
    );
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(report.installed_count(), 1);
    assert_eq!(report.reused_count(), 1);
    assert_eq!(
        report.packages[0]
            .outcome
            .package()
            .unwrap()
            .record
            .updated_at,
        installed_at
    );
    assert_eq!(
        report.packages[0].outcome.package().unwrap().record.version,
        "upstream-build"
    );
    assert!(matches!(
        report.packages[0].outcome,
        InstallPackageOutcome::Reused(_)
    ));
    assert_eq!(fixture.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn failed_root_does_not_activate_unused_dependencies_and_independent_work_continues() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "bad", json!("dependency"));
    fixture.write("main", "good", Value::Null);
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("bad"), request("good")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert_eq!(report.installed_count(), 1);
    assert!(fixture.root.find("dependency").unwrap().is_none());
    assert!(fixture.root.find("bad").unwrap().is_none());
    assert!(fixture.root.find("good").unwrap().is_some());
}

/// Cycles and missing sources block only the roots that require them.
#[tokio::test]
async fn resolution_failures_preserve_disjoint_roots_without_fetching_blocked_closures() {
    let fixture = Fixture::new().await;
    fixture.write("main", "cycle-a", json!("cycle-b"));
    fixture.write("main", "cycle-b", json!("cycle-a"));
    fixture.write("main", "missing-parent", json!("not-present"));
    fixture.write("main", "good", Value::Null);
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![
                request("cycle-a"),
                request("missing-parent"),
                request("good"),
                request("unknown"),
            ],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 3);
    assert_eq!(report.installed_count(), 1);
    assert_eq!(*fixture.requests.lock().unwrap(), ["/good.txt"]);
    assert!(report.packages.iter().any(|p| {
        p.outcome
            .error()
            .is_some_and(|e| e.to_string().contains("cycle"))
    }));
}

/// Conflicting installation names reject both requesting closures, regardless of encounter order.
#[tokio::test]
async fn source_conflicts_reject_every_affected_root_before_transfers() {
    let fixture = Fixture::new().await;
    fixture.write("main", "tool", Value::Null);
    fixture.write("extras", "tool", Value::Null);
    fixture.write("main", "left", json!("main/tool"));
    fixture.write("main", "right", json!("extras/tool"));
    fixture.write("main", "good", Value::Null);
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main", "extras"]),
            vec![request("left"), request("right"), request("good")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 2);
    assert_eq!(report.installed_count(), 1);
    assert_eq!(*fixture.requests.lock().unwrap(), ["/good.txt"]);
}

/// Local and captured roots share their registered dependencies without rereading captured contents.
#[tokio::test]
async fn local_and_captured_roots_share_a_chain_and_preserve_captured_content() {
    let fixture = Fixture::new().await;
    fixture.write("main", "leaf", Value::Null);
    fixture.write("main", "dependency", json!("leaf"));
    fixture.write("local", "local", json!("main/dependency"));
    fixture.write("local", "captured", json!("dependency"));
    let path = fixture.directory.path().join("local/captured.json");
    let captured = dokan_core::LoadedManifest::from_path(&path).unwrap();
    fixture.edit(
        "local",
        "captured",
        "notes",
        json!("unsupported newer recipe"),
    );
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![
                InstallRequest::Manifest(fixture.directory.path().join("local/local.json")),
                InstallRequest::Captured(Box::new(dokan_core::InstallRecipe {
                    path,
                    manifest: captured,
                    bucket: None,
                })),
            ],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(report.installed_count(), 4);
    assert_eq!(
        fixture
            .root
            .find("local")
            .unwrap()
            .unwrap()
            .record
            .dependencies[0]
            .to_string(),
        "main/dependency"
    );
}

/// Reused transitive edges remain independent of deleted or edited bucket recipes.
#[tokio::test]
async fn reused_transitive_closure_comes_from_installed_records() {
    let fixture = Fixture::new().await;
    fixture.write("main", "leaf", Value::Null);
    fixture.write("main", "dependency", json!("leaf"));
    fixture.write("main", "app", json!("dependency"));
    assert_eq!(
        fixture
            .installer()
            .install_requests(
                &fixture.root,
                fixture.repository(&["main"]),
                vec![request("dependency")],
                &CancellationToken::new()
            )
            .await
            .unwrap()
            .installed_count(),
        2
    );
    fixture.write("main", "dependency", json!("missing-new-edge"));
    fs::remove_file(fixture.directory.path().join("main/leaf.json")).unwrap();
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app"), request("dependency")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert_eq!(report.installed_count(), 1);
    assert_eq!(report.reused_count(), 2);
    assert!(
        report.requests[1]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("already installed")
    );
}

/// An installed name cannot silently satisfy a different bucket or requested CPU architecture.
#[tokio::test]
async fn source_and_architecture_mismatches_leave_existing_installations_intact() {
    for mismatch in ["source", "architecture"] {
        let fixture = Fixture::new().await;
        fixture.write("main", "dependency", Value::Null);
        fixture.write("extras", "dependency", Value::Null);
        fixture.write(
            "main",
            "app",
            json!(if mismatch == "source" {
                "extras/dependency"
            } else {
                "dependency"
            }),
        );
        fixture
            .installer()
            .install_requests(
                &fixture.root,
                fixture.repository(&["main", "extras"]),
                vec![request("main/dependency")],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let mut options = InstallOptions::new(if mismatch == "architecture" {
            Architecture::X86
        } else {
            Architecture::X64
        });
        options.downloads.proxy = ProxyPolicy::Disabled;
        let report = PortableInstaller::new(options)
            .unwrap()
            .install_requests(
                &fixture.root,
                fixture.repository(&["main", "extras"]),
                vec![request("app")],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 1);
        assert_eq!(report.installed_count(), 0);
        assert_eq!(
            fixture
                .root
                .find("dependency")
                .unwrap()
                .unwrap()
                .record
                .bucket
                .as_deref(),
            Some("main")
        );
        assert_eq!(fixture.requests.lock().unwrap().len(), 1);
    }
}

/// The expanded graph is bounded before any network requests are dispatched.
#[tokio::test]
async fn graph_package_budget_applies_to_dependencies() {
    let fixture = Fixture::new().await;
    fixture.write("main", "leaf", Value::Null);
    fixture.write("main", "dependency", json!("leaf"));
    fixture.write("main", "app", json!("dependency"));
    let mut options = InstallOptions::new(Architecture::X64);
    options.max_packages = 2;
    options.downloads.proxy = ProxyPolicy::Disabled;
    let report = PortableInstaller::new(options)
        .unwrap()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert!(fixture.requests.lock().unwrap().is_empty());
    assert!(fixture.root.list().unwrap().is_empty());
}

/// Repeated references consume the edge budget even though their package is loaded only once.
#[tokio::test]
async fn graph_edge_budget_is_distinct_from_unique_package_count() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write(
        "main",
        "app",
        json!(vec![
            "dependency";
            dokan_core::ResolutionLimits::default().max_dependencies
                + 1
        ]),
    );
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert!(fixture.requests.lock().unwrap().is_empty());
    assert!(report.packages.iter().any(|p| {
        p.outcome
            .error()
            .is_some_and(|e| e.to_string().contains("dependencies limit"))
    }));
}

/// Failed staging blocks dependent execution without rolling back unrelated committed packages.
#[tokio::test]
async fn staging_failure_blocks_dependents_and_preserves_independent_work() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.edit(
        "main",
        "dependency",
        "url",
        json!(format!("{}/invalid.zip", fixture.url)),
    );
    fixture.write("main", "app", json!("dependency"));
    fixture.write("main", "good", Value::Null);
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app"), request("good")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert_eq!(report.installed_count(), 1);
    assert!(matches!(
        report
            .packages
            .iter()
            .find(|p| p.name == "app")
            .unwrap()
            .outcome,
        InstallPackageOutcome::Blocked(_)
    ));
    assert!(fixture.root.find("dependency").unwrap().is_none());
}

/// Revalidate dependency snapshots after external removal and before a dependent's activation.
#[tokio::test]
async fn dependency_removed_between_preparation_and_activation_blocks_its_parent() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "app", json!("dependency"));
    let root = fixture.root.clone();
    let mut installer = fixture.installer();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Installing { name: "app" }
        ) {
            root.uninstall("dependency").unwrap();
        }
    })));
    let report = installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert!(
        report
            .packages
            .iter()
            .find(|p| p.name == "app")
            .unwrap()
            .outcome
            .error()
            .unwrap()
            .to_string()
            .contains("changed or is unavailable")
    );
    assert!(fixture.root.find("app").unwrap().is_none());
}

/// Cancellation retains successful prerequisites and prevents later dependent activation.
#[tokio::test]
async fn cancellation_preserves_already_installed_dependencies() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "app", json!("dependency"));
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let mut installer = fixture.installer();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Installed { name: "dependency" }
        ) {
            signal.cancel();
        }
    })));
    let report = installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 1);
    assert_eq!(report.installed_count(), 1);
    assert!(fixture.root.find("dependency").unwrap().is_some());
    assert!(fixture.root.find("app").unwrap().is_none());
}

/// Checked cached files support a full dependency reinstall after the server has stopped.
#[tokio::test]
async fn dependency_graph_reinstalls_offline_from_checked_cache() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "app", json!("dependency"));
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    let mut installer = PortableInstaller::new(options).unwrap();
    assert_eq!(
        installer
            .install_requests(
                &fixture.root,
                fixture.repository(&["main"]),
                vec![request("app")],
                &CancellationToken::new()
            )
            .await
            .unwrap()
            .installed_count(),
        2
    );
    fixture.root.uninstall("app").unwrap();
    fixture.root.uninstall("dependency").unwrap();
    fixture.server.abort();
    let before = fixture.requests.lock().unwrap().len();
    assert_eq!(
        installer
            .install_requests(
                &fixture.root,
                fixture.repository(&["main"]),
                vec![request("app")],
                &CancellationToken::new()
            )
            .await
            .unwrap()
            .installed_count(),
        2
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), before);
}

/// Missing dependency fields in older dependency-free records stay compatible, while forged edges fail closed.
#[tokio::test]
async fn dependency_records_are_validated_and_legacy_source_paths_can_be_reused() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "app", json!("dependency"));
    fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("dependency")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let package = fixture.root.find("dependency").unwrap().unwrap();
    let record = package.payload.parent().unwrap().join("install.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    document.as_object_mut().unwrap().remove("dependencies");
    document["bucket"] = Value::Null;
    document["custom_extension"] = json!({"kept":true});
    fs::write(&record, serde_json::to_vec(&document).unwrap()).unwrap();
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(report.reused_count(), 1);
    assert_eq!(
        fixture
            .root
            .find("dependency")
            .unwrap()
            .unwrap()
            .record
            .extensions["custom_extension"],
        json!({"kept":true})
    );
    fixture.write("main", "addon", json!("app"));
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("addon")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0);
    assert_eq!(report.reused_count(), 2);
    let app = fixture.root.find("app").unwrap().unwrap();
    let record = app.payload.parent().unwrap().join("install.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    document["dependencies"] = json!([]);
    fs::write(record, serde_json::to_vec(&document).unwrap()).unwrap();
    assert!(fixture.root.uninstall("dependency").is_err());
    assert!(package.payload.exists());
}

/// A failed shared prerequisite is reported once and blocks every dependent root.
#[tokio::test]
async fn a_failed_shared_dependency_blocks_both_roots() {
    let fixture = Fixture::new().await;
    fixture.write("main", "bad-dependency", Value::Null);
    fixture.write("main", "left", json!("bad-dependency"));
    fixture.write("main", "right", json!("bad-dependency"));
    fixture.write("main", "good", Value::Null);
    let report = fixture
        .installer()
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("left"), request("right"), request("good")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 2);
    assert_eq!(report.installed_count(), 1);
    assert_eq!(
        report
            .packages
            .iter()
            .filter(|p| p.name == "bad-dependency")
            .count(),
        1
    );
    assert!(
        report
            .packages
            .iter()
            .find(|p| p.name == "bad-dependency")
            .unwrap()
            .outcome
            .error()
            .unwrap()
            .to_string()
            .contains("integrity")
    );
}

/// The launched synthetic command records only the explicit environment supplied by its parent hook.
#[test]
fn dependency_command_fixture() {
    if let Some(path) = std::env::var_os("DOKAN_DEPENDENCY_RESULT") {
        fs::write(path, std::env::var("DOKAN_DEPENDENCY_VALUE").unwrap()).unwrap();
    }
}

#[cfg(windows)]
struct RegistryGuard(String);

#[cfg(windows)]
impl Drop for RegistryGuard {
    fn drop(&mut self) {
        let _ = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).delete_subkey_all(&self.0);
    }
}

/// Exercise dependency commands, environment inheritance, hook mutation rejection and removal gates on both engines.
#[cfg(windows)]
#[tokio::test]
async fn dependency_hooks_use_owned_commands_and_environment_and_cannot_change_edges() {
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
        let fixture = Fixture::new().await;
        let executable = std::env::current_exe().unwrap();
        let launcher = executable
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("dokan-shim.exe");
        assert!(
            launcher.is_file(),
            "build the workspace to provide the native shim launcher"
        );
        fixture
            .bodies
            .lock()
            .unwrap()
            .insert("/worker.exe".into(), fs::read(executable).unwrap());
        fixture.write("main", "dependency", Value::Null);
        fixture.edit(
            "main",
            "dependency",
            "url",
            json!(format!("{}/worker.exe", fixture.url)),
        );
        let body_hash = hex::encode(Sha256::digest(
            &fixture.bodies.lock().unwrap()["/worker.exe"],
        ));
        fixture.edit("main", "dependency", "hash", json!(body_hash));
        fixture.edit(
            "main",
            "dependency",
            "bin",
            json!([["worker.exe", "dependency-command"]]),
        );
        fixture.edit(
            "main",
            "dependency",
            "env_set",
            json!({"DOKAN_DEPENDENCY_VALUE":"committed"}),
        );
        let removed = fixture.directory.path().join("removal-ran.txt");
        fixture.edit(
            "main",
            "dependency",
            "pre_uninstall",
            json!(format!(
                "Set-Content -LiteralPath '{}' -Value ran",
                removed.display().to_string().replace('\'', "''")
            )),
        );
        fixture.write("main", "app", json!("dependency"));
        fixture.edit("main", "app", "pre_install", json!([
            "$env:DOKAN_DEPENDENCY_RESULT = Join-Path $dir 'seen.txt'",
            "& dependency-command --exact dependency_command_fixture --nocapture",
            "if ($LASTEXITCODE -ne 0) { throw 'dependency command failed' }",
            "if ((Get-Content -Raw (Join-Path $dir 'seen.txt')) -ne 'committed') { throw 'dependency environment missing' }"
        ]));
        fixture.write("main", "mutating", json!("dependency"));
        fixture.edit(
            "main",
            "mutating",
            "post_install",
            json!("$manifest.depends = $null"),
        );
        let registry = RegistryGuard(format!(
            r"Software\dokan\Tests\{}",
            fixture
                .directory
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
        ));
        let mut options = InstallOptions::new(Architecture::X64);
        options.powershell = Some(engine);
        options.environment = std::env::vars_os()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("DOKAN_DEPENDENCY_VALUE"))
            .collect();
        options.user_environment =
            Some(dokan_core::UserEnvironment::at_key(registry.0.clone()).unwrap());
        options.shim_launcher = Some(launcher);
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
        options.downloads.proxy = ProxyPolicy::Disabled;
        let mut installer = PortableInstaller::new(options).unwrap();
        let report = installer
            .install_requests(
                &fixture.root,
                fixture.repository(&["main"]),
                vec![request("app"), request("mutating")],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.installed_count(), 2, "{report:?}");
        assert_eq!(report.failed_requests(), 1);
        assert_eq!(
            fs::read_to_string(
                fixture
                    .root
                    .find("app")
                    .unwrap()
                    .unwrap()
                    .prefix
                    .join("seen.txt")
            )
            .unwrap(),
            "committed"
        );
        assert!(fixture.root.find("mutating").unwrap().is_none());
        assert!(
            installer
                .uninstall(&fixture.root, "dependency", true, &CancellationToken::new())
                .await
                .unwrap_err()
                .to_string()
                .contains("required by app")
        );
        assert!(!removed.exists());
        installer
            .uninstall(&fixture.root, "app", false, &CancellationToken::new())
            .await
            .unwrap();
        installer
            .uninstall(&fixture.root, "dependency", true, &CancellationToken::new())
            .await
            .unwrap();
        assert!(removed.exists());
    }
}
