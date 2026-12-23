use crate::download::extractor::{ArchiveDirectory, ArchiveIndex, ArchiveRangeRequest};
use crate::error::{Error, Result};
use crate::{ArtifactExpectation, ContentHash, ContentHasher, PatchApplyOptions};
use griffr_hypergryph_api::GameFileEntry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::archive::{
    ArchiveFileRepairTask, ArchiveRepairSession, ArchiveShardTask, ArchiveWork, PatchApplyWork,
    PatchCheckWork,
};

/// Selects the download throttle. Local verification and reuse never use the
/// VFS CDN queue, even when a later fallback download is VFS-classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferClass {
    General,
    Vfs,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveRangePriority {
    ExtractionCritical,
    RetentionBackground,
}

/// Prepared incremental content-hash state passed from a CPU preparation task to the
/// network transfer task. The hasher is intentionally opaque to callers.
#[doc(hidden)]
#[derive(Clone)]
pub struct DownloadResumeState {
    pub(crate) offset: u64,
    pub(crate) prefix: Option<super::super::download::PrefixStamp>,
    hasher: Arc<Mutex<Option<ContentHasher>>>,
}

impl DownloadResumeState {
    pub(crate) fn new(offset: u64, hasher: ContentHasher) -> Self {
        Self {
            offset,
            prefix: None,
            hasher: Arc::new(Mutex::new(Some(hasher))),
        }
    }

    pub(crate) fn with_prefix(
        prefix: super::super::download::PrefixStamp,
        hasher: ContentHasher,
    ) -> Self {
        Self {
            offset: prefix.len,
            prefix: Some(prefix),
            hasher: Arc::new(Mutex::new(Some(hasher))),
        }
    }

    pub(crate) fn remaining_bytes(&self, expected_size: u64) -> u64 {
        expected_size.saturating_sub(self.offset)
    }

    pub(crate) fn take_hasher(self) -> ContentHasher {
        let mut hasher = self.hasher.lock().unwrap();
        hasher
            .take()
            .expect("download resume state consumed more than once")
    }
}

impl std::fmt::Debug for DownloadResumeState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DownloadResumeState")
            .field("offset", &self.offset)
            .finish_non_exhaustive()
    }
}

/// Owns a generated HDiff temporary across a same-node scheduler continuation.
/// Dropping the last clone removes the temporary, which makes queued
/// cancellation and runner teardown release the intermediate without retaining
/// a scheduler resource lease across WorkUnits.
#[doc(hidden)]
#[derive(Clone)]
pub struct PreparedHdiffPatchOutput {
    inner: Arc<PreparedHdiffPatchOutputInner>,
}

#[derive(Debug)]
struct PreparedHdiffPatchOutputInner {
    path: PathBuf,
    directory: Option<PathBuf>,
    owner: Option<std::fs::File>,
    copy_to_destination_temp: bool,
    direct: bool,
}

impl PreparedHdiffPatchOutputInner {
    const OWNER_NAME: &str = "owner";
}

impl Drop for PreparedHdiffPatchOutputInner {
    fn drop(&mut self) {
        if self.direct {
            // The transaction owns this final path. A failed or interrupted
            // decode remains unverified and can be regenerated from its base.
            return;
        }
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return; // Keep the recovery marker so a later run can reclaim the output.
            }
        }
        if let Some(directory) = &self.directory {
            if let Some(owner) = self.owner.take() {
                drop(owner);
                let _ = std::fs::remove_file(directory.join(Self::OWNER_NAME));
            }
            let _ = std::fs::remove_dir(directory);
        }
    }
}

impl PreparedHdiffPatchOutput {
    #[cfg(test)]
    pub(crate) fn create(
        directory: PathBuf,
        copy_to_destination_temp: bool,
    ) -> std::io::Result<Self> {
        Self::create_owned(directory, copy_to_destination_temp, None)
    }

    #[cfg(feature = "hdiff-patch")]
    pub(crate) fn create_recoverable(
        directory: PathBuf,
        copy_to_destination_temp: bool,
        scope: &[u8],
    ) -> std::io::Result<Self> {
        Self::create_owned(directory, copy_to_destination_temp, Some(scope))
    }

    pub(crate) fn create_local(directory: PathBuf) -> std::io::Result<Self> {
        Self::create_owned(directory, false, None)
    }

