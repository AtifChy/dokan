use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{Cursor, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    StateError,
    fs::{self as owned, directory, error, invalid, metadata},
};
pub(super) use crate::layout::SHIMS_DIR;
use crate::{Architecture, LoadedManifest};

const LAUNCHER_FILE: &str = "launcher.exe";
const GUI_LAUNCHER_FILE: &str = "launcher-gui.exe";
const GUI_SUBSYSTEM: u16 = 2;
pub(super) const LAUNCHER_LIMIT: u64 = 8 * 1024 * 1024;

pub use dokan_shim::{LAUNCHER_FILE as SHIM_LAUNCHER_FILE, SHIM_CONFIG_LIMIT};

const MAX_BIN_ENTRIES: usize = 128;
const PYTHON_SHEBANG_LIMIT: usize = 128;
#[cfg(windows)]
const MAX_ENV_ENTRIES: usize = 4096;

/// Search order for command extensions, matching Windows command resolution.
#[cfg(windows)]
const COMMAND_EXTENSIONS: [(&str, u8); 5] =
    [("com", 0), ("exe", 1), ("bat", 2), ("cmd", 3), ("ps1", 4)];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledShim {
    pub name: String,
    pub target: PathBuf,
    pub arguments: Option<String>,
    pub config_sha256: String,
    pub external: bool,
    pub wrappers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gui_launcher_sha256: Option<String>,
}

impl InstalledShim {
    /// Select the staged launcher and fingerprint for this alias.
    fn launcher<'a>(&'a self, console_hash: Option<&'a str>) -> Option<(&'static str, &'a str)> {
        if let Some(hash) = self.gui_launcher_sha256.as_deref() {
            Some((GUI_LAUNCHER_FILE, hash))
        } else {
            console_hash.map(|hash| (LAUNCHER_FILE, hash))
        }
    }
}

/// Read only the PE headers needed to locate and identify the Windows subsystem.
fn pe_subsystem(mut image: impl Read + Seek) -> Option<(u64, u16)> {
    const SUBSYSTEM_OFFSET: usize = 68;
    let mut dos = [0; 64];
    image.read_exact(&mut dos).ok()?;
    let pe_offset = u64::from(u32::from_le_bytes(dos[60..64].try_into().ok()?));
    if !dos.starts_with(b"MZ") || pe_offset < dos.len() as u64 {
        return None;
    }
    image.seek(SeekFrom::Start(pe_offset)).ok()?;
    let mut coff = [0; 24];
    image.read_exact(&mut coff).ok()?;
    let optional_size = u16::from_le_bytes(coff[20..22].try_into().ok()?);
    let mut optional = [0; SUBSYSTEM_OFFSET + 2];
    if !coff.starts_with(b"PE\0\0") || usize::from(optional_size) < optional.len() {
        return None;
    }
    image.read_exact(&mut optional).ok()?;
    if !matches!(&optional[..2], [0x0b, 0x01] | [0x0b, 0x02]) {
        return None;
    }
    let optional_start = pe_offset + coff.len() as u64;
    if optional_start + u64::from(optional_size) > image.seek(SeekFrom::End(0)).ok()? {
        return None;
    }
    let subsystem = u16::from_le_bytes(optional[SUBSYSTEM_OFFSET..].try_into().ok()?);
    Some((optional_start + SUBSYSTEM_OFFSET as u64, subsystem))
}

/// Use the GUI launcher only for native commands whose PE subsystem can be identified.
pub(super) fn is_gui_target(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("com")
    }) && fs::File::open(path)
        .ok()
        .and_then(pe_subsystem)
        .is_some_and(|(_, subsystem)| subsystem == GUI_SUBSYSTEM)
}

/// Derive a GUI launcher without modifying the packaged console launcher.
pub(super) fn gui_launcher(launcher: &Path, bytes: &[u8]) -> Result<Vec<u8>, StateError> {
    let (offset, _) = pe_subsystem(Cursor::new(bytes))
        .ok_or_else(|| invalid(launcher, "shim launcher has no supported PE subsystem"))?;
    let offset = usize::try_from(offset).map_err(|_| {
        invalid(
            launcher,
            "shim launcher subsystem offset exceeds address space",
        )
    })?;
    let mut gui = bytes.to_vec();
    gui[offset..offset + 2].copy_from_slice(&GUI_SUBSYSTEM.to_le_bytes());
    Ok(gui)
}

/// Stage at most one GUI launcher per generation and reuse its hash for all GUI aliases.
fn stage_gui_launcher(
    stage: &Path,
    launcher: &Path,
    bytes: &[u8],
    hash: &mut Option<String>,
) -> Result<String, StateError> {
    if let Some(hash) = hash {
        return Ok(hash.clone());
    }
    let gui = gui_launcher(launcher, bytes)?;
    let digest = owned::digest(&gui);
    let staged = stage.join(GUI_LAUNCHER_FILE);
    if !matches(&staged, &digest, LAUNCHER_LIMIT)? {
        owned::write_new(&staged, &gui)?;
    }
    *hash = Some(digest.clone());
    Ok(digest)
}

/// Child command discovery uses only environment and engines supplied by the caller.
#[derive(Clone, Copy, Default)]
pub(super) struct Inputs<'a> {
    launcher: Option<&'a Path>,
    engine: Option<&'a Path>,
    environment: &'a [(std::ffi::OsString, std::ffi::OsString)],
}
impl<'a> From<Option<&'a Path>> for Inputs<'a> {
    fn from(launcher: Option<&'a Path>) -> Self {
        Self {
            launcher,
            ..Self::default()
        }
    }
}
impl<'a> From<&'a super::InstallOptions> for Inputs<'a> {
    fn from(options: &'a super::InstallOptions) -> Self {
        Self {
            launcher: options.shim_launcher.as_deref(),
            engine: options.powershell.as_deref(),
            environment: &options.environment,
        }
    }
}

#[derive(Debug)]
pub(super) struct RequestedShim {
    name: String,
    target: PathBuf,
    arguments: Option<String>,
}

/// A post-install native shim request, kept separate from manifest parsing.
#[derive(Debug, Clone)]
pub(super) struct LateShimRequest {
    pub target: PathBuf,
    pub name: String,
    pub arguments: Option<String>,
}

/// Borrow directory targets expanded into late shim arguments.
pub(super) struct LateShimDirs<'a> {
    pub payload: &'a Path,
    pub current: &'a Path,
    pub persist: &'a Path,
}

