use std::{path::Path, sync::Arc};

use super::{InstallError, InstalledPackage};
use crate::{HookPhase, ProcessOutput};

/// Execution boundaries for one installation batch, independent of its renderer.
/// Updates that only revalidate unchanged generations emit package results without work phases.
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
#[derive(Debug, Clone, Copy)]
pub enum InstallPackageEvent<'a> {
    /// An installed package is unchanged after checking its retained dependency closure.
    Unchanged {
        name: &'a str,
        version: &'a str,
        manifest: &'a Path,
    },
    /// A prepared replacement is entering dependency-first activation.
    Updating {
        name: &'a str,
        previous: &'a str,
        version: &'a str,
    },
    /// An existing dependency generation was revalidated without installation work.
    Reused {
        name: &'a str,
        version: &'a str,
        manifest: &'a Path,
    },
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
    /// Archive extraction and staging started for this package.
    Extracting { name: &'a str },
    /// Archive staging finished and native/hook activation is running.
    Activating { name: &'a str },
    /// Native shims, persistence, environment, shortcuts and current links are being published.
    Linking { name: &'a str },
    /// A script selected by PowerShell actually began or finished executing.
    Hook {
        name: &'a str,
        phase: HookPhase,
        running: bool,
    },
    /// Text objects emitted by a script invocation, distinct from worker streams.
    HookOutput {
        name: &'a str,
        phase: HookPhase,
        text: &'a str,
        truncated: bool,
    },
    /// Borrow the settled result before its terminal notification and the next package.
    Report {
        manifest: &'a Path,
        result: &'a Result<InstalledPackage, InstallError>,
    },
    /// Removal work uses the same optional package observer as installation.
    Removing { name: &'a str },
    /// Final bounded removal output or failure, before the terminal notification.
    RemovalReport {
        name: &'a str,
        result: &'a Result<Option<ProcessOutput>, InstallError>,
    },
    /// Native removal and requested purge completed successfully.
    Removed { name: &'a str },
    /// Journaling completed and the record was prepared for the current link.
    Installed { name: &'a str },
    /// The operation failed. Reasons may stay hidden for rare errors.
    Failed {
        name: &'a str,
        reason: Option<&'a str>,
    },
}

/// Optional synchronous package callback. Return promptly without blocking or panicking.
pub type InstallPackageObserver = Arc<dyn Fn(InstallPackageEvent<'_>) + Send + Sync>;
