//! Typed runtime helper dispatch, independent of bridge rendering and recipe inspection.
use std::{collections::BTreeMap, future::Future, path::PathBuf, pin::Pin, sync::Arc};

use serde::{Deserialize, Serialize};

use super::HookPhase;
use crate::{
    CancellationToken, ProcessCommand, ProcessError, ProcessFailure, ProcessLimits, ProcessOutput,
    run_process,
};

/// Only implemented native actions cross the control boundary.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PowerShellHelperAction {
    EnsureDirectory {
        path: PathBuf,
    },
    MoveDirectory {
        from: PathBuf,
        to: PathBuf,
    },
    #[serde(rename = "expand_7zip_archive")]
    Expand7zipArchive {
        path: PathBuf,
        destination: PathBuf,
        #[serde(default)]
        extract_dir: Option<String>,
        #[serde(default)]
        removal: bool,
    },
    ExpandZipArchive {
        path: PathBuf,
        destination: PathBuf,
        #[serde(default)]
        extract_dir: Option<String>,
        #[serde(default)]
        removal: bool,
    },
    ExpandMsiArchive {
        path: PathBuf,
        destination: PathBuf,
        #[serde(default)]
        extract_dir: Option<String>,
        #[serde(default)]
        removal: bool,
    },
    ExpandInnoArchive {
        path: PathBuf,
        destination: PathBuf,
        #[serde(default)]
        extract_dir: Option<String>,
        #[serde(default)]
        removal: bool,
    },
    ExpandDarkArchive {
        path: PathBuf,
        destination: PathBuf,
        #[serde(default)]
        removal: bool,
    },
    Process {
        executable: PathBuf,
        directory: PathBuf,
        arguments: Vec<String>,
        raw_arguments: Option<String>,
        environment: BTreeMap<String, String>,
        success_codes: Vec<i32>,
    },
    ReadUserEnvironment {
        name: String,
        #[serde(default)]
        global: bool,
    },
    SetUserEnvironment {
        name: String,
        value: String,
        global: bool,
    },
    StartMenuShortcut {
        target: String,
        name: String,
        arguments: Option<String>,
        icon: Option<String>,
        global: bool,
    },
    Shim {
        path: PathBuf,
        name: Option<String>,
        arguments: Option<String>,
        global: bool,
    },
    RemoveOwnedShim {
        root: PathBuf,
        #[serde(default)]
        app: Option<String>,
        name: String,
    },
    RemoveOwnedShortcuts {
        names: Vec<String>,
        global: bool,
    },
    UnlinkPersistData {
        persist: Option<crate::manifest::fields::Entries>,
        dir: PathBuf,
    },
    FindBucketDirectory {
        name: Option<String>,
        root: bool,
    },
}

/// Phase identity is supplied by Rust, never taken from an untrusted helper payload.
pub struct PowerShellHelperCall {
    pub phase: HookPhase,
    pub action: PowerShellHelperAction,
    pub cancel: CancellationToken,
}

