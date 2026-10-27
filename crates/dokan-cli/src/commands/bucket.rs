use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{BucketRecord, BucketSource, BucketStore, CancellationToken, KNOWN_BUCKETS};

use crate::{
    cli::{BucketAction, BucketArgs},
    commands::{complete, refresh_catalog, warnings},
    error::CliError,
    progress::{BatchAction, BucketChange, Outcome},
    root::store,
    table,
};

/// Manage bucket sources and render their paths for the terminal.
pub(crate) fn bucket(
    root: Option<PathBuf>,
    args: BucketArgs,
    progress: crate::progress::Progress,
) -> Result<(), CliError> {
    // Known names, like help/version, do not need a root or initalize storage.
    if matches!(args.action, BucketAction::Known) {
        let output = table::stdout_output();
        let mut out = io::stdout().lock();

        let headers = ["Name", "Source"];
        let rows = KNOWN_BUCKETS
            .iter()
            .map(|(name, url)| [name.to_string(), url.to_string()]);

        table::write_rows(&mut out, headers, rows, output)?;

        return Ok(());
    }

    if let BucketAction::Update { name } = args.action {
        return refresh(root, name, &progress);
    }

    let store = store(root)?;
    let mut out = io::stdout();
    match args.action {
        BucketAction::Add { name, repo, local } => {
            // Add frames like install, ending with the action and elapsed time.
            let session = progress.session();
            let key = name.to_ascii_lowercase();
            // Clone rows key by the lowercase name the core will confirm anyway.
            let observed = if local {
                progress.step(1, 2, "Registering bucket");
                progress.operation(&key, "registering");
                None
            } else {
                progress.bucket_observer(&key)
            };
            let added = add(store, name, repo, local, observed);
            match added {
                Ok((store, record)) => {
                    if local {
                        progress.finish_operation(&key, true);
                    } else {
                        progress.finish_bucket(&key, true);
                    }
                    let steps = if local { 2 } else { 4 };
                    progress.step(steps, steps, "Updating search index");
                    progress.operation(&key, "indexing");
                    let notices = refresh_catalog(&store, &record.name);
                    progress.finish_operation(&key, true);
                    if progress.enabled() {
                        for notice in notices {
                            progress.warning(&notice);
                        }
                    } else {
                        warnings(notices)?;
                    }
                    if !progress.enabled() {
                        writeln!(
                            out,
                            "Added bucket '{}' ({}).",
                            record.name,
                            dunce::simplified(&store.path(&record)).display()
                        )?;
                    }
                    session.finish_with(Outcome::Bucket {
                        change: BucketChange::Add,
                        name: &record.name,
                        succeeded: true,
                    });
                    if let Some(error) = progress.take_output_error() {
                        return Err(error.into());
                    }
                }
                Err(error) => {
                    if local {
                        progress.finish_operation(&key, false);
                    } else {
                        progress.finish_bucket(&key, false);
                    }
                    return Err(failure(
                        &progress,
                        session,
                        error,
                        Outcome::Bucket {
                            change: BucketChange::Add,
                            name: &key,
                            succeeded: false,
                        },
                    ));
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
                let output = table::stdout_output();
                let headers = ["Name", "Source", "Revision", "Updated"];
                let rows = records.into_iter().map(|record| {
                    let source = match record.source {
                        BucketSource::Git { repository } => repository,
                        BucketSource::Local { path } => path,
                    };
                    [
                        record.name,
                        dunce::simplified(&source).display().to_string(),
                        record.revision.as_deref().unwrap_or("local").to_string(),
                        table::updated_stamp(record.updated_at),
                    ]
                });

                table::write_rows(&mut out, headers, rows, output)?;
            }
        }
        BucketAction::Rm { name } => {
            let session = progress.session();
            let key = name.to_ascii_lowercase();
            progress.step(1, 1, "Removing bucket");
            progress.operation(&key, "removing");
            if let Err(error) = store.remove(&name) {
                progress.finish_operation(&key, false);
                return Err(failure(
                    &progress,
                    session,
                    error.into(),
                    Outcome::Bucket {
                        change: BucketChange::Remove,
                        name: &key,
                        succeeded: false,
                    },
                ));
            }
            progress.operation_status(&key, "clearing cache");
            let warning = store
                .remove_search_cache(&name)
                .err()
                .map(|error| format!("bucket removed, but search cache cleanup failed: {error}"));
            progress.finish_operation(&key, true);
            if let Some(warning) = warning {
                if progress.enabled() {
                    progress.warning(&warning);
                } else {
                    warnings(vec![warning])?;
                }
            }
            if !progress.enabled() {
                writeln!(out, "Removed bucket '{key}'.")?;
            }
            session.finish_with(Outcome::Bucket {
                change: BucketChange::Remove,
                name: &key,
                succeeded: true,
            });
            if let Some(error) = progress.take_output_error() {
                return Err(error.into());
            }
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

pub(crate) fn refresh(
    root: Option<PathBuf>,
    name: Option<String>,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    refresh_with_output(root, name, progress, false)
}

/// Share bucket-only refresh and quiet update without changing the active command grammar.
pub(super) fn refresh_with_output(
    root: Option<PathBuf>,
    name: Option<String>,
    progress: &crate::progress::Progress,
    quiet: bool,
) -> Result<(), CliError> {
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
    let session = progress.session();
    if names.is_empty() && progress.enabled() {
        session.finish_with(Outcome::NoBuckets);
        return progress
            .take_output_error()
            .map_or(Ok(()), |error| Err(error.into()));
    }
    progress.register_labels(names.iter().map(String::as_str));
    progress.step(1, 1, "Updating buckets");

    // Finish every authorized refresh before output can fail. Buckets are
    // independent and the batch is bounded by the registry's 256-entry limit.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let worker_progress = progress.clone();
    let outcomes = runtime.block_on(async move {
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                token.cancel();
            }
        });
        let result = tokio::task::spawn_blocking(move || {
            names
                .into_iter()
                .map(|name| {
                    worker_progress.operation(&name, "updating");
                    let result = store
                        .update_observed(&name, &cancel, worker_progress.refresh_observer(&name))
                        .map(|record| {
                            worker_progress.operation_status(&name, "indexing");
                            let notices = refresh_catalog(&store, &record.name);
                            (record, notices)
                        });
                    worker_progress.finish_operation(&name, result.is_ok());
                    if worker_progress.enabled() {
                        match &result {
                            Ok((_, notices)) => {
                                for notice in notices {
                                    worker_progress.warning(notice);
                                }
                            }
                            Err(error) => worker_progress.error(&format!("error: {error}")),
                        }
                    }
                    result
                })
                .collect::<Vec<_>>()
        })
        .await;
        signal.abort();
        let _ = signal.await;
        result
    })?;

    let failures = outcomes.iter().filter(|result| result.is_err()).count();
    let updated = outcomes.len() - failures;
    let mut out = io::stdout();

    let report = (|| -> Result<(), CliError> {
        if outcomes.is_empty() && !quiet {
            if progress.enabled() {
                progress.message("No managed buckets to refresh");
            } else {
                writeln!(out, "No managed buckets to refresh")?;
            }
        }

        for outcome in outcomes {
            if progress.enabled() {
                continue;
            }
            match outcome {
                Ok((record, notices)) => {
                    warnings(notices)?;
                    if !quiet {
                        writeln!(
                            out,
                            "Refreshed {} at {}.",
                            record.name,
                            record.revision.as_deref().unwrap_or_default()
                        )?;
                    }
                }
                Err(error) => {
                    writeln!(io::stderr().lock(), "error: {error}")?;
                }
            }
        }

        if quiet {
            writeln!(out, "Updated {updated} buckets, {failures} failed")?;
        }

        Ok(())
    })();

    session.finish_with(if report.is_ok() {
        Outcome::Batch {
            action: BatchAction::UpdateBuckets,
            succeeded: updated,
            failed: failures,
        }
    } else {
        Outcome::Failed(BatchAction::UpdateBuckets)
    });
    let report = report.and_then(|()| {
        progress
            .take_output_error()
            .map_or(Ok(()), |error| Err(error.into()))
    });
    complete(
        report,
        (failures > 0).then_some(if progress.enabled() {
            CliError::Partial { count: failures }
        } else {
            CliError::BucketRefreshFailed
        }),
    )
}

/// Complete terminal failure reporting once, leaving plain error rendering to main.
fn failure(
    progress: &crate::progress::Progress,
    session: crate::progress::Session,
    error: CliError,
    outcome: Outcome<'_>,
) -> CliError {
    if progress.enabled() {
        progress.error(&format!("error: {error}"));
    }
    session.finish_with(outcome);
    if let Some(error) = progress.take_output_error()
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return error.into();
    }
    if progress.enabled() {
        CliError::Partial { count: 1 }
    } else {
        error
    }
}
