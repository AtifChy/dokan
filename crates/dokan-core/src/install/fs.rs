//! Filesystem boundary for a private dokan root. Reject existing reparse points.
//! A hostile process concurrently swapping ancestors is outside this contract.
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::StateError;

const METADATA_PREFIX: &str = "metadata-";
const METADATA_SUFFIX: &str = ".tmp";
const METADATA_RANDOM_LENGTH: usize = 16;
const MAX_TEMP_ENTRIES: usize = 1024;
// Extra nodes above staged payload for metadata, 128 command pairs, wrappers and hooks.
pub(super) const TREE_OVERHEAD_NODES: usize = 2_048;
const TREE_NODE_LIMIT: usize = crate::staging::DEFAULT_MAX_OUTPUT_NODES + TREE_OVERHEAD_NODES;
const REMOVE_NODE_LIMIT: usize = 1_100_000;
const TREE_DEPTH_LIMIT: usize = 64;

pub(super) fn error(operation: &'static str, path: &Path, source: io::Error) -> StateError {
    StateError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}
pub(super) fn invalid(path: &Path, reason: &'static str) -> StateError {
    StateError::Invalid {
        path: path.to_owned(),
        reason,
    }
}
pub(super) fn metadata(path: &Path) -> Result<Option<Metadata>, StateError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(error("inspect", path, source)),
    };
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let link = meta.file_type().is_symlink();
    if link {
        return Err(invalid(path, "links/reparse points are not allowed"));
    }
    Ok(Some(meta))
}
pub(super) fn directory(path: &Path) -> Result<(), StateError> {
    if !metadata(path)?.is_some_and(|m| m.is_dir()) {
        return Err(invalid(path, "expected an ordinary directory"));
    }
    Ok(())
}
pub(super) fn ensure_directory(path: &Path) -> Result<(), StateError> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => directory(path),
        Err(source) => Err(error("create directory", path, source)),
    }
}

/// Create an ordinary directory beneath an explicitly supplied package-owned root.
pub(super) fn ensure_scoped_directory(
    path: &Path,
    roots: &[(PathBuf, PathBuf)],
) -> Result<PathBuf, StateError> {
    const MAX_PATH_UNITS: usize = 32_767;
    if !path.is_absolute()
        || path.as_os_str().len() > MAX_PATH_UNITS
        || path.components().count() > 128
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(invalid(path, "directory path is invalid"));
    }

    let relative = roots
        .iter()
        .filter_map(|(logical, physical)| {
            path_relative(logical, path).map(|relative| (physical, relative))
        })
        .max_by_key(|(logical, _)| logical.components().count())
        .map(|(physical, relative)| physical.join(relative))
        .ok_or_else(|| {
            invalid(
                path,
                "directory is outside the package payload and persist roots",
            )
        })?;
    if !relative.is_absolute()
        || relative.as_os_str().len() > MAX_PATH_UNITS
        || relative.components().count() > 128
    {
        return Err(invalid(path, "directory path exceeds limits"));
    }

    let mut missing = Vec::new();
    let mut ancestor = relative.as_path();
    while metadata(ancestor)?.is_none() {
        missing.push(ancestor.to_owned());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| invalid(path, "directory has no existing parent"))?;
    }
    directory(ancestor)?;
    for entry in missing.iter().rev() {
        ensure_directory(entry)?;
    }

    // Check every component after creation so an existing reparse point cannot be traversed.
    let mut checked = PathBuf::new();
    for component in relative.components() {
        checked.push(component.as_os_str());
        if checked.is_absolute() {
            directory(&checked)?;
        }
    }
    Ok(relative)
}

