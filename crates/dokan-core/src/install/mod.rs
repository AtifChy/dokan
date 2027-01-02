//! Portable installation with explicit dependency graphs and owned native commands.
#[cfg(windows)]
mod acl;
mod bucket_assets;
mod cookies;
mod current;
mod custom_shims;
mod engine;
mod environment;
mod fs;
mod graph;
mod integrations;
mod lifecycle;
mod persist;
mod progress;
mod shim_query;
mod shim_wrappers;
mod shims;
mod state;
mod templates;
mod uninstall;
mod update;
mod work;

pub(crate) use environment::same_path;
pub(crate) use persist::MAPPING_LIMIT as PERSIST_MAPPING_LIMIT;

/// Apply manifest persistence path rules to a lifecycle helper request.
pub(crate) fn validate_hook_persist_pair(
    source: &str,
    target: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf), StateError> {
    persist::validated_pair(source, target)
}

/// Create an `ensure` helper directory under the package's explicitly owned roots.
pub(crate) fn ensure_hook_directory(
    path: &std::path::Path,
    roots: &[(std::path::PathBuf, std::path::PathBuf)],
) -> Result<std::path::PathBuf, StateError> {
    fs::ensure_scoped_directory(path, roots)
}

/// Validate both hook move operands against the provisional payload before merging.
pub(crate) fn move_hook_directory(
    from: &std::path::Path,
    to: &std::path::Path,
    payload: &std::path::Path,
    cancel: &crate::CancellationToken,
) -> Result<(), HookArchiveError> {
    let source = fs::archive_destination(from, payload)?;
    let destination = fs::archive_destination(to, payload)?;
    match fs::move_payload_directory(&source, &destination, payload, cancel) {
        Ok(()) => Ok(()),
        Err(fs::MergeError::Cancelled) => Err(HookArchiveError::Cancelled),
        Err(fs::MergeError::State(error)) => Err(HookArchiveError::State(error)),
    }
}

/// Stage a hook-requested 7z archive before merging it into the provisional payload.
pub(crate) struct HookArchiveOptions<'a> {
    pub extract_dir: Option<&'a str>,
    pub removal: bool,
    pub format: crate::staging::HookArchiveFormat,
}

