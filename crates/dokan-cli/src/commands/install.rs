use std::{
    env::consts,
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use dokan_core::{
    CacheMode, CancellationToken, InstallOptions, InstallStore, PortableInstaller,
    SHIM_LAUNCHER_FILE, StateError, VerificationPolicy,
};

use crate::{
    cli::{AppArgs, InstallArgs, UninstallArgs},
    error::CliError,
};

/// Open installation state at the same selected root used for bucket storage.
fn root(path: Option<PathBuf>) -> Result<InstallStore, CliError> {
    let selected = crate::root::path(path)?;
    ordinary_root(&selected, false)?;
    Ok(InstallStore::open(&selected)?)
}

fn text(value: &OsStr) -> Result<&str, CliError> {
    value.to_str().ok_or(CliError::NonTextPackageName)
}

// The namespace parent is explicit/private and must not redirect filesystem
// effects through an existing junction. Initialization creates only a leaf.
fn ordinary_root(path: &Path, create: bool) -> Result<(), CliError> {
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
fn lifecycle_options(architecture: dokan_core::Architecture) -> Result<InstallOptions, CliError> {
    let mut options = InstallOptions::new(architecture);
    options.shim_launcher = std::env::current_exe()?
        .parent()
        .map(|path| path.join(SHIM_LAUNCHER_FILE));
    #[cfg(windows)]
    {
        options.powershell = std::env::var_os("PATH").and_then(|path| {
            ["pwsh.exe", "powershell.exe"].into_iter().find_map(|name| {
                std::env::split_paths(&path)
                    .map(|dir| dir.join(name))
                    .find(|candidate| candidate.is_absolute() && candidate.is_file())
            })
        });
        options.environment = std::env::vars_os().collect();
        options.user_environment = Some(dokan_core::UserEnvironment::current_user());
        options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
    }
    Ok(options)
}

/// Resolve requested recipes and run the core installer with cancellation and reporting.
pub(crate) fn install(
    path: Option<PathBuf>,
    args: InstallArgs,
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    if args.global {
        return Err(CliError::UnsupportedOption("--global"));
    }
    if args.independent {
        return Err(CliError::UnsupportedOption("--independent"));
    }

    let path = crate::root::path(path)?;
    // Default is this binary's target, not a claim of host/emulation detection.
    let architecture = match args.arch {
        Some(architecture) => architecture.into(),
        None => match consts::ARCH {
            "x86_64" => dokan_core::Architecture::X64,
            "x86" => dokan_core::Architecture::X86,
            "aarch64" => dokan_core::Architecture::Arm64,
            _ => {
                return Err(CliError::UnsupportedOption(
                    "automatic architecture. Specify --arch explicitly.",
                ));
            }
        },
    };

    let mut options = lifecycle_options(architecture)?;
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
    let mut recipes = Vec::new();
    let mut labels = Vec::new();
    let mut rejected = Vec::new();
    let session = progress.session();

    for app in args.apps {
        match super::discover::recipe(Some(path.clone()), &app) {
            Ok(recipe) => {
                progress.register_operand(&recipe.path, &app.display().to_string());
                labels.push(app);
                recipes.push(dokan_core::InstallRecipe {
                    path: recipe.path,
                    manifest: recipe.manifest,
                    bucket: recipe.bucket,
                });
            }
            Err(error) => rejected.push((app, error)),
        }
    }
    if recipes.is_empty() {
        for (app, error) in &rejected {
            if progress.enabled() {
                progress.error(&format!("{}: {error}", app.display()));
            } else {
                eprintln!("{}: {error}", app.display());
            }
        }
        session.finish_with(crate::progress::Outcome::Failed(Some(format!(
            "Failed: {} package requests",
            rejected.len()
        ))));
        return Err(CliError::Partial {
            count: rejected.len(),
        });
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let observer = progress.observer();
    let phases = progress.phase_observer();
    let packages = progress.package_observer();
    let outcome = runtime.block_on(async move {
        let cancel = CancellationToken::new();
        let signal_cancel = cancel.clone();

        let signal = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                signal_cancel.cancel();
            }
        });

        tokio::task::yield_now().await;

        let outcome = async {
            let root = tokio::task::spawn_blocking(move || {
                ordinary_root(&path, true)?;
                InstallStore::initialize(&path).map_err(CliError::from)
            })
            .await??;

            let mut installer = PortableInstaller::new(options)?;
            installer.set_download_observer(observer);
            installer.set_phase_observer(phases);
            installer.set_package_observer(packages);
            installer
                .install_recipes(&root, recipes, &cancel)
                .await
                .map_err(CliError::from)
        }
        .await;

        signal.abort();
        let _ = signal.await;

        outcome
    });
    let results = match outcome {
        Ok(results) => results,
        Err(error) => {
            if progress.enabled() {
                progress.error(&format!("error: {error}"));
                session.finish(false);
                return Err(CliError::Partial { count: 1 });
            }
            session.finish(false);
            return Err(error);
        }
    };

    if results.len() != labels.len() {
        session.finish(false);
        return Err(dokan_core::InstallError::InputState(
            "installation result count does not match requests",
        )
        .into());
    }

    // Finish authorized work before reporting output (including broken pipes).
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let failures = rejected.len() + results.iter().filter(|item| item.result.is_err()).count();
    // Keep the failure inventory before reporting moves the request lists.
    let total = labels.len() + rejected.len();
    let installed = results.iter().filter(|item| item.result.is_ok()).count();
    let mut failed_names: Vec<String> = rejected
        .iter()
        .map(|(app, _)| app.display().to_string())
        .collect();
    for (label, result) in labels.iter().zip(&results) {
        if result.result.is_err() {
            failed_names.push(label.display().to_string());
        }
    }

    let report = (|| -> io::Result<()> {
        for (app, error) in rejected {
            if progress.enabled() {
                progress.error(&format!("{}: {error}", app.display()));
            } else {
                writeln!(stderr, "{}: {error}", app.display())?;
            }
        }
        for (label, result) in labels.into_iter().zip(results) {
            if progress.enabled() && progress.was_reported(&result.manifest) {
                if result.result.is_err() {
                    tracing::debug!(package = %label.display(), manifest = %dunce::simplified(&result.manifest).display(), "Installation failed");
                }
                continue;
            }
            match result.result {
                Ok(package) => {
                    if let Some(output) = &package.script_output {
                        stdout.write_all(&output.stdout.tail)?;
                        stderr.write_all(&output.stderr.tail)?;
                        if output.stdout.truncated() || output.stderr.truncated() {
                            writeln!(stderr, "warning: script output was truncated")?;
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
                Err(error) => {
                    tracing::debug!(
                        package = %label.display(),
                        manifest = %dunce::simplified(&result.manifest).display(),
                        "Installation failed"
                    );
                    writeln!(stderr, "{}: {error}", label.display())?;
                }
            }
        }

        Ok(())
    })();

    session.finish_with(if failures == 0 && report.is_ok() {
        crate::progress::Outcome::Done(Some(format!("{installed} packages installed")))
    } else if failed_names.is_empty() {
        crate::progress::Outcome::Failed(None)
    } else {
        crate::progress::Outcome::Failed(Some(format!(
            "Failed: {failures} of {total} packages ({}). Retry with 'dokan install {}'",
            failed_names.join(", "),
            failed_names.join(" ")
        )))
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
    progress: &crate::progress::Progress,
) -> Result<(), CliError> {
    if args.global {
        return Err(CliError::UnsupportedOption("--global"));
    }

    let root = root(path)?;
    let mut options = lifecycle_options(dokan_core::Architecture::X64)?;
    options.show_hook_status = !progress.enabled();
    let session = progress.session();
    let names: Vec<_> = args
        .apps
        .iter()
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    progress.register_labels(names.iter().map(String::as_str));
    progress.step(1, 1, "Removing packages");
    let observer = progress.package_observer();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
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
        let mut outcomes = Vec::new();
        for app in args.apps {
            let result = match text(&app) {
                Ok(name) => executor
                    .uninstall(&root, name, args.purge, &cancel)
                    .await
                    .map_err(CliError::from),
                Err(error) => Err(error),
            };
            outcomes.push((app, result));
        }
        signal.abort();
        let _ = signal.await;
        Ok::<_, CliError>(outcomes)
    })?;

    let mut stdout = io::stdout();
    let mut stderr = io::stderr();

    let failures = outcomes
        .iter()
        .filter(|(_, result)| result.is_err())
        .count();
    let removed = outcomes.len() - failures;
    let report = (|| -> io::Result<()> {
        for (app, result) in outcomes {
            if progress.enabled() {
                if !progress.was_reported(Path::new(&app))
                    && let Err(error) = result
                {
                    progress.error(&format!("{}: {error}", app.display()));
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
                    writeln!(stdout, "Uninstalled {}", app.display())?;
                }
                Err(error) => writeln!(stderr, "{}: {error}", app.display())?,
            }
        }
        Ok(())
    })();

    session.finish_with(if failures == 0 && report.is_ok() {
        crate::progress::Outcome::Done(Some(format!("{removed} packages removed")))
    } else {
        crate::progress::Outcome::Failed(Some(format!("Failed: {failures} package removals")))
    });
    let report = report.and_then(|()| progress.take_output_error().map_or(Ok(()), Err));
    super::complete(
        report.map_err(CliError::from),
        (failures > 0).then_some(CliError::Partial { count: failures }),
    )
}

pub(crate) fn list(path: Option<PathBuf>, query: Option<String>) -> Result<(), CliError> {
    let installed = root(path)?.list()?;
    let query = query
        .map(|query| query.to_ascii_lowercase())
        .unwrap_or_default();
    let mut stdout = io::stdout().lock();

    for package in installed {
        if package.record.name.contains(&query) {
            writeln!(
                stdout,
                "{}\t{}\t{}",
                package.record.name,
                package.record.version,
                package.record.architecture.as_str()
            )?;
        }
    }

    Ok(())
}

/// Print the installed current path without unnecessary Windows namespace syntax.
pub(crate) fn prefix(path: Option<PathBuf>, args: AppArgs) -> Result<(), CliError> {
    let name = text(&args.app)?;
    let package = root(path)?
        .find(name)?
        .ok_or_else(|| StateError::NotInstalled {
            name: name.to_owned(),
        })?;
    writeln!(
        io::stdout().lock(),
        "{}",
        dunce::simplified(&package.prefix).display()
    )?;
    Ok(())
}