/// Resolve an existing ordinary file beneath a logical package-owned root.
pub(super) fn scoped_file_path(path: &Path, root: &Path) -> Result<PathBuf, StateError> {
    const MAX_PATH_UNITS: usize = 32_767;
    if path.as_os_str().len() > MAX_PATH_UNITS
        || path.components().count() > 128
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(invalid(path, "archive path is invalid"));
    }
    let relative = path_relative(root, path)
        .ok_or_else(|| invalid(path, "archive is outside the package payload"))?;
    if relative.as_os_str().is_empty() {
        return Err(invalid(
            path,
            "archive must be a file beneath the package payload",
        ));
    }
    directory(root)?;
    let components: Vec<_> = relative.components().collect();
    let mut resolved = root.to_owned();
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(name) = component else {
            return Err(invalid(path, "archive path is invalid"));
        };
        validate_archive_component(name, path)?;
        resolved.push(component.as_os_str());
        let metadata =
            metadata(&resolved)?.ok_or_else(|| invalid(path, "archive path does not exist"))?;
        if index + 1 == components.len() {
            if !metadata.is_file() {
                return Err(invalid(path, "archive must be an ordinary file"));
            }
        } else if !metadata.is_dir() {
            return Err(invalid(
                path,
                "archive parent must be an ordinary directory",
            ));
        }
    }
    if resolved.as_os_str().len() > MAX_PATH_UNITS {
        return Err(invalid(path, "archive path exceeds limits"));
    }
    Ok(resolved)
}

/// Merge already-validated staged entries without replacing existing files or following links.
pub(super) fn merge_staged_directory(
    staged: &Path,
    destination: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), MergeError> {
    directory(staged)?;
    let mut nodes = 0;
    preflight_merge_entries(staged, destination, cancel, &mut nodes, None, None, 0)?;
    if cancel.is_cancelled() {
        return Err(MergeError::Cancelled);
    }
    ensure_archive_directory(destination, cancel)?;
    merge_staged_entries(staged, destination, cancel)
}

/// Flatten one payload directory into another after validating the whole merge.
pub(super) fn move_payload_directory(
    source: &Path,
    destination: &Path,
    payload: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), MergeError> {
    directory(source)?;
    let payload_identity = canonical_directory(payload)?;
    let source_identity = canonical_directory(source)?;
    let destination_identity = canonical_destination(destination)?;
    if path_relative(&payload_identity, &source_identity).is_none()
        || path_relative(&payload_identity, &destination_identity).is_none()
    {
        return Err(invalid(
            source,
            "directory move paths must stay in the provisional payload",
        )
        .into());
    }
    if path_relative(&payload_identity, &source_identity)
        .is_some_and(|relative| relative.as_os_str().is_empty())
    {
        return Err(invalid(source, "payload root cannot be moved").into());
    }
    let destination_under_source = path_relative(&source_identity, &destination_identity);
    if destination_under_source.is_some() {
        return Err(invalid(source, "directory move paths overlap or alias").into());
    }
    // The sole accepted overlap is flattening a child into one of its ancestors.
    let mut nodes = 0usize;
    preflight_merge_entries(
        source,
        destination,
        cancel,
        &mut nodes,
        Some(&source_identity),
        Some(TREE_NODE_LIMIT),
        destination.components().count(),
    )?;
    if cancel.is_cancelled() {
        return Err(MergeError::Cancelled);
    }
    ensure_archive_directory(destination, cancel)?;
    merge_staged_entries(source, destination, cancel)?;
    if cancel.is_cancelled() {
        return Err(MergeError::Cancelled);
    }
    fs::remove_dir_all(source)
        .map_err(|source_error| error("remove moved payload directory", source, source_error))?;
    Ok(())
}

/// Resolve an ordinary directory to its filesystem spelling for overlap checks.
fn canonical_directory(path: &Path) -> Result<PathBuf, StateError> {
    directory(path)?;
    let resolved =
        fs::canonicalize(path).map_err(|source| error("resolve directory", path, source))?;
    if resolved.as_os_str().len() > 32_767 || resolved.components().count() > 128 {
        return Err(invalid(path, "directory path exceeds limits"));
    }
    Ok(resolved)
}

/// Resolve the existing portion of a destination while retaining missing components.
fn canonical_destination(path: &Path) -> Result<PathBuf, StateError> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    while metadata(ancestor)?.is_none() {
        suffix.push(
            ancestor
                .file_name()
                .ok_or_else(|| invalid(path, "destination has no existing ancestor"))?
                .to_owned(),
        );
        ancestor = ancestor
            .parent()
            .ok_or_else(|| invalid(path, "destination has no existing ancestor"))?;
    }
    directory(ancestor)?;
    let mut resolved = fs::canonicalize(ancestor)
        .map_err(|source| error("resolve destination", ancestor, source))?;
    for name in suffix.iter().rev() {
        resolved.push(name);
    }
    if resolved.as_os_str().len() > 32_767 || resolved.components().count() > 128 {
        return Err(invalid(path, "destination exceeds path limits"));
    }
    Ok(resolved)
}

