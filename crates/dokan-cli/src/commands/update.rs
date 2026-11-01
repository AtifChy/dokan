//! Refresh explicit source availability before asking the core to update installed closures.
use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{
    Architecture, CacheMode, CancellationToken, InstallStore, PortableInstaller, UpdateOptions,
    UpdatePackageOutcome, UpdateRequest, VerificationPolicy,
};

use crate::{
    cli::UpdateArgs,
    error::CliError,
    progress::{BatchAction, Outcome, Progress, update_wording},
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
    let result = runtime.block_on(async {
        let cancel = CancellationToken::new();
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
            let discovery_steps = refreshed.steps + 1;
            let repository = refreshed.repository;
            let refreshes = refreshed.results;
            let mut installer = PortableInstaller::new(options)?;
            installer.set_download_observer(progress.observer());
            installer.set_phase_observer(progress.phase_observer_after(discovery_steps));
            installer.set_package_observer(progress.package_observer());
            progress.step_unknown_total(discovery_steps, "Checking for updates");
            let report = installer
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
                .await?;
            progress.resolve_discovery_total(discovery_steps);
            Ok::<_, CliError>((report, refreshes))
        }
        .await;
        signal.abort();
        let _ = signal.await;
        outcome
    });
    let (report, refreshes) = match result {
        Ok(value) => value,
        Err(error) => {
            session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
            return Err(error);
        }
    };
    let failures = report.failed_requests()
        + refreshes
            .iter()
            .filter(|outcome| outcome.result.is_err())
            .count();
    let updated = report.updated_count();
    let installed = report.installed_count();
    let output = (|| -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        for outcome in refreshes {
            if progress.enabled() {
                continue;
            }
            if let Err(error) = &outcome.result {
                writeln!(stderr, "{}: {error}", outcome.name)?;
            }
            for notice in outcome.warnings() {
                writeln!(stderr, "warning: {notice}")?;
            }
        }
        for result in report.requests {
            if let Err(error) = result {
                writeln!(stderr, "{error}")?;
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
                    writeln!(stderr, "{}: {error}", package.name)?;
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
        if !progress.enabled() {
            writeln!(stdout, "{}", update_wording(updated, installed, failures))?;
        }
        Ok(())
    })();
    session.finish_with(if output.is_ok() {
        Outcome::Update {
            updated,
            installed,
            failed: failures,
        }
    } else {
        Outcome::Failed(BatchAction::UpdatePackages)
    });
    let output = output.and_then(|()| progress.take_output_error().map_or(Ok(()), Err));
    super::complete(
        output.map_err(CliError::from),
        (failures > 0).then_some(CliError::Partial { count: failures }),
    )
}
