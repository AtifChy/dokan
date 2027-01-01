//! Rebuildable search metadata, never installation authority. Per-bucket flat
//! postcard files permit independent recovery. Shared leases protect readers
//! from cache replacement. Writers publish header and rows via atomic rename.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    Budget, CatalogLimits, Located, SearchReport, Stamp, compile_query,
    metadata::{Fields, Reader},
    scan,
};
use crate::{
    BucketError, BucketRecord, BucketSource, BucketStore, Error, LocalBucket, layout::CACHE_DIR,
};

const SEARCH_DIR: &str = "search";
const DATABASE_EXTENSION: &str = "idx";
const LOCK_EXTENSION: &str = "lock";
const CORRUPT_PREFIX: &str = "corrupt-";
const MAX_QUARANTINED_DATABASES: usize = 4;
const TEMP_PREFIX: &str = ".idx-tmp-";
const MAGIC: &[u8; 8] = b"DOKANIDX";
const FORMAT_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 16 * 1024;
const MAX_DATABASE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ROW_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHE_ROWS: usize = 50_000;
const MAX_CATALOG_BYTES: usize = 128 * 1024 * 1024;
const MAX_BODY_BYTES: u64 = (MAX_CATALOG_BYTES + 32 * 1024 * 1024) as u64;
// Version 3 also records whether the indexed revision contains invalid manifests.
const INDEX_SCHEMA: u32 = 3;

/// Count quarantined search cache databases without modifying the cache directory.
pub(crate) fn count_search_quarantine(root: &Path) -> Result<usize, io::Error> {
    let dir = root.join(CACHE_DIR).join(SEARCH_DIR);
    let mut count = 0usize;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(CORRUPT_PREFIX))
        {
            count += 1;
        }
    }
    Ok(count)
}

/// Summary of quarantined `corrupt-*` search-cache files found during inspection.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct QuarantineSummary {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CatalogCacheStats {
    pub parsed: usize,
    pub reused: usize,
    pub removed: usize,
    pub hits: usize,
    pub rebuilds: usize,
    pub git_changed_paths: usize,
}
impl CatalogCacheStats {
    fn add(&mut self, other: Self) {
        self.parsed += other.parsed;
        self.reused += other.reused;
        self.removed += other.removed;
        self.hits += other.hits;
        self.rebuilds += other.rebuilds;
        self.git_changed_paths += other.git_changed_paths;
    }
}

/// Outcome of metadata maintenance without materialized package matches.
#[derive(Debug)]
pub struct SearchCacheMaintenance {
    pub stats: CatalogCacheStats,
    pub notices: Vec<String>,
    pub errors: Vec<Error>,
}

#[derive(Debug)]
pub struct CachedSearch {
    pub report: SearchReport,
    pub stats: CatalogCacheStats,
    /// Recoverable cache problems. Source search still reports its own errors.
    pub notices: Vec<String>,
}

/// Cache reconciliation boundaries. Warm hits emit no events.
#[derive(Debug)]
pub enum SearchCacheEvent<'a> {
    Started {
        bucket: &'a str,
    },
    Completed {
        bucket: &'a str,
        result: Result<&'a CatalogCacheStats, &'a SearchCacheError>,
    },
}

