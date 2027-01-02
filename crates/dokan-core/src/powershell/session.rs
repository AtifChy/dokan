use std::{
    collections::BTreeMap, ffi::OsString, future::Future, io, os::windows::fs::MetadataExt,
    path::PathBuf, pin::Pin, sync::Arc, time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::NamedPipeServer,
    sync::mpsc,
    task::JoinHandle,
    time::{Instant, timeout},
};
use tracing::Instrument;

use super::{
    HookPhase, PowerShellError, PowerShellErrorRecord, PowerShellEvent, PowerShellEventKind,
    PowerShellEventStats, PowerShellExecutionPolicy, PowerShellScript, pipe, protocol,
    run_powershell,
};
use crate::{
    Architecture, CancellationToken, LoadedManifest, MAX_MANIFEST_BYTES, ProcessLimits,
    ProcessOutput, fs_checks::ordinal_eq as windows_ordinal_eq,
};

const WORKSPACE_PREFIX: &str = "dokan-powershell-";
const BOOTSTRAP_FILE: &str = "bootstrap.json";
const MANIFEST_FILE: &str = "manifest.json";
const PHASE_FILE: &str = "phase.json";
const ENVIRONMENT_FILE: &str = "environment.json";
const EFFECTIVE_FILE: &str = "effective.json";
const HELPER_FILE_PREFIX: &str = "helper";
const HELPER_STDOUT: &str = "stdout";
const HELPER_STDERR: &str = "stderr";
const MAX_HELPER_CALLS: u64 = 256;
const BRIDGE_FILE: &str = "bridge.ps1";
const COMPAT_FILE: &str = "compat.ps1";
const SNAPSHOT_LIMIT: u64 = MAX_MANIFEST_BYTES;
const REPARSE_POINT: u32 = 0x400;
const DEFAULT_EVENT_CAPACITY: usize = 32;
const MAX_EVENT_CAPACITY: usize = 1024;
const DEFAULT_EVENT_BYTES: u64 = 8 * 1024 * 1024;

