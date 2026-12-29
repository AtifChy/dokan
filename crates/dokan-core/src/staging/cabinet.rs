//! Cabinet payload decoding and shared indexed-spool collection for native installers.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    io::{BufReader, BufWriter},
    rc::Rc,
};

use super::*;

const CAB_SIGNATURE: &[u8; 4] = b"MSCF";
const MAX_TOTAL_CAB_SIZE: u32 = 0x7fff_ffff;
const MAX_VERSION_MAJOR: u8 = 1;
const MAX_VERSION_MINOR: u8 = 3;
const FLAG_PREV_CABINET: u16 = 0x0001;
const FLAG_NEXT_CABINET: u16 = 0x0002;
const FLAG_RESERVE_PRESENT: u16 = 0x0004;
const MAX_STRING_SIZE: usize = 255;
const MAX_BLOCK_UNCOMPRESSED: usize = 0x8000;
const MSZIP_SIGNATURE: [u8; 2] = *b"CK";
const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const HEADER_SIZE: usize = 36;
const FOLDER_ENTRY_SIZE: usize = 8;
const FILE_ENTRY_SIZE: usize = 16;
const DATA_HEADER_SIZE: usize = 8;

pub(super) struct MetadataReader<R> {
    pub source: R,
    pub remaining: Rc<Cell<u64>>,
}

impl<R: Read> Read for MetadataReader<R> {
    /// Stop variable-length metadata reads before they grow beyond the caller's budget.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining.get();
        if !buffer.is_empty() && remaining == 0 {
            return Err(io::Error::other("archive metadata limit exceeded"));
        }
        let length = buffer.len().min(remaining.min(usize::MAX as u64) as usize);
        let count = self.source.read(&mut buffer[..length])?;
        self.remaining.set(remaining - count as u64);
        Ok(count)
    }
}
impl<R: Seek> Seek for MetadataReader<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.source.seek(position)
    }
}

pub(super) struct Sink<'a> {
    decoded: native::Decoded,
    pub budget: &'a mut Budget,
    pub limits: &'a StagingLimits,
    pub cancel: &'a CancellationToken,
}

impl<'a> Sink<'a> {
    /// Retain one private indexed stream instead of allocating file-sized payload buffers.
    pub fn new(
        parent: &Path,
        budget: &'a mut Budget,
        limits: &'a StagingLimits,
        cancel: &'a CancellationToken,
    ) -> Result<Self, StagingError> {
        directory(parent)?;
        Ok(Self {
            decoded: native::Decoded {
                file: tempfile::tempfile_in(parent).map_err(StagingError::Input)?,
                offsets: Vec::new(),
                entries: Vec::new(),
            },
            budget,
            limits,
            cancel,
        })
    }

    /// Continue an existing private spool so multiple CABs share one decoded stream.
    pub fn append(
        parent: &Path,
        mut decoded: native::Decoded,
        budget: &'a mut Budget,
        limits: &'a StagingLimits,
        cancel: &'a CancellationToken,
    ) -> Result<Self, StagingError> {
        directory(parent)?;
        decoded
            .file
            .seek(SeekFrom::End(0))
            .map_err(StagingError::Input)?;
        Ok(Self {
            decoded,
            budget,
            limits,
            cancel,
        })
    }

    /// Validate member paths and stream through EOF before final layout admission.
    pub fn push(
        &mut self,
        name: String,
        size: u64,
        input: &mut impl Read,
    ) -> Result<(), StagingError> {
        check_cancel(self.cancel)?;
        components(&name, false, self.limits)?;
        if size > self.limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "expanded file bytes",
            });
        }
        self.budget.entries = self
            .budget
            .entries
            .checked_add(1)
            .filter(|count| *count <= self.limits.max_entries)
            .ok_or(StagingError::Limit {
                resource: "archive entries",
            })?;
        let index = self.decoded.entries.len();
        self.decoded.offsets.push(
            self.decoded
                .file
                .stream_position()
                .map_err(StagingError::Input)?,
        );
        self.decoded.entries.push((index, name, false, size));
        let mut copied = 0u64;
        let mut buffer = [0; STREAM_BUFFER_BYTES];
        loop {
            check_cancel(self.cancel)?;
            let count = input.read(&mut buffer).map_err(StagingError::Input)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .filter(|bytes| *bytes <= size)
                .ok_or(StagingError::Limit {
                    resource: "installer member bytes",
                })?;
            add(
                &mut self.budget.decoded,
                count as u64,
                self.limits.max_total_bytes,
                "decoded installer bytes",
            )?;
            self.decoded
                .file
                .write_all(&buffer[..count])
                .map_err(StagingError::Input)?;
        }
        if copied != size {
            return Err(StagingError::Input(io::Error::other(
                "installer member size mismatch",
            )));
        }
        Ok(())
    }

    /// Transfer the private spool after all members have reached their checksum boundaries.
    pub fn finish(self) -> native::Decoded {
        self.decoded
    }
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek + ?Sized> ReadSeek for T {}

#[derive(Clone, Copy, Debug)]
enum Compression {
    None,
    MsZip,
    Lzx(lzxd::WindowSize),
}

