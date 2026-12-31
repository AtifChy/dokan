use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use reqwest::{
    Response, StatusCode,
    header::{
        ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, LOCATION,
    },
};
use tempfile::TempPath;
use tokio::{fs::File, io::AsyncWriteExt, time::Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{
    DownloadError, DownloadedArtifact, Downloader, progress::TransferProgress, scheduler::Pending,
    segments::Segmented,
};
use crate::{ArtifactVerifier, VerificationError};

const DOWNLOAD_PREFIX: &str = ".dokan-download-";

pub(super) enum Attempt {
    Complete(DownloadedArtifact),
    Redirect(Url),
    Split(Arc<Segmented>),
    FullFallback,
}

pub(super) fn validate_headers(headers: &HeaderMap) -> Result<(), DownloadError> {
    let bad = |reason| DownloadError::Headers { reason };

    if headers.len() > 64
        || headers
            .iter()
            .map(|(name, value)| name.as_str().len().saturating_add(value.as_bytes().len()))
            .fold(0usize, usize::saturating_add)
            > 16 * 1024
    {
        return Err(bad(
            "at most 64 fields and 16 KiB of custom headers are supported",
        ));
    }

    for name in [
        "range",
        "if-range",
        "host",
        "content-length",
        "transfer-encoding",
        "accept-encoding",
        "connection",
        "proxy-authorization",
        "proxy-connection",
        "upgrade",
        "te",
        "trailer",
    ] {
        if headers.contains_key(name) {
            return Err(bad("transport-controlled headers cannot be overridden"));
        }
    }

    Ok(())
}

impl Downloader {
    /// Validate a full response and decide whether to stream it or split it.
    pub(super) async fn request(
        &self,
        job: &Pending<'_>,
        directory: &Path,
        budget: &AtomicU64,
        cancel: &CancellationToken,
        allow_split: bool,
    ) -> Result<Attempt, DownloadError> {
        let mut response = self.send(job, cancel, |request| request).await?;
        if matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            if job.redirects >= self.options.max_redirects {
                return Err(DownloadError::Redirect {
                    reason: "redirect limit exceeded",
                });
            }

            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(DownloadError::Redirect {
                    reason: "missing or non-text Location",
                })?;

            let url = redirect_target(&job.url, location)?;
            return Ok(Attempt::Redirect(url));
        }

        if response.status() != StatusCode::OK {
            return Err(DownloadError::Status {
                code: response.status().as_u16(),
            });
        }
        if response.headers().contains_key(CONTENT_RANGE) {
            return Err(DownloadError::Response {
                reason: "unsolicited Content-Range on full-file transfer",
            });
        }
        validate_encoding(response.headers())?;

        let length = match response.headers().get(CONTENT_LENGTH) {
            Some(value) => Some(
                value
                    .to_str()
                    .ok()
                    .and_then(super::segments::decimal)
                    .ok_or(DownloadError::Response {
                        reason: "invalid Content-Length",
                    })?,
            ),
            None => None,
        };
        if length.is_some_and(|length| length > self.options.max_artifact_bytes) {
            return Err(VerificationError::SizeLimitExceeded {
                limit: self.options.max_artifact_bytes,
            }
            .into());
        }

        if allow_split
            && let Some(size) = length
            && let Some(validator) =
                Segmented::eligible(job, response.headers(), size, self.options.max_segments)
        {
            drop(response);
            let (file, path) = self.temporary_file(directory).await?;
            let mut transfer = Segmented::new(
                file,
                path,
                size,
                self.options.max_segments,
                validator,
                cancel,
            );
            transfer.announce(self, job);
            return Ok(Attempt::Split(Arc::new(transfer)));
        }

        let (mut file, path) = self.temporary_file(directory).await?;
        let mut verifier = ArtifactVerifier::new(
            &job.request.artifact.verification,
            self.options.max_artifact_bytes,
        );
        let mut progress = TransferProgress::new(self.observer.as_ref(), job, length);
        let transfer = self
            .body(
                &mut response,
                &mut file,
                &mut verifier,
                budget,
                cancel,
                &mut progress,
            )
            .await;
        progress.flush();

        // Always settle buffered writes and close before TempPath cleanup, even
        // after cancellation or network failure. This avoids detached async file
        // writes racing Windows removal during orderly token cancellation.
        let flush = file.flush().await;
        let file = file.into_std().await;
        let owned_file = if self.owned_inputs {
            Some(file)
        } else {
            drop(file);
            None
        };

        transfer?;
        flush.map_err(|source| DownloadError::File {
            operation: "flush",
            source,
        })?;

        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        if length.is_some_and(|length| length != verifier.bytes_processed()) {
            return Err(DownloadError::Response {
                reason: "body length differs from Content-Length",
            });
        }
        let verification = verifier.finish()?;

        Ok(Attempt::Complete(DownloadedArtifact {
            path,
            filename: job.request.artifact.source.filename().to_owned(),
            verification,
            owned_file,
            expected: job.request.artifact.verification.expected_digest().cloned(),
        }))
    }

    /// Apply the same headers, deadline and cancellation policy to every request.
    pub(super) async fn send(
        &self,
        job: &Pending<'_>,
        cancel: &CancellationToken,
        configure: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<Response, DownloadError> {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let deadline = job
            .deadline
            .expect("dispatch initialized a network deadline");
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(DownloadError::Deadline);
        }

        let mut request = self.client.get(job.url.as_ref().clone()).timeout(timeout);
        if !job.drop_headers {
            request = request.headers(job.request.headers.clone());
        }
        let request = configure(request.header(ACCEPT_ENCODING, "identity"));
        tracing::trace!("Sending download request");
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DownloadError::Cancelled),
            response = request.send() => response.map_err(http_error),
        }
    }

    /// Open a unique file in the private workspace without using the recipe filename.
    pub(super) async fn temporary_file(
        &self,
        directory: &Path,
    ) -> Result<(File, TempPath), DownloadError> {
        let root = directory.to_owned();
        let owned = self.owned_inputs;
        let temp = tokio::task::spawn_blocking(move || {
            if owned {
                tempfile::Builder::new()
                    .prefix(DOWNLOAD_PREFIX)
                    .make_in(root, |path| {
                        let mut options = std::fs::OpenOptions::new();
                        options.read(true).write(true).create_new(true);
                        crate::owned_artifact::protect(&mut options);
                        options.open(path)
                    })
            } else {
                tempfile::Builder::new()
                    .prefix(DOWNLOAD_PREFIX)
                    .tempfile_in(root)
            }
        })
        .await
        .map_err(DownloadError::Worker)?
        .map_err(|source| DownloadError::File {
            operation: "create",
            source,
        })?;
        let (file, path) = temp.into_parts();
        Ok((File::from_std(file), path))
    }

    /// Stream response chunks while preserving cancellation and progress accounting.
    async fn body(
        &self,
        response: &mut reqwest::Response,
        file: &mut File,
        verifier: &mut ArtifactVerifier<'_>,
        budget: &AtomicU64,
        cancel: &CancellationToken,
        progress: &mut TransferProgress<'_>,
    ) -> Result<(), DownloadError> {
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                chunk = response.chunk() => chunk.map_err(http_error)?,
            };
            let Some(chunk) = chunk else { return Ok(()) };

            self.write_chunk(&chunk, file, verifier, budget, cancel, progress)
                .await?;
        }
    }

    /// Hash and write bounded slices before advancing their observed byte count.
    async fn write_chunk(
        &self,
        chunk: &[u8],
        file: &mut File,
        verifier: &mut ArtifactVerifier<'_>,
        budget: &AtomicU64,
        cancel: &CancellationToken,
        progress: &mut TransferProgress<'_>,
    ) -> Result<(), DownloadError> {
        // Process each transport chunk in <=64 KiB slices. Hash exactly the
        // bytes written once, even when the transport yields a larger chunk.
        for bytes in chunk.chunks(64 * 1024) {
            if cancel.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            verifier.update(bytes)?;
            reserve_bytes(budget, bytes.len() as u64, self.options.max_total_bytes)?;
            file.write_all(bytes)
                .await
                .map_err(|source| DownloadError::File {
                    operation: "write",
                    source,
                })?;
            progress.advance(bytes.len() as u64);
        }
        Ok(())
    }
}

