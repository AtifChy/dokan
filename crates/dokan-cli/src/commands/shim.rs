use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
use dokan_core::EnvironmentTarget;
use dokan_core::{
    InstallStore, SHIM_LAUNCHER_FILE, ShimTargetError, StateError, find_shim_readonly,
    list_shims_readonly, quote_shim_arguments, resolve_script_interpreter, resolve_shim_target,
};
use regex::RegexBuilder;

use crate::{
    cli::{ShimAction, ShimArgs},
    error::CliError,
    table,
};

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
        ShimAction::Info { name, verbose } => info(target_root, global, &name, verbose),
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
            alter(target_root, global, &name, provider)
        }
    }
}

/// Switch a command alias to one of its installed package providers.
fn alter(
    root: Option<PathBuf>,
    global: bool,
    name: &str,
    provider: Option<String>,
) -> Result<(), CliError> {
    let store = if global {
        crate::scope::existing_global_store()?
    } else {
        let root_path = crate::root::path(root)?;
        InstallStore::open_if_initialized(&root_path)?
    }
    .ok_or_else(|| CliError::ShimNotFound(name.to_owned()))?;
    let provider = match provider {
        Some(provider) => provider,
        None => {
            let current = store
                .selected_shim_provider(name)?
                .ok_or_else(|| CliError::ShimNotFound(name.to_owned()))?;
            let mut providers = vec![current];
            for package in store.list()? {
                if package.record.name != providers[0]
                    && package
                        .record
                        .shims
                        .iter()
                        .any(|shim| shim.name.eq_ignore_ascii_case(name))
                {
                    providers.push(package.record.name);
                }
            }
            if providers.len() == 1 {
                return Err(CliError::NoShimAlternatives(name.to_owned()));
            }
            let selection = choose_provider(name, &providers)?;
            if selection == 0 {
                writeln!(
                    io::stdout().lock(),
                    "Shim '{name}' already uses '{}'",
                    providers[0]
                )?;
                return Ok(());
            }
            providers.swap_remove(selection)
        }
    };
    store.set_shim_provider(name, &provider)?;
    writeln!(
        io::stdout().lock(),
        "Selected '{provider}' for shim '{name}'"
    )?;
    Ok(())
}

/// Show the active provider first. Only a submitted blank line accepts the default.
fn choose_provider(name: &str, providers: &[String]) -> Result<usize, CliError> {
    let mut output = io::stderr().lock();
    for (index, provider) in providers.iter().enumerate() {
        writeln!(output, "{}) {provider}", index + 1)?;
    }
    write!(output, "Choose a provider for '{name}' [1]: ")?;
    output.flush()?;
    let mut answer = String::new();
    let size = io::stdin().lock().take(64).read_line(&mut answer)?;
    if size == 0 || size == 64 {
        return Err(CliError::ShimSelection);
    }
    if answer.trim().is_empty() {
        return Ok(0);
    }
    answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|value| value.checked_sub(1))
        .filter(|index| *index < providers.len())
        .ok_or(CliError::ShimSelection)
}

/// Print the resolved target for an installed shim or a command on PATH.
pub(crate) fn which(root: Option<PathBuf>, command: &OsStr) -> Result<(), CliError> {
    let root_path = crate::root::path(root)?;
    let store = InstallStore::open_if_initialized(&root_path)?;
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
    let root_path = crate::root::path(root)?;
    let path_env = env::var_os("PATH");
    let pathext = env::var_os("PATHEXT");
    let shims = list_shims_readonly(&root_path, path_env.as_deref(), pathext.as_deref())?
        .into_iter()
        .filter(|shim| patterns.is_empty() || patterns.iter().any(|p| p.is_match(&shim.name)))
        .collect::<Vec<_>>();

    if shims.is_empty() && patterns.is_empty() && io::stdout().is_terminal() {
        writeln!(io::stdout().lock(), "No shims installed")?;
        return Ok(());
    }

    let mut stdout = io::stdout().lock();
    table::write_rows(
        &mut stdout,
        ["Name", "Source", "Type", "IsGlobal", "IsHidden"],
        shims.into_iter().map(|shim| {
            [
                shim.name,
                shim.source,
                shim.kind.as_str().to_owned(),
                global.to_string(),
                shim.hidden.to_string(),
            ]
        }),
        table::stdout_output(),
    )?;
    Ok(())
}