/// Return promptly without panicking. Events borrow metadata, never recipe contents.
pub type SearchCacheObserver = Arc<dyn Fn(SearchCacheEvent<'_>) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum SearchCacheError {
    #[error("search cache encoding failed: {0}")]
    Encoding(#[from] postcard::Error),
    #[error("cannot {operation} search cache '{}': {source}", dunce::simplified(path).display())]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("search cache is busy")]
    Busy,
    #[error("invalid search cache: {0}")]
    Invalid(&'static str),
    #[error("search cache limit exceeded: {0}")]
    Limit(&'static str),
    #[error("source changed while indexing '{}'. Retry the search", dunce::simplified(path).display())]
    SourceChanged { path: PathBuf },
    #[error("search metadata source failed: {0}")]
    Source(#[source] Error),
}
fn io_error(operation: &'static str, path: &Path, source: io::Error) -> SearchCacheError {
    SearchCacheError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}
fn recoverable(error: &SearchCacheError) -> bool {
    match error {
        SearchCacheError::Encoding(_) | SearchCacheError::Invalid(_) => true,
        SearchCacheError::Io { source, .. } => matches!(
            source.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

#[derive(Serialize, Deserialize)]
struct IndexState {
    schema: u32,
    directory: String,
    inventory: String,
    revision: Option<String>,
    count: usize,
    errors: usize,
}
#[derive(Serialize, Deserialize)]
struct Row {
    name: String,
    stamp: Stamp,
    metadata: Result<Fields, String>,
}

/// The same row decoding and allocation guards apply to queries and updates.
#[derive(Default)]
struct DecodeBudget {
    rows: usize,
    bytes: usize,
}

impl DecodeBudget {
    fn row(&mut self, key: &str, bytes: &[u8]) -> Result<Row, SearchCacheError> {
        self.rows += 1;
        self.bytes = self.bytes.saturating_add(bytes.len());
        if self.rows > MAX_CACHE_ROWS
            || self.bytes > MAX_CATALOG_BYTES
            || bytes.len() > MAX_ROW_BYTES
            || !relative_path(key)
        {
            return Err(SearchCacheError::Invalid("cache row limits/path exceeded"));
        }
        let row: Row = postcard::from_bytes(bytes)?;
        if !crate::package::valid_component(&row.name) || row.name != row.name.to_ascii_lowercase()
        {
            return Err(SearchCacheError::Invalid("invalid cached metadata"));
        }
        Ok(row)
    }
}
struct Snapshot<'a> {
    bucket: &'a LocalBucket,
    files: BTreeMap<String, &'a Located>,
    inventory: String,
    revision: Option<String>,
    git_root: Option<PathBuf>,
}
impl<'a> Snapshot<'a> {
    fn new(
        bucket: &'a LocalBucket,
        files: &'a [Located],
        record: &BucketRecord,
        store: &BucketStore,
    ) -> Result<Self, SearchCacheError> {
        let mut by_path = BTreeMap::new();
        let mut hash = Sha256::new();
        for file in files {
            let relative = file
                .location
                .path
                .strip_prefix(&bucket.directory)
                .map_err(|_| SearchCacheError::Invalid("source escaped its bucket"))?;
            let relative = relative
                .to_str()
                .ok_or(SearchCacheError::Invalid(
                    "non-UTF-8 source path is not cacheable",
                ))?
                .replace('\\', "/");
            if !relative_path(&relative) {
                return Err(SearchCacheError::Invalid("invalid relative source path"));
            }
            hash.update((relative.len() as u64).to_le_bytes());
            hash.update(relative.as_bytes());
            hash.update(file.stamp.bytes.to_le_bytes());
            for time in [file.stamp.modified, file.stamp.created] {
                hash.update([u8::from(time.is_some())]);
                if let Some(time) = time {
                    hash.update(time.to_le_bytes());
                }
            }
            by_path.insert(relative, file);
        }
        let git_root =
            matches!(record.source, BucketSource::Git { .. }).then(|| store.path(record));
        let revision = if let Some(root) = &git_root {
            let repo = git2::Repository::open(root)
                .map_err(|_| SearchCacheError::Invalid("cannot read bucket Git revision"))?;
            Some(
                repo.head()
                    .and_then(|head| head.peel_to_commit())
                    .map_err(|_| SearchCacheError::Invalid("cannot resolve bucket HEAD"))?
                    .id()
                    .to_string(),
            )
        } else {
            None
        };
        Ok(Self {
            bucket,
            files: by_path,
            inventory: hex::encode(hash.finalize()),
            revision,
            git_root,
        })
    }
    fn state(&self) -> Result<IndexState, SearchCacheError> {
        Ok(IndexState {
            schema: INDEX_SCHEMA,
            directory: self
                .bucket
                .directory
                .to_str()
                .ok_or(SearchCacheError::Invalid("non-UTF-8 bucket directory"))?
                .to_owned(),
            inventory: self.inventory.clone(),
            revision: self.revision.clone(),
            count: self.files.len(),
            errors: 0,
        })
    }
    fn current(&self, state: &IndexState) -> bool {
        state.schema == INDEX_SCHEMA
            && self.bucket.directory.to_str() == Some(&state.directory)
            && state.revision == self.revision
            && state.inventory == self.inventory
            && state.count == self.files.len()
            && self
                .files
                .values()
                .all(|file| file.stamp.modified.is_some())
    }
}

fn relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}
fn ordinary(path: &Path, directory: bool) -> Result<bool, SearchCacheError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io_error("inspect", path, error)),
    };
    if crate::fs_checks::is_link(&meta)
        || if directory {
            !meta.is_dir()
        } else {
            !meta.is_file()
        }
    {
        return Err(SearchCacheError::Io {
            operation: "inspect",
            path: path.to_owned(),
            source: io::Error::other("expected ordinary cache path without links/reparse points"),
        });
    }
    Ok(true)
}
fn database_file(path: &Path) -> Result<bool, SearchCacheError> {
    if !ordinary(path, false)? {
        return Ok(false);
    }
    let metadata =
        fs::metadata(path).map_err(|source| io_error("inspect database", path, source))?;
    if metadata.len() > MAX_DATABASE_BYTES {
        return Err(SearchCacheError::Limit("database exceeds 512 MiB"));
    }
    Ok(true)
}
/// Validate each parent before using the rebuildable search namespace under cache.
fn directory(store: &BucketStore, create: bool) -> Result<PathBuf, SearchCacheError> {
    if !ordinary(store.root(), true)? {
        return Err(SearchCacheError::Invalid("missing bucket root"));
    }
    let cache = store.root().join(CACHE_DIR);
    let path = cache.join(SEARCH_DIR);
    for directory in [&cache, &path] {
        if create {
            match fs::create_dir(directory) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(io_error("create directory", directory, error)),
            }
        }
        if !ordinary(directory, true)? {
            break;
        }
    }
    Ok(path)
}
fn lease(path: &Path, exclusive: bool) -> Result<File, SearchCacheError> {
    ordinary(path, false)?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| io_error("open lease", path, error))?;
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match result {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(SearchCacheError::Busy),
        Err(TryLockError::Error(error)) => Err(io_error("lock", path, error)),
    }
}
/// Open a flat index file and validate only its CRC-checked header prefix.
fn open_header(path: &Path) -> Result<(File, IndexState, u64), SearchCacheError> {
    let mut file = File::open(path).map_err(|error| io_error("open index", path, error))?;
    let file_len = file
        .metadata()
        .map_err(|error| io_error("inspect index", path, error))?
        .len();
    if file_len > MAX_DATABASE_BYTES {
        return Err(SearchCacheError::Limit("database exceeds 512 MiB"));
    }
    let mut prefix = [0_u8; 16];
    file.read_exact(&mut prefix)
        .map_err(|_| SearchCacheError::Invalid("truncated index header"))?;
    if &prefix[..8] != MAGIC {
        return Err(SearchCacheError::Invalid("invalid index magic"));
    }
    let version = u32::from_le_bytes(prefix[8..12].try_into().unwrap());
    if version != FORMAT_VERSION {
        return Err(SearchCacheError::Invalid("unsupported index format"));
    }
    let header_len = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize;
    if header_len == 0 || header_len > MAX_STATE_BYTES {
        return Err(SearchCacheError::Invalid("oversized state"));
    }
    let mut tail = vec![0_u8; header_len + 4];
    file.read_exact(&mut tail)
        .map_err(|_| SearchCacheError::Invalid("truncated index state"))?;
    let header_bytes = &tail[..header_len];
    let expected_crc = u32::from_le_bytes(tail[header_len..].try_into().unwrap());
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&prefix);
    hasher.update(header_bytes);
    if hasher.finalize() != expected_crc {
        return Err(SearchCacheError::Invalid("index header checksum mismatch"));
    }
    let state: IndexState = postcard::from_bytes(header_bytes)?;
    let body_len = file_len
        .checked_sub(16 + header_len as u64 + 4)
        .ok_or(SearchCacheError::Invalid("truncated index body"))?;
    Ok((file, state, body_len))
}

