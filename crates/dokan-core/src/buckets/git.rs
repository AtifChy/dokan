use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use git2::{
    BranchType, Repository, RepositoryState, StatusOptions, Tree,
    build::{CheckoutBuilder, CloneLocal, RepoBuilder},
};
use url::Url;

use super::{
    BucketError, BucketEvent, BucketLimits, BucketObserver, check_cancelled, io_error,
    progress::BucketProgress, storage,
};
use crate::CancellationToken;

const GIT_DIR: &str = ".git";
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const INITIAL_CLONE_DEPTH: i32 = 1;

/// Format byte counts with IEC units for throttled Git transfer diagnostics.
fn format_iec_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[derive(Default)]
struct ProgressLog {
    last: Option<Instant>,
    complete: bool,
}

impl ProgressLog {
    fn ready(&mut self, now: Instant, complete: bool) -> bool {
        if self.complete {
            return false;
        }
        if complete
            || self
                .last
                .is_none_or(|last| now.duration_since(last) >= PROGRESS_INTERVAL)
        {
            self.last = Some(now);
            self.complete = complete;
            return true;
        }
        false
    }
}

/// Observe cancellation between checkout entries while preserving throttled progress.
/// Bound observer work while retaining initial and final checkout counts.
fn checkout_options<'a>(
    cancel: &'a CancellationToken,
    notify: Option<&'a BucketObserver>,
) -> CheckoutBuilder<'a> {
    let mut options = CheckoutBuilder::new();
    let mut progress = ProgressLog::default();
    let mut observer_progress = BucketProgress::default();
    options
        .notify_on(git2::CheckoutNotificationType::all())
        .notify(move |_, _, _, _, _| !cancel.is_cancelled());
    options.safe().progress(move |_path, completed, total| {
        if let Some(notify) = notify {
            let event = BucketEvent::Checkout { completed, total };
            if observer_progress.ready(Instant::now(), event) {
                notify(event);
            }
        }
        if tracing::enabled!(tracing::Level::DEBUG)
            && progress.ready(Instant::now(), total > 0 && completed == total)
        {
            if total == 0 {
                tracing::debug!("Checking out files: {completed}");
            } else {
                let percent = completed as u128 * 100 / total as u128;
                tracing::debug!("Checking out files: {percent}% ({completed}/{total})");
            }
        }
    });
    options
}

pub(super) fn source(repository: PathBuf) -> Result<PathBuf, BucketError> {
    if repository.is_dir() {
        return repository
            .canonicalize()
            .map_err(|e| io_error("resolve Git source", &repository, e));
    }

    let Some(text) = repository.to_str() else {
        return Err(BucketError::InvalidRepository);
    };

    let url = Url::parse(text).map_err(|_| BucketError::InvalidRepository)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(BucketError::InvalidRepository);
    }

    Ok(repository)
}

/// Bound transfer progress and stop libgit2 callbacks after caller cancellation.
fn fetch_options<'a>(
    limits: BucketLimits,
    cancel: &'a CancellationToken,
    notify: Option<&'a BucketObserver>,
) -> git2::FetchOptions<'a> {
    let mut options = git2::FetchOptions::new();

    // Retain certificate validation. No credential callback, helper or prompts.
    options.download_tags(git2::AutotagOption::None);

    let mut callbacks = git2::RemoteCallbacks::new();
    let mut logging = ProgressLog::default();
    let mut observer_progress = BucketProgress::default();

    callbacks.sideband_progress(move |_| !cancel.is_cancelled());

    // Bounds accepted pack progress, not transport buffers or network-wire bytes.
    callbacks.transfer_progress(move |progress| {
        if cancel.is_cancelled()
            || progress.received_bytes() > limits.max_transfer_bytes
            || progress.received_objects() > limits.max_transfer_objects
        {
            return false;
        }
        if let Some(notify) = notify {
            let received = progress.received_objects();
            let indexed = progress.indexed_objects();
            let total = progress.total_objects();
            let deltas = progress.total_deltas();
            let resolved = progress.indexed_deltas();
            let event = if deltas > 0 && resolved < deltas {
                BucketEvent::Deltas {
                    resolved,
                    total: deltas,
                }
            } else if total > 0 && indexed < total {
                BucketEvent::Indexing { indexed, total }
            } else {
                BucketEvent::Receiving {
                    received,
                    total,
                    bytes: progress.received_bytes() as u64,
                }
            };
            if observer_progress.ready(Instant::now(), event) {
                notify(event);
            }
        }
        if tracing::enabled!(tracing::Level::DEBUG) {
            let complete = progress.total_objects() > 0
                && progress.received_objects() == progress.total_objects()
                && progress.indexed_objects() == progress.total_objects()
                && progress.indexed_deltas() == progress.total_deltas();
            if logging.ready(Instant::now(), complete) {
                let received = progress.received_objects();
                let indexed = progress.indexed_objects();
                let total = progress.total_objects();
                let bytes = format_iec_bytes(progress.received_bytes() as u64);
                if complete {
                    tracing::debug!("Git transfer complete: {total} objects, {bytes}");
                } else if total == 0 {
                    tracing::debug!("Receiving objects: {received}, {bytes}");
                } else if received < total {
                    let percent = received as u128 * 100 / total as u128;
                    tracing::debug!("Receiving objects: {percent}% ({received}/{total}), {bytes}");
                } else if indexed < total {
                    let percent = indexed as u128 * 100 / total as u128;
                    tracing::debug!("Indexing objects: {percent}% ({indexed}/{total})");
                } else if progress.total_deltas() > 0 {
                    let resolved = progress.indexed_deltas();
                    let total = progress.total_deltas();
                    let percent = resolved as u128 * 100 / total as u128;
                    tracing::debug!("Resolving deltas: {percent}% ({resolved}/{total})");
                } else {
                    tracing::debug!("Indexing objects: {indexed}/{total}");
                }
            }
        }
        true
    });

    options.remote_callbacks(callbacks);
    options
}

