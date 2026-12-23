use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{InstallStore, PackageSpec};

use crate::{cli::CleanupArgs, error::CliError};

/// Retire inactive generations first, then optionally evict stale app cache references.
pub(crate) fn cleanup(path: Option<PathBuf>, args: CleanupArgs) -> Result<(), CliError> {
    if args.global {
        return Err(CliError::UnsupportedOption("--global"));
    }
    let selected_all = args.all;
    let names = package_names(&args.apps)?;
    let selected = if selected_all {
        None
    } else {
        Some(names.as_slice())
    };
    let root_path = crate::root::path(path)?;
    let store = InstallStore::open(&root_path)?;
    let (report, cache_result) = if args.cache {
        store.cleanup_with_cache(selected)?
    } else {
        (
            store.cleanup(selected)?,
            Ok(dokan_core::CacheRemoval::default()),
        )
    };

    let mut output = io::stdout().lock();
    for package in &report.packages {
        if package.removed_versions.is_empty() {
            if !selected_all {
                writeln!(output, "{} is already clean", package.name)?;
            }
        } else {
            let versions = package
                .removed_versions
                .iter()
                .map(|version| version.escape_debug().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(output, "Removed {}: {}", package.name, versions)?;
        }
    }
    drop(output);

    if args.cache {
        let removed = cache_result?;
        writeln!(
            io::stdout().lock(),
            "Removed {} outdated cached package reference{}",
            removed.references,
            if removed.references == 1 { "" } else { "s" }
        )?;
    }
    if selected_all {
        writeln!(io::stdout().lock(), "Everything is shiny now!")?;
    }
    Ok(())
}

fn package_names(apps: &[std::ffi::OsString]) -> Result<Vec<String>, CliError> {
    apps.iter()
        .map(|app| {
            let app = app.to_str().ok_or(CliError::NonTextPackageName)?;
            let spec: PackageSpec = app.parse()?;
            if spec.bucket().is_some() {
                return Err(dokan_core::InstallError::Options {
                    reason: "cleanup accepts app names, not bucket-qualified requests",
                }
                .into());
            }
            Ok(spec.name().to_ascii_lowercase())
        })
        .collect()
}