impl Compression {
    /// Decode the MS-CAB folder compression bitfield and validate LZX window bounds.
    fn from_bits(bits: u16) -> Result<Self, StagingError> {
        match bits & 0x000f {
            0 => Ok(Self::None),
            1 => Ok(Self::MsZip),
            2 => Err(StagingError::Input(io::Error::other(
                "Quantum decompression is not supported",
            ))),
            3 => {
                let window = match (bits & 0x1f00) >> 8 {
                    15 => lzxd::WindowSize::KB32,
                    16 => lzxd::WindowSize::KB64,
                    17 => lzxd::WindowSize::KB128,
                    18 => lzxd::WindowSize::KB256,
                    19 => lzxd::WindowSize::KB512,
                    20 => lzxd::WindowSize::MB1,
                    21 => lzxd::WindowSize::MB2,
                    22 => lzxd::WindowSize::MB4,
                    23 => lzxd::WindowSize::MB8,
                    24 => lzxd::WindowSize::MB16,
                    25 => lzxd::WindowSize::MB32,
                    other => {
                        return Err(StagingError::Input(io::Error::other(format!(
                            "invalid cabinet LZX window: 0x{other:02x}"
                        ))));
                    }
                };
                Ok(Self::Lzx(window))
            }
            other => Err(StagingError::Input(io::Error::other(format!(
                "invalid cabinet compression type: 0x{other:04x}"
            )))),
        }
    }
}

struct CabinetFile {
    output: String,
    folder_offset: u64,
    size: u64,
}

struct CabinetFolder {
    first_data_block_offset: u32,
    num_data_blocks: u16,
    compression: Compression,
    files: Vec<CabinetFile>,
}

struct CabChecksum {
    value: u32,
    remainder: u32,
    remainder_shift: u32,
}

impl CabChecksum {
    /// Start an MS-CAB 32-bit XOR block checksum accumulator.
    fn new() -> Self {
        Self {
            value: 0,
            remainder: 0,
            remainder_shift: 0,
        }
    }

    /// Fold bytes in 4-byte little-endian words while preserving alignment across calls.
    fn update(&mut self, mut buf: &[u8]) {
        if self.remainder_shift != 0 {
            while !buf.is_empty() && self.remainder_shift != 0 {
                self.remainder |= u32::from(buf[0]) << self.remainder_shift;
                buf = &buf[1..];
                if self.remainder_shift == 24 {
                    self.value ^= self.remainder;
                    self.remainder = 0;
                    self.remainder_shift = 0;
                } else {
                    self.remainder_shift += 8;
                }
            }
        }
        let (chunks, tail) = buf.as_chunks::<4>();
        for &chunk in chunks {
            self.value ^= u32::from_le_bytes(chunk);
        }
        for &byte in tail {
            self.remainder |= u32::from(byte) << self.remainder_shift;
            self.remainder_shift += 8;
        }
    }

    /// Finalize the checksum with the MS-CAB trailing byte permutation.
    fn finish(&self) -> u32 {
        match self.remainder_shift {
            0 => self.value,
            8 => self.value ^ self.remainder,
            16 => self.value ^ (self.remainder >> 8) ^ ((self.remainder & 0xff) << 8),
            24 => {
                self.value
                    ^ (self.remainder >> 16)
                    ^ (self.remainder & 0xff00)
                    ^ ((self.remainder & 0xff) << 16)
            }
            _ => unreachable!("remainder_shift is always a multiple of 8 below 32"),
        }
    }
}

struct MsZipDecompressor {
    decompressor: flate2::Decompress,
    dictionary: Vec<u8>,
    out: Vec<u8>,
}

impl MsZipDecompressor {
    /// Allocate reusable deflate state and sliding-window buffers for one folder.
    fn new() -> Self {
        Self {
            decompressor: flate2::Decompress::new(false),
            dictionary: Vec::with_capacity(MAX_BLOCK_UNCOMPRESSED),
            out: vec![0u8; MAX_BLOCK_UNCOMPRESSED + 1],
        }
    }

    /// Inflate one CK-prefixed MSZIP block using the prior block tail as dictionary.
    fn decompress(&mut self, compressed: &[u8], uncompressed_size: usize) -> io::Result<&[u8]> {
        if compressed.len() < MSZIP_SIGNATURE.len() || compressed[..2] != MSZIP_SIGNATURE {
            return Err(io::Error::other(
                "MSZIP decompression failed: invalid block signature",
            ));
        }
        self.decompressor.reset(false);
        if !self.dictionary.is_empty() {
            self.decompressor
                .set_dictionary(&self.dictionary)
                .map_err(io::Error::other)?;
        }
        let target = &mut self.out[..uncompressed_size + 1];
        self.decompressor
            .decompress(&compressed[2..], target, flate2::FlushDecompress::Finish)
            .map_err(io::Error::other)?;
        let produced = self.decompressor.total_out();
        if produced != uncompressed_size as u64 {
            return Err(io::Error::other(format!(
                "MSZIP decompression failed: expected {uncompressed_size} bytes, got {produced}"
            )));
        }
        let block = &self.out[..uncompressed_size];
        if block.len() >= MAX_BLOCK_UNCOMPRESSED {
            self.dictionary.clear();
            self.dictionary
                .extend_from_slice(&block[block.len() - MAX_BLOCK_UNCOMPRESSED..]);
        } else {
            let total = self.dictionary.len() + block.len();
            if total > MAX_BLOCK_UNCOMPRESSED {
                self.dictionary.drain(..total - MAX_BLOCK_UNCOMPRESSED);
            }
            self.dictionary.extend_from_slice(block);
        }
        Ok(&self.out[..uncompressed_size])
    }
}

