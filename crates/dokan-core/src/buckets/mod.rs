//! Persistent bucket registrations under an explicit, caller-owned dokan root.
//! Git work is blocking and only performed by explicit add/status/update/remove calls.
//! Listing/constructing repositories never synchronizes Git. Roots must be private and stable.

mod batch;
mod git;
mod progress;
mod refresh;
mod status;
mod storage;
mod transaction;
mod work;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use storage::Registry;

use crate::{CancellationToken, LocalRepository, package::valid_component};

pub const MAX_BUCKETS: usize = 256;
pub use batch::{BucketBatchEvent, BucketBatchObserver, BucketUpdateOptions, BucketUpdateResult};
pub use progress::{BucketEvent, BucketObserver};
pub use refresh::{
    SourceRefreshEntry, SourceRefreshEvent, SourceRefreshObserver, SourceRefreshOptions,
    SourceRefreshReport,
};
pub use status::BucketStatusResult;

use crate::layout::BUCKETS_DIR;
const CHECKOUT_DIR: &str = "checkout";

#[derive(Debug, Clone, Copy)]
pub struct BucketLimits {
    pub max_transfer_bytes: usize,
    pub max_transfer_objects: usize,
    pub max_checkout_entries: usize,
    pub max_checkout_bytes: u64,
    pub max_checkout_depth: usize,
    pub max_workspace_bytes: u64,
    /// Workspace inventory also has a hard ceiling of 1,100,000 entries.
    pub max_workspace_entries: usize,
    /// Workspace traversal also has a hard ceiling of 64 components.
    pub max_workspace_depth: usize,
}

impl Default for BucketLimits {
    fn default() -> Self {
        Self {
            max_transfer_bytes: 512 * 1024 * 1024,
            max_transfer_objects: 1_000_000,
            max_checkout_entries: 100_000,
            max_checkout_bytes: 256 * 1024 * 1024,
            max_checkout_depth: 32,
            max_workspace_bytes: 1024 * 1024 * 1024,
            max_workspace_entries: 1_100_000,
            max_workspace_depth: 64,
        }
    }
}