/// Read and CRC-verify the rows section following the header.
fn read_verified_body(file: &mut File, body_len: u64) -> Result<Vec<u8>, SearchCacheError> {
    if !(8..=MAX_BODY_BYTES).contains(&body_len) {
        return Err(SearchCacheError::Invalid("invalid index body length"));
    }
    let mut body = Vec::with_capacity(body_len as usize);
    file.take(body_len + 1)
        .read_to_end(&mut body)
        .map_err(|_| SearchCacheError::Invalid("failed reading index body"))?;
    if body.len() as u64 != body_len {
        return Err(SearchCacheError::Invalid("index body size changed"));
    }
    let expected_crc = u32::from_le_bytes(body[..4].try_into().unwrap());
    if crc32fast::hash(&body[4..]) != expected_crc {
        return Err(SearchCacheError::Invalid("index rows checksum mismatch"));
    }
    Ok(body)
}

/// Iterate length-prefixed `(key, encoded_row)` pairs from a verified rows section.
fn iter_records(body: &[u8]) -> Result<Vec<(&str, &[u8])>, SearchCacheError> {
    let count = u32::from_le_bytes(body[4..8].try_into().unwrap()) as usize;
    if count > MAX_CACHE_ROWS {
        return Err(SearchCacheError::Invalid("cache row limit exceeded"));
    }
    let mut cursor = &body[8..];
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        if cursor.len() < 4 {
            return Err(SearchCacheError::Invalid("truncated row key length"));
        }
        let key_len = u32::from_le_bytes(cursor[..4].try_into().unwrap()) as usize;
        cursor = &cursor[4..];
        if cursor.len() < key_len + 4 {
            return Err(SearchCacheError::Invalid("truncated row key"));
        }
        let key = std::str::from_utf8(&cursor[..key_len])
            .map_err(|_| SearchCacheError::Invalid("non-UTF-8 row key"))?;
        cursor = &cursor[key_len..];
        let val_len = u32::from_le_bytes(cursor[..4].try_into().unwrap()) as usize;
        cursor = &cursor[4..];
        if val_len > MAX_ROW_BYTES || cursor.len() < val_len {
            return Err(SearchCacheError::Invalid("invalid row value length"));
        }
        let value = &cursor[..val_len];
        cursor = &cursor[val_len..];
        records.push((key, value));
    }
    if !cursor.is_empty() {
        return Err(SearchCacheError::Invalid("unexpected trailing index bytes"));
    }
    Ok(records)
}

/// Read raw encoded rows so unchanged entries can be rewritten without re-encoding.
fn read_encoded_rows(
    file: &mut File,
    body_len: u64,
) -> Result<BTreeMap<String, (Row, Vec<u8>)>, SearchCacheError> {
    let body = read_verified_body(file, body_len)?;
    let mut rows = BTreeMap::new();
    let mut budget = DecodeBudget::default();
    for (key, value) in iter_records(&body)? {
        let row = budget.row(key, value)?;
        rows.insert(key.to_owned(), (row, value.to_vec()));
    }
    Ok(rows)
}

