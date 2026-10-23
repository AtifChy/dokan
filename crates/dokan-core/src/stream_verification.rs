//! Bounded, incremental integrity checks shared by transfers and cached readers.

use std::io::{self, Read};

use md5::{Digest, Md5};
use serde::Serialize;
use sha1::Sha1;
use sha2::{Sha256, Sha512};

use crate::{ArtifactVerification, DigestAlgorithm, ExpectedDigest, UnverifiedReason};

/// Completed processing of the supplied byte stream, distinct from plan intent.
/// Verified means a recipe digest matched, not publisher authentication. Callers
/// must supply the entire artifact and finish only after a successful transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VerificationOutcome {
    Verified {
        algorithm: DigestAlgorithm,
        bytes_processed: u64,
    },
    Unverified {
        reason: UnverifiedReason,
        bytes_processed: u64,
    },
}

impl VerificationOutcome {
    pub fn bytes_processed(&self) -> u64 {
        match self {
            Self::Verified {
                bytes_processed, ..
            } => *bytes_processed,
            Self::Unverified {
                bytes_processed, ..
            } => *bytes_processed,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum VerificationError {
    #[error("artifact exceeds the {limit}-byte verification limit")]
    SizeLimitExceeded { limit: u64 },

    // Format actual only on failure. Keeping it as a diagnostic string avoids
    // two maximum-sized digest enums in every Result's error representation.
    #[error("digest mismatch: expected {expected}, computed {actual}")]
    DigestMismatch {
        expected: ExpectedDigest,
        actual: String,
    },

    #[error("cannot read artifact after {bytes_processed} bytes: {source}")]
    Read {
        bytes_processed: u64,
        #[source]
        source: io::Error,
    },
}

/// Borrows a plan requirement, with one concrete hasher and no artifact buffer.
/// A failed size check permanently prevents this instance from succeeding.
/// Dropping before finish produces no result, as required for cancellation.
pub struct ArtifactVerifier<'a> {
    check: Check<'a>,
    max_bytes: u64,
    bytes_processed: u64,
    limit_exceeded: bool,
}

// A checking requirement always carries its hasher. Keeping the pair together
// removes the invalid "Verify without hasher" state and its runtime assertion.
#[expect(
    clippy::large_enum_variant,
    reason = "one inline streaming hasher avoids a heap allocation for every verified artifact"
)]
enum Check<'a> {
    Digest {
        expected: &'a ExpectedDigest,
        hasher: HashState,
    },
    Bypass(UnverifiedReason),
}

impl<'a> ArtifactVerifier<'a> {
    /// max_bytes is supplied by the operation, independent of Content-Length.
    /// Zero allows only an empty artifact; u64::MAX effectively disables the cap.
    pub fn new(requirement: &'a ArtifactVerification, max_bytes: u64) -> Self {
        Self {
            check: match requirement {
                ArtifactVerification::Verify { expected } => Check::Digest {
                    expected,
                    hasher: HashState::new(expected),
                },
                ArtifactVerification::Unverified { reason } => Check::Bypass(*reason),
            },
            max_bytes,
            bytes_processed: 0,
            limit_exceeded: false,
        }
    }

    pub fn bytes_processed(&self) -> u64 {
        self.bytes_processed
    }

    /// Accept a whole chunk or reject it before hashing/counting any of its bytes.
    pub fn update(&mut self, chunk: &[u8]) -> Result<(), VerificationError> {
        let next = u64::try_from(chunk.len())
            .ok()
            .and_then(|len| self.bytes_processed.checked_add(len));

        let Some(next) = next.filter(|next| !self.limit_exceeded && *next <= self.max_bytes) else {
            self.limit_exceeded = true;
            return Err(VerificationError::SizeLimitExceeded {
                limit: self.max_bytes,
            });
        };

        if let Check::Digest { hasher, .. } = &mut self.check {
            hasher.update(chunk);
        }

        self.bytes_processed = next;
        Ok(())
    }

    /// Consume the verifier. Network callers must first establish successful EOF,
    /// framing/length validation, and successful output writes; this API cannot
    /// observe those events. A mismatch never produces a Verified outcome.
    pub fn finish(self) -> Result<VerificationOutcome, VerificationError> {
        if self.limit_exceeded {
            return Err(VerificationError::SizeLimitExceeded {
                limit: self.max_bytes,
            });
        }

        match self.check {
            Check::Digest { expected, hasher } => {
                let actual = hasher.finish();

                if &actual != expected {
                    return Err(VerificationError::DigestMismatch {
                        expected: expected.clone(),
                        actual: actual.to_string(),
                    });
                }
                Ok(VerificationOutcome::Verified {
                    algorithm: expected.algorithm(),
                    bytes_processed: self.bytes_processed,
                })
            }
            Check::Bypass(reason) => Ok(VerificationOutcome::Unverified {
                reason,
                bytes_processed: self.bytes_processed,
            }),
        }
    }
}

/// Read from the current position through EOF using a fixed 64 KiB stack buffer.
/// The reader must be finite and blocking. Interrupted reads are retried; other
/// errors retain the accepted byte count and their io::Error source. At the cap,
/// read one extra byte to distinguish exact EOF from oversized input.
/// This does not open paths, rewind readers, or protect against concurrent edits.
pub fn verify_reader<R: Read + ?Sized>(
    reader: &mut R,
    requirement: &ArtifactVerification,
    max_bytes: u64,
) -> Result<VerificationOutcome, VerificationError> {
    let mut verifier = ArtifactVerifier::new(requirement, max_bytes);
    let mut buffer = [0u8; 64 * 1024]; // 64 KiB

    loop {
        let remaining = max_bytes - verifier.bytes_processed();
        let capacity = remaining.min((buffer.len() - 1) as u64) as usize + 1;

        match reader.read(&mut buffer[..capacity]) {
            Ok(0) => return verifier.finish(),
            Ok(count) => verifier.update(&buffer[..count])?,
            Err(source) if source.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(VerificationError::Read {
                    bytes_processed: verifier.bytes_processed(),
                    source,
                });
            }
        }
    }
}

// All algorithms re-export the same Digest trait; no trait objects,
// separate digest dependency, or per-chunk allocations are needed.
enum HashState {
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
}

impl HashState {
    fn new(expected: &ExpectedDigest) -> Self {
        match expected {
            ExpectedDigest::Md5(_) => Self::Md5(Md5::new()),
            ExpectedDigest::Sha1(_) => Self::Sha1(Sha1::new()),
            ExpectedDigest::Sha256(_) => Self::Sha256(Sha256::new()),
            ExpectedDigest::Sha512(_) => Self::Sha512(Sha512::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Md5(hasher) => hasher.update(bytes),
            Self::Sha1(hasher) => hasher.update(bytes),
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::Sha512(hasher) => hasher.update(bytes),
        }
    }

    // ExpectedDigest is also the existing fixed-size algorithm/value carrier;
    // constructing it here alone does not claim that comparison succeeded.
    fn finish(self) -> ExpectedDigest {
        match self {
            Self::Md5(hasher) => ExpectedDigest::Md5(hasher.finalize().into()),
            Self::Sha1(hasher) => ExpectedDigest::Sha1(hasher.finalize().into()),
            Self::Sha256(hasher) => ExpectedDigest::Sha256(hasher.finalize().into()),
            Self::Sha512(hasher) => ExpectedDigest::Sha512(hasher.finalize().into()),
        }
    }
}
