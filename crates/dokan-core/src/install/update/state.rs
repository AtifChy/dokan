//! Replacement intent is independent of installation and deferred retirement intent.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::super::{
    CleanupInspection, CleanupPackageInspection, CleanupPackageResult, CleanupReport, InstallStore,
    InstalledPackage, InstalledRecord, StateError, current, fs as owned, persist, shims,
    state::{
        self, CURRENT_DIR, CURRENT_PREFIX, GENERATIONS_DIR, InstallContext, LOCK_FILE,
        MANIFEST_FILE, MANIFEST_LIMIT, OPERATION_LOCK, PAYLOAD_DIR, RECORD_FILE, RECORD_LIMIT,
        optional_directory,
    },
};
use crate::{CancellationToken, LoadedManifest, StagedPackage, StagingLimits};

const UPDATE_FILE: &str = "update.json";
const UPDATES_DIR: &str = "updates";
const UPDATE_SCHEMA: u32 = 1;
const UPDATE_LIMIT: u64 = 256 * 1024;
const WORK_PREFIX: &str = "update-";
const OWNER_FILE: &str = "owner.json";
const BACKUP_DIR: &str = "rollback";
const DISPLACED_DIR: &str = "displaced";
const RETIRE_PREFIX: &str = "retire-";
const MAX_DEFERRED_GENERATIONS: usize = 3;
const MAX_DEFERRED_WORKSPACES: usize = 4;

type BusyIo = (PathBuf, std::io::Error);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Prepared,
    OldScripts,
    Deactivating,
    NewHooks,
    NewNative,
    RestoringOld,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: u32,
    old: InstalledRecord,
    generation: String,
    phase: Phase,
    backup_ready: bool,
    #[serde(default)]
    scripts_started: bool,
    #[serde(default)]
    hook: Option<(crate::HookPhase, bool)>,
    owned_environment: Vec<super::super::EnvironmentChange>,
    foreign_environment: Vec<String>,
    #[serde(default)]
    old_selected_shims: Option<BTreeSet<String>>,
    #[serde(default)]
    new_selected_shims: Option<BTreeSet<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retirement {
    schema: u32,
    name: String,
    generation: String,
    remove: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workspaces: Vec<String>,
}

pub(super) struct Transaction {
    pub root: InstallStore,
    pub record: InstalledRecord,
    pub base: PathBuf,
    journal: Journal,
    _operation: File,
}

impl InstallStore {
    /// Validate an existing update journal directory without creating it.
    pub(in crate::install) fn validate_update_journal_directory(&self) -> Result<(), StateError> {
        optional_directory(&self.state().join(UPDATES_DIR))?;
        Ok(())
    }

    /// Recover package updates independently without replaying scripts.
    pub(in crate::install) fn recover_update_locked(&self) -> Result<bool, StateError> {
        let directory = self.state().join(UPDATES_DIR);
        owned::ensure_directory(&directory)?;
        let legacy = self.state().join(UPDATE_FILE);
        if owned::metadata(&legacy)?.is_some() {
            let journal: Journal = owned::json(&legacy, UPDATE_LIMIT)?;
            validate_journal(&journal, &legacy)?;
            let target = update_journal(self, &journal.old.name);
            if owned::metadata(&target)?.is_some() {
                return Err(owned::invalid(
                    &target,
                    "legacy update journal collides with pending update",
                ));
            }
            owned::publish_json(&target, &journal, &self.work())?;
            fs::remove_file(&legacy)
                .map_err(|e| owned::error("migrate update journal", &legacy, e))?;
        }
        let mut journals = Vec::new();
        for entry in fs::read_dir(&directory)
            .map_err(|e| owned::error("list update journals", &directory, e))?
        {
            let entry = entry.map_err(|e| owned::error("list update journals", &directory, e))?;
            let path = entry.path();
            if !entry
                .file_type()
                .map_err(|e| owned::error("inspect update journal", &path, e))?
                .is_file()
            {
                return Err(owned::invalid(&path, "unexpected update journal entry"));
            }
            let filename = entry
                .file_name()
                .into_string()
                .map_err(|_| owned::invalid(&path, "non-text update journal name"))?;
            let package = filename
                .strip_suffix(".json")
                .ok_or_else(|| owned::invalid(&path, "unexpected update journal name"))?;
            if state::name(package)? != package {
                return Err(owned::invalid(&path, "noncanonical update journal name"));
            }
            let journal: Journal = owned::json(&path, UPDATE_LIMIT)?;
            validate_journal(&journal, &path)?;
            if journal.old.name != package {
                return Err(owned::invalid(&path, "update journal identity mismatch"));
            }
            journals.push((path, journal));
        }
        let mut recovered = false;
        for (path, journal) in journals {
            tracing::warn!(package = %journal.old.name, phase = ?journal.phase, "Recovering package update");
            match settle(self, &journal, &path) {
                Ok(()) => recovered = true,
                Err(error) => {
                    tracing::warn!(package = %journal.old.name, %error, "Package update recovery remains pending")
                }
            }
        }
        Ok(recovered)
    }

    /// List interrupted update journals without recovering them.
    pub(in crate::install) fn pending_update_labels(&self) -> Result<Vec<String>, StateError> {
        let mut labels = Vec::new();
        if owned::metadata(&self.state().join(UPDATE_FILE))?.is_some() {
            labels.push("update journal".to_owned());
        }
        let updates_dir = self.state().join(UPDATES_DIR);
        if owned::metadata(&updates_dir)?.is_some() {
            for entry in fs::read_dir(&updates_dir)
                .map_err(|e| owned::error("list update journals", &updates_dir, e))?
            {
                let entry =
                    entry.map_err(|e| owned::error("list update journals", &updates_dir, e))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(app) = name.strip_suffix(".json") {
                    labels.push(format!("update journal for {app}"));
                }
            }
        }
        Ok(labels)
    }

