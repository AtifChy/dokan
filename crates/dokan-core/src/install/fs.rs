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
