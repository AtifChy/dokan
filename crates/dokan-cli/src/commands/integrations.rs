//! CLI-only user destination selection. Core operations own validation and native mutations.
#[cfg(windows)]
use std::{ffi::OsStr, path::PathBuf};

#[cfg(windows)]
const SHORTCUT_DIRECTORY: &str = r"Microsoft\Windows\Start Menu\Programs\Dokan Apps";
#[cfg(windows)]
const MODULE_DIRECTORY: &str = r"dokan\modules";

/// Select per-user destinations without creating folders for recipes that do not need them.
#[cfg(windows)]
pub(super) fn user_targets() -> dokan_core::IntegrationTargets {
    targets(
        std::env::var_os("APPDATA").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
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
                r"C:\Users\Example\Roaming\Microsoft\Windows\Start Menu\Programs\Dokan Apps"
            )
        );
        assert_eq!(
            result.modules.unwrap(),
            PathBuf::from(r"C:\Users\Example\Local\dokan\modules")
        );
        let result = targets(Some(OsStr::new("relative")), None);
        assert!(result.shortcuts.is_none() && result.modules.is_none());
    }
}