/// Explicit Scoop context for one package operation. No configuration is read.
/// Paths describe the caller's lifecycle state rather than inferred version paths.
#[derive(Debug, Serialize, Deserialize)]
pub struct HookContext {
    pub app: String,
    pub architecture: Architecture,
    pub global: bool,
    pub cmd: HookOperation,
    pub dir: PathBuf,
    pub original_dir: PathBuf,
    pub persist_dir: PathBuf,
    pub app_dir: PathBuf,
    pub scoop_dir: PathBuf,
    pub global_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_file: PathBuf,
    pub config: Value,
    pub bucket: Option<String>,
    pub url: Option<String>,
    pub filenames: Vec<String>,
    pub install_info: Value,
    pub installed_versions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookOperation {
    Install,
    Update,
    Uninstall,
}

/// Native integration can change $dir and selected environment entries between hooks.
/// Entries absent from this patch retain any changes made by earlier hooks.
#[derive(Debug, Serialize, Deserialize)]
pub struct PhaseContext {
    pub dir: PathBuf,
    pub environment: BTreeMap<String, Option<String>>,
}

/// Process limits apply to the entire session, phase_timeout to each hook exchange.
#[derive(Debug)]
pub struct SessionOptions {
    /// Emit only compatibility-helper framing, independently of recipe output.
    pub show_hook_status: bool,
    pub engine: PathBuf,
    pub directory: PathBuf,
    pub workspace_parent: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
    pub execution_policy: PowerShellExecutionPolicy,
    pub process_limits: ProcessLimits,
    pub startup_timeout: Duration,
    pub phase_timeout: Duration,
    /// Bounded diagnostic queue. Full or closed receivers never stall control I/O.
    pub event_capacity: usize,
    /// Aggregate diagnostic frame bytes for the session, including frame headers.
    pub max_event_bytes: u64,
}

impl SessionOptions {
    pub fn new(engine: PathBuf, directory: PathBuf, workspace_parent: PathBuf) -> Self {
        Self {
            show_hook_status: true,
            engine,
            directory,
            workspace_parent,
            environment: Vec::new(),
            execution_policy: PowerShellExecutionPolicy::Inherit,
            process_limits: ProcessLimits::default(),
            startup_timeout: Duration::from_secs(30),
            phase_timeout: Duration::from_secs(15 * 60),
            event_capacity: DEFAULT_EVENT_CAPACITY,
            max_event_bytes: DEFAULT_EVENT_BYTES,
        }
    }
}

#[derive(Debug)]
pub struct PowerShellEngine {
    pub edition: String,
    pub version: String,
    pub pointer_bits: u32,
}

#[derive(Debug)]
pub struct HookResult {
    /// A validated snapshot. The original source document is never replaced.
    pub manifest: LoadedManifest,
    pub events: PowerShellEventStats,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionFailure {
    #[error("PowerShell helper failed: {0}")]
    Helper(#[source] Box<super::PowerShellHelperError>),
    #[error("invalid PowerShell session options: {0}")]
    Options(&'static str),
    #[error("PowerShell session I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("PowerShell session JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("PowerShell session randomness failed: {0}")]
    Random(#[from] getrandom::Error),
    #[error("invalid PowerShell control protocol: {0}")]
    Protocol(&'static str),
    #[error("PowerShell session timed out")]
    Timeout,
    #[error("PowerShell session cleanup timed out")]
    CleanupTimeout,
    #[error("PowerShell session cancelled")]
    Cancelled,
    #[error("PowerShell hook failed: {0}")]
    Script(#[source] Box<PowerShellErrorRecord>),
    #[error("PowerShell diagnostics exceeded the {limit}-byte budget")]
    EventLimit { limit: u64 },
    #[error("PowerShell worker exited before completing the request")]
    WorkerExited,
    #[error("PowerShell worker task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
    #[error("PowerShell session is closed or failed")]
    Closed,
    #[error("PowerShell snapshot exceeds 1 MiB")]
    SnapshotLimit,
    #[error("PowerShell snapshot must be an owned regular file")]
    SnapshotPath,
    #[error("invalid effective manifest: {0}")]
    Manifest(#[source] Box<crate::Error>),
}

/// Keeps the primary bridge failure and final bounded process diagnostics.
#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub struct PowerShellSessionError {
    #[source]
    pub failure: SessionFailure,
    pub output: Option<Box<ProcessOutput>>,
    pub worker_error: Option<Box<PowerShellError>>,
    pub cleanup_failure: Option<Box<SessionFailure>>,
    pub events: PowerShellEventStats,
}

impl From<SessionFailure> for PowerShellSessionError {
    fn from(failure: SessionFailure) -> Self {
        Self {
            failure,
            output: None,
            worker_error: None,
            cleanup_failure: None,
            events: PowerShellEventStats::default(),
        }
    }
}

impl From<protocol::FrameError> for SessionFailure {
    fn from(error: protocol::FrameError) -> Self {
        match error {
            protocol::FrameError::Io(error) => Self::Io(error),
            protocol::FrameError::Json(error) => Self::Json(error),
            protocol::FrameError::Length => Self::Protocol("invalid frame length"),
        }
    }
}

type WorkerResult = Result<ProcessOutput, PowerShellError>;

/// One persistent process, one package and one phase at a time.
/// Await shutdown or a failed run for cleanup. Drop cancels and aborts as fallback.
pub struct PowerShellSession {
    hook_observer: Option<crate::HookObserver>,
    hook_output_observer: Option<super::HookOutputObserver>,
    helper_handler: Option<super::PowerShellHelperHandler>,
    app_file_payloads: std::collections::BTreeMap<String, PathBuf>,
    wait_for_archive_cleanup: bool,
    helper_error: Option<super::PowerShellHelperError>,
    workspace: Arc<TempDir>,
    pipe: NamedPipeServer,
    worker: Option<JoinHandle<WorkerResult>>,
    cancel: CancellationToken,
    phase_timeout: Duration,
    cleanup_timeout: Duration,
    id: u64,
    name: String,
    engine: PowerShellEngine,
    closed: bool,
    exited: CancellationToken,
    event_sender: Option<mpsc::Sender<PowerShellEvent>>,
    event_receiver: Option<mpsc::Receiver<PowerShellEvent>>,
    event_stats: PowerShellEventStats,
    max_event_bytes: u64,
    hook_output_bytes: u64,
    hook_output_truncated: bool,
    is_global: bool,
    user_environment_writes: std::collections::BTreeMap<String, String>,
    allow_user_environment_writes: bool,
    start_menu_shortcuts: Vec<QueuedShortcut>,
    allow_start_menu_shortcuts: bool,
    shims: Vec<(PathBuf, String, Option<String>)>,
    allow_shims: bool,
    removable_shims: Option<(String, PathBuf, Vec<String>)>,
    removable_shortcuts: Option<Vec<String>>,
    removable_persist: Option<(PathBuf, Vec<(PathBuf, PathBuf)>)>,
}

#[derive(Debug, Clone)]
pub(crate) struct QueuedShortcut {
    pub target: String,
    pub name: String,
    pub arguments: Option<String>,
    pub icon: Option<String>,
}

struct CancelOnDrop(Option<CancellationToken>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = &self.0 {
            token.cancel();
        }
    }
}

impl PowerShellSession {
    pub async fn start(
        options: SessionOptions,
        context: HookContext,
        manifest: &LoadedManifest,
        cancel: &CancellationToken,
    ) -> Result<Self, PowerShellSessionError> {
        Self::start_with_shortcut_folder(options, context, manifest, cancel, None, false).await
    }

    pub(crate) async fn start_with_shortcut_folder(
        options: SessionOptions,
        context: HookContext,
        manifest: &LoadedManifest,
        cancel: &CancellationToken,
        shortcut_folder: Option<PathBuf>,
        lifecycle: bool,
    ) -> Result<Self, PowerShellSessionError> {
        validate_options(&options, &context, manifest).map_err(PowerShellSessionError::from)?;
        let deadline = Instant::now() + options.startup_timeout.min(Duration::from_secs(86400));
        let prepared = guarded(
            cancel,
            &CancellationToken::new(),
            deadline,
            prepare(&options, &context, manifest, shortcut_folder, lifecycle),
        )
        .await
        .map_err(PowerShellSessionError::from)?;
        if cancel.is_cancelled() {
            return Err(SessionFailure::Cancelled.into());
        }
        let (workspace, nonce, pipe) = prepared;
        let mut script = PowerShellScript::new(
            options.engine,
            dunce::simplified(&workspace.path().join(BRIDGE_FILE)).to_owned(),
            options.directory,
        );
        script.args.push(
            dunce::simplified(&workspace.path().join(BOOTSTRAP_FILE))
                .as_os_str()
                .to_owned(),
        );
        script.environment = options.environment;
        script.execution_policy = options.execution_policy;
        let worker_cancel = cancel.child_token();
        let task_cancel = worker_cancel.clone();
        let task_workspace = Arc::clone(&workspace);
        let limits = options.process_limits;
        let exited = CancellationToken::new();
        let task_exited = exited.clone();
        let worker = tokio::spawn(
            async move {
                let _workspace = task_workspace;
                let _exited = CancelOnDrop(Some(task_exited));
                run_powershell(script, limits, &task_cancel).await
            }
            .instrument(tracing::debug_span!(
                "powershell_worker",
                package = manifest.name()
            )),
        );
        let (event_sender, event_receiver) = mpsc::channel(options.event_capacity);
        let mut session = Self {
            hook_observer: None,
            hook_output_observer: None,
            helper_handler: None,
            app_file_payloads: std::collections::BTreeMap::new(),
            wait_for_archive_cleanup: false,
            helper_error: None,
            workspace,
            pipe,
            worker: Some(worker),
            cancel: worker_cancel,
            phase_timeout: options.phase_timeout,
            cleanup_timeout: limits.cleanup_timeout,
            id: 0,
            name: manifest.name().to_owned(),
            engine: PowerShellEngine {
                edition: String::new(),
                version: String::new(),
                pointer_bits: 0,
            },
            closed: false,
            exited,
            event_sender: Some(event_sender),
            event_receiver: Some(event_receiver),
            event_stats: PowerShellEventStats::default(),
            max_event_bytes: options.max_event_bytes,
            hook_output_bytes: 0,
            hook_output_truncated: false,
            is_global: context.global,
            user_environment_writes: std::collections::BTreeMap::new(),
            allow_user_environment_writes: false,
            start_menu_shortcuts: Vec::new(),
            allow_start_menu_shortcuts: false,
            shims: Vec::new(),
            allow_shims: false,
            removable_shims: None,
            removable_shortcuts: None,
            removable_persist: None,
        };
        let result = session.handshake(&nonce, deadline).await;
        match result {
            Ok(engine) => {
                tracing::debug!(
                    edition = engine.edition,
                    version = engine.version,
                    "PowerShell session ready"
                );
                session.engine = engine;
                Ok(session)
            }
            Err(error) => Err(session.fail(error).await),
        }
    }

    pub fn engine(&self) -> &PowerShellEngine {
        &self.engine
    }

    /// Observe actual selected hooks without parsing their console output.
    pub fn set_hook_observer(&mut self, observer: Option<crate::HookObserver>) {
        self.hook_observer = observer;
    }

    /// Observe text objects returned by a selected script invocation.
    pub fn set_hook_output_observer(&mut self, observer: Option<super::HookOutputObserver>) {
        self.hook_output_observer = observer;
    }

    /// Take the live diagnostic receiver once. Drain it concurrently with run to
    /// avoid metadata drops. PowerShell owns the ordinary console output.
    pub fn take_events(&mut self) -> Option<mpsc::Receiver<PowerShellEvent>> {
        self.event_receiver.take()
    }

    pub fn event_stats(&self) -> PowerShellEventStats {
        self.event_stats
    }

    /// Opt in to queued user-environment writes only when the caller has a real target.
    pub(crate) fn allow_user_environment_writes(&mut self, allow: bool) {
        self.allow_user_environment_writes = allow;
    }

    /// Transfer validated writes to the lifecycle owner for durable commit.
    pub(crate) fn take_user_environment_writes(
        &mut self,
    ) -> std::collections::BTreeMap<String, String> {
        std::mem::take(&mut self.user_environment_writes)
    }

    pub(crate) fn take_start_menu_shortcuts(&mut self) -> Vec<QueuedShortcut> {
        std::mem::take(&mut self.start_menu_shortcuts)
    }

    pub(crate) fn allow_start_menu_shortcuts(&mut self, allow: bool) {
        self.allow_start_menu_shortcuts = allow;
    }

    /// Enable shim request collection only for an explicitly selected lifecycle target.
    pub(crate) fn allow_shims(&mut self, allow: bool) {
        self.allow_shims = allow;
    }

    /// Scope rm_shim acknowledgments to this installed package and its native shim root.
    pub(crate) fn allow_owned_shim_removal(
        &mut self,
        app: String,
        root: PathBuf,
        names: Vec<String>,
    ) {
        self.removable_shims = Some((app, root, names));
    }

    /// Scope rm_startmenu_shortcuts acknowledgments to recorded package shortcuts.
    pub(crate) fn allow_owned_shortcut_removal(&mut self, names: Vec<String>) {
        self.removable_shortcuts = Some(names);
    }

    /// Scope persistence acknowledgments to the old physical payload and recorded mappings.
    pub(crate) fn allow_persist_unlink(
        &mut self,
        payload: PathBuf,
        mappings: Vec<(PathBuf, PathBuf)>,
    ) {
        self.removable_persist = Some((payload, mappings));
    }

    /// Transfer inert shim requests to the lifecycle owner.
    pub(crate) fn take_shims(&mut self) -> Vec<(PathBuf, String, Option<String>)> {
        std::mem::take(&mut self.shims)
    }

    /// Select the caller-owned runtime action dispatcher without introducing global policy.
    pub fn set_helper_handler(&mut self, handler: Option<super::PowerShellHelperHandler>) {
        self.helper_handler = handler;
        self.wait_for_archive_cleanup = false;
    }

    /// Mark the built-in lifecycle dispatcher whose archive worker writes to owned payload.
    pub(crate) fn set_lifecycle_helper_handler(
        &mut self,
        handler: Option<super::PowerShellHelperHandler>,
    ) {
        self.helper_handler = handler;
        self.wait_for_archive_cleanup = true;
    }

    /// Supply Rust-validated active payloads for read-only package file lookup.
    pub(crate) fn set_app_file_payloads(
        &mut self,
        payloads: std::collections::BTreeMap<String, PathBuf>,
    ) {
        self.app_file_payloads = payloads;
    }

    /// Run the selected manifest hook, including installer.script/uninstaller.script.
    /// This adapter does not execute installer.file or schedule lifecycle phases.
    pub async fn run(
        &mut self,
        phase: HookPhase,
        context: PhaseContext,
    ) -> Result<HookResult, PowerShellSessionError> {
        if self.closed {
            return Err(self.error(SessionFailure::Closed));
        }
        self.closed = true;
        let mut cancellation = CancelOnDrop(Some(self.cancel.clone()));
        let deadline = Instant::now() + self.phase_timeout;
        let result = self.run_inner(phase, context, deadline).await;
        cancellation.0 = None;
        match result {
            Ok(result) => {
                self.closed = false;
                Ok(result)
            }
            Err(error) => Err(self.fail(error).await),
        }
    }

    async fn run_inner(
        &mut self,
        phase: HookPhase,
        context: PhaseContext,
        deadline: Instant,
    ) -> Result<HookResult, SessionFailure> {
        validate_phase_context(&context, "phase paths and environment entries are invalid")?;
        guarded(&self.cancel, &self.exited, deadline, async {
            #[derive(Serialize)]
            struct RunPhaseContext<'a> {
                #[serde(flatten)]
                context: &'a PhaseContext,
                app_file_payloads: &'a std::collections::BTreeMap<String, PathBuf>,
            }
            let phase_value = RunPhaseContext {
                context: &context,
                app_file_payloads: &self.app_file_payloads,
            };
            write_json(self.workspace.path().join(PHASE_FILE), &phase_value).await?;
            match tokio::fs::remove_file(self.workspace.path().join(EFFECTIVE_FILE)).await {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
            Ok(())
        })
        .await?;
        self.id += 1;
        let request = protocol::Request::Run {
            id: self.id,
            phase: phase.as_str(),
            capture_output: self.hook_output_observer.is_some(),
        };
        tracing::info!(
            phase = phase.as_str(),
            request_id = self.id,
            "Running PowerShell hook"
        );
        match self.exchange(&request, deadline, Some(phase)).await? {
            protocol::Response::Complete { id } if id == self.id => (),
            protocol::Response::Failed { id, error } if id == self.id => {
                return Err(SessionFailure::Script(error));
            }
            _ => {
                return Err(SessionFailure::Protocol(
                    "unexpected phase response or request ID",
                ));
            }
        }
        if let Some(error) = self.helper_error.take() {
            return Err(SessionFailure::Helper(Box::new(error)));
        }
        let bytes = guarded(
            &self.cancel,
            &self.exited,
            deadline,
            read_snapshot(self.workspace.path().join(EFFECTIVE_FILE)),
        )
        .await?;
        let manifest = LoadedManifest::from_slice(&self.name, &bytes)
            .map_err(|error| SessionFailure::Manifest(Box::new(error)))?;
        Ok(HookResult {
            manifest,
            events: self.event_stats,
        })
    }

    /// Expand selected env_set values in the retained Scoop scope without writing the registry.
    pub async fn environment(
        &mut self,
        dir: PathBuf,
    ) -> Result<BTreeMap<String, String>, PowerShellSessionError> {
        if self.closed {
            return Err(self.error(SessionFailure::Closed));
        }
        self.closed = true;
        let mut cancellation = CancelOnDrop(Some(self.cancel.clone()));
        let deadline = Instant::now() + self.phase_timeout;
        let result = async {
            if !dir.is_absolute() {
                return Err(SessionFailure::Options(
                    "environment directory must be absolute",
                ));
            }
            write_json(
                self.workspace.path().join(PHASE_FILE),
                &PhaseContext {
                    dir,
                    environment: BTreeMap::new(),
                },
            )
            .await?;
            self.id += 1;
            match self
                .exchange(
                    &protocol::Request::Environment { id: self.id },
                    deadline,
                    None,
                )
                .await?
            {
                protocol::Response::Complete { id } if id == self.id => (),
                protocol::Response::Failed { error, .. } => {
                    return Err(SessionFailure::Script(error));
                }
                _ => return Err(SessionFailure::Protocol("unexpected environment response")),
            }
            let bytes = guarded(
                &self.cancel,
                &self.exited,
                deadline,
                read_snapshot(self.workspace.path().join(ENVIRONMENT_FILE)),
            )
            .await?;
            Ok(serde_json::from_slice(&bytes)?)
        }
        .await;
        cancellation.0 = None;
        match result {
            Ok(values) => {
                self.closed = false;
                Ok(values)
            }
            Err(error) => Err(self.fail(error).await),
        }
    }

    /// Expand notes in the retained recipe scope and capture their authored line breaks in stdout.
    pub async fn notes(
        &mut self,
        context: PhaseContext,
    ) -> Result<Option<String>, PowerShellSessionError> {
        if self.closed {
            return Err(self.error(SessionFailure::Closed));
        }
        self.closed = true;
        let mut cancellation = CancelOnDrop(Some(self.cancel.clone()));
        let deadline = Instant::now() + self.phase_timeout;
        let result = async {
            validate_phase_context(&context, "notes paths and environment entries are invalid")?;
            write_json(self.workspace.path().join(PHASE_FILE), &context).await?;
            self.id += 1;
            match self
                .exchange(&protocol::Request::Notes { id: self.id }, deadline, None)
                .await?
            {
                protocol::Response::Complete { id } if id == self.id => Ok(None),
                protocol::Response::Notes {
                    id,
                    text,
                    truncated,
                } if id == self.id => {
                    let mut text = text;
                    if truncated {
                        text.push_str("\nwarning: expanded notes were truncated");
                    }
                    Ok(Some(text))
                }
                protocol::Response::Failed { error, .. } => Err(SessionFailure::Script(error)),
                _ => Err(SessionFailure::Protocol("unexpected notes response")),
            }
        }
        .await;
        cancellation.0 = None;
        match result {
            Ok(notes) => {
                self.closed = false;
                Ok(notes)
            }
            Err(error) => Err(self.fail(error).await),
        }
    }

    /// Send shutdown and require both acknowledgment and a successful worker exit.
    pub async fn shutdown(mut self) -> Result<ProcessOutput, PowerShellSessionError> {
        if self.closed {
            return Err(self.error(SessionFailure::Closed));
        }
        self.id += 1;
        let deadline = Instant::now() + self.cleanup_timeout;
        let result = self
            .exchange(&protocol::Request::Shutdown { id: self.id }, deadline, None)
            .await;
        if !matches!(result, Ok(protocol::Response::Bye { id }) if id == self.id) {
            let error = result
                .err()
                .unwrap_or(SessionFailure::Protocol("unexpected shutdown response"));
            return Err(self.fail(error).await);
        }
        self.closed = true;
        let Some(mut worker) = self.worker.take() else {
            return Err(self.error(SessionFailure::Closed));
        };
        match timeout(
            deadline.saturating_duration_since(Instant::now()),
            &mut worker,
        )
        .await
        {
            Ok(Ok(Ok(output))) => Ok(output),
            Ok(Ok(Err(error))) => {
                let mut failure = self.error(SessionFailure::WorkerExited);
                failure.worker_error = Some(Box::new(error));
                Err(failure)
            }
            Ok(Err(error)) => Err(self.error(SessionFailure::Task(error))),
            Err(_) => {
                self.worker = Some(worker);
                Err(self.fail(SessionFailure::Timeout).await)
            }
        }
    }

    /// Explicitly terminate a session and await managed descendant cleanup.
    pub async fn cancel(mut self) -> PowerShellSessionError {
        self.fail(SessionFailure::Cancelled).await
    }

    async fn handshake(
        &mut self,
        nonce: &str,
        deadline: Instant,
    ) -> Result<PowerShellEngine, SessionFailure> {
        guarded(&self.cancel, &self.exited, deadline, async {
            self.pipe.connect().await.map_err(Into::into)
        })
        .await?;
        let response = guarded(&self.cancel, &self.exited, deadline, async {
            protocol::read(&mut self.pipe).await.map_err(Into::into)
        })
        .await?;
        accept_hello(response, nonce)
    }

    async fn exchange(
        &mut self,
        request: &protocol::Request<'_>,
        deadline: Instant,
        phase: Option<HookPhase>,
    ) -> Result<protocol::Response, SessionFailure> {
        guarded(&self.cancel, &self.exited, deadline, async {
            Ok(protocol::write(&mut self.pipe, request).await?)
        })
        .await?;
        let mut hook_running = false;
        let mut hook_finished = false;
        let mut helper_calls = 0;
        loop {
            let (response, bytes) = guarded(&self.cancel, &self.exited, deadline, async {
                Ok(protocol::read_counted::<protocol::Response>(&mut self.pipe).await?)
            })
            .await?;
            let (id, kind) = match response {
                protocol::Response::Helper {
                    id,
                    call_id,
                    action,
                } => {
                    let phase =
                        phase.ok_or(SessionFailure::Protocol("helper outside an active phase"))?;
                    if id != self.id
                        || call_id != helper_calls + 1
                        || helper_calls >= MAX_HELPER_CALLS
                    {
                        return Err(SessionFailure::Protocol(
                            "invalid helper sequence or request count",
                        ));
                    }
                    helper_calls = call_id;
                    let outcome = match *action {
                        super::PowerShellHelperAction::SetUserEnvironment {
                            name,
                            value,
                            global,
                        } => {
                            let result = self.queue_user_environment(phase, name, value, global);
                            result
                                .map(|()| super::PowerShellHelperResult::Value(Value::Null))
                                .map_err(super::PowerShellHelperError::Rejected)
                        }
                        super::PowerShellHelperAction::StartMenuShortcut {
                            target,
                            name,
                            arguments,
                            icon,
                            global,
                        } => {
                            let result = self.queue_start_menu_shortcut(
                                phase, target, name, arguments, icon, global,
                            );
                            result
                                .map(|()| super::PowerShellHelperResult::Value(Value::Null))
                                .map_err(super::PowerShellHelperError::Rejected)
                        }
                        super::PowerShellHelperAction::Shim {
                            path,
                            name,
                            arguments,
                            global,
                        } => self
                            .queue_shim(phase, path, name, arguments, global)
                            .map(|()| super::PowerShellHelperResult::Value(Value::Null))
                            .map_err(super::PowerShellHelperError::Rejected),
                        super::PowerShellHelperAction::RemoveOwnedShim { root, app, name } => self
                            .validate_owned_shim_removal(phase, &root, app.as_deref(), &name)
                            .map(|()| super::PowerShellHelperResult::Value(Value::Null))
                            .map_err(|error| {
                                super::PowerShellHelperError::Rejected(error.to_owned())
                            }),
                        super::PowerShellHelperAction::RemoveOwnedShortcuts { names, global } => {
                            validate_owned_shortcut_removal_request(
                                phase,
                                self.removable_shortcuts.as_deref(),
                                self.is_global,
                                global,
                                &names,
                            )
                            .map(|()| super::PowerShellHelperResult::Value(Value::Null))
                            .map_err(super::PowerShellHelperError::Rejected)
                        }
                        super::PowerShellHelperAction::UnlinkPersistData { persist, dir } => self
                            .validate_persist_unlink(phase, persist.as_ref(), &dir)
                            .map(|()| super::PowerShellHelperResult::Value(Value::Null))
                            .map_err(|error| {
                                super::PowerShellHelperError::Rejected(error.to_owned())
                            }),
                        super::PowerShellHelperAction::ReadUserEnvironment { name, global } => {
                            if let Err(reason) =
                                scope_mismatch(self.is_global, global, "Get-EnvVar")
                            {
                                Err(super::PowerShellHelperError::Rejected(reason))
                            } else if let Some(value) = self
                                .user_environment_writes
                                .get(&name.to_ascii_uppercase())
                                .cloned()
                            {
                                Ok(super::PowerShellHelperResult::Value(Value::String(value)))
                            } else {
                                self.dispatch_helper(
                                    phase,
                                    super::PowerShellHelperAction::ReadUserEnvironment {
                                        name,
                                        global,
                                    },
                                    deadline,
                                )
                                .await?
                            }
                        }
                        action => self.dispatch_helper(phase, action, deadline).await?,
                    };
                    let (value, error) = match outcome {
                        Ok(value) => (
                            guarded(
                                &self.cancel,
                                &self.exited,
                                deadline,
                                self.helper_value(call_id, value),
                            )
                            .await?,
                            None,
                        ),
                        Err(error) => {
                            let text = error.to_string().chars().take(4096).collect::<String>();
                            if self.helper_error.is_none() {
                                self.helper_error = Some(error);
                            }
                            (Value::Null, Some(text))
                        }
                    };
                    guarded(&self.cancel, &self.exited, deadline, async {
                        Ok(protocol::write(
                            &mut self.pipe,
                            &protocol::Request::HelperReply {
                                id,
                                call_id,
                                value,
                                error,
                            },
                        )
                        .await?)
                    })
                    .await?;
                    continue;
                }
                protocol::Response::Hook { id, running } => {
                    let phase = phase.ok_or(SessionFailure::Protocol(
                        "hook status outside an active hook",
                    ))?;
                    if id != self.id || running == hook_running || hook_finished {
                        return Err(SessionFailure::Protocol(
                            "invalid hook status sequence or request ID",
                        ));
                    }
                    hook_running = running;
                    hook_finished = !running;
                    if let Some(observer) = &self.hook_observer {
                        observer(phase, running);
                    }
                    continue;
                }
                protocol::Response::HookOutput {
                    id,
                    text,
                    truncated,
                } => {
                    let phase = phase.ok_or(SessionFailure::Protocol(
                        "hook output outside an active phase",
                    ))?;
                    if id != self.id {
                        return Err(SessionFailure::Protocol(
                            "hook output has an invalid request ID",
                        ));
                    }
                    if let Some(observer) = &self.hook_output_observer {
                        let bytes = text.len() as u64;
                        let remaining = self.max_event_bytes.saturating_sub(self.hook_output_bytes);
                        if bytes <= remaining {
                            self.hook_output_bytes += bytes;
                            observer(phase, &text, truncated);
                        } else {
                            self.hook_output_bytes = self.max_event_bytes;
                            if !self.hook_output_truncated {
                                self.hook_output_truncated = true;
                                observer(phase, "", true);
                            }
                        }
                    }
                    continue;
                }
                protocol::Response::Message {
                    id,
                    level,
                    text,
                    truncated,
                } => (
                    id,
                    PowerShellEventKind::Message {
                        level,
                        text,
                        truncated,
                    },
                ),
                protocol::Response::Error { id, error } => (
                    id,
                    PowerShellEventKind::Error {
                        record: error,
                        terminating: false,
                    },
                ),
                protocol::Response::Failed { id, error } => {
                    if id != self.id {
                        return Err(SessionFailure::Protocol("unexpected failure request ID"));
                    }
                    if let Some(phase) = phase {
                        self.record_event(
                            phase,
                            PowerShellEventKind::Error {
                                record: (*error).clone(),
                                terminating: true,
                            },
                            bytes,
                        );
                    }
                    if let Some(error) = self.helper_error.take() {
                        return Err(SessionFailure::Helper(Box::new(error)));
                    }
                    return Ok(protocol::Response::Failed { id, error });
                }
                response => return Ok(response),
            };
            if id != self.id {
                return Err(SessionFailure::Protocol("unexpected diagnostic request ID"));
            }
            let phase = phase.ok_or(SessionFailure::Protocol(
                "diagnostic outside an active hook",
            ))?;
            if !self.record_event(phase, kind, bytes) {
                return Err(SessionFailure::EventLimit {
                    limit: self.max_event_bytes,
                });
            }
        }
    }

    /// Cancel an active action at the phase deadline and await bounded native cleanup.
    async fn dispatch_helper(
        &self,
        phase: HookPhase,
        action: super::PowerShellHelperAction,
        deadline: Instant,
    ) -> Result<Result<super::PowerShellHelperResult, super::PowerShellHelperError>, SessionFailure>
    {
        let Some(handler) = &self.helper_handler else {
            return Ok(Err(super::PowerShellHelperError::Rejected(
                "no helper dispatcher was supplied".to_owned(),
            )));
        };
        let archive_action = self.wait_for_archive_cleanup
            && matches!(
                &action,
                super::PowerShellHelperAction::Expand7zipArchive { .. }
                    | super::PowerShellHelperAction::ExpandZipArchive { .. }
                    | super::PowerShellHelperAction::ExpandMsiArchive { .. }
                    | super::PowerShellHelperAction::ExpandInnoArchive { .. }
                    | super::PowerShellHelperAction::ExpandDarkArchive { .. }
                    | super::PowerShellHelperAction::MoveDirectory { .. }
            );
        let cancel = self.cancel.child_token();
        let cancel_on_drop = cancel.clone().drop_guard();
        let future = handler(super::PowerShellHelperCall {
            phase,
            action,
            cancel: cancel.clone(),
        });
        tokio::pin!(future);
        let failure = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => SessionFailure::Cancelled,
            _ = self.exited.cancelled() => SessionFailure::WorkerExited,
            _ = tokio::time::sleep_until(deadline) => SessionFailure::Timeout,
            outcome = &mut future => {
                cancel_on_drop.disarm();
                return Ok(outcome);
            }
        };
        cancel.cancel();
        let cleanup_timed_out =
            cleanup_helper(future.as_mut(), self.cleanup_timeout, archive_action).await;
        if cleanup_timed_out {
            tracing::warn!("Native helper cleanup exceeded the session deadline");
        }
        Err(failure)
    }

    /// Preserve native bytes in newly created private files rather than lossy control-frame strings.
    async fn helper_value(
        &self,
        call_id: u64,
        value: super::PowerShellHelperResult,
    ) -> Result<Value, SessionFailure> {
        match value {
            super::PowerShellHelperResult::Value(value) => Ok(value),
            super::PowerShellHelperResult::Process(output) => {
                let stdout = format!("{HELPER_FILE_PREFIX}-{}-{call_id}.{HELPER_STDOUT}", self.id);
                let stderr = format!("{HELPER_FILE_PREFIX}-{}-{call_id}.{HELPER_STDERR}", self.id);
                for (name, bytes) in [
                    (&stdout, &output.stdout.tail),
                    (&stderr, &output.stderr.tail),
                ] {
                    let mut file = tokio::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(self.workspace.path().join(name))
                        .await?;
                    file.write_all(bytes).await?;
                    file.flush().await?;
                    // Close the handle synchronously before PowerShell opens the file on Windows.
                    drop(file.into_std().await);
                }
                let code = output.status.and_then(|status| status.code()).ok_or(
                    SessionFailure::Protocol("helper process has no exit status"),
                )?;
                Ok(
                    serde_json::json!({"exit_code":code,"stdout_file":stdout,"stderr_file":stderr,"stdout_truncated":output.stdout.truncated(),"stderr_truncated":output.stderr.truncated()}),
                )
            }
        }
    }

    fn record_event(&mut self, phase: HookPhase, kind: PowerShellEventKind, bytes: usize) -> bool {
        self.event_stats.received_events = self.event_stats.received_events.saturating_add(1);
        self.event_stats.received_bytes =
            self.event_stats.received_bytes.saturating_add(bytes as u64);
        let within_budget = self.event_stats.received_bytes <= self.max_event_bytes;
        if !within_budget
            || self.event_sender.as_ref().is_none_or(|sender| {
                sender
                    .try_send(PowerShellEvent {
                        request_id: self.id,
                        phase,
                        kind,
                    })
                    .is_err()
            })
        {
            self.event_stats.dropped_events = self.event_stats.dropped_events.saturating_add(1);
        }
        within_budget
    }

    /// Validate a post-install write and retain it for lifecycle-owned publication.
    fn queue_user_environment(
        &mut self,
        phase: HookPhase,
        name: String,
        value: String,
        global: bool,
    ) -> Result<(), String> {
        if !self.allow_user_environment_writes {
            return Err(
                "user environment writes require an explicitly enabled lifecycle target".to_owned(),
            );
        }
        if phase != HookPhase::PostInstall {
            return Err("Set-EnvVar is only supported during post_install".to_owned());
        }
        scope_mismatch(self.is_global, global, "Set-EnvVar")?;
        if name.is_empty()
            || name.len() > 255
            || !name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_-".contains(character))
        {
            return Err("invalid environment variable name".to_owned());
        }
        if [
            "PATH",
            "PATHEXT",
            "PSModulePath",
            crate::DOKAN_PATH_ENV,
            crate::DOKAN_GLOBAL_PATH_ENV,
        ]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
        {
            return Err(
                "Set-EnvVar cannot change PATH, PATHEXT, PSModulePath, DOKAN_PATH, or DOKAN_GLOBAL_PATH"
                    .to_owned(),
            );
        }
        if value.is_empty() || value.len() > 32 * 1024 || value.contains('\0') {
            return Err("environment value must be non-empty and at most 32768 bytes".to_owned());
        }
        let name = name.to_ascii_uppercase();
        if self.user_environment_writes.len() >= 64
            && !self.user_environment_writes.contains_key(&name)
        {
            return Err("too many environment variables".to_owned());
        }
        self.user_environment_writes.insert(name, value);
        Ok(())
    }

    /// Keep shortcut requests inert until native lifecycle code can journal ownership.
    fn queue_start_menu_shortcut(
        &mut self,
        phase: HookPhase,
        target: String,
        name: String,
        arguments: Option<String>,
        icon: Option<String>,
        global: bool,
    ) -> Result<(), String> {
        queue_start_menu_shortcut(
            self.allow_start_menu_shortcuts,
            self.is_global,
            &mut self.start_menu_shortcuts,
            phase,
            QueuedShortcut {
                target,
                name,
                arguments,
                icon,
            },
            global,
        )
    }

    fn queue_shim(
        &mut self,
        phase: HookPhase,
        path: PathBuf,
        name: Option<String>,
        arguments: Option<String>,
        global: bool,
    ) -> Result<(), String> {
        queue_shim(
            self.allow_shims,
            self.is_global,
            &mut self.shims,
            phase,
            path,
            name,
            arguments,
            global,
        )
    }

    fn validate_owned_shim_removal(
        &self,
        phase: HookPhase,
        supplied_root: &std::path::Path,
        supplied_app: Option<&str>,
        name: &str,
    ) -> Result<(), &'static str> {
        validate_owned_shim_removal_request(
            phase,
            self.removable_shims.as_ref(),
            supplied_root,
            supplied_app,
            name,
        )
    }

    fn validate_persist_unlink(
        &self,
        phase: HookPhase,
        persist: Option<&crate::manifest::fields::Entries>,
        dir: &std::path::Path,
    ) -> Result<(), &'static str> {
        validate_persist_unlink_request(phase, self.removable_persist.as_ref(), persist, dir)
    }

    async fn fail(&mut self, failure: SessionFailure) -> PowerShellSessionError {
        self.closed = true;
        let exiting = matches!(
            &failure,
            SessionFailure::Script(_) | SessionFailure::WorkerExited
        ) || matches!(&failure, SessionFailure::Io(error) if matches!(error.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe));
        let mut error = self.error(failure);
        self.event_sender.take();
        if let Some(mut worker) = self.worker.take() {
            // A terminal frame or closed pipe can precede process reaping.
            // Await natural exit within the cleanup deadline to retain status.
            let completed = if exiting {
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => None,
                    result = timeout(self.cleanup_timeout, &mut worker) => result.ok(),
                }
            } else {
                None
            };
            self.cancel.cancel();
            let result = match completed {
                Some(result) => Ok(result),
                None => timeout(self.cleanup_timeout + Duration::from_secs(1), &mut worker).await,
            };
            match result {
                Ok(Ok(Ok(output))) => error.output = Some(Box::new(output)),
                Ok(Ok(Err(source))) => error.worker_error = Some(Box::new(source)),
                Ok(Err(source)) => {
                    error.cleanup_failure = Some(Box::new(SessionFailure::Task(source)))
                }
                Err(_) => {
                    error.cleanup_failure = Some(Box::new(SessionFailure::CleanupTimeout));
                    worker.abort();
                    let _ = worker.await;
                }
            }
        }
        error
    }

    fn error(&self, failure: SessionFailure) -> PowerShellSessionError {
        let mut error = PowerShellSessionError::from(failure);
        error.events = self.event_stats;
        error
    }
}

/// Reject helper requests whose requested scope differs from the active operation.
fn scope_mismatch(
    operation_global: bool,
    requested_global: bool,
    helper: &str,
) -> Result<(), String> {
    if requested_global == operation_global {
        return Ok(());
    }
    if requested_global {
        Err(format!(
            "{helper} -Global is not supported during a user installation"
        ))
    } else {
        Err(format!(
            "user-scope {helper} is not supported during a global installation"
        ))
    }
}

fn queue_start_menu_shortcut(
    enabled: bool,
    operation_global: bool,
    queued: &mut Vec<QueuedShortcut>,
    phase: HookPhase,
    request: QueuedShortcut,
    global: bool,
) -> Result<(), String> {
    if !enabled {
        return Err("shortcuts require an explicitly enabled lifecycle target".to_owned());
    }
    if phase != HookPhase::PostInstall {
        return Err("startmenu_shortcut is only supported during post_install".to_owned());
    }
    scope_mismatch(operation_global, global, "startmenu_shortcut")?;
    if request.target.is_empty() || request.name.is_empty() {
        return Err("shortcut target and name must be non-empty".to_owned());
    }
    if request.target.len() > 2048 || request.name.len() > 1024 {
        return Err("shortcut target or name is too long".to_owned());
    }
    if request
        .arguments
        .as_ref()
        .is_some_and(|value| value.len() > 16 * 1024)
        || request
            .icon
            .as_ref()
            .is_some_and(|value| value.len() > 2048)
    {
        return Err("shortcut arguments or icon path is too long".to_owned());
    }
    if queued.len() >= 64 {
        return Err("too many shortcuts".to_owned());
    }
    queued.push(request);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn queue_shim(
    enabled: bool,
    operation_global: bool,
    queued: &mut Vec<(PathBuf, String, Option<String>)>,
    phase: HookPhase,
    path: PathBuf,
    name: Option<String>,
    arguments: Option<String>,
    global: bool,
) -> Result<(), String> {
    if !enabled {
        return Err("shims require an explicitly enabled lifecycle target".to_owned());
    }
    if phase != HookPhase::PostInstall {
        return Err("shim is only supported during post_install".to_owned());
    }
    scope_mismatch(operation_global, global, "shim")?;
    let alias = name.unwrap_or_else(|| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_owned()
    });
    if path.as_os_str().is_empty() || alias.trim().is_empty() {
        return Err("shim path and name must be non-empty".to_owned());
    }
    if path.as_os_str().len() > 2048 || alias.len() > 1024 {
        return Err("shim path or name is too long".to_owned());
    }
    if arguments
        .as_ref()
        .is_some_and(|value| value.len() > 16 * 1024)
    {
        return Err("shim arguments are too long".to_owned());
    }
    if queued.len() >= 64 {
        return Err("too many shims".to_owned());
    }
    queued.push((path, alias, arguments));
    Ok(())
}

fn same_windows_absolute_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    fn valid(path: &std::path::Path) -> bool {
        path.is_absolute()
            && path.components().all(|component| {
                !matches!(
                    component,
                    std::path::Component::CurDir | std::path::Component::ParentDir
                )
            })
    }
    if !valid(left) || !valid(right) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
        let left: Vec<_> = left
            .as_os_str()
            .encode_wide()
            .map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c })
            .collect();
        let right: Vec<_> = right
            .as_os_str()
            .encode_wide()
            .map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c })
            .collect();
        // SAFETY: Both encoded paths remain alive for this bounded comparison.
        unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn validate_owned_shim_removal_request(
    phase: HookPhase,
    owner: Option<&(String, PathBuf, Vec<String>)>,
    supplied_root: &std::path::Path,
    supplied_app: Option<&str>,
    name: &str,
) -> Result<(), &'static str> {
    if !matches!(
        phase,
        HookPhase::PreUninstall | HookPhase::Uninstaller | HookPhase::PostUninstall
    ) {
        return Err("rm_shim is only supported during uninstall hooks");
    }
    let (owner, root, names) =
        owner.ok_or("rm_shim requires an explicitly scoped installed package")?;
    if !same_windows_absolute_path(supplied_root, root) {
        return Err("rm_shim root does not match the installed package shim root");
    }
    if supplied_app.is_some_and(|app| !app.is_empty() && !windows_ordinal_eq(app, owner)) {
        return Err("rm_shim app does not match the installed package owner");
    }
    if !names.iter().any(|owned| windows_ordinal_eq(owned, name)) {
        return Err("rm_shim alias is not owned by the installed package");
    }
    Ok(())
}

