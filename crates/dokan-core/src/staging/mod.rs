//! Blocking ZIP/plain-file staging into one disposable private directory.
//! No activation, installation state, script execution or integration effects.

mod burn;
mod cabinet;
mod envelope;
mod format;
mod inno;
mod msi;
mod native;
mod nsis;
mod output;
mod path;
mod pe;
mod selection;
mod seven_zip;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use output::{copy_entry, create_directories, files_equal};
pub(crate) use path::windows_component_error;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zip::{
    CompressionMethod, ZipArchive,
    read::{ArchiveOffset, Config},
    result::ZipError,
};

use crate::{
    ArchiveExtraction, InstallPlan, RequiredCapability, UnverifiedReason, VerificationError,
    staging::path::{Paths, components, relative},
    verify_reader,
};

const STAGING_PREFIX: &str = ".dokan-stage-";
const PARALLEL_MIN_FILES: usize = 32;
const SMALL_FILE_THRESHOLD: u64 = 1024 * 1024;
const MAX_WRITE_WORKERS: usize = 8;
const WRITE_QUEUE_CAPACITY: usize = 32;

#[derive(Debug, Clone, Copy)]
pub struct StagingLimits {
    pub max_artifacts: usize,
    /// Maximum LZMA/XZ decoder, ZIP PPMd model and Zstd window memory in KiB.
    pub max_decoder_memory_kib: u32,
    pub max_input_bytes: u64,
    pub max_total_input_bytes: u64,
    pub max_metadata_bytes: u64,
    /// Across all archives, including entries excluded by extract_dir.
    pub max_entries: usize,
    /// Includes implicit parent directories across the complete output.
    pub max_output_nodes: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_path_bytes: usize,
    pub max_total_path_bytes: usize,
    pub max_path_depth: usize,
}

pub(crate) const DEFAULT_MAX_ARTIFACTS: usize = 64;
pub(crate) const DEFAULT_MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const DEFAULT_MAX_ENTRIES: usize = 100_000;
pub(crate) const DEFAULT_MAX_OUTPUT_NODES: usize = 200_000;
pub(crate) const DEFAULT_MAX_PATH_BYTES: usize = 1024;
pub(crate) const DEFAULT_MAX_TOTAL_PATH_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const DEFAULT_MAX_PATH_DEPTH: usize = 32;