fn query(
    file: &mut File,
    body_len: u64,
    snapshot: &Snapshot<'_>,
    regex: Option<&Regex>,
) -> Result<SearchReport, SearchCacheError> {
    let body = read_verified_body(file, body_len)?;
    let mut report = SearchReport {
        matches: Vec::new(),
        errors: Vec::new(),
    };
    let mut budget = DecodeBudget::default();
    for (key, value) in iter_records(&body)? {
        let row = budget.row(key, value)?;
        let file = snapshot.files.get(key).ok_or(SearchCacheError::Invalid(
            "cache row outside source inventory",
        ))?;
        if row.name != file.location.id.name() || row.stamp != file.stamp {
            return Err(SearchCacheError::Invalid("cached row identity mismatch"));
        }
        match row.metadata {
            Err(message) => report.errors.push(Error::CachedSearchDiagnostic {
                package: file.location.id.to_string(),
                message,
            }),
            Ok(fields) => {
                if let Some(found) =
                    regex.and_then(|regex| fields.into_match(&file.location, regex))
                {
                    report.matches.push(found);
                }
            }
        }
    }
    if budget.rows != snapshot.files.len() {
        return Err(SearchCacheError::Invalid("cache row count mismatch"));
    }
    Ok(report)
}

/// Atomically serialize header and rows with separate CRC32 checksums.
fn write_index(
    path: &Path,
    state: &IndexState,
    entries: &[(&str, &[u8])],
) -> Result<(), SearchCacheError> {
    if entries.len() > MAX_CACHE_ROWS {
        return Err(SearchCacheError::Limit("cache row count"));
    }
    let header_bytes = postcard::to_allocvec(state)?;
    if header_bytes.is_empty() || header_bytes.len() > MAX_STATE_BYTES {
        return Err(SearchCacheError::Invalid("oversized state"));
    }
    let mut prefix = [0_u8; 16];
    prefix[..8].copy_from_slice(MAGIC);
    prefix[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    prefix[12..16].copy_from_slice(&(header_bytes.len() as u32).to_le_bytes());
    let mut header_hasher = crc32fast::Hasher::new();
    header_hasher.update(&prefix);
    header_hasher.update(&header_bytes);
    let header_crc = header_hasher.finalize();

    let mut total_row_bytes = 0_usize;
    let mut rows_hasher = crc32fast::Hasher::new();
    let count_bytes = (entries.len() as u32).to_le_bytes();
    rows_hasher.update(&count_bytes);
    for (key, value) in entries {
        total_row_bytes = total_row_bytes.saturating_add(value.len());
        if value.len() > MAX_ROW_BYTES {
            return Err(SearchCacheError::Limit("encoded row bytes"));
        }
        if total_row_bytes > MAX_CATALOG_BYTES {
            return Err(SearchCacheError::Limit("encoded catalog bytes"));
        }
        rows_hasher.update(&(key.len() as u32).to_le_bytes());
        rows_hasher.update(key.as_bytes());
        rows_hasher.update(&(value.len() as u32).to_le_bytes());
        rows_hasher.update(value);
    }
    let rows_crc = rows_hasher.finalize();

    let parent = path
        .parent()
        .ok_or(SearchCacheError::Invalid("index path missing parent"))?;
    let mut temp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(parent)
        .map_err(|error| io_error("create temp index", path, error))?;
    let write_result = (|| -> io::Result<()> {
        let mut writer = io::BufWriter::new(temp.as_file_mut());
        writer.write_all(&prefix)?;
        writer.write_all(&header_bytes)?;
        writer.write_all(&header_crc.to_le_bytes())?;
        writer.write_all(&rows_crc.to_le_bytes())?;
        writer.write_all(&count_bytes)?;
        for (key, value) in entries {
            writer.write_all(&(key.len() as u32).to_le_bytes())?;
            writer.write_all(key.as_bytes())?;
            writer.write_all(&(value.len() as u32).to_le_bytes())?;
            writer.write_all(value)?;
        }
        writer.flush()?;
        Ok(())
    })();
    write_result.map_err(|error| io_error("write index", path, error))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| io_error("sync index", path, error))?;
    temp.persist(path)
        .map_err(|error| io_error("replace index", path, error.error))?;
    Ok(())
}

fn git_changes(snapshot: &Snapshot<'_>, previous: &IndexState) -> Option<BTreeSet<String>> {
    let root = snapshot.git_root.as_ref()?;
    if previous.revision == snapshot.revision {
        return Some(BTreeSet::new());
    }
    let repo = git2::Repository::open(root).ok()?;
    let old = repo
        .find_commit(git2::Oid::from_str(previous.revision.as_ref()?).ok()?)
        .ok()?
        .tree()
        .ok()?;
    let new = repo
        .find_commit(git2::Oid::from_str(snapshot.revision.as_ref()?).ok()?)
        .ok()?
        .tree()
        .ok()?;
    let diff = repo.diff_tree_to_tree(Some(&old), Some(&new), None).ok()?;
    let canonical = root.canonicalize().ok()?;
    let directory = snapshot.bucket.directory.strip_prefix(&canonical).ok()?;
    let mut changed = BTreeSet::new();
    for delta in diff.deltas() {
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(path) = file
                .path()
                .and_then(|path| path.strip_prefix(directory).ok())
                .and_then(Path::to_str)
            {
                changed.insert(path.replace('\\', "/"));
            }
        }
    }
    Some(changed)
}

