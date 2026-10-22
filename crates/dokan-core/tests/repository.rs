use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use dokan_core::{Architecture, Error, LocalRepository, PackageSpec, ResolutionLimits};
use serde_json::json;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    directory: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let directory = base.join(format!(
            "dokan-repository-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        Self { base, directory }
    }

    fn bucket(&self, name: &str, modern: bool) -> PathBuf {
        let path = self.directory.join(name);
        fs::create_dir(&path).unwrap();
        if modern {
            fs::create_dir(path.join("bucket")).unwrap();
        }
        path
    }

    fn write(directory: &Path, name: &str, dependencies: &[&str]) {
        let path = if directory.join("bucket").is_dir() {
            directory.join("bucket")
        } else {
            directory.to_owned()
        };
        let document = json!({
            "version":"1", "depends":dependencies,
            "url":format!("https://example.com/{name}.zip"), "hash":"a".repeat(64)
        });
        // The parser rejects explicit empty dependency lists; omit absent deps.
        let mut document = document;
        if dependencies.is_empty() {
            document.as_object_mut().unwrap().remove("depends");
        }
        fs::write(
            path.join(format!("{name}.json")),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Only remove the unique directory this fixture created under the temp root.
        if self.directory.parent() == Some(self.base.as_path())
            && self
                .directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("dokan-repository-")
        {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

fn request(value: &str) -> PackageSpec {
    value.parse().unwrap()
}

#[test]
fn package_specs_normalize_names_and_reject_paths_versions_and_reserved_names() {
    let package = request("Main/Ripgrep-All");
    assert_eq!(package.bucket(), Some("main"));
    assert_eq!(package.name(), "ripgrep-all");
    assert_eq!(package.to_string(), "main/ripgrep-all");
    assert_eq!(request("7zip").bucket(), None);
    assert!("a.b_c+-1".parse::<PackageSpec>().is_ok());
    for value in [
        "",
        "/git",
        "main/",
        "a/b/c",
        "../git",
        "main/../git",
        "main\\git",
        "C:\\git",
        "https://example.com/git.json",
        "git@1",
        "git ",
        "git.",
        "CON",
        "nul.json",
        "COM1",
        "lpt9.exe",
    ] {
        assert!(
            matches!(
                value.parse::<PackageSpec>(),
                Err(Error::InvalidPackageSpec { .. })
            ),
            "accepted {value}"
        );
    }
    assert!("a".repeat(251).parse::<PackageSpec>().is_err());
}

#[test]
fn registered_bucket_order_and_explicit_requests_control_lookup() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", true);
    let extras = fixture.bucket("extras", false);
    Fixture::write(&main, "app", &[]);
    Fixture::write(&extras, "app", &[]);
    // A modern bucket directory wins over a root recipe with the same name.
    fs::write(main.join("app.json"), br#"{"version":"wrong"}"#).unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("MAIN", &main).unwrap();
    repository.add_bucket("extras", &extras).unwrap();
    assert_eq!(repository.buckets()[0].name(), "main");
    assert_eq!(
        repository.load(&request("APP")).unwrap().id().to_string(),
        "main/app"
    );
    let app = repository.load(&request("extras/app")).unwrap();
    assert_eq!(app.id().bucket(), "extras");
    assert_eq!(app.id().name(), "app");
    assert!(app.path().is_absolute());
    assert_eq!(
        repository
            .load(&request("app"))
            .unwrap()
            .manifest()
            .manifest()
            .version,
        "1"
    );
}

#[test]
fn registration_and_lookup_errors_are_structured() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &main).unwrap();
    assert!(matches!(
        repository.add_bucket("MAIN", &main),
        Err(Error::DuplicateBucket { .. })
    ));
    assert!(matches!(
        repository.add_bucket("../bad", &main),
        Err(Error::InvalidBucketName { .. })
    ));
    assert!(matches!(
        repository.add_bucket("missing", main.join("absent")),
        Err(Error::ReadBucket { .. })
    ));
    fs::write(main.join("file"), "not a directory").unwrap();
    assert!(matches!(
        repository.add_bucket("file", main.join("file")),
        Err(Error::InvalidBucketDirectory { .. })
    ));
    assert_eq!(repository.buckets().len(), 1);
    assert!(
        matches!(repository.load(&request("extras/app")), Err(Error::UnknownBucket { name }) if name == "extras")
    );
    assert!(
        matches!(repository.load(&request("absent")), Err(Error::PackageNotFound { package }) if package == "absent")
    );
    fs::create_dir(main.join("directory.json")).unwrap();
    assert!(matches!(
        repository.load(&request("directory")),
        Err(Error::ManifestNotFile { .. })
    ));
}

#[test]
fn malformed_recipes_fail_with_package_context_instead_of_falling_through() {
    let fixture = Fixture::new();
    let first = fixture.bucket("first", false);
    let second = fixture.bucket("second", false);
    fs::write(first.join("app.json"), "not JSON").unwrap();
    Fixture::write(&second, "app", &[]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("first", first).unwrap();
    repository.add_bucket("second", second).unwrap();
    assert!(
        matches!(repository.load(&request("app")), Err(Error::PackageManifest { package, source }) if package == "first/app" && matches!(*source, Error::Json(_)))
    );
}

#[test]
fn resolves_diamond_graph_once_in_dependency_order_with_stable_root_order() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", true);
    Fixture::write(&main, "a", &["b", "main/c", "b"]);
    Fixture::write(&main, "b", &["d"]);
    Fixture::write(&main, "c", &["main/d"]);
    Fixture::write(&main, "d", &[]);
    Fixture::write(&main, "e", &["c"]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &main).unwrap();
    let graph = repository
        .resolve(&[request("a"), request("e"), request("main/a")])
        .unwrap();
    let names: Vec<_> = graph
        .packages()
        .iter()
        .map(|p| p.id().to_string())
        .collect();
    assert_eq!(names, ["main/d", "main/b", "main/c", "main/a", "main/e"]);
    assert_eq!(
        graph
            .roots()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["main/a", "main/e"]
    );
    assert_eq!(graph.packages()[1].dependencies()[0].to_string(), "main/d");
    let plans = graph.plans(Architecture::X64).unwrap();
    assert_eq!(
        plans.iter().map(|p| p.install.name).collect::<Vec<_>>(),
        ["d", "b", "c", "a", "e"]
    );
    assert!(plans.iter().all(|p| p.install.downloads.len() == 1));
    for (package, plan) in graph.packages().iter().zip(&plans) {
        assert_eq!(plan.id, package.id());
        assert_eq!(plan.source, package.path());
    }
    let again = repository.resolve(&[request("a"), request("e")]).unwrap();
    assert_eq!(
        again
            .packages()
            .iter()
            .map(|p| p.id().to_string())
            .collect::<Vec<_>>(),
        names
    );
}

#[test]
fn cycles_report_the_active_dependency_chain() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "a", &["b"]);
    Fixture::write(&main, "b", &["c"]);
    Fixture::write(&main, "c", &["b"]);
    Fixture::write(&main, "self", &["self"]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &main).unwrap();
    assert!(
        matches!(repository.resolve(&[request("a")]), Err(Error::DependencyCycle { cycle }) if cycle == ["main/b", "main/c", "main/b"])
    );
    let error = repository.resolve(&[request("self")]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "dependency cycle: main/self -> main/self"
    );
}

