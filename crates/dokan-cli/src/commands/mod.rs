mod bucket;
mod discover;
mod install;
mod integrations;
mod sources;
mod update;

use std::io::{self, Write};

pub(crate) use bucket::bucket;
pub(crate) use discover::{cat, info, search};
use dokan_core::{BucketStore, CatalogLimits};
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

fn warnings(notices: Vec<String>) -> Result<(), io::Error> {
    let mut stderr = io::stderr().lock();
    for notice in notices {
        writeln!(stderr, "warning: {notice}")?;
    }
    Ok(())
}
