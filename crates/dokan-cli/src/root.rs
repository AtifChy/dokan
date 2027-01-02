//! CLI root selection delegating default precedence to `dokan-core`.
//! Constructing a store does not create storage.

use std::{io::IsTerminal, path::PathBuf};

use dokan_core::{BucketStore, config::ConfigStore};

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

/// Best-effort terminal preferences from the selected user root.
pub(crate) fn header_gap(root: Option<PathBuf>) -> bool {
    if !std::io::stdout().is_terminal() || !std::io::stderr().is_terminal() {
        return true;
    }
    dokan_core::resolve_default_root(root)
        .and_then(|path| ConfigStore::new(path).load().ok())
        .and_then(|config| config.header_gap)
        .unwrap_or(true)
}