/// Acknowledge only owned shortcuts during uninstall hooks matching the operation scope.
fn validate_owned_shortcut_removal_request(
    phase: HookPhase,
    removable: Option<&[String]>,
    operation_global: bool,
    requested_global: bool,
    names: &[String],
) -> Result<(), String> {
    if !matches!(
        phase,
        HookPhase::PreUninstall | HookPhase::Uninstaller | HookPhase::PostUninstall
    ) {
        return Err("rm_startmenu_shortcuts is only supported during uninstall hooks".to_owned());
    }
    scope_mismatch(operation_global, requested_global, "rm_startmenu_shortcuts")?;
    if names.is_empty() {
        return Ok(());
    }
    let owned = removable
        .ok_or_else(|| "rm_startmenu_shortcuts requires an installed package scope".to_owned())?;
    for name in names {
        let normalized = normalize_shortcut_name(name);
        if normalized.is_empty()
            || !owned
                .iter()
                .any(|entry| windows_ordinal_eq(&normalize_shortcut_name(entry), &normalized))
        {
            return Err(
                "rm_startmenu_shortcuts requested a shortcut not owned by the installed package"
                    .to_owned(),
            );
        }
    }
    Ok(())
}

fn normalize_shortcut_name(name: &str) -> String {
    let normalized = name.replace('\\', "/");
    let trimmed = normalized.strip_prefix("./").unwrap_or(&normalized);
    if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".lnk") {
        trimmed[..trimmed.len() - 4].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Acknowledge only recorded mappings for this package's old physical payload.
fn validate_persist_unlink_request(
    phase: HookPhase,
    owner: Option<&(PathBuf, Vec<(PathBuf, PathBuf)>)>,
    persist: Option<&crate::manifest::fields::Entries>,
    dir: &std::path::Path,
) -> Result<(), &'static str> {
    if !matches!(
        phase,
        HookPhase::PreUninstall | HookPhase::Uninstaller | HookPhase::PostUninstall
    ) {
        return Err("unlink_persist_data is only supported during uninstall hooks");
    }
    let Some((payload, mappings)) = owner else {
        return Err("unlink_persist_data requires an explicitly scoped installed package");
    };
    if !same_windows_absolute_path(dir, payload) {
        return Err("unlink_persist_data dir does not match the old package payload");
    }
    let Some(entries) = persist else {
        return Ok(());
    };
    for (index, entry) in entries.entries().enumerate() {
        if index == crate::install::PERSIST_MAPPING_LIMIT {
            return Err("unlink_persist_data has too many mappings");
        }
        if entry.is_empty() || entry.len() > 2 || entry.iter().any(|value| value.is_empty()) {
            return Err("unlink_persist_data contains an invalid mapping");
        }
        let target = entry.get(1).map_or(entry[0].as_str(), String::as_str);
        let Ok((source, target)) = crate::install::validate_hook_persist_pair(&entry[0], target)
        else {
            return Err("unlink_persist_data contains an invalid mapping");
        };
        if !mappings.iter().any(|(owned_source, owned_target)| {
            windows_ordinal_eq(&source.to_string_lossy(), &owned_source.to_string_lossy())
                && windows_ordinal_eq(&target.to_string_lossy(), &owned_target.to_string_lossy())
        }) {
            return Err("unlink_persist_data mapping is not owned by the installed package");
        }
    }
    Ok(())
}

