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
    let names = if args.all {
        store
            .list()?
            .into_iter()
            .map(|package| package.record.name)
            .collect()
    } else {
        package_names(&args.apps)?
    };
    let mut output = io::stdout().lock();
    for name in names {
        store.reset(&name)?;
        writeln!(output, "Reset {name}")?;
    }
    Ok(())
}

fn package_names(apps: &[OsString]) -> Result<Vec<String>, CliError> {
    apps.iter()
        .map(|app| {
            let app = app.to_str().ok_or(CliError::NonTextPackageName)?;
            let spec: PackageSpec = app.parse()?;
            if spec.bucket().is_some() {
                return Err(dokan_core::InstallError::Options {
                    reason: "reset accepts app names, not bucket-qualified requests",
                }
                .into());
            }
            Ok(spec.name().to_ascii_lowercase())
        })
        .collect()
}
