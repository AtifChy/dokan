//! Search-only projection. No Manifest/InstallFields, validators or execution.
//! Raw JSON fields borrow the reusable input buffer; skipped recipe data is not
//! materialized. Invalid metadata shapes are ignored, not installation errors.

use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::SearchMatch;
use crate::{Error, MAX_MANIFEST_BYTES, repository::PackageLocation};

/// Shared buffer and actual-read budget for the whole search, including cache
/// reconciliation and uncached fallback across all selected buckets.
pub(super) struct Reader<'a> {
    buffer: Vec<u8>,
    bytes: &'a AtomicU64,
    limit: u64,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a AtomicU64, limit: u64) -> Self {
        Self {
            buffer: Vec::new(),
            bytes,
            limit,
        }
    }

    pub fn read(&mut self, path: &Path) -> Result<Fields, Error> {
        self.buffer.clear();
        let current = self.bytes.load(Ordering::Relaxed);
        let allowance = self
            .limit
            .saturating_sub(current)
            .saturating_add(1)
            .min(MAX_MANIFEST_BYTES + 1);
        let read =
            File::open(path).and_then(|file| file.take(allowance).read_to_end(&mut self.buffer));
        let previous = self
            .bytes
            .fetch_add(self.buffer.len() as u64, Ordering::Relaxed);
        if previous.saturating_add(self.buffer.len() as u64) > self.limit {
            return Err(super::limit("manifest bytes read", self.limit));
        }
        read.map_err(|source| Error::ReadManifest {
            path: path.to_owned(),
            source,
        })?;
        if self.buffer.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(Error::ManifestTooLarge {
                limit: MAX_MANIFEST_BYTES,
            });
        }
        Ok(serde_json::from_slice::<Metadata<'_>>(&self.buffer)?.fields())
    }
}

#[derive(Default, Deserialize)]
pub(super) struct Metadata<'a> {
    #[serde(default, borrow)]
    version: Option<&'a RawValue>,
    #[serde(default, borrow)]
    description: Option<&'a RawValue>,
    #[serde(default, borrow)]
    bin: Option<&'a RawValue>,
    #[serde(default, borrow)]
    architecture: Option<&'a RawValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Fields {
    pub version: String,
    pub description: Option<String>,
    pub binaries: Vec<Binary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Binary {
    Path(String),
    Alias(String),
}

impl Fields {
    pub fn matching_binaries(&self, regex: &Regex) -> Vec<String> {
        let mut result = Vec::new();

        for binary in &self.binaries {
            let (name, target) = match binary {
                Binary::Path(name) => (
                    name,
                    name.rsplit_once('.')
                        .map_or(name.as_str(), |(stem, _)| stem),
                ),
                Binary::Alias(name) => (name, name.as_str()),
            };

            if (regex.is_match(target)) && !result.contains(name) {
                result.push(name.clone());
            }
        }

        result
    }

    pub fn into_match(self, location: &PackageLocation, regex: &Regex) -> Option<SearchMatch> {
        let binaries = self.matching_binaries(regex);
        if regex.is_match(location.id.name())
            || regex.is_match(&location.id.to_string())
            || !binaries.is_empty()
        {
            Some(SearchMatch {
                id: location.id.clone(),
                version: self.version,
                description: self.description,
                path: location.path.clone(),
                binaries,
            })
        } else {
            None
        }
    }
}

fn text(raw: Option<&RawValue>) -> Option<String> {
    raw.and_then(|raw| serde_json::from_str(raw.get()).ok())
}

impl Metadata<'_> {
    pub(super) fn fields(&self) -> Fields {
        let mut names = Vec::new();
        self.collect_binaries(&mut names);
        Fields {
            version: text(self.version).unwrap_or_default(),
            description: text(self.description),
            binaries: names,
        }
    }

    fn collect_binaries(&self, result: &mut Vec<Binary>) {
        if let Some(bin) = self.bin {
            binaries(bin, result);
        }

        if let Some(raw) = self.architecture
            && let Ok(branches) = serde_json::from_str::<BTreeMap<String, &RawValue>>(raw.get())
        {
            for raw in branches.values() {
                if let Ok(branch) = serde_json::from_str::<BinaryFields<'_>>(raw.get())
                    && let Some(bin) = branch.bin
                {
                    binaries(bin, result);
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct BinaryFields<'a> {
    #[serde(default, borrow)]
    bin: Option<&'a RawValue>,
}

fn binaries(raw: &RawValue, result: &mut Vec<Binary>) {
    if raw.get().starts_with('"') {
        path_match(raw, result);
        return;
    }
    let Ok(entries) = serde_json::from_str::<Vec<&RawValue>>(raw.get()) else {
        return;
    };
    for entry in entries {
        if entry.get().starts_with('"') {
            path_match(entry, result);
        } else if let Ok(tuple) = serde_json::from_str::<Vec<&RawValue>>(entry.get()) {
            if let Some(path) = tuple.first() {
                path_match(path, result);
            }
            if let Some(alias) = text(tuple.get(1).copied())
                && !result.contains(&Binary::Alias(alias.clone()))
            {
                result.push(Binary::Alias(alias));
            }
        }
    }
}

fn path_match(raw: &RawValue, result: &mut Vec<Binary>) {
    if let Some(path) = text(Some(raw)) {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(&path);
        let binary = Binary::Path(name.to_string());
        if !result.contains(&binary) {
            result.push(binary);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_read_budget_is_shared_and_detects_growth_after_inventory() {
        let fixture = tempfile::tempdir().unwrap();
        let first = fixture.path().join("a.json");
        let second = fixture.path().join("b.json");
        let small = br#"{"version":"1"}"#;
        std::fs::write(&first, small).unwrap();
        std::fs::write(&second, small).unwrap();
        let declared =
            std::fs::metadata(&first).unwrap().len() + std::fs::metadata(&second).unwrap().len();
        let bytes = AtomicU64::new(0);
        let mut reader = Reader::new(&bytes, declared);
        assert_eq!(reader.read(&first).unwrap().version, "1");
        std::fs::write(&second, br#"{"version":"a larger file after discovery"}"#).unwrap();
        assert!(
            matches!(reader.read(&second), Err(Error::CatalogLimit { resource: "manifest bytes read", limit }) if limit == declared)
        );
    }

    #[test]
    fn failed_json_reads_still_consume_the_budget() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("invalid.json");
        std::fs::write(&path, b"invalid").unwrap();
        let bytes = AtomicU64::new(0);
        let mut reader = Reader::new(&bytes, 7);
        assert!(matches!(reader.read(&path), Err(Error::Json(_))));
        assert!(matches!(
            reader.read(&path),
            Err(Error::CatalogLimit { .. })
        ));
    }
}