/// Check collisions and the optional move exclusions before copying any entries.
fn preflight_merge_entries(
    staged: &Path,
    destination: &Path,
    cancel: &tokio_util::sync::CancellationToken,
    nodes: &mut usize,
    forbidden: Option<&Path>,
    node_limit: Option<usize>,
    depth: usize,
) -> Result<(), MergeError> {
    for entry in fs::read_dir(staged)
        .map_err(|source_error| error("read staged directory", staged, source_error))?
    {
        if cancel.is_cancelled() {
            return Err(MergeError::Cancelled);
        }
        *nodes += 1;
        if node_limit.is_some_and(|limit| *nodes > limit) {
            return Err(invalid(staged, "directory move exceeds traversal limits").into());
        }
        let entry =
            entry.map_err(|source_error| error("read staged entry", staged, source_error))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if to.as_os_str().len() > 32_767 || depth + 1 > 128 {
            return Err(invalid(&to, "merge destination exceeds path limits").into());
        }
        let target_meta = metadata(&to)?;
        if let Some(forbidden) = forbidden {
            let resolved = match target_meta.as_ref() {
                Some(meta) if meta.is_dir() => Some(
                    fs::canonicalize(&to)
                        .map_err(|source| error("resolve merge destination", &to, source))?,
                ),
                _ => None,
            };
            if resolved
                .as_deref()
                .is_some_and(|resolved| path_relative(forbidden, resolved).is_some())
                || path_relative(forbidden, &to).is_some()
            {
                return Err(invalid(&to, "directory move would overlap its source").into());
            }
        }
        validate_archive_component(&entry.file_name(), &from)?;
        let from_meta =
            metadata(&from)?.ok_or_else(|| invalid(&from, "staged entry disappeared"))?;
        match (from_meta.is_dir(), target_meta) {
            (true, Some(meta)) if meta.is_dir() => {
                preflight_merge_entries(
                    &from,
                    &to,
                    cancel,
                    nodes,
                    forbidden,
                    node_limit,
                    depth + 1,
                )?;
            }
            (true, None) => preflight_merge_entries(
                &from,
                &to,
                cancel,
                nodes,
                forbidden,
                node_limit,
                depth + 1,
            )?,
            (true, Some(_)) | (false, Some(_)) => {
                return Err(invalid(&to, "staged output conflicts with an existing entry").into());
            }
            (false, None) if from_meta.is_file() => {}
            _ => {
                return Err(
                    invalid(&from, "staged entry is not an ordinary file or directory").into(),
                );
            }
        }
    }
    Ok(())
}

/// Reject names that Win32 aliases, normalizes, or cannot create reliably.
fn validate_archive_component(component: &std::ffi::OsStr, path: &Path) -> Result<(), StateError> {
    let Some(name) = component.to_str() else {
        return Err(invalid(
            path,
            "archive path contains an invalid Windows name",
        ));
    };
    if let Some(reason) = crate::staging::windows_component_error(name) {
        return Err(invalid(path, reason));
    }
    Ok(())
}

/// Resolve a hook destination beneath the physical payload without creating it.
pub(super) fn archive_destination(path: &Path, payload: &Path) -> Result<PathBuf, StateError> {
    if !path.is_absolute()
        || !payload.is_absolute()
        || path.as_os_str().len() > 32_767
        || path.components().count() > 128
    {
        return Err(invalid(path, "archive destination is invalid"));
    }
    let relative = path_relative(payload, path)
        .ok_or_else(|| invalid(path, "archive destination is outside the package payload"))?;
    let mut checked = payload.to_owned();
    directory(&checked)?;
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(invalid(path, "archive destination is invalid"));
        };
        validate_archive_component(name, path)?;
        checked.push(name);
        match metadata(&checked)? {
            Some(meta) if meta.is_dir() => {}
            Some(_) => {
                return Err(invalid(
                    &checked,
                    "archive destination ancestor is not a directory",
                ));
            }
            None => {}
        }
    }
    Ok(payload.join(relative))
}

