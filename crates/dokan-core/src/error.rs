use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bucket '{name}' is unavailable after refresh")]
    BucketUnavailable { name: String },
    #[error("cached search metadata for '{package}': {message}")]
    CachedSearchDiagnostic { package: String, message: String },

    #[error("invalid download in manifest field '{field}[{index}]': {source}")]
    InvalidDownload {
        field: String,
        index: usize,
        #[source]
        source: crate::DownloadSourceError,
    },

    #[error(
        "download filename '{filename}' conflicts in field '{field}' between artifacts {first} and {second}"
    )]
    DownloadFilenameConflict {
        field: String,
        filename: String,
        first: usize,
        second: usize,
    },

    #[error("could not read manifest '{}': {source}", dunce::simplified(path).display())]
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

    #[error("invalid package request '{input}'; expected name or bucket/name")]
    InvalidPackageSpec { input: String },

    #[error("invalid bucket name '{name}'")]
    InvalidBucketName { name: String },

    #[error("bucket '{name}' is already registered")]
    DuplicateBucket { name: String },

    #[error("unknown bucket '{name}'")]
    UnknownBucket { name: String },

    #[error("could not read bucket '{}': {source}", dunce::simplified(path).display())]
    ReadBucket {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("bucket path '{}' is not a directory", dunce::simplified(path).display())]
    InvalidBucketDirectory { path: PathBuf },

    #[error("package '{package}' was not found")]
    PackageNotFound { package: String },

    #[error("manifest '{}' is not a file", dunce::simplified(path).display())]
    ManifestNotFile { path: PathBuf },

    #[error("manifest '{}' resolves outside its bucket", dunce::simplified(path).display())]
    ManifestOutsideBucket { path: PathBuf },

    #[error("bucket entry '{}' is a link or reparse point", dunce::simplified(path).display())]
    BucketEntryLink { path: PathBuf },

    #[error("package '{package}' has ambiguous manifests '{}' and '{}'", dunce::simplified(first).display(), dunce::simplified(second).display())]
    AmbiguousManifest {
        package: String,
        first: PathBuf,
        second: PathBuf,
    },

    #[error("catalog exceeds {resource} limit of {limit}")]
    CatalogLimit { resource: &'static str, limit: u64 },

    #[error("invalid search regular expression: {0}")]
    SearchPattern(#[source] regex::Error),

    #[error("could not load package '{package}': {source}")]
    PackageManifest {
        package: String,
        #[source]
        source: Box<Error>,
    },

    #[error("could not plan package '{package}': {source}")]
    PackagePlan {
        package: String,
        #[source]
        source: Box<Error>,
    },

    #[error("dependency cycle: {}", cycle.join(" -> "))]
    DependencyCycle { cycle: Vec<String> },

    #[error("package name '{name}' conflicts between '{first}' and '{second}'")]
    PackageConflict {
        name: String,
        first: String,
        second: String,
    },

    #[error("resolution exceeds {resource} limit of {limit}")]
    ResolutionLimit {
        resource: &'static str,
        limit: usize,
    },

    #[error("invalid digest in manifest field '{field}[{index}]': {source}")]
    InvalidDigest {
        field: String,
        index: usize,
        #[source]
        source: crate::DigestParseError,
    },
}