fn parse(file: &Located, reader: &mut Reader) -> Result<Row, SearchCacheError> {
    let metadata = match reader.read(&file.location.path) {
        Ok(fields) => Ok(fields),
        Err(error) if matches!(error, Error::Json(_) | Error::ManifestTooLarge { .. }) => {
            Err(error.to_string())
        }
        Err(error) => return Err(SearchCacheError::Source(error)),
    };
    let after = fs::symlink_metadata(&file.location.path)
        .map_err(|error| io_error("recheck source", &file.location.path, error))?;
    if !after.is_file() || crate::fs_checks::is_link(&after) || super::stamp(&after) != file.stamp {
        return Err(SearchCacheError::SourceChanged {
            path: file.location.path.clone(),
        });
    }
    Ok(Row {
        name: file.location.id.name().to_owned(),
        stamp: file.stamp.clone(),
        metadata,
    })
}

fn rebuild(
    path: &Path,
    snapshot: &Snapshot<'_>,
    regex: Option<&Regex>,
    reader: &mut Reader,
    quarantine: bool,
) -> Result<(SearchReport, CatalogCacheStats), SearchCacheError> {
    if quarantine && ordinary(path, false)? {
        let quarantine = tempfile::Builder::new()
            .prefix(CORRUPT_PREFIX)
            .tempfile_in(path.parent().unwrap())
            .map_err(|error| io_error("reserve quarantine", path, error))?
            .into_temp_path();
        fs::rename(path, &quarantine)
            .map_err(|error| io_error("quarantine corrupt database", path, error))?;
        quarantine
            .keep()
            .map_err(|error| io_error("retain quarantine", path, error.error))?;
        let _ = prune_quarantine_in(
            path.parent().unwrap(),
            None,
            MAX_QUARANTINED_DATABASES,
            std::time::SystemTime::now(),
        );
    }
    let (previous, mut previous_rows) = if database_file(path)? {
        let (mut file, previous, body_len) = open_header(path)?;
        let compatible = previous.schema == INDEX_SCHEMA
            && snapshot.bucket.directory.to_str() == Some(previous.directory.as_str());
        let rows = if compatible {
            read_encoded_rows(&mut file, body_len)?
        } else {
            BTreeMap::new()
        };
        (Some(previous), rows)
    } else {
        (None, BTreeMap::new())
    };
    let compatible = previous.as_ref().is_some_and(|previous| {
        previous.schema == INDEX_SCHEMA
            && snapshot.bucket.directory.to_str() == Some(previous.directory.as_str())
    });
    let changed = previous
        .as_ref()
        .filter(|_| compatible)
        .and_then(|previous| git_changes(snapshot, previous));
    let revision_changed = previous
        .as_ref()
        .is_some_and(|previous| previous.revision != snapshot.revision);
    let mut stats = CatalogCacheStats {
        rebuilds: usize::from(!compatible),
        git_changed_paths: changed.as_ref().map_or(0, BTreeSet::len),
        ..Default::default()
    };
    let mut report = SearchReport {
        matches: Vec::new(),
        errors: Vec::new(),
    };
    let mut error_count = 0;
    let mut final_rows: Vec<(String, Vec<u8>)> = Vec::with_capacity(snapshot.files.len());
    for (key, file) in &snapshot.files {
        let previous = previous_rows.remove(key);
        let reusable = previous.as_ref().is_some_and(|(row, _)| {
            row.name == file.location.id.name()
                && row.stamp == file.stamp
                && row.stamp.modified.is_some()
        }) && !changed.as_ref().is_some_and(|paths| paths.contains(key))
            && !(revision_changed && changed.is_none());
        let (row, encoded) = if reusable {
            stats.reused += 1;
            previous.expect("reusable row was removed")
        } else {
            let row = parse(file, reader)?;
            let encoded = postcard::to_allocvec(&row)?;
            if encoded.len() > MAX_ROW_BYTES {
                return Err(SearchCacheError::Limit("encoded row bytes"));
            }
            stats.parsed += 1;
            (row, encoded)
        };
        if let Err(message) = &row.metadata {
            error_count += 1;
            report.errors.push(Error::CachedSearchDiagnostic {
                package: file.location.id.to_string(),
                message: message.clone(),
            });
        }
        if let Some(regex) = regex
            && let Ok(fields) = row.metadata
            && let Some(found) = fields.into_match(&file.location, regex)
        {
            report.matches.push(found);
        }
        final_rows.push((key.clone(), encoded));
    }
    stats.removed = previous_rows.len();
    let final_entries: Vec<(&str, &[u8])> = final_rows
        .iter()
        .map(|(key, bytes)| (key.as_str(), bytes.as_slice()))
        .collect();
    let mut state = snapshot.state()?;
    state.errors = error_count;
    write_index(path, &state, &final_entries)?;
    Ok((report, stats))
}