impl Default for StagingLimits {
    fn default() -> Self {
        Self {
            max_artifacts: DEFAULT_MAX_ARTIFACTS,
            max_decoder_memory_kib: 128 * 1024,
            max_input_bytes: 4 * 1024 * 1024 * 1024,
            max_total_input_bytes: 16 * 1024 * 1024 * 1024,
            max_metadata_bytes: DEFAULT_MAX_METADATA_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_output_nodes: DEFAULT_MAX_OUTPUT_NODES,
            max_file_bytes: 4 * 1024 * 1024 * 1024,
            max_total_bytes: 8 * 1024 * 1024 * 1024,
            max_path_bytes: DEFAULT_MAX_PATH_BYTES,
            max_total_path_bytes: DEFAULT_MAX_TOTAL_PATH_BYTES,
            max_path_depth: DEFAULT_MAX_PATH_DEPTH,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingReport {
    pub archives: usize,
    pub files: usize,
    pub directories: usize,
    pub bytes: u64,
    pub unverified_artifacts: Vec<(usize, UnverifiedReason)>,
    /// Staging does not execute these; the installer must still handle them.
    pub required_capabilities: Vec<RequiredCapability>,
}

#[derive(Debug)]
pub struct StagedPackage {
    directory: TempDir,
    report: StagingReport,
}

impl StagedPackage {
    pub fn path(&self) -> &Path {
        self.directory.path()
    }
    pub fn report(&self) -> &StagingReport {
        &self.report
    }
    /// Transfers temporary ownership, without activating or persisting anything.
    pub fn into_temp_dir(self) -> TempDir {
        self.directory
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    #[error("Inno installer uses external slices")]
    InnoExternalSlices,
    #[error("Inno member '{name}' uses split slices")]
    InnoSplitMember { name: String },
    #[error("Inno member '{name}' is encrypted")]
    InnoEncryptedMember { name: String },
    #[error("Inno member '{name}' has reparse attributes")]
    InnoReparseMember { name: String },
    #[error("Inno decoding failed: {0}")]
    Inno(#[source] ::inno::error::InnoError),
    #[error("7z decoding failed: {0}")]
    SevenZip(#[source] sevenz_rust2::Error),
    #[error("staging cancelled")]
    Cancelled,
    #[error("staging input count {actual} differs from planned count {expected}")]
    InputCount { actual: usize, expected: usize },
    #[error("staging limit exceeded: {resource}")]
    Limit { resource: &'static str },
    #[error("unsafe staging path '{name}': {reason}")]
    UnsafePath { name: String, reason: &'static str },
    #[error("staging destination collision: '{name}'")]
    Collision { name: String },
    #[error("unsupported archive '{filename}'")]
    UnsupportedArchive { filename: String },
    #[error("unsupported ZIP: {reason}")]
    UnsupportedZip { reason: &'static str },
    #[error("{field} has {actual} values but only {archives} extracted archives")]
    ExtractionCount {
        field: &'static str,
        actual: usize,
        archives: usize,
    },
    #[error("extract_dir '{name}' was not a directory in artifact {artifact}")]
    MissingExtractDir { artifact: usize, name: String },
    #[error("input filesystem operation failed: {0}")]
    Input(#[source] io::Error),
    #[error("artifact {artifact} failed integrity checking: {source}")]
    Verification {
        artifact: usize,
        #[source]
        source: VerificationError,
    },
    #[error("artifact {artifact} has an invalid ZIP: {source}")]
    Zip {
        artifact: usize,
        #[source]
        source: ZipError,
    },
    #[error("artifact {artifact} entry {entry} decompressed to an unexpected size")]
    SizeMismatch { artifact: usize, entry: usize },
    #[error("cannot {operation} staging path '{}': {source}", dunce::simplified(path).display())]
    Output {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

struct Entry {
    index: usize,
    relative: PathBuf,
    directory: bool,
    duplicate: bool,
    size: u64,
}

enum Content {
    File(File),
    Zip(ZipArchive<io::BufReader<File>>),
    Indexed { file: File, offsets: Vec<u64> },
}

struct Prepared {
    index: usize,
    content: Content,
    entries: Vec<Entry>,
}

#[derive(Default)]
struct Budget {
    input: u64,
    decoded: u64,
    metadata: u64,
    entries: usize,
    path_bytes: usize,
    expanded: u64,
}

fn add(
    value: &mut u64,
    count: u64,
    maximum: u64,
    resource: &'static str,
) -> Result<(), StagingError> {
    *value = value
        .checked_add(count)
        .filter(|&v| v <= maximum)
        .ok_or(StagingError::Limit { resource })?;
    Ok(())
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), StagingError> {
    if cancel.is_cancelled() {
        Err(StagingError::Cancelled)
    } else {
        Ok(())
    }
}

fn output_error(operation: &'static str, path: &Path, source: io::Error) -> StagingError {
    StagingError::Output {
        operation,
        path: path.to_owned(),
        source,
    }
}

fn directory(path: &Path) -> Result<(), StagingError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| output_error("inspect directory", path, source))?;

    if !metadata.is_dir() || crate::fs_checks::is_link(&metadata) {
        return Err(StagingError::UnsafePath {
            name: path.to_string_lossy().into_owned(),
            reason: "expected an ordinary owned directory",
        });
    }

    Ok(())
}

struct CancellableReader<'a> {
    file: &'a mut File,
    cancel: &'a CancellationToken,
}

impl Read for CancellableReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("staging cancelled"));
        }
        self.file.read(buffer)
    }
}

/// Inputs are open ordinary files in plan URL order. They are reverified against
/// the current plan, rewound, and held open throughout staging. Callers must keep
/// their bytes stable and bound blocking workers. Every failure drops our fresh
/// TempDir; existing installations, cache blobs and input files are never edited.
pub fn stage_package(
    plan: &InstallPlan<'_>,
    inputs: Vec<File>,
    parent: &Path,
    limits: StagingLimits,
    cancel: &CancellationToken,
) -> Result<StagedPackage, StagingError> {
    stage_inner(plan, inputs, parent, limits, cancel, None)
}

/// Stage helper-selected formats through the common admission and materialization path.
pub(crate) fn stage_hook_archive(
    mut input: File,
    filename: &str,
    parent: &Path,
    extract_dir: Option<&str>,
    format: HookArchiveFormat,
    limits: StagingLimits,
    cancel: &CancellationToken,
) -> Result<StagedPackage, StagingError> {
    check_cancel(cancel)?;
    let metadata = input.metadata().map_err(StagingError::Input)?;
    if !metadata.is_file() {
        return Err(StagingError::UnsafePath {
            name: "archive".to_owned(),
            reason: "input must be an ordinary file",
        });
    }
    if metadata.len() > limits.max_input_bytes {
        return Err(StagingError::Limit {
            resource: "input bytes per artifact",
        });
    }
    let mut signature = [0u8; 6];
    let signature_len = usize::try_from(metadata.len().min(signature.len() as u64))
        .expect("signature length is bounded by its array");
    input
        .read_exact(&mut signature[..signature_len])
        .map_err(StagingError::Input)?;
    input
        .seek(SeekFrom::Start(0))
        .map_err(StagingError::Input)?;
    let is_zip = signature_len >= 4
        && matches!(
            &signature[..4],
            b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x07\x08"
        );
    let is_cabinet = signature_len >= 4 && &signature[..4] == b"MSCF";
    let is_seven_zip = signature_len >= 6 && &signature == b"7z\xBC\xAF'\x1C";
    if is_zip && !matches!(format, HookArchiveFormat::Zip | HookArchiveFormat::SevenZip) {
        return Err(StagingError::UnsupportedArchive {
            filename: filename.to_owned(),
        });
    }
    if format == HookArchiveFormat::Zip && !is_zip {
        return Err(StagingError::UnsupportedArchive {
            filename: "ZIP archive bytes required".to_owned(),
        });
    }
    let mut budget = Budget::default();
    add(
        &mut budget.input,
        metadata.len(),
        limits.max_total_input_bytes,
        "total input bytes",
    )?;
    directory(parent)?;
    let parent = parent.canonicalize().map_err(StagingError::Input)?;
    input
        .seek(SeekFrom::Start(0))
        .map_err(StagingError::Input)?;
    let extraction = ArchiveExtraction {
        extract_dir: extract_dir.filter(|value| !value.is_empty()),
        extract_to: None,
    };
    let zip_start = if is_zip {
        Some(0)
    } else if format == HookArchiveFormat::SevenZip && signature.starts_with(b"MZ") {
        envelope::sfx_start(&mut input)?
    } else {
        None
    };
    if let Some(start) = zip_start {
        let mut archive = open_zip(input, 0, &mut budget, &limits, start)?;
        let mut paths = Paths::default();
        let entries = prepare_zip(
            &mut archive,
            0,
            ZipExtraction {
                extraction,
                allow_symlink_files: format == HookArchiveFormat::Zip,
            },
            &mut paths,
            &mut budget,
            &limits,
            cancel,
        )?;
        return materialize_prepared(
            vec![Prepared {
                index: 0,
                content: Content::Zip(archive),
                entries,
            }],
            &parent,
            limits,
            cancel,
            MaterializeOptions {
                archives: 1,
                paths,
                unverified_artifacts: Vec::new(),
                required_capabilities: Vec::new(),
                log_completion: false,
            },
        );
    }
    let (decoded, selector) = match format {
        HookArchiveFormat::SevenZip => {
            let decoded = if is_cabinet {
                cabinet::prepare(input, &parent, &mut budget, &limits, cancel)?
            } else if !is_seven_zip
                && let Ok(native @ (format::Format::Tar(_) | format::Format::Stream(_))) =
                    format::classify(filename)
            {
                native::prepare(
                    input,
                    filename,
                    native,
                    &parent,
                    &mut budget,
                    &limits,
                    cancel,
                )?
            } else {
                seven_zip::prepare(input, &parent, &mut budget, &limits, cancel)?
            };
            (decoded, extraction.extract_dir.map(str::to_owned))
        }
        HookArchiveFormat::Msi => {
            let filenames = [];
            let decoded = msi::prepare(
                input,
                &[],
                &filenames,
                &parent,
                &mut budget,
                &limits,
                cancel,
            )?;
            let selector = msi_selector(&decoded.entries, extract_dir)?;
            (decoded, selector)
        }
        HookArchiveFormat::Inno => {
            let decoded = inno::prepare(input, &parent, &mut budget, &limits, cancel)?;
            (decoded, Some(inno_selector(extract_dir)))
        }
        HookArchiveFormat::Burn => (
            burn::prepare(input, &parent, &mut budget, &limits, cancel)?,
            None,
        ),
        HookArchiveFormat::Zip => unreachable!("ZIP archives are handled above"),
    };
    let mut paths = Paths::default();
    let entries = selection::prepare(
        decoded.entries.into_iter().map(Ok),
        if format == HookArchiveFormat::Burn {
            selection::Source::Burn
        } else {
            selection::Source::Archive(0)
        },
        ArchiveExtraction {
            extract_dir: selector.as_deref(),
            extract_to: None,
        },
        &mut paths,
        &mut budget,
        &limits,
        cancel,
    )?;
    materialize_prepared(
        vec![Prepared {
            index: 0,
            content: Content::Indexed {
                file: decoded.file,
                offsets: decoded.offsets,
            },
            entries,
        }],
        &parent,
        limits,
        cancel,
        MaterializeOptions {
            archives: 1,
            paths,
            unverified_artifacts: Vec::new(),
            required_capabilities: Vec::new(),
            log_completion: false,
        },
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HookArchiveFormat {
    Zip,
    SevenZip,
    Msi,
    Inno,
    Burn,
}

/// Stage internal verified owners while retaining cleanup guards until extraction settles.
pub(crate) fn stage_owned(
    plan: &InstallPlan<'_>,
    inputs: Vec<crate::owned_artifact::OwnedArtifact>,
    parent: &Path,
    limits: StagingLimits,
    cancel: &CancellationToken,
) -> Result<StagedPackage, StagingError> {
    if inputs.len() != plan.downloads.len() {
        return Err(StagingError::InputCount {
            actual: inputs.len(),
            expected: plan.downloads.len(),
        });
    }
    let mut owners = Vec::new();
    let mut guards = Vec::new();
    let mut proofs = Vec::new();
    let mut files = Vec::new();
    for (input, artifact) in inputs.into_iter().zip(&plan.downloads) {
        if !input.matches(&artifact.verification)
            || input.file.metadata().map_err(StagingError::Input)?.len()
                != input.verification.bytes_processed()
        {
            return Err(StagingError::Input(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "owned artifact requirement or length changed",
            )));
        }
        owners.push(input.temporary);
        guards.push(input.guard);
        proofs.push(input.verification);
        files.push(input.file);
    }
    tracing::debug!(
        bytes_reused = proofs
            .iter()
            .map(crate::VerificationOutcome::bytes_processed)
            .sum::<u64>(),
        bytes_hashed = 0u64,
        "Staging retained artifact proofs"
    );
    let result = stage_inner(plan, files, parent, limits, cancel, Some(&proofs));
    drop(owners);
    drop(guards);
    result
}

/// Validate the MSI SourceDir root and wrap any non-empty extract_dir selector inside it.
fn msi_selector(
    entries: &[(usize, String, bool, u64)],
    extract_dir: Option<&str>,
) -> Result<Option<String>, StagingError> {
    if entries
        .iter()
        .any(|(_, name, _, _)| name != "SourceDir" && !name.starts_with("SourceDir/"))
    {
        return Err(StagingError::Input(io::Error::other(
            "invalid MSI source tree",
        )));
    }
    let extract_dir = extract_dir.filter(|value| !value.is_empty());
    if entries.is_empty() && extract_dir.is_none() {
        return Ok(None);
    }
    Ok(Some(match extract_dir {
        Some(value) => format!("SourceDir/{value}"),
        None => "SourceDir".to_owned(),
    }))
}

/// Resolve an Inno extract_dir relative to {app} unless it already starts with a constant.
fn inno_selector(extract_dir: Option<&str>) -> String {
    match extract_dir.filter(|value| !value.is_empty()) {
        Some(value) if value.starts_with('{') => value.to_owned(),
        Some(value) => format!("{{app}}/{value}"),
        None => "{app}".to_owned(),
    }
}

/// Share all extraction validation between arbitrary files and owned verified inputs.
fn stage_inner(
    plan: &InstallPlan<'_>,
    inputs: Vec<File>,
    parent: &Path,
    limits: StagingLimits,
    cancel: &CancellationToken,
    proofs: Option<&[crate::VerificationOutcome]>,
) -> Result<StagedPackage, StagingError> {
    let _span = tracing::info_span!("package_stage", package = %plan.name).entered();
    tracing::info!(artifacts = inputs.len(), "Staging package");
    check_cancel(cancel)?;
    if inputs.len() != plan.downloads.len() {
        return Err(StagingError::InputCount {
            actual: inputs.len(),
            expected: plan.downloads.len(),
        });
    }
    if inputs.len() > limits.max_artifacts {
        return Err(StagingError::Limit {
            resource: "input artifacts",
        });
    }
    let formats = plan
        .downloads
        .iter()
        .map(|artifact| {
            if plan.extraction.innosetup
                && artifact
                    .source
                    .filename()
                    .to_ascii_lowercase()
                    .ends_with(".exe")
            {
                Ok(format::Format::Inno)
            } else {
                format::classify(artifact.source.filename())
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let archives = formats
        .iter()
        .filter(|format| !matches!(format, format::Format::File))
        .count();
    for (field, actual) in [
        ("extract_dir", plan.extraction.extract_dir.len()),
        ("extract_to", plan.extraction.extract_to.len()),
    ] {
        if actual > archives {
            return Err(StagingError::ExtractionCount {
                field,
                actual,
                archives,
            });
        }
    }
    let mut prepared = Vec::new();
    let mut paths = Paths::default();
    let mut budget = Budget::default();
    let mut unverified = Vec::new();
    let mut archive_index = 0;
    let mut verified = Vec::new();
    for (index, mut file) in inputs.into_iter().enumerate() {
        check_cancel(cancel)?;
        let metadata = file.metadata().map_err(StagingError::Input)?;
        if !metadata.is_file() {
            return Err(StagingError::UnsafePath {
                name: format!("artifact {index}"),
                reason: "input must be an ordinary file",
            });
        }
        if metadata.len() > limits.max_input_bytes {
            return Err(StagingError::Limit {
                resource: "input bytes per artifact",
            });
        }
        add(
            &mut budget.input,
            metadata.len(),
            limits.max_total_input_bytes,
            "total input bytes",
        )?;
        file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
        let result = if let Some(proofs) = proofs {
            Ok(proofs[index].clone())
        } else {
            verify_reader(
                &mut CancellableReader {
                    file: &mut file,
                    cancel,
                },
                &plan.downloads[index].verification,
                limits.max_input_bytes,
            )
        };
        check_cancel(cancel)?;
        let outcome = result.map_err(|source| StagingError::Verification {
            artifact: index,
            source,
        })?;
        if let Some(reason) = plan.downloads[index].verification.unverified_reason() {
            unverified.push((index, reason))
        }
        file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
        verified.push((file, outcome));
    }
    let has_msi = formats.iter().any(|f| matches!(f, format::Format::Msi));
    let sources = if has_msi {
        verified
            .iter()
            .map(|(file, _)| file.try_clone().map_err(StagingError::Input))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let filenames: Vec<_> = if has_msi {
        plan.downloads
            .iter()
            .map(|artifact| artifact.source.filename())
            .collect()
    } else {
        Vec::new()
    };
    for (index, ((mut file, outcome), &format)) in verified.into_iter().zip(&formats).enumerate() {
        check_cancel(cancel)?;
        file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
        let zip_start = match format {
            format::Format::Zip => Some(0),
            format::Format::SevenZip => envelope::sfx_start(&mut file)?,
            _ => None,
        };
        if let Some(start) = zip_start {
            let mut archive = open_zip(file, index, &mut budget, &limits, start)?;
            let entries = prepare_zip(
                &mut archive,
                index,
                ZipExtraction {
                    extraction: plan.extraction.for_archive(archive_index),
                    allow_symlink_files: false,
                },
                &mut paths,
                &mut budget,
                &limits,
                cancel,
            )?;
            tracing::debug!(selected = entries.len(), "ZIP layout admitted");
            archive_index += 1;
            prepared.push(Prepared {
                index,
                content: Content::Zip(archive),
                entries,
            });
        } else if !matches!(format, format::Format::File) {
            let decoded = if matches!(format, format::Format::SevenZip) {
                seven_zip::prepare(file, parent, &mut budget, &limits, cancel)?
            } else if matches!(format, format::Format::Cabinet) {
                cabinet::prepare(file, parent, &mut budget, &limits, cancel)?
            } else if matches!(format, format::Format::Inno) {
                inno::prepare(file, parent, &mut budget, &limits, cancel)?
            } else if matches!(format, format::Format::Msi) {
                msi::prepare(
                    file,
                    &sources,
                    &filenames,
                    parent,
                    &mut budget,
                    &limits,
                    cancel,
                )?
            } else {
                native::prepare(
                    file,
                    plan.downloads[index].source.filename(),
                    format,
                    parent,
                    &mut budget,
                    &limits,
                    cancel,
                )?
            };
            let extraction = plan.extraction.for_archive(archive_index);
            let wrapped_extract_dir = match format {
                format::Format::Inno => Some(inno_selector(extraction.extract_dir)),
                format::Format::Msi => msi_selector(&decoded.entries, extraction.extract_dir)?,
                _ => None,
            };
            let extraction = match wrapped_extract_dir.as_deref() {
                Some(selector) => ArchiveExtraction {
                    extract_dir: Some(selector),
                    extract_to: extraction.extract_to,
                },
                None => extraction,
            };
            let entries = selection::prepare(
                decoded.entries.into_iter().map(Ok),
                selection::Source::Archive(index),
                extraction,
                &mut paths,
                &mut budget,
                &limits,
                cancel,
            )?;
            archive_index += 1;
            prepared.push(Prepared {
                index,
                content: Content::Indexed {
                    file: decoded.file,
                    offsets: decoded.offsets,
                },
                entries,
            });
        } else {
            let name = plan.downloads[index].source.filename();
            budget.path_bytes = budget
                .path_bytes
                .checked_add(name.len())
                .filter(|&n| n <= limits.max_total_path_bytes)
                .ok_or(StagingError::Limit {
                    resource: "total entry path bytes",
                })?;
            let parts = components(name, false, &limits)?;
            let duplicate = paths.insert(&parts, false, &limits)?;
            if outcome.bytes_processed() > limits.max_file_bytes {
                return Err(StagingError::Limit {
                    resource: "expanded file bytes",
                });
            }
            add(
                &mut budget.expanded,
                outcome.bytes_processed(),
                limits.max_total_bytes,
                "expanded bytes",
            )?;
            prepared.push(Prepared {
                index,
                content: Content::File(file),
                entries: vec![Entry {
                    index: 0,
                    relative: relative(&parts),
                    directory: false,
                    duplicate,
                    size: outcome.bytes_processed(),
                }],
            });
        }
    }
    materialize_prepared(
        prepared,
        parent,
        limits,
        cancel,
        MaterializeOptions {
            archives,
            paths,
            unverified_artifacts: unverified,
            required_capabilities: plan.required_capabilities.clone(),
            log_completion: true,
        },
    )
}

struct MaterializeOptions {
    archives: usize,
    paths: Paths,
    unverified_artifacts: Vec<(usize, UnverifiedReason)>,
    required_capabilities: Vec<RequiredCapability>,
    log_completion: bool,
}

/// Materialize one entry directly into its destination file or compare a duplicate entry.
#[expect(
    clippy::too_many_arguments,
    reason = "shares entry metadata, staging report, limits, and scratch buffer"
)]
fn write_entry_sync(
    content: &mut Content,
    artifact: usize,
    entry: &Entry,
    destination: &Path,
    stage_root: &Path,
    report: &mut StagingReport,
    limits: &StagingLimits,
    cancel: &CancellationToken,
    copy_buffer: &mut [u8],
) -> Result<(), StagingError> {
    if entry.duplicate {
        let mut duplicate = tempfile::tempfile_in(stage_root).map_err(StagingError::Input)?;
        let mut duplicate_report = StagingReport {
            archives: 0,
            files: 0,
            directories: 0,
            bytes: 0,
            unverified_artifacts: Vec::new(),
            required_capabilities: Vec::new(),
        };
        read_into_writer(
            content,
            artifact,
            entry,
            destination,
            &mut duplicate,
            &mut duplicate_report,
            limits,
            cancel,
            copy_buffer,
        )?;
        duplicate
            .seek(SeekFrom::Start(0))
            .map_err(StagingError::Input)?;
        let mut existing = File::open(destination)
            .map_err(|source| output_error("open duplicate file", destination, source))?;
        if !files_equal(&mut duplicate, &mut existing, cancel)? {
            return Err(StagingError::Collision {
                name: entry.relative.display().to_string(),
            });
        }
        return Ok(());
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|source| output_error("create file", destination, source))?;
    read_into_writer(
        content,
        artifact,
        entry,
        destination,
        &mut output,
        report,
        limits,
        cancel,
        copy_buffer,
    )?;
    report.files += 1;
    Ok(())
}

/// Stream one prepared entry from its backing reader into any bounded writer.
#[expect(
    clippy::too_many_arguments,
    reason = "shares entry metadata, staging report, limits, and scratch buffer"
)]
fn read_into_writer(
    content: &mut Content,
    artifact: usize,
    entry: &Entry,
    destination: &Path,
    output: &mut impl Write,
    report: &mut StagingReport,
    limits: &StagingLimits,
    cancel: &CancellationToken,
    copy_buffer: &mut [u8],
) -> Result<(), StagingError> {
    match content {
        Content::File(file) => {
            file.seek(SeekFrom::Start(0)).map_err(StagingError::Input)?;
            copy_entry(
                file,
                output,
                entry,
                artifact,
                destination,
                report,
                limits,
                cancel,
                copy_buffer,
            )
        }
        Content::Indexed { file, offsets } => {
            file.seek(SeekFrom::Start(offsets[entry.index]))
                .map_err(StagingError::Input)?;
            copy_entry(
                &mut file.take(entry.size),
                output,
                entry,
                artifact,
                destination,
                report,
                limits,
                cancel,
                copy_buffer,
            )
        }
        Content::Zip(archive) => {
            let mut input = archive
                .by_index(entry.index)
                .map_err(|source| StagingError::Zip { artifact, source })?;
            copy_entry(
                &mut input,
                output,
                entry,
                artifact,
                destination,
                report,
                limits,
                cancel,
                copy_buffer,
            )
        }
    }
}

/// Materialize all admitted entries through one create-new output path.
fn materialize_prepared(
    prepared: Vec<Prepared>,
    parent: &Path,
    limits: StagingLimits,
    cancel: &CancellationToken,
    options: MaterializeOptions,
) -> Result<StagedPackage, StagingError> {
    use std::{
        collections::HashSet,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
    };

    check_cancel(cancel)?;
    directory(parent)?;
    let parent = parent.canonicalize().map_err(StagingError::Input)?;
    let stage = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(&parent)
        .map_err(|source| output_error("create stage in", &parent, source))?;
    let mut report = StagingReport {
        archives: options.archives,
        files: 0,
        directories: options.paths.directory_count(),
        bytes: 0,
        unverified_artifacts: options.unverified_artifacts,
        required_capabilities: options.required_capabilities,
    };
    let mut created_dirs = HashSet::new();
    let mut copy_buffer = vec![0u8; 64 * 1024];
    let mut total_files = 0usize;
    let mut duplicate_paths = HashSet::new();
    for item in &prepared {
        for entry in &item.entries {
            if entry.directory {
                continue;
            }
            if entry.duplicate {
                duplicate_paths.insert(entry.relative.clone());
            } else {
                total_files += 1;
            }
        }
    }

    if total_files >= PARALLEL_MIN_FILES {
        let workers =
            std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, MAX_WRITE_WORKERS));
        tracing::debug!(files = total_files, workers, "Materializing staged files");
        let (tx, rx) = mpsc::sync_channel::<(PathBuf, Vec<u8>)>(WRITE_QUEUE_CAPACITY);
        let receiver = Mutex::new(Some(rx));
        let first_error = Mutex::new(None::<StagingError>);
        let stop = AtomicBool::new(false);

        let record_stop = |err: Option<StagingError>| {
            if let Some(err) = err {
                let mut slot = first_error.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(err);
                }
            }
            stop.store(true, Ordering::Release);
            let mut guard = receiver.lock().unwrap_or_else(|e| e.into_inner());
            let _ = guard.take();
        };

        let producer_result = std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        if cancel.is_cancelled() || stop.load(Ordering::Acquire) {
                            record_stop(None);
                            break;
                        }
                        let item = {
                            let guard = receiver.lock().unwrap_or_else(|e| e.into_inner());
                            let Some(rx) = guard.as_ref() else {
                                break;
                            };
                            match rx.recv() {
                                Ok(item) => item,
                                Err(_) => break,
                            }
                        };
                        if cancel.is_cancelled() || stop.load(Ordering::Acquire) {
                            record_stop(None);
                            break;
                        }
                        let (destination, data) = item;
                        let result = OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&destination)
                            .map_err(|source| output_error("create file", &destination, source))
                            .and_then(|mut output| {
                                output.write_all(&data).map_err(|source| {
                                    output_error("write file", &destination, source)
                                })
                            });
                        if let Err(err) = result {
                            record_stop(Some(err));
                            break;
                        }
                    }
                });
            }

            let run = (|| -> Result<(), StagingError> {
                for mut item in prepared {
                    for entry in item.entries {
                        check_cancel(cancel)?;
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let destination = stage.path().join(&entry.relative);
                        create_directories(
                            stage.path(),
                            if entry.directory {
                                &entry.relative
                            } else {
                                entry.relative.parent().unwrap_or(Path::new(""))
                            },
                            &mut created_dirs,
                        )?;
                        if entry.directory {
                            continue;
                        }
                        if !entry.duplicate
                            && !duplicate_paths.contains(&entry.relative)
                            && entry.size <= SMALL_FILE_THRESHOLD
                        {
                            let mut data =
                                Vec::with_capacity(usize::try_from(entry.size).unwrap_or(0));
                            read_into_writer(
                                &mut item.content,
                                item.index,
                                &entry,
                                &destination,
                                &mut data,
                                &mut report,
                                &limits,
                                cancel,
                                &mut copy_buffer,
                            )?;
                            if tx.send((destination, data)).is_err() {
                                break;
                            }
                            report.files += 1;
                        } else {
                            write_entry_sync(
                                &mut item.content,
                                item.index,
                                &entry,
                                &destination,
                                stage.path(),
                                &mut report,
                                &limits,
                                cancel,
                                &mut copy_buffer,
                            )?;
                        }
                    }
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                }
                Ok(())
            })();
            tracing::debug!(files = report.files, "Staged file decompression finished");
            drop(tx);
            if run.is_err() {
                record_stop(None);
            }
            run
        });

        producer_result?;
        if let Some(err) = first_error.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(err);
        }
    } else {
        for mut item in prepared {
            for entry in item.entries {
                check_cancel(cancel)?;
                let destination = stage.path().join(&entry.relative);
                create_directories(
                    stage.path(),
                    if entry.directory {
                        &entry.relative
                    } else {
                        entry.relative.parent().unwrap_or(Path::new(""))
                    },
                    &mut created_dirs,
                )?;
                if entry.directory {
                    continue;
                }
                write_entry_sync(
                    &mut item.content,
                    item.index,
                    &entry,
                    &destination,
                    stage.path(),
                    &mut report,
                    &limits,
                    cancel,
                    &mut copy_buffer,
                )?;
            }
        }
    }
    check_cancel(cancel)?;
    if options.log_completion {
        tracing::info!(
            files = report.files,
            bytes = report.bytes,
            archives = report.archives,
            "Package staged"
        );
    }
    Ok(StagedPackage {
        directory: stage,
        report,
    })
}