/// Clone and check an unpublished workspace, unwinding temporary ownership on cancellation.
pub(super) fn clone(
    bucket: &str,
    repository: &Path,
    checkout: &Path,
    limits: BucketLimits,
    cancel: &CancellationToken,
    notify: Option<&BucketObserver>,
) -> Result<(), BucketError> {
    check_cancelled(cancel)?;
    let shallow = !repository.is_absolute();
    let mut fetch = fetch_options(limits, cancel, notify);
    if shallow {
        fetch.depth(INITIAL_CLONE_DEPTH);
    }
    tracing::info!(shallow, "Cloning bucket");
    let source = if repository.is_absolute() {
        Url::from_file_path(repository)
            .map_err(|_| BucketError::InvalidRepository)?
            .to_string()
    } else {
        repository
            .to_str()
            .ok_or(BucketError::InvalidRepository)?
            .to_string()
    };

    let mut dry_checkout = CheckoutBuilder::new();
    dry_checkout.dry_run();

    if let Some(notify) = notify {
        notify(BucketEvent::Connecting);
    }
    check_cancelled(cancel)?;
    let repo = RepoBuilder::new()
        .clone_local(CloneLocal::None)
        .fetch_options(fetch)
        .with_checkout(dry_checkout)
        .clone(&source, checkout)
        .map_err(|source| clone_error(bucket, "clone", source, cancel))?;
    check_cancelled(cancel)?;
    let tree = repo
        .head()
        .and_then(|h| h.peel_to_tree())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read cloned tree",
            source,
        })?;
    check_tree(bucket, &repo, &tree, limits, cancel, None)?;
    check_cancelled(cancel)?;

    tracing::info!("Checking out bucket");
    repo.checkout_head(Some(
        checkout_options(cancel, notify).recreate_missing(true),
    ))
    .map_err(|source| clone_error(bucket, "checkout cloned tree", source, cancel))?;
    check_cancelled(cancel)?;

    tracing::info!("Bucket clone complete");
    Ok(())
}

/// Keep explicit cancellation separate from ordinary Git transport and checkout errors.
fn clone_error(
    bucket: &str,
    operation: &'static str,
    source: git2::Error,
    cancel: &CancellationToken,
) -> BucketError {
    if cancel.is_cancelled() {
        BucketError::Cancelled
    } else {
        BucketError::Git {
            bucket: bucket.to_owned(),
            operation,
            source,
        }
    }
}

