//! Read embedded Inno payloads without executing setup logic or discovering adjacent slices.
use super::*;

/// Validate every user-file record and finish its checksum while retaining authored constant paths.
pub(super) fn prepare(
    file: File,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    check_cancel(cancel)?;
    let mut archive = ::inno::Inno::new(file).map_err(StagingError::Inno)?;
    if archive.setup_loader().data_offset() == 0 {
        return Err(StagingError::UnsupportedArchive {
            filename: "external Inno slices".to_owned(),
        });
    }
    if archive.file_entries().len() > limits.max_entries {
        return Err(StagingError::Limit {
            resource: "Inno file entries",
        });
    }
    let mut expected = 0;
    for file in archive.file_entries() {
        if file.r#type() != ::inno::entry::file::FileType::UserFile {
            continue;
        }
        check_cancel(cancel)?;
        let name = file.destination().ok_or_else(|| {
            StagingError::Input(io::Error::other("Inno user file has no destination"))
        })?;
        let name = map_code_root(name)?;
        components(&name, false, limits)?;
        let location = archive
            .file_locations()
            .get(file.location() as usize)
            .ok_or_else(|| {
                StagingError::Input(io::Error::other("Inno user file has no embedded location"))
            })?;
        let chunk = location.chunk();
        if chunk.first_slice() != 0
            || chunk.last_slice() != 0
            || chunk.is_encrypted()
            || file.attributes() & 0x400 != 0
        {
            return Err(StagingError::UnsupportedArchive {
                filename: "split, encrypted or redirected Inno member".to_owned(),
            });
        }
        if location.file().size() > limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "Inno member bytes",
            });
        }
        expected += 1;
    }
    let mut sink = cabinet::Sink::new(parent, budget, limits, cancel)?;
    let mut files = archive
        .streaming_files(|entry| entry.file().r#type() == ::inno::entry::file::FileType::UserFile);
    let mut count = 0;
    while let Some(entry) = files.next() {
        let (entry, mut input) = entry.map_err(StagingError::Inno)?;
        let name = entry
            .file()
            .destination()
            .ok_or_else(|| {
                StagingError::Input(io::Error::other("Inno user file has no destination"))
            })?
            .to_owned();
        let name = map_code_root(&name)?.replace('\\', "/");
        sink.push(name, entry.file_location().file().size(), &mut input)?;
        count += 1;
    }
    if count != expected {
        return Err(StagingError::Input(io::Error::other(
            "Inno member was not extracted",
        )));
    }
    check_cancel(cancel)?;
    Ok(sink.finish())
}

/// Map only a leading Inno code constant to a literal Windows-safe root.
fn map_code_root(name: &str) -> Result<String, StagingError> {
    let Some(rest) = name.strip_prefix("{code:") else {
        return Ok(name.to_owned());
    };
    let end = rest.find('}').ok_or_else(|| unsafe_inno_path(name))?;
    let identifier = &rest[..end];
    if identifier.is_empty()
        || !identifier.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
    {
        return Err(unsafe_inno_path(name));
    }
    let suffix = &rest[end + 1..];
    if !suffix.is_empty() && !suffix.starts_with('\\') && !suffix.starts_with('/') {
        return Err(unsafe_inno_path(name));
    }
    Ok(format!("{{code_{identifier}}}{suffix}"))
}

fn unsafe_inno_path(name: &str) -> StagingError {
    StagingError::UnsafePath {
        name: name.to_owned(),
        reason: "invalid Inno code constant root",
    }
}

#[cfg(test)]
mod tests {
    use super::{components, map_code_root};
    use crate::staging::{StagingError, StagingLimits, path::Paths};

    #[test]
    fn maps_only_valid_leading_code_roots() {
        assert_eq!(
            map_code_root(r"{code:GetInstallDir}\Zed.exe").unwrap(),
            r"{code_GetInstallDir}\Zed.exe"
        );
        let mapped = map_code_root(r"{code:GetInstallDir}\Zed.exe").unwrap();
        assert_eq!(
            components(&mapped, false, &StagingLimits::default()).unwrap(),
            ["{code_GetInstallDir}", "Zed.exe"]
        );
        assert!(
            components(
                r"{code:GetInstallDir}\Zed.exe",
                false,
                &StagingLimits::default()
            )
            .is_err()
        );
        let traversal = map_code_root(r"{code:GetInstallDir}\..\escape").unwrap();
        assert!(components(&traversal, false, &StagingLimits::default()).is_err());
        assert!(map_code_root(r"folder\{code:GetInstallDir}\Zed.exe").is_ok());
        for path in [
            "{code:}",
            "{code:GetInstallDir",
            "{code:Bad-Name}\\file",
            "{code:GetInstallDir}suffix",
            "{code:GetInstallDir}:stream",
        ] {
            assert!(map_code_root(path).is_err(), "{path}");
        }
    }

    #[test]
    fn mapped_and_raw_case_aliases_fail_shared_path_admission() {
        let limits = StagingLimits::default();
        let mapped = components(
            &map_code_root(r"{code:GetInstallDir}\Zed.exe").unwrap(),
            false,
            &limits,
        )
        .unwrap();
        let raw = components(r"{CODE_GetInstallDir}\Zed.exe", false, &limits).unwrap();
        let mut paths = Paths::default();
        assert!(!paths.insert(&mapped, false, &limits).unwrap());
        assert!(matches!(
            paths.insert(&raw, false, &limits),
            Err(StagingError::Collision { .. })
        ));
    }
}