/// Open ZIP bytes only after bounded envelope inspection and header consistency checks.
fn open_zip(
    mut file: File,
    artifact: usize,
    budget: &mut Budget,
    limits: &StagingLimits,
    start: u64,
) -> Result<ZipArchive<io::BufReader<File>>, StagingError> {
    let envelope = envelope::inspect(&mut file, limits, start)?;
    tracing::debug!(entries = envelope.entries, "ZIP envelope inspected");
    add(
        &mut budget.metadata,
        envelope.metadata_bytes,
        limits.max_metadata_bytes,
        "total ZIP directory bytes",
    )?;
    budget.entries = budget
        .entries
        .checked_add(envelope.entries)
        .filter(|&n| n <= limits.max_entries)
        .ok_or(StagingError::Limit {
            resource: "total archive entries",
        })?;
    let mut archive = ZipArchive::with_config(
        Config {
            archive_offset: ArchiveOffset::Known(0),
        },
        io::BufReader::with_capacity(64 * 1024, file),
    )
    .map_err(|source| StagingError::Zip { artifact, source })?;
    tracing::debug!(entries = archive.len(), "ZIP central directory indexed");
    if archive.len() != envelope.entries
        || archive.central_directory_start() != envelope.central_start
    {
        return Err(StagingError::UnsupportedZip {
            reason: "ZIP index disagrees with bounded envelope",
        });
    }
    archive
        .validate_header_consistency()
        .map_err(|source| StagingError::Zip { artifact, source })?;
    tracing::debug!(entries = archive.len(), "ZIP local headers validated");
    Ok(archive)
}

