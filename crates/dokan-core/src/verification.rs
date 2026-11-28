//! Decide what verification a future transfer must perform.
//! These are requirements and bypass reasons, never completed verification results.

use serde::{Deserialize, Serialize};

use crate::{DigestParseError, ExpectedDigest};

/// Operation input. The CLI can later map --skip-hash-check to Skip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VerificationPolicy {
    /// Check supplied hashes, with Scoop-compatible missing/nightly behavior.
    #[default]
    Check,
    /// Explicit operation-wide request to skip hash verification.
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnverifiedReason {
    MissingHash,
    Nightly,
    ExplicitSkip,
}

/// Owning the expected digest in Verify prevents a check requirement without bytes.
/// The enum describes intent; Verify does not mean any bytes have been downloaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ArtifactVerification {
    Verify { expected: ExpectedDigest },
    Unverified { reason: UnverifiedReason },
}

impl VerificationPolicy {
    /// Interpret a recipe hash only when checking is enabled for this version.
    /// Missing hashes remain explicitly unverified rather than implying success.
    pub fn for_artifact(
        self,
        version: &str,
        hash: Option<&str>,
    ) -> Result<ArtifactVerification, DigestParseError> {
        if let Some(reason) = self.bypass_reason(version) {
            return Ok(ArtifactVerification::Unverified { reason });
        }
        match hash {
            Some(hash) => hash
                .parse()
                .map(|expected| ArtifactVerification::Verify { expected }),
            None => Ok(ArtifactVerification::Unverified {
                reason: UnverifiedReason::MissingHash,
            }),
        }
    }

    // Shared with count validation: bypassed hashes must not be interpreted as verified.
    pub(crate) fn bypass_reason(self, version: &str) -> Option<UnverifiedReason> {
        if self == Self::Skip {
            Some(UnverifiedReason::ExplicitSkip)
        } else if version.eq_ignore_ascii_case("nightly") {
            Some(UnverifiedReason::Nightly)
        } else {
            None
        }
    }
}

impl ArtifactVerification {
    pub fn expected_digest(&self) -> Option<&ExpectedDigest> {
        match self {
            Self::Verify { expected } => Some(expected),
            Self::Unverified { .. } => None,
        }
    }

    pub fn unverified_reason(&self) -> Option<UnverifiedReason> {
        match self {
            Self::Verify { .. } => None,
            Self::Unverified { reason } => Some(*reason),
        }
    }
}