/// Return warm rows silently, or bracket the bounded writer attempt with cache observations.
fn cached(
    store: &BucketStore,
    snapshot: &Snapshot<'_>,
    regex: Option<&Regex>,
    reader: &mut Reader,
    notify: Option<&SearchCacheObserver>,
) -> Result<(SearchReport, CatalogCacheStats), SearchCacheError> {
    let directory = directory(store, true)?;
    let path = directory.join(format!("{}.{DATABASE_EXTENSION}", snapshot.bucket.name));
    let lease_path = directory.join(format!("{}.{LOCK_EXTENSION}", snapshot.bucket.name));
    let shared = lease(&lease_path, false)?;
    let read = (|| {
        if !database_file(&path)? {
            return Ok(None);
        }
        let (mut file, state, body_len) = open_header(&path)?;
        if snapshot.current(&state) {
            return query(&mut file, body_len, snapshot, regex).map(Some);
        }
        Ok(None)
    })();
    let quarantine = match read {
        Ok(Some(report)) => {
            return Ok((
                report,
                CatalogCacheStats {
                    hits: 1,
                    reused: snapshot.files.len(),
                    ..Default::default()
                },
            ));
        }
        Ok(None) => false,
        Err(error) if recoverable(&error) => true,
        Err(error) => return Err(error),
    };
    drop(shared);
    if let Some(notify) = notify {
        notify(SearchCacheEvent::Started {
            bucket: &snapshot.bucket.name,
        });
    }
    let result = (|| {
        let _exclusive = lease(&lease_path, true)?;
        database_file(&path)?;
        match rebuild(&path, snapshot, regex, reader, quarantine) {
            Err(error) if !quarantine && recoverable(&error) => {
                rebuild(&path, snapshot, regex, reader, true)
            }
            result => result,
        }
    })();
    if let Some(notify) = notify {
        notify(SearchCacheEvent::Completed {
            bucket: &snapshot.bucket.name,
            result: result.as_ref().map(|(_, stats)| stats),
        });
    }
    result
}

/// Reuse a validated managed index without walking manifests after a clean Git refresh.
fn indexed_revision(store: &BucketStore, record: &BucketRecord) -> Option<CatalogCacheStats> {
    let BucketSource::Git { .. } = &record.source else {
        return None;
    };
    if !crate::package::valid_component(&record.name) {
        return None;
    }
    let revision = record.revision.as_deref()?;
    // Snapshot identity uses the manifest directory, including a modern bucket/ child.
    let repository = store
        .repository_from_records(std::slice::from_ref(record))
        .ok()?;
    let indexed_directory = repository.buckets().first()?.directory().to_str()?;
    let cache_directory = directory(store, false).ok()?;
    let path = cache_directory.join(format!("{}.{}", record.name, DATABASE_EXTENSION));
    if !database_file(&path).ok()? {
        return None;
    }
    let _lease = lease(
        &cache_directory.join(format!("{}.{}", record.name, LOCK_EXTENSION)),
        false,
    )
    .ok()?;
    let (_file, state, body_len) = open_header(&path).ok()?;
    if body_len < 8
        || state.schema != INDEX_SCHEMA
        || state.directory != indexed_directory
        || state.revision.as_deref() != Some(revision)
        || state.errors != 0
        || state.count > MAX_CACHE_ROWS
    {
        return None;
    }
    Some(CatalogCacheStats {
        reused: state.count,
        hits: 1,
        ..Default::default()
    })
}

fn run(
    store: &BucketStore,
    selected: Option<&str>,
    query: Option<&str>,
    limits: CatalogLimits,
    notify: Option<&SearchCacheObserver>,
    maintenance: bool,
) -> Result<CachedSearch, BucketError> {
    let _span = tracing::info_span!("catalog_search", refresh = selected.is_some()).entered();
    tracing::info!("Searching buckets");
    let regex = if maintenance {
        None
    } else {
        Some(compile_query(query)?)
    };
    let mut records = store.list()?;
    if let Some(name) = selected {
        records.retain(|record| record.name.eq_ignore_ascii_case(name));
        if records.is_empty() {
            return Err(Error::UnknownBucket {
                name: name.to_owned(),
            }
            .into());
        }
    }
    let repository = store.repository_from_records(&records)?;
    let mut result = CachedSearch {
        report: SearchReport {
            matches: Vec::new(),
            errors: Vec::new(),
        },
        stats: Default::default(),
        notices: Vec::new(),
    };
    let mut budget = Budget::default();
    let mut reader = Reader::new(limits.max_manifest_bytes);
    for (bucket, record) in repository.buckets.iter().zip(&records) {
        let _bucket_span = tracing::debug_span!("catalog_bucket", bucket = %bucket.name).entered();
        let inventory_started = Instant::now();
        let files = scan(bucket, limits, &mut budget, false)?;
        let snapshot = Snapshot::new(bucket, &files, record, store);
        tracing::debug!(
            files = files.len(),
            elapsed_ms = inventory_started.elapsed().as_secs_f64() * 1000.0,
            "Search inventory ready"
        );
        let cache_started = Instant::now();
        let cached = snapshot
            .and_then(|snapshot| cached(store, &snapshot, regex.as_ref(), &mut reader, notify));
        match cached {
            Ok((mut report, stats)) => {
                tracing::debug!(
                    elapsed_ms = cache_started.elapsed().as_secs_f64() * 1000.0,
                    parsed = stats.parsed,
                    reused = stats.reused,
                    hits = stats.hits,
                    rebuilds = stats.rebuilds,
                    "Search index ready"
                );
                result.stats.add(stats);
                result.report.matches.append(&mut report.matches);
                result.report.errors.append(&mut report.errors);
            }
            Err(SearchCacheError::Source(error @ Error::CatalogLimit { .. })) => {
                return Err(error.into());
            }
            Err(error) => {
                tracing::debug!("Search cache unavailable, scanning metadata");
                result.notices.push(format!(
                    "search cache unavailable for {}. Reading metadata directly: {error}",
                    bucket.name
                ));
                for file in files {
                    let package = file.location.id.to_string();
                    match reader.read(&file.location.path).map(|fields| {
                        regex
                            .as_ref()
                            .and_then(|regex| fields.into_match(&file.location, regex))
                    }) {
                        Ok(Some(found)) => result.report.matches.push(found),
                        Ok(None) => (),
                        Err(error @ Error::CatalogLimit { .. }) => return Err(error.into()),
                        Err(error) => result.report.errors.push(Error::PackageManifest {
                            package,
                            source: Box::new(error),
                        }),
                    }
                }
            }
        }
    }
    if let Some(regex) = &regex {
        super::sort_matches(&mut result.report.matches, regex);
    }
    tracing::info!(
        matches = result.report.matches.len(),
        errors = result.report.errors.len(),
        "Search complete"
    );
    Ok(result)
}

