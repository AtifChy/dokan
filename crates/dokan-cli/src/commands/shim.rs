use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
use dokan_core::EnvironmentTarget;
use dokan_core::{
    CustomShim, InstallStore, InstalledPackage, InstalledShim, SHIM_LAUNCHER_FILE, StateError,
};
use regex::RegexBuilder;

use crate::{
    cli::{ShimAction, ShimArgs},
    error::CliError,
    table,
};

struct ShimInfo {
    name: String,
    path: PathBuf,
    target: PathBuf,
    source: String,
    kind: &'static str,
    hidden: bool,
}

/// Implement read-only inspection without creating the selected root or recovering state.
pub(crate) fn shim(root: Option<PathBuf>, args: ShimArgs) -> Result<(), CliError> {
    let global = args.global;
    let target_root = if global {
        Some(crate::root::global_path()?)
    } else {
        root
    };
    match args.action {
        ShimAction::List { patterns } => list(target_root, global, &patterns),
        ShimAction::Info { name } => info(target_root, global, &name),
        ShimAction::Add {
            name,
            command_path,
            args,
        } => {
            if global {
                crate::scope::require_elevated("add shims for")?;
            }
            add(target_root, global, &name, &command_path, &args)
        }
        ShimAction::Rm { names } => {
            if global {
                crate::scope::require_elevated("remove shims for")?;
            }
            remove(target_root, global, &names)
        }
        ShimAction::Alter { name, provider } => {
            if global {
                crate::scope::require_elevated("modify shims for")?;
            }
            alter(target_root, global, &name, &provider)
        }
    }
}

/// Switch a command alias to one of its installed package providers.
fn alter(root: Option<PathBuf>, global: bool, name: &str, provider: &str) -> Result<(), CliError> {
    let store = if global {
        crate::scope::global_store(false)?
    } else {
        let root_path = crate::root::path(root)?;
        super::install::ordinary_root(&root_path, false)?;
        InstallStore::open(&root_path)?
    };
    store.set_shim_provider(name, provider)?;
    writeln!(
        io::stdout().lock(),
        "Selected '{provider}' for shim '{name}'"
    )?;
    Ok(())
}

