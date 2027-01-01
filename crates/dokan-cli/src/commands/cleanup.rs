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
    let selected_all = super::select_all(&args.apps, args.all)?;
    let names = if selected_all {
        Vec::new()
    } else {
        package_names(&args.apps)?
    };
    let selected = if selected_all {
        None
    } else {
        Some(names.as_slice())
    };
    let user_root = if global {
        None
    } else {
        Some(crate::root::path(path.clone())?)
    };
    let store = if global {
        crate::scope::require_elevated("clean up")?;
        crate::scope::existing_global_store()?
    } else {
        let root_path = user_root.as_deref().ok_or(CliError::MissingRoot)?;
        InstallStore::open_if_initialized(root_path)?
    };
    let Some(store) = store else {
        if let Some(name) = names.into_iter().next() {
            if !global && let Some(hint) = crate::scope::global_hint(&name) {
                eprintln!("{hint}");
            }
            return Err(dokan_core::StateError::NotInstalled { name }.into());
        }
        if selected_all
            && args.cache
            && let Some(root_path) = user_root.as_deref()
        {
            report_quarantine_prune(root_path, progress)?;
        }
        return Ok(());
    };

    let session = progress.enabled().then(|| progress.session());
    if session.is_some() {
        progress.transient_phase("Cleaning up packages");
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
            if let Some(session) = session {
                let failed_name = match &error {
                    dokan_core::StateError::DeferredCleanupBusy { name, .. }
                    | dokan_core::StateError::DeferredCleanupLimit { name, .. }
                    | dokan_core::StateError::NotInstalled { name } => Some(name.as_str()),
                    _ => None,
                };
                if let Some(name) = failed_name {
                    progress.failed_row(name, &format!("error: {error}"));
                } else {
                    progress.error(&format!("error: {error}"));
                }
                if !global
                    && let dokan_core::StateError::NotInstalled { name } = &error
                    && let Some(hint) = crate::scope::global_hint(name)
                {
                    progress.warning(&hint);
                }
                session.finish_with(Outcome::Failed(BatchAction::Clean));
                let _ = progress.take_output_error();
                return Err(CliError::Partial { count: 1 });
            }
            if !global
                && let dokan_core::StateError::NotInstalled { name } = &error
                && let Some(hint) = crate::scope::global_hint(name)
            {
                eprintln!("{hint}");
            }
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

    if let Some(session) = session {
        let cache_removal = match cache_result {
            Ok(removal) => removal,
            Err(error) => {
                emit_result_rows(progress, &owned);
                progress.failed_row("cache", &format!("error: {error}"));
                session.finish_with(Outcome::Failed(BatchAction::Clean));
                let _ = progress.take_output_error();
                return Err(CliError::Partial { count: 1 });
            }
        };
        if args.cache && (cache_removal.files > 0 || cache_removal.references > 0) {
            total_bytes = total_bytes.saturating_add(cache_removal.bytes);
            let detail = cache_detail(&cache_removal);
            owned.push((
                "cache".to_owned(),
                detail,
                (cache_removal.bytes > 0).then_some(cache_removal.bytes),
            ));
        }
        if selected_all
            && args.cache
            && let Some(root_path) = user_root.as_deref()
        {
            match dokan_core::BucketStore::new(root_path).prune_search_cache_quarantine(None, 0) {
                Ok(pruned) if pruned > 0 => {
                    owned.push((
                        "search cache".to_owned(),
                        format!(
                            "{pruned} quarantined file{}",
                            if pruned == 1 { "" } else { "s" }
                        ),
                        None,
                    ));
                }
                Ok(_) => (),
                Err(error) => {
                    progress.error(&format!(
                        "warning: could not prune search cache quarantine: {error}"
                    ));
                }
            }
        }
        emit_result_rows(progress, &owned);
        session.finish_with(Outcome::Cleanup {
            packages: cleaned_packages,
            cache_files: cache_removal.files,
            cache_references: cache_removal.references,
            bytes: total_bytes,
        });
        progress.take_output_error().map_or(Ok(()), Err)?;
        return Ok(());
    }

    let mut output = io::stdout().lock();
    for (name, detail, size) in &owned {
        if detail == "already clean" {
            writeln!(output, "{name} is already clean")?;
        } else if let Some(bytes) = size {
            writeln!(output, "Removed {name}: {detail} ({})", size_text(*bytes))?;
        } else {
            writeln!(output, "Removed {name}: {detail}")?;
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
        if args.cache
            && let Some(root_path) = user_root.as_deref()
        {
            report_quarantine_prune(root_path, progress)?;
        }
    }
    Ok(())
}

fn report_quarantine_prune(root_path: &std::path::Path, progress: &Progress) -> io::Result<()> {
    match dokan_core::BucketStore::new(root_path).prune_search_cache_quarantine(None, 0) {
        Ok(0) => Ok(()),
        Ok(pruned) => {
            let message = format!(
                "Removed {pruned} quarantined search cache file{}",
                if pruned == 1 { "" } else { "s" }
            );
            if progress.enabled() {
                progress.heading("Cleaning up packages");
                progress.summary_item(&message);
                Ok(())
            } else {
                writeln!(io::stdout().lock(), "{message}")
            }
        }
        Err(error) => super::diagnostic(
            progress,
            &format!("warning: could not prune search cache quarantine: {error}"),
        ),
    }
}

/// Emit collected cleanup rows beneath the active phase heading when at least one row exists.
fn emit_result_rows(progress: &Progress, owned: &[(String, String, Option<u64>)]) {
    if owned.is_empty() {
        return;
    }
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

/// Describe removed cache files or dangling references with singular/plural wording.
fn cache_detail(removal: &CacheRemoval) -> String {
    if removal.files > 0 {
        format!(
            "{} outdated file{}",
            removal.files,
            if removal.files == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "{} outdated reference{}",
            removal.references,
            if removal.references == 1 { "" } else { "s" }
        )
    }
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
