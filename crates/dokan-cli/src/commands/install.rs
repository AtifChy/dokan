use std::{
    ffi::OsStr,
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

use dokan_core::{
    BucketStore, CacheMode, CancellationToken, InstallOptions, InstallRequest, InstallStore,
    PortableInstaller, SHIM_LAUNCHER_FILE, StateError, VerificationPolicy,
};

use crate::{
    cli::{AppArgs, InstallArgs, UninstallArgs},
    error::CliError,
    progress::{BatchAction, Outcome},
    table::{self, updated_stamp},
};

fn text(value: &OsStr) -> Result<&str, CliError> {
    value.to_str().ok_or(CliError::NonTextPackageName)
}

// The namespace parent is explicit/private and must not redirect filesystem
// effects through an existing junction. Initialization creates only a leaf.
pub(crate) fn ordinary_root(path: &Path, create: bool) -> Result<(), CliError> {
    if create {
        match fs::create_dir(path) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }

    let metadata = fs::symlink_metadata(path)?;

    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 == 0x400
    };
    #[cfg(not(windows))]
    let link = metadata.file_type().is_symlink();

    if !metadata.is_dir() || link {
        return Err(StateError::Invalid {
            path: path.to_owned(),
            reason: "expected an ordinary dokan root directory",
        }
        .into());
    }

    Ok(())
}

/// Select the CLI engine and process snapshot without moving global policy into the core.
pub(crate) fn lifecycle_options(
    architecture: dokan_core::Architecture,
    powershell: Option<PathBuf>,
) -> Result<InstallOptions, CliError> {
    let mut options = InstallOptions::new(architecture);
    options.shim_launcher = std::env::current_exe()?
        .parent()
        .map(|path| path.join(SHIM_LAUNCHER_FILE));
    #[cfg(windows)]
    {
        options.powershell =
            super::powershell::select(powershell.as_deref(), std::env::var_os("PATH").as_deref())?;
        options.environment = std::env::vars_os().collect();
        options.environment_target = Some(dokan_core::EnvironmentTarget::current_user());
        options.integrations = dokan_core::resolve_user_integration_targets();
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
    }
    #[cfg(not(windows))]
    if powershell.is_some() {
        return Err(CliError::UnsupportedOption("--powershell requires Windows"));
    }
    Ok(options)
}

/// Expose only these settings to hooks, even if the stored config gains other fields.
pub(super) fn hook_settings(config: &dokan_core::config::Config) -> serde_json::Value {
    let resolved = config.resolve();
    serde_json::json!({
        "bucket_update_interval": resolved.bucket_update_interval,
        "bucket_update_workers": resolved.bucket_update_workers,
        "download_max_active_files": resolved.download_max_active_files,
        "download_max_segments": resolved.download_max_segments,
    })
}

/// Check whether any install operand is a valid package request from registered buckets.
fn needs_default_bucket(apps: &[std::ffi::OsString]) -> bool {
    apps.iter().any(|app| {
        let Some(text) = app.to_str() else {
            return false;
        };
        if super::discover::local_manifest_operand(text) || text.contains("://") {
            return false;
        }
        match super::discover::parse_versioned_operand(text) {
            Ok(Some(_)) => true,
            Ok(None) => text.parse::<dokan_core::PackageSpec>().is_ok(),
            Err(_) => false,
        }
    })
}

/// Publish `<root>\shims` (and bootstrap `<root>\bin` for user `DOKAN_PATH`) in interactive shells.
#[cfg(windows)]
pub(crate) fn publish_root_paths(
    root: &Path,
    environment: &dokan_core::EnvironmentTarget,
    global: bool,
    use_dokan_path: bool,
) {
    if !std::io::stdin().is_terminal() {
        return;
    }
    let mut dirs = Vec::new();
    let shims_dir = root.join("shims");
    if shims_dir.is_dir() {
        match shims_dir.canonicalize() {
            Ok(shims) => dirs.push(dunce::simplified(&shims).to_string_lossy().into_owned()),
            Err(error) => {
                eprintln!("warning: could not resolve the dokan shims directory: {error}");
            }
        }
    }
    if !global && use_dokan_path {
        let bin_dir = root.join("bin");
        if bin_dir.join("installed.json").is_file()
            && let Ok(bin) = bin_dir.canonicalize()
        {
            dirs.push(dunce::simplified(&bin).to_string_lossy().into_owned());
        }
    }
    if dirs.is_empty() {
        return;
    }
    let result = if use_dokan_path {
        environment.add_dokan_paths(dirs)
    } else {
        environment.add_paths("PATH", dirs)
    };
    if let Err(error) = result {
        eprintln!("warning: could not add the dokan shims directory to PATH: {error}");
    }
}

