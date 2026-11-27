//! Intentional current links are kept outside ordinary owned-tree traversal.
use std::{fs, io, path::Path};

use super::{
    StateError,
    fs::{error, invalid},
};

/// Inspect the link itself without following its target.
fn exists(path: &Path) -> Result<bool, StateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(error("inspect current link", path, source)),
    }
}

/// Read the sole reparse point permitted inside a package container.
pub(super) fn target(path: &Path) -> Result<std::path::PathBuf, StateError> {
    #[cfg(windows)]
    let result = junction::get_target(path);
    #[cfg(not(windows))]
    let result = fs::read_link(path);
    result.map_err(|source| error("read current link", path, source))
}

/// Compare owned absolute targets using the platform's path spelling.
fn same(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        let left = left.as_os_str().to_string_lossy();
        let right = right.as_os_str().to_string_lossy();
        left.trim_start_matches(r"\\?\")
            .eq_ignore_ascii_case(right.trim_start_matches(r"\\?\"))
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// Reject current links that redirect outside their recorded generation.
pub(super) fn check(path: &Path, expected: &Path) -> Result<(), StateError> {
    if !same(&target(path)?, expected) {
        return Err(invalid(
            path,
            "current link points outside its recorded generation",
        ));
    }
    Ok(())
}

/// Admit only the previous or intended target while a journaled generation switch is pending.
pub(super) fn check_transition(
    path: &Path,
    previous: &Path,
    expected: &Path,
) -> Result<(), StateError> {
    if !exists(path)? {
        return Ok(());
    }
    let current = target(path)?;
    if same(&current, previous) || same(&current, expected) {
        return Ok(());
    }
    Err(invalid(
        path,
        "current link points outside its recorded generations",
    ))
}

/// Remove an owned link or the empty directory left by interrupted unlinking.
fn remove(path: &Path, expected: &Path) -> Result<(), StateError> {
    if !exists(path)? {
        return Ok(());
    }
    // Journal recovery may see an empty directory after a junction's reparse
    // data was removed. Only an empty ordinary directory is accepted here.
    if super::fs::metadata(path).is_ok_and(|meta| meta.is_some_and(|meta| meta.is_dir())) {
        return fs::remove_dir(path)
            .map_err(|source| error("remove empty current directory", path, source));
    }
    check(path, expected)?;
    #[cfg(windows)]
    {
        junction::delete(path).map_err(|source| error("remove current junction", path, source))?;
        fs::remove_dir(path).map_err(|source| error("remove current directory", path, source))?;
    }
    #[cfg(not(windows))]
    fs::remove_file(path).map_err(|source| error("remove current link", path, source))?;
    Ok(())
}

/// Publish current by rename and reconcile an interrupted temporary link.
pub(super) fn publish(path: &Path, temporary: &Path, expected: &Path) -> Result<(), StateError> {
    if exists(path)? {
        return check(path, expected);
    }
    if exists(temporary)? {
        remove(temporary, expected)?;
    }
    #[cfg(windows)]
    junction::create(expected, temporary)
        .map_err(|source| error("create current junction", temporary, source))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(expected, temporary)
        .map_err(|source| error("create current link", temporary, source))?;
    fs::rename(temporary, path).map_err(|source| error("publish current link", path, source))
}

/// Replace a verified current generation and resume if interrupted between unlink and publish.
pub(super) fn replace(
    path: &Path,
    temporary: &Path,
    previous: &Path,
    expected: &Path,
) -> Result<(), StateError> {
    if exists(path)? {
        let current = target(path)?;
        if same(&current, expected) {
            return Ok(());
        }
        if !same(&current, previous) {
            return Err(invalid(
                path,
                "current link points outside its recorded generation",
            ));
        }
        remove(path, previous)?;
    }
    if exists(temporary)? {
        remove(temporary, expected)?;
    }
    #[cfg(windows)]
    junction::create(expected, temporary)
        .map_err(|source| error("create current junction", temporary, source))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(expected, temporary)
        .map_err(|source| error("create current link", temporary, source))?;
    fs::rename(temporary, path).map_err(|source| error("publish current link", path, source))
}

/// Remove only current links belonging to the journaled generation.
pub(super) fn unpublish(path: &Path, temporary: &Path, expected: &Path) -> Result<(), StateError> {
    remove(path, expected)?;
    remove(temporary, expected)
}