enum FolderDecompressor {
    None,
    MsZip(Box<MsZipDecompressor>),
    Lzx(Box<lzxd::Lzxd>),
}

impl FolderDecompressor {
    /// Construct a single-pass decompressor matching the folder compression method.
    fn new(compression: Compression) -> Self {
        match compression {
            Compression::None => Self::None,
            Compression::MsZip => Self::MsZip(Box::new(MsZipDecompressor::new())),
            Compression::Lzx(window) => Self::Lzx(Box::new(lzxd::Lzxd::new(window))),
        }
    }

    /// Decompress one CFDATA payload into a borrowed slice without extra block copies.
    fn decompress<'a>(
        &'a mut self,
        compressed: &'a [u8],
        uncompressed_size: usize,
    ) -> io::Result<&'a [u8]> {
        match self {
            Self::None => {
                if compressed.len() != uncompressed_size {
                    return Err(io::Error::other("uncompressed cabinet block size mismatch"));
                }
                Ok(compressed)
            }
            Self::MsZip(decompressor) => decompressor.decompress(compressed, uncompressed_size),
            Self::Lzx(decompressor) => decompressor
                .decompress_next(compressed, uncompressed_size)
                .map_err(io::Error::other),
        }
    }
}

fn u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Skip discarded metadata bytes in fixed chunks without allocating a reserve buffer.
fn skip_exact(reader: &mut impl Read, mut count: usize) -> io::Result<()> {
    let mut scratch = [0u8; 512];
    while count > 0 {
        let len = count.min(scratch.len());
        reader.read_exact(&mut scratch[..len])?;
        count -= len;
    }
    Ok(())
}