/// Directories bypass file copying, so verify their raw DEFLATE stream here.
fn verify_empty_directory(
    archive: &mut ZipArchive<io::BufReader<File>>,
    artifact: usize,
    index: usize,
    cancel: &CancellationToken,
) -> Result<(), StagingError> {
    let invalid = StagingError::UnsupportedZip {
        reason: "invalid compressed ZIP directory",
    };
    let mut raw = archive
        .by_index_raw(index)
        .map_err(|source| StagingError::Zip { artifact, source })?;
    let mut decoder = flate2::Decompress::new(false);
    let mut buffer = [0; 4096];
    loop {
        check_cancel(cancel)?;
        let n = raw.read(&mut buffer).map_err(StagingError::Input)?;
        if n == 0 {
            return Err(invalid);
        }
        let before = decoder.total_in();
        let status = decoder.decompress(&buffer[..n], &mut [0], flate2::FlushDecompress::None);
        if decoder.total_out() != 0 || decoder.total_in() - before != n as u64 {
            return Err(invalid);
        }
        match status {
            Ok(flate2::Status::StreamEnd) if decoder.total_in() == raw.compressed_size() => {
                return Ok(());
            }
            Ok(flate2::Status::Ok) => {}
            _ => return Err(invalid),
        }
    }
}

