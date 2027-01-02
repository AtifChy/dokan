//! Owned shortcut files and module junctions with durable per-generation preparation.
#[cfg(windows)]
mod windows;

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{InstallOptions, InstalledRecord, StateError, current, fs as owned};
use crate::{Architecture, LoadedManifest};

const SHORTCUT_PREFIX: &str = "shortcut-";
const SHORTCUT_LIMIT: u64 = 1024 * 1024;
const MODULE_TEMP_PREFIX: &str = ".dokan-module-";

/// Explicit destinations selected by the caller, never inferred from the host profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationTargets {
    pub shortcuts: Option<PathBuf>,
    /// Each package gets a separate module search directory below this directory.
    pub modules: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledShortcut {
    pub path: PathBuf,
    pub sha256: String,
}

#[cfg(windows)]
const SHORTCUT_DIRECTORY: &str = r"Microsoft\Windows\Start Menu\Programs\dokan Apps";
#[cfg(windows)]
const USER_MODULE_DIRECTORY: &str = r"dokan\modules";
#[cfg(windows)]
const GLOBAL_MODULE_DIRECTORY: &str = "modules";

/// Explicit opt-in per-user integration destinations. Core installers never call this implicitly.
#[cfg(windows)]
pub fn resolve_user_integration_targets() -> IntegrationTargets {
    resolve_user_integration_targets_from(
        std::env::var_os("APPDATA").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
}

/// Build per-user integration destinations from explicit profile directories.
#[cfg(windows)]
pub fn resolve_user_integration_targets_from(
    roaming: Option<&std::ffi::OsStr>,
    local: Option<&std::ffi::OsStr>,
) -> IntegrationTargets {
    let absolute = |value: Option<&std::ffi::OsStr>, child| {
        value
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join(child))
    };
    IntegrationTargets {
        shortcuts: absolute(roaming, SHORTCUT_DIRECTORY),
        modules: absolute(local, USER_MODULE_DIRECTORY),
    }
}

/// Explicit opt-in machine-wide destinations under ProgramData and the global root.
#[cfg(windows)]
pub fn resolve_global_integration_targets(global_root: &Path) -> IntegrationTargets {
    resolve_global_integration_targets_from(std::env::var_os("ProgramData").as_deref(), global_root)
}

/// Build machine-wide integration destinations from explicit directories.
#[cfg(windows)]
pub fn resolve_global_integration_targets_from(
    program_data: Option<&std::ffi::OsStr>,
    global_root: &Path,
) -> IntegrationTargets {
    let shortcuts = program_data
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(SHORTCUT_DIRECTORY));
    let modules = global_root
        .is_absolute()
        .then(|| global_root.join(GLOBAL_MODULE_DIRECTORY));
    IntegrationTargets { shortcuts, modules }
}

