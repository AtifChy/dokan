//! Cabinet payload decoding and shared indexed-spool collection for native installers.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::*;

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
        let mut buffer = [0; 64 * 1024];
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

fn extract_inner(
    source: &mut dyn ReadSeek,
    sink: &mut Sink<'_>,
    names: Option<&BTreeMap<String, (String, u64)>>,
    paths: Option<&BTreeMap<String, String>>,
) -> Result<(), StagingError> {
    let mut header = [0; 36];
    source
        .read_exact(&mut header)
        .map_err(StagingError::Input)?;
    source
        .seek(SeekFrom::Start(0))
        .map_err(StagingError::Input)?;
    let field = |offset| u16::from_le_bytes([header[offset], header[offset + 1]]);
    if field(30) & 3 != 0 {
        return Err(StagingError::UnsupportedArchive {
            filename: "split cabinet".to_owned(),
        });
    }
    if usize::from(field(26)) > sink.limits.max_entries
        || usize::from(field(28)) > sink.limits.max_entries
    {
        return Err(StagingError::Limit {
            resource: "cabinet members",
        });
    }
    let available = sink
        .limits
        .max_metadata_bytes
        .saturating_sub(sink.budget.metadata);
    let remaining = Rc::new(Cell::new(available));
    let mut archive = cab::Cabinet::new(MetadataReader {
        source,
        remaining: remaining.clone(),
    })
    .map_err(StagingError::Input)?;
    add(
        &mut sink.budget.metadata,
        available - remaining.get(),
        sink.limits.max_metadata_bytes,
        "cabinet metadata bytes",
    )?;
    remaining.set(u64::MAX);
    if archive.cabinet_set_index() != 0 {
        return Err(StagingError::UnsupportedArchive {
            filename: "split cabinet".to_owned(),
        });
    }
    let mut members = Vec::new();
    for folder in archive.folder_entries() {
        for entry in folder.file_entries() {
            if members.len() >= sink.limits.max_entries {
                return Err(StagingError::Limit {
                    resource: "cabinet members",
                });
            }
            members.push((
                entry.name().to_owned(),
                u64::from(entry.uncompressed_size()),
            ));
        }
    }
    let mut seen = BTreeSet::new();
    for (name, size) in members {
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
            name.clone()
        };
        let mut input = archive.read_file(&name).map_err(StagingError::Input)?;
        sink.push(output, size, &mut input)?;
    }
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
