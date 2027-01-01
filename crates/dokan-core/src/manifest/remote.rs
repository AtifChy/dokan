use std::time::Duration;

use futures_util::StreamExt;
use url::Url;

use crate::{CancellationToken, Error, LoadedManifest, PackageSpec};

const MAX_REDIRECTS: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Fetch a bounded HTTP(S) manifest and validate each redirect target.
pub async fn load_remote(
    input: &str,
    cancel: &CancellationToken,
) -> Result<LoadedManifest, RemoteManifestError> {
    let url = document_url(input)?;
    let name = manifest_name(&url)?;
    let bytes = fetch_document(url, super::MAX_MANIFEST_BYTES, cancel).await?;
    LoadedManifest::from_slice(&name, &bytes).map_err(RemoteManifestError::Manifest)
}

/// Validate the original address before any request or manifest name resolution.
pub(crate) fn document_url(input: &str) -> Result<Url, RemoteManifestError> {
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
    Ok(url)
}

/// Share redirect policy, deadline and streaming limits across JSON downloads.
pub(crate) async fn fetch_document(
    url: Url,
    limit: u64,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, RemoteManifestError> {
    let client = reqwest::Client::builder()
        .tls_backend_native()
        .tls_version_min(reqwest::tls::Version::TLS_1_2)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(REQUEST_TIMEOUT)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .user_agent(concat!("dokan/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| RemoteManifestError::Client)?;
    let deadline = tokio::time::Instant::now() + REQUEST_TIMEOUT;
    let mut current = url;
    let mut redirects = 0;
    let response = loop {
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(RemoteManifestError::Cancelled),
            result = tokio::time::timeout_at(deadline, client.get(current.clone()).send()) => {
                match result {
                    Ok(Ok(response)) => response,
                    Ok(Err(_)) => return Err(RemoteManifestError::Request),
                    Err(_) => return Err(RemoteManifestError::Timeout),
                }
            },
        };
        if !is_redirect(response.status()) {
            break response;
        }
        if redirects >= MAX_REDIRECTS {
            return Err(RemoteManifestError::RedirectLimit {
                limit: MAX_REDIRECTS,
            });
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(RemoteManifestError::InvalidRedirect)?;
        current = redirect_target(&current, location)?;
        redirects += 1;
    };
    if response.status() != reqwest::StatusCode::OK {
        return Err(RemoteManifestError::Status {
            code: response.status().as_u16(),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(RemoteManifestError::TooLarge { limit });
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = tokio::select! {
        _ = cancel.cancelled() => return Err(RemoteManifestError::Cancelled),
        result = tokio::time::timeout_at(deadline, stream.next()) => {
            match result {
                Ok(chunk) => chunk,
                Err(_) => return Err(RemoteManifestError::Timeout),
            }
        },
    } {
        let chunk = chunk.map_err(|_| RemoteManifestError::Request)?;
        if bytes.len().saturating_add(chunk.len()) as u64 > limit {
            return Err(RemoteManifestError::TooLarge { limit });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn is_redirect(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::MOVED_PERMANENTLY
            | reqwest::StatusCode::FOUND
            | reqwest::StatusCode::SEE_OTHER
            | reqwest::StatusCode::TEMPORARY_REDIRECT
            | reqwest::StatusCode::PERMANENT_REDIRECT
    )
}

fn redirect_target(current: &Url, location: &str) -> Result<Url, RemoteManifestError> {
    let mut target = current
        .join(location)
        .map_err(|_| RemoteManifestError::InvalidRedirect)?;
    if !matches!(target.scheme(), "http" | "https") || target.host_str().is_none() {
        return Err(RemoteManifestError::InvalidRedirect);
    }
    if !target.username().is_empty() || target.password().is_some() {
        return Err(RemoteManifestError::CredentialsNotSupported);
    }
    if current.scheme() == "https" && target.scheme() == "http" {
        return Err(RemoteManifestError::InsecureRedirect);
    }
    target.set_fragment(None);
    Ok(target)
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
    #[error("remote manifest redirect limit of {limit} was exceeded")]
    RedirectLimit { limit: usize },
    #[error("remote manifest response has an invalid Location header")]
    InvalidRedirect,
    #[error("remote manifest redirect cannot downgrade HTTPS to HTTP")]
    InsecureRedirect,
    #[error("remote manifest request exceeded its time limit")]
    Timeout,
    #[error("remote manifest exceeds the {limit}-byte limit")]
    TooLarge { limit: u64 },
    #[error("remote manifest request was cancelled")]
    Cancelled,
    #[error(transparent)]
    Manifest(#[from] Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_targets_must_remain_http_and_never_downgrade_tls() {
        let secure = Url::parse("https://example.test/app.json").unwrap();
        assert!(matches!(
            redirect_target(&secure, "http://example.test/app.json"),
            Err(RemoteManifestError::InsecureRedirect)
        ));
        assert!(matches!(
            redirect_target(&secure, "https://user:secret@example.test/app.json"),
            Err(RemoteManifestError::CredentialsNotSupported)
        ));
        assert!(matches!(
            redirect_target(&secure, "file:///etc/passwd"),
            Err(RemoteManifestError::InvalidRedirect)
        ));
        assert_eq!(
            redirect_target(&secure, "/next.json#ignored")
                .unwrap()
                .as_str(),
            "https://example.test/next.json"
        );
    }
}
