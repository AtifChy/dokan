//! Refresh explicit source availability before asking the core to update installed closures.
use std::{
    cmp::Ordering,
    io::{self, Write},
    path::{Path, PathBuf},
};

use dokan_core::{
    Architecture, CacheMode, CancellationToken, InstallStore, LoadedManifest, LocalRepository,
    PackageSpec, PortableInstaller, UpdateBatchReport, UpdateOptions, UpdatePackageOutcome,
    UpdateRequest, VerificationPolicy, compare_versions,
};

use super::sources::{SourceResult, sync_error};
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
            reason: "use named apps or --all separately",
        }
        .into());
    }
    let quiet = Progress::quiet()?;
    let progress = if args.quiet { &quiet } else { progress };
    if args.apps.is_empty() && !args.all {
        if args.force || args.no_cache || args.skip_hash_check {
            return Err(dokan_core::InstallError::Options {
                reason: "package options require APP or --all",
            }
            .into());
        }
        return check_available(path, progress);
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
    progress.set_verbose(args.verbose);
    let session = progress.session();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // Keep the token outside the async block so the final report can see cancellation.
    let cancel = CancellationToken::new();
    let result = runtime.block_on(async {
        let token = cancel.clone();
        let cancellation_progress = progress.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                token.cancel();
                let _ = super::cancellation_notice(&cancellation_progress, "Cancelling update");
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
            let refresh_cancelled = refreshed.cancelled;
            // Cancellation stops before update discovery or package work starts.
            if refresh_cancelled || cancel.is_cancelled() {
                return Ok::<_, CliError>((None, refreshes, refresh_cancelled));
            }
            let mut installer = PortableInstaller::new(options)?;
            installer.set_download_observer(progress.observer());
            installer.set_phase_observer(progress.phase_observer());
            installer.set_package_observer(progress.package_observer());
            progress.transient_phase("Checking for updates");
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
                    return Ok::<_, CliError>((None, refreshes, true));
                }
                Err(error) => return Err(error.into()),
            };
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
        if !progress.enabled() {
            write_refresh_diagnostics(&refreshes, &mut stderr)?;
        }
        let Some(report) = report else {
            if !progress.enabled() && !cancelled {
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
                UpdatePackageOutcome::Unchanged {
                    reason: dokan_core::UpdateSkipReason::Held,
                    ..
                } => {
                    writeln!(
                        stderr,
                        "warning: {} is held and was not updated",
                        package.name
                    )?;
                    (None, false)
                }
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
                for note in &value.notes {
                    stdout.write_all(b"note: ")?;
                    stdout.write_all(note.as_bytes())?;
                    if !note.ends_with(['\r', '\n']) {
                        writeln!(stdout)?;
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
        if !progress.enabled() && !cancelled {
            writeln!(stdout, "{}", counts.wording())?;
        }
        Ok(())
    })();
    if cancelled {
        session.finish_cancelled();
    } else {
        session.finish_with(if output.is_ok() {
            counts.outcome()
        } else {
            Outcome::Failed(BatchAction::UpdatePackages)
        });
    }
    let output = output.and_then(|()| progress.take_output_error().map_or(Ok(()), Err));
    let failures = counts.failed + counts.bucket_failures;
    super::complete(
        output.map_err(CliError::from),
        (failures > 0 || cancelled).then_some(CliError::Partial { count: failures }),
    )
}

/// Refresh sources, then compare installed versions without invoking package execution.
fn check_available(path: Option<PathBuf>, progress: &Progress) -> Result<(), CliError> {
    let bucket_store = crate::root::store(path)?;
    let root = bucket_store.root().to_owned();
    let session = progress.session();
    let cancel = CancellationToken::new();
    let worker_progress = progress.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let refreshed = runtime.block_on(async {
        let token = cancel.clone();
        let cancellation_progress = progress.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                token.cancel();
                let _ =
                    super::cancellation_notice(&cancellation_progress, "Cancelling update check");
            }
        });
        let result = tokio::task::spawn_blocking(move || {
            super::sources::refresh(&bucket_store, None, &cancel, &worker_progress)
        })
        .await;
        signal.abort();
        let _ = signal.await;
        result
    })??;

    let cancelled = refreshed.cancelled
        || refreshed.results.iter().any(|outcome| {
            matches!(
                outcome.result.as_ref().err(),
                Some(dokan_core::BucketError::Cancelled)
            )
        });
    if cancelled {
        session.finish_cancelled();
        return Err(CliError::Partial { count: 0 });
    }

    let mut stderr = io::stderr().lock();
    let bucket_failures = refreshed
        .results
        .iter()
        .filter(|outcome| outcome.result.is_err())
        .count();
    if !progress.enabled() {
        write_refresh_diagnostics(&refreshed.results, &mut stderr)?;
    }

    let (outcome, failed) = if !root.join("apps").is_dir() {
        if !progress.enabled() {
            writeln!(io::stdout().lock(), "No apps installed")?;
        }
        (
            Outcome::CheckUpdates {
                available: 0,
                unknown: 0,
                failed: 0,
                skipped: 0,
                buckets_failed: bucket_failures,
                buckets_outdated: 0,
            },
            0,
        )
    } else {
        progress.transient_phase("Checking for updates");
        let checked = installed_updates(&root, &refreshed.repository, progress, &mut stderr)
            .and_then(|checked| {
                let failed = checked.failed;
                write_available_report(checked, bucket_failures, 0, progress)
                    .map(|outcome| (outcome, failed))
            });
        match checked {
            Ok(outcome) => outcome,
            Err(error) => {
                session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
                return Err(error);
            }
        }
    };
    session.finish_with(outcome);
    let report = progress
        .take_output_error()
        .map_or(Ok(()), |error| Err(error.into()));
    let failures = failed + bucket_failures;
    super::complete(
        report,
        (failures > 0).then_some(CliError::Partial { count: failures }),
    )
}