/// Stage bounded EXE/COM targets for a late helper and extend candidate ownership.
///
/// Other payload formats and alias takeover are deliberately unsupported here.
pub(super) fn prepare_late(
    generation: &Path,
    dirs: LateShimDirs<'_>,
    inputs: Inputs<'_>,
    record: &mut super::InstalledRecord,
    requests: Vec<LateShimRequest>,
    root: &Path,
) -> Result<(), StateError> {
    let LateShimDirs {
        payload,
        current,
        persist,
    } = dirs;
    if requests.is_empty() {
        return Ok(());
    }
    if record.shims.len() + requests.len() > MAX_BIN_ENTRIES {
        return Err(invalid(generation, "too many commands in bin"));
    }
    let launcher = inputs
        .launcher
        .ok_or_else(|| invalid(generation, "the native shim launcher was not supplied"))?;
    let launcher_bytes = owned::bytes(launcher, LAUNCHER_LIMIT)?;
    if !launcher_bytes.starts_with(b"MZ") {
        return Err(invalid(
            launcher,
            "shim launcher is not a Windows executable",
        ));
    }
    let launcher_hash = owned::digest(&launcher_bytes);
    if record
        .shim_launcher_sha256
        .as_deref()
        .is_some_and(|existing| existing != launcher_hash)
    {
        return Err(invalid(
            generation,
            "shim launcher differs from candidate ownership",
        ));
    }

    let stage = generation.join(SHIMS_DIR);
    owned::ensure_directory(&stage)?;
    let staged_launcher = stage.join(LAUNCHER_FILE);
    if metadata(&staged_launcher)?.is_none() {
        owned::write_new(&staged_launcher, &launcher_bytes)?;
    } else if owned::digest(&owned::bytes(&staged_launcher, LAUNCHER_LIMIT)?) != launcher_hash {
        return Err(invalid(&staged_launcher, "prepared shim launcher changed"));
    }

    let mut aliases = record
        .shims
        .iter()
        .map(|shim| shim.name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    let mut prepared = Vec::with_capacity(requests.len());
    let mut gui_hash = None;
    let simplified_current = dunce::simplified(current);
    let simplified_payload = dunce::simplified(payload).to_owned();
    let simplified_persist = dunce::simplified(persist);
    for request in requests {
        let name = request.name.to_ascii_lowercase();
        if !crate::package::valid_component(&name) || !aliases.insert(name.clone()) {
            return Err(invalid(
                Path::new(&request.name),
                "invalid or duplicate bin alias",
            ));
        }
        let arguments = request.arguments.map(|args| {
            super::templates::expand_dir_placeholders(
                &args,
                simplified_current,
                &simplified_payload,
                simplified_persist,
            )
        });
        if arguments.as_ref().is_some_and(|arguments| {
            arguments.contains(['\0', '\r', '\n']) || arguments.encode_utf16().count() > 8192
        }) {
            return Err(invalid(
                Path::new(&request.name),
                "bin arguments exceed their supported size",
            ));
        }
        let target = if request.target.is_absolute() {
            dunce::simplified(&request.target).to_owned()
        } else {
            simplified_payload.join(request.target)
        };
        let target = owned::scoped_file_path(&target, &simplified_payload)?;
        let extension = target
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if !["exe", "com", "bat", "cmd", "ps1"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
        {
            return Err(invalid(
                &target,
                "late shims support only EXE, COM, BAT, CMD and PS1 payload targets",
            ));
        }
        let relative = target
            .strip_prefix(&simplified_payload)
            .map_err(|_| invalid(&target, "bin target is outside the candidate payload"))?;
        let gui_launcher_sha256 = (["exe", "com"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
            && is_gui_target(&target))
        .then(|| stage_gui_launcher(&stage, launcher, &launcher_bytes, &mut gui_hash))
        .transpose()?;
        let (wrappers, config_bytes) =
            stage_command_config(&stage, &name, &target, arguments.as_deref(), inputs, false)?;
        prepared.push(InstalledShim {
            name,
            target: relative.to_owned(),
            arguments,
            config_sha256: owned::digest(&config_bytes),
            external: false,
            wrappers,
            gui_launcher_sha256,
        });
    }
    for shim in &prepared {
        if occupied(root, shim)? {
            return Err(invalid(
                &root.join(format!("{}.exe", shim.name)),
                "command is already occupied",
            ));
        }
    }
    record.shims.extend(prepared);
    record.shim_launcher_sha256 = Some(launcher_hash);
    Ok(())
}

/// Stage script wrappers when needed and write the shim config file for one target.
fn stage_command_config(
    stage: &Path,
    name: &str,
    absolute: &Path,
    arguments: Option<&str>,
    inputs: Inputs<'_>,
    package_python_script: bool,
) -> Result<(BTreeMap<String, String>, Vec<u8>), StateError> {
    let mut wrappers = BTreeMap::new();
    let extension = absolute
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let python_script = package_python_script && extension.is_empty();
    let (program, prefix, suffix) = if python_script {
        let script = format!("\"{}\"", dunce::simplified(absolute).display());
        let prefix = match arguments.filter(|arguments| !arguments.is_empty()) {
            Some(arguments) => format!("{script} {arguments}"),
            None => script,
        };
        (python_interpreter(inputs)?, Some(prefix), None)
    } else if extension.eq_ignore_ascii_case("ps1") {
        for (extension, bytes) in super::shim_wrappers::render(name, absolute, arguments)? {
            if bytes.len() as u64 > SHIM_CONFIG_LIMIT {
                return Err(invalid(stage, "script command wrapper exceeds 64 KiB"));
            }
            owned::write_new(&stage.join(format!("{name}.{extension}")), &bytes)?;
            wrappers.insert(extension, owned::digest(&bytes));
        }
        let engine = inputs
            .engine
            .filter(|engine| engine.is_absolute())
            .ok_or_else(|| {
                invalid(
                    absolute,
                    "an explicit PowerShell engine is required for script command wrappers",
                )
            })?;
        (
            engine.to_owned(),
            Some(format!(
                "-NoLogo -NoProfile -ExecutionPolicy Bypass -File \"{}\" {}",
                dunce::simplified(absolute).display(),
                arguments.unwrap_or_default()
            )),
            None,
        )
    } else if ["cmd", "bat"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        for (extension, bytes) in super::shim_wrappers::render(name, absolute, arguments)? {
            if bytes.len() as u64 > SHIM_CONFIG_LIMIT {
                return Err(invalid(stage, "script command wrapper exceeds 64 KiB"));
            }
            owned::write_new(&stage.join(format!("{name}.{extension}")), &bytes)?;
            wrappers.insert(extension, owned::digest(&bytes));
        }
        (
            command_interpreter(inputs)?,
            Some(format!(
                "/d /s /c \"\"{}\" {}",
                dunce::simplified(absolute).display(),
                arguments.unwrap_or_default()
            )),
            Some("\"".to_owned()),
        )
    } else if ["exe", "com"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
    {
        (absolute.to_owned(), arguments.map(str::to_owned), None)
    } else {
        return Err(invalid(absolute, "unsupported resolved command extension"));
    };
    let config_bytes = dokan_shim::encode_config(&program, prefix.as_deref(), suffix.as_deref())
        .ok_or_else(|| invalid(stage, "shim config contains NUL or exceeds 64 KiB"))?;
    owned::write_new(&stage.join(format!("{name}.shim")), &config_bytes)?;
    Ok((wrappers, config_bytes))
}

/// Recognize only the two supported Python shebangs on a package-owned file.
fn python_shebang(path: &Path) -> Result<bool, StateError> {
    let file =
        fs::File::open(path).map_err(|source| error("read command script header", path, source))?;
    let mut header = Vec::with_capacity(PYTHON_SHEBANG_LIMIT);
    file.take(PYTHON_SHEBANG_LIMIT as u64)
        .read_to_end(&mut header)
        .map_err(|source| error("read command script header", path, source))?;
    let line = header
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    Ok(line == b"#!/usr/bin/env python3" || line == b"#!/usr/bin/python3")
}

/// Resolve Python from caller PATH, trying the second name only when the first is missing.
fn python_interpreter(inputs: Inputs<'_>) -> Result<PathBuf, StateError> {
    if let Some(program) = try_external(Path::new("python3.exe"), inputs)? {
        return Ok(program);
    }
    try_external(Path::new("python.exe"), inputs)?.ok_or_else(|| {
        invalid(
            Path::new("python3.exe"),
            "Python was not found in the caller search path",
        )
    })
}

/// Resolve effective bin entries and reject unsupported paths, aliases and arguments.
pub(super) fn requested(
    manifest: &LoadedManifest,
    arch: Architecture,
) -> Result<Vec<RequestedShim>, StateError> {
    let source = manifest.manifest();
    let bin = source
        .architecture
        .get(&arch)
        .and_then(|fields| fields.bin.as_ref())
        .or(source.installation.bin.as_ref());
    let mut names = HashSet::new();
    let mut result = Vec::new();
    for entry in bin.into_iter().flat_map(|entries| entries.binaries()) {
        if result.len() >= MAX_BIN_ENTRIES {
            return Err(invalid(Path::new("bin"), "too many commands in bin"));
        }
        let target = PathBuf::from(entry.path.replace('\\', "/"));
        if target.as_os_str().len() > 1024
            || target.components().count() > 32
            || target
                .components()
                .any(|part| matches!(part, Component::ParentDir))
            || entry
                .path
                .contains(['\0', '"', '<', '>', '|', '*', '?', '\r', '\n'])
            || (target.has_root() && !target.is_absolute())
            || (!target.is_absolute() && entry.path.contains(':'))
        {
            return Err(invalid(&target, "bin target is not a supported path"));
        }
        if target.extension().is_some_and(|ext| {
            !["exe", "com", "cmd", "bat", "ps1"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        }) {
            return Err(invalid(&target, "unsupported bin target extension"));
        }
        let name = entry
            .alias
            .or_else(|| {
                target
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .ok_or_else(|| invalid(&target, "bin target has no command name"))?
            .to_ascii_lowercase();
        if !crate::package::valid_component(&name) || !names.insert(name.clone()) {
            return Err(invalid(&target, "invalid or duplicate bin alias"));
        }
        if entry.arguments.as_ref().is_some_and(|args| {
            args.contains(['\0', '\r', '\n']) || args.encode_utf16().count() > 8192
        }) {
            return Err(invalid(
                &target,
                "bin arguments exceed their supported size",
            ));
        }
        result.push(RequestedShim {
            name,
            target,
            arguments: entry.arguments,
        });
    }
    Ok(result)
}

/// Discover top-level commands in package-owned `env_add_path` directories.
#[cfg(windows)]
fn environment_requests(
    payload: &Path,
    manifest: &LoadedManifest,
    architecture: Architecture,
    has_engine: bool,
    has_command_interpreter: bool,
) -> Result<Vec<RequestedShim>, StateError> {
    let Some(entries) = super::integrations::environment_entries(manifest, architecture) else {
        return Ok(Vec::new());
    };
    let mut requests = Vec::new();
    let mut names = HashSet::new();
    let mut scanned_entries = 0;
    for env_entry in entries.as_slice() {
        if Path::new(env_entry).is_absolute() {
            continue;
        }
        let relative = super::integrations::relative(env_entry)?;
        super::integrations::path_directory(payload, &relative)?;
        let directory = payload.join(&relative);
        let Some(metadata) = owned::metadata(&directory)? else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let mut best = BTreeMap::new();
        for entry in fs::read_dir(&directory)
            .map_err(|source| error("scan environment path", &directory, source))?
        {
            if scanned_entries >= MAX_ENV_ENTRIES {
                return Err(invalid(&directory, "environment path has too many entries"));
            }
            scanned_entries += 1;
            let entry =
                entry.map_err(|source| error("scan environment path", &directory, source))?;
            let file_type = entry
                .file_type()
                .map_err(|source| error("scan environment path", &directory, source))?;
            if !file_type.is_file() {
                continue;
            }
            let path = entry.path();
            let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
                continue;
            };
            let Some((_, rank)) = COMMAND_EXTENSIONS
                .iter()
                .find(|(known, _)| extension.eq_ignore_ascii_case(known))
            else {
                continue;
            };
            if (*rank == 4 && !has_engine)
                || ((*rank == 2 || *rank == 3) && !has_command_interpreter)
            {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|value| value.to_str()) else {
                tracing::debug!(path = %path.display(), "Skipping environment command with invalid name");
                continue;
            };
            if !crate::package::valid_component(name) {
                tracing::debug!(path = %path.display(), "Skipping environment command with unsupported name");
                continue;
            }
            let file = entry.file_name();
            best.entry(name.to_ascii_lowercase())
                .and_modify(|current: &mut (u8, PathBuf)| {
                    if *rank < current.0 {
                        *current = (*rank, relative.join(&file));
                    }
                })
                .or_insert_with(|| (*rank, relative.join(&file)));
        }
        let mut candidates = best.into_iter().collect::<Vec<_>>();
        candidates
            .sort_by(|left, right| left.1.0.cmp(&right.1.0).then_with(|| left.0.cmp(&right.0)));
        for (name, (_, target)) in candidates {
            if names.insert(name.clone()) {
                if requests.len() >= MAX_BIN_ENTRIES {
                    return Err(invalid(&directory, "too many commands in environment path"));
                }
                requests.push(RequestedShim {
                    name,
                    target,
                    arguments: None,
                });
            }
        }
    }
    Ok(requests)
}

/// Append discovered PATH commands without replacing explicit bin entries.
#[cfg(windows)]
fn include_environment_requests(
    requests: &mut Vec<RequestedShim>,
    payload: &Path,
    manifest: &LoadedManifest,
    architecture: Architecture,
    inputs: Inputs<'_>,
) -> Result<(), StateError> {
    let mut names = requests
        .iter()
        .map(|request| request.name.clone())
        .collect::<HashSet<_>>();
    let has_engine = inputs.engine.is_some_and(Path::is_absolute);
    let has_command_interpreter = command_interpreter(inputs).is_ok();
    for request in environment_requests(
        payload,
        manifest,
        architecture,
        has_engine,
        has_command_interpreter,
    )? {
        if names.insert(request.name.clone()) {
            requests.push(request);
        }
    }
    Ok(())
}

/// Verify every target component without following links out of the staged payload.
fn target_file(payload: &Path, relative: &Path) -> Result<PathBuf, StateError> {
    let mut path = payload.to_owned();
    for part in relative.components() {
        path.push(part);
        metadata(&path)?.ok_or_else(|| invalid(&path, "bin target does not exist"))?;
    }
    if !metadata(&path)?.is_some_and(|meta| meta.is_file()) {
        return Err(invalid(&path, "bin target is not a regular file"));
    }
    Ok(path)
}

/// Resolve only caller-selected search paths, never the package manager's process environment.
fn external(target: &Path, inputs: Inputs<'_>) -> Result<PathBuf, StateError> {
    try_external(target, inputs)?.ok_or_else(|| {
        invalid(
            target,
            "external command was not found in the caller search path",
        )
    })
}

/// Resolve an optional command from caller-selected paths.
fn try_external(target: &Path, inputs: Inputs<'_>) -> Result<Option<PathBuf>, StateError> {
    let candidates = if target.is_absolute() {
        vec![target.to_owned()]
    } else {
        if target.components().count() != 1 {
            return Err(invalid(target, "missing relative bin target"));
        }
        let path = inputs
            .environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value);
        let extensions: Vec<_> = inputs
            .environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATHEXT"))
            .and_then(|(_, value)| value.to_str())
            .unwrap_or(".COM;.EXE;.BAT;.CMD;.PS1")
            .split(';')
            .map(|value| value.trim().trim_start_matches('.'))
            .filter(|value| {
                ["com", "exe", "bat", "cmd", "ps1"]
                    .iter()
                    .any(|known| value.eq_ignore_ascii_case(known))
            })
            .take(16)
            .collect();
        let mut candidates = Vec::new();
        if let Some(path) = path {
            for (index, directory) in std::env::split_paths(path).enumerate() {
                if index >= 128 {
                    return Err(invalid(
                        target,
                        "command search path exceeds 128 directories",
                    ));
                }
                // Ignore empty PATH segments without searching the working directory.
                if directory.as_os_str().is_empty() {
                    continue;
                }
                if !directory.is_absolute() {
                    return Err(invalid(&directory, "command search paths must be absolute"));
                }
                if target.extension().is_some() {
                    candidates.push(directory.join(target));
                } else {
                    for extension in &extensions {
                        candidates.push(directory.join(target).with_extension(extension));
                    }
                }
            }
        }
        candidates
    };
    for candidate in candidates {
        match fs::metadata(&candidate) {
            Ok(meta) if meta.is_file() => return Ok(Some(candidate)),
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(source) => return Err(error("inspect external command", &candidate, source)),
        }
    }
    Ok(None)
}

/// Resolve a payload first and record external files only as references.
fn resolve(
    payload: &Path,
    target: &Path,
    inputs: Inputs<'_>,
) -> Result<(PathBuf, bool), StateError> {
    if !target.is_absolute() && metadata(&payload.join(target))?.is_some() {
        target_file(payload, target)?;
        return Ok((target.to_owned(), false));
    }
    Ok((external(target, inputs)?, true))
}

/// Require an explicit command interpreter for batch payloads without consulting global configuration.
fn command_interpreter(inputs: Inputs<'_>) -> Result<PathBuf, StateError> {
    if let Some((_, value)) = inputs
        .environment
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("COMSPEC"))
    {
        return external(Path::new(value), inputs);
    }
    external(Path::new("cmd.exe"), inputs)
}

/// Stage shared launchers, immutable configs and script wrappers before install intent.
pub(super) fn prepare(
    directory: &Path,
    payload: &Path,
    current: &Path,
    original: &Path,
    manifest: &LoadedManifest,
    record: &super::InstalledRecord,
    inputs: Inputs<'_>,
) -> Result<(Vec<InstalledShim>, Option<String>), StateError> {
    let requests = requested(manifest, record.architecture)?;
    #[cfg(not(windows))]
    {
        if requests.is_empty() {
            return Ok((Vec::new(), None));
        }
        return Err(invalid(directory, "command shims require Windows"));
    }
    #[cfg(windows)]
    {
        let mut requests = requests;
        if inputs.launcher.is_some() {
            include_environment_requests(
                &mut requests,
                payload,
                manifest,
                record.architecture,
                inputs,
            )?;
        }
        if requests.is_empty() {
            return Ok((Vec::new(), None));
        }
        if requests.len() > MAX_BIN_ENTRIES {
            return Err(invalid(directory, "too many commands in bin"));
        }
        let launcher = inputs
            .launcher
            .ok_or_else(|| invalid(directory, "the native shim launcher was not supplied"))?;
        let bytes = owned::bytes(launcher, LAUNCHER_LIMIT)?;
        if !bytes.starts_with(b"MZ") {
            return Err(invalid(
                launcher,
                "shim launcher is not a Windows executable",
            ));
        }
        let stage = directory.join(SHIMS_DIR);
        owned::ensure_directory(&stage)?;
        owned::write_new(&stage.join(LAUNCHER_FILE), &bytes)?;
        let hash = owned::digest(&bytes);
        let persist = current
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .ok_or_else(|| invalid(current, "current command path has no installation root"))?
            .join(crate::layout::PERSIST_DIR)
            .join(&record.name);
        let mut records = Vec::new();
        let mut gui_hash = None;
        for request in requests {
            let (target, external) = resolve(payload, &request.target, inputs)?;
            let gui_target = if external {
                is_gui_target(&target)
            } else {
                is_gui_target(&payload.join(&target))
            };
            let gui_launcher_sha256 = gui_target
                .then(|| stage_gui_launcher(&stage, launcher, &bytes, &mut gui_hash))
                .transpose()?;
            let absolute = if external {
                target.clone()
            } else {
                current.join(&target)
            };
            let extensionless_python = !external
                && absolute.extension().is_none()
                && python_shebang(&payload.join(&target))?;
            let script = extensionless_python
                || absolute.extension().is_some_and(|extension| {
                    ["ps1", "cmd", "bat"]
                        .iter()
                        .any(|known| extension.eq_ignore_ascii_case(known))
                });
            let original_arg = if script {
                dunce::simplified(original)
            } else {
                original
            };
            let persist_arg = if script {
                dunce::simplified(&persist)
            } else {
                &persist
            };
            let current_arg = if script {
                dunce::simplified(current)
            } else {
                current
            };
            let arguments = request.arguments.map(|args| {
                super::templates::expand_dir_placeholders(
                    &args,
                    current_arg,
                    original_arg,
                    persist_arg,
                )
            });
            let (wrappers, config_bytes) = stage_command_config(
                &stage,
                &request.name,
                &absolute,
                arguments.as_deref(),
                inputs,
                extensionless_python,
            )?;
            records.push(InstalledShim {
                name: request.name,
                target,
                arguments,
                config_sha256: owned::digest(&config_bytes),
                external,
                wrappers,
                gui_launcher_sha256,
            });
        }
        Ok((records, Some(hash)))
    }
}

/// Allow replacement only when every occupied alias is fully owned by an installed package.
pub(super) fn preflight_install(
    root: &Path,
    aliases: &[String],
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    directory(root)?;
    for alias in aliases {
        let path = root.join(format!("{alias}.exe"));
        if !["exe", "shim", "cmd", "ps1"]
            .into_iter()
            .try_fold(false, |found, extension| {
                Ok::<_, StateError>(
                    found || metadata(&root.join(format!("{alias}.{extension}")))?.is_some(),
                )
            })?
        {
            continue;
        }
        let mut owners = 0;
        for package in providers {
            if let Some(shim) = package.record.shims.iter().find(|shim| shim.name == *alias)
                && published_matches(root, shim, package.record.shim_launcher_sha256.as_deref())?
            {
                owners += 1;
            }
        }
        if owners != 1 {
            return Err(invalid(
                &path,
                "command is already owned or a foreign file exists",
            ));
        }
    }
    Ok(())
}

/// Revalidate lifecycle commands while holding the writer lock, before journaling publication.
pub(super) fn preflight_takeover(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    directory(root)?;
    for record in records {
        if !occupied(root, record)? || partial_published_matches(root, record, launcher_hash)? {
            continue;
        }
        let mut owners = 0;
        for package in providers {
            if let Some(shim) = package
                .record
                .shims
                .iter()
                .find(|shim| shim.name == record.name)
                && published_matches(root, shim, package.record.shim_launcher_sha256.as_deref())?
            {
                owners += 1;
            }
        }
        if owners != 1 {
            return Err(invalid(
                &root.join(format!("{}.exe", record.name)),
                "command is already owned or a foreign file exists",
            ));
        }
    }
    Ok(())
}

/// Revalidate effective update aliases and return the aliases that remain selected.
pub(super) fn preflight_update_selection(
    root: &Path,
    old: &[InstalledShim],
    old_selected: &BTreeSet<String>,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<BTreeSet<String>, StateError> {
    directory(root)?;
    let old_aliases = old
        .iter()
        .map(|shim| shim.name.as_str())
        .collect::<HashSet<_>>();
    let mut selected = BTreeSet::new();
    for record in records {
        let provisional = partial_published_matches(root, record, launcher_hash)?;
        let occupied = occupied(root, record)?;
        let mut owners = 0;
        if occupied && !provisional {
            for package in providers {
                if let Some(shim) = package
                    .record
                    .shims
                    .iter()
                    .find(|shim| shim.name == record.name)
                    && published_matches(
                        root,
                        shim,
                        package.record.shim_launcher_sha256.as_deref(),
                    )?
                {
                    owners += 1;
                }
            }
            if owners != 1 {
                return Err(invalid(
                    &root.join(format!("{}.exe", record.name)),
                    "command is already owned or a foreign file exists",
                ));
            }
        }
        if old_selected.contains(&record.name)
            || (!old_aliases.contains(record.name.as_str()) && owners == 0)
        {
            selected.insert(record.name.clone());
        }
    }
    Ok(selected)
}

/// Replace each verified installed provider before publishing the new package's commands.
pub(super) fn takeover(
    root: &Path,
    generation: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    for record in records {
        if !occupied(root, record)? {
            continue;
        }
        let mut owners = Vec::new();
        for package in providers {
            if let Some(shim) = package
                .record
                .shims
                .iter()
                .find(|shim| shim.name == record.name)
                && partial_published_matches(
                    root,
                    shim,
                    package.record.shim_launcher_sha256.as_deref(),
                )?
            {
                owners.push((package, shim));
            }
        }
        if owners.len() == 1 {
            let (package, owner) = owners[0];
            remove(
                root,
                std::slice::from_ref(owner),
                package.record.shim_launcher_sha256.as_deref(),
            )?;
        } else if owners.len() > 1 {
            return Err(invalid(
                &root.join(format!("{}.exe", record.name)),
                "command is already owned or a foreign file exists",
            ));
        }
    }
    publish(root, generation, records, launcher_hash)
}

/// Remove only the active package provider and promote a retained alternative when available.
pub(super) fn remove_provider(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    for record in records {
        if partial_published_matches(root, record, launcher_hash)? {
            remove(root, std::slice::from_ref(record), launcher_hash)?;
        }

        let mut alternatives = Vec::new();
        let mut active_alternative = false;
        for package in providers {
            if let Some(shim) = package
                .record
                .shims
                .iter()
                .find(|shim| shim.name == record.name)
            {
                alternatives.push((package, shim));
                if published_matches(root, shim, package.record.shim_launcher_sha256.as_deref())? {
                    active_alternative = true;
                }
            }
        }
        alternatives.sort_by(|left, right| left.0.record.name.cmp(&right.0.record.name));
        if !active_alternative && let Some((package, alternative)) = alternatives.first() {
            publish(
                root,
                &provider_generation(root, package)?,
                std::slice::from_ref(alternative),
                package.record.shim_launcher_sha256.as_deref(),
            )?;
        } else if !active_alternative && occupied(root, record)? {
            return Err(invalid(
                &root.join(format!("{}.exe", record.name)),
                "command ownership changed before package removal",
            ));
        }
    }
    Ok(())
}

/// Check whether another installed package currently owns the published alias.
fn owned_by_other_provider(
    root: &Path,
    name: &str,
    providers: &[super::InstalledPackage],
    exclude: Option<&str>,
) -> Result<bool, StateError> {
    for package in providers {
        if exclude.is_some_and(|excluded| package.record.name == excluded) {
            continue;
        }
        if let Some(shim) = package.record.shims.iter().find(|shim| shim.name == name)
            && published_matches(root, shim, package.record.shim_launcher_sha256.as_deref())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Undo precommit publication without deleting aliases still owned by an existing provider.
pub(super) fn remove_install(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    for record in records {
        if partial_published_matches(root, record, launcher_hash)? {
            remove(root, std::slice::from_ref(record), launcher_hash)?;
            continue;
        }
        if !owned_by_other_provider(root, &record.name, providers, None)? && occupied(root, record)?
        {
            return Err(invalid(
                &root.join(format!("{}.exe", record.name)),
                "command ownership changed before installation rollback",
            ));
        }
    }
    Ok(())
}

fn provider_generation(
    root: &Path,
    package: &super::InstalledPackage,
) -> Result<PathBuf, StateError> {
    let install_root = root
        .parent()
        .ok_or_else(|| invalid(root, "shim directory has no installation root"))?;
    Ok(install_root
        .join(super::state::APPS_DIR)
        .join(&package.record.name)
        .join(super::state::GENERATIONS_DIR)
        .join(&package.record.generation))
}

/// Admit removal when each occupied alias is owned by this package or another installed provider.
pub(super) fn verify_provider_removal(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
    exclude: Option<&str>,
) -> Result<(), StateError> {
    for record in records {
        if published_matches(root, record, launcher_hash)? {
            continue;
        }
        if !owned_by_other_provider(root, &record.name, providers, exclude)?
            && occupied(root, record)?
        {
            return Err(invalid(
                &root.join(format!("{}.exe", record.name)),
                "command ownership changed before package removal",
            ));
        }
    }
    Ok(())
}

fn occupied(root: &Path, record: &InstalledShim) -> Result<bool, StateError> {
    ["exe", "shim", "cmd", "ps1"]
        .into_iter()
        .try_fold(false, |occupied, extension| {
            Ok(occupied || metadata(&root.join(format!("{}.{extension}", record.name)))?.is_some())
        })
}

pub(super) fn published_matches(
    root: &Path,
    record: &InstalledShim,
    launcher_hash: Option<&str>,
) -> Result<bool, StateError> {
    let Some((_, launcher_hash)) = record.launcher(launcher_hash) else {
        return Ok(false);
    };
    let expected = [
        ("exe", Some(launcher_hash)),
        ("shim", Some(record.config_sha256.as_str())),
        ("cmd", record.wrappers.get("cmd").map(String::as_str)),
        ("ps1", record.wrappers.get("ps1").map(String::as_str)),
    ];
    for (extension, hash) in expected {
        let path = root.join(format!("{}.{extension}", record.name));
        let matches = match hash {
            Some(hash) => fingerprint_matches(
                &path,
                hash,
                if extension == "exe" {
                    LAUNCHER_LIMIT
                } else {
                    SHIM_CONFIG_LIMIT
                },
            )?,
            None => metadata(&path)?.is_none(),
        };
        if !matches {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn partial_published_matches(
    root: &Path,
    record: &InstalledShim,
    launcher_hash: Option<&str>,
) -> Result<bool, StateError> {
    let Some((_, launcher_hash)) = record.launcher(launcher_hash) else {
        return Ok(false);
    };
    let expected = [
        ("exe", Some(launcher_hash)),
        ("shim", Some(record.config_sha256.as_str())),
        ("cmd", record.wrappers.get("cmd").map(String::as_str)),
        ("ps1", record.wrappers.get("ps1").map(String::as_str)),
    ];
    let mut config_matches = false;
    for (extension, hash) in expected {
        let path = root.join(format!("{}.{extension}", record.name));
        if metadata(&path)?.is_none() {
            continue;
        }
        let Some(hash) = hash else {
            return Ok(false);
        };
        if !fingerprint_matches(
            &path,
            hash,
            if extension == "exe" {
                LAUNCHER_LIMIT
            } else {
                SHIM_CONFIG_LIMIT
            },
        )? {
            return Ok(false);
        }
        if extension == "shim" {
            config_matches = true;
        }
    }
    Ok(config_matches)
}

/// Compare provider candidates without treating another provider's bytes as corruption.
fn fingerprint_matches(path: &Path, digest: &str, limit: u64) -> Result<bool, StateError> {
    if metadata(path)?.is_none() {
        return Ok(false);
    }
    Ok(owned::digest(&owned::bytes(path, limit)?) == digest)
}

/// Validate known interpreter requirements before any download or lifecycle mutation.
fn preflight_interpreters(
    requests: &[RequestedShim],
    inputs: Inputs<'_>,
) -> Result<(), StateError> {
    for request in requests {
        if request
            .target
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ps1"))
        {
            let engine = inputs
                .engine
                .filter(|engine| engine.is_absolute())
                .ok_or_else(|| {
                    invalid(
                        &request.target,
                        "an explicit PowerShell engine is required for script command wrappers",
                    )
                })?;
            external(engine, inputs)?;
        } else if request.target.extension().is_some_and(|extension| {
            ["cmd", "bat"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        }) {
            command_interpreter(inputs)?;
        }
    }
    Ok(())
}

/// Reject unsupported commands, missing launchers and conflicts before downloading.
pub(super) fn preflight_manifest(
    root: &Path,
    manifest: &LoadedManifest,
    arch: Architecture,
    inputs: Inputs<'_>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    let requests = requested(manifest, arch)?;
    preflight_interpreters(&requests, inputs)?;
    if requests.is_empty() {
        return Ok(());
    }
    #[cfg(not(windows))]
    return Err(invalid(root, "native shims require Windows"));
    #[cfg(windows)]
    {
        let launcher = inputs
            .launcher
            .filter(|path| path.is_absolute())
            .ok_or_else(|| invalid(root, "an absolute native shim launcher path is required"))?;
        let bytes = owned::bytes(launcher, LAUNCHER_LIMIT)?;
        if !bytes.starts_with(b"MZ") {
            return Err(invalid(
                launcher,
                "shim launcher is not a Windows executable",
            ));
        }
        directory(root)?;
        preflight_install(
            root,
            &requests
                .into_iter()
                .map(|request| request.name)
                .collect::<Vec<_>>(),
            providers,
        )
    }
}

/// Verify old command ownership and allow only that package's aliases to be replaced.
pub(super) fn preflight_update(
    root: &Path,
    manifest: &LoadedManifest,
    arch: Architecture,
    inputs: Inputs<'_>,
    old: &super::InstalledRecord,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    let requests = requested(manifest, arch)?;
    preflight_interpreters(&requests, inputs)?;
    if !requests.is_empty() {
        let launcher = inputs
            .launcher
            .filter(|p| p.is_absolute())
            .ok_or_else(|| invalid(root, "an absolute native shim launcher path is required"))?;
        if !owned::bytes(launcher, LAUNCHER_LIMIT)?.starts_with(b"MZ") {
            return Err(invalid(
                launcher,
                "shim launcher is not a Windows executable",
            ));
        }
    }
    let active = active_aliases(root, &old.shims, old.shim_launcher_sha256.as_deref())?;
    for request in requests {
        if let Some(previous) = old.shims.iter().find(|shim| shim.name == request.name)
            && active.contains(&request.name)
        {
            for extension in ["cmd", "ps1"] {
                if !previous.wrappers.contains_key(extension)
                    && metadata(&root.join(format!("{}.{extension}", request.name)))?.is_some()
                {
                    return Err(invalid(
                        root,
                        "foreign script command conflicts with update",
                    ));
                }
            }
        } else if !old.shims.iter().any(|shim| shim.name == request.name) {
            preflight_install(root, std::slice::from_ref(&request.name), providers)?;
        }
    }
    verify_provider_removal(
        root,
        &old.shims,
        old.shim_launcher_sha256.as_deref(),
        providers,
        None,
    )?;
    Ok(())
}

pub(super) fn active_aliases(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
) -> Result<BTreeSet<String>, StateError> {
    let mut active = BTreeSet::new();
    for record in records {
        if published_matches(root, record, launcher_hash)? {
            active.insert(record.name.clone());
        }
    }
    Ok(active)
}

/// Replace active package aliases while leaving other selected providers untouched.
pub(super) fn select_provider(
    root: &Path,
    generation: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    for record in records {
        if partial_published_matches(root, record, launcher_hash)? {
            publish(
                root,
                generation,
                std::slice::from_ref(record),
                launcher_hash,
            )?;
            continue;
        }
        let mut owners = Vec::new();
        for package in providers {
            if let Some(shim) = package
                .record
                .shims
                .iter()
                .find(|shim| shim.name == record.name)
                && partial_published_matches(
                    root,
                    shim,
                    package.record.shim_launcher_sha256.as_deref(),
                )?
            {
                owners.push((package, shim));
            }
        }
        if owners.len() > 1 {
            return Err(invalid(
                &root.join(format!("{}.shim", record.name)),
                "multiple installed packages own the command",
            ));
        }
        if let Some((package, owner)) = owners.first() {
            remove(
                root,
                std::slice::from_ref(owner),
                package.record.shim_launcher_sha256.as_deref(),
            )?;
        }
        publish(
            root,
            generation,
            std::slice::from_ref(record),
            launcher_hash,
        )?;
    }
    Ok(())
}

/// Repair a package's selected aliases without taking over another active provider.
pub(super) fn reset_selected(
    root: &Path,
    generation: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    let selected = reset_records(root, records, launcher_hash, providers)?;
    publish(root, generation, &selected, launcher_hash)
}

/// Validate repairable aliases and choose only the currently active package's commands.
pub(super) fn preflight_reset(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<(), StateError> {
    reset_records(root, records, launcher_hash, providers).map(|_| ())
}

fn reset_records(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
    providers: &[super::InstalledPackage],
) -> Result<Vec<InstalledShim>, StateError> {
    let mut selected = Vec::new();
    for record in records {
        let already_selected = published_matches(root, record, launcher_hash)?;
        let mut active_providers = 0;
        for package in providers {
            if let Some(shim) = package
                .record
                .shims
                .iter()
                .find(|shim| shim.name == record.name)
                && published_matches(root, shim, package.record.shim_launcher_sha256.as_deref())?
            {
                active_providers += 1;
            }
        }
        if active_providers > 1 || (already_selected && active_providers != 0) {
            return Err(invalid(
                &root.join(format!("{}.shim", record.name)),
                "multiple installed packages own the command",
            ));
        }
        if already_selected {
            selected.push(record.clone());
            continue;
        }
        if active_providers == 1 {
            continue;
        }
        if occupied(root, record)? && !partial_published_matches(root, record, launcher_hash)? {
            return Err(invalid(
                &root.join(format!("{}.shim", record.name)),
                "command is already owned or a foreign file exists",
            ));
        }
        selected.push(record.clone());
    }
    Ok(selected)
}

/// Check all command pairs without changing them, including partial-pair ownership rules.
#[cfg(test)]
pub(super) fn verify_owned(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
) -> Result<(), StateError> {
    directory(root)?;
    for record in records {
        let config = root.join(format!("{}.shim", record.name));
        let executable = root.join(format!("{}.exe", record.name));
        let config_exists = matches(&config, &record.config_sha256, SHIM_CONFIG_LIMIT)?;
        let (_, hash) = record
            .launcher(launcher_hash)
            .ok_or_else(|| invalid(root, "shim launcher fingerprint is missing"))?;
        let exe_exists = matches(&executable, hash, LAUNCHER_LIMIT)?;
        for (extension, hash) in &record.wrappers {
            if !matches(
                &root.join(format!("{}.{extension}", record.name)),
                hash,
                SHIM_CONFIG_LIMIT,
            )? {
                return Err(invalid(
                    root,
                    "installed script command ownership is missing",
                ));
            }
        }
        if !exe_exists || !config_exists {
            return Err(invalid(
                &executable,
                "installed command ownership is missing",
            ));
        }
    }
    Ok(())
}

/// Validate recorded names and fingerprints before deriving global shim paths.
pub(super) fn validate(records: &[InstalledShim]) -> bool {
    let mut names = HashSet::new();
    records.len() <= MAX_BIN_ENTRIES
        && records.iter().all(|record| {
            crate::package::valid_component(&record.name)
                && record.name == record.name.to_ascii_lowercase()
                && names.insert(&record.name)
                && record.config_sha256.len() == 64
                && record
                    .config_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
                && record.gui_launcher_sha256.as_ref().is_none_or(|hash| {
                    record.wrappers.is_empty()
                        && hash.len() == 64
                        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                && (if record.external {
                    record.target.is_absolute()
                } else {
                    !record.target.has_root()
                        && record
                            .target
                            .components()
                            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
                })
                && (record.wrappers.is_empty()
                    || (record.wrappers.len() == 2
                        && ["cmd", "ps1"]
                            .iter()
                            .all(|extension| record.wrappers.contains_key(*extension))))
                && record.wrappers.values().all(|hash| {
                    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        })
}

/// Treat absence as recoverable and reject files whose ownership bytes changed.
fn matches(path: &Path, digest: &str, limit: u64) -> Result<bool, StateError> {
    if metadata(path)?.is_none() {
        return Ok(false);
    }
    if owned::digest(&owned::bytes(path, limit)?) != digest {
        return Err(invalid(path, "shim ownership fingerprint mismatch"));
    }
    Ok(true)
}

/// Publish each sidecar before its executable and resume partially published pairs.
pub(super) fn publish(
    root: &Path,
    generation: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
) -> Result<(), StateError> {
    directory(root)?;
    for record in records {
        let (_, launcher_hash) = record
            .launcher(launcher_hash)
            .ok_or_else(|| invalid(generation, "shim launcher fingerprint is missing"))?;
        for (extension, expected, limit) in [
            ("exe", Some(launcher_hash), LAUNCHER_LIMIT),
            (
                "shim",
                Some(record.config_sha256.as_str()),
                SHIM_CONFIG_LIMIT,
            ),
            (
                "cmd",
                record.wrappers.get("cmd").map(String::as_str),
                SHIM_CONFIG_LIMIT,
            ),
            (
                "ps1",
                record.wrappers.get("ps1").map(String::as_str),
                SHIM_CONFIG_LIMIT,
            ),
        ] {
            let path = root.join(format!("{}.{extension}", record.name));
            let exists = metadata(&path)?.is_some();
            let matches_expected = match expected {
                Some(hash) => matches(&path, hash, limit)?,
                None => false,
            };
            if exists && !matches_expected {
                return Err(invalid(&path, "unowned command exists"));
            }
        }
    }
    for record in records {
        let config = root.join(format!("{}.shim", record.name));
        let executable = root.join(format!("{}.exe", record.name));
        let config_exists = matches(&config, &record.config_sha256, SHIM_CONFIG_LIMIT)?;
        if !config_exists {
            if metadata(&executable)?.is_some() {
                return Err(invalid(&executable, "unowned command exists"));
            }
            let staged = generation
                .join(SHIMS_DIR)
                .join(format!("{}.shim", record.name));
            if !matches(&staged, &record.config_sha256, SHIM_CONFIG_LIMIT)? {
                return Err(invalid(&staged, "prepared shim config is missing"));
            }
            fs::hard_link(&staged, &config)
                .map_err(|source| error("publish shim config", &config, source))?;
        }
        let (launcher_file, hash) = record
            .launcher(launcher_hash)
            .ok_or_else(|| invalid(generation, "shim launcher fingerprint is missing"))?;
        if !matches(&executable, hash, LAUNCHER_LIMIT)? {
            let staged = generation.join(SHIMS_DIR).join(launcher_file);
            if !matches(&staged, hash, LAUNCHER_LIMIT)? {
                return Err(invalid(&staged, "prepared shim launcher is missing"));
            }
            fs::hard_link(staged, &executable)
                .map_err(|source| error("publish native shim", &executable, source))?;
        }
        for (extension, hash) in &record.wrappers {
            let destination = root.join(format!("{}.{extension}", record.name));
            if !matches(&destination, hash, SHIM_CONFIG_LIMIT)? {
                let staged = generation
                    .join(SHIMS_DIR)
                    .join(format!("{}.{extension}", record.name));
                if !matches(&staged, hash, SHIM_CONFIG_LIMIT)? {
                    return Err(invalid(&staged, "prepared script command is missing"));
                }
                fs::hard_link(&staged, &destination)
                    .map_err(|source| error("publish script command", &destination, source))?;
            }
        }
    }
    Ok(())
}

/// Make nonconflicting commands available during install hooks without taking over providers early.
pub(super) fn publish_unoccupied(
    root: &Path,
    generation: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
) -> Result<(), StateError> {
    for record in records {
        if !occupied(root, record)? {
            publish(
                root,
                generation,
                std::slice::from_ref(record),
                launcher_hash,
            )?;
        }
    }
    Ok(())
}

/// Check every command's ownership before removing executables and their sidecars.
pub(super) fn remove(
    root: &Path,
    records: &[InstalledShim],
    launcher_hash: Option<&str>,
) -> Result<(), StateError> {
    directory(root)?;
    for record in records {
        let config = root.join(format!("{}.shim", record.name));
        let executable = root.join(format!("{}.exe", record.name));
        let config_exists = matches(&config, &record.config_sha256, SHIM_CONFIG_LIMIT)?;
        let (_, hash) = record
            .launcher(launcher_hash)
            .ok_or_else(|| invalid(root, "shim launcher fingerprint is missing"))?;
        let executable_exists = matches(&executable, hash, LAUNCHER_LIMIT)?;
        for (extension, hash) in &record.wrappers {
            let wrapper = root.join(format!("{}.{extension}", record.name));
            if matches(&wrapper, hash, SHIM_CONFIG_LIMIT)? && !config_exists {
                return Err(invalid(
                    &wrapper,
                    "script command ownership metadata is missing",
                ));
            }
        }
        if executable_exists && !config_exists {
            return Err(invalid(
                &executable,
                "command ownership metadata is missing",
            ));
        }
    }
    for record in records {
        let config = root.join(format!("{}.shim", record.name));
        let executable = root.join(format!("{}.exe", record.name));
        for extension in record.wrappers.keys() {
            let wrapper = root.join(format!("{}.{extension}", record.name));
            if metadata(&wrapper)?.is_some() {
                fs::remove_file(&wrapper)
                    .map_err(|source| error("remove owned script command", &wrapper, source))?;
            }
        }
        if metadata(&executable)?.is_some() {
            fs::remove_file(&executable)
                .map_err(|source| error("remove owned shim", &executable, source))?;
        }
        if metadata(&config)?.is_some() {
            fs::remove_file(&config)
                .map_err(|source| error("remove owned shim config", &config, source))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Build only source data so command preflight cannot run processes or transfers.
    fn manifest(bin: serde_json::Value) -> LoadedManifest {
        LoadedManifest::from_slice(
            "tool",
            &serde_json::to_vec(&json!({
                "version":"opaque", "bin":bin
            }))
            .unwrap(),
        )
        .unwrap()
    }

    /// Keep scalar, list and tuple entries aligned with Scoop's alias and fallback rules.
    #[test]
    fn bin_forms_and_architecture_replacement_keep_command_order() {
        for bin in [json!("Tool.EXE"), json!(["Tool.EXE"])] {
            let requests = requested(&manifest(bin), Architecture::X64).unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].name, "tool");
        }
        let loaded = LoadedManifest::from_slice("tool", &serde_json::to_vec(&json!({
            "version":"opaque", "bin":["root.exe"],
            "architecture": {"64bit":{"bin":[["nested\\Tool.exe", "My-Alias", "--fixed \"two words\""], "next.com"]}, "arm64":{"url":"https://example.test/arm.zip"}}
        })).unwrap()).unwrap();
        let requests = requested(&loaded, Architecture::X64).unwrap();
        assert_eq!(
            requests
                .iter()
                .map(|request| request.name.as_str())
                .collect::<Vec<_>>(),
            ["my-alias", "next"]
        );
        assert_eq!(requests[0].target, Path::new("nested/Tool.exe"));
        assert_eq!(
            requests[0].arguments.as_deref(),
            Some("--fixed \"two words\"")
        );
        assert_eq!(
            requested(&loaded, Architecture::Arm64).unwrap()[0].name,
            "root"
        );
    }

    /// Reject unsafe and unsupported commands before any artifact work begins.
    #[test]
    fn unsafe_paths_conflicting_names_and_unsupported_arguments_fail_preflight() {
        for bin in [
            json!("../outside.exe"),
            json!("/outside.exe"),
            json!([["tool.exe", "NUL"]]),
            json!([["tool.exe", "same"], ["next.exe", "SAME"]]),
            json!([["tool.exe", "alias", "nul\0argument"]]),
            json!([["tool.exe", "alias", "x".repeat(8193)]]),
            json!(
                (0..=MAX_BIN_ENTRIES)
                    .map(|index| format!("tool{index}.exe"))
                    .collect::<Vec<_>>()
            ),
        ] {
            assert!(
                requested(&manifest(bin.clone()), Architecture::X64).is_err(),
                "{bin}"
            );
        }
    }

    /// Build source data for environment command discovery without running hooks.
    #[cfg(windows)]
    fn environment_manifest(env: serde_json::Value) -> LoadedManifest {
        LoadedManifest::from_slice(
            "tool",
            &serde_json::to_vec(&json!({
                "version":"opaque", "env_add_path":env
            }))
            .unwrap(),
        )
        .unwrap()
    }

    /// Discover only top-level supported command files with deterministic extension precedence.
    #[cfg(windows)]
    #[test]
    fn environment_directories_provide_supported_top_level_commands() {
        let payload = tempfile::tempdir().unwrap();
        for file in [
            "node.exe",
            "npm",
            "npm.cmd",
            "npm.ps1",
            "nodevars.bat",
            "install_tools.bat",
            "README.md",
            "foo.exe",
            "foo.com",
            "bad name.exe",
        ] {
            fs::write(payload.path().join(file), b"inert").unwrap();
        }
        fs::create_dir(payload.path().join("nested")).unwrap();
        fs::write(payload.path().join("nested/node.exe"), b"inert").unwrap();
        fs::create_dir(payload.path().join("folder.exe")).unwrap();

        let requests = environment_requests(
            payload.path(),
            &environment_manifest(json!(".")),
            Architecture::X64,
            true,
            true,
        )
        .unwrap();
        let commands = requests
            .iter()
            .map(|request| (request.name.as_str(), request.target.to_string_lossy()))
            .collect::<Vec<_>>();
        assert_eq!(
            commands,
            [
                ("foo", "foo.com".into()),
                ("node", "node.exe".into()),
                ("install_tools", "install_tools.bat".into()),
                ("nodevars", "nodevars.bat".into()),
                ("npm", "npm.cmd".into()),
            ]
        );
        assert!(requests.iter().all(|request| request.arguments.is_none()));
    }

    /// Explicit bin aliases win and later environment directories keep the first command.
    #[cfg(windows)]
    #[test]
    fn environment_commands_respect_bin_and_directory_precedence() {
        let payload = tempfile::tempdir().unwrap();
        fs::create_dir(payload.path().join("first")).unwrap();
        fs::create_dir(payload.path().join("second")).unwrap();
        for file in [
            "bin/tool.exe",
            "first/shared.cmd",
            "second/shared.exe",
            "second/other.exe",
        ] {
            let path = payload.path().join(file);
            if let Some(parent) = path.parent()
                && !parent.exists()
            {
                fs::create_dir(parent).unwrap();
            }
            fs::write(path, b"inert").unwrap();
        }

        let manifest = LoadedManifest::from_slice(
            "tool",
            &serde_json::to_vec(&json!({
                "version":"opaque",
                "bin":[["bin/tool.exe", "tool"]],
                "env_add_path":["first", "second"]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut requests = requested(&manifest, Architecture::X64).unwrap();
        let environment = vec![(
            std::ffi::OsString::from("COMSPEC"),
            std::env::var_os("COMSPEC").unwrap(),
        )];
        include_environment_requests(
            &mut requests,
            payload.path(),
            &manifest,
            Architecture::X64,
            Inputs {
                environment: &environment,
                ..Inputs::default()
            },
        )
        .unwrap();
        let commands = requests
            .iter()
            .map(|request| (request.name.as_str(), request.target.to_string_lossy()))
            .collect::<Vec<_>>();
        assert_eq!(
            commands,
            [
                ("tool", "bin/tool.exe".into()),
                ("shared", "first\\shared.cmd".into()),
                ("other", "second\\other.exe".into()),
            ]
        );
    }

    /// Architecture-specific environment entries replace the root list for discovery.
    #[cfg(windows)]
    #[test]
    fn environment_discovery_uses_architecture_entries() {
        let payload = tempfile::tempdir().unwrap();
        fs::create_dir(payload.path().join("root")).unwrap();
        fs::create_dir(payload.path().join("x64")).unwrap();
        fs::write(payload.path().join("root/root.exe"), b"inert").unwrap();
        fs::write(payload.path().join("x64/tool.exe"), b"inert").unwrap();
        let manifest = LoadedManifest::from_slice(
            "tool",
            &serde_json::to_vec(&json!({
                "version":"opaque",
                "env_add_path":"root",
                "architecture":{"64bit":{"env_add_path":"x64"}, "32bit":{"env_add_path":"root"}}
            }))
            .unwrap(),
        )
        .unwrap();

        let names = |architecture| {
            environment_requests(payload.path(), &manifest, architecture, true, true)
                .unwrap()
                .into_iter()
                .map(|request| request.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Architecture::X64), ["tool"]);
        assert_eq!(names(Architecture::X86), ["root"]);
    }

    /// Missing directories stay PATH-only and absolute entries never adopt external files.
    #[cfg(windows)]
    #[test]
    fn environment_discovery_skips_missing_and_absolute_directories() {
        let payload = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("external.exe"), b"inert").unwrap();
        let absolute = outside.path().to_string_lossy().into_owned();
        for env in [json!("missing"), json!([".", absolute])] {
            let requests = environment_requests(
                payload.path(),
                &environment_manifest(env),
                Architecture::X64,
                true,
                true,
            )
            .unwrap();
            assert!(requests.is_empty());
        }
    }

    /// Implicit script commands are omitted when their interpreter was not supplied.
    #[cfg(windows)]
    #[test]
    fn environment_commands_without_interpreters_do_not_require_shim_capabilities() {
        let payload = tempfile::tempdir().unwrap();
        fs::create_dir(payload.path().join("first")).unwrap();
        fs::create_dir(payload.path().join("second")).unwrap();
        for file in ["first/tool.cmd", "first/script.ps1", "second/tool.exe"] {
            fs::write(payload.path().join(file), b"inert").unwrap();
        }
        let manifest = environment_manifest(json!(["first", "second"]));
        let mut requests = Vec::new();
        include_environment_requests(
            &mut requests,
            payload.path(),
            &manifest,
            Architecture::X64,
            Inputs::default(),
        )
        .unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].name, "tool");
        assert_eq!(requests[0].target, PathBuf::from("second/tool.exe"));
    }

    /// Bound total directory entries across all PATH directories, not just each directory.
    #[cfg(windows)]
    #[test]
    fn environment_discovery_bounds_entries_across_directories() {
        let payload = tempfile::tempdir().unwrap();
        for directory in ["first", "second"] {
            let path = payload.path().join(directory);
            fs::create_dir(&path).unwrap();
            for index in 0..2100 {
                fs::write(path.join(format!("data-{index}.txt")), b"data").unwrap();
            }
        }
        assert!(
            environment_requests(
                payload.path(),
                &environment_manifest(json!(["first", "second"])),
                Architecture::X64,
                true,
                true
            )
            .is_err()
        );
    }

    /// Reject redirected environment directories instead of following them.
    #[cfg(windows)]
    #[test]
    fn environment_discovery_rejects_reparse_directories() {
        let payload = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("external.exe"), b"inert").unwrap();
        junction::create(outside.path(), payload.path().join("linked")).unwrap();
        assert!(
            environment_requests(
                payload.path(),
                &environment_manifest(json!("linked")),
                Architecture::X64,
                true,
                true
            )
            .is_err()
        );
        junction::delete(payload.path().join("linked")).unwrap();
        fs::remove_dir(payload.path().join("linked")).unwrap();
    }

    /// Require actual owned files for every target instead of following redirected paths.
    #[cfg(windows)]
    #[test]
    fn target_validation_rejects_missing_directories_and_junctions() {
        let payload = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        assert!(target_file(payload.path(), Path::new("missing.exe")).is_err());
        fs::create_dir(payload.path().join("directory.exe")).unwrap();
        assert!(target_file(payload.path(), Path::new("directory.exe")).is_err());
        fs::write(outside.path().join("tool.exe"), b"foreign").unwrap();
        let link = payload.path().join("link");
        junction::create(outside.path(), &link).unwrap();
        assert!(target_file(payload.path(), Path::new("link/tool.exe")).is_err());
        junction::delete(&link).unwrap();
        fs::remove_dir(link).unwrap();
        assert_eq!(
            fs::read(outside.path().join("tool.exe")).unwrap(),
            b"foreign"
        );
    }
}
