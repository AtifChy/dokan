mod metadata;
mod persistent;

use std::{collections::BTreeMap, fs, path::PathBuf};

pub(crate) use persistent::count_search_quarantine;
pub use persistent::{
    CachedSearch, CatalogCacheStats, QuarantineSummary, SearchCacheError, SearchCacheEvent,
    SearchCacheMaintenance, SearchCacheObserver,
};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::{
    Error, LocalBucket, LocalRepository, PackageId, package::valid_component,
    repository::PackageLocation,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLimits {
    pub max_entries: usize,
    pub max_manifests: usize,
    pub max_depth: usize,
    pub max_manifest_bytes: u64,
}

impl Default for CatalogLimits {
    fn default() -> Self {
        Self {
            max_entries: 100_000,
            max_manifests: 50_000,
            max_depth: 16,
            max_manifest_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SearchMatch {
    pub id: PackageId,
    pub version: String,
    pub description: Option<String>,
    pub path: PathBuf,
    pub binaries: Vec<String>,
}

#[derive(Debug)]
pub struct SearchReport {
    pub matches: Vec<SearchMatch>,
    /// Unreadable/invalid JSON remains visible. Installation-schema errors are
    /// deliberately outside search and do not prevent metadata discovery.
    pub errors: Vec<Error>,
}

#[derive(Default)]
struct Budget {
    entries: usize,
    manifests: usize,
    bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    bytes: u64,
    modified: Option<u128>,
    created: Option<u128>,
}
struct Located {
    location: PackageLocation,
    stamp: Stamp,
}
fn stamp(meta: &fs::Metadata) -> Stamp {
    let nanos = |time: Result<std::time::SystemTime, std::io::Error>| {
        time.ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|value| value.as_nanos())
    };
    Stamp {
        bytes: meta.len(),
        modified: nanos(meta.modified()),
        created: nanos(meta.created()),
    }
}

fn limit(resource: &'static str, maximum: u64) -> Error {
    Error::CatalogLimit {
        resource,
        limit: maximum,
    }
}

/// Discover ordinary bucket manifests sorted by normalized package name.
fn scan(
    bucket: &LocalBucket,
    limits: CatalogLimits,
    budget: &mut Budget,
    canonical_paths: bool,
) -> Result<Vec<Located>, Error> {
    if !bucket.available {
        return Err(Error::BucketUnavailable {
            name: bucket.name.clone(),
        });
    }
    let mut pending = vec![(bucket.directory.clone(), 0)];
    let mut candidates: BTreeMap<String, Vec<(PathBuf, Stamp)>> = BTreeMap::new();
    while let Some((directory, depth)) = pending.pop() {
        let entries = fs::read_dir(&directory).map_err(|source| Error::ReadBucket {
            path: directory.clone(),
            source,
        })?;
        for entry in entries {
            budget.entries += 1;
            if budget.entries > limits.max_entries {
                return Err(limit("entries", limits.max_entries as u64));
            }
            let entry = entry.map_err(|source| Error::ReadBucket {
                path: directory.clone(),
                source,
            })?;
            let filename = entry.file_name();
            // Git internals and other hidden metadata are never recipe directories.
            if filename.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            // Does not follow links. On Windows metadata is already available
            // from directory enumeration, avoiding a separate filesystem call.
            let meta = entry.metadata().map_err(|source| Error::ReadBucket {
                path: path.clone(),
                source,
            })?;
            if crate::fs_checks::is_link(&meta) {
                return Err(Error::BucketEntryLink { path });
            }
            if meta.is_dir() {
                if depth >= limits.max_depth {
                    return Err(limit("depth", limits.max_depth as u64));
                }
                pending.push((path, depth + 1));
                continue;
            }
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            if !meta.is_file() {
                return Err(Error::ManifestNotFile { path });
            }
            let Some(name) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| valid_component(s))
            else {
                continue;
            };
            budget.manifests += 1;
            budget.bytes = budget.bytes.saturating_add(meta.len());
            if budget.manifests > limits.max_manifests {
                return Err(limit("manifests", limits.max_manifests as u64));
            }
            if budget.bytes > limits.max_manifest_bytes {
                return Err(limit("manifest bytes", limits.max_manifest_bytes));
            }
            candidates
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push((path, stamp(&meta)));
        }
    }
    let mut result = Vec::new();
    for (name, mut paths) in candidates {
        let selected = if paths.len() == 1 {
            paths.pop().expect("single candidate")
        } else {
            paths.sort_by(|a, b| a.0.cmp(&b.0));
            // Flat manifests win over nested recipes with the same identity.
            let flat: Vec<_> = paths
                .iter()
                .filter(|p| p.0.parent() == Some(bucket.directory.as_path()))
                .collect();
            if flat.len() == 1 {
                (*flat[0]).clone()
            } else {
                return Err(Error::AmbiguousManifest {
                    package: format!("{}/{name}", bucket.name),
                    first: paths[0].0.clone(),
                    second: paths[1].0.clone(),
                });
            }
        };
        let (selected, stamp) = selected;
        let path = if canonical_paths {
            selected
                .canonicalize()
                .map_err(|source| Error::ReadBucket {
                    path: selected,
                    source,
                })?
        } else {
            selected
        };
        // Search paths are built below a canonical bucket from ordinary entries
        // whose ancestors were checked during traversal. No per-file resolve is
        // needed. As elsewhere, hostile concurrent ancestor swaps are excluded.
        if !path.starts_with(&bucket.directory) {
            return Err(Error::ManifestOutsideBucket { path });
        }
        result.push(Located {
            stamp,
            location: PackageLocation {
                id: PackageId {
                    bucket: bucket.name.clone(),
                    name,
                },
                path,
            },
        });
    }
    Ok(result)
}

pub(crate) fn bucket_catalog(
    bucket: &LocalBucket,
    limits: CatalogLimits,
) -> Result<Vec<PackageLocation>, Error> {
    Ok(scan(bucket, limits, &mut Budget::default(), true)?
        .into_iter()
        .map(|item| item.location)
        .collect())
}

impl LocalRepository {
    /// Count discovered manifests per bucket without opening or parsing their contents.
    pub fn manifest_counts(&self, limits: CatalogLimits) -> Result<Vec<(String, usize)>, Error> {
        let mut budget = Budget::default();
        self.buckets
            .iter()
            .map(|bucket| {
                let count = scan(bucket, limits, &mut budget, false)?.len();
                Ok((bucket.name.clone(), count))
            })
            .collect()
    }

    /// List discovered package identities without opening or parsing manifest contents.
    pub fn package_ids(&self, limits: CatalogLimits) -> Result<Vec<PackageId>, Error> {
        let mut budget = Budget::default();
        let mut packages = Vec::new();
        for bucket in &self.buckets {
            for item in scan(bucket, limits, &mut budget, false)? {
                packages.push(item.location.id);
            }
        }
        Ok(packages)
    }

    /// Case-insensitive Rust regex over qualified names and binary
    /// basenames/aliases in generic and architecture-specific fields. No network,
    /// process execution, full manifest loading or installation validation.
    /// Only metadata is decoded. Unrelated recipe data is skipped.
    pub fn search(
        &self,
        query: Option<&str>,
        limits: CatalogLimits,
    ) -> Result<SearchReport, Error> {
        let regex = compile_query(query)?;
        let mut report = SearchReport {
            matches: Vec::new(),
            errors: Vec::new(),
        };
        let mut budget = Budget::default();
        let mut reader = metadata::Reader::new(limits.max_manifest_bytes);
        for bucket in &self.buckets {
            for item in scan(bucket, limits, &mut budget, false)? {
                let location = item.location;
                let package = location.id.to_string();
                match search_location(location, &regex, &mut reader) {
                    Ok(Some(found)) => report.matches.push(found),
                    Ok(None) => (),
                    Err(error @ Error::CatalogLimit { .. }) => return Err(error),
                    Err(error) => report.errors.push(Error::PackageManifest {
                        package,
                        source: Box::new(error),
                    }),
                }
            }
        }
        if query.is_some() {
            sort_matches(&mut report.matches, &regex);
        }
        Ok(report)
    }
}

/// Rank exact names, other names, qualified names, then binary matches.
/// Stable sorting preserves bucket and package scan order within each tier.
pub(super) fn sort_matches(matches: &mut [SearchMatch], regex: &Regex) {
    matches.sort_by_key(|item| {
        let name = item.id.name();
        if regex
            .find(name)
            .is_some_and(|matched| matched.start() == 0 && matched.end() == name.len())
        {
            0
        } else if regex.is_match(name) {
            1
        } else if regex.is_match(&item.id.to_string()) {
            2
        } else {
            3
        }
    });
}

/// Compile a bounded, case-insensitive expression for catalog or installed package queries.
pub fn compile_query(query: Option<&str>) -> Result<Regex, Error> {
    let pattern = query.unwrap_or("");
    if pattern.len() > 4096 {
        return Err(limit("query bytes", 4096));
    }
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(1024 * 1024)
        .nest_limit(128)
        .build()
        .map_err(Error::SearchPattern)
}

fn search_location(
    location: PackageLocation,
    regex: &Regex,
    reader: &mut metadata::Reader,
) -> Result<Option<SearchMatch>, Error> {
    Ok(reader.read(&location.path)?.into_match(&location, regex))
}
