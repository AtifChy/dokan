//! Owned directory creation and bounded streaming output shared by archive backends.
use super::*;

/// Create only ordinary directories beneath the private staging root.
pub(super) fn create_directories(root: &Path, relative: &Path) -> Result<(), StagingError> {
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