/// Charge accepted bytes once across all requests in a batch.
pub(super) fn reserve_bytes(
    budget: &AtomicU64,
    count: u64,
    limit: u64,
) -> Result<(), DownloadError> {
    let mut used = budget.load(Ordering::Relaxed);
    loop {
        let next = used
            .checked_add(count)
            .filter(|next| *next <= limit)
            .ok_or(DownloadError::TotalBytes { limit })?;
        match budget.compare_exchange_weak(used, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(()),
            Err(current) => used = current,
        }
    }
}

fn redirect_target(current: &Url, location: &str) -> Result<Url, DownloadError> {
    let mut url = current
        .join(location)
        .map_err(|_| DownloadError::Redirect {
            reason: "invalid location URL",
        })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(DownloadError::Redirect {
            reason: "expected an HTTP(s) host",
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DownloadError::Redirect {
            reason: "embedded credentials are unsupported",
        });
    }
    if current.scheme() == "https" && url.scheme() == "http" {
        return Err(DownloadError::Redirect {
            reason: "HTTPS downgrade is unsupported",
        });
    }
    url.set_fragment(None);
    Ok(url)
}

/// Preserve the representation and byte offsets selected by the HTTP request.
pub(super) fn validate_encoding(headers: &HeaderMap) -> Result<(), DownloadError> {
    for encoding in headers.get_all(CONTENT_ENCODING) {
        if !encoding.as_bytes().eq_ignore_ascii_case(b"identity") {
            return Err(DownloadError::Response {
                reason: "encoded response is unsupported, expected identity encoding",
            });
        }
    }
    Ok(())
}

