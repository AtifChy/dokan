//! CLI-only user destination selection. Core operations own validation and native mutations.
#[cfg(windows)]
use std::{ffi::OsStr, path::PathBuf};

#[cfg(windows)]
const SHORTCUT_DIRECTORY: &str = r"Microsoft\Windows\Start Menu\Programs\dokan Apps";
#[cfg(windows)]
const MODULE_DIRECTORY: &str = r"dokan\modules";
#[cfg(windows)]
const GLOBAL_MODULE_DIRECTORY: &str = "modules";

/// Select per-user destinations without creating folders for recipes that do not need them.
#[cfg(windows)]
pub(super) fn user_targets() -> dokan_core::IntegrationTargets {
    targets(
        std::env::var_os("APPDATA").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
}

/// Select machine-wide destinations under ProgramData and the global root.
#[cfg(windows)]
pub(crate) fn global_targets(global_root: &std::path::Path) -> dokan_core::IntegrationTargets {
    global_targets_from(std::env::var_os("ProgramData").as_deref(), global_root)
}

/// Build global destinations from explicit inputs so tests never touch ProgramData.
#[cfg(windows)]
fn global_targets_from(
    program_data: Option<&OsStr>,
    global_root: &std::path::Path,
) -> dokan_core::IntegrationTargets {
    let shortcuts = program_data
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(SHORTCUT_DIRECTORY));
    let modules = global_root
        .is_absolute()
        .then(|| global_root.join(GLOBAL_MODULE_DIRECTORY));
    dokan_core::IntegrationTargets { shortcuts, modules }
}

/// Keep profile selection testable without changing the process environment or consulting Scoop.
#[cfg(windows)]
fn targets(roaming: Option<&OsStr>, local: Option<&OsStr>) -> dokan_core::IntegrationTargets {
    let absolute = |value: Option<&OsStr>, child| {
        value
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(child))
    };
    dokan_core::IntegrationTargets {
        shortcuts: absolute(roaming, SHORTCUT_DIRECTORY),
        modules: absolute(local, MODULE_DIRECTORY),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Preserve user profile spellings and leave unavailable capabilities explicit.
    #[test]
    fn user_destinations_are_explicit_absolute_and_separate_from_scoop() {
        let result = targets(
            Some(OsStr::new(r"C:\Users\Example\Roaming")),
            Some(OsStr::new(r"C:\Users\Example\Local")),
        );
        assert_eq!(
            result.shortcuts.unwrap(),
            PathBuf::from(
                r"C:\Users\Example\Roaming\Microsoft\Windows\Start Menu\Programs\dokan Apps"
            )
        );
        assert_eq!(
            result.modules.unwrap(),
            PathBuf::from(r"C:\Users\Example\Local\dokan\modules")
        );
        let result = targets(Some(OsStr::new("relative")), None);
        assert!(result.shortcuts.is_none() && result.modules.is_none());
    }

    /// Global destinations use ProgramData Start Menu and the global root modules directory.
    #[test]
    fn global_destinations_are_explicit_and_under_program_data() {
        let result = global_targets_from(
            Some(OsStr::new(r"C:\ProgramData")),
            std::path::Path::new(r"C:\ProgramData\dokan"),
        );
        assert_eq!(
            result.shortcuts.unwrap(),
            PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\dokan Apps")
        );
        assert_eq!(
            result.modules.unwrap(),
            PathBuf::from(r"C:\ProgramData\dokan\modules")
        );
        let result = global_targets_from(Some(OsStr::new("relative")), std::path::Path::new("rel"));
        assert!(result.shortcuts.is_none() && result.modules.is_none());
    }
}
