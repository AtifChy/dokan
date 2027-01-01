//! Read static NSIS File instructions from CRC-protected LZMA installers.
//! Never run the stub, evaluate conditions, or synthesize an uninstaller.
mod paths;

use std::collections::BTreeMap;

use super::*;

fn invalid() -> StagingError {
    StagingError::UnsupportedArchive {
        filename: "invalid or unsupported NSIS installer".into(),
    }
}

/// Check the installer extent and NSIS CRC, which excludes the first 512 bytes.
fn verify(
    file: &mut File,
    image: &pe::PeImage,
    header: &[u8; 28],
    cancel: &CancellationToken,
) -> Result<u64, StagingError> {
    let end = image.image_end + u64::from(pe::u32_at(header, 24));
    if image.image_end < 512 || end < image.image_end + 37 || pe::u32_at(header, 0) & !12 != 0 {
        return Err(invalid());
    }
    if let Some(cert) = image.certificate {
        if cert.offset + cert.size != image.file_size
            || !pe::zero_padding(file, end, cert.offset).map_err(StagingError::Input)?
        {
            return Err(invalid());
        }
        pe::validate_certificate(file, cert, image.file_size).map_err(StagingError::Input)?;
    } else if end != image.file_size {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(512))
        .map_err(StagingError::Input)?;
    let mut crc = crc32fast::Hasher::new();
    let mut buffer = [0; 65536];
    let mut remaining = end - 4 - 512;
    while remaining != 0 {
        check_cancel(cancel)?;
        let n = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])
            .map_err(StagingError::Input)?;
        crc.update(&buffer[..n]);
        remaining -= n as u64;
    }
    let mut stored = [0; 4];
    file.read_exact(&mut stored).map_err(StagingError::Input)?;
    if crc.finalize() != u32::from_le_bytes(stored) {
        return Err(invalid());
    }
    Ok(end - 4)
}

/// NSIS LZMA stores the properties and dictionary without an unpacked size.
fn lzma(
    mut reader: impl Read + 'static,
    limits: &StagingLimits,
) -> Result<Box<dyn Read>, StagingError> {
    let mut props = [0; 5];
    reader.read_exact(&mut props).map_err(StagingError::Input)?;
    let dict = pe::u32_at(&props, 1);
    if lzma_rust2::lzma_get_memory_usage_by_props(dict, props[0]).map_err(StagingError::Input)?
        > limits.max_decoder_memory_kib
    {
        return Err(StagingError::Limit {
            resource: "NSIS decoder memory",
        });
    }
    let reader = lzma_rust2::LzmaReader::new_with_props(reader, u64::MAX, props[0], dict, None)
        .map_err(StagingError::Input)?;
    Ok(Box::new(reader))
}

/// Open a length-prefixed block without letting it consume the following block.
fn block(
    file: &mut File,
    offset: u64,
    end: u64,
    limits: &StagingLimits,
) -> Result<(Box<dyn Read>, u64), StagingError> {
    if offset + 4 > end {
        return Err(invalid());
    }
    let mut len = [0; 4];
    pe::read_at(file, offset, &mut len).map_err(StagingError::Input)?;
    let word = u32::from_le_bytes(len);
    let size = u64::from(word & 0x7fff_ffff);
    let next = offset + 4 + size;
    if next > end {
        return Err(invalid());
    }
    let range = pe::Range {
        offset: offset + 4,
        size,
    };
    let reader = io::BufReader::with_capacity(
        65536,
        pe::RangeReader::new(file, range).map_err(StagingError::Input)?,
    );
    let input: Box<dyn Read> = if word >> 31 != 0 {
        lzma(reader, limits)?
    } else {
        Box::new(reader)
    };
    Ok((input, next))
}