/// Keep generic helpers bounded, but reap lifecycle archive work before rollback.
async fn cleanup_helper<F: Future>(
    mut future: Pin<&mut F>,
    duration: Duration,
    wait_for_completion: bool,
) -> bool {
    let timed_out = timeout(duration, future.as_mut()).await.is_err();
    if timed_out && wait_for_completion {
        let _ = future.await;
    }
    timed_out
}

#[cfg(test)]
mod cleanup_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    #[test]
    fn persist_unlink_acknowledgment_is_owner_and_phase_scoped() {
        let payload = PathBuf::from(r"C:\root\apps\app\generation\payload");
        let mappings = vec![(PathBuf::from("config"), PathBuf::from("saved"))];
        let entries =
            crate::manifest::fields::Entries::Many(vec![crate::manifest::fields::Entry::Named(
                vec!["config".into(), "saved".into()],
            )]);
        assert!(
            validate_persist_unlink_request(
                HookPhase::PreUninstall,
                Some(&(payload.clone(), mappings.clone())),
                Some(&entries),
                &payload
            )
            .is_ok()
        );
        assert!(
            validate_persist_unlink_request(
                HookPhase::PostInstall,
                Some(&(payload.clone(), mappings.clone())),
                Some(&entries),
                &payload
            )
            .is_err()
        );
        assert!(
            validate_persist_unlink_request(
                HookPhase::PreUninstall,
                Some(&(payload.clone(), mappings.clone())),
                Some(&entries),
                &payload.join("foreign")
            )
            .is_err()
        );
        let foreign = crate::manifest::fields::Entries::One("foreign".into());
        assert!(
            validate_persist_unlink_request(
                HookPhase::PreUninstall,
                Some(&(payload.clone(), mappings)),
                Some(&foreign),
                &payload
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn lifecycle_archive_cleanup_can_exceed_deadline_but_generic_cleanup_stays_bounded() {
        let finished = Arc::new(AtomicBool::new(false));
        let observed = finished.clone();
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let mut archive = std::pin::pin!(async move {
            worker_cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            observed.store(true, Ordering::SeqCst);
        });
        cancel.cancel();
        let started = Instant::now();
        assert!(cleanup_helper(archive.as_mut(), Duration::from_millis(1), true).await);
        assert!(started.elapsed() >= Duration::from_millis(30));
        assert!(finished.load(Ordering::SeqCst));

        let mut generic = std::pin::pin!(std::future::pending::<()>());
        assert!(cleanup_helper(generic.as_mut(), Duration::from_millis(1), false).await);
    }
}

fn accept_hello(
    response: protocol::Response,
    nonce: &str,
) -> Result<PowerShellEngine, SessionFailure> {
    if let protocol::Response::Hello {
        protocol,
        nonce: actual,
        edition,
        version,
        pointer_bits,
    } = response
    {
        let mut parts = version.split('.');
        let major = parts.next().and_then(|part| part.parse::<u32>().ok());
        let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
        let supported = matches!(
            (edition.as_str(), major, minor),
            ("Desktop", Some(5), Some(1..)) | ("Core", Some(7..), Some(_))
        );
        if protocol == protocol::PROTOCOL_VERSION
            && actual == nonce
            && supported
            && matches!(pointer_bits, 32 | 64)
        {
            return Ok(PowerShellEngine {
                edition,
                version,
                pointer_bits,
            });
        }
    }
    Err(SessionFailure::Protocol("invalid startup handshake"))
}

async fn guarded<T>(
    cancel: &CancellationToken,
    exited: &CancellationToken,
    deadline: Instant,
    operation: impl Future<Output = Result<T, SessionFailure>>,
) -> Result<T, SessionFailure> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SessionFailure::Cancelled),
        _ = tokio::time::sleep_until(deadline) => Err(SessionFailure::Timeout),
        result = operation => result,
        _ = exited.cancelled() => Err(SessionFailure::WorkerExited),
    }
}

