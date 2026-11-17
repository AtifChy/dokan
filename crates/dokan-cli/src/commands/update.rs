//! Refresh explicit source availability before asking the core to update installed closures.
use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{
    Architecture, CacheMode, CancellationToken, InstallStore, PortableInstaller, UpdateBatchReport,
    UpdateOptions, UpdatePackageOutcome, UpdateRequest, VerificationPolicy,
};

use super::sources::SourceResult;
use crate::{
    cli::UpdateArgs,
    error::CliError,
    progress::{BatchAction, Outcome, Progress, batch_wording, update_wording},
};

/// Validate all target forms before mutation and keep bucket-only update available without operands.
pub(crate) fn update(
    path: Option<PathBuf>,
    args: UpdateArgs,
    powershell: Option<PathBuf>,
    progress: &Progress,
) -> Result<(), CliError> {
    if args.global {
        return Err(CliError::UnsupportedOption("--global"));
    }
    if args.independent {
        return Err(CliError::UnsupportedOption("--independent"));
    }
    let wildcard = args.apps.iter().any(|a| a == "*");
    if (args.all && !args.apps.is_empty()) || (wildcard && args.apps.len() != 1) {
        return Err(dokan_core::InstallError::Options {
            reason: "use named apps, --all or '*' separately",
        }
        .into());
    }
    let quiet = Progress::quiet()?;
    let progress = if args.quiet { &quiet } else { progress };
    if args.apps.is_empty() && !args.all {
        if args.force || args.no_cache || args.skip_hash_check {
            return Err(dokan_core::InstallError::Options {
                reason: "package options require APP, --all or '*'",
            }
            .into());
        }
        return super::bucket::refresh_with_output(path, None, progress, args.quiet);
    }
    let requests = if args.all || wildcard {
        vec![UpdateRequest::All]
    } else {
        args.apps
            .iter()
            .map(|a| {
                a.to_str()
                    .ok_or(CliError::NonTextPackageName)
                    .and_then(|s| {
                        s.parse()
                            .map(UpdateRequest::Package)
                            .map_err(CliError::from)
                    })
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut options = super::install::lifecycle_options(Architecture::X64, powershell)?;
    let path = crate::root::path(path)?;
    let root = InstallStore::open(&path)?;
    let store = crate::root::store(Some(path))?;
    options.cache = if args.no_cache {
        CacheMode::Bypass
    } else {
        CacheMode::Use
    };
    options.verification = if args.skip_hash_check {
        VerificationPolicy::Skip
    } else {
        VerificationPolicy::Check
    };
    options.show_hook_status = !args.quiet && !progress.enabled();
    let session = progress.session();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // Keep the token outside the async block so the final report can see cancellation.
    let cancel = CancellationToken::new();
    let result = runtime.block_on(async {
        let token = cancel.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                token.cancel();
            }
        });
        let outcome = async {
            let worker_progress = progress.clone();
            let token = cancel.clone();
            let refreshed = tokio::task::spawn_blocking(move || {
                super::sources::refresh(&store, None, &token, &worker_progress)
            })
            .await??;
            let repository = refreshed.repository;
            let refreshes = refreshed.results;
            let steps = refreshed.steps;
            let refresh_cancelled = refreshed.cancelled;
            // Cancellation stops before update discovery or package work starts.
            if refresh_cancelled || cancel.is_cancelled() {
                progress.resolve_discovery_total(steps);
                return Ok::<_, CliError>((None, refreshes, refresh_cancelled));
            }
            let discovery_steps = steps + 1;
            let mut installer = PortableInstaller::new(options)?;
            installer.set_download_observer(progress.observer());
            installer.set_phase_observer(progress.phase_observer_after(discovery_steps));
            installer.set_package_observer(progress.package_observer());
            progress.step_unknown_total(discovery_steps, "Checking for updates");
            let report = match installer
                .update_requests(
                    &root,
                    repository,
                    requests,
                    UpdateOptions {
                        force: args.force,
                        ..Default::default()
                    },
                    &cancel,
                )
                .await
            {
                Ok(report) => report,
                // Cancellation during discovery still summarizes the buckets it finished.
                Err(dokan_core::InstallError::Cancelled) => {
                    progress.resolve_discovery_total(discovery_steps);
                    return Ok::<_, CliError>((None, refreshes, true));
                }
                Err(error) => return Err(error.into()),
            };
            progress.resolve_discovery_total(discovery_steps);
            Ok((Some(report), refreshes, refresh_cancelled))
        }
        .await;
        signal.abort();
        let _ = signal.await;
        outcome
    });
    let (report, refreshes, refresh_cancelled) = match result {
        Ok(value) => value,
        Err(error) => {
            session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
            return Err(error);
        }
    };
    let counts = UpdateCounts::new(report.as_ref(), &refreshes, refresh_cancelled);
    // The token also catches cancellation during discovery, before any result exists.
    let cancelled = counts.cancelled || cancel.is_cancelled();
    let output = (|| -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        for outcome in refreshes {
            if progress.enabled() {
                continue;
            }
            for notice in outcome.warnings() {
                writeln!(stderr, "warning: {notice}")?;
            }
            // Cancellation is reported once for the whole run, not per bucket.
            if let Err(error) = &outcome.result
                && !matches!(error, dokan_core::BucketError::Cancelled)
            {
                writeln!(stderr, "error: {}: {error}", outcome.name)?;
            }
            if !outcome.managed {
                continue;
            }
        }
        let Some(report) = report else {
            super::report_cancelled(progress, cancelled)?;
            if !progress.enabled() {
                writeln!(stdout, "{}", counts.wording())?;
            }
            return Ok(());
        };
        for result in report.requests {
            // One global cancellation line replaces per-request duplicates.
            if let Err(error) = result
                && !error.is_cancelled()
            {
                writeln!(stderr, "error: {error}")?;
            }
        }
        for package in report.packages {
            if progress.enabled() && progress.was_reported(&package.manifest) {
                continue;
            }
            let (installed, changed) = match package.outcome {
                UpdatePackageOutcome::Updated(value) => (Some(value), true),
                UpdatePackageOutcome::Installed(value) => (Some(value), false),
                UpdatePackageOutcome::Unchanged { .. } => (None, false),
                UpdatePackageOutcome::Failed(error) | UpdatePackageOutcome::Blocked(error) => {
                    if let Some(output) = error.output() {
                        stdout.write_all(&output.stdout.tail)?;
                        stderr.write_all(&output.stderr.tail)?;
                        if output.stdout.truncated() || output.stderr.truncated() {
                            writeln!(stderr, "warning: script output was truncated")?;
                        }
                    }
                    // Cancellation is reported once for the whole run, not per package.
                    if !error.is_cancelled() {
                        writeln!(stderr, "{}: {error}", package.name)?;
                    }
                    (None, false)
                }
            };
            if let Some(value) = installed {
                if let Some(output) = &value.script_output {
                    stdout.write_all(&output.stdout.tail)?;
                    stderr.write_all(&output.stderr.tail)?;
                    if output.stdout.truncated() || output.stderr.truncated() {
                        writeln!(stderr, "warning: script output was truncated")?;
                    }
                }
                if !args.quiet {
                    if changed {
                        writeln!(
                            stdout,
                            "Updated {} {} -> {}",
                            value.record.name,
                            package.previous_version.as_deref().unwrap_or_default(),
                            value.record.version
                        )?;
                    } else {
                        writeln!(
                            stdout,
                            "Installed dependency {} {}",
                            value.record.name, value.record.version
                        )?;
                    }
                }
                for (index, reason) in &value.record.unverified_artifacts {
                    writeln!(
                        stderr,
                        "warning: {} download {} is unverified: {}",
                        value.record.name,
                        index + 1,
                        match reason {
                            dokan_core::UnverifiedReason::MissingHash => "no hash was supplied",
                            dokan_core::UnverifiedReason::Nightly => "nightly build",
                            dokan_core::UnverifiedReason::ExplicitSkip =>
                                "hash checking was explicitly skipped",
                        }
                    )?;
                }
                for notice in &value.notices {
                    writeln!(stderr, "warning: {notice}")?;
                }
            }
        }
        super::report_cancelled(progress, cancelled)?;
        if !progress.enabled() {
            writeln!(stdout, "{}", counts.wording())?;
        }
        Ok(())
    })();
    session.finish_with(if output.is_ok() {
        counts.outcome()
    } else {
        Outcome::Failed(BatchAction::UpdatePackages)
    });
    let output = output.and_then(|()| progress.take_output_error().map_or(Ok(()), Err));
    let failures = counts.failed + counts.bucket_failures;
    super::complete(
        output.map_err(CliError::from),
        (failures > 0 || cancelled).then_some(CliError::Partial { count: failures }),
    )
}

