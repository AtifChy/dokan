use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    path::Path,
    sync::atomic::AtomicU64,
};

use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use url::Url;

use super::transfer::validate_headers;
use super::{
    DownloadError, DownloadRequest, DownloadResult, DownloadSetupError, DownloadState, Downloader,
};

pub(super) struct Pending<'a> {
    pub index: usize,
    pub request: &'a DownloadRequest<'a>,
    pub url: Cow<'a, Url>,
    pub drop_headers: bool,
    pub redirects: usize,
    pub deadline: Option<Instant>,
}

impl Downloader {
    /// Run bounded concurrent transfers and retain one result per input.
    /// Observers see dispatched artifacts only, independent of tracing filters.
    pub async fn download_batch(
        &mut self,
        requests: &[DownloadRequest<'_>],
        directory: &Path,
        cancel: &CancellationToken,
    ) -> Result<Vec<DownloadResult>, DownloadSetupError> {
        if requests.len() > self.options.max_artifacts {
            return Err(DownloadSetupError::TooManyArtifacts {
                actual: requests.len(),
                limit: self.options.max_artifacts,
            });
        }
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        tracing::info!(artifacts = requests.len(), "Starting downloads");
        if cancel.is_cancelled() {
            return Ok((0..requests.len())
                .map(|index| DownloadResult {
                    index,
                    result: Err(DownloadError::Cancelled),
                })
                .collect());
        }

        let directory = tokio::fs::canonicalize(directory).await.map_err(|source| {
            DownloadSetupError::Directory {
                path: directory.to_owned(),
                source,
            }
        })?;
        let metadata = tokio::fs::metadata(&directory).await.map_err(|source| {
            DownloadSetupError::Directory {
                path: directory.clone(),
                source,
            }
        })?;
        if !metadata.is_dir() {
            return Err(DownloadSetupError::Directory {
                path: directory,
                source: std::io::Error::other("expected a directory"),
            });
        }

        let mut results: Vec<_> = (0..requests.len()).map(|_| None).collect();
        let mut pending = VecDeque::new();
        for (index, request) in requests.iter().enumerate() {
            if let Err(error) = validate_headers(&request.headers) {
                results[index] = Some(Err(error));
                continue;
            }
            pending.push_back(Pending {
                index,
                request,
                url: Cow::Borrowed(request.artifact.source.request_url()),
                drop_headers: false,
                redirects: 0,
                deadline: None,
            });
        }

        let budget = AtomicU64::new(0);
        let mut running = FuturesUnordered::new();
        let mut hosts: HashMap<String, usize> = HashMap::new();
        let capacity = self.options.max_active_files;

        loop {
            if cancel.is_cancelled() {
                for job in pending.drain(..) {
                    if job.deadline.is_some() {
                        self.notify(&job, DownloadState::Cancelled);
                    }
                    results[job.index] = Some(Err(DownloadError::Cancelled));
                }
            } else {
                while running.len() < capacity {
                    // Bounded scan chooses an eligible host without reserving a
                    // global slot for a job waiting behind a saturated host.
                    let eligible = pending.iter().position(|job| {
                        hosts
                            .get(job.url.host_str().expect("HTTP source host"))
                            .copied()
                            .unwrap_or(0)
                            < self.options.max_requests_per_host
                    });

                    let Some(position) = eligible else { break };
                    let mut job = pending.remove(position).expect("eligible queued job");
                    if job.deadline.is_none() {
                        self.notify(&job, DownloadState::Started);
                    }
                    job.deadline
                        .get_or_insert_with(|| Instant::now() + self.options.artifact_timeout);

                    *hosts
                        .entry(job.url.host_str().expect("HTTP source host").to_owned())
                        .or_default() += 1;

                    let span = tracing::debug_span!(
                        "artifact_download",
                        artifact = job.index,
                        redirects = job.redirects
                    );
                    running.push(
                        self.attempt(job, &directory, &budget, cancel)
                            .instrument(span),
                    );
                }
            }

            let Some((mut job, outcome)) = running.next().await else {
                break;
            };
            let host = job.url.host_str().expect("HTTP source host");
            let count = hosts.get_mut(host).expect("running host was registered");
            *count -= 1;
            if *count == 0 {
                hosts.remove(host);
            }

            match outcome {
                Ok(super::transfer::Attempt::Complete(artifact)) => {
                    self.notify(&job, DownloadState::Complete);
                    tracing::info!(artifact = job.index, "Download complete");
                    results[job.index] = Some(Ok(artifact))
                }
                Ok(super::transfer::Attempt::Redirect(url)) => {
                    tracing::debug!(artifact = job.index, "Following download redirect");
                    job.drop_headers |= job.url.origin() != url.origin();
                    job.url = Cow::Owned(url);
                    job.redirects += 1;
                    pending.push_back(job);
                }
                Err(error) => {
                    let reason = error.progress_reason();
                    self.notify(
                        &job,
                        if matches!(error, DownloadError::Cancelled) {
                            DownloadState::Cancelled
                        } else {
                            DownloadState::Failed { reason }
                        },
                    );
                    tracing::debug!(artifact = job.index, "Download failed");
                    results[job.index] = Some(Err(error));
                }
            }
        }

        if tracing::enabled!(tracing::Level::INFO) {
            let succeeded = results
                .iter()
                .filter(|result| matches!(result, Some(Ok(_))))
                .count();
            tracing::info!(
                succeeded,
                failed = results.len() - succeeded,
                "Downloads complete"
            );
        }
        Ok(results
            .into_iter()
            .enumerate()
            .map(|(index, result)| DownloadResult {
                index,
                result: result.expect("every job settled or was cancelled"),
            })
            .collect())
    }
}
