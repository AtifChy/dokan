//! Rebuildable checked and unverified artifact storage in an explicitly owned directory.
//!
//! All methods perform blocking filesystem/hash work. Callers must bound their
//! blocking workers and keep this directory private. Published blobs are never
//! edited in place. This is not installed state or an installation transaction.

mod storage;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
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
const INDEX_FILE: &str = ".index.json";
const INDEX_LOCK: &str = ".index.lock";
const INDEX_SCHEMA: u32 = 1;
const INDEX_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_INDEX_ENTRIES: usize = 100_000;
const UNVERIFIED_DIR: &str = "unverified";
const UNVERIFIED_INDEX_FILE: &str = ".unverified-index.json";
const UNVERIFIED_INDEX_SCHEMA: u32 = 1;

/// A digest identifies bytes independently of package, URL, headers or filename.
/// Legacy MD5/SHA-1 retain their existing verification strength, not SHA-256's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey(ExpectedDigest);

impl CacheKey {
    pub fn from_requirement(requirement: &ArtifactVerification) -> Option<Self> {
        requirement.expected_digest().cloned().map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CacheReference {
    pub app: String,
    pub version: String,
    pub filename: String,
}

/// Summary of cache references, files and bytes removed in one operation.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CacheRemoval {
    pub references: usize,
    pub files: usize,
    pub bytes: u64,
    pub per_app: BTreeMap<String, AppCacheRemoval>,
}

/// Per-app cache removal counts for named cache clearing output.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AppCacheRemoval {
    pub references: usize,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: String,
    pub bytes: u64,
    pub references: Vec<CacheReference>,
}

