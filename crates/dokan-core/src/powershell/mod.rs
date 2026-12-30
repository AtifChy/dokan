//! Explicit PowerShell file invocation through the managed subprocess runner.
//! File invocation and an explicitly configured Scoop hook session.

mod events;
mod helpers;
#[cfg(windows)]
mod pipe;
#[cfg(any(windows, test))]
mod protocol;
#[cfg(windows)]
mod session;

use std::{ffi::OsString, path::PathBuf};

pub use events::{
    HookObserver, HookOutputObserver, HookPhase, PowerShellErrorRecord, PowerShellEvent,
    PowerShellEventKind, PowerShellEventStats, PowerShellMessageLevel, PowerShellPosition,
};
pub(crate) use helpers::RetainedBucketDirectory;
#[cfg(windows)]
pub(crate) use helpers::lifecycle_helper_handler_with_environment;
pub use helpers::{
    PowerShellHelperAction, PowerShellHelperCall, PowerShellHelperError, PowerShellHelperFuture,
    PowerShellHelperHandler, PowerShellHelperResult, lifecycle_helper_handler,
    process_helper_handler,
};
#[cfg(windows)]
pub(crate) use session::QueuedShortcut;
#[cfg(windows)]
pub use session::{
    HookContext, HookOperation, HookResult, PhaseContext, PowerShellEngine, PowerShellSession,
    PowerShellSessionError, SessionFailure, SessionOptions,
};

use crate::{
    CancellationToken, ProcessCommand, ProcessError, ProcessLimits, ProcessOutput, run_process,
};

const ENGINE_ARGUMENTS: [&str; 3] = ["-NoLogo", "-NoProfile", "-NonInteractive"];

/// Applies only to the child process. Machine and user policy are never changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PowerShellExecutionPolicy {
    #[default]
    Inherit,
    Bypass,
}

/// A caller-owned .ps1 file and an explicitly selected PowerShell executable.
/// The caller supplies the environment and keeps script contents stable.
#[derive(Debug)]
pub struct PowerShellScript {
    pub engine: PathBuf,
    pub script: PathBuf,
    pub args: Vec<OsString>,
    pub directory: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
    pub execution_policy: PowerShellExecutionPolicy,
    pub hide_window: bool,
}

impl PowerShellScript {
    pub fn new(engine: PathBuf, script: PathBuf, directory: PathBuf) -> Self {
        Self {
            engine,
            script,
            args: Vec::new(),
            directory,
            environment: Vec::new(),
            execution_policy: PowerShellExecutionPolicy::Inherit,
            hide_window: true,
        }
    }

    fn into_command(self) -> Result<ProcessCommand, PowerShellError> {
        if !self.script.is_absolute()
            || !self
                .script
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("ps1"))
        {
            return Err(PowerShellError::ScriptPath { path: self.script });
        }

        let mut command = ProcessCommand::new(self.engine, self.directory);
        command.environment = self.environment;
        command.hide_window = self.hide_window;
        command.args.extend(ENGINE_ARGUMENTS.map(OsString::from));
        if self.execution_policy == PowerShellExecutionPolicy::Bypass {
            command
                .args
                .extend(["-ExecutionPolicy".into(), "Bypass".into()]);
        }
        command.args.push("-File".into());
        command.args.push(self.script.into_os_string());
        command.args.extend(self.args);
        Ok(command)
    }
}

/// Explicitly discover a PowerShell executable without calling this implicitly from sessions.
/// Prefers `pwsh.exe` over `powershell.exe` when `requested` is omitted, never falling back on explicit requests.
pub fn select_powershell_executable(
    requested: Option<&std::path::Path>,
    search_path: Option<&std::ffi::OsStr>,
) -> Result<Option<PathBuf>, std::io::Error> {
    let find = |name: &std::ffi::OsStr| {
        search_path.and_then(|path| {
            std::env::split_paths(path)
                .map(|directory| directory.join(name))
                .find(|candidate| candidate.is_absolute() && candidate.is_file())
        })
    };
    let Some(requested) = requested else {
        return Ok(["pwsh.exe", "powershell.exe"]
            .into_iter()
            .find_map(|name| find(std::ffi::OsStr::new(name))));
    };
    let selected = if requested.file_name() == Some(requested.as_os_str()) {
        find(requested.as_os_str()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "executable was not found on PATH",
            )
        })?
    } else {
        requested.to_owned()
    };
    let selected = std::fs::canonicalize(&selected)?;
    if !std::fs::metadata(&selected)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "expected an executable file",
        ));
    }
    Ok(Some(selected))
}

