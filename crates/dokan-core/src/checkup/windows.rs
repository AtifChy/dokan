//! Read-only Windows environment probes for `checkup`.

use std::{
    io::ErrorKind,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use windows::{Win32::Storage::FileSystem::GetVolumeInformationW, core::PCWSTR};
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ},
};

use super::{DefenderStatus, SystemProbes};

const LONG_PATHS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\FileSystem";
const LONG_PATHS_VALUE: &str = "LongPathsEnabled";
const DEFENDER_EXCLUSIONS_KEY: &str = r"SOFTWARE\Microsoft\Windows Defender\Exclusions\Paths";

/// Collect read-only Windows filesystem, Long Paths, and Defender exclusion probes.
pub(super) fn collect_system_probes(user_root: &Path, global_root: Option<&Path>) -> SystemProbes {
    SystemProbes {
        user_volume_fs: Some(probe_filesystem(user_root)),
        global_volume_fs: global_root.filter(|p| p.exists()).map(probe_filesystem),
        long_paths_enabled: Some(probe_long_paths()),
        defender_exclusion: probe_defender_exclusion(user_root),
    }
}

/// Resolve the nearest existing ancestor's volume root and read its filesystem name.
fn probe_filesystem(path: &Path) -> Result<String, String> {
    let existing = nearest_existing_ancestor(path).ok_or_else(|| {
        format!(
            "could not find an existing ancestor for '{}'",
            path.display()
        )
    })?;
    let resolved = existing
        .canonicalize()
        .map(|p| dunce::simplified(&p).to_owned())
        .unwrap_or(existing);
    let volume_root = volume_root_for(&resolved).ok_or_else(|| {
        format!(
            "could not determine volume root for '{}'",
            resolved.display()
        )
    })?;
    let wide: Vec<u16> = volume_root
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut fs_name = [0u16; 64];
    // SAFETY: `wide` is NUL-terminated and `fs_name` is a valid writable UTF-16 buffer.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(wide.as_ptr()),
            None,
            None,
            None,
            None,
            Some(&mut fs_name),
        )
    }
    .map_err(|error| {
        format!(
            "GetVolumeInformationW failed for '{}': {error}",
            volume_root.display()
        )
    })?;
    let end = fs_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(fs_name.len());
    Ok(String::from_utf16_lossy(&fs_name[..end]))
}

/// Walk up from `path` until an existing path is found so absent roots still probe their drive.
fn nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut current = Some(path);
    while let Some(candidate) = current {
        if candidate.exists() {
            return Some(candidate.to_owned());
        }
        current = candidate.parent();
    }
    None
}

/// Build a trailing-backslash root path accepted by `GetVolumeInformationW`.
fn volume_root_for(path: &Path) -> Option<PathBuf> {
    let prefix = path.components().find_map(|component| match component {
        Component::Prefix(prefix) => Some(prefix.as_os_str().to_owned()),
        _ => None,
    })?;
    let mut root = PathBuf::from(prefix);
    root.push(r"\");
    Some(root)
}

/// Read HKLM LongPathsEnabled without requesting elevated privileges.
fn probe_long_paths() -> Result<bool, String> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm
        .open_subkey_with_flags(LONG_PATHS_KEY, KEY_READ)
        .map_err(|error| format!("could not read '{LONG_PATHS_KEY}': {error}"))?;
    match key.get_value::<u32, _>(LONG_PATHS_VALUE) {
        Ok(value) => Ok(value == 1),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("could not read '{LONG_PATHS_VALUE}': {error}")),
    }
}

/// Inspect Defender path exclusions via the registry without launching PowerShell.
fn probe_defender_exclusion(user_root: &Path) -> DefenderStatus {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = match hklm.open_subkey_with_flags(DEFENDER_EXCLUSIONS_KEY, KEY_READ) {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return DefenderStatus::AccessDenied;
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return DefenderStatus::Unavailable;
        }
        Err(_) => return DefenderStatus::Unavailable,
    };
    let target = normalize_for_prefix(user_root);
    let excluded = key.enum_values().filter_map(Result::ok).any(|(name, _)| {
        let candidate = normalize_for_prefix(Path::new(&name));
        !candidate.is_empty()
            && (target == candidate
                || target
                    .strip_prefix(&candidate)
                    .is_some_and(|rest| rest.starts_with('\\')))
    });
    if excluded {
        DefenderStatus::Excluded
    } else {
        DefenderStatus::NotExcluded
    }
}

/// Normalize Windows paths for case-insensitive ancestor exclusion matching.
fn normalize_for_prefix(path: &Path) -> String {
    let text = dunce::simplified(path).to_string_lossy().replace('/', "\\");
    text.trim_end_matches('\\').to_ascii_lowercase()
}
