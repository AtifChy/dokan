//! Read-only comparison of installed package versions against a local repository.

use std::cmp::Ordering;

use crate::{
    Error, InstalledPackage, LoadedManifest, LocalRepository, PackageSpec, compare_versions,
};

/// Result of comparing one installed package version against its configured source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAvailability {
    UpdateAvailable { candidate: String },
    Current,
    Unknown { candidate: String },
    Held { available: Option<String> },
    BucketUnavailable,
    Failed(String),
}

/// Availability status for one installed package returned by `check_available_updates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub name: String,
    pub installed: String,
    pub bucket: Option<String>,
    pub availability: UpdateAvailability,
}

/// Compare installed package versions against the repository without modifying state.
pub fn check_available_updates(
    packages: &[InstalledPackage],
    repository: &LocalRepository,
) -> Vec<AvailableUpdate> {
    packages
        .iter()
        .map(|package| check_package(package, repository))
        .collect()
}

/// Evaluate one installed package against its bucket or local source manifest.
fn check_package(package: &InstalledPackage, repository: &LocalRepository) -> AvailableUpdate {
    let record = &package.record;
    let name = record.name.clone();
    let installed = record.version.clone();
    let bucket = record.bucket.clone();
    let candidate = load_candidate_version(package, repository);
    let availability = if record.held {
        let available = candidate.ok().filter(|version| {
            check_candidate_version(&installed, version)
                .is_ok_and(|result| matches!(result, UpdateAvailability::UpdateAvailable { .. }))
        });
        UpdateAvailability::Held { available }
    } else {
        match candidate {
            Ok(version) => match check_candidate_version(&installed, &version) {
                Ok(availability) => availability,
                Err(error) => UpdateAvailability::Failed(error),
            },
            Err(Error::BucketUnavailable { .. }) => UpdateAvailability::BucketUnavailable,
            Err(error) => UpdateAvailability::Failed(error.to_string()),
        }
    };
    AvailableUpdate {
        name,
        installed,
        bucket,
        availability,
    }
}

/// Load the latest version string from the package's bucket or local manifest path.
fn load_candidate_version(
    package: &InstalledPackage,
    repository: &LocalRepository,
) -> Result<String, Error> {
    let record = &package.record;
    if let Some(bucket) = record.bucket.as_deref() {
        let spec: PackageSpec = format!("{bucket}/{}", record.name).parse()?;
        repository
            .load(&spec)
            .map(|loaded| loaded.manifest().manifest().version.clone())
    } else {
        LoadedManifest::from_path(&record.source_manifest)
            .map(|manifest| manifest.manifest().version.clone())
    }
}

