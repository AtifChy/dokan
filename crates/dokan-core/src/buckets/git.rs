use std::path::{Path, PathBuf};

use git2::{
    BranchType, Repository, RepositoryState, StatusOptions, Tree,
    build::{CheckoutBuilder, CloneLocal, RepoBuilder},
};
use url::Url;

use super::{BucketError, BucketLimits, storage};

pub(super) fn source(repository: PathBuf) -> Result<PathBuf, BucketError> {
    if repository.is_dir() {
        return repository.canonicalize().map_err(|source| BucketError::Io {
            operation: "resolve Git source",
            path: repository.clone(),
            source,
        });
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

fn fetch_options(limits: BucketLimits) -> git2::FetchOptions<'static> {
    let mut options = git2::FetchOptions::new();

    // Retain certificate validation. No credential callback, helper or prompts.
    options.download_tags(git2::AutotagOption::None);

    let mut callbacks = git2::RemoteCallbacks::new();

    // Bounds accepted pack progess, not transfor buffers or network-wire bytes.
    callbacks.transfer_progress(move |progress| {
        progress.received_bytes() <= limits.max_transfer_bytes
            && progress.received_objects() <= limits.max_transfer_objects
    });

    options.remote_callbacks(callbacks);
    options
}

pub(super) fn clone(
    bucket: &str,
    repository: &Path,
    checkout: &Path,
    limits: BucketLimits,
) -> Result<(), BucketError> {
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

    let mut checkout_options = CheckoutBuilder::new();
    checkout_options.dry_run();

    let repo = RepoBuilder::new()
        .clone_local(CloneLocal::None)
        .fetch_options(fetch_options(limits))
        .with_checkout(checkout_options)
        .clone(&source, checkout)
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "clone",
            source,
        })?;
    let tree = repo
        .head()
        .and_then(|h| h.peel_to_tree())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read cloned tree",
            source,
        })?;
    check_tree(bucket, &repo, &tree, limits)?;

    repo.checkout_head(Some(CheckoutBuilder::new().safe().recreate_missing(true)))
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "checkout cloned tree",
            source,
        })?;

    Ok(())
}

fn open(bucket: &str, path: &Path) -> Result<Repository, BucketError> {
    // Managed clones must not redirect metadata or workspace operations elsewhere.
    storage::directory(&path.join(".git"))?;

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

pub(super) fn revision(bucket: &str, checkout: &Path) -> Result<String, BucketError> {
    let repo = open(bucket, checkout)?;
    repo.head()
        .and_then(|h| h.peel_to_commit())
        .map(|c| c.id().to_string())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read revision",
            source,
        })
}

fn upstream(repo: &Repository) -> Result<git2::Reference<'_>, git2::Error> {
    let head = repo.head()?;
    let name = head.shorthand()?;
    Ok(repo
        .find_branch(name, BranchType::Local)?
        .upstream()?
        .into_reference())
}

fn check_clean(bucket: &str, repo: &Repository) -> Result<(), BucketError> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(true)
        .recurse_ignored_dirs(true);

    if repo.state() != RepositoryState::Clean
        || repo.head_detached().map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read HEAD",
            source,
        })?
        || !repo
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
        .and_then(|h| h.peel_to_commit())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read HEAD",
            source,
        })?;
    let upstream = upstream(repo)
        .and_then(|r| r.peel_to_commit())
        .map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read upstream",
            source,
        })?;
    let (ahead, _) = repo
        .graph_ahead_behind(head.id(), upstream.id())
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
    check_clean(bucket, &open(bucket, checkout)?)
}

pub(super) fn update(
    bucket: &str,
    checkout: &Path,
    limits: BucketLimits,
) -> Result<(), BucketError> {
    let repo = open(bucket, checkout)?;
    check_clean(bucket, &repo)?;

    {
        let mut remote = repo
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

        // A locally edited remote still has to obey the supported transport policy.
        if !url.starts_with("file://") {
            source(PathBuf::from(url))?;
        }

        remote
            .fetch(&[] as &[&str], Some(&mut fetch_options(limits)), None)
            .map_err(|source| BucketError::Git {
                bucket: bucket.to_owned(),
                operation: "fetch",
                source,
            })?;
    }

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

    check_tree(bucket, &repo, &tree, limits)?;

    // Safe checkout refuses collisions/edits. Advance the branch only after success.
    repo.checkout_tree(&target, Some(CheckoutBuilder::new().safe()))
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

    Ok(())
}

fn check_tree(
    bucket: &str,
    repo: &Repository,
    tree: &Tree<'_>,
    limits: BucketLimits,
) -> Result<(), BucketError> {
    let odb = repo.odb().map_err(|source| BucketError::Git {
        bucket: bucket.to_owned(),
        operation: "read object database",
        source,
    })?;

    let mut entries = 0usize;
    let mut bytes = 0u64;
    let mut pending = vec![(tree.id(), 0usize)];

    while let Some((id, depth)) = pending.pop() {
        let tree = repo.find_tree(id).map_err(|source| BucketError::Git {
            bucket: bucket.to_owned(),
            operation: "read tree",
            source,
        })?;

        for entry in tree.iter() {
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
        }
    }

    Ok(())
}