/// Validate queued helper requests, stage links in the candidate, and extend durable ownership.
#[cfg(windows)]
pub(super) fn prepare_late_shortcuts(
    record: &mut InstalledRecord,
    base: &Path,
    current: &Path,
    persist: &Path,
    requests: Vec<crate::powershell::QueuedShortcut>,
) -> Result<(), StateError> {
    if requests.is_empty() {
        return Ok(());
    }
    let parent = record
        .integration_targets
        .shortcuts
        .as_deref()
        .ok_or_else(|| {
            owned::invalid(
                Path::new("shortcuts"),
                "an explicit shortcut directory is required",
            )
        })?;
    destination(parent)?;
    let payload = base.join(super::state::PAYLOAD_DIR);
    let first = record.shortcuts.len();
    if first + requests.len() > 64 {
        return Err(owned::invalid(parent, "at most 64 shortcuts are supported"));
    }
    let mut names = std::collections::HashSet::new();
    for shortcut in &record.shortcuts {
        if let Ok(name) = shortcut.path.strip_prefix(parent) {
            names.insert(name.to_string_lossy().replace('\\', "/").to_lowercase());
        }
    }
    for (offset, request) in requests.into_iter().enumerate() {
        let target = candidate_shortcut_file(&request.target, &payload)?;
        let name = relative(&request.name)?;
        if name.as_os_str().is_empty() {
            return Err(owned::invalid(parent, "shortcut name is empty"));
        }
        let key = format!("{}.lnk", name.display())
            .replace('\\', "/")
            .to_lowercase();
        if !names.insert(key) {
            return Err(owned::invalid(parent, "duplicate shortcut name"));
        }
        let path = parent.join(format!("{}.lnk", name.display()));
        for ancestor in path
            .parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .take_while(|ancestor| ancestor.starts_with(parent))
        {
            if owned::metadata(ancestor)?.is_some() {
                owned::directory(ancestor)?;
            }
        }
        if let Some(meta) = owned::metadata(&path)?
            && !meta.is_file()
        {
            return Err(owned::invalid(&path, "expected an ordinary shortcut file"));
        }
        let icon = request
            .icon
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| candidate_shortcut_file(value, &payload))
            .transpose()?;
        let arguments = super::templates::expand_dir_placeholders(
            &request.arguments.unwrap_or_default(),
            dunce::simplified(current),
            dunce::simplified(&payload),
            dunce::simplified(persist),
        );
        let staged = base.join(format!("{SHORTCUT_PREFIX}{}.lnk", first + offset));
        windows::create(&staged, &target, &arguments, icon.as_deref())?;
        record.shortcuts.push(InstalledShortcut {
            path,
            sha256: owned::digest(&owned::bytes(&staged, SHORTCUT_LIMIT)?),
        });
    }
    Ok(())
}

/// Resolve helper paths only after every payload ancestor has passed reparse-point checks.
#[cfg(windows)]
fn candidate_shortcut_file(value: &str, payload: &Path) -> Result<PathBuf, StateError> {
    let payload = dunce::simplified(payload).to_owned();
    let expanded = value
        .replace("$original_dir", &payload.to_string_lossy())
        .replace("$dir", &payload.to_string_lossy());
    let path = PathBuf::from(expanded);
    let path = if path.is_absolute() {
        dunce::simplified(&path).to_owned()
    } else {
        payload.join(path)
    };
    owned::scoped_file_path(&path, &payload)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledModule {
    pub path: PathBuf,
    pub target: PathBuf,
}

/// Reject traversal, Windows device names and ambiguous spellings before joining an owned path.
fn relative(value: &str) -> Result<PathBuf, StateError> {
    let path = PathBuf::from(value.replace('\\', "/"));
    if value.is_empty()
        || value.len() > 1024
        || value.contains([':', '\0', '"', '<', '>', '|', '*', '?', ';'])
        || path.components().count() > 32
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(owned::invalid(
            &path,
            "integration path must stay inside its owning directory",
        ));
    }
    for part in value.split(['/', '\\']).filter(|part| *part != ".") {
        let stem = part.split('.').next().unwrap_or_default();
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || part.chars().any(char::is_control)
            || crate::fs_checks::is_windows_device_stem(stem)
        {
            return Err(owned::invalid(&path, "invalid Windows integration path"));
        }
    }
    Ok(path
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect())
}

/// Return the effective `env_add_path` entries for an architecture.
fn environment_entries(
    manifest: &LoadedManifest,
    architecture: Architecture,
) -> Option<&crate::manifest::StringList> {
    let source = manifest.manifest();
    source
        .architecture
        .get(&architecture)
        .and_then(|fields| fields.env_add_path.as_ref())
        .or(source.installation.env_add_path.as_ref())
}