impl Drop for PowerShellSession {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(worker) = &self.worker {
            worker.abort();
        }
    }
}

async fn prepare(
    options: &SessionOptions,
    context: &HookContext,
    manifest: &LoadedManifest,
    shortcut_folder: Option<PathBuf>,
    lifecycle: bool,
) -> Result<(Arc<TempDir>, String, NamedPipeServer), SessionFailure> {
    let parent = options.workspace_parent.clone();
    let workspace = Arc::new(
        tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(WORKSPACE_PREFIX)
                .tempdir_in(parent)
        })
        .await??,
    );
    let mut random = [0_u8; 32];
    getrandom::fill(&mut random)?;
    let nonce = hex::encode(random);
    getrandom::fill(&mut random)?;
    let pipe_name = format!("dokan-{}", hex::encode(random));
    let pipe = pipe::create(&pipe_name)?;
    let bootstrap = serde_json::json!({ "pipe": pipe_name, "nonce": nonce, "context": context, "show_hook_status": options.show_hook_status, "shortcut_folder": shortcut_folder, "lifecycle": lifecycle });
    write_json(workspace.path().join(BOOTSTRAP_FILE), &bootstrap).await?;
    write_json(workspace.path().join(MANIFEST_FILE), manifest.document()).await?;
    for (name, bytes) in [
        (
            BRIDGE_FILE,
            include_bytes!(concat!(env!("OUT_DIR"), "/bridge.ps1")).as_slice(),
        ),
        (
            COMPAT_FILE,
            include_bytes!(concat!(env!("OUT_DIR"), "/compat.ps1")).as_slice(),
        ),
    ] {
        tokio::fs::write(workspace.path().join(name), bytes).await?;
    }
    Ok((workspace, nonce, pipe))
}

