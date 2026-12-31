use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, atomic::AtomicU64},
};

use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use url::Url;

use super::{
    DownloadError, DownloadRequest, DownloadResult, DownloadSetupError, DownloadState, Downloader,
    segments::{PartOutcome, Segmented},
    transfer::{Attempt, validate_headers},
};

#[derive(Clone)]
pub(super) struct Pending<'a> {
    pub index: usize,
    pub request: &'a DownloadRequest<'a>,
    pub url: Cow<'a, Url>,
    pub drop_headers: bool,
    pub redirects: usize,
    pub retries: usize,
    pub deadline: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Initial,
    Full,
    Range(usize),
    Finish,
}

struct Work<'a> {
    job: Pending<'a>,
    kind: RequestKind,
}

struct Split {
    transfer: Arc<Segmented>,
    remaining: usize,
    outcome: Result<PartOutcome, DownloadError>,
}

enum Outcome {
    Request(Result<Attempt, DownloadError>),
    Range(Result<PartOutcome, DownloadError>),
}

enum Dispatch {
    Request {
        allow_split: bool,
    },
    Range {
        transfer: Arc<Segmented>,
        part: usize,
    },
    Finish(Split),
}

impl RequestKind {
    /// Finalization consumes a worker slot but makes no HTTP request.
    fn uses_host(self) -> bool {
        self != Self::Finish
    }
}

