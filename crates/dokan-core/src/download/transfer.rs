use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use reqwest::{
    StatusCode,
    header::{
        ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, LOCATION,
    },
};
use tokio::{fs::File, io::AsyncWriteExt, time::Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{
    DownloadError, DownloadedArtifact, Downloader, progress::TransferProgress, scheduler::Pending,
};
use crate::{ArtifactVerifier, VerificationError};

const DOWNLOAD_PREFIX: &str = ".dokan-download-";

pub(super) enum Attempt {
    Complete(DownloadedArtifact),
    Redirect(Url),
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
    pub(super) async fn attempt<'a>(
        &self,
        job: Pending<'a>,
        directory: &Path,
        budget: &AtomicU64,
        cancel: &CancellationToken,
    ) -> (Pending<'a>, Result<Attempt, DownloadError>) {
        tracing::trace!("Sending download request");
        let request = self.request(&job, directory, budget, cancel).await;
        (job, request)
    }

    /// Validate each response and settle writes before reporting a transfer outcome.
    async fn request(
        &self,
        job: &Pending<'_>,
        directory: &Path,
        budget: &AtomicU64,
        cancel: &CancellationToken,
    ) -> Result<Attempt, DownloadError> {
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
        request = request.header(ACCEPT_ENCODING, "identity");

        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            response = request.send() => response.map_err(http_error)?,
        };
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
        for encoding in response.headers().get_all(CONTENT_ENCODING) {
            if !encoding.as_bytes().eq_ignore_ascii_case(b"identity") {
                return Err(DownloadError::Response {
                    reason: "encoded response is unsupported; request identity encoding",
                });
            }
        }

        let length = match response.headers().get(CONTENT_LENGTH) {
            Some(value) => Some(
                value
                    .to_str()
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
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

        // Temp creation is blocking filesystem work. Use a bounded worker rather
        // than opening files in the async network poller. No user basename is
        // used as a write destination; every attempt gets a unique private name.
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
        let mut file = File::from_std(file);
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
        let owned_file = if owned {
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

fn reserve_bytes(budget: &AtomicU64, count: u64, limit: u64) -> Result<(), DownloadError> {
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

fn http_error(source: reqwest::Error) -> DownloadError {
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
