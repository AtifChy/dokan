//! Claims outlive disposable trees. Independent leases protect preparation before activation.
use std::{
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use super::{InstallStore, StateError, fs as owned};

const CLAIMS: &str = "workspaces";
const OPERATION: &str = "operation-";
const PREPARATION: &str = "txn-";
const JSON_EXTENSION: &str = "json";
const LOCK_EXTENSION: &str = "lock";
const RANDOM_BYTES: usize = 16;
const MAX_CLAIMS: usize = 1024;
const CLAIM_LIMIT: u64 = 4096;
const MAX_NODES: usize = 1_100_000;
const MAX_TREE_DEPTH: usize = 64;

/// Build the claim JSON path for `id` inside `claims`.
fn claim_file(claims: &Path, id: &str) -> PathBuf {
    super::state::json_file(claims, id)
}

/// Build the lease lock path for `id` inside `claims`.
fn lease_file(claims: &Path, id: &str) -> PathBuf {
    claims.join(format!("{id}.{LOCK_EXTENSION}"))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    schema: u32,
    id: String,
    preparation: bool,
    cleaning: bool,
}

pub(super) struct Workspace {
    root: InstallStore,
    directory: Option<TempDir>,
    path: PathBuf,
    claim: PathBuf,
    lease_path: PathBuf,
    lease: Option<File>,
}

impl Workspace {
    /// Reserve an empty directory and its externally locked claim before any payload writes.
    pub(super) fn create(root: &InstallStore, preparation: bool) -> Result<Self, StateError> {
        let _writer = root.lock()?;
        let claims = root.state().join(CLAIMS);
        owned::ensure_directory(&claims)?;
        let parent = if preparation {
            root.transactions()
        } else {
            root.work()
        };
        let directory = tempfile::Builder::new()
            .prefix(if preparation { PREPARATION } else { OPERATION })
            .rand_bytes(RANDOM_BYTES)
            .tempdir_in(&parent)
            .map_err(|e| owned::error("reserve workspace", &parent, e))?;
        let id = directory
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| owned::invalid(directory.path(), "invalid workspace name"))?
            .to_owned();
        let claim = claim_file(&claims, &id);
        let lease_path = lease_file(&claims, &id);
        let lease = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lease_path)
            .map_err(|e| owned::error("create workspace lease", &lease_path, e))?;
        match lease.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => return Err(StateError::Busy),
            Err(TryLockError::Error(source)) => {
                return Err(owned::error("lock workspace lease", &lease_path, source));
            }
        }
        owned::publish_json(
            &claim,
            &Claim {
                schema: 1,
                id,
                preparation,
                cleaning: false,
            },
            &root.work(),
        )?;
        checkpoint("claimed");
        let path = directory.path().to_owned();
        Ok(Self {
            root: root.clone(),
            directory: Some(directory),
            path,
            claim,
            lease_path,
            lease: Some(lease),
        })
    }

    /// Borrow the reserved path without transferring cleanup ownership.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Retain claimed preparation data while the operation lease protects journal handoff.
    pub(super) fn keep(mut self) -> PathBuf {
        if let Some(directory) = self.directory.take() {
            let _retained = directory.keep();
        }
        self.path.clone()
    }
}

impl Drop for Workspace {
    /// Leave failed cleanup claimed while releasing the lease for a later recovery pass.
    fn drop(&mut self) {
        if let Some(directory) = self.directory.take()
            && let Err(error) = directory.close()
        {
            tracing::error!(%error, "Workspace cleanup needs recovery");
        }
        // Close the handle before removing the separate lease on Windows.
        self.lease.take();
        // Activation may already hold the writer lease. Its next recovery clears retained claims.
        if let Ok(_writer) = self.root.lock() {
            let result = (|| {
                if owned::metadata(&self.claim)?.is_none() {
                    return Ok(());
                }
                let value: Claim = owned::json(&self.claim, CLAIM_LIMIT)?;
                if owned::metadata(&target(&self.root, &value))?.is_none() {
                    fs::remove_file(&self.claim)
                        .map_err(|e| owned::error("finish workspace claim", &self.claim, e))?;
                    fs::remove_file(&self.lease_path)
                        .map_err(|e| owned::error("finish workspace lease", &self.lease_path, e))?;
                }
                Ok::<_, StateError>(())
            })();
            if let Err(error) = result {
                tracing::error!(%error, "Workspace claim cleanup needs recovery");
            }
        }
    }
}

