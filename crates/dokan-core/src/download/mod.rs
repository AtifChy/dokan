//! Native HTTP(S) transfers into disposable owned temporary files.
//! No cache publication, installation, retry/resume, or script execution.

mod progress;
mod scheduler;
mod segments;
mod transfer;

use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub use progress::{
    DownloadEvent, DownloadObserver, DownloadSegment, DownloadSegments, DownloadState,
};
use reqwest::{Client, header::HeaderMap};
use tempfile::TempPath;

use crate::{ArtifactPlan, VerificationError, VerificationOutcome};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxyPolicy {
    #[default]
    System,
    Disabled,
}

/// Limits apply to one batch; a Downloader permits one batch at a time.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Global active request limit, including each request for a segmented file.
    pub max_active_files: usize,
    /// Maximum byte-range parts for one eligible file. Use 1 to disable splitting.
    pub max_segments: usize,
    /// Across all ports/schemes for the same normalized URL hostname.
    pub max_requests_per_host: usize,
    pub max_artifacts: usize,
    pub max_artifact_bytes: u64,
    /// Counts accepted body bytes even for failed transfers; never refunded.
    pub max_total_bytes: u64,
    pub max_redirects: usize,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    /// Network deadline starts on first dispatch, includes redirected queue waits.
    /// Filesystem operations must settle before a cancelled worker can return.
    pub artifact_timeout: Duration,
    pub proxy: ProxyPolicy,
    /// Optional HTTP(S) proxy URL. Cannot be combined with ProxyPolicy::Disabled.
    pub proxy_url: Option<String>,
    /// Optional custom User-Agent header value.
    pub user_agent: Option<String>,
    /// Safe full-restart retries for transient transport or 429/5xx errors (max 3).
    pub max_retries: usize,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            max_active_files: 10,
            max_segments: progress::DEFAULT_DOWNLOAD_SEGMENTS,
            max_requests_per_host: progress::DEFAULT_DOWNLOAD_SEGMENTS,
            max_artifacts: 4096,
            max_artifact_bytes: 4 * 1024 * 1024 * 1024, // 4 GiB
            max_total_bytes: 16 * 1024 * 1024 * 1024,   // 16 GiB
            max_redirects: 5,
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            artifact_timeout: Duration::from_secs(15 * 60),
            proxy: ProxyPolicy::System,
            proxy_url: None,
            user_agent: None,
            max_retries: 0,
        }
    }
}

/// Headers are explicit operation inputs, not implicitly read from a manifest.
/// Cross-origin redirects permanently drop custom headers for that transfer.
/// Use download_headers to construct validated names and values.
pub struct DownloadRequest<'a> {
    pub artifact: &'a ArtifactPlan<'a>,
    pub headers: HeaderMap,
    /// Optional package identity for progress, independent of the download URL.
    pub package: Option<&'a str>,
}

impl<'a> DownloadRequest<'a> {
    pub fn new(artifact: &'a ArtifactPlan<'a>) -> Self {
        Self {
            artifact,
            headers: HeaderMap::new(),
            package: None,
        }
    }
}

/// Owns a completed temporary artifact. Dropping it attempts to delete its file.
/// This is not a cache entry or a durable installation record. The caller must
/// keep the directory private and the bytes stable until extraction/publication.
#[derive(Debug)]
pub struct DownloadedArtifact {
    path: TempPath,
    filename: String,
    verification: VerificationOutcome,
    pub(crate) owned_file: Option<std::fs::File>,
    pub(crate) expected: Option<crate::ExpectedDigest>,
}