/// Validate existing PATH ancestors while allowing targets the package creates later.
fn path_directory(payload: &Path, relative: &Path) -> Result<(), StateError> {
    let mut path = payload.to_owned();
    for component in relative.components() {
        path.push(component);
        match owned::metadata(&path)? {
            Some(metadata) if metadata.is_dir() => {}
            Some(_) => return Err(owned::invalid(&path, "expected an ordinary directory")),
            None => return Ok(()),
        }
    }
    Ok(())
}

/// Accept recipe-relative payload paths and explicit absolute paths used by Scoop helpers.
fn environment_path(entry: &str, current: &Path, payload: &Path) -> Result<PathBuf, StateError> {
    if entry.is_empty()
        || entry.len() > 2048
        || entry.contains([';', '\0'])
        || entry.chars().any(char::is_control)
    {
        return Err(owned::invalid(
            Path::new(entry),
            "invalid environment path entry",
        ));
    }
    let path = PathBuf::from(entry);
    if path.is_absolute() {
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
        {
            return Err(owned::invalid(
                &path,
                "environment path must not contain traversal components",
            ));
        }
        let mut ancestor = path.as_path();
        while owned::metadata(ancestor)?.is_none() {
            ancestor = ancestor
                .parent()
                .ok_or_else(|| owned::invalid(&path, "environment path has no existing parent"))?;
        }
        owned::directory(ancestor)?;
        Ok(path)
    } else {
        let relative = relative(entry)?;
        path_directory(payload, &relative)?;
        Ok(current.join(relative))
    }
}

/// Validate existing ancestors of an explicit destination without following reparse points.
fn destination(path: &Path) -> Result<(), StateError> {
    if !path.is_absolute()
        || path.as_os_str().len() > 2048
        || path.components().count() > 64
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(owned::invalid(
            path,
            "integration destination must be absolute",
        ));
    }
    for parent in path.ancestors() {
        if owned::metadata(parent)?.is_some() {
            owned::directory(parent)?;
        }
    }
    Ok(())
}

/// Create missing ordinary destination directories from the nearest existing ancestor.
fn ensure_destination(path: &Path) -> Result<(), StateError> {
    destination(path)?;
    let parents: Vec<_> = path.ancestors().collect();
    for parent in parents.into_iter().rev() {
        if owned::metadata(parent)?.is_none() {
            owned::ensure_directory(parent)?;
        }
    }
    Ok(())
}

/// Treat removed destination directories as already cleaned, while rejecting redirected ancestors.
fn destination_exists(path: &Path) -> Result<bool, StateError> {
    for parent in path.ancestors() {
        if owned::metadata(parent)?.is_none() {
            return Ok(false);
        }
        owned::directory(parent)?;
    }
    Ok(true)
}

/// Admit replacement only while the old native effects can be restored from retained ownership.
pub(super) fn verify_owned(record: &InstalledRecord) -> Result<(), StateError> {
    for shortcut in &record.shortcuts {
        if let Some(parent) = shortcut.path.parent() {
            destination(parent)?;
        }
        if !matches_file(&shortcut.path, &shortcut.sha256)? {
            return Err(owned::invalid(
                &shortcut.path,
                "installed shortcut ownership changed",
            ));
        }
    }
    if let Some(module) = &record.module {
        if let Some(parent) = module.path.parent() {
            destination(parent)?;
        }
        current::check(&module.path, &module.target)?;
    }
    Ok(())
}

/// Select the architecture property as a whole, preserving per-property root fallback.
fn fields(
    manifest: &LoadedManifest,
    arch: Architecture,
) -> (
    &crate::manifest::InstallFields,
    Option<&crate::manifest::InstallFields>,
) {
    (
        &manifest.manifest().installation,
        manifest.manifest().architecture.get(&arch),
    )
}

