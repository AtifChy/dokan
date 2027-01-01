//! Explicit package-update planning and journaled generation replacement.
mod check;
mod lifecycle;
mod resolve;
mod state;

pub use check::{AvailableUpdate, UpdateAvailability, check_available_updates};

use super::{InstallError, InstallStore, InstalledPackage, PortableInstaller};
use crate::{CancellationToken, LocalRepository, PackageSpec, ResolutionLimits};

#[derive(Debug, Clone)]
pub enum UpdateRequest {
    Package(PackageSpec),
    All,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct UpdateOptions {
    pub force: bool,
    pub independent: bool,
    pub limits: ResolutionLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateSkipReason {
    Equivalent,
    InstalledNewer,
    Held,
}

#[derive(Debug)]
pub enum UpdatePackageOutcome {
    Updated(Box<InstalledPackage>),
    Installed(Box<InstalledPackage>),
    Unchanged {
        package: Box<InstalledPackage>,
        reason: UpdateSkipReason,
    },
    Failed(InstallError),
    Blocked(InstallError),
}

impl UpdatePackageOutcome {
    /// Borrow the resulting installed generation for both changed and unchanged nodes.
    pub fn package(&self) -> Option<&InstalledPackage> {
        match self {
            Self::Updated(p) | Self::Installed(p) | Self::Unchanged { package: p, .. } => Some(p),
            _ => None,
        }
    }
    /// Keep the causal typed error available independently of display status.
    pub fn error(&self) -> Option<&InstallError> {
        match self {
            Self::Failed(e) | Self::Blocked(e) => Some(e),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct UpdatePackageResult {
    pub name: String,
    pub bucket: Option<String>,
    pub manifest: std::path::PathBuf,
    pub previous_version: Option<String>,
    pub outcome: UpdatePackageOutcome,
}

/// All expands to one request result per initially installed package, in canonical name order.
#[derive(Debug)]
pub struct UpdateBatchReport {
    pub requests: Vec<Result<usize, InstallError>>,
    pub packages: Vec<UpdatePackageResult>,
}

#[derive(Debug, Default)]
pub struct CleanupReport {
    pub packages: Vec<CleanupPackageResult>,
}

#[derive(Debug)]
pub struct CleanupPackageResult {
    pub name: String,
    pub active_version: String,
    pub completed_deferred: bool,
    pub removed_versions: Vec<String>,
    pub removed_bytes: u64,
}

/// Read-only summary of inactive generations awaiting explicit cleanup.
#[derive(Debug, Default)]
pub struct CleanupInspection {
    pub packages: Vec<CleanupPackageInspection>,
}

/// One installed package with inactive generations or a pending retirement journal.
#[derive(Debug)]
pub struct CleanupPackageInspection {
    pub name: String,
    pub active_version: String,
    pub old_versions: Vec<String>,
    pub bytes: u64,
    pub pending_retirement: bool,
    pub deferred: Option<DeferredCleanup>,
}

/// Outstanding retirement work recorded for one app. Inspection never tests file locks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DeferredCleanup {
    pub name: String,
    pub global: bool,
    pub generations: usize,
    pub generation_limit: usize,
    pub workspaces: usize,
    pub workspace_limit: usize,
    pub restore: bool,
    /// An update must first prune enough entries to fall below every admission limit.
    pub at_limit: bool,
}

impl UpdateBatchReport {
    /// A failed dependency closure makes its original request fail as well.
    pub fn failed_requests(&self) -> usize {
        self.requests
            .iter()
            .filter(|r| match r {
                Ok(i) => self
                    .packages
                    .get(*i)
                    .is_none_or(|p| p.outcome.package().is_none()),
                Err(_) => true,
            })
            .count()
    }
    /// Count only committed replacements, excluding new dependencies and unchanged nodes.
    pub fn updated_count(&self) -> usize {
        self.packages
            .iter()
            .filter(|p| matches!(p.outcome, UpdatePackageOutcome::Updated(_)))
            .count()
    }
    /// Keep newly installed dependencies distinct in command summaries.
    pub fn installed_count(&self) -> usize {
        self.packages
            .iter()
            .filter(|p| matches!(p.outcome, UpdatePackageOutcome::Installed(_)))
            .count()
    }
    /// Count each unchanged generation once, irrespective of shared roots.
    pub fn unchanged_count(&self) -> usize {
        self.packages
            .iter()
            .filter(|p| matches!(p.outcome, UpdatePackageOutcome::Unchanged { .. }))
            .count()
    }
}

pub(super) struct UpdateMetadata {
    pub limit: usize,
    pub previous: Vec<Option<String>>,
    pub skip: Vec<Option<UpdateSkipReason>>,
}

impl PortableInstaller {
    /// Update explicit installed roots from caller-supplied fresh sources, without fetching buckets implicitly.
    pub async fn update_requests(
        &mut self,
        root: &InstallStore,
        repository: LocalRepository,
        requests: Vec<UpdateRequest>,
        options: UpdateOptions,
        cancel: &CancellationToken,
    ) -> Result<UpdateBatchReport, InstallError> {
        if options.limits.max_packages == 0
            || requests.len() > 1024
            || options.limits.max_packages > 1024
            || options.limits.max_dependencies == 0
            || options.limits.max_dependencies > 16_384
        {
            return Err(InstallError::Options {
                reason: "update limits exceed 1024 packages or 16384 edges",
            });
        }
        let store = root.clone();
        let token = cancel.clone();
        let span = tracing::Span::current();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let (sources, graph) = tokio::task::spawn_blocking(move || {
            let _dispatch = tracing::dispatcher::set_default(&dispatch);
            let _span = span.enter();
            resolve::resolve(&store, repository, requests, options, &token)
        })
        .await??;
        let (results, graph) = self.run_sources(root, sources, cancel, Some(graph)).await?;
        let mut graph = graph.ok_or(InstallError::InputState("missing update graph"))?;
        let update = graph
            .update
            .take()
            .ok_or(InstallError::InputState("missing update metadata"))?;
        let installed = graph.report(results);
        let packages = installed
            .packages
            .into_iter()
            .enumerate()
            .map(|(i, p)| {
                let outcome = match p.outcome {
                    super::InstallPackageOutcome::Installed(package)
                        if update.previous[i].is_some() =>
                    {
                        UpdatePackageOutcome::Updated(package)
                    }
                    super::InstallPackageOutcome::Installed(package) => {
                        UpdatePackageOutcome::Installed(package)
                    }
                    super::InstallPackageOutcome::Reused(package) => {
                        UpdatePackageOutcome::Unchanged {
                            package,
                            reason: update.skip[i].unwrap_or(UpdateSkipReason::Equivalent),
                        }
                    }
                    super::InstallPackageOutcome::Failed(error) => {
                        UpdatePackageOutcome::Failed(error)
                    }
                    super::InstallPackageOutcome::Blocked(error) => {
                        UpdatePackageOutcome::Blocked(error)
                    }
                };
                UpdatePackageResult {
                    name: p.name,
                    bucket: p.bucket,
                    manifest: p.manifest,
                    previous_version: update.previous[i].clone(),
                    outcome,
                }
            })
            .collect();
        Ok(UpdateBatchReport {
            requests: installed.requests,
            packages,
        })
    }
}

pub(super) use lifecycle::{Replacement, replace};
pub(super) use state::write_record;
