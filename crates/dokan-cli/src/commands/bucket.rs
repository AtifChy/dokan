use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{BucketRecord, BucketSource, BucketStore, CancellationToken, KNOWN_BUCKETS};

use crate::{
    cli::{BucketAction, BucketArgs},
    commands::{complete, refresh_catalog, warnings},
    error::CliError,
    progress::Outcome,
    root::store,
};

/// Manage bucket sources and render their paths for the terminal.
pub(crate) fn bucket(
    root: Option<PathBuf>,
    args: BucketArgs,
    progress: crate::progress::Progress,
) -> Result<(), CliError> {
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
            // Add frames like install: clone steps then a shared Done outcome.
            let session = progress.session();
            // Clone rows key by the lowercase name the core will confirm anyway.
            let observed = if local {
                None
            } else {
                progress.bucket_observer(&name)
            };
            let added = add(store, name.clone(), repo, local, observed);
            match added {
                Ok((store, record)) => {
                    progress.finish_bucket(&name, true);
                    warnings(refresh_catalog(&store, &record.name))?;
                    writeln!(
                        out,
                        "Added bucket '{}' ({}).",
                        record.name,
                        dunce::simplified(&store.path(&record)).display()
                    )?;
                    session.finish_with(Outcome::Done(Some(format!(
                        "bucket '{}' added",
                        record.name
                    ))));
                }
                Err(error) => {
                    progress.finish_bucket(&name, false);
                    return Err(error);
                }
            }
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

/// Register Ctrl+C before starting blocking Git work, then await cleanup after cancellation.
fn add(
    store: BucketStore,
    name: String,
    repo: Option<PathBuf>,
    local: bool,
    notify: Option<dokan_core::BucketObserver>,
) -> Result<(BucketStore, BucketRecord), CliError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let worker = async move {
            tokio::task::spawn_blocking(move || {
                let record = match (repo, local) {
                    (Some(path), true) => store.add_with_cancel(
                        &name,
                        BucketSource::Local { path },
                        &worker_cancel,
                    )?,
                    (Some(repository), false) => store.add_observed(
                        &name,
                        BucketSource::Git { repository },
                        &worker_cancel,
                        notify,
                    )?,
                    (None, false) => store.add_known_observed(&name, &worker_cancel, notify)?,
                    (None, true) => unreachable!("Clap requires a local path"),
                };
                Ok((store, record))
            })
            .await?
        };
        tokio::pin!(worker);
        tokio::select! {
            biased;
            signal = tokio::signal::ctrl_c() => {
                cancel.cancel();
                let result = worker.await;
                signal?;
                result
            }
            result = &mut worker => result,
        }
    })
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
