//! CLI-only root precedence. Constructing a store does not create storage.

use std::{env, path::PathBuf};

use dokan_core::BucketStore;

use crate::error::CliError;

const DOKAN_DIR: &str = "dokan";
const GLOBAL_ROOT_VAR: &str = "DOKAN_GLOBAL_ROOT";

pub(crate) fn store(root: Option<PathBuf>) -> Result<BucketStore, CliError> {
    Ok(BucketStore::new(path(root)?))
}

/// Global root: DOKAN_GLOBAL_ROOT, then %ProgramData%\dokan. Never derived from --root.
pub(crate) fn global_path() -> Result<PathBuf, CliError> {
    env::var_os(GLOBAL_ROOT_VAR)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("ProgramData")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join(DOKAN_DIR))
        })
        .ok_or(CliError::MissingGlobalRoot)
}

pub(crate) fn path(root: Option<PathBuf>) -> Result<PathBuf, CliError> {
    let root = root
        .or_else(|| {
            env::var_os("DOKAN_ROOT")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            env::var_os("LOCALAPPDATA")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join(DOKAN_DIR))
        })
        .or_else(|| {
            env::var_os("USERPROFILE")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join(format!(".{DOKAN_DIR}")))
        })
        .ok_or(CliError::MissingRoot)?;
    Ok(root)
}
