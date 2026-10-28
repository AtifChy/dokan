//! Shared source synchronization and explicit, observed search-index maintenance.

use crate::progress::Progress;
use dokan_core::{
    BucketError, BucketRecord, BucketSource, BucketStore, BucketUpdateOptions, CancellationToken,
    CatalogCacheStats, CatalogLimits, LocalRepository, SearchCacheEvent, SearchCacheObserver,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

pub(super) struct IndexReport {
    pub stats: CatalogCacheStats,
    pub notices: Vec<String>,
    pub errors: Vec<dokan_core::Error>,
}

pub(super) struct SourceResult {
    pub name: String,
    pub managed: bool,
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
    pub steps: usize,
}

/// Sync selected managed sources, then reconcile every selected available index in registration order.
/// No selected name means all registrations, including local metadata without touching its source.
pub(super) fn refresh(
    store: &BucketStore,
    selected: Option<&str>,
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
    let steps = Arc::new(AtomicUsize::new(usize::from(!names.is_empty())));
    if !names.is_empty() {
        progress.step_unknown_total(1, "Syncing buckets");
    }
    progress.register_labels(names.iter().map(String::as_str));
    let mut refreshed = store
        .update_many_observed(
            &names,
            BucketUpdateOptions::default(),
            cancel,
            progress.refresh_batch_observer(),
        )?
        .into_iter();
    let mut results = Vec::new();
    for record in records {
        let managed = matches!(record.source, BucketSource::Git { .. }) || selected.is_some();
        let (name, result) = if managed {
            let outcome = refreshed
                .next()
                .ok_or_else(|| BucketError::WorkerPanicked {
                    name: record.name.clone(),
                })?;
            (outcome.name, outcome.result)
        } else {
            (record.name.clone(), Ok(record))
        };
        results.push(SourceResult {
            name,
            managed,
            result,
            index: None,
        });
    }
    // Unknown named targets still receive the ordinary per-bucket result and exit status.
    results.extend(refreshed.map(|outcome| SourceResult {
        name: outcome.name,
        managed: true,
        result: outcome.result,
        index: None,
    }));
    let mut repository = LocalRepository::new();
    for outcome in &mut results {
        if let Ok(record) = &outcome.result
            && let Err(error) = repository.add_bucket(&outcome.name, store.path(record))
        {
            outcome.result = Err(error.into());
        }
        if outcome.result.is_err() {
            repository.add_unavailable_bucket(&outcome.name)?;
        }
        if outcome.managed {
            progress.resume_operation(
                &outcome.name,
                if outcome.result.is_ok() {
                    "updated"
                } else {
                    "failed"
                },
            );
            progress.finish_operation(&outcome.name, outcome.result.is_ok());
        }
        if let Err(error) = &outcome.result {
            progress.error(&format!("error: {}: {error}", outcome.name));
        }
    }
    let started = Arc::new(AtomicBool::new(false));
    let observer: SearchCacheObserver = {
        let (steps, started, progress) = (steps.clone(), started.clone(), progress.clone());
        Arc::new(move |event: SearchCacheEvent<'_>| match event {
            SearchCacheEvent::Started { bucket } => {
                if !started.swap(true, Ordering::SeqCst) {
                    progress.step_unknown_total(
                        steps.fetch_add(1, Ordering::SeqCst) + 1,
                        "Updating search index",
                    );
                }
                progress.operation(bucket, "indexing");
            }
            SearchCacheEvent::Completed { bucket, .. } => progress.discard_operation(bucket),
        })
    };
    for outcome in &mut results {
        if outcome.result.is_err() {
            continue;
        }
        outcome.index = Some(
            store
                .refresh_search_cache_observed(
                    &outcome.name,
                    CatalogLimits::default(),
                    Some(observer.clone()),
                )
                .map(|cached| IndexReport {
                    stats: cached.stats,
                    notices: cached.notices,
                    errors: cached.report.errors,
                }),
        );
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
        steps: steps.load(Ordering::SeqCst),
    })
}
