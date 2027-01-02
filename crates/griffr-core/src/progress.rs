use std::fmt;

/// Stable work family used to group frontend-neutral progress lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProgressScope {
    Integrity,
    FileEnsure,
    Vfs,
    Archive,
    Predownload,
}

/// Unit-bearing phase within a progress scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ProgressPhase {
    Verify,
    Download,
    Extract,
    Commit,
    Patch,
    Delete,
}

/// Identifies one independently rendered progress stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ProgressLane {
    pub scope: ProgressScope,
    pub phase: ProgressPhase,
}

impl ProgressLane {
    pub const INTEGRITY_VERIFY: Self = Self::new(ProgressScope::Integrity, ProgressPhase::Verify);
    pub const INTEGRITY_DOWNLOAD: Self =
        Self::new(ProgressScope::Integrity, ProgressPhase::Download);
    pub const FILE_ENSURE_VERIFY: Self =
        Self::new(ProgressScope::FileEnsure, ProgressPhase::Verify);
    pub const FILE_ENSURE_DOWNLOAD: Self =
        Self::new(ProgressScope::FileEnsure, ProgressPhase::Download);
    pub const VFS_VERIFY: Self = Self::new(ProgressScope::Vfs, ProgressPhase::Verify);
    pub const VFS_DOWNLOAD: Self = Self::new(ProgressScope::Vfs, ProgressPhase::Download);
    pub const ARCHIVE_VERIFY: Self = Self::new(ProgressScope::Archive, ProgressPhase::Verify);
    pub const ARCHIVE_DOWNLOAD: Self = Self::new(ProgressScope::Archive, ProgressPhase::Download);
    pub const ARCHIVE_EXTRACT: Self = Self::new(ProgressScope::Archive, ProgressPhase::Extract);
    pub const ARCHIVE_COMMIT: Self = Self::new(ProgressScope::Archive, ProgressPhase::Commit);
    pub const ARCHIVE_PATCH: Self = Self::new(ProgressScope::Archive, ProgressPhase::Patch);
    pub const ARCHIVE_DELETE: Self = Self::new(ProgressScope::Archive, ProgressPhase::Delete);
    pub const PREDOWNLOAD_VERIFY: Self =
        Self::new(ProgressScope::Predownload, ProgressPhase::Verify);
    pub const PREDOWNLOAD_DOWNLOAD: Self =
        Self::new(ProgressScope::Predownload, ProgressPhase::Download);

    pub const fn new(scope: ProgressScope, phase: ProgressPhase) -> Self {
        Self { scope, phase }
    }
}

impl fmt::Display for ProgressLane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}.{:?}", self.scope, self.phase)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProgressUnit {
    Items,
    Bytes,
}

/// Frontend-neutral progress fact. Renderers own all mutable display state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProgressUpdate {
    Started {
        lane: ProgressLane,
        unit: ProgressUnit,
        total: Option<u64>,
    },
    Advanced {
        lane: ProgressLane,
        finished: u64,
        total: Option<u64>,
        item: Option<String>,
    },
    Finished {
        lane: ProgressLane,
    },
    Failed {
        lane: ProgressLane,
        item: Option<String>,
        reason: String,
    },
}
