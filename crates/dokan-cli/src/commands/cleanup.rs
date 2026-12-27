use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{CacheRemoval, InstallStore, PackageSpec};

use crate::{
    cli::CleanupArgs,
    error::CliError,
    progress::{BatchAction, Outcome, Progress, ResultRow, cleanup_wording, size_text},
};

/// Retire inactive generations first, then optionally evict stale app cache references.
pub(crate) fn cleanup(
    path: Option<PathBuf>,
    args: CleanupArgs,
    progress: &Progress,
) -> Result<(), CliError> {
    let global = args.global;
    let selected_all = args.all;
    let names = package_names(&args.apps)?;
    let selected = if selected_all {
        None
    } else {
        Some(names.as_slice())
    };
    let store = if global {
        crate::scope::require_elevated("clean up")?;
        crate::scope::existing_global_store()?
    } else {
        let root_path = crate::root::path(path)?;
        InstallStore::open_if_initialized(&root_path)?
    };
    let Some(store) = store else {
        if let Some(name) = names.into_iter().next() {
            if !global && let Some(hint) = crate::scope::global_hint(&name) {
                eprintln!("{hint}");
            }
            return Err(dokan_core::StateError::NotInstalled { name }.into());
        }
        return Ok(());
    };

    if progress.enabled() {
        let session = progress.session();
        let (report, cache_result) = match if args.cache {
            store.cleanup_with_cache(selected)
        } else {
            store
                .cleanup(selected)
                .map(|report| (report, Ok(CacheRemoval::default())))
        } {
            Ok(result) => result,
            Err(error) => {
                if !global
                    && let dokan_core::StateError::NotInstalled { name } = &error
                    && let Some(hint) = crate::scope::global_hint(name)
                {
                    progress.error(&hint);
                }
                progress.error(&format!("error: {error}"));
                session.finish_with(Outcome::Failed(BatchAction::Clean));
                let _ = progress.take_output_error();
                return Err(error.into());
            }
        };
        let mut owned: Vec<(String, String, Option<u64>)> = Vec::new();
        let mut cleaned_packages = 0usize;
        let mut total_bytes = 0u64;
        for package in &report.packages {
            if package.removed_versions.is_empty() {
                if !selected_all {
                    owned.push((package.name.clone(), "already clean".to_owned(), None));
                }
            } else {
                cleaned_packages += 1;
                total_bytes = total_bytes.saturating_add(package.removed_bytes);
                let versions = package
                    .removed_versions
                    .iter()
                    .map(|version| sanitize(version))
                    .collect::<Vec<_>>()
                    .join(", ");
                owned.push((
                    package.name.clone(),
                    versions,
                    (package.removed_bytes > 0).then_some(package.removed_bytes),
                ));
            }
        }
        let cache_removal = match cache_result {
            Ok(removal) => removal,
            Err(error) => {
                if !owned.is_empty() {
                    progress.heading("Cleaning up packages");
                    let rows: Vec<ResultRow<'_>> = owned
                        .iter()
                        .map(|(name, detail, size)| ResultRow {
                            name,
                            detail,
                            size: *size,
                        })
                        .collect();
                    progress.result_rows(&rows);
                }
                progress.error(&format!("error: {error}"));
                session.finish_with(Outcome::Failed(BatchAction::Clean));
                let _ = progress.take_output_error();
                return Err(error.into());
            }
        };
        if args.cache && (cache_removal.files > 0 || cache_removal.references > 0) {
            total_bytes = total_bytes.saturating_add(cache_removal.bytes);
            let detail = if cache_removal.files > 0 {
                format!(
                    "{} outdated file{}",
                    cache_removal.files,
                    if cache_removal.files == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "{} outdated reference{}",
                    cache_removal.references,
                    if cache_removal.references == 1 {
                        ""
                    } else {
                        "s"
                    }
                )
            };
            owned.push((
                "cache".to_owned(),
                detail,
                (cache_removal.bytes > 0).then_some(cache_removal.bytes),
            ));
        }
        if !owned.is_empty() {
            progress.heading("Cleaning up packages");
            let rows: Vec<ResultRow<'_>> = owned
                .iter()
                .map(|(name, detail, size)| ResultRow {
                    name,
                    detail,
                    size: *size,
                })
                .collect();
            progress.result_rows(&rows);
        }
        session.finish_with(Outcome::Cleanup {
            packages: cleaned_packages,
            cache_files: cache_removal.files,
            cache_references: cache_removal.references,
            bytes: total_bytes,
        });
        progress.take_output_error().map_or(Ok(()), Err)?;
        return Ok(());
    }

    let (report, cache_result) = match if args.cache {
        store.cleanup_with_cache(selected)
    } else {
        store
            .cleanup(selected)
            .map(|report| (report, Ok(CacheRemoval::default())))
    } {
        Ok(result) => result,
        Err(error) => {
            if !global
                && let dokan_core::StateError::NotInstalled { name } = &error
                && let Some(hint) = crate::scope::global_hint(name)
            {
                if progress.enabled() {
                    progress.error(&hint);
                } else {
                    eprintln!("{hint}");
                }
            }
            return Err(error.into());
        }
    };
    let mut cleaned_packages = 0usize;
    let mut total_bytes = 0u64;
    let mut output = io::stdout().lock();
    for package in &report.packages {
        if package.removed_versions.is_empty() {
            if !selected_all {
                writeln!(output, "{} is already clean", package.name)?;
            }
        } else {
            cleaned_packages += 1;
            total_bytes = total_bytes.saturating_add(package.removed_bytes);
            let versions = package
                .removed_versions
                .iter()
                .map(|version| sanitize(version))
                .collect::<Vec<_>>()
                .join(", ");
            if package.removed_bytes > 0 {
                writeln!(
                    output,
                    "Removed {}: {versions} ({})",
                    package.name,
                    size_text(package.removed_bytes)
                )?;
            } else {
                writeln!(output, "Removed {}: {versions}", package.name)?;
            }
        }
    }
    drop(output);

    let cache_removal = if args.cache {
        let removal = cache_result?;
        total_bytes = total_bytes.saturating_add(removal.bytes);
        if removal.files > 0 {
            writeln!(
                io::stdout().lock(),
                "Removed {} outdated cached file{} ({})",
                removal.files,
                if removal.files == 1 { "" } else { "s" },
                size_text(removal.bytes)
            )?;
        } else if removal.references > 0 {
            writeln!(
                io::stdout().lock(),
                "Removed {} outdated cached reference{}",
                removal.references,
                if removal.references == 1 { "" } else { "s" }
            )?;
        }
        removal
    } else {
        CacheRemoval::default()
    };
    if selected_all {
        writeln!(
            io::stdout().lock(),
            "{}",
            cleanup_wording(
                cleaned_packages,
                cache_removal.files,
                cache_removal.references,
                total_bytes
            )
        )?;
    }
    Ok(())
}

/// Strip control characters from package versions before printing.
fn sanitize(value: &str) -> String {
    value.chars().filter(|ch| !ch.is_control()).collect()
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