/// Create the destination only after output preflight, checking ancestors top-down.
fn ensure_archive_directory(
    path: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), MergeError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if !current.is_absolute() {
            continue;
        }
        match metadata(&current)? {
            Some(meta) if meta.is_dir() => {}
            Some(_) => {
                return Err(MergeError::State(invalid(
                    &current,
                    "expected an ordinary directory",
                )));
            }
            None => {
                if cancel.is_cancelled() {
                    return Err(MergeError::Cancelled);
                }
                ensure_directory(&current)?;
            }
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub(super) enum MergeError {
    #[error("archive extraction was cancelled")]
    Cancelled,
    #[error(transparent)]
    State(#[from] StateError),
}

/// Copy staged descendants into existing package directories without replacing files.
fn merge_staged_entries(
    staged: &Path,
    destination: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), MergeError> {
    for entry in
        fs::read_dir(staged).map_err(|source| error("read staged directory", staged, source))?
    {
        if cancel.is_cancelled() {
            return Err(MergeError::Cancelled);
        }
        let entry = entry.map_err(|source| error("read staged entry", staged, source))?;
        let source = entry.path();
        let target = destination.join(entry.file_name());
        let metadata =
            metadata(&source)?.ok_or_else(|| invalid(&source, "staged entry disappeared"))?;
        if target.as_os_str().len() > 32_767 {
            return Err(MergeError::State(invalid(
                &target,
                "archive destination exceeds path limits",
            )));
        }
        if metadata.is_dir() {
            ensure_directory(&target)?;
            merge_staged_entries(&source, &target, cancel)?;
        } else if metadata.is_file() {
            let mut input = File::open(&source)
                .map_err(|source_error| error("open staged file", &source, source_error))?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|source_error| error("create extracted file", &target, source_error))?;
            let mut buffer = [0; 64 * 1024];
            loop {
                if cancel.is_cancelled() {
                    return Err(MergeError::Cancelled);
                }
                let count = input
                    .read(&mut buffer)
                    .map_err(|source_error| error("read staged file", &source, source_error))?;
                if count == 0 {
                    break;
                }
                output
                    .write_all(&buffer[..count])
                    .map_err(|source_error| error("write extracted file", &target, source_error))?;
            }
        } else {
            return Err(MergeError::State(invalid(
                &source,
                "staged entry is not an ordinary file or directory",
            )));
        }
    }
    Ok(())
}

/// Compare path components using Windows path identity while retaining the input suffix spelling.
fn path_relative(root: &Path, path: &Path) -> Option<PathBuf> {
    if !root.is_absolute() || !path.is_absolute() {
        return None;
    }
    let root_components: Vec<_> = root.components().collect();
    let path_components: Vec<_> = path.components().collect();
    if path_components.len() < root_components.len()
        || !root_components
            .iter()
            .zip(&path_components)
            .all(|(left, right)| same_component(left.as_os_str(), right.as_os_str()))
    {
        return None;
    }
    Some(
        path_components
            .into_iter()
            .skip(root_components.len())
            .fold(PathBuf::new(), |mut suffix, component| {
                suffix.push(component.as_os_str());
                suffix
            }),
    )
}

fn same_component(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}
pub(super) fn file(path: &Path) -> Result<File, StateError> {
    if !metadata(path)?.is_some_and(|m| m.is_file()) {
        return Err(invalid(path, "expected an ordinary file"));
    }
    File::open(path).map_err(|source| error("open", path, source))
}
pub(super) fn bytes(path: &Path, limit: u64) -> Result<Vec<u8>, StateError> {
    let mut bytes = Vec::new();
    file(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| error("read", path, source))?;
    if bytes.len() as u64 > limit {
        return Err(invalid(path, "metadata size limit exceeded"));
    }
    Ok(bytes)
}
pub(super) fn json<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<T, StateError> {
    serde_json::from_slice(&bytes(path, limit)?).map_err(|source| StateError::Json {
        path: path.to_owned(),
        source,
    })
}
pub(super) fn write_new(path: &Path, bytes: &[u8]) -> Result<(), StateError> {
    let mut file = File::create_new(path).map_err(|source| error("create", path, source))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| error("write/sync", path, source))
}
/// Publish journal intent using the caller's same-filesystem temporary namespace.
pub(super) fn publish_json(
    path: &Path,
    value: &impl Serialize,
    temp_root: &Path,
) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(value).map_err(|source| StateError::Json {
        path: path.to_owned(),
        source,
    })?;
    let mut temp = metadata_temporary(temp_root)?;
    temp.write_all(&bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|source| error("sync journal", path, source))?;
    temp.persist_noclobber(path)
        .map_err(|source| error("publish journal", path, source.error))?;
    Ok(())
}
pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Bound traversal before sync/removal. Never follow links and never delete root
/// itself. Only transaction/package paths derived from validated names call this.
pub(super) fn tree(path: &Path, sync: bool) -> Result<(), StateError> {
    tree_with_links(path, sync, &[]).map(|_| ())
}

