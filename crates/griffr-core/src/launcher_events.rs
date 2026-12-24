//! Versioned machine-readable launcher observations. Not authority to mutate installs.
use crate::ProgressUpdate;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchRecovery {
    None,
    ResumePatch,
    ResumeUpdate,
    ResumeRepair,
    NeedsAttention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchState {
    pub recovery: LaunchRecovery,
    pub pending_target: Option<String>,
    pub available_install_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    Manifest,
    Patch,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePreview {
    pub from_version: String,
    pub target_version: String,
    pub delivery: DeliveryKind,
    /// Declared transfer upper bound, not disk peak or guaranteed actual download.
    pub declared_transfer_bytes: Option<u64>,
    pub available_install_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LauncherEvent {
    Progress { update: ProgressUpdate },
    UpdatePlan { plan: UpdatePreview },
    Verification { issues: usize, repaired: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherEventRecord {
    pub schema_version: u32,
    pub event: LauncherEvent,
}
impl LauncherEventRecord {
    pub const SCHEMA_VERSION: u32 = 1;
    pub fn new(event: LauncherEvent) -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            event,
        }
    }
}
