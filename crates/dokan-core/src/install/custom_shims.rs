use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    StateError,
    fs::{self as owned, directory, error, invalid, metadata},
    shims::{LAUNCHER_LIMIT, SHIM_CONFIG_LIMIT, gui_launcher, is_gui_target},
};

pub(super) const REGISTRY_FILE: &str = "shims.json";
const LAUNCHERS_DIR: &str = "launchers";
const REGISTRY_LIMIT: u64 = 2 * 1024 * 1024;
const REGISTRY_SCHEMA: u32 = 1;
const MAX_CUSTOM_SHIMS: usize = 128;
pub(super) const TARGET_EXTENSIONS: &[&str] = &["exe", "com", "bat", "cmd", "ps1"];
pub(super) const CONFLICT_EXTENSIONS: &[&str] = &["exe", "com", "shim", "bat", "cmd", "ps1"];
const SCRIPT_EXTENSIONS: &[&str] = &["bat", "cmd", "ps1"];
const WRAPPER_EXTENSIONS: &[&str] = &["cmd", "ps1"];
const EXE_EXTENSION: &str = "exe";
const SHIM_EXTENSION: &str = "shim";
const PS1_EXTENSION: &str = "ps1";
const MAX_TARGET_LEN: usize = 2048;
pub(super) const MAX_ARGS_UTF16_UNITS: usize = 8192;

/// Build a shim artifact path inside `dir` from an alias name and extension.
pub(super) fn shim_file(dir: &Path, name: &str, ext: &str) -> PathBuf {
    dir.join(format!("{name}.{ext}"))
}

/// Build the launcher executable path for `name` inside `dir`.
pub(super) fn shim_exe(dir: &Path, name: &str) -> PathBuf {
    shim_file(dir, name, EXE_EXTENSION)
}

/// Build the sidecar configuration path for `name` inside `dir`.
pub(super) fn shim_config(dir: &Path, name: &str) -> PathBuf {
    shim_file(dir, name, SHIM_EXTENSION)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomShim {
    pub name: String,
    pub target: PathBuf,
    pub arguments: Option<String>,
    pub config_sha256: String,
    pub launcher_sha256: String,
    pub wrappers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    schema_version: u32,
    records: BTreeMap<String, CustomShim>,
    #[serde(default)]
    pending: Option<Pending>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    action: Action,
    record: CustomShim,
    #[serde(default)]
    config: Option<Vec<u8>>,
    #[serde(default)]
    wrappers: BTreeMap<String, Vec<u8>>,
}

pub(super) struct AddRequest<'a> {
    pub name: &'a str,
    pub target: &'a Path,
    pub arguments: Option<&'a str>,
    pub launcher: &'a Path,
    pub interpreter: Option<&'a Path>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Add,
    Remove,
}

/// Report whether a custom shim operation has pending recovery without mutating state.
pub(super) fn has_pending_readonly(state: &Path) -> Result<bool, StateError> {
    Ok(read(state)?.pending.is_some())
}

/// Read custom provider metadata without recovery or filesystem mutation.
pub(super) fn list_readonly(state: &Path) -> Result<Vec<CustomShim>, StateError> {
    let registry = read(state)?;
    if registry.pending.is_some() {
        return Err(invalid(
            &state.join(REGISTRY_FILE),
            "custom shim change requires recovery",
        ));
    }
    Ok(registry.records.into_values().collect())
}

