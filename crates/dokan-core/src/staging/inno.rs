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
        components(name, false, limits)?;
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
            .replace('\\', "/");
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