/// A download retained without a manifest digest. These entries are never cache hits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedCacheEntry {
    pub key: String,
    pub app: String,
    pub version: String,
    pub filename: String,
    pub bytes: u64,
    pub reason: UnverifiedReason,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct UnverifiedCacheRecord {
    reference: CacheReference,
    bytes: u64,
    reason: UnverifiedReason,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UnverifiedCacheIndex {
    schema: u32,
    entries: BTreeMap<String, UnverifiedCacheRecord>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheIndex {
    schema: u32,
    entries: BTreeMap<String, Vec<CacheReference>>,
}

impl CacheIndex {
    /// Enforce the same cardinality limits before publication and after decoding.
    fn within_limits(&self) -> bool {
        self.entries.len() <= MAX_INDEX_ENTRIES
            && self
                .entries
                .values()
                .all(|refs| refs.len() <= MAX_INDEX_ENTRIES)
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheRetentionPolicy {
    pub max_total_bytes: Option<u64>,
    pub max_age: Option<std::time::Duration>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CachePruneReport {
    pub scanned: usize,
    pub removed_files: usize,
    pub removed_bytes: u64,
    pub removed_references: usize,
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
        let destination = self.directory.join(key.to_string());
        match publish(path, &destination) {
            Ok(()) => {
                let reader = regular_file(&destination)?;
                if !crate::owned_artifact::same_file(&input.file, &reader)
                    .map_err(|error| io_error("compare artifact identity", &destination, error))?
                {
                    return Err(CacheError::DownloadProvenance {
                        reason: "published file differs from the verified artifact",
                    });
                }
                // Keep the original write-exclusion handle alive behind independent readers.
                let mut protected = self
                    .protected
                    .lock()
                    .map_err(|_| CacheError::OwnershipUnavailable)?;
                let guard = std::sync::Arc::new(std::mem::replace(&mut input.file, reader));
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
                let temporary = input
                    .temporary
                    .take()
                    .ok_or(CacheError::DownloadProvenance {
                        reason: "missing temporary artifact",
                    })?;
                let result =
                    self.publish_from_path(artifact, &temporary, &input.verification, mode);
                if matches!(result, Ok(CachePublication::Published)) {
                    tracing::debug!(
                        bytes_copied = input.verification.bytes_processed(),
                        bytes_hashed = input.verification.bytes_processed(),
                        "Owned artifact published by verified copy"
                    );
                }
                input.temporary = Some(temporary);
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
        self.publish_from_path(artifact, download.path(), download.verification(), mode)
    }

    /// Copy and verify a borrowed temporary download path without cloning ownership wrappers.
    fn publish_from_path(
        &self,
        artifact: &ArtifactPlan<'_>,
        source_path: &Path,
        verification: &VerificationOutcome,
        mode: CacheMode,
    ) -> Result<CachePublication, CacheError> {
        let key = match cache_key(artifact, mode) {
            Ok(key) => key,
            Err(reason) => return Ok(CachePublication::Bypassed(reason)),
        };
        match verification {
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
        let mut input = regular_file(source_path)?;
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
                Err(source) => return Err(io_error("read download", source_path, source)),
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
        if outcome.bytes_processed() != verification.bytes_processed() {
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

    /// Retain a completed unverified transfer separately from digest-addressed cache blobs.
    pub fn publish_unverified(
        &self,
        reference: CacheReference,
        reason: UnverifiedReason,
        download: &DownloadedArtifact,
    ) -> Result<(), CacheError> {
        if !valid_reference(&reference)
            || download.filename() != reference.filename
            || !matches!(
                download.verification(),
                VerificationOutcome::Unverified {
                    reason: actual,
                    ..
                } if *actual == reason
            )
        {
            return Err(CacheError::DownloadProvenance {
                reason: "unverified download identity or reason changed",
            });
        }
        let bytes = download.verification().bytes_processed();
        if bytes > self.options.max_artifact_bytes {
            return Err(CacheError::Integrity {
                key: unverified_key(&reference),
                source: VerificationError::SizeLimitExceeded {
                    limit: self.options.max_artifact_bytes,
                },
            });
        }

        let directory =
            unverified_directory(&self.directory, true)?.ok_or(CacheError::OwnershipUnavailable)?;
        let key = unverified_key(&reference);
        let path = directory.join(&key);
        let _index_guard = index_lock(&self.directory)?;
        drop(entry_file(&path)?);
        let mut input = regular_file(download.path())?;
        let mut temporary = tempfile::Builder::new()
            .prefix(PARTIAL_PREFIX)
            .suffix(PARTIAL_SUFFIX)
            .rand_bytes(RANDOM_LENGTH)
            .tempfile_in(&directory)
            .map_err(|source| io_error("create unverified partial", &directory, source))?;
        let mut buffer = [0u8; 64 * 1024];
        let mut copied = 0u64;
        loop {
            let count = input
                .read(&mut buffer)
                .map_err(|source| io_error("read unverified download", download.path(), source))?;
            if count == 0 {
                break;
            }
            copied = copied.saturating_add(count as u64);
            if copied > bytes || copied > self.options.max_artifact_bytes {
                return Err(CacheError::DownloadProvenance {
                    reason: "unverified download changed after transfer",
                });
            }
            temporary
                .write_all(&buffer[..count])
                .map_err(|source| io_error("write unverified partial", temporary.path(), source))?;
        }
        if copied != bytes {
            return Err(CacheError::DownloadProvenance {
                reason: "unverified download changed after transfer",
            });
        }
        temporary
            .as_file()
            .sync_all()
            .map_err(|source| io_error("sync unverified partial", temporary.path(), source))?;
        temporary
            .persist(&path)
            .map_err(|error| io_error("publish unverified download", &path, error.error))?;

        let mut index = read_unverified_index(&self.directory)?;
        index.entries.insert(
            key,
            UnverifiedCacheRecord {
                reference,
                bytes,
                reason,
            },
        );
        write_unverified_index(&self.directory, &index)
    }

    /// List retained unverified downloads. They are reported separately and never verified as hits.
    pub fn show_unverified(
        root: &Path,
        apps: &[String],
    ) -> Result<Vec<UnverifiedCacheEntry>, CacheError> {
        if root_missing(root)? {
            return Ok(Vec::new());
        }
        let directory = layout(root)?;
        let _guard = lease(&directory, false)?;
        let Some(files) = unverified_directory(&directory, false)? else {
            return Ok(Vec::new());
        };
        let _index_guard = index_lock(&directory)?;
        let index = read_unverified_index(&directory)?;
        let selected: BTreeSet<_> = apps.iter().map(|app| app.to_ascii_lowercase()).collect();
        let mut entries = Vec::new();
        for (key, record) in index.entries {
            if !selected.is_empty() && !selected.contains(&record.reference.app) {
                continue;
            }
            let Some(file) = entry_file(&files.join(&key))? else {
                continue;
            };
            let actual = file
                .metadata()
                .map_err(|source| io_error("inspect unverified entry", &files.join(&key), source))?
                .len();
            if actual != record.bytes {
                return Err(CacheError::DownloadProvenance {
                    reason: "retained unverified download size changed",
                });
            }
            entries.push(UnverifiedCacheEntry {
                key,
                app: record.reference.app,
                version: record.reference.version,
                filename: record.reference.filename,
                bytes: actual,
                reason: record.reason,
            });
        }
        entries.sort_by(|a, b| {
            (&a.app, &a.version, &a.filename).cmp(&(&b.app, &b.version, &b.filename))
        });
        Ok(entries)
    }

    /// Remove retained unverified downloads by app or clear the unverified area.
    pub fn remove_unverified_for_apps(
        root: &Path,
        apps: Option<&[String]>,
    ) -> Result<CacheRemoval, CacheError> {
        if root_missing(root)? {
            return Ok(CacheRemoval::default());
        }
        let directory = layout(root)?;
        let _guard = lease(&directory, true)?;
        let Some(files) = unverified_directory(&directory, false)? else {
            return Ok(CacheRemoval::default());
        };
        let _index_guard = index_lock(&directory)?;
        let mut index = read_unverified_index(&directory)?;
        let selected: BTreeSet<_> = apps
            .unwrap_or_default()
            .iter()
            .map(|app| app.to_ascii_lowercase())
            .collect();
        let keys: Vec<_> = index
            .entries
            .iter()
            .filter(|(_, record)| apps.is_none() || selected.contains(&record.reference.app))
            .map(|(key, _)| key.clone())
            .collect();
        let mut removal = CacheRemoval::default();
        for key in &keys {
            let Some(record) = index.entries.remove(key) else {
                continue;
            };
            let app = record.reference.app;
            removal.references += 1;
            removal.per_app.entry(app.clone()).or_default().references += 1;
            let path = files.join(key);
            if let Some(file) = entry_file(&path)? {
                let size = file
                    .metadata()
                    .map(|meta| meta.len())
                    .unwrap_or(record.bytes);
                drop(file);
                match fs::remove_file(&path) {
                    Ok(()) => {
                        removal.files += 1;
                        removal.bytes = removal.bytes.saturating_add(size);
                        let entry = removal.per_app.entry(app).or_default();
                        entry.files += 1;
                        entry.bytes = entry.bytes.saturating_add(size);
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(source) => return Err(io_error("remove unverified entry", &path, source)),
                }
            }
        }
        write_unverified_index(&directory, &index)?;
        Ok(removal)
    }

    /// Explicit eviction, including a corrupt entry. Never follows links or
    /// recursively deletes. A concurrent lookup can miss and download again.
    pub fn remove(&self, key: &CacheKey) -> Result<bool, CacheError> {
        storage::directory(&self.directory)?;
        let _index_guard = index_lock(&self.directory)?;
        let path = self.directory.join(key.to_string());
        let existed = if let Some(file) = entry_file(&path)? {
            drop(file);
            match fs::remove_file(&path) {
                Ok(()) => true,
                Err(source) if source.kind() == io::ErrorKind::NotFound => false,
                Err(source) => return Err(io_error("remove entry", &path, source)),
            }
        } else {
            false
        };
        let mut index = read_index(&self.directory)?;
        index.entries.remove(&key.to_string());
        write_index(&self.directory, &index)?;
        Ok(existed)
    }

    /// Associate a verified digest blob with the package version that used it.
    pub fn record_usage(
        &self,
        key: &CacheKey,
        reference: CacheReference,
    ) -> Result<(), CacheError> {
        if !valid_reference(&reference) {
            return Err(CacheError::UnsafePath {
                path: self.directory.join(INDEX_FILE),
                reason: "invalid cache ownership reference",
            });
        }
        let key = key.to_string();
        let path = self.directory.join(&key);
        let _guard = index_lock(&self.directory)?;
        if entry_file(&path)?.is_none() {
            return Ok(());
        }
        let mut index = read_index(&self.directory)?;
        let references = index.entries.entry(key).or_default();
        if references.contains(&reference) {
            return Ok(());
        }
        references.push(reference);
        references.sort_by(|a, b| {
            (&a.app, &a.version, &a.filename).cmp(&(&b.app, &b.version, &b.filename))
        });
        write_index(&self.directory, &index)
    }

    /// List cached app names without creating directories, leases, or modifying indexes.
    pub fn cached_apps_readonly(root: &Path) -> Result<BTreeSet<String>, CacheError> {
        let Some(directory) = storage::layout_if_present(root)? else {
            return Ok(BTreeSet::new());
        };
        let _guard = storage::shared_lease_if_present(&directory)?;
        let mut apps = BTreeSet::new();
        let index = read_index(&directory)?;
        for (key, references) in index.entries {
            if entry_file(&directory.join(&key))?.is_some() {
                for reference in references {
                    apps.insert(reference.app);
                }
            }
        }
        if let Some(files) = unverified_directory(&directory, false)? {
            let unverified = read_unverified_index(&directory)?;
            for (key, record) in unverified.entries {
                if entry_file(&files.join(&key))?.is_some() {
                    apps.insert(record.reference.app);
                }
            }
        }
        Ok(apps)
    }

    /// Read cache entries and filter by canonical package names.
    pub fn show(root: &Path, apps: &[String]) -> Result<Vec<CacheEntry>, CacheError> {
        if root_missing(root)? {
            return Ok(Vec::new());
        }
        let directory = layout(root)?;
        let _guard = lease(&directory, false)?;
        let index = read_index(&directory)?;
        let selected: BTreeSet<_> = apps.iter().map(|app| app.to_ascii_lowercase()).collect();
        let mut entries = Vec::new();
        for (key, references) in index.entries {
            let Some(file) = entry_file(&directory.join(&key))? else {
                continue;
            };
            let references: Vec<_> = references
                .into_iter()
                .filter(|reference| selected.is_empty() || selected.contains(&reference.app))
                .collect();
            if !references.is_empty() {
                entries.push(CacheEntry {
                    key,
                    bytes: file
                        .metadata()
                        .map_err(|source| io_error("inspect cache entry", &directory, source))?
                        .len(),
                    references,
                });
            }
        }
        if apps.is_empty() {
            let known: BTreeSet<_> = entries.iter().map(|entry| entry.key.clone()).collect();
            for entry in fs::read_dir(&directory)
                .map_err(|source| io_error("list cache", &directory, source))?
            {
                let entry = entry.map_err(|source| io_error("list cache", &directory, source))?;
                let Some(key) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !valid_cache_key(&key) || known.contains(&key) {
                    continue;
                }
                let path = directory.join(&key);
                if let Some(file) = entry_file(&path)? {
                    entries.push(CacheEntry {
                        key,
                        bytes: file
                            .metadata()
                            .map_err(|source| io_error("inspect cache entry", &directory, source))?
                            .len(),
                        references: Vec::new(),
                    });
                }
            }
        }
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(entries)
    }

    /// Count removable package references and unreferenced blobs without mutating storage.
    pub fn inspect_for_apps(
        root: &Path,
        apps: Option<&[String]>,
        keep_versions: Option<&BTreeMap<String, String>>,
    ) -> Result<CacheRemoval, CacheError> {
        let Some(directory) = storage::layout_if_present(root)? else {
            return Ok(CacheRemoval::default());
        };
        let _guard = storage::shared_lease_if_present(&directory)?;
        let index = read_index(&directory)?;
        let selected: BTreeSet<_> = apps
            .unwrap_or_default()
            .iter()
            .map(|app| app.to_ascii_lowercase())
            .collect();
        let mut removal = CacheRemoval::default();
        for (key, references) in &index.entries {
            let mut removed_apps = Vec::new();
            let mut kept = 0usize;
            for reference in references {
                let app_selected = apps.is_none() || selected.contains(&reference.app);
                let keep_active = keep_versions.is_some_and(|versions| {
                    versions
                        .get(&reference.app)
                        .is_some_and(|version| version == &reference.version)
                });
                if !app_selected || keep_active {
                    kept += 1;
                } else {
                    removed_apps.push(reference.app.as_str());
                }
            }
            for &app in &removed_apps {
                removal.references += 1;
                removal
                    .per_app
                    .entry(app.to_owned())
                    .or_default()
                    .references += 1;
            }
            if kept == 0
                && !removed_apps.is_empty()
                && let Some(file) = entry_file(&directory.join(key))?
            {
                let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                removal.files += 1;
                removal.bytes = removal.bytes.saturating_add(size);
                if let Some(&owner) = removed_apps.iter().min() {
                    let entry = removal.per_app.entry(owner.to_owned()).or_default();
                    entry.files += 1;
                    entry.bytes = entry.bytes.saturating_add(size);
                }
            }
        }
        if apps.is_none() {
            // Match full cache removal by including valid digest blobs absent from the index.
            for entry in fs::read_dir(&directory)
                .map_err(|source| io_error("list cache", &directory, source))?
            {
                let entry = entry.map_err(|source| io_error("list cache", &directory, source))?;
                let Some(key) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !valid_cache_key(&key) || index.entries.contains_key(&key) {
                    continue;
                }
                if let Some(file) = entry_file(&directory.join(&key))? {
                    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                    removal.files += 1;
                    removal.bytes = removal.bytes.saturating_add(size);
                }
            }
        }
        Ok(removal)
    }

    /// Remove selected package references, deleting blobs only after the final reference.
    pub fn remove_for_apps(
        root: &Path,
        apps: Option<&[String]>,
        keep_versions: Option<&BTreeMap<String, String>>,
    ) -> Result<CacheRemoval, CacheError> {
        if root_missing(root)? {
            return Ok(CacheRemoval::default());
        }
        let directory = layout(root)?;
        let _guard = lease(&directory, true)?;
        let mut index = read_index(&directory)?;
        let selected: BTreeSet<_> = apps
            .unwrap_or_default()
            .iter()
            .map(|app| app.to_ascii_lowercase())
            .collect();
        let mut removal = CacheRemoval::default();
        let keys: Vec<_> = index.entries.keys().cloned().collect();
        for key in keys {
            let Some(references) = index.entries.get_mut(&key) else {
                continue;
            };
            let mut removed_apps = Vec::new();
            references.retain(|reference| {
                let app_selected = apps.is_none() || selected.contains(&reference.app);
                let keep_active = keep_versions.is_some_and(|versions| {
                    versions
                        .get(&reference.app)
                        .is_some_and(|version| version == &reference.version)
                });
                let keep = !app_selected || keep_active;
                if !keep {
                    removed_apps.push(reference.app.clone());
                }
                keep
            });
            for app in &removed_apps {
                removal.references += 1;
                removal.per_app.entry(app.clone()).or_default().references += 1;
            }
            if references.is_empty() {
                index.entries.remove(&key);
                let path = directory.join(&key);
                if let Some(file) = entry_file(&path)? {
                    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                    drop(file);
                    match fs::remove_file(&path) {
                        Ok(()) => {
                            removal.files += 1;
                            removal.bytes = removal.bytes.saturating_add(size);
                            if let Some(owner) = removed_apps.iter().min() {
                                let entry = removal.per_app.entry(owner.clone()).or_default();
                                entry.files += 1;
                                entry.bytes = entry.bytes.saturating_add(size);
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                        Err(source) => return Err(io_error("remove entry", &path, source)),
                    }
                }
            }
        }
        if apps.is_none() {
            // Full cache removal also includes valid digest blobs predating the attribution index.
            for entry in fs::read_dir(&directory)
                .map_err(|source| io_error("list cache", &directory, source))?
            {
                let entry = entry.map_err(|source| io_error("list cache", &directory, source))?;
                let Some(key) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !valid_cache_key(&key) {
                    continue;
                }
                let path = directory.join(&key);
                if let Some(file) = entry_file(&path)? {
                    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                    drop(file);
                    fs::remove_file(&path)
                        .map_err(|source| io_error("remove entry", &path, source))?;
                    removal.files += 1;
                    removal.bytes = removal.bytes.saturating_add(size);
                }
            }
            index.entries.clear();
        }
        write_index(&directory, &index)?;
        Ok(removal)
    }

    /// Recover only reserved partial names, with no active ArtifactCache lease.
    /// Completed entries and unrelated names are left alone. A process crash
    /// releases the OS lease even though its temporary files may remain.
    /// Evict aged and over-quota cached blobs using the current system clock.
    pub fn prune(
        root: &Path,
        policy: CacheRetentionPolicy,
    ) -> Result<CachePruneReport, CacheError> {
        Self::prune_at(root, policy, std::time::SystemTime::now())
    }

    /// Evict aged blobs first, then oldest remaining blobs until total bytes fit the quota.
    pub fn prune_at(
        root: &Path,
        policy: CacheRetentionPolicy,
        now: std::time::SystemTime,
    ) -> Result<CachePruneReport, CacheError> {
        if root_missing(root)? {
            return Ok(CachePruneReport::default());
        }
        let Some(directory) = storage::layout_if_present(root)? else {
            return Ok(CachePruneReport::default());
        };
        let _guard = lease(&directory, true)?;
        let _index_guard = index_lock(&directory)?;

        struct Candidate {
            key: String,
            unverified: bool,
            path: PathBuf,
            bytes: u64,
            modified: std::time::SystemTime,
        }

        let mut candidates = Vec::new();
        let mut scan_dir = |dir: &Path, unverified: bool| -> Result<(), CacheError> {
            storage::directory(dir)?;
            for entry in fs::read_dir(dir).map_err(|source| io_error("read cache", dir, source))? {
                let entry = entry.map_err(|source| io_error("read cache entry", dir, source))?;
                let file_name = entry.file_name();
                let Some(key) = file_name.to_str() else {
                    continue;
                };
                if key == INDEX_FILE
                    || key == INDEX_LOCK
                    || key == storage::LEASE_FILE
                    || key == UNVERIFIED_INDEX_FILE
                    || (!unverified && key == UNVERIFIED_DIR)
                    || (key.starts_with(PARTIAL_PREFIX) && key.ends_with(PARTIAL_SUFFIX))
                {
                    continue;
                }
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path)
                    .map_err(|source| io_error("inspect cache entry", &path, source))?;
                if crate::fs_checks::is_link(&metadata) {
                    return Err(CacheError::UnsafePath {
                        path,
                        reason: "expected an ordinary cache file",
                    });
                }
                if !metadata.is_file() {
                    continue;
                }
                let modified = metadata.modified().unwrap_or(now);
                candidates.push(Candidate {
                    key: key.to_owned(),
                    unverified,
                    path,
                    bytes: metadata.len(),
                    modified,
                });
            }
            Ok(())
        };

        scan_dir(&directory, false)?;
        let unverified_dir = directory.join(UNVERIFIED_DIR);
        if fs::symlink_metadata(&unverified_dir).is_ok() {
            scan_dir(&unverified_dir, true)?;
        }

        let scanned = candidates.len();
        let mut evicted = Vec::new();
        let mut remaining = Vec::new();
        for candidate in candidates {
            let expired = policy.max_age.is_some_and(|max_age| {
                now.duration_since(candidate.modified).unwrap_or_default() > max_age
            });
            if expired {
                evicted.push(candidate);
            } else {
                remaining.push(candidate);
            }
        }

        if let Some(limit) = policy.max_total_bytes {
            let mut total: u64 = remaining
                .iter()
                .map(|c| c.bytes)
                .fold(0, u64::saturating_add);
            if total > limit {
                remaining.sort_by(|a, b| {
                    a.modified
                        .cmp(&b.modified)
                        .then_with(|| b.unverified.cmp(&a.unverified))
                        .then_with(|| a.key.cmp(&b.key))
                });
                for candidate in remaining {
                    if total <= limit {
                        break;
                    }
                    total = total.saturating_sub(candidate.bytes);
                    evicted.push(candidate);
                }
            }
        }

        if evicted.is_empty() {
            return Ok(CachePruneReport {
                scanned,
                ..Default::default()
            });
        }

        let mut checked_index = read_index(&directory)?;
        let mut unverified_index = if unverified_dir.is_dir() {
            Some(read_unverified_index(&unverified_dir)?)
        } else {
            None
        };
        let mut checked_dirty = false;
        let mut unverified_dirty = false;
        let mut report = CachePruneReport {
            scanned,
            ..Default::default()
        };

        for candidate in evicted {
            fs::remove_file(&candidate.path)
                .map_err(|source| io_error("remove cache entry", &candidate.path, source))?;
            report.removed_files += 1;
            report.removed_bytes = report.removed_bytes.saturating_add(candidate.bytes);
            if candidate.unverified {
                if let Some(index) = unverified_index.as_mut()
                    && index.entries.remove(&candidate.key).is_some()
                {
                    report.removed_references += 1;
                    unverified_dirty = true;
                }
            } else if let Some(refs) = checked_index.entries.remove(&candidate.key) {
                report.removed_references += refs.len();
                checked_dirty = true;
            }
        }

        if checked_dirty {
            write_index(&directory, &checked_index)?;
        }
        if unverified_dirty && let Some(index) = unverified_index.as_ref() {
            write_unverified_index(&unverified_dir, index)?;
        }
        Ok(report)
    }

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

fn unverified_key(reference: &CacheReference) -> String {
    use sha2::Digest as _;

    let mut digest = sha2::Sha256::new();
    digest.update(reference.app.as_bytes());
    digest.update([0]);
    digest.update(reference.version.as_bytes());
    digest.update([0]);
    digest.update(reference.filename.as_bytes());
    hex::encode(digest.finalize())
}

fn unverified_directory(directory: &Path, create: bool) -> Result<Option<PathBuf>, CacheError> {
    let path = directory.join(UNVERIFIED_DIR);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if crate::fs_checks::is_link(&metadata) || !metadata.is_dir() => {
            Err(CacheError::UnsafePath {
                path,
                reason: "expected an ordinary unverified cache directory",
            })
        }
        Ok(_) => {
            storage::directory(&path)?;
            Ok(Some(path))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::create_dir(&path) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(source) => {
                    return Err(io_error("create unverified cache", &path, source));
                }
            }
            storage::directory(&path)?;
            Ok(Some(path))
        }
        Err(source) => Err(io_error("inspect unverified cache", &path, source)),
    }
}

struct IndexOps {
    prefix: &'static str,
    inspect: &'static str,
    read: &'static str,
    parse: &'static str,
    create: &'static str,
    write: &'static str,
    publish: &'static str,
    oversized: &'static str,
}

const CHECKED_INDEX_OPS: IndexOps = IndexOps {
    prefix: ".dokan-cache-index-",
    inspect: "inspect cache index",
    read: "read cache index",
    parse: "parse cache index",
    create: "create cache index",
    write: "write cache index",
    publish: "publish cache index",
    oversized: "cache index exceeds size limit",
};

const UNVERIFIED_INDEX_OPS: IndexOps = IndexOps {
    prefix: ".dokan-unverified-index-",
    inspect: "inspect unverified cache index",
    read: "read unverified cache index",
    parse: "parse unverified cache index",
    create: "create unverified cache index",
    write: "write unverified cache index",
    publish: "publish unverified cache index",
    oversized: "unverified cache index exceeds size limit",
};

/// Read and decode a bounded JSON index file, returning None when absent.
fn read_json_index<T: serde::de::DeserializeOwned>(
    path: &Path,
    ops: &IndexOps,
) -> Result<Option<T>, CacheError> {
    let Some(mut file) = entry_file(path)? else {
        return Ok(None);
    };
    let length = file
        .metadata()
        .map_err(|source| io_error(ops.inspect, path, source))?
        .len();
    if length > INDEX_LIMIT {
        return Err(CacheError::UnsafePath {
            path: path.to_owned(),
            reason: ops.oversized,
        });
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.read_to_end(&mut bytes)
        .map_err(|source| io_error(ops.read, path, source))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| CacheError::Io {
            operation: ops.parse,
            path: path.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        })
}

/// Replace an index file atomically after enforcing the serialized byte limit.
fn write_json_index(
    directory: &Path,
    path: &Path,
    bytes: &[u8],
    ops: &IndexOps,
) -> Result<(), CacheError> {
    if bytes.len() as u64 > INDEX_LIMIT {
        return Err(CacheError::UnsafePath {
            path: path.to_owned(),
            reason: ops.oversized,
        });
    }
    let mut temporary = tempfile::Builder::new()
        .prefix(ops.prefix)
        .suffix(".part")
        .rand_bytes(RANDOM_LENGTH)
        .tempfile_in(directory)
        .map_err(|source| io_error(ops.create, directory, source))?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|source| io_error(ops.write, temporary.path(), source))?;
    temporary
        .persist(path)
        .map_err(|error| io_error(ops.publish, path, error.error))?;
    Ok(())
}

fn read_unverified_index(directory: &Path) -> Result<UnverifiedCacheIndex, CacheError> {
    let path = directory.join(UNVERIFIED_INDEX_FILE);
    let Some(index): Option<UnverifiedCacheIndex> = read_json_index(&path, &UNVERIFIED_INDEX_OPS)?
    else {
        return Ok(UnverifiedCacheIndex {
            schema: UNVERIFIED_INDEX_SCHEMA,
            entries: BTreeMap::new(),
        });
    };
    if index.schema != UNVERIFIED_INDEX_SCHEMA
        || index.entries.len() > MAX_INDEX_ENTRIES
        || index.entries.iter().any(|(key, record)| {
            key.len() != 64
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                || !valid_reference(&record.reference)
                || unverified_key(&record.reference) != *key
        })
    {
        return Err(CacheError::UnsafePath {
            path,
            reason: "invalid unverified cache index",
        });
    }
    Ok(index)
}

fn write_unverified_index(
    directory: &Path,
    index: &UnverifiedCacheIndex,
) -> Result<(), CacheError> {
    let path = directory.join(UNVERIFIED_INDEX_FILE);
    if index.entries.len() > MAX_INDEX_ENTRIES {
        return Err(CacheError::UnsafePath {
            path,
            reason: "unverified cache index exceeds size limit",
        });
    }
    let bytes = serde_json::to_vec(index).map_err(|source| CacheError::Io {
        operation: "serialize unverified cache index",
        path: path.clone(),
        source: io::Error::new(io::ErrorKind::InvalidData, source),
    })?;
    write_json_index(directory, &path, &bytes, &UNVERIFIED_INDEX_OPS)
}

fn index_lock(directory: &Path) -> Result<File, CacheError> {
    let path = directory.join(INDEX_LOCK);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if crate::fs_checks::is_link(&metadata) || !metadata.is_file() => {
            return Err(CacheError::UnsafePath {
                path,
                reason: "expected an ordinary cache index lock",
            });
        }
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(source) => return Err(io_error("inspect index lock", &path, source)),
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|source| io_error("open index lock", &path, source))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(CacheError::Busy { path }),
        Err(TryLockError::Error(source)) => Err(io_error("lock index", &path, source)),
    }
}

fn root_missing(root: &Path) -> Result<bool, CacheError> {
    match fs::symlink_metadata(root) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(source) => Err(io_error("inspect cache root", root, source)),
    }
}

fn read_index(directory: &Path) -> Result<CacheIndex, CacheError> {
    let path = directory.join(INDEX_FILE);
    let Some(index): Option<CacheIndex> = read_json_index(&path, &CHECKED_INDEX_OPS)? else {
        return Ok(CacheIndex {
            schema: INDEX_SCHEMA,
            entries: BTreeMap::new(),
        });
    };
    if index.schema != INDEX_SCHEMA
        || !index.within_limits()
        || index.entries.iter().any(|(key, references)| {
            !valid_cache_key(key)
                || references
                    .iter()
                    .any(|reference| !valid_reference(reference))
        })
    {
        return Err(CacheError::UnsafePath {
            path,
            reason: "invalid cache index",
        });
    }
    Ok(index)
}

fn write_index(directory: &Path, index: &CacheIndex) -> Result<(), CacheError> {
    let path = directory.join(INDEX_FILE);
    if !index.within_limits() {
        return Err(CacheError::UnsafePath {
            path,
            reason: "cache index exceeds entry limit",
        });
    }
    let bytes = serde_json::to_vec(index).map_err(|source| CacheError::Io {
        operation: "serialize cache index",
        path: path.clone(),
        source: io::Error::new(io::ErrorKind::InvalidData, source),
    })?;
    write_json_index(directory, &path, &bytes, &CHECKED_INDEX_OPS)
}

fn valid_cache_key(value: &str) -> bool {
    let Some((algorithm, digest)) = value.split_once('-') else {
        return false;
    };
    let expected_length = match algorithm {
        "md5" => crate::DigestAlgorithm::Md5,
        "sha1" => crate::DigestAlgorithm::Sha1,
        "sha256" => crate::DigestAlgorithm::Sha256,
        "sha512" => crate::DigestAlgorithm::Sha512,
        _ => return false,
    }
    .byte_len()
        * 2;
    digest.len() == expected_length
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_reference(reference: &CacheReference) -> bool {
    let Ok(package) = reference.app.parse::<crate::PackageSpec>() else {
        return false;
    };
    package.bucket().is_none()
        && package.name() == reference.app
        && !reference.version.is_empty()
        && !reference.filename.is_empty()
        && reference
            .filename
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'/' && byte != b'\\')
}

#[cfg(test)]
mod owned_tests;

#[cfg(test)]
mod readonly_tests {
    use super::*;

    /// Missing cache roots return empty without creating directories or leases.
    #[test]
    fn cached_apps_readonly_is_non_mutating_and_reads_indexed_entries() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing-cache");
        assert!(
            ArtifactCache::cached_apps_readonly(&missing)
                .unwrap()
                .is_empty()
        );
        assert!(!missing.exists());

        let empty = temp.path().join("empty-cache");
        fs::create_dir(&empty).unwrap();
        assert!(
            ArtifactCache::cached_apps_readonly(&empty)
                .unwrap()
                .is_empty()
        );
        assert!(!empty.join("artifacts").exists());

        let populated = temp.path().join("populated");
        fs::create_dir(&populated).unwrap();
        let cache = ArtifactCache::open(
            &populated,
            CacheOptions {
                max_artifact_bytes: 1024,
            },
        )
        .unwrap();
        let key = "sha256-".to_owned() + &"a".repeat(64);
        fs::write(cache.directory.join(&key), b"data").unwrap();
        let mut index = CacheIndex {
            schema: INDEX_SCHEMA,
            entries: BTreeMap::new(),
        };
        index.entries.insert(
            key,
            vec![CacheReference {
                app: "ripgrep".to_owned(),
                version: "14.0.0".to_owned(),
                filename: "rg.zip".to_owned(),
            }],
        );
        write_index(&cache.directory, &index).unwrap();

        let apps =
            ArtifactCache::cached_apps_readonly(temp.path().join("populated").as_path()).unwrap();
        assert_eq!(apps.into_iter().collect::<Vec<_>>(), ["ripgrep"]);
    }
}