/// Record durable intent before publishing either member of a custom shim pair.
pub(super) fn add_locked(
    state_root: &Path,
    install_state: &Path,
    shims: &Path,
    work: &Path,
    request: AddRequest<'_>,
) -> Result<CustomShim, StateError> {
    let AddRequest {
        name,
        target,
        arguments,
        launcher,
        interpreter,
    } = request;
    let extension = target
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let (program, prefix, suffix, wrapper_bytes) = if SCRIPT_EXTENSIONS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        let interpreter = interpreter
            .filter(|path| path.is_absolute())
            .ok_or_else(|| invalid(target, "an explicit script interpreter is required"))?;
        let wrappers = super::shim_wrappers::render(name, target, arguments)?;
        if wrappers
            .values()
            .any(|bytes| bytes.len() as u64 > SHIM_CONFIG_LIMIT)
        {
            return Err(invalid(target, "script command wrapper exceeds 64 KiB"));
        }
        if extension.eq_ignore_ascii_case(PS1_EXTENSION) {
            (
                interpreter.to_owned(),
                Some(format!(
                    "-NoLogo -NoProfile -ExecutionPolicy Bypass -File \"{}\" {}",
                    dunce::simplified(target).display(),
                    arguments.unwrap_or_default()
                )),
                None,
                wrappers,
            )
        } else {
            (
                interpreter.to_owned(),
                Some(format!(
                    "/d /s /c \"\"{}\" {}",
                    dunce::simplified(target).display(),
                    arguments.unwrap_or_default()
                )),
                Some("\"".to_owned()),
                wrappers,
            )
        }
    } else {
        (
            target.to_owned(),
            arguments.map(str::to_owned),
            None,
            BTreeMap::new(),
        )
    };
    let config = dokan_shim::encode_config(&program, prefix.as_deref(), suffix.as_deref())
        .ok_or_else(|| invalid(target, "shim config contains NUL or exceeds 64 KiB"))?;
    let launcher_bytes = owned::bytes(launcher, LAUNCHER_LIMIT)?;
    if !launcher_bytes.starts_with(b"MZ") {
        return Err(invalid(
            launcher,
            "shim launcher is not a Windows executable",
        ));
    }
    let launcher_bytes = if is_gui_target(target) {
        gui_launcher(launcher, &launcher_bytes)?
    } else {
        launcher_bytes
    };
    let launchers = install_state.join(LAUNCHERS_DIR);
    owned::ensure_directory(&launchers)?;
    let record = CustomShim {
        name: name.to_owned(),
        target: target.to_owned(),
        arguments: arguments.map(str::to_owned),
        config_sha256: owned::digest(&config),
        launcher_sha256: owned::digest(&launcher_bytes),
        wrappers: wrapper_bytes
            .iter()
            .map(|(extension, bytes)| (extension.clone(), owned::digest(bytes)))
            .collect(),
    };
    let saved_launcher = shim_exe(&launchers, name);
    if metadata(&saved_launcher)?.is_some() {
        verify(&saved_launcher, &record.launcher_sha256, LAUNCHER_LIMIT)?;
    } else {
        publish_new(&saved_launcher, &launcher_bytes)?;
    }
    let mut registry = read(state_root)?;
    if registry.records.contains_key(name) {
        return Err(invalid(
            &shim_exe(shims, name),
            "custom command already exists",
        ));
    }
    if registry.records.len() >= MAX_CUSTOM_SHIMS {
        return Err(invalid(state_root, "custom shim count limit exceeded"));
    }
    registry.pending = Some(Pending {
        action: Action::Add,
        record: record.clone(),
        config: Some(config),
        wrappers: wrapper_bytes,
    });
    save(state_root, work, &registry)?;
    recover_locked(state_root, install_state, shims, work)?;
    Ok(record)
}

/// Record removal intent and remove only files whose content still matches ownership.
pub(super) fn remove_locked(
    state_root: &Path,
    install_state: &Path,
    shims: &Path,
    work: &Path,
    name: &str,
) -> Result<CustomShim, StateError> {
    let mut registry = read(state_root)?;
    let record = registry
        .records
        .get(name)
        .cloned()
        .ok_or_else(|| StateError::ShimNotFound {
            name: name.to_owned(),
        })?;
    registry.pending = Some(Pending {
        action: Action::Remove,
        record: record.clone(),
        config: None,
        wrappers: BTreeMap::new(),
    });
    save(state_root, work, &registry)?;
    recover_locked(state_root, install_state, shims, work)?;
    Ok(record)
}

pub(super) fn pending_removal(state: &Path, name: &str) -> Result<Option<CustomShim>, StateError> {
    let registry = read(state)?;
    Ok(registry.pending.and_then(|pending| {
        matches!(pending.action, Action::Remove)
            .then_some(pending.record)
            .filter(|record| record.name == name)
    }))
}