/// Split bucket refreshes from package work so each keeps its own noun and count.
struct UpdateCounts {
    package_phase: bool,
    updated: usize,
    installed: usize,
    failed: usize,
    updated_buckets: usize,
    bucket_failures: usize,
    cancelled: bool,
}

impl UpdateCounts {
    /// Derive counts from what actually ran, including bucket-only runs stopped by Ctrl-C.
    fn new(
        report: Option<&UpdateBatchReport>,
        refreshes: &[SourceResult],
        refresh_cancelled: bool,
    ) -> Self {
        let managed = || refreshes.iter().filter(|outcome| outcome.managed);
        let updated_buckets = managed().filter(|outcome| outcome.result.is_ok()).count();
        // Local registrations are not synchronized, but a missing/unreadable source
        // still makes package lookup incomplete and must affect the command result.
        let bucket_failures = refreshes
            .iter()
            .filter(|outcome| outcome.result.is_err())
            .count();
        let mut cancelled = refresh_cancelled
            || refreshes.iter().any(|outcome| {
                matches!(
                    outcome.result.as_ref().err(),
                    Some(dokan_core::BucketError::Cancelled)
                )
            });
        let (updated, installed, failed) = report.map_or((0, 0, 0), |report| {
            cancelled |= report
                .requests
                .iter()
                .any(|request| request.as_ref().is_err_and(|error| error.is_cancelled()))
                || report.packages.iter().any(|package| {
                    package
                        .outcome
                        .error()
                        .is_some_and(dokan_core::InstallError::is_cancelled)
                });
            (
                report.updated_count(),
                report.installed_count(),
                report.failed_requests(),
            )
        });
        Self {
            package_phase: report.is_some(),
            updated,
            installed,
            failed,
            updated_buckets,
            bucket_failures,
            cancelled,
        }
    }