/// Emit refresh diagnostics for output modes that do not observe live source events.
fn write_refresh_diagnostics(
    refreshes: &[SourceResult],
    stderr: &mut impl Write,
) -> io::Result<()> {
    for outcome in refreshes {
        for notice in outcome.warnings() {
            writeln!(stderr, "warning: {notice}")?;
        }
        // Cancellation is reported once for the whole run.
        if let Err(error) = &outcome.result
            && !matches!(error, dokan_core::BucketError::Cancelled)
        {
            writeln!(stderr, "{}", sync_error(&outcome.name, error))?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateVersion {
    Newer,
    Current,
    Unknown,
}

#[derive(Default)]
pub(super) struct AvailableUpdateRows {
    rows: Vec<[String; 5]>,
    held: Vec<[String; 5]>,
    unknown: Vec<[String; 5]>,
    pub failed: usize,
    skipped: usize,
}

/// Render update rows shared by status checks and bare update.
pub(super) fn write_available_report(
    checked: AvailableUpdateRows,
    bucket_failures: usize,
    buckets_outdated: usize,
    progress: &Progress,
) -> Result<Outcome<'static>, CliError> {
    let AvailableUpdateRows {
        mut rows,
        held,
        unknown,
        failed,
        skipped,
    } = checked;
    let outcome = Outcome::CheckUpdates {
        available: rows.len(),
        unknown: unknown.len(),
        failed,
        skipped,
        buckets_failed: bucket_failures,
        buckets_outdated,
    };
    rows.extend(unknown);
    rows.extend(held);
    let mut stdout = io::stdout().lock();
    if !rows.is_empty() {
        crate::table::write_rows(
            &mut stdout,
            ["Name", "Installed", "Available", "Source", "Status"],
            rows,
            crate::table::stdout_output(),
        )?;
    } else if !progress.enabled() && failed == 0 && bucket_failures == 0 && skipped == 0 {
        let message = if buckets_outdated == 0 {
            "Everything is up to date"
        } else {
            "No available updates"
        };
        writeln!(stdout, "{message}")?;
    }
    if !progress.enabled()
        && let Some(message) = outcome.incomplete_check_wording()
    {
        writeln!(stdout, "{message}")?;
    }
    Ok(outcome)
}

/// Compare installed packages with manifests from the supplied local repository.
pub(super) fn installed_updates(
    root: &Path,
    repository: &LocalRepository,
    progress: &Progress,
    stderr: &mut impl Write,
) -> Result<AvailableUpdateRows, CliError> {
    let mut checked = AvailableUpdateRows::default();

    for package in InstallStore::list_readonly(root)? {
        let name = package.record.name;
        let held = package.record.held;
        let source = package
            .record
            .bucket
            .as_deref()
            .unwrap_or("local")
            .to_owned();
        let current = &package.record.version;
        if held {
            let candidate = if let Some(bucket) = package.record.bucket.as_deref() {
                let spec: PackageSpec = format!("{bucket}/{name}").parse()?;
                repository
                    .load(&spec)
                    .map(|loaded| loaded.manifest().manifest().version.clone())
            } else {
                LoadedManifest::from_path(&package.record.source_manifest)
                    .map(|manifest| manifest.manifest().version.clone())
            }
            .ok();
            let available = candidate.as_deref().is_some_and(|candidate| {
                check_candidate_version(current, candidate)
                    .is_ok_and(|candidate| candidate == CandidateVersion::Newer)
            });
            checked.held.push([
                name,
                current.clone(),
                if available {
                    candidate.unwrap_or_default()
                } else {
                    String::new()
                },
                source,
                if available {
                    "Held (update available)".to_owned()
                } else {
                    "Held".to_owned()
                },
            ]);
            continue;
        }
        let candidate = if let Some(bucket) = package.record.bucket.as_deref() {
            let spec: PackageSpec = format!("{bucket}/{name}").parse()?;
            repository
                .load(&spec)
                .map(|loaded| loaded.manifest().manifest().version.clone())
        } else {
            LoadedManifest::from_path(&package.record.source_manifest)
                .map(|manifest| manifest.manifest().version.clone())
        };
        let candidate = match candidate {
            Ok(version) => version,
            Err(dokan_core::Error::BucketUnavailable { .. }) => {
                checked.skipped += 1;
                continue;
            }
            Err(error) => {
                checked.failed += 1;
                write_check_error(progress, stderr, &name, &error.to_string())?;
                continue;
            }
        };
        match check_candidate_version(current, &candidate) {
            Ok(CandidateVersion::Newer) => checked.rows.push([
                name,
                current.clone(),
                candidate,
                source,
                "Update available".to_owned(),
            ]),
            Ok(CandidateVersion::Current) => {}
            Ok(CandidateVersion::Unknown) => checked.unknown.push([
                name,
                current.clone(),
                candidate,
                source,
                "Freshness unknown".to_owned(),
            ]),
            Err(error) => {
                checked.failed += 1;
                write_check_error(progress, stderr, &name, &error)?;
            }
        }
    }

    Ok(checked)
}

/// Apply the updater's ordering contract while keeping nightly freshness explicit.
fn check_candidate_version(installed: &str, candidate: &str) -> Result<CandidateVersion, String> {
    if installed.eq_ignore_ascii_case("nightly") && candidate.eq_ignore_ascii_case("nightly") {
        return Ok(CandidateVersion::Unknown);
    }
    if installed.eq_ignore_ascii_case("nightly") || candidate.eq_ignore_ascii_case("nightly") {
        return Err("stable/nightly channel transitions cannot be checked".to_owned());
    }
    compare_versions(installed, candidate)
        .map(|ordering| {
            if ordering == Ordering::Greater {
                CandidateVersion::Newer
            } else {
                CandidateVersion::Current
            }
        })
        .map_err(|error| error.to_string())
}

/// Route per-package inspection errors through the terminal coordinator when active.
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

    /// Candidate checks follow the same reverse ordering used by package updates.
    #[test]
    fn candidate_version_check_distinguishes_newer_equal_older_and_nightly() {
        assert_eq!(
            check_candidate_version("1", "2"),
            Ok(CandidateVersion::Newer)
        );
        assert_eq!(
            check_candidate_version("2", "1"),
            Ok(CandidateVersion::Current)
        );
        assert_eq!(
            check_candidate_version("1", "1"),
            Ok(CandidateVersion::Current)
        );
        assert_eq!(
            check_candidate_version("nightly", "nightly"),
            Ok(CandidateVersion::Unknown)
        );
        assert!(check_candidate_version("1", "nightly").is_err());
    }
}
