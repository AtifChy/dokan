//! Shared source synchronization and explicit, observed search-index maintenance.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dokan_core::{
    BucketBatchEvent, BucketBatchObserver, BucketError, BucketEvent, BucketRecord, BucketSource,
    BucketStore, BucketUpdateOptions, CancellationToken, CatalogCacheStats, CatalogLimits,
    LocalRepository, SearchCacheEvent, SearchCacheObserver,
};

use crate::progress::Progress;

const BUCKET_SYNC_REST_PERIOD: Duration = Duration::from_secs(15 * 60);

pub(super) struct IndexReport {
    pub stats: CatalogCacheStats,
    pub notices: Vec<String>,
    pub errors: Vec<dokan_core::Error>,
}

pub(super) struct SourceResult {
    pub name: String,
    pub managed: bool,
    pub skipped: bool,
    pub result: Result<BucketRecord, BucketError>,
    pub index: Option<Result<IndexReport, BucketError>>,
}

impl SourceResult {
    /// Format diagnostics only at the reporting boundary, retaining typed cache results until then.
    pub fn warnings(&self) -> Vec<String> {
        match &self.index {
            Some(Ok(index)) => index
                .notices
                .iter()
                .cloned()
                .chain(index.errors.iter().map(ToString::to_string))
                .map(|notice| format!("{}: {notice}", self.name))
                .collect(),
            Some(Err(error)) => vec![format!(
                "{}: bucket operation succeeded, but search cache refresh failed: {error}",
                self.name
            )],
            None => Vec::new(),
        }
    }
}

pub(super) struct SourceRefresh {
    pub repository: LocalRepository,
    pub results: Vec<SourceResult>,
    pub index_started: bool,
    pub cancelled: bool,
}

/// Sync selected managed sources, then reconcile every selected available index in registration order.
/// No selected name means all registrations, including local metadata without touching its source.
/// Cancellation stops the batch and skips remaining index work.
pub(super) fn refresh(
    store: &BucketStore,
    selected: Option<&str>,
    force: bool,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<SourceRefresh, BucketError> {
    let records = store
        .list()?
        .into_iter()
        .filter(|record| selected.is_none_or(|name| record.name.eq_ignore_ascii_case(name)))
        .collect::<Vec<_>>();
    let names = match selected {
        Some(name) => vec![name.to_owned()],
        None => records
            .iter()
            .filter(|record| matches!(record.source, BucketSource::Git { .. }))
            .map(|record| record.name.clone())
            .collect(),
    };
    progress.register_bucket_labels(names.iter().map(String::as_str));
    let mut refreshed = store
        .update_many_observed(
            &names,
            BucketUpdateOptions {
                min_interval: (!force).then_some(BUCKET_SYNC_REST_PERIOD),
                ..BucketUpdateOptions::default()
            },
            cancel,
            sync_observer(progress),
        )?
        .into_iter();
    let mut results = Vec::new();
    for record in records {
        let managed = matches!(record.source, BucketSource::Git { .. }) || selected.is_some();
        let (name, skipped, result) = if managed {
            let outcome = refreshed
                .next()
                .ok_or_else(|| BucketError::WorkerPanicked {
                    name: record.name.clone(),
                })?;
            (outcome.name, outcome.skipped, outcome.result)
        } else {
            (record.name.clone(), false, Ok(record))
        };
        results.push(SourceResult {
            name,
            managed,
            skipped,
            result,
            index: None,
        });
    }
    // Unknown named targets still receive the ordinary per-bucket result and exit status.
    results.extend(refreshed.map(|outcome| SourceResult {
        name: outcome.name,
        managed: true,
        skipped: outcome.skipped,
        result: outcome.result,
        index: None,
    }));
    let mut repository = LocalRepository::new();
    for outcome in &mut results {
        // Rows commit with their Git result, so only a late index registration
        // failure still needs a diagnostic here.
        let mut late_failure = false;
        if let Ok(record) = &outcome.result
            && let Err(error) = repository.add_bucket(&outcome.name, store.path(record))
        {
            outcome.result = Err(error.into());
            late_failure = true;
        }
        if outcome.result.is_err() {
            repository.add_unavailable_bucket(&outcome.name)?;
        }
        if late_failure && let Err(error) = &outcome.result {
            progress.error(&sync_error(&outcome.name, error));
        }
    }
    // Cancellation stops the run before any search index work starts.
    if cancel.is_cancelled() {
        return Ok(SourceRefresh {
            repository,
            results,
            index_started: false,
            cancelled: true,
        });
    }

    let started = Arc::new(AtomicBool::new(false));
    let observer: SearchCacheObserver = {
        let started = started.clone();
        let progress = progress.clone();
        Arc::new(move |event: SearchCacheEvent<'_>| match event {
            SearchCacheEvent::Started { bucket } => {
                if !started.swap(true, Ordering::SeqCst) {
                    progress.heading("Updating search index");
                }
                // Indexing is sequential and starts after all sync rows have settled.
                progress.live_start_named("search-index", bucket, "", "indexing");
            }
            SearchCacheEvent::Completed { .. } => progress.live_remove_named("search-index"),
        })
    };
    for outcome in &mut results {
        if outcome.result.is_err() {
            continue;
        }
        if cancel.is_cancelled() {
            break;
        }
        let Ok(record) = &outcome.result else {
            continue;
        };
        let maintenance = if matches!(record.source, BucketSource::Git { .. }) {
            store.maintain_search_cache_after_update_observed(
                record,
                CatalogLimits::default(),
                Some(observer.clone()),
            )
        } else {
            store.maintain_search_cache_observed(
                &outcome.name,
                CatalogLimits::default(),
                Some(observer.clone()),
            )
        };
        outcome.index = Some(maintenance.map(|cached| IndexReport {
            stats: cached.stats,
            notices: cached.notices,
            errors: cached.errors,
        }));
        if let Some(Ok(index)) = &outcome.index {
            tracing::debug!(bucket = %outcome.name, parsed = index.stats.parsed, reused = index.stats.reused, "Source index checked");
        }
        for notice in outcome.warnings() {
            progress.warning(&notice);
        }
    }
    Ok(SourceRefresh {
        repository,
        results,
        index_started: started.load(Ordering::SeqCst),
        cancelled: cancel.is_cancelled(),
    })
}

