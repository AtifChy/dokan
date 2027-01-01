use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};

use clap::{CommandFactory, Parser};
use clap_complete::{Generator, Shell};
use dokan_core::{
    ArtifactCache, BucketSource, BucketStore, CatalogLimits, InstallStore, KNOWN_BUCKETS,
    PackageId, PackageSpec,
    config::{ConfigStore, Setting},
};
mod nushell;

use crate::{
    cli::{
        BucketAction, CacheAction, Cli, Command, CompletionShell, ConfigAction, ShimAction,
        ShimArgs,
    },
    error::CliError,
    root,
};

/// Generate shell bindings from the same command tree used for parsing.
pub(crate) fn write_script(shell: CompletionShell, output: &mut dyn Write) -> Result<(), CliError> {
    let mut command = Cli::command();
    command.build();
    match shell {
        CompletionShell::PowerShell => powershell(&command, output)?,
        CompletionShell::Nushell => nushell::write(&command, output)?,
    }
    output.flush()?;
    Ok(())
}

/// Retain Clap's native completer as the fallback for commands and options.
fn powershell(command: &clap::Command, output: &mut dyn Write) -> io::Result<()> {
    let mut script = Vec::new();
    Shell::PowerShell.try_generate(command, &mut script)?;
    let script = String::from_utf8(script).map_err(io::Error::other)?;
    let registration = "Register-ArgumentCompleter -Native -CommandName 'dokan' -ScriptBlock {";
    let (before, after) = script
        .split_once(registration)
        .ok_or_else(|| io::Error::other("Unexpected PowerShell completion script"))?;
    writeln!(output, "{before}$dokanStaticCompleter = {{{after}")?;
    output.write_all(include_bytes!("powershell.ps1"))
}

#[derive(Parser)]
#[command(disable_help_flag = true)]
struct Request {
    #[arg(long)]
    subcommands: bool,
    index: usize,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    words: Vec<OsString>,
}

/// Let the shell complete local manifest paths or URLs instead of bucket packages.
fn is_path_or_url(value: &str) -> bool {
    value.starts_with(['.', '/']) || value.contains(['\\', ':'])
}

enum CompletionTarget {
    AvailablePackages {
        exclude_installed_global: Option<bool>,
        previous: Vec<OsString>,
    },
    InstalledPackages {
        global: bool,
        held: Option<bool>,
        previous: Vec<OsString>,
    },
    AllInstalledPackages {
        previous: Vec<OsString>,
    },
    KnownUnregisteredBuckets,
    RegisteredBuckets {
        git_only: bool,
    },
    CachedApps {
        previous: Vec<OsString>,
    },
    ConfigSettings {
        stored_only: bool,
        include_subcommands: bool,
    },
    Shims {
        global: bool,
        custom_only: bool,
        package_only: bool,
        previous: Vec<OsString>,
    },
    ShimProviders {
        global: bool,
        shim: String,
    },
    AllShims,
}

/// Remove the active cursor marker from a list of string or OS operands.
fn take_marker<T: AsRef<std::ffi::OsStr>>(values: &mut Vec<T>, marker: &str) -> bool {
    let Some(position) = values.iter().position(|value| value.as_ref() == marker) else {
        return false;
    };
    values.remove(position);
    true
}

/// Parse an incomplete `shim alter <name>` request before `--provider` is typed.
fn parse_incomplete_shim_alter(
    words: &[OsString],
    marker: &str,
) -> Option<(Option<PathBuf>, bool)> {
    if words
        .iter()
        .any(|word| word == "--provider" || word.to_string_lossy().starts_with("--provider="))
    {
        return None;
    }
    let mut placeholder = String::from("__dokan_provider");
    while placeholder == marker || words.iter().any(|word| word == placeholder.as_str()) {
        placeholder.push('_');
    }
    let cli = Cli::try_parse_from(
        std::iter::once(OsString::from("dokan"))
            .chain(words.iter().cloned())
            .chain([OsString::from("--provider"), OsString::from(&placeholder)]),
    )
    .ok()?;
    match cli.command {
        Some(Command::Shim(ShimArgs {
            global,
            action: ShimAction::Alter { name, provider },
        })) if name == marker && provider == placeholder => Some((cli.root, global)),
        _ => None,
    }
}