/// Complete one recorded add/remove operation idempotently under the install writer lease.
pub(super) fn recover_locked(
    state_root: &Path,
    install_state: &Path,
    shims: &Path,
    work: &Path,
) -> Result<bool, StateError> {
    let mut registry = read(state_root)?;
    let Some(pending) = registry.pending.clone() else {
        return Ok(false);
    };
    validate_pending(state_root, &pending)?;
    match pending.action {
        Action::Add => {
            let config = pending
                .config
                .as_deref()
                .ok_or_else(|| invalid(state_root, "custom shim add config is missing"))?;
            let launcher = shim_exe(&install_state.join(LAUNCHERS_DIR), &pending.record.name);
            let config_path = shim_config(shims, &pending.record.name);
            publish_owned(&config_path, config, &pending.record.config_sha256)?;
            for (extension, bytes) in &pending.wrappers {
                let path = shim_file(shims, &pending.record.name, extension);
                let expected = pending.record.wrappers.get(extension).ok_or_else(|| {
                    invalid(&path, "custom wrapper ownership fingerprint is missing")
                })?;
                publish_owned(&path, bytes, expected)?;
            }
            let executable = shim_exe(shims, &pending.record.name);
            if metadata(&executable)?.is_some() {
                verify(&executable, &pending.record.launcher_sha256, LAUNCHER_LIMIT)?;
            } else {
                let bytes = owned::bytes(&launcher, LAUNCHER_LIMIT)?;
                verify_bytes(&executable, &bytes, &pending.record.launcher_sha256)?;
                publish_new(&executable, &bytes)?;
            }
            registry
                .records
                .insert(pending.record.name.clone(), pending.record);
        }
        Action::Remove => {
            let config = shim_config(shims, &pending.record.name);
            let executable = shim_exe(shims, &pending.record.name);
            verify_optional(&executable, &pending.record.launcher_sha256, LAUNCHER_LIMIT)?;
            verify_optional(&config, &pending.record.config_sha256, SHIM_CONFIG_LIMIT)?;
            for (extension, expected) in &pending.record.wrappers {
                verify_optional(
                    &shim_file(shims, &pending.record.name, extension),
                    expected,
                    SHIM_CONFIG_LIMIT,
                )?;
            }
            let launcher = shim_exe(&install_state.join(LAUNCHERS_DIR), &pending.record.name);
            verify_optional(&launcher, &pending.record.launcher_sha256, LAUNCHER_LIMIT)?;
            remove_if_present(&executable)?;
            remove_if_present(&config)?;
            for extension in pending.record.wrappers.keys() {
                remove_if_present(&shim_file(shims, &pending.record.name, extension))?;
            }
            remove_if_present(&launcher)?;
            registry.records.remove(&pending.record.name);
        }
    }
    registry.pending = None;
    save(state_root, work, &registry)?;
    Ok(true)
}

fn read(state: &Path) -> Result<Registry, StateError> {
    let path = state.join(REGISTRY_FILE);
    if metadata(&path)?.is_none() {
        return Ok(Registry {
            schema_version: REGISTRY_SCHEMA,
            records: BTreeMap::new(),
            pending: None,
        });
    }
    let registry: Registry = owned::json(&path, REGISTRY_LIMIT)?;
    validate_registry(&path, &registry)?;
    Ok(registry)
}

fn save(state: &Path, work: &Path, registry: &Registry) -> Result<(), StateError> {
    let path = state.join(REGISTRY_FILE);
    let size = serde_json::to_vec(registry)
        .map_err(|source| StateError::Json {
            path: path.clone(),
            source,
        })?
        .len() as u64;
    if size > REGISTRY_LIMIT {
        return Err(invalid(&path, "custom shim registry size limit exceeded"));
    }
    if metadata(&path)?.is_some() {
        owned::replace_json(&path, registry, work)
    } else {
        owned::publish_json(&path, registry, work)
    }
}

