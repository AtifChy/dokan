//! Shared sidecar format for the installer and independent native launcher.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const SHIM_CONFIG_LIMIT: u64 = 64 * 1024;
pub const LAUNCHER_FILE: &str = "dokan-shim.exe";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShimConfig {
    pub schema_version: u32,
    pub package: String,
    pub generation: String,
    pub target: PathBuf,
    pub arguments: Option<String>,
}
