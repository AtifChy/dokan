//! Private bucket staging and recovery, always used under the bucket writer lease.

use std::{fs, io, path::Path};

use super::{BucketError, io_error, storage};
use crate::layout::{BUCKETS_DIR, TEMP_DIR};
pub(super) const ADD_PREFIX: &str = "add-";
pub(super) const REGISTRY_PREFIX: &str = "registry-";
pub(super) const REGISTRY_SUFFIX: &str = ".tmp";
pub(super) const RANDOM_LENGTH: usize = 16;
const MAX_WORKSPACES: usize = 1024;
const MAX_CLEANUP_ENTRIES: usize = 1_100_000;
const MAX_CLEANUP_DEPTH: usize = 64;

/// Create same-filesystem staging and remove abandoned work while holding the writer lease.
pub(super) fn recover(root: &Path) -> Result<bool, BucketError> {
    let parent = root.join(TEMP_DIR);
    storage::ensure_directory(&parent)?;
    let parent = parent.join(BUCKETS_DIR);
    storage::ensure_directory(&parent)?;
    let parent = parent
        .canonicalize()
        .map_err(|e| io_error("resolve bucket temporary directory", &parent, e))?;
    let mut budget = MAX_CLEANUP_ENTRIES;
    let mut recovered = false;
    let mut pending_candidates = None;
    for (index, entry) in fs::read_dir(&parent)
        .map_err(|e| io_error("read bucket temporary directory", &parent, e))?
        .enumerate()
    {
        if index >= MAX_WORKSPACES {
            return Err(BucketError::GitLimit {
                resource: "temporary workspaces",
                limit: MAX_WORKSPACES as u64,
            });
        }
        let entry = entry.map_err(|e| io_error("read bucket temporary entry", &parent, e))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let directory = owned_name(name, ADD_PREFIX, "");
        if directory {
            let pending = match &mut pending_candidates {
                Some(set) => set,
                None => pending_candidates.insert(super::transaction::pending_candidates(root)?),
            };
            if pending.contains(name) {
                continue;
            }
        }
        if !directory && !owned_name(name, REGISTRY_PREFIX, REGISTRY_SUFFIX) {
            continue;
        }
        let path = entry.path();
        let metadata = storage::metadata(&path)?.ok_or_else(|| {
            io_error(
                "inspect bucket temporary entry",
                &path,
                io::ErrorKind::NotFound.into(),
            )
        })?;
        if directory {
            storage::directory(&path)?;
            check_tree(&parent, &path, &mut budget)?;
            fs::remove_dir_all(&path)
                .map_err(|e| io_error("remove abandoned bucket clone", &path, e))?;
        } else if metadata.is_file() {
            fs::remove_file(&path)
                .map_err(|e| io_error("remove abandoned bucket registry temporary", &path, e))?;
        } else {
            return Err(BucketError::UnsafePath {
                path,
                expected: "file",
            });
        }
        tracing::info!("Removed abandoned bucket temporary work");
        recovered = true;
    }
    Ok(recovered)
}

/// Recognize only the exact names generated for owned bucket work.
pub(super) fn owned_name(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(suffix))
        .is_some_and(|random| {
            random.len() == RANDOM_LENGTH && random.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// Validate containment and reject links before recursively deleting a clone workspace.
fn check_tree(parent: &Path, path: &Path, budget: &mut usize) -> Result<(), BucketError> {
    let resolved = path
        .canonicalize()
        .map_err(|e| io_error("resolve abandoned bucket clone", path, e))?;
    if resolved.parent() != Some(parent) {
        return Err(BucketError::UnsafePath {
            path: resolved,
            expected: "directory inside bucket temporary storage",
        });
    }
    let mut pending = vec![(resolved, 0usize)];
    while let Some((directory, depth)) = pending.pop() {
        for entry in fs::read_dir(&directory)
            .map_err(|e| io_error("read abandoned bucket clone", &directory, e))?
        {
            let entry =
                entry.map_err(|e| io_error("read abandoned bucket entry", &directory, e))?;
            let path = entry.path();
            if *budget == 0 {
                return Err(BucketError::GitLimit {
                    resource: "temporary cleanup entries",
                    limit: MAX_CLEANUP_ENTRIES as u64,
                });
            }
            *budget -= 1;
            let metadata = storage::metadata(&path)?.ok_or_else(|| {
                io_error(
                    "inspect abandoned bucket entry",
                    &path,
                    io::ErrorKind::NotFound.into(),
                )
            })?;
            if metadata.is_dir() {
                if depth >= MAX_CLEANUP_DEPTH {
                    return Err(BucketError::GitLimit {
                        resource: "temporary cleanup depth",
                        limit: MAX_CLEANUP_DEPTH as u64,
                    });
                }
                pending.push((path, depth + 1));
            } else if !metadata.is_file() {
                return Err(BucketError::UnsafePath {
                    path,
                    expected: "ordinary file or directory",
                });
            }
        }
    }
    Ok(())
}
