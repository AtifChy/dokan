use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{ArtifactCache, CacheEntry, CacheReference, PackageSpec};

use crate::{
    cli::{CacheAction, CacheArgs},
    error::CliError,
};

/// Manage package-attributed checked download entries without touching search indexes.
pub(crate) fn cache(path: Option<PathBuf>, args: CacheArgs) -> Result<(), CliError> {
    let root = crate::root::path(path)?;
    super::install::ordinary_root(&root, true)?;
    let cache_root = root.join("cache");
    super::install::ordinary_root(&cache_root, true)?;

    match args
        .action
        .unwrap_or(CacheAction::Show { apps: Vec::new() })
    {
        CacheAction::Show { apps } => {
            let apps = package_names(&apps)?;
            let entries = ArtifactCache::show(&cache_root, &apps)?;
            show_entries(&entries)
        }
        CacheAction::Rm { apps, all } => {
            let apps = package_names(&apps)?;
            let removed = ArtifactCache::remove_for_apps(
                &cache_root,
                if all { None } else { Some(&apps) },
                None,
            )?;
            writeln!(
                io::stdout().lock(),
                "Removed {removed} cached package reference{}",
                if removed == 1 { "" } else { "s" }
            )?;
            Ok(())
        }
    }
}

fn package_names(apps: &[std::ffi::OsString]) -> Result<Vec<String>, CliError> {
    apps.iter()
        .map(|app| {
            let app = app.to_str().ok_or(CliError::NonTextPackageName)?;
            let spec: PackageSpec = app.parse()?;
            Ok(spec.name().to_ascii_lowercase())
        })
        .collect()
}

fn show_entries(entries: &[CacheEntry]) -> Result<(), CliError> {
    let mut output = io::stdout().lock();
    for entry in entries {
        if entry.references.is_empty() {
            writeln!(output, "(unattributed) {} {} bytes", entry.key, entry.bytes)?;
            continue;
        }
        for reference in &entry.references {
            write_reference(&mut output, &entry.key, entry.bytes, reference)?;
        }
    }
    let total: u64 = entries.iter().map(|entry| entry.bytes).sum();
    writeln!(
        output,
        "Total: {} cached file{}, {} bytes",
        entries.len(),
        if entries.len() == 1 { "" } else { "s" },
        total
    )?;
    Ok(())
}

fn write_reference(
    output: &mut impl Write,
    key: &str,
    bytes: u64,
    reference: &CacheReference,
) -> Result<(), io::Error> {
    writeln!(
        output,
        "{} {} {} {} {} bytes",
        reference.app,
        reference.version.escape_debug(),
        reference.filename,
        key,
        bytes
    )
}