#[derive(Debug, thiserror::Error)]
pub enum PowerShellHelperError {
    #[error("helper request rejected: {0}")]
    Rejected(String),
    #[error("helper process failed: {0}")]
    Process(#[source] Box<ProcessError>),
    #[error("helper I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("helper worker failed: {0}")]
    Worker(#[from] tokio::task::JoinError),
    #[error("directory helper failed: {0}")]
    State(#[source] Box<crate::install::StateError>),
    #[error("archive staging failed: {0}")]
    Staging(#[source] Box<crate::StagingError>),
}

/// Opaque native bytes are materialized privately by the session rather than JSON encoded.
pub enum PowerShellHelperResult {
    Process(ProcessOutput),
    Value(serde_json::Value),
}

pub type PowerShellHelperFuture =
    Pin<Box<dyn Future<Output = Result<PowerShellHelperResult, PowerShellHelperError>> + Send>>;
/// The boxed future permits distinct native execution lifecycles at this runtime boundary.
pub type PowerShellHelperHandler =
    Arc<dyn Fn(PowerShellHelperCall) -> PowerShellHelperFuture + Send + Sync>;

/// Execute explicitly configured processes with the caller's limits and cancellation token.
pub fn process_helper_handler(limits: ProcessLimits) -> PowerShellHelperHandler {
    Arc::new(move |call| {
        let cancel = call.cancel.clone();
        Box::pin(async move {
            match call.action {
                PowerShellHelperAction::EnsureDirectory { .. }
                | PowerShellHelperAction::MoveDirectory { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "directory helper requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::ReadUserEnvironment { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "user environment helper requires a lifecycle scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::SetUserEnvironment { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "user environment writes require a lifecycle scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::StartMenuShortcut { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "startmenu_shortcut requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::Shim { .. } => Err(PowerShellHelperError::Rejected(
                    "shim requires an installation scope".to_owned(),
                )),
                PowerShellHelperAction::RemoveOwnedShim { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "rm_shim requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::RemoveOwnedShortcuts { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "rm_startmenu_shortcuts requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::UnlinkPersistData { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "unlink_persist_data requires an uninstall lifecycle scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::FindBucketDirectory { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "Find-BucketDirectory requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::Expand7zipArchive { .. }
                | PowerShellHelperAction::ExpandZipArchive { .. }
                | PowerShellHelperAction::ExpandMsiArchive { .. }
                | PowerShellHelperAction::ExpandInnoArchive { .. }
                | PowerShellHelperAction::ExpandDarkArchive { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "archive helper requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::Process {
                    executable,
                    directory,
                    arguments,
                    raw_arguments,
                    environment,
                    success_codes,
                } => {
                    let mut command = ProcessCommand::new(executable, directory);
                    command.args = arguments.into_iter().map(Into::into).collect();
                    command.raw_args = raw_arguments.map(Into::into);
                    command.environment = environment
                        .into_iter()
                        .map(|(key, value)| (key.into(), value.into()))
                        .collect();
                    command.success_codes = success_codes;
                    let output = match run_process(&command, limits, &cancel).await {
                        Ok(output) => output,
                        Err(error) if matches!(error.failure, ProcessFailure::Exit { .. }) => {
                            *error.output
                        }
                        Err(error) => return Err(PowerShellHelperError::Process(Box::new(error))),
                    };
                    Ok(PowerShellHelperResult::Process(output))
                }
            }
        })
    })
}

/// Run native helpers while restricting directory creation to this package's owned roots.
pub fn lifecycle_helper_handler(
    limits: ProcessLimits,
    staging_limits: crate::StagingLimits,
    roots: Vec<(PathBuf, PathBuf)>,
    payload_root: PathBuf,
) -> PowerShellHelperHandler {
    lifecycle_helper_handler_with_environment(
        limits,
        staging_limits,
        roots,
        payload_root,
        None,
        None,
        None,
    )
}

/// Verified per-generation bucket snapshot served to hooks without reading a live checkout.
#[derive(Debug, Clone)]
pub(crate) struct RetainedBucketDirectory {
    pub bucket: String,
    pub checkout_root: PathBuf,
    pub manifest_dir: PathBuf,
    pub _keepalive: Option<Arc<tempfile::TempDir>>,
}

/// Dispatch lifecycle helpers against caller-selected environment and optional retained bucket assets.
pub(crate) fn lifecycle_helper_handler_with_environment(
    limits: ProcessLimits,
    staging_limits: crate::StagingLimits,
    roots: Vec<(PathBuf, PathBuf)>,
    payload_root: PathBuf,
    environment_target: Option<crate::EnvironmentTarget>,
    bucket_root: Option<PathBuf>,
    retained_bucket: Option<RetainedBucketDirectory>,
) -> PowerShellHelperHandler {
    let process_handler = process_helper_handler(limits);
    Arc::new(move |call| match call.action {
        PowerShellHelperAction::ReadUserEnvironment { name, .. } => {
            let environment = environment_target.clone();
            Box::pin(async move {
                let environment = environment.ok_or_else(|| {
                    PowerShellHelperError::Rejected(
                        "user environment helper requires an explicit target".to_owned(),
                    )
                })?;
                let value = tokio::task::spawn_blocking(move || environment.read_raw_text(&name))
                    .await?
                    .map_err(|error| PowerShellHelperError::State(Box::new(error)))?;
                Ok(PowerShellHelperResult::Value(value.map_or(
                    serde_json::Value::Null,
                    serde_json::Value::String,
                )))
            })
        }
        PowerShellHelperAction::SetUserEnvironment { .. } => Box::pin(async {
            Err(PowerShellHelperError::Rejected(
                "user environment writes must be queued by the PowerShell session".to_owned(),
            ))
        }),
        PowerShellHelperAction::StartMenuShortcut { .. } => Box::pin(async {
            Err(PowerShellHelperError::Rejected(
                "shortcuts must be queued by the PowerShell session".to_owned(),
            ))
        }),
        PowerShellHelperAction::Shim { .. } => Box::pin(async {
            Err(PowerShellHelperError::Rejected(
                "shims must be queued by the PowerShell session".to_owned(),
            ))
        }),
        PowerShellHelperAction::RemoveOwnedShim { .. } => Box::pin(async {
            Err(PowerShellHelperError::Rejected(
                "rm_shim must be validated by the PowerShell session".to_owned(),
            ))
        }),
        PowerShellHelperAction::RemoveOwnedShortcuts { .. } => Box::pin(async {
            Err(PowerShellHelperError::Rejected(
                "rm_startmenu_shortcuts must be validated by the PowerShell session".to_owned(),
            ))
        }),
        PowerShellHelperAction::UnlinkPersistData { .. } => Box::pin(async {
            Err(PowerShellHelperError::Rejected(
                "unlink_persist_data must be validated by the PowerShell session".to_owned(),
            ))
        }),
        PowerShellHelperAction::FindBucketDirectory { name, root } => {
            let bucket_root = bucket_root.clone();
            let retained_bucket = retained_bucket.clone();
            Box::pin(async move {
                let name = name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "main".to_owned());
                if let Some(retained) = retained_bucket
                    && name.eq_ignore_ascii_case(&retained.bucket)
                {
                    let selected = if root {
                        retained.checkout_root
                    } else {
                        retained.manifest_dir
                    };
                    return Ok(PowerShellHelperResult::Value(serde_json::Value::String(
                        dunce::simplified(&selected).to_string_lossy().into_owned(),
                    )));
                }
                let Some(bucket_root) = bucket_root else {
                    return Err(PowerShellHelperError::Rejected(
                        "Find-BucketDirectory requires an explicit bucket registry".to_owned(),
                    ));
                };
                let result = tokio::task::spawn_blocking(move || {
                    let store = crate::BucketStore::new(bucket_root);
                    let records = store.list()?;
                    let Some(record) = records
                        .iter()
                        .find(|record| record.name.eq_ignore_ascii_case(&name))
                    else {
                        return Ok(None);
                    };
                    let Ok(repository) =
                        store.repository_from_records(std::slice::from_ref(record))
                    else {
                        return Ok(None);
                    };
                    let Some(bucket) = repository.buckets().first() else {
                        return Ok(None);
                    };
                    Ok(Some(if root {
                        bucket.checkout_directory().to_owned()
                    } else {
                        bucket.directory().to_owned()
                    }))
                })
                .await?
                .map_err(|error: crate::BucketError| {
                    PowerShellHelperError::Rejected(format!(
                        "Find-BucketDirectory registry/checkout lookup failed: {error}"
                    ))
                })?;
                Ok(PowerShellHelperResult::Value(result.map_or(
                    serde_json::Value::Null,
                    |path| {
                        serde_json::Value::String(
                            dunce::simplified(&path).to_string_lossy().into_owned(),
                        )
                    },
                )))
            })
        }
        PowerShellHelperAction::EnsureDirectory { path } => {
            let roots = roots.clone();
            Box::pin(async move {
                let result = tokio::task::spawn_blocking(move || {
                    crate::install::ensure_hook_directory(&path, &roots)
                })
                .await?
                .map_err(|error| PowerShellHelperError::State(Box::new(error)))?;
                Ok(PowerShellHelperResult::Value(serde_json::Value::String(
                    dunce::simplified(&result).to_string_lossy().into_owned(),
                )))
            })
        }
        PowerShellHelperAction::MoveDirectory { from, to } => {
            let payload_root = payload_root.clone();
            let cancel = call.cancel;
            let phase = call.phase;
            Box::pin(async move {
                if !matches!(phase, HookPhase::PreInstall | HookPhase::Installer) {
                    return Err(PowerShellHelperError::Rejected(
                        "movedir is supported only during pre_install and installer hooks"
                            .to_owned(),
                    ));
                }
                tokio::task::spawn_blocking(move || {
                    crate::install::move_hook_directory(&from, &to, &payload_root, &cancel)
                })
                .await?
                .map_err(|error| map_hook_archive_error(error, "directory move was cancelled"))?;
                Ok(PowerShellHelperResult::Value(serde_json::Value::Null))
            })
        }
        action @ (PowerShellHelperAction::Expand7zipArchive { .. }
        | PowerShellHelperAction::ExpandZipArchive { .. }
        | PowerShellHelperAction::ExpandMsiArchive { .. }
        | PowerShellHelperAction::ExpandInnoArchive { .. }
        | PowerShellHelperAction::ExpandDarkArchive { .. }) => {
            let (path, destination, extract_dir, removal, format) = match action {
                PowerShellHelperAction::Expand7zipArchive {
                    path,
                    destination,
                    extract_dir,
                    removal,
                } => (
                    path,
                    destination,
                    extract_dir,
                    removal,
                    crate::staging::HookArchiveFormat::SevenZip,
                ),
                PowerShellHelperAction::ExpandZipArchive {
                    path,
                    destination,
                    extract_dir,
                    removal,
                } => (
                    path,
                    destination,
                    extract_dir,
                    removal,
                    crate::staging::HookArchiveFormat::Zip,
                ),
                PowerShellHelperAction::ExpandMsiArchive {
                    path,
                    destination,
                    extract_dir,
                    removal,
                } => (
                    path,
                    destination,
                    extract_dir,
                    removal,
                    crate::staging::HookArchiveFormat::Msi,
                ),
                PowerShellHelperAction::ExpandInnoArchive {
                    path,
                    destination,
                    extract_dir,
                    removal,
                } => (
                    path,
                    destination,
                    extract_dir,
                    removal,
                    crate::staging::HookArchiveFormat::Inno,
                ),
                PowerShellHelperAction::ExpandDarkArchive {
                    path,
                    destination,
                    removal,
                } => (
                    path,
                    destination,
                    None,
                    removal,
                    crate::staging::HookArchiveFormat::Burn,
                ),
                _ => unreachable!(),
            };
            let payload_root = payload_root.clone();
            let cancel = call.cancel;
            let phase = call.phase;
            Box::pin(async move {
                if !matches!(phase, HookPhase::PreInstall | HookPhase::Installer) {
                    return Err(PowerShellHelperError::Rejected(
                        "archive extraction is supported only during pre_install and installer hooks"
                            .to_owned(),
                    ));
                }
                tokio::task::spawn_blocking(move || {
                    crate::install::extract_hook_archive(
                        &path,
                        &destination,
                        &payload_root,
                        crate::install::HookArchiveOptions {
                            extract_dir: extract_dir.as_deref(),
                            removal,
                            format,
                        },
                        staging_limits,
                        &cancel,
                    )
                })
                .await?
                .map_err(|error| {
                    map_hook_archive_error(error, "archive extraction was cancelled")
                })?;
                Ok(PowerShellHelperResult::Value(serde_json::Value::Null))
            })
        }
        action @ PowerShellHelperAction::Process { .. } => process_handler(PowerShellHelperCall {
            phase: call.phase,
            action,
            cancel: call.cancel,
        }),
    })
}

/// Convert native hook archive and move failures while preserving cancellation context.
#[cfg(windows)]
fn map_hook_archive_error(
    error: crate::install::HookArchiveError,
    cancelled: &str,
) -> PowerShellHelperError {
    match error {
        crate::install::HookArchiveError::Cancelled => {
            PowerShellHelperError::Rejected(cancelled.to_owned())
        }
        crate::install::HookArchiveError::State(error) => {
            PowerShellHelperError::State(Box::new(error))
        }
        crate::install::HookArchiveError::Staging(error) => {
            PowerShellHelperError::Staging(Box::new(error))
        }
    }
}

#[cfg(all(test, windows))]
mod environment_tests {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    use super::*;

    #[tokio::test]
    async fn lifecycle_environment_reads_only_the_selected_key_and_preserves_raw_text() {
        let key_path = format!(
            r"Software\dokan\Tests\{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&key_path)
            .unwrap()
            .0;
        key.set_value("RAW", &r"%DOKAN_SHOULD_NOT_EXPAND%\bin")
            .unwrap();
        let other_path = format!(r"{key_path}\Other");
        let other = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&other_path)
            .unwrap()
            .0;
        other.set_value("RAW", &"wrong target").unwrap();

        let target = crate::EnvironmentTarget::at_key(key_path.clone()).unwrap();
        let handler = lifecycle_helper_handler_with_environment(
            ProcessLimits::default(),
            crate::StagingLimits::default(),
            Vec::new(),
            PathBuf::new(),
            Some(target),
            None,
            None,
        );
        let read = |name: &str| PowerShellHelperCall {
            phase: HookPhase::PreInstall,
            action: PowerShellHelperAction::ReadUserEnvironment {
                name: name.to_owned(),
                global: false,
            },
            cancel: CancellationToken::new(),
        };
        let raw = handler(read("RAW")).await.unwrap();
        assert!(matches!(
            raw,
            PowerShellHelperResult::Value(serde_json::Value::String(value))
                if value == r"%DOKAN_SHOULD_NOT_EXPAND%\bin"
        ));
        let missing = handler(read("MISSING")).await.unwrap();
        assert!(matches!(
            missing,
            PowerShellHelperResult::Value(serde_json::Value::Null)
        ));

        drop(other);
        drop(key);
        RegKey::predef(HKEY_CURRENT_USER)
            .delete_subkey_all(&key_path)
            .unwrap();
    }
}

#[cfg(test)]
mod bucket_directory_tests {
    use super::*;

    #[tokio::test]
    async fn finds_only_registered_modern_and_legacy_bucket_assets() {
        let temp = tempfile::tempdir().unwrap();
        let registry = temp.path().join("dokan");
        let modern = temp.path().join("modern");
        let legacy = temp.path().join("legacy");
        std::fs::create_dir_all(modern.join("bucket/tools")).unwrap();
        std::fs::create_dir_all(legacy.join("tools")).unwrap();
        let store = crate::BucketStore::new(&registry);
        store
            .add(
                "Main",
                crate::BucketSource::Local {
                    path: modern.clone(),
                },
            )
            .unwrap();
        store
            .add(
                "legacy",
                crate::BucketSource::Local {
                    path: legacy.clone(),
                },
            )
            .unwrap();
        let unavailable = temp.path().join("unavailable");
        std::fs::create_dir(&unavailable).unwrap();
        store
            .add(
                "gone",
                crate::BucketSource::Local {
                    path: unavailable.clone(),
                },
            )
            .unwrap();
        std::fs::remove_dir(&unavailable).unwrap();

        let handler = lifecycle_helper_handler_with_environment(
            ProcessLimits::default(),
            crate::StagingLimits::default(),
            Vec::new(),
            PathBuf::new(),
            None,
            Some(registry),
            None,
        );
        let request = |name: Option<&str>, root: bool| PowerShellHelperCall {
            phase: HookPhase::PreInstall,
            action: PowerShellHelperAction::FindBucketDirectory {
                name: name.map(str::to_owned),
                root,
            },
            cancel: CancellationToken::new(),
        };
        let modern_expected = dunce::simplified(&modern.canonicalize().unwrap()).to_owned();
        let legacy_expected = dunce::simplified(&legacy.canonicalize().unwrap()).to_owned();
        let resolved = handler(request(Some("mAIN"), false)).await.unwrap();
        assert!(matches!(
            resolved,
            PowerShellHelperResult::Value(serde_json::Value::String(path))
                if std::path::Path::new(&path) == modern_expected.join("bucket")
        ));
        let modern_root = handler(request(Some("main"), true)).await.unwrap();
        assert!(matches!(
            modern_root,
            PowerShellHelperResult::Value(serde_json::Value::String(path))
                if std::path::Path::new(&path) == modern_expected
        ));
        let legacy_path = handler(request(Some("legacy"), false)).await.unwrap();
        assert!(matches!(
            legacy_path,
            PowerShellHelperResult::Value(serde_json::Value::String(path))
                if std::path::Path::new(&path) == legacy_expected
        ));
        for name in [Some("missing"), Some("gone")] {
            assert!(matches!(
                handler(request(name, false)).await.unwrap(),
                PowerShellHelperResult::Value(serde_json::Value::Null)
            ));
        }
        assert!(matches!(
            handler(request(None, false)).await.unwrap(),
            PowerShellHelperResult::Value(serde_json::Value::String(path))
                if std::path::Path::new(&path) == modern_expected.join("bucket")
        ));
    }
}