#[test]
fn conflicting_bucket_packages_with_the_same_install_name_are_rejected() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    let extras = fixture.bucket("extras", false);
    Fixture::write(&main, "app", &["main/shared", "extras/shared"]);
    Fixture::write(&main, "shared", &[]);
    Fixture::write(&extras, "shared", &[]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    repository.add_bucket("extras", extras).unwrap();
    assert!(
        matches!(repository.resolve(&[request("app")]), Err(Error::PackageConflict { name, first, second }) if name == "shared" && first == "main/shared" && second == "extras/shared")
    );
}

#[test]
fn missing_and_malformed_dependency_requests_fail_resolution() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "missing", &["absent"]);
    Fixture::write(&main, "unknown", &["extras/app"]);
    Fixture::write(&main, "invalid", &["../outside"]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    assert!(matches!(
        repository.resolve(&[request("missing")]),
        Err(Error::PackageNotFound { .. })
    ));
    assert!(matches!(
        repository.resolve(&[request("unknown")]),
        Err(Error::UnknownBucket { .. })
    ));
    assert!(matches!(
        repository.resolve(&[request("invalid")]),
        Err(Error::InvalidPackageSpec { .. })
    ));
}

#[test]
fn resolution_limits_bound_unique_manifests_and_dependency_edges() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "a", &["b", "b"]);
    Fixture::write(&main, "b", &[]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    assert!(matches!(
        repository.resolve_with_limits(
            &[request("a")],
            ResolutionLimits {
                max_packages: 1,
                max_dependencies: 2
            }
        ),
        Err(Error::ResolutionLimit {
            resource: "packages",
            limit: 1
        })
    ));
    assert!(matches!(
        repository.resolve_with_limits(
            &[request("a")],
            ResolutionLimits {
                max_packages: 2,
                max_dependencies: 1
            }
        ),
        Err(Error::ResolutionLimit {
            resource: "dependencies",
            limit: 1
        })
    ));
    assert_eq!(
        repository
            .resolve_with_limits(
                &[request("a")],
                ResolutionLimits {
                    max_packages: 2,
                    max_dependencies: 2
                }
            )
            .unwrap()
            .packages()
            .len(),
        2
    );
    assert!(repository.resolve(&[]).unwrap().packages().is_empty());
}

