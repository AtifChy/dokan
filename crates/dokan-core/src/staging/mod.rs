//! Blocking ZIP/plain-file staging into one disposable private directory.
//! No activation, installation state, script execution or integration effects.

mod envelope;
mod path;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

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

#[derive(Debug, Clone, Copy)]
pub struct StagingLimits {
    pub max_artifacts: usize,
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

impl Default for StagingLimits {
    fn default() -> Self {
        Self {
            max_artifacts: 64,
            max_input_bytes: 4 * 1024 * 1024 * 1024,
            max_total_input_bytes: 16 * 1024 * 1024 * 1024,
            max_metadata_bytes: 16 * 1024 * 1024,
            max_entries: 10_000,
            max_output_nodes: 20_000,
            max_file_bytes: 4 * 1024 * 1024 * 1024,
            max_total_bytes: 8 * 1024 * 1024 * 1024,
            max_path_bytes: 1024,
            max_total_path_bytes: 16 * 1024 * 1024,
            max_path_depth: 32,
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
    #[error("Inno Setup extraction is not supported")]
    InnoSetup,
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
    size: u64,
}

enum Content {
    File(File),
    Zip(ZipArchive<File>),
}

struct Prepared {
    index: usize,
    content: Content,
    entries: Vec<Entry>,
}

#[derive(Default)]
struct Budget {
    input: u64,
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

    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };

    #[cfg(not(windows))]
    let link = metadata.file_type().is_symlink();

    if !metadata.is_dir() || link {
        return Err(StagingError::UnsafePath {
            name: path.to_string_lossy().into_owned(),
            reason: "expected an ordinary owned directory",
        });
    }

    Ok(())
}

fn is_zip(filename: &str) -> Result<bool, StagingError> {
    let name = filename.to_ascii_lowercase();
    if name.ends_with(".zip") {
        return Ok(true);
    }
    if [
        ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".zst", ".msi", ".cab", ".nupkg",
    ]
    .iter()
    .any(|ext| name.ends_with(ext))
    {
        return Err(StagingError::UnsupportedArchive {
            filename: filename.to_owned(),
        });
    }
    Ok(false)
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
    if plan.extraction.innosetup {
        return Err(StagingError::InnoSetup);
    }
    let formats = plan
        .downloads
        .iter()
        .map(|artifact| is_zip(artifact.source.filename()))
        .collect::<Result<Vec<_>, _>>()?;
    let archives = formats.iter().filter(|&&zip| zip).count();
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
    for (index, (mut file, &zip)) in inputs.into_iter().zip(&formats).enumerate() {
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
        if zip {
            let envelope = envelope::inspect(&mut file, &limits)?;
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
                file,
            )
            .map_err(|source| StagingError::Zip {
                artifact: index,
                source,
            })?;
            if archive.len() != envelope.entries
                || archive.central_directory_start() != envelope.central_start
            {
                return Err(StagingError::UnsupportedZip {
                    reason: "ZIP index disagrees with bounded envelope",
                });
            }
            archive
                .validate_header_consistency()
                .map_err(|source| StagingError::Zip {
                    artifact: index,
                    source,
                })?;
            let entries = prepare_zip(
                &archive,
                index,
                plan.extraction.for_archive(archive_index),
                &mut paths,
                &mut budget,
                &limits,
                cancel,
            )?;
            archive_index += 1;
            prepared.push(Prepared {
                index,
                content: Content::Zip(archive),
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
            paths.insert(&parts, false, &limits)?;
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
                    size: outcome.bytes_processed(),
                }],
            });
        }
    }
    check_cancel(cancel)?;
    directory(parent)?;
    let parent = parent.canonicalize().map_err(StagingError::Input)?;
    let stage = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(&parent)
        .map_err(|source| output_error("create stage in", &parent, source))?;
    let mut report = StagingReport {
        archives,
        files: 0,
        directories: paths.directory_count(),
        bytes: 0,
        unverified_artifacts: unverified,
        required_capabilities: plan.required_capabilities.clone(),
    };
    for mut prepared in prepared {
        for entry in prepared.entries {
            check_cancel(cancel)?;
            let destination = stage.path().join(&entry.relative);
            create_directories(
                stage.path(),
                if entry.directory {
                    &entry.relative
                } else {
                    entry.relative.parent().unwrap_or(Path::new(""))
                },
            )?;
            if entry.directory {
                continue;
            }
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)
                .map_err(|source| output_error("create file", &destination, source))?;
            match &mut prepared.content {
                Content::File(file) => copy_entry(
                    file,
                    &mut output,
                    &entry,
                    prepared.index,
                    &destination,
                    &mut report,
                    &limits,
                    cancel,
                )?,
                Content::Zip(archive) => {
                    let mut input =
                        archive
                            .by_index(entry.index)
                            .map_err(|source| StagingError::Zip {
                                artifact: prepared.index,
                                source,
                            })?;
                    copy_entry(
                        &mut input,
                        &mut output,
                        &entry,
                        prepared.index,
                        &destination,
                        &mut report,
                        &limits,
                        cancel,
                    )?;
                }
            }
            report.files += 1;
        }
    }
    check_cancel(cancel)?;
    tracing::info!(
        files = report.files,
        bytes = report.bytes,
        archives = report.archives,
        "Package staged"
    );
    Ok(StagedPackage {
        directory: stage,
        report,
    })
}

