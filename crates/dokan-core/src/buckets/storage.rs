use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    BUCKETS_DIR, BucketError, BucketRecord, BucketSource, MAX_BUCKETS, checked_name, io_error,
    transaction, work,
};
use crate::layout::STATE_DIR;

pub(super) const BUCKET_STATE_DIR: &str = "buckets";
const REGISTRY_FILE: &str = "buckets.json";
const LOCK_FILE: &str = "buckets.lock";
const MAX_REGISTRY_BYTES: u64 = 1024 * 1024; // 1 MiB

/// Return the internal bucket runtime state directory under `<root>/state/buckets`.
pub(super) fn state_dir(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(BUCKET_STATE_DIR)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registry {
    schema_version: u32,
    pub buckets: Vec<BucketRecord>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            schema_version: 1,
            buckets: Vec::new(),
        }
    }
}

pub(super) fn metadata(path: &Path) -> Result<Option<fs::Metadata>, BucketError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if crate::fs_checks::is_link(&metadata) {
                return Err(BucketError::UnsafePath {
                    path: path.to_owned(),
                    expected: "file/directory without links or reparse points",
                });
            }
            Ok(Some(metadata))
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error("inspect bucket storage", path, source)),
    }
}

pub(super) fn directory(path: &Path) -> Result<(), BucketError> {
    if metadata(path)?.is_some_and(|m| m.is_dir()) {
        return Ok(());
    }
    Err(BucketError::UnsafePath {
        path: path.to_owned(),
        expected: "directory",
    })
}

/// Create one checked directory without following an existing reparse point.
pub(super) fn ensure_directory(path: &Path) -> Result<(), BucketError> {
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => (),
        Err(source) => return Err(io_error("create bucket layout", path, source)),
    }
    directory(path)
}

pub(super) fn absent(path: &Path) -> Result<(), BucketError> {
    if metadata(path)?.is_none() {
        return Ok(());
    }
    Err(BucketError::UnsafePath {
        path: path.to_owned(),
        expected: "unused path",
    })
}

pub(super) fn read(root: &Path) -> Result<Registry, BucketError> {
    if metadata(root)?.is_none() {
        return Ok(Registry::default());
    }

    directory(root)?;
    let state = root.join(STATE_DIR);
    if metadata(&state)?.is_none() {
        return Ok(Registry::default());
    }
    directory(&state)?;
    let path = state.join(REGISTRY_FILE);
    match metadata(&path)? {
        None => {
            return Ok(Registry::default());
        }
        Some(metadata) if metadata.is_file() => (),
        _ => {
            return Err(BucketError::UnsafePath {
                path,
                expected: "file",
            });
        }
    }

    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|f| f.take(MAX_REGISTRY_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| io_error("read registry", &path, e))?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(BucketError::InvalidRegistry {
            reason: "exceeds 1 MiB",
        });
    }

    let registry: Registry =
        serde_json::from_slice(&bytes).map_err(|source| BucketError::Json { path, source })?;
    if registry.schema_version != 1 {
        return Err(BucketError::InvalidRegistry {
            reason: "unsupported schema version",
        });
    }
    if registry.buckets.len() > MAX_BUCKETS {
        return Err(BucketError::Limit);
    }

    let mut names = HashSet::new();
    for bucket in &registry.buckets {
        if checked_name(&bucket.name)? != bucket.name || !names.insert(&bucket.name) {
            return Err(BucketError::InvalidRegistry {
                reason: "bucket names must be unique and canonical",
            });
        }
        if let BucketSource::Local { path } = &bucket.source
            && (!path.is_absolute() || bucket.revision.is_some())
        {
            return Err(BucketError::InvalidRegistry {
                reason: "local bucket needs an absolute path and no Git revision",
            });
        }
    }

    Ok(registry)
}

pub(super) struct Writer {
    pub root: PathBuf,
    pub temp: PathBuf,
    pub recovered: bool,
    _lease: File,
}

pub(super) struct StatusLease {
    pub root: PathBuf,
    _lease: File,
}

