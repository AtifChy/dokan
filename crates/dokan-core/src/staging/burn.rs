//! Bounded reader and payload mapper for contiguous WiX Burn v2 bundles.
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

use super::*;

const BURN_MAGIC: u32 = 0x00f1_4300;
const BURN_VERSION: u32 = 2;
const BURN_SECTION_SIZE: usize = 56;
const BURN_NAMESPACE: &[u8] = b"http://schemas.microsoft.com/wix/2008/Burn";
const MAX_SECTIONS: u64 = 16;
const MAX_MANIFEST_DEPTH: usize = 64;
const MAX_CERTIFICATE_RECORDS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Envelope {
    pub ux: Range,
    pub attached: Option<Range>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Range {
    pub offset: u64,
    pub size: u64,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported WiX Burn PE envelope",
    )
}

fn read_at(file: &mut File, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Admit at most seven zero bytes before an aligned PE certificate boundary.
fn zero_padding(file: &mut File, start: u64, end: u64) -> io::Result<bool> {
    let Some(length @ 0..=7) = end.checked_sub(start) else {
        return Ok(false);
    };
    let mut padding = [0; 7];
    let bytes = &mut padding[..length as usize];
    read_at(file, start, bytes)?;
    Ok(bytes.iter().all(|byte| *byte == 0))
}

/// Validate aligned WIN_CERTIFICATE records without interpreting their contents.
fn validate_certificate(file: &mut File, range: Range, file_size: u64) -> io::Result<()> {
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

/// Read only the section table and fixed Burn record, validating every file range.
pub(super) fn inspect(file: &mut File) -> io::Result<Envelope> {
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
    let sections = u64::from(u16_at(&nt, 6));
    let optional_size = u64::from(u16_at(&nt, 20));
    let table = nt_end.checked_add(optional_size).ok_or_else(invalid)?;
    let table_size = sections.checked_mul(40).ok_or_else(invalid)?;
    let section_table_end = table.checked_add(table_size).ok_or_else(invalid)?;
    if sections == 0
        || sections > MAX_SECTIONS
        || optional_size > 4096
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
    if optional.len() < security_directory + 8 {
        return Err(invalid());
    }
    let outer_certificate = Range {
        offset: u64::from(u32_at(&optional, security_directory)),
        size: u64::from(u32_at(&optional, security_directory + 4)),
    };

    let mut wixburn = None;
    for index in 0..sections {
        let offset = table + index * 40;
        let mut header = [0; 40];
        read_at(file, offset, &mut header)?;
        if &header[..8] == b".wixburn" {
            if wixburn.is_some() {
                return Err(invalid());
            }
            wixburn = Some((
                u64::from(u32_at(&header, 16)),
                u64::from(u32_at(&header, 20)),
            ));
        }
    }
    let (section_size, section_offset) = wixburn.ok_or_else(invalid)?;
    if section_size < BURN_SECTION_SIZE as u64
        || section_offset
            .checked_add(BURN_SECTION_SIZE as u64)
            .is_none_or(|end| end > file_size)
    {
        return Err(invalid());
    }
    let mut data = [0; BURN_SECTION_SIZE];
    read_at(file, section_offset, &mut data)?;
    let stub_size = u64::from(u32_at(&data, 24));
    if section_offset < section_table_end
        || section_table_end > stub_size
        || section_offset
            .checked_add(section_size)
            .is_none_or(|end| end > stub_size || end > file_size)
    {
        return Err(invalid());
    }
    if u32_at(&data, 0) != BURN_MAGIC || u32_at(&data, 4) != BURN_VERSION || u32_at(&data, 40) != 1
    {
        return Err(invalid());
    }
    let saved_certificate = Range {
        offset: u64::from(u32_at(&data, 32)),
        size: u64::from(u32_at(&data, 36)),
    };
    let saved_present = saved_certificate.offset != 0 || saved_certificate.size != 0;
    let outer_present = outer_certificate.offset != 0 || outer_certificate.size != 0;
    if (saved_certificate.offset == 0) != (saved_certificate.size == 0)
        || (outer_certificate.offset == 0) != (outer_certificate.size == 0)
        || (saved_present && !outer_present)
    {
        return Err(invalid());
    }
    let ux_size = u64::from(u32_at(&data, 48));
    let count = u32_at(&data, 44);
    let attached_size = u64::from(u32_at(&data, 52));
    if !(count == 1 || count == 2)
        || ux_size < 36
        || (count == 1 && attached_size != 0)
        || (count == 2 && attached_size < 36)
    {
        return Err(invalid());
    }
    let ux_end = stub_size.checked_add(ux_size).ok_or_else(invalid)?;
    let attached_offset = if saved_present {
        let saved_end = saved_certificate
            .offset
            .checked_add(saved_certificate.size)
            .ok_or_else(invalid)?;
        if count != 2
            || saved_end > outer_certificate.offset
            || !zero_padding(file, ux_end, saved_certificate.offset)?
        {
            return Err(invalid());
        }
        validate_certificate(file, saved_certificate, file_size)?;
        saved_end
    } else {
        ux_end
    };
    let data_end = attached_offset
        .checked_add(attached_size)
        .ok_or_else(invalid)?;
    if outer_present {
        let outer_end = outer_certificate
            .offset
            .checked_add(outer_certificate.size)
            .ok_or_else(invalid)?;
        if outer_end != file_size || !zero_padding(file, data_end, outer_certificate.offset)? {
            return Err(invalid());
        }
        validate_certificate(file, outer_certificate, file_size)?;
    } else if data_end != file_size {
        return Err(invalid());
    }
    Ok(Envelope {
        ux: Range {
            offset: stub_size,
            size: ux_size,
        },
        attached: (count == 2).then_some(Range {
            offset: attached_offset,
            size: attached_size,
        }),
    })
}

struct RangeReader {
    file: File,
    start: u64,
    size: u64,
    position: u64,
}

impl RangeReader {
    fn new(file: &File, range: Range) -> io::Result<Self> {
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
                "seek outside Burn container",
            ));
        }
        self.position = position as u64;
        Ok(self.position)
    }
}

