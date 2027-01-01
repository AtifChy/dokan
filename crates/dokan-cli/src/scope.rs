//! CLI scope selection, elevation checks, and global-root helpers.

use std::path::{Path, PathBuf};

use dokan_core::{InstallOptions, InstallScope, InstallStore};

use crate::{commands::ordinary_root, error::CliError};

/// Reject global mutations when the current process is not already elevated.
pub(crate) fn require_elevated(action: &'static str) -> Result<(), CliError> {
    #[cfg(windows)]
    {
        if dokan_core::process_is_elevated()? {
            Ok(())
        } else {
            Err(CliError::AdminRequired { action })
        }
    }
    #[cfg(not(windows))]
    {
        let _ = action;
        Err(CliError::UnsupportedOption(
            "global installation requires Windows",
        ))
    }
}

/// Open or initialize the global installation store after verifying root permissions.
pub(crate) fn global_store(create: bool) -> Result<InstallStore, CliError> {
    let selected = crate::root::global_path()?;
    if create {
        Ok(InstallStore::initialize_global(&selected)?)
    } else {
        ordinary_root(&selected, false)?;
        Ok(InstallStore::open_global(&selected)?)
    }
}

/// Skip absent machine storage while retaining the global ACL check before mutation.
pub(crate) fn existing_global_store() -> Result<Option<InstallStore>, CliError> {
    let path = crate::root::global_path()?;
    if InstallStore::open_if_initialized(&path)?.is_none() {
        return Ok(None);
    }
    Ok(Some(InstallStore::open_global(&path)?))
}

/// Build global lifecycle options pointing buckets at the user root and targets at the machine.
pub(crate) fn global_lifecycle_options(
    architecture: dokan_core::Architecture,
    powershell: Option<PathBuf>,
    bucket_root: &Path,
    global_root: &Path,
) -> Result<InstallOptions, CliError> {
    let mut options = crate::commands::lifecycle_options(architecture, powershell)?;
    options.scope = InstallScope::Global;
    options.bucket_root = Some(bucket_root.to_owned());
    #[cfg(windows)]
    {
        options.environment_target = Some(dokan_core::EnvironmentTarget::machine());
        options.integrations = crate::commands::global_targets(global_root);
    }
    #[cfg(not(windows))]
    let _ = global_root;
    Ok(options)
}

/// Report whether a package is installed in the global root without requiring elevation.
pub(crate) fn installed_globally(name: &str) -> bool {
    let Ok(path) = crate::root::global_path() else {
        return false;
    };
    if !path.is_dir() {
        return false;
    }
    InstallStore::list_readonly(&path).is_ok_and(|packages| {
        packages
            .iter()
            .any(|package| package.record.name.eq_ignore_ascii_case(name))
    })
}

/// Report whether the global root exists and has at least one installed package.
pub(crate) fn global_root_has_packages() -> bool {
    let Ok(path) = crate::root::global_path() else {
        return false;
    };
    if !InstallStore::has_install_state(&path) {
        return false;
    }
    InstallStore::list_readonly(&path).is_ok_and(|packages| !packages.is_empty())
}

/// Return global root packages when readable, warning once on read errors and staying silent when absent.
pub(crate) fn global_packages_readonly() -> Option<(PathBuf, Vec<dokan_core::InstalledPackage>)> {
    let path = crate::root::global_path().ok()?;
    if !InstallStore::has_install_state(&path) {
        return None;
    }
    match InstallStore::list_readonly(&path) {
        Ok(packages) => Some((path, packages)),
        Err(error) => {
            eprintln!("warning: could not read global apps: {error}");
            None
        }
    }
}

/// Return global cleanup inspection when readable, warning once on read errors.
pub(crate) fn global_cleanup_readonly() -> Option<(
    dokan_core::CleanupInspection,
    Result<dokan_core::CacheRemoval, dokan_core::CacheError>,
)> {
    let path = crate::root::global_path().ok()?;
    if !InstallStore::has_install_state(&path) {
        return None;
    }
    match InstallStore::inspect_cleanup_readonly(&path) {
        Ok(result) => Some(result),
        Err(error) => {
            eprintln!("warning: could not inspect global cleanup: {error}");
            None
        }
    }
}

/// Format a hint when a user-scoped command cannot find a package that exists globally.
pub(crate) fn global_hint(name: &str) -> Option<String> {
    installed_globally(name)
        .then(|| format!("'{name}' is installed globally. Try again with --global"))
}
