mod bucket;
mod discover;
mod install;
mod integrations;
mod update;

use std::io::{self, Write};

pub(crate) use bucket::bucket;
pub(crate) use discover::{cat, info, search};
use dokan_core::{
    BucketError, BucketStore, BucketUpdateOptions, BucketUpdateResult, CancellationToken,
    CatalogLimits,
};
pub(crate) use install::{install, list, prefix, uninstall};
pub(crate) use update::update;

use crate::error::CliError;

fn complete(report: Result<(), CliError>, failure: Option<CliError>) -> Result<(), CliError> {
    if let Err(error) = report
        && (!error.is_broken_pipe() || failure.is_none())
    {
        return Err(error);
    }
    failure.map_or(Ok(()), Err)
}

fn refresh_catalog(store: &BucketStore, name: &str) -> Vec<String> {
    match store.refresh_search_cache(name, CatalogLimits::default()) {
        Ok(cached) => cached
            .notices
            .into_iter()
            .chain(
                cached
                    .report
                    .errors
                    .into_iter()
                    .map(|error| error.to_string()),
            )
            .collect(),
        Err(error) => vec![format!(
            "bucket operation succeeded, but search cache refresh failed: {error}"
        )],
    }
}

/// Share bounded Git refresh across bucket-only and package updates without implicitly indexing.
fn refresh_buckets(
    store: &BucketStore,
    names: &[String],
    cancel: &CancellationToken,
    progress: &crate::progress::Progress,
) -> Result<Vec<BucketUpdateResult>, BucketError> {
    progress.register_labels(names.iter().map(String::as_str));
    store.update_many_observed(
        names,
        BucketUpdateOptions::default(),
        cancel,
        progress.refresh_batch_observer(),
    )
}

/// Index successful sources sequentially and put diagnostics beneath their final result row.
fn finish_refresh<T>(
    store: &BucketStore,
    name: &str,
    result: &Result<T, BucketError>,
    progress: &crate::progress::Progress,
) -> Vec<String> {
    progress.resume_operation(name, if result.is_ok() { "indexing" } else { "failed" });
    let notices = if result.is_ok() {
        refresh_catalog(store, name)
    } else {
        Vec::new()
    };
    progress.finish_operation(name, result.is_ok());
    if progress.enabled() {
        if let Err(error) = result {
            progress.error(&format!("error: {name}: {error}"));
        }
        for notice in &notices {
            progress.warning(notice);
        }
    }
    notices
}

fn warnings(notices: Vec<String>) -> Result<(), io::Error> {
    let mut stderr = io::stderr().lock();
    for notice in notices {
        writeln!(stderr, "warning: {notice}")?;
    }
    Ok(())
}