/// Read a null-terminated cabinet filename bounded by the MS-CAB string limit.
fn read_name(reader: &mut impl Read) -> io::Result<String> {
    let mut bytes = Vec::with_capacity(MAX_STRING_SIZE);
    let mut byte = [0u8; 1];
    loop {
        reader.read_exact(&mut byte)?;
        if byte[0] == 0 {
            break;
        }
        if bytes.len() == MAX_STRING_SIZE {
            return Err(io::Error::other(
                "cabinet string exceeds maximum length of 255 bytes",
            ));
        }
        bytes.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Parse bounded cabinet headers, folders, and member records without read-ahead buffering.
fn parse_metadata(
    source: &mut dyn ReadSeek,
    sink: &mut Sink<'_>,
    names: Option<&BTreeMap<String, (String, u64)>>,
    paths: Option<&BTreeMap<String, String>>,
) -> Result<(Vec<CabinetFolder>, u8), StagingError> {
    let available = sink
        .limits
        .max_metadata_bytes
        .saturating_sub(sink.budget.metadata);
    let remaining = Rc::new(Cell::new(available));
    let mut reader = MetadataReader {
        source,
        remaining: remaining.clone(),
    };
    let mut header = [0u8; HEADER_SIZE];
    reader
        .read_exact(&mut header)
        .map_err(StagingError::Input)?;
    if &header[..4] != CAB_SIGNATURE {
        return Err(StagingError::Input(io::Error::other(
            "invalid cabinet file signature",
        )));
    }
    if u32_le(&header, 8) > MAX_TOTAL_CAB_SIZE {
        return Err(StagingError::Input(io::Error::other(
            "cabinet total size field exceeds maximum",
        )));
    }
    let first_file_offset = u32_le(&header, 16);
    let minor_version = header[24];
    let major_version = header[25];
    if major_version > MAX_VERSION_MAJOR
        || (major_version == MAX_VERSION_MAJOR && minor_version > MAX_VERSION_MINOR)
    {
        return Err(StagingError::Input(io::Error::other(format!(
            "cabinet version {major_version}.{minor_version} is not supported"
        ))));
    }
    let num_folders = usize::from(u16_le(&header, 26));
    let num_files = usize::from(u16_le(&header, 28));
    let flags = u16_le(&header, 30);
    let cabinet_set_index = u16_le(&header, 34);
    if flags & (FLAG_PREV_CABINET | FLAG_NEXT_CABINET) != 0 || cabinet_set_index != 0 {
        return Err(StagingError::UnsupportedArchive {
            filename: "split cabinet".to_owned(),
        });
    }
    if num_folders > sink.limits.max_entries || num_files > sink.limits.max_entries {
        return Err(StagingError::Limit {
            resource: "cabinet members",
        });
    }
    let mut folder_reserve_size = 0usize;
    let mut data_reserve_size = 0u8;
    if flags & FLAG_RESERVE_PRESENT != 0 {
        let mut reserve_header = [0u8; 4];
        reader
            .read_exact(&mut reserve_header)
            .map_err(StagingError::Input)?;
        let header_reserve_size = usize::from(u16_le(&reserve_header, 0));
        folder_reserve_size = usize::from(reserve_header[2]);
        data_reserve_size = reserve_header[3];
        skip_exact(&mut reader, header_reserve_size).map_err(StagingError::Input)?;
    }

    let mut folders = Vec::with_capacity(num_folders);
    let mut folder_buf = vec![0u8; FOLDER_ENTRY_SIZE + folder_reserve_size];
    for _ in 0..num_folders {
        check_cancel(sink.cancel)?;
        reader
            .read_exact(&mut folder_buf)
            .map_err(StagingError::Input)?;
        folders.push(CabinetFolder {
            first_data_block_offset: u32_le(&folder_buf, 0),
            num_data_blocks: u16_le(&folder_buf, 4),
            compression: Compression::from_bits(u16_le(&folder_buf, 6))?,
            files: Vec::new(),
        });
    }

    reader
        .seek(SeekFrom::Start(u64::from(first_file_offset)))
        .map_err(StagingError::Input)?;
    let mut seen = BTreeSet::new();
    let mut file_buf = [0u8; FILE_ENTRY_SIZE];
    for _ in 0..num_files {
        check_cancel(sink.cancel)?;
        reader
            .read_exact(&mut file_buf)
            .map_err(StagingError::Input)?;
        let size = u64::from(u32_le(&file_buf, 0));
        let folder_offset = u64::from(u32_le(&file_buf, 4));
        let folder_index = usize::from(u16_le(&file_buf, 8));
        let name = read_name(&mut reader).map_err(StagingError::Input)?;
        let Some(folder) = folders.get_mut(folder_index) else {
            return Err(StagingError::Input(io::Error::other(
                "cabinet file folder index out of bounds",
            )));
        };
        if !seen.insert(name.clone()) {
            return Err(StagingError::Input(io::Error::other(
                "duplicate cabinet member",
            )));
        }
        let output = if let Some(names) = names {
            let (output, expected) = names.get(&name).ok_or_else(|| {
                StagingError::Input(io::Error::other("cabinet member has no MSI file record"))
            })?;
            if *expected != size {
                return Err(StagingError::Input(io::Error::other(
                    "MSI and cabinet sizes disagree",
                )));
            }
            output.clone()
        } else if let Some(paths) = paths {
            paths.get(&name).cloned().ok_or_else(|| {
                StagingError::Input(io::Error::other(
                    "cabinet member has no Burn manifest mapping",
                ))
            })?
        } else {
            name
        };
        components(&output, false, sink.limits)?;
        if size > sink.limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "expanded file bytes",
            });
        }
        sink.budget.entries = sink
            .budget
            .entries
            .checked_add(1)
            .filter(|count| *count <= sink.limits.max_entries)
            .ok_or(StagingError::Limit {
                resource: "archive entries",
            })?;
        folder.files.push(CabinetFile {
            output,
            folder_offset,
            size,
        });
    }

    let consumed = available - remaining.get();
    add(
        &mut sink.budget.metadata,
        consumed,
        sink.limits.max_metadata_bytes,
        "cabinet metadata bytes",
    )?;
    if names.is_some_and(|names| names.len() != seen.len()) {
        return Err(StagingError::Input(io::Error::other(
            "MSI file is missing from its cabinet",
        )));
    }
    if paths.is_some_and(|paths| paths.len() != seen.len()) {
        return Err(StagingError::Input(io::Error::other(
            "Burn manifest payload is missing from its cabinet",
        )));
    }
    Ok((folders, data_reserve_size))
}

/// Decode cabinet members with optional MSI identifiers mapped to their source-tree paths.
pub(super) fn extract<R: Read + Seek>(
    mut source: R,
    sink: &mut Sink<'_>,
    names: Option<&BTreeMap<String, (String, u64)>>,
) -> Result<(), StagingError> {
    extract_inner(&mut source, sink, names, None)
}

/// Extract every cabinet member through a manifest ID-to-output mapping.
pub(super) fn extract_paths<R: Read + Seek>(
    mut source: R,
    sink: &mut Sink<'_>,
    paths: &BTreeMap<String, String>,
) -> Result<(), StagingError> {
    extract_inner(&mut source, sink, None, Some(paths))
}

