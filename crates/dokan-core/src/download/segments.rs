use std::{
    io::{self, Read, Seek, SeekFrom},
    sync::atomic::AtomicU64,
    time::Instant,
};

use reqwest::{
    StatusCode,
    header::{
        ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderMap, HeaderValue, IF_RANGE, RANGE,
    },
};
use tempfile::TempPath;
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

use super::{
    DownloadError, DownloadSegment, DownloadSegments, DownloadState, DownloadedArtifact,
    Downloader,
    progress::UPDATE_INTERVAL,
    scheduler::Pending,
    transfer::{http_error, reserve_bytes, validate_encoding},
};
use crate::{ArtifactVerification, ArtifactVerifier, VerificationError, VerificationOutcome};

const SPLIT_THRESHOLD: u64 = 10 * 1024 * 1024;

#[derive(PartialEq, Eq)]
pub(super) enum PartOutcome {
    Complete,
    Unsupported,
}

pub(super) struct Segmented {
    file: Mutex<SegmentFile>,
    path: TempPath,
    size: u64,
    count: usize,
    validator: Option<HeaderValue>,
    pub(super) cancel: CancellationToken,
}

struct SegmentFile {
    file: File,
    position: u64,
    segments: DownloadSegments,
    last_event: Instant,
}

impl Segmented {
    /// Select large, known representations that can be checked for consistency.
    pub(super) fn eligible(
        job: &Pending<'_>,
        headers: &HeaderMap,
        size: u64,
        max_segments: usize,
    ) -> Option<Option<HeaderValue>> {
        if size <= SPLIT_THRESHOLD
            || max_segments < 2
            || headers
                .get(ACCEPT_RANGES)
                .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"none"))
        {
            return None;
        }
        let validator = strong_etag(headers).cloned();
        (validator.is_some()
            || job
                .request
                .artifact
                .verification
                .expected_digest()
                .is_some())
        .then_some(validator)
    }

    /// Divide the artifact evenly so all workers write disjoint ranges.
    pub(super) fn new(
        file: File,
        path: TempPath,
        size: u64,
        max_segments: usize,
        validator: Option<HeaderValue>,
        cancel: &CancellationToken,
    ) -> Self {
        let count = part_count(size, max_segments);
        let entries = std::array::from_fn(|part| {
            let total = if part < count {
                boundary(size, count, part + 1) - boundary(size, count, part)
            } else {
                0
            };
            DownloadSegment { bytes: 0, total }
        });
        Self {
            file: Mutex::new(SegmentFile {
                file,
                position: 0,
                segments: DownloadSegments { entries, count },
                last_event: Instant::now(),
            }),
            path,
            size,
            count,
            validator,
            cancel: cancel.child_token(),
        }
    }

    /// Return the number of requests the scheduler must settle for this artifact.
    pub(super) fn part_count(&self) -> usize {
        self.count
    }

    /// Show the empty ranges before any response starts providing bytes.
    pub(super) fn announce(&mut self, downloader: &Downloader, job: &Pending<'_>) {
        downloader.notify(
            job,
            DownloadState::ReceivingSegments {
                segments: self.file.get_mut().segments,
            },
        );
    }

    /// Validate and stream one range, serializing only the output seek and write.
    pub(super) async fn fetch(
        &self,
        downloader: &Downloader,
        job: &Pending<'_>,
        part: usize,
        budget: &AtomicU64,
    ) -> Result<PartOutcome, DownloadError> {
        let count = self.part_count();
        let start = boundary(self.size, count, part);
        let end = boundary(self.size, count, part + 1) - 1;
        let mut response = downloader
            .send(job, &self.cancel, |request| {
                let request = request.header(RANGE, format!("bytes={start}-{end}"));
                if let Some(validator) = &self.validator {
                    return request.header(IF_RANGE, validator.clone());
                }
                request
            })
            .await?;
        let status = response.status();
        if matches!(status, StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE)
            || status.is_redirection()
        {
            // A single-stream fallback follows redirects under the normal policy.
            return Ok(PartOutcome::Unsupported);
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(DownloadError::Response {
                reason: "expected 206 for a byte range",
            });
        }
        validate_encoding(response.headers())?;
        validate_range(
            response.headers(),
            start,
            end,
            self.size,
            self.validator.as_ref(),
        )?;

        let mut offset = start;
        loop {
            let chunk = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(DownloadError::Cancelled),
                chunk = response.chunk() => chunk.map_err(http_error)?,
            };
            let Some(chunk) = chunk else { break };
            if chunk.len() as u64 > end + 1 - offset {
                return Err(DownloadError::Response {
                    reason: "body exceeds requested byte range",
                });
            }
            for bytes in chunk.chunks(64 * 1024) {
                let mut output = self.file.lock().await;
                if self.cancel.is_cancelled() {
                    return Err(DownloadError::Cancelled);
                }
                let count = bytes.len() as u64;
                reserve_bytes(budget, count, downloader.options.max_total_bytes)?;
                if output.position != offset {
                    output
                        .file
                        .seek(SeekFrom::Start(offset))
                        .await
                        .map_err(|source| DownloadError::File {
                            operation: "seek",
                            source,
                        })?;
                }
                output
                    .file
                    .write_all(bytes)
                    .await
                    .map_err(|source| DownloadError::File {
                        operation: "write",
                        source,
                    })?;
                offset += count;
                output.position = offset;
                output.segments.entries[part].bytes += count;
                if downloader.observer.is_some() && output.last_event.elapsed() >= UPDATE_INTERVAL {
                    output.last_event = Instant::now();
                    downloader.notify(
                        job,
                        DownloadState::ReceivingSegments {
                            segments: output.segments,
                        },
                    );
                }
            }
        }
        if offset != end + 1 {
            return Err(DownloadError::Response {
                reason: "body ended before the requested byte range was complete",
            });
        }
        Ok(PartOutcome::Complete)
    }

    /// Settle writes before cleaning up or verifying the exact file handed downstream.
    pub(super) async fn finish(
        self,
        downloader: &Downloader,
        job: &Pending<'_>,
        outcome: Result<PartOutcome, DownloadError>,
        cancel: &CancellationToken,
    ) -> Result<Option<DownloadedArtifact>, DownloadError> {
        let SegmentFile {
            mut file, segments, ..
        } = self.file.into_inner();
        let flush = file.flush().await;
        let file = file.into_std().await;
        let outcome = outcome?;
        flush.map_err(|source| DownloadError::File {
            operation: "flush",
            source,
        })?;
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        if outcome == PartOutcome::Unsupported {
            if segments.as_slice().iter().any(|segment| segment.bytes != 0) {
                return Err(DownloadError::Response {
                    reason: "server stopped honoring ranges after the transfer started",
                });
            }
            return Ok(None);
        }

        downloader.notify(job, DownloadState::ReceivingSegments { segments });
        let requirement = job.request.artifact.verification.clone();
        let expected = requirement.expected_digest().cloned();
        let worker_cancel = cancel.clone();
        let size = self.size;
        let (file, verification) = tokio::task::spawn_blocking(move || {
            // Keep the cleanup guard with the handle even if the caller drops the future.
            let path = self.path;
            let mut file = file;
            let result = verify_file(&mut file, &requirement, size, &worker_cancel);
            result.map(|verification| ((file, path), verification))
        })
        .await
        .map_err(DownloadError::Worker)??;
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let (file, path) = file;
        Ok(Some(DownloadedArtifact {
            path,
            filename: job.request.artifact.source.filename().to_owned(),
            verification,
            owned_file: downloader.owned_inputs.then_some(file),
            expected,
        }))
    }
}

