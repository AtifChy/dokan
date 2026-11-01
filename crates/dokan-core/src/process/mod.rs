//! Bounded Windows subprocess execution for future script and installer callers.
//! Requests carry explicit paths, arguments and environment. No recipes are read.

#[cfg(windows)]
mod windows;

#[cfg(any(windows, test))]
use std::collections::VecDeque;
use std::{ffi::OsString, io, path::PathBuf, process::ExitStatus, time::Duration};

use crate::CancellationToken;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const DEFAULT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_TAIL_BYTES: usize = 64 * 1024;
const MAX_TAIL_BYTES: usize = 1024 * 1024;

/// An explicit executable request. The child's environment starts empty.
#[derive(Debug)]
pub struct ProcessCommand {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    /// Literal Windows argument tail for explicitly selected legacy command-line handling.
    pub raw_args: Option<OsString>,
    /// Explicit successful native exit codes. Other exits retain their captured diagnostics.
    pub success_codes: Vec<i32>,
    pub directory: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
    pub hide_window: bool,
}

impl ProcessCommand {
    pub fn new(executable: PathBuf, directory: PathBuf) -> Self {
        Self {
            executable,
            args: Vec::new(),
            raw_args: None,
            success_codes: vec![0],
            directory,
            environment: Vec::new(),
            hide_window: true,
        }
    }
}

