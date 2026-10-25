use std::sync::Arc;

/// Execution boundaries for one installation batch, independent of its renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPhase {
    Preparing,
    Fetching,
    Installing,
}

/// Optional synchronous phase callback. Return promptly without blocking or panicking.
pub type InstallPhaseObserver = Arc<dyn Fn(InstallPhase) + Send + Sync>;

/// Per-package identity and outcomes for user-visible rows, borrowed from batch data.
/// Names and versions come from manifests. Failures may carry short report phrases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPackageEvent<'a> {
    /// Announced for every surviving package before transfers dispatch, in batch
    /// order. Counts let a renderer pre-create rows and align columns first.
    Fetched {
        name: &'a str,
        version: &'a str,
        cached: usize,
        downloads: usize,
    },
    /// Sequential work marker before staging and installation side effects.
    Installing { name: &'a str },
    /// Journaling completed and the record was prepared for the current link.
    Installed { name: &'a str },
    /// The package could not be installed. Reasons may stay hidden for rare errors.
    Failed {
        name: &'a str,
        reason: Option<&'a str>,
    },
}

/// Optional synchronous package callback. Return promptly without blocking or panicking.
pub type InstallPackageObserver = Arc<dyn Fn(InstallPackageEvent<'_>) + Send + Sync>;