/// Use one range per started 10 MiB, capped by the configured segment limit.
fn part_count(size: u64, max_segments: usize) -> usize {
    (size.div_ceil(SPLIT_THRESHOLD).min(max_segments as u64) as usize).max(1)
}

/// Distribute any remainder across the first ranges without multiplying size.
fn boundary(size: u64, count: usize, index: usize) -> u64 {
    let (count, index) = (count as u64, index as u64);
    size / count * index + index.min(size % count)
}

/// Accept only strong entity tags that can be sent as an If-Range validator.
fn strong_etag(headers: &HeaderMap) -> Option<&HeaderValue> {
    let mut values = headers.get_all(ETAG).iter();
    let value = values.next()?;
    let bytes = value.as_bytes();
    let opaque = bytes.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    (values.next().is_none()
        && opaque
            .iter()
            .all(|byte| matches!(byte, 0x21 | 0x23..=0x7e | 0x80..=0xff)))
    .then_some(value)
}

/// Match the requested interval, representation size and any returned validator.
fn validate_range(
    headers: &HeaderMap,
    start: u64,
    end: u64,
    size: u64,
    validator: Option<&HeaderValue>,
) -> Result<(), DownloadError> {
    let mut values = headers.get_all(CONTENT_RANGE).iter();
    let parsed = values.next().and_then(|value| {
        let (unit, range) = value.to_str().ok()?.split_once(' ')?;
        let (offsets, size) = range.split_once('/')?;
        let (start, end) = offsets.split_once('-')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        Some((decimal(start)?, decimal(end)?, decimal(size)?))
    });
    if parsed != Some((start, end, size)) || values.next().is_some() {
        return Err(DownloadError::Response {
            reason: "Content-Range does not match the requested bytes",
        });
    }
    if headers
        .get_all(CONTENT_LENGTH)
        .iter()
        .any(|value| value.to_str().ok().and_then(decimal) != Some(end - start + 1))
    {
        return Err(DownloadError::Response {
            reason: "Content-Length does not match the requested bytes",
        });
    }
    if let Some(validator) = validator
        && headers.contains_key(ETAG)
        && strong_etag(headers) != Some(validator)
    {
        return Err(DownloadError::Response {
            reason: "byte range validator changed",
        });
    }
    Ok(())
}