/// Snapshot of Scoop's known bucket names. No network lookup is performed.
/// Source: https://github.com/ScoopInstaller/Scoop/blob/master/buckets.json
pub const KNOWN_BUCKETS: &[(&str, &str)] = &[
    ("main", "https://github.com/ScoopInstaller/Main"),
    ("extras", "https://github.com/ScoopInstaller/Extras"),
    ("versions", "https://github.com/ScoopInstaller/Versions"),
    ("nirsoft", "https://github.com/ScoopInstaller/Nirsoft"),
    (
        "sysinternals",
        "https://github.com/ScoopInstaller/Sysinternals",
    ),
    ("php", "https://github.com/ScoopInstaller/PHP"),
    (
        "nerd-fonts",
        "https://github.com/matthewjberger/scoop-nerd-fonts",
    ),
    (
        "nonportable",
        "https://github.com/ScoopInstaller/Nonportable",
    ),
    ("java", "https://github.com/ScoopInstaller/Java"),
    ("games", "https://github.com/ScoopInstaller/Games"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BucketSource {
    /// HTTPS URL or local Git repository path, cloned into owned root.
    Git { repository: PathBuf },
    /// External directory, registered by reference and never deleted/refreshed.
    Local { path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BucketRecord {
    pub name: String,
    pub source: BucketSource,
    /// Last successful recorded Git revision. Local buckets have no revision.
    pub revision: Option<String>,
    /// UTC committer time of `revision`, not the refresh time. Unknown for local or older records.
    pub updated_at: Option<crate::Timestamp>,
    /// UTC time of the last successful Git clone or refresh. Local and older records use `None`.
    #[serde(default)]
    pub synced_at: Option<crate::Timestamp>,
}

#[derive(Debug, thiserror::Error)]
pub enum BucketError {
    #[error("bucket recovery required at '{}': {reason}", dunce::simplified(path).display())]
    Recovery { path: PathBuf, reason: &'static str },

    #[error("bucket operation failed: {operation}. Recovery also failed: {recovery}")]
    Rollback {
        #[source]
        operation: Box<BucketError>,
        recovery: Box<BucketError>,
    },
    #[error(transparent)]
    Source(#[from] crate::Error),

    #[error("could not {operation} '{}': {source}", dunce::simplified(path).display())]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid bucket registry '{}': {source}", dunce::simplified(path).display())]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("invalid bucket registry: {reason}")]
    InvalidRegistry { reason: &'static str },

    #[error("bucket storage path '{}' must be an ordinary {expected}", dunce::simplified(path).display())]
    UnsafePath {
        path: PathBuf,
        expected: &'static str,
    },

    #[error("another bucket operation is using '{}'", dunce::simplified(path).display())]
    Busy { path: PathBuf },

    #[error("bucket operation cancelled")]
    Cancelled,

    #[error("bucket '{name}' was selected more than once")]
    DuplicateUpdate { name: String },

    #[error("could not start bucket worker: {source}")]
    WorkerStart {
        #[source]
        source: std::io::Error,
    },

    #[error("bucket worker failed for '{name}'")]
    WorkerPanicked { name: String },

    #[error("bucket limit of {MAX_BUCKETS} exceeded")]
    Limit,

    #[error("unknown known-bucket name '{name}'; supply a repository or use 'bucket known'")]
    UnknownKnownBucket { name: String },

    #[error(
        "repository must be an HTTPS URL without credentials, or an existing local Git directory"
    )]
    InvalidRepository,

    #[error("bucket exceeds {resource} limit of {limit}")]
    GitLimit { resource: &'static str, limit: u64 },

    #[error("bucket tree has an unsupported link, submodule or object type")]
    UnsupportedTreeEntry,

    #[error("Git {operation} failed for bucket '{bucket}': {source}")]
    Git {
        bucket: String,
        operation: &'static str,
        #[source]
        source: git2::Error,
    },

    #[error("invalid commit timestamp for bucket '{bucket}': {source}")]
    CommitTime {
        bucket: String,
        #[source]
        source: crate::TimestampError,
    },

    #[error(
        "bucket '{name}' contains local changes or commits; preserve them outside the managed checkout before updating/removing it"
    )]
    Dirty { name: String },

    #[error("bucket '{name}' is a local directory; edit or refresh its source directly")]
    LocalUpdate { name: String },

    #[error("bucket '{bucket}' does not provide Git history for '{package}@{version}'")]
    HistoricalVersionUnavailable {
        bucket: String,
        package: String,
        version: String,
    },

    #[error("no historical manifest for '{package}@{version}' was found in bucket '{bucket}'")]
    HistoricalVersionNotFound {
        bucket: String,
        package: String,
        version: String,
    },

    #[error("historical manifest lookup exceeded the {limit}-commit limit")]
    HistoricalHistoryLimit { limit: usize },
}

/// Owns no global configuration and performs no work until a method is called.
#[derive(Debug)]
pub struct BucketStore {
    root: PathBuf,
    limits: BucketLimits,
}

/// Historical manifest resolved from a registered Git bucket with commit provenance.
#[derive(Debug)]
pub struct HistoricalManifest {
    pub bucket: String,
    pub path: PathBuf,
    pub revision: String,
    pub manifest: crate::LoadedManifest,
}

enum HistoryScan {
    Found {
        revision: String,
        manifest: Box<crate::LoadedManifest>,
    },
    Exhausted,
    LimitReached,
}

/// Walk bounded commit history for one manifest path and match its version string.
fn scan_history(
    bucket: &str,
    repo: &git2::Repository,
    relative: &Path,
    package_name: &str,
    version: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<HistoryScan, BucketError> {
    let mut walk = repo.revwalk().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read history",
        source,
    })?;
    walk.push_head().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read history",
        source,
    })?;
    walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "sort history",
            source,
        })?;

    let mut last_miss = None;
    for (index, oid) in walk.enumerate() {
        check_cancelled(cancel)?;
        let oid = oid.map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "walk history",
            source,
        })?;
        if index == limit {
            return Ok(HistoryScan::LimitReached);
        }
        let commit = repo.find_commit(oid).map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read historical commit",
            source,
        })?;
        let tree = commit.tree().map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read historical tree",
            source,
        })?;
        let Ok(entry) = tree.get_path(relative) else {
            last_miss = None;
            continue;
        };
        if entry.kind() != Some(git2::ObjectType::Blob) {
            last_miss = None;
            continue;
        }
        if last_miss == Some(entry.id()) {
            continue;
        }
        let (size, kind) = repo
            .odb()
            .and_then(|odb| odb.read_header(entry.id()))
            .map_err(|source| BucketError::Git {
                bucket: bucket.to_owned(),
                operation: "inspect historical manifest",
                source,
            })?;
        if kind != git2::ObjectType::Blob || size as u64 > crate::MAX_MANIFEST_BYTES {
            last_miss = Some(entry.id());
            continue;
        }
        let blob = repo
            .find_blob(entry.id())
            .map_err(|source| BucketError::Git {
                bucket: bucket.to_owned(),
                operation: "read historical manifest",
                source,
            })?;
        let manifest = match crate::LoadedManifest::from_slice(package_name, blob.content()) {
            Ok(manifest) => manifest,
            Err(_) => {
                last_miss = Some(entry.id());
                continue;
            }
        };
        if manifest.manifest().version == version {
            return Ok(HistoryScan::Found {
                revision: oid.to_string(),
                manifest: Box::new(manifest),
            });
        }
        last_miss = Some(entry.id());
    }
    Ok(HistoryScan::Exhausted)
}

