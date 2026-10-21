use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{Error, LoadedManifest, PackageId, PackageSpec, package::valid_component};

#[derive(Debug)]
pub struct LocalBucket {
    name: String,
    directory: PathBuf,
}

impl LocalBucket {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Canonical directory containing flat package JSON files.
    pub fn directory(&self) -> &PathBuf {
        &self.directory
    }
}

/// Read-only repository access. Registration order is explicit lookup priority.
/// No Git, network, installed-state lookup, or global configuration is consulted.
#[derive(Debug, Default)]
pub struct LocalRepository {
    buckets: Vec<LocalBucket>,
}

impl LocalRepository {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_bucket(&mut self, name: &str, directory: impl AsRef<Path>) -> Result<(), Error> {
        if !valid_component(name) {
            return Err(Error::InvalidBucketName {
                name: name.to_owned(),
            });
        }

        let name = name.to_ascii_lowercase();
        if self.buckets.iter().any(|b| b.name == name) {
            return Err(Error::DuplicateBucket { name });
        }

        let directory = directory.as_ref();
        let root = directory
            .canonicalize()
            .map_err(|source| Error::ReadBucket {
                path: directory.to_owned(),
                source,
            })?;
        if !root.is_dir() {
            return Err(Error::InvalidBucketDirectory { path: root });
        }

        let nested = root.join("bucket");
        let directory = match fs::metadata(&nested) {
            Ok(metadata) if metadata.is_dir() => {
                nested.canonicalize().map_err(|source| Error::ReadBucket {
                    path: nested,
                    source,
                })?
            }
            Ok(_) => return Err(Error::InvalidBucketDirectory { path: nested }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => root,
            Err(source) => {
                return Err(Error::ReadBucket {
                    path: nested,
                    source,
                });
            }
        };

        self.buckets.push(LocalBucket { name, directory });
        Ok(())
    }

    pub fn buckets(&self) -> &[LocalBucket] {
        &self.buckets
    }

    pub fn load(&self, package: &PackageSpec) -> Result<LoadedPackage, Error> {
        self.locate(package)?.load()
    }

    pub(crate) fn locate(&self, package: &PackageSpec) -> Result<PackageLocation, Error> {
        if let Some(name) = package.bucket() {
            if !self.buckets.iter().any(|b| b.name() == name) {
                return Err(Error::UnknownBucket {
                    name: name.to_owned(),
                });
            }
        }

        for bucket in &self.buckets {
            if package.bucket().is_some_and(|name| name != bucket.name()) {
                continue;
            }

            let path = bucket.directory.join(format!("{}.json", package.name()));
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(Error::ReadBucket { path, source }),
            };
            if !metadata.is_file() {
                return Err(Error::ManifestNotFile { path });
            }

            let path = path
                .canonicalize()
                .map_err(|source| Error::ReadBucket { path, source })?;
            if !path.starts_with(&bucket.directory) {
                return Err(Error::ManifestOutsideBucket { path });
            }

            return Ok(PackageLocation {
                id: PackageId {
                    bucket: bucket.name.clone(),
                    name: package.name().to_owned(),
                },
                path,
            });
        }

        Err(Error::PackageNotFound {
            package: package.to_string(),
        })
    }
}

#[derive(Debug)]
pub struct LoadedPackage {
    pub(crate) id: PackageId,
    pub(crate) path: PathBuf,
    pub(crate) manifest: LoadedManifest,
}

impl LoadedPackage {
    pub fn id(&self) -> &PackageId {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn manifest(&self) -> &LoadedManifest {
        &self.manifest
    }
}

/// A loaded recipe with every explicit dependency bound to a bucket identity.
#[derive(Debug)]
pub struct ResolvedPackage {
    pub(crate) package: LoadedPackage,
    pub(crate) dependencies: Vec<PackageId>,
}

impl ResolvedPackage {
    pub fn id(&self) -> &PackageId {
        self.package.id()
    }

    pub fn path(&self) -> &Path {
        self.package.path()
    }

    pub fn manifest(&self) -> &LoadedManifest {
        self.package.manifest()
    }

    /// Explicit dependency edges in recipe order, including repeated references.
    pub fn dependencies(&self) -> &[PackageId] {
        &self.dependencies
    }
}

pub(crate) struct PackageLocation {
    pub(crate) id: PackageId,
    path: PathBuf,
}

impl PackageLocation {
    pub(crate) fn load(self) -> Result<LoadedPackage, Error> {
        let manifest =
            LoadedManifest::from_named_path(self.id.name(), &self.path).map_err(|source| {
                Error::PackageManifest {
                    package: self.id.to_string(),
                    source: Box::new(source),
                }
            })?;

        Ok(LoadedPackage {
            id: self.id,
            path: self.path,
            manifest,
        })
    }
}