/// Resolve requested recipes and run the core installer with cancellation and reporting.
pub(crate) fn install(
    path: Option<PathBuf>,
    args: InstallArgs,
    powershell: Option<PathBuf>,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    if args.global {
        crate::scope::require_elevated("install")?;
    }

    let bucket_root = crate::root::path(path)?;
    let global = args.global;
    let install_root = if global {
        crate::root::global_path()?
    } else {
        bucket_root.clone()
    };
    #[cfg(windows)]
    let publish_root = install_root.clone();
    // Default is this binary's target, not a claim of host/emulation detection.
    let architecture = super::resolve_architecture(args.arch)?;

    let mut options = if global {
        crate::scope::global_lifecycle_options(
            architecture,
            powershell,
            &bucket_root,
            &install_root,
        )?
    } else {
        lifecycle_options(architecture, powershell)?
    };
    let config = dokan_core::config::ConfigStore::new(bucket_root.as_path()).load()?;
    let resolved_config = config.resolve();
    resolved_config.apply_download_options(&mut options.downloads);
    options.use_dokan_path = resolved_config.use_dokan_path;
    let use_dokan_path = resolved_config.use_dokan_path;
    options.powershell_config = hook_settings(&config);
    #[cfg(windows)]
    let environment_target = options.environment_target.clone();
    options.independent = args.independent;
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
    options.show_hook_status = !progress.enabled();

    // There is no automatic self-update in this slice. --no-update-scoop has
    // its requested suppressive behavior without invoking an updater.
    // The shared resolver moves loaded manifests into the engine. Preserve
    // independent operands even when another requested package is missing.
    let mut requests = Vec::new();
    let mut labels = Vec::new();
    let mut rejected = Vec::new();
    progress.set_verbose(args.verbose);
    let session = progress.session();
    if needs_default_bucket(&args.apps)
        && BucketStore::new(&bucket_root).list()?.is_empty()
        && let Err(error) = super::bucket::add_default(&bucket_root, progress)
    {
        if matches!(
            &error,
            CliError::Bucket(inner) if matches!(inner.as_ref(), dokan_core::BucketError::Cancelled)
        ) {
            let _ = super::report_cancelled(progress, true);
            session.finish_cancelled();
            return Err(error);
        }
        let message = format!("Could not add the main bucket: {error}");
        if progress.enabled() {
            progress.warning(&message);
        } else {
            eprintln!("{message}");
        }
    }
    let runtime = super::build_runtime()?;
    let cancel = CancellationToken::new();

    for app in args.apps {
        let parsed = app
            .to_str()
            .ok_or(CliError::PackageNameEncoding)
            .and_then(super::discover::parse_versioned_operand);
        match parsed {
            Ok(Some((package, version))) => {
                let store_root = bucket_root.clone();
                let version = version.to_owned();
                let token = cancel.clone();
                let loaded = runtime.block_on(async move {
                    let signal_cancel = token.clone();
                    let signal = tokio::spawn(async move {
                        if tokio::signal::ctrl_c().await.is_ok() {
                            signal_cancel.cancel();
                        }
                    });
                    let result = tokio::task::spawn_blocking(move || {
                        BucketStore::new(&store_root)
                            .load_historical_manifest(&package, &version, &token)
                            .map_err(CliError::from)
                    })
                    .await?;
                    signal.abort();
                    let _ = signal.await;
                    result
                });
                match loaded {
                    Ok(historical) => {
                        progress.register_operand(&historical.path, &app.display().to_string());
                        if let Ok(canonical) = historical.path.canonicalize() {
                            progress.register_operand(&canonical, &app.display().to_string());
                        }
                        if let Some(suggestions) = &historical.manifest.manifest().suggest {
                            let suggestion = suggestions
                                .iter()
                                .map(|(name, packages)| {
                                    format!("{name}: {}", packages.as_slice().join(", "))
                                })
                                .collect::<Vec<_>>()
                                .join("; ");
                            progress.register_suggestion(historical.manifest.name(), &suggestion);
                        }
                        labels.push(app);
                        requests.push(InstallRequest::Historical(Box::new(historical)));
                    }
                    Err(error) => rejected.push((app, error)),
                }
            }
            Ok(None) => match super::discover::recipe(Some(bucket_root.clone()), &app) {
                Ok(recipe) => {
                    progress.register_operand(&recipe.path, &app.display().to_string());
                    if let Ok(canonical) = recipe.path.canonicalize() {
                        progress.register_operand(&canonical, &app.display().to_string());
                    }
                    if let Some(suggestions) = &recipe.manifest.manifest().suggest {
                        let suggestion = suggestions
                            .iter()
                            .map(|(name, packages)| {
                                format!("{name}: {}", packages.as_slice().join(", "))
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        progress.register_suggestion(recipe.manifest.name(), &suggestion);
                    }
                    labels.push(app);
                    requests.push(InstallRequest::Captured(Box::new(
                        dokan_core::InstallRecipe {
                            path: recipe.path,
                            manifest: recipe.manifest,
                            bucket: recipe.bucket,
                        },
                    )));
                }
                Err(error) => rejected.push((app, error)),
            },
            Err(error) => rejected.push((app, error)),
        }
    }
    if requests.is_empty() {
        if progress.enabled() && !rejected.is_empty() {
            progress.heading("Preparing packages");
        }
        for (app, error) in &rejected {
            if progress.enabled() {
                progress.failed_install(
                    &app.display().to_string(),
                    &format!("error: {}: {error}", app.display()),
                );
            } else {
                eprintln!("{}: {error}", app.display());
            }
        }
        session.finish_with(Outcome::Batch {
            action: BatchAction::Install,
            succeeded: 0,
            failed: rejected.len(),
        });
        return Err(CliError::Partial {
            count: rejected.len(),
        });
    }

    let repository = crate::root::store(Some(bucket_root))?.repository()?;

    let observer = progress.observer();
    let phases = progress.phase_observer();
    let packages = progress.package_observer();
    let outcome = runtime.block_on(async move {
        let signal_cancel = cancel.clone();

        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal_cancel.cancel();
            }
        });

        tokio::task::yield_now().await;

        let outcome = async {
            let root = tokio::task::spawn_blocking(move || {
                if global {
                    // The core applies a protected DACL only to roots it creates.
                    InstallStore::initialize_global(&install_root).map_err(CliError::from)
                } else {
                    ordinary_root(&install_root, true)?;
                    InstallStore::initialize(&install_root).map_err(CliError::from)
                }
            })
            .await??;

            let mut installer = PortableInstaller::new(options)?;
            installer.set_download_observer(observer);
            installer.set_phase_observer(phases);
            installer.set_package_observer(packages);
            installer
                .install_requests(&root, repository, requests, &cancel)
                .await
                .map_err(CliError::from)
        }
        .await;

        signal.abort();
        let _ = signal.await;

        outcome
    });
    let outcome = outcome.and_then(|results| {
        if results.requests.len() == labels.len() {
            Ok(results)
        } else {
            Err(dokan_core::InstallError::InputState(
                "installation result count does not match requests",
            )
            .into())
        }
    });
    let results = match outcome {
        Ok(results) => results,
        Err(error) => {
            if progress.enabled() {
                progress.error(&format!("error: {error}"));
                session.finish_with(Outcome::Failed(BatchAction::Install));
                return Err(CliError::Partial { count: 1 });
            }
            session.finish_with(Outcome::Failed(BatchAction::Install));
            return Err(error);
        }
    };
    if !results.requests.is_empty() && results.requests.iter().all(Result::is_err) {
        progress.heading("Preparing packages");
    }

    // Finish authorized work before reporting output (including broken pipes).
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let failures = rejected.len() + results.failed_requests();
    // Preserve actual outcome counts before reporting moves the request lists.
    let installed = results.installed_count();
    let reused = results.reused_count();
    #[cfg(windows)]
    if installed + reused > 0
        && let Some(environment) = environment_target
    {
        publish_root_paths(&publish_root, &environment, global, use_dokan_path);
    }
    let mut package_labels = std::collections::HashMap::new();
    for (label, request) in labels.iter().zip(&results.requests) {
        if let Ok(index) = request {
            package_labels
                .entry(*index)
                .or_insert_with(Vec::new)
                .push(label.display().to_string());
        }
    }
    // Ctrl-C settles remaining work as cancelled, so explain it once instead of per item.
    let cancelled = results
        .requests
        .iter()
        .any(|request| request.as_ref().is_err_and(|error| error.is_cancelled()))
        || results.packages.iter().any(|package| {
            package
                .outcome
                .error()
                .is_some_and(dokan_core::InstallError::is_cancelled)
        });

    let report = (|| -> io::Result<()> {
        for (app, error) in rejected {
            if progress.enabled() {
                progress.failed_install(
                    &app.display().to_string(),
                    &format!("error: {}: {error}", app.display()),
                );
            } else {
                writeln!(stderr, "{}: {error}", app.display())?;
            }
        }
        for (label, request) in labels.iter().zip(results.requests) {
            if let Err(error) = request
                && !error.is_cancelled()
            {
                if progress.enabled() {
                    progress.failed_install(
                        &label.display().to_string(),
                        &format!("error: {}: {error}", label.display()),
                    );
                } else {
                    writeln!(stderr, "{}: {error}", label.display())?;
                }
            }
        }
        for (index, result) in results.packages.into_iter().enumerate() {
            let operands = package_labels
                .remove(&index)
                .unwrap_or_else(|| match &result.bucket {
                    Some(bucket) => vec![format!("{bucket}/{}", result.name)],
                    None => vec![result.name.clone()],
                });
            let label = &operands[0];
            if progress.enabled() && progress.was_reported(&result.manifest) {
                if result.outcome.error().is_some() {
                    tracing::debug!(package = %label, manifest = %dunce::simplified(&result.manifest).display(), "Installation failed");
                }
                continue;
            }
            match result.outcome {
                dokan_core::InstallPackageOutcome::Reused(package) => {
                    writeln!(
                        stdout,
                        "{} {} is already installed",
                        package.record.name, package.record.version
                    )?;
                }
                dokan_core::InstallPackageOutcome::Installed(package) => {
                    if let Some(output) = &package.script_output {
                        stdout.write_all(&output.stdout.tail)?;
                        stderr.write_all(&output.stderr.tail)?;
                        if output.stdout.truncated() || output.stderr.truncated() {
                            writeln!(stderr, "warning: script output was truncated")?;
                        }
                    }
                    for note in &package.notes {
                        stdout.write_all(b"note: ")?;
                        stdout.write_all(note.as_bytes())?;
                        if !note.ends_with(['\r', '\n']) {
                            writeln!(stdout)?;
                        }
                    }
                    writeln!(
                        stdout,
                        "Installed {} {}",
                        package.record.name, package.record.version
                    )?;
                    for (index, reason) in package.record.unverified_artifacts {
                        writeln!(
                            stderr,
                            "warning: {} download {} is unverified: {}",
                            package.record.name,
                            index + 1,
                            match reason {
                                dokan_core::UnverifiedReason::MissingHash => "no hash was supplied",
                                dokan_core::UnverifiedReason::Nightly => "nightly build",
                                dokan_core::UnverifiedReason::ExplicitSkip =>
                                    "hash checking was explicitly skipped",
                            }
                        )?;
                    }
                    for notice in package.notices {
                        writeln!(stderr, "warning: {notice}")?
                    }
                }
                dokan_core::InstallPackageOutcome::Failed(error)
                | dokan_core::InstallPackageOutcome::Blocked(error) => {
                    tracing::debug!(
                        package = %label,
                        manifest = %dunce::simplified(&result.manifest).display(),
                        "Installation failed"
                    );
                    if !error.is_cancelled() {
                        for operand in operands {
                            writeln!(stderr, "{operand}: {error}")?;
                        }
                    }
                }
            }
        }

        super::report_cancelled(progress, cancelled)?;
        Ok(())
    })();

    session.finish_with(if report.is_ok() {
        Outcome::Install {
            installed,
            reused,
            failed: failures,
        }
    } else {
        Outcome::Failed(BatchAction::Install)
    });
    let report = report.and_then(|()| progress.take_output_error().map_or(Ok(()), Err));
    super::complete(
        report.map_err(CliError::from),
        (failures > 0).then_some(CliError::Partial { count: failures }),
    )
}