/// Read-only health summary for registered buckets and pending transactions.
#[derive(Debug, Default)]
pub(crate) struct BucketHealthReport {
    pub transaction_error: Option<String>,
    pub registry_error: Option<String>,
    pub bucket_count: usize,
    pub broken_local: Vec<(String, String)>,
    pub dirty_git: Vec<(String, String)>,
}

impl BucketStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            limits: BucketLimits::default(),
        }
    }

    pub fn with_limits(root: impl Into<PathBuf>, limits: BucketLimits) -> Self {
        Self {
            root: root.into(),
            limits,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Inspect bucket registry, transaction state, and checkout health without mutating storage.
    pub(crate) fn check_health_readonly(&self) -> BucketHealthReport {
        let mut report = BucketHealthReport::default();
        if let Err(error) = transaction::check_read(&self.root) {
            report.transaction_error = Some(error.to_string());
        }
        let records = match storage::read(&self.root) {
            Ok(registry) => registry.buckets,
            Err(error) => {
                report.registry_error = Some(error.to_string());
                return report;
            }
        };
        report.bucket_count = records.len();
        for record in &records {
            let path = self.path(record);
            match &record.source {
                BucketSource::Local { .. } => {
                    if let Err(error) = storage::directory(&path) {
                        report
                            .broken_local
                            .push((record.name.clone(), error.to_string()));
                    }
                }
                BucketSource::Git { .. } => match storage::directory(&path) {
                    Err(error) => {
                        report
                            .dirty_git
                            .push((record.name.clone(), error.to_string()));
                    }
                    Ok(()) => match path.canonicalize() {
                        Ok(canonical) => {
                            if let Err(error) = git::clean(&record.name, &canonical) {
                                report
                                    .dirty_git
                                    .push((record.name.clone(), error.to_string()));
                            }
                        }
                        Err(source) => {
                            report.dirty_git.push((
                                record.name.clone(),
                                io_error("resolve bucket checkout", &path, source).to_string(),
                            ));
                        }
                    },
                },
            }
        }
        report
    }

    /// Read registrations without repairing an unfinished checkout publication.
    pub fn list(&self) -> Result<Vec<BucketRecord>, BucketError> {
        transaction::check_read(&self.root)?;
        Ok(storage::read(&self.root)?.buckets)
    }

    /// Settle interrupted bucket transactions and abandoned work without fetching sources.
    pub fn recover(&self) -> Result<bool, BucketError> {
        let lease = storage::writer(&self.root)?;
        Ok(lease.recovered)
    }

    pub fn path(&self, bucket: &BucketRecord) -> PathBuf {
        match &bucket.source {
            BucketSource::Git { .. } => self.root.join(BUCKETS_DIR).join(&bucket.name),
            BucketSource::Local { path } => path.clone(),
        }
    }

    /// Explicit local readers only, no process/network work, even for Git buckets.
    pub fn repository(&self) -> Result<LocalRepository, BucketError> {
        self.repository_from_records(&self.list()?)
    }

    /// List discovered package identities from registered buckets without creating storage.
    pub fn package_ids_readonly(
        &self,
        bucket: Option<&str>,
        limits: crate::CatalogLimits,
    ) -> Result<Vec<crate::PackageId>, BucketError> {
        let mut records = self.list()?;
        if let Some(name) = bucket {
            records.retain(|record| record.name.eq_ignore_ascii_case(name));
        }
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let repository = self.repository_from_records(&records)?;
        Ok(repository.package_ids(limits)?)
    }

    /// Load an exact manifest version from the registered Git bucket's available history.
    pub fn load_version(
        &self,
        package: &crate::PackageSpec,
        version: &str,
    ) -> Result<crate::LoadedManifest, BucketError> {
        self.load_version_inner(package, version, false, &CancellationToken::new())
            .map(|historical| historical.manifest)
    }

    /// Resolve a historical manifest with commit provenance, deepening shallow HTTPS buckets if needed.
    pub fn load_historical_manifest(
        &self,
        package: &crate::PackageSpec,
        version: &str,
        cancel: &CancellationToken,
    ) -> Result<HistoricalManifest, BucketError> {
        self.load_version_inner(package, version, true, cancel)
    }

    /// Resolve a historical manifest locally and optionally deepen shallow Git buckets.
    fn load_version_inner(
        &self,
        package: &crate::PackageSpec,
        version: &str,
        fetch_if_shallow: bool,
        cancel: &CancellationToken,
    ) -> Result<HistoricalManifest, BucketError> {
        const HISTORY_LIMIT: usize = 10_000;
        const DEEPEN_STEPS: &[i32] = &[64, 256, 1024, 4096, 10_000];

        check_cancelled(cancel)?;
        // Locate first so missing packages or empty registries fail without a lock-file error.
        let initial_records = self.list()?;
        let initial_repo = self.repository_from_records(&initial_records)?;
        initial_repo.locate(package, &mut Default::default())?;

        let _lease = storage::status_lease(&self.root)?;
        let records = self.list()?;
        let repository = self.repository_from_records(&records)?;
        let location = repository.locate(package, &mut Default::default())?;
        let record = records
            .iter()
            .find(|record| record.name == location.id.bucket())
            .ok_or_else(|| BucketError::HistoricalVersionUnavailable {
                bucket: location.id.bucket().to_owned(),
                package: package.name().to_owned(),
                version: version.to_owned(),
            })?;
        if !matches!(record.source, BucketSource::Git { .. }) {
            return Err(BucketError::HistoricalVersionUnavailable {
                bucket: record.name.clone(),
                package: package.name().to_owned(),
                version: version.to_owned(),
            });
        }

        let bucket_path = self.path(record);
        storage::directory(&bucket_path)?;
        let bucket_path = bucket_path
            .canonicalize()
            .map_err(|source| io_error("resolve bucket history", &bucket_path, source))?;
        let relative =
            location
                .path
                .strip_prefix(&bucket_path)
                .map_err(|_| BucketError::UnsafePath {
                    path: location.path.clone(),
                    expected: "manifest inside its registered bucket",
                })?;
        let repo = git::open(&record.name, &bucket_path)?;
        match scan_history(
            &record.name,
            &repo,
            relative,
            package.name(),
            version,
            HISTORY_LIMIT,
            cancel,
        )? {
            HistoryScan::Found { revision, manifest } => {
                return Ok(HistoricalManifest {
                    bucket: record.name.clone(),
                    path: location.path,
                    revision,
                    manifest: *manifest,
                });
            }
            HistoryScan::LimitReached => {
                return Err(BucketError::HistoricalHistoryLimit {
                    limit: HISTORY_LIMIT,
                });
            }
            HistoryScan::Exhausted => {}
        }

        if fetch_if_shallow && repo.is_shallow() {
            for &depth in DEEPEN_STEPS {
                check_cancelled(cancel)?;
                if !git::deepen_history(&record.name, &repo, depth, self.limits, cancel)? {
                    break;
                }
                match scan_history(
                    &record.name,
                    &repo,
                    relative,
                    package.name(),
                    version,
                    HISTORY_LIMIT,
                    cancel,
                )? {
                    HistoryScan::Found { revision, manifest } => {
                        return Ok(HistoricalManifest {
                            bucket: record.name.clone(),
                            path: location.path,
                            revision,
                            manifest: *manifest,
                        });
                    }
                    HistoryScan::LimitReached => {
                        return Err(BucketError::HistoricalHistoryLimit {
                            limit: HISTORY_LIMIT,
                        });
                    }
                    HistoryScan::Exhausted => {
                        if !repo.is_shallow() {
                            break;
                        }
                    }
                }
            }
        }

        Err(BucketError::HistoricalVersionNotFound {
            bucket: record.name.clone(),
            package: package.name().to_owned(),
            version: version.to_owned(),
        })
    }

    /// Retain failed registrations as unavailable entries rather than reading stale checkout data.
    pub fn repository_with_unavailable(
        &self,
        unavailable: &[String],
    ) -> Result<LocalRepository, BucketError> {
        let mut repository = LocalRepository::new();
        for record in self.list()? {
            if unavailable
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&record.name))
            {
                repository.add_unavailable_bucket(&record.name)?;
            } else {
                if matches!(record.source, BucketSource::Git { .. }) {
                    storage::directory(&self.root.join(BUCKETS_DIR))?;
                    storage::directory(&self.path(&record))?;
                }
                repository.add_bucket(&record.name, self.path(&record))?;
            }
        }
        Ok(repository)
    }

    pub(crate) fn repository_from_records(
        &self,
        records: &[BucketRecord],
    ) -> Result<LocalRepository, BucketError> {
        let mut repo = LocalRepository::new();
        for record in records {
            let path = self.path(record);
            if matches!(record.source, BucketSource::Git { .. }) {
                storage::directory(&self.root.join(BUCKETS_DIR))?;
                storage::directory(&path)?;
            }
            repo.add_bucket(&record.name, path)?;
        }
        Ok(repo)
    }

    /// Add a bundled known bucket with ordinary failure cleanup.
    pub fn add_known(&self, name: &str) -> Result<BucketRecord, BucketError> {
        self.add_known_observed(name, &CancellationToken::new(), None)
    }

    /// Add a known bucket with caller-controlled cooperative cancellation.
    pub fn add_known_with_cancel(
        &self,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<BucketRecord, BucketError> {
        self.add_known_observed(name, cancel, None)
    }

    /// Add a known bucket and route live clone observations to the caller.
    pub fn add_known_observed(
        &self,
        name: &str,
        cancel: &CancellationToken,
        notify: Option<BucketObserver>,
    ) -> Result<BucketRecord, BucketError> {
        check_cancelled(cancel)?;
        let canonical = name.to_ascii_lowercase();
        let (_, url) = KNOWN_BUCKETS
            .iter()
            .find(|(n, _)| *n == canonical)
            .ok_or_else(|| BucketError::UnknownKnownBucket {
                name: name.to_owned(),
            })?;
        self.add_observed(
            name,
            BucketSource::Git {
                repository: url.into(),
            },
            cancel,
            notify,
        )
    }

    /// Add a local reference or validated managed clone under the writer lease.
    pub fn add(&self, name: &str, source: BucketSource) -> Result<BucketRecord, BucketError> {
        self.add_observed(name, source, &CancellationToken::new(), None)
    }

    /// Cancel preparation before publication, then finish the short registry commit without interruption.
    pub fn add_with_cancel(
        &self,
        name: &str,
        source: BucketSource,
        cancel: &CancellationToken,
    ) -> Result<BucketRecord, BucketError> {
        self.add_observed(name, source, cancel, None)
    }

    /// Add a managed clone and route live transfer observations to the caller.
    pub fn add_observed(
        &self,
        name: &str,
        source: BucketSource,
        cancel: &CancellationToken,
        notify: Option<BucketObserver>,
    ) -> Result<BucketRecord, BucketError> {
        check_cancelled(cancel)?;
        let name = checked_name(name)?;
        let _span = tracing::info_span!("bucket_add", bucket = %name).entered();
        tracing::info!(
            managed = matches!(&source, BucketSource::Git { .. }),
            "Adding bucket"
        );
        let lease = storage::writer(&self.root)?;
        transaction::available(&lease.root, &name)?;
        let mut registry = storage::read(&lease.root)?;
        if registry.buckets.iter().any(|b| b.name == name) {
            return Err(crate::Error::DuplicateBucket { name }.into());
        }
        if registry.buckets.len() >= MAX_BUCKETS {
            return Err(BucketError::Limit);
        }

        let (source, revision, updated_at, staged) = match source {
            BucketSource::Local { path } => {
                let path = path
                    .canonicalize()
                    .map_err(|e| io_error("resolve local bucket", &path, e))?;
                let mut repo = LocalRepository::new();
                repo.add_bucket(&name, &path)?;
                (BucketSource::Local { path }, None, None, None)
            }
            BucketSource::Git { repository } => {
                let repository = git::source(repository)?;
                let destination = lease.root.join(BUCKETS_DIR).join(&name);
                storage::absent(&destination)?;

                let temp = tempfile::Builder::new()
                    .prefix(work::ADD_PREFIX)
                    .rand_bytes(work::RANDOM_LENGTH)
                    .tempdir_in(&lease.temp)
                    .map_err(|e| io_error("stage bucket", &destination, e))?;
                let checkout = temp.path().join(CHECKOUT_DIR);
                git::clone(
                    &name,
                    &repository,
                    &checkout,
                    self.limits,
                    cancel,
                    notify.as_ref(),
                )?;

                let (revision, updated_at) = git::head_metadata(&name, &checkout)?;
                let mut reader = LocalRepository::new();
                reader.add_bucket(&name, &checkout)?;

                check_cancelled(cancel)?;
                (
                    BucketSource::Git { repository },
                    Some(revision),
                    Some(updated_at),
                    Some(temp),
                )
            }
        };

        // Managed preparation checks cancellation before entering journaled publication.
        // Local references have no checkout publication and can still be cancelled here.
        if staged.is_none() {
            check_cancelled(cancel)?;
        }
        let record = BucketRecord {
            name,
            source,
            revision,
            updated_at,
            synced_at: staged.is_some().then(crate::Timestamp::now),
        };
        if let Some(candidate) = staged {
            transaction::publish(
                &lease,
                &mut registry,
                None,
                Some(record.clone()),
                Some(candidate),
                self.limits,
            )?;
        } else {
            registry.buckets.push(record.clone());
            storage::save(&lease, &registry)?;
        }

        tracing::info!("Bucket added");
        Ok(record)
    }

    pub fn update(&self, name: &str) -> Result<BucketRecord, BucketError> {
        self.update_observed(name, &CancellationToken::new(), None)
    }

    /// Refresh cooperatively through validation, then finish checkout and registry publication together.
    pub fn update_observed(
        &self,
        name: &str,
        cancel: &CancellationToken,
        notify: Option<BucketObserver>,
    ) -> Result<BucketRecord, BucketError> {
        check_cancelled(cancel)?;
        let observer = notify.map(|notify| {
            std::sync::Arc::new(move |event: BucketBatchEvent<'_>| {
                if let BucketBatchEvent::Progress { event, .. } = event {
                    notify(event);
                }
            }) as BucketBatchObserver
        });
        self.update_many_observed(
            &[name.to_owned()],
            BucketUpdateOptions {
                max_parallel_buckets: std::num::NonZeroUsize::MIN,
                ..BucketUpdateOptions::default()
            },
            cancel,
            observer,
        )?
        .into_iter()
        .next()
        .ok_or_else(|| BucketError::WorkerPanicked {
            name: name.to_owned(),
        })?
        .result
    }

    pub fn remove(&self, name: &str) -> Result<(), BucketError> {
        let name = checked_name(name)?;
        let _span = tracing::info_span!("bucket_remove", bucket = %name).entered();
        tracing::info!("Removing bucket");
        let lease = storage::writer(&self.root)?;
        transaction::available(&lease.root, &name)?;
        let mut registry = storage::read(&lease.root)?;
        let index = find(&registry, &name)?;

        if matches!(registry.buckets[index].source, BucketSource::Git { .. }) {
            let checkout = lease.root.join(BUCKETS_DIR).join(&name);
            storage::directory(&checkout)?;
            git::clean(&name, &checkout)?;

            let previous = registry.buckets[index].clone();
            transaction::publish(
                &lease,
                &mut registry,
                Some(previous),
                None,
                None,
                self.limits,
            )?;
        } else {
            registry.buckets.remove(index);
            storage::save(&lease, &registry)?;
        }

        tracing::info!("Bucket removed");
        Ok(())
    }
}