/// Validate recipe paths and destination conflicts before any download begins.
pub(super) fn preflight(
    manifest: &LoadedManifest,
    architecture: Architecture,
    options: &InstallOptions,
    old: Option<&InstalledRecord>,
) -> Result<(), StateError> {
    if let Some(old) = old {
        verify_owned(old)?;
    }
    let (root, branch) = fields(manifest, architecture);
    let env_set = branch
        .and_then(|v| v.env_set.as_ref())
        .or(root.env_set.as_ref());
    if let Some(reserved) = env_set.and_then(|values| {
        values
            .keys()
            .find(|name| super::environment::dokan_path_reference_for(name).is_some())
    }) {
        return Err(owned::invalid(
            Path::new(reserved),
            "env_set cannot overwrite Dokan-managed PATH variables",
        ));
    }
    if manifest.manifest().psmodule.is_some()
        && env_set.is_some_and(|values| {
            values
                .keys()
                .any(|name| name.eq_ignore_ascii_case("PSModulePath"))
        })
    {
        return Err(owned::invalid(
            Path::new("PSModulePath"),
            "env_set conflicts with a path-list integration",
        ));
    }
    let shortcuts = branch
        .and_then(|v| v.shortcuts.as_ref())
        .or(root.shortcuts.as_ref());
    if let Some(shortcuts) = shortcuts {
        let parent = options.integrations.shortcuts.as_deref().ok_or_else(|| {
            owned::invalid(
                Path::new("shortcuts"),
                "an explicit shortcut directory is required",
            )
        })?;
        destination(parent)?;
        if shortcuts.0.len() > 64 {
            return Err(owned::invalid(parent, "at most 64 shortcuts are supported"));
        }
        let mut names = std::collections::HashSet::new();
        for entry in &shortcuts.0 {
            if !(2..=4).contains(&entry.len()) {
                return Err(owned::invalid(parent, "invalid shortcut shape"));
            }
            relative(&entry[0])?;
            let name = relative(&entry[1])?;
            if name.as_os_str().is_empty() {
                return Err(owned::invalid(parent, "shortcut name is empty"));
            }
            if !names.insert(entry[1].replace('\\', "/").to_lowercase()) {
                return Err(owned::invalid(parent, "duplicate shortcut name"));
            }
            let path = parent.join(format!("{}.lnk", name.display()));
            for ancestor in path
                .parent()
                .into_iter()
                .flat_map(Path::ancestors)
                .take_while(|p| p.starts_with(parent))
            {
                if owned::metadata(ancestor)?.is_some() {
                    owned::directory(ancestor)?;
                }
            }
            if let Some(icon) = entry.get(3).filter(|v| !v.is_empty()) {
                relative(icon)?;
            }
            if entry
                .iter()
                .any(|v| v.contains('\0') || v.encode_utf16().count() > 8192)
            {
                return Err(owned::invalid(
                    parent,
                    "shortcut text is too long or invalid",
                ));
            }
            if let Some(meta) = owned::metadata(&path)?
                && !meta.is_file()
            {
                return Err(owned::invalid(&path, "expected an ordinary shortcut file"));
            }
        }
    }
    if let Some(module) = &manifest.manifest().psmodule {
        let parent = options.integrations.modules.as_deref().ok_or_else(|| {
            owned::invalid(
                Path::new("psmodule"),
                "an explicit module directory is required",
            )
        })?;
        destination(parent)?;
        let name = module
            .name
            .as_deref()
            .ok_or_else(|| owned::invalid(parent, "psmodule.name is required"))?;
        if relative(name)?.components().count() != 1 || name == "." || name.contains(['/', '\\']) {
            return Err(owned::invalid(
                parent,
                "module name must be a single directory name",
            ));
        }
        let path = parent.join(manifest.name().to_ascii_lowercase()).join(name);
        if let Some(parent) = path.parent()
            && owned::metadata(parent)?.is_some()
        {
            destination(parent)?;
        }
        if fs::symlink_metadata(&path).is_ok()
            && !old
                .and_then(|r| r.module.as_ref())
                .is_some_and(|m| m.path == path && current::check(&m.path, &m.target).is_ok())
        {
            return Err(owned::invalid(
                &path,
                "module already exists or ownership changed",
            ));
        }
        if options.environment_target.is_none() {
            return Err(owned::invalid(
                parent,
                "an explicit environment target is required for psmodule",
            ));
        }
    }
    if let Some(paths) = environment_entries(manifest, architecture) {
        if !paths.as_slice().is_empty()
            && env_set.is_some_and(|values| {
                values.keys().any(|name| {
                    ["PATH", super::DOKAN_PATH_ENV, super::DOKAN_GLOBAL_PATH_ENV]
                        .iter()
                        .any(|reserved| name.eq_ignore_ascii_case(reserved))
                })
            })
        {
            return Err(owned::invalid(
                Path::new("PATH"),
                "env_set conflicts with a path-list integration",
            ));
        }
        if paths.as_slice().len() > 64 {
            return Err(owned::invalid(
                Path::new("env_add_path"),
                "at most 64 PATH entries are supported",
            ));
        }
        for path in paths.as_slice() {
            if path.is_empty()
                || path.len() > 2048
                || path.contains([';', '\0'])
                || path.chars().any(char::is_control)
            {
                return Err(owned::invalid(
                    Path::new(path),
                    "invalid environment path entry",
                ));
            }
            if Path::new(path).is_absolute() {
                if Path::new(path)
                    .components()
                    .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
                {
                    return Err(owned::invalid(
                        Path::new(path),
                        "environment path must not contain traversal components",
                    ));
                }
            } else {
                relative(path)?;
            }
        }
    }
    Ok(())
}