fn validate_cabinet_range(file: &mut File, range: Range) -> Result<(), StagingError> {
    let mut header = [0; 36];
    read_at(file, range.offset, &mut header).map_err(StagingError::Input)?;
    if &header[..4] != b"MSCF" || u64::from(u32_at(&header, 8)) != range.size {
        return Err(StagingError::Input(io::Error::other(
            "invalid Burn cabinet range",
        )));
    }
    Ok(())
}

#[derive(Default)]
struct ManifestState {
    stack: Vec<String>,
    namespace_ok: bool,
    ux_payloads: BTreeMap<String, String>,
    attached_payloads: BTreeMap<String, String>,
    root_seen: bool,
}

struct PayloadMappings {
    ux: BTreeMap<String, String>,
    attached: BTreeMap<String, String>,
}

/// Admit elements and collect bounded mappings from the UX and attached declarations.
fn parse_element(
    event: quick_xml::events::BytesStart<'_>,
    empty: bool,
    decoder: quick_xml::encoding::Decoder,
    state: &mut ManifestState,
    limits: &StagingLimits,
) -> Result<(), StagingError> {
    if event.name().as_ref().contains(&b':') {
        return Err(StagingError::Input(io::Error::other(
            "prefixed Burn XML elements are unsupported",
        )));
    }
    let name = std::str::from_utf8(event.local_name().as_ref())
        .map_err(|_| StagingError::Input(io::Error::other("invalid Burn XML name")))?
        .to_owned();
    if state.stack.is_empty() {
        if state.root_seen || name != "BurnManifest" {
            return Err(StagingError::Input(io::Error::other(
                "invalid Burn manifest root",
            )));
        }
        state.root_seen = true;
    }
    for attribute in event.attributes() {
        let attribute = attribute.map_err(|error| StagingError::Input(io::Error::other(error)))?;
        if attribute.key.as_ref().starts_with(b"xmlns") {
            let value = attribute
                .decode_and_unescape_value(decoder)
                .map_err(|error| StagingError::Input(io::Error::other(error)))?;
            if attribute.key.as_ref() != b"xmlns" || value.as_bytes() != BURN_NAMESPACE {
                return Err(StagingError::Input(io::Error::other(
                    "unsupported Burn XML namespace declaration",
                )));
            }
            if state.stack.is_empty() {
                state.namespace_ok = true;
            }
        }
    }
    let ux_payload = name == "Payload" && state.stack.as_slice() == ["BurnManifest", "UX"];
    let attached_payload = name == "Payload" && state.stack.as_slice() == ["BurnManifest"];
    if ux_payload || attached_payload {
        let mut source = None;
        let mut destination = None;
        let mut packaging = None;
        for attribute in event.attributes() {
            let attribute =
                attribute.map_err(|error| StagingError::Input(io::Error::other(error)))?;
            let value = attribute
                .decode_and_unescape_value(decoder)
                .map_err(|error| StagingError::Input(io::Error::other(error)))?
                .into_owned();
            match attribute.key.as_ref() {
                b"SourcePath" => source = Some(value),
                b"FilePath" => destination = Some(value),
                b"Packaging" => packaging = Some(value),
                _ => {}
            }
        }
        let embedded = if ux_payload {
            true
        } else {
            match packaging.as_deref() {
                Some(value) if value.eq_ignore_ascii_case("embedded") => true,
                Some(value) if value.eq_ignore_ascii_case("external") => false,
                _ => {
                    return Err(StagingError::Input(io::Error::other(
                        "unsupported Burn payload packaging",
                    )));
                }
            }
        };
        if embedded {
            let label = if ux_payload { "UX" } else { "attached" };
            let source = source.ok_or_else(|| {
                StagingError::Input(io::Error::other(format!(
                    "Burn {label} payload has no SourcePath"
                )))
            })?;
            let destination = destination.ok_or_else(|| {
                StagingError::Input(io::Error::other(format!(
                    "Burn {label} payload has no FilePath"
                )))
            })?;
            if source == "0" || components(&source, false, limits)?.len() != 1 {
                return Err(StagingError::Input(io::Error::other(format!(
                    "invalid Burn {label} payload identifier"
                ))));
            }
            if state.ux_payloads.len() + state.attached_payloads.len() >= limits.max_entries {
                return Err(StagingError::Limit {
                    resource: "Burn manifest payloads",
                });
            }
            components(&destination, false, limits)?;
            let mappings = if ux_payload {
                &mut state.ux_payloads
            } else {
                &mut state.attached_payloads
            };
            if mappings.insert(source, destination).is_some() {
                return Err(StagingError::Input(io::Error::other(format!(
                    "duplicate Burn {label} payload identifier"
                ))));
            }
        }
    }
    if !empty {
        if state.stack.len() >= MAX_MANIFEST_DEPTH {
            return Err(StagingError::Limit {
                resource: "Burn manifest XML depth",
            });
        }
        state.stack.push(name);
    }
    Ok(())
}

