use std::io;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("invalid progress template: {0}")]
    Progress(#[from] dokan_terminal::ProgressError),

    #[error(transparent)]
    Logging(#[from] crate::logging::LoggingError),

    #[error(transparent)]
    Core(Box<dokan_core::Error>),

    #[error(transparent)]
    Bucket(Box<dokan_core::BucketError>),

    #[error(transparent)]
    State(Box<dokan_core::StateError>),

    #[error(transparent)]
    Cache(Box<dokan_core::CacheError>),

    #[error(transparent)]
    DownloadSetup(Box<dokan_core::DownloadSetupError>),

    #[error(transparent)]
    RemoteManifestFetch(Box<dokan_core::RemoteManifestError>),

    #[error(transparent)]
    Install(Box<dokan_core::InstallError>),

    #[error(transparent)]
    SelfUpdate(Box<dokan_core::self_update::Error>),

    #[error(transparent)]
    Config(#[from] dokan_core::config::ConfigError),

    #[error(transparent)]
    Worker(#[from] tokio::task::JoinError),

    #[error("unsupported option: {0}")]
    UnsupportedOption(&'static str),

    #[cfg(windows)]
    #[error("cannot use PowerShell executable '{}': {source}", dunce::simplified(path).display())]
    PowerShellEngine {
        path: std::path::PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("installed package names must be UTF-8")]
    NonTextPackageName,

    #[error("{count} package operations failed")]
    Partial { count: usize },

    #[error("{count} downloads failed")]
    DownloadFailures { count: usize },

    #[error(transparent)]
    Io(#[from] io::Error),

    #[error("could not serialize JSON output: {0}")]
    Json(#[from] serde_json::Error),

    #[error("This command is not implemented yet. No operation was performed.")]
    CommandNotImplemented,

    #[error("could not determine a root. Supply --root or DOKAN_ROOT")]
    MissingRoot,

    #[error("configuration setting '{0}' is not set")]
    ConfigSettingNotSet(String),

    #[error("cannot determine the global root. Set DOKAN_GLOBAL_ROOT")]
    MissingGlobalRoot,

    #[error("you need admin rights to {action} global apps")]
    AdminRequired { action: &'static str },

    #[error("remote manifest URLs are not supported.")]
    RemoteManifest,

    #[error("invalid create URL: {0}")]
    CreateUrl(String),

    #[error("interactive input is required to create a manifest")]
    CreateInteractive,

    #[error("invalid app name '{0}'")]
    CreateName(String),

    #[error("manifest version must not be empty")]
    CreateVersion,

    #[error("invalid selection '{selection}'")]
    CreateSelection { selection: String },

    #[error("invalid manifest cookie header values")]
    InvalidDownloadCookie,

    #[error("internal download result did not match its request")]
    DownloadState,

    #[error("package '{0}' does not declare a homepage")]
    HomepageMissing(String),

    #[error("package '{package}' has an invalid homepage URL: {reason}")]
    InvalidHomepage { package: String, reason: String },

    #[error("package names must be UTF-8")]
    PackageNameEncoding,

    #[error("one or more bucket refreshes failed")]
    BucketRefreshFailed,

    #[error("one or more manifests could not be read")]
    IncompleteSearch,

    #[error("shim '{0}' was not found")]
    ShimNotFound(String),

    #[error("invalid shim pattern '{0}'")]
    InvalidShimPattern(String),

    #[error("command target '{target:?}' was not found in the caller PATH")]
    ShimTargetNotFound { target: std::ffi::OsString },

    #[error("custom shim arguments must be valid UTF-8 text without line breaks or NUL")]
    InvalidShimArgument,

    #[error("invalid Scoopfile '{}': {source}", dunce::simplified(path).display())]
    ScoopfileJson {
        path: std::path::PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("Scoopfile exceeds its size or entry-count limit")]
    ScoopfileLimit,
}

impl CliError {
    pub(crate) fn is_broken_pipe(&self) -> bool {
        match self {
            Self::Io(error) => error.kind() == io::ErrorKind::BrokenPipe,
            Self::Json(error) => error.io_error_kind() == Some(io::ErrorKind::BrokenPipe),
            _ => false,
        }
    }
}

macro_rules! impl_boxed_from {
    ($($variant:ident => $ty:ty),+ $(,)?) => {
        $(
            impl From<$ty> for CliError {
                fn from(value: $ty) -> Self {
                    Self::$variant(Box::new(value))
                }
            }
        )+
    };
}

impl_boxed_from! {
    Core => dokan_core::Error,
    Bucket => dokan_core::BucketError,
    State => dokan_core::StateError,
    Cache => dokan_core::CacheError,
    DownloadSetup => dokan_core::DownloadSetupError,
    RemoteManifestFetch => dokan_core::RemoteManifestError,
    Install => dokan_core::InstallError,
    SelfUpdate => dokan_core::self_update::Error,
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    struct FailingWriter(io::ErrorKind);

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn closed_output_pipes_handled_for_text_and_json() {
        let text = CliError::from(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(text.is_broken_pipe());

        let json =
            serde_json::to_writer(FailingWriter(io::ErrorKind::BrokenPipe), &"value").unwrap_err();
        assert!(CliError::from(json).is_broken_pipe());

        let json = serde_json::to_writer(FailingWriter(io::ErrorKind::PermissionDenied), &"value")
            .unwrap_err();
        assert!(!CliError::from(json).is_broken_pipe());
        assert!(!CliError::from(io::Error::from(io::ErrorKind::PermissionDenied)).is_broken_pipe());
    }

    #[test]
    fn core_read_errors_are_not_treated_as_closed_output_pipes() {
        let error = dokan_core::Error::ReadManifest {
            path: "manifest.json".into(),
            source: io::Error::from(io::ErrorKind::BrokenPipe),
        };
        assert!(!CliError::from(error).is_broken_pipe());
    }
}