/// Validate an owned tree without syncing and return its total file bytes.
pub(super) fn tree_bytes(path: &Path) -> Result<u64, StateError> {
    tree_with_links(path, false, &[])
}

/// Traverse owned files while skipping intentional links already verified by the caller.
pub(super) fn tree_with_links(
    path: &Path,
    sync: bool,
    links: &[PathBuf],
) -> Result<u64, StateError> {
    tree_with_links_limit(path, sync, links, TREE_NODE_LIMIT)
}

/// Traverse an owned tree under an explicit node limit, skipping write-sync on read-only files.
fn tree_with_links_limit(
    path: &Path,
    sync: bool,
    links: &[PathBuf],
    node_limit: usize,
) -> Result<u64, StateError> {
    directory(path)?;
    let mut pending = vec![PathBuf::new()];
    let mut count = 0;
    let mut bytes = 0u64;
    while let Some(relative) = pending.pop() {
        count += 1;
        if count > node_limit
            || relative.components().count() > TREE_DEPTH_LIMIT
            || relative.as_os_str().len() > 2048
        {
            return Err(invalid(path, "installed tree exceeds traversal limits"));
        }
        let target = path.join(relative);
        if links.contains(&target) {
            continue;
        }
        let meta =
            metadata(&target)?.ok_or_else(|| invalid(&target, "tree changed during traversal"))?;
        if meta.is_dir() {
            for entry in
                fs::read_dir(&target).map_err(|source| error("scan tree", &target, source))?
            {
                let entry = entry.map_err(|source| error("scan tree", &target, source))?;
                if pending.len() + count >= node_limit {
                    return Err(invalid(path, "installed tree exceeds traversal limits"));
                }
                pending.push(
                    entry
                        .path()
                        .strip_prefix(path)
                        .map_err(|_| invalid(path, "tree escaped its root"))?
                        .to_owned(),
                );
            }
        } else if meta.is_file() {
            bytes = bytes.saturating_add(meta.len());
            if sync && !meta.permissions().readonly() {
                File::options()
                    .read(true)
                    .write(true)
                    .open(&target)
                    .and_then(|file| file.sync_all())
                    .map_err(|source| error("sync payload", &target, source))?;
            }
        } else {
            return Err(invalid(&target, "special file in owned tree"));
        }
    }
    Ok(bytes)
}
pub(super) fn remove_tree(path: &Path) -> Result<(), StateError> {
    tree_with_links_limit(path, false, &[], REMOVE_NODE_LIMIT)?;
    fs::remove_dir_all(path).map_err(|source| error("remove owned tree", path, source))
}

/// Bound retained payloads individually with the removal limit so uninstall can clear grown trees.
pub(super) fn generation_trees(
    path: &Path,
    sync: bool,
    links: &[PathBuf],
) -> Result<(), StateError> {
    directory(path)?;
    for (count, entry) in fs::read_dir(path)
        .map_err(|e| error("inspect generations", path, e))?
        .enumerate()
    {
        if count >= 4 {
            return Err(invalid(path, "too many retained generations"));
        }
        let entry = entry.map_err(|e| error("inspect generation", path, e))?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(super::state::generation)
        {
            return Err(invalid(&entry.path(), "unrecognized generation"));
        }
        tree_with_links_limit(&entry.path(), sync, links, REMOVE_NODE_LIMIT)?;
    }
    Ok(())
}

/// Delete a journal-owned package only after validating its sole generations child independently.
pub(super) fn remove_package(path: &Path, name: &str) -> Result<(), StateError> {
    directory(path)?;
    for entry in fs::read_dir(path).map_err(|e| error("inspect removed package", path, e))? {
        let entry = entry.map_err(|e| error("inspect removed package", path, e))?;
        if entry.file_name() != super::state::GENERATIONS_DIR {
            return Err(invalid(&entry.path(), "unrecognized removed package entry"));
        }
        generation_trees(&entry.path(), false, &[])?;
    }
    fs::remove_dir_all(path).map_err(|source| StateError::UninstallCleanup {
        name: name.to_owned(),
        path: path.to_owned(),
        source,
    })
}