pub(super) fn open(bucket: &str, path: &Path) -> Result<Repository, BucketError> {
    // Managed clones must not redirect metadata or workspace operations elsewhere.
    storage::directory(&path.join(GIT_DIR))?;
    for relative in [
        "objects/info/alternates",
        "objects/info/http-alternates",
        "commondir",
    ] {
        if storage::metadata(&path.join(GIT_DIR).join(relative))?.is_some() {
            return Err(BucketError::Recovery {
                path: path.to_owned(),
                reason: "managed Git metadata must be self-contained",
            });
        }
    }

    let repo = Repository::open(path).map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "open",
        source,
    })?;

    let actual = repo.workdir().and_then(|p| p.canonicalize().ok());
    if actual.as_deref() != Some(path) || repo.is_worktree() || repo.is_bare() {
        return Err(BucketError::UnsafePath {
            path: path.to_owned(),
            expected: "self-contained Git checkout",
        });
    }

    Ok(repo)
}

/// Read revision and committer time from the same HEAD commit before registry publication.
pub(super) fn head_metadata(
    bucket: &str,
    checkout: &Path,
) -> Result<(String, crate::Timestamp), BucketError> {
    let repo = open(bucket, checkout)?;
    let commit = repo
        .head()
        .and_then(|h| h.peel_to_commit())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read revision",
            source,
        })?;
    // Git seconds already identify a UTC instant. The stored offset is only presentation metadata.
    let updated_at = crate::Timestamp::from_second(commit.time().seconds()).map_err(|source| {
        BucketError::CommitTime {
            bucket: bucket.to_owned(),
            source,
        }
    })?;
    Ok((commit.id().to_string(), updated_at))
}

fn upstream(repo: &Repository) -> Result<git2::Reference<'_>, git2::Error> {
    let head = repo.head()?;
    let name = head.shorthand()?;
    Ok(repo
        .find_branch(name, BranchType::Local)?
        .upstream()?
        .into_reference())
}

/// Reject a checkout whose repository is mid-operation or detached before any transfer starts.
fn check_repository(bucket: &str, repo: &Repository) -> Result<(), BucketError> {
    if repo.state() != RepositoryState::Clean
        || repo.head_detached().map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read HEAD",
            source,
        })?
    {
        return Err(BucketError::Dirty {
            name: bucket.to_owned(),
        });
    }
    Ok(())
}

/// Read the upstream commit a local-commit check must compare against.
/// Fetch moves the upstream ref, so refresh captures this before transferring.
fn upstream_id(bucket: &str, repo: &Repository) -> Result<git2::Oid, BucketError> {
    upstream(repo)
        .and_then(|reference| reference.peel_to_commit())
        .map(|commit| commit.id())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read upstream",
            source,
        })
}

/// Reject local edits, stray files or local commits before the checkout is advanced.
/// Ignored paths are still reported, but ignored directories are listed without
/// walking their contents, so a stray ignored tree stays visible at low cost.
fn check_worktree(bucket: &str, repo: &Repository, baseline: git2::Oid) -> Result<(), BucketError> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(true);

    if !repo
        .statuses(Some(&mut options))
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "check local changes",
            source,
        })?
        .is_empty()
    {
        return Err(BucketError::Dirty {
            name: bucket.to_owned(),
        });
    }

    let head = repo
        .head()
        .and_then(|head| head.peel_to_commit())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read HEAD",
            source,
        })?;
    let (ahead, _) = repo
        .graph_ahead_behind(head.id(), baseline)
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "compare history",
            source,
        })?;
    if ahead != 0 {
        return Err(BucketError::Dirty {
            name: bucket.to_owned(),
        });
    }

    Ok(())
}

pub(super) fn clean(bucket: &str, checkout: &Path) -> Result<(), BucketError> {
    let repo = open(bucket, checkout)?;
    check_repository(bucket, &repo)?;
    check_worktree(bucket, &repo, upstream_id(bucket, &repo)?)
}

/// Apply the same transport restrictions to advertisements and staged fetches.
fn origin<'repo>(
    bucket: &str,
    repo: &'repo Repository,
) -> Result<git2::Remote<'repo>, BucketError> {
    let remote = repo
        .find_remote("origin")
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read origin",
            source,
        })?;
    let url = remote.url().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read origin URL",
        source,
    })?;
    if !url.starts_with("file://") {
        source(PathBuf::from(url))?;
    }
    Ok(remote)
}

/// Deepen a shallow managed Git bucket over HTTP(S), skipping local file transports.
pub(super) fn deepen_history(
    bucket: &str,
    repo: &Repository,
    depth: i32,
    limits: BucketLimits,
    cancel: &CancellationToken,
) -> Result<bool, BucketError> {
    let mut remote = origin(bucket, repo)?;
    let url = remote.url().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read origin URL",
        source,
    })?;
    if url.starts_with("file://") {
        return Ok(false);
    }
    let mut options = fetch_options(limits, cancel, None);
    options.depth(depth);
    remote
        .fetch(&[] as &[&str], Some(&mut options), None)
        .map_err(|source| clone_error(bucket, "fetch history", source, cancel))?;
    Ok(true)
}