/// Remove requested packages and their owned commands before reporting any failures.
pub(crate) fn uninstall(
    path: Option<PathBuf>,
    args: UninstallArgs,
    powershell: Option<PathBuf>,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    let global = args.global;
    if global {
        crate::scope::require_elevated("uninstall")?;
    }
    let selected_root = crate::root::path(path)?;
    let config = dokan_core::config::ConfigStore::new(selected_root.as_path()).load()?;
    let (root, mut options) = if global {
        let global_path = crate::root::global_path()?;
        let root = crate::scope::existing_global_store()?;
        let options = crate::scope::global_lifecycle_options(
            dokan_core::Architecture::X64,
            powershell,
            &selected_root,
            &global_path,
        )?;
        (root, options)
    } else {
        let options = lifecycle_options(dokan_core::Architecture::X64, powershell)?;
        let root = InstallStore::open_if_initialized(&selected_root)?;
        (root, options)
    };
    options.powershell_config = hook_settings(&config);
    options.show_hook_status = !progress.enabled();
    let session = progress.session();
    let names: Vec<_> = args
        .apps
        .iter()
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    progress.register_labels(names.iter().map(String::as_str));
    progress.heading("Removing packages");
    let observer = progress.package_observer();
    let runtime = super::build_runtime()?;
    let outcomes = runtime.block_on(async move {
        let mut executor = PortableInstaller::new(options)?;
        executor.set_package_observer(observer);
        let cancel = CancellationToken::new();
        let signal_cancel = cancel.clone();
        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal_cancel.cancel();
            }
        });
        tokio::task::yield_now().await;
        let parsed: Vec<_> = args
            .apps
            .into_iter()
            .map(|app| {
                let name = text(&app).map(str::to_owned);
                (app, name)
            })
            .collect();
        let targets: Vec<_> = parsed
            .iter()
            .filter_map(|(_, name)| name.as_ref().ok().cloned())
            .collect();
        let batch = match &root {
            Some(root) => Some(
                executor
                    .uninstall_many(root, &targets, args.purge, &cancel)
                    .await,
            ),
            None => None,
        };
        signal.abort();
        let _ = signal.await;
        let mut entries = batch
            .transpose()?
            .map(|batch| batch.results.into_iter())
            .unwrap_or_default();
        let mut outcomes = Vec::new();
        for (app, parsed) in parsed {
            let (recovered, result) = match parsed {
                Ok(name) if root.is_none() => (
                    false,
                    Err(dokan_core::InstallError::State(StateError::NotInstalled { name }).into()),
                ),
                Ok(_) => {
                    let outcome = entries.next().ok_or_else(|| {
                        CliError::from(dokan_core::InstallError::InputState(
                            "missing uninstall outcome",
                        ))
                    })?;
                    (outcome.recovered, outcome.result.map_err(CliError::from))
                }
                Err(error) => (false, Err(error)),
            };
            outcomes.push((app, recovered, result));
        }
        Ok::<_, CliError>(outcomes)
    })?;

    let mut stdout = io::stdout();
    let mut stderr = io::stderr();

    let failures = outcomes
        .iter()
        .filter(|(_, _, result)| result.is_err())
        .count();
    let removed = outcomes.len() - failures;
    // Ctrl-C settles remaining removals as cancelled, so explain it once instead of per item.
    let cancelled = outcomes.iter().any(|(_, _, result)| {
        matches!(
            result,
            Err(CliError::Install(error)) if error.is_cancelled()
        )
    });
    let report = (|| -> io::Result<()> {
        for (app, recovered, result) in outcomes {
            if progress.enabled() {
                let global_hint = (!global)
                    .then(|| match &result {
                        Err(CliError::Install(error)) => match error.as_ref() {
                            dokan_core::InstallError::State(StateError::NotInstalled { name }) => {
                                crate::scope::global_hint(name)
                            }
                            _ => None,
                        },
                        _ => None,
                    })
                    .flatten();
                if (!progress.was_reported(Path::new(&app))
                    || matches!(
                        &result,
                        Err(CliError::Install(error))
                            if matches!(
                                error.as_ref(),
                                dokan_core::InstallError::DuplicateUninstall { .. }
                            )
                    ))
                    && let Err(error) = result
                    && !matches!(&error, CliError::Install(error) if error.is_cancelled())
                {
                    progress.error(&format!("error: {}: {error}", app.display()));
                }
                if let Some(hint) = global_hint {
                    progress.error(&hint);
                }
                continue;
            }
            match result {
                Ok(output) => {
                    if let Some(output) = output {
                        stdout.write_all(&output.stdout.tail)?;
                        stderr.write_all(&output.stderr.tail)?;
                        if output.stdout.truncated() || output.stderr.truncated() {
                            writeln!(stderr, "warning: script output was truncated")?;
                        }
                    }
                    if recovered {
                        writeln!(stdout, "Finished removing {}", app.display())?;
                    } else {
                        writeln!(stdout, "Uninstalled {}", app.display())?;
                    }
                }
                Err(CliError::Install(error)) if error.is_cancelled() => (),
                Err(error) => {
                    writeln!(stderr, "{}: {error}", app.display())?;
                    if !global
                        && let CliError::Install(install_error) = &error
                        && let dokan_core::InstallError::State(StateError::NotInstalled { name }) =
                            install_error.as_ref()
                        && let Some(hint) = crate::scope::global_hint(name)
                    {
                        writeln!(stderr, "{hint}")?;
                    }
                }
            }
        }
        super::report_cancelled(progress, cancelled)?;
        Ok(())
    })();

    session.finish_with(if report.is_ok() {
        Outcome::Batch {
            action: BatchAction::Remove,
            succeeded: removed,
            failed: failures,
        }
    } else {
        Outcome::Failed(BatchAction::Remove)
    });
    let report = report.and_then(|()| progress.take_output_error().map_or(Ok(()), Err));
    super::complete(
        report.map_err(CliError::from),
        (failures > 0).then_some(CliError::Partial { count: failures }),
    )
}

