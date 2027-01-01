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
    if !selected_all && args.apps.is_empty() {
        return inspect_cleanup(path, global, args.cache);
    }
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
    const RETRIED: &str = "deferred cleanup completed";
    for package in &report.packages {
        if package.removed_versions.is_empty() {
            if package.completed_deferred {
                cleaned_packages += 1;
                owned.push((package.name.clone(), RETRIED.to_owned(), None));
            } else if !selected_all {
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
        } else if detail == RETRIED {
            writeln!(output, "{name}: {detail}")?;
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

/// Display inactive versions, outdated downloads, and quarantined search caches read-only.
fn inspect_cleanup(
    path: Option<PathBuf>,
    global: bool,
    show_cache_detail: bool,
) -> Result<(), CliError> {
    let mut stderr = io::stderr();
    let (user_inspection, user_cache, global_data, quarantine) = if global {
        let global_path = crate::root::global_path()?;
        let (inspection, cache) = InstallStore::inspect_cleanup_readonly(&global_path)?;
        (
            dokan_core::CleanupInspection::default(),
            Ok(dokan_core::CacheRemoval::default()),
            Some((inspection, cache)),
            dokan_core::QuarantineSummary::default(),
        )
    } else {
        let user_root = crate::root::path(path)?;
        let (inspection, cache) = InstallStore::inspect_cleanup_readonly(&user_root)?;
        let global_data = crate::scope::global_cleanup_readonly();
        let quarantine =
            match dokan_core::BucketStore::new(&user_root).inspect_search_cache_quarantine() {
                Ok(summary) => summary,
                Err(error) => {
                    let _ = writeln!(stderr, "warning: could not inspect search cache: {error}");
                    dokan_core::QuarantineSummary::default()
                }
            };
        (inspection, cache, global_data, quarantine)
    };

    let user_cache = match user_cache {
        Ok(removal) => removal,
        Err(error) => {
            let _ = writeln!(stderr, "warning: could not inspect cache: {error}");
            dokan_core::CacheRemoval::default()
        }
    };
    let (global_inspection, global_cache) = match global_data {
        Some((inspection, Ok(removal))) => (inspection, removal),
        Some((inspection, Err(error))) => {
            let _ = writeln!(stderr, "warning: could not inspect global cache: {error}");
            (inspection, dokan_core::CacheRemoval::default())
        }
        None => (
            dokan_core::CleanupInspection::default(),
            dokan_core::CacheRemoval::default(),
        ),
    };

    let mut packages: Vec<(dokan_core::CleanupPackageInspection, bool)> = user_inspection
        .packages
        .into_iter()
        .map(|package| (package, false))
        .chain(
            global_inspection
                .packages
                .into_iter()
                .map(|package| (package, true)),
        )
        .collect();
    packages.sort_by(|(left, left_global), (right, right_global)| {
        left.name
            .cmp(&right.name)
            .then_with(|| left_global.cmp(right_global))
    });

    let global_packages = packages.iter().filter(|(_, is_global)| *is_global).count();
    let package_bytes = packages.iter().fold(0u64, |total, (package, _)| {
        total.saturating_add(package.bytes)
    });
    let has_user_cache = user_cache.files > 0 || user_cache.references > 0;
    let has_global_cache = global_cache.files > 0 || global_cache.references > 0;
    let has_cache = has_user_cache || has_global_cache;
    let total_cache_files = user_cache.files + global_cache.files;
    let total_cache_refs = user_cache.references + global_cache.references;
    let total_cache_bytes = user_cache.bytes.saturating_add(global_cache.bytes);
    let has_quarantine = quarantine.files > 0;

    let mut stdout = io::stdout().lock();
    if packages.is_empty() && !has_cache && !has_quarantine {
        writeln!(stdout, "Everything is already clean")?;
        return Ok(());
    }

    let output = crate::table::stdout_output();
    if !packages.is_empty() {
        let rows = packages.iter().map(|(package, is_global)| {
            let old_versions = if package.old_versions.is_empty() {
                "—".to_owned()
            } else {
                package
                    .old_versions
                    .iter()
                    .map(|version| sanitize(version))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut info = Vec::new();
            if *is_global {
                info.push("Global install".to_owned());
            }
            if let Some(deferred) = package.deferred.as_ref() {
                info.push(deferred_info(deferred, true));
            }
            [
                package.name.clone(),
                sanitize(&package.active_version),
                old_versions,
                size_text(package.bytes),
                info.join(", "),
            ]
        });
        crate::table::write_rows(
            &mut stdout,
            ["Name", "Active", "Old versions", "Size", "Info"],
            rows,
            output,
        )?;
        if packages
            .iter()
            .any(|(package, _)| package.deferred.is_some())
        {
            writeln!(
                stdout,
                "Close running apps and retry with 'dokan cleanup APP' (add --global for global installs)."
            )?;
        }
    }

    if show_cache_detail && has_cache {
        let mut cache_rows = Vec::new();
        for (app, entry) in &user_cache.per_app {
            cache_rows.push([
                app.clone(),
                outdated_entry_count(entry.files, entry.references),
                size_text(entry.bytes),
                String::new(),
            ]);
        }
        for (app, entry) in &global_cache.per_app {
            cache_rows.push([
                app.clone(),
                outdated_entry_count(entry.files, entry.references),
                size_text(entry.bytes),
                "Global install".to_owned(),
            ]);
        }
        if !cache_rows.is_empty() {
            if !packages.is_empty() {
                writeln!(stdout)?;
            }
            writeln!(stdout, "Outdated cache:")?;
            crate::table::write_rows(
                &mut stdout,
                ["Name", "Outdated", "Size", "Info"],
                cache_rows,
                output,
            )?;
        }
    }

    let mut byte_categories = 0usize;
    let total_bytes = package_bytes
        .saturating_add(total_cache_bytes)
        .saturating_add(quarantine.bytes);
    if !packages.is_empty() {
        byte_categories += usize::from(package_bytes > 0);
        let noun = if packages.len() == 1 {
            "package"
        } else {
            "packages"
        };
        let scope_note = if !global && global_packages > 0 {
            format!(", {global_packages} global")
        } else {
            String::new()
        };
        let label = if packages
            .iter()
            .any(|(package, _)| package.old_versions.is_empty())
        {
            "Packages awaiting cleanup"
        } else {
            "Inactive versions"
        };
        writeln!(
            stdout,
            "{label}: {} {noun}, {}{scope_note}",
            packages.len(),
            size_text(package_bytes)
        )?;
    }
    if has_cache {
        byte_categories += usize::from(total_cache_bytes > 0);
        let scope_note = if !global && has_global_cache {
            if has_user_cache {
                ", includes global"
            } else {
                ", global"
            }
        } else {
            ""
        };
        writeln!(
            stdout,
            "Outdated cache: {}, {}{scope_note} (use --cache)",
            outdated_entry_count(total_cache_files, total_cache_refs),
            size_text(total_cache_bytes)
        )?;
    }
    if has_quarantine {
        byte_categories += usize::from(quarantine.bytes > 0);
        let noun = if quarantine.files == 1 {
            "file"
        } else {
            "files"
        };
        writeln!(
            stdout,
            "Quarantined search cache: {} {noun}, {} (use --all --cache)",
            quarantine.files,
            size_text(quarantine.bytes)
        )?;
    }
    if byte_categories > 1 {
        writeln!(stdout, "Total reclaimable: {}", size_text(total_bytes))?;
    }
    let only_global = global
        || (global_packages == packages.len()
            && !has_user_cache
            && has_global_cache
            && !has_quarantine)
        || (packages.is_empty() && !has_user_cache && has_global_cache && !has_quarantine)
        || (!packages.is_empty()
            && global_packages == packages.len()
            && !has_user_cache
            && !has_quarantine);
    let hint = if only_global {
        "Run 'dokan cleanup --all --global' or 'dokan cleanup --all --cache --global' to clean up"
    } else {
        "Run 'dokan cleanup --all' or 'dokan cleanup --all --cache' to clean up"
    };
    writeln!(stdout, "{hint}")?;
    Ok(())
}

/// Format retry state and configured limits for deferred cleanup in table rows.
pub(super) fn deferred_info(deferred: &dokan_core::DeferredCleanup, counts: bool) -> String {
    if deferred.generations == 0 && deferred.workspaces == 0 {
        return "Awaiting journal cleanup".to_owned();
    }
    let mut info = vec!["Pending retry".to_owned()];
    if counts {
        info.push(format!(
            "{}/{} generations",
            deferred.generations, deferred.generation_limit
        ));
        info.push(format!(
            "{}/{} workspaces",
            deferred.workspaces, deferred.workspace_limit
        ));
    }
    if deferred.restore {
        info.push("Restore".to_owned());
    }
    if deferred.at_limit {
        info.push("At limit".to_owned());
    }
    info.join(", ")
}

/// Format an outdated cache count using file count when blobs can be reclaimed.
fn outdated_entry_count(files: usize, references: usize) -> String {
    if files > 0 {
        format!("{files} file{}", if files == 1 { "" } else { "s" })
    } else {
        format!(
            "{references} reference{}",
            if references == 1 { "" } else { "s" }
        )
    }
}

/// Remove quarantined search cache databases without failing completed cleanup work.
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
