//! CLI presentation adapter over `BucketStore::refresh_sources`.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dokan_core::{
    BucketBatchEvent, BucketError, BucketEvent, BucketStore, BucketUpdateOptions,
    CancellationToken, CatalogLimits, SearchCacheEvent, SearchCacheMaintenance, SourceRefreshEntry,
    SourceRefreshEvent, SourceRefreshObserver, SourceRefreshOptions, SourceRefreshReport,
    config::Config,
};

use crate::progress::Progress;

/// Format search-index diagnostics at the reporting boundary, retaining typed results in core.
pub(super) fn entry_warnings(entry: &SourceRefreshEntry) -> Vec<String> {
    match &entry.index {
        Some(result) => index_warnings(&entry.name, result),
        None => Vec::new(),
    }
}

/// Format search-index notices and errors for one bucket name.
fn index_warnings(name: &str, result: &Result<SearchCacheMaintenance, BucketError>) -> Vec<String> {
    match result {
        Ok(index) => index
            .notices
            .iter()
            .cloned()
            .chain(index.errors.iter().map(ToString::to_string))
            .map(|notice| format!("{name}: {notice}"))
            .collect(),
        Err(error) => vec![format!(
            "{name}: bucket operation succeeded, but search cache refresh failed: {error}"
        )],
    }
}

/// Delegate source sync and index maintenance to core while adapting events to terminal progress.
pub(super) fn refresh(
    store: &BucketStore,
    selected: Option<&str>,
    force: bool,
    config: &Config,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<SourceRefreshReport, BucketError> {
    let options = refresh_options(config, force);
    let report =
        store.refresh_sources(selected, options, cancel, Some(refresh_observer(progress)))?;
    if report.index_started {
        progress.finish_phase();
    }
    // Printing a warning settles the active heading, so wait until all buckets finish.
    if progress.enabled() {
        for entry in &report.entries {
            for notice in entry_warnings(entry) {
                progress.heading_warning(&notice);
            }
        }
    }
    Ok(report)
}

/// Resolve configured worker and rest policies uniformly for every source refresh.
fn refresh_options(config: &Config, force: bool) -> SourceRefreshOptions {
    let resolved = config.resolve();
    SourceRefreshOptions {
        update: BucketUpdateOptions {
            min_interval: (!force)
                .then_some(resolved.bucket_update_interval)
                .filter(|minutes| *minutes > 0)
                .map(|minutes| Duration::from_secs(minutes.saturating_mul(60))),
            max_parallel_buckets: resolved.bucket_update_workers,
        },
        catalog_limits: CatalogLimits::default(),
    }
}

/// Translate core refresh events into live progress rows and diagnostics.
fn refresh_observer(progress: &Progress) -> SourceRefreshObserver {
    let progress = progress.clone();
    let sync_heading_shown = Arc::new(AtomicBool::new(false));
    let index_phase_shown = Arc::new(AtomicBool::new(false));
    Arc::new(move |event: SourceRefreshEvent<'_>| match event {
        SourceRefreshEvent::ManagedTargets { names } => {
            progress.register_bucket_labels(names.iter().map(String::as_str));
        }
        SourceRefreshEvent::Bucket(event) if progress.enabled() => match event {
            BucketBatchEvent::Queued { indices } => {
                progress.register_bucket_batch(indices.iter().copied());
            }
            BucketBatchEvent::Started { index, name } => {
                if !sync_heading_shown.swap(true, Ordering::SeqCst) {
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
        },
        SourceRefreshEvent::Bucket(_) => (),
        SourceRefreshEvent::RegistrationFailed { name, error } => {
            progress.error(&sync_error(name, error));
        }
        SourceRefreshEvent::SearchCache(event) => match event {
            SearchCacheEvent::Started { .. } => {
                if !index_phase_shown.swap(true, Ordering::SeqCst) {
                    progress.transient_phase("Updating search index");
                }
            }
            SearchCacheEvent::Completed { .. } => (),
        },
        SourceRefreshEvent::IndexFinished { .. } => (),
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
    use std::num::NonZeroUsize;

    use super::*;

    /// Refresh policy uses configured minutes/workers, with zero disabling rest and force bypassing it.
    #[test]
    fn refresh_policy_uses_resolved_config_and_force() {
        let config = Config {
            bucket_update_interval: Some(37),
            bucket_update_workers: NonZeroUsize::new(3),
            ..Config::default()
        };
        let normal = refresh_options(&config, false);
        assert_eq!(
            normal.update.min_interval,
            Some(Duration::from_secs(37 * 60))
        );
        assert_eq!(normal.update.max_parallel_buckets.get(), 3);

        let forced = refresh_options(&config, true);
        assert_eq!(forced.update.min_interval, None);
        assert_eq!(forced.update.max_parallel_buckets.get(), 3);

        let disabled = refresh_options(
            &Config {
                bucket_update_interval: Some(0),
                ..Config::default()
            },
            false,
        );
        assert_eq!(disabled.update.min_interval, None);
    }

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