/// Check attacker-controlled dictionary and model sizes before zip opens a decoder.
fn check_zip_memory(
    archive: &mut ZipArchive<io::BufReader<File>>,
    artifact: usize,
    index: usize,
    method: CompressionMethod,
    limit: u32,
) -> Result<(), StagingError> {
    let mut raw = archive
        .by_index_raw(index)
        .map_err(|source| StagingError::Zip { artifact, source })?;
    let needed = match method {
        CompressionMethod::Lzma => {
            let mut header = [0; 9];
            raw.read_exact(&mut header).map_err(StagingError::Input)?;
            if header[2..4] != [5, 0] {
                return Err(StagingError::UnsupportedZip {
                    reason: "invalid LZMA properties",
                });
            }
            lzma_rust2::lzma_get_memory_usage_by_props(
                u32::from_le_bytes(header[5..9].try_into().unwrap()),
                header[4],
            )
            .map_err(StagingError::Input)?
        }
        CompressionMethod::Ppmd => {
            let mut header = [0; 2];
            raw.read_exact(&mut header).map_err(StagingError::Input)?;
            // APPNOTE 5.13: bits 4..11 store the model size in MiB minus one.
            (u32::from((u16::from_le_bytes(header) >> 4) & 0xff) + 1) * 1024
        }
        _ => return Ok(()),
    };
    if needed > limit {
        return Err(StagingError::Limit {
            resource: "ZIP decoder memory",
        });
    }
    Ok(())
}