impl BucketStore {
    /// Searches derived metadata. Unchanged searches open no recipe files.
    /// No Git fetch, process or recipe execution occurs. Filesystem inventory
    /// (size/modified/created time) catches ordinary local edits. It is a cache
    /// invalidation heuristic, not a cryptographic local-tamper guarantee.
    pub fn search_cached(
        &self,
        query: Option<&str>,
        limits: CatalogLimits,
    ) -> Result<CachedSearch, BucketError> {
        run(self, None, query, limits, None, false)
    }
    /// Reconcile one registered index through the ordinary warm-cache and repair paths.
    pub fn refresh_search_cache(
        &self,
        name: &str,
        limits: CatalogLimits,
    ) -> Result<CachedSearch, BucketError> {
        self.refresh_search_cache_observed(name, limits, None)
    }

    /// Observe actual reconciliation before its writer work. Warm checks remain silent.
    pub fn refresh_search_cache_observed(
        &self,
        name: &str,
        limits: CatalogLimits,
        notify: Option<SearchCacheObserver>,
    ) -> Result<CachedSearch, BucketError> {
        run(self, Some(name), None, limits, notify.as_ref(), false)
    }
    /// Reconcile metadata and diagnostics without allocating package search results.
    pub fn maintain_search_cache(
        &self,
        name: &str,
        limits: CatalogLimits,
    ) -> Result<SearchCacheMaintenance, BucketError> {
        self.maintain_search_cache_observed(name, limits, None)
    }

    /// Observe actual maintenance while retaining the ordinary repair and fallback paths.
    pub fn maintain_search_cache_observed(
        &self,
        name: &str,
        limits: CatalogLimits,
        notify: Option<SearchCacheObserver>,
    ) -> Result<SearchCacheMaintenance, BucketError> {
        let result = run(self, Some(name), None, limits, notify.as_ref(), true)?;
        Ok(SearchCacheMaintenance {
            stats: result.stats,
            notices: result.notices,
            errors: result.report.errors,
        })
    }

    /// Reuse a clean managed Git index when its revision matches a successful update.
    pub fn maintain_search_cache_after_update(
        &self,
        record: &BucketRecord,
        limits: CatalogLimits,
    ) -> Result<SearchCacheMaintenance, BucketError> {
        self.maintain_search_cache_after_update_observed(record, limits, None)
    }

    /// Observe real reconciliation work while keeping unchanged Git index hits silent.
    pub fn maintain_search_cache_after_update_observed(
        &self,
        record: &BucketRecord,
        limits: CatalogLimits,
        notify: Option<SearchCacheObserver>,
    ) -> Result<SearchCacheMaintenance, BucketError> {
        if let Some(stats) = indexed_revision(self, record) {
            return Ok(SearchCacheMaintenance {
                stats,
                notices: Vec::new(),
                errors: Vec::new(),
            });
        }
        self.maintain_search_cache_observed(&record.name, limits, notify)
    }

    /// Unregistering a bucket excludes it immediately. Cleanup only touches its
    /// validated owned cache filename, never the recipe source or quarantine.
    pub fn remove_search_cache(&self, name: &str) -> Result<(), SearchCacheError> {
        if !crate::package::valid_component(name) {
            return Err(SearchCacheError::Invalid("invalid bucket name"));
        }
        if !ordinary(self.root(), true)? {
            return Ok(());
        }
        let directory = directory(self, false)?;
        if !ordinary(&directory, true)? {
            return Ok(());
        }
        let name = name.to_ascii_lowercase();
        let _guard = lease(&directory.join(format!("{name}.{LOCK_EXTENSION}")), true)?;
        let path = directory.join(format!("{name}.{DATABASE_EXTENSION}"));
        if ordinary(&path, false)? {
            fs::remove_file(&path).map_err(|error| io_error("remove", &path, error))?;
        }
        Ok(())
    }

