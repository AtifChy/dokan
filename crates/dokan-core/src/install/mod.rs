//! Portable installation with explicit dependency graphs and owned native commands.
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
mod shim_wrappers;
mod shims;
mod state;
mod uninstall;
mod update;
mod work;

/// Create an `ensure` helper directory under the package's explicitly owned roots.
pub(crate) fn ensure_hook_directory(
    path: &std::path::Path,
    roots: &[(std::path::PathBuf, std::path::PathBuf)],
) -> Result<std::path::PathBuf, StateError> {
    fs::ensure_scoped_directory(path, roots)
}

pub use custom_shims::CustomShim;
pub use engine::{
    InstallError, InstallOptions, InstallRecipe, PackageInstallResult, PortableInstaller,
};
pub use environment::{EnvironmentChange, UserEnvironment};
pub use graph::{InstallBatchReport, InstallPackageOutcome, InstallPackageResult, InstallRequest};
pub use integrations::{InstalledModule, InstalledShortcut, IntegrationTargets};
pub use persist::{PersistKind, PersistMapping};
pub use progress::{
    InstallPackageEvent, InstallPackageObserver, InstallPhase, InstallPhaseObserver,
};
pub use shims::{InstalledShim, SHIM_CONFIG_LIMIT, SHIM_LAUNCHER_FILE};
pub use state::{InstallStore, InstalledPackage, InstalledRecord};
pub use uninstall::{UninstallBatchReport, UninstallPackageResult};
pub use update::{
    CleanupPackageResult, CleanupReport, UpdateBatchReport, UpdateOptions, UpdatePackageOutcome,
    UpdatePackageResult, UpdateRequest, UpdateSkipReason,
};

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
}