impl<'a> Work<'a> {
    /// Run one scheduler entry, returning its identity with the outcome.
    async fn run(
        self,
        downloader: &Downloader,
        directory: &Path,
        budget: &AtomicU64,
        cancel: &CancellationToken,
        dispatch: Dispatch,
    ) -> (Self, Outcome) {
        let outcome = match dispatch {
            Dispatch::Request { allow_split } => Outcome::Request(
                downloader
                    .request(&self.job, directory, budget, cancel, allow_split)
                    .await,
            ),
            Dispatch::Range { transfer, part } => {
                Outcome::Range(transfer.fetch(downloader, &self.job, part, budget).await)
            }
            Dispatch::Finish(split) => {
                let transfer = Arc::into_inner(split.transfer)
                    .expect("all range workers settled before finalization");
                let result = transfer
                    .finish(downloader, &self.job, split.outcome, cancel)
                    .await;
                Outcome::Request(match result {
                    Ok(Some(artifact)) => Ok(Attempt::Complete(artifact)),
                    Ok(None) => Ok(Attempt::FullFallback),
                    Err(error) => Err(error),
                })
            }
        };
        (self, outcome)
    }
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
            let job = Pending {
                index,
                request,
                url: Cow::Borrowed(request.artifact.source.request_url()),
                drop_headers: false,
                redirects: 0,
                retries: 0,
                deadline: None,
            };
            pending.push_back(Work {
                job,
                kind: RequestKind::Initial,
            });
        }

        let budget = AtomicU64::new(0);
        let mut running = FuturesUnordered::new();
        let mut hosts: HashMap<String, usize> = HashMap::new();
        let mut splits: HashMap<usize, Split> = HashMap::new();
        let capacity = self.options.max_active_files;

        loop {
            while running.len() < capacity {
                // Prefer queued artifacts over spare ranges. A saturated host
                // never reserves a global slot another host could use.
                let eligible_host = |work: &Work<'_>| {
                    !work.kind.uses_host()
                        || hosts
                            .get(work.job.url.host_str().expect("HTTP source host"))
                            .copied()
                            .unwrap_or(0)
                            < self.options.max_requests_per_host
                };
                let eligible = if cancel.is_cancelled() {
                    // Drain queued work without issuing more requests. Split
                    // finalization still needs to settle any pending file writes.
                    (!pending.is_empty()).then_some(0)
                } else {
                    pending
                        .iter()
                        .position(|work| {
                            !matches!(work.kind, RequestKind::Range(part) if part > 0)
                                && eligible_host(work)
                        })
                        .or_else(|| pending.iter().position(eligible_host))
                };
                let Some(position) = eligible else { break };
                let mut work = pending.remove(position).expect("eligible queued job");
                let job = &mut work.job;
                if job.deadline.is_none() {
                    if cancel.is_cancelled() {
                        results[job.index] = Some(Err(DownloadError::Cancelled));
                        continue;
                    }
                    self.notify(job, DownloadState::Started);
                    job.deadline
                        .get_or_insert_with(|| Instant::now() + self.options.artifact_timeout);
                }
                if work.kind.uses_host() {
                    *hosts
                        .entry(job.url.host_str().expect("HTTP source host").to_owned())
                        .or_default() += 1;
                }
                let dispatch = match work.kind {
                    RequestKind::Initial | RequestKind::Full => Dispatch::Request {
                        allow_split: work.kind == RequestKind::Initial
                            && capacity > 1
                            && self.options.max_segments > 1
                            && self.options.max_requests_per_host > 1
                            && splits.len() < capacity,
                    },
                    RequestKind::Range(part) => Dispatch::Range {
                        transfer: Arc::clone(&splits[&job.index].transfer),
                        part,
                    },
                    RequestKind::Finish => Dispatch::Finish(
                        splits
                            .remove(&job.index)
                            .expect("finalization owns its split transfer"),
                    ),
                };
                let span = tracing::debug_span!(
                    "artifact_download",
                    artifact = job.index,
                    redirects = job.redirects
                );
                running.push(
                    work.run(self, &directory, &budget, cancel, dispatch)
                        .instrument(span),
                );
            }

            let Some((mut work, outcome)) = running.next().await else {
                break;
            };
            let job = &mut work.job;
            if work.kind.uses_host() {
                let host = job.url.host_str().expect("HTTP source host");
                let count = hosts.get_mut(host).expect("running host was registered");
                *count -= 1;
                if *count == 0 {
                    hosts.remove(host);
                }
            }

            let outcome = match outcome {
                Outcome::Request(outcome) => outcome,
                Outcome::Range(outcome) => {
                    let split = splits
                        .get_mut(&job.index)
                        .expect("range belongs to a split artifact");
                    if matches!(split.outcome, Ok(PartOutcome::Complete))
                        && !matches!(outcome, Ok(PartOutcome::Complete))
                    {
                        split.outcome = outcome;
                        split.transfer.cancel.cancel();
                    }
                    split.remaining -= 1;
                    if split.remaining == 0 {
                        work.kind = RequestKind::Finish;
                        pending.push_back(work);
                    }
                    continue;
                }
            };
            match outcome {
                Ok(Attempt::Complete(artifact)) => {
                    self.notify(job, DownloadState::Complete);
                    tracing::info!(artifact = job.index, "Download complete");
                    results[job.index] = Some(Ok(artifact))
                }
                Ok(Attempt::Redirect(url)) => {
                    tracing::debug!(artifact = job.index, "Following download redirect");
                    job.drop_headers |= job.url.origin() != url.origin();
                    job.url = Cow::Owned(url);
                    job.redirects += 1;
                    pending.push_back(work);
                }
                Ok(Attempt::Split(transfer)) => {
                    let count = transfer.part_count();
                    splits.insert(
                        job.index,
                        Split {
                            transfer,
                            remaining: count,
                            outcome: Ok(PartOutcome::Complete),
                        },
                    );
                    for part in 0..count - 1 {
                        pending.push_back(Work {
                            job: job.clone(),
                            kind: RequestKind::Range(part),
                        });
                    }
                    work.kind = RequestKind::Range(count - 1);
                    pending.push_back(work);
                }
                Ok(Attempt::FullFallback) => {
                    work.kind = RequestKind::Full;
                    pending.push_back(work);
                }
                Err(error) => {
                    let retryable = matches!(
                        error,
                        DownloadError::Http(_)
                            | DownloadError::Status {
                                code: 429 | 500 | 502 | 503 | 504
                            }
                    );
                    if retryable
                        && !cancel.is_cancelled()
                        && job.retries < self.options.max_retries
                        && job
                            .deadline
                            .is_none_or(|deadline| Instant::now() < deadline)
                    {
                        job.retries += 1;
                        work.kind = RequestKind::Initial;
                        tracing::debug!(
                            artifact = job.index,
                            attempt = job.retries,
                            "Retrying download from byte 0"
                        );
                        pending.push_back(work);
                        continue;
                    }
                    let reason = error.progress_reason();
                    self.notify(
                        job,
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