fn prepare_zip(
    archive: &ZipArchive<File>,
    artifact: usize,
    extraction: ArchiveExtraction<'_>,
    paths: &mut Paths,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<Vec<Entry>, StagingError> {
    let wrapper = extraction
        .extract_dir
        .map(|name| components(name, false, limits))
        .transpose()?;
    let prefix = extraction
        .extract_to
        .map(|name| components(name, false, limits))
        .transpose()?
        .unwrap_or_default();
    let mut wrapper_found = wrapper.is_none();
    let mut raw_paths = Paths::default();
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        check_cancel(cancel)?;
        let file = archive
            .by_index_data(index)
            .map_err(|source| StagingError::Zip { artifact, source })?;
        if file.encrypted()
            || !matches!(
                file.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
        {
            return Err(StagingError::UnsupportedZip {
                reason: "encrypted or unsupported compression method",
            });
        }
        let directory = file.is_dir();
        let kind = file.unix_mode().unwrap_or(0) & 0o170000;
        if file.is_symlink()
            || file.external_attributes() & 0x400 != 0
            || !matches!(kind, 0 | 0o040000 | 0o100000)
            || (kind == 0o040000 && !directory)
            || (kind == 0o100000 && directory)
        {
            return Err(StagingError::UnsupportedZip {
                reason: "links, reparse points and special files are not supported",
            });
        }
        if directory && (file.size() != 0 || file.compressed_size() != 0) {
            return Err(StagingError::UnsupportedZip {
                reason: "directory entry contains data",
            });
        }
        let name = file
            .name()
            .map_err(|source| StagingError::Zip { artifact, source })?;
        budget.path_bytes = budget
            .path_bytes
            .checked_add(name.len())
            .filter(|&n| n <= limits.max_total_path_bytes)
            .ok_or(StagingError::Limit {
                resource: "total entry path bytes",
            })?;
        let parts = components(&name, directory, limits)?;
        raw_paths.insert(&parts, directory, limits)?;
        let selected = match &wrapper {
            None => &parts[..],
            Some(wrapper) => {
                if parts.len() < wrapper.len()
                    || !parts
                        .iter()
                        .zip(wrapper)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b))
                {
                    continue;
                }
                if parts.len() == wrapper.len() {
                    if directory {
                        wrapper_found = true
                    }
                    continue;
                }
                wrapper_found = true;
                &parts[wrapper.len()..]
            }
        };
        if selected.is_empty() {
            continue;
        }
        let mut output = prefix.clone();
        output.extend_from_slice(selected);
        // Composition can exceed limits even when both inputs individually fit.
        let output = components(&output.join("/"), false, limits)?;
        paths.insert(&output, directory, limits)?;
        if file.size() > limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "expanded file bytes",
            });
        }
        if !directory {
            add(
                &mut budget.expanded,
                file.size(),
                limits.max_total_bytes,
                "expanded bytes",
            )?
        }
        entries.push(Entry {
            index,
            relative: relative(&output),
            directory,
            size: file.size(),
        });
    }
    if !wrapper_found {
        return Err(StagingError::MissingExtractDir {
            artifact,
            name: extraction.extract_dir.unwrap().to_owned(),
        });
    }
    Ok(entries)
}

fn create_directories(root: &Path, relative: &Path) -> Result<(), StagingError> {
    let mut path = root.to_owned();
    for component in relative.components() {
        path.push(component);
        match fs::create_dir(&path) {
            Ok(()) => (),
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => directory(&path)?,
            Err(source) => return Err(output_error("create directory", &path, source)),
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "one copy loop shares the per-package budgets"
)]
fn copy_entry(
    input: &mut impl Read,
    output: &mut File,
    entry: &Entry,
    artifact: usize,
    path: &Path,
    report: &mut StagingReport,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<(), StagingError> {
    let mut buffer = [0; 64 * 1024];
    let mut copied = 0u64;
    loop {
        check_cancel(cancel)?;
        let length = entry
            .size
            .saturating_sub(copied)
            .saturating_add(1)
            .min(buffer.len() as u64) as usize;
        let count = match input.read(&mut buffer[..length]) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => return Err(output_error("read artifact entry for", path, source)),
        };
        copied = copied
            .checked_add(count as u64)
            .filter(|&n| n <= entry.size)
            .ok_or(StagingError::SizeMismatch {
                artifact,
                entry: entry.index,
            })?;
        add(
            &mut report.bytes,
            count as u64,
            limits.max_total_bytes,
            "actual expanded bytes",
        )?;
        output
            .write_all(&buffer[..count])
            .map_err(|source| output_error("write file", path, source))?;
    }
    if copied != entry.size {
        return Err(StagingError::SizeMismatch {
            artifact,
            entry: entry.index,
        });
    }
    Ok(())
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
        let result = copy_entry(
            &mut input,
            &mut output,
            &entry,
            0,
            Path::new("test"),
            &mut report,
            &StagingLimits::default(),
            &cancel,
        );
        assert!(matches!(result, Err(StagingError::Cancelled)));
        assert!(output.metadata().unwrap().len() <= 64 * 1024);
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
}
