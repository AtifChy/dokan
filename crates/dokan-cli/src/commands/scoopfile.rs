use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{
    Architecture, BucketStore, InstallStore,
    config::ConfigStore,
    scoopfile::{
        ImportAppSource, PlannedImportApp, bucket_source_from_export, build_scoopfile,
        fetch_scoopfile, has_info_marker, host_architecture, import_source_identity,
        parse_import_architecture, plan_import_batches, read_scoopfile, resolve_import_app_source,
        same_app_source, same_bucket_source,
    },
};

use crate::{
    cli::{ExportArgs, InstallArgs},
    commands::diagnostic,
    error::CliError,
    progress::Progress,
};

/// Export installed packages and buckets as Scoop-compatible JSON without writing configuration.
pub(crate) fn export(root: Option<PathBuf>, args: ExportArgs) -> Result<(), CliError> {
    let root = crate::root::path(root)?;
    let buckets = BucketStore::new(&root).list()?;
    let counts: HashMap<_, _> = BucketStore::new(&root)
        .repository()?
        .manifest_counts(dokan_core::CatalogLimits::default())?
        .into_iter()
        .collect();
    let mut apps = InstallStore::list_readonly(&root)?
        .into_iter()
        .map(|package| (package, false))
        .collect::<Vec<_>>();
    if let Some((_, global_apps)) = crate::scope::global_packages_readonly() {
        apps.extend(global_apps.into_iter().map(|package| (package, true)));
    }
    let mut file = build_scoopfile(buckets, &counts, apps, host_architecture());
    if args.config {
        file.config = Some(ConfigStore::new(&root).load()?);
    }
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &file)?;
    writeln!(stdout)?;
    Ok(())
}

