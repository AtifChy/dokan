mod digest;
mod download_source;
mod error;
pub mod manifest;
mod package;
mod plan;
mod repository;
mod resolve;
mod stream_verification;
mod verification;

pub use digest::{DigestAlgorithm, DigestParseError, ExpectedDigest};
pub use download_source::{DownloadSource, DownloadSourceError};
pub use error::Error;
pub use manifest::{
    Architecture, DownloadInfo, InstallationInfo, LoadedManifest, MAX_MANIFEST_SIZE, Manifest,
    ManifestInfo,
};
pub use package::{PackageId, PackageSpec};
pub use plan::{ArchiveExtraction, ArtifactPlan, ExtractionPlan, InstallPlan, RequiredCapability};
pub use repository::{LoadedPackage, LocalBucket, LocalRepository, ResolvedPackage};
pub use resolve::{ResolutionLimits, ResolvedGraph, ResolvedPlan};
pub use stream_verification::{
    ArtifactVerifier, VerificationError, VerificationOutcome, verify_reader,
};
pub use verification::{ArtifactVerification, UnverifiedReason, VerificationPolicy};