/// Limits cover one invocation and its combined stdout/stderr reads.
#[derive(Debug, Clone, Copy)]
pub struct ProcessLimits {
    pub timeout: Duration,
    pub cleanup_timeout: Duration,
    pub max_output_bytes: u64,
    pub tail_bytes: usize,
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            cleanup_timeout: DEFAULT_CLEANUP_TIMEOUT,
            max_output_bytes: DEFAULT_OUTPUT_BYTES,
            tail_bytes: DEFAULT_TAIL_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStream {
    Stdout,
    Stderr,
}

/// Raw bytes retained from the end of one stream, with an exact read count.
#[derive(Debug, Clone, Default)]
pub struct CapturedOutput {
    pub bytes_read: u64,
    pub tail: Vec<u8>,
}

impl CapturedOutput {
    pub fn truncated(&self) -> bool {
        self.bytes_read > self.tail.len() as u64
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProcessOutput {
    pub status: Option<ExitStatus>,
    pub stdout: CapturedOutput,
    pub stderr: CapturedOutput,
}

#[derive(Debug, thiserror::Error)]
pub enum ProcessFailure {
    #[error("invalid process request: {reason}")]
    Options { reason: &'static str },

    #[error("managed subprocess execution requires Windows")]
    UnsupportedPlatform,

    #[error("could not start process '{}': {source}", dunce::simplified(path).display())]
    Spawn {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("could not read process {stream:?}: {source}")]
    Read {
        stream: ProcessStream,
        #[source]
        source: io::Error,
    },

    #[error("could not wait for process: {0}")]
    Wait(#[source] io::Error),

    #[error("could not terminate process job: {0}")]
    Terminate(#[source] io::Error),

    #[error("process execution timed out")]
    Timeout,

    #[error("process cleanup timed out")]
    CleanupTimeout,

    #[error("process execution cancelled")]
    Cancelled,

    #[error("process output exceeded its {limit}-byte budget")]
    OutputLimit { limit: u64 },

    #[error("process exited with {status}")]
    Exit { status: ExitStatus },
}

/// Retains the primary failure, bounded output and any secondary cleanup failure.
#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub struct ProcessError {
    #[source]
    pub failure: ProcessFailure,
    pub output: Box<ProcessOutput>,
    pub cleanup_failures: Vec<ProcessFailure>,
}

impl ProcessError {
    fn new(failure: ProcessFailure, output: ProcessOutput) -> Self {
        Self {
            failure,
            output: Box::new(output),
            cleanup_failures: Vec::new(),
        }
    }
}

/// Run one explicitly configured child with closed stdin and managed descendants.
/// Call inside a caller-owned Tokio runtime. Cancellation must be signalled and
/// this future awaited for normal cleanup. Dropping it relies on kill-on-drop.
pub async fn run_process(
    command: &ProcessCommand,
    limits: ProcessLimits,
    cancel: &CancellationToken,
) -> Result<ProcessOutput, ProcessError> {
    validate(command, limits)
        .map_err(|error| ProcessError::new(error, ProcessOutput::default()))?;
    if cancel.is_cancelled() {
        return Err(ProcessError::new(
            ProcessFailure::Cancelled,
            ProcessOutput::default(),
        ));
    }
    #[cfg(windows)]
    {
        windows::run(command, limits, cancel).await
    }
    #[cfg(not(windows))]
    {
        Err(ProcessError::new(
            ProcessFailure::UnsupportedPlatform,
            ProcessOutput::default(),
        ))
    }
}

fn validate(command: &ProcessCommand, limits: ProcessLimits) -> Result<(), ProcessFailure> {
    let reason = if !command.executable.is_absolute() || !command.directory.is_absolute() {
        Some("executable and working directory must be absolute")
    } else if command.raw_args.is_some() && !command.args.is_empty() {
        Some("argument lists and literal argument tails cannot be combined")
    } else if command.success_codes.is_empty() || command.success_codes.len() > 256 {
        Some("provide between 1 and 256 accepted exit codes")
    } else if limits.timeout.is_zero() || limits.cleanup_timeout.is_zero() {
        Some("execution and cleanup timeouts must be positive")
    } else if limits.timeout > Duration::from_secs(24 * 60 * 60)
        || limits.cleanup_timeout > Duration::from_secs(60)
    {
        Some("execution timeout exceeds one day or cleanup timeout exceeds one minute")
    } else if limits.max_output_bytes == 0 || limits.tail_bytes > MAX_TAIL_BYTES {
        Some("output budget must be positive and each retained tail at most 1 MiB")
    } else if limits.tail_bytes as u64 > limits.max_output_bytes {
        Some("retained tail exceeds the total output budget")
    } else {
        None
    };
    reason.map_or(Ok(()), |reason| Err(ProcessFailure::Options { reason }))
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Tail {
    bytes_read: u64,
    bytes: VecDeque<u8>,
}

#[cfg(any(windows, test))]
impl Tail {
    fn push(&mut self, bytes: &[u8], limit: usize) {
        self.bytes_read = self.bytes_read.saturating_add(bytes.len() as u64);
        let keep = bytes.len().min(limit);
        let remove = (self.bytes.len() + keep).saturating_sub(limit);
        self.bytes.drain(..remove);
        self.bytes
            .extend(bytes[bytes.len() - keep..].iter().copied());
    }

    fn finish(self) -> CapturedOutput {
        CapturedOutput {
            bytes_read: self.bytes_read,
            tail: self.bytes.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tails_keep_exact_suffixes_and_counts_for_any_chunk_size() {
        for limit in [0, 1, 7, 32] {
            let mut tail = Tail::default();
            let mut all = Vec::new();
            for chunk in [b"abc".as_slice(), b"", b"0123456789", b"end"] {
                all.extend_from_slice(chunk);
                tail.push(chunk, limit);
            }
            let captured = tail.finish();
            assert_eq!(captured.bytes_read, all.len() as u64);
            assert_eq!(captured.tail, all[all.len().saturating_sub(limit)..]);
            assert_eq!(captured.truncated(), all.len() > limit);
        }
    }

    #[test]
    fn invalid_memory_and_timeout_limits_are_rejected_before_execution() {
        let command = ProcessCommand::new(
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
        );
        for limits in [
            ProcessLimits {
                timeout: Duration::ZERO,
                ..ProcessLimits::default()
            },
            ProcessLimits {
                cleanup_timeout: Duration::ZERO,
                ..ProcessLimits::default()
            },
            ProcessLimits {
                max_output_bytes: 0,
                ..ProcessLimits::default()
            },
            ProcessLimits {
                tail_bytes: MAX_TAIL_BYTES + 1,
                ..ProcessLimits::default()
            },
            ProcessLimits {
                max_output_bytes: 1,
                tail_bytes: 2,
                ..ProcessLimits::default()
            },
        ] {
            assert!(matches!(
                validate(&command, limits),
                Err(ProcessFailure::Options { .. })
            ));
        }
    }
}
