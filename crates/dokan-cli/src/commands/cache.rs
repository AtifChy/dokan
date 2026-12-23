use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{ArtifactCache, CacheEntry, PackageSpec, UnverifiedCacheEntry};

use crate::{
    cli::{CacheAction, CacheArgs},
    error::CliError,
    progress::{Outcome, Progress, ResultRow, cache_rm_detail, cache_rm_plain},
};

/// Manage checked and unverified downloads without touching search indexes.
pub(crate) fn cache(
    path: Option<PathBuf>,
    args: CacheArgs,
    progress: &Progress,
) -> Result<(), CliError> {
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
            show_entries(&entries)?;
            let unverified = ArtifactCache::show_unverified(&cache_root, &apps)?;
            show_unverified_entries(&unverified)
        }
        CacheAction::Rm { apps, all } => {
            let apps = package_names(&apps)?;
            let removed = ArtifactCache::remove_for_apps(
                &cache_root,
                if all { None } else { Some(&apps) },
                None,
            )?;
            let unverified = ArtifactCache::remove_unverified_for_apps(
                &cache_root,
                if all { None } else { Some(&apps) },
            )?;
            let total_bytes = removed.bytes.saturating_add(unverified.bytes);
            let total_refs = removed.references + unverified.references;
            let nothing = removed.files == 0 && unverified.files == 0 && total_refs == 0;
            if progress.enabled() {
                let session = progress.session();
                if !nothing {
                    progress.heading("Clearing cache");
                    if all {
                        progress.summary_item(&cache_rm_detail(
                            removed.files,
                            unverified.files,
                            total_refs,
                            total_bytes,
                        ));
                    } else {
                        let names: BTreeSet<&str> = removed
                            .per_app
                            .keys()
                            .chain(unverified.per_app.keys())
                            .map(String::as_str)
                            .collect();
                        let owned: Vec<(&str, String, Option<u64>)> = names
                            .into_iter()
                            .map(|name| {
                                let checked =
                                    removed.per_app.get(name).copied().unwrap_or_default();
                                let unv = unverified.per_app.get(name).copied().unwrap_or_default();
                                let mut parts = Vec::new();
                                if checked.files > 0 {
                                    parts.push(format!(
                                        "{} file{}",
                                        checked.files,
                                        if checked.files == 1 { "" } else { "s" }
                                    ));
                                } else if checked.references > 0 {
                                    parts.push(format!(
                                        "{} reference{}",
                                        checked.references,
                                        if checked.references == 1 { "" } else { "s" }
                                    ));
                                }
                                let unv_count = unv.files.max(unv.references);
                                if unv_count > 0 {
                                    parts.push(format!("{unv_count} unverified"));
                                }
                                let bytes = checked.bytes.saturating_add(unv.bytes);
                                (name, parts.join(", "), (bytes > 0).then_some(bytes))
                            })
                            .collect();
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
                }
                session.finish_with(Outcome::CacheRm {
                    all,
                    checked_files: removed.files,
                    unverified_files: unverified.files,
                    references: total_refs,
                    bytes: total_bytes,
                });
                progress.take_output_error().map_or(Ok(()), Err)?;
            } else {
                writeln!(
                    io::stdout().lock(),
                    "{}",
                    cache_rm_plain(
                        all,
                        removed.files,
                        unverified.files,
                        total_refs,
                        total_bytes
                    )
                )?;
            }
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
    crate::table::write_rows(
        &mut output,
        ["Name", "Version", "Size"],
        cache_rows(entries),
        crate::table::stdout_output(),
    )?;
    let total = entries
        .iter()
        .fold(0u64, |total, entry| total.saturating_add(entry.bytes));
    writeln!(
        output,
        "Total: {} cached file{}, {}",
        entries.len(),
        if entries.len() == 1 { "" } else { "s" },
        human_size(total)
    )?;
    Ok(())
}

fn show_unverified_entries(entries: &[UnverifiedCacheEntry]) -> Result<(), CliError> {
    if entries.is_empty() {
        return Ok(());
    }
    let rows = entries.iter().map(|entry| {
        [
            entry.app.clone(),
            entry.version.escape_debug().to_string(),
            entry.filename.clone(),
            human_size(entry.bytes),
            format!("{:?}", entry.reason),
        ]
    });
    let mut output = io::stdout().lock();
    writeln!(output, "Unverified downloads:")?;
    crate::table::write_rows(
        &mut output,
        ["Name", "Version", "File", "Size", "Verification"],
        rows,
        crate::table::stdout_output(),
    )
    .map_err(CliError::from)
}

/// Group each distinct cached blob once per app/version and keep unowned blobs visible.
fn cache_rows(entries: &[CacheEntry]) -> Vec<[String; 3]> {
    let mut sizes = BTreeMap::<(String, String), u64>::new();
    for entry in entries {
        if entry.references.is_empty() {
            let total = sizes
                .entry(("(unattributed)".to_owned(), "—".to_owned()))
                .or_default();
            *total = total.saturating_add(entry.bytes);
            continue;
        }
        let references: BTreeSet<_> = entry
            .references
            .iter()
            .map(|reference| (reference.app.clone(), reference.version.clone()))
            .collect();
        for reference in references {
            let total = sizes.entry(reference).or_default();
            *total = total.saturating_add(entry.bytes);
        }
    }
    sizes
        .into_iter()
        .map(|((name, version), bytes)| {
            [name, version.escape_debug().to_string(), human_size(bytes)]
        })
        .collect()
}

/// Format byte counts using binary units, matching the progress display.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes == 0 {
        return "0 B".to_owned();
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use dokan_core::CacheReference;

    use super::*;

    /// Shared blobs count once per app/version row and once in the global file total.
    #[test]
    fn rows_group_cached_sizes_without_double_counting_shared_references() {
        let entries = [
            CacheEntry {
                key: "sha256-one".to_owned(),
                bytes: 1024,
                references: vec![
                    CacheReference {
                        app: "app".to_owned(),
                        version: "1".to_owned(),
                        filename: "one.zip".to_owned(),
                    },
                    CacheReference {
                        app: "app".to_owned(),
                        version: "1".to_owned(),
                        filename: "alias.zip".to_owned(),
                    },
                    CacheReference {
                        app: "other".to_owned(),
                        version: "2".to_owned(),
                        filename: "one.zip".to_owned(),
                    },
                ],
            },
            CacheEntry {
                key: "sha256-two".to_owned(),
                bytes: 512,
                references: vec![CacheReference {
                    app: "app".to_owned(),
                    version: "1".to_owned(),
                    filename: "two.zip".to_owned(),
                }],
            },
            CacheEntry {
                key: "sha256-three".to_owned(),
                bytes: 7,
                references: Vec::new(),
            },
        ];

        assert_eq!(
            cache_rows(&entries),
            [
                [
                    "(unattributed)".to_owned(),
                    "—".to_owned(),
                    "7 B".to_owned()
                ],
                ["app".to_owned(), "1".to_owned(), "1.50 KiB".to_owned()],
                ["other".to_owned(), "2".to_owned(), "1.00 KiB".to_owned()],
            ]
        );
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1536), "1.50 KiB");
    }
}
