//! Rebuildable, checked-only artifact cache in an explicitly owned directory.
//!
//! All methods perform blocking filesystem/hash work. Callers must bound their
//! blocking workers and keep this directory private. Published blobs are never
//! edited in place. This is not installed state or an installation transaction.

mod storage;

use std::{
    fmt,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use storage::{entry_file, io_error, layout, lease, regular_file};

use crate::{
    ArtifactPlan, ArtifactVerification, ArtifactVerifier, DownloadedArtifact, ExpectedDigest,
    UnverifiedReason, VerificationError, VerificationOutcome, verify_reader,
};

const PARTIAL_PREFIX: &str = ".dokan-cache-";
const PARTIAL_SUFFIX: &str = ".part";
const RANDOM_LENGTH: usize = 16;

/// A digest identifies bytes independently of package, URL, headers or filename.
/// Legacy MD5/SHA-1 retain their existing verification strength, not SHA-256's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey(ExpectedDigest);

impl CacheKey {
    pub fn from_requirement(requirement: &ArtifactVerification) -> Option<Self> {
        requirement.expected_digest().cloned().map(Self)
    }
}

impl fmt::Display for CacheKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}",
            self.0.algorithm().as_str(),
            hex::encode(self.0.as_bytes())
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheMode {
    /// Revalidate a hit; publish checked downloads on a miss.
    #[default]
    Use,
    /// Skip lookup, but permit publication after a fresh transfer.
    Refresh,
    /// Neither read nor publish entries.
    Bypass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheBypassReason {
    Policy,
    Unverified(UnverifiedReason),
}

#[derive(Debug)]
pub enum CacheLookup {
    Hit(CachedArtifact),
    Miss,
    Bypassed(CacheBypassReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachePublication {
    Published,
    AlreadyPresent,
    Bypassed(CacheBypassReason),
}

/// Owns the same read-only handle that was verified, rewound to byte zero.
/// Consume this handle rather than reopening a cache path for extraction.
#[derive(Debug)]
pub struct CachedArtifact {
    file: File,
    filename: String,
    verification: VerificationOutcome,
    expected: Option<ExpectedDigest>,
    guard: Option<std::sync::Arc<File>>,
}

impl CachedArtifact {
    /// Retain the verified reader and its requirement for internal staging.
    pub(crate) fn into_owned(self) -> crate::owned_artifact::OwnedArtifact {
        crate::owned_artifact::OwnedArtifact {
            file: self.file,
            guard: self.guard,
            temporary: None,
            expected: self.expected,
            verification: self.verification,
        }
    }
    pub fn reader(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn into_file(self) -> File {
        self.file
    }

    pub fn filename(&self) -> &str {
        &self.filename
    }

    pub fn verification(&self) -> &VerificationOutcome {
        &self.verification
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CacheOptions {
    /// Per lookup/publication. Total cache size/eviction policy is not defined.
    pub max_artifact_bytes: u64,
}

impl Default for CacheOptions {
    fn default() -> Self {
        Self {
            max_artifact_bytes: 4 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheRecovery {
    pub scanned: usize,
    pub removed: usize,
    /// False means the scan budget ended before all entries were inspected.
    pub complete: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("cannot {operation} cache path '{}': {source}", dunce::simplified(path).display())]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("unsafe cache path '{}': {reason}", dunce::simplified(path).display())]
    UnsafePath { path: PathBuf, reason: &'static str },

    #[error("cache is busy: '{}'", dunce::simplified(path).display())]
    Busy { path: PathBuf },

    #[error("cache integrity check failed for {key}: {source}")]
    Integrity {
        key: String,
        #[source]
        source: VerificationError,
    },

    #[error("download cannot be published: {reason}")]
    DownloadProvenance { reason: &'static str },

    #[error("cache recovery scan limit must be positive")]
    InvalidRecoveryLimit,
    #[error("artifact ownership registry is unavailable")]
    OwnershipUnavailable,
}

/// Shared leases allow concurrent users/publishers, including other processes.
/// Recovery requires an exclusive lease and fails promptly while a user exists.
#[derive(Debug)]
pub struct ArtifactCache {
    directory: PathBuf,
    options: CacheOptions,
    _lease: File,
    protected: std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<File>>>,
}

impl ArtifactCache {
    /// The caller creates and owns `root`; no global root/config is selected.
    /// Creates only the reserved `artifacts` directory and its lease file.
    pub fn open(root: &Path, options: CacheOptions) -> Result<Self, CacheError> {
        let directory = layout(root)?;
        let guard = lease(&directory, false)?;
        Ok(Self {
            directory,
            options,
            _lease: guard,
            protected: Default::default(),
        })
    }

    pub fn lookup(
        &self,
        artifact: &ArtifactPlan<'_>,
        mode: CacheMode,
    ) -> Result<CacheLookup, CacheError> {
        let _span = tracing::debug_span!("artifact_cache_lookup").entered();
        let key = match cache_key(artifact, mode) {
            Ok(key) => key,
            Err(reason) => {
                tracing::debug!(?reason, "Artifact cache bypassed");
                return Ok(CacheLookup::Bypassed(reason));
            }
        };
        if mode == CacheMode::Refresh {
            tracing::debug!("Artifact cache refresh requested");
            return Ok(CacheLookup::Miss);
        }
        self.checked_lookup(artifact, &key, false)
    }

    fn checked_lookup(
        &self,
        artifact: &ArtifactPlan<'_>,
        key: &CacheKey,
        protected: bool,
    ) -> Result<CacheLookup, CacheError> {
        storage::directory(&self.directory)?;
        let path = self.directory.join(key.to_string());
        let mut guard = if protected {
            self.protected
                .lock()
                .map_err(|_| CacheError::OwnershipUnavailable)?
                .get(&key.to_string())
                .and_then(std::sync::Weak::upgrade)
        } else {
            None
        };
        let Some(mut file) = (if protected && guard.is_none() {
            storage::protected_file(&path)?
        } else {
            entry_file(&path)?
        }) else {
            tracing::debug!("Artifact cache miss");
            return Ok(CacheLookup::Miss);
        };
        if let Some(owner) = &guard
            && !crate::owned_artifact::same_file(owner, &file)
                .map_err(|error| io_error("compare artifact identity", &path, error))?
        {
            drop(file);
            let Some(protected) = storage::protected_file(&path)? else {
                return Ok(CacheLookup::Miss);
            };
            file = protected;
            guard = None;
        }
        let verification = verify_reader(
            &mut file,
            &artifact.verification,
            self.options.max_artifact_bytes,
        )
        .map_err(|source| CacheError::Integrity {
            key: key.to_string(),
            source,
        })?;
        file.seek(SeekFrom::Start(0))
            .map_err(|source| io_error("rewind", &path, source))?;
        tracing::debug!("Artifact cache hit verified");
        Ok(CacheLookup::Hit(CachedArtifact {
            file,
            filename: artifact.source.filename().to_owned(),
            verification,
            expected: artifact.verification.expected_digest().cloned(),
            guard,
        }))
    }

    /// Verify a protected cache reader once for use by the owned install pipeline.
    pub(crate) fn lookup_owned(
        &self,
        artifact: &ArtifactPlan<'_>,
        mode: CacheMode,
    ) -> Result<CacheLookup, CacheError> {
        let key = match cache_key(artifact, mode) {
            Ok(key) => key,
            Err(reason) => return Ok(CacheLookup::Bypassed(reason)),
        };
        if mode == CacheMode::Refresh {
            return Ok(CacheLookup::Miss);
        }
        self.checked_lookup(artifact, &key, true)
    }

    /// Publish the same verified file without copying, preserving input on cache failure.
    pub(crate) fn publish_owned(
        &self,
        artifact: &ArtifactPlan<'_>,
        input: &mut crate::owned_artifact::OwnedArtifact,
        mode: CacheMode,
    ) -> Result<CachePublication, CacheError> {
        self.publish_owned_using(artifact, input, mode, |path, destination| {
            path.persist_noclobber(destination)
                .map_err(|error| (error.error, error.path))
        })
    }

    /// Keep the cross-filesystem fallback testable without requiring a second disk.
    fn publish_owned_using(
        &self,
        artifact: &ArtifactPlan<'_>,
        input: &mut crate::owned_artifact::OwnedArtifact,
        mode: CacheMode,
        publish: impl FnOnce(tempfile::TempPath, &Path) -> Result<(), (io::Error, tempfile::TempPath)>,
    ) -> Result<CachePublication, CacheError> {
        let key = match cache_key(artifact, mode) {
            Ok(key) => key,
            Err(reason) => return Ok(CachePublication::Bypassed(reason)),
        };
        if !input.matches(&artifact.verification)
            || input
                .file
                .metadata()
                .map_err(|error| io_error("inspect owned artifact", &self.directory, error))?
                .len()
                != input.verification.bytes_processed()
        {
            return Err(CacheError::DownloadProvenance {
                reason: "owned artifact requirement changed",
            });
        }
        if let CacheLookup::Hit(hit) = self.checked_lookup(artifact, &key, true)? {
            *input = hit.into_owned();
            return Ok(CachePublication::AlreadyPresent);
        }
        let Some(path) = input.temporary.take() else {
            return Err(CacheError::DownloadProvenance {
                reason: "cache publication requires temporary ownership",
            });
        };
        if input.verification.bytes_processed() > self.options.max_artifact_bytes {
            input.temporary = Some(path);
            return Err(CacheError::Integrity {
                key: key.to_string(),
                source: VerificationError::SizeLimitExceeded {
                    limit: self.options.max_artifact_bytes,
                },
            });
        }
        match publish(path, &self.directory.join(key.to_string())) {
            Ok(()) => {
                // Keep the original write-exclusion handle alive behind independent readers.
                let reader = regular_file(&self.directory.join(key.to_string()))?;
                let guard = std::sync::Arc::new(std::mem::replace(&mut input.file, reader));
                let mut protected = self
                    .protected
                    .lock()
                    .map_err(|_| CacheError::OwnershipUnavailable)?;
                protected.insert(key.to_string(), std::sync::Arc::downgrade(&guard));
                input.guard = Some(guard);
                tracing::debug!(
                    bytes_copied = 0u64,
                    bytes_hashed = 0u64,
                    "Owned artifact published by move"
                );
                Ok(CachePublication::Published)
            }
            Err((error, path)) => {
                let cross_device = error.kind() == io::ErrorKind::CrossesDevices;
                input.temporary = Some(path);
                if error.kind() == io::ErrorKind::AlreadyExists
                    && let CacheLookup::Hit(hit) = self.checked_lookup(artifact, &key, true)?
                {
                    *input = hit.into_owned();
                    return Ok(CachePublication::AlreadyPresent);
                }
                if !cross_device {
                    return Err(io_error("publish owned artifact", &self.directory, error));
                }
                let download = DownloadedArtifact::cache_copy(
                    input
                        .temporary
                        .take()
                        .ok_or(CacheError::DownloadProvenance {
                            reason: "missing temporary artifact",
                        })?,
                    input.verification.clone(),
                );
                let result = self.publish(artifact, &download, mode);
                if matches!(result, Ok(CachePublication::Published)) {
                    tracing::debug!(
                        bytes_copied = input.verification.bytes_processed(),
                        bytes_hashed = input.verification.bytes_processed(),
                        "Owned artifact published by verified copy"
                    );
                }
                input.temporary = Some(download.into_temp_path());
                result
            }
        }
    }

    /// Copy into an owned same-directory temporary file, verify those bytes,
    /// sync its contents, then publish without overwriting a concurrent winner.
    /// Borrowing preserves the download on cache failure and works across volumes.
    /// A pre-existing valid entry wins without recopying the download.
    pub fn publish(
        &self,
        artifact: &ArtifactPlan<'_>,
        download: &DownloadedArtifact,
        mode: CacheMode,
    ) -> Result<CachePublication, CacheError> {
        let key = match cache_key(artifact, mode) {
            Ok(key) => key,
            Err(reason) => return Ok(CachePublication::Bypassed(reason)),
        };
        match download.verification() {
            VerificationOutcome::Verified { algorithm, .. } if *algorithm == key.0.algorithm() => {}
            _ => {
                return Err(CacheError::DownloadProvenance {
                    reason: "requires a checked transfer using the current digest algorithm",
                });
            }
        }
        if matches!(
            self.checked_lookup(artifact, &key, false)?,
            CacheLookup::Hit(_)
        ) {
            return Ok(CachePublication::AlreadyPresent);
        }

        let path = self.directory.join(key.to_string());
        let mut input = regular_file(download.path())?;
        let mut temp = tempfile::Builder::new()
            .prefix(PARTIAL_PREFIX)
            .suffix(PARTIAL_SUFFIX)
            .rand_bytes(RANDOM_LENGTH)
            .tempfile_in(&self.directory)
            .map_err(|source| io_error("create partial in", &self.directory, source))?;
        let mut verifier =
            ArtifactVerifier::new(&artifact.verification, self.options.max_artifact_bytes);
        let mut buffer = [0u8; 64 * 1024];
        loop {
            // Read at most one byte beyond the cap to detect excess input.
            let remaining = self.options.max_artifact_bytes - verifier.bytes_processed();
            let length = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
            let count = match input.read(&mut buffer[..length]) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(source) => return Err(io_error("read download", download.path(), source)),
            };
            verifier
                .update(&buffer[..count])
                .map_err(|source| CacheError::Integrity {
                    key: key.to_string(),
                    source,
                })?;
            temp.write_all(&buffer[..count])
                .map_err(|source| io_error("write partial", temp.path(), source))?;
        }
        let outcome = verifier.finish().map_err(|source| CacheError::Integrity {
            key: key.to_string(),
            source,
        })?;
        if outcome.bytes_processed() != download.verification().bytes_processed() {
            return Err(CacheError::DownloadProvenance {
                reason: "download size changed after transfer",
            });
        }
        temp.as_file()
            .sync_all()
            .map_err(|source| io_error("sync partial", temp.path(), source))?;
        match temp.persist_noclobber(&path) {
            Ok(file) => {
                drop(file);
                tracing::debug!("Artifact cached");
                Ok(CachePublication::Published)
            }
            Err(error) => {
                let tempfile::PersistError {
                    error: source,
                    file,
                } = error;
                drop(file); // clean our losing partial, never the winner
                if source.kind() == io::ErrorKind::AlreadyExists {
                    return match self.checked_lookup(artifact, &key, false)? {
                        CacheLookup::Hit(_) => Ok(CachePublication::AlreadyPresent),
                        _ => Err(io_error("publish (winner disappeared)", &path, source)),
                    };
                }
                Err(io_error("publish", &path, source))
            }
        }
    }

    /// Explicit eviction, including a corrupt entry. Never follows links or
    /// recursively deletes. A concurrent lookup can miss and download again.
    pub fn remove(&self, key: &CacheKey) -> Result<bool, CacheError> {
        storage::directory(&self.directory)?;
        let path = self.directory.join(key.to_string());
        let Some(file) = entry_file(&path)? else {
            return Ok(false);
        };
        drop(file);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(io_error("remove entry", &path, source)),
        }
    }

    /// Recover only reserved partial names, with no active ArtifactCache lease.
    /// Completed entries and unrelated names are left alone. A process crash
    /// releases the OS lease even though its temporary files may remain.
    pub fn recover(root: &Path, max_entries: usize) -> Result<CacheRecovery, CacheError> {
        if max_entries == 0 {
            return Err(CacheError::InvalidRecoveryLimit);
        }
        let directory = layout(root)?;
        let _guard = lease(&directory, true)?;
        let mut entries =
            std::fs::read_dir(&directory).map_err(|source| io_error("scan", &directory, source))?;
        let mut report = CacheRecovery {
            scanned: 0,
            removed: 0,
            complete: true,
        };
        while report.scanned < max_entries {
            let Some(entry) = entries.next() else {
                return Ok(report);
            };
            let entry = entry.map_err(|source| io_error("scan", &directory, source))?;
            report.scanned += 1;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(random) = name
                .strip_prefix(PARTIAL_PREFIX)
                .and_then(|s| s.strip_suffix(PARTIAL_SUFFIX))
            else {
                continue;
            };
            if random.len() != RANDOM_LENGTH || !random.bytes().all(|b| b.is_ascii_alphanumeric()) {
                continue;
            }
            // Construct from our canonical directory, not a caller-supplied path.
            let path = directory.join(name);
            let file = regular_file(&path)?;
            drop(file);
            std::fs::remove_file(&path)
                .map_err(|source| io_error("remove partial", &path, source))?;
            report.removed += 1;
        }
        report.complete = entries
            .next()
            .transpose()
            .map_err(|source| io_error("scan", &directory, source))?
            .is_none();
        Ok(report)
    }
}

fn cache_key(artifact: &ArtifactPlan<'_>, mode: CacheMode) -> Result<CacheKey, CacheBypassReason> {
    if mode == CacheMode::Bypass {
        return Err(CacheBypassReason::Policy);
    }
    match &artifact.verification {
        ArtifactVerification::Verify { expected } => Ok(CacheKey(expected.clone())),
        ArtifactVerification::Unverified { reason } => Err(CacheBypassReason::Unverified(*reason)),
    }
}

#[cfg(test)]
mod owned_tests;
