//! Read-only shim inspection, target and interpreter resolution, and argument quoting.

use std::{
    collections::HashSet,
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
    pub arguments: Option<String>,
    /// Expected fingerprint recorded when the selected launcher was published.
    pub launcher_sha256: Option<String>,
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
    let total = packages
        .iter()
        .map(|package| package.record.shims.len())
        .sum::<usize>()
        + customs.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    let shim_directory = InstallStore::shims_dir(root);
    let shadow = if total == 1 {
        ShadowIndex::for_one(&shim_directory, path_env, pathext)
    } else {
        ShadowIndex::for_many(&shim_directory, path_env, pathext)
    };
    Ok(packages
        .iter()
        .flat_map(|package| package_shims(package, &shadow))
        .chain(
            customs
                .iter()
                .map(|record| custom_info(record, &shim_directory, &shadow)),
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
        .flat_map(|package| {
            package
                .record
                .shims
                .iter()
                .filter(|record| record.name.eq_ignore_ascii_case(name))
                .map(move |record| (package, record))
        })
        .collect::<Vec<_>>();
    let selected = if providers.len() > 1 {
        InstallStore::selected_shim_provider_readonly(root, name)?
    } else {
        None
    };
    let alternatives = providers
        .iter()
        .map(|(package, record)| shim_source(package, record).to_owned())
        .collect::<Vec<_>>();
    let selected_index = selected.as_ref().and_then(|selected| {
        providers
            .iter()
            .position(|(package, record)| shim_source(package, record) == selected.as_str())
    });
    if let Some((package, record)) = selected_index
        .map(|index| providers.remove(index))
        .or_else(|| (!providers.is_empty()).then(|| providers.remove(0)))
    {
        let shadow = ShadowIndex::for_one(&shim_directory, path_env, pathext);
        let shim = shim_info(package, record, &shadow);
        return Ok(Some(ShimLookup {
            shim,
            alternatives,
            arguments: record.arguments.clone(),
            launcher_sha256: record
                .gui_launcher_sha256
                .as_ref()
                .or(package.record.shim_launcher_sha256.as_ref())
                .cloned(),
        }));
    }
    if let Some(record) = customs
        .iter()
        .find(|record| record.name.eq_ignore_ascii_case(name))
    {
        let shadow = ShadowIndex::for_one(&shim_directory, path_env, pathext);
        let shim = custom_info(record, &shim_directory, &shadow);
        return Ok(Some(ShimLookup {
            shim,
            alternatives,
            arguments: record.arguments.clone(),
            launcher_sha256: Some(record.launcher_sha256.clone()),
        }));
    }
    Ok(None)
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

/// Precomputed PATH shadowing state for one shim directory.
enum ShadowIndex {
    AllHidden,
    NoneHidden,
    Names(HashSet<String>),
    Preceding {
        directories: Vec<PathBuf>,
        extensions: Vec<String>,
    },
}

impl ShadowIndex {
    /// Index executable stems from PATH entries preceding `shim_directory` once.
    fn for_many(shim_directory: &Path, path_env: Option<&OsStr>, pathext: Option<&OsStr>) -> Self {
        let Some(directories) = preceding_path_dirs(shim_directory, path_env) else {
            return Self::AllHidden;
        };
        if directories.is_empty() {
            return Self::NoneHidden;
        }
        let extensions: HashSet<String> = parse_pathext(pathext).into_iter().collect();
        if extensions.is_empty() {
            return Self::NoneHidden;
        }
        let mut shadowed = HashSet::new();
        for directory in directories {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    continue;
                };
                let Some((stem, ext)) = name.rsplit_once('.') else {
                    continue;
                };
                if stem.is_empty() || !extensions.contains(&ext.to_ascii_lowercase()) {
                    continue;
                }
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                let is_regular =
                    file_type.is_file() || (file_type.is_symlink() && entry.path().is_file());
                if is_regular {
                    shadowed.insert(stem.to_lowercase());
                }
            }
        }
        Self::Names(shadowed)
    }

    /// Capture preceding PATH entries for a single shim without scanning directories.
    fn for_one(shim_directory: &Path, path_env: Option<&OsStr>, pathext: Option<&OsStr>) -> Self {
        let Some(directories) = preceding_path_dirs(shim_directory, path_env) else {
            return Self::AllHidden;
        };
        if directories.is_empty() {
            return Self::NoneHidden;
        }
        let extensions = parse_pathext(pathext);
        if extensions.is_empty() {
            return Self::NoneHidden;
        }
        Self::Preceding {
            directories,
            extensions,
        }
    }

    /// Report whether an earlier PATH entry shadows `name`.
    fn is_hidden(&self, name: &str) -> bool {
        match self {
            Self::AllHidden => true,
            Self::NoneHidden => false,
            Self::Names(shadowed) => shadowed.contains(&name.to_lowercase()),
            Self::Preceding {
                directories,
                extensions,
            } => directories.iter().any(|directory| {
                extensions
                    .iter()
                    .any(|extension| directory.join(format!("{name}.{extension}")).is_file())
            }),
        }
    }
}

/// Parse PATHEXT entries into deduplicated lowercase extensions without leading dots.
fn parse_pathext(pathext: Option<&OsStr>) -> Vec<String> {
    let raw = pathext.and_then(OsStr::to_str).unwrap_or(DEFAULT_PATHEXT);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in raw.split(';') {
        let ext = part.trim().trim_start_matches('.').to_ascii_lowercase();
        if !ext.is_empty() && seen.insert(ext.clone()) {
            out.push(ext);
        }
    }
    out
}

/// Return deduplicated canonical PATH directories appearing before `shim_directory`.
/// Returns `None` when `path_env` is absent or never contains `shim_directory`.
fn preceding_path_dirs(shim_directory: &Path, path_env: Option<&OsStr>) -> Option<Vec<PathBuf>> {
    let path = path_env?;
    let target = fs::canonicalize(shim_directory).unwrap_or_else(|_| shim_directory.to_owned());
    let target_key = target.to_string_lossy().to_lowercase();
    let mut seen = HashSet::new();
    let mut preceding = Vec::new();
    for directory in env::split_paths(path) {
        let canonical = fs::canonicalize(&directory).unwrap_or(directory);
        let key = canonical.to_string_lossy().to_lowercase();
        if key == target_key {
            return Some(preceding);
        }
        if seen.insert(key) {
            preceding.push(canonical);
        }
    }
    None
}

/// Report whether an earlier directory on `path_env` shadows this shim executable.
#[cfg(test)]
fn is_hidden(
    name: &str,
    shim_directory: &Path,
    path_env: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> bool {
    ShadowIndex::for_one(shim_directory, path_env, pathext).is_hidden(name)
}

fn shim_source<'a>(package: &'a InstalledPackage, record: &InstalledShim) -> &'a str {
    if record.external {
        "External"
    } else {
        package.record.name.as_str()
    }
}

