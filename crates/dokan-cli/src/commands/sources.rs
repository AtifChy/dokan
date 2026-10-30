//! Shared source synchronization.

use dokan_core::{
    BucketError, BucketRecord, BucketSource, BucketStore, BucketUpdateOptions, CancellationToken,
    LocalRepository,
};

use crate::progress::Progress;

pub(super) struct SourceResult {
    pub name: String,
    pub managed: bool,
    pub result: Result<BucketRecord, BucketError>,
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
    let steps = usize::from(!names.is_empty());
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
        });
    }
    // Unknown named targets still receive the ordinary per-bucket result and exit status.
    results.extend(refreshed.map(|outcome| SourceResult {
        name: outcome.name,
        managed: true,
        result: outcome.result,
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
    Ok(SourceRefresh {
        repository,
        results,
        steps,
    })
}