/// Translate core bucket observations into live rows and one transcript record per result.
fn sync_observer(progress: &Progress) -> Option<BucketBatchObserver> {
    progress.enabled().then(|| {
        let progress = progress.clone();
        let heading_shown = Arc::new(AtomicBool::new(false));
        Arc::new(move |event: BucketBatchEvent<'_>| match event {
            BucketBatchEvent::Started { index, name } => {
                if !heading_shown.swap(true, Ordering::SeqCst) {
                    progress.heading("Syncing buckets");
                }
                progress.live_start(index, name, "connecting");
            }
            BucketBatchEvent::Progress { index, event, .. } => match event {
                BucketEvent::Connecting => progress.live_update(index, "connecting", None),
                BucketEvent::Validating { entries, .. } => {
                    progress.live_update(index, &format!("checking {entries} entries"), None);
                }
                BucketEvent::Receiving {
                    received, total, ..
                } => {
                    sync_count(&progress, index, "receiving", received, total);
                }
                BucketEvent::Indexing { indexed, total } => {
                    sync_count(&progress, index, "indexing", indexed, total);
                }
                BucketEvent::Deltas { resolved, total } => {
                    sync_count(&progress, index, "deltas", resolved, total);
                }
                BucketEvent::Checkout { completed, total } => {
                    sync_count(&progress, index, "checkout", completed, total);
                }
            },
            BucketBatchEvent::Completed {
                index,
                name,
                result,
            } => match result {
                Ok(_) => progress.live_finish(index, name, Ok(())),
                // Only started operations receive a cancellation record.
                Err(BucketError::Cancelled) => progress.live_cancelled(index),
                Err(error) => {
                    let detail = sync_error(name, error);
                    progress.live_finish(index, name, Err(Some(&detail)));
                }
            },
        }) as BucketBatchObserver
    })
}

/// Give recognized resolver failures a short reason while retaining other Git diagnostics.
pub(super) fn sync_error(name: &str, error: &BucketError) -> String {
    if let BucketError::Git {
        operation: "fetch",
        source,
        ..
    } = error
    {
        // git2 exposes libgit2's resolver messages without a separate DNS error code.
        let message = source.message().trim_end();
        if message.starts_with("failed to resolve address for ")
            || message == "failed to send request: The server name or address could not be resolved"
        {
            return format!("error: {name}: could not resolve the remote host");
        }
    }
    format!("error: {name}: {error}")
}

/// Show a gauge only when Git has supplied a total for this phase.
fn sync_count(progress: &Progress, id: usize, phase: &str, current: usize, total: usize) {
    if total > 0 {
        progress.live_update(
            id,
            &format!("{phase} {current}/{total}"),
            Some((current as u64, total as u64)),
        );
    } else {
        progress.live_update(id, &format!("{phase} {current}"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WinHTTP and socket DNS failures get the same reason without masking other failures.
    #[test]
    fn sync_error_distinguishes_dns_from_other_fetch_errors() {
        for (class, message) in [
            (
                git2::ErrorClass::Os,
                "failed to send request: The server name or address could not be resolved\r\n",
            ),
            (
                git2::ErrorClass::Net,
                "failed to resolve address for example.invalid: Name or service not known",
            ),
        ] {
            let error = BucketError::Git {
                bucket: "main".into(),
                operation: "fetch",
                source: git2::Error::new(git2::ErrorCode::GenericError, class, message),
            };
            assert_eq!(
                sync_error("main", &error),
                "error: main: could not resolve the remote host"
            );
        }
        let error = BucketError::Git {
            bucket: "main".into(),
            operation: "fetch",
            source: git2::Error::from_str("failed to send request: The operation timed out"),
        };
        assert!(sync_error("main", &error).contains("The operation timed out"));
    }
}
