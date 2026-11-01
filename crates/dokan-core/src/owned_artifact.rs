//! Internal proof and ownership carried from verification through staging.
use std::fs::File;

use tempfile::TempPath;

use crate::{ArtifactVerification, ExpectedDigest, VerificationOutcome};

#[derive(Debug)]
pub(crate) struct OwnedArtifact {
    pub(crate) file: File,
    pub(crate) guard: Option<std::sync::Arc<File>>,
    pub(crate) temporary: Option<TempPath>,
    pub(crate) expected: Option<ExpectedDigest>,
    pub(crate) verification: VerificationOutcome,
}
impl OwnedArtifact {
    /// Bind completed verification to the exact requirement used by staging.
    pub(crate) fn matches(&self, requirement: &ArtifactVerification) -> bool {
        self.expected.as_ref() == requirement.expected_digest()
            && (match &self.verification {
                VerificationOutcome::Verified { .. } => None,
                VerificationOutcome::Unverified { reason, .. } => Some(*reason),
            }) == requirement.unverified_reason()
    }
}

/// Permit reads and rename/delete while excluding concurrent Windows writers.
pub(crate) fn protect(options: &mut std::fs::OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1 | 4);
    }
    #[cfg(not(windows))]
    let _ = options;
}

/// Compare opened objects before borrowing another owner's Windows write exclusion.
pub(crate) fn same_file(left: &File, right: &File) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;

        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
        };
        fn info(file: &File) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // Both the borrowed handle and writable output remain live for this synchronous call.
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
                .map_err(std::io::Error::other)?;
            Ok(info)
        }
        let (left, right) = (info(left)?, info(right)?);
        Ok((
            left.dwVolumeSerialNumber,
            left.nFileIndexHigh,
            left.nFileIndexLow,
        ) == (
            right.dwVolumeSerialNumber,
            right.nFileIndexHigh,
            right.nFileIndexLow,
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (left, right) = (left.metadata()?, right.metadata()?);
        Ok((left.dev(), left.ino()) == (right.dev(), right.ino()))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (left, right);
        Ok(false)
    }
}