    /// Count quarantined search-cache files and their total size without mutating storage.
    pub fn inspect_search_cache_quarantine(&self) -> Result<QuarantineSummary, SearchCacheError> {
        if !ordinary(self.root(), true)? {
            return Ok(QuarantineSummary::default());
        }
        let dir = directory(self, false)?;
        if !ordinary(&dir, true)? {
            return Ok(QuarantineSummary::default());
        }
        let mut summary = QuarantineSummary::default();
        for entry in fs::read_dir(&dir).map_err(|error| io_error("read", &dir, error))? {
            let entry = entry.map_err(|error| io_error("read", &dir, error))?;
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|text| text.starts_with(CORRUPT_PREFIX))
            {
                continue;
            }
            let path = entry.path();
            if !ordinary(&path, false)? {
                continue;
            }
            let meta =
                fs::symlink_metadata(&path).map_err(|error| io_error("read", &path, error))?;
            summary.files += 1;
            summary.bytes = summary.bytes.saturating_add(meta.len());
        }
        Ok(summary)
    }

    /// Prune aged or excess quarantined search-cache files using the current clock.
    pub fn prune_search_cache_quarantine(
        &self,
        max_age: Option<std::time::Duration>,
        max_files: usize,
    ) -> Result<usize, SearchCacheError> {
        self.prune_search_cache_quarantine_at(max_age, max_files, std::time::SystemTime::now())
    }

    /// Prune aged or excess quarantined search-cache files relative to an explicit timestamp.
    pub fn prune_search_cache_quarantine_at(
        &self,
        max_age: Option<std::time::Duration>,
        max_files: usize,
        now: std::time::SystemTime,
    ) -> Result<usize, SearchCacheError> {
        if !ordinary(self.root(), true)? {
            return Ok(0);
        }
        let directory = directory(self, false)?;
        if !ordinary(&directory, true)? {
            return Ok(0);
        }
        prune_quarantine_in(&directory, max_age, max_files, now)
    }
}

/// Remove aged and excess `corrupt-*` files without touching live index or lock files.
fn prune_quarantine_in(
    directory: &Path,
    max_age: Option<std::time::Duration>,
    max_files: usize,
    now: std::time::SystemTime,
) -> Result<usize, SearchCacheError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory).map_err(|error| io_error("read", directory, error))? {
        let entry = entry.map_err(|error| io_error("read", directory, error))?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        if !text.starts_with(CORRUPT_PREFIX) {
            continue;
        }
        let path = entry.path();
        if !ordinary(&path, false)? {
            continue;
        }
        let modified = fs::symlink_metadata(&path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .unwrap_or(now);
        entries.push((text.to_owned(), path, modified));
    }

    let mut removed = 0usize;
    let mut retained = Vec::new();
    for (name, path, modified) in entries {
        let expired =
            max_age.is_some_and(|age| now.duration_since(modified).unwrap_or_default() > age);
        if expired {
            fs::remove_file(&path).map_err(|error| io_error("remove", &path, error))?;
            removed += 1;
        } else {
            retained.push((name, path, modified));
        }
    }

    if retained.len() > max_files {
        retained.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
        let drop_count = retained.len() - max_files;
        for (_, path, _) in retained.into_iter().take(drop_count) {
            fs::remove_file(&path).map_err(|error| io_error("remove", &path, error))?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_changes_during_reconciliation_do_not_quarantine_a_valid_database() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("recipes");
        fs::create_dir(&source).unwrap();
        let file = source.join("a.json");
        fs::write(&file, br#"{"version":"1"}"#).unwrap();
        let store = BucketStore::new(fixture.path().join("dokan"));
        store
            .add("main", BucketSource::Local { path: source })
            .unwrap();
        store.search_cached(None, CatalogLimits::default()).unwrap();
        // Force reconciliation with a known inventory, then mutate the source
        // after discovery but before reading it. No timing-dependent race.
        fs::write(&file, br#"{"version":"inventory before the edit"}"#).unwrap();
        let records = store.list().unwrap();
        let repository = store.repository_from_records(&records).unwrap();
        let bucket = &repository.buckets[0];
        let files = scan(
            bucket,
            CatalogLimits::default(),
            &mut Budget::default(),
            false,
        )
        .unwrap();
        let snapshot = Snapshot::new(bucket, &files, &records[0], &store).unwrap();
        let path = store.root().join("cache/search/main.idx");
        let before = {
            let (_, state, _) = open_header(&path).unwrap();
            postcard::to_allocvec(&state).unwrap()
        };
        fs::write(
            &file,
            br#"{"version":"changed between discovery and read"}"#,
        )
        .unwrap();
        let result = cached(
            &store,
            &snapshot,
            Some(&compile_query(None).unwrap()),
            &mut Reader::new(1024),
            None,
        );
        assert!(matches!(
            result,
            Err(SearchCacheError::SourceChanged { .. })
        ));
        let (_, state, _) = open_header(&path).unwrap();
        let after = postcard::to_allocvec(&state).unwrap();
        assert_eq!(after, before);
        assert!(
            !fs::read_dir(path.parent().unwrap())
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(CORRUPT_PREFIX))
        );
        assert_eq!(
            store
                .search_cached(None, CatalogLimits::default())
                .unwrap()
                .report
                .matches[0]
                .version,
            "changed between discovery and read"
        );
    }

    #[test]
    fn database_size_guard_is_distinct_from_row_size_and_accepts_the_boundary() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("cache.idx");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_ROW_BYTES as u64 + 1).unwrap();
        assert!(database_file(&path).unwrap());
        file.set_len(MAX_DATABASE_BYTES).unwrap();
        assert!(database_file(&path).unwrap());
        file.set_len(MAX_DATABASE_BYTES + 1).unwrap();
        assert!(matches!(
            database_file(&path),
            Err(SearchCacheError::Limit(_))
        ));
    }
}
