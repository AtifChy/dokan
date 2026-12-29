//! CLI destination wrappers delegating to explicit opt-in `dokan-core` helpers.

/// Select per-user destinations without creating folders for recipes that do not need them.
#[cfg(windows)]
pub(super) fn user_targets() -> dokan_core::IntegrationTargets {
    dokan_core::resolve_user_integration_targets()
}

/// Select machine-wide destinations under ProgramData and the global root.
#[cfg(windows)]
pub(crate) fn global_targets(global_root: &std::path::Path) -> dokan_core::IntegrationTargets {
    dokan_core::resolve_global_integration_targets(global_root)
}
