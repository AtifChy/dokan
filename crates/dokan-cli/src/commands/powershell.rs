//! CLI engine discovery. Core callers continue to supply an explicit executable.
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use crate::error::CliError;

/// Prefer an explicit executable and never retry a failed selection with another engine.
pub(super) fn select(
    requested: Option<&Path>,
    search: Option<&OsStr>,
) -> Result<Option<PathBuf>, CliError> {
    let find = |name: &OsStr| {
        search.and_then(|path| {
            std::env::split_paths(path)
                .map(|directory| directory.join(name))
                .find(|candidate| candidate.is_absolute() && candidate.is_file())
        })
    };
    let Some(requested) = requested else {
        return Ok(["pwsh.exe", "powershell.exe"]
            .into_iter()
            .find_map(|name| find(OsStr::new(name))));
    };
    let selected = if requested.file_name() == Some(requested.as_os_str()) {
        find(requested.as_os_str()).ok_or_else(|| CliError::PowerShellEngine {
            path: requested.to_owned(),
            source: io::Error::new(io::ErrorKind::NotFound, "executable was not found on PATH"),
        })?
    } else {
        requested.to_owned()
    };
    let resolve = || -> io::Result<PathBuf> {
        let selected = fs::canonicalize(&selected)?;
        if !fs::metadata(&selected)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an executable file",
            ));
        }
        Ok(selected)
    };
    resolve()
        .map(Some)
        .map_err(|source| CliError::PowerShellEngine {
            path: requested.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Engine preference is independent of PATH directory order and uses only absolute search entries.
    #[test]
    fn defaults_prefer_pwsh_and_explicit_selection_never_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(first.join("powershell.exe"), b"fixture").unwrap();
        fs::write(second.join("pwsh.exe"), b"fixture").unwrap();
        let search = std::env::join_paths([first.clone(), second.clone()]).unwrap();
        assert_eq!(
            select(None, Some(&search)).unwrap(),
            Some(second.join("pwsh.exe"))
        );
        assert_eq!(
            select(Some(Path::new("powershell.exe")), Some(&search)).unwrap(),
            Some(fs::canonicalize(first.join("powershell.exe")).unwrap())
        );
        assert!(select(Some(&root.path().join("missing.exe")), Some(&search)).is_err());
        assert!(select(Some(&first), Some(&search)).is_err());
        assert!(select(None, None).unwrap().is_none());
        assert!(
            select(None, Some(OsStr::new("relative")))
                .unwrap()
                .is_none()
        );
    }
}
