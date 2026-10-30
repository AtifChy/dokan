//! Registry replacement commits checkout transactions. Recovery never fetches or runs Git hooks.
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::{
    BucketError, BucketLimits, BucketRecord, BucketSource, CHECKOUT_DIR as CHECKOUT, checked_name,
    git, io_error, storage, work,
};
use crate::{
    CancellationToken,
    layout::{BUCKETS_DIR, STATE_DIR, TEMP_DIR},
};

const DIRECTORY: &str = "bucket-transactions";
const RETIRED: &str = "retired";
const JOURNAL_LIMIT: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    schema: u32,
    before: Option<BucketRecord>,
    after: Option<BucketRecord>,
    position: usize,
    candidate: Option<String>,
    old_digest: Option<String>,
    new_digest: Option<String>,
    limits: Limits,
    phase: Phase,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    bytes: u64,
    entries: usize,
    depth: usize,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Publishing,
    RollingBack,
    Committed,
    CleaningCommitted,
    CleaningRolledBack,
}

/// Retain the exact storage path when ownership or recovery validation fails.
fn failure(path: &Path, reason: &'static str) -> BucketError {
    BucketError::Recovery {
        path: path.to_owned(),
        reason,
    }
}

/// Keep recoverable checkout data outside disposable temporary cleanup.
fn parent(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(DIRECTORY)
}

