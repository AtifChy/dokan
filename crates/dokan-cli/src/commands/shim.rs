use std::{
    env, fs,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

use dokan_core::{InstallStore, InstalledPackage, InstalledShim};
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
    if args.global {
        return Err(CliError::UnsupportedOption(
            "global shim management is not supported",
        ));
    }

    match args.action {
        ShimAction::List { patterns } => list(root, &patterns),
        ShimAction::Info { name } => info(root, &name),
        ShimAction::Add { .. } | ShimAction::Rm { .. } | ShimAction::Alter { .. } => {
            Err(CliError::CommandNotImplemented)
        }
    }
}

fn list(root: Option<PathBuf>, patterns: &[String]) -> Result<(), CliError> {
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
    let Some(packages) = packages(root, false)? else {
        return Ok(());
    };
    let shims = packages
        .iter()
        .flat_map(package_shims)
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
                "false".to_owned(),
                shim.hidden.to_string(),
            ]
        }),
        table::stdout_output(),
    )?;
    Ok(())
}

fn info(root: Option<PathBuf>, name: &str) -> Result<(), CliError> {
    let packages = packages(root, true)?.unwrap_or_default();
    let shim = packages
        .iter()
        .flat_map(package_shims)
        .find(|shim| shim.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| CliError::ShimNotFound(name.to_owned()))?;
    let rows = [
        ("Name", shim.name),
        ("Path", display_path(&shim.path)),
        ("Target", display_path(&shim.target)),
        ("Source", shim.source),
        ("Type", shim.kind.to_owned()),
        ("Alternatives", "-".to_owned()),
        ("IsGlobal", "false".to_owned()),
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
    let mut found_shim = false;
    for directory in env::split_paths(&path) {
        if same_path(&directory, shim_directory) {
            found_shim = true;
            continue;
        }
        if candidates.iter().any(|candidate| {
            candidate
                .file_name()
                .is_some_and(|file| directory.join(file).is_file())
        }) {
            return true;
        }
    }
    !found_shim
}

fn same_path(left: &Path, right: &Path) -> bool {
    let left = fs::canonicalize(left).unwrap_or_else(|_| left.to_owned());
    let right = fs::canonicalize(right).unwrap_or_else(|_| right.to_owned());
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}
