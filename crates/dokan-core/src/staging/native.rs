//! Native decoders spool verified streams into disposable files before layout admission.
use super::{
    format::{Compression, Format},
    *,
};

pub(super) struct Decoded {
    pub file: File,
    pub offsets: Vec<u64>,
    pub entries: Vec<(usize, String, bool, u64)>,
}

/// Select bounded native stream decoders without selecting commands or consulting host state.
fn decoder(
    file: File,
    compression: Compression,
    limits: &StagingLimits,
) -> io::Result<Box<dyn Read>> {
    Ok(match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        Compression::Lzma => Box::new(lzma_rust2::LzmaReader::new_mem_limit(
            file,
            limits.max_decoder_memory_kib,
            None,
        )?),
        Compression::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(
            file,
            true,
            limits.max_decoder_memory_kib,
        )),
        Compression::Zstd => {
            let mut decoder = zstd::stream::read::Decoder::new(file)?;
            let memory = u64::from(limits.max_decoder_memory_kib) * 1024;
            if memory < 1024 {
                return Err(io::Error::other("decoder memory budget is too small"));
            }
            decoder.window_log_max(63 - memory.leading_zeros())?;
            Box::new(decoder)
        }
    })
}

/// Consume through decoder EOF so trailer checks complete even for unselected archive entries.
pub(super) fn spool(
    mut input: Box<dyn Read>,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<File, StagingError> {
    directory(parent)?;
    let mut file = tempfile::tempfile_in(parent).map_err(StagingError::Input)?;
    let maximum = limits
        .max_total_bytes
        .checked_add(limits.max_metadata_bytes)
        .ok_or(StagingError::Limit {
            resource: "decoded stream bytes",
        })?;
    let mut buffer = [0; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let count = input.read(&mut buffer).map_err(StagingError::Input)?;
        if count == 0 {
            break;
        }
        add(
            &mut budget.decoded,
            count as u64,
            maximum,
            "decoded stream bytes",
        )?;
        file.write_all(&buffer[..count])
            .map_err(StagingError::Input)?;
    }
    file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
    Ok(file)
}

/// Bound raw TAR extension records before tar-rs can allocate their long-name/PAX buffers.
fn inspect_tar(
    file: &mut File,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<(), StagingError> {
    let mut archive = tar::Archive::new(&mut *file);
    let mut pending_size = None;
    for entry in archive.entries().map_err(StagingError::Input)?.raw(true) {
        check_cancel(cancel)?;
        let mut entry = entry.map_err(StagingError::Input)?;
        budget.entries = budget
            .entries
            .checked_add(1)
            .filter(|count| *count <= limits.max_entries)
            .ok_or(StagingError::Limit {
                resource: "archive entries",
            })?;
        add(
            &mut budget.metadata,
            512,
            limits.max_metadata_bytes,
            "archive metadata bytes",
        )?;
        let kind = entry.header().entry_type();
        let size = entry.size();
        if kind.is_gnu_longname() || kind.is_pax_local_extensions() {
            add(
                &mut budget.metadata,
                size,
                limits.max_metadata_bytes,
                "archive extension bytes",
            )?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(StagingError::Input)?;
            if kind.is_pax_local_extensions() {
                for extension in tar::PaxExtensions::new(&bytes) {
                    let extension = extension.map_err(StagingError::Input)?;
                    let key = extension
                        .key()
                        .map_err(|error| StagingError::Input(io::Error::other(error)))?;
                    if key.starts_with("GNU.sparse") || key == "linkpath" {
                        return Err(StagingError::UnsupportedArchive {
                            filename: "TAR sparse/link extension".to_owned(),
                        });
                    }
                    if key == "size" {
                        pending_size = Some(
                            extension
                                .value()
                                .map_err(|error| StagingError::Input(io::Error::other(error)))?
                                .parse::<u64>()
                                .map_err(|error| StagingError::Input(io::Error::other(error)))?,
                        );
                    }
                }
            }
        } else if kind.is_file() || kind.is_dir() {
            if pending_size.take().is_some_and(|value| value != size) {
                return Err(StagingError::UnsupportedArchive {
                    filename: "TAR conflicting PAX size".to_owned(),
                });
            }
            if size > limits.max_file_bytes || (kind.is_dir() && size != 0) {
                return Err(StagingError::Limit {
                    resource: "archive entry bytes",
                });
            }
        } else {
            return Err(StagingError::UnsupportedArchive {
                filename: "TAR link or special entry".to_owned(),
            });
        }
    }
    file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
    Ok(())
}

/// Retain decoded payload offsets so final output uses the common collision-checked writer.
pub(super) fn prepare(
    file: File,
    filename: &str,
    format: Format,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<Decoded, StagingError> {
    let compression = match format {
        Format::Tar(value) | Format::Stream(value) => value,
        _ => unreachable!("native format selected before decoding"),
    };
    let mut file = spool(
        decoder(file, compression, limits).map_err(StagingError::Input)?,
        parent,
        budget,
        limits,
        cancel,
    )?;
    let mut offsets = Vec::new();
    let mut entries = Vec::new();
    if matches!(format, Format::Tar(_)) {
        inspect_tar(&mut file, budget, limits, cancel)?;
        let mut archive = tar::Archive::new(&mut file);
        for entry in archive.entries().map_err(StagingError::Input)? {
            check_cancel(cancel)?;
            let entry = entry.map_err(StagingError::Input)?;
            let name = String::from_utf8(entry.path_bytes().into_owned())
                .map_err(|error| StagingError::Input(io::Error::other(error)))?;
            let name = name.trim_start_matches("./").to_owned();
            if entry.header().entry_type().is_dir() && (name.is_empty() || name == ".") {
                continue;
            }
            let index = offsets.len();
            offsets.push(entry.raw_file_position());
            entries.push((
                index,
                name,
                entry.header().entry_type().is_dir(),
                entry.size(),
            ));
        }
    } else {
        let name = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
        let size = file.metadata().map_err(StagingError::Input)?.len();
        offsets.push(0);
        entries.push((0, name.to_owned(), false, size));
        budget.entries = budget
            .entries
            .checked_add(1)
            .filter(|count| *count <= limits.max_entries)
            .ok_or(StagingError::Limit {
                resource: "archive entries",
            })?;
    }
    Ok(Decoded {
        file,
        offsets,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ensure the default metadata budget covers the entry limit for TAR streams.
    #[test]
    fn default_metadata_budget_admits_large_tar_archives() {
        let limits = StagingLimits::default();
        assert!(limits.max_entries as u64 * 512 <= limits.max_metadata_bytes);

        let entries = 35_000usize;
        let mut file = tempfile::tempfile().unwrap();
        let mut header = [0_u8; 512];
        header[0..6].copy_from_slice(b"f.txt\0");
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000000\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let checksum_text = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(checksum_text.as_bytes());
        for _ in 0..entries {
            file.write_all(&header).unwrap();
        }
        file.write_all(&[0_u8; 1024]).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();

        let mut budget = Budget::default();
        inspect_tar(&mut file, &mut budget, &limits, &CancellationToken::new()).unwrap();
        assert_eq!(budget.entries, entries);
    }
}