/// Prepare shortcut bytes and module ownership before journaling their publication.
pub(super) fn prepare(
    record: &mut InstalledRecord,
    base: &Path,
    manifest: &LoadedManifest,
    current: &Path,
    persist: &Path,
    path_variable: &str,
) -> Result<BTreeMap<String, Vec<String>>, StateError> {
    let (root, branch) = fields(manifest, record.architecture);
    record.module = None;
    let mut paths = BTreeMap::new();
    if let Some(entries) = environment_entries(manifest, record.architecture) {
        let mut values = Vec::new();
        for entry in entries.as_slice() {
            let path = environment_path(entry, current, &base.join(super::state::PAYLOAD_DIR))?;
            values.push(dunce::simplified(&path).to_string_lossy().into_owned());
        }
        paths.insert(path_variable.to_owned(), values);
    }
    if let Some(module) = &manifest.manifest().psmodule {
        let parent = record
            .integration_targets
            .modules
            .as_deref()
            .ok_or_else(|| owned::invalid(base, "module destination missing"))?
            .join(&record.name);
        destination(
            parent
                .parent()
                .ok_or_else(|| owned::invalid(base, "module parent missing"))?,
        )?;
        ensure_destination(&parent)?;
        let name = module
            .name
            .as_deref()
            .ok_or_else(|| owned::invalid(base, "psmodule.name is required"))?;
        if relative(name)?.components().count() != 1 || name == "." || name.contains(['/', '\\']) {
            return Err(owned::invalid(base, "invalid module name"));
        }
        let path = parent.join(name);
        if fs::symlink_metadata(&path).is_ok() {
            return Err(owned::invalid(&path, "module destination already exists"));
        }
        record.module = Some(InstalledModule {
            path,
            target: base.join(super::state::PAYLOAD_DIR),
        });
        paths.insert(
            "PSModulePath".to_owned(),
            vec![dunce::simplified(&parent).to_string_lossy().into_owned()],
        );
    }
    record.shortcuts.clear();
    if let Some(shortcuts) = branch
        .and_then(|v| v.shortcuts.as_ref())
        .or(root.shortcuts.as_ref())
    {
        let parent = record
            .integration_targets
            .shortcuts
            .as_deref()
            .ok_or_else(|| owned::invalid(base, "shortcut destination missing"))?;
        destination(parent)?;
        for (i, entry) in shortcuts.0.iter().enumerate() {
            if i >= 64 || !(2..=4).contains(&entry.len()) {
                return Err(owned::invalid(parent, "invalid shortcut shape or count"));
            }
            let target = relative(&entry[0])?;
            let name = relative(&entry[1])?;
            if name.as_os_str().is_empty() {
                return Err(owned::invalid(parent, "shortcut name is empty"));
            }
            let path = parent.join(format!("{}.lnk", name.display()));
            let payload = base.join(super::state::PAYLOAD_DIR);
            let mut checked = payload.clone();
            for part in target.components() {
                checked.push(part);
                owned::metadata(&checked)?
                    .ok_or_else(|| owned::invalid(&checked, "shortcut target missing"))?;
            }
            let icon = entry
                .get(3)
                .filter(|v| !v.is_empty())
                .map(|v| relative(v))
                .transpose()?;
            if let Some(icon) = &icon {
                owned::file(&payload.join(icon))?;
            }
            let arguments = super::templates::expand_dir_placeholders(
                entry.get(2).map_or("", String::as_str),
                dunce::simplified(current),
                dunce::simplified(&payload),
                dunce::simplified(persist),
            );
            let staged = base.join(format!("{SHORTCUT_PREFIX}{i}.lnk"));
            #[cfg(windows)]
            windows::create(
                &staged,
                &current.join(&target),
                &arguments,
                icon.as_ref().map(|p| current.join(p)).as_deref(),
            )?;
            #[cfg(not(windows))]
            {
                let _ = (&staged, &arguments);
                return Err(owned::invalid(base, "shortcuts require Windows"));
            }
            record.shortcuts.push(InstalledShortcut {
                path,
                sha256: owned::digest(&owned::bytes(&staged, SHORTCUT_LIMIT)?),
            });
        }
    }
    Ok(paths)
}