    /// Inspect all retirement records under shared locks. Keep valid rows if another app is corrupt.
    pub(crate) fn inspect_deferred_readonly(
        path: &Path,
        global: bool,
        rows: &mut Vec<super::DeferredCleanup>,
        errors: &mut Vec<String>,
    ) -> Result<(), StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok(());
        };
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        let dir = root.state();
        if !optional_directory(&dir)? {
            return Ok(());
        }
        for entry in
            fs::read_dir(&dir).map_err(|e| owned::error("list retirement journals", &dir, e))?
        {
            let entry = entry.map_err(|e| owned::error("list retirement journals", &dir, e))?;
            let file = entry.file_name();
            let Some(name) = file
                .to_str()
                .and_then(|s| s.strip_prefix(RETIRE_PREFIX))
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            let inspect = || {
                if state::name(name)? != name {
                    return Err(owned::invalid(
                        &entry.path(),
                        "noncanonical retirement journal name",
                    ));
                }
                let (_, value) = load_retirement(&root, name)?
                    .ok_or_else(|| owned::invalid(&entry.path(), "missing retirement journal"))?;
                root.validate_package_read_layout()?;
                let active = root.read_package(&root.apps().join(name), name)?;
                root.deferred_summary(&value, &active.record.generation, global)
            };
            match inspect() {
                Ok(row) => rows.push(row),
                Err(error) => errors.push(format!(
                    "{} {name}: {error}",
                    if global { "global" } else { "user" }
                )),
            }
        }
        Ok(())
    }

    pub(in crate::install) fn has_pending_update(&self, name: &str) -> Result<bool, StateError> {
        owned::metadata(&update_journal(self, name)).map(|value| value.is_some())
    }

    pub(in crate::install) fn pending_update_records(
        &self,
    ) -> Result<Vec<InstalledRecord>, StateError> {
        let directory = self.state().join(UPDATES_DIR);
        if owned::metadata(&directory)?.is_none() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        for entry in fs::read_dir(&directory)
            .map_err(|e| owned::error("list update journals", &directory, e))?
        {
            let entry = entry.map_err(|e| owned::error("list update journals", &directory, e))?;
            let path = entry.path();
            let filename = entry
                .file_name()
                .into_string()
                .map_err(|_| owned::invalid(&path, "non-text update journal name"))?;
            let package = filename
                .strip_suffix(".json")
                .ok_or_else(|| owned::invalid(&path, "unexpected update journal name"))?;
            let journal: Journal = owned::json(&path, UPDATE_LIMIT)?;
            validate_journal(&journal, &path)?;
            if journal.old.name != package {
                return Err(owned::invalid(&path, "update journal identity mismatch"));
            }
            records.push(journal.old);
        }
        Ok(records)
    }

    /// Retry all deferred cleanup for a package and fail with a busy error if files remain locked.
    pub(in crate::install) fn retry_retirement(&self, name: &str) -> Result<(), StateError> {
        match self.prune_retirement(name)? {
            None => Ok(()),
            Some((_, (path, source))) => Err(StateError::DeferredCleanupBusy {
                name: name.to_owned(),
                path,
                source,
            }),
        }
    }

    /// Prune unlocked deferred cleanup and admit another update unless a deferral bound is full.
    fn reconcile_retirement_for_update(&self, name: &str) -> Result<(), StateError> {
        let Some((remaining, (path, source))) = self.prune_retirement(name)? else {
            return Ok(());
        };
        if self.retirement_at_limit(
            name,
            remaining.remove.len() + usize::from(remaining.restore.is_some()),
            remaining.workspaces.len()
                + usize::from(owned::metadata(&workspace(self, &remaining.generation))?.is_some()),
        )? {
            return Err(StateError::DeferredCleanupLimit {
                name: name.to_owned(),
                path,
                source,
            });
        }
        Ok(())
    }

    /// Apply the same admission bounds in diagnostics and after pruning for an update.
    fn retirement_at_limit(
        &self,
        name: &str,
        generations: usize,
        workspaces: usize,
    ) -> Result<bool, StateError> {
        let dir = self.apps().join(name).join(GENERATIONS_DIR);
        owned::directory(&dir)?;
        let mut retained = 0;
        for entry in fs::read_dir(&dir)
            .map_err(|e| owned::error("inspect retained generations", &dir, e))?
            .take(state::MAX_GENERATIONS)
        {
            entry.map_err(|e| owned::error("inspect retained generation", &dir, e))?;
            retained += 1;
        }
        Ok(workspaces >= MAX_DEFERRED_WORKSPACES
            || generations >= MAX_DEFERRED_GENERATIONS
            || retained >= state::MAX_GENERATIONS)
    }

    /// Count surviving removals, the restore obligation and both primary and carried workspaces.
    fn deferred_summary(
        &self,
        value: &Retirement,
        active: &str,
        global: bool,
    ) -> Result<super::DeferredCleanup, StateError> {
        let name = &value.name;
        if value.remove.iter().any(|g| g == active) || value.restore.as_deref() == Some(active) {
            return Err(owned::invalid(
                &retirement_path(self, name),
                "cannot retire the current generation",
            ));
        }
        let mut generations = usize::from(value.restore.is_some());
        for generation in &value.remove {
            let path = self.generation_path(name, generation);
            if optional_directory(&path)? {
                remaining_record(&path, name, generation)?;
                generations += 1;
            }
        }
        let mut workspaces = 0;
        let work = self.work();
        if optional_directory(&self.path().join(crate::layout::TEMP_DIR))?
            && optional_directory(&work)?
        {
            for generation in std::iter::once(&value.generation).chain(&value.workspaces) {
                let path = workspace(self, generation);
                if optional_directory(&path)? {
                    let restore = if generation == &value.generation {
                        value.restore.as_deref()
                    } else {
                        None
                    };
                    validate_workspace_owner(&path, name, generation, restore)?;
                    workspaces += 1;
                }
            }
        }
        Ok(super::DeferredCleanup {
            name: name.clone(),
            global,
            generations,
            workspaces,
            generation_limit: MAX_DEFERRED_GENERATIONS,
            workspace_limit: MAX_DEFERRED_WORKSPACES,
            restore: value.restore.is_some(),
            at_limit: self.retirement_at_limit(name, generations, workspaces)?,
        })
    }

    /// Attempt every deferred removal and restore entry, saving any still-busy subset.
    fn prune_retirement(&self, name: &str) -> Result<Option<(Retirement, BusyIo)>, StateError> {
        let Some((intent, value)) = load_retirement(self, name)? else {
            return Ok(None);
        };
        let current = self.apps().join(name).join(CURRENT_DIR);
        let mut remaining_remove = Vec::new();
        let mut remaining_restore = None;
        let mut remaining_workspaces = Vec::new();
        let mut busy: Option<(PathBuf, std::io::Error)> = None;

        for generation in &value.remove {
            let base = self.generation_path(name, generation);
            if owned::metadata(&base)?.is_none() {
                continue;
            }
            if current::check(&current, &base.join(PAYLOAD_DIR)).is_ok() {
                return Err(owned::invalid(
                    &base,
                    "cannot retire the current generation",
                ));
            }
            if let Some(record) = remaining_record(&base, name, generation)? {
                persist::unlink(
                    &base.join(PAYLOAD_DIR),
                    &self.persist().join(name),
                    &record.persistence,
                )?;
            }
            validate_remaining(&base, name, generation)?;
            match owned::remove_tree(&base) {
                Ok(()) => {}
                Err(StateError::Io { path, source, .. }) if is_busy_io_error(&source) => {
                    remaining_remove.push(generation.clone());
                    busy.get_or_insert((path, source));
                }
                Err(error) => return Err(error),
            }
        }

        let work = workspace(self, &value.generation);
        let work_exists = owned::metadata(&work)?.is_some();
        if let Some(restore_generation) = value.restore.as_deref() {
            let old = self.generation_path(name, restore_generation);
            if current::check(&current, &old.join(PAYLOAD_DIR)).is_ok() {
                return Err(owned::invalid(
                    &old,
                    "cannot restore the current generation",
                ));
            }
            if work_exists {
                let owner_path = work.join(OWNER_FILE);
                if owned::metadata(&owner_path)?.is_none() {
                    return Err(owned::invalid(
                        &work,
                        "update workspace ownership metadata is missing",
                    ));
                }
                let mut owner: Journal = owned::json(&owner_path, UPDATE_LIMIT)?;
                validate_journal(&owner, &work)?;
                if owner.old.name != name
                    || owner.generation != value.generation
                    || owner.old.generation != restore_generation
                {
                    return Err(owned::invalid(&work, "update workspace ownership mismatch"));
                }
                owner.backup_ready = true;
                owner.scripts_started = true;
                match restore_program(self, &owner) {
                    Ok(()) => {}
                    Err(StateError::Io { path, source, .. }) if is_busy_io_error(&source) => {
                        remaining_restore = Some(restore_generation.to_owned());
                        busy.get_or_insert((path, source));
                    }
                    Err(error) => return Err(error),
                }
            } else {
                let restored = self.read_generation(&old, name)?;
                if restored.record.generation != restore_generation {
                    return Err(owned::invalid(
                        &old,
                        "restored generation ownership mismatch",
                    ));
                }
            }
        }

        let primary_work_kept = if remaining_restore.is_some() {
            work_exists
        } else {
            match try_remove_workspace(self, name, &value.generation)? {
                Ok(()) => false,
                Err(error) => {
                    busy.get_or_insert(error);
                    true
                }
            }
        };
        for deferred_generation in &value.workspaces {
            match try_remove_workspace(self, name, deferred_generation)? {
                Ok(()) => {}
                Err(error) => {
                    remaining_workspaces.push(deferred_generation.clone());
                    busy.get_or_insert(error);
                }
            }
        }

        if remaining_remove.is_empty()
            && remaining_restore.is_none()
            && !primary_work_kept
            && remaining_workspaces.is_empty()
        {
            fs::remove_file(&intent).map_err(|e| owned::error("finish retirement", &intent, e))?;
            return Ok(None);
        }

        let updated = Retirement {
            schema: UPDATE_SCHEMA,
            name: value.name,
            generation: value.generation,
            remove: remaining_remove,
            restore: remaining_restore,
            workspaces: remaining_workspaces,
        };
        owned::replace_json(&intent, &updated, &self.work())?;
        let reason = busy.unwrap_or_else(|| {
            (
                intent,
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "files are still in use",
                ),
            )
        });
        Ok(Some((updated, reason)))
    }

    /// Inspect inactive generations and outdated cache entries without mutating storage.
    pub fn inspect_cleanup_readonly(
        path: &Path,
    ) -> Result<
        (
            CleanupInspection,
            Result<crate::CacheRemoval, crate::CacheError>,
        ),
        StateError,
    > {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok((
                CleanupInspection::default(),
                Ok(crate::CacheRemoval::default()),
            ));
        };
        root.validate_package_read_layout()?;
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        let installed = root.list_locked()?;
        let mut active_versions = BTreeMap::new();
        let mut apps = Vec::with_capacity(installed.len());
        let mut inspection = CleanupInspection::default();
        for package in installed {
            apps.push(package.record.name.clone());
            active_versions.insert(package.record.name.clone(), package.record.version.clone());
            let generations = root.apps().join(&package.record.name).join(GENERATIONS_DIR);
            let retirement = load_retirement(&root, &package.record.name)?;
            let deferred = retirement
                .as_ref()
                .map(|(_, value)| {
                    root.deferred_summary(
                        value,
                        &package.record.generation,
                        package.record.scope == crate::InstallScope::Global,
                    )
                })
                .transpose()?;
            let mut old_versions = Vec::new();
            let mut bytes = 0u64;
            for (count, entry) in fs::read_dir(&generations)
                .map_err(|error| {
                    owned::error("inspect installed generations", &generations, error)
                })?
                .enumerate()
            {
                if count >= state::MAX_GENERATIONS {
                    return Err(owned::invalid(
                        &generations,
                        "too many retained generations",
                    ));
                }
                let entry = entry.map_err(|error| {
                    owned::error("inspect installed generation", &generations, error)
                })?;
                let generation = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| owned::invalid(&entry.path(), "invalid generation name"))?;
                if !state::generation(&generation) {
                    return Err(owned::invalid(&entry.path(), "unrecognized generation"));
                }
                if generation == package.record.generation {
                    continue;
                }
                // A partially deleted generation may have lost its payload or metadata.
                if retirement.as_ref().is_some_and(|(_, value)| {
                    value.remove.contains(&generation)
                        || value.restore.as_deref() == Some(&generation)
                }) {
                    let path = entry.path();
                    if let Some(record) =
                        remaining_record(&path, &package.record.name, &generation)?
                    {
                        old_versions.push(record.version);
                    }
                    bytes = bytes.saturating_add(owned::tree_bytes(&path)?);
                    continue;
                }
                let old = root.read_generation(&entry.path(), &package.record.name)?;
                if old.record.generation != generation {
                    return Err(owned::invalid(&entry.path(), "generation record mismatch"));
                }
                bytes = bytes.saturating_add(owned::tree_bytes(&entry.path())?);
                old_versions.push(old.record.version);
            }
            let pending_retirement = deferred.is_some();
            if !old_versions.is_empty() || pending_retirement {
                inspection.packages.push(CleanupPackageInspection {
                    name: package.record.name,
                    active_version: package.record.version,
                    old_versions,
                    bytes,
                    pending_retirement,
                    deferred,
                });
            }
        }
        let cache = crate::ArtifactCache::inspect_for_apps(
            &root.cache(),
            Some(&apps),
            Some(&active_versions),
        );
        Ok((inspection, cache))
    }

    /// Remove every inactive owned generation while preserving the active one and saved data.
    pub fn cleanup(&self, packages: Option<&[String]>) -> Result<CleanupReport, StateError> {
        self.cleanup_inner(packages, false)
            .map(|(report, _)| report)
    }

    /// Clean generations and stale cache references under one installation operation lease.
    pub fn cleanup_with_cache(
        &self,
        packages: Option<&[String]>,
    ) -> Result<
        (
            CleanupReport,
            Result<crate::CacheRemoval, crate::CacheError>,
        ),
        StateError,
    > {
        self.cleanup_inner(packages, true)
    }

    /// Hold install-state leases through generation validation, retirement and optional cache pruning.
    fn cleanup_inner(
        &self,
        packages: Option<&[String]>,
        clean_cache: bool,
    ) -> Result<
        (
            CleanupReport,
            Result<crate::CacheRemoval, crate::CacheError>,
        ),
        StateError,
    > {
        let _operation = self.operation_lock()?;
        self.check_layout()?;
        let _guard = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;

        let installed = self.list_locked()?;
        let selected = match packages {
            None => installed,
            Some(names) => {
                let mut unique = BTreeSet::new();
                let mut selected = Vec::with_capacity(names.len());
                for name in names {
                    let name = state::name(name)?;
                    if !unique.insert(name.clone()) {
                        continue;
                    }
                    selected.push(
                        installed
                            .iter()
                            .find(|package| package.record.name == name)
                            .cloned()
                            .ok_or_else(|| StateError::NotInstalled { name })?,
                    );
                }
                selected
            }
        };

        let mut report = CleanupReport::default();
        for package in selected {
            let completed_deferred =
                owned::metadata(&retirement_path(self, &package.record.name))?.is_some();
            self.retry_retirement(&package.record.name)?;
            let generations = self.apps().join(&package.record.name).join(GENERATIONS_DIR);
            let mut remove = Vec::new();
            let mut removed_versions = Vec::new();
            let mut removed_bytes = 0u64;
            for (count, entry) in fs::read_dir(&generations)
                .map_err(|error| {
                    owned::error("inspect installed generations", &generations, error)
                })?
                .enumerate()
            {
                if count >= state::MAX_GENERATIONS {
                    return Err(owned::invalid(
                        &generations,
                        "too many retained generations",
                    ));
                }
                let entry = entry.map_err(|error| {
                    owned::error("inspect installed generation", &generations, error)
                })?;
                let generation = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| owned::invalid(&entry.path(), "invalid generation name"))?;
                if !state::generation(&generation) {
                    return Err(owned::invalid(&entry.path(), "unrecognized generation"));
                }
                if generation == package.record.generation {
                    continue;
                }
                let old = self.read_generation(&entry.path(), &package.record.name)?;
                if old.record.generation != generation {
                    return Err(owned::invalid(&entry.path(), "generation record mismatch"));
                }
                removed_bytes = removed_bytes.saturating_add(owned::tree_bytes(&entry.path())?);
                remove.push(generation);
                removed_versions.push(old.record.version);
            }
            if !remove.is_empty() {
                let intent = Retirement {
                    schema: UPDATE_SCHEMA,
                    name: package.record.name.clone(),
                    generation: package.record.generation.clone(),
                    remove,
                    restore: None,
                    workspaces: Vec::new(),
                };
                owned::replace_json(
                    &retirement_path(self, &package.record.name),
                    &intent,
                    &self.work(),
                )?;
                self.retry_retirement(&package.record.name)?;
            }
            report.packages.push(CleanupPackageResult {
                name: package.record.name,
                active_version: package.record.version,
                completed_deferred,
                removed_versions,
                removed_bytes,
            });
        }
        let cache_result = if clean_cache {
            let active_versions: BTreeMap<_, _> = report
                .packages
                .iter()
                .map(|package| (package.name.clone(), package.active_version.clone()))
                .collect();
            let apps: Vec<_> = active_versions.keys().cloned().collect();
            crate::ArtifactCache::remove_for_apps(
                &self.cache(),
                Some(&apps),
                Some(&active_versions),
            )
        } else {
            Ok(crate::CacheRemoval::default())
        };
        Ok((report, cache_result))
    }
}