/// Apply the updater's ordering contract while keeping nightly freshness explicit.
fn check_candidate_version(installed: &str, candidate: &str) -> Result<UpdateAvailability, String> {
    if installed.eq_ignore_ascii_case("nightly") && candidate.eq_ignore_ascii_case("nightly") {
        return Ok(UpdateAvailability::Unknown {
            candidate: candidate.to_owned(),
        });
    }
    if installed.eq_ignore_ascii_case("nightly") || candidate.eq_ignore_ascii_case("nightly") {
        return Err("stable/nightly channel transitions cannot be checked".to_owned());
    }
    compare_versions(installed, candidate)
        .map(|ordering| {
            if ordering == Ordering::Greater {
                UpdateAvailability::UpdateAvailable {
                    candidate: candidate.to_owned(),
                }
            } else {
                UpdateAvailability::Current
            }
        })
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;
    use crate::{Architecture, InstallScope, InstalledRecord, IntegrationTargets};

    fn fixture_package(
        name: &str,
        version: &str,
        bucket: Option<&str>,
        source_manifest: PathBuf,
        held: bool,
    ) -> InstalledPackage {
        InstalledPackage {
            record: InstalledRecord {
                schema_version: 4,
                scope: InstallScope::User,
                name: name.to_owned(),
                version: version.to_owned(),
                architecture: Architecture::X64,
                source_manifest,
                bucket: bucket.map(str::to_owned),
                dependencies: Vec::new(),
                independent: false,
                held,
                generation: "gen-1".to_owned(),
                manifest_sha256: "0".repeat(64),
                unverified_artifacts: Vec::new(),
                shims: Vec::new(),
                shim_launcher_sha256: None,
                persistence: Vec::new(),
                persist_permission: false,
                environment_target: None,
                environment: Vec::new(),
                integration_targets: IntegrationTargets::default(),
                shortcuts: Vec::new(),
                module: None,
                source_identity: None,
                retained_bucket_assets: None,
                extensions: std::collections::BTreeMap::new(),
                updated_at: None,
            },
            prefix: PathBuf::new(),
            payload: PathBuf::new(),
            shims_directory: PathBuf::new(),
            notices: Vec::new(),
            script_output: None,
            notes: Vec::new(),
        }
    }

    #[test]
    fn checks_bucket_and_local_updates_held_nightly_and_unavailable_sources() {
        let dir = tempfile::tempdir().unwrap();
        let bucket_dir = dir.path().join("main/bucket");
        fs::create_dir_all(&bucket_dir).unwrap();
        fs::write(bucket_dir.join("newer.json"), r#"{"version":"2.0.0"}"#).unwrap();
        fs::write(bucket_dir.join("same.json"), r#"{"version":"1.0.0"}"#).unwrap();
        fs::write(bucket_dir.join("held-new.json"), r#"{"version":"3.0.0"}"#).unwrap();
        fs::write(bucket_dir.join("held-same.json"), r#"{"version":"1.0.0"}"#).unwrap();
        fs::write(bucket_dir.join("nightly.json"), r#"{"version":"nightly"}"#).unwrap();
        let local_manifest = dir.path().join("local.json");
        fs::write(&local_manifest, r#"{"version":"1.5.0"}"#).unwrap();

        let mut repository = LocalRepository::new();
        repository
            .add_bucket("main", dir.path().join("main"))
            .unwrap();
        repository.add_unavailable_bucket("offline").unwrap();

        let packages = vec![
            fixture_package("newer", "1.0.0", Some("main"), PathBuf::new(), false),
            fixture_package("same", "1.0.0", Some("main"), PathBuf::new(), false),
            fixture_package("held-new", "1.0.0", Some("main"), PathBuf::new(), true),
            fixture_package("held-same", "1.0.0", Some("main"), PathBuf::new(), true),
            fixture_package("nightly", "nightly", Some("main"), PathBuf::new(), false),
            fixture_package("nightly", "1.0.0", Some("main"), PathBuf::new(), false),
            fixture_package(
                "offline-app",
                "1.0.0",
                Some("offline"),
                PathBuf::new(),
                false,
            ),
            fixture_package("local-app", "1.0.0", None, local_manifest, false),
        ];

        let checked = check_available_updates(&packages, &repository);
        assert_eq!(
            checked[0].availability,
            UpdateAvailability::UpdateAvailable {
                candidate: "2.0.0".to_owned()
            }
        );
        assert_eq!(checked[1].availability, UpdateAvailability::Current);
        assert_eq!(
            checked[2].availability,
            UpdateAvailability::Held {
                available: Some("3.0.0".to_owned())
            }
        );
        assert_eq!(
            checked[3].availability,
            UpdateAvailability::Held { available: None }
        );
        assert_eq!(
            checked[4].availability,
            UpdateAvailability::Unknown {
                candidate: "nightly".to_owned()
            }
        );
        assert!(matches!(
            &checked[5].availability,
            UpdateAvailability::Failed(message) if message.contains("stable/nightly")
        ));
        assert_eq!(
            checked[6].availability,
            UpdateAvailability::BucketUnavailable
        );
        assert_eq!(
            checked[7].availability,
            UpdateAvailability::UpdateAvailable {
                candidate: "1.5.0".to_owned()
            }
        );
    }

    /// Candidate checks follow the same reverse ordering used by package updates.
    #[test]
    fn candidate_version_check_distinguishes_newer_equal_older_and_nightly() {
        assert_eq!(
            check_candidate_version("1", "2"),
            Ok(UpdateAvailability::UpdateAvailable {
                candidate: "2".to_owned()
            })
        );
        assert_eq!(
            check_candidate_version("2", "1"),
            Ok(UpdateAvailability::Current)
        );
        assert_eq!(
            check_candidate_version("1", "1"),
            Ok(UpdateAvailability::Current)
        );
        assert_eq!(
            check_candidate_version("nightly", "nightly"),
            Ok(UpdateAvailability::Unknown {
                candidate: "nightly".to_owned()
            })
        );
        assert!(check_candidate_version("1", "nightly").is_err());
    }
}