/// Render installed packages from user and global scopes as a table.
pub(crate) fn list(path: Option<PathBuf>, query: Option<String>) -> Result<(), CliError> {
    let query = query.filter(|text| !text.is_empty());
    let pattern = dokan_core::compile_package_query(query.as_deref())?;
    let global_entries = crate::scope::global_packages_readonly().map(|(_, packages)| packages);
    let selected = crate::root::path(path)?;
    let mut entries: Vec<(dokan_core::InstalledPackage, bool)> =
        match InstallStore::open_if_initialized(&selected)? {
            Some(store) => store
                .list()?
                .into_iter()
                .map(|package| (package, false))
                .collect(),
            None => Vec::new(),
        };
    if let Some(global_packages) = global_entries {
        entries.extend(global_packages.into_iter().map(|package| (package, true)));
    }
    entries.sort_by(|(left, left_global), (right, right_global)| {
        left.record
            .name
            .cmp(&right.record.name)
            .then_with(|| left_global.cmp(right_global))
    });
    let output = table::stdout_output();
    let mut stdout = io::stdout().lock();

    let headers = ["Name", "Version", "Source", "Updated", "Info"];
    let mut rows = entries
        .into_iter()
        .filter(|(package, _)| pattern.is_match(&package.record.name))
        .map(|(package, is_global)| {
            let mut info = Vec::new();
            if is_global || package.record.scope == dokan_core::InstallScope::Global {
                info.push("Global install");
            }
            if package.record.held {
                info.push("Held package");
            }
            [
                package.record.name,
                package.record.version,
                package
                    .record
                    .bucket
                    .as_deref()
                    .unwrap_or("local")
                    .to_owned(),
                updated_stamp(package.record.updated_at),
                info.join(", "),
            ]
        })
        .peekable();

    if rows.peek().is_none() {
        writeln!(
            stdout,
            "{}",
            if query.is_none() {
                "No apps installed"
            } else {
                "No matching apps installed"
            }
        )?;
        return Ok(());
    }
    table::write_rows(&mut stdout, headers, rows, output)?;

    Ok(())
}

