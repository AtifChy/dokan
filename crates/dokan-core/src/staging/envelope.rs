//! Bound classic and ZIP64 metadata before the library allocates its directory index.
//! zip 9 has no public entry/allocation limit. This small envelope guard does
//! not decompress or extract; the zip crate performs full archive validation.
//! Only the 7-Zip extraction route admits validated self-extracting PE layouts.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

use super::{StagingError, StagingLimits, pe};

pub(super) struct Envelope {
    pub entries: usize,
    pub metadata_bytes: u64,
    pub central_start: u64,
}

fn invalid() -> StagingError {
    StagingError::UnsupportedZip {
        reason: "requires an unambiguous single-disk ZIP layout",
    }
}

/// Locate a ZIP at the PE overlay boundary or inside a final WinZip section.
pub(super) fn sfx_start(file: &mut File) -> Result<Option<u64>, StagingError> {
    let mut magic = [0; 4];
    if file.metadata().map_err(StagingError::Input)?.len() < 4 {
        return Ok(None);
    }
    pe::read_at(file, 0, &mut magic).map_err(StagingError::Input)?;
    if &magic[..2] != b"MZ" {
        return Ok(None);
    }
    let Ok(image) = pe::inspect(file, 96) else {
        return Ok(None);
    };
    if image.certificate.is_some() {
        return Ok(None);
    }
    if image.image_end + 4 <= image.file_size {
        pe::read_at(file, image.image_end, &mut magic).map_err(StagingError::Input)?;
        if magic == *b"PK\x03\x04" {
            return Ok(Some(image.image_end));
        }
    }
    if let Some((section, preceding)) = image.sections.split_last()
        && &section.name == b"_winzip_"
        && section.raw_offset >= image.section_table_end
        && section.raw_offset + section.raw_size == image.file_size
        && preceding
            .iter()
            .all(|s| s.raw_offset + s.raw_size <= section.raw_offset)
    {
        let mut prefix = vec![0; section.raw_size.min(4096) as usize];
        pe::read_at(file, section.raw_offset, &mut prefix).map_err(StagingError::Input)?;
        if let Some(i) = prefix.windows(4).position(|w| w == b"PK\x03\x04") {
            return Ok(Some(section.raw_offset + i as u64));
        }
    }
    Ok(None)
}

