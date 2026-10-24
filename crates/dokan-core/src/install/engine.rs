use super::{InstallStore, InstalledPackage, StateError};
use crate::{
    Architecture, ArtifactCache, CacheError, CacheKey, CacheLookup, CacheMode, CacheOptions,
    CachedArtifact, CancellationToken, DownloadError, DownloadOptions, DownloadRequest,
    DownloadSetupError, DownloadedArtifact, Downloader, InstallPlan, LoadedManifest,
    RequiredCapability, StagingError, StagingLimits, VerificationPolicy, stage_package,
};
use std::{fs::File, path::PathBuf};
use tracing::Instrument;

const OPERATION_PREFIX: &str = "operation-";

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub architecture: Architecture,
    pub verification: VerificationPolicy,
    pub cache: CacheMode,
    pub downloads: DownloadOptions,
    pub staging: StagingLimits,
    pub max_packages: usize,
    /// Absolute path to the standalone launcher, required only for native bin entries.
    pub shim_launcher: Option<PathBuf>,
}
impl InstallOptions {
    pub fn new(architecture: Architecture) -> Self {
        Self {
            architecture,
            verification: VerificationPolicy::Check,
            cache: CacheMode::Use,
            downloads: DownloadOptions::default(),
            staging: StagingLimits::default(),
            max_packages: 64,
            shim_launcher: None,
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
    #[error("installation cancelled before activation")]
    Cancelled,
    #[error("installation input state is inconsistent: {0}")]
    InputState(&'static str),
}

#[derive(Debug)]
pub struct PackageInstallResult {
    pub manifest: PathBuf,
    pub result: Result<InstalledPackage, InstallError>,
}

pub struct PortableInstaller {
    options: InstallOptions,
    downloader: Downloader,
}

struct Pending {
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
}

enum Source {
    File(PathBuf),
    Loaded(PathBuf, Box<LoadedManifest>),
}

impl Source {
    fn path(&self) -> &PathBuf {
        match self {
            Self::File(path) | Self::Loaded(path, _) => path,
        }
    }
    fn load(self) -> Result<LoadedManifest, crate::Error> {
        match self {
            Self::File(path) => LoadedManifest::from_path(&path),
            Self::Loaded(_, manifest) => Ok(*manifest),
        }
    }
}

/// Identify unsupported fields from the selected architecture without evaluating recipe data.
fn unsupported_fields(loaded: &LoadedManifest, plan: &InstallPlan<'_>) -> Vec<String> {
    let manifest = loaded.manifest();
    let root = &manifest.installation;
    let overrides = manifest.architecture.get(&plan.architecture);
    let present = |select: fn(&crate::manifest::InstallFields) -> bool| {
        overrides.is_some_and(select) || select(root)
    };
    let mut fields: Vec<_> = [
        ("depends", !plan.dependencies.is_empty()),
        (
            "pre_install",
            present(|fields| fields.pre_install.is_some()),
        ),
        (
            "post_install",
            present(|fields| fields.post_install.is_some()),
        ),
        (
            "pre_uninstall",
            present(|fields| fields.pre_uninstall.is_some()),
        ),
        (
            "post_uninstall",
            present(|fields| fields.post_uninstall.is_some()),
        ),
        ("installer", present(|fields| fields.installer.is_some())),
        (
            "uninstaller",
            present(|fields| fields.uninstaller.is_some()),
        ),
        ("persist", manifest.persist.is_some()),
        (
            "env_add_path",
            present(|fields| fields.env_add_path.is_some()),
        ),
        ("env_set", present(|fields| fields.env_set.is_some())),
        ("shortcuts", present(|fields| fields.shortcuts.is_some())),
        ("psmodule", manifest.psmodule.is_some()),
        ("innosetup", plan.extraction.innosetup),
        (
            "cookie",
            manifest
                .cookie
                .as_ref()
                .is_some_and(|value| !value.is_empty()),
        ),
        (
            "notes",
            manifest
                .notes
                .as_ref()
                .is_some_and(|value| !value.as_slice().is_empty()),
        ),
    ]
    .into_iter()
    .filter(|(_, required)| *required)
    .map(|(field, _)| field.to_owned())
    .collect();
    fields.extend(plan.unknown_fields.iter().cloned());
    fields
}

/// Reject required operations that this executor cannot perform before starting transfers.
fn supported(loaded: &LoadedManifest, plan: &InstallPlan<'_>) -> Result<(), InstallError> {
    if !crate::package::valid_component(loaded.name()) {
        return Err(StateError::Name {
            name: loaded.name().to_owned(),
        }
        .into());
    }
    let fields = unsupported_fields(loaded, plan);
    if !fields.is_empty() {
        return Err(InstallError::UnsupportedFeatures { fields });
    }
    if plan
        .required_capabilities
        .iter()
        .any(|capability| *capability != RequiredCapability::Shims)
    {
        return Err(InstallError::Unsupported {
            reason: "recipe requires unsupported installation behavior",
        });
    }
    Ok(())
}

impl PortableInstaller {
    /// Construct inside a caller-owned Tokio runtime. no runtime is selected.
    pub fn new(options: InstallOptions) -> Result<Self, InstallError> {
        if options.max_packages == 0
            || options.max_packages > 64
            || options.staging.max_output_nodes > 20_000
            || options.staging.max_path_depth > 32
            || options.staging.max_path_bytes > 1024
            || options.staging.max_artifacts > 64
        {
            return Err(InstallError::Options {
                reason: "portable v1 supports at most 64 packages/artifacts, 20,000 nodes and 32 path levels",
            });
        }
        let downloader = Downloader::new(options.downloads.clone())?;
        Ok(Self {
            options,
            downloader,
        })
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
        let span = tracing::debug_span!("install_batch", packages = manifests.len());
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
        let span = tracing::debug_span!("install_batch", packages = manifests.len());
        self.install_sources(
            root,
            manifests
                .into_iter()
                .map(|(path, manifest)| Source::Loaded(path, Box::new(manifest)))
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
        if manifests.len() > self.options.max_packages {
            return Err(InstallError::Options {
                reason: "package count exceeds the batch limit",
            });
        }
        if manifests.is_empty() {
            return Ok(Vec::new());
        }
        let options = self.options.clone();
        let worker_root = root.clone();
        let worker_cancel = cancel.clone();
        // Blocking workers do not inherit the caller's scoped subscriber or span.
        let worker_span = tracing::Span::current();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let (mut pending, cache, initial) = tokio::task::spawn_blocking(move || {
            let _subscriber = tracing::dispatcher::set_default(&dispatch);
            let _span = worker_span.enter();
            tracing::debug!("Preparing installation");
            worker_root.recover()?;
            let mut names = std::collections::HashSet::new();
            let mut initial = Vec::new();
            let mut pending = Vec::new();
            for source in manifests {
                let path = source.path().to_owned();
                let item = (|| {
                    if worker_cancel.is_cancelled() {
                        return Err(InstallError::Cancelled);
                    }
                    let loaded = source
                        .load()
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    let _package_span =
                        tracing::debug_span!("package_preflight", package = %loaded.name())
                            .entered();
                    let plan = loaded
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    supported(&loaded, &plan)?;
                    if plan
                        .required_capabilities
                        .contains(&RequiredCapability::Shims)
                        && options.shim_launcher.is_none()
                    {
                        return Err(InstallError::Unsupported {
                            reason: "a native shim launcher is required for bin entries",
                        });
                    }
                    super::shims::preflight_manifest(
                        &worker_root.shims(),
                        &loaded,
                        options.architecture,
                        options.shim_launcher.as_deref(),
                    )?;
                    if plan.downloads.len() > options.staging.max_artifacts {
                        return Err(InstallError::Options {
                            reason: "recipe has too many artifacts for staging",
                        });
                    }
                    let name = loaded.name().to_ascii_lowercase();
                    if !names.insert(name.clone()) {
                        return Err(InstallError::Duplicate { name });
                    }
                    if worker_root.find(&name)?.is_some() {
                        return Err(StateError::AlreadyInstalled { name }.into());
                    }
                    let source = path
                        .canonicalize()
                        .map_err(|error| super::fs::error("canonicalize source", &path, error))?;
                    let count = plan.downloads.len();
                    tracing::debug!(artifacts = count, "Package ready for download");
                    Ok(Pending {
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
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    for (index, artifact) in plan.downloads.iter().enumerate() {
                        match cache.lookup(artifact, options.cache) {
                            Ok(CacheLookup::Hit(hit)) => {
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
            Ok::<_, InstallError>((pending, cache, initial))
        })
        .await??;

        // Plans borrow the loaded manifests only through the network phase.
        let mut plans = Vec::new();
        for item in &pending {
            plans.push(
                item.as_ref()
                    .map(|item| {
                        item.loaded
                            .plan_with_policy(self.options.architecture, self.options.verification)
                    })
                    .transpose()
                    .map_err(|error| InstallError::Manifest(Box::new(error)))?,
            );
        }
        let mut requests = Vec::new();
        let mut positions = Vec::new();
        for (package, plan) in plans.iter().enumerate() {
            if let Some(plan) = plan {
                for (artifact, value) in plan.downloads.iter().enumerate() {
                    if pending[package]
                        .as_ref()
                        .is_some_and(|item| item.inputs[artifact].is_none())
                    {
                        requests.push(DownloadRequest::new(value));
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
        let work_root = root.work();
        let work = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(OPERATION_PREFIX)
                .tempdir_in(&work_root)
                .map_err(|error| super::fs::error("create operation workspace", &work_root, error))
        })
        .await??;
        let transfers = self
            .downloader
            .download_batch(&requests, work.path(), cancel)
            .await?;
        drop(requests);
        drop(plans);

        let root = root.clone();
        let options = self.options.clone();
        let cancel = cancel.clone();
        let worker_span = tracing::Span::current();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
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
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    for (artifact, input) in plan.downloads.iter().zip(&item.inputs) {
                        if let Some(Input::Downloaded(download)) = input
                            && let Err(error) = cache.publish(artifact, download, options.cache)
                        {
                            item.notices.push(format!(
                                "cache publication failed. Retaining download for staging: {error}"
                            ));
                        }
                    }
                }
            }
            let mut outcomes = Vec::new();
            for ((path, initial_error), item) in initial.into_iter().zip(pending) {
                let result = (|| {
                    if let Some(error) = initial_error {
                        return Err(error);
                    }
                    let mut item =
                        item.ok_or(InstallError::InputState("missing preflight result"))?;
                    let _package_span =
                        tracing::debug_span!("package_install", package = %item.loaded.name())
                            .entered();
                    if let Some(error) = item.failure {
                        return Err(error);
                    }
                    if cancel.is_cancelled() {
                        return Err(InstallError::Cancelled);
                    }
                    // Consume the actual cache reader instead of reopening its
                    // path. Download guards stay alive through stage completion.
                    let mut downloads = Vec::new();
                    let files: Vec<File> = item
                        .inputs
                        .into_iter()
                        .map(|input| {
                            match input
                                .ok_or(InstallError::InputState("missing successful artifact"))?
                            {
                                Input::Cached(hit) => Ok(hit.into_file()),
                                Input::Downloaded(download) => {
                                    let file = super::fs::file(download.path())?;
                                    downloads.push(download);
                                    Ok(file)
                                }
                            }
                        })
                        .collect::<Result<_, InstallError>>()?;
                    let plan = item
                        .loaded
                        .plan_with_policy(options.architecture, options.verification)
                        .map_err(|error| InstallError::Manifest(Box::new(error)))?;
                    let stage = stage_package(&plan, files, work.path(), options.staging, &cancel)
                        .map_err(|error| InstallError::Stage(Box::new(error)))?;
                    let prepared = root.prepare(
                        stage,
                        &item.loaded,
                        item.source,
                        options.architecture,
                        options.shim_launcher.as_deref(),
                    )?;
                    if cancel.is_cancelled() {
                        return Err(InstallError::Cancelled);
                    }
                    // After intent publication, finish coherently rather than
                    // cancelling midway through the activation transaction.
                    let mut installed = root.activate(prepared)?;
                    installed.notices.append(&mut item.notices);
                    Ok(installed)
                })();
                outcomes.push(PackageInstallResult {
                    manifest: path,
                    result,
                });
            }
            if tracing::enabled!(tracing::Level::DEBUG) {
                let succeeded = outcomes.iter().filter(|item| item.result.is_ok()).count();
                tracing::debug!(
                    succeeded,
                    failed = outcomes.len() - succeeded,
                    "Installation finished"
                );
            }
            Ok::<_, InstallError>(outcomes)
        })
        .await?
    }
}
