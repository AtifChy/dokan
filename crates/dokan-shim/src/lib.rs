//! Shared sidecar format for the installer and Windows launcher.
#![cfg_attr(not(windows), no_std)]

pub use format::{Config, SHIM_CONFIG_LIMIT, parse_config};

mod format;

pub const LAUNCHER_FILE: &str = "dokan-shim.exe";

/// Encode the target and fixed arguments without losing native Windows path units.
#[cfg(windows)]
pub fn encode_config(
    target: &std::path::Path,
    prefix: Option<&str>,
    suffix: Option<&str>,
) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;

    if target.as_os_str().is_empty() {
        return None;
    }
    let mut output = Vec::new();
    for unit in format::HEADER {
        output.extend(unit.to_le_bytes());
    }
    push_field(&mut output, target.as_os_str().encode_wide())?;
    push_field(&mut output, prefix.unwrap_or_default().encode_utf16())?;
    push_field(&mut output, suffix.unwrap_or_default().encode_utf16())?;
    Some(output)
}

/// Append a field and its terminator without allocating past the sidecar limit.
#[cfg(windows)]
fn push_field(output: &mut Vec<u8>, units: impl Iterator<Item = u16>) -> Option<()> {
    for unit in units {
        if unit == 0 || output.len() as u64 + 2 > SHIM_CONFIG_LIMIT {
            return None;
        }
        output.extend(unit.to_le_bytes());
    }
    if output.len() as u64 + 2 > SHIM_CONFIG_LIMIT {
        return None;
    }
    output.extend([0, 0]);
    Some(())
}

#[cfg(all(windows, test))]
mod tests {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::Path};

    use super::*;

    #[test]
    fn codec_preserves_native_path_units_and_argument_text() {
        let mut path: Vec<_> = "C:\\日本語".encode_utf16().collect();
        path.push(0xd800);
        path.extend(".exe".encode_utf16());
        let bytes = encode_config(
            Path::new(&OsString::from_wide(&path)),
            Some("\"x\""),
            Some("y"),
        )
        .unwrap();
        let (pairs, remainder) = bytes.as_chunks::<2>();
        assert!(remainder.is_empty());
        let units: Vec<_> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        let config = parse_config(&units).unwrap();
        assert_eq!(config.target, path);
        assert_eq!(String::from_utf16(config.prefix).unwrap(), "\"x\"");
        assert_eq!(String::from_utf16(config.suffix).unwrap(), "y");
    }

    #[test]
    fn codec_rejects_nuls_and_enforces_the_sidecar_limit() {
        let path = Path::new("C:\\a.exe");
        let capacity = SHIM_CONFIG_LIMIT as usize / 2 - format::HEADER.len() - 3 - 8;
        let at_limit = "a".repeat(capacity);
        assert_eq!(
            encode_config(path, Some(&at_limit), None).unwrap().len() as u64,
            SHIM_CONFIG_LIMIT
        );
        assert!(encode_config(path, Some(&(at_limit + "a")), None).is_none());
        assert!(encode_config(path, Some("a\0b"), None).is_none());
        assert!(encode_config(Path::new(""), None, None).is_none());
    }
}