/// Preserve transport context without exposing a signed request URL.
pub(super) fn http_error(source: reqwest::Error) -> DownloadError {
    // reqwest errors can contain signed URLs. The result index supplies context
    // without echoing URL queries or caller-supplied credentials into diagnostic.
    DownloadError::Http(source.without_url())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_transport_chunks_hash_and_write_each_byte_exactly_once() {
        use sha2::Digest;
        let bytes: Vec<_> = (0..131_073).map(|i| (i % 251) as u8).collect();
        let requirement = crate::ArtifactVerification::Verify {
            expected: crate::ExpectedDigest::Sha256(sha2::Sha256::digest(&bytes).into()),
        };
        let mut verifier = ArtifactVerifier::new(&requirement, bytes.len() as u64);
        let temp = tempfile::tempfile().unwrap();
        let mut file = File::from_std(temp);
        let budget = AtomicU64::new(0);
        let downloader = Downloader::new(super::super::DownloadOptions {
            proxy: super::super::ProxyPolicy::Disabled,
            ..Default::default()
        })
        .unwrap();
        let manifest = crate::LoadedManifest::from_slice(
            "test",
            br#"{"version":"1", "url":"https://example.test/file"}"#,
        )
        .unwrap();
        let plan = manifest.plan(crate::Architecture::X64).unwrap();
        let request = super::super::DownloadRequest::new(&plan.downloads[0]);
        let job = Pending {
            index: 0,
            request: &request,
            url: std::borrow::Cow::Borrowed(request.artifact.source.request_url()),
            drop_headers: false,
            redirects: 0,
            retries: 0,
            deadline: None,
        };
        let mut progress = TransferProgress::new(None, &job, None);
        downloader
            .write_chunk(
                &bytes,
                &mut file,
                &mut verifier,
                &budget,
                &CancellationToken::new(),
                &mut progress,
            )
            .await
            .unwrap();
        file.flush().await.unwrap();
        let mut file = file.into_std().await;
        assert_eq!(
            verifier.finish().unwrap().bytes_processed(),
            bytes.len() as u64
        );
        assert_eq!(budget.load(Ordering::Relaxed), bytes.len() as u64);
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut stored = Vec::new();
        file.read_to_end(&mut stored).unwrap();
        assert_eq!(stored, bytes);
    }

    #[test]
    fn redirects_allow_https_upgrade_but_reject_https_downgrade() {
        let secure = Url::parse("https://example.test/a.zip").unwrap();
        assert!(matches!(
            redirect_target(&secure, "http://example.test/a.zip"),
            Err(DownloadError::Redirect {
                reason: "HTTPS downgrade is unsupported"
            })
        ));
        assert_eq!(
            redirect_target(&secure, "../b.zip#ignored")
                .unwrap()
                .as_str(),
            "https://example.test/b.zip"
        );
        let plain = Url::parse("http://example.test/a.zip").unwrap();
        assert_eq!(
            redirect_target(&plain, "https://example.test/b.zip")
                .unwrap()
                .scheme(),
            "https"
        );
    }
}