/// Let Clap classify the active token while preserving flags and operands on both sides.
fn context(mut request: Request) -> Option<(Option<PathBuf>, CompletionTarget, String)> {
    let include_subcommands = request.subcommands;
    let mut marker = String::from("__dokan_cursor");
    while request.words.iter().any(|word| word == marker.as_str()) {
        marker.push('_');
    }
    let current = std::mem::replace(request.words.get_mut(request.index)?, marker.clone().into());
    let current = current.into_string().ok()?;
    if current.starts_with('-') {
        return None;
    }
    let cli = match Cli::try_parse_from(
        std::iter::once(OsString::from("dokan")).chain(request.words.iter().cloned()),
    ) {
        Ok(cli) => cli,
        Err(_) => {
            let (cli_root, global) = parse_incomplete_shim_alter(&request.words, &marker)?;
            return Some((
                cli_root,
                CompletionTarget::Shims {
                    global,
                    custom_only: false,
                    package_only: true,
                    previous: Vec::new(),
                },
                current,
            ));
        }
    };
    let cli_root = cli.root;
    let target = match cli.command? {
        Command::Install(mut args) if !is_path_or_url(&current) => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::AvailablePackages {
                exclude_installed_global: Some(args.global),
                previous: args.apps,
            })?
        }
        Command::Search { query, .. } if query.as_deref() == Some(marker.as_str()) => {
            CompletionTarget::AvailablePackages {
                exclude_installed_global: None,
                previous: Vec::new(),
            }
        }
        Command::Info(args) if !is_path_or_url(&current) && args.app == marker.as_str() => {
            CompletionTarget::AvailablePackages {
                exclude_installed_global: None,
                previous: Vec::new(),
            }
        }
        Command::Cat(args) | Command::Home(args)
            if !is_path_or_url(&current) && args.app == marker.as_str() =>
        {
            CompletionTarget::AvailablePackages {
                exclude_installed_global: None,
                previous: Vec::new(),
            }
        }
        Command::Depends(args) if !is_path_or_url(&current) && args.app == marker.as_str() => {
            CompletionTarget::AvailablePackages {
                exclude_installed_global: None,
                previous: Vec::new(),
            }
        }
        Command::Download(mut args) if !is_path_or_url(&current) => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::AvailablePackages {
                exclude_installed_global: None,
                previous: args.apps,
            })?
        }
        Command::Uninstall(mut args) => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::InstalledPackages {
                global: args.global,
                held: None,
                previous: args.apps,
            })?
        }
        Command::Cleanup(mut args) if !args.all => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::InstalledPackages {
                global: args.global,
                held: None,
                previous: args.apps,
            })?
        }
        Command::Update(mut args) if !args.all => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::InstalledPackages {
                global: args.global,
                held: Some(false),
                previous: args.apps,
            })?
        }
        Command::Hold(mut args) => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::InstalledPackages {
                global: args.global,
                held: Some(false),
                previous: args.apps,
            })?
        }
        Command::Unhold(mut args) => {
            take_marker(&mut args.apps, &marker).then_some(CompletionTarget::InstalledPackages {
                global: args.global,
                held: Some(true),
                previous: args.apps,
            })?
        }
        Command::List { query } if query.as_deref() == Some(marker.as_str()) => {
            CompletionTarget::AllInstalledPackages {
                previous: Vec::new(),
            }
        }
        Command::Prefix(args) if args.app == marker.as_str() => {
            CompletionTarget::AllInstalledPackages {
                previous: Vec::new(),
            }
        }
        Command::Reset(mut args) if !args.all => take_marker(&mut args.apps, &marker).then_some(
            CompletionTarget::AllInstalledPackages {
                previous: args.apps,
            },
        )?,
        Command::Bucket(args) => match args.action {
            BucketAction::Add { name, repo, local }
                if !local && repo.is_none() && name == marker =>
            {
                CompletionTarget::KnownUnregisteredBuckets
            }
            BucketAction::Rm { name } if name == marker => {
                CompletionTarget::RegisteredBuckets { git_only: false }
            }
            BucketAction::Update { name, .. } if name.as_deref() == Some(marker.as_str()) => {
                CompletionTarget::RegisteredBuckets { git_only: true }
            }
            _ => return None,
        },
        Command::Cache(args) => match args.action {
            Some(CacheAction::Show { mut apps }) => take_marker(&mut apps, &marker)
                .then_some(CompletionTarget::CachedApps { previous: apps })?,
            Some(CacheAction::Rm { mut apps, all }) if !all => take_marker(&mut apps, &marker)
                .then_some(CompletionTarget::CachedApps { previous: apps })?,
            _ => return None,
        },
        Command::Config(args) => match args.action {
            None if args.name.as_deref() == Some(marker.as_str()) => {
                CompletionTarget::ConfigSettings {
                    stored_only: false,
                    include_subcommands: include_subcommands
                        && args.value.is_none()
                        && !args.json
                        && !args.default
                        && !args.effective
                        && !args.path,
                }
            }
            Some(ConfigAction::Rm { name }) if name == marker => CompletionTarget::ConfigSettings {
                stored_only: true,
                include_subcommands: false,
            },
            _ => return None,
        },
        Command::Shim(args) => match args.action {
            ShimAction::Info { name, .. } if name == marker => CompletionTarget::Shims {
                global: args.global,
                custom_only: false,
                package_only: false,
                previous: Vec::new(),
            },
            ShimAction::List { mut patterns } => {
                take_marker(&mut patterns, &marker).then_some(CompletionTarget::Shims {
                    global: args.global,
                    custom_only: false,
                    package_only: false,
                    previous: patterns.into_iter().map(OsString::from).collect(),
                })?
            }
            ShimAction::Rm { mut names } => {
                take_marker(&mut names, &marker).then_some(CompletionTarget::Shims {
                    global: args.global,
                    custom_only: true,
                    package_only: false,
                    previous: names.into_iter().map(OsString::from).collect(),
                })?
            }
            ShimAction::Alter { name, .. } if name == marker => CompletionTarget::Shims {
                global: args.global,
                custom_only: false,
                package_only: true,
                previous: Vec::new(),
            },
            ShimAction::Alter { name, provider } if provider == marker => {
                CompletionTarget::ShimProviders {
                    global: args.global,
                    shim: name,
                }
            }
            _ => return None,
        },
        Command::Which { command } if command == marker.as_str() => CompletionTarget::AllShims,
        _ => return None,
    };
    Some((cli_root, target, current))
}