fn validate_registry(path: &Path, registry: &Registry) -> Result<(), StateError> {
    if registry.schema_version != REGISTRY_SCHEMA
        || registry.records.len() > MAX_CUSTOM_SHIMS
        || registry
            .records
            .iter()
            .any(|(name, record)| !valid_record(name, record) || record.name != *name)
    {
        return Err(invalid(path, "invalid/unsupported custom shim registry"));
    }
    if let Some(pending) = &registry.pending {
        validate_pending(path, pending)?;
        match pending.action {
            Action::Add if registry.records.contains_key(&pending.record.name) => {
                return Err(invalid(path, "custom shim add conflicts with its registry"));
            }
            Action::Remove
                if registry.records.get(&pending.record.name) != Some(&pending.record) =>
            {
                return Err(invalid(
                    path,
                    "custom shim removal differs from its registry",
                ));
            }
            _ => (),
        }
    }
    Ok(())
}

fn validate_pending(path: &Path, pending: &Pending) -> Result<(), StateError> {
    if !valid_record(&pending.record.name, &pending.record) {
        return Err(invalid(path, "invalid custom shim transaction"));
    }
    match pending.action {
        Action::Add
            if pending.config.as_ref().is_some_and(|config| {
                config.len() as u64 <= SHIM_CONFIG_LIMIT
                    && owned::digest(config) == pending.record.config_sha256
            }) && pending.wrappers.len() == pending.record.wrappers.len()
                && pending.wrappers.iter().all(|(extension, bytes)| {
                    pending.record.wrappers.get(extension).is_some_and(|hash| {
                        bytes.len() as u64 <= SHIM_CONFIG_LIMIT && owned::digest(bytes) == *hash
                    })
                }) =>
        {
            Ok(())
        }
        Action::Remove if pending.config.is_none() && pending.wrappers.is_empty() => Ok(()),
        _ => Err(invalid(path, "invalid custom shim transaction data")),
    }
}

fn valid_record(name: &str, record: &CustomShim) -> bool {
    crate::package::valid_component(name)
        && name == name.to_ascii_lowercase()
        && record.name == name
        && record.target.is_absolute()
        && record.target.as_os_str().len() <= MAX_TARGET_LEN
        && record
            .target
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                TARGET_EXTENSIONS
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
        && record.arguments.as_ref().is_none_or(|args| {
            args.encode_utf16().count() <= MAX_ARGS_UTF16_UNITS
                && !args.contains(['\0', '\r', '\n'])
        })
        && valid_hash(&record.config_sha256)
        && valid_hash(&record.launcher_sha256)
        && record.wrappers.iter().all(|(extension, hash)| {
            WRAPPER_EXTENSIONS.contains(&extension.as_str()) && valid_hash(hash)
        })
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == super::state::SHA256_HEX_LEN && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn publish_owned(path: &Path, bytes: &[u8], expected: &str) -> Result<(), StateError> {
    if metadata(path)?.is_some() {
        return verify(path, expected, SHIM_CONFIG_LIMIT);
    }
    verify_bytes(path, bytes, expected)?;
    publish_new(path, bytes)
}

fn publish_new(path: &Path, bytes: &[u8]) -> Result<(), StateError> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid(path, "shim path has no parent"))?;
    directory(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|source| error("stage custom shim", path, source))?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|source| error("write custom shim", path, source))?;
    temporary
        .persist_noclobber(path)
        .map_err(|source| error("publish custom shim", path, source.error))?;
    Ok(())
}

fn verify(path: &Path, expected: &str, limit: u64) -> Result<(), StateError> {
    let bytes = owned::bytes(path, limit)?;
    verify_bytes(path, &bytes, expected)
}

fn verify_optional(path: &Path, expected: &str, limit: u64) -> Result<(), StateError> {
    if metadata(path)?.is_some() {
        verify(path, expected, limit)?;
    }
    Ok(())
}

fn verify_bytes(path: &Path, bytes: &[u8], expected: &str) -> Result<(), StateError> {
    if owned::digest(bytes) != expected {
        return Err(invalid(path, "custom shim ownership fingerprint mismatch"));
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), StateError> {
    if metadata(path)?.is_some() {
        fs::remove_file(path).map_err(|source| error("remove custom shim", path, source))?;
    }
    Ok(())
}
