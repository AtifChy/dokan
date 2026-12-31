use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::{DownloadError, DownloadRequest, Downloader, scheduler::Pending};

/// A transfer snapshot identified by its input index within the current batch.
/// Only local filenames and optional caller-supplied package names are exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadEvent<'a> {
    pub index: usize,
    pub filename: &'a str,
    pub package: Option<&'a str>,
    pub state: DownloadState,
}

/// An absolute byte count for one range, in the artifact's byte order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSegment {
    pub bytes: u64,
    pub total: u64,
}

pub(super) const MAX_DOWNLOAD_SEGMENTS: usize = 16;
/// Default segment cap preserves the previous five-range transfer policy.
pub(super) const DEFAULT_DOWNLOAD_SEGMENTS: usize = 5;

/// A bounded snapshot of all the ranges in one artifact, in byte order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSegments {
    pub(super) entries: [DownloadSegment; MAX_DOWNLOAD_SEGMENTS],
    pub(super) count: usize,
}

impl DownloadSegments {
    /// Construct a snapshot for a download split into two to sixteen ranges.
    pub fn new(segments: &[DownloadSegment]) -> Option<Self> {
        if !(2..=MAX_DOWNLOAD_SEGMENTS).contains(&segments.len()) {
            return None;
        }
        let mut entries = [DownloadSegment { bytes: 0, total: 0 }; MAX_DOWNLOAD_SEGMENTS];
        entries[..segments.len()].copy_from_slice(segments);
        Some(Self {
            entries,
            count: segments.len(),
        })
    }

    /// Expose only the ranges selected for this artifact.
    pub fn as_slice(&self) -> &[DownloadSegment] {
        &self.entries[..self.count]
    }
}

/// Started precedes requests and redirects. Complete follows flushing and verification.
/// Receiving counts bytes successfully written, with an optional declared body length.
/// Failed and Cancelled carry short static phrases without paths or transport detail.
/// Keep snapshots Copy and allocation-free even with up to 16 inline segments.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    Started,
    Receiving { bytes: u64, total: Option<u64> },
    ReceivingSegments { segments: DownloadSegments },
    Complete,
    Failed { reason: &'static str },
    Cancelled,
}

/// Optional synchronous observer shared by the caller and the downloader.
/// Byte snapshots are throttled, while dispatched transfers always report their outcome.
pub type DownloadObserver = Arc<dyn Fn(DownloadEvent<'_>) + Send + Sync>;

pub(super) const UPDATE_INTERVAL: Duration = Duration::from_millis(100);

impl Downloader {
    /// Notify only for work that actually entered the bounded transfer scheduler.
    pub(super) fn notify(&self, job: &Pending<'_>, state: DownloadState) {
        if let Some(observer) = &self.observer {
            observer(DownloadEvent {
                index: job.index,
                filename: job.request.artifact.source.filename(),
                package: job.request.package,
                state,
            });
        }
    }
}

impl DownloadError {
    /// Short phrases for progress rows that never include paths or transport detail.
    pub fn progress_reason(&self) -> &'static str {
        match self {
            DownloadError::Cancelled => "cancelled",
            DownloadError::Deadline => "timed out",
            DownloadError::Headers { .. }
            | DownloadError::Response { .. }
            | DownloadError::Redirect { .. } => "invalid response",
            DownloadError::Http(_) | DownloadError::Worker(_) => "network error",
            DownloadError::Status { .. } => "unexpected status",
            DownloadError::TotalBytes { .. } => "too large",
            DownloadError::Verification(crate::VerificationError::SizeLimitExceeded { .. }) => {
                "too large"
            }
            DownloadError::Verification(crate::VerificationError::Read { .. }) => "file error",
            DownloadError::Verification(_) => "hash mismatch",
            DownloadError::File { .. } => "file error",
        }
    }
}

pub(super) struct TransferProgress<'a> {
    observer: Option<&'a DownloadObserver>,
    index: usize,
    request: &'a DownloadRequest<'a>,
    bytes: u64,
    total: Option<u64>,
    last: Instant,
    reported: u64,
}

impl<'a> TransferProgress<'a> {
    /// Announce the validated response size without giving redirects a second identity.
    pub(super) fn new(
        observer: Option<&'a DownloadObserver>,
        job: &'a Pending<'a>,
        total: Option<u64>,
    ) -> Self {
        let mut progress = Self {
            observer,
            index: job.index,
            request: job.request,
            bytes: 0,
            total,
            last: Instant::now(),
            reported: 0,
        };
        progress.emit();
        progress
    }

    /// Count only completed writes and avoid clock reads when observation is disabled.
    pub(super) fn advance(&mut self, count: u64) {
        if self.observer.is_some() {
            self.advance_at(count, Instant::now());
        }
    }

    /// Throttle intermediate snapshots independently for every active artifact.
    fn advance_at(&mut self, count: u64, now: Instant) {
        self.bytes += count;
        if now.duration_since(self.last) >= UPDATE_INTERVAL {
            self.last = now;
            self.emit();
        }
    }

    /// Publish the final accepted byte count even when the last update was throttled.
    pub(super) fn flush(&mut self) {
        if self.bytes != self.reported {
            self.emit();
        }
    }

    /// Borrow progress labels without allocating or including remote request data.
    fn emit(&mut self) {
        if let Some(observer) = self.observer {
            observer(DownloadEvent {
                index: self.index,
                filename: self.request.artifact.source.filename(),
                package: self.request.package,
                state: DownloadState::Receiving {
                    bytes: self.bytes,
                    total: self.total,
                },
            });
            self.reported = self.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Intermediate snapshots are throttled, but final bytes are never lost.
    #[test]
    fn throttling_preserves_final_bytes_without_per_chunk_notifications() {
        let manifest = crate::LoadedManifest::from_slice(
            "test",
            br#"{"version":"1","url":"https://example.test/file"}"#,
        )
        .unwrap();
        let plan = manifest.plan(crate::Architecture::X64).unwrap();
        let request = DownloadRequest::new(&plan.downloads[0]);
        let job = Pending {
            index: 0,
            request: &request,
            url: std::borrow::Cow::Borrowed(request.artifact.source.request_url()),
            drop_headers: false,
            redirects: 0,
            retries: 0,
            deadline: None,
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let observer: DownloadObserver =
            Arc::new(move |event| captured.lock().unwrap().push(event.state));
        let mut progress = TransferProgress::new(Some(&observer), &job, Some(100));
        let now = progress.last;
        progress.advance_at(10, now);
        progress.advance_at(20, now + UPDATE_INTERVAL);
        progress.advance_at(5, now + UPDATE_INTERVAL + Duration::from_millis(1));
        progress.flush();
        progress.flush();
        assert_eq!(
            *events.lock().unwrap(),
            [
                DownloadState::Receiving {
                    bytes: 0,
                    total: Some(100)
                },
                DownloadState::Receiving {
                    bytes: 30,
                    total: Some(100)
                },
                DownloadState::Receiving {
                    bytes: 35,
                    total: Some(100)
                },
            ]
        );
    }

    /// Failure phrases stay short so rows never render paths or transport detail.
    #[test]
    fn progress_reasons_map_error_categories_to_brief_phrases() {
        assert_eq!(DownloadError::Deadline.progress_reason(), "timed out");
        assert_eq!(
            DownloadError::Status { code: 404 }.progress_reason(),
            "unexpected status"
        );
        assert_eq!(DownloadError::Cancelled.progress_reason(), "cancelled");
    }
}