/// Resolve the user or global root path without mutating storage.
fn scope_path(cli_root: Option<PathBuf>, global: bool) -> Result<PathBuf, CliError> {
    if global {
        root::global_path()
    } else {
        root::path(cli_root)
    }
}

/// Read canonical installed names filtered by optional hold state without creating a store.
fn installed_names(root: &Path, held: Option<bool>) -> BTreeSet<String> {
    InstallStore::list_readonly(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|package| held.is_none_or(|want| package.record.held == want))
        .filter_map(|package| safe_name(&package.record.name))
        .collect()
}

/// Accept only bare package names that can safely be emitted as shell values.
fn safe_name(name: &str) -> Option<String> {
    let spec = name.parse::<PackageSpec>().ok()?;
    spec.bucket().is_none().then(|| spec.name().to_owned())
}

/// Accept only canonical bucket/package identifiers safe to emit as shell values.
fn safe_qualified_name(id: &PackageId) -> Option<String> {
    let spec = id.to_string().parse::<PackageSpec>().ok()?;
    spec.bucket().is_some().then(|| spec.to_string())
}

/// Read available package names from registered buckets, excluding installed names when given.
fn available_names(root: &Path, current: &str, excluded: &BTreeSet<String>) -> BTreeSet<String> {
    let bucket = match current.split_once('/') {
        Some((bucket, rest)) if !bucket.is_empty() && !rest.contains('/') => Some(bucket),
        Some(_) => return BTreeSet::new(),
        None => None,
    };
    let packages = BucketStore::new(root)
        .package_ids_readonly(bucket, CatalogLimits::default())
        .unwrap_or_default();
    let iter = packages.iter().filter(|id| !excluded.contains(id.name()));
    if bucket.is_some() {
        iter.filter_map(safe_qualified_name).collect()
    } else {
        iter.filter_map(|id| safe_name(id.name())).collect()
    }
}

/// List known Scoop bucket names that are not yet registered.
fn known_unregistered_buckets(root: &Path) -> BTreeSet<String> {
    let registered = registered_buckets(root, false);
    KNOWN_BUCKETS
        .iter()
        .filter_map(|(name, _)| safe_name(name))
        .filter(|name| !registered.contains(name))
        .collect()
}

