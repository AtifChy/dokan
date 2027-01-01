//! Bounded PE envelope inspection, certificate framing, and clamped range reads.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

const MAX_CERTIFICATE_RECORDS: usize = 64;
const MAX_OPTIONAL_HEADER_SIZE: u64 = 4096;
const COFF_SYMBOL_SIZE: u64 = 18;
const MAX_RESOURCE_ENTRIES: u64 = 4096;
const MAX_RESOURCE_SCAN_ENTRIES: u64 = 16384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Range {
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Section {
    pub name: [u8; 8],
    pub virtual_address: u64,
    pub raw_size: u64,
    pub raw_offset: u64,
}

#[derive(Debug)]
pub(super) struct PeImage {
    pub pe64: bool,
    pub file_size: u64,
    pub section_table_end: u64,
    pub image_end: u64,
    pub has_security_directory: bool,
    pub certificate: Option<Range>,
    pub resources: Option<Range>,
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
    let (directory_count, directory_start, security_directory) = match u16_at(&optional, 0) {
        0x10b => (92, 96, 128),
        0x20b => (108, 112, 144),
        _ => return Err(invalid()),
    };
    let resources = if optional.len() >= directory_count + 4
        && u32_at(&optional, directory_count) > 2
        && optional.len() >= directory_start + 24
    {
        let rva = u64::from(u32_at(&optional, directory_start + 16));
        let size = u64::from(u32_at(&optional, directory_start + 20));
        if (rva == 0) != (size == 0) {
            return Err(invalid());
        }
        (rva != 0).then_some(Range { offset: rva, size })
    } else {
        None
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
        let virtual_address = u64::from(u32_at(&header, 12));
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
            virtual_address,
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
        pe64: u16_at(&optional, 0) == 0x20b,
        file_size,
        section_table_end,
        image_end,
        has_security_directory,
        certificate,
        resources,
        sections,
    })
}

/// Find the unique RCDATA resource whose PE resource name is `CABINET`.
pub(super) fn cabinet_resource(file: &mut File, image: &PeImage) -> io::Result<Option<Range>> {
    let Some(directory) = image.resources else {
        return Ok(None);
    };
    if directory.size < 16 {
        return Err(invalid());
    }
    let rsrc = image
        .sections
        .iter()
        .find(|section| section.name == *b".rsrc\0\0\0")
        .ok_or_else(invalid)?;
    let delta = directory
        .offset
        .checked_sub(rsrc.virtual_address)
        .ok_or_else(invalid)?;
    if delta
        .checked_add(directory.size)
        .is_none_or(|end| end > rsrc.raw_size)
    {
        return Err(invalid());
    }
    let resource = Range {
        offset: rsrc.raw_offset.checked_add(delta).ok_or_else(invalid)?,
        size: directory.size,
    };

    fn read_resource(
        file: &mut File,
        resource: Range,
        offset: u64,
        bytes: &mut [u8],
    ) -> io::Result<()> {
        let end = offset.checked_add(bytes.len() as u64).ok_or_else(invalid)?;
        if end > resource.size {
            return Err(invalid());
        }
        read_at(
            file,
            resource.offset.checked_add(offset).ok_or_else(invalid)?,
            bytes,
        )
    }

    fn entries(
        file: &mut File,
        resource: Range,
        offset: u64,
        remaining: &mut u64,
    ) -> io::Result<Vec<(u32, u32)>> {
        let mut header = [0; 16];
        read_resource(file, resource, offset, &mut header)?;
        let count = u64::from(u16_at(&header, 12)) + u64::from(u16_at(&header, 14));
        if count > MAX_RESOURCE_ENTRIES || count > *remaining {
            return Err(invalid());
        }
        *remaining -= count;
        let size = count.checked_mul(8).ok_or_else(invalid)?;
        if offset
            .checked_add(16)
            .and_then(|start| start.checked_add(size))
            .is_none_or(|end| end > resource.size)
        {
            return Err(invalid());
        }
        let mut result = Vec::with_capacity(usize::try_from(count).map_err(|_| invalid())?);
        for index in 0..count {
            let mut entry = [0; 8];
            read_resource(file, resource, offset + 16 + index * 8, &mut entry)?;
            result.push((u32_at(&entry, 0), u32_at(&entry, 4)));
        }
        Ok(result)
    }

    fn name_is_cabinet(file: &mut File, resource: Range, name: u32) -> io::Result<bool> {
        if name & 0x8000_0000 == 0 {
            return Ok(false);
        }
        let offset = u64::from(name & 0x7fff_ffff);
        let mut length = [0; 2];
        read_resource(file, resource, offset, &mut length)?;
        if u16::from_le_bytes(length) != 7 {
            return Ok(false);
        }
        let mut text = [0; 14];
        read_resource(file, resource, offset + 2, &mut text)?;
        Ok(text
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .eq("CABINET".encode_utf16()))
    }

    let mut found = None;
    let mut remaining = MAX_RESOURCE_SCAN_ENTRIES;
    for (kind, type_target) in entries(file, resource, 0, &mut remaining)? {
        if kind != 10 {
            continue;
        }
        if type_target & 0x8000_0000 == 0 {
            return Err(invalid());
        }
        for (name, name_target) in entries(
            file,
            resource,
            u64::from(type_target & 0x7fff_ffff),
            &mut remaining,
        )? {
            if !name_is_cabinet(file, resource, name)? {
                continue;
            }
            if name_target & 0x8000_0000 == 0 {
                return Err(invalid());
            }
            for (_, data_target) in entries(
                file,
                resource,
                u64::from(name_target & 0x7fff_ffff),
                &mut remaining,
            )? {
                if data_target & 0x8000_0000 != 0 {
                    return Err(invalid());
                }
                let mut data = [0; 16];
                read_resource(file, resource, u64::from(data_target), &mut data)?;
                let rva = u64::from(u32_at(&data, 0));
                let size = u64::from(u32_at(&data, 4));
                let section = image
                    .sections
                    .iter()
                    .find(|section| {
                        rva >= section.virtual_address
                            && rva - section.virtual_address < section.raw_size
                    })
                    .ok_or_else(invalid)?;
                let payload_delta = rva - section.virtual_address;
                if size == 0
                    || payload_delta
                        .checked_add(size)
                        .is_none_or(|end| end > section.raw_size)
                {
                    return Err(invalid());
                }
                let range = Range {
                    offset: section
                        .raw_offset
                        .checked_add(payload_delta)
                        .ok_or_else(invalid)?,
                    size,
                };
                if found.replace(range).is_some() {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(found)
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