/// Parse the declarative Burn manifest without resolving DTDs or custom entities.
fn parse_manifest(bytes: &[u8], limits: &StagingLimits) -> Result<PayloadMappings, StagingError> {
    if bytes.len() as u64 > limits.max_metadata_bytes {
        return Err(StagingError::Limit {
            resource: "Burn manifest bytes",
        });
    }
    let mut reader = quick_xml::Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut state = ManifestState::default();
    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|error| StagingError::Input(io::Error::other(error)))?
        {
            quick_xml::events::Event::Start(event) => {
                parse_element(event, false, reader.decoder(), &mut state, limits)?
            }
            quick_xml::events::Event::Empty(event) => {
                parse_element(event, true, reader.decoder(), &mut state, limits)?
            }
            quick_xml::events::Event::End(_) => {
                state
                    .stack
                    .pop()
                    .ok_or_else(|| StagingError::Input(io::Error::other("unbalanced Burn XML")))?;
            }
            quick_xml::events::Event::DocType(_) | quick_xml::events::Event::GeneralRef(_) => {
                return Err(StagingError::Input(io::Error::other(
                    "Burn XML DTDs and entities are unsupported",
                )));
            }
            quick_xml::events::Event::Text(text) => {
                if !text
                    .decode()
                    .map_err(|error| StagingError::Input(io::Error::other(error)))?
                    .trim()
                    .is_empty()
                {
                    return Err(StagingError::Input(io::Error::other(
                        "unexpected Burn XML text",
                    )));
                }
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !state.root_seen || !state.namespace_ok || !state.stack.is_empty() {
        return Err(StagingError::Input(io::Error::other(
            "invalid or unsupported Burn XML namespace/shape",
        )));
    }
    Ok(PayloadMappings {
        ux: state.ux_payloads,
        attached: state.attached_payloads,
    })
}

/// Decode and name the UX and attached cabinets in one shared spool.
pub(super) fn prepare(
    mut file: File,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    let envelope = inspect(&mut file).map_err(StagingError::Input)?;
    validate_cabinet_range(&mut file, envelope.ux)?;
    if let Some(attached) = envelope.attached {
        validate_cabinet_range(&mut file, attached)?;
    }
    let mut ux = RangeReader::new(&file, envelope.ux).map_err(StagingError::Input)?;
    let mut ux_sink = cabinet::Sink::new(parent, budget, limits, cancel)?;
    cabinet::extract(&mut ux, &mut ux_sink, None)?;
    let mut decoded = ux_sink.finish();
    let manifest = decoded
        .entries
        .iter()
        .find(|(_, name, _, _)| name == "0")
        .ok_or_else(|| {
            StagingError::Input(io::Error::other(
                "Burn UX cabinet is missing manifest member 0",
            ))
        })?;
    add(
        &mut budget.metadata,
        manifest.3,
        limits.max_metadata_bytes,
        "Burn manifest bytes",
    )?;
    let mut bytes = vec![
        0;
        usize::try_from(manifest.3).map_err(|_| StagingError::Limit {
            resource: "Burn manifest bytes",
        })?
    ];
    decoded
        .file
        .seek(SeekFrom::Start(decoded.offsets[manifest.0]))
        .map_err(StagingError::Input)?;
    decoded
        .file
        .read_exact(&mut bytes)
        .map_err(StagingError::Input)?;
    let mut mappings = parse_manifest(&bytes, limits)?;
    for (_, name, _, _) in &mut decoded.entries {
        if name == "0" {
            *name = "UX/manifest.xml".to_owned();
            continue;
        }
        let destination = mappings.ux.remove(name).ok_or_else(|| {
            StagingError::Input(io::Error::other(
                "Burn UX CAB member has no manifest mapping",
            ))
        })?;
        *name = format!("UX/{destination}");
    }
    if !mappings.ux.is_empty() {
        return Err(StagingError::Input(io::Error::other(
            "Burn manifest UX payload is missing from its cabinet",
        )));
    }
    if let Some(attached) = envelope.attached {
        let attached_paths = mappings
            .attached
            .into_iter()
            .map(|(id, path)| (id, format!("AttachedContainer/{path}")))
            .collect::<BTreeMap<_, _>>();
        let mut attached = RangeReader::new(&file, attached).map_err(StagingError::Input)?;
        let mut sink = cabinet::Sink::append(parent, decoded, budget, limits, cancel)?;
        cabinet::extract_paths(&mut attached, &mut sink, &attached_paths)?;
        decoded = sink.finish();
    } else if !mappings.attached.is_empty() {
        return Err(StagingError::Input(io::Error::other(
            "Burn manifest declares embedded payloads without an attached cabinet",
        )));
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};

    use super::*;

    fn put16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn fixture(count: u32, attached: u32) -> File {
        let stub = 512usize;
        let ux = 36usize;
        let bytes = stub + ux + attached as usize;
        let mut file = tempfile::tempfile().unwrap();
        file.set_len(bytes as u64).unwrap();
        let mut dos = [0; 64];
        dos[..2].copy_from_slice(b"MZ");
        put32(&mut dos, 60, 64);
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&dos).unwrap();
        let mut nt = [0; 24];
        nt[..4].copy_from_slice(b"PE\0\0");
        put16(&mut nt, 6, 1);
        put16(&mut nt, 20, 224);
        file.write_all(&nt).unwrap();
        let mut optional = [0; 224];
        put16(&mut optional, 0, 0x10b);
        file.write_all(&optional).unwrap();
        let mut section = [0; 40];
        section[..8].copy_from_slice(b".wixburn");
        put32(&mut section, 16, BURN_SECTION_SIZE as u32);
        put32(&mut section, 20, 400);
        file.write_all(&section).unwrap();
        let mut metadata = [0; BURN_SECTION_SIZE];
        put32(&mut metadata, 0, BURN_MAGIC);
        put32(&mut metadata, 4, BURN_VERSION);
        put32(&mut metadata, 24, stub as u32);
        put32(&mut metadata, 40, 1);
        put32(&mut metadata, 44, count);
        put32(&mut metadata, 48, ux as u32);
        put32(&mut metadata, 52, attached);
        file.seek(SeekFrom::Start(400)).unwrap();
        file.write_all(&metadata).unwrap();
        file
    }

    fn signed_fixture() -> File {
        let mut file = fixture(2, 36);
        file.set_len(624).unwrap();
        file.seek(SeekFrom::Start(400 + 48)).unwrap();
        file.write_all(&40u32.to_le_bytes()).unwrap();
        file.seek(SeekFrom::Start(400 + 32)).unwrap();
        file.write_all(&552u32.to_le_bytes()).unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.seek(SeekFrom::Start(400 + 52)).unwrap();
        file.write_all(&36u32.to_le_bytes()).unwrap();
        file.seek(SeekFrom::Start(512)).unwrap();
        file.write_all(&[0x41; 40]).unwrap();
        for offset in [552, 608] {
            write_certificate(&mut file, offset);
        }
        file.seek(SeekFrom::Start(88 + 128)).unwrap();
        file.write_all(&608u32.to_le_bytes()).unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file
    }

    /// Write a framed certificate with opaque test bytes and seven alignment bytes.
    fn write_certificate(file: &mut File, offset: u64) {
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&9u32.to_le_bytes()).unwrap();
        file.write_all(&0x0200u16.to_le_bytes()).unwrap();
        file.write_all(&2u16.to_le_bytes()).unwrap();
        file.write_all(&[0xaa, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    }

    #[test]
    fn reads_unsigned_contiguous_v2_container_ranges() {
        let result = inspect(&mut fixture(2, 36)).unwrap();
        assert_eq!(
            result.ux,
            Range {
                offset: 512,
                size: 36
            }
        );
        assert_eq!(
            result.attached,
            Some(Range {
                offset: 548,
                size: 36
            })
        );
    }

    #[test]
    fn rejects_container_ranges_outside_the_pe_file() {
        let mut file = fixture(2, 36);
        file.seek(SeekFrom::Start(400 + 52)).unwrap();
        file.write_all(&13u32.to_le_bytes()).unwrap();
        assert!(inspect(&mut file).is_err());
    }

    #[test]
    fn rejects_unsupported_container_count() {
        assert!(inspect(&mut fixture(3, 36)).is_err());
    }

    #[test]
    fn reads_signed_certificate_ranges_and_attached_start() {
        let result = inspect(&mut signed_fixture()).unwrap();
        assert_eq!(
            result.ux,
            Range {
                offset: 512,
                size: 40
            }
        );
        assert_eq!(
            result.attached,
            Some(Range {
                offset: 568,
                size: 36
            })
        );
    }

    #[test]
    fn accepts_outer_certificate_on_a_ux_only_bundle() {
        let mut file = fixture(1, 0);
        file.set_len(568).unwrap();
        write_certificate(&mut file, 552);
        file.seek(SeekFrom::Start(88 + 128)).unwrap();
        file.write_all(&552u32.to_le_bytes()).unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        let result = inspect(&mut file).unwrap();
        assert_eq!(
            result.ux,
            Range {
                offset: 512,
                size: 36
            }
        );
        assert_eq!(result.attached, None);
    }

    #[test]
    fn rejects_malformed_certificate_ranges_and_framing() {
        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(561)).unwrap();
        file.write_all(&[1]).unwrap();
        assert!(inspect(&mut file).is_err());

        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(400 + 32)).unwrap();
        file.write_all(&553u32.to_le_bytes()).unwrap();
        assert!(inspect(&mut file).is_err());

        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(400 + 36)).unwrap();
        file.write_all(&0u32.to_le_bytes()).unwrap();
        assert!(inspect(&mut file).is_err());

        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(604)).unwrap();
        file.write_all(&[1]).unwrap();
        assert!(inspect(&mut file).is_err());

        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(608)).unwrap();
        file.write_all(&0u32.to_le_bytes()).unwrap();
        assert!(inspect(&mut file).is_err());

        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(88 + 128)).unwrap();
        file.write_all(&600u32.to_le_bytes()).unwrap();
        assert!(inspect(&mut file).is_err());

        let mut file = signed_fixture();
        file.seek(SeekFrom::Start(88 + 128 + 4)).unwrap();
        file.write_all(&24u32.to_le_bytes()).unwrap();
        assert!(inspect(&mut file).is_err());
    }

    #[test]
    fn burn_manifest_maps_ux_ids_and_rejects_entities() {
        let limits = StagingLimits::default();
        let xml = br#"<BurnManifest xmlns="http://schemas.microsoft.com/wix/2008/Burn"><UX><Payload SourcePath="u1" FilePath="engine\host.exe" /></UX></BurnManifest>"#;
        assert_eq!(
            parse_manifest(xml, &limits).unwrap().ux.get("u1").unwrap(),
            "engine\\host.exe"
        );
        let entity = br#"<!DOCTYPE BurnManifest [<!ENTITY x "bad">]><BurnManifest xmlns="http://schemas.microsoft.com/wix/2008/Burn">&x;</BurnManifest>"#;
        assert!(parse_manifest(entity, &limits).is_err());
    }

    #[test]
    fn burn_manifest_scopes_attached_embedded_ids_and_omits_external_payloads() {
        let limits = StagingLimits::default();
        let xml = br#"<BurnManifest xmlns="http://schemas.microsoft.com/wix/2008/Burn"><UX><Payload SourcePath="u1" FilePath="engine.exe" /></UX><Payload SourcePath="a1" FilePath="packages\setup.msi" Packaging="embedded" /><Payload SourcePath="external" FilePath="external.msi" Packaging="external" /></BurnManifest>"#;
        let mappings = parse_manifest(xml, &limits).unwrap();
        assert_eq!(mappings.ux.get("u1").unwrap(), "engine.exe");
        assert_eq!(mappings.attached.get("a1").unwrap(), "packages\\setup.msi");
        assert!(!mappings.attached.contains_key("external"));
    }

    #[test]
    fn burn_ux_cab_uses_manifest_output_names() {
        let manifest = br#"<BurnManifest xmlns="http://schemas.microsoft.com/wix/2008/Burn"><UX><Payload SourcePath="u1" FilePath="engine\host.exe" /></UX></BurnManifest>"#;
        let entries: [(&str, &[u8]); 2] = [("0", manifest), ("u1", b"payload")];
        let mut builder = cab::CabinetBuilder::new();
        let folder = builder.add_folder(cab::CompressionType::MsZip);
        for (name, _) in entries {
            folder.add_file(name);
        }
        let mut writer = builder.build(io::Cursor::new(Vec::new())).unwrap();
        while let Some(mut member) = writer.next_file().unwrap() {
            let (_, content) = entries
                .iter()
                .find(|(name, _)| *name == member.file_name())
                .unwrap();
            member.write_all(content).unwrap();
        }
        let cabinet = writer.finish().unwrap().into_inner();

        let mut file = fixture(1, 0);
        file.set_len(512 + cabinet.len() as u64).unwrap();
        file.seek(SeekFrom::Start(512)).unwrap();
        file.write_all(&cabinet).unwrap();
        file.seek(SeekFrom::Start(400 + 48)).unwrap();
        file.write_all(&(cabinet.len() as u32).to_le_bytes())
            .unwrap();

        let parent = tempfile::tempdir().unwrap();
        let limits = StagingLimits::default();
        let mut budget = Budget::default();
        let decoded = prepare(
            file,
            parent.path(),
            &mut budget,
            &limits,
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(decoded.entries.len(), 2);
        assert_eq!(decoded.entries[0].1, "UX/manifest.xml");
        assert_eq!(decoded.entries[1].1, "UX/engine\\host.exe");
    }
}