/// Reject relative phase directories and invalid environment keys or NUL values.
fn validate_phase_context(
    context: &PhaseContext,
    message: &'static str,
) -> Result<(), SessionFailure> {
    if !context.dir.is_absolute()
        || context.environment.iter().any(|(key, value)| {
            key.is_empty()
                || key.contains(['=', '\0'])
                || value.as_ref().is_some_and(|value| value.contains('\0'))
        })
    {
        return Err(SessionFailure::Options(message));
    }
    Ok(())
}

fn validate_options(
    options: &SessionOptions,
    context: &HookContext,
    manifest: &LoadedManifest,
) -> Result<(), SessionFailure> {
    if context.app != manifest.name()
        || !(1..=MAX_EVENT_CAPACITY).contains(&options.event_capacity)
        || options.max_event_bytes == 0
        || !(context.config.is_object() || context.config.is_null())
        || [options.startup_timeout, options.phase_timeout]
            .iter()
            .any(|limit| limit.is_zero() || *limit > Duration::from_secs(86400))
        || [
            &options.engine,
            &options.directory,
            &options.workspace_parent,
            &context.dir,
            &context.original_dir,
            &context.persist_dir,
            &context.app_dir,
            &context.scoop_dir,
            &context.global_dir,
            &context.cache_dir,
            &context.config_file,
        ]
        .iter()
        .any(|path| !path.is_absolute())
    {
        return Err(SessionFailure::Options(
            "context identity, paths, configuration or timeouts are invalid",
        ));
    }
    Ok(())
}