    /// Bucket-only runs summarize buckets, package runs summarize packages plus bucket notes.
    fn outcome(&self) -> Outcome<'static> {
        if self.package_phase {
            Outcome::Update {
                updated: self.updated,
                installed: self.installed,
                failed: self.failed,
                buckets_failed: self.bucket_failures,
            }
        } else {
            Outcome::Batch {
                action: BatchAction::UpdateBuckets,
                succeeded: self.updated_buckets,
                failed: self.bucket_failures,
            }
        }
    }

    /// Redirected output shares the interactive wording for the same counts.
    fn wording(&self) -> String {
        if self.package_phase {
            update_wording(
                self.updated,
                self.installed,
                self.failed,
                self.bucket_failures,
            )
        } else {
            batch_wording(
                BatchAction::UpdateBuckets,
                self.updated_buckets,
                self.bucket_failures,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use dokan_core::{BucketError, BucketRecord, BucketSource, InstallError};

    use super::*;

    /// Build one managed refresh outcome with a fixture record for successes.
    fn refreshed(name: &str, result: Result<(), BucketError>) -> SourceResult {
        SourceResult {
            name: name.to_owned(),
            managed: true,
            result: result.map(|()| BucketRecord {
                name: name.to_owned(),
                source: BucketSource::Git {
                    repository: "fixture".into(),
                },
                revision: None,
                updated_at: None,
            }),
            index: None,
        }
    }

    /// Cancellation after bucket sync keeps bucket wording and skips package counts.
    #[test]
    fn cancelled_bucket_phase_summarizes_buckets_only() {
        let refreshes = [
            refreshed("nerd-fonts", Ok(())),
            refreshed("versions", Ok(())),
            refreshed("extras", Err(BucketError::Cancelled)),
            refreshed("main", Err(BucketError::Cancelled)),
        ];
        let counts = UpdateCounts::new(None, &refreshes, false);
        assert!(counts.cancelled);
        assert_eq!(counts.wording(), "Updated 2 of 4 buckets");
        assert!(matches!(
            counts.outcome(),
            Outcome::Batch {
                succeeded: 2,
                failed: 2,
                ..
            }
        ));
    }

    /// Cancellation after successful bucket sync is retained when indexing stops early.
    #[test]
    fn cancelled_indexing_marks_an_otherwise_successful_refresh() {
        let refreshes = [refreshed("main", Ok(())), refreshed("extras", Ok(()))];
        let counts = UpdateCounts::new(None, &refreshes, true);
        assert!(counts.cancelled);
        assert_eq!(counts.wording(), "Updated 2 buckets");
    }

    /// Package runs keep package wording and note bucket failures with their own noun.
    #[test]
    fn package_runs_note_bucket_failures_separately() {
        let refreshes = [
            refreshed("main", Ok(())),
            refreshed(
                "extras",
                Err(BucketError::Dirty {
                    name: "extras".into(),
                }),
            ),
        ];
        let report = UpdateBatchReport {
            requests: vec![Err(InstallError::Unsupported { reason: "fixture" })],
            packages: Vec::new(),
        };
        let counts = UpdateCounts::new(Some(&report), &refreshes, false);
        assert!(!counts.cancelled);
        assert_eq!(
            counts.wording(),
            "Failed to update 1 package (1 bucket failed)"
        );
        assert!(matches!(
            counts.outcome(),
            Outcome::Update {
                failed: 1,
                buckets_failed: 1,
                ..
            }
        ));
    }

    /// Cancelled package requests mark the run for one global cancellation line.
    #[test]
    fn cancelled_package_requests_set_the_cancellation_flag() {
        let report = UpdateBatchReport {
            requests: vec![Err(InstallError::Download {
                artifact: 0,
                source: dokan_core::DownloadError::Cancelled,
            })],
            packages: Vec::new(),
        };
        let counts = UpdateCounts::new(Some(&report), &[], false);
        assert!(counts.cancelled);
        assert!(counts.package_phase);
        assert_eq!(counts.wording(), "Failed to update 1 package");
    }
}
