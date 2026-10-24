//! Filesystem boundary for a private Dokan root. Reject existing reparse points.
//! A hostile process concurrently swapping ancestors is outside this contract.
use super::StateError;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const JOURNAL_PREFIX: &str = ".journal-";
// Allow 20,000 payload nodes plus metadata, 64 shim configs and 64 persisted links.
const TREE_NODE_LIMIT: usize = 20_256;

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
pub(super) fn publish_json(path: &Path, value: &impl Serialize) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(value).map_err(|source| StateError::Json {
        path: path.to_owned(),
        source,
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(JOURNAL_PREFIX)
        .tempfile_in(
            path.parent()
                .ok_or_else(|| invalid(path, "journal has no parent"))?,
        )
        .map_err(|source| error("create journal temporary", path, source))?;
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

/// Atomically replace an owned metadata file in its existing directory.
pub(super) fn replace_json(path: &Path, value: &impl Serialize) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(value).map_err(|source| StateError::Json {
        path: path.to_owned(),
        source,
    })?;
    replace_bytes(path, &bytes)
}

/// Replace bounded serialized metadata without allocating a second JSON buffer.
pub(super) fn replace_bytes(path: &Path, bytes: &[u8]) -> Result<(), StateError> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid(path, "metadata has no parent"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|source| error("prepare metadata", path, source))?;
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|source| error("sync metadata", path, source))?;
    temp.persist(path)
        .map_err(|source| error("replace metadata", path, source.error))?;
    Ok(())
}