/// Parse the HTTP decimal grammar without accepting an optional plus sign.
pub(super) fn decimal(value: &str) -> Option<u64> {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
}

/// Hash in file order with bounded reads and cancellation between buffers.
fn verify_file(
    file: &mut std::fs::File,
    requirement: &ArtifactVerification,
    size: u64,
    cancel: &CancellationToken,
) -> Result<VerificationOutcome, DownloadError> {
    file.rewind().map_err(|source| DownloadError::File {
        operation: "rewind",
        source,
    })?;
    let mut verifier = ArtifactVerifier::new(requirement, size);
    let mut buffer = [0; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => verifier.update(&buffer[..count])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(source) => {
                return Err(VerificationError::Read {
                    bytes_processed: verifier.bytes_processed(),
                    source,
                }
                .into());
            }
        }
    }
    if verifier.bytes_processed() != size {
        return Err(DownloadError::Response {
            reason: "assembled file length differs from its byte ranges",
        });
    }
    Ok(verifier.finish()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_scale_with_size_and_cover_every_byte() {
        for (size, count) in [
            (SPLIT_THRESHOLD + 1, 2),
            (2 * SPLIT_THRESHOLD, 2),
            (2 * SPLIT_THRESHOLD + 1, 3),
            (3 * SPLIT_THRESHOLD + 1, 4),
            (4 * SPLIT_THRESHOLD + 1, 5),
            (u64::MAX, 5),
        ] {
            assert_eq!(part_count(size, 5), count);
            assert_eq!(boundary(size, count, 0), 0);
            assert_eq!(boundary(size, count, count), size);
            for part in 0..count {
                let length = boundary(size, count, part + 1) - boundary(size, count, part);
                assert!((size / count as u64..=size.div_ceil(count as u64)).contains(&length));
            }
        }
        assert_eq!(part_count(u64::MAX, 1), 1);
        assert_eq!(part_count(15 * SPLIT_THRESHOLD, 16), 15);
        assert_eq!(part_count(20 * SPLIT_THRESHOLD, 16), 16);
    }
}
