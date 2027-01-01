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
    let store = InstallStore::open_if_initialized(&root)?;
    let mut output = io::stdout().lock();
    if all {
        if let Some(store) = &store {
            for package in store.list()? {
                store.reset(&package.record.name)?;
                writeln!(output, "Reset {}", package.record.name)?;
            }
        }
        if crate::scope::global_root_has_packages() {
            if crate::scope::require_elevated("reset").is_ok() {
                let global_store = crate::scope::global_store(false)?;
                for package in global_store.list()? {
                    global_store.reset(&package.record.name)?;
                    writeln!(output, "Reset {} (global)", package.record.name)?;
                }
            } else {
                writeln!(
                    io::stderr().lock(),
                    "warning: Skipping global apps. You need admin rights to reset them."
                )?;
            }
        }
        return Ok(());
    }
    for (name, version) in reset_targets(&args.apps)? {
        let global_store;
        let target_store = if let Some(local) = &store
            && local.find(&name)?.is_some()
        {
            local
        } else if crate::scope::installed_globally(&name) {
            crate::scope::require_elevated("reset")?;
            global_store = crate::scope::global_store(false)?;
            &global_store
        } else {
            return Err(dokan_core::StateError::NotInstalled { name }.into());
        };
        if let Some(version) = version {
            target_store.select_generation(&name, &version)?;
            writeln!(output, "Reset {name} to {version}")?;
        } else {
            target_store.reset(&name)?;
            writeln!(output, "Reset {name}")?;
        }
    }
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