/// Read registered bucket names without creating storage, optionally keeping Git sources only.
fn registered_buckets(root: &Path, git_only: bool) -> BTreeSet<String> {
    BucketStore::new(root)
        .list()
        .unwrap_or_default()
        .into_iter()
        .filter(|record| !git_only || matches!(record.source, BucketSource::Git { .. }))
        .filter_map(|record| safe_name(&record.name))
        .collect()
}

/// Read cached app names without creating cache directories or leases.
fn cached_app_names(root: &Path) -> BTreeSet<String> {
    ArtifactCache::cached_apps_readonly(&root.join("cache"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| safe_name(&name))
        .collect()
}

/// Read stored configuration setting names without creating storage.
fn configured_settings(root: &Path) -> BTreeSet<String> {
    let config = ConfigStore::new(root).load().unwrap_or_default();
    Setting::ALL
        .iter()
        .copied()
        .filter(|&setting| config.value(setting).is_some())
        .map(|setting| setting.name().to_owned())
        .collect()
}

/// Read shim names from package records and custom shims without creating storage.
fn shim_names(root: &Path, custom_only: bool, package_only: bool) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if !custom_only {
        for package in InstallStore::list_readonly(root).unwrap_or_default() {
            for shim in package.record.shims {
                if (!package_only || !shim.external)
                    && let Some(name) = safe_name(&shim.name)
                {
                    names.insert(name);
                }
            }
        }
    }
    if !package_only {
        for shim in InstallStore::custom_shims_readonly(root).unwrap_or_default() {
            if let Some(name) = safe_name(&shim.name) {
                names.insert(name);
            }
        }
    }
    names
}

/// Read installed package names that declare a non-external shim matching the given alias.
fn shim_provider_names(root: &Path, shim: &str) -> BTreeSet<String> {
    InstallStore::list_readonly(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|package| {
            package
                .record
                .shims
                .iter()
                .any(|entry| !entry.external && entry.name.eq_ignore_ascii_case(shim))
        })
        .filter_map(|package| safe_name(&package.record.name))
        .collect()
}

/// Match a prefix without repeating operands already present on either side.
fn matching_names<'a>(
    names: &'a BTreeSet<String>,
    current: &str,
    previous: &[OsString],
) -> impl Iterator<Item = &'a str> {
    let prefix = current.to_ascii_lowercase();
    let previous: BTreeSet<_> = previous
        .iter()
        .filter_map(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .collect();
    names
        .iter()
        .filter(move |name| name.starts_with(&prefix) && !previous.contains(*name))
        .map(String::as_str)
}