/// Check bounded bytes before conditionally removing or accepting an owned shortcut.
fn matches_file(path: &Path, digest: &str) -> Result<bool, StateError> {
    let metadata = match owned::metadata(path) {
        Ok(metadata) => metadata,
        Err(StateError::Invalid { .. }) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(
        metadata.is_some_and(|m| m.is_file() && m.len() <= SHORTCUT_LIMIT)
            && owned::digest(&owned::bytes(path, SHORTCUT_LIMIT)?) == digest,
    )
}

/// Publish prepared shortcut files, replacing ordinary existing files with a notice.
pub(super) fn publish(record: &InstalledRecord, base: &Path) -> Result<Vec<String>, StateError> {
    if !valid(record)
        || record
            .module
            .as_ref()
            .is_some_and(|m| m.target != base.join(super::state::PAYLOAD_DIR))
    {
        return Err(owned::invalid(base, "invalid integration ownership"));
    }
    let mut notices = Vec::new();
    for (i, shortcut) in record.shortcuts.iter().enumerate() {
        let parent = shortcut
            .path
            .parent()
            .ok_or_else(|| owned::invalid(&shortcut.path, "shortcut has no parent"))?;
        let root = record
            .integration_targets
            .shortcuts
            .as_deref()
            .ok_or_else(|| owned::invalid(parent, "shortcut destination missing"))?;
        ensure_destination(root)?;
        let relative = parent
            .strip_prefix(root)
            .map_err(|_| owned::invalid(parent, "shortcut escaped destination"))?;
        let mut directory = root.to_owned();
        for part in relative.components() {
            directory.push(part);
            owned::ensure_directory(&directory)?;
        }
        let mut replaced = false;
        if let Some(meta) = owned::metadata(&shortcut.path)? {
            if !meta.is_file() {
                return Err(owned::invalid(
                    &shortcut.path,
                    "expected an ordinary shortcut file",
                ));
            }
            if matches_file(&shortcut.path, &shortcut.sha256)? {
                continue;
            }
            replaced = true;
        }
        let bytes = owned::bytes(
            &base.join(format!("{SHORTCUT_PREFIX}{i}.lnk")),
            SHORTCUT_LIMIT,
        )?;
        if owned::digest(&bytes) != shortcut.sha256 {
            return Err(owned::invalid(base, "prepared shortcut changed"));
        }
        let mut temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| owned::error("stage shortcut", parent, e))?;
        temporary
            .write_all(&bytes)
            .and_then(|()| temporary.as_file().sync_all())
            .map_err(|e| owned::error("write shortcut", parent, e))?;
        if replaced {
            temporary
                .persist(&shortcut.path)
                .map_err(|e| owned::error("replace shortcut", &shortcut.path, e.error))?;
            notices.push(format!(
                "Replaced existing shortcut '{}'",
                dunce::simplified(&shortcut.path).display()
            ));
        } else {
            temporary
                .persist_noclobber(&shortcut.path)
                .map_err(|e| owned::error("publish shortcut", &shortcut.path, e.error))?;
        }
    }
    if let Some(module) = &record.module {
        destination(
            module
                .path
                .parent()
                .ok_or_else(|| owned::invalid(&module.path, "module parent missing"))?,
        )?;
        current::publish(
            &module.path,
            &module_temporary(record, module),
            &module.target,
        )?;
    }
    Ok(notices)
}

