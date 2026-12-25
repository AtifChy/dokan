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
            .ancestors()
            .skip(1)
            .map(|directory| directory.join("dokan-shim.exe"))
            .find(|candidate| candidate.is_file())
            .expect("build the workspace to provide the native shim launcher");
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
        fixture.edit("main", "dependency", "version", json!("5.5.0"));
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
            "$version = Select-CurrentVersion -AppName 'dependency' -Global:$false",
            "if ($version -ne '5.5.0') { throw \"wrong dependency version: $version\" }",
            "$lua = versiondir 'dependency' 'current' $global",
            "if (-not (Test-Path -LiteralPath $lua)) { throw 'dependency version directory missing' }",
            "$luaVersion = $version -replace '^(\\d.\\d).*', '$1'",
            "Set-Content -LiteralPath (Join-Path $dir 'lua-rocks-config.lua') -Value \"version=$version`nshort=$luaVersion`npath=$lua\"",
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
        options.environment_target =
            Some(dokan_core::EnvironmentTarget::at_key(registry.0.clone()).unwrap());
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
        let generated_config = fs::read_to_string(
            fixture
                .root
                .find("app")
                .unwrap()
                .unwrap()
                .prefix
                .join("lua-rocks-config.lua"),
        )
        .unwrap();
        assert!(
            generated_config.contains("version=5.5.0"),
            "{generated_config}"
        );
        assert!(generated_config.contains("short=5.5"), "{generated_config}");
        assert!(
            generated_config.contains(r"\apps\dependency\current"),
            "{generated_config}"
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

/// Count dependency inventories without a process-global tracing subscriber.
struct InventoryCount(Arc<std::sync::atomic::AtomicUsize>);
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for InventoryCount {
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::DEBUG)
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Visitor<'a>(&'a std::sync::atomic::AtomicUsize);
        impl tracing::field::Visit for Visitor<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message"
                    && format!("{value:?}").contains("Loaded uninstall dependency inventory")
                {
                    self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        event.record(&mut Visitor(&self.0));
    }
}

/// Keep DEBUG callsites enabled when parallel tests register them outside a scoped subscriber.
fn enable_debug_callsites() {
    use tracing_subscriber::prelude::*;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let global =
            tracing_subscriber::registry().with(tracing_subscriber::filter::LevelFilter::DEBUG);
        let _ = tracing::subscriber::set_global_default(global);
    });
}

#[tokio::test]
async fn batch_uninstall_orders_diamond_and_shares_inventory_and_lease() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::prelude::*;
    enable_debug_callsites();
    let fixture = Fixture::new().await;
    for (name, dependencies) in [
        ("shared", Value::Null),
        ("left", json!("shared")),
        ("right", json!("shared")),
        ("app", json!(["left", "right"])),
    ] {
        fixture.write("main", name, dependencies);
    }
    let mut installer = fixture.installer();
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
            .failed_requests(),
        0
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observed = seen.clone();
    let root = fixture.root.clone();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if let dokan_core::InstallPackageEvent::Removing { name } = event {
            assert!(matches!(root.list(), Err(dokan_core::StateError::Busy)));
            observed.lock().unwrap().push(name.to_owned());
        }
    })));
    let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(InventoryCount(scans.clone()));
    let names = ["shared", "right", "left", "app"].map(str::to_owned);
    let report = installer
        .uninstall_many(&fixture.root, &names, false, &CancellationToken::new())
        .with_subscriber(subscriber)
        .await
        .unwrap();
    assert!(report.results.iter().all(|result| result.result.is_ok()));
    assert_eq!(
        report
            .results
            .iter()
            .map(|result| result.name.as_str())
            .collect::<Vec<_>>(),
        ["shared", "right", "left", "app"]
    );
    assert_eq!(*seen.lock().unwrap(), ["app", "right", "left", "shared"]);
    assert_eq!(scans.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(fixture.root.list().unwrap().is_empty());
}

