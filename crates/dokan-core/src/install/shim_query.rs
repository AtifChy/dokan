//! Read-only shim inspection, target and interpreter resolution, and argument quoting.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

use super::{CustomShim, InstallStore, InstalledPackage, InstalledShim, StateError};

const TARGET_EXTENSIONS: [&str; 5] = ["exe", "com", "bat", "cmd", "ps1"];
const SCRIPT_EXTENSIONS: [&str; 3] = ["cmd", "bat", "ps1"];
const BATCH_EXTENSIONS: [&str; 2] = ["bat", "cmd"];
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// Execution kind reported for an installed or custom shim entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimKind {
    Application,
    ExternalScript,
}

impl ShimKind {
    /// Return the Scoop-compatible label for this shim kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Application => "Application",
            Self::ExternalScript => "ExternalScript",
        }
    }
}

/// Read-only description of one installed or custom shim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimInfo {
    pub name: String,
    pub path: PathBuf,
    pub target: PathBuf,
    pub source: String,
    pub kind: ShimKind,
    pub hidden: bool,
}

/// Result of looking up a single shim name together with competing providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimLookup {
    pub shim: ShimInfo,
    pub alternatives: Vec<String>,
}

/// Errors produced when resolving shim targets, interpreters, or fixed arguments.
#[derive(Debug, thiserror::Error)]
pub enum ShimTargetError {
    #[error("command target '{target:?}' was not found in the caller PATH")]
    NotFound { target: OsString },
    #[error("custom shim arguments must be valid UTF-8 text without line breaks or NUL")]
    InvalidArgument,
    #[error(transparent)]
    State(#[from] StateError),
}

/// List package-owned and custom shims under one root without creating storage.
pub fn list_shims_readonly(
    root: &Path,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<Vec<ShimInfo>, StateError> {
    let packages = InstallStore::list_readonly(root)?;
    let customs = InstallStore::custom_shims_readonly(root)?;
    let shim_directory = InstallStore::shims_dir(root);
    Ok(packages
        .iter()
        .flat_map(|package| package_shims(package, path_env, pathext))
        .chain(
            customs
                .iter()
                .map(|record| custom_info(record, &shim_directory, path_env, pathext)),
        )
        .collect())
}

/// Find the active shim for `name` under one root and return all matching providers.
pub fn find_shim_readonly(
    root: &Path,
    name: &str,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<Option<ShimLookup>, StateError> {
    let packages = InstallStore::list_readonly(root)?;
    let customs = InstallStore::custom_shims_readonly(root)?;
    let shim_directory = InstallStore::shims_dir(root);
    let mut providers = packages
        .iter()
        .flat_map(|package| package_shims(package, path_env, pathext))
        .filter(|shim| shim.name.eq_ignore_ascii_case(name))
        .collect::<Vec<_>>();
    let selected = if providers.len() > 1 {
        InstallStore::selected_shim_provider_readonly(root, name)?
    } else {
        None
    };
    let alternatives = providers
        .iter()
        .map(|shim| shim.source.clone())
        .collect::<Vec<_>>();
    let selected_index = selected
        .as_ref()
        .and_then(|selected| providers.iter().position(|shim| &shim.source == selected));
    let shim = selected_index
        .map(|index| providers.remove(index))
        .or_else(|| (!providers.is_empty()).then(|| providers.remove(0)))
        .or_else(|| {
            customs
                .iter()
                .map(|record| custom_info(record, &shim_directory, path_env, pathext))
                .find(|shim| shim.name.eq_ignore_ascii_case(name))
        });
    Ok(shim.map(|shim| ShimLookup { shim, alternatives }))
}

/// Resolve an explicit path, a shim in the supplied roots, or an executable on `path_env`.
pub fn resolve_shim_target(
    roots: &[&Path],
    command: &OsStr,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<PathBuf, ShimTargetError> {
    let path = PathBuf::from(command);
    let has_separator = command.to_string_lossy().contains(['\\', '/']);
    if path.is_absolute() || has_separator {
        return regular_target(&path).map_err(ShimTargetError::from);
    }

    let name = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
    for root in roots {
        if let Some(target) = resolve_in_root(root, name)? {
            return Ok(target);
        }
    }

    find_on_path(command, path_env, pathext)
}

/// Resolve the interpreter required to launch a batch or PowerShell script shim target.
pub fn resolve_script_interpreter(
    target: &Path,
    comspec: Option<&OsStr>,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<Option<PathBuf>, ShimTargetError> {
    let extension = target
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("ps1") {
        return find_on_path(OsStr::new("powershell.exe"), path_env, pathext).map(Some);
    }
    if BATCH_EXTENSIONS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        if let Some(comspec) = comspec {
            return regular_target(Path::new(comspec))
                .map(Some)
                .map_err(ShimTargetError::from);
        }
        return find_on_path(OsStr::new("cmd.exe"), path_env, pathext).map(Some);
    }
    Ok(None)
}

/// Quote fixed argument tokens using Windows process command-line escaping rules.
pub fn quote_shim_arguments(arguments: &[OsString]) -> Result<Option<String>, ShimTargetError> {
    let mut quoted = Vec::with_capacity(arguments.len());
    for argument in arguments {
        let argument = argument.to_str().ok_or(ShimTargetError::InvalidArgument)?;
        if argument.contains(['\0', '\r', '\n']) {
            return Err(ShimTargetError::InvalidArgument);
        }
        quoted.push(quote_windows_argument(argument));
    }
    Ok((!quoted.is_empty()).then(|| quoted.join(" ")))
}

/// Report whether an earlier directory on `path_env` shadows this shim executable.
fn is_hidden(
    name: &str,
    shim_directory: &Path,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> bool {
    let Some(path) = path_env else {
        return true;
    };
    let extensions = pathext.and_then(OsStr::to_str).unwrap_or(DEFAULT_PATHEXT);
    let candidates = extensions
        .split(';')
        .map(|extension| {
            shim_directory.join(format!(
                "{name}.{}",
                extension.trim().trim_start_matches('.')
            ))
        })
        .collect::<Vec<_>>();
    for directory in env::split_paths(path) {
        if same_path(&directory, shim_directory) {
            return false;
        }
        if candidates.iter().any(|candidate| {
            candidate
                .file_name()
                .is_some_and(|file| directory.join(file).is_file())
        }) {
            return true;
        }
    }
    true
}

fn package_shims<'a>(
    package: &'a InstalledPackage,
    path_env: Option<&'a OsStr>,
    pathext: Option<&'a OsStr>,
) -> impl Iterator<Item = ShimInfo> + 'a {
    package
        .record
        .shims
        .iter()
        .map(move |record| shim_info(package, record, path_env, pathext))
}

fn shim_info(
    package: &InstalledPackage,
    record: &InstalledShim,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> ShimInfo {
    let target = if record.external {
        record.target.clone()
    } else {
        package.prefix.join(&record.target)
    };
    let kind = match target.extension().and_then(OsStr::to_str) {
        Some(ext)
            if SCRIPT_EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known)) =>
        {
            ShimKind::ExternalScript
        }
        _ => ShimKind::Application,
    };
    let path = package.shims_directory.join(format!("{}.exe", record.name));
    ShimInfo {
        name: record.name.clone(),
        path,
        hidden: is_hidden(&record.name, &package.shims_directory, path_env, pathext),
        target,
        source: if record.external {
            "External".to_owned()
        } else {
            package.record.name.clone()
        },
        kind,
    }
}

fn custom_info(
    record: &CustomShim,
    shim_directory: &Path,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> ShimInfo {
    ShimInfo {
        name: record.name.clone(),
        path: shim_directory.join(format!("{}.exe", record.name)),
        target: record.target.clone(),
        source: "External".to_owned(),
        kind: ShimKind::Application,
        hidden: is_hidden(&record.name, shim_directory, path_env, pathext),
    }
}

/// Resolve a custom or package-owned shim target inside one root without creating storage.
fn resolve_in_root(root: &Path, name: &str) -> Result<Option<PathBuf>, StateError> {
    if let Some(record) = InstallStore::custom_shims_readonly(root)?
        .into_iter()
        .find(|record| record.name.eq_ignore_ascii_case(name))
    {
        return regular_target(&record.target).map(Some);
    }
    if !InstallStore::has_install_state(root) {
        return Ok(None);
    }
    let selected = InstallStore::selected_shim_provider_readonly(root, name)?;
    if let Some(package) = InstallStore::list_readonly(root)?
        .into_iter()
        .find(|package| Some(package.record.name.as_str()) == selected.as_deref())
        && let Some(record) = package
            .record
            .shims
            .iter()
            .find(|shim| shim.name.eq_ignore_ascii_case(name))
    {
        let target = if record.external {
            record.target.clone()
        } else {
            package.prefix.join(&record.target)
        };
        return regular_target(&target).map(Some);
    }
    Ok(None)
}

fn regular_target(path: &Path) -> Result<PathBuf, StateError> {
    let resolved = fs::canonicalize(path).map_err(|source| StateError::Io {
        operation: "resolve shim target",
        path: path.to_owned(),
        source,
    })?;
    let metadata = fs::metadata(&resolved).map_err(|source| StateError::Io {
        operation: "inspect shim target",
        path: resolved.clone(),
        source,
    })?;
    if !metadata.is_file()
        || !resolved
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| {
                TARGET_EXTENSIONS
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
    {
        return Err(StateError::Invalid {
            path: resolved,
            reason: "custom shim targets must be EXE, COM, BAT, CMD, or PS1 files",
        });
    }
    Ok(resolved)
}

fn find_on_path(
    command: &OsStr,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<PathBuf, ShimTargetError> {
    let name = Path::new(command);
    let extension = pathext.and_then(OsStr::to_str).unwrap_or(DEFAULT_PATHEXT);
    let extensions = if name.extension().is_some() {
        vec![OsString::new()]
    } else {
        extension
            .split(';')
            .filter(|value| {
                TARGET_EXTENSIONS.iter().any(|known| {
                    value
                        .trim()
                        .trim_start_matches('.')
                        .eq_ignore_ascii_case(known)
                })
            })
            .map(|value| OsString::from(value.trim().trim_start_matches('.')))
            .collect()
    };
    let path = path_env.ok_or_else(|| ShimTargetError::NotFound {
        target: command.to_owned(),
    })?;
    for directory in env::split_paths(path) {
        if !directory.is_absolute() {
            continue;
        }
        for extension in &extensions {
            let candidate = if extension.is_empty() {
                directory.join(name)
            } else {
                directory.join(name).with_extension(extension)
            };
            if candidate.is_file() {
                return regular_target(&candidate).map_err(ShimTargetError::from);
            }
        }
    }
    Err(ShimTargetError::NotFound {
        target: command.to_owned(),
    })
}

fn quote_windows_argument(argument: &str) -> String {
    let mut output = String::from("\"");
    let mut slashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => slashes += 1,
            '"' => {
                output.push_str(&"\\".repeat(slashes * 2 + 1));
                output.push('"');
                slashes = 0;
            }
            _ => {
                output.push_str(&"\\".repeat(slashes));
                output.push(character);
                slashes = 0;
            }
        }
    }
    output.push_str(&"\\".repeat(slashes * 2));
    output.push('"');
    output
}

fn same_path(left: &Path, right: &Path) -> bool {
    let left = fs::canonicalize(left).unwrap_or_else(|_| left.to_owned());
    let right = fs::canonicalize(right).unwrap_or_else(|_| right.to_owned());
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_shim_arguments_handles_windows_escaping_and_rejects_control_chars() {
        assert_eq!(quote_shim_arguments(&[]).unwrap(), None);
        let args = [
            OsString::from("plain"),
            OsString::from("two words"),
            OsString::from(r#"a\"b\"#),
        ];
        assert_eq!(
            quote_shim_arguments(&args).unwrap().as_deref(),
            Some(r#""plain" "two words" "a\\\"b\\""#)
        );
        for bad in ["line\nbreak", "cr\rbreak", "nul\0byte"] {
            assert!(matches!(
                quote_shim_arguments(&[OsString::from(bad)]),
                Err(ShimTargetError::InvalidArgument)
            ));
        }
    }

    #[test]
    fn resolve_target_interpreter_and_shadowing_use_explicit_paths() {
        let dir = tempfile::tempdir().unwrap();
        let shims = dir.path().join("shims");
        let other = dir.path().join("other");
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&other).unwrap();
        let exe = other.join("tool.exe");
        let ps1 = other.join("script.ps1");
        let cmd = other.join("script.cmd");
        let txt = other.join("note.txt");
        let shell = other.join("powershell.exe");
        let comspec = other.join("cmd.exe");
        for path in [&exe, &ps1, &cmd, &txt, &shell, &comspec] {
            fs::write(path, b"fixture").unwrap();
        }
        let search = env::join_paths([other.clone(), shims.clone()]).unwrap();
        let pathext = OsStr::new(".EXE;.CMD;.PS1");

        assert_eq!(
            resolve_shim_target(&[], exe.as_os_str(), Some(&search), Some(pathext)).unwrap(),
            fs::canonicalize(&exe).unwrap()
        );
        assert_eq!(
            resolve_shim_target(&[], OsStr::new("tool"), Some(&search), Some(pathext)).unwrap(),
            fs::canonicalize(&exe).unwrap()
        );
        assert!(resolve_shim_target(&[], txt.as_os_str(), Some(&search), Some(pathext)).is_err());
        assert!(matches!(
            resolve_shim_target(&[], OsStr::new("missing"), Some(&search), Some(pathext)),
            Err(ShimTargetError::NotFound { .. })
        ));

        assert_eq!(
            resolve_script_interpreter(&ps1, None, Some(&search), Some(pathext)).unwrap(),
            Some(fs::canonicalize(&shell).unwrap())
        );
        assert_eq!(
            resolve_script_interpreter(
                &cmd,
                Some(comspec.as_os_str()),
                Some(&search),
                Some(pathext)
            )
            .unwrap(),
            Some(fs::canonicalize(&comspec).unwrap())
        );
        assert_eq!(
            resolve_script_interpreter(
                &exe,
                Some(comspec.as_os_str()),
                Some(&search),
                Some(pathext)
            )
            .unwrap(),
            None
        );

        assert!(is_hidden("tool", &shims, Some(&search), Some(pathext)));
        let shims_first = env::join_paths([shims.clone(), other]).unwrap();
        assert!(!is_hidden(
            "tool",
            &shims,
            Some(&shims_first),
            Some(pathext)
        ));
        assert!(is_hidden("tool", &shims, None, Some(pathext)));
    }
}