/// Serialize remote-ref probes without creating storage or recovering transactions.
pub(super) fn status_lease(root: &Path) -> Result<StatusLease, BucketError> {
    super::transaction::check_read(root)?;
    let root = root
        .canonicalize()
        .map_err(|e| io_error("resolve dokan root", root, e))?;
    let state = root.join(STATE_DIR);
    directory(&state)?;
    let bucket_state = state_dir(&root);
    directory(&bucket_state)?;
    let path = bucket_state.join(LOCK_FILE);
    if metadata(&path)?.is_none() {
        return Err(io_error(
            "open bucket lock",
            &path,
            io::Error::from(io::ErrorKind::NotFound),
        ));
    }
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| io_error("open bucket lock", &path, e))?;
    match lease.try_lock() {
        Ok(()) => {
            super::transaction::check_read(&root)?;
            Ok(StatusLease {
                root,
                _lease: lease,
            })
        }
        Err(TryLockError::WouldBlock) => Err(BucketError::Busy { path }),
        Err(TryLockError::Error(source)) => Err(io_error("lock bucket storage", &path, source)),
    }
}

/// Lock bucket mutations before recovering abandoned temporary work.
pub(super) fn writer(root: &Path) -> Result<Writer, BucketError> {
    fs::create_dir_all(root).map_err(|e| io_error("create dokan root", root, e))?;
    directory(root)?;

    let root = root
        .canonicalize()
        .map_err(|e| io_error("resolve dokan root", root, e))?;
    ensure_directory(&root.join(BUCKETS_DIR))?;
    let state = root.join(STATE_DIR);
    ensure_directory(&state)?;
    let bucket_state = state_dir(&root);
    ensure_directory(&bucket_state)?;
    let path = bucket_state.join(LOCK_FILE);
    if metadata(&path)?.is_some_and(|m| !m.is_file()) {
        return Err(BucketError::UnsafePath {
            path,
            expected: "file",
        });
    }

    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| io_error("open bucket lock", &path, e))?;
    match lease.try_lock() {
        Ok(()) => {
            let temp_parent = root.join(crate::layout::TEMP_DIR);
            ensure_directory(&temp_parent)?;
            let temp = temp_parent.join(BUCKETS_DIR);
            ensure_directory(&temp)?;
            let mut writer = Writer {
                root,
                temp,
                recovered: false,
                _lease: lease,
            };
            writer.recovered = transaction::recover(&writer)?;
            writer.recovered |= work::recover(&writer.root)?;
            Ok(writer)
        }
        Err(TryLockError::WouldBlock) => Err(BucketError::Busy { path }),
        Err(TryLockError::Error(source)) => Err(io_error("lock buckets", &path, source)),
    }
}

/// Write, sync, and atomically persist bytes through the private bucket temporary directory.
pub(super) fn write_atomic(
    temp_dir: &Path,
    path: &Path,
    bytes: &[u8],
    create_op: &'static str,
    write_op: &'static str,
    replace_op: &'static str,
) -> Result<(), BucketError> {
    let mut file = tempfile::Builder::new()
        .prefix(work::REGISTRY_PREFIX)
        .suffix(work::REGISTRY_SUFFIX)
        .rand_bytes(work::RANDOM_LENGTH)
        .tempfile_in(temp_dir)
        .map_err(|e| io_error(create_op, temp_dir, e))?;
    file.write_all(bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| io_error(write_op, path, e))?;
    file.persist(path)
        .map_err(|e| io_error(replace_op, path, e.error))?;
    Ok(())
}

/// Sync and atomically replace registry metadata from private bucket temporary storage.
pub(super) fn save(writer: &Writer, registry: &Registry) -> Result<(), BucketError> {
    let path = writer.root.join(STATE_DIR).join(REGISTRY_FILE);
    let bytes = serde_json::to_vec_pretty(registry).map_err(|source| BucketError::Json {
        path: path.clone(),
        source,
    })?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(BucketError::InvalidRegistry {
            reason: "exceeds 1 MiB",
        });
    }
    write_atomic(
        &writer.temp,
        &path,
        &bytes,
        "create registry temporary file",
        "write registry",
        "replace registry",
    )
}