#[tokio::test]
async fn batch_uninstall_keeps_external_dependents_and_reports_duplicate_and_missing_targets() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "keeper", json!("dependency"));
    fixture.write("main", "independent", Value::Null);
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("keeper"), request("independent")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["dependency", "DEPENDENCY", "independent", "missing"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        matches!(&report.results[0].result, Err(dokan_core::InstallError::State(dokan_core::StateError::RequiredBy { dependents, .. })) if dependents == &["keeper"])
    );
    assert!(matches!(
        report.results[1].result,
        Err(dokan_core::InstallError::DuplicateUninstall { .. })
    ));
    assert!(report.results[2].result.is_ok());
    assert!(matches!(
        report.results[3].result,
        Err(dokan_core::InstallError::State(
            dokan_core::StateError::NotInstalled { .. }
        ))
    ));
    assert_eq!(fixture.root.list().unwrap().len(), 2);
}

#[tokio::test]
async fn batch_uninstall_cancellation_preserves_unstarted_dependencies() {
    let fixture = Fixture::new().await;
    fixture.write("main", "dependency", Value::Null);
    fixture.write("main", "app", json!("dependency"));
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            vec![request("app")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let observed = cancel.clone();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Removed { name: "app" }
        ) {
            observed.cancel();
        }
    })));
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["dependency", "app"].map(str::to_owned),
            false,
            &cancel,
        )
        .await
        .unwrap();
    assert!(matches!(
        report.results[0].result,
        Err(dokan_core::InstallError::Cancelled)
    ));
    assert!(report.results[1].result.is_ok());
    assert!(fixture.root.find("dependency").unwrap().is_some());
}

#[tokio::test]
async fn empty_and_precancelled_uninstall_batches_do_not_initialize_roots() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("absent");
    let root = InstallStore::initialize(&path).unwrap();
    fs::remove_dir_all(&path).unwrap();
    let installer = PortableInstaller::new(InstallOptions::new(Architecture::X64)).unwrap();
    assert!(
        installer
            .uninstall_many(&root, &[], false, &CancellationToken::new())
            .await
            .unwrap()
            .results
            .is_empty()
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    let report = installer
        .uninstall_many(&root, &["app".to_owned()], false, &cancel)
        .await
        .unwrap();
    assert!(matches!(
        report.results[0].result,
        Err(dokan_core::InstallError::Cancelled)
    ));
    assert!(!path.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn batch_uninstall_hook_failure_keeps_dependency_and_allows_independent_removal() {
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .iter()
        .filter_map(|name| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|path| path.join(name))
                .find(|path| path.is_absolute() && path.is_file())
        })
        .collect();
    assert!(!engines.is_empty());
    for engine in engines {
        let fixture = Fixture::new().await;
        fixture.write("main", "dependency", Value::Null);
        fixture.write("main", "app", json!("dependency"));
        fixture.write("main", "independent", Value::Null);
        fixture.edit(
            "main",
            "app",
            "pre_uninstall",
            json!("$other = Get-Content -LiteralPath $env:DOKAN_BATCH_OTHER_RECORD -Raw | ConvertFrom-Json\n$other | Add-Member -NotePropertyName changed_by_hook -NotePropertyValue $true\n[IO.File]::WriteAllText($env:DOKAN_BATCH_OTHER_RECORD, (ConvertTo-Json -InputObject $other -Depth 32))\nthrow 'expected batch failure'"),
        );
        let mut options = InstallOptions::new(Architecture::X64);
        options.powershell = Some(engine);
        options.environment = std::env::vars_os().collect();
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.cache = dokan_core::CacheMode::Bypass;
        let mut installer = PortableInstaller::new(options.clone()).unwrap();
        assert_eq!(
            installer
                .install_requests(
                    &fixture.root,
                    fixture.repository(&["main"]),
                    vec![request("app"), request("independent")],
                    &CancellationToken::new()
                )
                .await
                .unwrap()
                .failed_requests(),
            0
        );
        let other = fixture.root.find("independent").unwrap().unwrap();
        options.environment.push((
            "DOKAN_BATCH_OTHER_RECORD".into(),
            other
                .payload
                .parent()
                .unwrap()
                .join("install.json")
                .into_os_string(),
        ));
        let installer = PortableInstaller::new(options).unwrap();
        let report = installer
            .uninstall_many(
                &fixture.root,
                &["dependency", "app", "independent"].map(str::to_owned),
                true,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(matches!(
            report.results[0].result,
            Err(dokan_core::InstallError::State(
                dokan_core::StateError::RequiredBy { .. }
            ))
        ));
        assert!(matches!(
            report.results[1].result,
            Err(dokan_core::InstallError::PowerShell(_))
        ));
        assert!(report.results[2].result.is_ok());
        assert!(fixture.root.find("app").unwrap().is_some());
        assert!(fixture.root.find("dependency").unwrap().is_some());
        assert!(fixture.root.find("independent").unwrap().is_none());
    }
}

#[tokio::test]
async fn batch_uninstall_fails_closed_after_inventory_corruption() {
    let fixture = Fixture::new().await;
    for name in ["first", "broken", "last"] {
        fixture.write("main", name, Value::Null);
    }
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            ["first", "broken", "last"]
                .into_iter()
                .map(request)
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let broken = fixture
        .root
        .find("broken")
        .unwrap()
        .unwrap()
        .payload
        .parent()
        .unwrap()
        .join("install.json");
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Removed { name: "first" }
        ) {
            fs::write(&broken, b"invalid record").unwrap();
        }
    })));
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["first", "broken", "last"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(report.results[0].result.is_ok());
    assert!(report.results[1].result.is_err());
    assert!(matches!(
        report.results[2].result,
        Err(dokan_core::InstallError::UninstallInventory(_))
    ));
    assert!(fixture.root.find("last").unwrap().is_some());
}

