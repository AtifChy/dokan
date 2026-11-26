use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Optional synchronous callback for actual script execution boundaries.
/// Return promptly without blocking or panicking.
pub type HookObserver = Arc<dyn Fn(HookPhase, bool) + Send + Sync>;
pub type HookOutputObserver = Arc<dyn Fn(HookPhase, &str, bool) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    PreInstall,
    Installer,
    PostInstall,
    PreUninstall,
    Uninstaller,
    PostUninstall,
}

#[cfg(windows)]
impl HookPhase {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::PreInstall => "pre_install",
            Self::Installer => "installer",
            Self::PostInstall => "post_install",
            Self::PreUninstall => "pre_uninstall",
            Self::Uninstaller => "uninstaller",
            Self::PostUninstall => "post_uninstall",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerShellMessageLevel {
    Info,
    Warn,
    Error,
    Success,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PowerShellPosition {
    pub script: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// A bounded projection of ErrorRecord, not its rendered console text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
#[error("{message}")]
pub struct PowerShellErrorRecord {
    pub message: String,
    pub exception_type: String,
    pub error_id: String,
    pub category: String,
    pub position: Option<PowerShellPosition>,
    pub stack_trace: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PowerShellEventKind {
    Message {
        level: PowerShellMessageLevel,
        text: String,
        truncated: bool,
    },
    Error {
        /// Captured diagnostic data. PowerShell may have suppressed its rendering.
        record: PowerShellErrorRecord,
        terminating: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PowerShellEvent {
    pub request_id: u64,
    pub phase: HookPhase,
    pub kind: PowerShellEventKind,
}

/// Cumulative session counters. Queued events may still await the consumer.
/// Dropped display events never replace a terminal failure in the returned error.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PowerShellEventStats {
    pub received_events: u64,
    pub dropped_events: u64,
    /// Serialized diagnostic bytes, including each four-byte frame header.
    pub received_bytes: u64,
}