impl Transaction {
    /// Acquire the lifecycle lease, revalidate the active snapshot and reserve a stable private generation.
    pub fn begin(
        root: &InstallStore,
        stage: StagedPackage,
        manifest: &LoadedManifest,
        source: PathBuf,
        old: &InstalledPackage,
        context: InstallContext<'_>,
    ) -> Result<Self, StateError> {
        let operation = root.operation_lock()?;
        let _writer = root.lock()?;
        root.recover_locked()?;
        root.reconcile_retirement_for_update(&old.record.name)?;
        let active = root.read_package(&root.apps().join(&old.record.name), &old.record.name)?;
        if active.record.scope != context.scope {
            return Err(StateError::ScopeMismatch {
                name: old.record.name.clone(),
            });
        }
        if active.record.held {
            return Err(StateError::Held {
                name: old.record.name.clone(),
            });
        }
        if active.record != old.record
            || (old.record.bucket.is_none() && source != old.record.source_manifest)
            || old
                .record
                .bucket
                .as_deref()
                .is_some_and(|bucket| context.bucket != Some(bucket))
        {
            return Err(StateError::DependencyChanged {
                name: old.record.name.clone(),
            });
        }
        root.check_dependencies(context.dependencies, old.record.architecture)?;
        super::super::integrations::verify_owned(&old.record)?;
        let inventory = if old.record.shims.is_empty() {
            Vec::new()
        } else {
            root.list_locked()?
        };
        shims::verify_provider_removal(
            &root.shims(),
            &old.record.shims,
            old.record.shim_launcher_sha256.as_deref(),
            &inventory,
            Some(&old.record.name),
        )?;
        let old_selected_shims = shims::active_aliases(
            &root.shims(),
            &old.record.shims,
            old.record.shim_launcher_sha256.as_deref(),
        )?;
        persist::links(
            &old.payload,
            &root.persist().join(&old.record.name),
            &old.record.persistence,
        )?;
        drop(_writer);
        let mut prepared =
            root.prepare_inner(stage, manifest, source, old.record.architecture, None, true)?;
        prepared.record.extensions = old.record.extensions.clone();
        root.contextualize(&mut prepared, context)?;
        let _writer = root.lock()?;
        let (owned_environment, foreign_environment) = old
            .record
            .environment_target
            .as_ref()
            .map(|target| target.owned_changes(&old.record.environment))
            .transpose()?
            .unwrap_or_default();
        let required_environment = manifest
            .manifest()
            .architecture
            .get(&old.record.architecture)
            .and_then(|v| v.env_set.as_ref())
            .or(manifest.manifest().installation.env_set.as_ref());
        if required_environment.is_some_and(|values| {
            values.keys().any(|key| {
                foreign_environment
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(key))
            })
        }) {
            return Err(owned::invalid(
                Path::new("env_set"),
                "environment value is no longer owned by this package",
            ));
        }
        let journal = Journal {
            schema: UPDATE_SCHEMA,
            old: old.record.clone(),
            generation: prepared.record.generation.clone(),
            phase: Phase::Prepared,
            backup_ready: false,
            scripts_started: false,
            hook: None,
            owned_environment,
            foreign_environment,
            old_selected_shims: Some(old_selected_shims),
            new_selected_shims: None,
        };
        let base = root.generation_path(&old.record.name, &journal.generation);
        owned::ensure_directory(&root.state().join(UPDATES_DIR))?;
        owned::publish_json(
            &update_journal(root, &old.record.name),
            &journal,
            &root.work(),
        )?;
        let transaction = prepared.directory.keep();
        fs::rename(&transaction, &base)
            .map_err(|e| owned::error("reserve update generation", &base, e))?;
        let work = workspace(root, &journal.generation);
        owned::ensure_directory(&work)?;
        owned::write_new(
            &work.join(OWNER_FILE),
            &serde_json::to_vec(&journal).map_err(|source| StateError::Json {
                path: work.clone(),
                source,
            })?,
        )?;
        Ok(Self {
            root: root.clone(),
            record: prepared.record,
            base,
            journal,
            _operation: operation,
        })
    }

    /// Preserve only old program files when removal scripts may destroy them, excluding all persist links.
    pub fn backup(
        &mut self,
        limits: StagingLimits,
        cancel: &CancellationToken,
    ) -> Result<(), StateError> {
        let old = &self.journal.old;
        let base = self.root.generation_path(&old.name, &old.generation);
        let links = persist::links(
            &base.join(PAYLOAD_DIR),
            &self.root.persist().join(&old.name),
            &old.persistence,
        )?;
        copy_program(
            &base,
            &workspace(&self.root, &self.journal.generation).join(BACKUP_DIR),
            &links,
            limits,
            cancel,
        )?;
        self.journal.backup_ready = true;
        self.save()
    }

    /// Persist each script/native boundary before starting its effects.
    pub fn phase(&mut self, phase: Phase) -> Result<(), StateError> {
        if phase == Phase::OldScripts {
            self.journal.scripts_started = true;
        }
        self.journal.phase = phase;
        self.journal.hook = None;
        self.save()
    }

    /// Record individual hook boundaries without authorizing script replay during recovery.
    #[cfg(windows)]
    pub fn hook(&mut self, phase: crate::HookPhase, running: bool) -> Result<(), StateError> {
        self.journal.hook = Some((phase, running));
        self.save()
    }

    /// Retain old persistence references for post-uninstall, removing only its published native ownership.
    pub fn deactivate(&mut self) -> Result<(), StateError> {
        let _writer = self.root.lock()?;
        let old = &self.journal.old;
        self.journal.phase = Phase::Deactivating;
        self.save()?;
        super::super::integrations::remove(old)?;
        let selected = old_selected_shims(&self.journal);
        shims::remove(
            &self.root.shims(),
            &selected_shims(&old.shims, &selected),
            old.shim_launcher_sha256.as_deref(),
        )?;
        unlink_current(&self.root, old)?;
        if let Some(target) = &old.environment_target {
            target.remove(&self.journal.owned_environment)?;
        }
        Ok(())
    }

    /// Publish the new path and command ownership after durable rollback admission.
    pub fn expose(&mut self) -> Result<PathBuf, StateError> {
        let _writer = self.root.lock()?;
        let providers = if self.record.shims.is_empty() {
            Vec::new()
        } else {
            self.root.list_locked()?
        };
        let old_selected = old_selected_shims(&self.journal);
        let selected = shims::preflight_update_selection(
            &self.root.shims(),
            &self.journal.old.shims,
            &old_selected,
            &self.record.shims,
            self.record.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        self.journal.new_selected_shims = Some(selected.clone());
        self.journal.phase = Phase::NewNative;
        self.save()?;
        publish_current(&self.root, &self.record)?;
        shims::select_provider(
            &self.root.shims(),
            &self.base,
            &selected_shims(&self.record.shims, &selected),
            self.record.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        let dropped = self
            .journal
            .old
            .shims
            .iter()
            .filter(|shim| old_selected.contains(&shim.name) && !selected.contains(&shim.name))
            .cloned()
            .collect::<Vec<_>>();
        shims::remove_provider(
            &self.root.shims(),
            &dropped,
            self.journal.old.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        Ok(self.root.apps().join(&self.record.name).join(CURRENT_DIR))
    }

    /// Extend durable update selection before publishing late helper-created aliases.
    #[cfg(windows)]
    pub fn add_late_shims(
        &mut self,
        requests: Vec<shims::LateShimRequest>,
        inputs: shims::Inputs<'_>,
    ) -> Result<(), StateError> {
        if requests.is_empty() {
            return Ok(());
        }
        let first_added =
            self.root
                .prepare_late_shims(&mut self.record, &self.base, requests, inputs)?;

        let _writer = self.root.lock()?;
        if self.journal.phase != Phase::NewNative {
            return Err(owned::invalid(
                &self.base,
                "late shims require an exposed update candidate",
            ));
        }
        let old_selected = old_selected_shims(&self.journal);
        let providers = self.root.list_locked()?;
        let selected = shims::preflight_update_selection(
            &self.root.shims(),
            &self.journal.old.shims,
            &old_selected,
            &self.record.shims,
            self.record.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        let added = &self.record.shims[first_added..];
        if added.iter().any(|shim| !selected.contains(&shim.name)) {
            return Err(owned::invalid(
                &self.root.shims(),
                "late shim alias is no longer available",
            ));
        }

        self.journal.new_selected_shims = Some(selected);
        self.save()?;
        shims::publish(
            &self.root.shims(),
            &self.base,
            added,
            self.record.shim_launcher_sha256.as_deref(),
        )
    }

    /// Reject required variables whose ownership was changed outside dokan before this update.
    pub fn check_environment(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), StateError> {
        if values.keys().any(|key| {
            self.journal
                .foreign_environment
                .iter()
                .any(|n| n.eq_ignore_ascii_case(key))
        }) {
            return Err(owned::invalid(
                Path::new("env_set"),
                "environment value is no longer owned by this package",
            ));
        }
        if let Some(target) = &self.journal.old.environment_target {
            target.check_baseline(&self.journal.owned_environment, values)?;
        }
        Ok(())
    }

    /// Restore coherent native state on failure while keeping unresolved intent available for recovery.
    pub fn rollback(&self) -> Result<(), StateError> {
        let _writer = self.root.lock()?;
        let path = update_journal(&self.root, &self.journal.old.name);
        settle(&self.root, &self.journal, &path)
    }

    /// Commit metadata and new native ownership, then retire older generations independently.
    pub fn commit(&mut self, manifest: &LoadedManifest) -> Result<InstalledPackage, StateError> {
        let _writer = self.root.lock()?;
        let links = persist::links(
            &self.base.join(PAYLOAD_DIR),
            &self.root.persist().join(&self.record.name),
            &self.record.persistence,
        )?;
        owned::tree_with_links(&self.base, &links)?;
        let bytes = serde_json::to_vec(manifest.document()).map_err(|source| StateError::Json {
            path: self.base.clone(),
            source,
        })?;
        if bytes.len() as u64 > MANIFEST_LIMIT {
            return Err(owned::invalid(&self.base, "installed manifest too large"));
        }
        self.record.manifest_sha256 = owned::digest(&bytes);
        self.record.updated_at = Some(crate::Timestamp::now());
        owned::replace_bytes(&self.base.join(MANIFEST_FILE), &bytes, &self.root.work())?;
        write_record(&self.root, &self.base, &self.record)?;
        if self.journal.backup_ready && self.journal.scripts_started {
            validate_restore_program(&self.root, &self.journal)?;
        } else {
            let old_base = self
                .root
                .generation_path(&self.record.name, &self.journal.old.generation);
            persist::unlink(
                &old_base.join(PAYLOAD_DIR),
                &self.root.persist().join(&self.record.name),
                &self.journal.old.persistence,
            )?;
        }
        prepare_retirement(&self.root, &self.journal)?;
        self.phase(Phase::Committed)?;
        settle(
            &self.root,
            &self.journal,
            &update_journal(&self.root, &self.journal.old.name),
        )?;
        let mut package = self
            .root
            .read_package(&self.root.apps().join(&self.record.name), &self.record.name)?;
        if owned::metadata(&retirement_path(&self.root, &self.record.name))?.is_some() {
            package.notices.push(
                "update committed with deferred cleanup. Close running programs to finish cleanup"
                    .to_owned(),
            );
        }
        Ok(package)
    }

    /// Replace the small intent document using same-filesystem metadata publication.
    fn save(&self) -> Result<(), StateError> {
        owned::replace_json(
            &update_journal(&self.root, &self.journal.old.name),
            &self.journal,
            &self.root.work(),
        )
    }
}

/// Validate every identity before deriving update-owned paths or accepting recovery data.
fn validate_journal(j: &Journal, path: &Path) -> Result<(), StateError> {
    state::validate_record(&j.old, &j.old.name, path)?;
    let old_aliases = j
        .old
        .shims
        .iter()
        .map(|shim| shim.name.as_str())
        .collect::<BTreeSet<_>>();
    let old_selected_valid = j.old_selected_shims.as_ref().is_none_or(|selected| {
        selected.len() <= 128
            && selected.iter().all(|alias| {
                state::name(alias).is_ok_and(|normalized| normalized == *alias)
                    && old_aliases.contains(alias.as_str())
            })
    });
    let new_selected_valid = j.new_selected_shims.as_ref().is_none_or(|selected| {
        selected.len() <= 128
            && selected
                .iter()
                .all(|alias| state::name(alias).is_ok_and(|normalized| normalized == *alias))
    });
    if j.schema != UPDATE_SCHEMA
        || !state::generation(&j.generation)
        || j.generation == j.old.generation
        || !old_selected_valid
        || !new_selected_valid
        || !super::super::environment::valid(&j.owned_environment)
        || j.owned_environment.iter().any(|c| {
            !j.old
                .environment
                .iter()
                .any(|original| c.retained_from(original))
        })
        || j.foreign_environment.len() > 64
        || j.foreign_environment
            .iter()
            .any(|n| !j.old.environment.iter().any(|c| c.name == *n))
    {
        return Err(owned::invalid(path, "invalid update journal"));
    }
    Ok(())
}

/// Derive disposable work strictly from the validated generation nonce.
fn workspace(root: &InstallStore, generation: &str) -> PathBuf {
    root.work().join(format!("{WORK_PREFIX}{generation}"))
}
/// Keep cleanup intent separate so a locked obsolete executable cannot block installed-state reads.
fn retirement_path(root: &InstallStore, name: &str) -> PathBuf {
    root.state().join(format!("{RETIRE_PREFIX}{name}.json"))
}
/// Derive a package-scoped update journal from a validated package identity.
fn update_journal(root: &InstallStore, name: &str) -> PathBuf {
    root.state().join(UPDATES_DIR).join(format!("{name}.json"))
}

fn old_selected_shims(journal: &Journal) -> BTreeSet<String> {
    journal.old_selected_shims.clone().unwrap_or_else(|| {
        journal
            .old
            .shims
            .iter()
            .map(|shim| shim.name.clone())
            .collect()
    })
}

fn selected_shims(
    records: &[super::super::InstalledShim],
    selected: &BTreeSet<String>,
) -> Vec<super::super::InstalledShim> {
    records
        .iter()
        .filter(|shim| selected.contains(&shim.name))
        .cloned()
        .collect()
}

fn validate_selected_shims(
    selected: &BTreeSet<String>,
    records: &[super::super::InstalledShim],
    path: &Path,
) -> Result<(), StateError> {
    if selected
        .iter()
        .any(|alias| !records.iter().any(|shim| shim.name == *alias))
    {
        return Err(owned::invalid(
            path,
            "selected shim is not in the package record",
        ));
    }
    Ok(())
}

/// Save a bounded installed record before any corresponding native effects.
pub(in crate::install) fn write_record(
    root: &InstallStore,
    base: &Path,
    record: &InstalledRecord,
) -> Result<(), StateError> {
    state::validate_record(record, &record.name, base)?;
    let bytes = serde_json::to_vec(record).map_err(|source| StateError::Json {
        path: base.to_owned(),
        source,
    })?;
    if bytes.len() as u64 > RECORD_LIMIT {
        return Err(owned::invalid(base, "installed record too large"));
    }
    owned::replace_bytes(&base.join(RECORD_FILE), &bytes, &root.work())
}

/// Remove only the journal-selected current link and its interrupted temporary link.
fn unlink_current(root: &InstallStore, record: &InstalledRecord) -> Result<(), StateError> {
    let active = root.apps().join(&record.name);
    current::unpublish(
        &active.join(CURRENT_DIR),
        &active.join(format!("{CURRENT_PREFIX}{}", record.generation)),
        &root
            .generation_path(&record.name, &record.generation)
            .join(PAYLOAD_DIR),
    )
}
/// Publish the selected recorded generation without adopting an unrelated current link.
fn publish_current(root: &InstallStore, record: &InstalledRecord) -> Result<(), StateError> {
    let active = root.apps().join(&record.name);
    current::publish(
        &active.join(CURRENT_DIR),
        &active.join(format!("{CURRENT_PREFIX}{}", record.generation)),
        &root
            .generation_path(&record.name, &record.generation)
            .join(PAYLOAD_DIR),
    )
}

/// Admit partially retired directories only from durable cleanup intent, rejecting substituted metadata.
fn validate_remaining(base: &Path, name: &str, generation: &str) -> Result<(), StateError> {
    remaining_record(base, name, generation)?;
    owned::tree(base)
}

/// Only journaled generations can be missing a record after a partial removal.
fn remaining_record(
    base: &Path,
    name: &str,
    generation: &str,
) -> Result<Option<InstalledRecord>, StateError> {
    owned::directory(base)?;
    let path = base.join(RECORD_FILE);
    if owned::metadata(&path)?.is_some() {
        let record: InstalledRecord = owned::json(&path, RECORD_LIMIT)?;
        state::validate_record(&record, name, &path)?;
        if record.generation != generation {
            return Err(owned::invalid(
                base,
                "retired generation ownership mismatch",
            ));
        }
        return Ok(Some(record));
    }
    Ok(None)
}

/// Return true when an I/O failure indicates files are busy or locked by another process.
fn is_busy_io_error(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145)) {
        return true;
    }
    false
}

/// Load and validate an existing package retirement record without mutating disk state.
fn load_retirement(
    root: &InstallStore,
    name: &str,
) -> Result<Option<(PathBuf, Retirement)>, StateError> {
    let intent = retirement_path(root, name);
    if owned::metadata(&intent)?.is_none() {
        return Ok(None);
    }
    let value: Retirement = owned::json(&intent, RECORD_LIMIT)?;
    let mut unique_remove = BTreeSet::new();
    let mut unique_workspaces = BTreeSet::new();
    if value.schema != UPDATE_SCHEMA
        || value.name != name
        || !state::generation(&value.generation)
        || value.remove.len() >= state::MAX_GENERATIONS
        || value.remove.iter().any(|g| {
            !state::generation(g) || *g == value.generation || !unique_remove.insert(g.as_str())
        })
        || value.restore.as_deref().is_some_and(|g| {
            !state::generation(g) || g == value.generation || unique_remove.contains(g)
        })
        || value.workspaces.len() > MAX_DEFERRED_WORKSPACES
        || value.workspaces.iter().any(|g| {
            !state::generation(g) || *g == value.generation || !unique_workspaces.insert(g.as_str())
        })
    {
        return Err(owned::invalid(
            &intent,
            "invalid deferred retirement intent",
        ));
    }
    Ok(Some((intent, value)))
}

/// Validate ownership and remove an update workspace, returning busy I/O failures without aborting.
fn try_remove_workspace(
    root: &InstallStore,
    name: &str,
    generation: &str,
) -> Result<Result<(), BusyIo>, StateError> {
    let work = workspace(root, generation);
    if owned::metadata(&work)?.is_none() {
        return Ok(Ok(()));
    }
    validate_workspace_owner(&work, name, generation, None)?;
    match remove_workspace(&work) {
        Ok(()) => Ok(Ok(())),
        Err(StateError::Io { path, source, .. }) if is_busy_io_error(&source) => {
            Ok(Err((path, source)))
        }
        Err(error) => Err(error),
    }
}

/// Verify the workspace belongs to the recorded update before counting or removing it.
fn validate_workspace_owner(
    work: &Path,
    name: &str,
    generation: &str,
    restore: Option<&str>,
) -> Result<(), StateError> {
    let owner_path = work.join(OWNER_FILE);
    if owned::metadata(&owner_path)?.is_some() {
        let owner: Journal = owned::json(&owner_path, UPDATE_LIMIT)?;
        validate_journal(&owner, work)?;
        if owner.old.name != name
            || owner.generation != generation
            || restore.is_some_and(|old| old != owner.old.generation)
        {
            return Err(owned::invalid(work, "update workspace ownership mismatch"));
        }
    } else if restore.is_some()
        || fs::read_dir(work)
            .map_err(|e| owned::error("inspect retirement workspace", work, e))?
            .next()
            .is_some()
    {
        return Err(owned::invalid(
            work,
            "update workspace ownership metadata is missing",
        ));
    }
    Ok(())
}

/// Capture the fixed set to retire while carrying forward any still-locked workspaces.
fn prepare_retirement(root: &InstallStore, j: &Journal) -> Result<(), StateError> {
    let prev = load_retirement(root, &j.old.name)?.map(|(_, value)| value);
    let generations = root.apps().join(&j.old.name).join(GENERATIONS_DIR);
    let mut remove = Vec::new();
    for (count, entry) in fs::read_dir(&generations)
        .map_err(|e| owned::error("inspect retained generations", &generations, e))?
        .enumerate()
    {
        if count >= state::MAX_GENERATIONS {
            return Err(owned::invalid(
                &generations,
                "too many retained generations",
            ));
        }
        let entry =
            entry.map_err(|e| owned::error("inspect retained generation", &generations, e))?;
        let generation = entry
            .file_name()
            .into_string()
            .map_err(|_| owned::invalid(&entry.path(), "invalid generation name"))?;
        if !state::generation(&generation) {
            return Err(owned::invalid(&entry.path(), "unrecognized generation"));
        }
        if generation != j.generation && generation != j.old.generation {
            let previously_tracked = prev.as_ref().is_some_and(|p| {
                p.remove.contains(&generation) || p.restore.as_deref() == Some(generation.as_str())
            });
            if previously_tracked {
                validate_remaining(&entry.path(), &j.old.name, &generation)?;
            } else {
                root.read_generation(&entry.path(), &j.old.name)?;
                owned::tree(&entry.path())?;
            }
            remove.push(generation);
        }
    }
    if remove.len() >= state::MAX_GENERATIONS {
        return Err(owned::invalid(
            &generations,
            "too many retained generations",
        ));
    }
    let mut workspaces = Vec::new();
    if let Some(prev) = prev {
        for candidate in std::iter::once(prev.generation).chain(prev.workspaces) {
            if candidate != j.generation
                && !workspaces.contains(&candidate)
                && owned::metadata(&workspace(root, &candidate))?.is_some()
            {
                workspaces.push(candidate);
            }
        }
    }
    let intent = Retirement {
        schema: UPDATE_SCHEMA,
        name: j.old.name.clone(),
        generation: j.generation.clone(),
        remove,
        restore: (j.backup_ready && j.scripts_started).then(|| j.old.generation.clone()),
        workspaces,
    };
    owned::replace_json(&retirement_path(root, &j.old.name), &intent, &root.work())
}

/// Validate rollback copy ownership without renaming a potentially busy old generation.
fn validate_restore_program(root: &InstallStore, j: &Journal) -> Result<(), StateError> {
    if !j.backup_ready || !j.scripts_started {
        return Ok(());
    }
    let work = workspace(root, &j.generation);
    let backup = work.join(BACKUP_DIR);
    let displaced = work.join(DISPLACED_DIR);
    let old = root.generation_path(&j.old.name, &j.old.generation);
    if owned::metadata(&backup)?.is_some() {
        let captured = root.read_generation(&backup, &j.old.name)?;
        if captured.record.generation != j.old.generation
            || captured.record.manifest_sha256 != j.old.manifest_sha256
        {
            return Err(owned::invalid(&backup, "rollback copy ownership mismatch"));
        }
        owned::tree(&backup)?;
        if owned::metadata(&old)?.is_some() && owned::metadata(&displaced)?.is_some() {
            return Err(owned::invalid(&displaced, "rollback displacement conflict"));
        }
    } else {
        let restored = root.read_generation(&old, &j.old.name)?;
        if restored.record.manifest_sha256 != j.old.manifest_sha256 {
            return Err(owned::invalid(
                &old,
                "restored generation ownership mismatch",
            ));
        }
    }
    Ok(())
}

/// Restore program files with resumable renames, never copying or rewinding shared saved data.
fn restore_program(root: &InstallStore, j: &Journal) -> Result<(), StateError> {
    if !j.backup_ready || !j.scripts_started {
        return Ok(());
    }
    let work = workspace(root, &j.generation);
    let backup = work.join(BACKUP_DIR);
    let displaced = work.join(DISPLACED_DIR);
    let old = root.generation_path(&j.old.name, &j.old.generation);
    if owned::metadata(&backup)?.is_some() {
        let captured = root.read_generation(&backup, &j.old.name)?;
        if captured.record.generation != j.old.generation
            || captured.record.manifest_sha256 != j.old.manifest_sha256
        {
            return Err(owned::invalid(&backup, "rollback copy ownership mismatch"));
        }
        owned::tree(&backup)?;
        if owned::metadata(&old)?.is_some() {
            persist::rollback(
                &old.join(PAYLOAD_DIR),
                &root.persist().join(&j.old.name),
                &j.old.persistence,
            )?;
            owned::tree(&old)?;
            if owned::metadata(&displaced)?.is_some() {
                return Err(owned::invalid(&displaced, "rollback displacement conflict"));
            }
            fs::rename(&old, &displaced)
                .map_err(|e| owned::error("retain changed old program files", &old, e))?;
        }
        fs::rename(&backup, &old)
            .map_err(|e| owned::error("restore old program files", &old, e))?;
    } else {
        let restored = root.read_generation(&old, &j.old.name)?;
        if restored.record.manifest_sha256 != j.old.manifest_sha256 {
            return Err(owned::invalid(
                &old,
                "restored generation ownership mismatch",
            ));
        }
    }
    Ok(())
}

/// Recover native publication or rollback without executing arbitrary recipe scripts.
fn settle(root: &InstallStore, j: &Journal, journal_path: &Path) -> Result<(), StateError> {
    let mut journal = j.clone();
    let j = &mut journal;
    let new = root.generation_path(&j.old.name, &j.generation);
    if j.phase == Phase::Committed {
        let package = root.read_generation(&new, &j.old.name)?;
        root.check_record_dependencies(&package.record)?;
        publish_current(root, &package.record)?;
        let providers = root.list_locked()?;
        let selected = j.new_selected_shims.clone().unwrap_or_else(|| {
            package
                .record
                .shims
                .iter()
                .map(|shim| shim.name.clone())
                .collect()
        });
        validate_selected_shims(&selected, &package.record.shims, journal_path)?;
        let new_selected = selected_shims(&package.record.shims, &selected);
        let old_selected = old_selected_shims(j);
        let dropped = j
            .old
            .shims
            .iter()
            .filter(|shim| old_selected.contains(&shim.name) && !selected.contains(&shim.name))
            .cloned()
            .collect::<Vec<_>>();
        shims::remove_provider(
            &root.shims(),
            &dropped,
            j.old.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        shims::select_provider(
            &root.shims(),
            &new,
            &new_selected,
            package.record.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        if let Some(target) = &package.record.environment_target {
            target.apply(&package.record.environment)?;
        }
        super::super::integrations::publish(&package.record, &new)?;
        persist::apply(
            &new.join(PAYLOAD_DIR),
            &root.persist().join(&j.old.name),
            &package.record.persistence,
        )?;
    } else {
        if j.phase == Phase::NewNative && owned::metadata(&new)?.is_some() {
            let record: InstalledRecord = owned::json(&new.join(RECORD_FILE), RECORD_LIMIT)?;
            state::validate_record(&record, &j.old.name, &new)?;
            if record.generation != j.generation {
                return Err(owned::invalid(&new, "new generation ownership mismatch"));
            }
            persist::rollback(
                &new.join(PAYLOAD_DIR),
                &root.persist().join(&j.old.name),
                &record.persistence,
            )?;
            if let Some(target) = &record.environment_target {
                target.remove(&record.environment)?;
            }
            super::super::integrations::remove(&record)?;
            let providers = root.list_locked()?;
            let selected = j
                .new_selected_shims
                .clone()
                .unwrap_or_else(|| record.shims.iter().map(|shim| shim.name.clone()).collect());
            validate_selected_shims(&selected, &record.shims, journal_path)?;
            shims::remove_provider(
                &root.shims(),
                &selected_shims(&record.shims, &selected),
                record.shim_launcher_sha256.as_deref(),
                &providers,
            )?;
            unlink_current(root, &record)?;
        }
        if j.phase != Phase::RestoringOld {
            j.scripts_started |= j.phase != Phase::Prepared;
            j.phase = Phase::RestoringOld;
            owned::replace_json(journal_path, j, &root.work())?;
        }
        restore_program(root, j)?;
        publish_current(root, &j.old)?;
        let old = root.generation_path(&j.old.name, &j.old.generation);
        super::super::integrations::publish(&j.old, &old)?;
        let providers = root.list_locked()?;
        let old_selected = old_selected_shims(j);
        shims::select_provider(
            &root.shims(),
            &old,
            &selected_shims(&j.old.shims, &old_selected),
            j.old.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        if let Some(target) = &j.old.environment_target {
            target.restore_owned(&j.owned_environment)?;
        }
        persist::apply(
            &old.join(PAYLOAD_DIR),
            &root.persist().join(&j.old.name),
            &j.old.persistence,
        )?;
        // Rollback deletion differs from committed retention. Reconcile it before clearing active intent.
        if owned::metadata(&new)?.is_some() {
            owned::remove_tree(&new)?;
        }
        let transaction = root.transactions().join(&j.generation);
        if owned::metadata(&transaction)?.is_some() {
            owned::remove_tree(&transaction)?;
        }
        let work = workspace(root, &j.generation);
        if owned::metadata(&work)?.is_some() {
            remove_workspace(&work)?;
        }
        if let Some((retirement, mut value)) = load_retirement(root, &j.old.name)?
            && value.generation == j.generation
        {
            value
                .remove
                .retain(|g| g != &j.generation && g != &j.old.generation);
            value.workspaces.retain(|g| g != &j.generation);
            value.restore = None;
            if value.remove.is_empty() && value.workspaces.is_empty() {
                fs::remove_file(&retirement)
                    .map_err(|e| owned::error("discard uncommitted retirement", &retirement, e))?;
            } else {
                value.generation = j.old.generation.clone();
                value.workspaces.retain(|g| g != &j.old.generation);
                owned::replace_json(&retirement, &value, &root.work())?;
            }
        }
    }
    fs::remove_file(journal_path)
        .map_err(|e| owned::error("finish update journal", journal_path, e))?;
    if j.phase == Phase::Committed
        && let Err(error) = root.retry_retirement(&j.old.name)
    {
        tracing::warn!(%error, package = %j.old.name,"Update committed with deferred cleanup");
    }
    Ok(())
}

/// Validate each bounded program copy independently before removing a journal-owned workspace.
fn remove_workspace(work: &Path) -> Result<(), StateError> {
    owned::directory(work)?;
    for entry in
        fs::read_dir(work).map_err(|e| owned::error("inspect update workspace", work, e))?
    {
        let entry = entry.map_err(|e| owned::error("inspect update workspace", work, e))?;
        if entry.file_name() == OWNER_FILE {
            owned::bytes(&entry.path(), UPDATE_LIMIT)?;
        } else if entry.file_name() == BACKUP_DIR || entry.file_name() == DISPLACED_DIR {
            owned::remove_tree(&entry.path())?;
        } else {
            return Err(owned::invalid(
                &entry.path(),
                "unrecognized update workspace entry",
            ));
        }
    }
    // Keep ownership metadata until all possibly locked payload trees are gone.
    let owner = work.join(OWNER_FILE);
    if owned::metadata(&owner)?.is_some() {
        fs::remove_file(&owner).map_err(|e| owned::error("remove update owner", &owner, e))?;
    }
    fs::remove_dir(work).map_err(|e| owned::error("remove update workspace", work, e))
}

/// Stream a bounded private rollback copy, skipping exact validated persist references.
fn copy_program(
    source: &Path,
    destination: &Path,
    links: &[PathBuf],
    limits: StagingLimits,
    cancel: &CancellationToken,
) -> Result<(), StateError> {
    owned::tree_with_links(source, links)?;
    owned::ensure_directory(destination)?;
    let mut stack = vec![PathBuf::new()];
    let mut count = 0;
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    while let Some(relative) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(owned::invalid(
                destination,
                "rollback preparation cancelled",
            ));
        }
        count += 1;
        if count
            > limits
                .max_output_nodes
                .saturating_add(owned::TREE_OVERHEAD_NODES)
        {
            return Err(owned::invalid(
                destination,
                "rollback copy node limit exceeded",
            ));
        }
        let from = source.join(&relative);
        if links.contains(&from) {
            continue;
        }
        let to = destination.join(&relative);
        let meta = owned::metadata(&from)?
            .ok_or_else(|| owned::invalid(&from, "rollback source disappeared"))?;
        if meta.is_dir() {
            if !relative.as_os_str().is_empty() {
                fs::create_dir(&to)
                    .map_err(|e| owned::error("create rollback directory", &to, e))?;
            }
            for entry in
                fs::read_dir(&from).map_err(|e| owned::error("scan rollback source", &from, e))?
            {
                let entry = entry.map_err(|e| owned::error("scan rollback source", &from, e))?;
                stack.push(relative.join(entry.file_name()));
            }
        } else {
            let mut input = owned::file(&from)?;
            let mut output =
                File::create_new(&to).map_err(|e| owned::error("create rollback file", &to, e))?;
            let mut file_bytes = 0;
            loop {
                if cancel.is_cancelled() {
                    return Err(owned::invalid(
                        destination,
                        "rollback preparation cancelled",
                    ));
                }
                let read = input
                    .read(&mut buffer)
                    .map_err(|e| owned::error("read rollback source", &from, e))?;
                if read == 0 {
                    break;
                }
                bytes = bytes.saturating_add(read as u64);
                file_bytes += read as u64;
                if bytes > limits.max_total_bytes || file_bytes > limits.max_file_bytes {
                    return Err(owned::invalid(
                        destination,
                        "rollback copy byte limit exceeded",
                    ));
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|e| owned::error("write rollback copy", &to, e))?;
            }
        }
    }
    owned::tree(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Architecture, stage_package};

    /// Construct a checked private payload without using network or process discovery.
    fn candidate(root: &InstallStore, version: &str) -> (LoadedManifest, StagedPackage) {
        candidate_for(root, "app", version)
    }

    fn candidate_for(
        root: &InstallStore,
        name: &str,
        version: &str,
    ) -> (LoadedManifest, StagedPackage) {
        let loaded = LoadedManifest::from_slice(
            name,
            &serde_json::to_vec(
                &serde_json::json!({"version":version,"url":format!("https://example.test/{name}.txt")}),
            )
            .unwrap(),
        )
        .unwrap();
        let path = root.work().join("input.txt");
        fs::write(&path, version.as_bytes()).unwrap();
        let stage = stage_package(
            &loaded.plan(Architecture::X64).unwrap(),
            vec![File::open(path).unwrap()],
            &root.work(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        (loaded, stage)
    }

    /// Stage inert native command files so recovery can validate actual shim ownership pairs.
    #[cfg(windows)]
    fn command_candidate(root: &InstallStore, version: &str) -> (LoadedManifest, StagedPackage) {
        command_candidate_with_alias(root, "app", version, "app")
    }

    #[cfg(windows)]
    fn command_candidate_with_alias(
        root: &InstallStore,
        name: &str,
        version: &str,
        alias: &str,
    ) -> (LoadedManifest, StagedPackage) {
        let loaded = LoadedManifest::from_slice(
            name,
            &serde_json::to_vec(&serde_json::json!({
                "version":version,
                "url":format!("https://example.test/{name}.exe"),
                "bin":[[format!("{name}.exe"), alias]]
            }))
            .unwrap(),
        )
        .unwrap();
        let path = root.work().join(format!("{name}-command-input.exe"));
        fs::write(&path, version.as_bytes()).unwrap();
        let stage = stage_package(
            &loaded.plan(Architecture::X64).unwrap(),
            vec![File::open(path).unwrap()],
            &root.work(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        (loaded, stage)
    }

    #[cfg(windows)]
    #[test]
    fn interrupted_active_provider_update_restores_the_old_selected_generation() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let launcher = root.work().join("shim-launcher.exe");
        fs::write(&launcher, b"MZfixture launcher").unwrap();

        for name in ["app", "alt"] {
            let (manifest, stage) = command_candidate_with_alias(&root, name, "1", "shared");
            let prepared = root
                .prepare(
                    stage,
                    &manifest,
                    root.path().join(format!("{name}.json")),
                    Architecture::X64,
                    Some(launcher.as_path()),
                )
                .unwrap();
            root.activate(prepared).unwrap();
        }
        assert_eq!(
            root.selected_shim_provider("shared").unwrap().as_deref(),
            Some("alt")
        );
        let old = root.find("alt").unwrap().unwrap();
        let (manifest, stage) = command_candidate_with_alias(&root, "alt", "2", "unique");
        let mut transaction = Transaction::begin(
            &root,
            stage,
            &manifest,
            old.record.source_manifest.clone(),
            &old,
            InstallContext::default(),
        )
        .unwrap();
        transaction.deactivate().unwrap();
        root.lifecycle_commands(
            &mut transaction.record,
            &transaction.base,
            &manifest,
            Some(launcher.as_path()),
        )
        .unwrap();
        root.prepare_integrations(
            &mut transaction.record,
            &transaction.base,
            &manifest,
            Some(launcher.as_path()),
            None,
            true,
            Default::default(),
        )
        .unwrap();
        transaction.expose().unwrap();
        drop(transaction);

        assert!(root.recover().unwrap());
        assert_eq!(
            root.find("alt").unwrap().unwrap().record.generation,
            old.record.generation
        );
        assert_eq!(
            root.selected_shim_provider("shared").unwrap().as_deref(),
            Some("alt")
        );
        assert_eq!(root.selected_shim_provider("unique").unwrap(), None);
    }

    /// Begin a deactivated update transaction for a command fixture and expose its staged payload.
    #[cfg(windows)]
    fn begin_command_update(
        root: &InstallStore,
        old: &InstalledPackage,
        launcher: &Path,
        alias: &str,
        expose: bool,
    ) -> (LoadedManifest, Transaction) {
        let (manifest, stage) = command_candidate_with_alias(root, &old.record.name, "2", alias);
        let mut transaction = Transaction::begin(
            root,
            stage,
            &manifest,
            old.record.source_manifest.clone(),
            old,
            InstallContext::default(),
        )
        .unwrap();
        transaction.deactivate().unwrap();
        root.lifecycle_commands(
            &mut transaction.record,
            &transaction.base,
            &manifest,
            Some(launcher),
        )
        .unwrap();
        if expose {
            root.prepare_integrations(
                &mut transaction.record,
                &transaction.base,
                &manifest,
                Some(launcher),
                None,
                true,
                Default::default(),
            )
            .unwrap();
            transaction.expose().unwrap();
        }
        (manifest, transaction)
    }

    #[cfg(windows)]
    #[test]
    fn update_rejects_foreign_effective_alias_before_publication_and_recovers_old_provider() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let launcher = root.work().join("shim-launcher.exe");
        fs::write(&launcher, b"MZfixture launcher").unwrap();

        for name in ["app", "alt"] {
            let (manifest, stage) = command_candidate_with_alias(&root, name, "1", "shared");
            let prepared = root
                .prepare(
                    stage,
                    &manifest,
                    root.path().join(format!("{name}.json")),
                    Architecture::X64,
                    Some(launcher.as_path()),
                )
                .unwrap();
            root.activate(prepared).unwrap();
        }
        let old = root.find("alt").unwrap().unwrap();
        let (_, mut transaction) =
            begin_command_update(&root, &old, launcher.as_path(), "unique", false);
        let foreign = root.shims().join("unique.cmd");
        fs::write(&foreign, b"foreign command").unwrap();

        assert!(transaction.expose().is_err());
        assert_eq!(transaction.journal.phase, Phase::Deactivating);
        drop(transaction);
        assert!(root.recover().unwrap());
        assert_eq!(
            root.find("alt").unwrap().unwrap().record.generation,
            old.record.generation
        );
        assert_eq!(
            root.selected_shim_provider("shared").unwrap().as_deref(),
            Some("alt")
        );
        assert_eq!(fs::read(foreign).unwrap(), b"foreign command");
    }

    #[cfg(windows)]
    #[test]
    fn rollback_after_late_shim_publication_removes_only_the_candidate_alias() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let launcher = root.work().join("shim-launcher.exe");
        fs::write(&launcher, b"MZfixture launcher").unwrap();
        let (old_manifest, old_stage) = command_candidate(&root, "1");
        let old_prepared = root
            .prepare(
                old_stage,
                &old_manifest,
                root.path().join("app.json"),
                Architecture::X64,
                Some(launcher.as_path()),
            )
            .unwrap();
        let old = root.activate(old_prepared).unwrap();

        let (_, mut transaction) =
            begin_command_update(&root, &old, launcher.as_path(), "unique", true);
        transaction
            .add_late_shims(
                vec![shims::LateShimRequest {
                    target: PathBuf::from("app.exe"),
                    name: "late".to_owned(),
                    arguments: Some("--literal $value".to_owned()),
                }],
                shims::Inputs::from(Some(launcher.as_path())),
            )
            .unwrap();
        assert!(root.shims().join("late.exe").exists());
        drop(transaction);

        assert!(root.recover().unwrap());
        assert_eq!(
            root.find("app").unwrap().unwrap().record.generation,
            old.record.generation
        );
        assert!(!root.shims().join("late.exe").exists());
        assert!(!root.shims().join("late.shim").exists());
        assert_eq!(root.selected_shim_provider("late").unwrap(), None);
    }

    /// Replace an owned JSON sidecar and its original launcher without rewriting either in place.
    #[cfg(windows)]
    #[test]
    fn replacement_upgrades_legacy_shim_pairs() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let legacy_launcher = root.work().join("legacy-launcher.exe");
        let new_launcher = root.work().join("new-launcher.exe");
        fs::write(&legacy_launcher, b"MZlegacy launcher").unwrap();
        fs::write(&new_launcher, b"MZnew launcher").unwrap();
        let (manifest, stage) = command_candidate(&root, "1");
        let mut prepared = root
            .prepare(
                stage,
                &manifest,
                root.path().join("source.json"),
                Architecture::X64,
                Some(legacy_launcher.as_path()),
            )
            .unwrap();
        let legacy = serde_json::to_vec(&serde_json::json!({
            "schema_version": 2,
            "package": "app",
            "generation": prepared.record.generation,
            "target": root.apps().join("app/current/app.exe"),
            "arguments": null,
            "argument_suffix": null,
        }))
        .unwrap();
        fs::write(prepared.directory.path().join("shims/app.shim"), &legacy).unwrap();
        prepared.record.shims[0].config_sha256 = owned::digest(&legacy);
        root.contextualize(&mut prepared, InstallContext::default())
            .unwrap();
        let old = root.activate(prepared).unwrap();
        assert_eq!(fs::read(root.shims().join("app.shim")).unwrap(), legacy);

        let (manifest, stage) = command_candidate(&root, "2");
        let mut tx = Transaction::begin(
            &root,
            stage,
            &manifest,
            old.record.source_manifest.clone(),
            &old,
            InstallContext::default(),
        )
        .unwrap();
        assert_eq!(fs::read(root.shims().join("app.shim")).unwrap(), legacy);
        tx.deactivate().unwrap();
        root.lifecycle_commands(
            &mut tx.record,
            &tx.base,
            &manifest,
            Some(new_launcher.as_path()),
        )
        .unwrap();
        root.prepare_integrations(
            &mut tx.record,
            &tx.base,
            &manifest,
            Some(new_launcher.as_path()),
            None,
            true,
            Default::default(),
        )
        .unwrap();
        tx.expose().unwrap();
        let new = tx.commit(&manifest).unwrap();
        assert_ne!(new.record.generation, old.record.generation);
        assert_eq!(
            fs::read(root.shims().join("app.shim")).unwrap(),
            dokan_shim::encode_config(&new.prefix.join("app.exe"), None, None).unwrap()
        );
        assert_eq!(
            fs::read(root.shims().join("app.exe")).unwrap(),
            b"MZnew launcher"
        );
        drop(tx);
        root.uninstall("app").unwrap();
    }

    /// Prove rollback and roll-forward use durable intent even when no Rust destructor executes.
    #[test]
    fn abrupt_replacement_boundaries_recover_without_scripts() {
        const ROOT: &str = "DOKAN_UPDATE_CRASH_ROOT";
        const AT: &str = "DOKAN_UPDATE_CRASH_AT";
        if let Some(path) = std::env::var_os(ROOT) {
            let root = InstallStore::open(Path::new(&path)).unwrap();
            let old = root.find("app").unwrap().unwrap();
            let (manifest, stage) = candidate(&root, "2");
            let mut tx = Transaction::begin(
                &root,
                stage,
                &manifest,
                old.record.source_manifest.clone(),
                &old,
                InstallContext::default(),
            )
            .unwrap();
            let at = std::env::var(AT).unwrap();
            if at == "prepared" {
                std::process::exit(87);
            }
            tx.backup(StagingLimits::default(), &CancellationToken::new())
                .unwrap();
            tx.phase(Phase::OldScripts).unwrap();
            fs::write(old.payload.join("app.txt"), b"destroyed by old script").unwrap();
            if at == "old_scripts" {
                std::process::exit(87);
            }
            tx.phase(Phase::Deactivating).unwrap();
            unlink_current(&root, &old.record).unwrap();
            if at == "deactivated" {
                std::process::exit(87);
            }
            tx.phase(Phase::NewHooks).unwrap();
            if at == "new_hooks" {
                std::process::exit(87);
            }
            root.lifecycle_commands(&mut tx.record, &tx.base, &manifest, None)
                .unwrap();
            root.prepare_integrations(
                &mut tx.record,
                &tx.base,
                &manifest,
                None,
                None,
                true,
                Default::default(),
            )
            .unwrap();
            tx.expose().unwrap();
            if at == "new_native" {
                std::process::exit(87);
            }
            if at == "committed" {
                restore_program(&root, &tx.journal).unwrap();
            }
            prepare_retirement(&root, &tx.journal).unwrap();
            tx.phase(Phase::Committed).unwrap();
            std::process::exit(87);
        }
        let module = module_path!().split_once("::").unwrap().1;
        for at in [
            "prepared",
            "old_scripts",
            "deactivated",
            "new_hooks",
            "new_native",
            "committed",
            "committed_deferred_restore",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = InstallStore::initialize(directory.path()).unwrap();
            let (manifest, stage) = candidate(&root, "1");
            let prepared = root
                .prepare(
                    stage,
                    &manifest,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap();
            let old = root.activate(prepared).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("{module}::abrupt_replacement_boundaries_recover_without_scripts"),
                    "--nocapture",
                ])
                .env(ROOT, root.path())
                .env(AT, at)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(87),
                "{at}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(root.recover().unwrap(), "{at}");
            assert!(!root.recover().unwrap());
            let active = root.find("app").unwrap().unwrap();
            assert_eq!(
                active.record.version,
                if at.starts_with("committed") {
                    "2"
                } else {
                    "1"
                },
                "{at}"
            );
            assert_eq!(fs::read(old.payload.join("app.txt")).unwrap(), b"1", "{at}");
            assert!(!update_journal(&root, "app").exists());
            root.uninstall("app").unwrap();
        }
    }

    /// Foreign current links and commands keep recovery data intact instead of being adopted or deleted.
    #[cfg(windows)]
    #[test]
    fn redirected_current_blocks_update_before_old_program_files_change() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let (manifest, stage) = candidate(&root, "1");
        let old = root
            .activate(
                root.prepare(
                    stage,
                    &manifest,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        let (manifest, stage) = candidate(&root, "2");
        current::unpublish(&old.prefix, &root.apps().join("app/unused"), &old.payload).unwrap();
        let foreign = tempfile::tempdir().unwrap();
        fs::write(foreign.path().join("keep"), b"foreign").unwrap();
        junction::create(foreign.path(), &old.prefix).unwrap();
        assert!(
            Transaction::begin(
                &root,
                stage,
                &manifest,
                old.record.source_manifest.clone(),
                &old,
                InstallContext::default()
            )
            .is_err()
        );
        assert_eq!(fs::read(foreign.path().join("keep")).unwrap(), b"foreign");
        assert!(!update_journal(&root, "app").exists());
        junction::delete(&old.prefix).unwrap();
        fs::remove_dir(&old.prefix).unwrap();
    }

    /// A second recovery resumes rollback after old publication and partial candidate deletion.
    #[cfg(windows)]
    #[test]
    fn rollback_interrupted_by_a_locked_candidate_can_resume_after_old_publication() {
        use std::os::windows::fs::OpenOptionsExt;
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let launcher = root.work().join("test-launcher.exe");
        fs::write(&launcher, b"MZtest-launcher").unwrap();
        let (manifest, stage) = command_candidate(&root, "1");
        let old = root
            .activate(
                root.prepare(
                    stage,
                    &manifest,
                    root.path().join("source.json"),
                    Architecture::X64,
                    Some(launcher.as_path()),
                )
                .unwrap(),
            )
            .unwrap();
        let (manifest, stage) = command_candidate(&root, "2");
        let mut tx = Transaction::begin(
            &root,
            stage,
            &manifest,
            old.record.source_manifest.clone(),
            &old,
            InstallContext::default(),
        )
        .unwrap();
        tx.deactivate().unwrap();
        root.lifecycle_commands(
            &mut tx.record,
            &tx.base,
            &manifest,
            Some(launcher.as_path()),
        )
        .unwrap();
        root.prepare_integrations(
            &mut tx.record,
            &tx.base,
            &manifest,
            Some(launcher.as_path()),
            None,
            true,
            Default::default(),
        )
        .unwrap();
        tx.expose().unwrap();
        let blocker = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(tx.base.join("payload/app.exe"))
            .unwrap();
        assert!(tx.rollback().is_err());
        drop(tx);
        let (manifest, stage) = candidate_for(&root, "independent", "1");
        let prepared = root
            .prepare(
                stage,
                &manifest,
                root.path().join("independent.json"),
                Architecture::X64,
                None,
            )
            .unwrap();
        root.activate(prepared).unwrap();
        assert!(root.find("independent").unwrap().is_some());
        drop(blocker);
        root.recover().unwrap();
        assert_eq!(
            root.find("app").unwrap().unwrap().record.generation,
            old.record.generation
        );
        assert!(!root.recover().unwrap());
        shims::verify_owned(
            &root.shims(),
            &old.record.shims,
            old.record.shim_launcher_sha256.as_deref(),
        )
        .unwrap();
        assert_eq!(
            owned::digest(&fs::read(root.shims().join("app.shim")).unwrap()),
            old.record.shims[0].config_sha256
        );
    }

    /// Cancellation before the first old script discards the copy without rewinding active program files.
    #[test]
    fn prepared_backup_is_discarded_until_old_scripts_start() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let (manifest, stage) = candidate(&root, "1");
        let old = root
            .activate(
                root.prepare(
                    stage,
                    &manifest,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        let (manifest, stage) = candidate(&root, "2");
        let mut tx = Transaction::begin(
            &root,
            stage,
            &manifest,
            old.record.source_manifest.clone(),
            &old,
            InstallContext::default(),
        )
        .unwrap();
        tx.backup(StagingLimits::default(), &CancellationToken::new())
            .unwrap();
        fs::write(old.payload.join("app.txt"), b"later edit").unwrap();
        tx.rollback().unwrap();
        drop(tx);
        assert_eq!(
            fs::read(old.payload.join("app.txt")).unwrap(),
            b"later edit"
        );
        assert_eq!(
            root.find("app").unwrap().unwrap().record.generation,
            old.record.generation
        );
    }

    /// A stale admission snapshot cannot replace a newly installed generation with the same identity.
    #[test]
    fn changed_installed_generation_rejects_update_before_intent() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let (manifest, stage) = candidate(&root, "1");
        let old = root
            .activate(
                root.prepare(
                    stage,
                    &manifest,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        root.uninstall("app").unwrap();
        let (manifest, stage) = candidate(&root, "1");
        let active = root
            .activate(
                root.prepare(
                    stage,
                    &manifest,
                    old.record.source_manifest.clone(),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        let (manifest, stage) = candidate(&root, "2");
        assert!(matches!(
            Transaction::begin(
                &root,
                stage,
                &manifest,
                old.record.source_manifest.clone(),
                &old,
                InstallContext::default()
            ),
            Err(StateError::DependencyChanged { .. })
        ));
        assert_eq!(
            root.find("app").unwrap().unwrap().record.generation,
            active.record.generation
        );
        assert!(!update_journal(&root, "app").exists());
    }

    /// Committing with a locked old generation preserves v2 and defers restoring v1.
    #[cfg(windows)]
    #[test]
    fn commit_with_locked_old_generation_defers_restore_and_cleanup() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let (manifest_v1, stage_v1) = candidate(&root, "1");
        let old = root
            .activate(
                root.prepare(
                    stage_v1,
                    &manifest_v1,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        let (manifest_v2, stage_v2) = candidate(&root, "2");
        let mut tx = Transaction::begin(
            &root,
            stage_v2,
            &manifest_v2,
            old.record.source_manifest.clone(),
            &old,
            InstallContext::default(),
        )
        .unwrap();
        tx.backup(StagingLimits::default(), &CancellationToken::new())
            .unwrap();
        tx.phase(Phase::OldScripts).unwrap();
        fs::write(old.payload.join("app.txt"), b"mutated by hook").unwrap();
        tx.deactivate().unwrap();
        root.lifecycle_commands(&mut tx.record, &tx.base, &manifest_v2, None)
            .unwrap();
        root.prepare_integrations(
            &mut tx.record,
            &tx.base,
            &manifest_v2,
            None,
            None,
            true,
            Default::default(),
        )
        .unwrap();
        tx.expose().unwrap();

        let blocker = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(old.payload.join("app.txt"))
            .unwrap();
        let installed = tx.commit(&manifest_v2).unwrap();
        drop(tx);
        assert_eq!(installed.record.version, "2");
        assert!(
            installed
                .notices
                .iter()
                .any(|notice| notice.contains("deferred cleanup")),
            "{:?}",
            installed.notices
        );
        assert!(root.find("app").unwrap().unwrap().record.version == "2");
        assert!(retirement_path(&root, "app").exists());
        assert!(!update_journal(&root, "app").exists());
        let err = root.select_generation("app", "1").unwrap_err();
        assert!(
            matches!(err, StateError::DeferredCleanupBusy { ref name, .. } if name == "app"),
            "{err}"
        );
        let message = err.to_string();
        assert!(message.contains("still in use"), "{message}");
        assert!(message.contains("Close running"), "{message}");

        drop(blocker);
        let selected = root.select_generation("app", "1").unwrap();
        assert_eq!(selected.record.version, "1");
        assert!(!retirement_path(&root, "app").exists());
        assert_eq!(fs::read(old.payload.join("app.txt")).unwrap(), b"1");
    }

    /// Pending updates without current skip unrelated env scans while keeping ownership checks.
    #[cfg(windows)]
    #[test]
    fn pending_update_without_current_does_not_block_unrelated_environment_install_and_preserves_env_ownership()
     {
        use winreg::{RegKey, enums::HKEY_CURRENT_USER};

        use crate::EnvironmentTarget;

        struct RegistryCleanup(String);
        impl Drop for RegistryCleanup {
            fn drop(&mut self) {
                let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let key_path = format!(
            r"Software\dokan\Tests\pending-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let _cleanup = RegistryCleanup(key_path.clone());
        let target = EnvironmentTarget::at_key(key_path).unwrap();

        let (broken_v1, broken_stage_v1) = candidate_for(&root, "broken", "1");
        let mut prepared_broken = root
            .prepare(
                broken_stage_v1,
                &broken_v1,
                root.path().join("broken.json"),
                Architecture::X64,
                None,
            )
            .unwrap();
        let broken_base = prepared_broken.directory.path().to_owned();
        root.prepare_integrations(
            &mut prepared_broken.record,
            &broken_base,
            &broken_v1,
            None,
            Some(target.clone()),
            true,
            BTreeMap::from([("DOKAN_PENDING_ENV".to_owned(), "owned".to_owned())]),
        )
        .unwrap();
        let broken = root.activate(prepared_broken).unwrap();

        let (broken_v2, broken_stage_v2) = candidate_for(&root, "broken", "2");
        let mut tx = Transaction::begin(
            &root,
            broken_stage_v2,
            &broken_v2,
            broken.record.source_manifest.clone(),
            &broken,
            InstallContext::default(),
        )
        .unwrap();
        tx.deactivate().unwrap();
        assert!(!root.apps().join("broken").join(CURRENT_DIR).exists());

        let (other_manifest, other_stage) = candidate_for(&root, "other", "1");
        let mut other = root
            .prepare(
                other_stage,
                &other_manifest,
                root.path().join("other.json"),
                Architecture::X64,
                None,
            )
            .unwrap();
        let other_base = other.directory.path().to_owned();
        root.prepare_integrations(
            &mut other.record,
            &other_base,
            &other_manifest,
            None,
            Some(target.clone()),
            true,
            BTreeMap::from([("DOKAN_OTHER_ENV".to_owned(), "ok".to_owned())]),
        )
        .unwrap();

        let (conflict_manifest, conflict_stage) = candidate_for(&root, "conflict", "1");
        let mut conflict = root
            .prepare(
                conflict_stage,
                &conflict_manifest,
                root.path().join("conflict.json"),
                Architecture::X64,
                None,
            )
            .unwrap();
        let conflict_base = conflict.directory.path().to_owned();
        let err = root
            .prepare_integrations(
                &mut conflict.record,
                &conflict_base,
                &conflict_manifest,
                None,
                Some(target),
                true,
                BTreeMap::from([("DOKAN_PENDING_ENV".to_owned(), "steal".to_owned())]),
            )
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("environment variable is owned by another package"),
            "{err}"
        );
        drop(tx);
    }

    /// Workspace-only journals can reach the update limit independently of old versions.
    #[test]
    fn deferred_checkup_counts_global_workspaces_and_isolates_invalid_journals() {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let (manifest, stage) = candidate(&root, "1");
        let package = root
            .activate(
                root.prepare(
                    stage,
                    &manifest,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        let workspaces: Vec<_> = (1..MAX_DEFERRED_WORKSPACES)
            .map(|i| format!("txn-{i:016}"))
            .collect();
        let intent = Retirement {
            schema: UPDATE_SCHEMA,
            name: "app".to_owned(),
            generation: package.record.generation,
            remove: Vec::new(),
            restore: None,
            workspaces,
        };
        for generation in std::iter::once(&intent.generation).chain(&intent.workspaces) {
            fs::create_dir(workspace(&root, generation)).unwrap();
        }
        let journal = retirement_path(&root, "app");
        owned::replace_json(&journal, &intent, &root.work()).unwrap();
        let input = crate::CheckupInput {
            user_root: directory.path().join("absent"),
            global_root: Some(root.path().to_owned()),
            shim_launcher: None,
            powershell: None,
            search_path: None,
            user_environment: None,
            machine_environment: None,
        };
        let inspect = || crate::checkup::run_checkup_with_probes(&input, &Default::default());
        let report = inspect();
        let row = &report.deferred_cleanup[0];
        assert!(row.global && row.at_limit && !row.restore);
        assert_eq!((row.generations, row.workspaces), (0, 4));
        assert!(report.items.iter().any(|item| item.id == "state.deferred"
            && item.severity == crate::CheckupSeverity::Warning
            && item.remediation.as_deref().unwrap().contains("--global")));
        let broken = retirement_path(&root, "broken");
        fs::write(&broken, b"{}").unwrap();
        let mixed = inspect();
        assert_eq!(mixed.deferred_cleanup, report.deferred_cleanup);
        assert!(mixed.items.iter().any(|item| item.id == "state.deferred"
            && item.severity == crate::CheckupSeverity::Error
            && item.message.contains("broken")));
        fs::remove_file(broken).unwrap();
        root.cleanup(Some(&["app".to_string()])).unwrap();
        assert!(inspect().deferred_cleanup.is_empty());
        assert!(!journal.exists());
    }

    /// Repeated updates defer locked cleanups up to the bound, prune unlocked items, and preserve retirement on rollback.
    #[cfg(windows)]
    #[test]
    fn repeated_updates_defer_multiple_locked_cleanups_until_bound_then_prune() {
        use std::os::windows::fs::OpenOptionsExt;

        fn update_with_script_edit(
            root: &InstallStore,
            old: &InstalledPackage,
            version: &str,
            lock_old: bool,
        ) -> (InstalledPackage, Option<File>) {
            let (manifest, stage) = candidate(root, version);
            let mut tx = Transaction::begin(
                root,
                stage,
                &manifest,
                old.record.source_manifest.clone(),
                old,
                InstallContext::default(),
            )
            .unwrap();
            tx.backup(StagingLimits::default(), &CancellationToken::new())
                .unwrap();
            tx.phase(Phase::OldScripts).unwrap();
            fs::write(old.payload.join("app.txt"), b"mutated by hook").unwrap();
            tx.deactivate().unwrap();
            root.lifecycle_commands(&mut tx.record, &tx.base, &manifest, None)
                .unwrap();
            root.prepare_integrations(
                &mut tx.record,
                &tx.base,
                &manifest,
                None,
                None,
                true,
                Default::default(),
            )
            .unwrap();
            tx.expose().unwrap();
            let blocker = lock_old.then(|| {
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(old.payload.join("app.txt"))
                    .unwrap()
            });
            (tx.commit(&manifest).unwrap(), blocker)
        }

        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(directory.path()).unwrap();
        let (manifest_v1, stage_v1) = candidate(&root, "1");
        let v1 = root
            .activate(
                root.prepare(
                    stage_v1,
                    &manifest_v1,
                    root.path().join("source.json"),
                    Architecture::X64,
                    None,
                )
                .unwrap(),
            )
            .unwrap();

        let (v2, blocker_v1) = update_with_script_edit(&root, &v1, "2", true);
        assert_eq!(v2.record.version, "2");
        assert!(
            v2.notices
                .iter()
                .any(|notice| notice.contains("deferred cleanup")),
            "{:?}",
            v2.notices
        );

        let (v3, _) = update_with_script_edit(&root, &v2, "3", false);
        assert_eq!(v3.record.version, "3");
        let (_, retired) = load_retirement(&root, "app").unwrap().unwrap();
        assert_eq!(retired.remove, vec![v1.record.generation.clone()]);
        assert!(retired.restore.is_none());
        assert!(retired.workspaces.is_empty());

        let (v4, blocker_v2) = update_with_script_edit(&root, &v3, "4", true);
        assert_eq!(v4.record.version, "4");

        let (v5, blocker_v3) = update_with_script_edit(&root, &v4, "5", true);
        assert_eq!(v5.record.version, "5");

        let (manifest_v6, stage_v6) = candidate(&root, "6");
        let err = match Transaction::begin(
            &root,
            stage_v6,
            &manifest_v6,
            v5.record.source_manifest.clone(),
            &v5,
            InstallContext::default(),
        ) {
            Ok(_) => panic!("expected deferral limit error"),
            Err(err) => err,
        };
        assert!(
            matches!(err, StateError::DeferredCleanupLimit { ref name, .. } if name == "app"),
            "{err}"
        );
        let message = err.to_string();
        assert!(
            message.contains("too many previous versions still in use"),
            "{message}"
        );
        assert!(message.contains("dokan cleanup app"), "{message}");

        // The same locked generations must remain visible without a read retrying removal.
        let inspect = || {
            let mut rows = Vec::new();
            let mut errors = Vec::new();
            InstallStore::inspect_deferred_readonly(root.path(), false, &mut rows, &mut errors)
                .unwrap();
            assert!(errors.is_empty(), "{errors:?}");
            let (listing, _) = InstallStore::inspect_cleanup_readonly(root.path()).unwrap();
            assert_eq!(listing.packages[0].deferred.as_ref(), rows.first());
            rows.remove(0)
        };
        let intent = retirement_path(&root, "app");
        let before = fs::read(&intent).unwrap();
        let row = inspect();
        assert_eq!(row.generations, 3);
        assert!(row.at_limit && row.restore);
        assert_eq!(row.workspaces, 1);
        assert_eq!(fs::read(&intent).unwrap(), before);

        drop(blocker_v1);
        let (manifest_v6, stage_v6) = candidate(&root, "6");
        let tx = Transaction::begin(
            &root,
            stage_v6,
            &manifest_v6,
            v5.record.source_manifest.clone(),
            &v5,
            InstallContext::default(),
        )
        .unwrap();
        let (_, retired) = load_retirement(&root, "app").unwrap().unwrap();
        assert!(!retired.remove.contains(&v1.record.generation));
        tx.rollback().unwrap();
        drop(tx);
        let row = inspect();
        assert_eq!(row.generations, 2);
        assert!(!row.at_limit);
        assert!(retirement_path(&root, "app").exists());
        assert_eq!(root.find("app").unwrap().unwrap().record.version, "5");

        drop(blocker_v2);
        drop(blocker_v3);
        assert_eq!(inspect(), row);
        let report = root.cleanup(Some(&["app".to_owned()])).unwrap();
        assert!(report.packages[0].completed_deferred);
        assert!(!retirement_path(&root, "app").exists());
    }
}
