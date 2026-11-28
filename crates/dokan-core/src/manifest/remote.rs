use std::time::Duration;

use futures_util::StreamExt;
use url::Url;

use crate::{CancellationToken, Error, LoadedManifest, PackageSpec};

/// Fetch a bounded HTTP(S) manifest. Redirects are rejected rather than followed implicitly.
pub async fn load_remote(
    input: &str,
    cancel: &CancellationToken,
) -> Result<LoadedManifest, RemoteManifestError> {
    if input.trim() != input
        || input
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b'\\')
    {
        return Err(RemoteManifestError::InvalidUrl);
    }
    let url = Url::parse(input).map_err(|_| RemoteManifestError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(RemoteManifestError::UnsupportedScheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RemoteManifestError::CredentialsNotSupported);
    }
    let name = manifest_name(&url)?;
    let client = reqwest::Client::builder()
        .tls_backend_native()
        .tls_version_min(reqwest::tls::Version::TLS_1_2)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .user_agent(concat!("dokan/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| RemoteManifestError::Client)?;
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteManifestError::Cancelled),
        response = client.get(url).send() => response.map_err(|_| RemoteManifestError::Request)?,
    };
    if response.status().is_redirection() {
        return Err(RemoteManifestError::RedirectsUnsupported);
    }
    if response.status() != reqwest::StatusCode::OK {
        return Err(RemoteManifestError::Status {
            code: response.status().as_u16(),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > super::MAX_MANIFEST_BYTES)
    {
        return Err(RemoteManifestError::TooLarge {
            limit: super::MAX_MANIFEST_BYTES,
        });
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteManifestError::Cancelled),
        chunk = stream.next() => chunk,
    } {
        let chunk = chunk.map_err(|_| RemoteManifestError::Request)?;
        if bytes.len().saturating_add(chunk.len()) as u64 > super::MAX_MANIFEST_BYTES {
            return Err(RemoteManifestError::TooLarge {
                limit: super::MAX_MANIFEST_BYTES,
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    LoadedManifest::from_slice(&name, &bytes).map_err(RemoteManifestError::Manifest)
}

fn manifest_name(url: &Url) -> Result<String, RemoteManifestError> {
    let segment = url
        .path_segments()
        .and_then(Iterator::last)
        .filter(|segment| !segment.is_empty())
        .ok_or(RemoteManifestError::InvalidName)?;
    let decoded = percent_encoding::percent_decode_str(segment)
        .decode_utf8()
        .map_err(|_| RemoteManifestError::InvalidName)?;
    let (stem, extension) = decoded
        .rsplit_once('.')
        .ok_or(RemoteManifestError::InvalidName)?;
    if !extension.eq_ignore_ascii_case("json") {
        return Err(RemoteManifestError::InvalidName);
    }
    let package: PackageSpec = stem.parse().map_err(|_| RemoteManifestError::InvalidName)?;
    if package.bucket().is_some() {
        return Err(RemoteManifestError::InvalidName);
    }
    Ok(package.name().to_owned())
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteManifestError {
    #[error("manifest URL is invalid")]
    InvalidUrl,
    #[error("remote manifests must use HTTP or HTTPS")]
    UnsupportedScheme,
    #[error("manifest URLs with embedded credentials are not supported")]
    CredentialsNotSupported,
    #[error("remote manifest URL must end in a valid package name and .json")]
    InvalidName,
    #[error("cannot construct the remote manifest HTTP client")]
    Client,
    #[error("remote manifest request failed")]
    Request,
    #[error("remote manifest request returned HTTP {code}")]
    Status { code: u16 },
    #[error("remote manifest redirects are not supported")]
    RedirectsUnsupported,
    #[error("remote manifest exceeds the {limit}-byte limit")]
    TooLarge { limit: u64 },
    #[error("remote manifest request was cancelled")]
    Cancelled,
    #[error(transparent)]
    Manifest(#[from] Error),
}