/// Decode each distinct non-solid file block once, in ascending input order.
fn unpack(
    file: &mut File,
    range: pe::Range,
    offsets: &mut BTreeMap<u32, (u64, u64)>,
    output: &mut File,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<(), StagingError> {
    let mut previous = range.offset;
    let mut buffer = [0; 65536];
    for (&relative, value) in offsets {
        check_cancel(cancel)?;
        let start = range.offset + u64::from(relative);
        if start < previous {
            return Err(invalid());
        }
        let (mut input, next) = block(file, start, range.offset + range.size, limits)?;
        previous = next;
        value.0 = output.stream_position().map_err(StagingError::Input)?;
        loop {
            check_cancel(cancel)?;
            let n = input.read(&mut buffer).map_err(StagingError::Input)?;
            if n == 0 {
                break;
            }
            add(
                &mut value.1,
                n as u64,
                limits.max_file_bytes,
                "NSIS file bytes",
            )?;
            add(
                &mut budget.decoded,
                n as u64,
                limits.max_total_bytes,
                "NSIS decoded bytes",
            )?;
            output
                .write_all(&buffer[..n])
                .map_err(StagingError::Input)?;
        }
    }
    Ok(())
}

/// Admit the bounded instruction header before mapping payloads into a private spool.
pub(super) fn prepare(
    mut file: File,
    image: &pe::PeImage,
    header: [u8; 28],
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    let end = verify(&mut file, image, &header, cancel)?;
    let size = pe::u32_at(&header, 20);
    add(
        &mut budget.metadata,
        u64::from(size),
        limits.max_metadata_bytes,
        "NSIS metadata bytes",
    )?;
    let start = image.image_end + 28;
    let mut first = [0; 5];
    pe::read_at(&mut file, start, &mut first).map_err(StagingError::Input)?;
    let solid = first[0] == 0x5d && first[1] == 0 && first[2] == 0;
    let mut metadata = vec![0; size as usize];
    let (mut spool, base) = if solid {
        file.seek(SeekFrom::Start(start))
            .map_err(StagingError::Input)?;
        let input = io::BufReader::with_capacity(
            65536,
            file.try_clone()
                .map_err(StagingError::Input)?
                .take(end - start),
        );
        let mut spool = native::spool(lzma(input, limits)?, parent, budget, limits, cancel)?;
        let mut length = [0; 4];
        spool.read_exact(&mut length).map_err(StagingError::Input)?;
        if u32::from_le_bytes(length) != size {
            return Err(invalid());
        }
        spool
            .read_exact(&mut metadata)
            .map_err(StagingError::Input)?;
        (spool, 4 + u64::from(size))
    } else {
        let (mut reader, base) = block(&mut file, start, end, limits)?;
        reader
            .read_exact(&mut metadata)
            .map_err(StagingError::Input)?;
        if reader.read(&mut [0]).map_err(StagingError::Input)? != 0 {
            return Err(invalid());
        }
        (
            tempfile::tempfile_in(parent).map_err(StagingError::Input)?,
            base,
        )
    };
    let names = paths::members(&metadata, image.pe64, budget, limits, cancel)?;
    let mut locations: BTreeMap<_, _> = names.iter().map(|(_, offset)| (*offset, (0, 0))).collect();
    if solid {
        let length = spool.metadata().map_err(StagingError::Input)?.len();
        let mut previous = base;
        for (&relative, value) in &mut locations {
            check_cancel(cancel)?;
            let pos = base + u64::from(relative);
            let mut len = [0; 4];
            if pos < previous {
                return Err(invalid());
            }
            pe::read_at(&mut spool, pos, &mut len).map_err(StagingError::Input)?;
            *value = (pos + 4, u64::from(u32::from_le_bytes(len)));
            previous = value.0 + value.1;
            if previous > length {
                return Err(invalid());
            }
            if value.1 > limits.max_file_bytes {
                return Err(StagingError::Limit {
                    resource: "NSIS file bytes",
                });
            }
        }
    } else {
        unpack(
            &mut file,
            pe::Range {
                offset: base,
                size: end - base,
            },
            &mut locations,
            &mut spool,
            budget,
            limits,
            cancel,
        )?;
    }
    let mut decoded = native::Decoded {
        file: spool,
        entries: Vec::new(),
        offsets: Vec::new(),
    };
    for (name, relative) in names {
        let (offset, size) = locations[&relative];
        decoded
            .entries
            .push((decoded.offsets.len(), name, false, size));
        decoded.offsets.push(offset);
    }
    Ok(decoded)
}
