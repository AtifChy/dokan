use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    StateError,
    fs::{self as owned, directory, error, invalid, metadata},
};
pub(super) use crate::layout::APPS_DIR;
use crate::{
    Architecture, LoadedManifest, PackageId, PackageSpec, StagedPackage, UnverifiedReason,
    layout::{CACHE_DIR, PERSIST_DIR, STATE_DIR, TEMP_DIR},
};
const INSTALL_STATE_DIR: &str = "install";
const BOOTSTRAP_BIN_DIR: &str = "bin";
const TRANSACTIONS_DIR: &str = "transactions";
const ACTIVATIONS_DIR: &str = "activations";
const REMOVALS_DIR: &str = "removals";
const INSTALL_WORK_DIR: &str = "install";
const JOURNAL_FILE: &str = "journal.json";
const SHIM_SWITCH_JOURNAL: &str = "shim-switch.json";
pub(super) const LOCK_FILE: &str = "lock";
pub(super) const PAYLOAD_DIR: &str = "payload";
pub(super) const GENERATIONS_DIR: &str = "generations";
pub(super) const MAX_GENERATIONS: usize = 6;
pub(super) const CURRENT_DIR: &str = "current";
pub(super) const CURRENT_PREFIX: &str = ".current-";
const STATE_SCHEMA: u32 = 4;
pub(super) const RECORD_FILE: &str = "install.json";
pub(super) const MANIFEST_FILE: &str = "manifest.json";
const TRANSACTION_PREFIX: &str = "txn-";
pub(super) const OPERATION_LOCK: &str = "operation.lock";
pub(super) const RECORD_LIMIT: u64 = 64 * 1024;
pub(super) const MANIFEST_LIMIT: u64 = 2 * 1024 * 1024;
const MAX_RECORDED_DEPENDENCIES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledRecord {
    pub schema_version: u32,
    pub scope: super::InstallScope,
    pub name: String,
    pub version: String,
    pub architecture: Architecture,
    pub source_manifest: PathBuf,
    pub bucket: Option<String>,
    pub dependencies: Vec<PackageId>,
    pub independent: bool,
    pub held: bool,
    pub generation: String,
    pub manifest_sha256: String,
    pub unverified_artifacts: Vec<(usize, UnverifiedReason)>,
    pub shims: Vec<super::InstalledShim>,
    pub shim_launcher_sha256: Option<String>,
    pub persistence: Vec<super::PersistMapping>,
    pub persist_permission: bool,
    pub environment_target: Option<super::EnvironmentTarget>,
    pub environment: Vec<super::EnvironmentChange>,
    pub integration_targets: super::IntegrationTargets,
    pub shortcuts: Vec<super::InstalledShortcut>,
    pub module: Option<super::InstalledModule>,
    pub source_identity: Option<super::BucketSourceIdentity>,
    pub retained_bucket_assets: Option<super::RetainedBucketAssets>,
    pub extensions: BTreeMap<String, serde_json::Value>,
    /// UTC time recorded before successful install/update commit intent. Recovery and reuse preserve it.
    /// Older records and unfinished preparations have no timestamp.
    pub updated_at: Option<crate::Timestamp>,
}

impl Serialize for InstalledRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("schema_version", &self.schema_version)?;
        map.serialize_entry("scope", &self.scope)?;
        map.serialize_entry("name", &self.name)?;
        map.serialize_entry("version", &self.version)?;
        map.serialize_entry("architecture", &self.architecture)?;
        map.serialize_entry("source_manifest", &self.source_manifest)?;
        map.serialize_entry("bucket", &self.bucket)?;
        map.serialize_entry("dependencies", &self.dependencies)?;
        if self.independent {
            map.serialize_entry("independent", &self.independent)?;
        }
        map.serialize_entry("held", &self.held)?;
        map.serialize_entry("generation", &self.generation)?;
        map.serialize_entry("manifest_sha256", &self.manifest_sha256)?;
        map.serialize_entry("unverified_artifacts", &self.unverified_artifacts)?;
        map.serialize_entry("shims", &self.shims)?;
        map.serialize_entry("shim_launcher_sha256", &self.shim_launcher_sha256)?;
        map.serialize_entry("persistence", &self.persistence)?;
        map.serialize_entry("persist_permission", &self.persist_permission)?;
        map.serialize_entry("environment_target", &self.environment_target)?;
        map.serialize_entry("environment", &self.environment)?;
        map.serialize_entry("integration_targets", &self.integration_targets)?;
        map.serialize_entry("shortcuts", &self.shortcuts)?;
        map.serialize_entry("module", &self.module)?;
        if let Some(identity) = &self.source_identity {
            map.serialize_entry("source_identity", identity)?;
        }
        if let Some(assets) = &self.retained_bucket_assets {
            map.serialize_entry("retained_bucket_assets", assets)?;
        }
        for (key, value) in &self.extensions {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry("updated_at", &self.updated_at)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for InstalledRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, MapAccess, Visitor};

        fn set<'de, T: Deserialize<'de>, A: MapAccess<'de>>(
            slot: &mut Option<T>,
            field: &'static str,
            map: &mut A,
        ) -> Result<(), A::Error> {
            if slot.is_some() {
                return Err(de::Error::duplicate_field(field));
            }
            *slot = Some(map.next_value()?);
            Ok(())
        }

        struct RecordVisitor;
        impl<'de> Visitor<'de> for RecordVisitor {
            type Value = InstalledRecord;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct InstalledRecord")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut schema_version = None;
                let mut scope = None;
                let mut name = None;
                let mut version = None;
                let mut architecture = None;
                let mut source_manifest = None;
                let mut bucket = None;
                let mut dependencies = None;
                let mut independent = None;
                let mut held = None;
                let mut generation = None;
                let mut manifest_sha256 = None;
                let mut unverified_artifacts = None;
                let mut shims = None;
                let mut shim_launcher_sha256 = None;
                let mut persistence = None;
                let mut persist_permission = None;
                let mut environment_target = None;
                let mut environment = None;
                let mut integration_targets = None;
                let mut shortcuts = None;
                let mut module = None;
                let mut source_identity = None;
                let mut retained_bucket_assets = None;
                let mut updated_at = None;
                let mut extensions = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "schema_version" => set(&mut schema_version, "schema_version", &mut map)?,
                        "scope" => set(&mut scope, "scope", &mut map)?,
                        "name" => set(&mut name, "name", &mut map)?,
                        "version" => set(&mut version, "version", &mut map)?,
                        "architecture" => set(&mut architecture, "architecture", &mut map)?,
                        "source_manifest" => {
                            set(&mut source_manifest, "source_manifest", &mut map)?;
                        }
                        "bucket" => set(&mut bucket, "bucket", &mut map)?,
                        "dependencies" => set(&mut dependencies, "dependencies", &mut map)?,
                        "independent" => set(&mut independent, "independent", &mut map)?,
                        "held" => set(&mut held, "held", &mut map)?,
                        "generation" => set(&mut generation, "generation", &mut map)?,
                        "manifest_sha256" => {
                            set(&mut manifest_sha256, "manifest_sha256", &mut map)?;
                        }
                        "unverified_artifacts" => {
                            set(&mut unverified_artifacts, "unverified_artifacts", &mut map)?;
                        }
                        "shims" => set(&mut shims, "shims", &mut map)?,
                        "shim_launcher_sha256" => {
                            set(&mut shim_launcher_sha256, "shim_launcher_sha256", &mut map)?;
                        }
                        "persistence" => set(&mut persistence, "persistence", &mut map)?,
                        "persist_permission" => {
                            set(&mut persist_permission, "persist_permission", &mut map)?;
                        }
                        "environment_target" => {
                            set(&mut environment_target, "environment_target", &mut map)?;
                        }
                        "environment" => set(&mut environment, "environment", &mut map)?,
                        "integration_targets" => {
                            set(&mut integration_targets, "integration_targets", &mut map)?;
                        }
                        "shortcuts" => set(&mut shortcuts, "shortcuts", &mut map)?,
                        "module" => set(&mut module, "module", &mut map)?,
                        "source_identity" => {
                            set(&mut source_identity, "source_identity", &mut map)?
                        }
                        "retained_bucket_assets" => {
                            set(
                                &mut retained_bucket_assets,
                                "retained_bucket_assets",
                                &mut map,
                            )?;
                        }
                        "updated_at" => set(&mut updated_at, "updated_at", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(InstalledRecord {
                    schema_version: schema_version
                        .ok_or_else(|| de::Error::missing_field("schema_version"))?,
                    scope: scope.unwrap_or_default(),
                    name: name.ok_or_else(|| de::Error::missing_field("name"))?,
                    version: version.ok_or_else(|| de::Error::missing_field("version"))?,
                    architecture: architecture
                        .ok_or_else(|| de::Error::missing_field("architecture"))?,
                    source_manifest: source_manifest
                        .ok_or_else(|| de::Error::missing_field("source_manifest"))?,
                    bucket: bucket.flatten(),
                    dependencies: dependencies.unwrap_or_default(),
                    independent: independent.unwrap_or_default(),
                    held: held.unwrap_or_default(),
                    generation: generation.ok_or_else(|| de::Error::missing_field("generation"))?,
                    manifest_sha256: manifest_sha256
                        .ok_or_else(|| de::Error::missing_field("manifest_sha256"))?,
                    unverified_artifacts: unverified_artifacts
                        .ok_or_else(|| de::Error::missing_field("unverified_artifacts"))?,
                    shims: shims.ok_or_else(|| de::Error::missing_field("shims"))?,
                    shim_launcher_sha256: shim_launcher_sha256.flatten(),
                    persistence: persistence
                        .ok_or_else(|| de::Error::missing_field("persistence"))?,
                    persist_permission: persist_permission.unwrap_or_default(),
                    environment_target: environment_target.flatten(),
                    environment: environment
                        .ok_or_else(|| de::Error::missing_field("environment"))?,
                    integration_targets: integration_targets.unwrap_or_default(),
                    shortcuts: shortcuts.unwrap_or_default(),
                    module: module.flatten(),
                    source_identity: source_identity.flatten(),
                    retained_bucket_assets: retained_bucket_assets.flatten(),
                    extensions,
                    updated_at: updated_at.flatten(),
                })
            }
        }
        deserializer.deserialize_map(RecordVisitor)
    }
}

/// Grant Users modify access on a global package persist directory when persistence is configured.
pub(super) fn apply_global_persist_permission(
    record: &InstalledRecord,
    persist_dir: &Path,
) -> Result<(), StateError> {
    if record.scope != super::InstallScope::Global || record.persistence.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    super::acl::grant_users_write(persist_dir)?;
    #[cfg(not(windows))]
    let _ = persist_dir;
    Ok(())
}