/// Set or remove package update holds without changing installed generations.
pub(crate) fn hold(
    path: Option<PathBuf>,
    args: crate::cli::HoldArgs,
    held: bool,
) -> Result<(), CliError> {
    let global = args.global;
    let store = if global {
        crate::scope::require_elevated(if held { "hold" } else { "unhold" })?;
        crate::scope::existing_global_store()?
    } else {
        let selected = crate::root::path(path)?;
        InstallStore::open_if_initialized(&selected)?
    };
    let mut failures = 0;
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    for operand in args.apps {
        let name = match operand.to_str() {
            Some(name) => name,
            None => {
                failures += 1;
                writeln!(stderr, "error: installed package names must be UTF-8")?;
                continue;
            }
        };
        let result = match &store {
            Some(store) => store.set_held(name, held),
            None => Err(StateError::NotInstalled {
                name: name.to_owned(),
            }),
        };
        match result {
            Ok(true) => writeln!(
                stdout,
                "{} {}",
                name,
                if held {
                    "is now held and cannot be updated"
                } else {
                    "is no longer held and can be updated"
                }
            )?,
            Ok(false) => writeln!(
                stdout,
                "{}",
                if held {
                    format!("'{name}' is already held")
                } else {
                    format!("'{name}' is not held")
                }
            )?,
            Err(error) => {
                failures += 1;
                writeln!(stderr, "error: {name}: {error}")?;
                if !global
                    && let StateError::NotInstalled { name } = &error
                    && let Some(hint) = crate::scope::global_hint(name)
                {
                    writeln!(stderr, "{hint}")?;
                }
            }
        }
    }
    if failures == 0 {
        Ok(())
    } else {
        Err(CliError::Partial { count: failures })
    }
}

