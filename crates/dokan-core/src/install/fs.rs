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
// Allow 20,000 payload nodes plus metadata, 128 command pairs and script wrappers.
const TREE_NODE_LIMIT: usize = 20_768;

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
    preflight_staged_entries(staged, destination, cancel)?;
    if cancel.is_cancelled() {
        return Err(MergeError::Cancelled);
    }
    ensure_archive_directory(destination, cancel)?;
    merge_staged_entries(staged, destination, cancel)
}

/// Validate all output names and conflicts before the first destination mutation.
fn preflight_staged_entries(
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
        if target.as_os_str().len() > 32_767 {
            return Err(invalid(&target, "archive destination exceeds path limits").into());
        }
        validate_archive_component(&entry.file_name(), &source)?;
        let source_meta =
            metadata(&source)?.ok_or_else(|| invalid(&source, "staged entry disappeared"))?;
        match (source_meta.is_dir(), metadata(&target)?) {
            (true, Some(target_meta)) if target_meta.is_dir() => {
                preflight_staged_entries(&source, &target, cancel)?;
            }
            (true, None) => preflight_staged_entries(&source, &target, cancel)?,
            (true, Some(_)) | (false, Some(_)) => {
                return Err(MergeError::State(invalid(
                    &target,
                    "archive output conflicts with an existing entry",
                )));
            }
            (false, None) if source_meta.is_file() => {}
            _ => {
                return Err(MergeError::State(invalid(
                    &source,
                    "staged entry is not an ordinary file or directory",
                )));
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
    tree_with_links(path, sync, &[])
}

/// Traverse owned files while skipping intentional links already verified by the caller.
pub(super) fn tree_with_links(
    path: &Path,
    sync: bool,
    links: &[PathBuf],
) -> Result<(), StateError> {
    directory(path)?;
    let mut pending = vec![PathBuf::new()];
    let mut count = 0;
    while let Some(relative) = pending.pop() {
        count += 1;
        if count > TREE_NODE_LIMIT
            || relative.components().count() > 40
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
                if pending.len() + count >= TREE_NODE_LIMIT {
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
            if sync {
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
    Ok(())
}
pub(super) fn remove_tree(path: &Path) -> Result<(), StateError> {
    tree(path, false)?;
    fs::remove_dir_all(path).map_err(|source| error("remove owned tree", path, source))
}

/// Bound retained payloads individually rather than adding their complete trees to one package budget.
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
        tree_with_links(&entry.path(), sync, links)?;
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
}
