//! Dependency-free portable installation with owned native command shims.
mod current;
mod engine;
mod fs;
mod shims;
mod state;
pub use engine::{InstallError, InstallOptions, PackageInstallResult, PortableInstaller};
pub use shims::{InstalledShim, SHIM_CONFIG_LIMIT, SHIM_LAUNCHER_FILE, ShimConfig};
pub use state::{InstallStore, InstalledPackage, InstalledRecord};

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("cannot {operation} '{path}': {source}")]
    Io {
        operation: &'static str,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid Dokan state at '{path}': {reason}")]
    Invalid {
        path: std::path::PathBuf,
        reason: &'static str,
    },
    #[error("invalid state JSON at '{path}': {source}")]
    Json {
        path: std::path::PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid package name '{name}'")]
    Name { name: String },
    #[error("the installation root is busy")]
    Busy,
    #[error("'{name}' is already installed. Upgrades are not supported yet")]
    AlreadyInstalled { name: String },
    #[error("'{name}' is not installed")]
    NotInstalled { name: String },
}