/// Keep fixed arguments out of the default summary unless verbose inspection is requested.
fn info(root: Option<PathBuf>, global: bool, name: &str, verbose: bool) -> Result<(), CliError> {
    let root_path = crate::root::path(root)?;
    let path_env = env::var_os("PATH");
    let pathext = env::var_os("PATHEXT");
    let lookup = find_shim_readonly(&root_path, name, path_env.as_deref(), pathext.as_deref())?
        .ok_or_else(|| CliError::ShimNotFound(name.to_owned()))?;
    let shim = lookup.shim;
    let mut rows = vec![
        ("Name", shim.name),
        ("Path", display_path(&shim.path)),
        ("Target", display_path(&shim.target)),
        ("Source", shim.source.clone()),
        ("Type", shim.kind.as_str().to_owned()),
        (
            "Alternatives",
            lookup
                .alternatives
                .into_iter()
                .filter(|provider| provider != &shim.source)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        ("IsGlobal", global.to_string()),
        ("IsHidden", shim.hidden.to_string()),
    ];
    if verbose {
        rows.push(("Arguments", lookup.arguments.unwrap_or_default()));
        rows.push((
            "Launcher SHA256",
            lookup.launcher_sha256.unwrap_or_default(),
        ));
    }
    let output = crate::table::stdout_output();
    let terminal = output.is_terminal();
    let columns = output.summary_width();
    crate::info::render_summary_rows(
        &mut io::stdout().lock(),
        &rows,
        columns,
        terminal && console::colors_enabled(),
    )?;
    Ok(())
}

fn display_path(path: &Path) -> String {
    dunce::simplified(path).display().to_string()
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
    let arguments = quote_shim_arguments(arguments).map_err(map_shim_error)?;
    let launcher = std::env::current_exe()?
        .parent()
        .map(|path| path.join(SHIM_LAUNCHER_FILE))
        .ok_or_else(|| StateError::Invalid {
            path: root_path.clone(),
            reason: "could not locate the native shim launcher",
        })?;
    let path_env = env::var_os("PATH");
    let pathext = env::var_os("PATHEXT");
    let comspec = env::var_os("COMSPEC");
    let interpreter = resolve_script_interpreter(
        &target,
        comspec.as_deref(),
        path_env.as_deref(),
        pathext.as_deref(),
    )
    .map_err(map_shim_error)?;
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
        crate::scope::existing_global_store()?
    } else {
        let root_path = crate::root::path(root)?;
        InstallStore::open_if_initialized(&root_path)?
    };
    let mut failures = 0;
    for name in names {
        let Some(store) = &store else {
            eprintln!("error: {}", CliError::ShimNotFound(name.clone()));
            failures += 1;
            continue;
        };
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
    let global_path = crate::root::global_path().ok();
    let mut roots = Vec::new();
    if let Some(store) = store {
        roots.push(store.path());
    }
    if let Some(global_path) = global_path.as_deref()
        && InstallStore::has_install_state(global_path)
    {
        roots.push(global_path);
    }
    let path_env = env::var_os("PATH");
    let pathext = env::var_os("PATHEXT");
    resolve_shim_target(&roots, command, path_env.as_deref(), pathext.as_deref())
        .map_err(map_shim_error)
}

fn map_shim_error(error: ShimTargetError) -> CliError {
    match error {
        ShimTargetError::NotFound { target } => CliError::ShimTargetNotFound { target },
        ShimTargetError::InvalidArgument => CliError::InvalidShimArgument,
        ShimTargetError::State(error) => error.into(),
    }
}