/// Derive a stable temporary junction name so interrupted publication can be recovered.
fn module_temporary(record: &InstalledRecord, module: &InstalledModule) -> PathBuf {
    module
        .path
        .with_file_name(format!("{MODULE_TEMP_PREFIX}{}", record.generation))
}

/// Remove only matching shortcut bytes and module junction targets, preserving foreign replacements.
pub(super) fn remove(record: &InstalledRecord) -> Result<(), StateError> {
    for shortcut in &record.shortcuts {
        if let Some(parent) = shortcut.path.parent()
            && !destination_exists(parent)?
        {
            continue;
        }
        if matches_file(&shortcut.path, &shortcut.sha256)? {
            fs::remove_file(&shortcut.path)
                .map_err(|e| owned::error("remove shortcut", &shortcut.path, e))?;
        }
    }
    if let Some(module) = &record.module {
        if !destination_exists(
            module
                .path
                .parent()
                .ok_or_else(|| owned::invalid(&module.path, "module parent missing"))?,
        )? {
            return Ok(());
        }
        let temp = module_temporary(record, module);
        if current::check(&module.path, &module.target).is_ok() {
            current::unpublish(&temp, &temp, &module.target)?;
            fs::rename(&module.path, &temp)
                .map_err(|e| owned::error("retire module link", &module.path, e))?;
        }
        current::unpublish(&temp, &temp, &module.target)?;
    }
    Ok(())
}

