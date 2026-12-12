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
    Process {
        executable: PathBuf,
        directory: PathBuf,
        arguments: Vec<String>,
        raw_arguments: Option<String>,
        environment: BTreeMap<String, String>,
        success_codes: Vec<i32>,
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
                PowerShellHelperAction::EnsureDirectory { .. } => {
                    Err(PowerShellHelperError::Rejected(
                        "directory helper requires an installation scope".to_owned(),
                    ))
                }
                PowerShellHelperAction::Expand7zipArchive { .. }
                | PowerShellHelperAction::ExpandZipArchive { .. }
                | PowerShellHelperAction::ExpandMsiArchive { .. }
                | PowerShellHelperAction::ExpandInnoArchive { .. } => {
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
    let process_handler = process_helper_handler(limits);
    Arc::new(move |call| match call.action {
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
        action @ (PowerShellHelperAction::Expand7zipArchive { .. }
        | PowerShellHelperAction::ExpandZipArchive { .. }
        | PowerShellHelperAction::ExpandMsiArchive { .. }
        | PowerShellHelperAction::ExpandInnoArchive { .. }) => {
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
                .map_err(|error| match error {
                    crate::install::HookArchiveError::Cancelled => PowerShellHelperError::Rejected(
                        "archive extraction was cancelled".to_owned(),
                    ),
                    crate::install::HookArchiveError::State(error) => {
                        PowerShellHelperError::State(Box::new(error))
                    }
                    crate::install::HookArchiveError::Staging(error) => {
                        PowerShellHelperError::Staging(Box::new(error))
                    }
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
