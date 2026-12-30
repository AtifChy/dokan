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

/// Compare staged files in bounded chunks, tolerating mismatched short reads and interruption.
pub(super) fn files_equal(
    left: &mut impl Read,
    right: &mut impl Read,
    cancel: &CancellationToken,
) -> Result<bool, StagingError> {
    let mut left_buffer = [0; 64 * 1024];
    let mut right_buffer = [0; 64 * 1024];
    let (mut left_pos, mut left_len) = (0, 0);
    let (mut right_pos, mut right_len) = (0, 0);
    loop {
        check_cancel(cancel)?;
        if left_pos == left_len {
            left_pos = 0;
            left_len = read_chunk(left, &mut left_buffer)?;
        }
        if right_pos == right_len {
            right_pos = 0;
            right_len = read_chunk(right, &mut right_buffer)?;
        }
        let left_rem = left_len - left_pos;
        let right_rem = right_len - right_pos;
        if left_rem == 0 && right_rem == 0 {
            return Ok(true);
        }
        if left_rem == 0 || right_rem == 0 {
            return Ok(false);
        }
        let shared = left_rem.min(right_rem);
        if left_buffer[left_pos..left_pos + shared] != right_buffer[right_pos..right_pos + shared] {
            return Ok(false);
        }
        left_pos += shared;
        right_pos += shared;
    }
}

/// Read one chunk while retrying EINTR.
fn read_chunk(reader: &mut (impl Read + ?Sized), buffer: &mut [u8]) -> Result<usize, StagingError> {
    loop {
        match reader.read(buffer) {
            Ok(count) => return Ok(count),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => return Err(StagingError::Input(source)),
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one copy loop shares the per-package budgets"
)]
/// Copy one entry through EOF into any writer while enforcing its declared size and budget.
pub(super) fn copy_entry(
    input: &mut impl Read,
    output: &mut impl Write,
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

pub(super) struct SpoolLabels {
    pub limit: &'static str,
    pub decoded: &'static str,
    pub mismatch: &'static str,
}

/// Stream an exact-size installer member into the shared private spool under the decoded budget.
pub(super) fn spool_exact(
    input: &mut (impl Read + ?Sized),
    output: &mut impl Write,
    size: u64,
    decoded: &mut u64,
    limit: u64,
    cancel: &CancellationToken,
    labels: SpoolLabels,
) -> Result<(), StagingError> {
    let mut copied = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let count = read_chunk(input, &mut buffer)?;
        if count == 0 {
            break;
        }
        copied = copied
            .checked_add(count as u64)
            .filter(|bytes| *bytes <= size)
            .ok_or(StagingError::Limit {
                resource: labels.limit,
            })?;
        add(decoded, count as u64, limit, labels.decoded)?;
        output
            .write_all(&buffer[..count])
            .map_err(StagingError::Input)?;
    }
    if copied != size {
        return Err(StagingError::Input(io::Error::other(labels.mismatch)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chunked<'a> {
        data: &'a [u8],
        step: usize,
        offset: usize,
    }

    impl Read for Chunked<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let remaining = &self.data[self.offset..];
            let count = remaining.len().min(self.step).min(buf.len());
            buf[..count].copy_from_slice(&remaining[..count]);
            self.offset += count;
            Ok(count)
        }
    }

    #[test]
    fn files_equal_handles_mismatched_short_read_sizes() {
        let data = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let cancel = CancellationToken::new();
        let mut left = Chunked {
            data,
            step: 3,
            offset: 0,
        };
        let mut right = Chunked {
            data,
            step: 11,
            offset: 0,
        };
        assert!(files_equal(&mut left, &mut right, &cancel).unwrap());
        let mut diff_right = Chunked {
            data: b"abcdefghijklmnopqrstuvwxyz0123456788",
            step: 7,
            offset: 0,
        };
        let mut left = Chunked {
            data,
            step: 5,
            offset: 0,
        };
        assert!(!files_equal(&mut left, &mut diff_right, &cancel).unwrap());
    }
}
