use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{BucketError, BucketRecord, BucketSource, MAX_BUCKETS, checked_name};

const MAX_REGISTRY_BYTES: u64 = 1024 * 1024; // 1 MiB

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

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, BucketError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            let link = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let link = metadata.file_type().is_symlink();

            if link {
                return Err(BucketError::UnsafePath {
                    path: path.to_owned(),
                    expected: "file/directory without links or reparse points",
                });
            }
            Ok(Some(metadata))
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(BucketError::Io {
            operation: "inspect bucket storage",
            path: path.to_owned(),
            source,
        }),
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
    let path = root.join("buckets.json");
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
        .map_err(|source| BucketError::Io {
            operation: "read registry",
            path: path.clone(),
            source,
        })?;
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
    _lease: File,
}

pub(super) fn writer(root: &Path) -> Result<Writer, BucketError> {
    fs::create_dir_all(root).map_err(|source| BucketError::Io {
        operation: "create dokan root",
        path: root.to_owned(),
        source,
    })?;
    directory(root)?;

    let root = root.canonicalize().map_err(|source| BucketError::Io {
        operation: "resolve dokan root",
        path: root.to_owned(),
        source,
    })?;
    {
        let path = root.join("buckets");
        match fs::create_dir(&path) {
            Ok(()) => (),
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => (),
            Err(source) => {
                return Err(BucketError::Io {
                    operation: "create bucket layout",
                    path,
                    source,
                });
            }
        }
    }
    directory(&root.join("buckets"))?;
    let path = root.join("buckets.lock");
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
        .map_err(|source| BucketError::Io {
            operation: "open bucket lock",
            path: path.clone(),
            source,
        })?;
    match lease.try_lock() {
        Ok(()) => Ok(Writer {
            root,
            _lease: lease,
        }),
        Err(TryLockError::WouldBlock) => Err(BucketError::Busy { path }),
        Err(TryLockError::Error(source)) => Err(BucketError::Io {
            operation: "lock buckets",
            path,
            source,
        }),
    }
}

pub(super) fn save(root: &Path, registry: &Registry) -> Result<(), BucketError> {
    let path = root.join("buckets.json");
    let bytes = serde_json::to_vec_pretty(registry).map_err(|source| BucketError::Json {
        path: path.clone(),
        source,
    })?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(BucketError::InvalidRegistry {
            reason: "exceeds 1 MiB",
        });
    }

    let mut file = tempfile::NamedTempFile::new_in(root).map_err(|source| BucketError::Io {
        operation: "create registry temporary file",
        path: root.to_owned(),
        source,
    })?;
    file.write_all(&bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|source| BucketError::Io {
            operation: "write registry",
            path: path.clone(),
            source,
        })?;
    file.persist(&path).map_err(|source| BucketError::Io {
        operation: "replace registry",
        path,
        source: source.error,
    })?;

    Ok(())
}