/// Decompress each cabinet folder once in sequence and index its members into the shared spool.
fn extract_inner(
    source: &mut dyn ReadSeek,
    sink: &mut Sink<'_>,
    names: Option<&BTreeMap<String, (String, u64)>>,
    paths: Option<&BTreeMap<String, String>>,
) -> Result<(), StagingError> {
    let (folders, data_reserve_size) = parse_metadata(source, sink, names, paths)?;
    let mut spool_pos = sink
        .decoded
        .file
        .stream_position()
        .map_err(StagingError::Input)?;
    let mut reader = BufReader::with_capacity(STREAM_BUFFER_BYTES, source);
    let mut writer = BufWriter::with_capacity(STREAM_BUFFER_BYTES, &mut sink.decoded.file);
    let mut compressed = Vec::new();
    let mut reserve = vec![0u8; usize::from(data_reserve_size)];
    let mut data_header = [0u8; DATA_HEADER_SIZE];

    for folder in folders {
        if folder.files.is_empty() {
            continue;
        }
        check_cancel(sink.cancel)?;
        reader
            .seek(SeekFrom::Start(u64::from(folder.first_data_block_offset)))
            .map_err(StagingError::Input)?;
        let mut decompressor = FolderDecompressor::new(folder.compression);
        let folder_base = spool_pos;
        let mut folder_len = 0u64;

        for block_index in 0..usize::from(folder.num_data_blocks) {
            check_cancel(sink.cancel)?;
            reader
                .read_exact(&mut data_header)
                .map_err(StagingError::Input)?;
            let checksum = u32_le(&data_header, 0);
            let compressed_size = usize::from(u16_le(&data_header, 4));
            let uncompressed_size = usize::from(u16_le(&data_header, 6));
            if uncompressed_size == 0 {
                return Err(StagingError::UnsupportedArchive {
                    filename: "split cabinet".to_owned(),
                });
            }
            if !matches!(folder.compression, Compression::None)
                && uncompressed_size > MAX_BLOCK_UNCOMPRESSED
            {
                return Err(StagingError::Input(io::Error::other(
                    "cabinet block exceeds 32 KiB",
                )));
            }
            if !reserve.is_empty() {
                reader
                    .read_exact(&mut reserve)
                    .map_err(StagingError::Input)?;
            }
            compressed.resize(compressed_size, 0);
            reader
                .read_exact(&mut compressed)
                .map_err(StagingError::Input)?;
            if checksum != 0 {
                let mut sum = CabChecksum::new();
                sum.update(&reserve);
                sum.update(&compressed);
                let actual =
                    sum.finish() ^ ((compressed_size as u32) | ((uncompressed_size as u32) << 16));
                if actual != checksum {
                    return Err(StagingError::Input(io::Error::other(format!(
                        "checksum error in cabinet block {block_index} (expected {checksum:08x}, actual {actual:08x})"
                    ))));
                }
            }
            add(
                &mut sink.budget.decoded,
                uncompressed_size as u64,
                sink.limits.max_total_bytes,
                "decoded installer bytes",
            )?;
            let plain = decompressor
                .decompress(&compressed, uncompressed_size)
                .map_err(StagingError::Input)?;
            writer.write_all(plain).map_err(StagingError::Input)?;
            folder_len =
                folder_len
                    .checked_add(uncompressed_size as u64)
                    .ok_or(StagingError::Limit {
                        resource: "decoded installer bytes",
                    })?;
            spool_pos =
                spool_pos
                    .checked_add(uncompressed_size as u64)
                    .ok_or(StagingError::Limit {
                        resource: "decoded installer bytes",
                    })?;
        }

        for file in folder.files {
            if file
                .folder_offset
                .checked_add(file.size)
                .is_none_or(|end| end > folder_len)
            {
                return Err(StagingError::Input(io::Error::other(
                    "cabinet member exceeds folder length",
                )));
            }
            let index = sink.decoded.entries.len();
            sink.decoded.offsets.push(folder_base + file.folder_offset);
            sink.decoded
                .entries
                .push((index, file.output, false, file.size));
        }
    }

    writer.flush().map_err(StagingError::Input)?;
    Ok(())
}