/// Bound end records and central headers before the ZIP library allocates its index.
pub(super) fn inspect(
    file: &mut File,
    limits: &StagingLimits,
    start: u64,
) -> Result<Envelope, StagingError> {
    let size = file.seek(SeekFrom::End(0)).map_err(StagingError::Input)?;
    let tail_len = size.min(22 + 65_536) as usize;
    file.seek(SeekFrom::Start(size - tail_len as u64))
        .map_err(StagingError::Input)?;
    let mut tail = vec![0; tail_len];
    file.read_exact(&mut tail).map_err(StagingError::Input)?;
    let mut positions = tail
        .windows(4)
        .enumerate()
        .filter(|(_, bytes)| *bytes == b"PK\x05\x06");
    let (position, _) = positions.next().ok_or_else(invalid)?;
    if positions.next().is_some() || tail.len() - position < 22 {
        return Err(invalid());
    }
    let end = &tail[position..];
    let u16_at = |offset| u16::from_le_bytes([end[offset], end[offset + 1]]);
    let u32_at = |offset| u32::from_le_bytes(end[offset..offset + 4].try_into().unwrap());
    let padding = end
        .get(22 + usize::from(u16_at(20))..)
        .ok_or_else(invalid)?;
    if (!padding.is_empty()
        && (start == 0 || padding.len() >= 4096 || padding.iter().any(|&b| b != 0)))
        || u16_at(4) != 0
        || u16_at(6) != 0
        || u16_at(8) != u16_at(10)
    {
        return Err(invalid());
    }
    let mut entries = u64::from(u16_at(10));
    let mut metadata_bytes = u64::from(u32_at(12));
    let mut central_start = u64::from(u32_at(16));
    let mut extra_metadata = 0;
    let mut end_position = size - tail_len as u64 + position as u64;
    if position >= 20 && &tail[position - 20..position - 16] == b"PK\x06\x07" {
        let locator = &tail[position - 20..position];
        let disk = u32::from_le_bytes(locator[4..8].try_into().unwrap());
        let offset = u64::from_le_bytes(locator[8..16].try_into().unwrap());
        let disks = u32::from_le_bytes(locator[16..20].try_into().unwrap());
        if disk != 0
            || disks != 1
            || offset
                .checked_add(56)
                .is_none_or(|end| end > end_position - 20)
        {
            return Err(invalid());
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(StagingError::Input)?;
        let mut record = [0; 56];
        file.read_exact(&mut record).map_err(StagingError::Input)?;
        let u32_at = |index| u32::from_le_bytes(record[index..index + 4].try_into().unwrap());
        let u64_at = |index| u64::from_le_bytes(record[index..index + 8].try_into().unwrap());
        let record_size = u64_at(4);
        if &record[..4] != b"PK\x06\x06"
            || record_size < 44
            || record_size > limits.max_metadata_bytes
            || offset
                .checked_add(12)
                .and_then(|value| value.checked_add(record_size))
                != Some(end_position - 20)
            || u32_at(16) != 0
            || u32_at(20) != 0
            || u64_at(24) != u64_at(32)
            || (entries != u64::from(u16::MAX) && entries != u64_at(32))
            || (metadata_bytes != u64::from(u32::MAX) && metadata_bytes != u64_at(40))
            || (central_start != u64::from(u32::MAX) && central_start != u64_at(48))
        {
            return Err(invalid());
        }
        entries = u64_at(32);
        metadata_bytes = u64_at(40);
        extra_metadata = record_size + 32;
        central_start = u64_at(48);
        end_position = offset;
    } else if entries == u64::from(u16::MAX)
        || metadata_bytes == u64::from(u32::MAX)
        || central_start == u64::from(u32::MAX)
    {
        return Err(invalid());
    }
    let entries = usize::try_from(entries).map_err(|_| StagingError::Limit {
        resource: "archive entries",
    })?;
    if entries > limits.max_entries {
        return Err(StagingError::Limit {
            resource: "archive entries",
        });
    }
    if metadata_bytes
        .checked_add(extra_metadata)
        .is_none_or(|bytes| bytes > limits.max_metadata_bytes)
    {
        return Err(StagingError::Limit {
            resource: "ZIP directory bytes",
        });
    }
    if central_start < start || central_start.checked_add(metadata_bytes) != Some(end_position) {
        return Err(invalid());
    }

    // Walk fixed central headers to prove all variable fields fit the bounded
    // metadata region; do not trust EOCD's advertised byte count alone.
    file.seek(SeekFrom::Start(central_start))
        .map_err(StagingError::Input)?;
    let mut position = central_start;
    {
        let mut reader = std::io::BufReader::with_capacity(64 * 1024, &mut *file);
        for _ in 0..entries {
            if end_position.saturating_sub(position) < 46 {
                return Err(invalid());
            }
            let mut header = [0; 46];
            reader
                .read_exact(&mut header)
                .map_err(StagingError::Input)?;
            let u16_at = |offset| u16::from_le_bytes([header[offset], header[offset + 1]]);
            // BZip2 requires ZIP 4.6 and LZMA/PPMd require 6.3.
            let version = match u16_at(10) {
                12 => 46,
                14 | 98 => 63,
                _ => 45,
            };
            if &header[..4] != b"PK\x01\x02" || u16_at(34) != 0 || u16_at(6) > version {
                return Err(invalid());
            }
            if start != 0 {
                let local = u64::from(pe::u32_at(&header, 42));
                if !(start..central_start).contains(&local) {
                    return Err(invalid());
                }
            }
            let variable = u64::from(u16_at(28)) + u64::from(u16_at(30)) + u64::from(u16_at(32));
            position = position
                .checked_add(46 + variable)
                .filter(|&p| p <= end_position)
                .ok_or_else(invalid)?;
            reader
                .seek_relative(i64::try_from(variable).map_err(|_| invalid())?)
                .map_err(StagingError::Input)?;
        }
    }
    if position != end_position {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(start))
        .map_err(StagingError::Input)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic).map_err(StagingError::Input)?;
    if (entries == 0 && magic != *b"PK\x05\x06") || (entries != 0 && magic != *b"PK\x03\x04") {
        return Err(invalid());
    }
    Ok(Envelope {
        entries,
        metadata_bytes: metadata_bytes + extra_metadata,
        central_start,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// Ensure default budgets admit large toolchain archives without unbounded parsing.
    #[test]
    fn default_entry_budget_admits_large_zip_directories() {
        let entries = 15_674usize;
        let metadata = (entries * 46) as u64;
        let central_start = 4u64;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"PK\x03\x04").unwrap();
        for _ in 0..entries {
            let mut header = [0; 46];
            header[..4].copy_from_slice(b"PK\x01\x02");
            file.write_all(&header).unwrap();
        }
        let mut end = [0; 22];
        end[..4].copy_from_slice(b"PK\x05\x06");
        end[8..10].copy_from_slice(&(entries as u16).to_le_bytes());
        end[10..12].copy_from_slice(&(entries as u16).to_le_bytes());
        end[12..16].copy_from_slice(&(metadata as u32).to_le_bytes());
        end[16..20].copy_from_slice(&(central_start as u32).to_le_bytes());
        file.write_all(&end).unwrap();

        let envelope = inspect(&mut file, &StagingLimits::default(), 0).unwrap();
        assert_eq!(envelope.entries, entries);
    }

    /// Ensure default budgets admit ZIP64 archives exceeding 65,535 central directory entries.
    #[test]
    fn default_entry_budget_admits_large_zip64_directories() {
        let entries = 70_000usize;
        let metadata = (entries * 46) as u64;
        let central_start = 4u64;
        let eocd64_offset = central_start + metadata;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"PK\x03\x04").unwrap();
        for _ in 0..entries {
            let mut header = [0; 46];
            header[..4].copy_from_slice(b"PK\x01\x02");
            file.write_all(&header).unwrap();
        }
        let mut eocd64 = [0; 56];
        eocd64[..4].copy_from_slice(b"PK\x06\x06");
        eocd64[4..12].copy_from_slice(&44u64.to_le_bytes());
        eocd64[24..32].copy_from_slice(&(entries as u64).to_le_bytes());
        eocd64[32..40].copy_from_slice(&(entries as u64).to_le_bytes());
        eocd64[40..48].copy_from_slice(&metadata.to_le_bytes());
        eocd64[48..56].copy_from_slice(&central_start.to_le_bytes());
        file.write_all(&eocd64).unwrap();
        let mut locator = [0; 20];
        locator[..4].copy_from_slice(b"PK\x06\x07");
        locator[8..16].copy_from_slice(&eocd64_offset.to_le_bytes());
        locator[16..20].copy_from_slice(&1u32.to_le_bytes());
        file.write_all(&locator).unwrap();
        let mut end = [0; 22];
        end[..4].copy_from_slice(b"PK\x05\x06");
        end[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        end[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
        end[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        end[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        file.write_all(&end).unwrap();

        let envelope = inspect(&mut file, &StagingLimits::default(), 0).unwrap();
        assert_eq!(envelope.entries, entries);
    }
}