#[test]
fn deep_dependency_chains_use_iterative_traversal() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    for i in 0..160 {
        if i == 159 {
            Fixture::write(&main, &format!("app{i}"), &[]);
        } else {
            Fixture::write(&main, &format!("app{i}"), &[&format!("app{}", i + 1)]);
        }
    }
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app0")]).unwrap();
    assert_eq!(graph.packages().len(), 160);
    assert_eq!(graph.packages()[0].id().name(), "app159");
    assert_eq!(graph.packages()[159].id().name(), "app0");
}

#[test]
fn each_resolution_reads_fresh_manifests_instead_of_reusing_a_stale_cache() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &[]);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &main).unwrap();
    let first = repository.resolve(&[request("app")]).unwrap();
    fs::write(
        main.join("app.json"),
        br#"{"version":"2","url":"https://example.com/2.zip"}"#,
    )
    .unwrap();
    let second = repository.resolve(&[request("app")]).unwrap();
    assert_eq!(first.packages()[0].manifest().manifest().version, "1");
    assert_eq!(second.packages()[0].manifest().manifest().version, "2");
}

#[cfg(unix)]
#[test]
fn manifest_symlinks_cannot_escape_the_registered_bucket() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    let outside = fixture.directory.join("outside.json");
    fs::write(&outside, br#"{"version":"1"}"#).unwrap();
    std::os::unix::fs::symlink(outside, main.join("app.json")).unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    assert!(matches!(
        repository.load(&request("app")),
        Err(Error::ManifestOutsideBucket { .. })
    ));
}

#[cfg(windows)]
#[test]
fn package_identity_controls_plan_name_when_source_filename_case_differs() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    fs::write(
        main.join("APP.json"),
        br#"{"version":"1","url":"https://example.com/app.zip"}"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("APP")]).unwrap();
    assert_eq!(graph.packages()[0].id().name(), "app");
    assert_eq!(
        graph.plans(Architecture::X64).unwrap()[0].install.name,
        "app"
    );
}

#[test]
fn graph_plan_failures_identify_the_package_and_requested_architecture() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &["helper"]);
    fs::write(
        main.join("helper.json"),
        br#"{"version":"1","architecture":{"64bit":{"url":"https://example.com/helper.zip"}}}"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    assert!(matches!(
        graph.plans(Architecture::Arm64),
        Err(Error::PackagePlan { package, source })
            if package == "main/helper" && matches!(*source,
                Error::NoDownloads { architecture: Architecture::Arm64 })
    ));
    assert_eq!(graph.plans(Architecture::X64).unwrap().len(), 2);
}

#[test]
fn graph_digest_errors_preserve_package_field_index_and_source_chain() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &["helper"]);
    fs::write(
        main.join("helper.json"),
        br#"{"version":"1","url":"https://example.com/helper.zip","hash":"sha256:bad"}"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    let error = graph.plans(Architecture::X64).unwrap_err();
    let Error::PackagePlan { package, source } = &error else {
        panic!("expected package planning error: {error}");
    };
    assert_eq!(package, "main/helper");
    assert!(matches!(&**source, Error::InvalidDigest { field, index: 0, .. } if field == "hash"));
    let digest_error = std::error::Error::source(source.as_ref()).unwrap();
    assert!(
        digest_error
            .downcast_ref::<dokan_core::DigestParseError>()
            .is_some()
    );
}