/// Extract a standalone cabinet using the same member collector as MSI embedded cabinets.
pub(super) fn prepare(
    file: File,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    let mut sink = Sink::new(parent, budget, limits, cancel)?;
    extract(file, &mut sink, None)?;
    Ok(sink.finish())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    struct CountingCursor {
        inner: io::Cursor<Vec<u8>>,
        bytes_read: usize,
    }

    impl CountingCursor {
        fn new(data: Vec<u8>) -> Self {
            Self {
                inner: io::Cursor::new(data),
                bytes_read: 0,
            }
        }
    }

    impl Read for CountingCursor {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = self.inner.read(buf)?;
            self.bytes_read += count;
            Ok(count)
        }
    }

    impl Seek for CountingCursor {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    fn read_decoded(decoded: &native::Decoded, name: &str) -> Vec<u8> {
        let (index, _, _, size) = decoded
            .entries
            .iter()
            .find(|(_, entry_name, _, _)| entry_name == name)
            .unwrap();
        let mut file = &decoded.file;
        file.seek(SeekFrom::Start(decoded.offsets[*index])).unwrap();
        let mut data = vec![0u8; usize::try_from(*size).unwrap()];
        file.read_exact(&mut data).unwrap();
        data
    }

    /// Build a single-folder MSZIP cabinet using flate2 for unit test fixtures.
    pub(in crate::staging) fn build_mszip_cabinet(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut payload = Vec::new();
        let mut file_records = Vec::with_capacity(entries.len());
        let mut file_table_size = 0usize;
        for &(name, content) in entries {
            let offset = payload.len();
            payload.extend_from_slice(content);
            file_records.push((name, content.len() as u32, offset as u32));
            file_table_size += FILE_ENTRY_SIZE + name.len() + 1;
        }

        let first_file_offset = HEADER_SIZE + FOLDER_ENTRY_SIZE;
        let first_data_offset = first_file_offset + file_table_size;
        let mut blocks = Vec::new();
        let mut num_blocks = 0u16;
        let mut dictionary = Vec::with_capacity(MAX_BLOCK_UNCOMPRESSED);
        let mut compressor = flate2::Compress::new(flate2::Compression::best(), false);

        for chunk in payload.chunks(MAX_BLOCK_UNCOMPRESSED) {
            compressor.reset();
            if !dictionary.is_empty() {
                compressor.set_dictionary(&dictionary).unwrap();
            }
            let mut block = Vec::with_capacity(0x10000);
            block.extend_from_slice(&MSZIP_SIGNATURE);
            let status = compressor
                .compress_vec(chunk, &mut block, flate2::FlushCompress::Finish)
                .unwrap();
            assert_eq!(status, flate2::Status::StreamEnd);
            let mut sum = CabChecksum::new();
            sum.update(&block);
            let checksum = sum.finish() ^ ((block.len() as u32) | ((chunk.len() as u32) << 16));
            blocks.extend_from_slice(&checksum.to_le_bytes());
            blocks.extend_from_slice(&(block.len() as u16).to_le_bytes());
            blocks.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
            blocks.extend_from_slice(&block);
            num_blocks = num_blocks.checked_add(1).unwrap();

            if chunk.len() >= MAX_BLOCK_UNCOMPRESSED {
                dictionary.clear();
                dictionary.extend_from_slice(&chunk[chunk.len() - MAX_BLOCK_UNCOMPRESSED..]);
            } else {
                let total = dictionary.len() + chunk.len();
                if total > MAX_BLOCK_UNCOMPRESSED {
                    dictionary.drain(..total - MAX_BLOCK_UNCOMPRESSED);
                }
                dictionary.extend_from_slice(chunk);
            }
        }

        let total_size = (first_data_offset + blocks.len()) as u32;
        let mut out = Vec::with_capacity(total_size as usize);
        out.extend_from_slice(CAB_SIGNATURE);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&total_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(first_file_offset as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.push(MAX_VERSION_MINOR);
        out.push(MAX_VERSION_MAJOR);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        out.extend_from_slice(&(first_data_offset as u32).to_le_bytes());
        out.extend_from_slice(&num_blocks.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());

        for (name, size, offset) in file_records {
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.push(0);
        }

        out.extend_from_slice(&blocks);
        out
    }

    fn build_raw_uncompressed_cabinet(
        flags: u16,
        set_index: u16,
        reserves: (&[u8], &[u8], &[u8]),
        files: &[(&str, u32, u32)],
        blocks: &[(u16, &[u8])],
        compute_checksum: bool,
    ) -> Vec<u8> {
        let (header_reserve, folder_reserve, data_reserve) = reserves;
        let mut out = vec![0u8; HEADER_SIZE];
        let mut reserve_extra = 0usize;
        if flags & FLAG_RESERVE_PRESENT != 0 {
            out.extend_from_slice(&(header_reserve.len() as u16).to_le_bytes());
            out.push(folder_reserve.len() as u8);
            out.push(data_reserve.len() as u8);
            out.extend_from_slice(header_reserve);
            reserve_extra = 4 + header_reserve.len();
        }
        let folder_entry_pos = out.len();
        out.extend_from_slice(&[0u8; FOLDER_ENTRY_SIZE]);
        if flags & FLAG_RESERVE_PRESENT != 0 {
            out.extend_from_slice(folder_reserve);
        }
        let first_file_offset = out.len() as u32;
        for &(name, size, offset) in files {
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.push(0);
        }
        let first_data_offset = out.len() as u32;
        for &(uncompressed_size, payload) in blocks {
            let checksum = if compute_checksum {
                let mut sum = CabChecksum::new();
                sum.update(data_reserve);
                sum.update(payload);
                sum.finish() ^ ((payload.len() as u32) | ((uncompressed_size as u32) << 16))
            } else {
                0
            };
            out.extend_from_slice(&checksum.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            out.extend_from_slice(&uncompressed_size.to_le_bytes());
            if flags & FLAG_RESERVE_PRESENT != 0 {
                out.extend_from_slice(data_reserve);
            }
            out.extend_from_slice(payload);
        }
        let total_size = out.len() as u32;
        out[..4].copy_from_slice(CAB_SIGNATURE);
        out[8..12].copy_from_slice(&total_size.to_le_bytes());
        out[16..20].copy_from_slice(&first_file_offset.to_le_bytes());
        out[24] = 3;
        out[25] = 1;
        out[26..28].copy_from_slice(&1u16.to_le_bytes());
        out[28..30].copy_from_slice(&(files.len() as u16).to_le_bytes());
        out[30..32].copy_from_slice(&flags.to_le_bytes());
        out[34..36].copy_from_slice(&set_index.to_le_bytes());
        debug_assert_eq!(folder_entry_pos, HEADER_SIZE + reserve_extra);
        out[folder_entry_pos..folder_entry_pos + 4]
            .copy_from_slice(&first_data_offset.to_le_bytes());
        out[folder_entry_pos + 4..folder_entry_pos + 6]
            .copy_from_slice(&(blocks.len() as u16).to_le_bytes());
        out[folder_entry_pos + 6..folder_entry_pos + 8].copy_from_slice(&0u16.to_le_bytes());
        out
    }

    fn extract_bytes(
        bytes: Vec<u8>,
        limits: StagingLimits,
        cancel: &CancellationToken,
    ) -> Result<(native::Decoded, usize), StagingError> {
        let parent = tempfile::tempdir().unwrap();
        let mut budget = Budget::default();
        let mut cursor = CountingCursor::new(bytes);
        let mut sink = Sink::new(parent.path(), &mut budget, &limits, cancel)?;
        extract(&mut cursor, &mut sink, None)?;
        Ok((sink.finish(), cursor.bytes_read))
    }

    #[test]
    fn cab_checksum_matches_spec_and_split_updates() {
        let cases: &[(&[u8], u32)] = &[
            (b"", 0),
            (b"\x0e\0\x0e\0Hello, world!\n", 0x7f2e_1a4c),
            (b"\x1d\0\x1d\0Hello, world!\nSee you later!\n", 0x3509_541a),
            (
                b"\x97\0\x97\0#include <stdio.h>\r\n\r\n\
                  void main(void)\r\n{\r\n    \
                  printf(\"Hello, world!\\n\");\r\n}\r\n\
                  #include <stdio.h>\r\n\r\n\
                  void main(void)\r\n{\r\n    \
                  printf(\"Welcome!\\n\");\r\n}\r\n\r\n",
                0x30a6_5abd,
            ),
        ];
        for &(data, expected) in cases {
            let mut sum = CabChecksum::new();
            sum.update(data);
            assert_eq!(sum.finish(), expected);

            for split in 0..=data.len() {
                let mut split_sum = CabChecksum::new();
                split_sum.update(&data[..split]);
                split_sum.update(&data[split..]);
                assert_eq!(split_sum.finish(), expected, "split={split}");
            }
        }
    }

    #[test]
    fn single_pass_streaming_reads_multi_file_mszip_folder_once() {
        let template = b"dokan-single-pass-mszip-dictionary-pattern-0123456789abcdef\n";
        let mut owned_entries = Vec::with_capacity(200);
        for index in 0..200 {
            let mut content = Vec::with_capacity(1536);
            let header = format!("entry-{index:03}:");
            while content.len() < 1400 + (index % 137) {
                content.extend_from_slice(header.as_bytes());
                content.extend_from_slice(template);
            }
            owned_entries.push((format!("file-{index:03}.txt"), content));
        }
        let borrowed: Vec<_> = owned_entries
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let cab_bytes = build_mszip_cabinet(&borrowed);
        let cab_len = cab_bytes.len();
        let (decoded, bytes_read) = extract_bytes(
            cab_bytes,
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(decoded.entries.len(), owned_entries.len());
        for (name, expected) in &owned_entries {
            assert_eq!(read_decoded(&decoded, name), *expected, "{name}");
        }
        assert!(
            bytes_read <= cab_len * 2,
            "expected single-pass read, got {bytes_read} bytes for {cab_len}-byte cabinet"
        );
    }

    #[test]
    fn extracts_uncompressed_and_lzx_and_reserved_and_edge_case_cabinets() {
        // Uncompressed multi-file multi-block cabinet.
        let uncomp = build_raw_uncompressed_cabinet(
            0,
            0,
            (&[], &[], &[]),
            &[("hi.txt", 6, 0), ("bye.txt", 8, 6), ("empty.txt", 0, 14)],
            &[(6, b"Hello,"), (8, b" world!\n")],
            true,
        );
        let (decoded, _) =
            extract_bytes(uncomp, StagingLimits::default(), &CancellationToken::new()).unwrap();
        assert_eq!(read_decoded(&decoded, "hi.txt"), b"Hello,");
        assert_eq!(read_decoded(&decoded, "bye.txt"), b" world!\n");
        assert_eq!(read_decoded(&decoded, "empty.txt"), b"");

        // Externally encoded MSZIP two-file cabinet fixture.
        let mszip_external: &[u8] = b"MSCF\0\0\0\0\x88\0\0\0\0\0\0\0\
            \x2c\0\0\0\0\0\0\0\x03\x01\x01\0\x02\0\0\0\x34\x12\0\0\
            \x5b\0\0\0\x01\0\x01\0\
            \x0e\0\0\0\0\0\0\0\0\0\x6c\x22\xe7\x59\x01\0hi.txt\0\
            \x0f\0\0\0\x0e\0\0\0\0\0\x6c\x22\xe7\x59\x01\0bye.txt\0\
            \0\0\0\0\x25\0\x1d\0CK\xf3H\xcd\xc9\xc9\xd7Q(\xcf/\xcaIQ\xe4\
            \nNMU\xa8\xcc/U\xc8I,I-R\xe4\x02\x00\x93\xfc\t\x91";
        let (decoded, _) = extract_bytes(
            mszip_external.to_vec(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(read_decoded(&decoded, "hi.txt"), b"Hello, world!\n");
        assert_eq!(read_decoded(&decoded, "bye.txt"), b"See you later!\n");

        // LZX two-file cabinet fixture (0x1303, 512 KiB window).
        let lzx: &[u8] = b"\x4d\x53\x43\x46\x00\x00\x00\x00\x97\x00\x00\x00\x00\x00\x00\
            \x00\x2c\x00\x00\x00\x00\x00\x00\x00\x03\x01\x01\x00\x02\x00\
            \x00\x00\x2d\x05\x00\x00\x5b\x00\x00\x00\x01\x00\x03\x13\x0f\
            \x00\x00\x00\x00\x00\x00\x00\x00\x00\x21\x53\x0d\xb2\x20\x00\
            \x68\x69\x2e\x74\x78\x74\x00\x10\x00\x00\x00\x0f\x00\x00\x00\
            \x00\x00\x21\x53\x0b\xb2\x20\x00\x62\x79\x65\x2e\x74\x78\x74\
            \x00\x5c\xef\x2a\xc7\x34\x00\x1f\x00\x5b\x80\x80\x8d\x00\x30\
            \xf0\x01\x10\x00\x00\x00\x01\x00\x00\x00\x01\x00\x00\x00\x48\
            \x65\x6c\x6c\x6f\x2c\x20\x77\x6f\x72\x6c\x64\x21\x0d\x0a\x53\
            \x65\x65\x20\x79\x6f\x75\x20\x6c\x61\x74\x65\x72\x21\x0d\x0a\
            \x00";
        let (decoded, _) = extract_bytes(
            lzx.to_vec(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(read_decoded(&decoded, "hi.txt"), b"Hello, world!\r\n");
        assert_eq!(read_decoded(&decoded, "bye.txt"), b"See you later!\r\n");

        // Reserved header, folder, and data bytes with valid checksum.
        let reserved = build_raw_uncompressed_cabinet(
            FLAG_RESERVE_PRESENT,
            0,
            (b"hdr-rsv", b"fld", b"dt1"),
            &[("r.txt", 5, 0)],
            &[(5, b"hello")],
            true,
        );
        let (decoded, _) = extract_bytes(
            reserved.clone(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(read_decoded(&decoded, "r.txt"), b"hello");
        let mut bad_checksum = reserved;
        let last = bad_checksum.len() - 1;
        bad_checksum[last] ^= 1;
        assert!(
            extract_bytes(
                bad_checksum,
                StagingLimits::default(),
                &CancellationToken::new()
            )
            .is_err()
        );

        // Out-of-order and overlapping CFFILE ranges within one folder.
        let overlap = build_raw_uncompressed_cabinet(
            0,
            0,
            (&[], &[], &[]),
            &[("tail.txt", 4, 4), ("full.txt", 8, 0), ("mid.txt", 4, 2)],
            &[(8, b"ABCDEFGH")],
            true,
        );
        let (decoded, _) =
            extract_bytes(overlap, StagingLimits::default(), &CancellationToken::new()).unwrap();
        assert_eq!(read_decoded(&decoded, "tail.txt"), b"EFGH");
        assert_eq!(read_decoded(&decoded, "full.txt"), b"ABCDEFGH");
        assert_eq!(read_decoded(&decoded, "mid.txt"), b"CDEF");

        // Reject split cabinet flags and non-zero cabinet set index.
        let split_flag = build_raw_uncompressed_cabinet(
            FLAG_NEXT_CABINET,
            0,
            (&[], &[], &[]),
            &[("a.txt", 1, 0)],
            &[(1, b"x")],
            true,
        );
        assert!(matches!(
            extract_bytes(
                split_flag,
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::UnsupportedArchive { .. })
        ));
        let split_index = build_raw_uncompressed_cabinet(
            0,
            1,
            (&[], &[], &[]),
            &[("a.txt", 1, 0)],
            &[(1, b"x")],
            true,
        );
        assert!(matches!(
            extract_bytes(
                split_index,
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::UnsupportedArchive { .. })
        ));

        // Reject zero uncompressed size block (split-block indicator).
        let zero_block = build_raw_uncompressed_cabinet(
            0,
            0,
            (&[], &[], &[]),
            &[("a.txt", 0, 0)],
            &[(0, b"")],
            true,
        );
        assert!(matches!(
            extract_bytes(
                zero_block,
                StagingLimits::default(),
                &CancellationToken::new()
            ),
            Err(StagingError::UnsupportedArchive { .. })
        ));

        // Reject member exceeding decoded folder length.
        let past_end = build_raw_uncompressed_cabinet(
            0,
            0,
            (&[], &[], &[]),
            &[("a.txt", 10, 0)],
            &[(4, b"abcd")],
            true,
        );
        assert!(
            extract_bytes(
                past_end,
                StagingLimits::default(),
                &CancellationToken::new()
            )
            .is_err()
        );

        // Enforce metadata limit, decoded-byte limit, and cancellation.
        let sample = build_raw_uncompressed_cabinet(
            0,
            0,
            (&[], &[], &[]),
            &[("a.txt", 5, 0)],
            &[(5, b"hello")],
            true,
        );
        let meta_limit = StagingLimits {
            max_metadata_bytes: 20,
            ..StagingLimits::default()
        };
        assert!(extract_bytes(sample.clone(), meta_limit, &CancellationToken::new()).is_err());
        let decoded_limit = StagingLimits {
            max_total_bytes: 4,
            ..StagingLimits::default()
        };
        assert!(matches!(
            extract_bytes(sample.clone(), decoded_limit, &CancellationToken::new()),
            Err(StagingError::Limit { .. })
        ));
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            extract_bytes(sample, StagingLimits::default(), &cancel),
            Err(StagingError::Cancelled)
        ));
    }
}
