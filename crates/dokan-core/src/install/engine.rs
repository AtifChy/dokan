use std::path::PathBuf;

use tracing::Instrument;

use super::{InstallStore, InstalledPackage, StateError};
use crate::{
    Architecture, ArtifactCache, CacheError, CacheKey, CacheLookup, CacheMode, CacheOptions,
    CacheReference, CachedArtifact, CancellationToken, DownloadError, DownloadOptions,
    DownloadRequest, DownloadSetupError, DownloadedArtifact, Downloader, InstallPlan,
    LoadedManifest, RequiredCapability, StagingError, StagingLimits, VerificationPolicy,
};

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub scope: super::InstallScope,
    pub architecture: Architecture,
    pub independent: bool,
    pub verification: VerificationPolicy,
    pub cache: CacheMode,
    pub downloads: DownloadOptions,
    pub staging: StagingLimits,
    pub max_packages: usize,
    /// Absolute path to the standalone launcher, required for native bin entries.
    /// Also publishes top-level commands found in relative env_add_path directories.
    pub shim_launcher: Option<PathBuf>,
    pub powershell: Option<PathBuf>,
    /// Optional bucket registry root used by Find-BucketDirectory instead of the install root.
    pub bucket_root: Option<PathBuf>,
    pub environment_target: Option<super::EnvironmentTarget>,
    /// Route Dokan-managed PATH entries through `DOKAN_PATH` or `DOKAN_GLOBAL_PATH`.
    pub use_dokan_path: bool,
    pub integrations: super::IntegrationTargets,
    pub environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub execution_policy: crate::PowerShellExecutionPolicy,
    pub process_limits: crate::ProcessLimits,
    pub powershell_config: serde_json::Value,
    /// Preserve helper console framing unless the caller supplies its own presentation.
    pub show_hook_status: bool,
}
impl InstallOptions {
    /// Start with explicit integration defaults and no implicitly selected engine or environment.
    pub fn new(architecture: Architecture) -> Self {
        Self {
            scope: super::InstallScope::User,
            architecture,
            independent: false,
            verification: VerificationPolicy::Check,
            cache: CacheMode::Use,
            downloads: DownloadOptions::default(),
            staging: StagingLimits::default(),
            max_packages: 64,
            shim_launcher: None,
            powershell: None,
            bucket_root: None,
            environment_target: None,
            use_dokan_path: true,
            integrations: super::IntegrationTargets::default(),
            environment: Vec::new(),
            execution_policy: crate::PowerShellExecutionPolicy::Inherit,
            process_limits: crate::ProcessLimits::default(),
            powershell_config: serde_json::json!({}),
            show_hook_status: true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("manifest failed: {0}")]
    Manifest(#[source] Box<crate::Error>),
    #[error(transparent)]
    State(#[from] StateError),
    #[error("unsupported portable recipe: {reason}")]
    Unsupported { reason: &'static str },
    #[error("unsupported features: {}", fields.join(", "))]
    UnsupportedFeatures { fields: Vec<String> },
    #[error("duplicate installation name '{name}' in this batch")]
    Duplicate { name: String },
    #[error("duplicate uninstall target '{name}'")]
    DuplicateUninstall { name: String },
    #[error("{0}")]
    UninstallInventory(#[source] std::sync::Arc<StateError>),
    #[error("invalid install options: {reason}")]
    Options { reason: &'static str },
    #[error("download setup failed: {0}")]
    DownloadSetup(#[from] DownloadSetupError),
    #[error("artifact {artifact} failed: {source}")]
    Download {
        artifact: usize,
        #[source]
        source: DownloadError,
    },
    #[error("staging failed: {0}")]
    Stage(#[source] Box<StagingError>),
    #[error("blocking installation worker failed: {0}")]
    Worker(#[from] tokio::task::JoinError),
    #[cfg(windows)]
    #[error("{0}")]
    PowerShell(#[source] Box<crate::PowerShellSessionError>),
    #[error("operation cancelled")]
    Cancelled,
    #[error("installation input state is inconsistent: {0}")]
    InputState(&'static str),
    #[error("blocked by '{package}'")]
    Blocked { package: String },
    #[error("installed dependency '{name}' has a different source or architecture")]
    DependencyMismatch { name: String },
    #[error("version comparison failed for '{name}': {source}")]
    Version {
        name: String,
        #[source]
        source: crate::VersionError,
    },
    #[error("cannot downgrade '{name}' from {installed} to {candidate}")]
    Downgrade {
        name: String,
        installed: String,
        candidate: String,
    },
    #[error("{source}")]
    LifecycleOutput {
        #[source]
        source: Box<InstallError>,
        output: Box<crate::ProcessOutput>,
    },
}

#[derive(Debug)]
pub struct PackageInstallResult {
    pub manifest: PathBuf,
    pub result: Result<InstalledPackage, InstallError>,
}

impl InstallError {
    /// Identify cancellation even when it is wrapped with transfer or lifecycle context.
    pub fn is_cancelled(&self) -> bool {
        match self {
            Self::Cancelled => true,
            Self::Download { source, .. } => matches!(source, DownloadError::Cancelled),
            Self::LifecycleOutput { source, .. } => source.is_cancelled(),
            #[cfg(windows)]
            Self::PowerShell(error) => {
                matches!(&error.failure, crate::SessionFailure::Cancelled)
            }
            _ => false,
        }
    }

    /// Preserve bounded recipe output alongside both script errors and later native failures.
    pub fn output(&self) -> Option<&crate::ProcessOutput> {
        match self {
            Self::LifecycleOutput { output, .. } => Some(output),
            #[cfg(windows)]
            Self::PowerShell(error) => {
                error
                    .output
                    .as_deref()
                    .or_else(|| match error.worker_error.as_deref() {
                        Some(crate::PowerShellError::Process(error)) => Some(error.output.as_ref()),
                        _ => None,
                    })
            }
            _ => None,
        }
    }
    /// Short failure phrases for progress rows without manifest paths or details.
    pub fn progress_reason(&self) -> Option<&'static str> {
        match self {
            Self::LifecycleOutput { source, .. } => source.progress_reason(),
            Self::Cancelled => Some("cancelled"),
            Self::Download { source, .. } => Some(source.progress_reason()),
            Self::DownloadSetup(_) => Some("setup error"),
            Self::Blocked { .. } => Some("blocked"),
            _ => None,
        }
    }
}

/// A captured manifest and its source context, supplied by the resolver.
#[derive(Debug)]
pub struct InstallRecipe {
    pub path: PathBuf,
    pub manifest: LoadedManifest,
    pub bucket: Option<String>,
}

pub struct PortableInstaller {
    pub(super) options: InstallOptions,
    downloader: Downloader,
    phase_observer: Option<crate::InstallPhaseObserver>,
    package_observer: Option<crate::InstallPackageObserver>,
}

struct Pending {
    architecture: Architecture,
    bucket: Option<String>,
    revision: Option<String>,
    loaded: LoadedManifest,
    source: PathBuf,
    inputs: Vec<Option<Input>>,
    failure: Option<InstallError>,
    notices: Vec<String>,
}

// Keep the owner with each artifact until the stage consumes its file handle.
// A cache hit already owns an open reader. A download owns temporary-path cleanup.
enum Input {
    Cached(CachedArtifact),
    Downloaded(DownloadedArtifact),
    Owned(crate::owned_artifact::OwnedArtifact),
}

pub(super) enum Source {
    File(PathBuf),
    Loaded(PathBuf, Box<LoadedManifest>, Option<String>, Option<String>),
    Unavailable(PathBuf),
}

impl Source {
    fn path(&self) -> &PathBuf {
        match self {
            Self::File(path) | Self::Loaded(path, _, _, _) | Self::Unavailable(path) => path,
        }
    }
    fn load(self) -> Result<(LoadedManifest, Option<String>, Option<String>), crate::Error> {
        match self {
            Self::File(path) => LoadedManifest::from_path(&path).map(|loaded| (loaded, None, None)),
            Self::Loaded(_, manifest, bucket, revision) => Ok((*manifest, bucket, revision)),
            Self::Unavailable(_) => unreachable!("graph placeholders have a prior outcome"),
        }
    }
}

/// Identify unsupported fields from the selected architecture without evaluating recipe data.
fn unsupported_fields(plan: &InstallPlan<'_>, dependencies: bool) -> Vec<String> {
    let mut fields: Vec<_> = [("depends", !dependencies && !plan.dependencies.is_empty())]
        .into_iter()
        .filter(|(_, required)| *required)
        .map(|(field, _)| field.to_owned())
        .collect();
    fields.extend(plan.unknown_fields.iter().cloned());
    fields
}

/// Reject required operations that this executor cannot perform before starting transfers.
pub(super) fn supported(
    loaded: &LoadedManifest,
    plan: &InstallPlan<'_>,
    dependencies: bool,
) -> Result<(), InstallError> {
    if !crate::package::valid_component(loaded.name()) {
        return Err(StateError::Name {
            name: loaded.name().to_owned(),
        }
        .into());
    }
    let fields = unsupported_fields(plan, dependencies);
    if !fields.is_empty() {
        return Err(InstallError::UnsupportedFeatures { fields });
    }
    if plan.required_capabilities.iter().any(|capability| {
        !matches!(
            capability,
            RequiredCapability::Shims
                | RequiredCapability::Persistence
                | RequiredCapability::Environment
                | RequiredCapability::Shortcuts
                | RequiredCapability::PowerShellModule
                | RequiredCapability::InstallHooks
                | RequiredCapability::UninstallHooks
                | RequiredCapability::Installer
                | RequiredCapability::Uninstaller
                | RequiredCapability::InnoSetupExtraction
        )
    }) {
        return Err(InstallError::Unsupported {
            reason: "recipe requires unsupported installation behavior",
        });
    }
    Ok(())
}

impl PortableInstaller {
    /// Construct inside a caller-owned Tokio runtime. no runtime is selected.
    pub fn new(options: InstallOptions) -> Result<Self, InstallError> {
        if options.scope == super::InstallScope::Global && options.environment_target.is_none() {
            return Err(InstallError::Options {
                reason: "an explicit environment target is required for global installations",
            });
        }
        if options.max_packages == 0
            || options.max_packages > crate::staging::DEFAULT_MAX_ARTIFACTS
            || options.staging.max_output_nodes > crate::staging::DEFAULT_MAX_OUTPUT_NODES
            || options.staging.max_path_depth > crate::staging::DEFAULT_MAX_PATH_DEPTH
            || options.staging.max_path_bytes > crate::staging::DEFAULT_MAX_PATH_BYTES
            || options.staging.max_artifacts > crate::staging::DEFAULT_MAX_ARTIFACTS
        {
            return Err(InstallError::Options {
                reason: "portable v1 supports at most 64 packages/artifacts, 200,000 nodes and 32 path levels",
            });
        }
        let mut downloader = Downloader::new(options.downloads.clone())?;
        downloader.owned_inputs = true;
        Ok(Self {
            options,
            downloader,
            phase_observer: None,
            package_observer: None,
        })
    }

    /// Forward optional download snapshots without bringing rendering into the core.
    pub fn set_download_observer(&mut self, observer: Option<crate::DownloadObserver>) {
        self.downloader.set_observer(observer);
    }

    /// Forward real batch boundaries without emitting user interface text from the core.
    pub fn set_phase_observer(&mut self, observer: Option<crate::InstallPhaseObserver>) {
        self.phase_observer = observer;
    }

    /// Forward optional per-package outcome rows without rendering text in the core.
    pub fn set_package_observer(&mut self, observer: Option<crate::InstallPackageObserver>) {
        self.package_observer = observer;
    }

    /// Send borrowed package events synchronously without blocking engine progress.
    fn notify_package(&self, event: crate::InstallPackageEvent<'_>) {
        if let Some(observer) = &self.package_observer {
            observer(event);
        }
    }

    /// Keep phase reporting optional and independent of diagnostic filters.
    fn notify_phase(&self, phase: crate::InstallPhase) {
        if let Some(observer) = &self.phase_observer {
            observer(phase);
        }
    }

    /// Remove selected dependents first while sharing one validated dependency inventory.
    pub async fn uninstall_many(
        &self,
        root: &InstallStore,
        packages: &[String],
        purge: bool,
        cancel: &CancellationToken,
    ) -> Result<super::UninstallBatchReport, InstallError> {
        super::uninstall::run(
            self.options.clone(),
            self.package_observer.clone(),
            root,
            packages,
            purge,
            cancel,
        )
        .await
    }

    /// Execute removal hooks on a bounded awaited worker, then journal native removal and purge.
    pub async fn uninstall(
        &self,
        root: &InstallStore,
        package: &str,
        purge: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<crate::ProcessOutput>, InstallError> {
        let root = root.clone();
        let package = package.to_owned();
        let mut options = self.options.clone();
        let cancel = cancel.clone();
        let span = tracing::info_span!("package_uninstall", package = %package);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let observer = self.package_observer.clone();
        tokio::task::spawn_blocking(move || {
            let _subscriber = tracing::dispatcher::set_default(&dispatch);
            let _span = span.enter();
            if let Some(observer) = &observer {
                observer(crate::InstallPackageEvent::Removing { name: &package });
            }
            let result = tokio::runtime::Handle::current().block_on(super::lifecycle::uninstall(
                &root,
                &package,
                purge,
                &mut options,
                &cancel,
                observer.as_ref(),
            ));
            if let Some(observer) = &observer {
                observer(crate::InstallPackageEvent::RemovalReport {
                    name: &package,
                    result: &result,
                });
                match &result {
                    Ok(_) => observer(crate::InstallPackageEvent::Removed { name: &package }),
                    Err(error) => observer(crate::InstallPackageEvent::Failed {
                        name: &package,
                        reason: error.progress_reason(),
                    }),
                }
            }
            result
        })
        .await?
    }
    /// Preflight all roots, collect every transfer outcome, then stage/activate
    /// independent successful packages in input order on one blocking worker.
    /// An artifact failure blocks only its package. No dependency execution yet.
    pub async fn install(
        &mut self,
        root: &InstallStore,
        manifests: Vec<PathBuf>,
        cancel: &CancellationToken,
    ) -> Result<Vec<PackageInstallResult>, InstallError> {
        let span = tracing::info_span!("install_batch", packages = manifests.len());
        self.install_sources(
            root,
            manifests.into_iter().map(Source::File).collect(),
            cancel,
        )
        .instrument(span)
        .await
    }

    /// Install already resolved recipes without reopening bucket files. Source
    /// paths identify captured input. manifests move into the blocking worker.
    pub async fn install_loaded(
        &mut self,
        root: &InstallStore,
        manifests: Vec<(PathBuf, LoadedManifest)>,
        cancel: &CancellationToken,
    ) -> Result<Vec<PackageInstallResult>, InstallError> {
        let span = tracing::info_span!("install_batch", packages = manifests.len());
        self.install_sources(
            root,
            manifests
                .into_iter()
                .map(|(path, manifest)| Source::Loaded(path, Box::new(manifest), None, None))
                .collect(),
            cancel,
        )
        .instrument(span)
        .await
    }

    /// Install captured recipes with explicit bucket context for Scoop hook variables.
    pub async fn install_recipes(
        &mut self,
        root: &InstallStore,
        recipes: Vec<InstallRecipe>,
        cancel: &CancellationToken,
    ) -> Result<Vec<PackageInstallResult>, InstallError> {
        let span = tracing::info_span!("install_batch", packages = recipes.len());
        self.install_sources(
            root,
            recipes
                .into_iter()
                .map(|r| Source::Loaded(r.path, Box::new(r.manifest), r.bucket, None))
                .collect(),
            cancel,
        )
        .instrument(span)
        .await
    }

    /// Preflight recipes, settle transfers and commit each independently supported package.
    async fn install_sources(
        &mut self,
        root: &InstallStore,
        manifests: Vec<Source>,
        cancel: &CancellationToken,
    ) -> Result<Vec<PackageInstallResult>, InstallError> {
        self.run_sources(root, manifests, cancel, None)
            .await
            .map(|(results, _)| results)
    }

    /// Resolve explicit requests on a blocking worker and execute only ready dependency closures.
    pub async fn install_requests(
        &mut self,
        root: &InstallStore,
        repository: crate::LocalRepository,
        requests: Vec<super::InstallRequest>,
        cancel: &CancellationToken,
    ) -> Result<super::InstallBatchReport, InstallError> {
        if requests.len() > self.options.max_packages {
            return Err(InstallError::Options {
                reason: "request count exceeds the batch limit",
            });
        }
        tracing::info!(
            requests = requests.len(),
            "Resolving installation dependencies"
        );
        let store = root.clone();
        let worker_cancel = cancel.clone();
        let architecture = self.options.architecture;
        let independent = self.options.independent;
        let limit = self.options.max_packages;
        let span = tracing::Span::current();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let (sources, graph) = tokio::task::spawn_blocking(move || {
            let _subscriber = tracing::dispatcher::set_default(&dispatch);
            let _span = span.enter();
            super::graph::resolve(
                &store,
                repository,
                requests,
                architecture,
                independent,
                limit,
                &worker_cancel,
            )
        })
        .await??;
        let (results, graph) = self.run_sources(root, sources, cancel, Some(graph)).await?;
        Ok(graph
            .ok_or(InstallError::InputState("missing dependency graph"))?
            .report(results))
    }

    /// Share transfer, cache and staging ownership between legacy and dependency-aware callers.
    pub(super) async fn run_sources(
        &mut self,
        root: &InstallStore,
        manifests: Vec<Source>,
        cancel: &CancellationToken,
        graph: Option<super::graph::ExecutionGraph>,
    ) -> Result<
        (
            Vec<PackageInstallResult>,
            Option<super::graph::ExecutionGraph>,
        ),
        InstallError,
    > {
        if manifests.len()
            > graph
                .as_ref()
                .and_then(|g| g.update.as_ref())
                .map_or(self.options.max_packages, |u| u.limit)
        {
            return Err(InstallError::Options {
                reason: "package count exceeds the batch limit",
            });
        }
        if manifests.is_empty() {
            return Ok((Vec::new(), graph));
        }
        // Keep generation revalidation and error reporting even when update work phases are omitted.
        let has_work = graph.as_ref().is_none_or(|graph| {
            graph.update.is_none()
                || graph
                    .errors
                    .iter()
                    .zip(&graph.reused)
                    .any(|(error, reused)| error.is_none() && reused.is_none())
        });
        if has_work {
            self.notify_phase(crate::InstallPhase::Preparing);
        }
        let options = self.options.clone();
        let worker_root = root.clone();
        let worker_cancel = cancel.clone();
        // Blocking workers do not inherit the caller's scoped subscriber or span.
        let worker_span = tracing::Span::current();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let (mut pending, cache, mut initial, mut graph) = tokio::task::spawn_blocking(move || {
            let _subscriber = tracing::dispatcher::set_default(&dispatch);
            let _span = worker_span.enter();
            tracing::info!("Preparing installation");
            worker_root.recover()?;
            let mut names = std::collections::HashSet::new();
            let mut initial = Vec::new();
            let mut pending = Vec::new();
            let mut graph = graph;
            for (index, source) in manifests.into_iter().enumerate() {
                let path = source.path().to_owned();
                if let Some(graph) = &mut graph {
                    if let Some(error) = graph.errors[index].take() {
                        initial.push((path, Some(error)));
                        pending.push(None);
                        continue;
                    }
                    if graph.reused[index].is_some() {
                        initial.push((path, None));
                        pending.push(None);
                        continue;
                    }
                }
                let item = (|| {
                    let architecture = graph
                        .as_ref()
                        .map_or(options.architecture, |g| g.metadata[index].architecture);
                    let replacement = graph
                        .as_ref()
                        .and_then(|g| g.replacements[index].as_ref());
                    if worker_cancel.is_cancelled() {
                        return Err(InstallError::Cancelled);
                    }
                    let (loaded, bucket, revision) = source
                        .load()
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    let _package_span =
                        tracing::debug_span!("package_preflight", package = %loaded.name())
                            .entered();
                    let plan = loaded
                        .plan_with_policy(architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    supported(&loaded, &plan, graph.is_some())?;
                    super::persist::requested(&loaded)?;
                    let root_fields = &loaded.manifest().installation;
                    let selected = loaded.manifest().architecture.get(&architecture);
                    let old_hooks = replacement
                        .map(|p| {
                            let retained = LoadedManifest::from_named_path(
                                &p.record.name,
                                &p.payload
                                    .parent()
                                    .ok_or(InstallError::InputState(
                                        "installed payload has no generation",
                                    ))?
                                    .join(super::state::MANIFEST_FILE),
                            )
                            .map_err(|e| InstallError::Manifest(Box::new(e)))?;
                            let old_plan = retained
                                .plan_with_policy(architecture, options.verification)
                                .map_err(|e| InstallError::Manifest(Box::new(e)))?;
                            supported(&retained, &old_plan, true)?;
                            Ok::<_, InstallError>(super::lifecycle::has_uninstall_hooks(
                                &retained,
                                architecture,
                            ))
                        })
                        .transpose()?
                        .unwrap_or(false);
                    super::cookies::headers(&loaded)?;
                    let mut unavailable = Vec::new();
                    if plan
                        .required_capabilities
                        .contains(&RequiredCapability::Shortcuts)
                        && options.integrations.shortcuts.is_none()
                    {
                        unavailable.push("shortcuts".to_owned());
                    }
                    if plan
                        .required_capabilities
                        .contains(&RequiredCapability::PowerShellModule)
                        && options.integrations.modules.is_none()
                    {
                        unavailable.push("psmodule".to_owned());
                    }
                    if !unavailable.is_empty() {
                        return Err(InstallError::UnsupportedFeatures {
                            fields: unavailable,
                        });
                    }
                    super::integrations::preflight(
                        &loaded,
                        architecture,
                        &options,
                        replacement.map(|p| &p.record),
                    )?;
                    let has_env = selected
                        .and_then(|v| v.env_set.as_ref())
                        .or(root_fields.env_set.as_ref())
                        .is_some()
                        || selected
                            .and_then(|v| v.env_add_path.as_ref())
                            .or(root_fields.env_add_path.as_ref())
                            .is_some();
                    let needs_session =
                        super::lifecycle::requires_install_session(&loaded, architecture);
                    #[cfg(not(windows))]
                    if needs_session || has_env || old_hooks || plan.required_capabilities.iter().any(|c| matches!(c, RequiredCapability::Shortcuts | RequiredCapability::PowerShellModule)) {
                        return Err(InstallError::Unsupported {
                            reason: "PowerShell integration requires Windows",
                        });
                    }
                    if (needs_session || old_hooks) && options.powershell.is_none() {
                        return Err(InstallError::Options {
                            reason: "a PowerShell executable is required for hooks, env_set and notes",
                        });
                    }
                    if has_env && options.environment_target.is_none() {
                        return Err(InstallError::Options {
                            reason: "an explicit environment target is required for env_set and env_add_path",
                        });
                    }

                    if plan
                        .required_capabilities
                        .contains(&RequiredCapability::Shims)
                        && options.shim_launcher.is_none()
                    {
                        return Err(InstallError::Unsupported {
                            reason: "a native shim launcher is required for bin entries",
                        });
                    }
                    if let Some(old) = replacement {
                        if old.record.scope != options.scope {
                            return Err(InstallError::InputState(
                                "package scope differs from the operation scope",
                            ));
                        }
                        let providers = worker_root
                            .list()?
                            .into_iter()
                            .filter(|package| package.record.name != old.record.name)
                            .collect::<Vec<_>>();
                        super::shims::preflight_update(
                            &worker_root.shims(),
                            &loaded,
                            architecture,
                            crate::install::shims::Inputs::from(&options),
                            &old.record,
                            &providers,
                        )?;
                        if old.record.environment_target.as_ref().is_some_and(|t| {
                            options
                                .environment_target
                                .as_ref()
                                .is_none_or(|v| !t.same_key(v))
                        }) {
                            return Err(InstallError::Options {
                                reason: "updates must preserve the installed environment target",
                            });
                        }
                    } else {
                        super::shims::preflight_manifest(
                            &worker_root.shims(),
                            &loaded,
                            architecture,
                            crate::install::shims::Inputs::from(&options),
                            &worker_root.list()?,
                        )?;
                    }
                    if plan.downloads.len() > options.staging.max_artifacts {
                        return Err(InstallError::Options {
                            reason: "recipe has too many artifacts for staging",
                        });
                    }
                    let name = loaded.name().to_ascii_lowercase();
                    if !names.insert(name.clone()) {
                        return Err(InstallError::Duplicate { name });
                    }
                    if worker_root.find(&name)?.is_some() && replacement.is_none() {
                        return Err(StateError::AlreadyInstalled { name }.into());
                    }
                    let source = path
                        .canonicalize()
                        .map_err(|error| super::fs::error("canonicalize source", &path, error))?;
                    let count = plan.downloads.len();
                    tracing::debug!(artifacts = count, "Package ready for download");
                    Ok(Pending {
                        architecture,
                        bucket,
                        revision,
                        loaded,
                        source,
                        inputs: (0..count).map(|_| None).collect(),
                        failure: None,
                        notices: Vec::new(),
                    })
                })();
                match item {
                    Ok(value) => {
                        pending.push(Some(value));
                        initial.push((path, None));
                    }
                    Err(error) => {
                        pending.push(None);
                        initial.push((path, Some(error)));
                    }
                }
            }
            prune(
                &graph,
                &mut initial,
                &mut pending,
                worker_cancel.is_cancelled(),
            );
            let mut cache = None;
            if options.cache != CacheMode::Bypass && pending.iter().any(Option::is_some) {
                match ArtifactCache::open(
                    &worker_root.cache(),
                    CacheOptions {
                        max_artifact_bytes: options.downloads.max_artifact_bytes,
                    },
                ) {
                    Ok(value) => cache = Some(value),
                    Err(error) => {
                        for item in pending.iter_mut().flatten() {
                            item.notices
                                .push(format!("cache unavailable. Downloading directly: {error}"));
                        }
                    }
                }
            }
            for item in pending.iter_mut().flatten() {
                if let Some(cache) = &cache {
                    let plan = item
                        .loaded
                        .plan_with_policy(item.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    for (index, artifact) in plan.downloads.iter().enumerate() {
                        match cache.lookup_owned(artifact, options.cache) {
                            Ok(CacheLookup::Hit(hit)) => {
                                record_cache_usage(cache, &item.loaded, &mut item.notices, artifact);
                                item.inputs[index] = Some(Input::Cached(hit))
                            }
                            Ok(_) => (),
                            Err(error) => {
                                if matches!(error, CacheError::Integrity { .. })
                                    && let Some(key) =
                                        CacheKey::from_requirement(&artifact.verification)
                                    && let Err(error) = cache.remove(&key)
                                {
                                    item.notices
                                        .push(format!("cannot evict corrupt cache entry: {error}"));
                                }
                                item.notices.push(format!(
                                    "cache hit unusable. Downloading again: {error}"
                                ));
                            }
                        }
                    }
                }
            }
            Ok::<_, InstallError>((pending, cache, initial, graph))
        })
        .await??;

        // Plans borrow the loaded manifests only through the network phase.
        let mut plans = Vec::new();
        for item in &pending {
            plans.push(
                item.as_ref()
                    .map(|item| {
                        item.loaded
                            .plan_with_policy(item.architecture, self.options.verification)
                    })
                    .transpose()
                    .map_err(|error| InstallError::Manifest(Box::new(error)))?,
            );
        }
        let mut requests = Vec::new();
        let mut positions = Vec::new();
        if plans
            .iter()
            .flatten()
            .map(|p| p.downloads.len())
            .sum::<usize>()
            > self.options.downloads.max_artifacts
        {
            return Err(InstallError::Options {
                reason: "batch artifact count exceeds transfer limit",
            });
        }
        for (package, plan) in plans.iter().enumerate() {
            if let Some(plan) = plan {
                for (artifact, value) in plan.downloads.iter().enumerate() {
                    if pending[package]
                        .as_ref()
                        .is_some_and(|item| item.inputs[artifact].is_none())
                    {
                        let mut request = DownloadRequest::new(value);
                        request.headers = super::cookies::headers(
                            &pending[package]
                                .as_ref()
                                .ok_or(InstallError::InputState("planned package missing"))?
                                .loaded,
                        )?;
                        request.package = Some(plan.name);
                        requests.push(request);
                        positions.push((package, artifact));
                    }
                }
            }
        }
        if requests.len() > self.options.downloads.max_artifacts {
            return Err(InstallError::Options {
                reason: "batch artifact count exceeds transfer limit",
            });
        }
        let work_root = root.clone();
        let work =
            tokio::task::spawn_blocking(move || super::work::Workspace::create(&work_root, false))
                .await??;
        if has_work {
            self.notify_phase(crate::InstallPhase::Fetching);
        }
        // Stable input-order announcements precede every transfer so a renderer
        // can pre-create aligned rows in batch order before any dispatch.
        for item in pending.iter().flatten() {
            let cached = item
                .inputs
                .iter()
                .filter(|input| matches!(input, Some(Input::Cached(_))))
                .count();
            let downloads = item.inputs.iter().filter(|input| input.is_none()).count();
            self.notify_package(crate::InstallPackageEvent::Fetched {
                name: item.loaded.name(),
                version: &item.loaded.manifest().version,
                cached,
                downloads,
            });
        }
        let transfers = self
            .downloader
            .download_batch(&requests, work.path(), cancel)
            .await?;
        drop(requests);
        drop(plans);
        if has_work && !cancel.is_cancelled() {
            self.notify_phase(crate::InstallPhase::Installing);
        }

        let root = root.clone();
        let mut options = self.options.clone();
        let cancel = cancel.clone();
        let worker_span = tracing::Span::current();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let package_observer = self.package_observer.clone();
        tokio::task::spawn_blocking(move || {
            let _subscriber = tracing::dispatcher::set_default(&dispatch);
            let _span = worker_span.enter();
            // Publish completed work even when another artifact/package failed.
            for transfer in transfers {
                let &(package, artifact) = positions
                    .get(transfer.index)
                    .ok_or(InstallError::InputState("unknown transfer index"))?;
                let item = pending
                    .get_mut(package)
                    .and_then(Option::as_mut)
                    .ok_or(InstallError::InputState("missing transfer owner"))?;
                match transfer.result {
                    Err(source) => {
                        if item.failure.is_none() {
                            item.failure = Some(InstallError::Download { artifact, source });
                        }
                    }
                    Ok(download) => {
                        item.inputs[artifact] = Some(Input::Downloaded(download));
                    }
                }
            }
            // Build one borrowed plan per package rather than rebuilding every
            // URL/digest list once per artifact. Publish independent completed
            // inputs even if another artifact blocked their package.
            if let Some(cache) = &cache {
                for item in pending.iter_mut().flatten() {
                    let plan = item
                        .loaded
                        .plan_with_policy(item.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    for (artifact, input) in plan.downloads.iter().zip(&mut item.inputs) {
                        if matches!(input, Some(Input::Downloaded(_))) {
                            let Some(Input::Downloaded(download)) = input.take() else { return Err(InstallError::InputState("missing download")); };
                            let mut owned = download.into_owned().ok_or(InstallError::InputState("missing owned download"))?;
                            match cache.publish_owned(artifact, &mut owned, options.cache) {
                                Ok(_) => record_cache_usage(cache, &item.loaded, &mut item.notices, artifact),
                                Err(error) => item.notices.push(format!(
                                    "cache publication failed. Retaining download for staging: {error}"
                                )),
                            }
                            *input = Some(Input::Owned(owned));
                        }
                    }
                }
            }
            prune(&graph, &mut initial, &mut pending, cancel.is_cancelled());
            let mut outcomes: Vec<PackageInstallResult> = Vec::new();
            let mut failed: Vec<bool> = initial
                .iter()
                .zip(&pending)
                .map(|((_, error), item)| {
                    error.is_some() || item.as_ref().is_some_and(|p| p.failure.is_some())
                })
                .collect();
            // Reachability depends only on the fixed edges, requests and failure bits.
            let mut needed = None;
            for (index, ((path, initial_error), item)) in
                initial.into_iter().zip(pending).enumerate()
            {
                let reused = graph.as_mut().and_then(|g| g.reused[index].take());
                let is_reused = reused.is_some() && initial_error.is_none();
                let name = if package_observer.is_some() {
                    graph
                        .as_ref()
                        .map(|g| g.metadata[index].name.clone())
                        .or_else(|| item.as_ref().map(|item| item.loaded.name().to_owned()))
                } else {
                    None
                };
                let notify = |event: crate::InstallPackageEvent<'_>| {
                    if let Some(observer) = &package_observer {
                        observer(event);
                    }
                };
                let cancelled_before_start = cancel.is_cancelled();
                if !cancelled_before_start
                    && let Some(name) = &name
                    && !is_reused
                {
                    if let Some(previous) = graph
                        .as_ref()
                        .and_then(|g| g.update.as_ref())
                        .and_then(|u| u.previous[index].as_deref())
                    {
                        notify(crate::InstallPackageEvent::Updating {
                            name,
                            previous,
                            version: item
                                .as_ref()
                                .map_or("", |p| p.loaded.manifest().version.as_str()),
                        });
                    } else {
                        notify(crate::InstallPackageEvent::Installing { name });
                    }
                }
                let result = (|| {
                    if let Some(error) = initial_error {
                        return Err(error);
                    }
                    let mut item = item;
                    if let Some(error) = item.as_mut().and_then(|p| p.failure.take()) {
                        return Err(error);
                    }
                    if cancel.is_cancelled() {
                        return Err(InstallError::Cancelled);
                    }
                    let mut dependencies = Vec::new();
                    if let Some(graph) = &graph {
                        if !needed.get_or_insert_with(|| graph.needed(&failed))[index] {
                            return Err(InstallError::Blocked {
                                package: graph.blocker(index, &failed),
                            });
                        }
                        for &dependency in &graph.metadata[index].dependencies {
                            let package = outcomes
                                .get(dependency)
                                .and_then(|result| result.result.as_ref().ok())
                                .ok_or_else(|| InstallError::Blocked {
                                    package: graph.metadata[dependency].name.clone(),
                                })?;
                            dependencies.push(super::state::DependencySnapshot {
                                id: crate::PackageId {
                                    name: graph.metadata[dependency].name.clone(),
                                    bucket: graph.metadata[dependency].bucket.clone().ok_or(
                                        InstallError::InputState(
                                            "dependency has no bucket identity",
                                        ),
                                    )?,
                                },
                                generation: package.record.generation.clone(),
                                source: package.record.source_manifest.clone(),
                            });
                        }
                    }
                    if let Some(package) = reused {
                        if cancel.is_cancelled() {
                            return Err(InstallError::Cancelled);
                        }
                        let current = root.find(&package.record.name)?.ok_or_else(|| {
                            StateError::DependencyChanged {
                                name: package.record.name.clone(),
                            }
                        })?;
                        if current.record.generation != package.record.generation {
                            return Err(StateError::DependencyChanged {
                                name: package.record.name,
                            }
                            .into());
                        }
                        inherit_environment(&mut options, &current, true)?;
                        return Ok(current);
                    }
                    let mut item =
                        item.ok_or(InstallError::InputState("missing preflight result"))?;
                    options.architecture = item.architecture;
                    let replacement = graph
                        .as_mut()
                        .and_then(|g| g.replacements[index].take());
                    #[cfg(windows)]
                    let previous_environment = replacement.as_ref().and_then(|old| {
                        old.record
                            .environment_target
                            .as_ref()
                            .map(|target| (target.clone(), old.record.environment.clone()))
                    });
                    let _package_span =
                        tracing::info_span!("package_install", package = %item.loaded.name())
                            .entered();
                    if let Some(error) = item.failure {
                        return Err(error);
                    }
                    if cancel.is_cancelled() {
                        return Err(InstallError::Cancelled);
                    }
                    // Consume the actual cache reader instead of reopening its
                    // path. Download guards stay alive through stage completion.
                    let files = item.inputs.into_iter().map(|input| match input.ok_or(InstallError::InputState("missing successful artifact"))? {
                        Input::Cached(hit) => Ok(hit.into_owned()),
                        Input::Downloaded(download) => download.into_owned().ok_or(InstallError::InputState("missing owned download")),
                        Input::Owned(owned) => Ok(owned),
                    }).collect::<Result<Vec<_>, InstallError>>()?;
                    let plan = item
                        .loaded
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    if !plan.downloads.is_empty() {
                        notify(crate::InstallPackageEvent::Extracting {
                            name: item.loaded.name(),
                        });
                    }
                    let stage = crate::staging::stage_owned(&plan, files, work.path(), options.staging, &cancel)
                        .map_err(|error| InstallError::Stage(Box::new(error)))?;
                    if !plan.downloads.is_empty() {
                        notify(crate::InstallPackageEvent::Activating {
                            name: item.loaded.name(),
                        });
                    }
                    // Empty hook arrays still need Scoop's runtime truthiness fallback.
                    let needs_lifecycle = item.loaded.manifest().persist.is_some()
                        || plan.required_capabilities.iter().any(|c| {
                            matches!(
                                c,
                                RequiredCapability::Environment
                                    | RequiredCapability::Shortcuts
                                    | RequiredCapability::PowerShellModule
                            )
                        })
                        || super::lifecycle::requires_install_session(
                            &item.loaded,
                            options.architecture,
                        )
                        || super::lifecycle::has_uninstall_hooks(
                            &item.loaded,
                            options.architecture,
                        );
                    let independent = graph.as_ref().is_some_and(|g| g.independent);
                    let mut installed = if let Some(old) = replacement {
                        tokio::runtime::Handle::current().block_on(super::update::replace(
                            &root,
                            super::update::Replacement {
                                stage,
                                original: &item.loaded,
                                source: item.source,
                                bucket: item.bucket,
                                old,
                            },
                            super::lifecycle::LifecycleOptions {
                                options: &options,
                                observer: package_observer.as_ref(),
                                dependencies: &dependencies,
                                independent,
                                revision: item.revision.as_deref(),
                            },
                            &cancel,
                        ))?
                    } else if needs_lifecycle {
                        tokio::runtime::Handle::current().block_on(super::lifecycle::install(
                            &root,
                            stage,
                            &item.loaded,
                            item.source,
                            item.bucket,
                            super::lifecycle::LifecycleOptions {
                                options: &options,
                                observer: package_observer.as_ref(),
                                dependencies: &dependencies,
                                independent,
                                revision: item.revision.as_deref(),
                            },
                            &cancel,
                        ))?
                    } else {
                        let mut prepared = root.prepare(
                            stage,
                            &item.loaded,
                            item.source,
                            options.architecture,
                            crate::install::shims::Inputs::from(&options),
                        )?;
                        root.contextualize(
                            &mut prepared,
                            super::state::InstallContext {
                                scope: options.scope,
                                bucket: item.bucket.as_deref(),
                                bucket_root: options.bucket_root.as_deref(),
                                revision: item.revision.as_deref(),
                                dependencies: &dependencies,
                                independent,
                            },
                        )?;
                        if cancel.is_cancelled() {
                            return Err(InstallError::Cancelled);
                        }
                        notify(crate::InstallPackageEvent::Linking {
                            name: item.loaded.name(),
                        });
                        root.activate(prepared)?
                    };
                    #[cfg(windows)]
                    if let Some((target, changes)) = previous_environment {
                        inherit_environment_patch(
                            &mut options.environment,
                            &target.process_patch(&changes)?,
                            &changes,
                        );
                    }
                    inherit_environment(&mut options, &installed, false)?;
                    installed.notices.append(&mut item.notices);
                    Ok(installed)
                })();
                let interrupted_before_start =
                    cancelled_before_start && matches!(&result, Err(error) if error.is_cancelled());
                if !interrupted_before_start {
                    if is_reused && let Ok(package) = &result {
                        let event = if graph.as_ref().is_some_and(|g| g.update.is_some()) {
                            crate::InstallPackageEvent::Unchanged {
                                name: &package.record.name,
                                version: &package.record.version,
                                manifest: &path,
                            }
                        } else {
                            crate::InstallPackageEvent::Reused {
                                name: &package.record.name,
                                version: &package.record.version,
                                manifest: &path,
                            }
                        };
                        notify(event);
                    } else {
                        notify(crate::InstallPackageEvent::Report {
                            manifest: &path,
                            result: &result,
                        });
                    }
                    if let Some(name) = &name {
                        match &result {
                            Ok(_) if !is_reused => {
                                notify(crate::InstallPackageEvent::Installed { name })
                            }
                            Ok(_) => (),
                            Err(error) => notify(crate::InstallPackageEvent::Failed {
                                name,
                                reason: error.progress_reason(),
                            }),
                        }
                    }
                }
                if failed[index] != result.is_err() {
                    failed[index] = result.is_err();
                    needed = None;
                }
                outcomes.push(PackageInstallResult {
                    manifest: path,
                    result,
                });
            }
            if tracing::enabled!(tracing::Level::INFO) {
                let succeeded = outcomes
                    .iter()
                    .enumerate()
                    .filter(|(index, item)| {
                        item.result.is_ok() && graph.as_ref().is_none_or(|g| !g.is_reused(*index))
                    })
                    .count();
                let reused = outcomes
                    .iter()
                    .enumerate()
                    .filter(|(index, item)| {
                        item.result.is_ok() && graph.as_ref().is_some_and(|g| g.is_reused(*index))
                    })
                    .count();
                tracing::info!(
                    succeeded,
                    reused,
                    failed = outcomes.iter().filter(|item| item.result.is_err()).count(),
                    "Installation finished"
                );
            }
            Ok::<_, InstallError>((outcomes, graph))
        })
        .await?
    }
}

/// Record verified cache ownership and keep nonfatal accounting errors as notices.
fn record_cache_usage(
    cache: &ArtifactCache,
    loaded: &LoadedManifest,
    notices: &mut Vec<String>,
    artifact: &crate::plan::ArtifactPlan<'_>,
) {
    if let Some(key) = CacheKey::from_requirement(&artifact.verification)
        && let Err(error) = cache.record_usage(
            &key,
            CacheReference {
                app: loaded.name().to_ascii_lowercase(),
                version: loaded.manifest().version.clone(),
                filename: artifact.source.filename().to_owned(),
            },
        )
    {
        notices.push(format!("cannot record cache ownership: {error}"));
    }
}

/// Remove transfers and activation work that cannot contribute to a ready requested root.
fn prune(
    graph: &Option<super::graph::ExecutionGraph>,
    initial: &mut [(PathBuf, Option<InstallError>)],
    pending: &mut [Option<Pending>],
    cancelled: bool,
) {
    let Some(graph) = graph else {
        return;
    };
    let mut failed: Vec<_> = initial
        .iter()
        .zip(pending.iter())
        .map(|((_, error), item)| {
            error
                .as_ref()
                .is_some_and(|error| !(cancelled && error.is_cancelled()))
                || item
                    .as_ref()
                    .and_then(|item| item.failure.as_ref())
                    .is_some_and(|error| !(cancelled && error.is_cancelled()))
        })
        .collect();
    for _ in 0..failed.len() {
        let mut changed = false;
        for (index, meta) in graph.metadata.iter().enumerate() {
            if !failed[index] && meta.dependencies.iter().any(|&i| failed[i]) {
                failed[index] = true;
                changed = true;
                initial[index].1 = Some(InstallError::Blocked {
                    package: graph.blocker(index, &failed),
                });
            }
        }
        if !changed {
            break;
        }
    }
    let needed = graph.needed(&failed);
    for index in 0..pending.len() {
        if !needed[index] {
            if initial[index].1.is_none()
                && pending[index].as_ref().is_none_or(|p| p.failure.is_none())
            {
                initial[index].1 = Some(InstallError::Blocked {
                    package: graph.blocker(index, &failed),
                });
            }
            if pending[index].as_ref().is_some_and(|p| p.failure.is_none()) {
                pending[index] = None;
            }
        }
    }
}

/// Reflect committed registry values in later child sessions without mutating this process.
#[cfg(windows)]
pub(super) fn inherit_environment_patch(
    environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
    patch: &std::collections::BTreeMap<String, Option<String>>,
    changes: &[super::EnvironmentChange],
) {
    for (name, value) in patch {
        let change = changes
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name) && !c.added.is_empty());
        if let Some(change) = change {
            merge_path_list(environment, name, value.as_deref(), &change.added);
            // Child CreateProcess environments do not re-expand `%DOKAN_PATH%`, so mirror into PATH.
            if super::environment::dokan_path_reference_for(name).is_some() {
                merge_path_list(environment, "PATH", value.as_deref(), &change.added);
            }
            continue;
        }
        environment.retain(|(key, _)| !key.to_string_lossy().eq_ignore_ascii_case(name));
        if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
            environment.push((name.into(), value.into()));
        }
    }
}

/// Merge live path-list entries into a child environment variable, stripping removed owned paths.
#[cfg(windows)]
fn merge_path_list(
    environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
    target_name: &str,
    live_value: Option<&str>,
    owned_added: &[String],
) {
    let previous = environment
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(target_name))
        .map(|(_, v)| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut parts: Vec<String> = live_value
        .unwrap_or_default()
        .split(';')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    for part in previous.split(';').filter(|p| {
        !p.is_empty()
            && !owned_added
                .iter()
                .any(|added| super::environment::same_path(p, added))
    }) {
        if !parts.iter().any(|p| super::environment::same_path(p, part)) {
            parts.push(part.to_owned());
        }
    }
    let merged = parts.join(";");
    environment.retain(|(key, _)| !key.to_string_lossy().eq_ignore_ascii_case(target_name));
    if !merged.is_empty() {
        environment.push((target_name.into(), merged.into()));
    }
}

/// Reflect committed registry values in later child sessions without mutating this process.
fn inherit_environment(
    options: &mut InstallOptions,
    package: &InstalledPackage,
    reused: bool,
) -> Result<(), InstallError> {
    #[cfg(windows)]
    let patch = package
        .record
        .environment_target
        .as_ref()
        .filter(|_| reused)
        .map(|target| target.process_patch(&package.record.environment))
        .transpose()?;
    for change in &package.record.environment {
        if !change.added.is_empty() {
            #[cfg(windows)]
            let values = package
                .record
                .environment_target
                .as_ref()
                .map(|target| target.process_patch(std::slice::from_ref(change)))
                .transpose()?
                .unwrap_or_default();
            #[cfg(not(windows))]
            let values = std::collections::BTreeMap::from([(
                change.name.clone(),
                Some(change.value.clone()),
            )]);
            inherit_environment_patch(
                &mut options.environment,
                &values,
                std::slice::from_ref(change),
            );
            continue;
        }
        options
            .environment
            .retain(|(name, _)| !name.to_string_lossy().eq_ignore_ascii_case(&change.name));
        #[cfg(windows)]
        let value = patch
            .as_ref()
            .and_then(|p| p.get(&change.name))
            .map(|v| v.as_deref())
            .unwrap_or(Some(change.value.as_str()));
        #[cfg(not(windows))]
        let _ = reused;
        #[cfg(not(windows))]
        let value = Some(change.value.as_str());
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            options
                .environment
                .push((change.name.clone().into(), value.into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keep default install staging within the limits PortableInstaller accepts.
    #[tokio::test]
    async fn default_install_options_satisfy_portable_limits() {
        assert!(PortableInstaller::new(InstallOptions::new(crate::Architecture::X64)).is_ok());
    }

    /// Reject staging node budgets above the portable maximum.
    #[tokio::test]
    async fn portable_install_options_reject_excessive_output_nodes() {
        let mut options = InstallOptions::new(crate::Architecture::X64);
        options.staging.max_output_nodes = crate::staging::DEFAULT_MAX_OUTPUT_NODES + 1;
        assert!(matches!(
            PortableInstaller::new(options),
            Err(InstallError::Options { .. })
        ));
    }
}
