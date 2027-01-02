//! Read-only offline health checks for Windows prerequisites and Dokan storage state.

#[cfg(windows)]
mod windows;

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{BucketStore, EnvironmentTarget, InstallStore};

/// Severity assigned to one checkup result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckupSeverity {
    Ok,
    Warning,
    Error,
}

/// One diagnostic entry produced by `run_checkup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckupItem {
    pub id: &'static str,
    pub title: String,
    pub severity: CheckupSeverity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Ordered collection of checkup results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckupReport {
    pub items: Vec<CheckupItem>,
    pub deferred_cleanup: Vec<crate::DeferredCleanup>,
}

impl CheckupReport {
    /// Count results with `CheckupSeverity::Warning`.
    pub fn warning_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.severity == CheckupSeverity::Warning)
            .count()
    }

    /// Count results with `CheckupSeverity::Error`.
    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.severity == CheckupSeverity::Error)
            .count()
    }

    /// Return true when at least one check failed with `Error`.
    pub fn has_errors(&self) -> bool {
        self.error_count() > 0
    }

    /// Return true when at least one check emitted a `Warning`.
    pub fn has_warnings(&self) -> bool {
        self.warning_count() > 0
    }

    /// Return true when every check passed without warnings or errors.
    pub fn is_clean(&self) -> bool {
        !self.has_errors() && !self.has_warnings()
    }
}