/// Fetch origin with bounded transfer limits and cancellation-aware error mapping.
fn fetch_origin(
    bucket: &str,
    repo: &Repository,
    limits: BucketLimits,
    cancel: &CancellationToken,
    notify: Option<&BucketObserver>,
) -> Result<(), BucketError> {
    let mut remote = origin(bucket, repo)?;
    remote
        .fetch(
            &[] as &[&str],
            Some(&mut fetch_options(limits, cancel, notify)),
            None,
        )
        .map_err(|source| clone_error(bucket, "fetch", source, cancel))
}

/// Fetch remote refs and report whether upstream contains commits beyond HEAD.
pub(super) fn check_remote_status(
    bucket: &str,
    checkout: &Path,
    limits: BucketLimits,
    cancel: &CancellationToken,
) -> Result<bool, BucketError> {
    let repo = open(bucket, checkout)?;
    let head = repo
        .head()
        .and_then(|head| head.peel_to_commit())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read HEAD",
            source,
        })?;

    check_cancelled(cancel)?;
    fetch_origin(bucket, &repo, limits, cancel, None)?;

    let upstream = upstream_id(bucket, &repo)?;
    let (_, behind) = repo
        .graph_ahead_behind(head.id(), upstream)
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "compare remote history",
            source,
        })?;
    Ok(behind > 0)
}

/// Fetch and safely fast-forward the active repository without custom staging.
pub(super) fn update(
    bucket: &str,
    checkout: &Path,
    limits: BucketLimits,
    cancel: &CancellationToken,
    notify: Option<&BucketObserver>,
) -> Result<(), BucketError> {
    let repo = open(bucket, checkout)?;
    check_repository(bucket, &repo)?;
    // Keep the pre-fetch upstream so local commits stay detectable after fetch moves the ref.
    let baseline = upstream_id(bucket, &repo)?;
    if let Some(notify) = notify {
        notify(BucketEvent::Connecting);
    }
    check_cancelled(cancel)?;

    tracing::info!("Fetching bucket");
    fetch_origin(bucket, &repo, limits, cancel, notify)?;
    tracing::info!("Bucket fetch complete");

    // Working-tree scans grow with checkout size, so they follow the transfer phase
    // instead of delaying this bucket's fetch behind other buckets' scans.
    tracing::debug!("Checking local bucket changes");
    let checked = Instant::now();
    check_worktree(bucket, &repo, baseline)?;
    tracing::debug!(
        elapsed_ms = checked.elapsed().as_secs_f64() * 1000.0,
        "Bucket worktree checked"
    );

    let upstream = upstream(&repo).map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read upstream",
        source,
    })?;
    let commit = repo
        .reference_to_annotated_commit(&upstream)
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read fetched commit",
            source,
        })?;

    let (analysis, _) = repo
        .merge_analysis(&[&commit])
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "compare fetched history",
            source,
        })?;
    if analysis.is_up_to_date() {
        check_cancelled(cancel)?;
        tracing::info!("Bucket is up to date");
        return Ok(());
    }
    if !analysis.is_fast_forward() {
        return Err(BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "fast-forward",
            source: git2::Error::from_str("upsteam history diverged"),
        });
    }

    let target = repo
        .find_object(commit.id(), None)
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read fetched tree",
            source,
        })?;
    let tree = target.peel_to_tree().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read fetched tree",
        source,
    })?;

    check_tree(bucket, &repo, &tree, limits, cancel, notify)?;
    check_cancelled(cancel)?;

    // Safe checkout refuses collisions/edits. Advance the branch only after success.
    tracing::info!("Checking out bucket");
    // Defer cooperative cancellation through checkout and branch advancement.
    let commit_cancel = CancellationToken::new();
    repo.checkout_tree(&target, Some(&mut checkout_options(&commit_cancel, notify)))
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "checkout fetched tree",
            source,
        })?;
    repo.head()
        .and_then(|mut head| head.set_target(commit.id(), "dokan bucket fast-forward"))
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "advance branch",
            source,
        })?;

    tracing::info!("Bucket fast-forward complete");
    Ok(())
}

