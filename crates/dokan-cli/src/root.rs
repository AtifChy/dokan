//! CLI-only root precedence. Constructing a store does not create storage.

use std::{env, path::PathBuf};

use dokan_core::BucketStore;

use crate::error::CliError;

const DOKAN_DIR: &str = "dokan";

pub(crate) fn store(root: Option<PathBuf>) -> Result<BucketStore, CliError> {
    Ok(BucketStore::new(path(root)?))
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