#[derive(Debug, thiserror::Error)]
pub enum PowerShellError {
    #[error("PowerShell script must be an absolute .ps1 path: '{}'", dunce::simplified(path).display())]
    ScriptPath { path: PathBuf },
    #[error(transparent)]
    Process(#[from] ProcessError),
}

/// Launch the selected powershell.exe or pwsh.exe with a literal file path.
/// Arguments are passed after -File without constructing a shell command string.
/// Requires a caller-owned Tokio runtime and explicit cancellation/awaited cleanup.
pub async fn run_powershell(
    script: PowerShellScript,
    limits: ProcessLimits,
    cancel: &CancellationToken,
) -> Result<ProcessOutput, PowerShellError> {
    let command = script.into_command()?;
    Ok(run_process(&command, limits, cancel).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_options_precede_literal_script_and_arguments() {
        let root = std::env::current_dir().unwrap();
        let file = root.join("file with spaces.ps1");
        for policy in [
            PowerShellExecutionPolicy::Inherit,
            PowerShellExecutionPolicy::Bypass,
        ] {
            let mut script =
                PowerShellScript::new(root.join("powershell.exe"), file.clone(), root.clone());
            script.execution_policy = policy;
            script.args = ["literal $value", "$(throw 'data')", "-NoProfile", ""]
                .map(Into::into)
                .into();
            let command = script.into_command().unwrap();
            let mut expected: Vec<OsString> = ENGINE_ARGUMENTS.map(Into::into).into();
            if policy == PowerShellExecutionPolicy::Bypass {
                expected.extend(["-ExecutionPolicy".into(), "Bypass".into()]);
            }
            expected.extend(["-File".into(), file.clone().into_os_string()]);
            expected
                .extend(["literal $value", "$(throw 'data')", "-NoProfile", ""].map(Into::into));
            assert_eq!(command.args, expected);
            assert!(command.environment.is_empty());
        }
    }

    #[tokio::test]
    async fn invalid_script_paths_fail_before_starting_any_executable() {
        let root = std::env::current_dir().unwrap();
        for path in [
            PathBuf::from("relative.ps1"),
            root.join("script.txt"),
            PathBuf::from("-"),
        ] {
            let script =
                PowerShellScript::new(std::env::current_exe().unwrap(), path, root.clone());
            assert!(matches!(
                run_powershell(script, ProcessLimits::default(), &CancellationToken::new()).await,
                Err(PowerShellError::ScriptPath { .. }),
            ));
        }
    }

    /// Engine preference is independent of PATH directory order and uses only absolute search entries.
    #[test]
    fn defaults_prefer_pwsh_and_explicit_selection_never_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(first.join("powershell.exe"), b"fixture").unwrap();
        std::fs::write(second.join("pwsh.exe"), b"fixture").unwrap();
        let search = std::env::join_paths([first.clone(), second.clone()]).unwrap();
        assert_eq!(
            select_powershell_executable(None, Some(&search)).unwrap(),
            Some(second.join("pwsh.exe"))
        );
        assert_eq!(
            select_powershell_executable(
                Some(std::path::Path::new("powershell.exe")),
                Some(&search)
            )
            .unwrap(),
            Some(std::fs::canonicalize(first.join("powershell.exe")).unwrap())
        );
        assert!(
            select_powershell_executable(Some(&root.path().join("missing.exe")), Some(&search))
                .is_err()
        );
        assert!(select_powershell_executable(Some(&first), Some(&search)).is_err());
        assert!(select_powershell_executable(None, None).unwrap().is_none());
        assert!(
            select_powershell_executable(None, Some(std::ffi::OsStr::new("relative")))
                .unwrap()
                .is_none()
        );
    }
}
