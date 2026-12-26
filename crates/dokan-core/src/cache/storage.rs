//! Filesystem boundary. The caller owns the private root; checks reject existing
//! links/reparse points, but do not promise protection against a hostile process
//! concurrently replacing ancestors. No unsafe code or recursive deletion.

use std::{
    fs::{self, File, Metadata, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

use super::CacheError;

const ARTIFACTS_DIR: &str = "artifacts";
const LEASE_FILE: &str = ".lease";

pub(super) fn io_error(operation: &'static str, path: &Path, source: io::Error) -> CacheError {
    CacheError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

fn metadata(path: &Path) -> Result<Option<Metadata>, CacheError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_link(&metadata) {
                return Err(CacheError::UnsafePath {
                    path: path.to_owned(),
                    reason: "links/reparse points are not allowed",
                });
            }
            Ok(Some(metadata))
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error("inspect", path, source)),
    }
}

pub(super) fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT, including junctions beyond symlinks.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub(super) fn directory(path: &Path) -> Result<(), CacheError> {
    match metadata(path)? {
        Some(meta) if meta.is_dir() => Ok(()),
        _ => Err(CacheError::UnsafePath {
            path: path.to_owned(),
            reason: "expected an existing ordinary directory",
        }),
    }
}

pub(super) fn layout(root: &Path) -> Result<PathBuf, CacheError> {
    directory(root)?;
    let root = root
        .canonicalize()
        .map_err(|source| io_error("canonicalize root", root, source))?;
    let child = root.join(ARTIFACTS_DIR);
    match fs::create_dir(&child) {
        Ok(()) => (),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => (),
        Err(source) => return Err(io_error("create layout", &child, source)),
    }
    directory(&child)?;
    Ok(child)
}

/// Locate the cache artifacts directory without creating roots or subdirectories.
pub(super) fn layout_if_present(root: &Path) -> Result<Option<PathBuf>, CacheError> {
    if metadata(root)?.is_none() {
        return Ok(None);
    }
    directory(root)?;
    let root = root
        .canonicalize()
        .map_err(|source| io_error("canonicalize root", root, source))?;
    let child = root.join(ARTIFACTS_DIR);
    if metadata(&child)?.is_none() {
        return Ok(None);
    }
    directory(&child)?;
    Ok(Some(child))
}

/// Acquire a shared lease when present without creating a lease file.
pub(super) fn shared_lease_if_present(directory: &Path) -> Result<Option<File>, CacheError> {
    let path = directory.join(LEASE_FILE);
    let Some(meta) = metadata(&path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(CacheError::UnsafePath {
            path,
            reason: "expected an ordinary lease file",
        });
    }
    let file = File::open(&path).map_err(|source| io_error("open lease", &path, source))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Err(CacheError::Busy { path }),
        Err(TryLockError::Error(source)) => Err(io_error("lock lease", &path, source)),
    }
}

pub(super) fn lease(directory: &Path, exclusive: bool) -> Result<File, CacheError> {
    let path = directory.join(LEASE_FILE);
    if metadata(&path)?.is_some_and(|meta| !meta.is_file()) {
        return Err(CacheError::UnsafePath {
            path,
            reason: "expected an ordinary lease file",
        });
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|source| io_error("open lease", &path, source))?;
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match result {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(CacheError::Busy { path }),
        Err(TryLockError::Error(source)) => Err(io_error("lock lease", &path, source)),
    }
}

pub(super) fn entry_file(path: &Path) -> Result<Option<File>, CacheError> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(CacheError::UnsafePath {
            path: path.to_owned(),
            reason: "expected an ordinary file",
        });
    }
    match File::open(path) {
        Ok(file) => {
            if !file
                .metadata()
                .map_err(|source| io_error("inspect opened file", path, source))?
                .is_file()
            {
                return Err(CacheError::UnsafePath {
                    path: path.to_owned(),
                    reason: "opened entry is not a file",
                });
            }
            Ok(Some(file))
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error("open entry", path, source)),
    }
}

pub(super) fn regular_file(path: &Path) -> Result<File, CacheError> {
    entry_file(path)?
        .ok_or_else(|| io_error("open file", path, io::Error::from(io::ErrorKind::NotFound)))
}

/// Open cache data with write exclusion before verifying its retained handle.
pub(super) fn protected_file(path: &Path) -> Result<Option<File>, CacheError> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(CacheError::UnsafePath {
            path: path.to_owned(),
            reason: "expected ordinary file",
        });
    }
    let mut options = OpenOptions::new();
    options.read(true);
    crate::owned_artifact::protect(&mut options);
    match options.open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("open protected artifact", path, error)),
    }
}
