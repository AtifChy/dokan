use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{InstallStore, PackageSpec};

use crate::{cli::ResetArgs, error::CliError};

/// Restore each selected package's active native integrations without running hooks.
pub(crate) fn reset(path: Option<PathBuf>, args: ResetArgs) -> Result<(), CliError> {
    let all = super::select_all(&args.apps, args.all)?;
    let root = crate::root::path(path)?;
    let use_dokan_path = dokan_core::config::ConfigStore::new(&root)
        .load()?
        .resolve()
        .use_dokan_path;
    let store = InstallStore::open_if_initialized(&root)?;
    let mut output = io::stdout().lock();
    let mut reset_user = false;
    let mut reset_global_root: Option<PathBuf> = None;
    if all {
        if let Some(store) = &store {
            for package in store.list()? {
                store.reset_with_path_mode(&package.record.name, use_dokan_path)?;
                reset_user = true;
                writeln!(output, "Reset {}", package.record.name)?;
            }
        }
        if crate::scope::global_root_has_packages() {
            if crate::scope::require_elevated("reset").is_ok() {
                let global_store = crate::scope::global_store(false)?;
                for package in global_store.list()? {
                    global_store.reset_with_path_mode(&package.record.name, use_dokan_path)?;
                    reset_global_root = Some(global_store.path().to_owned());
                    writeln!(output, "Reset {} (global)", package.record.name)?;
                }
            } else {
                writeln!(
                    io::stderr().lock(),
                    "warning: Skipping global apps. You need admin rights to reset them."
                )?;
            }
        }
    } else {
        for (name, version) in reset_targets(&args.apps)? {
            let global_store;
            let (target_store, is_global) = if let Some(local) = &store
                && local.find(&name)?.is_some()
            {
                (local, false)
            } else if crate::scope::installed_globally(&name) {
                crate::scope::require_elevated("reset")?;
                global_store = crate::scope::global_store(false)?;
                (&global_store, true)
            } else {
                return Err(dokan_core::StateError::NotInstalled { name }.into());
            };
            if let Some(version) = version {
                target_store.select_generation(&name, &version)?;
                writeln!(output, "Reset {name} to {version}")?;
            } else {
                target_store.reset_with_path_mode(&name, use_dokan_path)?;
                if is_global {
                    reset_global_root = Some(target_store.path().to_owned());
                } else {
                    reset_user = true;
                }
                writeln!(output, "Reset {name}")?;
            }
        }
    }
    #[cfg(windows)]
    {
        if reset_user {
            super::install::publish_root_paths(
                &root,
                &dokan_core::EnvironmentTarget::current_user(),
                false,
                use_dokan_path,
            );
        }
        if let Some(global_root) = &reset_global_root {
            super::install::publish_root_paths(
                global_root,
                &dokan_core::EnvironmentTarget::machine(),
                true,
                use_dokan_path,
            );
        }
    }
    #[cfg(not(windows))]
    let _ = (reset_user, reset_global_root);
    Ok(())
}

fn reset_targets(apps: &[OsString]) -> Result<Vec<(String, Option<String>)>, CliError> {
    apps.iter()
        .map(|app| {
            let app = app.to_str().ok_or(CliError::NonTextPackageName)?;
            let (name, version) = app
                .split_once('@')
                .map_or((app, None), |(name, version)| (name, Some(version)));
            if version.is_some_and(str::is_empty) {
                return Err(dokan_core::InstallError::Options {
                    reason: "reset version must not be empty",
                }
                .into());
            }
            let spec: PackageSpec = name.parse()?;
            if spec.bucket().is_some() {
                return Err(dokan_core::InstallError::Options {
                    reason: "reset accepts app names, not bucket-qualified requests",
                }
                .into());
            }
            Ok((spec.name().to_owned(), version.map(str::to_owned)))
        })
        .collect()
}
