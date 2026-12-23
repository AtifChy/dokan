//! Bounded PE envelope inspection, certificate framing, and clamped range reads.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

const MAX_CERTIFICATE_RECORDS: usize = 64;
const MAX_OPTIONAL_HEADER_SIZE: u64 = 4096;
const COFF_SYMBOL_SIZE: u64 = 18;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Range {
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Section {
    pub name: [u8; 8],
    pub raw_size: u64,
    pub raw_offset: u64,
}

#[derive(Debug)]
pub(super) struct PeImage {
    pub file_size: u64,
    pub section_table_end: u64,
    pub image_end: u64,
    pub has_security_directory: bool,
    pub certificate: Option<Range>,
    pub sections: Vec<Section>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid PE envelope")
}

/// Read an exact byte slice at an absolute file offset.
pub(super) fn read_at(file: &mut File, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}

/// Decode a little-endian 16-bit integer at the given slice offset.
pub(super) fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

/// Decode a little-endian 32-bit integer at the given slice offset.
pub(super) fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Admit at most seven zero bytes before an aligned PE certificate boundary.
pub(super) fn zero_padding(file: &mut File, start: u64, end: u64) -> io::Result<bool> {
    let Some(length @ 0..=7) = end.checked_sub(start) else {
        return Ok(false);
    };
    let mut padding = [0; 7];
    let bytes = &mut padding[..length as usize];
    read_at(file, start, bytes)?;
    Ok(bytes.iter().all(|byte| *byte == 0))
}

/// Validate aligned WIN_CERTIFICATE records without interpreting their contents.
pub(super) fn validate_certificate(
    file: &mut File,
    range: Range,
    file_size: u64,
) -> io::Result<()> {
    let end = range.offset.checked_add(range.size).ok_or_else(invalid)?;
    if range.size == 0
        || !range.offset.is_multiple_of(8)
        || !range.size.is_multiple_of(8)
        || end > file_size
    {
        return Err(invalid());
    }
    let mut position = range.offset;
    for _ in 0..MAX_CERTIFICATE_RECORDS {
        let mut header = [0; 8];
        read_at(file, position, &mut header)?;
        let length = u64::from(u32_at(&header, 0));
        if length < 8 || !matches!(u16_at(&header, 4), 0x0100 | 0x0200) || u16_at(&header, 6) != 2 {
            return Err(invalid());
        }
        let padded = length.checked_add(7).ok_or_else(invalid)? & !7;
        let record_end = position.checked_add(padded).ok_or_else(invalid)?;
        if record_end > end {
            return Err(invalid());
        }
        let payload_end = position.checked_add(length).ok_or_else(invalid)?;
        if !zero_padding(file, payload_end, record_end)? {
            return Err(invalid());
        }
        position = record_end;
        if position == end {
            return Ok(());
        }
    }
    Err(invalid())
}

/// Inspect DOS, NT, section, COFF symbol, and optional security directory bounds.
pub(super) fn inspect(file: &mut File, max_sections: u64) -> io::Result<PeImage> {
    let file_size = file.seek(SeekFrom::End(0))?;
    let mut dos = [0; 64];
    read_at(file, 0, &mut dos)?;
    if &dos[..2] != b"MZ" {
        return Err(invalid());
    }
    let pe = u64::from(u32_at(&dos, 60));
    let mut nt = [0; 24];
    let nt_end = pe.checked_add(nt.len() as u64).ok_or_else(invalid)?;
    if nt_end > file_size {
        return Err(invalid());
    }
    read_at(file, pe, &mut nt)?;
    if &nt[..4] != b"PE\0\0" {
        return Err(invalid());
    }
    let section_count = u64::from(u16_at(&nt, 6));
    let optional_size = u64::from(u16_at(&nt, 20));
    let table = nt_end.checked_add(optional_size).ok_or_else(invalid)?;
    let table_size = section_count.checked_mul(40).ok_or_else(invalid)?;
    let section_table_end = table.checked_add(table_size).ok_or_else(invalid)?;
    if section_count == 0
        || section_count > max_sections
        || optional_size > MAX_OPTIONAL_HEADER_SIZE
        || section_table_end > file_size
    {
        return Err(invalid());
    }
    let mut optional = vec![0; usize::try_from(optional_size).map_err(|_| invalid())?];
    if optional.len() < 2 {
        return Err(invalid());
    }
    read_at(file, nt_end, &mut optional)?;
    let security_directory = match u16_at(&optional, 0) {
        0x10b => 128,
        0x20b => 144,
        _ => return Err(invalid()),
    };
    let (has_security_directory, certificate) = if optional.len() >= security_directory + 8 {
        let offset = u64::from(u32_at(&optional, security_directory));
        let size = u64::from(u32_at(&optional, security_directory + 4));
        if (offset == 0) != (size == 0) {
            return Err(invalid());
        }
        (true, (offset != 0).then_some(Range { offset, size }))
    } else {
        (false, None)
    };

    let mut sections = Vec::with_capacity(usize::try_from(section_count).map_err(|_| invalid())?);
    let mut image_end = section_table_end;
    for index in 0..section_count {
        let mut header = [0; 40];
        read_at(file, table + index * 40, &mut header)?;
        let mut name = [0; 8];
        name.copy_from_slice(&header[..8]);
        let raw_size = u64::from(u32_at(&header, 16));
        let raw_offset = u64::from(u32_at(&header, 20));
        if raw_size > 0 {
            let section_end = raw_offset.checked_add(raw_size).ok_or_else(invalid)?;
            if section_end > file_size {
                return Err(invalid());
            }
            image_end = image_end.max(section_end);
        }
        sections.push(Section {
            name,
            raw_size,
            raw_offset,
        });
    }

    let symbol_table = u64::from(u32_at(&nt, 12));
    let symbol_count = u64::from(u32_at(&nt, 16));
    if symbol_table != 0 && symbol_count != 0 {
        let symbol_bytes = symbol_count
            .checked_mul(COFF_SYMBOL_SIZE)
            .ok_or_else(invalid)?;
        let string_table_offset = symbol_table.checked_add(symbol_bytes).ok_or_else(invalid)?;
        if string_table_offset
            .checked_add(4)
            .is_none_or(|end| end > file_size)
        {
            return Err(invalid());
        }
        let mut size_bytes = [0; 4];
        read_at(file, string_table_offset, &mut size_bytes)?;
        let string_table_size = u64::from(u32::from_le_bytes(size_bytes));
        if string_table_size < 4 {
            return Err(invalid());
        }
        let symbol_end = string_table_offset
            .checked_add(string_table_size)
            .ok_or_else(invalid)?;
        if symbol_end > file_size {
            return Err(invalid());
        }
        image_end = image_end.max(symbol_end);
    }

    Ok(PeImage {
        file_size,
        section_table_end,
        image_end,
        has_security_directory,
        certificate,
        sections,
    })
}

pub(super) struct RangeReader {
    file: File,
    start: u64,
    size: u64,
    position: u64,
}

impl RangeReader {
    /// Clone the underlying handle and clamp all reads and seeks to the given range.
    pub(super) fn new(file: &File, range: Range) -> io::Result<Self> {
        Ok(Self {
            file: file.try_clone()?,
            start: range.offset,
            size: range.size,
            position: 0,
        })
    }
}

impl Read for RangeReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = output
            .len()
            .min(usize::try_from(self.size.saturating_sub(self.position)).unwrap_or(usize::MAX));
        if count == 0 {
            return Ok(0);
        }
        self.file
            .seek(SeekFrom::Start(self.start + self.position))?;
        let read = self.file.read(&mut output[..count])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(position) => i128::from(position),
            SeekFrom::End(delta) => i128::from(self.size) + i128::from(delta),
            SeekFrom::Current(delta) => i128::from(self.position) + i128::from(delta),
        };
        if !(0..=i128::from(self.size)).contains(&position) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek outside bounded range",
            ));
        }
        self.position = position as u64;
        Ok(self.position)
    }
}
