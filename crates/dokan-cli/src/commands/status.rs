use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{BucketError, BucketSource, BucketStatusResult, BucketStore, CancellationToken};

use crate::{
    cli::StatusArgs,
    error::CliError,
    progress::{BatchAction, Outcome, Progress},
};

/// Report installed app and managed bucket status without checking out bucket changes.
pub(crate) fn status(
    path: Option<PathBuf>,
    args: StatusArgs,
    progress: &Progress,
) -> Result<(), CliError> {
    let root = crate::root::path(path)?;
    let store = crate::root::store(Some(root.clone()))?;
    let session = progress.session();
    let records = store.list()?;
    let has_managed_buckets = records
        .iter()
        .any(|record| matches!(record.source, BucketSource::Git { .. }));
    let remote = if args.local || !has_managed_buckets {
        Vec::new()
    } else {
        progress.transient_phase("Checking buckets");
        match check_remote_status(root.clone(), progress) {
            Ok(results) => results,
            Err(CliError::Bucket(error)) if matches!(error.as_ref(), BucketError::Cancelled) => {
                super::report_cancelled(progress, true)?;
                session.finish_cancelled();
                return Err(CliError::Partial { count: 0 });
            }
            Err(error) => {
                session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
                return Err(error);
            }
        }
    };

    if remote
        .iter()
        .any(|result| matches!(result.result, Err(BucketError::Cancelled)))
    {
        super::report_cancelled(progress, true)?;
        session.finish_cancelled();
        return Err(CliError::Partial { count: 0 });
    }

    let mut stderr = io::stderr().lock();
    let mut buckets_failed = 0;
    let mut buckets_outdated = 0;
    for result in remote {
        match result.result {
            Ok(true) => buckets_outdated += 1,
            Ok(false) => (),
            Err(error) => {
                buckets_failed += 1;
                write_check_error(progress, &mut stderr, &result.name, &error.to_string())?;
            }
        }
    }
    if buckets_outdated > 0 {
        let message = format!(
            "{} bucket{} out of date. Run 'dokan update' to get the latest changes.",
            buckets_outdated,
            if buckets_outdated == 1 {
                " is"
            } else {
                "s are"
            }
        );
        if progress.enabled() {
            progress.warning(&message);
        } else {
            writeln!(stderr, "{message}")?;
        }
    }

    let repository = store.repository()?;
    progress.transient_phase("Checking for updates");
    let has_user_apps = root.join("apps").is_dir();
    let global_root = crate::root::global_path()
        .ok()
        .filter(|path| path.join("apps").is_dir() && path.join("state/install").is_dir());
    let has_apps = has_user_apps || global_root.is_some();
    let checked = if has_apps {
        let result = (|| -> Result<super::update::AvailableUpdateRows, CliError> {
            let mut combined = if has_user_apps {
                super::update::installed_updates(&root, &repository, progress, &mut stderr)?
            } else {
                super::update::AvailableUpdateRows::default()
            };
            if let Some(global_path) = global_root {
                match super::update::installed_updates_scoped(
                    &global_path,
                    &repository,
                    true,
                    progress,
                    &mut stderr,
                ) {
                    Ok(global_rows) => combined.extend(global_rows),
                    Err(error) => {
                        write_check_error(progress, &mut stderr, "global", &error.to_string())?;
                    }
                }
            }
            Ok(combined)
        })();
        match result {
            Ok(checked) => checked,
            Err(error) => {
                session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
                return Err(error);
            }
        }
    } else {
        if !progress.enabled() {
            writeln!(io::stdout().lock(), "No apps installed")?;
        }
        super::update::AvailableUpdateRows::default()
    };
    let failed = checked.failed;
    let outcome = if has_apps {
        match super::update::write_available_report(
            checked,
            buckets_failed,
            buckets_outdated,
            progress,
        ) {
            Ok(outcome) => outcome,
            Err(error) => {
                session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
                return Err(error);
            }
        }
    } else {
        Outcome::CheckUpdates {
            available: 0,
            unknown: 0,
            failed: 0,
            skipped: 0,
            buckets_failed,
            buckets_outdated,
        }
    };
    let report = progress
        .take_output_error()
        .map_or(Ok(()), |error| Err(error.into()));
    session.finish_with(outcome);
    let failures = failed + buckets_failed;
    super::complete(
        report,
        (failures > 0).then_some(CliError::Partial { count: failures }),
    )
}

/// Fetch remote refs on a blocking worker while forwarding Ctrl-C cancellation.
fn check_remote_status(
    root: PathBuf,
    progress: &Progress,
) -> Result<Vec<BucketStatusResult>, CliError> {
    let cancel = CancellationToken::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let token = cancel.clone();
        let signal_token = cancel.clone();
        let cancellation_progress = progress.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal_token.cancel();
                let _ = super::cancellation_notice(&cancellation_progress, "Checking buckets");
            }
        });
        let result =
            tokio::task::spawn_blocking(move || BucketStore::new(root).check_remote_status(&token))
                .await;
        signal.abort();
        let _ = signal.await;
        result
    })?;
    result.map_err(CliError::from)
}

/// Route per-bucket check failures through the terminal coordinator when active.
fn write_check_error(
    progress: &Progress,
    stderr: &mut impl Write,
    name: &str,
    error: &str,
) -> io::Result<()> {
    if progress.enabled() {
        progress.error(&format!("error: {name}: {error}"));
        Ok(())
    } else {
        writeln!(stderr, "error: {name}: {error}")
    }
}
