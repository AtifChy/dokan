//! Owned directory creation and bounded streaming output shared by archive backends.
use std::collections::HashSet;

use super::*;

/// Create only ordinary directories beneath the private staging root, skipping cached prefixes.
pub(super) fn create_directories(
    root: &Path,
    relative: &Path,
    created: &mut HashSet<PathBuf>,
) -> Result<(), StagingError> {
    if relative.as_os_str().is_empty() || created.contains(relative) {
        return Ok(());
    }
    let mut rel_prefix = PathBuf::new();
    let mut path = root.to_owned();
    for component in relative.components() {
        rel_prefix.push(component);
        path.push(component);
        if created.contains(&rel_prefix) {
            continue;
        }
        match fs::create_dir(&path) {
            Ok(()) => (),
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => directory(&path)?,
            Err(source) => return Err(output_error("create directory", &path, source)),
        }
        created.insert(rel_prefix.clone());
    }
    Ok(())
}

/// Compare staged files in bounded chunks, stopping promptly when staging is cancelled.
pub(super) fn files_equal(
    left: &mut impl Read,
    right: &mut impl Read,
    cancel: &CancellationToken,
) -> Result<bool, StagingError> {
    let mut left_buffer = [0; 64 * 1024];
    let mut right_buffer = [0; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let left_count = left.read(&mut left_buffer).map_err(StagingError::Input)?;
        let right_count = right.read(&mut right_buffer).map_err(StagingError::Input)?;
        if left_count != right_count || left_buffer[..left_count] != right_buffer[..right_count] {
            return Ok(false);
        }
        if left_count == 0 {
            return Ok(true);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one copy loop shares the per-package budgets"
)]
/// Copy one entry through EOF while enforcing its declared size and the shared output budget.
pub(super) fn copy_entry(
    input: &mut impl Read,
    output: &mut File,
    entry: &Entry,
    artifact: usize,
    path: &Path,
    report: &mut StagingReport,
    limits: &StagingLimits,
    cancel: &CancellationToken,
    buffer: &mut [u8],
) -> Result<(), StagingError> {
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

#[expect(
    clippy::too_many_arguments,
    reason = "shares the per-package budgets with copy_entry"
)]
/// Read one bounded small entry into memory for parallel writer dispatch.
pub(super) fn read_entry_bounded(
    input: &mut impl Read,
    entry: &Entry,
    artifact: usize,
    path: &Path,
    report: &mut StagingReport,
    limits: &StagingLimits,
    cancel: &CancellationToken,
    buffer: &mut [u8],
) -> Result<Vec<u8>, StagingError> {
    let mut data = Vec::with_capacity(usize::try_from(entry.size).unwrap_or(0));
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
        data.extend_from_slice(&buffer[..count]);
    }
    if copied != entry.size {
        return Err(StagingError::SizeMismatch {
            artifact,
            entry: entry.index,
        });
    }
    Ok(data)
}