/// Accept only generated reservation names before using them as path components.
fn valid(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Map a validated ownership claim to its reserved namespace.
fn target(root: &InstallStore, claim: &Claim) -> PathBuf {
    (if claim.preparation {
        root.transactions()
    } else {
        root.work()
    })
    .join(&claim.id)
}

/// Bound operation trees independently of the smaller per-package installation tree budget.
fn check_tree(path: &Path) -> Result<(), StateError> {
    let mut pending = vec![(path.to_owned(), 0usize)];
    let mut count = 0;
    while let Some((path, depth)) = pending.pop() {
        count += 1;
        if count > MAX_NODES || depth > MAX_TREE_DEPTH {
            return Err(owned::invalid(&path, "workspace traversal limit exceeded"));
        }
        let meta = owned::metadata(&path)?
            .ok_or_else(|| owned::invalid(&path, "workspace changed during cleanup"))?;
        if meta.is_dir() {
            for entry in
                fs::read_dir(&path).map_err(|e| owned::error("inspect workspace", &path, e))?
            {
                let entry = entry.map_err(|e| owned::error("inspect workspace", &path, e))?;
                if pending.len() + count >= MAX_NODES {
                    return Err(owned::invalid(&path, "workspace entry limit exceeded"));
                }
                pending.push((entry.path(), depth + 1));
            }
        } else if !meta.is_file() {
            return Err(owned::invalid(&path, "special file in workspace"));
        }
    }
    Ok(())
}

/// Settle claimed orphans only after install/update journals, while both store leases are held.
pub(super) fn recover(
    root: &InstallStore,
    protected_preparations: &std::collections::BTreeSet<String>,
) -> Result<bool, StateError> {
    let claims = root.state().join(CLAIMS);
    owned::ensure_directory(&claims)?;
    let mut changed = false;
    let mut entries = Vec::new();
    for (index, entry) in fs::read_dir(&claims)
        .map_err(|e| owned::error("read workspace claims", &claims, e))?
        .enumerate()
    {
        if index >= MAX_CLAIMS * 2 {
            return Err(owned::invalid(
                &claims,
                "workspace claim count limit exceeded",
            ));
        }
        entries.push(
            entry
                .map_err(|e| owned::error("read workspace claim", &claims, e))?
                .path(),
        );
    }
    for path in &entries {
        if path.extension().is_none_or(|s| s != JSON_EXTENSION) {
            continue;
        }
        let mut claim: Claim = owned::json(path, CLAIM_LIMIT)?;
        if claim.schema != 1
            || !valid(
                &claim.id,
                if claim.preparation {
                    PREPARATION
                } else {
                    OPERATION
                },
            )
            || path.file_stem().and_then(|s| s.to_str()) != Some(claim.id.as_str())
        {
            return Err(owned::invalid(path, "invalid workspace claim"));
        }
        if claim.preparation && protected_preparations.contains(&claim.id) {
            continue;
        }
        let lease_path = path.with_extension(LOCK_EXTENSION);
        let lease = owned::file(&lease_path)?;
        match lease.try_lock() {
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => {
                return Err(owned::error("lock abandoned workspace", &lease_path, e));
            }
            Ok(()) => (),
        }
        let target = target(root, &claim);
        if owned::metadata(&target)?.is_some() {
            owned::directory(&target)?;
            check_tree(&target)?;
            claim.cleaning = true;
            owned::replace_json(path, &claim, &root.work())?;
            checkpoint("cleanup");
            fs::remove_dir_all(&target)
                .map_err(|e| owned::error("remove abandoned workspace", &target, e))?;
            checkpoint("removed");
        }
        fs::remove_file(path).map_err(|e| owned::error("finish abandoned claim", path, e))?;
        drop(lease);
        fs::remove_file(&lease_path)
            .map_err(|e| owned::error("finish abandoned lease", &lease_path, e))?;
        changed = true;
        tracing::warn!(workspace = %claim.id, "Removed abandoned installation workspace");
    }
    // A crash before claim publication leaves an empty reservation and possibly a lease file.
    for path in entries {
        if path.extension().is_some_and(|s| s == LOCK_EXTENSION)
            && owned::metadata(&path)?.is_some()
            && owned::metadata(&path.with_extension(JSON_EXTENSION))?.is_none()
        {
            let lease = owned::file(&path)?;
            match lease.try_lock() {
                Ok(()) => {
                    drop(lease);
                    fs::remove_file(&path)
                        .map_err(|e| owned::error("remove unused workspace lease", &path, e))?;
                }
                Err(TryLockError::WouldBlock) => (),
                Err(TryLockError::Error(e)) => {
                    return Err(owned::error("lock unused workspace lease", &path, e));
                }
            }
        }
    }
    for (parent, prefix) in [(root.transactions(), PREPARATION), (root.work(), OPERATION)] {
        for (index, entry) in fs::read_dir(&parent)
            .map_err(|e| owned::error("read workspace reservations", &parent, e))?
            .enumerate()
        {
            if index >= MAX_CLAIMS {
                return Err(owned::invalid(
                    &parent,
                    "workspace reservation limit exceeded",
                ));
            }
            let entry =
                entry.map_err(|e| owned::error("read workspace reservation", &parent, e))?;
            let id = entry.file_name();
            let Some(id) = id.to_str() else { continue };
            if !id.starts_with(prefix) || owned::metadata(&claim_file(&claims, id))?.is_some() {
                continue;
            }
            owned::directory(&entry.path())?;
            if valid(id, prefix)
                && fs::read_dir(entry.path())
                    .map_err(|e| owned::error("inspect empty reservation", &entry.path(), e))?
                    .next()
                    .is_none()
            {
                fs::remove_dir(entry.path())
                    .map_err(|e| owned::error("remove empty reservation", &entry.path(), e))?;
                changed = true;
            } else {
                tracing::warn!(path = %entry.path().display(), "Preserving unclaimed installation workspace");
            }
        }
    }
    Ok(changed)
}

/// Unit fixtures terminate at real claim and cleanup boundaries without production switches.
fn checkpoint(_name: &str) {
    #[cfg(test)]
    if std::env::var("DOKAN_WORK_CRASH").is_ok_and(|v| v == _name) {
        std::process::exit(87);
    }
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