/// Atomically replace owned JSON metadata from same-filesystem temporary storage.
pub(super) fn replace_json(
    path: &Path,
    value: &impl Serialize,
    temp_root: &Path,
) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(value).map_err(|source| StateError::Json {
        path: path.to_owned(),
        source,
    })?;
    replace_bytes(path, &bytes, temp_root)
}

/// Replace bounded serialized metadata without allocating a second JSON buffer.
pub(super) fn replace_bytes(path: &Path, bytes: &[u8], temp_root: &Path) -> Result<(), StateError> {
    let mut temp = metadata_temporary(temp_root)?;
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|source| error("sync metadata", path, source))?;
    temp.persist(path)
        .map_err(|source| error("replace metadata", path, source.error))?;
    Ok(())
}

/// Create a recognizable metadata temporary without scattering files beside installed manifests.
pub(super) fn metadata_temporary(root: &Path) -> Result<tempfile::NamedTempFile, StateError> {
    directory(root)?;
    tempfile::Builder::new()
        .prefix(METADATA_PREFIX)
        .suffix(METADATA_SUFFIX)
        .rand_bytes(METADATA_RANDOM_LENGTH)
        .tempfile_in(root)
        .map_err(|source| error("prepare metadata", root, source))
}

/// Remove abandoned metadata files only while the caller holds both operation and writer leases.
pub(super) fn recover_metadata(root: &Path) -> Result<(), StateError> {
    directory(root)?;
    for (index, entry) in fs::read_dir(root)
        .map_err(|source| error("read metadata temporary directory", root, source))?
        .enumerate()
    {
        if index >= MAX_TEMP_ENTRIES {
            return Err(invalid(root, "metadata temporary entry limit exceeded"));
        }
        let entry = entry.map_err(|source| error("read metadata temporary entry", root, source))?;
        let name = entry.file_name();
        let owned = name
            .to_str()
            .and_then(|name| name.strip_prefix(METADATA_PREFIX))
            .and_then(|name| name.strip_suffix(METADATA_SUFFIX))
            .is_some_and(|random| {
                random.len() == METADATA_RANDOM_LENGTH
                    && random.bytes().all(|b| b.is_ascii_alphanumeric())
            });
        if !owned {
            continue;
        }
        let path = entry.path();
        if !metadata(&path)?.is_some_and(|meta| meta.is_file()) {
            return Err(invalid(&path, "expected ordinary metadata temporary file"));
        }
        fs::remove_file(&path)
            .map_err(|source| error("remove abandoned metadata temporary", &path, source))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_merge_preflights_all_collisions_before_copying() {
        let temp = tempfile::tempdir().unwrap();
        let staged = temp.path().join("staged");
        let destination = temp.path().join("destination");
        fs::create_dir(&staged).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(staged.join("first.txt"), b"new").unwrap();
        fs::write(staged.join("later.txt"), b"new").unwrap();
        fs::write(destination.join("later.txt"), b"existing").unwrap();

        let result = merge_staged_directory(
            &staged,
            &destination,
            &tokio_util::sync::CancellationToken::new(),
        );

        assert!(matches!(result, Err(MergeError::State(_))));
        assert!(!destination.join("first.txt").exists());
        assert_eq!(
            fs::read(destination.join("later.txt")).unwrap(),
            b"existing"
        );
    }

    #[test]
    fn payload_move_flattens_child_into_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("payload");
        let source = payload.join("wrapper");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("app.exe"), b"payload").unwrap();

        move_payload_directory(
            &source,
            &payload,
            &payload,
            &tokio_util::sync::CancellationToken::new(),
        )
        .unwrap();

        assert_eq!(fs::read(payload.join("app.exe")).unwrap(), b"payload");
        assert!(!source.exists());
    }

    #[test]
    fn payload_move_preflights_a_destination_alias_of_its_source() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("payload");
        let source = payload.join("wrapper");
        fs::create_dir_all(source.join("wrapper")).unwrap();
        fs::write(source.join("wrapper").join("nested.txt"), b"source").unwrap();

        assert!(
            move_payload_directory(
                &source,
                &payload,
                &payload,
                &tokio_util::sync::CancellationToken::new(),
            )
            .is_err()
        );
        assert_eq!(
            fs::read(source.join("wrapper").join("nested.txt")).unwrap(),
            b"source"
        );
        assert!(!payload.join("nested.txt").exists());
    }

    #[test]
    fn payload_move_merges_disjoint_directories() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("payload");
        let source = payload.join("source");
        let destination = payload.join("destination");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(source.join("app.exe"), b"payload").unwrap();

        move_payload_directory(
            &source,
            &destination,
            &payload,
            &tokio_util::sync::CancellationToken::new(),
        )
        .unwrap();

        assert_eq!(fs::read(destination.join("app.exe")).unwrap(), b"payload");
        assert!(!source.exists());
    }

    #[test]
    fn payload_move_collision_leaves_source_and_destination_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("payload");
        let source = payload.join("source");
        let destination = payload.join("destination");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::write(source.join("first"), b"new").unwrap();
        fs::write(source.join("collision"), b"source").unwrap();
        fs::write(destination.join("collision"), b"existing").unwrap();

        assert!(
            move_payload_directory(
                &source,
                &destination,
                &payload,
                &tokio_util::sync::CancellationToken::new(),
            )
            .is_err()
        );
        assert_eq!(fs::read(source.join("first")).unwrap(), b"new");
        assert_eq!(
            fs::read(destination.join("collision")).unwrap(),
            b"existing"
        );
        assert!(!destination.join("first").exists());
    }

    #[test]
    fn payload_move_rejects_overlap_and_links() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("payload");
        let source = payload.join("source");
        fs::create_dir_all(&source).unwrap();
        assert!(
            move_payload_directory(
                &payload,
                &source,
                &payload,
                &tokio_util::sync::CancellationToken::new(),
            )
            .is_err()
        );
        for destination in [&source, &source.join("nested")] {
            assert!(
                move_payload_directory(
                    &source,
                    destination,
                    &payload,
                    &tokio_util::sync::CancellationToken::new(),
                )
                .is_err()
            );
        }
        let alias = payload.join("SOURCE");
        assert!(
            move_payload_directory(
                &source,
                &alias,
                &payload,
                &tokio_util::sync::CancellationToken::new(),
            )
            .is_err()
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(temp.path(), source.join("link")).unwrap();
            let destination = payload.join("destination");
            assert!(
                move_payload_directory(
                    &source,
                    &destination,
                    &payload,
                    &tokio_util::sync::CancellationToken::new(),
                )
                .is_err()
            );
            assert!(source.join("link").exists());
        }
    }

    #[test]
    fn archive_component_validation_rejects_win32_aliases() {
        for name in ["CON.txt", "name.", "name "] {
            assert!(
                validate_archive_component(std::ffi::OsStr::new(name), Path::new(name)).is_err()
            );
        }
        assert!(
            validate_archive_component(
                std::ffi::OsStr::new("ordinary.txt"),
                Path::new("ordinary.txt")
            )
            .is_ok()
        );
    }

    #[test]
    fn archive_merge_creates_missing_destination_after_preflight() {
        let temp = tempfile::tempdir().unwrap();
        let staged = temp.path().join("staged");
        let destination = temp.path().join("new/nested");
        fs::create_dir_all(staged.join("inner")).unwrap();
        fs::write(staged.join("inner/file.txt"), b"payload").unwrap();

        merge_staged_directory(
            &staged,
            &destination,
            &tokio_util::sync::CancellationToken::new(),
        )
        .unwrap();

        assert_eq!(
            fs::read(destination.join("inner/file.txt")).unwrap(),
            b"payload"
        );
    }

    #[test]
    fn archive_destination_accepts_payload_root() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("payload");
        fs::create_dir(&payload).unwrap();

        assert_eq!(archive_destination(&payload, &payload).unwrap(), payload);
    }

    #[test]
    fn tree_sync_accepts_readonly_payload_files() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("readonly.txt");
        fs::write(&file, b"immutable payload").unwrap();
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();

        let result = tree(temp.path(), true);

        let mut writable = fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        fs::set_permissions(&file, writable).unwrap();
        result.unwrap();
    }

    #[test]
    fn tree_limits_stay_above_default_staging_budget() {
        const {
            assert!(
                TREE_NODE_LIMIT >= crate::staging::DEFAULT_MAX_OUTPUT_NODES + TREE_OVERHEAD_NODES
            );
            assert!(REMOVE_NODE_LIMIT > TREE_NODE_LIMIT);
        }
    }
}
