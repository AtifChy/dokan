use super::StateError;
use super::fs::{self as owned, directory, error, invalid, metadata};
use crate::{Architecture, LoadedManifest, StagedPackage, UnverifiedReason};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

// This identifies namespace ownership, independently of record schema versions.
const MARKER: &[u8] = b"Dokan private root v2\n";
const MARKER_FILE: &str = ".dokan-root";
const CONTROL_DIR: &str = ".dokan";
const APPS_DIR: &str = "apps";
const TRANSACTIONS_DIR: &str = "transactions";
const WORK_DIR: &str = "work";
const CACHE_DIR: &str = "cache";
const JOURNAL_FILE: &str = "journal.json";
const LOCK_FILE: &str = "lock";
const PAYLOAD_DIR: &str = "payload";
const GENERATIONS_DIR: &str = "generations";
const CURRENT_DIR: &str = "current";
const CURRENT_PREFIX: &str = ".current-";
const STATE_SCHEMA: u32 = 2;
const RECORD_FILE: &str = "install.json";
const MANIFEST_FILE: &str = "manifest.json";
const TRANSACTION_PREFIX: &str = "txn-";
const INITIALIZE_PREFIX: &str = ".initialize-";
const RECORD_LIMIT: u64 = 64 * 1024;
const MANIFEST_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledRecord {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub architecture: Architecture,
    pub source_manifest: PathBuf,
    pub generation: String,
    pub manifest_sha256: String,
    pub unverified_artifacts: Vec<(usize, UnverifiedReason)>,
    pub shims: Vec<super::InstalledShim>,
    pub shim_launcher_sha256: Option<String>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct InstalledPackage {
    pub record: InstalledRecord,
    pub prefix: PathBuf,
    pub payload: PathBuf,
    pub shims_directory: PathBuf,
    pub notices: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstallStore {
    path: PathBuf,
}

pub(super) struct Prepared {
    directory: TempDir,
    record: InstalledRecord,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Install,
    Uninstall,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema_version: u32,
    operation: Operation,
    name: String,
    generation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Boundary {
    InstallIntent,
    InstallRenamed,
    InstallLinked,
    InstallShimsPublished,
    UninstallIntent,
    UninstallShimsRemoved,
    UninstallUnlinked,
    UninstallRenamed,
    UninstallPurged,
}

fn name(value: &str) -> Result<String, StateError> {
    if !crate::package::valid_component(value) {
        return Err(StateError::Name {
            name: value.to_owned(),
        });
    }
    Ok(value.to_ascii_lowercase())
}
fn generation(value: &str) -> bool {
    value
        .strip_prefix(TRANSACTION_PREFIX)
        .is_some_and(|tail| tail.len() == 16 && tail.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Claim reserved installation directories only when absent or ordinary and empty.
fn unclaimed_directory(path: &Path) -> Result<(), StateError> {
    if metadata(path)?.is_none() {
        return Ok(());
    }
    directory(path)?;
    if fs::read_dir(path)
        .map_err(|source| error("inspect installation directory", path, source))?
        .next()
        .transpose()
        .map_err(|source| error("inspect installation directory", path, source))?
        .is_some()
    {
        return Err(invalid(
            path,
            "refusing to adopt a nonempty installation directory",
        ));
    }
    Ok(())
}

impl InstallStore {
    /// Claim installation namespaces under an explicit root shared with bucket data.
    /// Existing nonempty apps, shims and control directories require recognized ownership.
    pub fn initialize(path: &Path) -> Result<Self, StateError> {
        if metadata(path)?.is_none() {
            fs::create_dir(path).map_err(|source| error("create root", path, source))?
        }
        directory(path)?;
        let path = path
            .canonicalize()
            .map_err(|source| error("canonicalize root", path, source))?;
        let marker = path.join(MARKER_FILE);
        if metadata(&marker)?.is_none() {
            for child in [APPS_DIR, CONTROL_DIR, super::shims::SHIMS_DIR] {
                unclaimed_directory(&path.join(child))?;
            }
            let mut temp = tempfile::Builder::new()
                .prefix(INITIALIZE_PREFIX)
                .tempfile_in(&path)
                .map_err(|source| error("initialize root", &path, source))?;
            use std::io::Write;
            temp.write_all(MARKER)
                .and_then(|()| temp.as_file().sync_all())
                .map_err(|source| error("sync root marker", &path, source))?;
            temp.persist_noclobber(&marker)
                .map_err(|source| error("publish root marker", &marker, source.error))?;
        }
        let root = Self::open_base(&path)?;
        // Root marker establishes ownership before any reserved child is made.
        owned::ensure_directory(&root.control())?;
        let _guard = root.lock()?;
        for path in [
            root.apps(),
            root.transactions(),
            root.work(),
            root.cache(),
            root.shims(),
        ] {
            owned::ensure_directory(&path)?
        }
        Ok(root)
    }

    /// Verify ownership without interpreting the marker as an installed-state schema.
    fn open_base(path: &Path) -> Result<Self, StateError> {
        directory(path)?;
        let path = path
            .canonicalize()
            .map_err(|source| error("canonicalize root", path, source))?;
        if owned::bytes(&path.join(MARKER_FILE), 64)? != MARKER {
            return Err(invalid(&path, "unrecognized Dokan root marker"));
        }
        Ok(Self { path })
    }

    pub fn open(path: &Path) -> Result<Self, StateError> {
        let root = Self::open_base(path)?;
        root.check_layout()?;
        Ok(root)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn control(&self) -> PathBuf {
        self.path.join(CONTROL_DIR)
    }
    fn apps(&self) -> PathBuf {
        self.path.join(APPS_DIR)
    }
    fn transactions(&self) -> PathBuf {
        self.control().join(TRANSACTIONS_DIR)
    }
    /// Return the owned command directory that callers can add to PATH.
    pub fn shims(&self) -> PathBuf {
        self.path.join(super::shims::SHIMS_DIR)
    }
    pub(super) fn work(&self) -> PathBuf {
        self.control().join(WORK_DIR)
    }
    pub(super) fn cache(&self) -> PathBuf {
        self.control().join(CACHE_DIR)
    }
    fn journal(&self) -> PathBuf {
        self.control().join(JOURNAL_FILE)
    }
    /// Revalidate the owned namespace before operations that read or mutate it.
    fn check_layout(&self) -> Result<(), StateError> {
        Self::open_base(&self.path)?;
        for path in [
            self.control(),
            self.apps(),
            self.transactions(),
            self.work(),
            self.cache(),
            self.shims(),
        ] {
            directory(&path)?
        }
        Ok(())
    }
    fn lock(&self) -> Result<File, StateError> {
        directory(&self.control())?;
        let path = self.control().join(LOCK_FILE);
        if metadata(&path)?.is_some_and(|meta| !meta.is_file()) {
            return Err(invalid(&path, "invalid lock file"));
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| error("open activation lock", &path, source))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => Err(StateError::Busy),
            Err(TryLockError::Error(source)) => Err(error("lock root", &path, source)),
        }
    }
    /// Permit generation storage and only the current links owned by this operation.
    fn package_layout(&self, base: &Path, generation: Option<&str>) -> Result<(), StateError> {
        directory(base)?;
        let generations = base.join(GENERATIONS_DIR);
        if generation.is_none() || metadata(&generations)?.is_some() {
            directory(&generations)?;
        }
        let temporary = generation.map(|generation| format!("{CURRENT_PREFIX}{generation}"));
        for entry in
            fs::read_dir(base).map_err(|source| error("inspect package directory", base, source))?
        {
            let entry = entry.map_err(|source| error("inspect package directory", base, source))?;
            if entry.file_name() != GENERATIONS_DIR
                && entry.file_name() != CURRENT_DIR
                && temporary
                    .as_ref()
                    .is_none_or(|name| entry.file_name() != name.as_str())
            {
                return Err(invalid(&entry.path(), "unrecognized package entry"));
            }
        }
        Ok(())
    }
    /// Derive stable storage from a validated package name and generated nonce.
    fn generation_path(&self, package: &str, generation: &str) -> PathBuf {
        self.apps()
            .join(package)
            .join(GENERATIONS_DIR)
            .join(generation)
    }
    /// Resolve current only after verifying it points at the recorded owned payload.
    fn read_package(&self, base: &Path, expected: &str) -> Result<InstalledPackage, StateError> {
        self.package_layout(base, None)?;
        let current = base.join(CURRENT_DIR);
        let target = super::current::target(&current)?;
        let generation = target
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .filter(|value| generation(value))
            .ok_or_else(|| invalid(&current, "invalid current generation"))?;
        let path = self.generation_path(expected, generation);
        super::current::check(&current, &path.join(PAYLOAD_DIR))?;
        let mut package = self.read_generation(&path, expected)?;
        if package.record.generation != generation {
            return Err(invalid(&path, "generation record mismatch"));
        }
        package.prefix = current;
        Ok(package)
    }
    /// Load bounded metadata and verify the captured recipe and command records.
    fn read_generation(&self, base: &Path, expected: &str) -> Result<InstalledPackage, StateError> {
        directory(base)?;
        directory(&base.join(PAYLOAD_DIR))?;
        let path = base.join(RECORD_FILE);
        let record: InstalledRecord = owned::json(&path, RECORD_LIMIT)?;
        if record.schema_version != STATE_SCHEMA
            || record.name != expected
            || name(&record.name)? != record.name
            || !generation(&record.generation)
            || record.unverified_artifacts.len() > 64
            || !super::shims::validate(&record.shims)
            || (!record.shims.is_empty()
                && !record.shim_launcher_sha256.as_ref().is_some_and(|hash| {
                    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                }))
        {
            return Err(invalid(&path, "invalid/unsupported installed record"));
        }
        let manifest = owned::bytes(&base.join(MANIFEST_FILE), MANIFEST_LIMIT)?;
        if owned::digest(&manifest) != record.manifest_sha256 {
            return Err(invalid(&path, "installed manifest fingerprint mismatch"));
        }
        Ok(InstalledPackage {
            record,
            prefix: base.join(PAYLOAD_DIR),
            payload: base.join(PAYLOAD_DIR),
            shims_directory: self.shims(),
            notices: Vec::new(),
        })
    }

    /// Reconciles prior committed intent under the single-writer lock.
    pub fn recover(&self) -> Result<bool, StateError> {
        self.check_layout()?;
        let _guard = self.lock()?;
        self.recover_locked()
    }
    fn recover_locked(&self) -> Result<bool, StateError> {
        let path = self.journal();
        if metadata(&path)?.is_none() {
            return Ok(false);
        }
        let journal: Journal = owned::json(&path, RECORD_LIMIT)?;
        if journal.schema_version != STATE_SCHEMA
            || name(&journal.name)? != journal.name
            || !generation(&journal.generation)
        {
            return Err(invalid(&path, "invalid/unsupported activation journal"));
        }
        tracing::debug!(package = %journal.name, operation = ?journal.operation, "Recovering install state");
        self.settle(&journal, |_| Ok(()))?;
        tracing::debug!("Install state recovered");
        Ok(true)
    }
    /// Roll journaled publication or removal forward through idempotent filesystem steps.
    fn settle(
        &self,
        journal: &Journal,
        mut checkpoint: impl FnMut(Boundary) -> Result<(), StateError>,
    ) -> Result<(), StateError> {
        let active = self.apps().join(&journal.name);
        let transaction = self.transactions().join(&journal.generation);
        let a = metadata(&active)?.is_some();
        let t = metadata(&transaction)?.is_some();
        let selected = self.generation_path(&journal.name, &journal.generation);
        let current = active.join(CURRENT_DIR);
        let temporary = active.join(format!("{CURRENT_PREFIX}{}", journal.generation));
        match journal.operation {
            Operation::Install => {
                if a {
                    self.package_layout(&active, Some(&journal.generation))?;
                }
                let g = metadata(&selected)?.is_some();
                if g && t {
                    return Err(invalid(&selected, "both generation and transaction exist"));
                }
                let base = if g {
                    &selected
                } else if t {
                    &transaction
                } else {
                    return Err(invalid(&self.journal(), "install payload is missing"));
                };
                let package = self.read_generation(base, &journal.name)?;
                if package.record.generation != journal.generation {
                    return Err(invalid(base, "installation generation mismatch"));
                }
                if t {
                    owned::tree(&transaction, false)?;
                    owned::ensure_directory(&active)?;
                    owned::ensure_directory(&active.join(GENERATIONS_DIR))?;
                    fs::rename(&transaction, &selected).map_err(|source| {
                        error("publish installation generation", &selected, source)
                    })?;
                }
                checkpoint(Boundary::InstallRenamed)?;
                super::current::publish(&current, &temporary, &selected.join(PAYLOAD_DIR))?;
                checkpoint(Boundary::InstallLinked)?;
                super::shims::publish(
                    &self.shims(),
                    &selected,
                    &package.record.shims,
                    package.record.shim_launcher_sha256.as_deref(),
                )?;
                checkpoint(Boundary::InstallShimsPublished)?;
            }
            Operation::Uninstall => {
                if a && t {
                    return Err(invalid(&active, "both active and transaction paths exist"));
                }
                if a {
                    self.package_layout(&active, Some(&journal.generation))?;
                    let package = self.read_generation(&selected, &journal.name)?;
                    if package.record.generation != journal.generation {
                        return Err(invalid(&active, "uninstall generation mismatch"));
                    }
                    owned::tree(&active.join(GENERATIONS_DIR), false)?;
                    super::shims::remove(
                        &self.shims(),
                        &package.record.shims,
                        package.record.shim_launcher_sha256.as_deref(),
                    )?;
                    checkpoint(Boundary::UninstallShimsRemoved)?;
                    super::current::unpublish(&current, &temporary, &selected.join(PAYLOAD_DIR))?;
                    checkpoint(Boundary::UninstallUnlinked)?;
                    fs::rename(&active, &transaction)
                        .map_err(|source| error("deactivate package", &active, source))?;
                }
                checkpoint(Boundary::UninstallRenamed)?;
                if metadata(&transaction)?.is_some() {
                    // A removal transaction contains a package container, never
                    // the root-level files of an unrelated prepared generation.
                    for entry in fs::read_dir(&transaction).map_err(|source| {
                        error("inspect removal transaction", &transaction, source)
                    })? {
                        let entry = entry.map_err(|source| {
                            error("inspect removal transaction", &transaction, source)
                        })?;
                        if entry.file_name() != GENERATIONS_DIR {
                            return Err(invalid(
                                &entry.path(),
                                "unrecognized removal transaction entry",
                            ));
                        }
                    }
                    let record_path = transaction
                        .join(GENERATIONS_DIR)
                        .join(&journal.generation)
                        .join(RECORD_FILE);
                    if metadata(&record_path)?.is_some() {
                        let record: InstalledRecord = owned::json(&record_path, RECORD_LIMIT)?;
                        if record.schema_version != STATE_SCHEMA
                            || record.name != journal.name
                            || record.generation != journal.generation
                        {
                            return Err(invalid(
                                &transaction,
                                "trash record does not match removal intent",
                            ));
                        }
                    }
                    // A previous removal can have deleted the record already.
                    // The journal owns this reserved, nonce-named trash path.
                    owned::remove_tree(&transaction)?;
                }
                checkpoint(Boundary::UninstallPurged)?;
            }
        }
        fs::remove_file(self.journal())
            .map_err(|source| error("complete journal", &self.journal(), source))?;
        Ok(())
    }

    pub fn find(&self, package: &str) -> Result<Option<InstalledPackage>, StateError> {
        let package = name(package)?;
        self.check_layout()?;
        let _guard = self.lock()?;
        self.recover_locked()?;
        let path = self.apps().join(&package);
        if metadata(&path)?.is_none() {
            return Ok(None);
        }
        self.read_package(&path, &package).map(Some)
    }
    pub fn list(&self) -> Result<Vec<InstalledPackage>, StateError> {
        self.check_layout()?;
        let _guard = self.lock()?;
        self.recover_locked()?;
        let apps = self.apps();
        let mut packages = Vec::new();
        for entry in
            fs::read_dir(&apps).map_err(|source| error("list installed packages", &apps, source))?
        {
            if packages.len() >= 1024 {
                return Err(invalid(&apps, "installed package count limit exceeded"));
            }
            let entry = entry.map_err(|source| error("list installed packages", &apps, source))?;
            let component = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid(&apps, "non-text package directory"))?;
            if name(&component)? != component {
                return Err(invalid(&entry.path(), "noncanonical package directory"));
            }
            packages.push(self.read_package(&entry.path(), &component)?);
        }
        packages.sort_by(|a, b| a.record.name.cmp(&b.record.name));
        Ok(packages)
    }

    /// Prepare immutable generation metadata and native commands outside the writer lock.
    pub(super) fn prepare(
        &self,
        stage: StagedPackage,
        manifest: &LoadedManifest,
        source: PathBuf,
        architecture: Architecture,
        launcher: Option<&Path>,
    ) -> Result<Prepared, StateError> {
        self.check_layout()?;
        let package = name(manifest.name())?;
        let directory = tempfile::Builder::new()
            .prefix(TRANSACTION_PREFIX)
            .rand_bytes(16)
            .tempdir_in(self.transactions())
            .map_err(|source| error("prepare transaction", &self.transactions(), source))?;
        let generation = directory
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid(directory.path(), "invalid generated transaction name"))?
            .to_owned();
        let captured =
            serde_json::to_vec(manifest.document()).map_err(|source| StateError::Json {
                path: directory.path().to_owned(),
                source,
            })?;
        if captured.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid(directory.path(), "installed manifest too large"));
        }
        let unverified_artifacts = stage.report().unverified_artifacts.clone();
        let payload = stage.into_temp_dir();
        let record = InstalledRecord {
            schema_version: STATE_SCHEMA,
            name: package,
            version: manifest.manifest().version.clone(),
            architecture,
            source_manifest: source,
            generation,
            manifest_sha256: owned::digest(&captured),
            unverified_artifacts,
            shims: Vec::new(),
            shim_launcher_sha256: None,
            extensions: BTreeMap::new(),
        };
        let mut record = record;
        let original = self
            .generation_path(&record.name, &record.generation)
            .join(PAYLOAD_DIR);
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        (record.shims, record.shim_launcher_sha256) = super::shims::prepare(
            directory.path(),
            payload.path(),
            &current,
            &original,
            manifest,
            &record,
            launcher,
        )?;
        let record_bytes = serde_json::to_vec(&record).map_err(|source| StateError::Json {
            path: directory.path().to_owned(),
            source,
        })?;
        if record_bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(directory.path(), "installed record too large"));
        }
        owned::write_new(&directory.path().join(MANIFEST_FILE), &captured)?;
        owned::write_new(&directory.path().join(RECORD_FILE), &record_bytes)?;
        fs::rename(payload.path(), directory.path().join(PAYLOAD_DIR))
            .map_err(|source| error("prepare payload", directory.path(), source))?;
        // Payload files and metadata are synced outside the activation lock.
        owned::tree(directory.path(), true)?;
        Ok(Prepared { directory, record })
    }
    /// Commit prepared state and publish its current link and commands.
    pub(super) fn activate(&self, prepared: Prepared) -> Result<InstalledPackage, StateError> {
        self.activate_with(prepared, |_| Ok(()))
    }
    /// Record install intent under the writer lock and expose recovery checkpoints.
    fn activate_with(
        &self,
        prepared: Prepared,
        mut checkpoint: impl FnMut(Boundary) -> Result<(), StateError>,
    ) -> Result<InstalledPackage, StateError> {
        self.check_layout()?;
        let _guard = self.lock()?;
        self.recover_locked()?;
        if prepared.directory.path().parent() != Some(self.transactions().as_path()) {
            return Err(invalid(
                prepared.directory.path(),
                "prepared transaction belongs to another root",
            ));
        }
        let record = prepared.record;
        let target = self.apps().join(&record.name);
        if metadata(&target)?.is_some() {
            return Err(StateError::AlreadyInstalled { name: record.name });
        }
        super::shims::preflight(&self.shims(), &record.shims)?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Install,
            name: record.name.clone(),
            generation: record.generation.clone(),
        };
        // Retain prepared data before publishing intent, so an error/unwind after
        // publication cannot delete a payload that recovery needs.
        let _retained = prepared.directory.keep();
        owned::publish_json(&self.journal(), &journal)?;
        checkpoint(Boundary::InstallIntent)?;
        self.settle(&journal, checkpoint)?;
        let installed = self.read_package(&target, &record.name)?;
        tracing::debug!(package = %record.name, "Package activated");
        Ok(installed)
    }
    /// Remove an installed package, its current link and only its recorded commands.
    pub fn uninstall(&self, package: &str) -> Result<(), StateError> {
        self.uninstall_with(package, |_| Ok(()))
    }
    /// Validate owned state before journaling removal and expose recovery checkpoints.
    fn uninstall_with(
        &self,
        package: &str,
        mut checkpoint: impl FnMut(Boundary) -> Result<(), StateError>,
    ) -> Result<(), StateError> {
        let package = name(package)?;
        let _span = tracing::debug_span!("package_uninstall", package = %package).entered();
        tracing::debug!("Removing package");
        self.check_layout()?;
        let _guard = self.lock()?;
        self.recover_locked()?;
        let active = self.apps().join(&package);
        if metadata(&active)?.is_none() {
            return Err(StateError::NotInstalled { name: package });
        }
        let installed = self.read_package(&active, &package)?;
        owned::tree(&active.join(GENERATIONS_DIR), false)?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Uninstall,
            name: package,
            generation: installed.record.generation,
        };
        if metadata(&self.transactions().join(&journal.generation))?.is_some() {
            return Err(invalid(&active, "transaction path already exists"));
        }
        owned::publish_json(&self.journal(), &journal)?;
        checkpoint(Boundary::UninstallIntent)?;
        self.settle(&journal, checkpoint)?;
        tracing::debug!("Package removed");
        Ok(())
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