/// Only Expand-ZipArchive copies Unix link payloads as ordinary file bytes.
struct ZipExtraction<'a> {
    extraction: ArchiveExtraction<'a>,
    allow_symlink_files: bool,
}

/// Validate ZIP-specific entry kinds before handing names to common layout admission.
fn prepare_zip(
    archive: &mut ZipArchive<io::BufReader<File>>,
    artifact: usize,
    zip_extraction: ZipExtraction<'_>,
    paths: &mut Paths,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<Vec<Entry>, StagingError> {
    let ZipExtraction {
        extraction,
        allow_symlink_files,
    } = zip_extraction;
    let entries = (0..archive.len()).map(|index| {
        let file = archive
            .by_index_data(index)
            .map_err(|source| StagingError::Zip { artifact, source })?;
        if file.encrypted() {
            return Err(StagingError::UnsupportedZip {
                reason: "encrypted ZIP entries are not supported",
            });
        }
        let method = file.compression();
        if !matches!(
            method,
            CompressionMethod::Stored
                | CompressionMethod::Deflated
                | CompressionMethod::Deflate64
                | CompressionMethod::Bzip2
                | CompressionMethod::Lzma
                | CompressionMethod::Ppmd
        ) {
            return Err(StagingError::UnsupportedZip {
                reason: "unsupported compression method",
            });
        }
        let directory = file.is_dir();
        let kind = file.unix_mode().unwrap_or(0) & 0o170000;
        let symlink_file =
            allow_symlink_files && file.is_symlink() && kind == 0o120000 && !directory;
        if (file.is_symlink() && !symlink_file)
            || file.external_attributes() & 0x400 != 0
            || (!matches!(kind, 0 | 0o040000 | 0o100000) && !symlink_file)
            || (kind == 0o040000 && !directory)
            || (kind == 0o100000 && directory)
        {
            return Err(StagingError::UnsupportedZip {
                reason: "links, reparse points and special files are not supported",
            });
        }
        let compressed_dir = directory && file.compressed_size() != 0;
        if directory
            && (file.size() != 0
                || file.crc32() != 0
                || (compressed_dir && file.compression() != CompressionMethod::Deflated))
        {
            return Err(StagingError::UnsupportedZip {
                reason: "directory entry contains data",
            });
        }
        let name = file
            .name()
            .map_err(|source| StagingError::Zip { artifact, source })?;
        let entry = (index, name.into_owned(), directory, file.size());
        if compressed_dir {
            verify_empty_directory(archive, artifact, index, cancel)?;
        } else if matches!(method, CompressionMethod::Lzma | CompressionMethod::Ppmd) {
            check_zip_memory(
                archive,
                artifact,
                index,
                method,
                limits.max_decoder_memory_kib,
            )?;
        }
        Ok(entry)
    });
    selection::prepare(
        entries,
        selection::Source::Archive(artifact),
        extraction,
        paths,
        budget,
        limits,
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_during_copy_stops_before_the_next_chunk_is_written() {
        struct CancelAfterRead(CancellationToken);
        impl Read for CancelAfterRead {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                buffer.fill(b'x');
                self.0.cancel();
                Ok(buffer.len())
            }
        }
        let cancel = CancellationToken::new();
        let mut input = CancelAfterRead(cancel.clone());
        let mut output = tempfile::tempfile().unwrap();
        let entry = Entry {
            index: 0,
            relative: PathBuf::from("test"),
            directory: false,
            duplicate: false,
            size: 1_000_000,
        };
        let mut report = StagingReport {
            archives: 0,
            files: 0,
            directories: 0,
            bytes: 0,
            unverified_artifacts: vec![],
            required_capabilities: vec![],
        };
        let mut buffer = [0; 64 * 1024];
        let result = copy_entry(
            &mut input,
            &mut output,
            &entry,
            0,
            Path::new("test"),
            &mut report,
            &StagingLimits::default(),
            &cancel,
            &mut buffer,
        );
        assert!(matches!(result, Err(StagingError::Cancelled)));
        assert!(output.metadata().unwrap().len() <= 64 * 1024);
    }

    #[test]
    fn parallel_zip_staging_handles_nested_dirs_duplicates_and_large_files() {
        use sha2::{Digest, Sha256};

        let mut buffer = io::Cursor::new(Vec::new());
        let mut expected = std::collections::BTreeMap::new();
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for index in 0..70 {
                let name = format!("pkg/sub{}/file-{index}.txt", index % 5);
                let body = format!("payload-{index}-{}", "x".repeat(index));
                writer.start_file(&name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
                expected.insert(name, body.into_bytes());
            }
            let large_name = "pkg/large.bin";
            let large_body = vec![b'z'; usize::try_from(SMALL_FILE_THRESHOLD).unwrap() + 128];
            writer.start_file(large_name, options).unwrap();
            writer.write_all(&large_body).unwrap();
            expected.insert(large_name.to_owned(), large_body);
            writer.finish().unwrap();
        }
        let mut dup_buffer = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut dup_buffer);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let dup_name = "pkg/sub0/file-0.txt";
            writer.start_file(dup_name, options).unwrap();
            writer.write_all(expected.get(dup_name).unwrap()).unwrap();
            writer.finish().unwrap();
        }
        let zip_bytes = buffer.into_inner();
        let dup_bytes = dup_buffer.into_inner();
        let hash = hex::encode(Sha256::digest(&zip_bytes));
        let dup_hash = hex::encode(Sha256::digest(&dup_bytes));
        let manifest_json = serde_json::json!({
            "version": "1.0.0",
            "url": [
                "https://example.test/parallel.zip",
                "https://example.test/dup.zip"
            ],
            "hash": [hash, dup_hash],
            "extract_dir": ["pkg", "pkg"],
        });
        let loaded = crate::LoadedManifest::from_slice(
            "parallel",
            &serde_json::to_vec(&manifest_json).unwrap(),
        )
        .unwrap();
        let plan = loaded
            .plan_with_policy(crate::Architecture::X64, crate::VerificationPolicy::Check)
            .unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut input = tempfile::tempfile_in(work.path()).unwrap();
        input.write_all(&zip_bytes).unwrap();
        let mut dup_input = tempfile::tempfile_in(work.path()).unwrap();
        dup_input.write_all(&dup_bytes).unwrap();
        let staged = stage_package(
            &plan,
            vec![input, dup_input],
            work.path(),
            StagingLimits::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(staged.report().files, 71);
        for (zip_path, bytes) in expected {
            let relative = zip_path.strip_prefix("pkg/").unwrap();
            assert_eq!(fs::read(staged.path().join(relative)).unwrap(), bytes);
        }
    }

    #[test]
    fn parallel_zip_staging_stops_when_cancelled() {
        let mut buffer = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for index in 0..64 {
                writer
                    .start_file(format!("dir/file-{index}.txt"), options)
                    .unwrap();
                writer.write_all(b"data").unwrap();
            }
            writer.finish().unwrap();
        }
        let manifest_json = serde_json::json!({
            "version": "1.0.0",
            "url": "https://example.test/cancel.zip",
        });
        let loaded = crate::LoadedManifest::from_slice(
            "cancel",
            &serde_json::to_vec(&manifest_json).unwrap(),
        )
        .unwrap();
        let plan = loaded
            .plan_with_policy(crate::Architecture::X64, crate::VerificationPolicy::Skip)
            .unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut input = tempfile::tempfile_in(work.path()).unwrap();
        input.write_all(&buffer.into_inner()).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = stage_package(
            &plan,
            vec![input],
            work.path(),
            StagingLimits::default(),
            &cancel,
        );
        assert!(matches!(result, Err(StagingError::Cancelled)));
    }

    #[test]
    fn cancelled_verification_reader_returns_a_non_interrupted_error() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut file = tempfile::tempfile().unwrap();
        let error = CancellableReader {
            file: &mut file,
            cancel: &cancel,
        }
        .read(&mut [0; 1])
        .unwrap_err();
        // verify_reader retries Interrupted; using that kind here would spin.
        assert_ne!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn hook_archive_format_admission_matches_zip_signature() {
        let work = tempfile::tempdir().unwrap();
        let zip_path = work.path().join("archive.zip");
        let mut buffer = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            writer
                .start_file("payload.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"payload").unwrap();
            writer.finish().unwrap();
        }
        fs::write(&zip_path, buffer.into_inner()).unwrap();

        for format in [HookArchiveFormat::Inno, HookArchiveFormat::Burn] {
            let input = File::open(&zip_path).unwrap();
            assert!(
                stage_hook_archive(
                    input,
                    "archive.exe",
                    work.path(),
                    None,
                    format,
                    StagingLimits::default(),
                    &CancellationToken::new(),
                )
                .is_err(),
                "{format:?} must reject ZIP bytes"
            );
        }

        for format in [HookArchiveFormat::SevenZip, HookArchiveFormat::Zip] {
            let input = File::open(&zip_path).unwrap();
            assert!(
                stage_hook_archive(
                    input,
                    "archive.zip",
                    work.path(),
                    None,
                    format,
                    StagingLimits::default(),
                    &CancellationToken::new(),
                )
                .is_ok(),
                "{format:?} must accept ZIP bytes"
            );
        }
    }
}