/// Validate bounded checkout contents and observe cancellation during tree traversal.
fn check_tree(
    bucket: &str,
    repo: &Repository,
    tree: &Tree<'_>,
    limits: BucketLimits,
    cancel: &CancellationToken,
    notify: Option<&BucketObserver>,
) -> Result<(), BucketError> {
    check_cancelled(cancel)?;
    tracing::debug!("Checking bucket tree");
    let odb = repo.odb().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read object database",
        source,
    })?;

    let mut entries = 0usize;
    let mut bytes = 0u64;
    let mut pending = vec![(tree.id(), 0usize)];
    let mut progress = BucketProgress::default();
    if let Some(notify) = notify {
        notify(BucketEvent::Validating {
            entries: 0,
            bytes: 0,
            complete: false,
        });
    }

    while let Some((id, depth)) = pending.pop() {
        let tree = repo.find_tree(id).map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read tree",
            source,
        })?;

        for entry in tree.iter() {
            check_cancelled(cancel)?;
            entries += 1;
            if entries > limits.max_checkout_entries {
                return Err(BucketError::GitLimit {
                    resource: "checkout entries",
                    limit: limits.max_checkout_entries as u64,
                });
            }

            match entry.filemode() {
                0o40000 => {
                    if depth >= limits.max_checkout_depth {
                        return Err(BucketError::GitLimit {
                            resource: "checkout depth",
                            limit: limits.max_checkout_depth as u64,
                        });
                    }
                    pending.push((entry.id(), depth + 1));
                }
                0o100644 | 0o100755 => {
                    let (size, _) =
                        odb.read_header(entry.id())
                            .map_err(|source| BucketError::Git {
                                bucket: bucket.to_owned(),
                                operation: "read blob size",
                                source,
                            })?;
                    bytes = bytes.saturating_add(size as u64);
                    if bytes > limits.max_checkout_bytes {
                        return Err(BucketError::GitLimit {
                            resource: "checkout bytes",
                            limit: limits.max_checkout_bytes,
                        });
                    }
                }
                _ => return Err(BucketError::UnsupportedTreeEntry),
            }
            if let Some(notify) = notify {
                let event = BucketEvent::Validating {
                    entries,
                    bytes,
                    complete: false,
                };
                if progress.ready(Instant::now(), event) {
                    notify(event);
                }
            }
        }
    }

    tracing::debug!(entries, bytes, "Bucket tree checked");
    if let Some(notify) = notify {
        notify(BucketEvent::Validating {
            entries,
            bytes,
            complete: true,
        });
    }
    check_cancelled(cancel)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use git2::RepositoryInitOptions;

    use super::*;

    fn commit_fixture(repo: &Repository, version: &str) -> git2::Oid {
        let path = repo.workdir().unwrap().join("tool.json");
        std::fs::write(path, format!(r#"{{"version":"{version}"}}"#)).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tool.json")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
        let signature =
            git2::Signature::new("Fixture", "fixture@example.invalid", &git2::Time::new(1, 0))
                .unwrap();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "fixture",
            &tree,
            &parent.iter().collect::<Vec<_>>(),
        )
        .unwrap()
    }

    /// Apply the same repository and working-tree checks an ordinary update or removal runs.
    fn check_fixture_clean(name: &str, repo: &Repository) -> Result<(), BucketError> {
        check_repository(name, repo)?;
        check_worktree(name, repo, upstream_id(name, repo)?)
    }

    #[test]
    fn shallow_checkout_without_parent_objects_still_protects_local_edits_and_commits() {
        use std::io::Write;
        let fixture = tempfile::tempdir().unwrap();
        let source = Repository::init(fixture.path().join("source")).unwrap();
        source
            .config()
            .unwrap()
            .set_bool("core.autocrlf", false)
            .unwrap();
        let parent = commit_fixture(&source, "1");
        let tip = commit_fixture(&source, "2");
        let checkout = fixture.path().join("checkout");
        let repo = Repository::init(&checkout).unwrap();
        repo.config()
            .unwrap()
            .set_bool("core.autocrlf", false)
            .unwrap();
        let mut pack = source.packbuilder().unwrap();
        pack.insert_commit(tip).unwrap();
        let mut bytes = git2::Buf::new();
        pack.write_buf(&mut bytes).unwrap();
        {
            let db = repo.odb().unwrap();
            let mut writer = db.packwriter().unwrap();
            writer.write_all(&bytes).unwrap();
            writer.commit().unwrap();
        }
        std::fs::write(repo.path().join("shallow"), format!("{tip}\n")).unwrap();
        repo.reference("refs/heads/main", tip, true, "fixture")
            .unwrap();
        repo.set_head("refs/heads/main").unwrap();
        repo.remote("origin", source.workdir().unwrap().to_str().unwrap())
            .unwrap();
        repo.reference("refs/remotes/origin/main", tip, true, "fixture")
            .unwrap();
        repo.find_branch("main", BranchType::Local)
            .unwrap()
            .set_upstream(Some("origin/main"))
            .unwrap();
        repo.checkout_head(Some(CheckoutBuilder::new().recreate_missing(true)))
            .unwrap();
        assert!(repo.is_shallow());
        assert!(repo.find_commit(parent).is_err());
        check_fixture_clean("main", &repo).unwrap();
        source
            .reference("refs/heads/main", tip, true, "fixture")
            .unwrap();
        let checkout = checkout.canonicalize().unwrap();
        update(
            "main",
            &checkout,
            BucketLimits::default(),
            &CancellationToken::new(),
            None,
        )
        .unwrap();
        assert!(repo.find_commit(parent).is_err());
        std::fs::write(checkout.join("keep"), b"local data").unwrap();
        assert!(matches!(
            check_fixture_clean("main", &repo),
            Err(BucketError::Dirty { .. })
        ));
        std::fs::remove_file(checkout.join("keep")).unwrap();
        let local = commit_fixture(&repo, "local");
        // Missing ancestors must never make a local commit appear clean.
        assert!(check_fixture_clean("main", &repo).is_err());
        assert_eq!(repo.head().unwrap().target(), Some(local));
    }

    /// Ignored strays must still block a refresh even though ignored directories
    /// are reported without walking their contents.
    #[test]
    fn ignored_paths_still_reject_a_refresh() {
        let fixture = tempfile::tempdir().unwrap();
        // Name the branch explicitly so host git configuration cannot decide it.
        let repo = Repository::init_opts(
            fixture.path().join("checkout"),
            RepositoryInitOptions::new().initial_head("main").unwrap(),
        )
        .unwrap();
        commit_fixture(&repo, "1");
        let root = repo.workdir().unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\ncache/\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let parent = repo.head().unwrap().peel_to_commit().unwrap();
        let signature =
            git2::Signature::new("Fixture", "fixture@example.invalid", &git2::Time::new(1, 0))
                .unwrap();
        let tip = repo
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                "ignore",
                &tree,
                &[&parent],
            )
            .unwrap();
        repo.reference("refs/remotes/origin/main", tip, true, "fixture")
            .unwrap();
        repo.remote("origin", root.to_str().unwrap()).unwrap();
        repo.find_branch("main", BranchType::Local)
            .unwrap()
            .set_upstream(Some("origin/main"))
            .unwrap();
        check_fixture_clean("main", &repo).unwrap();

        std::fs::write(root.join("ignored.txt"), "stray").unwrap();
        assert!(matches!(
            check_fixture_clean("main", &repo),
            Err(BucketError::Dirty { .. })
        ));
        std::fs::remove_file(root.join("ignored.txt")).unwrap();
        std::fs::create_dir_all(root.join("cache")).unwrap();
        std::fs::write(root.join("cache/entry"), "stray").unwrap();
        assert!(matches!(
            check_fixture_clean("main", &repo),
            Err(BucketError::Dirty { .. })
        ));
        std::fs::remove_dir_all(root.join("cache")).unwrap();
        check_fixture_clean("main", &repo).unwrap();
    }

    #[test]
    fn progress_reports_initial_interval_and_completion_without_repeating_completion() {
        let start = Instant::now();
        let mut progress = ProgressLog::default();
        assert!(progress.ready(start, false));
        assert!(!progress.ready(start + Duration::from_millis(999), false));
        assert!(progress.ready(start + PROGRESS_INTERVAL, false));
        assert!(!progress.ready(start + PROGRESS_INTERVAL, false));
        assert!(progress.ready(start + PROGRESS_INTERVAL, true));
        assert!(!progress.ready(start + PROGRESS_INTERVAL * 2, true));
    }

    #[test]
    fn immediate_completion_is_reported_once() {
        let now = Instant::now();
        let mut progress = ProgressLog::default();
        assert!(progress.ready(now, true));
        assert!(!progress.ready(now, true));
    }
}