pub(crate) fn extract_hook_archive(
    source: &std::path::Path,
    destination: &std::path::Path,
    payload: &std::path::Path,
    options: HookArchiveOptions<'_>,
    limits: crate::StagingLimits,
    cancel: &crate::CancellationToken,
) -> Result<(), HookArchiveError> {
    let source = fs::scoped_file_path(source, payload)?;
    let filename = source
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| StateError::Invalid {
            path: source.clone(),
            reason: "archive filename must be valid text",
        })?;
    let destination = fs::archive_destination(destination, payload)?;
    if cancel.is_cancelled() {
        return Err(HookArchiveError::Cancelled);
    }
    let input = std::fs::File::open(&source).map_err(|source_error| StateError::Io {
        operation: "open archive",
        path: source.clone(),
        source: source_error,
    })?;
    let held_source = options
        .removal
        .then(|| input.try_clone())
        .transpose()
        .map_err(|source_error| StateError::Io {
            operation: "retain archive handle",
            path: source.clone(),
            source: source_error,
        })?;
    let staged = match crate::staging::stage_hook_archive(
        input,
        filename,
        payload,
        options.extract_dir,
        options.format,
        limits,
        cancel,
    ) {
        Ok(staged) => staged,
        Err(crate::StagingError::Cancelled) => return Err(HookArchiveError::Cancelled),
        Err(error) => return Err(HookArchiveError::Staging(error)),
    };
    if cancel.is_cancelled() {
        return Err(HookArchiveError::Cancelled);
    }
    match fs::merge_staged_directory(staged.path(), &destination, cancel) {
        Ok(()) => {}
        Err(fs::MergeError::Cancelled) => return Err(HookArchiveError::Cancelled),
        Err(fs::MergeError::State(error)) => return Err(HookArchiveError::State(error)),
    }
    if options.removal {
        let revalidated = fs::scoped_file_path(&source, payload)?;
        let current = std::fs::File::open(&revalidated).map_err(|source_error| StateError::Io {
            operation: "reopen archive for removal",
            path: revalidated.clone(),
            source: source_error,
        })?;
        let Some(held_source) = held_source.as_ref() else {
            return Err(StateError::Invalid {
                path: source.clone(),
                reason: "archive handle was not retained for removal",
            }
            .into());
        };
        if !crate::owned_artifact::same_file(held_source, &current).map_err(|source_error| {
            StateError::Io {
                operation: "compare archive before removal",
                path: revalidated.clone(),
                source: source_error,
            }
        })? {
            return Err(StateError::Invalid {
                path: revalidated,
                reason: "archive changed before removal",
            }
            .into());
        }
        if cancel.is_cancelled() {
            return Err(HookArchiveError::Cancelled);
        }
        std::fs::remove_file(&revalidated).map_err(|source_error| StateError::Io {
            operation: "remove archive",
            path: revalidated,
            source: source_error,
        })?;
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum HookArchiveError {
    #[error("archive extraction was cancelled")]
    Cancelled,
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Staging(#[from] crate::StagingError),
}

#[cfg(windows)]
pub use acl::{process_is_elevated, secure_global_root, verify_global_root};
pub use bucket_assets::{BucketSourceIdentity, RetainedBucketAssets};
pub use cookies::{CookieError, manifest_cookie_headers};
pub use custom_shims::CustomShim;
pub use engine::{
    InstallError, InstallOptions, InstallRecipe, PackageInstallResult, PortableInstaller,
};
pub use environment::{
    DOKAN_GLOBAL_PATH_ENV, DOKAN_PATH_ENV, EnvironmentChange, EnvironmentScope, EnvironmentTarget,
};
pub use graph::{InstallBatchReport, InstallPackageOutcome, InstallPackageResult, InstallRequest};
pub use integrations::{InstalledModule, InstalledShortcut, IntegrationTargets};
#[cfg(windows)]
pub use integrations::{
    resolve_global_integration_targets, resolve_global_integration_targets_from,
    resolve_user_integration_targets, resolve_user_integration_targets_from,
};
pub use persist::{PersistKind, PersistMapping};
pub use progress::{
    InstallPackageEvent, InstallPackageObserver, InstallPhase, InstallPhaseObserver,
};
pub use shim_query::{
    ShimInfo, ShimKind, ShimLookup, ShimTargetError, find_shim_readonly, list_shims_readonly,
    quote_shim_arguments, resolve_script_interpreter, resolve_shim_target,
};
pub use shims::{InstalledShim, SHIM_CONFIG_LIMIT, SHIM_LAUNCHER_FILE};
pub use state::{InstallStore, InstalledPackage, InstalledRecord};
pub use uninstall::{UninstallBatchReport, UninstallPackageResult};
pub use update::{
    AvailableUpdate, CleanupInspection, CleanupPackageInspection, CleanupPackageResult,
    CleanupReport, DeferredCleanup, UpdateAvailability, UpdateBatchReport, UpdateOptions,
    UpdatePackageOutcome, UpdatePackageResult, UpdateRequest, UpdateSkipReason,
    check_available_updates,
};

/// Audience served by an installation store. Callers select matching native targets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallScope {
    #[default]
    User,
    Global,
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[cfg(windows)]
    #[error("cannot create shortcut: {source}")]
    ShellLink {
        #[source]
        source: windows::core::Error,
    },
    #[error("cannot {operation} '{}': {source}", dunce::simplified(path).display())]
    Io {
        operation: &'static str,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot delete files: {source}. Close '{name}' if it is running, then retry")]
    UninstallCleanup {
        name: String,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "previous files for '{name}' are still in use ({source}). Close running '{name}' programs, then retry"
    )]
    DeferredCleanupBusy {
        name: String,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "'{name}' has too many previous versions still in use ({source}). Close running '{name}' programs and run 'dokan cleanup {name}', then retry"
    )]
    DeferredCleanupLimit {
        name: String,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid dokan state at '{}': {reason}", dunce::simplified(path).display())]
    Invalid {
        path: std::path::PathBuf,
        reason: &'static str,
    },
    #[error("invalid state JSON at '{}': {source}", dunce::simplified(path).display())]
    Json {
        path: std::path::PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid package name '{name}'")]
    Name { name: String },
    #[error("installed manifest failed at '{}': {source}", dunce::simplified(path).display())]
    Manifest {
        path: std::path::PathBuf,
        #[source]
        source: Box<crate::Error>,
    },
    #[error("'{name}' requires the hook executor for uninstall")]
    Hooks { name: String },
    #[error("the installation root is busy")]
    Busy,
    #[error("'{name}' is already installed")]
    AlreadyInstalled { name: String },
    #[error("'{name}' is not installed")]
    NotInstalled { name: String },
    #[error("version '{version}' is not retained for '{name}'")]
    VersionNotRetained { name: String, version: String },
    #[error("custom shim '{name}' is not registered")]
    ShimNotFound { name: String },
    #[error("'{name}' has unfinished operation recovery and cannot be used yet")]
    RecoveryPending { name: String },
    #[error("'{name}' is required by {}", dependents.join(", "))]
    RequiredBy {
        name: String,
        dependents: Vec<String>,
    },
    #[error("'{name}' is held and cannot be updated")]
    Held { name: String },
    #[error("dependency '{name}' changed or is unavailable")]
    DependencyChanged { name: String },
    #[error("package scope for '{name}' differs from the operation scope")]
    ScopeMismatch { name: String },
}