#[test]
fn graph_source_failures_keep_package_identity_and_nested_cause() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &["helper"]);
    fs::write(
        main.join("helper.json"),
        br#"{"version":"1","url":"relative.zip"}"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    let error = graph.plans(Architecture::X64).unwrap_err();
    let Error::PackagePlan { package, source } = &error else {
        panic!("{error}")
    };
    assert_eq!(package, "main/helper");
    assert!(matches!(&**source, Error::InvalidDownload { field, index: 0, .. } if field == "url"));
    assert!(
        std::error::Error::source(source.as_ref())
            .unwrap()
            .downcast_ref::<dokan_core::DownloadSourceError>()
            .is_some()
    );
}

#[test]
fn filename_conflicts_are_scoped_to_each_packages_downloads() {
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &["helper"]);
    for name in ["app", "helper"] {
        let mut recipe = serde_json::json!({"version":"1","url":"https://example.com/same.zip"});
        if name == "app" {
            recipe["depends"] = serde_json::json!(["helper"]);
        }
        fs::write(
            main.join(format!("{name}.json")),
            serde_json::to_vec(&recipe).unwrap(),
        )
        .unwrap();
    }
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    let plans = graph.plans(Architecture::X64).unwrap();
    assert_eq!(plans.len(), 2);
    assert!(
        plans
            .iter()
            .all(|plan| plan.install.downloads[0].source.filename() == "same.zip")
    );
}

#[test]
fn nightly_root_does_not_disable_stable_dependency_verification() {
    use dokan_core::{ArtifactVerification, UnverifiedReason};
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "helper", &[]);
    fs::write(
        main.join("app.json"),
        br#"{
        "version":"nightly", "url":"https://example.com/app.zip", "depends":"helper", "hash":"bad"
    }"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    let plans = graph.plans(Architecture::X64).unwrap();
    assert_eq!(plans[0].id.name(), "helper");
    assert!(matches!(
        plans[0].install.downloads[0].verification,
        ArtifactVerification::Verify { .. }
    ));
    assert_eq!(plans[1].id.name(), "app");
    assert_eq!(
        plans[1].install.downloads[0]
            .verification
            .unverified_reason(),
        Some(UnverifiedReason::Nightly)
    );
}

#[test]
fn explicit_skip_is_forwarded_to_each_dependency_without_hiding_default_errors() {
    use dokan_core::{UnverifiedReason, VerificationPolicy};
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &["helper"]);
    fs::write(
        main.join("helper.json"),
        br#"{
        "version":"1", "url":"https://example.com/helper.zip", "hash":"bad"
    }"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    assert!(matches!(graph.plans(Architecture::X64),
        Err(Error::PackagePlan { package, source })
            if package == "main/helper" && matches!(*source, Error::InvalidDigest { .. })));
    let plans = graph
        .plans_with_policy(Architecture::X64, VerificationPolicy::Skip)
        .unwrap();
    assert_eq!(
        plans.iter().map(|plan| plan.id.name()).collect::<Vec<_>>(),
        ["helper", "app"]
    );
    assert!(
        plans
            .iter()
            .flat_map(|plan| &plan.install.downloads)
            .all(|artifact| artifact.verification.unverified_reason()
                == Some(UnverifiedReason::ExplicitSkip))
    );
}

#[test]
fn graph_skip_keeps_source_error_context() {
    use dokan_core::VerificationPolicy;
    let fixture = Fixture::new();
    let main = fixture.bucket("main", false);
    Fixture::write(&main, "app", &["helper"]);
    fs::write(
        main.join("helper.json"),
        br#"{"version":"1","url":"relative.zip","hash":"bad"}"#,
    )
    .unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", main).unwrap();
    let graph = repository.resolve(&[request("app")]).unwrap();
    assert!(
        matches!(graph.plans_with_policy(Architecture::X64, VerificationPolicy::Skip),
        Err(Error::PackagePlan { package, source })
            if package == "main/helper" && matches!(*source, Error::InvalidDownload { index: 0, .. }))
    );
}