/// Print the installed current path from user scope first, then global scope.
pub(crate) fn prefix(path: Option<PathBuf>, args: AppArgs) -> Result<(), CliError> {
    let name = text(&args.app)?;
    let selected = crate::root::path(path)?;
    let user_package = InstallStore::open_if_initialized(&selected)?
        .map(|store| store.find(name))
        .transpose()?
        .flatten();
    let package = match user_package {
        Some(package) => package,
        None => crate::scope::global_packages_readonly()
            .and_then(|(_, packages)| {
                packages
                    .into_iter()
                    .find(|package| package.record.name.eq_ignore_ascii_case(name))
            })
            .ok_or_else(|| StateError::NotInstalled {
                name: name.to_owned(),
            })?,
    };
    writeln!(
        io::stdout().lock(),
        "{}",
        dunce::simplified(&package.prefix).display()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only bucket package operands trigger automatic `main` bucket setup.
    #[test]
    fn needs_default_bucket_skips_local_and_remote_manifests() {
        let os = |value: &str| std::ffi::OsString::from(value);

        assert!(needs_default_bucket(&[os("git")]));
        assert!(needs_default_bucket(&[os("main/git")]));
        assert!(needs_default_bucket(&[os("git@2.0")]));
        assert!(needs_default_bucket(&[os(r".\x.json"), os("ripgrep")]));

        assert!(!needs_default_bucket(&[os(r".\x.json")]));
        assert!(!needs_default_bucket(&[os(r"C:\x.json")]));
        assert!(!needs_default_bucket(&[os("x.json")]));
        assert!(!needs_default_bucket(&[os("https://example.test/x.json")]));
        assert!(!needs_default_bucket(&[os("app@")]));
        assert!(!needs_default_bucket(&[]));
    }

    /// Hook configuration contains only resolved, allowlisted Dokan settings.
    #[test]
    fn lifecycle_options_expose_only_resolved_config_settings() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(dokan_core::config::CONFIG_FILE),
            br#"{"bucket_update_interval":0,"bucket_update_workers":2,"download_max_active_files":6,"download_max_segments":3,"gh_token":"secret"}"#,
        )
        .unwrap();
        let config = dokan_core::config::ConfigStore::new(root.path())
            .load()
            .unwrap();
        assert_eq!(
            hook_settings(&config),
            serde_json::json!({
                "bucket_update_interval": 0,
                "bucket_update_workers": 2,
                "download_max_active_files": 6,
                "download_max_segments": 3
            })
        );
    }
}