async fn write_json(path: PathBuf, value: &impl Serialize) -> Result<(), SessionFailure> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 > SNAPSHOT_LIMIT {
        return Err(SessionFailure::SnapshotLimit);
    }
    tokio::fs::write(path, bytes).await?;
    Ok(())
}

async fn read_snapshot(path: PathBuf) -> Result<Vec<u8>, SessionFailure> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
        },
    };
    let (file, metadata, links) = tokio::task::spawn_blocking(move || -> io::Result<_> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        let metadata = file.metadata()?;
        let mut information = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns a live handle for the entire call, and information
        // is writable storage of the exact type required by the Windows API.
        unsafe {
            GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information)?;
        }
        Ok((file, metadata, information.nNumberOfLinks))
    })
    .await??;
    if !metadata.is_file() || metadata.file_attributes() & REPARSE_POINT != 0 || links != 1 {
        return Err(SessionFailure::SnapshotPath);
    }
    if metadata.len() > SNAPSHOT_LIMIT {
        return Err(SessionFailure::SnapshotLimit);
    }
    let file = tokio::fs::File::from_std(file);
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(SNAPSHOT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > SNAPSHOT_LIMIT {
        return Err(SessionFailure::SnapshotLimit);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use std::path::Path;

    use super::*;

    fn hello(
        protocol: u32,
        nonce: &str,
        edition: &str,
        version: &str,
        pointer_bits: u32,
    ) -> protocol::Response {
        protocol::Response::Hello {
            protocol,
            nonce: nonce.into(),
            edition: edition.into(),
            version: version.into(),
            pointer_bits,
        }
    }

    #[test]
    fn handshake_requires_the_session_nonce_protocol_and_supported_engine_profile() {
        for response in [
            hello(1, "nonce", "Desktop", "5.1.123.456", 64),
            hello(1, "nonce", "Core", "7.6.0", 32),
        ] {
            assert!(accept_hello(response, "nonce").is_ok());
        }
        for response in [
            hello(2, "nonce", "Core", "7.0", 64),
            hello(1, "other", "Core", "7.0", 64),
            hello(1, "nonce", "Other", "7.0", 64),
            hello(1, "nonce", "Desktop", "5.0", 64),
            hello(1, "nonce", "Core", "6.0", 64),
            hello(1, "nonce", "Core", "invalid", 64),
            hello(1, "nonce", "Core", "7.0", 128),
            protocol::Response::Complete { id: 0 },
        ] {
            assert!(matches!(
                accept_hello(response, "nonce"),
                Err(SessionFailure::Protocol(_))
            ));
        }
    }

    #[test]
    fn start_menu_shortcuts_are_bounded_post_install_user_scope_requests() {
        let mut queued = Vec::new();
        assert!(
            queue_start_menu_shortcut(
                true,
                false,
                &mut queued,
                HookPhase::PostInstall,
                QueuedShortcut {
                    target: "$dir\\app.exe".into(),
                    name: "App".into(),
                    arguments: Some("--literal \"a b\"".into()),
                    icon: None,
                },
                false,
            )
            .is_ok()
        );
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].target, "$dir\\app.exe");
        assert_eq!(queued[0].arguments.as_deref(), Some("--literal \"a b\""));
        assert_eq!(
            queue_start_menu_shortcut(
                true,
                false,
                &mut queued,
                HookPhase::PostInstall,
                QueuedShortcut {
                    target: "x.exe".into(),
                    name: "Global".into(),
                    arguments: None,
                    icon: None,
                },
                true,
            ),
            Err(
                "startmenu_shortcut -Global is not supported during a user installation".to_owned()
            )
        );
        assert_eq!(
            queue_start_menu_shortcut(
                true,
                true,
                &mut queued,
                HookPhase::PostInstall,
                QueuedShortcut {
                    target: "x.exe".into(),
                    name: "UserInGlobal".into(),
                    arguments: None,
                    icon: None,
                },
                false,
            ),
            Err(
                "user-scope startmenu_shortcut is not supported during a global installation"
                    .to_owned()
            )
        );
        assert!(
            queue_start_menu_shortcut(
                true,
                true,
                &mut queued,
                HookPhase::PostInstall,
                QueuedShortcut {
                    target: "$dir\\app.exe".into(),
                    name: "GlobalOk".into(),
                    arguments: None,
                    icon: None,
                },
                true,
            )
            .is_ok()
        );
        assert!(
            queue_start_menu_shortcut(
                true,
                false,
                &mut queued,
                HookPhase::PreInstall,
                QueuedShortcut {
                    target: "x.exe".into(),
                    name: "WrongPhase".into(),
                    arguments: None,
                    icon: None,
                },
                false,
            )
            .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn owned_shim_removal_is_scoped_to_phase_root_owner_and_recorded_alias() {
        let context = (
            "owner".to_owned(),
            PathBuf::from(r"C:\Users\test\dokan\shims"),
            vec!["tool".to_owned()],
        );
        let accepted = validate_owned_shim_removal_request(
            HookPhase::PreUninstall,
            Some(&context),
            Path::new(r"c:/Users/test/dokan/shims"),
            Some("OWNER"),
            "TOOL",
        );
        assert!(accepted.is_ok());
        assert!(
            validate_owned_shim_removal_request(
                HookPhase::PostInstall,
                Some(&context),
                Path::new(r"C:\Users\test\dokan\shims"),
                None,
                "tool",
            )
            .is_err()
        );
        assert!(
            validate_owned_shim_removal_request(
                HookPhase::Uninstaller,
                Some(&context),
                Path::new(r"C:\Users\test\dokan\foreign"),
                None,
                "tool",
            )
            .is_err()
        );
        assert!(
            validate_owned_shim_removal_request(
                HookPhase::PostUninstall,
                Some(&context),
                Path::new(r"C:\Users\test\dokan\shims"),
                Some("other"),
                "tool",
            )
            .is_err()
        );
        assert!(
            validate_owned_shim_removal_request(
                HookPhase::PostUninstall,
                Some(&context),
                Path::new(r"C:\Users\test\dokan\shims"),
                None,
                "foreign",
            )
            .is_err()
        );
        assert!(
            validate_owned_shim_removal_request(
                HookPhase::PostUninstall,
                Some(&context),
                Path::new(r"C:\Users\test\dokan\shims\..\foreign"),
                None,
                "tool",
            )
            .is_err()
        );
    }

    #[test]
    fn owned_shortcut_removal_validates_phase_scope_and_normalized_names() {
        let owned = vec!["App".to_owned(), "Sub/Tool".to_owned()];
        assert!(
            validate_owned_shortcut_removal_request(
                HookPhase::PreUninstall,
                Some(&owned),
                false,
                false,
                &["app.LNK".to_owned(), "./sub\\tool".to_owned()],
            )
            .is_ok()
        );
        assert!(
            validate_owned_shortcut_removal_request(
                HookPhase::PostUninstall,
                Some(&owned),
                false,
                false,
                &[],
            )
            .is_ok()
        );
        assert!(
            validate_owned_shortcut_removal_request(
                HookPhase::PostInstall,
                Some(&owned),
                false,
                false,
                &["App".to_owned()],
            )
            .is_err()
        );
        assert!(
            validate_owned_shortcut_removal_request(
                HookPhase::PreUninstall,
                Some(&owned),
                false,
                true,
                &["App".to_owned()],
            )
            .is_err()
        );
        assert!(
            validate_owned_shortcut_removal_request(
                HookPhase::PreUninstall,
                Some(&owned),
                false,
                false,
                &["Foreign".to_owned()],
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn snapshots_reject_hard_links_directories_and_oversized_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(EFFECTIVE_FILE);
        tokio::fs::write(&path, b"{\"version\":\"1\"}")
            .await
            .unwrap();
        assert_eq!(
            read_snapshot(path.clone()).await.unwrap(),
            br#"{"version":"1"}"#
        );
        let link = root.path().join("link.json");
        std::fs::hard_link(&path, &link).unwrap();
        assert!(matches!(
            read_snapshot(path.clone()).await,
            Err(SessionFailure::SnapshotPath)
        ));
        std::fs::remove_file(link).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_len(SNAPSHOT_LIMIT + 1).unwrap();
        assert!(matches!(
            read_snapshot(path).await,
            Err(SessionFailure::SnapshotLimit)
        ));
        assert!(read_snapshot(root.path().to_owned()).await.is_err());
    }
}