/// Print the resolved target for an installed shim or a command on PATH.
pub(crate) fn which(root: Option<PathBuf>, command: &OsStr) -> Result<(), CliError> {
    let root_path = crate::root::path(root)?;
    let store = match fs::symlink_metadata(&root_path) {
        Ok(_) => {
            super::install::ordinary_root(&root_path, false)?;
            if !missing(&root_path.join("state/install"))? {
                Some(InstallStore::open(&root_path)?)
            } else {
                None
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };

    let target = resolve_target(store.as_ref(), command)?;
    writeln!(io::stdout().lock(), "{}", display_path(&target))?;

    Ok(())
}

fn list(root: Option<PathBuf>, global: bool, patterns: &[String]) -> Result<(), CliError> {
    let patterns = patterns
        .iter()
        .filter(|pattern| pattern.as_str() != "*")
        .map(|pattern| {
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .map_err(|_| CliError::InvalidShimPattern(pattern.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let Some(packages) = packages(root.clone(), false)? else {
        return Ok(());
    };
    let customs = custom_shims(root.clone(), false)?.unwrap_or_default();
    let shim_directory = crate::root::path(root.clone())?.join("shims");
    let shims = packages
        .iter()
        .flat_map(package_shims)
        .chain(
            customs
                .iter()
                .map(|record| custom_info(record, &shim_directory)),
        )
        .filter(|shim| patterns.is_empty() || patterns.iter().any(|p| p.is_match(&shim.name)))
        .collect::<Vec<_>>();

    let mut stdout = io::stdout().lock();
    table::write_rows(
        &mut stdout,
        ["Name", "Source", "Type", "IsGlobal", "IsHidden"],
        shims.into_iter().map(|shim| {
            [
                shim.name,
                shim.source,
                shim.kind.to_owned(),
                global.to_string(),
                shim.hidden.to_string(),
            ]
        }),
        table::stdout_output(),
    )?;
    Ok(())
}

fn info(root: Option<PathBuf>, global: bool, name: &str) -> Result<(), CliError> {
    let packages = packages(root.clone(), true)?.unwrap_or_default();
    let customs = custom_shims(root.clone(), true)?.unwrap_or_default();
    let shim_directory = crate::root::path(root.clone())?.join("shims");
    let mut providers = packages
        .iter()
        .flat_map(package_shims)
        .filter(|shim| shim.name.eq_ignore_ascii_case(name))
        .collect::<Vec<_>>();
    let selected = if providers.len() > 1 {
        InstallStore::selected_shim_provider_readonly(&crate::root::path(root.clone())?, name)?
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
                .map(|record| custom_info(record, &shim_directory))
                .find(|shim| shim.name.eq_ignore_ascii_case(name))
        })
        .ok_or_else(|| CliError::ShimNotFound(name.to_owned()))?;
    let rows = [
        ("Name", shim.name),
        ("Path", display_path(&shim.path)),
        ("Target", display_path(&shim.target)),
        ("Source", shim.source.clone()),
        ("Type", shim.kind.to_owned()),
        (
            "Alternatives",
            alternatives
                .into_iter()
                .filter(|provider| provider != &shim.source)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        ("IsGlobal", global.to_string()),
        ("IsHidden", shim.hidden.to_string()),
    ];
    let terminal = io::stdout().is_terminal();
    let columns = if terminal {
        match usize::from(console::Term::stdout().size().1) {
            0 => 80,
            columns => columns,
        }
    } else {
        usize::MAX
    };
    crate::info::render_summary_rows(
        &mut io::stdout().lock(),
        &rows,
        columns,
        terminal && console::colors_enabled(),
    )?;
    Ok(())
}

fn custom_info(record: &CustomShim, shim_directory: &Path) -> ShimInfo {
    ShimInfo {
        name: record.name.clone(),
        path: shim_directory.join(format!("{}.exe", record.name)),
        target: record.target.clone(),
        source: "External".to_owned(),
        kind: "Application",
        hidden: is_hidden(&record.name, shim_directory),
    }
}

fn display_path(path: &Path) -> String {
    dunce::simplified(path).display().to_string()
}

/// Missing roots have no shims; existing roots are read through the non-recovering API.
fn packages(
    root: Option<PathBuf>,
    required: bool,
) -> Result<Option<Vec<InstalledPackage>>, CliError> {
    let path = crate::root::path(root)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(Vec::new()));
        }
        Err(error) => return Err(error.into()),
    }
    super::install::ordinary_root(&path, false)?;
    if missing(&path.join("apps"))? || missing(&path.join("state/install"))? {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(InstallStore::list_readonly(&path)?))
}

fn custom_shims(
    root: Option<PathBuf>,
    required: bool,
) -> Result<Option<Vec<CustomShim>>, CliError> {
    let path = crate::root::path(root)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Some(Vec::new())),
        Err(error) => return Err(error.into()),
    }
    super::install::ordinary_root(&path, false)?;
    if missing(&path.join("state/install"))? {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(InstallStore::custom_shims_readonly(&path)?))
}

fn add(
    root: Option<PathBuf>,
    global: bool,
    name: &str,
    command: &OsStr,
    arguments: &[OsString],
) -> Result<(), CliError> {
    let store = if global {
        crate::scope::global_store(true)?
    } else {
        let root_path = crate::root::path(root)?;
        InstallStore::initialize(&root_path)?
    };
    let root_path = store.path().to_owned();
    let target = resolve_target(Some(&store), command)?;
    let arguments = fixed_arguments(arguments)?;
    let launcher = std::env::current_exe()?
        .parent()
        .map(|path| path.join(SHIM_LAUNCHER_FILE))
        .ok_or_else(|| StateError::Invalid {
            path: root_path.clone(),
            reason: "could not locate the native shim launcher",
        })?;
    let interpreter = script_interpreter(&target)?;
    let added = store.add_custom_shim(
        name,
        &target,
        arguments.as_deref(),
        &launcher,
        interpreter.as_deref(),
    )?;
    #[cfg(windows)]
    if io::stdin().is_terminal() {
        match store.shims().canonicalize() {
            Ok(path) => {
                let path = dunce::simplified(&path).to_string_lossy().into_owned();
                let env_target = if global {
                    EnvironmentTarget::machine()
                } else {
                    EnvironmentTarget::current_user()
                };
                if let Err(error) = env_target.add_paths("PATH", vec![path]) {
                    eprintln!("warning: could not add the dokan shims directory to PATH: {error}");
                }
            }
            Err(error) => {
                eprintln!("warning: could not resolve the dokan shims directory: {error}")
            }
        }
    }
    println!("Added custom shim '{}'", added.name);
    Ok(())
}

fn remove(root: Option<PathBuf>, global: bool, names: &[String]) -> Result<(), CliError> {
    let store = if global {
        crate::scope::global_store(false)?
    } else {
        let root_path = crate::root::path(root)?;
        super::install::ordinary_root(&root_path, false)?;
        InstallStore::open(&root_path)?
    };
    let mut failures = 0;
    for name in names {
        match store.remove_custom_shim(name) {
            Ok(_) => println!("Removed custom shim '{name}'"),
            Err(error) => {
                eprintln!("error: {error}");
                failures += 1;
            }
        }
    }
    if failures == 0 {
        Ok(())
    } else {
        Err(CliError::Partial { count: failures })
    }
}

fn resolve_target(store: Option<&InstallStore>, command: &OsStr) -> Result<PathBuf, CliError> {
    let path = PathBuf::from(command);
    let has_separator = command.to_string_lossy().contains(['\\', '/']);
    if path.is_absolute() || has_separator {
        return regular_target(&path);
    }

    let name = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();

    if let Some(store) = store
        && let Some(target) = resolve_in_root(store.path(), name)?
    {
        return Ok(target);
    }

    if let Ok(global_path) = crate::root::global_path()
        && global_path.join("state/install").is_dir()
        && let Some(target) = resolve_in_root(&global_path, name)?
    {
        return Ok(target);
    }

    find_on_path(command)
}

/// Resolve a custom or package-owned shim target inside one root without creating storage.
fn resolve_in_root(root: &Path, name: &str) -> Result<Option<PathBuf>, CliError> {
    if let Some(record) = InstallStore::custom_shims_readonly(root)?
        .into_iter()
        .find(|record| record.name.eq_ignore_ascii_case(name))
    {
        return regular_target(&record.target).map(Some);
    }
    if !root.join("apps").is_dir() {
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

fn regular_target(path: &Path) -> Result<PathBuf, CliError> {
    let resolved = fs::canonicalize(path)?;
    let metadata = fs::metadata(&resolved)?;
    if !metadata.is_file()
        || !resolved
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| {
                ["exe", "com", "bat", "cmd", "ps1"]
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
    {
        return Err(StateError::Invalid {
            path: resolved,
            reason: "custom shim targets must be EXE, COM, BAT, CMD, or PS1 files",
        }
        .into());
    }
    Ok(resolved)
}

fn find_on_path(command: &OsStr) -> Result<PathBuf, CliError> {
    let name = Path::new(command);
    let extension = env::var_os("PATHEXT")
        .and_then(|value| value.into_string().ok())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned());
    let extensions = if name.extension().is_some() {
        vec![OsString::new()]
    } else {
        extension
            .split(';')
            .filter(|value| {
                ["com", "exe", "bat", "cmd", "ps1"].iter().any(|known| {
                    value
                        .trim()
                        .trim_start_matches('.')
                        .eq_ignore_ascii_case(known)
                })
            })
            .map(|value| OsString::from(value.trim().trim_start_matches('.')))
            .collect()
    };
    let path = env::var_os("PATH").ok_or_else(|| CliError::ShimTargetNotFound {
        target: command.to_owned(),
    })?;
    for directory in env::split_paths(&path) {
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
                return regular_target(&candidate);
            }
        }
    }
    Err(CliError::ShimTargetNotFound {
        target: command.to_owned(),
    })
}

fn script_interpreter(target: &Path) -> Result<Option<PathBuf>, CliError> {
    let extension = target
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("ps1") {
        return find_on_path(OsStr::new("powershell.exe")).map(Some);
    }
    if ["bat", "cmd"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        if let Some(comspec) = env::var_os("COMSPEC") {
            return regular_target(Path::new(&comspec)).map(Some);
        }
        return find_on_path(OsStr::new("cmd.exe")).map(Some);
    }
    Ok(None)
}

/// Quote fixed argument tokens using the Windows process command-line rules.
fn fixed_arguments(arguments: &[OsString]) -> Result<Option<String>, CliError> {
    let mut quoted = Vec::with_capacity(arguments.len());
    for argument in arguments {
        let argument = argument.to_str().ok_or(CliError::InvalidShimArgument)?;
        if argument.contains(['\0', '\r', '\n']) {
            return Err(CliError::InvalidShimArgument);
        }
        quoted.push(quote_windows_argument(argument));
    }
    Ok((!quoted.is_empty()).then(|| quoted.join(" ")))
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

fn missing(path: &Path) -> Result<bool, io::Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

fn package_shims(package: &InstalledPackage) -> impl Iterator<Item = ShimInfo> + '_ {
    package
        .record
        .shims
        .iter()
        .map(|record| shim_info(package, record))
}

fn shim_info(package: &InstalledPackage, record: &InstalledShim) -> ShimInfo {
    let target = if record.external {
        record.target.clone()
    } else {
        package.prefix.join(&record.target)
    };
    let kind = match target.extension().and_then(|value| value.to_str()) {
        Some(ext)
            if ["cmd", "bat", "ps1"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known)) =>
        {
            "ExternalScript"
        }
        _ => "Application",
    };
    let path = package.shims_directory.join(format!("{}.exe", record.name));
    ShimInfo {
        name: record.name.clone(),
        path,
        hidden: is_hidden(&record.name, &package.shims_directory),
        target,
        source: if record.external {
            "External".to_owned()
        } else {
            package.record.name.clone()
        },
        kind,
    }
}

/// Compare PATH resolution order against this shim without invoking a shell.
fn is_hidden(name: &str, shim_directory: &Path) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return true;
    };
    let extensions = env::var_os("PATHEXT")
        .and_then(|value| value.into_string().ok())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned());
    let candidates = extensions
        .split(';')
        .map(|extension| {
            shim_directory.join(format!(
                "{name}.{}",
                extension.trim().trim_start_matches('.')
            ))
        })
        .collect::<Vec<_>>();
    for directory in env::split_paths(&path) {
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

fn same_path(left: &Path, right: &Path) -> bool {
    let left = fs::canonicalize(left).unwrap_or_else(|_| left.to_owned());
    let right = fs::canonicalize(right).unwrap_or_else(|_| right.to_owned());
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}
