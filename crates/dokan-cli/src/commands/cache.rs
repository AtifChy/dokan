use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::{ArtifactCache, CacheEntry, PackageSpec, UnverifiedCacheEntry};

use crate::{
    cli::{CacheAction, CacheArgs},
    error::CliError,
    progress::{Outcome, Progress, ResultRow, cache_rm_detail, cache_rm_plain, size_text},
};

/// Manage checked and unverified downloads, pruning quarantined search indexes on `--all`.
pub(crate) fn cache(
    path: Option<PathBuf>,
    args: CacheArgs,
    progress: &Progress,
) -> Result<(), CliError> {
    let root = crate::root::path(path)?;
    let cache_root = root.join("cache");
    let present = match super::ordinary_root(&root, false)
        .and_then(|()| super::ordinary_root(&cache_root, false))
    {
        Ok(()) => true,
        Err(CliError::Io(error)) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };

    match args
        .action
        .unwrap_or(CacheAction::Show { apps: Vec::new() })
    {
        CacheAction::Show { apps } => {
            let apps = if super::select_all(&apps, false)? {
                Vec::new()
            } else {
                package_names(&apps)?
            };
            if !present {
                return show_entries(&[]);
            }
            let entries = ArtifactCache::show(&cache_root, &apps)?;
            show_entries(&entries)?;
            let unverified = ArtifactCache::show_unverified(&cache_root, &apps)?;
            show_unverified_entries(&unverified)
        }
        CacheAction::Rm { apps, all } => {
            let all = super::select_all(&apps, all)?;
            let apps = if all {
                Vec::new()
            } else {
                package_names(&apps)?
            };
            let selected = (!all).then_some(apps.as_slice());
            let (removed, unverified) = if present {
                (
                    ArtifactCache::remove_for_apps(&cache_root, selected, None)?,
                    ArtifactCache::remove_unverified_for_apps(&cache_root, selected)?,
                )
            } else {
                Default::default()
            };
            let (pruned, prune_error) = if all && present {
                match dokan_core::BucketStore::new(&root).prune_search_cache_quarantine(None, 0) {
                    Ok(count) => (count, None),
                    Err(error) => (0, Some(error)),
                }
            } else {
                (0, None)
            };
            let total_bytes = removed.bytes.saturating_add(unverified.bytes);
            let total_refs = removed.references + unverified.references;
            let nothing =
                removed.files == 0 && unverified.files == 0 && total_refs == 0 && pruned == 0;
            if progress.enabled() {
                let session = progress.session();
                if !nothing {
                    progress.heading("Clearing cache");
                    if all {
                        if removed.files > 0 || unverified.files > 0 || total_refs > 0 {
                            progress.summary_item(&cache_rm_detail(
                                removed.files,
                                unverified.files,
                                total_refs,
                                total_bytes,
                            ));
                        }
                        if pruned > 0 {
                            progress.summary_item(&format!(
                                "{pruned} quarantined search cache file{}",
                                if pruned == 1 { "" } else { "s" }
                            ));
                        }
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
                if let Some(error) = prune_error {
                    progress.error(&format!(
                        "warning: could not prune search cache quarantine: {error}"
                    ));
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
                if pruned > 0 {
                    writeln!(
                        io::stdout().lock(),
                        "Removed {pruned} quarantined search cache file{}",
                        if pruned == 1 { "" } else { "s" }
                    )?;
                }
                if let Some(error) = prune_error {
                    writeln!(
                        io::stderr().lock(),
                        "warning: could not prune search cache quarantine: {error}"
                    )?;
                }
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
        size_text(total)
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
            size_text(entry.bytes),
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

/// Group distinct cached blobs once per app and list versions on one row.
fn cache_rows(entries: &[CacheEntry]) -> Vec<[String; 3]> {
    let mut apps = BTreeMap::<String, (BTreeSet<String>, u64)>::new();
    let mut unattributed = 0u64;
    for entry in entries {
        if entry.references.is_empty() {
            unattributed = unattributed.saturating_add(entry.bytes);
            continue;
        }
        let mut seen_apps = BTreeSet::new();
        for reference in &entry.references {
            let entry_row = apps.entry(reference.app.clone()).or_default();
            entry_row.0.insert(reference.version.clone());
            if seen_apps.insert(reference.app.as_str()) {
                entry_row.1 = entry_row.1.saturating_add(entry.bytes);
            }
        }
    }
    let mut rows = Vec::with_capacity(apps.len() + usize::from(unattributed > 0));
    if unattributed > 0 {
        rows.push([
            "(unattributed)".to_owned(),
            "—".to_owned(),
            size_text(unattributed),
        ]);
    }
    for (name, (version_set, bytes)) in apps {
        let mut comparable = Vec::new();
        let mut opaque = Vec::new();
        for version in version_set {
            if dokan_core::compare_versions(&version, &version).is_ok() {
                comparable.push(version);
            } else {
                opaque.push(version);
            }
        }
        comparable.sort_by(|a, b| {
            dokan_core::compare_versions(b, a)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(b))
        });
        let versions = comparable
            .into_iter()
            .chain(opaque)
            .rev()
            .map(|version| version.escape_debug().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        rows.push([name, versions, size_text(bytes)]);
    }
    rows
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
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1024), "1.00 KiB");
        assert_eq!(size_text(1536), "1.50 KiB");
        assert_eq!(size_text(1 << 40), "1.00 TiB");
    }

    /// Multiple versions for the same app collapse into one row without double-counting shared blobs.
    #[test]
    fn rows_merge_multiple_versions_per_app_in_order() {
        let entries = [
            CacheEntry {
                key: "sha256-shared".to_owned(),
                bytes: 1024,
                references: vec![
                    CacheReference {
                        app: "app".to_owned(),
                        version: "1.2.1".to_owned(),
                        filename: "app.zip".to_owned(),
                    },
                    CacheReference {
                        app: "app".to_owned(),
                        version: "1.2".to_owned(),
                        filename: "app.zip".to_owned(),
                    },
                ],
            },
            CacheEntry {
                key: "sha256-newer".to_owned(),
                bytes: 512,
                references: vec![CacheReference {
                    app: "app".to_owned(),
                    version: "1.10".to_owned(),
                    filename: "app-1.10.zip".to_owned(),
                }],
            },
        ];

        assert_eq!(
            cache_rows(&entries),
            [[
                "app".to_owned(),
                "1.10, 1.2.1, 1.2".to_owned(),
                "1.50 KiB".to_owned(),
            ]]
        );
    }
}
