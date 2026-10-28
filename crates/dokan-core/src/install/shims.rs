use std::{
    collections::HashSet,
    fs,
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
const LAUNCHER_LIMIT: u64 = 8 * 1024 * 1024;

pub use dokan_shim::{LAUNCHER_FILE as SHIM_LAUNCHER_FILE, SHIM_CONFIG_LIMIT, ShimConfig};

const MAX_BIN_ENTRIES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledShim {
    pub name: String,
    pub target: PathBuf,
    pub arguments: Option<String>,
    pub config_sha256: String,
}

#[derive(Debug)]
pub(super) struct RequestedShim {
    name: String,
    target: PathBuf,
    arguments: Option<String>,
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
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
            || entry
                .path
                .contains([':', '\0', '"', '<', '>', '|', '*', '?'])
        {
            return Err(invalid(
                &target,
                "bin target must be a relative path inside the payload",
            ));
        }
        if !target
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com"))
        {
            return Err(invalid(
                &target,
                "only native EXE and COM bin targets are supported",
            ));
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
        if entry
            .arguments
            .as_ref()
            .is_some_and(|args| args.contains("$persist_dir"))
        {
            return Err(invalid(
                &target,
                "bin persistence substitutions are not implemented",
            ));
        }
        if entry
            .arguments
            .as_ref()
            .is_some_and(|args| args.contains('\0') || args.encode_utf16().count() > 8192)
        {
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

/// Stage one shared launcher and immutable sidecars before recording install intent.
pub(super) fn prepare(
    directory: &Path,
    payload: &Path,
    current: &Path,
    original: &Path,
    manifest: &LoadedManifest,
    record: &super::InstalledRecord,
    launcher: Option<&Path>,
) -> Result<(Vec<InstalledShim>, Option<String>), StateError> {
    let requests = requested(manifest, record.architecture)?;
    if requests.is_empty() {
        return Ok((Vec::new(), None));
    }
    #[cfg(not(windows))]
    return Err(invalid(directory, "native shims require Windows"));
    #[cfg(windows)]
    {
        let launcher = launcher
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
        let mut records = Vec::new();
        for request in requests {
            target_file(payload, &request.target)?;
            let arguments = request.arguments.map(|args| {
                args.replace("$original_dir", &original.to_string_lossy())
                    .replace("$dir", &current.to_string_lossy())
            });
            let config = ShimConfig {
                schema_version: 1,
                package: record.name.clone(),
                generation: record.generation.clone(),
                target: current.join(&request.target),
                arguments: arguments.clone(),
            };
            let config_bytes = serde_json::to_vec(&config).map_err(|source| StateError::Json {
                path: stage.clone(),
                source,
            })?;
            if config_bytes.len() as u64 > SHIM_CONFIG_LIMIT {
                return Err(invalid(&stage, "shim config exceeds 64 KiB"));
            }
            owned::write_new(&stage.join(format!("{}.shim", request.name)), &config_bytes)?;
            records.push(InstalledShim {
                name: request.name,
                target: request.target,
                arguments,
                config_sha256: owned::digest(&config_bytes),
            });
        }
        Ok((records, Some(hash)))
    }
}

/// Reject conflicts for both files of a command before publishing journal intent.
fn available(root: &Path, name: &str) -> Result<(), StateError> {
    for extension in ["exe", "shim"] {
        let path = root.join(format!("{name}.{extension}"));
        if metadata(&path)?.is_some() {
            return Err(invalid(
                &path,
                "command is already owned or a foreign file exists",
            ));
        }
    }
    Ok(())
}

/// Recheck command conflicts under the activation lock.
pub(super) fn preflight(root: &Path, records: &[InstalledShim]) -> Result<(), StateError> {
    directory(root)?;
    for record in records {
        available(root, &record.name)?;
    }
    Ok(())
}

/// Reject unsupported commands, missing launchers and conflicts before downloading.
pub(super) fn preflight_manifest(
    root: &Path,
    manifest: &LoadedManifest,
    arch: Architecture,
    launcher: Option<&Path>,
) -> Result<(), StateError> {
    let requests = requested(manifest, arch)?;
    if requests.is_empty() {
        return Ok(());
    }
    #[cfg(not(windows))]
    return Err(invalid(root, "native shims require Windows"));
    #[cfg(windows)]
    {
        let launcher = launcher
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
        for request in requests {
            available(root, &request.name)?;
        }
        Ok(())
    }
}

/// Verify old command ownership and allow only that package's aliases to be replaced.
pub(super) fn preflight_update(
    root: &Path,
    manifest: &LoadedManifest,
    arch: Architecture,
    launcher: Option<&Path>,
    old: &super::InstalledRecord,
) -> Result<(), StateError> {
    verify_owned(root, &old.shims, old.shim_launcher_sha256.as_deref())?;
    let requests = requested(manifest, arch)?;
    if !requests.is_empty() {
        let launcher = launcher
            .filter(|p| p.is_absolute())
            .ok_or_else(|| invalid(root, "an absolute native shim launcher path is required"))?;
        if !owned::bytes(launcher, LAUNCHER_LIMIT)?.starts_with(b"MZ") {
            return Err(invalid(
                launcher,
                "shim launcher is not a Windows executable",
            ));
        }
    }
    for request in requests {
        if !old.shims.iter().any(|s| s.name == request.name) {
            available(root, &request.name)?;
        }
    }
    Ok(())
}

/// Check all command pairs without changing them, including partial-pair ownership rules.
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
        let hash =
            launcher_hash.ok_or_else(|| invalid(root, "shim launcher fingerprint is missing"))?;
        let exe_exists = matches(&executable, hash, LAUNCHER_LIMIT)?;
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
                && !record.target.is_absolute()
                && record
                    .target
                    .components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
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
        let hash = launcher_hash
            .ok_or_else(|| invalid(generation, "shim launcher fingerprint is missing"))?;
        if !matches(&executable, hash, LAUNCHER_LIMIT)? {
            let staged = generation.join(SHIMS_DIR).join(LAUNCHER_FILE);
            if !matches(&staged, hash, LAUNCHER_LIMIT)? {
                return Err(invalid(&staged, "prepared shim launcher is missing"));
            }
            fs::hard_link(staged, &executable)
                .map_err(|source| error("publish native shim", &executable, source))?;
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
        let hash =
            launcher_hash.ok_or_else(|| invalid(root, "shim launcher fingerprint is missing"))?;
        let executable_exists = matches(&executable, hash, LAUNCHER_LIMIT)?;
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
            json!("C:\\outside.exe"),
            json!("/outside.exe"),
            json!("tool.ps1"),
            json!("tool.cmd"),
            json!([["tool.exe", "NUL"]]),
            json!([["tool.exe", "same"], ["next.exe", "SAME"]]),
            json!([["tool.exe", "alias", "$persist_dir/file"]]),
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