/// Answer only the shell protocol. Invalid input must never run the underlying command.
pub(crate) fn respond(args: impl Iterator<Item = OsString>, output: &mut dyn Write) {
    let Some((cli_root, target, current)) = Request::try_parse_from(args).ok().and_then(context)
    else {
        let _ = writeln!(output, "__dokan_fallback");
        return;
    };
    let (candidates, previous) = match target {
        CompletionTarget::AvailablePackages {
            exclude_installed_global,
            previous,
        } => {
            let Ok(user_root) = root::path(cli_root.clone()) else {
                return;
            };
            let excluded = match exclude_installed_global {
                Some(global) => scope_path(cli_root, global)
                    .map(|path| installed_names(&path, None))
                    .unwrap_or_default(),
                None => BTreeSet::new(),
            };
            (available_names(&user_root, &current, &excluded), previous)
        }
        CompletionTarget::InstalledPackages {
            global,
            held,
            previous,
        } => {
            let Ok(path) = scope_path(cli_root, global) else {
                return;
            };
            (installed_names(&path, held), previous)
        }
        CompletionTarget::AllInstalledPackages { previous } => {
            let mut names = BTreeSet::new();
            if let Ok(path) = root::path(cli_root) {
                names.extend(installed_names(&path, None));
            }
            if let Ok(path) = root::global_path() {
                names.extend(installed_names(&path, None));
            }
            (names, previous)
        }
        CompletionTarget::KnownUnregisteredBuckets => {
            let Ok(path) = root::path(cli_root) else {
                return;
            };
            (known_unregistered_buckets(&path), Vec::new())
        }
        CompletionTarget::RegisteredBuckets { git_only } => {
            let Ok(path) = root::path(cli_root) else {
                return;
            };
            (registered_buckets(&path, git_only), Vec::new())
        }
        CompletionTarget::CachedApps { previous } => {
            let Ok(path) = root::path(cli_root) else {
                return;
            };
            (cached_app_names(&path), previous)
        }
        CompletionTarget::ConfigSettings {
            stored_only,
            include_subcommands,
        } => {
            let names = if stored_only {
                let Ok(path) = root::path(cli_root) else {
                    return;
                };
                configured_settings(&path)
            } else {
                let mut names: BTreeSet<String> = Setting::ALL
                    .iter()
                    .map(|setting| setting.name().to_owned())
                    .collect();
                if include_subcommands {
                    names.insert("help".to_owned());
                    names.insert("rm".to_owned());
                }
                names
            };
            (names, Vec::new())
        }
        CompletionTarget::Shims {
            global,
            custom_only,
            package_only,
            previous,
        } => {
            let Ok(path) = scope_path(cli_root, global) else {
                return;
            };
            (shim_names(&path, custom_only, package_only), previous)
        }
        CompletionTarget::ShimProviders { global, shim } => {
            let Ok(path) = scope_path(cli_root, global) else {
                return;
            };
            (shim_provider_names(&path, &shim), Vec::new())
        }
        CompletionTarget::AllShims => {
            let mut names = BTreeSet::new();
            if let Ok(path) = root::path(cli_root) {
                names.extend(shim_names(&path, false, false));
            }
            if let Ok(path) = root::global_path() {
                names.extend(shim_names(&path, false, false));
            }
            (names, Vec::new())
        }
    };
    for name in matching_names(&candidates, &current, &previous) {
        if writeln!(output, "{name}").is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    /// Match case-insensitively and omit operands already entered.
    #[test]
    fn installed_name_matching_is_safe_and_excludes_previous_operands() {
        let names: BTreeSet<_> = ["Git", "git-lfs", "ripgrep", "bad/name", "bad\nname", "CON"]
            .into_iter()
            .filter_map(safe_name)
            .collect();
        assert_eq!(names.len(), 3);
        let previous = [OsString::from("GIT")];
        assert_eq!(
            matching_names(&names, "Gi", &previous).collect::<Vec<_>>(),
            ["git-lfs"]
        );
        assert_eq!(
            matching_names(&names, "", &previous).collect::<Vec<_>>(),
            ["git-lfs", "ripgrep"]
        );
    }

    /// Keep both sides of the cursor and classify all dynamic completion commands.
    #[test]
    fn parses_context_without_dispatch() {
        let parse = |args: &[&str]| context(Request::try_parse_from(args).unwrap());
        let (cli_root, target, current) = parse(&[
            "__complete",
            "2",
            "uninstall",
            "git",
            "ri",
            "-g",
            "--root",
            "a b",
        ])
        .unwrap();
        assert_eq!(current, "ri");
        assert_eq!(cli_root.unwrap(), std::path::Path::new("a b"));
        assert!(matches!(
            target,
            CompletionTarget::InstalledPackages {
                global: true,
                held: None,
                previous,
            } if previous == ["git"]
        ));
        assert!(matches!(
            parse(&["__complete", "3", "--root=a", "install", "git", ""]),
            Some((
                _,
                CompletionTarget::AvailablePackages {
                    exclude_installed_global: Some(false),
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "install", "-g", "git"]),
            Some((
                _,
                CompletionTarget::AvailablePackages {
                    exclude_installed_global: Some(true),
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "1", "search", "git"]),
            Some((
                _,
                CompletionTarget::AvailablePackages {
                    exclude_installed_global: None,
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "1", "search", "."]),
            Some((
                _,
                CompletionTarget::AvailablePackages {
                    exclude_installed_global: None,
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "1", "install", "main/git"]),
            Some((
                _,
                CompletionTarget::AvailablePackages {
                    exclude_installed_global: Some(false),
                    ..
                },
                _
            ))
        ));
        for cmd in ["info", "cat", "depends", "home", "download"] {
            assert!(
                matches!(
                    parse(&["__complete", "1", cmd, "git"]),
                    Some((
                        _,
                        CompletionTarget::AvailablePackages {
                            exclude_installed_global: None,
                            ..
                        },
                        _
                    ))
                ),
                "{cmd}"
            );
            assert!(parse(&["__complete", "1", cmd, "./app"]).is_none(), "{cmd}");
        }
        assert!(matches!(
            parse(&["__complete", "1", "cleanup", "git"]),
            Some((
                _,
                CompletionTarget::InstalledPackages {
                    global: false,
                    held: None,
                    ..
                },
                _
            ))
        ));
        assert!(parse(&["__complete", "1", "cleanup", "--all", "git"]).is_none());
        assert!(matches!(
            parse(&["__complete", "1", "update", "git"]),
            Some((
                _,
                CompletionTarget::InstalledPackages {
                    global: false,
                    held: Some(false),
                    ..
                },
                _
            ))
        ));
        assert!(parse(&["__complete", "1", "update", "--all", "git"]).is_none());
        assert!(matches!(
            parse(&["__complete", "1", "hold", "git"]),
            Some((
                _,
                CompletionTarget::InstalledPackages {
                    global: false,
                    held: Some(false),
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "unhold", "-g", "git"]),
            Some((
                _,
                CompletionTarget::InstalledPackages {
                    global: true,
                    held: Some(true),
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "1", "list", "git"]),
            Some((_, CompletionTarget::AllInstalledPackages { .. }, _))
        ));
        assert!(matches!(
            parse(&["__complete", "1", "prefix", "git"]),
            Some((_, CompletionTarget::AllInstalledPackages { .. }, _))
        ));
        assert!(matches!(
            parse(&["__complete", "1", "reset", "git"]),
            Some((_, CompletionTarget::AllInstalledPackages { .. }, _))
        ));
        assert!(parse(&["__complete", "2", "reset", "--all", "git"]).is_none());
        assert!(matches!(
            parse(&["__complete", "2", "bucket", "add", "ma"]),
            Some((_, CompletionTarget::KnownUnregisteredBuckets, _))
        ));
        assert!(parse(&["__complete", "3", "bucket", "add", "main", "re"]).is_none());
        assert!(parse(&["__complete", "3", "bucket", "add", "--local", "ma"]).is_none());
        assert!(matches!(
            parse(&["__complete", "2", "bucket", "rm", "ma"]),
            Some((
                _,
                CompletionTarget::RegisteredBuckets { git_only: false },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "bucket", "update", "ma"]),
            Some((_, CompletionTarget::RegisteredBuckets { git_only: true }, _))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "cache", "show", "gi"]),
            Some((_, CompletionTarget::CachedApps { .. }, _))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "cache", "rm", "gi"]),
            Some((_, CompletionTarget::CachedApps { .. }, _))
        ));
        assert!(parse(&["__complete", "3", "cache", "rm", "--all", "gi"]).is_none());
        assert!(matches!(
            parse(&["__complete", "1", "config", ""]),
            Some((
                _,
                CompletionTarget::ConfigSettings {
                    stored_only: false,
                    include_subcommands: false,
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "--subcommands", "1", "config", ""]),
            Some((
                _,
                CompletionTarget::ConfigSettings {
                    stored_only: false,
                    include_subcommands: true,
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&[
                "__complete",
                "--subcommands",
                "2",
                "config",
                "--default",
                ""
            ]),
            Some((
                _,
                CompletionTarget::ConfigSettings {
                    stored_only: false,
                    include_subcommands: false,
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "--subcommands", "1", "config", "b", "30"]),
            Some((
                _,
                CompletionTarget::ConfigSettings {
                    stored_only: false,
                    include_subcommands: false,
                },
                _
            ))
        ));
        assert!(parse(&["__complete", "2", "config", "--path", ""]).is_none());
        assert!(parse(&["__complete", "2", "config", "bucket_update_interval", ""]).is_none());
        assert!(matches!(
            parse(&["__complete", "2", "config", "rm", ""]),
            Some((
                _,
                CompletionTarget::ConfigSettings {
                    stored_only: true,
                    include_subcommands: false,
                },
                _
            ))
        ));
        assert!(
            parse(&[
                "__complete",
                "3",
                "config",
                "rm",
                "bucket_update_workers",
                ""
            ])
            .is_none()
        );
        assert!(matches!(
            parse(&["__complete", "2", "shim", "info", "gi"]),
            Some((
                _,
                CompletionTarget::Shims {
                    global: false,
                    custom_only: false,
                    package_only: false,
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "shim", "list", "gi"]),
            Some((
                _,
                CompletionTarget::Shims {
                    global: false,
                    custom_only: false,
                    package_only: false,
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "3", "shim", "-g", "rm", "gi"]),
            Some((
                _,
                CompletionTarget::Shims {
                    global: true,
                    custom_only: true,
                    package_only: false,
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "2", "shim", "alter", "gi"]),
            Some((
                _,
                CompletionTarget::Shims {
                    global: false,
                    custom_only: false,
                    package_only: true,
                    ..
                },
                _
            ))
        ));
        assert!(matches!(
            parse(&["__complete", "4", "shim", "alter", "git", "--provider", "ap"]),
            Some((_, CompletionTarget::ShimProviders { global: false, shim }, _)) if shim == "git"
        ));
        assert!(matches!(
            parse(&["__complete", "1", "which", "gi"]),
            Some((_, CompletionTarget::AllShims, _))
        ));
        assert!(parse(&["__complete", "1", "install", "./app"]).is_none());
        assert!(parse(&["__complete", "1", "install", r".\app"]).is_none());
        assert!(parse(&["__complete", "1", "install", r"C:\app.json"]).is_none());
        assert!(
            parse(&[
                "__complete",
                "1",
                "install",
                "https://example.test/app.json"
            ])
            .is_none()
        );
        assert!(parse(&["__complete", "2", "install", "--arch", ""]).is_none());
        assert!(parse(&["__complete", "2", "install", "--root", ""]).is_none());
        assert!(parse(&["__complete", "1", "install", "--"]).is_none());
    }

    /// Deduplicate bare bucket names, filter qualified names, exclude installed, and keep missing roots absent.
    #[test]
    fn available_name_matching_supports_bare_and_qualified_requests() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing");
        let empty = BTreeSet::new();
        assert!(available_names(&missing, "", &empty).is_empty());
        assert!(!missing.exists());

        let main_dir = temp.path().join("main");
        let extras_dir = temp.path().join("extras");
        std::fs::create_dir(&main_dir).unwrap();
        std::fs::create_dir(&extras_dir).unwrap();
        std::fs::write(main_dir.join("git.json"), br#"{}"#).unwrap();
        std::fs::write(main_dir.join("git-lfs.json"), br#"{}"#).unwrap();
        std::fs::write(main_dir.join("ripgrep.json"), br#"{}"#).unwrap();
        std::fs::write(extras_dir.join("git.json"), br#"{}"#).unwrap();
        std::fs::write(extras_dir.join("vscode.json"), br#"{}"#).unwrap();

        let root = temp.path().join("root");
        let store = BucketStore::new(&root);
        store
            .add("main", dokan_core::BucketSource::Local { path: main_dir })
            .unwrap();
        store
            .add(
                "extras",
                dokan_core::BucketSource::Local { path: extras_dir },
            )
            .unwrap();

        let bare = available_names(&root, "", &empty);
        assert_eq!(
            matching_names(&bare, "", &[]).collect::<Vec<_>>(),
            ["git", "git-lfs", "ripgrep", "vscode"]
        );
        let excluded: BTreeSet<_> = ["git".to_owned()].into_iter().collect();
        let filtered_bare = available_names(&root, "", &excluded);
        assert_eq!(
            matching_names(&filtered_bare, "", &[]).collect::<Vec<_>>(),
            ["git-lfs", "ripgrep", "vscode"]
        );
        let qualified = available_names(&root, "MAIN/gi", &empty);
        assert_eq!(
            matching_names(&qualified, "MAIN/gi", &[OsString::from("MAIN/GIT")])
                .collect::<Vec<_>>(),
            ["main/git-lfs"]
        );
        let filtered_qualified = available_names(&root, "MAIN/gi", &excluded);
        assert_eq!(
            matching_names(&filtered_qualified, "MAIN/gi", &[]).collect::<Vec<_>>(),
            ["main/git-lfs"]
        );
    }

    /// Preserve output errors from either generator without panicking.
    #[test]
    fn completion_write_errors_use_cli_broken_pipe_policy() {
        struct ClosedPipe;

        impl Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        for shell in [CompletionShell::PowerShell, CompletionShell::Nushell] {
            let error = write_script(shell, &mut ClosedPipe).unwrap_err();
            assert!(error.is_broken_pipe());
        }
    }
}