/// Stop preparation at explicit boundaries without leaving published bucket metadata.
fn check_cancelled(cancel: &CancellationToken) -> Result<(), BucketError> {
    if cancel.is_cancelled() {
        Err(BucketError::Cancelled)
    } else {
        Ok(())
    }
}

fn checked_name(name: &str) -> Result<String, BucketError> {
    if !valid_component(name) {
        return Err(crate::Error::InvalidBucketName {
            name: name.to_owned(),
        }
        .into());
    }
    Ok(name.to_ascii_lowercase())
}

fn find(registry: &Registry, name: &str) -> Result<usize, BucketError> {
    registry
        .buckets
        .iter()
        .position(|b| b.name == name)
        .ok_or_else(|| {
            crate::Error::UnknownBucket {
                name: name.to_owned(),
            }
            .into()
        })
}

fn io_error(operation: &'static str, path: &Path, source: std::io::Error) -> BucketError {
    BucketError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// Missing roots return no packages and must not be created.
    #[test]
    fn package_ids_readonly_handles_missing_root_and_bucket_filter() {
        let temp = tempfile::tempdir().unwrap();
        let missing_root = temp.path().join("missing");
        assert!(
            BucketStore::new(&missing_root)
                .package_ids_readonly(None, crate::CatalogLimits::default())
                .unwrap()
                .is_empty()
        );
        assert!(!missing_root.exists());

        let main_dir = temp.path().join("main");
        let extras_dir = temp.path().join("extras");
        fs::create_dir(&main_dir).unwrap();
        fs::create_dir(&extras_dir).unwrap();
        fs::write(main_dir.join("git.json"), br#"{}"#).unwrap();
        fs::write(main_dir.join("ripgrep.json"), br#"{}"#).unwrap();
        fs::write(extras_dir.join("vscode.json"), br#"{}"#).unwrap();

        let store = BucketStore::new(temp.path().join("root"));
        store
            .add("main", BucketSource::Local { path: main_dir })
            .unwrap();
        store
            .add("extras", BucketSource::Local { path: extras_dir })
            .unwrap();

        let mut all: Vec<_> = store
            .package_ids_readonly(None, crate::CatalogLimits::default())
            .unwrap()
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        all.sort();
        assert_eq!(all, ["extras/vscode", "main/git", "main/ripgrep"]);

        let mut filtered: Vec<_> = store
            .package_ids_readonly(Some("MAIN"), crate::CatalogLimits::default())
            .unwrap()
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        filtered.sort();
        assert_eq!(filtered, ["main/git", "main/ripgrep"]);

        assert!(
            store
                .package_ids_readonly(Some("missing"), crate::CatalogLimits::default())
                .unwrap()
                .is_empty()
        );
    }
}
