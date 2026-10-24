use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{BucketSource, KNOWN_BUCKETS};

use crate::{
    cli::{BucketAction, BucketArgs},
    commands::{complete, refresh_catalog, warnings},
    error::CliError,
    root::store,
};

/// Manage bucket sources and render their paths for the terminal.
pub(crate) fn bucket(root: Option<PathBuf>, args: BucketArgs) -> Result<(), CliError> {
    // Known names, like help/version, do not need a root or initalize storage.
    if matches!(args.action, BucketAction::Known) {
        let mut out = io::stdout().lock();
        for (name, url) in KNOWN_BUCKETS {
            writeln!(out, "{name}\t{url}")?;
        }
        return Ok(());
    }

    if let BucketAction::Update { name } = args.action {
        return refresh(root, name);
    }

    let store = store(root)?;
    let mut out = io::stdout().lock();
    match args.action {
        BucketAction::Add { name, repo, local } => {
            let record = match (repo, local) {
                (Some(path), true) => store.add(&name, BucketSource::Local { path })?,
                (Some(repository), false) => store.add(&name, BucketSource::Git { repository })?,
                (None, false) => store.add_known(&name)?,
                (None, true) => unreachable!("Clap requires a local path"),
            };
            warnings(refresh_catalog(&store, &record.name))?;
            writeln!(
                out,
                "Added bucket '{}' ({}).",
                record.name,
                dunce::simplified(&store.path(&record)).display()
            )?;
        }
        BucketAction::List => {
            let records = store.list()?;
            if records.is_empty() {
                writeln!(
                    out,
                    "No buckets registered. Add one with 'dokan bucket add main'."
                )?;
            } else {
                writeln!(out, "Name\tSource\tRevision")?;
                for record in records {
                    let source = match record.source {
                        BucketSource::Git { repository } => repository,
                        BucketSource::Local { path } => path,
                    };
                    writeln!(
                        out,
                        "{}\t{}\t{}",
                        record.name,
                        dunce::simplified(&source).display(),
                        record.revision.as_deref().unwrap_or("local")
                    )?;
                }
            }
        }
        BucketAction::Rm { name } => {
            store.remove(&name)?;
            if let Err(error) = store.remove_search_cache(&name) {
                warnings(vec![format!(
                    "bucket removed, but search cache cleanup failed: {error}"
                )])?;
            }
            writeln!(out, "Removed bucket '{}'.", name.to_ascii_lowercase())?;
        }
        BucketAction::Known | BucketAction::Update { .. } => unreachable!(),
    }

    Ok(())
}

pub(crate) fn refresh(root: Option<PathBuf>, name: Option<String>) -> Result<(), CliError> {
    let store = store(root)?;
    let names = match name {
        Some(name) => vec![name],
        None => store
            .list()?
            .into_iter()
            .filter(|b| matches!(b.source, BucketSource::Git { .. }))
            .map(|b| b.name)
            .collect(),
    };

    // Finish every authorized refresh before output can fail. Buckets are
    // independent and the batch is bounded by the registry's 256-entry limit.
    let outcomes: Vec<_> = names
        .into_iter()
        .map(|name| {
            store.update(&name).map(|record| {
                let notices = refresh_catalog(&store, &record.name);
                (record, notices)
            })
        })
        .collect();

    let failed = outcomes.iter().any(Result::is_err);
    let mut out = io::stdout().lock();

    let report = (|| -> Result<(), CliError> {
        if outcomes.is_empty() {
            writeln!(out, "No managed buckets to refresh")?;
        }

        for outcome in outcomes {
            match outcome {
                Ok((record, notices)) => {
                    warnings(notices)?;
                    writeln!(
                        out,
                        "Refreshed {} at {}.",
                        record.name,
                        record.revision.as_deref().unwrap_or_default()
                    )?;
                }
                Err(error) => {
                    writeln!(io::stderr().lock(), "error: {error}")?;
                }
            }
        }

        Ok(())
    })();

    complete(report, failed.then_some(CliError::BucketRefreshFailed))
}
