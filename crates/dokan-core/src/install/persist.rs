//! Recorded file hard links and directory junctions into an owned persistence namespace.
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    StateError,
    fs::{self as owned, error, invalid, metadata},
};
use crate::LoadedManifest;

pub(crate) const MAPPING_LIMIT: usize = 64;
const ORIGINAL_SUFFIX: &str = ".original";
const LINK_SUFFIX: &str = ".dokan-link";
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistKind {
    File,
    Directory,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistMapping {
    pub source: PathBuf,
    pub target: PathBuf,
    pub kind: PersistKind,
}

/// Normalize Windows relative mappings and reject traversal, device paths and reserved names.
fn relative(value: &str) -> Result<PathBuf, StateError> {
    let path = PathBuf::from(value.replace('\\', "/").trim_end_matches('/'));
    if path.as_os_str().is_empty()
        || path.as_os_str().len() > 1024
        || path.components().count() > 32
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || value.contains([':', '\0', '"', '<', '>', '|', '*', '?'])
    {
        return Err(invalid(
            &path,
            "persist paths must stay inside their owned root",
        ));
    }
    for c in path.components() {
        let v = c.as_os_str().to_string_lossy();
        let stem = v.split('.').next().unwrap_or("").to_ascii_lowercase();
        if v.ends_with(['.', ' '])
            || matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            || (stem.len() == 4
                && (stem.starts_with("com") || stem.starts_with("lpt"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(invalid(&path, "reserved persist path"));
        }
    }
    Ok(path)
}

/// Normalize helper mappings with the same checks used for manifest persistence.
pub(super) fn validated_pair(source: &str, target: &str) -> Result<(PathBuf, PathBuf), StateError> {
    Ok((relative(source)?, relative(target)?))
}
/// Verify every existing ancestor without following reparse points and optionally create parents.
fn parents(root: &Path, relative: &Path, create: bool) -> Result<(), StateError> {
    owned::directory(root)?;
    let mut path = root.to_owned();
    if let Some(parent) = relative.parent() {
        for part in parent.components() {
            path.push(part);
            if create {
                owned::ensure_directory(&path)?;
            } else if metadata(&path)?.is_some() {
                owned::directory(&path)?;
            } else {
                break;
            }
        }
    }
    Ok(())
}
/// Validate mapping relationships before download without inspecting payload files.
pub(super) fn requested(manifest: &LoadedManifest) -> Result<Vec<(PathBuf, PathBuf)>, StateError> {
    let entries = manifest
        .manifest()
        .persist
        .as_ref()
        .map(|v| v.persists())
        .unwrap_or_default();
    if entries.len() > MAPPING_LIMIT {
        return Err(invalid(
            Path::new("persist"),
            "too many persistence mappings",
        ));
    }
    let mut result: Vec<(PathBuf, PathBuf)> = Vec::new();
    for entry in entries {
        let (source, target) = validated_pair(&entry.source, &entry.target)?;
        for (s, t) in &result {
            let overlaps = |a: &Path, b: &Path| {
                let a = a.to_string_lossy().to_ascii_lowercase();
                let b = b.to_string_lossy().to_ascii_lowercase();
                Path::new(&a).starts_with(&b) || Path::new(&b).starts_with(&a)
            };
            if overlaps(&source, s)
                || overlaps(&target, t)
                || source == backup(s)
                || backup(&source) == *s
            {
                return Err(invalid(&source, "overlapping persistence mappings"));
            }
        }
        result.push((source, target));
    }
    Ok(result)
}
/// Capture each mapping's effective kind after pre-install has created optional source files.
pub(super) fn prepare(
    manifest: &LoadedManifest,
    payload: &Path,
    persist: &Path,
) -> Result<Vec<PersistMapping>, StateError> {
    requested(manifest)?
        .into_iter()
        .map(|(source, target)| {
            parents(payload, &source, false)?;
            parents(persist, &target, false)?;
            let src = metadata(&payload.join(&source))?;
            let dst = metadata(&persist.join(&target))?;
            let kind = match dst.as_ref().or(src.as_ref()) {
                Some(m) if m.is_file() => PersistKind::File,
                _ => PersistKind::Directory,
            };
            if src
                .as_ref()
                .zip(dst.as_ref())
                .is_some_and(|(s, d)| s.is_dir() != d.is_dir())
            {
                return Err(invalid(&source, "persist source and target types differ"));
            }
            if dst.is_some() && src.is_some() && metadata(&payload.join(backup(&source)))?.is_some()
            {
                return Err(invalid(&source, "persist backup already exists"));
            }
            Ok(PersistMapping {
                source,
                target,
                kind,
            })
        })
        .collect()
}
/// Derive Scoop's packaged-default backup path without interpreting file extensions.
fn backup(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(ORIGINAL_SUFFIX);
    value.into()
}
/// Keep temporary link names distinct from packaged-default backups.
fn temporary(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(LINK_SUFFIX);
    value.into()
}
/// Reject tampered persisted path records before filesystem effects.
pub(super) fn valid(mappings: &[PersistMapping]) -> bool {
    mappings.len() <= MAPPING_LIMIT
        && mappings.iter().all(|m| {
            relative(&m.source.to_string_lossy()).is_ok_and(|p| p == m.source)
                && relative(&m.target.to_string_lossy()).is_ok_and(|p| p == m.target)
        })
}
/// Determine whether an existing file is the recorded hard link rather than equal contents.
fn same_file(a: &Path, b: &Path) -> Result<bool, StateError> {
    let a_file = owned::file(a)?;
    let b_file = owned::file(b)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;

        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
        };
        let mut x = BY_HANDLE_FILE_INFORMATION::default();
        let mut y = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: Both handles stay open and writable metadata structures live through these calls.
        unsafe {
            GetFileInformationByHandle(HANDLE(a_file.as_raw_handle()), &mut x)
                .map_err(|e| error("inspect persist file", a, e.into()))?;
            GetFileInformationByHandle(HANDLE(b_file.as_raw_handle()), &mut y)
                .map_err(|e| error("inspect persist file", b, e.into()))?;
        }
        Ok(x.dwVolumeSerialNumber == y.dwVolumeSerialNumber
            && x.nFileIndexHigh == y.nFileIndexHigh
            && x.nFileIndexLow == y.nFileIndexLow)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let x = a_file
            .metadata()
            .map_err(|e| error("inspect persist file", a, e))?;
        let y = b_file
            .metadata()
            .map_err(|e| error("inspect persist file", b, e))?;
        Ok(x.dev() == y.dev() && x.ino() == y.ino())
    }
}
/// Check a recorded intentional link without walking through directory targets.
fn linked(source: &Path, target: &Path, kind: PersistKind) -> Result<bool, StateError> {
    match fs::symlink_metadata(source) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(error("inspect persist link", source, e)),
        Ok(_) => (),
    }
    match kind {
        PersistKind::File => same_file(source, target),
        PersistKind::Directory => match super::current::target(source) {
            Ok(_) => {
                super::current::check(source, target)?;
                Ok(true)
            }
            Err(_) => {
                owned::directory(source)?;
                Ok(false)
            }
        },
    }
}
/// Move defaults once, retain .original when data exists and publish idempotent owned links.
pub(super) fn apply(
    payload: &Path,
    persist: &Path,
    mappings: &[PersistMapping],
) -> Result<(), StateError> {
    tracing::debug!(mappings = mappings.len(), "Applying persistence");
    for m in mappings {
        parents(payload, &m.source, true)?;
        parents(persist, &m.target, true)?;
        let source = payload.join(&m.source);
        let target = persist.join(&m.target);
        if metadata(&target)?.is_some() && linked(&source, &target, m.kind)? {
            continue;
        }
        if metadata(&target)?.is_none() {
            if metadata(&source)?.is_some() {
                fs::rename(&source, &target)
                    .map_err(|e| error("move persistent data", &source, e))?;
            } else if m.kind == PersistKind::Directory {
                owned::ensure_directory(&target)?;
            } else {
                return Err(invalid(&source, "persist source file is missing"));
            }
        } else if metadata(&source)?.is_some() {
            let backup = backup(&source);
            if metadata(&backup)?.is_some() {
                return Err(invalid(&backup, "persist backup conflict"));
            }
            fs::rename(&source, &backup)
                .map_err(|e| error("retain packaged persistent defaults", &source, e))?;
        }
        match m.kind {
            PersistKind::File => fs::hard_link(&target, &source)
                .map_err(|e| error("link persistent file", &source, e))?,
            PersistKind::Directory => {
                super::current::publish(&source, &temporary(&source), &target)?
            }
        }
    }
    Ok(())
}
/// Verify recorded links before allowing traversal or deactivation.
pub(super) fn links(
    payload: &Path,
    persist: &Path,
    mappings: &[PersistMapping],
) -> Result<Vec<PathBuf>, StateError> {
    let mut result = Vec::new();
    for m in mappings {
        parents(payload, &m.source, false)?;
        parents(persist, &m.target, false)?;
        let source = payload.join(&m.source);
        if !linked(&source, &persist.join(&m.target), m.kind)? {
            return Err(invalid(
                &source,
                "persist link no longer belongs to this installation",
            ));
        }
        result.push(source);
    }
    Ok(result)
}
/// Unlink only recorded data references so package deletion never traverses saved data.
pub(super) fn unlink(
    payload: &Path,
    persist: &Path,
    mappings: &[PersistMapping],
) -> Result<(), StateError> {
    for m in mappings {
        let source = payload.join(&m.source);
        let target = persist.join(&m.target);
        if fs::symlink_metadata(&source).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        if m.kind == PersistKind::Directory
            && metadata(&source).is_ok_and(|m| m.is_some_and(|m| m.is_dir()))
        {
            super::current::unpublish(&source, &temporary(&source), &target)?;
            continue;
        }
        if !linked(&source, &target, m.kind)? {
            return Err(invalid(&source, "persist link ownership changed"));
        }
        match m.kind {
            PersistKind::File => {
                fs::remove_file(&source).map_err(|e| error("unlink persistent file", &source, e))?
            }
            PersistKind::Directory => {
                super::current::unpublish(&source, &temporary(&source), &target)?
            }
        }
    }
    Ok(())
}

/// Undo only already-published links during failed installation, retaining saved data and defaults.
pub(super) fn rollback(
    payload: &Path,
    persist: &Path,
    mappings: &[PersistMapping],
) -> Result<(), StateError> {
    for mapping in mappings {
        let source = payload.join(&mapping.source);
        let target = persist.join(&mapping.target);
        if metadata(&target)?.is_some() && linked(&source, &target, mapping.kind)? {
            match mapping.kind {
                PersistKind::File => fs::remove_file(&source)
                    .map_err(|e| error("unlink failed installation persistence", &source, e))?,
                PersistKind::Directory => {
                    super::current::unpublish(&source, &temporary(&source), &target)?
                }
            }
        } else if mapping.kind == PersistKind::Directory
            && fs::symlink_metadata(&source)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            super::current::unpublish(&source, &temporary(&source), &target)?;
        }
    }
    Ok(())
}