/// Inventory ordinary files deterministically, bounding work before hashing or copying.
fn inventory(
    path: &Path,
    limits: &Limits,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, BucketError> {
    storage::directory(path)?;
    let mut pending = vec![PathBuf::new()];
    let mut entries = Vec::new();
    let mut bytes = 0u64;
    while let Some(relative) = pending.pop() {
        super::check_cancelled(cancel)?;
        if entries.len() >= limits.entries || relative.components().count() > limits.depth {
            return Err(failure(path, "workspace traversal limit exceeded"));
        }
        let target = path.join(&relative);
        let meta =
            storage::metadata(&target)?.ok_or_else(|| failure(&target, "workspace changed"))?;
        if meta.is_dir() {
            for entry in
                fs::read_dir(&target).map_err(|e| io_error("scan bucket workspace", &target, e))?
            {
                let entry = entry.map_err(|e| io_error("scan bucket workspace", &target, e))?;
                if pending.len() + entries.len() >= limits.entries {
                    return Err(failure(path, "workspace entry limit exceeded"));
                }
                pending.push(relative.join(entry.file_name()));
            }
        } else if meta.is_file() {
            bytes = bytes
                .checked_add(meta.len())
                .ok_or_else(|| failure(path, "workspace byte limit exceeded"))?;
            if bytes > limits.bytes {
                return Err(failure(path, "workspace byte limit exceeded"));
            }
        } else {
            return Err(failure(&target, "special file in bucket workspace"));
        }
        entries.push(relative);
    }
    entries.sort();
    Ok(entries)
}

/// Reject links and enforce workspace budgets even when no candidate needs publication.
pub(super) fn inspect(
    root: &Path,
    name: &str,
    value: BucketLimits,
    cancel: &CancellationToken,
) -> Result<(), BucketError> {
    inventory(&root.join(BUCKETS_DIR).join(name), &limits(value), cancel)?;
    Ok(())
}

/// Keep copied and independently verified fingerprints byte-for-byte compatible with journals.
fn hash_entry(hash: &mut Sha256, relative: &Path, meta: &fs::Metadata) {
    let name = relative.as_os_str().as_encoded_bytes();
    hash.update((name.len() as u64).to_le_bytes());
    hash.update(name);
    hash.update([u8::from(meta.is_file())]);
    if meta.is_file() {
        hash.update(meta.len().to_le_bytes());
    }
}

/// Fingerprint both Git metadata and checkout bytes so recovery preserves external edits.
fn digest(path: &Path, limits: &Limits) -> Result<String, BucketError> {
    fingerprint(path, limits, &CancellationToken::new())
}

/// Permit cancellation during private preparation without interrupting journal settlement.
fn fingerprint(
    path: &Path,
    limits: &Limits,
    cancel: &CancellationToken,
) -> Result<String, BucketError> {
    let started = Instant::now();
    let entries = inventory(path, limits, cancel)?;
    let count = entries.len();
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut total = 0u64;
    for relative in entries {
        super::check_cancelled(cancel)?;
        let target = path.join(&relative);
        let meta =
            storage::metadata(&target)?.ok_or_else(|| failure(&target, "workspace changed"))?;
        hash_entry(&mut hash, &relative, &meta);
        if meta.is_file() {
            let mut file =
                File::open(&target).map_err(|e| io_error("fingerprint bucket file", &target, e))?;
            loop {
                super::check_cancelled(cancel)?;
                let n = file
                    .read(&mut buffer)
                    .map_err(|e| io_error("fingerprint bucket file", &target, e))?;
                if n == 0 {
                    break;
                }
                total = total
                    .checked_add(n as u64)
                    .ok_or_else(|| failure(path, "workspace byte limit exceeded"))?;
                if total > limits.bytes {
                    return Err(failure(path, "workspace byte limit exceeded"));
                }
                hash.update(&buffer[..n]);
            }
        }
    }
    tracing::debug!(
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        entries = count,
        bytes = total,
        "Bucket workspace fingerprinted"
    );
    Ok(hex::encode(hash.finalize()))
}

/// Retain the operation's budgets for recovery, with fixed traversal safety ceilings.
fn limits(value: BucketLimits) -> Limits {
    Limits {
        bytes: value.max_workspace_bytes,
        entries: value.max_workspace_entries.min(1_100_000),
        depth: value.max_workspace_depth.min(64),
    }
}

/// Copy a complete private Git repository without hard links or out-of-tree object storage.
pub(super) fn prepare(
    root: &Path,
    name: &str,
    value: BucketLimits,
    cancel: &CancellationToken,
) -> Result<(TempDir, String), BucketError> {
    let started = Instant::now();
    let source = root.join(BUCKETS_DIR).join(name);
    git::clean(name, &source)?;
    let budget = limits(value);
    let directory = tempfile::Builder::new()
        .prefix(work::ADD_PREFIX)
        .rand_bytes(work::RANDOM_LENGTH)
        .tempdir_in(root.join(TEMP_DIR).join(BUCKETS_DIR))
        .map_err(|e| io_error("prepare bucket refresh", root, e))?;
    let destination = directory.path().join(CHECKOUT);
    fs::create_dir(&destination)
        .map_err(|e| io_error("create bucket candidate", &destination, e))?;
    let mut copied = 0u64;
    let mut hash = Sha256::new();
    let entries = inventory(&source, &budget, cancel)?;
    let count = entries.len();
    for relative in entries {
        super::check_cancelled(cancel)?;
        let input = source.join(&relative);
        let output = destination.join(&relative);
        let meta =
            storage::metadata(&input)?.ok_or_else(|| failure(&input, "workspace changed"))?;
        hash_entry(&mut hash, &relative, &meta);
        if relative.as_os_str().is_empty() {
            continue;
        }
        if meta.is_dir() {
            fs::create_dir(&output)
                .map_err(|e| io_error("create candidate directory", &output, e))?;
        } else {
            let count = copy_file(
                &input,
                &output,
                budget.bytes.saturating_sub(copied),
                cancel,
                &mut hash,
            )?;
            if count != meta.len() {
                return Err(failure(&source, "checkout changed during preparation"));
            }
            copied = copied.saturating_add(count);
            if copied > budget.bytes {
                return Err(failure(&source, "workspace byte limit exceeded"));
            }
            fs::set_permissions(&output, meta.permissions())
                .map_err(|e| io_error("preserve candidate permissions", &output, e))?;
        }
    }
    let initial = hex::encode(hash.finalize());
    if fingerprint(&destination, &budget, cancel)? != initial
        || fingerprint(&source, &budget, cancel)? != initial
    {
        return Err(failure(&source, "checkout changed during preparation"));
    }
    git::clean(name, &destination)?;
    tracing::debug!(
        bucket = name,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        entries = count,
        bytes = copied,
        "Bucket refresh prepared"
    );
    Ok((directory, initial))
}

/// Bound actual copied bytes and observe cancellation between fixed-size chunks.
fn copy_file(
    input: &Path,
    output: &Path,
    remaining: u64,
    cancel: &CancellationToken,
    hash: &mut Sha256,
) -> Result<u64, BucketError> {
    let mut reader = File::open(input).map_err(|e| io_error("read candidate source", input, e))?;
    let mut writer =
        File::create_new(output).map_err(|e| io_error("create candidate file", output, e))?;
    let mut buffer = [0u8; 65536];
    let mut copied = 0u64;
    loop {
        super::check_cancelled(cancel)?;
        let n = reader
            .read(&mut buffer)
            .map_err(|e| io_error("read candidate source", input, e))?;
        if n == 0 {
            return Ok(copied);
        }
        copied = copied.saturating_add(n as u64);
        if copied > remaining {
            return Err(failure(input, "workspace byte limit exceeded"));
        }
        writer
            .write_all(&buffer[..n])
            .map_err(|e| io_error("copy candidate file", output, e))?;
        hash.update(&buffer[..n]);
    }
}

/// Return the verified active fingerprint for journal publication without rereading its bytes.
pub(super) fn revalidate(
    root: &Path,
    name: &str,
    expected: &str,
    value: BucketLimits,
) -> Result<String, BucketError> {
    let path = root.join(BUCKETS_DIR).join(name);
    let actual = digest(&path, &limits(value))?;
    if actual != expected {
        return Err(failure(&path, "checkout changed during refresh"));
    }
    Ok(actual)
}

/// Replace synced transaction metadata through the existing private temporary namespace.
fn save(lease: &storage::Writer, path: &Path, intent: &Intent) -> Result<(), BucketError> {
    let bytes = serde_json::to_vec(intent).map_err(|source| BucketError::Json {
        path: path.to_owned(),
        source,
    })?;
    if bytes.len() as u64 > JOURNAL_LIMIT {
        return Err(failure(path, "transaction metadata limit exceeded"));
    }
    let mut file = tempfile::Builder::new()
        .prefix(work::REGISTRY_PREFIX)
        .suffix(work::REGISTRY_SUFFIX)
        .rand_bytes(work::RANDOM_LENGTH)
        .tempfile_in(&lease.temp)
        .map_err(|e| io_error("prepare bucket journal", path, e))?;
    file.write_all(&bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| io_error("write bucket journal", path, e))?;
    file.persist(path)
        .map_err(|e| io_error("replace bucket journal", path, e.error))?;
    Ok(())
}

/// Validate bounded journal contents before deriving any owned workspace paths.
fn load(path: &Path) -> Result<Intent, BucketError> {
    if !storage::metadata(path)?.is_some_and(|m| m.is_file()) {
        return Err(failure(path, "expected transaction file"));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(JOURNAL_LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|e| io_error("read bucket journal", path, e))?;
    if bytes.len() as u64 > JOURNAL_LIMIT {
        return Err(failure(path, "transaction metadata limit exceeded"));
    }
    let value: Intent = serde_json::from_slice(&bytes).map_err(|source| BucketError::Json {
        path: path.to_owned(),
        source,
    })?;
    let name = path
        .file_stem()
        .and_then(|n| n.to_str())
        .ok_or_else(|| failure(path, "invalid transaction name"))?;
    if value.schema != 1
        || checked_name(name)? != name
        || value.position > super::MAX_BUCKETS
        || (value.before.is_none() && value.after.is_none())
        || value.before == value.after
        || value
            .before
            .iter()
            .chain(value.after.iter())
            .any(|r| r.name != name || !matches!(r.source, BucketSource::Git { .. }))
        || value
            .candidate
            .as_ref()
            .is_some_and(|s| !work::owned_name(s, work::ADD_PREFIX, ""))
        || value.candidate.is_some() != value.after.is_some()
        || value.old_digest.is_some() != value.before.is_some()
        || value.new_digest.is_some() != value.after.is_some()
        || value
            .old_digest
            .iter()
            .chain(value.new_digest.iter())
            .any(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        || value.limits.entries == 0
        || value.limits.depth > 64
        || value.limits.entries > 1_100_000
    {
        return Err(failure(path, "invalid bucket transaction"));
    }
    Ok(value)
}

/// Preserve changed checkouts rather than undoing or deleting foreign bytes.
fn checked(path: &Path, expected: &Option<String>, budget: &Limits) -> Result<bool, BucketError> {
    if storage::metadata(path)?.is_none() {
        return Ok(false);
    }
    if Some(digest(path, budget)?) != *expected {
        return Err(failure(path, "checkout ownership changed"));
    }
    Ok(true)
}

/// Resolve registry commit ambiguity before undoing names, then persist independently retryable cleanup.
fn settle(lease: &storage::Writer, path: &Path, intent: &mut Intent) -> Result<(), BucketError> {
    let started = Instant::now();
    let name = path
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or_else(|| failure(path, "invalid transaction name"))?;
    let _span = tracing::debug_span!("bucket_settle", bucket = name).entered();
    let active = lease.root.join(BUCKETS_DIR).join(name);
    let workspace = parent(&lease.root).join(name);
    if matches!(intent.phase, Phase::Publishing | Phase::RollingBack)
        || storage::metadata(&workspace)?.is_some()
    {
        storage::directory(&workspace)?;
    }
    let retired = workspace.join(RETIRED);
    let candidate = intent.candidate.as_ref().map(|id| lease.temp.join(id));
    if matches!(intent.phase, Phase::Publishing | Phase::RollingBack) {
        let registry = storage::read(&lease.root)?;
        let current = registry.buckets.iter().find(|r| r.name == name);
        if current == intent.after.as_ref() && intent.phase == Phase::Publishing {
            intent.phase = Phase::Committed;
            save(lease, path, intent)?;
            checkpoint("committed");
        } else if current == intent.before.as_ref() {
            intent.phase = Phase::RollingBack;
            save(lease, path, intent)?;
            checkpoint("rollback");
            if storage::metadata(&retired)?.is_some() {
                checked(&retired, &intent.old_digest, &intent.limits)?;
                if storage::metadata(&active)?.is_some() {
                    checked(&active, &intent.new_digest, &intent.limits)?;
                    let target = candidate
                        .as_ref()
                        .ok_or_else(|| failure(path, "unexpected replacement checkout"))?
                        .join(CHECKOUT);
                    storage::absent(&target)?;
                    rename(&active, &target)?;
                    checkpoint("unpublished");
                }
                rename(&retired, &active)?;
                checkpoint("restored");
            } else if intent.before.is_none() && storage::metadata(&active)?.is_some() {
                checked(&active, &intent.new_digest, &intent.limits)?;
                let target = candidate
                    .as_ref()
                    .ok_or_else(|| failure(path, "missing candidate ownership"))?
                    .join(CHECKOUT);
                storage::absent(&target)?;
                rename(&active, &target)?;
                checkpoint("unpublished");
            } else if intent.before.is_some()
                && !checked(&active, &intent.old_digest, &intent.limits)?
            {
                return Err(failure(&active, "previous checkout is missing"));
            }
            if let Some(candidate) = &candidate {
                let checkout = candidate.join(CHECKOUT);
                if storage::metadata(&checkout)?.is_some() {
                    checked(&checkout, &intent.new_digest, &intent.limits)?;
                }
            }
            intent.phase = Phase::CleaningRolledBack;
        } else {
            return Err(failure(path, "registration conflicts with transaction"));
        }
        if intent.phase == Phase::CleaningRolledBack {
            save(lease, path, intent)?;
            checkpoint("cleanup");
        }
    }
    if intent.phase == Phase::Committed {
        if intent.after.is_some() {
            if !checked(&active, &intent.new_digest, &intent.limits)? {
                return Err(failure(&active, "committed checkout is missing"));
            }
        } else {
            storage::absent(&active)?;
        }
        if storage::metadata(&retired)?.is_some() {
            checked(&retired, &intent.old_digest, &intent.limits)?;
        }
        intent.phase = Phase::CleaningCommitted;
        save(lease, path, intent)?;
        checkpoint("cleanup");
    }
    // Cleanup phases own only private trees. Partial deletions no longer require intact Git metadata.
    if let Some(candidate) = candidate {
        remove(&candidate, &intent.limits)?;
    }
    remove(&workspace, &intent.limits)?;
    fs::remove_file(path).map_err(|e| io_error("finish bucket transaction", path, e))?;
    tracing::debug!(
        bucket = name,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Bucket transaction settled"
    );
    Ok(())
}

/// Move one already validated checkout name with its original I/O context.
fn rename(from: &Path, to: &Path) -> Result<(), BucketError> {
    fs::rename(from, to).map_err(|e| io_error("move bucket checkout", from, e))
}

/// Validate private cleanup trees, allowing one enclosing ownership directory.
fn remove(path: &Path, budget: &Limits) -> Result<(), BucketError> {
    if storage::metadata(path)?.is_none() {
        return Ok(());
    }
    let cleanup = Limits {
        bytes: budget.bytes,
        entries: budget.entries.saturating_add(2),
        depth: budget.depth.saturating_add(1),
    };
    let started = Instant::now();
    let count = inventory(path, &cleanup, &CancellationToken::new())?.len();
    fs::remove_dir_all(path)
        .map_err(|e| io_error("clean bucket transaction", path, e))
        .inspect(|()| {
            tracing::debug!(
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                entries = count,
                "Bucket private tree cleaned"
            )
        })
}

/// Publish one checkout change, retaining intent through ordinary errors and abrupt exits.
pub(super) fn publish(
    lease: &storage::Writer,
    registry: &mut storage::Registry,
    before: Option<BucketRecord>,
    after: Option<BucketRecord>,
    candidate: Option<TempDir>,
    budget: BucketLimits,
    expected: Option<&str>,
) -> Result<(), BucketError> {
    let started = Instant::now();
    let record = after
        .as_ref()
        .or(before.as_ref())
        .ok_or_else(|| failure(&lease.root, "empty transaction"))?;
    let name = record.name.clone();
    let parent = parent(&lease.root);
    storage::ensure_directory(&parent)?;
    let path = parent.join(format!("{name}.json"));
    storage::absent(&path)?;
    let workspace = parent.join(&name);
    storage::ensure_directory(&workspace)?;
    if fs::read_dir(&workspace)
        .map_err(|e| io_error("inspect bucket transaction", &workspace, e))?
        .next()
        .is_some()
    {
        return Err(failure(&workspace, "unclaimed transaction data"));
    }
    let active = lease.root.join(BUCKETS_DIR).join(&name);
    let position = registry
        .buckets
        .iter()
        .position(|r| r.name == name)
        .unwrap_or(registry.buckets.len());
    let new_digest = candidate
        .as_ref()
        .map(|c| digest(&c.path().join(CHECKOUT), &limits(budget)))
        .transpose()?;
    let old_digest = before
        .as_ref()
        .map(|_| match expected {
            Some(expected) => revalidate(&lease.root, &name, expected, budget),
            None => digest(&active, &limits(budget)),
        })
        .transpose()?;
    let mut intent = Intent {
        schema: 1,
        position,
        old_digest,
        new_digest,
        candidate: candidate
            .as_ref()
            .and_then(|c| c.path().file_name())
            .and_then(|n| n.to_str())
            .map(str::to_owned),
        before,
        after,
        limits: limits(budget),
        phase: Phase::Publishing,
    };
    save(lease, &path, &intent)?;
    if let Some(candidate) = candidate {
        let _retained = candidate.keep();
    }
    checkpoint("intent");
    let result = (|| {
        fault("retire")?;
        if intent.before.is_some() {
            rename(&active, &workspace.join(RETIRED))?;
        }
        checkpoint("retired");
        fault("publish")?;
        if let Some(id) = &intent.candidate {
            rename(&lease.temp.join(id).join(CHECKOUT), &active)?;
        }
        checkpoint("published");
        fault("registry")?;
        let previous = registry.buckets.clone();
        if intent.before.is_some() {
            registry.buckets.remove(position);
        }
        if let Some(record) = &intent.after {
            registry.buckets.insert(position, record.clone());
        }
        if let Err(error) = storage::save(lease, registry) {
            registry.buckets = previous;
            return Err(error);
        }
        checkpoint("registry");
        Ok(())
    })();
    tracing::debug!(bucket = %name, elapsed_ms = started.elapsed().as_secs_f64() * 1000.0, success = result.is_ok(), "Bucket publication finished");
    if let Err(operation) = result {
        if let Err(recovery) = settle(lease, &path, &mut intent) {
            return Err(BucketError::Rollback {
                operation: Box::new(operation),
                recovery: Box::new(recovery),
            });
        }
        return Err(operation);
    }
    if let Err(error) = settle(lease, &path, &mut intent) {
        tracing::warn!(%error, bucket = %name, "Bucket committed with pending cleanup");
    }
    Ok(())
}

/// Recover journals before disposable work is inspected, preserving all referenced candidates.
pub(super) fn recover(lease: &storage::Writer) -> Result<bool, BucketError> {
    let directory = parent(&lease.root);
    if storage::metadata(&directory)?.is_none() {
        return Ok(false);
    }
    storage::directory(&directory)?;
    let mut changed = false;
    let mut paths = Vec::new();
    for (index, entry) in fs::read_dir(&directory)
        .map_err(|e| io_error("read bucket transactions", &directory, e))?
        .enumerate()
    {
        if index >= super::MAX_BUCKETS * 2 {
            return Err(failure(&directory, "too many bucket transactions"));
        }
        paths.push(
            entry
                .map_err(|e| io_error("read bucket transaction", &directory, e))?
                .path(),
        );
    }
    // Journal settlement can remove a workspace returned by the same directory enumeration.
    paths.sort_by_key(|p| !p.extension().is_some_and(|s| s == "json"));
    for path in paths {
        if storage::metadata(&path)?.is_none() {
            continue;
        }
        if path.extension().is_some_and(|s| s == "json") {
            let mut intent = load(&path)?;
            tracing::warn!(path = %path.display(), "Recovering bucket transaction");
            match settle(lease, &path, &mut intent) {
                Ok(()) => changed = true,
                Err(error)
                    if matches!(
                        intent.phase,
                        Phase::Committed | Phase::CleaningCommitted | Phase::CleaningRolledBack
                    ) && matches!(error, BucketError::Io { .. }) =>
                {
                    tracing::warn!(%error, "Bucket transaction cleanup remains pending");
                }
                Err(error) => return Err(error),
            }
        } else {
            storage::directory(&path)?;
            // A crash before intent publication can leave only an empty reserved directory.
            if path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| checked_name(s).is_ok_and(|n| n == s))
                && fs::read_dir(&path)
                    .map_err(|e| io_error("inspect bucket reservation", &path, e))?
                    .next()
                    .is_none()
            {
                fs::remove_dir(&path)
                    .map_err(|e| io_error("remove empty bucket reservation", &path, e))?;
            }
        }
    }
    Ok(changed)
}

/// Preserve staged candidates until their corresponding journal has finished cleanup.
pub(super) fn referenced(root: &Path, id: &str) -> Result<bool, BucketError> {
    let directory = parent(root);
    if storage::metadata(&directory)?.is_none() {
        return Ok(false);
    }
    for (index, entry) in fs::read_dir(&directory)
        .map_err(|e| io_error("read bucket transactions", &directory, e))?
        .enumerate()
    {
        if index >= super::MAX_BUCKETS * 2 {
            return Err(failure(&directory, "too many bucket transactions"));
        }
        let path = entry
            .map_err(|e| io_error("read bucket transaction", &directory, e))?
            .path();
        if path.extension().is_some_and(|s| s == "json")
            && load(&path)?.candidate.as_deref() == Some(id)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A committed cleanup may coexist with unrelated operations, but never another change to its bucket.
pub(super) fn available(root: &Path, name: &str) -> Result<(), BucketError> {
    let path = parent(root).join(format!("{name}.json"));
    if storage::metadata(&path)?.is_some() {
        return Err(failure(&path, "previous bucket cleanup is pending"));
    }
    Ok(())
}

/// Readers never perform recovery and must not consume a half-published checkout.
pub(super) fn check_read(root: &Path) -> Result<(), BucketError> {
    let directory = parent(root);
    if storage::metadata(root)?.is_none()
        || storage::metadata(&root.join(STATE_DIR))?.is_none()
        || storage::metadata(&directory)?.is_none()
    {
        return Ok(());
    }
    storage::directory(&directory)?;
    for (index, entry) in fs::read_dir(&directory)
        .map_err(|e| io_error("read bucket transactions", &directory, e))?
        .enumerate()
    {
        if index >= super::MAX_BUCKETS * 2 {
            return Err(failure(&directory, "too many bucket transactions"));
        }
        let path = entry
            .map_err(|e| io_error("read bucket transaction", &directory, e))?
            .path();
        if path.extension().is_some_and(|s| s == "json") {
            let intent = load(&path)?;
            if matches!(intent.phase, Phase::Publishing | Phase::RollingBack) {
                // The registry can commit immediately before the process exits or a journal write fails.
                let registry = storage::read(root)?;
                let committed = intent.phase == Phase::Publishing
                    && registry.buckets.iter().find(|r| {
                        intent
                            .after
                            .as_ref()
                            .or(intent.before.as_ref())
                            .is_some_and(|selected| selected.name == r.name)
                    }) == intent.after.as_ref();
                if !committed {
                    return Err(failure(&path, "unfinished checkout publication"));
                }
            }
        }
    }
    Ok(())
}

/// Unit fixtures terminate the process at real publication boundaries without production switches.
fn checkpoint(_name: &str) {
    #[cfg(test)]
    if std::env::var("DOKAN_BUCKET_CRASH").is_ok_and(|value| value == _name) {
        std::process::exit(86);
    }
}

/// Inject ordinary I/O failures only in unit-test subprocesses.
fn fault(_name: &'static str) -> Result<(), BucketError> {
    #[cfg(test)]
    if std::env::var("DOKAN_BUCKET_CRASH").is_ok_and(|value| value == format!("error-{_name}")) {
        return Err(io_error(
            "injected bucket failure",
            Path::new(_name),
            std::io::Error::other("fixture failure"),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "transaction_tests.rs"]
mod tests;
