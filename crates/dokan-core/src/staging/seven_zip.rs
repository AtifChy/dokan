//! Upstream 7z decoding into an owned spool before common path admission and publication.
use super::*;

/// Reject special entries and spool every solid-stream member through its checksum boundary.
pub(super) fn prepare(
    file: File,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    check_cancel(cancel)?;
    let mut archive = sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty())
        .map_err(StagingError::SevenZip)?;
    archive.set_thread_count(1);
    budget.entries = budget
        .entries
        .checked_add(archive.archive().files.len())
        .filter(|count| *count <= limits.max_entries)
        .ok_or(StagingError::Limit {
            resource: "archive entries",
        })?;
    for entry in &archive.archive().files {
        check_cancel(cancel)?;
        let kind = (entry.windows_attributes >> 16) & 0o170000;
        if entry.is_anti_item
            || entry.windows_attributes & 0x400 != 0
            || !matches!(kind, 0 | 0o040000 | 0o100000)
            || (entry.is_directory && entry.size != 0)
        {
            return Err(StagingError::UnsupportedArchive {
                filename: "7z link, anti-item or special entry".to_owned(),
            });
        }
        components(&entry.name, entry.is_directory, limits)?;
        if entry.size > limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "expanded file bytes",
            });
        }
    }
    directory(parent)?;
    let mut decoded = native::Decoded {
        file: tempfile::tempfile_in(parent).map_err(StagingError::Input)?,
        offsets: Vec::new(),
        entries: Vec::new(),
    };
    let mut failure = None;
    let result = archive.for_each_entries(|entry, input| {
        let result = (|| {
            check_cancel(cancel)?;
            let index = decoded.offsets.len();
            decoded.offsets.push(
                decoded
                    .file
                    .stream_position()
                    .map_err(StagingError::Input)?,
            );
            decoded
                .entries
                .push((index, entry.name.clone(), entry.is_directory, entry.size));
            let mut copied = 0u64;
            let mut buffer = [0; 64 * 1024];
            loop {
                check_cancel(cancel)?;
                let count = input.read(&mut buffer).map_err(StagingError::Input)?;
                if count == 0 {
                    break;
                }
                copied = copied
                    .checked_add(count as u64)
                    .filter(|bytes| *bytes <= entry.size)
                    .ok_or(StagingError::Limit {
                        resource: "7z entry bytes",
                    })?;
                add(
                    &mut budget.decoded,
                    count as u64,
                    limits.max_total_bytes,
                    "decoded stream bytes",
                )?;
                decoded
                    .file
                    .write_all(&buffer[..count])
                    .map_err(StagingError::Input)?;
            }
            if copied != entry.size {
                return Err(StagingError::Input(io::Error::other(
                    "7z entry size mismatch",
                )));
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(true),
            Err(error) => {
                failure = Some(error);
                Err(io::Error::other("dokan stopped 7z decoding").into())
            }
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    result.map_err(StagingError::SevenZip)?;
    check_cancel(cancel)?;
    Ok(decoded)
}
