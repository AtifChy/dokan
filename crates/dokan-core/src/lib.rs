mod buckets;
mod cache;
mod catalog;
mod checkup;
pub mod config;
mod digest;
mod download;
mod download_source;
mod error;
mod fs_checks;
mod install;
mod layout;
pub mod manifest;
mod owned_artifact;
mod package;
mod plan;
mod powershell;
mod process;
mod repository;
mod resolve;
mod root;
pub mod scoopfile;
pub mod self_update;
mod staging;
mod stream_verification;
mod timestamp;
mod verification;
mod version;
pub use buckets::{
    BucketBatchEvent, BucketBatchObserver, BucketError, BucketEvent, BucketLimits, BucketObserver,
    BucketRecord, BucketSource, BucketStatusResult, BucketStore, BucketUpdateOptions,
    BucketUpdateResult, HistoricalManifest, KNOWN_BUCKETS, MAX_BUCKETS, SourceRefreshEntry,
    SourceRefreshEvent, SourceRefreshObserver, SourceRefreshOptions, SourceRefreshReport,
};
pub use cache::{
    AppCacheRemoval, ArtifactCache, CacheBypassReason, CacheEntry, CacheError, CacheKey,
    CacheLookup, CacheMode, CacheOptions, CachePruneReport, CachePublication, CacheRecovery,
    CacheReference, CacheRemoval, CacheRetentionPolicy, CachedArtifact, UnverifiedCacheEntry,
};
pub use catalog::{
    CachedSearch, CatalogCacheStats, CatalogLimits, QuarantineSummary, SearchCacheError,
    SearchCacheEvent, SearchCacheMaintenance, SearchCacheObserver, SearchMatch, SearchReport,
    compile_query as compile_package_query,
};
pub use checkup::{CheckupInput, CheckupItem, CheckupReport, CheckupSeverity, run_checkup};
pub use digest::{DigestAlgorithm, DigestParseError, ExpectedDigest};
pub use download::{
    DownloadError, DownloadEvent, DownloadObserver, DownloadOptions, DownloadRequest,
    DownloadResult, DownloadSegment, DownloadSegments, DownloadSetupError, DownloadState,
    DownloadedArtifact, Downloader, ProxyPolicy,
};
pub use download_source::{DownloadSource, DownloadSourceError};
pub use error::Error;
pub use install::{
    AvailableUpdate, BucketSourceIdentity, CleanupInspection, CleanupPackageInspection,
    CleanupPackageResult, CleanupReport, CookieError, CustomShim, DOKAN_GLOBAL_PATH_ENV,
    DOKAN_PATH_ENV, DeferredCleanup, EnvironmentChange, EnvironmentScope, EnvironmentTarget,
    InstallBatchReport, InstallError, InstallOptions, InstallPackageEvent, InstallPackageObserver,
    InstallPackageOutcome, InstallPackageResult, InstallPhase, InstallPhaseObserver, InstallRecipe,
    InstallRequest, InstallScope, InstallStore, InstalledModule, InstalledPackage, InstalledRecord,
    InstalledShim, InstalledShortcut, IntegrationTargets, PackageInstallResult, PersistKind,
    PersistMapping, PortableInstaller, RetainedBucketAssets, SHIM_CONFIG_LIMIT, SHIM_LAUNCHER_FILE,
    ShimInfo, ShimKind, ShimLookup, ShimTargetError, StateError, UninstallBatchReport,
    UninstallPackageResult, UpdateAvailability, UpdateBatchReport, UpdateOptions,
    UpdatePackageOutcome, UpdatePackageResult, UpdateRequest, UpdateSkipReason,
    check_available_updates, find_shim_readonly, list_shims_readonly, manifest_cookie_headers,
    quote_shim_arguments, resolve_script_interpreter, resolve_shim_target,
};
#[cfg(windows)]
pub use install::{
    process_is_elevated, resolve_global_integration_targets,
    resolve_global_integration_targets_from, resolve_user_integration_targets,
    resolve_user_integration_targets_from, secure_global_root, verify_global_root,
};
pub use manifest::{
    Architecture, DownloadInfo, InstallationInfo, LoadedManifest, MAX_MANIFEST_BYTES, Manifest,
    ManifestInfo, RemoteManifestError, SchemaRule, SchemaValidationError, SchemaViolation,
    load_remote,
};
pub use package::{PackageId, PackageSpec};
pub use plan::{ArchiveExtraction, ArtifactPlan, ExtractionPlan, InstallPlan, RequiredCapability};
#[cfg(windows)]
pub use powershell::{
    HookContext, HookOperation, HookResult, PhaseContext, PowerShellEngine, PowerShellSession,
    PowerShellSessionError, SessionFailure, SessionOptions,
};
pub use powershell::{
    HookObserver, HookPhase, PowerShellError, PowerShellErrorRecord, PowerShellEvent,
    PowerShellEventKind, PowerShellEventStats, PowerShellExecutionPolicy, PowerShellHelperAction,
    PowerShellHelperCall, PowerShellHelperError, PowerShellHelperFuture, PowerShellHelperHandler,
    PowerShellHelperResult, PowerShellMessageLevel, PowerShellPosition, PowerShellScript,
    lifecycle_helper_handler, process_helper_handler, run_powershell, select_powershell_executable,
};
pub use process::{
    CapturedOutput, ProcessCommand, ProcessError, ProcessFailure, ProcessLimits, ProcessOutput,
    ProcessStream, run_process,
};
pub use repository::{LoadedPackage, LocalBucket, LocalRepository, ResolvedPackage};
pub use reqwest::header as download_headers;
pub use resolve::{ResolutionLimits, ResolvedGraph, ResolvedPlan};
pub use root::{
    DOKAN_GLOBAL_ROOT_ENV, DOKAN_ROOT_ENV, resolve_default_global_root, resolve_default_root,
    resolve_global_root_with, resolve_root_with,
};
pub use staging::{StagedPackage, StagingError, StagingLimits, StagingReport, stage_package};
pub use stream_verification::{
    ArtifactVerifier, VerificationError, VerificationOutcome, verify_reader,
};
pub use timestamp::{Timestamp, TimestampError};
pub use tokio_util::sync::CancellationToken;
pub use verification::{ArtifactVerification, UnverifiedReason, VerificationPolicy};
pub use version::{VersionError, compare_versions};