/// Validate persisted destinations and names before allowing recovery to touch external directories.
pub(super) fn valid(record: &InstalledRecord) -> bool {
    let targets = &record.integration_targets;
    let absolute =
        |p: &PathBuf| p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir));
    targets.shortcuts.as_ref().is_none_or(absolute)
        && targets.modules.as_ref().is_none_or(absolute)
        && record.shortcuts.len() <= 64
        && record.shortcuts.iter().all(|s| {
            s.sha256.len() == 64
                && s.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                && s.path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
                && targets.shortcuts.as_ref().is_some_and(|p| {
                    s.path.strip_prefix(p).is_ok_and(|r| {
                        !r.as_os_str().is_empty() && relative(&r.to_string_lossy()).is_ok()
                    })
                })
        })
        && record.module.as_ref().is_none_or(|m| {
            targets.modules.as_ref().is_some_and(|p| {
                m.path.parent() == Some(p.join(&record.name).as_path())
                    && m.path
                        .file_name()
                        .is_some_and(|n| relative(&n.to_string_lossy()).is_ok())
                    && m.target.is_absolute()
                    && m.target.ends_with(
                        Path::new(&record.name)
                            .join(super::state::GENERATIONS_DIR)
                            .join(&record.generation)
                            .join(super::state::PAYLOAD_DIR),
                    )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_paths_support_existing_absolute_helper_entries() {
        let directory = tempfile::tempdir().unwrap();
        let payload = directory.path().join("payload");
        let current = directory.path().join("current");
        let absolute = directory.path().join("persist").join("bun").join("bin");
        fs::create_dir_all(&payload).unwrap();
        fs::create_dir_all(&absolute).unwrap();

        assert_eq!(
            environment_path(absolute.to_str().unwrap(), &current, &payload).unwrap(),
            absolute
        );
        let traversal = directory.path().join("persist/../outside");
        assert!(environment_path(traversal.to_str().unwrap(), &current, &payload).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn late_shortcut_paths_reject_nested_junctions_without_touching_external_state() {
        let fixture = tempfile::tempdir().unwrap();
        let payload = fixture.path().join("candidate/payload");
        let outside = tempfile::tempdir().unwrap();
        let external_target = outside.path().join("app.exe");
        let external_icon = outside.path().join("icon.ico");
        fs::create_dir_all(&payload).unwrap();
        fs::write(&external_target, b"target").unwrap();
        fs::write(&external_icon, b"icon").unwrap();
        junction::create(outside.path(), payload.join("nested")).unwrap();

        for path in [
            payload.join("nested/app.exe"),
            payload.join("nested/icon.ico"),
        ] {
            assert!(candidate_shortcut_file(path.to_str().unwrap(), &payload).is_err());
        }
        assert_eq!(fs::read(&external_target).unwrap(), b"target");
        assert_eq!(fs::read(&external_icon).unwrap(), b"icon");

        let shortcut_root = fixture.path().join("shortcuts");
        fs::create_dir(&shortcut_root).unwrap();
        let redirected = shortcut_root.join("redirect");
        junction::create(outside.path(), &redirected).unwrap();
        assert!(ensure_destination(&redirected.join("new")).is_err());
        assert!(!outside.path().join("new").exists());
    }

    /// Preserve user profile spellings and leave unavailable capabilities explicit.
    #[cfg(windows)]
    #[test]
    fn user_destinations_are_explicit_absolute_and_separate_from_scoop() {
        let result = resolve_user_integration_targets_from(
            Some(std::ffi::OsStr::new(r"C:\Users\Example\Roaming")),
            Some(std::ffi::OsStr::new(r"C:\Users\Example\Local")),
        );
        assert_eq!(
            result.shortcuts.unwrap(),
            PathBuf::from(
                r"C:\Users\Example\Roaming\Microsoft\Windows\Start Menu\Programs\dokan Apps"
            )
        );
        assert_eq!(
            result.modules.unwrap(),
            PathBuf::from(r"C:\Users\Example\Local\dokan\modules")
        );
        let result =
            resolve_user_integration_targets_from(Some(std::ffi::OsStr::new("relative")), None);
        assert!(result.shortcuts.is_none() && result.modules.is_none());
    }

    /// Global destinations use ProgramData Start Menu and the global root modules directory.
    #[cfg(windows)]
    #[test]
    fn global_destinations_are_explicit_and_under_program_data() {
        let result = resolve_global_integration_targets_from(
            Some(std::ffi::OsStr::new(r"C:\ProgramData")),
            Path::new(r"C:\ProgramData\dokan"),
        );
        assert_eq!(
            result.shortcuts.unwrap(),
            PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\dokan Apps")
        );
        assert_eq!(
            result.modules.unwrap(),
            PathBuf::from(r"C:\ProgramData\dokan\modules")
        );
        let result = resolve_global_integration_targets_from(
            Some(std::ffi::OsStr::new("relative")),
            Path::new("rel"),
        );
        assert!(result.shortcuts.is_none() && result.modules.is_none());
    }
}
