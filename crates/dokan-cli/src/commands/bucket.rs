use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use dokan_core::{
    BucketRecord, BucketSource, BucketStore, CancellationToken, CatalogLimits, KNOWN_BUCKETS,
    SearchCacheEvent,
};

use crate::{
    cli::{BucketAction, BucketArgs},
    commands::{complete, refresh_catalog, warnings},
    error::CliError,
    progress::{BatchAction, BucketChange, Outcome},
    root::store,
    table,
};

pub(super) const DEFAULT_BUCKET: &str = "main";
pub(super) const NO_BUCKETS: &str = "No buckets registered. Add one with 'dokan bucket add main'.";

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

        let colors = output.is_terminal() && console::colors_enabled();
        let truecolor = colors && super::discover::terminal_supports_truecolor();
        let headers = ["Name", "Source"];
        let rows = KNOWN_BUCKETS.iter().map(|(name, url)| {
            [
                super::discover::bucket_label(name, colors, truecolor),
                url.to_string(),
            ]
        });

        table::write_rows(&mut out, headers, rows, output)?;

        return Ok(());
    }

    if let BucketAction::Update { name, force } = args.action {
        return refresh(root, name, force, &progress);
    }

    let store = store(root)?;
    let mut out = io::stdout();
    match args.action {
        BucketAction::Add { name, repo, local } => {
            // Add frames like install, ending with the action and elapsed time.
            let session = progress.session();
            let key = name.to_ascii_lowercase();
            match add_and_index(store, name, repo, local, &progress) {
                Ok((store, record, notices)) => {
                    if !progress.enabled() {
                        warnings(notices)?;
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
                writeln!(out, "{NO_BUCKETS}")?;
            } else {
                let manifest_counts: std::collections::HashMap<_, _> = store
                    .repository()?
                    .manifest_counts(CatalogLimits::default())?
                    .into_iter()
                    .collect();
                let output = table::stdout_output();
                let colors = output.is_terminal() && console::colors_enabled();
                let truecolor = colors && super::discover::terminal_supports_truecolor();
                let headers = ["Name", "Source", "Manifests", "Updated"];
                let rows = records.into_iter().map(|record| {
                    let source = match record.source {
                        BucketSource::Git { repository } => repository,
                        BucketSource::Local { path } => path,
                    };
                    let manifests = manifest_counts
                        .get(&record.name.to_ascii_lowercase())
                        .copied()
                        .unwrap_or_default();
                    [
                        super::discover::bucket_label(&record.name, colors, truecolor),
                        dunce::simplified(&source).display().to_string(),
                        manifests.to_string(),
                        table::updated_stamp(record.updated_at),
                    ]
                });

                table::write_rows(&mut out, headers, rows, output)?;
            }
        }
        BucketAction::Rm { name } => {
            let session = progress.session();
            let key = name.to_ascii_lowercase();
            progress.heading("Removing bucket");
            progress.live_start_named(&key, &key, "", "removing");
            if let Err(error) = store.remove(&name) {
                progress.live_finish_named(&key, &key, Err(None));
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
            progress.live_update_named(&key, "clearing cache", None);
            let warning = store
                .remove_search_cache(&name)
                .err()
                .map(|error| format!("bucket removed, but search cache cleanup failed: {error}"));
            progress.live_finish_named(&key, &key, Ok(()));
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

/// Add and index a bucket referenced by a Scoopfile using shared progress rows.
pub(super) fn add_for_import(
    root: &Path,
    name: String,
    source: BucketSource,
    progress: &crate::progress::Progress,
) -> Result<BucketRecord, CliError> {
    let store = BucketStore::new(root);
    let (repo, local) = match source {
        BucketSource::Local { path } => (Some(path), true),
        BucketSource::Git { repository } => (Some(repository), false),
    };
    let (_, record, notices) = add_and_index(store, name, repo, local, progress)?;
    if !progress.enabled() {
        for notice in notices {
            let _ = writeln!(io::stderr().lock(), "warning: {notice}");
        }
    }
    Ok(record)
}

/// Add the default `main` bucket when an install starts with an empty registry.
pub(super) fn add_default(
    root: &Path,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    let store = BucketStore::new(root);
    let (_, record, notices) =
        add_and_index(store, DEFAULT_BUCKET.to_owned(), None, false, progress)?;
    if !progress.enabled() {
        for notice in notices {
            let _ = writeln!(io::stderr().lock(), "warning: {notice}");
        }
        let _ = writeln!(io::stderr().lock(), "Added bucket '{}'.", record.name);
    }
    Ok(())
}

/// Clone or register a bucket and refresh its search index with shared progress rows.
fn add_and_index(
    store: BucketStore,
    name: String,
    repo: Option<PathBuf>,
    local: bool,
    progress: &crate::progress::Progress,
) -> Result<(BucketStore, BucketRecord, Vec<String>), CliError> {
    let key = name.to_ascii_lowercase();
    // Clone rows key by the lowercase name the core will confirm anyway.
    let observed = if local {
        progress.heading("Registering bucket");
        progress.live_start_named(&key, &key, "", "registering");
        None
    } else {
        progress.bucket_observer(&key)
    };
    match add(store, name, repo, local, observed) {
        Ok((store, record)) => {
            if local {
                progress.live_finish_named(&key, &key, Ok(()));
            } else {
                progress.finish_bucket(&key, true);
            }
            let observer: dokan_core::SearchCacheObserver = {
                let progress = progress.clone();
                Arc::new(move |event| match event {
                    SearchCacheEvent::Started { .. } => {
                        progress.transient_phase("Updating search index")
                    }
                    SearchCacheEvent::Completed { .. } => progress.finish_phase(),
                })
            };
            let notices = refresh_catalog(&store, &record.name, Some(observer));
            if progress.enabled() {
                for notice in &notices {
                    progress.heading_warning(notice);
                }
            }
            Ok((store, record, notices))
        }
        Err(error) => {
            if local {
                progress.live_finish_named(&key, &key, Err(None));
            } else {
                progress.finish_bucket(&key, false);
            }
            Err(error)
        }
    }
}

/// Register Ctrl+C before starting blocking Git work, then await cleanup after cancellation.
fn add(
    store: BucketStore,
    name: String,
    repo: Option<PathBuf>,
    local: bool,
    notify: Option<dokan_core::BucketObserver>,
) -> Result<(BucketStore, BucketRecord), CliError> {
    let runtime = super::build_runtime()?;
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
    force: bool,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    refresh_with_output(
        root,
        name,
        force,
        progress,
        false,
        "Cancelling bucket refresh",
    )
}

/// Share bucket-only refresh and quiet update without changing the active command grammar.
pub(super) fn refresh_with_output(
    root: Option<PathBuf>,
    name: Option<String>,
    force: bool,
    progress: &crate::progress::Progress,
    quiet: bool,
    cancelling: &'static str,
) -> Result<(), CliError> {
    let store = store(root)?;
    let config = dokan_core::config::ConfigStore::new(store.root()).load()?;
    let session = progress.session();
    let requested = name.clone();

    // Finish every authorized refresh before output can fail. Buckets are
    // independent and the batch is bounded by the registry's 256-entry limit.
    let worker_progress = progress.clone();
    let outcomes = super::run_blocking_cancellable(progress, cancelling, move |cancel| {
        super::sources::refresh(
            &store,
            name.as_deref(),
            force,
            &config,
            &cancel,
            &worker_progress,
        )
        .map_err(CliError::from)
    })?;

    // Cancellation rows identify interrupted work, so no batch-wide error is needed.
    let cancelled = outcomes.cancelled
        || outcomes.entries.iter().any(|outcome| {
            matches!(
                outcome.result.as_ref().err(),
                Some(dokan_core::BucketError::Cancelled)
            )
        });
    let failures = outcomes
        .entries
        .iter()
        .filter(|outcome| {
            outcome.managed
                && outcome
                    .result
                    .as_ref()
                    .is_err_and(|error| !matches!(error, dokan_core::BucketError::Cancelled))
        })
        .count();
    let skipped = outcomes
        .entries
        .iter()
        .filter(|outcome| outcome.managed && outcome.skipped && outcome.result.is_ok())
        .count();
    let updated = outcomes
        .entries
        .iter()
        .filter(|outcome| outcome.managed && !outcome.skipped && outcome.result.is_ok())
        .count();
    let all_fresh = updated == 0 && failures == 0 && skipped > 0;
    let local_only = updated + failures + skipped == 0 && outcomes.index_started;
    let empty = updated + failures + skipped == 0 && !local_only;
    let mut out = io::stdout();

    let report = (|| -> Result<(), CliError> {
        if empty && !cancelled && !quiet && !progress.enabled() {
            writeln!(out, "No managed buckets to refresh")?;
        } else if all_fresh && !cancelled && !quiet && !progress.enabled() {
            if let Some(bucket) = &requested {
                writeln!(
                    out,
                    "Bucket '{bucket}' was synced recently (use --force to refresh)."
                )?;
            } else {
                writeln!(out, "All buckets synced recently (use --force to refresh).")?;
            }
        }

        for outcome in outcomes.entries {
            if progress.enabled() {
                continue;
            }
            warnings(super::sources::entry_warnings(&outcome))?;
            if !outcome.managed {
                if let Err(error) = outcome.result {
                    writeln!(io::stderr().lock(), "warning: {}: {error}", outcome.name)?;
                }
                continue;
            }
            if outcome.skipped && outcome.result.is_ok() {
                continue;
            }
            match outcome.result {
                Ok(record) => {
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
                    if !matches!(error, dokan_core::BucketError::Cancelled) {
                        writeln!(io::stderr().lock(), "error: {error}")?;
                    }
                }
            }
        }

        if local_only && !cancelled && !progress.enabled() {
            writeln!(out, "Source refresh finished")?;
        } else if quiet && !cancelled {
            writeln!(out, "Updated {updated} buckets, {failures} failed")?;
        }

        Ok(())
    })();

    if cancelled {
        session.finish_cancelled();
    } else {
        session.finish_with(if report.is_ok() && all_fresh {
            Outcome::BucketsFresh { count: skipped }
        } else if report.is_ok() && local_only {
            Outcome::Sources
        } else if report.is_ok() && empty {
            Outcome::NoBuckets
        } else if report.is_ok() {
            Outcome::Batch {
                action: BatchAction::UpdateBuckets,
                succeeded: updated,
                failed: failures,
            }
        } else {
            Outcome::Failed(BatchAction::UpdateBuckets)
        });
    }
    let report = report.and_then(|()| {
        progress
            .take_output_error()
            .map_or(Ok(()), |error| Err(error.into()))
    });
    complete(
        report,
        (failures > 0 || cancelled).then_some(if progress.enabled() {
            CliError::Partial { count: failures }
        } else if failures > 0 {
            CliError::BucketRefreshFailed
        } else {
            CliError::Partial { count: 0 }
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