    fn create_owned(
        directory: PathBuf,
        copy_to_destination_temp: bool,
        scope: Option<&[u8]>,
    ) -> std::io::Result<Self> {
        std::fs::create_dir(&directory)?;
        let mut inner = PreparedHdiffPatchOutputInner {
            path: directory.join("output"),
            directory: Some(directory),
            owner: None,
            copy_to_destination_temp,
            direct: false,
        };
        if let Some(scope) = scope {
            use std::io::Write;
            let marker = inner
                .directory
                .as_ref()
                .unwrap()
                .join(PreparedHdiffPatchOutputInner::OWNER_NAME);
            inner.owner = Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(marker)?,
            );
            let owner = inner.owner.as_mut().unwrap();
            owner.lock()?;
            owner.write_all(scope)?;
            owner.sync_all()?;
        }
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Remove only a Griffr-owned output whose process no longer holds the
    /// marker's exclusive lock. The caller supplies the exact install scope.
    #[cfg(feature = "hdiff-patch")]
    pub(crate) fn reclaim_orphan(directory: &Path, scope: &[u8]) -> std::io::Result<()> {
        use std::fs::{OpenOptions, TryLockError};
        use std::io::{ErrorKind, Read};
        let marker = directory.join(PreparedHdiffPatchOutputInner::OWNER_NAME);
        let metadata = match std::fs::symlink_metadata(&marker) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.len() != scope.len() as u64 {
            return Ok(());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Ok(());
            }
        }
        let mut owner = match OpenOptions::new().read(true).write(true).open(&marker) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut token = vec![0; scope.len()];
        // The length check skips an empty marker while its creator is
        // acquiring the lock. The scope bytes are written only after locking.
        // Windows can reject reads of active locked bytes with a lock violation.
        match owner.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        owner.read_exact(&mut token)?;
        if token != scope {
            return Ok(());
        }
        let output = directory.join("output");
        match std::fs::remove_file(output) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        drop(owner);
        match std::fs::remove_file(marker) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match std::fs::remove_dir(directory) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(path: PathBuf, copy_to_destination_temp: bool) -> Self {
        Self {
            inner: Arc::new(PreparedHdiffPatchOutputInner {
                path,
                directory: None,
                owner: None,
                copy_to_destination_temp,
                direct: false,
            }),
        }
    }

    #[cfg(feature = "hdiff-patch")]
    pub(crate) fn direct(path: PathBuf) -> Self {
        Self {
            inner: Arc::new(PreparedHdiffPatchOutputInner {
                path,
                directory: None,
                owner: None,
                copy_to_destination_temp: false,
                direct: true,
            }),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.inner.path
    }

    pub(crate) fn copy_to_destination_temp(&self) -> bool {
        self.inner.copy_to_destination_temp
    }
}

impl std::fmt::Debug for PreparedHdiffPatchOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedHdiffPatchOutput")
            .field("path", &self.inner.path)
            .field(
                "copy_to_destination_temp",
                &self.inner.copy_to_destination_temp,
            )
            .finish()
    }
}

/// Borrowed canonical view of a task that reads or writes one final file.
/// Source-specific task variants keep their scheduler data, while integrity,
/// ownership, and frontend code use this shared view.
#[derive(Debug, Clone, Copy)]
pub struct FinalFileRef<'a> {
    target: &'a Path,
    logical_path: &'a str,
    expected_hash: &'a ContentHash,
    expected_size: Option<u64>,
}

impl<'a> FinalFileRef<'a> {
    pub fn target(self) -> &'a Path {
        self.target
    }

    pub fn logical_path(self) -> &'a str {
        self.logical_path
    }

    pub fn expected_hash(self) -> &'a ContentHash {
        self.expected_hash
    }

    pub fn expected_size(self) -> Option<u64> {
        self.expected_size
    }

    pub fn expectation(self) -> ArtifactExpectation {
        ArtifactExpectation::new(
            self.logical_path,
            self.expected_hash.clone(),
            self.expected_size,
        )
    }
}