#[cfg(windows)]
#[tokio::test]
async fn batch_uninstall_continues_after_locked_package_and_keeps_its_dependencies() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new().await;
    fixture.write("main", "base", Value::Null);
    fixture.write("main", "locked", json!("base"));
    fixture.write("main", "independent", Value::Null);
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            ["base", "locked", "independent"]
                .into_iter()
                .map(request)
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    let locked_path = fixture
        .root
        .find("locked")
        .unwrap()
        .unwrap()
        .payload
        .join("locked.txt");
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .custom_flags(0x0200_0000)
        .open(&locked_path)
        .unwrap();
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["locked", "base", "independent"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    assert!(report.results[0].result.is_err());
    assert!(
        matches!(
            report.results[1].result,
            Err(dokan_core::InstallError::State(
                dokan_core::StateError::RequiredBy { .. }
            ))
        ),
        "{:?}",
        report.results[1].result
    );
    assert!(report.results[2].result.is_ok());
    assert!(fixture.root.find("locked").unwrap().is_some());
    assert!(fixture.root.find("base").unwrap().is_some());
    assert!(fixture.root.find("independent").unwrap().is_none());

    drop(lock);
    assert!(fixture.root.recover().unwrap());
    assert!(fixture.root.find("locked").unwrap().is_none());
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["base"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(report.results[0].result.is_ok());
    fixture.server.abort();
}

#[tokio::test]
async fn batch_uninstall_revalidates_target_metadata_before_removal() {
    let fixture = Fixture::new().await;
    for name in ["changed", "independent"] {
        fixture.write("main", name, Value::Null);
    }
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            ["changed", "independent"]
                .into_iter()
                .map(request)
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let installed = fixture.root.find("changed").unwrap().unwrap();
    let record = installed.payload.parent().unwrap().join("install.json");
    let mut modified = installed.record;
    modified.version = "foreign-version".to_owned();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Removing { name: "changed" }
        ) {
            fs::write(&record, serde_json::to_vec(&modified).unwrap()).unwrap();
        }
    })));
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["changed", "independent"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(report.results[0].result.is_err());
    assert!(report.results[1].result.is_ok());
    assert_eq!(
        fixture
            .root
            .find("changed")
            .unwrap()
            .unwrap()
            .record
            .version,
        "foreign-version"
    );
}

