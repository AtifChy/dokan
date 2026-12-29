//! Source synchronization, repository assembly, and search-index maintenance workflow.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::{
    BucketBatchEvent, BucketBatchObserver, BucketError, BucketRecord, BucketSource, BucketStore,
    BucketUpdateOptions,
};
use crate::{
    CancellationToken, CatalogLimits, LocalRepository, SearchCacheEvent, SearchCacheMaintenance,
    SearchCacheObserver,
};

/// Options controlling bucket synchronization and search-index maintenance.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceRefreshOptions {
    pub update: BucketUpdateOptions,
    pub catalog_limits: CatalogLimits,
}

/// Per-bucket outcome from a source refresh, including optional search-index maintenance.
#[derive(Debug)]
pub struct SourceRefreshEntry {
    pub name: String,
    pub managed: bool,
    pub skipped: bool,
    pub result: Result<BucketRecord, BucketError>,
    pub index: Option<Result<SearchCacheMaintenance, BucketError>>,
}

/// Combined repository, per-bucket outcomes, and status flags from a source refresh.
#[derive(Debug)]
pub struct SourceRefreshReport {
    pub repository: LocalRepository,
    pub entries: Vec<SourceRefreshEntry>,
    pub index_started: bool,
    pub cancelled: bool,
}

/// Lifecycle events emitted during source synchronization and index maintenance.
#[derive(Debug)]
pub enum SourceRefreshEvent<'a> {
    ManagedTargets {
        names: &'a [String],
    },
    Bucket(BucketBatchEvent<'a>),
    RegistrationFailed {
        name: &'a str,
        error: &'a BucketError,
    },
    SearchCache(SearchCacheEvent<'a>),
    IndexFinished {
        name: &'a str,
        result: &'a Result<SearchCacheMaintenance, BucketError>,
    },
}

/// Observer invoked as managed sync, registration, and search-index steps progress.
pub type SourceRefreshObserver = Arc<dyn Fn(SourceRefreshEvent<'_>) + Send + Sync>;

impl BucketStore {
    /// Sync selected managed sources, assemble the repository, and maintain available indexes.
    /// Passing no selected name refreshes all Git buckets and still reconciles local indexes.
    /// Cancellation stops the batch and skips remaining search-index work.
    pub fn refresh_sources(
        &self,
        selected: Option<&str>,
        options: SourceRefreshOptions,
        cancel: &CancellationToken,
        notify: Option<SourceRefreshObserver>,
    ) -> Result<SourceRefreshReport, BucketError> {
        let records = self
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
        if let Some(observer) = &notify {
            observer(SourceRefreshEvent::ManagedTargets { names: &names });
        }
        let bucket_observer: Option<BucketBatchObserver> = notify.as_ref().map(|observer| {
            let observer = observer.clone();
            Arc::new(move |event: BucketBatchEvent<'_>| {
                observer(SourceRefreshEvent::Bucket(event));
            }) as BucketBatchObserver
        });
        let mut refreshed = self
            .update_many_observed(&names, options.update, cancel, bucket_observer)?
            .into_iter();
        let mut entries = Vec::new();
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
            entries.push(SourceRefreshEntry {
                name,
                managed,
                skipped,
                result,
                index: None,
            });
        }
        // Unknown named targets still receive the ordinary per-bucket result.
        entries.extend(refreshed.map(|outcome| SourceRefreshEntry {
            name: outcome.name,
            managed: true,
            skipped: outcome.skipped,
            result: outcome.result,
            index: None,
        }));
        let mut repository = LocalRepository::new();
        for entry in &mut entries {
            let mut late_failure = false;
            if let Ok(record) = &entry.result
                && let Err(error) = repository.add_bucket(&entry.name, self.path(record))
            {
                entry.result = Err(error.into());
                late_failure = true;
            }
            if entry.result.is_err() {
                repository.add_unavailable_bucket(&entry.name)?;
            }
            if late_failure
                && let Err(error) = &entry.result
                && let Some(observer) = &notify
            {
                observer(SourceRefreshEvent::RegistrationFailed {
                    name: &entry.name,
                    error,
                });
            }
        }
        if cancel.is_cancelled() {
            return Ok(SourceRefreshReport {
                repository,
                entries,
                index_started: false,
                cancelled: true,
            });
        }

        let started = Arc::new(AtomicBool::new(false));
        let search_observer: SearchCacheObserver = {
            let started = started.clone();
            let notify = notify.clone();
            Arc::new(move |event: SearchCacheEvent<'_>| {
                if matches!(event, SearchCacheEvent::Started { .. }) {
                    started.store(true, Ordering::SeqCst);
                }
                if let Some(observer) = &notify {
                    observer(SourceRefreshEvent::SearchCache(event));
                }
            })
        };
        for entry in &mut entries {
            if entry.result.is_err() {
                continue;
            }
            if cancel.is_cancelled() {
                break;
            }
            let Ok(record) = &entry.result else {
                continue;
            };
            let maintenance = if matches!(record.source, BucketSource::Git { .. }) {
                self.maintain_search_cache_after_update_observed(
                    record,
                    options.catalog_limits,
                    Some(search_observer.clone()),
                )
            } else {
                self.maintain_search_cache_observed(
                    &entry.name,
                    options.catalog_limits,
                    Some(search_observer.clone()),
                )
            };
            entry.index = Some(maintenance);
            if let Some(Ok(index)) = &entry.index {
                tracing::debug!(
                    bucket = %entry.name,
                    parsed = index.stats.parsed,
                    reused = index.stats.reused,
                    "Source index checked"
                );
            }
            if let Some(observer) = &notify
                && let Some(result) = &entry.index
            {
                observer(SourceRefreshEvent::IndexFinished {
                    name: &entry.name,
                    result,
                });
            }
        }
        Ok(SourceRefreshReport {
            repository,
            entries,
            index_started: started.load(Ordering::SeqCst),
            cancelled: cancel.is_cancelled(),
        })
    }
}