#[derive(Debug, Clone)]
pub struct FileEnsureTask {
    pub dest: PathBuf,
    pub logical_path: String,
    pub expected_hash: ContentHash,
    pub expected_size: u64,
    pub source_candidates: Vec<PathBuf>,
    pub download_url: Option<String>,
    pub allow_copy_fallback: bool,
    /// Never create hardlinks from reuse sources.
    pub copy_only: bool,
    pub prefer_reuse: bool,
    pub retry_count: u32,
    pub transfer_class: TransferClass,
    #[doc(hidden)]
    pub archive_repair: Option<Arc<ArchiveRepairSession>>,
}

#[derive(Debug)]
pub struct ReuseCandidateGroup {
    remaining: AtomicUsize,
    resolved: AtomicBool,
    copy_phase_groups: Mutex<Option<Vec<Vec<PathBuf>>>>,
    all_sources: Vec<PathBuf>,
    dest: PathBuf,
    logical_path: String,
    expected_hash: ContentHash,
    expected_size: u64,
    download_url: Option<String>,
    allow_copy_fallback: bool,
    verify_destination_fallback: bool,
    retry_count: u32,
    transfer_class: TransferClass,
    archive_repair: Option<Arc<ArchiveRepairSession>>,
}

impl ReuseCandidateGroup {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        group_count: usize,
        copy_phase_groups: Vec<Vec<PathBuf>>,
        all_sources: Vec<PathBuf>,
        dest: PathBuf,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: u64,
        download_url: Option<String>,
        allow_copy_fallback: bool,
        verify_destination_fallback: bool,
        retry_count: u32,
        transfer_class: TransferClass,
        archive_repair: Option<Arc<ArchiveRepairSession>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            remaining: AtomicUsize::new(group_count),
            resolved: AtomicBool::new(false),
            copy_phase_groups: Mutex::new(
                (!copy_phase_groups.is_empty()).then_some(copy_phase_groups),
            ),
            all_sources,
            dest,
            logical_path,
            expected_hash,
            expected_size,
            download_url,
            allow_copy_fallback,
            verify_destination_fallback,
            retry_count,
            transfer_class,
            archive_repair,
        })
    }

    pub(crate) fn is_resolved(&self) -> bool {
        self.resolved.load(Ordering::Acquire)
    }

    pub(crate) fn finish_volume(
        &self,
        copy_only: bool,
        source: Option<PathBuf>,
    ) -> Result<Vec<Task>> {
        if let Some(source) = source {
            if self
                .resolved
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Ok(Vec::new());
            }
            let remaining_source_candidates = self
                .all_sources
                .iter()
                .filter(|candidate| *candidate != &source)
                .cloned()
                .collect();
            return Ok(vec![Task::ReuseFile {
                source,
                copy_only,
                remaining_source_candidates,
                dest: self.dest.clone(),
                logical_path: self.logical_path.clone(),
                expected_hash: self.expected_hash.clone(),
                expected_size: self.expected_size,
                download_url: self.download_url.clone(),
                allow_copy_fallback: self.allow_copy_fallback,
                verify_destination_fallback: self.verify_destination_fallback,
                retry_count: self.retry_count,
                transfer_class: self.transfer_class,
                archive_repair: self.archive_repair.clone(),
            }]);
        }

        if self.remaining.fetch_sub(1, Ordering::AcqRel) != 1
            || self
                .resolved
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return Ok(Vec::new());
        }

        if let Some(copy_groups) = self.copy_phase_groups.lock().unwrap().take() {
            let group = Self::new(
                copy_groups.len(),
                Vec::new(),
                self.all_sources.clone(),
                self.dest.clone(),
                self.logical_path.clone(),
                self.expected_hash.clone(),
                self.expected_size,
                self.download_url.clone(),
                self.allow_copy_fallback,
                self.verify_destination_fallback,
                self.retry_count,
                self.transfer_class,
                self.archive_repair.clone(),
            );
            return Ok(copy_groups
                .into_iter()
                .map(|candidates| Task::VerifyReuseVolume {
                    copy_only: true,
                    candidates,
                    logical_path: self.logical_path.clone(),
                    expected_hash: self.expected_hash.clone(),
                    expected_size: self.expected_size,
                    group: group.clone(),
                })
                .collect());
        }

        destination_or_repair_tasks(
            self.dest.clone(),
            self.logical_path.clone(),
            self.expected_hash.clone(),
            self.expected_size,
            self.download_url.clone(),
            self.verify_destination_fallback,
            self.retry_count,
            self.transfer_class,
            self.archive_repair.clone(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn destination_or_repair_tasks(
    dest: PathBuf,
    logical_path: String,
    expected_hash: ContentHash,
    expected_size: u64,
    download_url: Option<String>,
    verify_destination_fallback: bool,
    retry_count: u32,
    transfer_class: TransferClass,
    archive_repair: Option<Arc<ArchiveRepairSession>>,
) -> Result<Vec<Task>> {
    let repair = download_url.map(|url| Task::Download {
        url,
        dest: dest.clone(),
        logical_path: logical_path.clone(),
        expected_hash: expected_hash.clone(),
        expected_size: Some(expected_size),
        retry_count,
        transfer_class,
        archive_repair,
        resume: None,
    });
    if verify_destination_fallback {
        return Ok(vec![Task::Verify {
            path: dest,
            logical_path,
            expected_hash,
            expected_size: Some(expected_size),
            on_fail: repair.map(Box::new),
        }]);
    }
    if let Some(repair) = repair {
        return Ok(vec![repair]);
    }
    Err(Error::Message {
        context: "Task pool error: ",
        detail: format!("no usable source candidates for {logical_path}"),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveRetention {
    Ephemeral,
    KeepFullVolumes,
}

impl ArchiveRetention {
    pub const fn from_keep_full_volumes(keep: bool) -> Self {
        if keep {
            Self::KeepFullVolumes
        } else {
            Self::Ephemeral
        }
    }

    pub const fn keeps_full_volumes(self) -> bool {
        matches!(self, Self::KeepFullVolumes)
    }
}

#[derive(Debug, Clone)]
pub struct ArchivePart {
    pub sequence: u64,
    pub url: String,
    pub dest: PathBuf,
    pub logical_path: String,
    pub expected_md5: String,
    pub expected_size: u64,
}

/// Selects the backing data for one archive flow. Both sources use the same
/// directory scan, index read, extraction, commit, and cleanup DAG.
#[derive(Debug, Clone)]
pub enum ArchiveSource {
    Remote(Vec<ArchivePart>),
    Local(Vec<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveAction {
    Extract,
    ReadDeleteList,
}

#[derive(Debug, Clone)]
pub enum Task {
    OpenArchive {
        action: ArchiveAction,
        base_name: String,
        source: ArchiveSource,
        dest: PathBuf,
        retention: ArchiveRetention,
        password: Option<String>,
        patch_options: PatchApplyOptions,
        expected_files: Arc<BTreeMap<String, GameFileEntry>>,
        excluded_commit_paths: Arc<BTreeSet<String>>,
    },
    /// A download changes from CPU preparation to async transfer when `resume`
    /// becomes `Some`; both stages retain this same canonical task payload.
    Download {
        url: String,
        dest: PathBuf,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: Option<u64>,
        retry_count: u32,
        transfer_class: TransferClass,
        #[doc(hidden)]
        archive_repair: Option<Arc<ArchiveRepairSession>>,
        #[doc(hidden)]
        resume: Option<DownloadResumeState>,
    },
    Verify {
        path: PathBuf,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: Option<u64>,
        on_fail: Option<Box<Task>>,
    },
    /// Metadata-only destination check used by normal manifest updates for
    /// files whose expected content is unchanged between manifests.
    VerifyMetadata {
        path: PathBuf,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: u64,
        on_fail: Option<Box<Task>>,
    },
    RepairFile {
        dest: PathBuf,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: u64,
        source_candidates: Vec<PathBuf>,
        download_url: Option<String>,
        allow_copy_fallback: bool,
        copy_only: bool,
        verify_destination_fallback: bool,
        retry_count: u32,
        transfer_class: TransferClass,
        archive_repair: Option<Arc<ArchiveRepairSession>>,
    },
    VerifyReuseVolume {
        copy_only: bool,
        candidates: Vec<PathBuf>,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: u64,
        group: Arc<ReuseCandidateGroup>,
    },
    ReuseFile {
        source: PathBuf,
        copy_only: bool,
        remaining_source_candidates: Vec<PathBuf>,
        dest: PathBuf,
        logical_path: String,
        expected_hash: ContentHash,
        expected_size: u64,
        download_url: Option<String>,
        allow_copy_fallback: bool,
        verify_destination_fallback: bool,
        retry_count: u32,
        transfer_class: TransferClass,
        archive_repair: Option<Arc<ArchiveRepairSession>>,
    },
    #[doc(hidden)]
    FetchArchiveRepairFile {
        repair: ArchiveFileRepairTask,
    },
    #[doc(hidden)]
    ExtractArchiveRepairFile {
        repair: ArchiveFileRepairTask,
    },
    #[doc(hidden)]
    FetchArchiveRange {
        work: Arc<ArchiveWork>,
        request: ArchiveRangeRequest,
        retry_count: u32,
        priority: ArchiveRangePriority,
    },
    #[doc(hidden)]
    DiscoverArchiveDirectory {
        work: Arc<ArchiveWork>,
        required_range: Option<std::ops::Range<u64>>,
    },
    #[doc(hidden)]
    InspectArchiveIndex {
        work: Arc<ArchiveWork>,
        directory: ArchiveDirectory,
    },
    #[doc(hidden)]
    ReadArchiveControls {
        work: Arc<ArchiveWork>,
        archive_index: Arc<ArchiveIndex>,
    },
    #[doc(hidden)]
    ProbePatchArtifact {
        patch_check: Arc<PatchCheckWork>,
        probe_index: usize,
    },
    #[doc(hidden)]
    MeasurePatchRelocation {
        patch_check: Arc<PatchCheckWork>,
    },
    #[doc(hidden)]
    SavePatchPlan {
        work: Arc<ArchiveWork>,
        archive_index: Arc<ArchiveIndex>,
        patch_check: Arc<PatchCheckWork>,
    },
    #[doc(hidden)]
    ExtractArchiveShard {
        shard: ArchiveShardTask,
    },
    #[doc(hidden)]
    RetainArchiveVolume {
        work: Arc<ArchiveWork>,
        volume_index: usize,
    },
    #[doc(hidden)]
    FinishArchive {
        work: Arc<ArchiveWork>,
    },
    #[doc(hidden)]
    PreparePatchApply {
        patch: Arc<PatchApplyWork>,
    },
    #[doc(hidden)]
    ApplyPatchEntry {
        patch: Arc<PatchApplyWork>,
        entry_index: usize,
    },
    /// Decode a prevalidated HDiff patch through compio. The temporary is
    /// carried by RAII ownership across the same-node WorkUnit continuation.
    #[doc(hidden)]
    DecodeHdiffPatchEntry {
        patch: Arc<PatchApplyWork>,
        entry_index: usize,
        #[cfg(feature = "hdiff-patch")]
        checkpoint: crate::patch_apply::hdiff_sf20::HdiffCheckpoint,
        #[cfg(feature = "hdiff-patch")]
        retained: Option<crate::task_pool::scheduler::HdiffMemoryLease>,
        prepared: PreparedHdiffPatchOutput,
    },
    /// Third scheduling WorkUnit for an HDiff entry. `TaskRun::Continue`
    /// replaces the payload of the same graph node, so this is not a new DAG
    /// dependency/correctness node.
    #[doc(hidden)]
    CommitHdiffPatchEntry {
        patch: Arc<PatchApplyWork>,
        entry_index: usize,
        prepared: PreparedHdiffPatchOutput,
    },
    #[doc(hidden)]
    ReleasePatchBase {
        patch: Arc<PatchApplyWork>,
        base: PathBuf,
    },
    #[doc(hidden)]
    ApplyPatchDeletes {
        patch: Arc<PatchApplyWork>,
    },
    #[doc(hidden)]
    CommitPatchDeferred {
        patch: Arc<PatchApplyWork>,
    },
    #[doc(hidden)]
    CleanPatchApply {
        patch: Arc<PatchApplyWork>,
        archive: Option<Arc<ArchiveWork>>,
    },
    #[doc(hidden)]
    CleanupArchive {
        work: Arc<ArchiveWork>,
    },
    ApplyExtractedVfsPatchManifest {
        install_root: PathBuf,
    },
    ApplyDeleteManifest {
        install_root: PathBuf,
    },
}

impl Task {
    /// Returns one canonical final-file view for task variants that inspect or
    /// replace a concrete destination. Composite archive and patch tasks expose
    /// their final files through their dynamic child outcomes instead.
    pub fn final_file(&self) -> Option<FinalFileRef<'_>> {
        let (target, logical_path, expected_hash, expected_size) = match self {
            Self::Download {
                dest,
                logical_path,
                expected_hash,
                expected_size,
                ..
            } => (
                dest.as_path(),
                logical_path.as_str(),
                expected_hash,
                *expected_size,
            ),
            Self::Verify {
                path,
                logical_path,
                expected_hash,
                expected_size,
                ..
            } => (
                path.as_path(),
                logical_path.as_str(),
                expected_hash,
                *expected_size,
            ),
            Self::VerifyMetadata {
                path,
                logical_path,
                expected_hash,
                expected_size,
                ..
            } => (
                path.as_path(),
                logical_path.as_str(),
                expected_hash,
                Some(*expected_size),
            ),
            Self::RepairFile {
                dest,
                logical_path,
                expected_hash,
                expected_size,
                ..
            }
            | Self::ReuseFile {
                dest,
                logical_path,
                expected_hash,
                expected_size,
                ..
            } => (
                dest.as_path(),
                logical_path.as_str(),
                expected_hash,
                Some(*expected_size),
            ),
            _ => return None,
        };
        Some(FinalFileRef {
            target,
            logical_path,
            expected_hash,
            expected_size,
        })
    }

    /// Returns the concrete destination inspected or changed by a file task.
    /// Composite archive tasks intentionally return `None`; callers must use
    /// their archive manifest when assigning path ownership.
    pub fn target_path(&self) -> Option<&Path> {
        self.final_file().map(|file| file.target())
    }

    /// Returns the user-facing logical path for a file task.
    pub fn logical_path(&self) -> Option<&str> {
        self.final_file()
            .map(|file| file.logical_path())
            .or(match self {
                Self::VerifyReuseVolume { logical_path, .. } => Some(logical_path.as_str()),
                _ => None,
            })
    }

    /// Builds a CPU-first verify/repair graph. Explicit relink mode probes reuse
    /// first, then verifies the destination before allowing a network fallback.
    pub fn ensure_file(spec: FileEnsureTask) -> Self {
        Self::ensure_file_with_check(spec, false)
    }

    /// Ensures a manifest-unchanged file by checking only existence and size
    /// before falling back to the same strong repair/materialization path.
    pub fn ensure_file_metadata(spec: FileEnsureTask) -> Self {
        Self::ensure_file_with_check(spec, true)
    }

    /// Materializes a file whose destination is known not to contain reusable
    /// content, avoiding a redundant destination verification on fresh install.
    pub fn materialize_file(spec: FileEnsureTask) -> Self {
        Self::repair_file_task(spec)
    }

    fn repair_file_task(spec: FileEnsureTask) -> Self {
        Self::RepairFile {
            dest: spec.dest,
            logical_path: spec.logical_path,
            expected_hash: spec.expected_hash,
            expected_size: spec.expected_size,
            source_candidates: spec.source_candidates,
            download_url: spec.download_url,
            allow_copy_fallback: spec.allow_copy_fallback,
            copy_only: spec.copy_only,
            verify_destination_fallback: spec.prefer_reuse,
            retry_count: spec.retry_count,
            transfer_class: spec.transfer_class,
            archive_repair: spec.archive_repair,
        }
    }

    fn ensure_file_with_check(spec: FileEnsureTask, metadata_only: bool) -> Self {
        let repair = Self::RepairFile {
            dest: spec.dest.clone(),
            logical_path: spec.logical_path.clone(),
            expected_hash: spec.expected_hash.clone(),
            expected_size: spec.expected_size,
            source_candidates: spec.source_candidates,
            download_url: spec.download_url,
            allow_copy_fallback: spec.allow_copy_fallback,
            copy_only: spec.copy_only,
            verify_destination_fallback: spec.prefer_reuse,
            retry_count: spec.retry_count,
            transfer_class: spec.transfer_class,
            archive_repair: spec.archive_repair,
        };
        if spec.prefer_reuse {
            repair
        } else if metadata_only {
            Self::VerifyMetadata {
                path: spec.dest,
                logical_path: spec.logical_path,
                expected_hash: spec.expected_hash,
                expected_size: spec.expected_size,
                on_fail: Some(Box::new(repair)),
            }
        } else {
            Self::Verify {
                path: spec.dest,
                logical_path: spec.logical_path,
                expected_hash: spec.expected_hash,
                expected_size: Some(spec.expected_size),
                on_fail: Some(Box::new(repair)),
            }
        }
    }
}