#[tokio::test]
async fn batch_uninstall_rejects_selected_cycles_without_blocking_disjoint_packages() {
    let fixture = Fixture::new().await;
    for name in ["left", "right", "independent"] {
        fixture.write("main", name, Value::Null);
    }
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            ["left", "right", "independent"]
                .into_iter()
                .map(request)
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    // Deliberately construct structurally valid cyclic control data in the owned fixture.
    for (name, dependency) in [("left", "right"), ("right", "left")] {
        let installed = fixture.root.find(name).unwrap().unwrap();
        let generation = installed.payload.parent().unwrap();
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(generation.join("manifest.json")).unwrap()).unwrap();
        manifest["depends"] = json!(dependency);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(generation.join("manifest.json"), &bytes).unwrap();
        let mut record = installed.record;
        record.manifest_sha256 = hex::encode(Sha256::digest(&bytes));
        record.dependencies =
            serde_json::from_value(json!([{"bucket":"main", "name":dependency}])).unwrap();
        fs::write(
            generation.join("install.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["left", "right", "independent"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(report.results[0].result.is_err());
    assert!(report.results[1].result.is_err());
    assert!(report.results[2].result.is_ok());
    assert_eq!(fixture.root.list().unwrap().len(), 2);
}

/// Measure completed removals after fixture installation, excluding network/setup time.
#[tokio::test]
#[ignore = "local release batch uninstall benchmark"]
async fn batch_uninstall_benchmark() {
    for batch in [false, true] {
        let fixture = Fixture::new().await;
        let names: Vec<_> = (0..64).map(|index| format!("app{index:03}")).collect();
        for name in &names {
            fixture.write("main", name, Value::Null);
        }
        let mut installer = fixture.installer();
        let installed = installer
            .install_requests(
                &fixture.root,
                fixture.repository(&["main"]),
                names.iter().map(|name| request(name)).collect(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(installed.failed_requests(), 0);
        let started = std::time::Instant::now();
        if batch {
            let report = installer
                .uninstall_many(&fixture.root, &names, false, &CancellationToken::new())
                .await
                .unwrap();
            assert!(report.results.iter().all(|result| result.result.is_ok()));
        } else {
            for name in &names {
                installer
                    .uninstall(&fixture.root, name, false, &CancellationToken::new())
                    .await
                    .unwrap();
            }
        }
        println!(
            "packages=64, batch={batch}, elapsed={:?}",
            started.elapsed()
        );
        assert!(fixture.root.list().unwrap().is_empty());
    }
}

#[cfg(windows)]
#[tokio::test]
async fn batch_uninstall_does_not_reopen_unrelated_records_between_hook_free_removals() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new().await;
    for name in ["first", "second", "unrelated"] {
        fixture.write("main", name, Value::Null);
    }
    let mut installer = fixture.installer();
    installer
        .install_requests(
            &fixture.root,
            fixture.repository(&["main"]),
            ["first", "second", "unrelated"]
                .into_iter()
                .map(request)
                .collect(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let path = fixture
        .root
        .find("unrelated")
        .unwrap()
        .unwrap()
        .payload
        .parent()
        .unwrap()
        .join("manifest.json");
    let locked = Arc::new(Mutex::new(None));
    let owner = locked.clone();
    installer.set_package_observer(Some(Arc::new(move |event| {
        if matches!(
            event,
            dokan_core::InstallPackageEvent::Removed { name: "first" }
        ) {
            *owner.lock().unwrap() = Some(
                fs::File::options()
                    .read(true)
                    .share_mode(0)
                    .open(&path)
                    .unwrap(),
            );
        }
    })));
    let report = installer
        .uninstall_many(
            &fixture.root,
            &["first", "second"].map(str::to_owned),
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(report.results.iter().all(|result| result.result.is_ok()));
    drop(locked.lock().unwrap().take());
    assert!(fixture.root.find("unrelated").unwrap().is_some());
}
