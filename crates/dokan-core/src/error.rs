use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not read manifest '{}': {source}", path.display())]
    ReadManifest {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("manifest exceeds maximum size of {limit} bytes")]
    ManifestTooLarge { limit: u64 },

    #[error("manifest must have a non-empty UTF-8 file stem")]
    InvalidName,

    #[error("invalid manifest JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("manifest version must not be empty")]
    EmptyVersion,

    #[error("manifest field '{field}' must contain at least one non-empty string")]
    EmptyStrings { field: String },

    #[error("invalid manifest field '{field}': {reason}")]
    InvalidField { field: String, reason: &'static str },

    #[error("manifest has no download URL for architecture '{}'", architecture.as_str())]
    NoDownloads { architecture: crate::Architecture },

    #[error("manifest field '{field}' has {actual} entries; expected {expected}")]
    FieldCount {
        field: String,
        expected: usize,
        actual: usize,
    },
}
