//! CLI root selection delegating default precedence to `dokan-core`.
//! Constructing a store does not create storage.

use std::path::PathBuf;

use dokan_core::BucketStore;

use crate::error::CliError;

pub(crate) fn store(root: Option<PathBuf>) -> Result<BucketStore, CliError> {
    Ok(BucketStore::new(path(root)?))
}

/// Global root: DOKAN_GLOBAL_ROOT, then %ProgramData%\dokan. Never derived from --root.
pub(crate) fn global_path() -> Result<PathBuf, CliError> {
    dokan_core::resolve_default_global_root().ok_or(CliError::MissingGlobalRoot)
}

pub(crate) fn path(root: Option<PathBuf>) -> Result<PathBuf, CliError> {
    dokan_core::resolve_default_root(root).ok_or(CliError::MissingRoot)
}
