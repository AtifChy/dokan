use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{InstallStore, PackageSpec};

use crate::{cli::ResetArgs, error::CliError};

/// Restore each selected package's active native integrations without running hooks.
pub(crate) fn reset(path: Option<PathBuf>, args: ResetArgs) -> Result<(), CliError> {
    let root = crate::root::path(path)?;
    let store = InstallStore::open(&root)?;
    let targets = if args.all {
        store
            .list()?
            .into_iter()
            .map(|package| (package.record.name, None))
            .collect()
    } else {
        reset_targets(&args.apps)?
    };
    let mut output = io::stdout().lock();
    for (name, version) in targets {
        if let Some(version) = version {
            store.select_generation(&name, &version)?;
            writeln!(output, "Reset {name} to {version}")?;
        } else {
            store.reset(&name)?;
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