/// Explicit caller-supplied environment and path inputs for `run_checkup`.
#[derive(Debug, Clone)]
pub struct CheckupInput {
    pub user_root: PathBuf,
    pub global_root: Option<PathBuf>,
    pub shim_launcher: Option<PathBuf>,
    pub powershell: Option<PathBuf>,
    pub search_path: Option<OsString>,
    pub user_environment: Option<EnvironmentTarget>,
    pub machine_environment: Option<EnvironmentTarget>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DefenderStatus {
    Excluded,
    NotExcluded,
    AccessDenied,
    #[default]
    Unavailable,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SystemProbes {
    pub user_volume_fs: Option<Result<String, String>>,
    pub global_volume_fs: Option<Result<String, String>>,
    pub long_paths_enabled: Option<Result<bool, String>>,
    pub defender_exclusion: DefenderStatus,
}

/// Run read-only checks against the caller-selected roots and host environment.
pub fn run_checkup(input: &CheckupInput) -> CheckupReport {
    #[cfg(windows)]
    let probes = windows::collect_system_probes(&input.user_root, input.global_root.as_deref());
    #[cfg(not(windows))]
    let probes = SystemProbes::default();
    run_checkup_with_probes(input, &probes)
}

/// Execute all health checks using supplied system probes for deterministic offline tests.
pub(crate) fn run_checkup_with_probes(
    input: &CheckupInput,
    probes: &SystemProbes,
) -> CheckupReport {
    let mut items = Vec::with_capacity(12);
    items.push(check_filesystem(input, probes));
    items.push(check_long_paths(probes));
    items.push(check_defender(&input.user_root, probes));
    items.push(check_powershell(input));
    items.push(check_shim_launcher(input));
    items.push(check_user_root_layout(&input.user_root));
    items.push(check_global_root_acl(input.global_root.as_deref()));
    items.push(check_shims_on_path(input));
    items.push(check_pending_recovery(input));
    let (deferred, deferred_cleanup) = check_deferred_cleanup(input);
    items.push(deferred);
    items.extend(check_buckets(&input.user_root));
    items.push(check_search_quarantine(&input.user_root));
    items.push(check_package_integrity(input));
    CheckupReport {
        items,
        deferred_cleanup,
    }
}

/// Report committed cleanup separately from interrupted operations, retaining valid rows on errors.
fn check_deferred_cleanup(input: &CheckupInput) -> (CheckupItem, Vec<crate::DeferredCleanup>) {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    for (root, global) in [
        (Some(&input.user_root), false),
        (input.global_root.as_ref(), true),
    ] {
        let Some(root) = root else { continue };
        if let Err(error) =
            InstallStore::inspect_deferred_readonly(root, global, &mut rows, &mut errors)
        {
            let scope = if global { "global" } else { "user" };
            errors.push(format!("{scope} inspection failed: {error}"));
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.global.cmp(&b.global)));
    let (severity, message, remediation) = if !errors.is_empty() {
        errors.sort();
        (
            CheckupSeverity::Error,
            errors.join(", "),
            Some(
                "Inspect the reported state before retrying. Keep the cleanup journals intact."
                    .to_owned(),
            ),
        )
    } else if rows.is_empty() {
        (CheckupSeverity::Ok, "No deferred cleanup".to_owned(), None)
    } else {
        let mut hint = "Close running apps.".to_owned();
        for global in [false, true] {
            let mut names = rows
                .iter()
                .filter(|row| row.global == global)
                .map(|row| row.name.as_str());
            let Some(first) = names.next() else { continue };
            let target = if names.next().is_some() { "APP" } else { first };
            if global {
                hint.push_str(&format!(
                    " Run 'dokan cleanup {target} --global' in an elevated terminal."
                ));
            } else {
                hint.push_str(&format!(" Run 'dokan cleanup {target}' to retry."));
            }
        }
        (
            CheckupSeverity::Warning,
            "Pending work remains until a retry succeeds".to_owned(),
            Some(hint),
        )
    };
    (
        CheckupItem {
            id: "state.deferred",
            title: "Deferred cleanup".to_owned(),
            severity,
            message,
            remediation,
        },
        rows,
    )
}

fn check_filesystem(input: &CheckupInput, probes: &SystemProbes) -> CheckupItem {
    let mut issues = Vec::new();
    let mut details = Vec::new();
    for (label, probe) in [
        ("user root", probes.user_volume_fs.as_ref()),
        ("global root", probes.global_volume_fs.as_ref()),
    ] {
        match probe {
            Some(Ok(fs_name)) if fs_name.eq_ignore_ascii_case("NTFS") => {
                details.push(format!("{label}: {fs_name}"));
            }
            Some(Ok(fs_name)) => {
                issues.push(format!("{label} is on {fs_name} (NTFS is required)"));
            }
            Some(Err(err)) => {
                issues.push(format!("{label} filesystem check failed: {err}"));
            }
            None => {}
        }
    }
    if !issues.is_empty() {
        CheckupItem {
            id: "filesystem.ntfs",
            title: "NTFS filesystem".to_owned(),
            severity: CheckupSeverity::Error,
            message: issues.join(", "),
            remediation: Some(
                "Move the dokan root to an NTFS volume so junctions and hard links work."
                    .to_owned(),
            ),
        }
    } else if !details.is_empty() {
        CheckupItem {
            id: "filesystem.ntfs",
            title: "NTFS filesystem".to_owned(),
            severity: CheckupSeverity::Ok,
            message: details.join(", "),
            remediation: None,
        }
    } else {
        CheckupItem {
            id: "filesystem.ntfs",
            title: "NTFS filesystem".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!(
                "Filesystem check skipped for '{}'",
                dunce::simplified(&input.user_root).display()
            ),
            remediation: None,
        }
    }
}

fn check_long_paths(probes: &SystemProbes) -> CheckupItem {
    match &probes.long_paths_enabled {
        Some(Ok(true)) => CheckupItem {
            id: "windows.long_paths",
            title: "Windows Long Paths".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "LongPathsEnabled is enabled".to_owned(),
            remediation: None,
        },
        Some(Ok(false)) => CheckupItem {
            id: "windows.long_paths",
            title: "Windows Long Paths".to_owned(),
            severity: CheckupSeverity::Warning,
            message: "LongPathsEnabled is disabled".to_owned(),
            remediation: Some(
                "Run in an elevated PowerShell: Set-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\FileSystem' -Name 'LongPathsEnabled' -Value 1"
                    .to_owned(),
            ),
        },
        Some(Err(err)) => CheckupItem {
            id: "windows.long_paths",
            title: "Windows Long Paths".to_owned(),
            severity: CheckupSeverity::Warning,
            message: err.clone(),
            remediation: None,
        },
        None => CheckupItem {
            id: "windows.long_paths",
            title: "Windows Long Paths".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "Skipped on non-Windows host".to_owned(),
            remediation: None,
        },
    }
}

fn check_defender(user_root: &Path, probes: &SystemProbes) -> CheckupItem {
    let display = dunce::simplified(user_root).display();
    match probes.defender_exclusion {
        DefenderStatus::Excluded => CheckupItem {
            id: "windows.defender",
            title: "Windows Defender exclusion".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("'{display}' is covered by a Defender exclusion"),
            remediation: None,
        },
        DefenderStatus::NotExcluded => CheckupItem {
            id: "windows.defender",
            title: "Windows Defender exclusion".to_owned(),
            severity: CheckupSeverity::Warning,
            message: format!("'{display}' is not excluded from Windows Defender scanning"),
            remediation: Some(format!(
                "Run in an elevated PowerShell: Add-MpPreference -ExclusionPath '{display}'"
            )),
        },
        DefenderStatus::AccessDenied => CheckupItem {
            id: "windows.defender",
            title: "Windows Defender exclusion".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "Skipped Windows Defender check (requires administrator rights)".to_owned(),
            remediation: None,
        },
        DefenderStatus::Unavailable => CheckupItem {
            id: "windows.defender",
            title: "Windows Defender exclusion".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "Windows Defender exclusion registry key is unavailable".to_owned(),
            remediation: None,
        },
    }
}

fn check_powershell(input: &CheckupInput) -> CheckupItem {
    match crate::select_powershell_executable(
        input.powershell.as_deref(),
        input.search_path.as_deref(),
    ) {
        Ok(Some(path)) => CheckupItem {
            id: "powershell.engine",
            title: "PowerShell engine".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("Using '{}'", dunce::simplified(&path).display()),
            remediation: None,
        },
        Ok(None) => CheckupItem {
            id: "powershell.engine",
            title: "PowerShell engine".to_owned(),
            severity: CheckupSeverity::Warning,
            message: "Neither pwsh.exe nor powershell.exe was found on PATH".to_owned(),
            remediation: Some(
                "Install PowerShell or pass --powershell PATH for packages with scripts".to_owned(),
            ),
        },
        Err(error) => CheckupItem {
            id: "powershell.engine",
            title: "PowerShell engine".to_owned(),
            severity: CheckupSeverity::Error,
            message: format!("Selected PowerShell executable is unavailable: {error}"),
            remediation: Some("Verify the path passed to --powershell".to_owned()),
        },
    }
}

fn check_shim_launcher(input: &CheckupInput) -> CheckupItem {
    match &input.shim_launcher {
        Some(path) if path.is_file() => CheckupItem {
            id: "shims.launcher",
            title: "Shim launcher".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("Found '{}'", dunce::simplified(path).display()),
            remediation: None,
        },
        Some(path) => CheckupItem {
            id: "shims.launcher",
            title: "Shim launcher".to_owned(),
            severity: CheckupSeverity::Error,
            message: format!(
                "Missing shim launcher '{}'",
                dunce::simplified(path).display()
            ),
            remediation: Some(
                "Reinstall dokan or place dokan-shim.exe next to dokan.exe".to_owned(),
            ),
        },
        None => CheckupItem {
            id: "shims.launcher",
            title: "Shim launcher".to_owned(),
            severity: CheckupSeverity::Error,
            message: "Could not locate dokan-shim.exe".to_owned(),
            remediation: Some(
                "Reinstall dokan or place dokan-shim.exe next to dokan.exe".to_owned(),
            ),
        },
    }
}

fn check_user_root_layout(user_root: &Path) -> CheckupItem {
    let display = dunce::simplified(user_root).display();
    let meta = match fs::symlink_metadata(user_root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CheckupItem {
                id: "root.layout",
                title: "User root layout".to_owned(),
                severity: CheckupSeverity::Ok,
                message: format!("User root '{display}' is not initialized yet"),
                remediation: None,
            };
        }
        Err(error) => {
            return CheckupItem {
                id: "root.layout",
                title: "User root layout".to_owned(),
                severity: CheckupSeverity::Error,
                message: format!("Cannot inspect user root '{display}': {error}"),
                remediation: None,
            };
        }
    };
    if !meta.is_dir() || crate::fs_checks::is_link(&meta) {
        return CheckupItem {
            id: "root.layout",
            title: "User root layout".to_owned(),
            severity: CheckupSeverity::Error,
            message: format!("User root '{display}' must be an ordinary directory"),
            remediation: Some(
                "Choose a regular directory with --root or DOKAN_ROOT rather than a link or file"
                    .to_owned(),
            ),
        };
    }
    match InstallStore::open_if_initialized(user_root) {
        Ok(Some(_)) => CheckupItem {
            id: "root.layout",
            title: "User root layout".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("User root '{display}' layout is valid"),
            remediation: None,
        },
        Ok(None) => CheckupItem {
            id: "root.layout",
            title: "User root layout".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("User root '{display}' has no install state yet"),
            remediation: None,
        },
        Err(error) => CheckupItem {
            id: "root.layout",
            title: "User root layout".to_owned(),
            severity: CheckupSeverity::Error,
            message: format!("User root layout error: {error}"),
            remediation: Some(
                "Inspect conflicting files or links in the dokan root before installing".to_owned(),
            ),
        },
    }
}

fn check_global_root_acl(global_root: Option<&Path>) -> CheckupItem {
    let Some(global_root) = global_root else {
        return CheckupItem {
            id: "root.global_acl",
            title: "Global root permissions".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "No global root configured".to_owned(),
            remediation: None,
        };
    };
    let display = dunce::simplified(global_root).display();
    if !global_root.exists() {
        return CheckupItem {
            id: "root.global_acl",
            title: "Global root permissions".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("Global root '{display}' is not initialized"),
            remediation: None,
        };
    }
    #[cfg(windows)]
    match crate::verify_global_root(global_root) {
        Ok(()) => CheckupItem {
            id: "root.global_acl",
            title: "Global root permissions".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!("Global root '{display}' ownership and ACL are protected"),
            remediation: None,
        },
        Err(error) => CheckupItem {
            id: "root.global_acl",
            title: "Global root permissions".to_owned(),
            severity: CheckupSeverity::Error,
            message: format!("Global root '{display}' failed security checks: {error}"),
            remediation: Some(
                "Ensure the global root is owned by Administrators or SYSTEM and blocks non-admin writes"
                    .to_owned(),
            ),
        },
    }
    #[cfg(not(windows))]
    CheckupItem {
        id: "root.global_acl",
        title: "Global root permissions".to_owned(),
        severity: CheckupSeverity::Ok,
        message: "Global root ACL check skipped on non-Windows host".to_owned(),
        remediation: None,
    }
}

fn check_shims_on_path(input: &CheckupInput) -> CheckupItem {
    let mut missing = Vec::new();
    let user_has_state = InstallStore::has_install_state(&input.user_root);
    if user_has_state {
        let user_shims = input.user_root.join(crate::layout::SHIMS_DIR);
        if let Some(issue) = check_scope_shims_path(
            "user",
            input.user_environment.as_ref(),
            input.search_path.as_deref(),
            &user_shims,
        ) {
            missing.push(issue);
        }
    }
    let global_has_state = input
        .global_root
        .as_deref()
        .is_some_and(InstallStore::has_install_state);
    if global_has_state && let Some(global_root) = &input.global_root {
        let global_shims = global_root.join(crate::layout::SHIMS_DIR);
        if let Some(issue) = check_scope_shims_path(
            "machine",
            input.machine_environment.as_ref(),
            None,
            &global_shims,
        ) {
            missing.push(issue);
        }
    }
    if missing.is_empty() {
        CheckupItem {
            id: "shims.path",
            title: "Shims directory on PATH".to_owned(),
            severity: CheckupSeverity::Ok,
            message: if user_has_state || global_has_state {
                "Shims directory is present on PATH".to_owned()
            } else {
                "Skipped until install state is initialized".to_owned()
            },
            remediation: None,
        }
    } else {
        CheckupItem {
            id: "shims.path",
            title: "Shims directory on PATH".to_owned(),
            severity: CheckupSeverity::Warning,
            message: missing.join(", "),
            remediation: Some(
                "Add the shims directory to PATH or run an interactive install".to_owned(),
            ),
        }
    }
}

/// Verify that a scope's shims directory is reachable via `PATH` or its Dokan path variable.
fn check_scope_shims_path(
    scope_label: &str,
    env_target: Option<&crate::EnvironmentTarget>,
    fallback_search_path: Option<&std::ffi::OsStr>,
    shims_dir: &Path,
) -> Option<String> {
    let (raw_path, expandable) = env_target
        .and_then(|target| target.read_path_value("PATH").ok().flatten())
        .or_else(|| fallback_search_path.map(|path| (path.to_string_lossy().into_owned(), true)))
        .unwrap_or_default();
    if path_contains_dir(&raw_path, shims_dir) {
        return None;
    }
    if let Some(target) = env_target {
        let dokan_var = target.dokan_path_var();
        let dokan_ref = target.dokan_path_reference();
        let dokan_path = target
            .read_raw_text(dokan_var)
            .ok()
            .flatten()
            .unwrap_or_default();
        if path_contains_dir(&dokan_path, shims_dir) {
            let has_ref = raw_path
                .split(';')
                .any(|entry| crate::install::same_path(entry, dokan_ref));
            if !has_ref {
                return Some(format!("{scope_label} PATH is missing '{dokan_ref}'"));
            }
            if !expandable {
                return Some(format!(
                    "{scope_label} PATH must be REG_EXPAND_SZ to expand '{dokan_ref}'"
                ));
            }
            return None;
        }
    }
    Some(format!(
        "{scope_label} PATH is missing '{}'",
        dunce::simplified(shims_dir).display()
    ))
}

fn path_contains_dir(raw_path: &str, target: &Path) -> bool {
    let direct = dunce::simplified(target).to_string_lossy();
    let canonical = target
        .canonicalize()
        .ok()
        .map(|p| dunce::simplified(&p).to_string_lossy().into_owned());
    raw_path.split(';').filter(|p| !p.is_empty()).any(|entry| {
        crate::install::same_path(entry, &direct)
            || canonical
                .as_deref()
                .is_some_and(|canon| crate::install::same_path(entry, canon))
    })
}

fn check_pending_recovery(input: &CheckupInput) -> CheckupItem {
    let mut pending = Vec::new();
    match InstallStore::pending_recovery_readonly(&input.user_root) {
        Ok(items) => pending.extend(items),
        Err(error) => pending.push(format!("user state inspection failed: {error}")),
    }
    if let Some(global_root) = &input.global_root
        && InstallStore::has_install_state(global_root)
    {
        match InstallStore::pending_recovery_readonly(global_root) {
            Ok(items) => pending.extend(items.into_iter().map(|item| format!("global {item}"))),
            Err(error) => pending.push(format!("global state inspection failed: {error}")),
        }
    }
    let bucket_health = BucketStore::new(&input.user_root).check_health_readonly();
    if let Some(err) = bucket_health.transaction_error {
        pending.push(format!("bucket transaction: {err}"));
    }
    if pending.is_empty() {
        CheckupItem {
            id: "state.recovery",
            title: "Pending recovery".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "No interrupted transactions found".to_owned(),
            remediation: None,
        }
    } else {
        CheckupItem {
            id: "state.recovery",
            title: "Pending recovery".to_owned(),
            severity: CheckupSeverity::Warning,
            message: format!("Pending recovery items: {}", pending.join(", ")),
            remediation: Some(
                "Run a dokan install, update, uninstall, or bucket command to settle recovery"
                    .to_owned(),
            ),
        }
    }
}

fn check_buckets(user_root: &Path) -> Vec<CheckupItem> {
    let health = BucketStore::new(user_root).check_health_readonly();
    let mut items = Vec::with_capacity(2);
    if let Some(error) = health.registry_error {
        items.push(CheckupItem {
            id: "buckets.registry",
            title: "Bucket registry".to_owned(),
            severity: CheckupSeverity::Error,
            message: error,
            remediation: Some("Inspect or repair state/buckets.json".to_owned()),
        });
        return items;
    }
    if health.bucket_count == 0 {
        items.push(CheckupItem {
            id: "buckets.registry",
            title: "Bucket registry".to_owned(),
            severity: CheckupSeverity::Warning,
            message: "No buckets are registered".to_owned(),
            remediation: Some("Run 'dokan bucket add main' to add the default bucket".to_owned()),
        });
    } else {
        items.push(CheckupItem {
            id: "buckets.registry",
            title: "Bucket registry".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!(
                "{} bucket{} registered",
                health.bucket_count,
                if health.bucket_count == 1 { "" } else { "s" }
            ),
            remediation: None,
        });
    }

    if !health.broken_local.is_empty() || !health.dirty_git.is_empty() {
        let mut details = Vec::new();
        for (name, err) in &health.broken_local {
            details.push(format!("{name}: {err}"));
        }
        for (name, err) in &health.dirty_git {
            details.push(format!("{name}: {err}"));
        }
        let has_broken_local = !health.broken_local.is_empty();
        items.push(CheckupItem {
            id: "buckets.checkout",
            title: "Bucket checkouts".to_owned(),
            severity: if has_broken_local {
                CheckupSeverity::Error
            } else {
                CheckupSeverity::Warning
            },
            message: format!("Bucket checkouts need attention: {}", details.join(", ")),
            remediation: Some(if has_broken_local {
                "Restore missing local bucket directories or remove them with 'dokan bucket rm NAME', and preserve local changes in managed checkouts"
                    .to_owned()
            } else {
                "Preserve local changes outside the managed checkout before updating".to_owned()
            }),
        });
    } else if health.bucket_count > 0 {
        items.push(CheckupItem {
            id: "buckets.checkout",
            title: "Bucket checkouts".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "All registered bucket checkouts are clean and accessible".to_owned(),
            remediation: None,
        });
    }
    items
}

fn check_search_quarantine(user_root: &Path) -> CheckupItem {
    match crate::catalog::count_search_quarantine(user_root) {
        Ok(0) => CheckupItem {
            id: "cache.search_quarantine",
            title: "Search cache quarantine".to_owned(),
            severity: CheckupSeverity::Ok,
            message: "No quarantined search cache databases".to_owned(),
            remediation: None,
        },
        Ok(count) => CheckupItem {
            id: "cache.search_quarantine",
            title: "Search cache quarantine".to_owned(),
            severity: CheckupSeverity::Warning,
            message: format!(
                "{count} quarantined search cache database{} found under cache/search",
                if count == 1 { "" } else { "s" }
            ),
            remediation: Some(
                "Run 'dokan cleanup --all --cache' or 'dokan cache rm --all' to remove quarantined search cache files"
                    .to_owned(),
            ),
        },
        Err(error) => CheckupItem {
            id: "cache.search_quarantine",
            title: "Search cache quarantine".to_owned(),
            severity: CheckupSeverity::Warning,
            message: format!("Could not inspect cache/search: {error}"),
            remediation: None,
        },
    }
}

fn check_package_integrity(input: &CheckupInput) -> CheckupItem {
    let mut healthy = 0usize;
    let mut broken = Vec::new();
    match InstallStore::inspect_packages_readonly(&input.user_root) {
        Ok((ok, errs)) => {
            healthy += ok;
            broken.extend(errs);
        }
        Err(error) => broken.push(("user root".to_owned(), error.to_string())),
    }
    if let Some(global_root) = &input.global_root
        && InstallStore::has_install_state(global_root)
    {
        match InstallStore::inspect_packages_readonly(global_root) {
            Ok((ok, errs)) => {
                healthy += ok;
                broken.extend(
                    errs.into_iter()
                        .map(|(name, err)| (format!("{name} (global)"), err)),
                );
            }
            Err(error) => broken.push(("global root".to_owned(), error.to_string())),
        }
    }
    if broken.is_empty() {
        CheckupItem {
            id: "packages.integrity",
            title: "Installed packages".to_owned(),
            severity: CheckupSeverity::Ok,
            message: format!(
                "{healthy} installed package{} passed integrity checks",
                if healthy == 1 { "" } else { "s" }
            ),
            remediation: None,
        }
    } else {
        let details = broken
            .iter()
            .map(|(name, err)| format!("{name}: {err}"))
            .collect::<Vec<_>>()
            .join(", ");
        CheckupItem {
            id: "packages.integrity",
            title: "Installed packages".to_owned(),
            severity: CheckupSeverity::Error,
            message: format!("Corrupt or unreadable packages: {details}"),
            remediation: Some(
                "Inspect the affected apps/<name> directories or reinstall those packages"
                    .to_owned(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input(user_root: PathBuf, launcher: PathBuf, ps_dir: PathBuf) -> CheckupInput {
        CheckupInput {
            user_root,
            global_root: None,
            shim_launcher: Some(launcher),
            powershell: None,
            search_path: Some(ps_dir.into_os_string()),
            user_environment: None,
            machine_environment: None,
        }
    }

    fn ok_probes() -> SystemProbes {
        SystemProbes {
            user_volume_fs: Some(Ok("NTFS".to_owned())),
            global_volume_fs: None,
            long_paths_enabled: Some(Ok(true)),
            defender_exclusion: DefenderStatus::Excluded,
        }
    }

    fn find<'a>(report: &'a CheckupReport, id: &str) -> &'a CheckupItem {
        report.items.iter().find(|item| item.id == id).unwrap()
    }

    #[test]
    fn probes_report_ntfs_long_paths_and_defender_states() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("dokan-shim.exe");
        fs::write(&launcher, b"shim").unwrap();
        let ps = dir.path().join("pwsh.exe");
        fs::write(&ps, b"ps").unwrap();
        let input = base_input(dir.path().join("absent"), launcher, dir.path().to_owned());

        let report = run_checkup_with_probes(
            &input,
            &SystemProbes {
                user_volume_fs: Some(Ok("exFAT".to_owned())),
                global_volume_fs: None,
                long_paths_enabled: Some(Ok(false)),
                defender_exclusion: DefenderStatus::NotExcluded,
            },
        );
        assert_eq!(
            find(&report, "filesystem.ntfs").severity,
            CheckupSeverity::Error
        );
        assert_eq!(
            find(&report, "windows.long_paths").severity,
            CheckupSeverity::Warning
        );
        assert!(find(&report, "windows.long_paths").remediation.is_some());
        assert_eq!(
            find(&report, "windows.defender").severity,
            CheckupSeverity::Warning
        );

        let skipped = run_checkup_with_probes(
            &input,
            &SystemProbes {
                defender_exclusion: DefenderStatus::AccessDenied,
                ..ok_probes()
            },
        );
        assert_eq!(
            find(&skipped, "windows.defender").severity,
            CheckupSeverity::Ok
        );
        assert!(
            find(&skipped, "windows.defender")
                .message
                .contains("requires administrator rights")
        );
        assert!(!dir.path().join("absent").exists());
    }

    #[test]
    fn missing_launcher_and_invalid_powershell_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut input = base_input(
            dir.path().join("absent"),
            dir.path().join("missing-shim.exe"),
            dir.path().to_owned(),
        );
        input.powershell = Some(dir.path().join("missing-pwsh.exe"));
        let report = run_checkup_with_probes(&input, &ok_probes());
        assert_eq!(
            find(&report, "shims.launcher").severity,
            CheckupSeverity::Error
        );
        assert_eq!(
            find(&report, "powershell.engine").severity,
            CheckupSeverity::Error
        );
        assert!(report.has_errors());

        input.powershell = None;
        let report = run_checkup_with_probes(&input, &ok_probes());
        assert_eq!(
            find(&report, "powershell.engine").severity,
            CheckupSeverity::Warning
        );
    }

    #[test]
    fn path_contains_dir_matches_case_and_trailing_slashes() {
        let target = Path::new(r"C:\Users\Test\Dokan\shims");
        assert!(path_contains_dir(
            r"C:\Windows;c:\users\test\dokan\shims\",
            target
        ));
        assert!(!path_contains_dir(r"C:\Windows;C:\Tools", target));
    }
}
