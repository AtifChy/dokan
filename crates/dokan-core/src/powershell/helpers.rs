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