fn package_shims<'a>(
    package: &'a InstalledPackage,
    shadow: &'a ShadowIndex,
) -> impl Iterator<Item = ShimInfo> + 'a {
    package
        .record
        .shims
        .iter()
        .map(move |record| shim_info(package, record, shadow))
}

fn shim_info(package: &InstalledPackage, record: &InstalledShim, shadow: &ShadowIndex) -> ShimInfo {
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
        _ if !record.external && target.extension().is_none() => ShimKind::ExternalScript,
        _ => ShimKind::Application,
    };
    let path = package.shims_directory.join(format!("{}.exe", record.name));
    ShimInfo {
        name: record.name.clone(),
        path,
        hidden: shadow.is_hidden(&record.name),
        target,
        source: shim_source(package, record).to_owned(),
        kind,
    }
}

fn custom_info(record: &CustomShim, shim_directory: &Path, shadow: &ShadowIndex) -> ShimInfo {
    ShimInfo {
        name: record.name.clone(),
        path: shim_directory.join(format!("{}.exe", record.name)),
        target: record.target.clone(),
        source: "External".to_owned(),
        kind: ShimKind::Application,
        hidden: shadow.is_hidden(&record.name),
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
        return regular_target_with_extension(&target, !record.external).map(Some);
    }
    Ok(None)
}

fn regular_target(path: &Path) -> Result<PathBuf, StateError> {
    regular_target_with_extension(path, false)
}

/// Canonicalize and validate a target, optionally permitting extensionless package-owned files.
fn regular_target_with_extension(
    path: &Path,
    allow_extensionless: bool,
) -> Result<PathBuf, StateError> {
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
    let supported_extension = match resolved.extension() {
        None => allow_extensionless,
        Some(ext) => TARGET_EXTENSIONS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known)),
    };
    if !metadata.is_file() || !supported_extension {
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

    #[test]
    fn shadow_index_matches_single_lookup_across_edge_cases() {
        let dir = tempfile::tempdir().unwrap();
        let shims = dir.path().join("shims");
        let early = dir.path().join("early");
        let late = dir.path().join("late");
        let missing = dir.path().join("does-not-exist");
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&early).unwrap();
        fs::create_dir_all(&late).unwrap();
        fs::write(early.join("TOOL.EXE"), b"fixture").unwrap();
        fs::write(early.join("helper.cmd"), b"fixture").unwrap();
        fs::write(early.join("python3.11.exe"), b"fixture").unwrap();
        fs::write(early.join("note.txt"), b"fixture").unwrap();
        fs::create_dir_all(early.join("folder.exe")).unwrap();
        fs::write(late.join("after.exe"), b"fixture").unwrap();

        let pathext = OsStr::new(".EXE;.CMD;.exe; ;.");
        let search = env::join_paths([
            missing,
            early.clone(),
            early.clone(),
            shims.clone(),
            late.clone(),
        ])
        .unwrap();
        let many = ShadowIndex::for_many(&shims, Some(&search), Some(pathext));
        let one = ShadowIndex::for_one(&shims, Some(&search), Some(pathext));
        for (name, expected) in [
            ("tool", true),
            ("TOOL", true),
            ("helper", true),
            ("python3.11", true),
            ("note", false),
            ("folder", false),
            ("after", false),
            ("absent", false),
        ] {
            assert_eq!(many.is_hidden(name), expected, "for_many({name})");
            assert_eq!(one.is_hidden(name), expected, "for_one({name})");
        }

        let shims_first = env::join_paths([shims.clone(), early.clone()]).unwrap();
        assert!(
            !ShadowIndex::for_many(&shims, Some(&shims_first), Some(pathext)).is_hidden("tool")
        );
        assert!(!ShadowIndex::for_one(&shims, Some(&shims_first), Some(pathext)).is_hidden("tool"));

        let without_shims = env::join_paths([early, late]).unwrap();
        assert!(
            ShadowIndex::for_many(&shims, Some(&without_shims), Some(pathext)).is_hidden("absent")
        );
        assert!(
            ShadowIndex::for_one(&shims, Some(&without_shims), Some(pathext)).is_hidden("absent")
        );
        assert!(ShadowIndex::for_many(&shims, None, Some(pathext)).is_hidden("absent"));
        assert!(ShadowIndex::for_one(&shims, None, Some(pathext)).is_hidden("absent"));
    }
}