/// Import Scoopfile buckets and apps while preserving successful independent work.
pub(crate) fn import(
    root: Option<PathBuf>,
    scoopfile: OsString,
    powershell: Option<PathBuf>,
    progress: &Progress,
) -> Result<(), CliError> {
    let input = match scoopfile.to_str() {
        Some(url) if url.contains("://") && !std::path::Path::new(url).is_absolute() => {
            progress.transient_phase("Fetching Scoopfile");
            let fetched = super::build_runtime()?.block_on(async {
                let cancel = dokan_core::CancellationToken::new();
                let signal = cancel.clone();
                let listener = tokio::spawn(async move {
                    if tokio::signal::ctrl_c().await.is_ok() {
                        signal.cancel();
                    }
                });
                let result = fetch_scoopfile(url, &cancel).await;
                listener.abort();
                result
            });
            progress.finish_phase();
            fetched?
        }
        _ => read_scoopfile(std::path::Path::new(&scoopfile))?,
    };

    let root = crate::root::path(root)?;
    if let Some(config) = input.config.as_ref() {
        ConfigStore::new(&root).merge(config)?;
    }
    let store = BucketStore::new(&root);
    let mut failures = 0;
    let mut unavailable_buckets = HashSet::new();
    let mut buckets = store.list()?;
    let mut attempted = HashMap::<String, String>::new();
    let mut heading_shown = false;
    let mut bucket_added = false;
    let ensure_heading = |heading_shown: &mut bool, label: &str| {
        if !*heading_shown {
            progress.heading(label);
            *heading_shown = true;
        }
    };

    for bucket in input.buckets {
        let key = bucket.name.to_ascii_lowercase();
        if let Some(previous) = attempted.get(&key) {
            if previous == &bucket.source {
                continue;
            }
            failures += 1;
            unavailable_buckets.insert(key);
            ensure_heading(&mut heading_shown, "Importing Scoopfile");
            diagnostic(
                progress,
                &format!(
                    "error: bucket '{}': conflicting sources in Scoopfile",
                    bucket.name
                ),
            )?;
            continue;
        }
        attempted.insert(key.clone(), bucket.source.clone());

        if let Some(existing) = buckets
            .iter()
            .find(|record| record.name.eq_ignore_ascii_case(&bucket.name))
        {
            if same_bucket_source(existing, &bucket.source) {
                continue;
            }
            failures += 1;
            unavailable_buckets.insert(key);
            ensure_heading(&mut heading_shown, "Importing Scoopfile");
            diagnostic(
                progress,
                &format!(
                    "error: bucket '{}': registered source conflicts with Scoopfile",
                    bucket.name
                ),
            )?;
            continue;
        }

        let source = bucket_source_from_export(&bucket.source);
        bucket_added = true;
        match super::bucket::add_for_import(&root, bucket.name.clone(), source, progress) {
            Ok(record) => {
                buckets.push(record);
            }
            Err(error) => {
                failures += 1;
                unavailable_buckets.insert(key);
                diagnostic(
                    progress,
                    &format!("error: could not add bucket '{}': {error}", bucket.name),
                )?;
            }
        }
    }

    let installed_user = InstallStore::list_readonly(&root)?;
    let installed_global = crate::scope::global_packages_readonly()
        .map(|(_, packages)| packages)
        .unwrap_or_default();
    let mut seen_apps = HashMap::<(bool, String), String>::new();
    let mut pending = Vec::new();
    let mut app_heading_shown = false;
    let ensure_app_heading = |heading_shown: &mut bool, app_heading_shown: &mut bool| {
        if bucket_added {
            if !*app_heading_shown {
                progress.heading("Preparing import");
                *app_heading_shown = true;
                *heading_shown = true;
            }
        } else if !*heading_shown {
            progress.heading("Importing Scoopfile");
            *heading_shown = true;
            *app_heading_shown = true;
        }
    };
    for app in input.apps {
        if app.name.trim().is_empty() || app.source.trim().is_empty() {
            failures += 1;
            ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
            diagnostic(progress, "error: Scoopfile app is missing Name or Source")?;
            continue;
        }
        let is_global = has_info_marker(&app.info, "global install");
        let key = (is_global, app.name.to_ascii_lowercase());
        let source = match resolve_import_app_source(&app, &buckets, &unavailable_buckets) {
            Ok(source) => source,
            Err(reason) => {
                failures += 1;
                ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
                diagnostic(progress, &format!("error: {}: {reason}", app.name))?;
                continue;
            }
        };
        let identity = import_source_identity(&source);
        if let Some(previous) = seen_apps.get(&key) {
            ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
            if previous == &identity {
                super::warning(
                    progress,
                    &format!("Skipping duplicate import entry for {}", app.name),
                )?;
            } else {
                failures += 1;
                diagnostic(
                    progress,
                    &format!("error: {}: conflicting sources in Scoopfile", app.name),
                )?;
            }
            continue;
        }
        seen_apps.insert(key, identity);

        let architecture = match parse_import_architecture(&app.info) {
            Ok(architecture) => architecture,
            Err(reason) => {
                failures += 1;
                ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
                diagnostic(progress, &format!("error: {}: {reason}", app.name))?;
                continue;
            }
        };
        if is_global && let Err(error) = crate::scope::require_elevated("install") {
            failures += 1;
            ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
            diagnostic(progress, &format!("error: {}: {error}", app.name))?;
            continue;
        }
        let held = has_info_marker(&app.info, "held package");
        if let ImportAppSource::Local(path) = &source
            && !path.is_file()
        {
            failures += 1;
            ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
            diagnostic(
                progress,
                &format!(
                    "error: {}: local manifest '{}' does not exist",
                    app.name,
                    path.display()
                ),
            )?;
            continue;
        }

        let installed = if is_global {
            &installed_global
        } else {
            &installed_user
        };
        if let Some(installed_package) = installed
            .iter()
            .find(|item| item.record.name.eq_ignore_ascii_case(&app.name))
        {
            let requested_architecture = architecture.or_else(host_architecture);
            if same_app_source(&installed_package.record, &source)
                && requested_architecture
                    .is_none_or(|value| installed_package.record.architecture == value)
            {
                if held {
                    let opened = if is_global {
                        crate::scope::global_store(false)
                    } else {
                        InstallStore::open(&root).map_err(CliError::from)
                    };
                    if let Err(error) = opened
                        .and_then(|store| store.set_held(&app.name, true).map_err(CliError::from))
                    {
                        failures += 1;
                        ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
                        diagnostic(
                            progress,
                            &format!("error: {}: could not restore hold: {error}", app.name),
                        )?;
                        continue;
                    }
                }
                ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
                super::warning(
                    progress,
                    &format!(
                        "Skipping already installed package {} {}",
                        app.name, installed_package.record.version
                    ),
                )?;
            } else {
                failures += 1;
                ensure_app_heading(&mut heading_shown, &mut app_heading_shown);
                diagnostic(
                    progress,
                    &format!(
                        "error: {}: installed package has a different source, requested version or architecture",
                        app.name
                    ),
                )?;
            }
            continue;
        }

        pending.push(PlannedImportApp {
            name: app.name,
            source,
            architecture,
            global: is_global,
            held,
        });
    }

    for batch in plan_import_batches(pending) {
        let count = batch.apps.len();
        let args = InstallArgs {
            apps: batch
                .apps
                .iter()
                .map(|item| match &item.source {
                    ImportAppSource::Historical(version) => {
                        OsString::from(format!("{}@{version}", item.name))
                    }
                    ImportAppSource::Bucket(bucket) => {
                        OsString::from(format!("{bucket}/{}", item.name))
                    }
                    ImportAppSource::Local(path) => path.as_os_str().to_owned(),
                })
                .collect(),
            global: batch.global,
            independent: false,
            no_cache: false,
            skip_hash_check: false,
            no_update_scoop: true,
            arch: batch.architecture.map(cli_architecture),
            verbose: false,
        };
        match super::install::install(Some(root.clone()), args, powershell.clone(), progress) {
            Ok(()) => (),
            Err(CliError::Partial { count }) => failures += count,
            Err(error) => {
                failures += count;
                diagnostic(progress, &format!("error: import batch failed: {error}"))?;
            }
        }
        let mut held = batch.apps.iter().filter(|item| item.held).peekable();
        if held.peek().is_none() {
            continue;
        }
        let store = match if batch.global {
            crate::scope::global_store(false)
        } else {
            InstallStore::open(&root).map_err(CliError::from)
        } {
            Ok(store) => store,
            Err(error) => {
                for item in held {
                    failures += 1;
                    diagnostic(
                        progress,
                        &format!("error: {}: could not restore hold: {error}", item.name),
                    )?;
                }
                continue;
            }
        };
        for item in held {
            let installed = match store.find(&item.name) {
                Ok(Some(installed))
                    if same_app_source(&installed.record, &item.source)
                        && item.architecture.is_none_or(|architecture| {
                            installed.record.architecture == architecture
                        }) =>
                {
                    installed
                }
                Ok(_) => continue,
                Err(error) => {
                    failures += 1;
                    diagnostic(
                        progress,
                        &format!("error: {}: could not restore hold: {error}", item.name),
                    )?;
                    continue;
                }
            };
            if let Err(error) = store.set_held(&installed.record.name, true) {
                failures += 1;
                diagnostic(
                    progress,
                    &format!("error: {}: could not restore hold: {error}", item.name),
                )?;
            }
        }
    }

    if failures == 0 {
        Ok(())
    } else {
        Err(CliError::Partial { count: failures })
    }
}

fn cli_architecture(architecture: Architecture) -> crate::cli::Architecture {
    match architecture {
        Architecture::X86 => crate::cli::Architecture::X86,
        Architecture::X64 => crate::cli::Architecture::X64,
        Architecture::Arm64 => crate::cli::Architecture::Arm64,
    }
}