/// Reject overlapping variable ownership on the same explicit registry target.
fn check_environment_owners(
    store: &InstallStore,
    record: &InstalledRecord,
    target: &super::EnvironmentTarget,
    changes: &[super::EnvironmentChange],
) -> Result<(), StateError> {
    let conflicts = |other: &InstalledRecord| {
        other.name != record.name
            && other
                .environment_target
                .as_ref()
                .is_some_and(|owner| owner.same_key(target))
            && other.environment.iter().any(|owned| {
                changes.iter().any(|change| {
                    change.name.eq_ignore_ascii_case(&owned.name)
                        && (change.added.is_empty() || owned.added.is_empty())
                })
            })
    };
    for installed in store.list_locked()? {
        if conflicts(&installed.record) {
            return Err(invalid(
                Path::new("env_set"),
                "environment variable is owned by another package",
            ));
        }
    }
    for pending in store.pending_update_records()? {
        if conflicts(&pending) {
            return Err(invalid(
                Path::new("env_set"),
                "environment variable is owned by another package",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct InstalledPackage {
    pub record: InstalledRecord,
    pub prefix: PathBuf,
    pub payload: PathBuf,
    pub shims_directory: PathBuf,
    pub notices: Vec<String>,
    pub script_output: Option<crate::ProcessOutput>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstallStore {
    path: PathBuf,
}

pub(super) struct Prepared {
    pub(super) directory: super::work::Workspace,
    pub(super) record: InstalledRecord,
    dependencies: Vec<DependencySnapshot>,
}

#[derive(Clone)]
pub(super) struct DependencySnapshot {
    pub id: PackageId,
    pub generation: String,
    pub source: PathBuf,
}

#[derive(Default, Clone, Copy)]
pub(super) struct InstallContext<'a> {
    pub scope: super::InstallScope,
    pub bucket: Option<&'a str>,
    pub bucket_root: Option<&'a Path>,
    pub revision: Option<&'a str>,
    pub dependencies: &'a [DependencySnapshot],
    pub independent: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Install,
    Reset,
    SelectGeneration,
    Uninstall,
    PreInstallStarted,
    PreInstallCompleted,
    AbandonPreparation,
    InstallIntegrationsStarted,
    UninstallScriptsStarted,
    UninstallWithPostHook,
    PostUninstallStarted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetMigration {
    #[serde(default)]
    removed_shims: Vec<super::InstalledShim>,
    #[serde(default)]
    removed_launcher_sha256: Option<String>,
    #[serde(default)]
    removed_environment: Vec<super::EnvironmentChange>,
    #[serde(default)]
    new_shims: Vec<super::InstalledShim>,
    #[serde(default)]
    new_launcher_sha256: Option<String>,
    #[serde(default)]
    new_environment: Vec<super::EnvironmentChange>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema_version: u32,
    operation: Operation,
    name: String,
    generation: String,
    #[serde(default)]
    previous_generation: Option<String>,
    #[serde(default)]
    selected_shims: Option<BTreeSet<String>>,
    #[serde(default)]
    purge: bool,
    #[serde(default)]
    hook: Option<(crate::HookPhase, bool)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reset_migration: Option<ResetMigration>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShimSwitchJournal {
    schema_version: u32,
    alias: String,
    provider: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Boundary {
    InstallIntent,
    InstallRenamed,
    InstallLinked,
    InstallShimsPublished,
    InstallEnvironmentApplied,
    InstallPersistenceApplied,
    SelectGenerationCurrentPublished,
    UninstallIntent,
    UninstallShimsRemoved,
    UninstallUnlinked,
    UninstallRenamed,
    UninstallPurged,
}

pub(super) fn name(value: &str) -> Result<String, StateError> {
    if !crate::package::valid_component(value) {
        return Err(StateError::Name {
            name: value.to_owned(),
        });
    }
    Ok(value.to_ascii_lowercase())
}
pub(super) fn generation(value: &str) -> bool {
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

/// Distinguish absent directories from conflicting or redirected paths.
pub(super) fn optional_directory(path: &Path) -> Result<bool, StateError> {
    match metadata(path)? {
        Some(meta) if meta.is_dir() => Ok(true),
        Some(_) => Err(invalid(path, "expected an ordinary directory")),
        None => Ok(false),
    }
}

/// Validate every recorded native ownership field without requiring the current manifest fingerprint.
pub(super) fn validate_record(
    record: &InstalledRecord,
    expected: &str,
    path: &Path,
) -> Result<(), StateError> {
    if record.schema_version != STATE_SCHEMA
        || record.name != expected
        || name(&record.name)? != record.name
        || !generation(&record.generation)
        || record
            .bucket
            .as_ref()
            .is_some_and(|b| !crate::package::valid_component(b) || *b != b.to_ascii_lowercase())
        || record.dependencies.len() > MAX_RECORDED_DEPENDENCIES
        || (record.independent && !record.dependencies.is_empty())
        || record.dependencies.iter().enumerate().any(|(i, id)| {
            !crate::package::valid_component(id.name())
                || !crate::package::valid_component(id.bucket())
                || id.name() != id.name().to_ascii_lowercase()
                || id.bucket() != id.bucket().to_ascii_lowercase()
                || id.name() == record.name
                || record.dependencies[..i]
                    .iter()
                    .any(|d| d.name() == id.name())
        })
        || record.unverified_artifacts.len() > 64
        || !super::shims::validate(&record.shims)
        || !super::persist::valid(&record.persistence)
        || !super::environment::valid(&record.environment)
        || !super::integrations::valid(record)
        || record
            .retained_bucket_assets
            .as_ref()
            .is_some_and(|assets| !super::bucket_assets::valid_metadata(assets))
        || record
            .environment_target
            .as_ref()
            .is_some_and(|v| !v.valid())
        || (!record.environment.is_empty() && record.environment_target.is_none())
        || (!record.shims.is_empty()
            && !record.shim_launcher_sha256.as_ref().is_some_and(|hash| {
                hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            }))
    {
        return Err(invalid(path, "invalid/unsupported installed record"));
    }
    Ok(())
}

impl InstallStore {
    /// Initialize an explicit installation layout without a root marker file.
    pub fn initialize(path: &Path) -> Result<Self, StateError> {
        if metadata(path)?.is_none() {
            fs::create_dir(path).map_err(|e| error("create root", path, e))?;
        }
        let root = Self::open_base(path)?;
        for parent in [STATE_DIR, CACHE_DIR, TEMP_DIR] {
            let path = root.path.join(parent);
            if metadata(&path)?.is_some() {
                directory(&path)?;
            }
        }
        let established = metadata(&root.state())?.is_some()
            && fs::read_dir(root.state())
                .map_err(|e| error("inspect control directory", &root.state(), e))?
                .next()
                .transpose()
                .map_err(|e| error("inspect control directory", &root.state(), e))?
                .is_some();
        if established {
            for path in [
                root.state(),
                root.apps(),
                root.transactions(),
                root.work(),
                root.cache(),
                root.shims(),
            ] {
                directory(&path)?;
            }
            let _operation = root.operation_lock()?;
            let _writer = root.lock()?;
            owned::ensure_directory(&root.persist())?;
            root.check_layout()?;
            owned::recover_metadata(&root.work())?;
            root.recover_locked()?;
            return Ok(root);
        }
        for path in [
            root.apps(),
            root.state(),
            root.shims(),
            root.persist(),
            root.work(),
        ] {
            unclaimed_directory(&path)?;
        }
        owned::ensure_directory(&root.path.join(STATE_DIR))?;
        owned::ensure_directory(&root.state())?;
        owned::ensure_directory(&root.path.join(TEMP_DIR))?;
        let _guard = root.lock()?;
        for path in [
            root.apps(),
            root.transactions(),
            root.work(),
            root.cache(),
            root.shims(),
            root.persist(),
        ] {
            owned::ensure_directory(&path)?;
        }
        Ok(root)
    }
    /// Canonicalize the explicit root without relying on a separate ownership marker.
    fn open_base(path: &Path) -> Result<Self, StateError> {
        directory(path)?;
        let path = path
            .canonicalize()
            .map_err(|e| error("canonicalize root", path, e))?;
        Ok(Self { path })
    }

    /// Initialize a global installation root with a protected DACL before creating children.
    pub fn initialize_global(path: &Path) -> Result<Self, StateError> {
        #[cfg(not(windows))]
        return Err(invalid(path, "global installation requires Windows"));
        #[cfg(windows)]
        {
            if metadata(path)?.is_none() {
                fs::create_dir(path).map_err(|e| error("create global root", path, e))?;
                super::acl::secure_global_root(path)?;
            }
            super::acl::verify_global_root(path)?;
            Self::initialize(path)
        }
    }

    /// Open an existing global installation root after verifying its ownership and DACL.
    pub fn open_global(path: &Path) -> Result<Self, StateError> {
        #[cfg(not(windows))]
        return Err(invalid(path, "global installation requires Windows"));
        #[cfg(windows)]
        {
            super::acl::verify_global_root(path)?;
            Self::open(path)
        }
    }

    pub fn open(path: &Path) -> Result<Self, StateError> {
        let root = Self::open_base(path)?;
        root.check_layout()?;
        Ok(root)
    }

    /// Open an initialized store without creating directories or recovering pending work.
    /// Return `None` for fresh roots and an error for unsafe or partial layouts.
    pub fn open_if_initialized(path: &Path) -> Result<Option<Self>, StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok(None);
        };
        root.validate_layout()?;
        root.validate_update_journal_directory()?;
        for lock in [OPERATION_LOCK, LOCK_FILE] {
            let path = root.state().join(lock);
            if metadata(&path)?.is_some_and(|meta| !meta.is_file()) {
                return Err(invalid(&path, "invalid lock file"));
            }
        }
        Ok(Some(root))
    }

    /// Inspect interrupted operations separately from committed updates awaiting cleanup.
    pub(crate) fn pending_recovery_readonly(path: &Path) -> Result<Vec<String>, StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok(Vec::new());
        };
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        let mut pending = Vec::new();
        if metadata(&root.journal())?.is_some() {
            pending.push("shared install journal".to_owned());
        }
        if metadata(&root.shim_switch_journal())?.is_some() {
            pending.push("shim provider switch journal".to_owned());
        }
        if super::custom_shims::has_pending_readonly(&root.state())? {
            pending.push("custom shim journal".to_owned());
        }
        pending.extend(root.pending_update_labels()?);
        for (dir_name, label) in [
            (ACTIVATIONS_DIR, "activation journal"),
            (REMOVALS_DIR, "removal journal"),
        ] {
            let dir = root.state().join(dir_name);
            if metadata(&dir)?.is_some() {
                for entry in
                    fs::read_dir(&dir).map_err(|source| error("list journals", &dir, source))?
                {
                    let entry = entry.map_err(|source| error("list journals", &dir, source))?;
                    let file_name = entry.file_name().to_string_lossy().into_owned();
                    if let Some(app) = file_name.strip_suffix(".json") {
                        pending.push(format!("{label} for {app}"));
                    }
                }
            }
        }
        let txns = root.state().join(TRANSACTIONS_DIR);
        if metadata(&txns)?.is_some() {
            for entry in
                fs::read_dir(&txns).map_err(|source| error("list transactions", &txns, source))?
            {
                let entry = entry.map_err(|source| error("list transactions", &txns, source))?;
                let file_name = entry.file_name().to_string_lossy().into_owned();
                if file_name.starts_with(TRANSACTION_PREFIX) {
                    pending.push(format!("staged transaction {file_name}"));
                }
            }
        }
        Ok(pending)
    }

    /// Inspect each installed package independently so one corrupt package cannot mask others.
    pub(crate) fn inspect_packages_readonly(
        path: &Path,
    ) -> Result<(usize, Vec<(String, String)>), StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok((0, Vec::new()));
        };
        root.validate_package_read_layout()?;
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        let apps = root.apps();
        if metadata(&apps)?.is_none() {
            return Ok((0, Vec::new()));
        }
        let mut healthy = 0usize;
        let mut broken = Vec::new();
        for (count, entry) in fs::read_dir(&apps)
            .map_err(|source| error("list installed packages", &apps, source))?
            .enumerate()
        {
            if count >= 1024 {
                broken.push((
                    "apps".to_owned(),
                    "installed package count limit exceeded".to_owned(),
                ));
                break;
            }
            let entry = entry.map_err(|source| error("list installed packages", &apps, source))?;
            let entry_path = entry.path();
            let component = match entry.file_name().into_string() {
                Ok(value) => value,
                Err(_) => {
                    broken.push((
                        entry.file_name().to_string_lossy().into_owned(),
                        "non-text package directory".to_owned(),
                    ));
                    continue;
                }
            };
            match name(&component) {
                Ok(valid) if valid == component => (),
                _ => {
                    broken.push((component, "noncanonical package directory".to_owned()));
                    continue;
                }
            }
            match root.read_package(&entry_path, &component) {
                Ok(_) => healthy += 1,
                Err(err) => broken.push((component, err.to_string())),
            }
        }
        Ok((healthy, broken))
    }

    /// Read installed packages without creating state directories or running recovery.
    pub fn list_readonly(path: &Path) -> Result<Vec<InstalledPackage>, StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok(Vec::new());
        };
        root.validate_package_read_layout()?;
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        root.list_locked()
    }

    /// Inspect the selected package provider without creating state or running recovery.
    pub fn selected_shim_provider_readonly(
        path: &Path,
        alias: &str,
    ) -> Result<Option<String>, StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok(None);
        };
        root.validate_package_read_layout()?;
        optional_directory(&root.shims())?;
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        root.selected_shim_provider_locked(&name(alias)?)
    }

    /// Read owned custom aliases without creating storage or recovering pending work.
    pub fn custom_shims_readonly(path: &Path) -> Result<Vec<super::CustomShim>, StateError> {
        let Some(root) = Self::detect_installation(path)? else {
            return Ok(Vec::new());
        };
        let _operation = root.shared_lock_if_present(OPERATION_LOCK)?;
        let _writer = root.shared_lock_if_present(LOCK_FILE)?;
        super::custom_shims::list_readonly(&root.state())
    }

    /// Add an owned custom alias under the installation operation and writer leases.
    pub fn add_custom_shim(
        &self,
        name: &str,
        target: &Path,
        arguments: Option<&str>,
        launcher: &Path,
        interpreter: Option<&Path>,
    ) -> Result<super::CustomShim, StateError> {
        let name = self::name(name)?;
        let extension = target.extension().and_then(|value| value.to_str());
        if !target.is_absolute()
            || !target.is_file()
            || !extension.is_some_and(|ext| {
                ["exe", "com", "bat", "cmd", "ps1"]
                    .iter()
                    .any(|v| ext.eq_ignore_ascii_case(v))
            })
        {
            return Err(invalid(
                target,
                "custom command target must be an absolute EXE, COM, BAT, CMD, or PS1 file",
            ));
        }
        if arguments.is_some_and(|args| {
            args.contains(['\0', '\r', '\n']) || args.encode_utf16().count() > 8192
        }) {
            return Err(invalid(
                target,
                "custom command arguments exceed their supported size",
            ));
        }
        let _operation = self.operation_lock()?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;
        if self
            .list_locked()?
            .iter()
            .any(|package| package.record.shims.iter().any(|shim| shim.name == name))
        {
            return Err(invalid(
                &self.shims().join(format!("{name}.exe")),
                "command is owned by an installed package",
            ));
        }
        for extension in ["exe", "com", "shim", "bat", "cmd", "ps1"] {
            let path = self.shims().join(format!("{name}.{extension}"));
            if metadata(&path)?.is_some() {
                return Err(invalid(
                    &path,
                    "command is already owned or a foreign file exists",
                ));
            }
        }
        #[cfg(not(windows))]
        return Err(invalid(target, "command shims require Windows"));
        #[cfg(windows)]
        super::custom_shims::add_locked(
            &self.state(),
            &self.shims(),
            &self.work(),
            super::custom_shims::AddRequest {
                name: &name,
                target,
                arguments,
                launcher,
                interpreter,
            },
        )
    }

    /// Remove a custom alias only when both live files still match its ownership record.
    pub fn remove_custom_shim(&self, name: &str) -> Result<super::CustomShim, StateError> {
        let name = self::name(name)?;
        let _operation = self.operation_lock()?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        let pending = super::custom_shims::pending_removal(&self.state(), &name)?;
        self.recover_locked()?;
        if let Some(record) = pending {
            return Ok(record);
        }
        super::custom_shims::remove_locked(&self.state(), &self.shims(), &self.work(), &name)
    }

    /// Share an existing lease file without creating it or changing recovery state.
    pub(super) fn shared_lock_if_present(&self, name: &str) -> Result<Option<File>, StateError> {
        let path = self.state().join(name);
        let Some(metadata) = metadata(&path)? else {
            return Ok(None);
        };
        if !metadata.is_file() {
            return Err(invalid(&path, "invalid lock file"));
        }
        let file = File::open(&path).map_err(|source| error("open state lock", &path, source))?;
        match file.try_lock_shared() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Err(StateError::Busy),
            Err(TryLockError::Error(source)) => Err(error("lock state for reading", &path, source)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Isolate installation journals and leases from other state owners.
    pub(super) fn state(&self) -> PathBuf {
        self.path.join(STATE_DIR).join(INSTALL_STATE_DIR)
    }
    pub(super) fn apps(&self) -> PathBuf {
        self.path.join(APPS_DIR)
    }
    pub(super) fn transactions(&self) -> PathBuf {
        self.state().join(TRANSACTIONS_DIR)
    }
    fn removals(&self) -> PathBuf {
        self.state().join(REMOVALS_DIR)
    }
    fn activations(&self) -> PathBuf {
        self.state().join(ACTIVATIONS_DIR)
    }
    /// Return whether the root appears to hold initialized install state directories.
    pub fn has_install_state(path: &Path) -> bool {
        path.join(APPS_DIR).is_dir() && path.join(STATE_DIR).join(INSTALL_STATE_DIR).is_dir()
    }

    /// Return the command-shim directory path under an explicit root without creating it.
    pub fn shims_dir(root: &Path) -> PathBuf {
        root.join(super::shims::SHIMS_DIR)
    }

    /// Return the owned command directory that callers can add to PATH.
    pub fn shims(&self) -> PathBuf {
        Self::shims_dir(&self.path)
    }
    /// Keep disposable installation work on the selected root's filesystem.
    pub(super) fn work(&self) -> PathBuf {
        self.path.join(TEMP_DIR).join(INSTALL_WORK_DIR)
    }
    /// Share the root-level cache with other rebuildable data owners.
    pub(super) fn cache(&self) -> PathBuf {
        self.path.join(CACHE_DIR)
    }
    /// Return the owned persistent-data namespace.
    pub fn persist(&self) -> PathBuf {
        self.path.join(PERSIST_DIR)
    }
    fn journal(&self) -> PathBuf {
        self.state().join(JOURNAL_FILE)
    }
    fn shim_switch_journal(&self) -> PathBuf {
        self.state().join(SHIM_SWITCH_JOURNAL)
    }
    fn removal_journal(&self, package: &str) -> PathBuf {
        self.removals().join(format!("{package}.json"))
    }
    fn activation_journal(&self, package: &str) -> PathBuf {
        self.activations().join(format!("{package}.json"))
    }
    /// Revalidate the owned namespace before operations that read or mutate it.
    pub(super) fn check_layout(&self) -> Result<(), StateError> {
        Self::open_base(&self.path)?;
        self.validate_layout()?;
        owned::ensure_directory(&self.removals())?;
        owned::ensure_directory(&self.activations())
    }
    /// Validate the established install layout without creating journal directories.
    fn validate_layout(&self) -> Result<(), StateError> {
        for path in [
            self.path.join(STATE_DIR),
            self.path.join(TEMP_DIR),
            self.state(),
            self.apps(),
            self.transactions(),
            self.work(),
            self.cache(),
            self.shims(),
        ] {
            directory(&path)?
        }
        for path in [self.persist(), self.removals(), self.activations()] {
            optional_directory(&path)?;
        }
        Ok(())
    }
    /// Detect install state independently of the layout required by a specific operation.
    pub(super) fn detect_installation(path: &Path) -> Result<Option<Self>, StateError> {
        if !optional_directory(path)? {
            return Ok(None);
        }
        let root = Self::open_base(path)?;
        let state = root.state();
        if optional_directory(&root.path.join(STATE_DIR))? && optional_directory(&state)? {
            if fs::read_dir(&state)
                .and_then(|mut entries| entries.next().transpose())
                .map_err(|source| error("inspect install state", &state, source))?
                .is_none()
            {
                return Err(invalid(&state, "partial installation layout"));
            }
            return Ok(Some(root));
        }

        // Shared namespaces do not indicate an installation by themselves.
        for name in [
            crate::layout::BUCKETS_DIR,
            BOOTSTRAP_BIN_DIR,
            CACHE_DIR,
            TEMP_DIR,
        ] {
            optional_directory(&root.path.join(name))?;
        }
        for path in [root.apps(), root.shims(), root.persist(), root.work()] {
            if optional_directory(&path)? {
                return Err(invalid(&path, "partial installation layout"));
            }
        }
        Ok(None)
    }
    /// Validate the package and journal paths read by installed-package queries.
    pub(super) fn validate_package_read_layout(&self) -> Result<(), StateError> {
        directory(&self.apps())?;
        optional_directory(&self.activations())?;
        self.validate_update_journal_directory()
    }
    pub(super) fn lock(&self) -> Result<File, StateError> {
        directory(&self.state())?;
        let path = self.state().join(LOCK_FILE);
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
    /// Serialize mutation lifecycles without holding the short state writer lock over scripts.
    pub(super) fn operation_lock(&self) -> Result<File, StateError> {
        directory(&self.state())?;
        let path = self.state().join(OPERATION_LOCK);
        if metadata(&path)?.is_some_and(|m| !m.is_file()) {
            return Err(invalid(&path, "invalid operation lock"));
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| error("open operation lock", &path, e))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => Err(StateError::Busy),
            Err(TryLockError::Error(e)) => Err(error("lock operation", &path, e)),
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
    pub(super) fn generation_path(&self, package: &str, generation: &str) -> PathBuf {
        self.apps()
            .join(package)
            .join(GENERATIONS_DIR)
            .join(generation)
    }
    /// Resolve current only after verifying it points at the recorded owned payload.
    pub(super) fn read_package(
        &self,
        base: &Path,
        expected: &str,
    ) -> Result<InstalledPackage, StateError> {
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
    /// Load bounded metadata and verify the installed recipe and command ownership.
    pub(super) fn read_generation(
        &self,
        base: &Path,
        expected: &str,
    ) -> Result<InstalledPackage, StateError> {
        directory(base)?;
        directory(&base.join(PAYLOAD_DIR))?;
        let path = base.join(RECORD_FILE);
        let record: InstalledRecord = owned::json(&path, RECORD_LIMIT)?;
        validate_record(&record, expected, &path)?;
        if record.module.as_ref().is_some_and(|module| {
            module.target
                != self
                    .generation_path(expected, &record.generation)
                    .join(PAYLOAD_DIR)
        }) {
            return Err(invalid(
                &path,
                "module target differs from its owning generation",
            ));
        }
        let manifest = owned::bytes(&base.join(MANIFEST_FILE), MANIFEST_LIMIT)?;
        if owned::digest(&manifest) != record.manifest_sha256 {
            return Err(invalid(&path, "installed manifest fingerprint mismatch"));
        }
        let loaded = LoadedManifest::from_slice(expected, &manifest).map_err(|source| {
            StateError::Manifest {
                path: base.join(MANIFEST_FILE),
                source: Box::new(source),
            }
        })?;
        let declared = loaded
            .manifest()
            .depends
            .as_ref()
            .map_or(&[][..], |d| d.as_slice())
            .iter()
            .map(|s| s.parse::<PackageSpec>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| StateError::Manifest {
                path: base.join(MANIFEST_FILE),
                source: Box::new(source),
            })?;
        let matches = |spec: &PackageSpec, id: &PackageId| {
            spec.name() == id.name() && spec.bucket().is_none_or(|bucket| bucket == id.bucket())
        };
        if record.independent {
            if !record.dependencies.is_empty() {
                return Err(invalid(
                    &path,
                    "independent install cannot record dependencies",
                ));
            }
        } else if declared
            .iter()
            .any(|s| !record.dependencies.iter().any(|id| matches(s, id)))
            || record
                .dependencies
                .iter()
                .any(|id| !declared.iter().any(|s| matches(s, id)))
        {
            return Err(invalid(
                &path,
                "installed dependency ownership differs from the recipe",
            ));
        }
        Ok(InstalledPackage {
            record,
            prefix: base.join(PAYLOAD_DIR),
            payload: base.join(PAYLOAD_DIR),
            shims_directory: self.shims(),
            notices: Vec::new(),
            script_output: None,
            notes: Vec::new(),
        })
    }

    /// Reconciles prior committed intent under the single-writer lock.
    pub fn recover(&self) -> Result<bool, StateError> {
        let _operation = self.operation_lock()?;
        self.check_layout()?;
        let _guard = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()
    }
    pub(super) fn recover_locked(&self) -> Result<bool, StateError> {
        let mut updated =
            super::custom_shims::recover_locked(&self.state(), &self.shims(), &self.work())?;
        updated |= self.recover_update_locked()?;
        let path = self.journal();
        if metadata(&path)?.is_some() {
            let journal: Journal = owned::json(&path, RECORD_LIMIT)?;
            self.validate_journal(&path, &journal)?;
            if Self::is_removal(&journal.operation) {
                // Move old shared-journal removals aside before attempting recovery.
                let target = self.removal_journal(&journal.name);
                if metadata(&target)?.is_some() {
                    return Err(invalid(
                        &target,
                        "legacy removal journal collides with pending removal",
                    ));
                }
                owned::publish_json(&target, &journal, &self.work())?;
                fs::remove_file(&path)
                    .map_err(|source| error("migrate removal journal", &path, source))?;
                updated = true;
            } else {
                let target = self.activation_journal(&journal.name);
                if metadata(&target)?.is_some() {
                    return Err(invalid(
                        &target,
                        "legacy activation journal collides with pending activation",
                    ));
                }
                owned::publish_json(&target, &journal, &self.work())?;
                fs::remove_file(&path)
                    .map_err(|source| error("migrate activation journal", &path, source))?;
                updated = true;
            }
        }
        let (recovered_activations, protected_workspaces) = self.recover_activations_locked()?;
        updated |= recovered_activations;
        updated |= self.recover_removals_locked()?;
        updated |= super::work::recover(self, &protected_workspaces)?;
        updated |= self.recover_shim_switch_locked()?;
        Ok(updated)
    }
    fn validate_journal(&self, path: &Path, journal: &Journal) -> Result<(), StateError> {
        if journal.schema_version != STATE_SCHEMA
            || name(&journal.name)? != journal.name
            || !generation(&journal.generation)
            || journal
                .previous_generation
                .as_deref()
                .is_some_and(|value| !generation(value))
            || journal.selected_shims.as_ref().is_some_and(|aliases| {
                aliases.len() > 1024
                    || aliases
                        .iter()
                        .any(|alias| name(alias).map_or(true, |normalized| normalized != *alias))
            })
            || (matches!(journal.operation, Operation::SelectGeneration)
                && (journal.previous_generation.is_none() || journal.selected_shims.is_none()))
            || (!matches!(journal.operation, Operation::SelectGeneration)
                && (journal.previous_generation.is_some() || journal.selected_shims.is_some()))
            || (!matches!(journal.operation, Operation::Reset) && journal.reset_migration.is_some())
            || journal.reset_migration.as_ref().is_some_and(|migration| {
                let valid_hash = |hash: &Option<String>, shims: &[super::InstalledShim]| {
                    shims.is_empty()
                        || hash.as_ref().is_some_and(|value| {
                            value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                };
                !super::shims::validate(&migration.removed_shims)
                    || !super::shims::validate(&migration.new_shims)
                    || !super::environment::valid(&migration.removed_environment)
                    || !super::environment::valid(&migration.new_environment)
                    || !valid_hash(&migration.removed_launcher_sha256, &migration.removed_shims)
                    || !valid_hash(&migration.new_launcher_sha256, &migration.new_shims)
            })
        {
            return Err(invalid(path, "invalid/unsupported activation journal"));
        }
        Ok(())
    }
    fn is_removal(operation: &Operation) -> bool {
        matches!(
            operation,
            Operation::Uninstall
                | Operation::UninstallScriptsStarted
                | Operation::UninstallWithPostHook
                | Operation::PostUninstallStarted
        )
    }
    /// Recover each activation independently so incomplete publication cannot block unrelated work.
    fn recover_activations_locked(&self) -> Result<(bool, BTreeSet<String>), StateError> {
        let directory = self.activations();
        let mut journals = Vec::new();
        for entry in fs::read_dir(&directory)
            .map_err(|source| error("list activation journals", &directory, source))?
        {
            let entry =
                entry.map_err(|source| error("list activation journals", &directory, source))?;
            let path = entry.path();
            if !entry
                .file_type()
                .map_err(|source| error("inspect activation journal", &path, source))?
                .is_file()
            {
                return Err(invalid(&path, "unexpected activation journal entry"));
            }
            let file_name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid(&path, "non-text activation journal name"))?;
            let package = file_name
                .strip_suffix(".json")
                .ok_or_else(|| invalid(&path, "unexpected activation journal name"))?;
            if name(package)? != package {
                return Err(invalid(&path, "noncanonical activation journal name"));
            }
            let journal: Journal = owned::json(&path, RECORD_LIMIT)?;
            self.validate_journal(&path, &journal)?;
            if Self::is_removal(&journal.operation) || journal.name != package {
                return Err(invalid(&path, "activation journal identity mismatch"));
            }
            journals.push((path, journal));
        }
        let mut recovered = false;
        let mut protected_workspaces = BTreeSet::new();
        for (path, journal) in journals {
            tracing::warn!(package = %journal.name, operation = ?journal.operation, "Recovering package activation");
            match self.settle_at(&journal, &path, |_| Ok(())) {
                Ok(()) => {
                    recovered = true;
                    tracing::info!(package = %journal.name, "Package activation recovered");
                }
                Err(error) => {
                    protected_workspaces.insert(journal.generation.clone());
                    tracing::warn!(package = %journal.name, %error, "Package activation remains pending")
                }
            }
        }
        Ok((recovered, protected_workspaces))
    }
    /// Recover each package independently so one locked package cannot block others.
    fn recover_removals_locked(&self) -> Result<bool, StateError> {
        let directory = self.removals();
        let mut journals = Vec::new();
        for entry in fs::read_dir(&directory)
            .map_err(|source| error("list removal journals", &directory, source))?
        {
            let entry =
                entry.map_err(|source| error("list removal journals", &directory, source))?;
            let path = entry.path();
            if !entry
                .file_type()
                .map_err(|source| error("inspect removal journal", &path, source))?
                .is_file()
            {
                return Err(invalid(&path, "unexpected removal journal entry"));
            }
            let file_name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid(&path, "non-text removal journal name"))?;
            let package = file_name
                .strip_suffix(".json")
                .ok_or_else(|| invalid(&path, "unexpected removal journal name"))?;
            if name(package)? != package {
                return Err(invalid(&path, "noncanonical removal journal name"));
            }
            let journal: Journal = owned::json(&path, RECORD_LIMIT)?;
            self.validate_journal(&path, &journal)?;
            if !Self::is_removal(&journal.operation) || journal.name != package {
                return Err(invalid(&path, "removal journal identity mismatch"));
            }
            journals.push((path, journal));
        }
        let mut recovered = false;
        for (path, journal) in journals {
            tracing::warn!(package = %journal.name, operation = ?journal.operation, "Recovering package removal");
            let result = self.settle_at(&journal, &path, |_| Ok(())).and_then(|()| {
                if matches!(journal.operation, Operation::UninstallWithPostHook) {
                    let pending = Journal {
                        schema_version: journal.schema_version,
                        operation: Operation::PostUninstallStarted,
                        name: journal.name.clone(),
                        generation: journal.generation.clone(),
                        previous_generation: None,
                        selected_shims: None,
                        purge: false,
                        hook: None,
                        reset_migration: None,
                    };
                    self.settle_at(&pending, &path, |_| Ok(()))?;
                }
                Ok(())
            });
            match result {
                Ok(()) => {
                    recovered = true;
                    tracing::info!(package = %journal.name, "Package removal recovered");
                }
                Err(error) => {
                    tracing::warn!(package = %journal.name, %error, "Package removal remains pending")
                }
            }
        }
        Ok(recovered)
    }
    /// Roll journaled publication or removal forward through idempotent filesystem steps.
    fn settle_at(
        &self,
        journal: &Journal,
        journal_path: &Path,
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
            Operation::PreInstallStarted
            | Operation::PreInstallCompleted
            | Operation::AbandonPreparation
            | Operation::InstallIntegrationsStarted => {
                // Reconcile exposed native names before deleting preparation metadata.
                if a {
                    self.package_layout(&active, Some(&journal.generation))?;
                    if matches!(
                        journal.operation,
                        Operation::PreInstallCompleted | Operation::InstallIntegrationsStarted
                    ) {
                        let record: InstalledRecord =
                            owned::json(&selected.join(RECORD_FILE), RECORD_LIMIT)?;
                        validate_record(&record, &journal.name, &selected.join(RECORD_FILE))?;
                        if record.generation != journal.generation {
                            return Err(invalid(&selected, "preparation ownership mismatch"));
                        }
                        if matches!(journal.operation, Operation::InstallIntegrationsStarted) {
                            super::persist::rollback(
                                &selected.join(PAYLOAD_DIR),
                                &self.persist().join(&journal.name),
                                &record.persistence,
                            )?;
                            if let Some(target) = &record.environment_target {
                                target.remove(&record.environment)?;
                            }
                            super::integrations::remove(&record)?;
                        }
                        let providers = if record.shims.is_empty() {
                            Vec::new()
                        } else {
                            self.list_locked()?
                                .into_iter()
                                .filter(|installed| installed.record.name != journal.name)
                                .collect::<Vec<_>>()
                        };
                        super::shims::remove_install(
                            &self.shims(),
                            &record.shims,
                            record.shim_launcher_sha256.as_deref(),
                            &providers,
                        )?;
                        super::current::unpublish(
                            &current,
                            &temporary,
                            &selected.join(PAYLOAD_DIR),
                        )?;
                    } else if fs::symlink_metadata(&current).is_ok() {
                        return Err(invalid(
                            &current,
                            "unfinished preparation unexpectedly published current",
                        ));
                    }
                }
                if !matches!(journal.operation, Operation::AbandonPreparation) {
                    let cleanup = Journal {
                        schema_version: STATE_SCHEMA,
                        operation: Operation::AbandonPreparation,
                        name: journal.name.clone(),
                        generation: journal.generation.clone(),
                        previous_generation: None,
                        selected_shims: None,
                        purge: false,
                        hook: None,
                        reset_migration: None,
                    };
                    owned::replace_json(journal_path, &cleanup, &self.work())?;
                }
                // Cleanup intent remains sufficient if an interrupted delete already removed records.
                if t {
                    owned::remove_tree(&transaction)?;
                }
                if a {
                    owned::remove_tree(&active)?;
                }
            }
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
                    return Err(invalid(journal_path, "install payload is missing"));
                };
                let package = self.read_generation(base, &journal.name)?;
                if package.record.generation != journal.generation {
                    return Err(invalid(base, "installation generation mismatch"));
                }
                self.check_record_dependencies(&package.record)?;
                if t {
                    owned::tree(&transaction)?;
                    owned::ensure_directory(&active)?;
                    owned::ensure_directory(&active.join(GENERATIONS_DIR))?;
                    fs::rename(&transaction, &selected).map_err(|source| {
                        error("publish installation generation", &selected, source)
                    })?;
                }
                checkpoint(Boundary::InstallRenamed)?;
                super::current::publish(&current, &temporary, &selected.join(PAYLOAD_DIR))?;
                checkpoint(Boundary::InstallLinked)?;
                let providers = self
                    .list_locked()?
                    .into_iter()
                    .filter(|installed| installed.record.name != journal.name)
                    .collect::<Vec<_>>();
                super::shims::takeover(
                    &self.shims(),
                    &selected,
                    &package.record.shims,
                    package.record.shim_launcher_sha256.as_deref(),
                    &providers,
                )?;
                checkpoint(Boundary::InstallShimsPublished)?;
                if let Some(target) = &package.record.environment_target {
                    target.apply(&package.record.environment)?;
                }
                super::integrations::publish(&package.record, &selected)?;
                checkpoint(Boundary::InstallEnvironmentApplied)?;
                let persist_dir = self.persist().join(&journal.name);
                super::persist::apply(
                    &selected.join(PAYLOAD_DIR),
                    &persist_dir,
                    &package.record.persistence,
                )?;
                apply_global_persist_permission(&package.record, &persist_dir)?;
                checkpoint(Boundary::InstallPersistenceApplied)?;
            }
            Operation::Reset => {
                if !a || t {
                    return Err(invalid(&active, "reset package layout is incomplete"));
                }
                self.package_layout(&active, Some(&journal.generation))?;
                let mut package = self.read_generation(&selected, &journal.name)?;
                if package.record.generation != journal.generation {
                    return Err(invalid(&selected, "reset generation mismatch"));
                }
                self.check_record_dependencies(&package.record)?;
                let needs_providers = !package.record.shims.is_empty()
                    || journal.reset_migration.as_ref().is_some_and(|migration| {
                        !migration.removed_shims.is_empty() || !migration.new_shims.is_empty()
                    });
                let providers = if needs_providers {
                    self.list_locked()?
                        .into_iter()
                        .filter(|installed| installed.record.name != journal.name)
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                if let Some(migration) = &journal.reset_migration {
                    if !migration.removed_shims.is_empty() {
                        super::shims::remove_provider(
                            &self.shims(),
                            &migration.removed_shims,
                            migration.removed_launcher_sha256.as_deref(),
                            &providers,
                        )?;
                    }
                    if !migration.removed_environment.is_empty()
                        && let Some(target) = &package.record.environment_target
                    {
                        target.remove(&migration.removed_environment)?;
                    }
                    if package.record.shims != migration.new_shims
                        || package.record.shim_launcher_sha256 != migration.new_launcher_sha256
                        || package.record.environment != migration.new_environment
                    {
                        package.record.shims = migration.new_shims.clone();
                        package.record.shim_launcher_sha256 = migration.new_launcher_sha256.clone();
                        package.record.environment = migration.new_environment.clone();
                        validate_record(&package.record, &journal.name, &selected)?;
                        let record_bytes =
                            serde_json::to_vec(&package.record).map_err(|source| {
                                StateError::Json {
                                    path: selected.clone(),
                                    source,
                                }
                            })?;
                        if record_bytes.len() as u64 > RECORD_LIMIT {
                            return Err(invalid(&selected, "installed record too large"));
                        }
                        owned::replace_bytes(
                            &selected.join(RECORD_FILE),
                            &record_bytes,
                            &self.work(),
                        )?;
                    }
                }
                super::current::publish(&current, &temporary, &selected.join(PAYLOAD_DIR))?;
                super::shims::reset_selected(
                    &self.shims(),
                    &selected,
                    &package.record.shims,
                    package.record.shim_launcher_sha256.as_deref(),
                    &providers,
                )?;
                if let Some(target) = &package.record.environment_target {
                    target.apply(&package.record.environment)?;
                }
                super::integrations::publish(&package.record, &selected)?;
                let persist_dir = self.persist().join(&journal.name);
                super::persist::apply(
                    &selected.join(PAYLOAD_DIR),
                    &persist_dir,
                    &package.record.persistence,
                )?;
                apply_global_persist_permission(&package.record, &persist_dir)?;
            }
            Operation::SelectGeneration => {
                if !a || t {
                    return Err(invalid(&active, "selection package layout is incomplete"));
                }
                let previous_generation =
                    journal.previous_generation.as_deref().ok_or_else(|| {
                        invalid(journal_path, "selection journal has no previous generation")
                    })?;
                let previous_path = self.generation_path(&journal.name, previous_generation);
                let previous = self.read_generation(&previous_path, &journal.name)?;
                let package = self.read_generation(&selected, &journal.name)?;
                if previous.record.generation != previous_generation
                    || package.record.generation != journal.generation
                {
                    return Err(invalid(&selected, "selection generation mismatch"));
                }
                super::current::check_transition(
                    &current,
                    &previous_path.join(PAYLOAD_DIR),
                    &selected.join(PAYLOAD_DIR),
                )?;
                self.check_record_dependencies(&package.record)?;
                let providers = self
                    .list_locked()?
                    .into_iter()
                    .filter(|installed| installed.record.name != journal.name)
                    .collect::<Vec<_>>();
                super::integrations::remove(&previous.record)?;
                if let Some(target) = &previous.record.environment_target {
                    target.remove(&previous.record.environment)?;
                }
                super::persist::unlink(
                    &previous_path.join(PAYLOAD_DIR),
                    &self.persist().join(&journal.name),
                    &previous.record.persistence,
                )?;
                super::shims::remove_provider(
                    &self.shims(),
                    &previous.record.shims,
                    previous.record.shim_launcher_sha256.as_deref(),
                    &providers,
                )?;
                super::current::replace(
                    &current,
                    &temporary,
                    &previous_path.join(PAYLOAD_DIR),
                    &selected.join(PAYLOAD_DIR),
                )?;
                checkpoint(Boundary::SelectGenerationCurrentPublished)?;
                let selected_shims = journal.selected_shims.as_ref().ok_or_else(|| {
                    invalid(journal_path, "selection journal has no shim selection")
                })?;
                let shims = package
                    .record
                    .shims
                    .iter()
                    .filter(|shim| selected_shims.contains(&shim.name))
                    .cloned()
                    .collect::<Vec<_>>();
                super::shims::select_provider(
                    &self.shims(),
                    &selected,
                    &shims,
                    package.record.shim_launcher_sha256.as_deref(),
                    &providers,
                )?;
                if let Some(target) = &package.record.environment_target {
                    target.apply(&package.record.environment)?;
                }
                super::integrations::publish(&package.record, &selected)?;
                super::persist::apply(
                    &selected.join(PAYLOAD_DIR),
                    &self.persist().join(&journal.name),
                    &package.record.persistence,
                )?;
            }
            Operation::UninstallScriptsStarted => {
                if !a || t {
                    return Err(invalid(&active, "uninstall preparation ownership mismatch"));
                }
                let package = self.read_generation(&selected, &journal.name)?;
                if package.record.generation != journal.generation {
                    return Err(invalid(&selected, "uninstall generation mismatch"));
                }
            }
            Operation::PostUninstallStarted => {
                if a || t {
                    return Err(invalid(&active, "post-uninstall payload is still present"));
                }
            }
            Operation::Uninstall | Operation::UninstallWithPostHook => {
                if a && t {
                    return Err(invalid(&active, "both active and transaction paths exist"));
                }
                if a {
                    self.package_layout(&active, Some(&journal.generation))?;
                    fs::rename(&active, &transaction)
                        .map_err(|source| error("deactivate package", &active, source))?;
                }
                checkpoint(Boundary::UninstallRenamed)?;
                if metadata(&transaction)?.is_some() {
                    for entry in fs::read_dir(&transaction).map_err(|source| {
                        error("inspect removal transaction", &transaction, source)
                    })? {
                        let entry = entry.map_err(|source| {
                            error("inspect removal transaction", &transaction, source)
                        })?;
                        let file_name = entry.file_name();
                        if file_name != GENERATIONS_DIR
                            && file_name != CURRENT_DIR
                            && file_name
                                != format!("{CURRENT_PREFIX}{}", journal.generation).as_str()
                        {
                            return Err(invalid(
                                &entry.path(),
                                "unrecognized removal transaction entry",
                            ));
                        }
                    }
                    let generation_path =
                        transaction.join(GENERATIONS_DIR).join(&journal.generation);
                    let record_path = generation_path.join(RECORD_FILE);
                    if metadata(&record_path)?.is_some() {
                        let package = self.read_generation(&generation_path, &journal.name)?;
                        if package.record.generation != journal.generation {
                            return Err(invalid(&transaction, "uninstall generation mismatch"));
                        }
                        super::persist::unlink(
                            &generation_path.join(PAYLOAD_DIR),
                            &self.persist().join(&journal.name),
                            &package.record.persistence,
                        )?;
                        if let Some(target) = &package.record.environment_target {
                            target.remove(&package.record.environment)?;
                        }
                        super::integrations::remove(&package.record)?;
                        let providers = if package.record.shims.is_empty() {
                            Vec::new()
                        } else {
                            self.list_locked()?
                                .into_iter()
                                .filter(|installed| installed.record.name != journal.name)
                                .collect::<Vec<_>>()
                        };
                        super::shims::remove_provider(
                            &self.shims(),
                            &package.record.shims,
                            package.record.shim_launcher_sha256.as_deref(),
                            &providers,
                        )?;
                        checkpoint(Boundary::UninstallShimsRemoved)?;
                    }
                    let current = transaction.join(CURRENT_DIR);
                    let temporary =
                        transaction.join(format!("{CURRENT_PREFIX}{}", journal.generation));
                    super::current::unpublish(&current, &temporary, &selected.join(PAYLOAD_DIR))?;
                    checkpoint(Boundary::UninstallUnlinked)?;
                    // A prior removal may have deleted the record before interruption.
                    // The journal still owns this reserved transaction path.
                    owned::remove_package(&transaction, &journal.name)?;
                }
                if journal.purge {
                    let persist = self.persist().join(&journal.name);
                    if metadata(&persist)?.is_some() {
                        owned::remove_tree(&persist)?;
                    }
                }
                checkpoint(Boundary::UninstallPurged)?;
            }
        }
        if matches!(journal.operation, Operation::UninstallWithPostHook) {
            let pending = Journal {
                schema_version: STATE_SCHEMA,
                operation: Operation::PostUninstallStarted,
                name: journal.name.clone(),
                generation: journal.generation.clone(),
                previous_generation: None,
                selected_shims: None,
                purge: false,
                hook: None,
                reset_migration: None,
            };
            return owned::replace_json(journal_path, &pending, &self.work());
        }
        fs::remove_file(journal_path)
            .map_err(|source| error("complete journal", journal_path, source))?;
        Ok(())
    }

    /// Reapply owned integrations and migrate legacy direct PATH entries into the Dokan path var.
    pub fn reset(&self, package: &str) -> Result<InstalledPackage, StateError> {
        let _operation = self.operation_lock()?;
        let package = name(package)?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;

        let active = self.apps().join(&package);
        if metadata(&self.activation_journal(&package))?.is_some()
            || self.has_pending_update(&package)?
        {
            return Err(StateError::RecoveryPending { name: package });
        }
        if metadata(&active)?.is_none() {
            return Err(StateError::NotInstalled { name: package });
        }
        let installed = self.read_package(&active, &package)?;
        self.check_record_dependencies(&installed.record)?;
        let base = self.generation_path(&package, &installed.record.generation);
        let manifest_path = base.join(MANIFEST_FILE);
        let manifest_bytes = owned::bytes(&manifest_path, MANIFEST_LIMIT)?;
        let manifest = LoadedManifest::from_slice(&package, &manifest_bytes)
            .map_err(|_| invalid(&manifest_path, "invalid installed manifest"))?;
        let (retained_shims, removed_shims) = super::shims::split_legacy_env_path_shims(
            &installed.record.shims,
            &manifest,
            installed.record.architecture,
        )?;
        let providers = if installed.record.shims.is_empty() {
            Vec::new()
        } else {
            self.list_locked()?
                .into_iter()
                .filter(|candidate| candidate.record.name != package)
                .collect::<Vec<_>>()
        };
        if !retained_shims.is_empty() {
            super::shims::preflight_reset(
                &self.shims(),
                &retained_shims,
                installed.record.shim_launcher_sha256.as_deref(),
                &providers,
            )?;
        }
        if !removed_shims.is_empty() {
            super::shims::preflight_remove_provider(
                &self.shims(),
                &removed_shims,
                installed.record.shim_launcher_sha256.as_deref(),
                &providers,
            )?;
        }
        let mut migrating = Vec::new();
        let mut next_environment = installed.record.environment.clone();
        if let Some(target) = installed.record.environment_target.as_ref() {
            let desired_var = target.dokan_path_var();
            let mut retained = Vec::new();
            for change in installed.record.environment.iter().cloned() {
                let is_path_var = ["PATH", super::DOKAN_PATH_ENV, super::DOKAN_GLOBAL_PATH_ENV]
                    .iter()
                    .any(|candidate| change.name.eq_ignore_ascii_case(candidate));
                if !change.added.is_empty()
                    && is_path_var
                    && !change.name.eq_ignore_ascii_case(desired_var)
                {
                    migrating.push(change);
                } else {
                    retained.push(change);
                }
            }
            if !migrating.is_empty() {
                let entries: Vec<String> = migrating
                    .iter()
                    .flat_map(|change| change.added.iter().cloned())
                    .collect();
                if let Some(change) = target.prepare_paths(desired_var, entries)? {
                    target.preflight_path_reference(target.dokan_path_reference())?;
                    retained.push(change);
                }
                if !super::environment::valid(&retained) {
                    return Err(invalid(&active, "environment integration limits exceeded"));
                }
                next_environment = retained;
            }
        }
        let reset_migration = if !removed_shims.is_empty() || !migrating.is_empty() {
            let new_shims = if removed_shims.is_empty() {
                installed.record.shims.clone()
            } else {
                retained_shims
            };
            let new_launcher_sha256 = if new_shims.is_empty() {
                None
            } else {
                installed.record.shim_launcher_sha256.clone()
            };
            let mut candidate = installed.record.clone();
            candidate.shims = new_shims.clone();
            candidate.shim_launcher_sha256 = new_launcher_sha256.clone();
            candidate.environment = next_environment.clone();
            validate_record(&candidate, &package, &base)?;
            let record_bytes =
                serde_json::to_vec(&candidate).map_err(|source| StateError::Json {
                    path: base.clone(),
                    source,
                })?;
            if record_bytes.len() as u64 > RECORD_LIMIT {
                return Err(invalid(&base, "installed record too large"));
            }
            Some(ResetMigration {
                removed_launcher_sha256: (!removed_shims.is_empty())
                    .then(|| installed.record.shim_launcher_sha256.clone())
                    .flatten(),
                removed_shims,
                removed_environment: migrating,
                new_shims,
                new_launcher_sha256,
                new_environment: next_environment,
            })
        } else {
            None
        };
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Reset,
            name: package.clone(),
            generation: installed.record.generation,
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration,
        };
        let path = self.activation_journal(&package);
        let journal_bytes = serde_json::to_vec(&journal).map_err(|source| StateError::Json {
            path: path.clone(),
            source,
        })?;
        if journal_bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(&path, "reset migration journal too large"));
        }
        owned::publish_json(&path, &journal, &self.work())?;
        self.settle_at(&journal, &path, |_| Ok(()))?;
        self.read_package(&active, &package)
    }

    /// Select a retained local version and restore its owned integrations without running hooks.
    pub fn select_generation(
        &self,
        package: &str,
        version: &str,
    ) -> Result<InstalledPackage, StateError> {
        self.select_generation_with(package, version, |_| Ok(()))
    }

    /// Expose the durable generation switch at its publication boundaries for recovery tests.
    fn select_generation_with(
        &self,
        package: &str,
        version: &str,
        mut checkpoint: impl FnMut(Boundary) -> Result<(), StateError>,
    ) -> Result<InstalledPackage, StateError> {
        let _operation = self.operation_lock()?;
        let package = name(package)?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;

        let active = self.apps().join(&package);
        if metadata(&self.activation_journal(&package))?.is_some()
            || self.has_pending_update(&package)?
        {
            return Err(StateError::RecoveryPending { name: package });
        }
        if metadata(&active)?.is_none() {
            return Err(StateError::NotInstalled { name: package });
        }
        self.retry_retirement(&package)?;
        let current = self.read_package(&active, &package)?;
        if current.record.version == version {
            return Ok(current);
        }
        let generations = active.join(GENERATIONS_DIR);
        let mut matches = Vec::new();
        for (count, entry) in fs::read_dir(&generations)
            .map_err(|source| error("inspect installed generations", &generations, source))?
            .enumerate()
        {
            if count >= MAX_GENERATIONS {
                return Err(invalid(&generations, "too many retained generations"));
            }
            let entry = entry
                .map_err(|source| error("inspect installed generation", &generations, source))?;
            let generation_name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid(&entry.path(), "invalid generation name"))?;
            if !generation(&generation_name) {
                return Err(invalid(&entry.path(), "unrecognized generation"));
            }
            if generation_name == current.record.generation {
                continue;
            }
            let candidate = self.read_generation(&entry.path(), &package)?;
            if candidate.record.generation != generation_name {
                return Err(invalid(&entry.path(), "generation record mismatch"));
            }
            if candidate.record.version == version {
                matches.push(candidate);
            }
        }
        let target = match matches.as_slice() {
            [target] => target,
            [] => {
                return Err(StateError::VersionNotRetained {
                    name: package,
                    version: version.to_owned(),
                });
            }
            _ => return Err(invalid(&generations, "retained version is ambiguous")),
        };
        self.check_record_dependencies(&target.record)?;
        super::integrations::verify_owned(&current.record)?;
        super::persist::links(
            &current.payload,
            &self.persist().join(&package),
            &current.record.persistence,
        )?;
        let providers = self
            .list_locked()?
            .into_iter()
            .filter(|installed| installed.record.name != package)
            .collect::<Vec<_>>();
        let mut old_selected = BTreeSet::new();
        for shim in &current.record.shims {
            if super::shims::published_matches(
                &self.shims(),
                shim,
                current.record.shim_launcher_sha256.as_deref(),
            )? {
                old_selected.insert(shim.name.clone());
            }
        }
        let selected_shims = super::shims::preflight_update_selection(
            &self.shims(),
            &current.record.shims,
            &old_selected,
            &target.record.shims,
            target.record.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::SelectGeneration,
            name: package.clone(),
            generation: target.record.generation.clone(),
            previous_generation: Some(current.record.generation),
            selected_shims: Some(selected_shims),
            purge: false,
            hook: None,
            reset_migration: None,
        };
        let path = self.activation_journal(&package);
        owned::publish_json(&path, &journal, &self.work())?;
        self.settle_at(&journal, &path, &mut checkpoint)?;
        self.read_package(&active, &package)
    }

    pub fn find(&self, package: &str) -> Result<Option<InstalledPackage>, StateError> {
        let _operation = self.operation_lock()?;
        let package = name(package)?;
        self.check_layout()?;
        let _guard = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;
        if metadata(&self.activation_journal(&package))?.is_some()
            || self.has_pending_update(&package)?
        {
            return Err(StateError::RecoveryPending { name: package });
        }
        let path = self.apps().join(&package);
        if metadata(&path)?.is_none() {
            return Ok(None);
        }
        self.read_package(&path, &package).map(Some)
    }

    /// Select an installed package as the active provider for one command alias.
    pub fn set_shim_provider(&self, alias: &str, provider: &str) -> Result<(), StateError> {
        let _operation = self.operation_lock()?;
        let alias = name(alias)?;
        let provider = name(provider)?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;

        let packages = self.list_locked()?;
        let selected = packages
            .iter()
            .find(|package| package.record.name == provider)
            .ok_or_else(|| StateError::NotInstalled {
                name: provider.clone(),
            })?;
        if !selected.record.shims.iter().any(|shim| shim.name == alias) {
            return Err(invalid(
                &selected.prefix,
                "package does not provide the requested command",
            ));
        }

        let journal = ShimSwitchJournal {
            schema_version: STATE_SCHEMA,
            alias,
            provider,
        };
        owned::publish_json(&self.shim_switch_journal(), &journal, &self.work())?;
        self.recover_shim_switch_locked()?;
        Ok(())
    }

    /// Return the package whose recorded command fingerprints are currently published.
    pub fn selected_shim_provider(&self, alias: &str) -> Result<Option<String>, StateError> {
        let _operation = self.operation_lock()?;
        let alias = name(alias)?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;
        self.selected_shim_provider_locked(&alias)
    }

    fn selected_shim_provider_locked(&self, alias: &str) -> Result<Option<String>, StateError> {
        let mut selected = None;
        for package in self.list_locked()? {
            let Some(shim) = package.record.shims.iter().find(|shim| shim.name == alias) else {
                continue;
            };
            if super::shims::published_matches(
                &self.shims(),
                shim,
                package.record.shim_launcher_sha256.as_deref(),
            )? && selected.replace(package.record.name).is_some()
            {
                return Err(invalid(
                    &self.shims().join(format!("{alias}.shim")),
                    "multiple installed packages own the active command",
                ));
            }
        }
        Ok(selected)
    }

    /// Complete an explicit provider switch from its durable intent.
    fn recover_shim_switch_locked(&self) -> Result<bool, StateError> {
        let path = self.shim_switch_journal();
        if metadata(&path)?.is_none() {
            return Ok(false);
        }
        let journal: ShimSwitchJournal = owned::json(&path, RECORD_LIMIT)?;
        if journal.schema_version != STATE_SCHEMA
            || name(&journal.alias)? != journal.alias
            || name(&journal.provider)? != journal.provider
        {
            return Err(invalid(&path, "invalid/unsupported shim switch journal"));
        }
        let packages = self.list_locked()?;
        let target = packages
            .iter()
            .find(|package| package.record.name == journal.provider)
            .ok_or_else(|| StateError::NotInstalled {
                name: journal.provider.clone(),
            })?;
        let target_shim = target
            .record
            .shims
            .iter()
            .find(|shim| shim.name == journal.alias)
            .ok_or_else(|| invalid(&path, "selected package no longer provides the command"))?;

        let mut owners = Vec::new();
        for package in &packages {
            if let Some(shim) = package
                .record
                .shims
                .iter()
                .find(|shim| shim.name == journal.alias)
                && super::shims::partial_published_matches(
                    &self.shims(),
                    shim,
                    package.record.shim_launcher_sha256.as_deref(),
                )?
            {
                owners.push((package, shim));
            }
        }
        if owners.len() > 1 {
            return Err(invalid(
                &path,
                "multiple installed packages own the active command",
            ));
        }
        if let Some((owner, shim)) = owners.first()
            && owner.record.name != target.record.name
        {
            super::shims::remove(
                &self.shims(),
                std::slice::from_ref(shim),
                owner.record.shim_launcher_sha256.as_deref(),
            )?;
        }
        super::shims::publish(
            &self.shims(),
            &self.generation_path(&target.record.name, &target.record.generation),
            std::slice::from_ref(target_shim),
            target.record.shim_launcher_sha256.as_deref(),
        )?;
        fs::remove_file(&path).map_err(|source| error("complete shim switch", &path, source))?;
        Ok(true)
    }

    /// Change the active generation's update hold without changing its identity or timestamp.
    pub fn set_held(&self, package: &str, held: bool) -> Result<bool, StateError> {
        let _operation = self.operation_lock()?;
        let package = name(package)?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;

        let base = self.apps().join(&package);
        if metadata(&self.activation_journal(&package))?.is_some()
            || self.has_pending_update(&package)?
        {
            return Err(StateError::RecoveryPending { name: package });
        }
        if metadata(&base)?.is_none() {
            return Err(StateError::NotInstalled { name: package });
        }

        let mut installed = self.read_package(&base, &package)?;
        if installed.record.held == held {
            return Ok(false);
        }
        installed.record.held = held;
        let path = self
            .generation_path(&package, &installed.record.generation)
            .join(RECORD_FILE);
        let bytes = serde_json::to_vec(&installed.record).map_err(|source| StateError::Json {
            path: path.clone(),
            source,
        })?;
        if bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(&path, "installed record too large"));
        }
        owned::replace_bytes(&path, &bytes, &self.work())?;
        Ok(true)
    }

    pub fn list(&self) -> Result<Vec<InstalledPackage>, StateError> {
        let _operation = self.operation_lock()?;
        self.check_layout()?;
        let _guard = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;
        self.list_locked()
    }

    /// Inspect bounded installed records while the caller owns both store leases.
    pub(super) fn list_locked(&self) -> Result<Vec<InstalledPackage>, StateError> {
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
            if metadata(&self.activation_journal(&component))?.is_some()
                || self.has_pending_update(&component)?
            {
                tracing::warn!(package = %component, "Skipping package with pending recovery");
                continue;
            }
            packages.push(self.read_package(&entry.path(), &component)?);
        }
        packages.sort_by(|a, b| a.record.name.cmp(&b.record.name));
        Ok(packages)
    }

    /// Recheck shim takeover against installed providers while preserving foreign-file conflicts.
    fn preflight_install_shims(
        &self,
        package: &str,
        records: &[super::InstalledShim],
    ) -> Result<(), StateError> {
        let providers = self
            .list_locked()?
            .into_iter()
            .filter(|installed| installed.record.name != package)
            .collect::<Vec<_>>();
        super::shims::preflight_install(
            &self.shims(),
            &records
                .iter()
                .map(|shim| shim.name.clone())
                .collect::<Vec<_>>(),
            &providers,
        )
    }

    /// Refuse removal before scripts or native changes when another record needs this name.
    fn check_dependents(
        &self,
        package: &str,
        inventory: &[InstalledPackage],
    ) -> Result<(), StateError> {
        let mut dependents: BTreeSet<_> = inventory
            .iter()
            .filter(|p| {
                p.record.name != package
                    && p.record.dependencies.iter().any(|id| id.name() == package)
            })
            .map(|p| p.record.name.clone())
            .collect();
        for record in self.pending_update_records()? {
            if record.name != package
                && record
                    .dependencies
                    .iter()
                    .any(|dependency| dependency.name() == package)
            {
                dependents.insert(record.name);
            }
        }
        if !dependents.is_empty() {
            return Err(StateError::RequiredBy {
                name: package.to_owned(),
                dependents: dependents.into_iter().collect(),
            });
        }
        Ok(())
    }

    /// Revalidate admission snapshots under the operation lease before dependent execution.
    pub(super) fn check_dependencies(
        &self,
        dependencies: &[DependencySnapshot],
        architecture: Architecture,
    ) -> Result<(), StateError> {
        for dependency in dependencies {
            let path = self.apps().join(dependency.id.name());
            if metadata(&path)?.is_none() {
                return Err(StateError::DependencyChanged {
                    name: dependency.id.to_string(),
                });
            }
            let package = self.read_package(&path, dependency.id.name())?;
            let record = &package.record;
            if record.generation != dependency.generation
                || record.architecture != architecture
                || record.source_manifest != dependency.source
                || record
                    .bucket
                    .as_deref()
                    .is_some_and(|b| b != dependency.id.bucket())
            {
                return Err(StateError::DependencyChanged {
                    name: dependency.id.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Recovery validates recorded prerequisites without consulting a live source repository.
    pub(super) fn check_record_dependencies(
        &self,
        record: &InstalledRecord,
    ) -> Result<(), StateError> {
        for id in &record.dependencies {
            let path = self.apps().join(id.name());
            if metadata(&path)?.is_none() {
                return Err(StateError::DependencyChanged {
                    name: id.to_string(),
                });
            }
            let package = self.read_package(&path, id.name())?;
            if package.record.architecture != record.architecture
                || package
                    .record
                    .bucket
                    .as_deref()
                    .is_some_and(|b| b != id.bucket())
            {
                return Err(StateError::DependencyChanged {
                    name: id.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Attach source and dependency metadata to a private preparation before intent is published.
    pub(super) fn contextualize(
        &self,
        prepared: &mut Prepared,
        context: InstallContext<'_>,
    ) -> Result<(), StateError> {
        prepared.record.scope = context.scope;
        prepared.record.persist_permission =
            context.scope == super::InstallScope::Global && !prepared.record.persistence.is_empty();
        prepared.record.bucket = context.bucket.map(str::to_owned);
        if let Some(bucket_name) = context.bucket {
            let bucket_root = context.bucket_root.unwrap_or_else(|| self.path());
            if let Some((identity, assets)) = super::bucket_assets::snapshot_for_generation(
                bucket_root,
                bucket_name,
                &prepared.record.name,
                prepared.directory.path(),
                context.revision,
            )? {
                prepared.record.source_identity = Some(identity);
                prepared.record.retained_bucket_assets = Some(assets);
            }
        }
        prepared.record.independent = context.independent;
        prepared.record.dependencies = context.dependencies.iter().map(|d| d.id.clone()).collect();
        prepared.dependencies = context.dependencies.to_vec();
        let path = prepared.directory.path().join(RECORD_FILE);
        validate_record(&prepared.record, &prepared.record.name, &path)?;
        let bytes = serde_json::to_vec(&prepared.record).map_err(|source| StateError::Json {
            path: path.clone(),
            source,
        })?;
        if bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(&path, "installed record too large"));
        }
        owned::replace_bytes(&path, &bytes, &self.work())
    }

    /// Prepare immutable generation metadata and native commands outside the writer lock.
    pub(super) fn prepare_inner<'a>(
        &self,
        stage: StagedPackage,
        manifest: &LoadedManifest,
        source: PathBuf,
        architecture: Architecture,
        launcher: impl Into<super::shims::Inputs<'a>>,
        defer: bool,
    ) -> Result<Prepared, StateError> {
        let launcher = launcher.into();
        self.check_layout()?;
        let package = name(manifest.name())?;
        let directory = super::work::Workspace::create(self, true)?;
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
            scope: super::InstallScope::User,
            name: package,
            version: manifest.manifest().version.clone(),
            architecture,
            source_manifest: source,
            bucket: None,
            dependencies: Vec::new(),
            independent: false,
            held: false,
            generation,
            manifest_sha256: owned::digest(&captured),
            unverified_artifacts,
            shims: Vec::new(),
            shim_launcher_sha256: None,
            persistence: Vec::new(),
            persist_permission: false,
            environment_target: None,
            environment: Vec::new(),
            integration_targets: super::IntegrationTargets::default(),
            shortcuts: Vec::new(),
            module: None,
            source_identity: None,
            retained_bucket_assets: None,
            extensions: BTreeMap::new(),
            updated_at: None,
        };
        let mut record = record;
        let original = self
            .generation_path(&record.name, &record.generation)
            .join(PAYLOAD_DIR);
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        if !defer {
            (record.shims, record.shim_launcher_sha256) = super::shims::prepare(
                directory.path(),
                payload.path(),
                &current,
                &original,
                manifest,
                &record,
                launcher,
            )?;
        }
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
        // Payload files and metadata are validated outside the activation lock.
        owned::tree(directory.path())?;
        Ok(Prepared {
            directory,
            record,
            dependencies: Vec::new(),
        })
    }
    /// Prepare native portable metadata without a script phase.
    pub(super) fn prepare<'a>(
        &self,
        stage: StagedPackage,
        manifest: &LoadedManifest,
        source: PathBuf,
        architecture: Architecture,
        launcher: impl Into<super::shims::Inputs<'a>>,
    ) -> Result<Prepared, StateError> {
        let launcher = launcher.into();
        self.prepare_inner(stage, manifest, source, architecture, launcher, false)
    }
    /// Keep payload paths stable during scripts and commit native effects only after teardown.
    #[cfg(test)]
    pub(super) fn begin_lifecycle(
        &self,
        stage: StagedPackage,
        manifest: &LoadedManifest,
        source: PathBuf,
        architecture: Architecture,
    ) -> Result<(File, InstalledRecord, PathBuf), StateError> {
        self.begin_lifecycle_context(
            stage,
            manifest,
            source,
            architecture,
            InstallContext::default(),
        )
    }

    /// Bind dependency ownership before any script or current-link publication.
    pub(super) fn begin_lifecycle_context(
        &self,
        stage: StagedPackage,
        manifest: &LoadedManifest,
        source: PathBuf,
        architecture: Architecture,
        context: InstallContext<'_>,
    ) -> Result<(File, InstalledRecord, PathBuf), StateError> {
        let operation = self.operation_lock()?;
        owned::ensure_directory(&self.persist())?;
        let mut prepared = self.prepare_inner(stage, manifest, source, architecture, None, true)?;
        self.contextualize(&mut prepared, context)?;
        let _writer = self.lock()?;
        self.recover_locked()?;
        self.check_dependencies(&prepared.dependencies, architecture)?;
        let record = prepared.record;
        let active = self.apps().join(&record.name);
        if metadata(&active)?.is_some() {
            return Err(StateError::AlreadyInstalled { name: record.name });
        }
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::PreInstallStarted,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        let transaction = prepared.directory.keep();
        owned::publish_json(
            &self.activation_journal(&record.name),
            &journal,
            &self.work(),
        )?;
        owned::ensure_directory(&active)?;
        owned::ensure_directory(&active.join(GENERATIONS_DIR))?;
        let selected = self.generation_path(&record.name, &record.generation);
        fs::rename(transaction, &selected)
            .map_err(|e| error("reserve stable generation", &selected, e))?;
        Ok((operation, record, selected))
    }
    /// Record execution boundaries without replaying arbitrary script or installer effects on recovery.
    #[cfg(windows)]
    pub(super) fn lifecycle_hook(
        &self,
        record: &InstalledRecord,
        phase: crate::HookPhase,
        running: bool,
    ) -> Result<(), StateError> {
        let _writer = self.lock()?;
        let path = if matches!(
            phase,
            crate::HookPhase::PreUninstall
                | crate::HookPhase::Uninstaller
                | crate::HookPhase::PostUninstall
        ) {
            self.removal_journal(&record.name)
        } else {
            self.activation_journal(&record.name)
        };
        let mut journal: Journal = owned::json(&path, RECORD_LIMIT)?;
        if journal.name != record.name || journal.generation != record.generation {
            return Err(invalid(
                &path,
                "hook journal identity differs from active generation",
            ));
        }
        journal.hook = Some((phase, running));
        owned::replace_json(&path, &journal, &self.work())
    }

    /// Stage command ownership after pre-install so environment expressions can use installed commands.
    pub(super) fn lifecycle_commands<'a>(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        manifest: &LoadedManifest,
        launcher: impl Into<super::shims::Inputs<'a>>,
    ) -> Result<(), StateError> {
        let launcher = launcher.into();
        if owned::digest(&owned::bytes(&base.join(MANIFEST_FILE), MANIFEST_LIMIT)?)
            != record.manifest_sha256
        {
            return Err(invalid(
                base,
                "captured manifest changed during pre_install",
            ));
        }
        let payload = base.join(PAYLOAD_DIR);
        owned::tree(&payload)?;
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        (record.shims, record.shim_launcher_sha256) = super::shims::prepare(
            base, &payload, &current, &payload, manifest, record, launcher,
        )?;
        self.preflight_install_shims(&record.name, &record.shims)?;
        let bytes = serde_json::to_vec(record).map_err(|source| StateError::Json {
            path: base.to_owned(),
            source,
        })?;
        if bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(base, "installed record too large"));
        }
        owned::replace_bytes(&base.join(RECORD_FILE), &bytes, &self.work())
    }
    /// Expose the current path for Scoop environment expansion after the pre-install phase.
    pub(super) fn environment_scope(
        &self,
        record: &InstalledRecord,
    ) -> Result<PathBuf, StateError> {
        let _writer = self.lock()?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::PreInstallCompleted,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        owned::replace_json(
            &self.activation_journal(&record.name),
            &journal,
            &self.work(),
        )?;
        let active = self.apps().join(&record.name);
        let current = active.join(CURRENT_DIR);
        super::current::publish(
            &current,
            &active.join(format!("{CURRENT_PREFIX}{}", record.generation)),
            &self
                .generation_path(&record.name, &record.generation)
                .join(PAYLOAD_DIR),
        )?;
        super::shims::publish_unoccupied(
            &self.shims(),
            &self.generation_path(&record.name, &record.generation),
            &record.shims,
            record.shim_launcher_sha256.as_deref(),
        )?;
        Ok(current)
    }
    /// Record reversible native integration ownership before exposing it to post-install hooks.
    pub(super) fn prepare_integrations<'a>(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        manifest: &LoadedManifest,
        launcher: impl Into<super::shims::Inputs<'a>>,
        environment: Option<super::EnvironmentTarget>,
        values: BTreeMap<String, String>,
    ) -> Result<(), StateError> {
        let launcher = launcher.into();
        let payload = base.join(PAYLOAD_DIR);
        owned::tree(&payload)?;
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        let persist = self.persist().join(&record.name);
        if manifest.manifest().persist.is_some() {
            owned::ensure_directory(&persist)?;
        }
        record.persistence = super::persist::prepare(manifest, &payload, &persist)?;
        let path_var = environment
            .as_ref()
            .map(super::EnvironmentTarget::dokan_path_var)
            .unwrap_or(match record.scope {
                super::InstallScope::User => super::DOKAN_PATH_ENV,
                super::InstallScope::Global => super::DOKAN_GLOBAL_PATH_ENV,
            });
        let path_values =
            super::integrations::prepare(record, base, manifest, &current, &persist, path_var)?;
        if (!values.is_empty() || path_values.values().any(|v| !v.is_empty()))
            && environment.is_none()
        {
            return Err(invalid(
                Path::new("env_set"),
                "environment target was not supplied",
            ));
        }
        if let Some(target) = environment
            && (!values.is_empty() || path_values.values().any(|v| !v.is_empty()))
        {
            let mut changes = target.prepare(values)?;
            for (name, paths) in path_values {
                if changes.iter().any(|c| c.name.eq_ignore_ascii_case(&name)) && !paths.is_empty() {
                    return Err(invalid(
                        Path::new(&name),
                        "env_set conflicts with a path-list integration",
                    ));
                }
                if let Some(change) = target.prepare_paths(&name, paths)? {
                    changes.push(change);
                }
            }
            if !super::environment::valid(&changes) {
                return Err(invalid(base, "environment integration limits exceeded"));
            }
            check_environment_owners(self, record, &target, &changes)?;
            record.environment = changes;
            record.environment_target = Some(target);
        }
        if record.shims.is_empty() {
            (record.shims, record.shim_launcher_sha256) = super::shims::prepare(
                base, &payload, &current, &payload, manifest, record, launcher,
            )?;
            self.preflight_install_shims(&record.name, &record.shims)?;
        }
        let bytes = serde_json::to_vec(manifest.document()).map_err(|source| StateError::Json {
            path: base.to_owned(),
            source,
        })?;
        if bytes.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid(base, "installed manifest too large"));
        }
        owned::replace_bytes(&base.join(MANIFEST_FILE), &bytes, &self.work())?;
        record.manifest_sha256 = owned::digest(&bytes);
        let record_bytes = serde_json::to_vec(&record).map_err(|source| StateError::Json {
            path: base.to_owned(),
            source,
        })?;
        if record_bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(base, "installed record too large"));
        }
        owned::replace_bytes(&base.join(RECORD_FILE), &record_bytes, &self.work())?;
        Ok(())
    }

    /// Persist disjoint late values in a pending candidate before making them visible.
    ///
    /// The caller must retain the install/update journal until commit or rollback. Recovery
    /// trusts the candidate record as the complete undo set and never replays hook code.
    pub(super) fn add_late_environment_values(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        requested_target: Option<&super::EnvironmentTarget>,
        values: BTreeMap<String, String>,
    ) -> Result<(), StateError> {
        if values.is_empty() {
            return Ok(());
        }
        let _writer = self.lock()?;
        let target = requested_target.ok_or_else(|| {
            invalid(
                Path::new("env_set"),
                "an explicit user environment target is required",
            )
        })?;
        if record
            .environment_target
            .as_ref()
            .is_some_and(|recorded| !recorded.same_key(target))
        {
            return Err(invalid(
                Path::new("env_set"),
                "environment target differs from candidate ownership",
            ));
        }
        let target = target.clone();
        if base != self.generation_path(&record.name, &record.generation) {
            return Err(invalid(base, "candidate generation path mismatch"));
        }
        let path = base.join(RECORD_FILE);
        let persisted: InstalledRecord = owned::json(&path, RECORD_LIMIT)?;
        validate_record(&persisted, &record.name, &path)?;
        if persisted != *record {
            return Err(invalid(&path, "candidate record changed before extension"));
        }

        if values.values().any(String::is_empty) {
            return Err(invalid(
                Path::new("env_set"),
                "late environment values must not be empty",
            ));
        }
        let mut additional = target.prepare(values)?;
        for change in &additional {
            if change.name.eq_ignore_ascii_case("PATH")
                || change.name.eq_ignore_ascii_case("PATHEXT")
                || change.name.eq_ignore_ascii_case("PSModulePath")
                || change.name.eq_ignore_ascii_case(super::DOKAN_PATH_ENV)
                || change
                    .name
                    .eq_ignore_ascii_case(super::DOKAN_GLOBAL_PATH_ENV)
                || record
                    .environment
                    .iter()
                    .any(|owned| owned.name.eq_ignore_ascii_case(&change.name))
            {
                return Err(invalid(
                    Path::new(&change.name),
                    "late environment value conflicts with existing ownership",
                ));
            }
        }
        check_environment_owners(self, record, &target, &additional)?;
        if record.environment.len() + additional.len() > 64 {
            return Err(invalid(
                Path::new("env_set"),
                "too many environment variables",
            ));
        }

        record.environment_target = Some(target.clone());
        let added_count = additional.len();
        record.environment.append(&mut additional);
        if !super::environment::valid(&record.environment) {
            record
                .environment
                .truncate(record.environment.len() - added_count);
            record.environment_target = persisted.environment_target;
            return Err(invalid(base, "environment integration limits exceeded"));
        }
        super::update::write_record(self, base, record)?;
        target.apply(&record.environment[record.environment.len() - added_count..])?;
        Ok(())
    }

    /// Persist shortcut ownership in the candidate before publishing any requested shell links.
    #[cfg(windows)]
    pub(super) fn add_late_shortcuts(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        requests: Vec<crate::powershell::QueuedShortcut>,
    ) -> Result<(), StateError> {
        if requests.is_empty() {
            return Ok(());
        }
        let _writer = self.lock()?;
        if base != self.generation_path(&record.name, &record.generation) {
            return Err(invalid(base, "candidate generation path mismatch"));
        }
        let path = base.join(RECORD_FILE);
        let persisted: InstalledRecord = owned::json(&path, RECORD_LIMIT)?;
        validate_record(&persisted, &record.name, &path)?;
        if persisted != *record {
            return Err(invalid(&path, "candidate record changed before extension"));
        }
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        let persist = self.persist().join(&record.name);
        super::integrations::prepare_late_shortcuts(record, base, &current, &persist, requests)?;
        super::update::write_record(self, base, record)?;
        super::integrations::publish(record, base)
    }

    /// Persist late shim ownership before publishing newly staged aliases.
    #[cfg(windows)]
    pub(super) fn add_late_shims(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        requests: Vec<super::shims::LateShimRequest>,
        inputs: super::shims::Inputs<'_>,
    ) -> Result<(), StateError> {
        if requests.is_empty() {
            return Ok(());
        }
        let first_added = self.prepare_late_shims(record, base, requests, inputs)?;
        let _writer = self.lock()?;
        super::shims::publish(
            &self.shims(),
            base,
            &record.shims[first_added..],
            record.shim_launcher_sha256.as_deref(),
        )
    }

    /// Persist late shim staging and candidate ownership without publishing aliases.
    pub(super) fn prepare_late_shims(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        requests: Vec<super::shims::LateShimRequest>,
        inputs: super::shims::Inputs<'_>,
    ) -> Result<usize, StateError> {
        if requests.is_empty() {
            return Ok(record.shims.len());
        }
        let _writer = self.lock()?;
        if base != self.generation_path(&record.name, &record.generation) {
            return Err(invalid(base, "candidate generation path mismatch"));
        }
        let path = base.join(RECORD_FILE);
        let persisted: InstalledRecord = owned::json(&path, RECORD_LIMIT)?;
        validate_record(&persisted, &record.name, &path)?;
        if persisted != *record {
            return Err(invalid(&path, "candidate record changed before extension"));
        }

        let payload = base.join(PAYLOAD_DIR);
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        let persist = self.persist().join(&record.name);
        super::shims::prepare_late(
            base,
            super::shims::LateShimDirs {
                payload: &payload,
                current: &current,
                persist: &persist,
            },
            inputs,
            record,
            requests,
            &self.shims(),
        )?;
        let first_added = persisted.shims.len();
        super::update::write_record(self, base, record)?;
        Ok(first_added)
    }

    pub(super) fn integrate_lifecycle<'a>(
        &self,
        record: &mut InstalledRecord,
        base: &Path,
        manifest: &LoadedManifest,
        launcher: impl Into<super::shims::Inputs<'a>>,
        environment: Option<super::EnvironmentTarget>,
        values: BTreeMap<String, String>,
    ) -> Result<(), StateError> {
        let launcher = launcher.into();
        self.prepare_integrations(record, base, manifest, launcher, environment, values)?;
        let payload = base.join(PAYLOAD_DIR);
        let current = self.apps().join(&record.name).join(CURRENT_DIR);
        let persist = self.persist().join(&record.name);
        let _writer = self.lock()?;
        let providers = if record.shims.is_empty() {
            Vec::new()
        } else {
            self.list_locked()?
                .into_iter()
                .filter(|package| package.record.name != record.name)
                .collect::<Vec<_>>()
        };
        super::shims::preflight_takeover(
            &self.shims(),
            &record.shims,
            record.shim_launcher_sha256.as_deref(),
            &providers,
        )?;
        owned::replace_json(
            &self.activation_journal(&record.name),
            &Journal {
                schema_version: STATE_SCHEMA,
                operation: Operation::PreInstallCompleted,
                name: record.name.clone(),
                generation: record.generation.clone(),
                previous_generation: None,
                selected_shims: None,
                purge: false,
                hook: None,
                reset_migration: None,
            },
            &self.work(),
        )?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::InstallIntegrationsStarted,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        owned::replace_json(
            &self.activation_journal(&record.name),
            &journal,
            &self.work(),
        )?;
        super::current::publish(
            &current,
            &self
                .apps()
                .join(&record.name)
                .join(format!("{CURRENT_PREFIX}{}", record.generation)),
            &payload,
        )?;
        super::shims::publish_unoccupied(
            &self.shims(),
            base,
            &record.shims,
            record.shim_launcher_sha256.as_deref(),
        )?;
        if let Some(target) = &record.environment_target {
            target.apply(&record.environment)?;
        }
        super::integrations::publish(record, base)?;
        super::persist::apply(&payload, &persist, &record.persistence)?;
        apply_global_persist_permission(record, &persist)?;
        record.persist_permission =
            record.scope == super::InstallScope::Global && !record.persistence.is_empty();
        Ok(())
    }
    /// Save final validated hook metadata and commit native intent after successful script teardown.
    pub(super) fn finish_lifecycle(
        &self,
        mut record: InstalledRecord,
        base: &Path,
        manifest: &LoadedManifest,
    ) -> Result<InstalledPackage, StateError> {
        let links = super::persist::links(
            &base.join(PAYLOAD_DIR),
            &self.persist().join(&record.name),
            &record.persistence,
        )?;
        owned::tree_with_links(base, &links)?;
        let bytes = serde_json::to_vec(manifest.document()).map_err(|source| StateError::Json {
            path: base.to_owned(),
            source,
        })?;
        if bytes.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid(base, "installed manifest too large"));
        }
        record.manifest_sha256 = owned::digest(&bytes);
        // Persist the completion time before intent so recovery never substitutes its own clock.
        record.updated_at = Some(crate::Timestamp::now());
        let record_bytes = serde_json::to_vec(&record).map_err(|source| StateError::Json {
            path: base.to_owned(),
            source,
        })?;
        if record_bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(base, "installed record too large"));
        }
        owned::replace_bytes(&base.join(MANIFEST_FILE), &bytes, &self.work())?;
        owned::replace_bytes(&base.join(RECORD_FILE), &record_bytes, &self.work())?;
        let _writer = self.lock()?;
        if !record.shims.is_empty() {
            let providers = self
                .list_locked()?
                .into_iter()
                .filter(|package| package.record.name != record.name)
                .collect::<Vec<_>>();
            super::shims::preflight_takeover(
                &self.shims(),
                &record.shims,
                record.shim_launcher_sha256.as_deref(),
                &providers,
            )?;
        }
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Install,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        let path = self.activation_journal(&record.name);
        owned::replace_json(&path, &journal, &self.work())?;
        self.settle_at(&journal, &path, |_| Ok(()))?;
        let package = self.read_package(&self.apps().join(&record.name), &record.name)?;
        tracing::info!(package = %record.name, "Package activated");
        Ok(package)
    }
    /// Commit integrations for recipes without a post-install script session.
    pub(super) fn commit_lifecycle<'a>(
        &self,
        mut record: InstalledRecord,
        base: &Path,
        manifest: &LoadedManifest,
        launcher: impl Into<super::shims::Inputs<'a>>,
        environment: Option<super::EnvironmentTarget>,
        values: BTreeMap<String, String>,
    ) -> Result<InstalledPackage, StateError> {
        let launcher = launcher.into();
        self.integrate_lifecycle(&mut record, base, manifest, launcher, environment, values)?;
        self.finish_lifecycle(record, base, manifest)
    }
    /// Clean up an interrupted preparation while retaining any started native commit intent.
    pub(super) fn abandon_lifecycle(&self, package: &str) -> Result<(), StateError> {
        let _writer = self.lock()?;
        let path = self.activation_journal(package);
        let journal: Journal = owned::json(&path, RECORD_LIMIT)?;
        if matches!(
            journal.operation,
            Operation::PreInstallStarted
                | Operation::PreInstallCompleted
                | Operation::InstallIntegrationsStarted
        ) {
            self.settle_at(&journal, &path, |_| Ok(()))?;
        }
        Ok(())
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
        let _operation = self.operation_lock()?;
        self.check_layout()?;
        let _guard = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;
        self.check_dependencies(&prepared.dependencies, prepared.record.architecture)?;
        if prepared.directory.path().parent() != Some(self.transactions().as_path()) {
            return Err(invalid(
                prepared.directory.path(),
                "prepared transaction belongs to another root",
            ));
        }
        let mut record = prepared.record;
        let target = self.apps().join(&record.name);
        if metadata(&self.activation_journal(&record.name))?.is_some() {
            return Err(StateError::RecoveryPending { name: record.name });
        }
        if metadata(&target)?.is_some() {
            return Err(StateError::AlreadyInstalled { name: record.name });
        }
        self.preflight_install_shims(&record.name, &record.shims)?;
        // Preparation may precede activation by a long time. Stamp only after preflight succeeds.
        record.updated_at = Some(crate::Timestamp::now());
        let path = prepared.directory.path().join(RECORD_FILE);
        let bytes = serde_json::to_vec(&record).map_err(|source| StateError::Json {
            path: path.clone(),
            source,
        })?;
        if bytes.len() as u64 > RECORD_LIMIT {
            return Err(invalid(&path, "installed record too large"));
        }
        owned::replace_bytes(&path, &bytes, &self.work())?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Install,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        // Retain prepared data before publishing intent, so an error/unwind after
        // publication cannot delete a payload that recovery needs.
        let _retained = prepared.directory.keep();
        let journal_path = self.activation_journal(&record.name);
        owned::publish_json(&journal_path, &journal, &self.work())?;
        checkpoint(Boundary::InstallIntent)?;
        self.settle_at(&journal, &journal_path, checkpoint)?;
        let installed = self.read_package(&target, &record.name)?;
        tracing::info!(package = %record.name, "Package activated");
        Ok(installed)
    }
    /// Load the retained installed recipe without consulting a changed or removed bucket.
    pub(super) fn installed_manifest(
        &self,
        package: &InstalledPackage,
    ) -> Result<LoadedManifest, StateError> {
        let path = package
            .payload
            .parent()
            .ok_or_else(|| invalid(&package.payload, "generation has no parent"))?
            .join(MANIFEST_FILE);
        LoadedManifest::from_slice(&package.record.name, &owned::bytes(&path, MANIFEST_LIMIT)?)
            .map_err(|source| StateError::Manifest {
                path,
                source: Box::new(source),
            })
    }
    /// Capture verified removal input while retaining the ordinary single-operation lease.
    pub(super) fn begin_uninstall(
        &self,
        package: &str,
        scope: super::InstallScope,
    ) -> Result<(File, InstalledPackage, LoadedManifest), StateError> {
        let operation = self.operation_lock()?;
        self.check_layout()?;
        let _writer = self.lock()?;
        self.recover_locked()?;
        let (installed, manifest) = self.begin_uninstall_admitted(package, Some(scope), None)?;
        Ok((operation, installed, manifest))
    }

    /// Recover and inventory installed dependencies once under the batch operation lease.
    pub(super) fn begin_uninstall_batch(&self) -> Result<RemovalBatch, StateError> {
        let operation = self.operation_lock()?;
        self.check_layout()?;
        let _writer = self.lock()?;
        owned::recover_metadata(&self.work())?;
        let mut pending_removals = BTreeSet::new();
        if metadata(&self.journal())?.is_some() {
            let journal: Journal = owned::json(&self.journal(), RECORD_LIMIT)?;
            if Self::is_removal(&journal.operation) {
                pending_removals.insert(journal.name);
            }
        }
        for entry in fs::read_dir(self.removals())
            .map_err(|source| error("list removal journals", &self.removals(), source))?
        {
            let entry =
                entry.map_err(|source| error("list removal journals", &self.removals(), source))?;
            let path = entry.path();
            let journal: Journal = owned::json(&path, RECORD_LIMIT)?;
            self.validate_journal(&path, &journal)?;
            if !Self::is_removal(&journal.operation) {
                return Err(invalid(&path, "non-removal operation in removal journal"));
            }
            pending_removals.insert(journal.name);
        }
        self.recover_locked()?;
        let mut recovered_removals = BTreeSet::new();
        for package in pending_removals {
            if metadata(&self.removal_journal(&package))?.is_none()
                && metadata(&self.apps().join(&package))?.is_none()
            {
                recovered_removals.insert(package);
            }
        }
        let packages = self.list_locked()?;
        let generations = packages
            .iter()
            .map(|package| {
                (
                    package.record.name.clone(),
                    package.record.generation.clone(),
                )
            })
            .collect();
        let mut batch = RemovalBatch {
            _operation: operation,
            packages: BTreeMap::new(),
            dependents: BTreeMap::new(),
            generations,
            recovered_removals,
            pending_updates: BTreeSet::new(),
        };
        batch.replace(packages);
        for record in self.pending_update_records()? {
            batch.protect_pending_update(&record);
        }
        Ok(batch)
    }

    /// Refresh dependency metadata after hooks or an uncertain removal outcome.
    pub(super) fn refresh_uninstall_batch(
        &self,
        batch: &mut RemovalBatch,
    ) -> Result<(), StateError> {
        let _writer = self.lock()?;
        self.recover_locked()?;
        batch.replace(self.list_locked()?);
        batch.pending_updates.clear();
        for record in self.pending_update_records()? {
            batch.protect_pending_update(&record);
        }
        Ok(())
    }

    /// Validate the current target while the batch retains its operation lease.
    pub(super) fn begin_uninstall_in_batch(
        &self,
        package: &str,
        scope: super::InstallScope,
        batch: &RemovalBatch,
    ) -> Result<(InstalledPackage, LoadedManifest), StateError> {
        self.check_layout()?;
        let _writer = self.lock()?;
        self.begin_uninstall_admitted(package, Some(scope), Some(batch))
    }

    /// Share ownership checks and journal preparation without reacquiring the operation lease.
    fn begin_uninstall_admitted(
        &self,
        package: &str,
        expected_scope: Option<super::InstallScope>,
        batch: Option<&RemovalBatch>,
    ) -> Result<(InstalledPackage, LoadedManifest), StateError> {
        let package = name(package)?;
        if self.has_pending_update(&package)? {
            return Err(StateError::RecoveryPending { name: package });
        }
        let active = self.apps().join(&package);
        if metadata(&active)?.is_none() {
            return Err(StateError::NotInstalled { name: package });
        }
        self.retry_retirement(&package)?;
        let installed = self.read_package(&active, &package)?;
        if expected_scope.is_some_and(|scope| installed.record.scope != scope) {
            return Err(StateError::ScopeMismatch { name: package });
        }
        let inventory = if !installed.record.shims.is_empty() || batch.is_none() {
            self.list_locked()?
        } else {
            Vec::new()
        };
        super::shims::verify_provider_removal(
            &self.shims(),
            &installed.record.shims,
            installed.record.shim_launcher_sha256.as_deref(),
            &inventory,
            Some(&package),
        )?;
        if let Some(batch) = batch {
            let expected =
                batch
                    .generations
                    .get(&package)
                    .ok_or_else(|| StateError::NotInstalled {
                        name: package.clone(),
                    })?;
            if installed.record.generation != *expected
                || batch
                    .packages
                    .get(&package)
                    .is_none_or(|previous| previous.record != installed.record)
            {
                return Err(invalid(
                    &active,
                    "installed generation changed during uninstall batch",
                ));
            }
            let dependents = batch
                .dependents
                .get(&package)
                .map(|names| names.iter().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            if !dependents.is_empty() {
                return Err(StateError::RequiredBy {
                    name: package,
                    dependents,
                });
            }
        } else {
            self.check_dependents(&package, &inventory)?;
        }
        let manifest = self.installed_manifest(&installed)?;
        tracing::info!(package = %package, "Removing package");
        let links = super::persist::links(
            &installed.payload,
            &self.persist().join(&package),
            &installed.record.persistence,
        )?;
        owned::generation_trees(&active.join(GENERATIONS_DIR), &links)?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::UninstallScriptsStarted,
            name: package,
            generation: installed.record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        owned::publish_json(&self.removal_journal(&journal.name), &journal, &self.work())?;
        Ok((installed, manifest))
    }
    /// Remove native state while retaining an explicit post-uninstall boundary and saved data.
    pub(super) fn remove_for_hooks(&self, record: &InstalledRecord) -> Result<(), StateError> {
        let _writer = self.lock()?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::UninstallWithPostHook,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge: false,
            hook: None,
            reset_migration: None,
        };
        let path = self.removal_journal(&journal.name);
        owned::replace_json(&path, &journal, &self.work())?;
        self.settle_at(&journal, &path, |_| Ok(()))
    }
    /// Complete removal only after successful post-uninstall teardown, then honor purge.
    pub(super) fn finish_uninstall(
        &self,
        record: &InstalledRecord,
        purge: bool,
    ) -> Result<(), StateError> {
        let _writer = self.lock()?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Uninstall,
            name: record.name.clone(),
            generation: record.generation.clone(),
            previous_generation: None,
            selected_shims: None,
            purge,
            hook: None,
            reset_migration: None,
        };
        let path = self.removal_journal(&journal.name);
        owned::replace_json(&path, &journal, &self.work())?;
        self.settle_at(&journal, &path, |_| Ok(()))?;
        tracing::info!(package = %record.name, "Package removed");
        Ok(())
    }
    /// Never replay failed removal scripts or purge saved data after a script failure.
    pub(super) fn abandon_uninstall(&self) -> Result<(), StateError> {
        let _writer = self.lock()?;
        self.recover_locked().map(|_| ())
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
        self.uninstall_impl(package, false, &mut checkpoint)
    }
    /// Remove a package and optionally its saved data through the same journal.
    pub fn uninstall_with_purge(&self, package: &str, purge: bool) -> Result<(), StateError> {
        self.uninstall_impl(package, purge, |_| Ok(()))
    }
    /// Validate recorded links before recording removal and optional purge intent.
    fn uninstall_impl(
        &self,
        package: &str,
        purge: bool,
        mut checkpoint: impl FnMut(Boundary) -> Result<(), StateError>,
    ) -> Result<(), StateError> {
        let _operation = self.operation_lock()?;
        let package = name(package)?;
        let _span = tracing::info_span!("package_uninstall", package = %package).entered();
        tracing::info!("Removing package");
        self.check_layout()?;
        let _guard = self.lock()?;
        owned::recover_metadata(&self.work())?;
        self.recover_locked()?;
        if self.has_pending_update(&package)? {
            return Err(StateError::RecoveryPending { name: package });
        }
        let active = self.apps().join(&package);
        if metadata(&active)?.is_none() {
            return Err(StateError::NotInstalled { name: package });
        }
        self.retry_retirement(&package)?;
        let installed = self.read_package(&active, &package)?;
        let inventory = self.list_locked()?;
        self.check_dependents(&package, &inventory)?;
        super::shims::verify_provider_removal(
            &self.shims(),
            &installed.record.shims,
            installed.record.shim_launcher_sha256.as_deref(),
            &inventory,
            Some(&package),
        )?;
        let manifest = self.installed_manifest(&installed)?;
        if super::lifecycle::has_uninstall_hooks(&manifest, installed.record.architecture) {
            return Err(StateError::Hooks { name: package });
        }
        let links = super::persist::links(
            &installed.payload,
            &self.persist().join(&package),
            &installed.record.persistence,
        )?;
        owned::generation_trees(&active.join(GENERATIONS_DIR), &links)?;
        let journal = Journal {
            schema_version: STATE_SCHEMA,
            operation: Operation::Uninstall,
            name: package,
            generation: installed.record.generation,
            previous_generation: None,
            selected_shims: None,
            purge,
            hook: None,
            reset_migration: None,
        };
        if metadata(&self.transactions().join(&journal.generation))?.is_some() {
            return Err(invalid(&active, "transaction path already exists"));
        }
        let path = self.removal_journal(&journal.name);
        owned::publish_json(&path, &journal, &self.work())?;
        checkpoint(Boundary::UninstallIntent)?;
        self.settle_at(&journal, &path, checkpoint)?;
        tracing::info!("Package removed");
        Ok(())
    }
}

