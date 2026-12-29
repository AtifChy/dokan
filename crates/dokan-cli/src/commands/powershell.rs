//! CLI engine selection wrapper delegating to `dokan_core::select_powershell_executable`.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use crate::error::CliError;

/// Prefer an explicit executable and never retry a failed selection with another engine.
pub(super) fn select(
    requested: Option<&Path>,
    search: Option<&OsStr>,
) -> Result<Option<PathBuf>, CliError> {
    dokan_core::select_powershell_executable(requested, search).map_err(|source| {
        CliError::PowerShellEngine {
            path: requested.map_or_else(PathBuf::new, Path::to_owned),
            source,
        }
    })
}
