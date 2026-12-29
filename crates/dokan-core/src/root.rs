//! Explicit opt-in default root resolution. Stores never call these implicitly.

use std::{env, ffi::OsString, path::PathBuf};

pub const DOKAN_ROOT_ENV: &str = "DOKAN_ROOT";
pub const DOKAN_GLOBAL_ROOT_ENV: &str = "DOKAN_GLOBAL_ROOT";
const DOKAN_DIR: &str = "dokan";
const DOKAN_DOT_DIR: &str = ".dokan";

/// Resolve the user root from an explicit path, `DOKAN_ROOT`, `LOCALAPPDATA`, or `USERPROFILE`.
pub fn resolve_default_root(explicit: Option<PathBuf>) -> Option<PathBuf> {
    resolve_root_with(explicit, |key| env::var_os(key))
}

/// Resolve the global root from `DOKAN_GLOBAL_ROOT` or `ProgramData`.
pub fn resolve_default_global_root() -> Option<PathBuf> {
    resolve_global_root_with(|key| env::var_os(key))
}

/// Resolve the user root using a caller-supplied environment lookup function.
pub fn resolve_root_with(
    explicit: Option<PathBuf>,
    mut env_var: impl FnMut(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    explicit
        .or_else(|| non_empty(&mut env_var, DOKAN_ROOT_ENV).map(PathBuf::from))
        .or_else(|| {
            non_empty(&mut env_var, "LOCALAPPDATA").map(|p| PathBuf::from(p).join(DOKAN_DIR))
        })
        .or_else(|| {
            non_empty(&mut env_var, "USERPROFILE").map(|p| PathBuf::from(p).join(DOKAN_DOT_DIR))
        })
}

/// Resolve the global root using a caller-supplied environment lookup function.
pub fn resolve_global_root_with(
    mut env_var: impl FnMut(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    non_empty(&mut env_var, DOKAN_GLOBAL_ROOT_ENV)
        .map(PathBuf::from)
        .or_else(|| {
            non_empty(&mut env_var, "ProgramData").map(|p| PathBuf::from(p).join(DOKAN_DIR))
        })
}

fn non_empty(env_var: &mut impl FnMut(&str) -> Option<OsString>, key: &str) -> Option<OsString> {
    env_var(key).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl FnMut(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn user_root_follows_explicit_then_env_precedence() {
        let all = [
            (DOKAN_ROOT_ENV, "env-root"),
            ("LOCALAPPDATA", "local-app-data"),
            ("USERPROFILE", "user-profile"),
        ];
        assert_eq!(
            resolve_root_with(Some(PathBuf::from("explicit-root")), lookup(&all)),
            Some(PathBuf::from("explicit-root"))
        );
        assert_eq!(
            resolve_root_with(None, lookup(&all)),
            Some(PathBuf::from("env-root"))
        );

        let empty_dokan_root = [
            (DOKAN_ROOT_ENV, ""),
            ("LOCALAPPDATA", "local-app-data"),
            ("USERPROFILE", "user-profile"),
        ];
        assert_eq!(
            resolve_root_with(None, lookup(&empty_dokan_root)),
            Some(PathBuf::from("local-app-data").join("dokan"))
        );

        let empty_local = [
            (DOKAN_ROOT_ENV, ""),
            ("LOCALAPPDATA", ""),
            ("USERPROFILE", "user-profile"),
        ];
        assert_eq!(
            resolve_root_with(None, lookup(&empty_local)),
            Some(PathBuf::from("user-profile").join(".dokan"))
        );

        assert_eq!(resolve_root_with(None, lookup(&[])), None);
    }

    #[test]
    fn global_root_follows_env_precedence() {
        let both = [
            (DOKAN_GLOBAL_ROOT_ENV, "global-root"),
            ("ProgramData", "program-data"),
        ];
        assert_eq!(
            resolve_global_root_with(lookup(&both)),
            Some(PathBuf::from("global-root"))
        );

        let empty_override = [(DOKAN_GLOBAL_ROOT_ENV, ""), ("ProgramData", "program-data")];
        assert_eq!(
            resolve_global_root_with(lookup(&empty_override)),
            Some(PathBuf::from("program-data").join("dokan"))
        );

        let empty_all = [(DOKAN_GLOBAL_ROOT_ENV, ""), ("ProgramData", "")];
        assert_eq!(resolve_global_root_with(lookup(&empty_all)), None);
        assert_eq!(resolve_global_root_with(lookup(&[])), None);
    }
}