/// One operation lease and validated dependency inventory for an uninstall batch.
pub(super) struct RemovalBatch {
    _operation: File,
    pub(super) packages: BTreeMap<String, InstalledPackage>,
    pub(super) dependents: BTreeMap<String, BTreeSet<String>>,
    generations: BTreeMap<String, String>,
    pub(super) recovered_removals: BTreeSet<String>,
    pending_updates: BTreeSet<String>,
}
impl RemovalBatch {
    /// Replace only live dependency metadata, retaining initial generation admission snapshots.
    fn replace(&mut self, packages: Vec<InstalledPackage>) {
        tracing::debug!(
            packages = packages.len(),
            "Loaded uninstall dependency inventory"
        );
        self.dependents.clear();
        self.packages.clear();
        for package in packages {
            for dependency in &package.record.dependencies {
                self.dependents
                    .entry(dependency.name().to_owned())
                    .or_default()
                    .insert(package.record.name.clone());
            }
            self.packages.insert(package.record.name.clone(), package);
        }
    }
    /// Remove committed edges without rereading unrelated installed records.
    pub(super) fn forget(&mut self, name: &str) {
        if let Some(package) = self.packages.remove(name) {
            for dependency in package.record.dependencies {
                if let Some(names) = self.dependents.get_mut(dependency.name()) {
                    names.remove(name);
                }
            }
        }
        self.dependents.remove(name);
    }
    /// Consume a completed journaled removal for a requested package.
    pub(super) fn take_recovered_removal(&mut self, name: &str) -> bool {
        self.recovered_removals.remove(name)
    }
    /// Protect dependencies and targets whose update rollback remains unresolved.
    fn protect_pending_update(&mut self, record: &InstalledRecord) {
        self.pending_updates.insert(record.name.clone());
        for dependency in &record.dependencies {
            self.dependents
                .entry(dependency.name().to_owned())
                .or_default()
                .insert(record.name.clone());
        }
    }
    pub(super) fn is_pending_update(&self, name: &str) -> bool {
        self.pending_updates.contains(name)
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
