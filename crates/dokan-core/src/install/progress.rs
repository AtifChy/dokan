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