impl DownloadedArtifact {
    /// Consume an internal protected transfer without reopening its pathname.
    pub(crate) fn into_owned(self) -> Option<crate::owned_artifact::OwnedArtifact> {
        Some(crate::owned_artifact::OwnedArtifact {
            file: self.owned_file?,
            guard: None,
            temporary: Some(self.path),
            expected: self.expected,
            verification: self.verification,
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn filename(&self) -> &str {
        &self.filename
    }
    pub fn verification(&self) -> &VerificationOutcome {
        &self.verification
    }
    /// Transfer temporary ownership of the file to the caller.
    pub fn into_temp_path(self) -> TempPath {
        self.path
    }
}

/// One result per input, returned in input order regardless of completion order.
/// A failure never drops another artifact's result or cancels independent work.
#[derive(Debug)]
pub struct DownloadResult {
    pub index: usize,
    pub result: Result<DownloadedArtifact, DownloadError>,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadSetupError {
    #[error("invalid download options: {reason}")]
    InvalidOptions { reason: &'static str },

    #[error("cannot construct HTTP client: {0}")]
    Client(#[source] reqwest::Error),

    #[error("batch has {actual} artifacts; limit is {limit}")]
    TooManyArtifacts { actual: usize, limit: usize },

    #[error("cannot use temporary download directory '{}': {source}", dunce::simplified(path).display())]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("download cancelled")]
    Cancelled,

    #[error("artifact network deadline expired")]
    Deadline,

    #[error("invalid request headers: {reason}")]
    Headers { reason: &'static str },

    #[error("HTTP transfer failed: {0}")]
    Http(#[source] reqwest::Error),

    #[error("unexpected HTTP status {code}; expected 200")]
    Status { code: u16 },

    #[error("invalid HTTP response: {reason}")]
    Response { reason: &'static str },

    #[error("redirect rejected: {reason}")]
    Redirect { reason: &'static str },

    #[error("batch exceeded its {limit}-byte body budget")]
    TotalBytes { limit: u64 },

    #[error("artifact integrity check failed: {0}")]
    Verification(#[from] VerificationError),

    #[error("cannot {operation} temporary artifact: {source}")]
    File {
        operation: &'static str,
        #[source]
        source: io::Error,
    },

    #[error("temporary worker failed: {0}")]
    Worker(#[source] tokio::task::JoinError),
}

/// Reusable connection pool with explicit transport policy. Run inside Tokio.
/// No Clone implementation: &mut download_batch prevents overlapping batches
/// from multiplying this instance's concurrency limits.
pub struct Downloader {
    client: Client,
    options: DownloadOptions,
    observer: Option<DownloadObserver>,
    pub(crate) owned_inputs: bool,
}

impl Downloader {
    /// Observe dispatched transfers without changing their scheduling or error handling.
    /// Callbacks run synchronously and must return promptly without blocking or panicking.
    /// Dropping the batch future can interrupt notifications before a terminal event.
    pub fn set_observer(&mut self, observer: Option<DownloadObserver>) {
        self.observer = observer;
    }

    pub fn new(options: DownloadOptions) -> Result<Self, DownloadSetupError> {
        let invalid = |reason| DownloadSetupError::InvalidOptions { reason };

        if [
            options.max_active_files,
            options.max_requests_per_host,
            options.max_artifacts,
        ]
        .contains(&0)
        {
            return Err(invalid("concurrency and artifact limits must be positive"));
        }

        let timeouts = [
            options.connect_timeout,
            options.read_timeout,
            options.artifact_timeout,
        ];
        if timeouts.iter().any(Duration::is_zero) {
            return Err(invalid("timeouts must be positive"));
        }

        let now = std::time::Instant::now();
        if timeouts.iter().any(|t| now.checked_add(*t).is_none()) {
            return Err(invalid("timeout is too large"));
        }

        if options.max_segments == 0 || options.max_segments > progress::MAX_DOWNLOAD_SEGMENTS {
            return Err(invalid("max_segments must be between 1 and 16"));
        }
        if options.max_retries > 3 {
            return Err(invalid("max_retries cannot exceed 3"));
        }
        if options.proxy == ProxyPolicy::Disabled && options.proxy_url.is_some() {
            return Err(invalid("proxy_url conflicts with ProxyPolicy::Disabled"));
        }
        let user_agent = match options.user_agent.as_deref() {
            Some(value) => {
                if value.trim().is_empty() {
                    return Err(invalid("user_agent must not be empty"));
                }
                reqwest::header::HeaderValue::from_str(value)
                    .map_err(|_| invalid("user_agent contains invalid header bytes"))?
            }
            None => reqwest::header::HeaderValue::from_static(concat!(
                "dokan/",
                env!("CARGO_PKG_VERSION")
            )),
        };

        let mut builder = Client::builder()
            .tls_backend_native()
            .tls_version_min(reqwest::tls::Version::TLS_1_2)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(options.connect_timeout)
            .read_timeout(options.read_timeout)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .user_agent(user_agent);
        if options.proxy == ProxyPolicy::Disabled {
            builder = builder.no_proxy();
        } else if let Some(proxy_url) = options.proxy_url.as_deref() {
            let parsed = url::Url::parse(proxy_url)
                .map_err(|_| invalid("proxy_url must be a valid HTTP(S) URL"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(invalid("proxy_url scheme must be http or https"));
            }
            let proxy = reqwest::Proxy::all(proxy_url).map_err(DownloadSetupError::Client)?;
            builder = builder.proxy(proxy);
        }

        let client = builder.build().map_err(DownloadSetupError::Client)?;

        Ok(Self {
            client,
            options,
            observer: None,
            owned_inputs: false,
        })
    }
}
