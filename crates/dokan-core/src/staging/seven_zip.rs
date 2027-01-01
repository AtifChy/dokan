//! Upstream 7z decoding into an owned spool before common path admission and publication.
use super::*;

const SEVEN_ZIP_SIGNATURE: &[u8; 6] = b"7z\xBC\xAF'\x1C";
const START_HEADER_SIZE: u64 = 32;
const MAX_SFX_SECTIONS: u64 = 96;
const MAX_SFX_OVERLAY_PREFIX: u64 = 256 * 1024;
const SFX_READ_BUFFER: usize = 64 * 1024;

fn sfx_unsupported() -> StagingError {
    StagingError::UnsupportedArchive {
        filename: "unsupported or invalid 7z SFX executable".to_owned(),
    }
}

/// Locate a single CRC-validated 7z archive inside a bounded PE SFX overlay.
fn locate_sfx_archive(
    file: &mut File,
    image: &pe::PeImage,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<pe::Range, StagingError> {
    check_cancel(cancel)?;
    let payload_limit = if let Some(cert) = image.certificate {
        if cert.offset < image.image_end
            || cert.offset.checked_add(cert.size) != Some(image.file_size)
        {
            return Err(sfx_unsupported());
        }
        pe::validate_certificate(file, cert, image.file_size).map_err(|_| sfx_unsupported())?;
        cert.offset
    } else {
        image.file_size
    };
    if payload_limit < image.image_end.saturating_add(START_HEADER_SIZE) {
        return Err(sfx_unsupported());
    }
    let search_limit = payload_limit.min(
        image
            .image_end
            .saturating_add(MAX_SFX_OVERLAY_PREFIX)
            .saturating_add(START_HEADER_SIZE),
    );
    let window_len =
        usize::try_from(search_limit - image.image_end).map_err(|_| sfx_unsupported())?;
    let mut window = vec![0; window_len];
    pe::read_at(file, image.image_end, &mut window).map_err(StagingError::Input)?;

    let mut found = None;
    for (index, candidate) in window.windows(SEVEN_ZIP_SIGNATURE.len()).enumerate() {
        check_cancel(cancel)?;
        if candidate != SEVEN_ZIP_SIGNATURE {
            continue;
        }
        let rel = index as u64;
        if rel > MAX_SFX_OVERLAY_PREFIX {
            break;
        }
        if window.len() - index < START_HEADER_SIZE as usize {
            break;
        }
        let header = &window[index..index + START_HEADER_SIZE as usize];
        if header[6] != 0 {
            continue;
        }
        let start_crc = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if crc32fast::hash(&header[12..32]) != start_crc {
            continue;
        }
        let next_header_offset = u64::from_le_bytes(header[12..20].try_into().unwrap());
        let next_header_size = u64::from_le_bytes(header[20..28].try_into().unwrap());
        let next_header_crc = u32::from_le_bytes(header[28..32].try_into().unwrap());
        let pos = image.image_end + rel;
        let Some(next_header_pos) = pos
            .checked_add(START_HEADER_SIZE)
            .and_then(|value| value.checked_add(next_header_offset))
        else {
            continue;
        };
        let Some(archive_end) = next_header_pos.checked_add(next_header_size) else {
            continue;
        };
        if let Some(cert) = image.certificate {
            if archive_end > cert.offset
                || !pe::zero_padding(file, archive_end, cert.offset).map_err(StagingError::Input)?
            {
                continue;
            }
        } else if archive_end != image.file_size {
            continue;
        }
        if next_header_size > limits.max_metadata_bytes {
            return Err(StagingError::Limit {
                resource: "7z metadata bytes",
            });
        }
        let next_header_len =
            usize::try_from(next_header_size).map_err(|_| StagingError::Limit {
                resource: "7z metadata bytes",
            })?;
        let mut next_header = vec![0; next_header_len];
        pe::read_at(file, next_header_pos, &mut next_header).map_err(StagingError::Input)?;
        if crc32fast::hash(&next_header) != next_header_crc {
            continue;
        }
        if found.is_some() {
            return Err(sfx_unsupported());
        }
        found = Some((
            pe::Range {
                offset: pos,
                size: archive_end - pos,
            },
            next_header_size,
        ));
    }

    let (range, next_header_size) = found.ok_or_else(sfx_unsupported)?;
    add(
        &mut budget.metadata,
        next_header_size,
        limits.max_metadata_bytes,
        "7z metadata bytes",
    )?;
    Ok(range)
}

/// Detect PE 7z SFX overlays or open raw 7z input before common validation and spooling.
pub(super) fn prepare(
    mut file: File,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    check_cancel(cancel)?;
    let mut prefix = [0u8; 2];
    file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
    let read = file.read(&mut prefix).map_err(StagingError::Input)?;
    file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
    if read == 2 && &prefix == b"MZ" {
        let image = pe::inspect(&mut file, MAX_SFX_SECTIONS).map_err(|_| sfx_unsupported())?;
        let end = image
            .certificate
            .map_or(image.file_size, |cert| cert.offset);
        if end >= image.image_end + 28 {
            let mut header = [0; 28];
            pe::read_at(&mut file, image.image_end, &mut header).map_err(StagingError::Input)?;
            if &header[4..20] == b"\xef\xbe\xad\xdeNullsoftInst" {
                return nsis::prepare(file, &image, header, parent, budget, limits, cancel);
            }
        }
        if end == image.image_end
            && let Some(range) =
                pe::cabinet_resource(&mut file, &image).map_err(|_| sfx_unsupported())?
        {
            if let Some(cert) = image.certificate {
                if cert.offset.checked_add(cert.size) != Some(image.file_size) {
                    return Err(sfx_unsupported());
                }
                pe::validate_certificate(&mut file, cert, image.file_size)
                    .map_err(|_| sfx_unsupported())?;
            }
            let reader = pe::RangeReader::new(&file, range).map_err(StagingError::Input)?;
            return cabinet::prepare(reader, parent, budget, limits, cancel);
        }
        let range = locate_sfx_archive(&mut file, &image, budget, limits, cancel)?;
        let mut reader = io::BufReader::with_capacity(
            SFX_READ_BUFFER,
            pe::RangeReader::new(&file, range).map_err(StagingError::Input)?,
        );
        let archive = sevenz_rust2::ArchiveReader::new(
            &mut reader as &mut dyn ReadSeek,
            sevenz_rust2::Password::empty(),
        )
        .map_err(StagingError::SevenZip)?;
        decode_archive(archive, parent, budget, limits, cancel)
    } else {
        let archive = sevenz_rust2::ArchiveReader::new(
            &mut file as &mut dyn ReadSeek,
            sevenz_rust2::Password::empty(),
        )
        .map_err(StagingError::SevenZip)?;
        decode_archive(archive, parent, budget, limits, cancel)
    }
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// Reject special entries and spool every solid-stream member through its checksum boundary.
fn decode_archive(
    mut archive: sevenz_rust2::ArchiveReader<&mut dyn ReadSeek>,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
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
            output::spool_exact(
                input,
                &mut decoded.file,
                entry.size,
                &mut budget.decoded,
                limits.max_total_bytes,
                cancel,
                output::SpoolLabels {
                    limit: "7z entry bytes",
                    decoded: "decoded stream bytes",
                    mismatch: "7z entry size mismatch",
                },
            )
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
