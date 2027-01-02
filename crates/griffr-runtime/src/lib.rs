#![allow(clippy::too_many_arguments, clippy::type_complexity)]

mod download;
pub mod error;

pub mod admin;
mod artifact;
pub mod commands;
mod compat_fs;
mod content_plan;
mod file_allocation;
pub mod files;
mod hash;
mod http_download;
mod install_change;
mod integrity;
pub mod issues;
pub mod launcher;
mod launcher_metadata;
mod local_install;
mod local_report;
mod media_cache;
mod patch_apply;
mod paths;
mod progress;
pub mod task_pool;
#[cfg(test)]
mod test_checkpoint;
mod update_plan;
mod yostar_files;
mod yostar_metadata;

pub use admin::{ensure_admin, is_running_as_admin, restart_as_admin};
pub(crate) use artifact::ArtifactDigest;
pub use artifact::{ArtifactClaim, ArtifactExpectation, ArtifactProof, ArtifactSource};
pub(crate) use compat_fs::dir_size_sync;
pub use compat_fs::{
    collect_files_recursive, copy_dir_recursive, dir_size, directory_has_entries,
    list_files_with_extension, path_is_dir, path_is_dir_or_err, path_is_file, read_link,
    remove_dir_all, remove_empty_dir, remove_empty_dirs_recursive, CopyStats,
};
pub use content_plan::{
    ContentDomain, ContentPlan, ContentProvider, GameManifestSnapshot, PlannedContent,
    ReleaseIdentity,
};
pub(crate) use file_allocation::preallocate_file;
pub use files::reuse::{
    ensure_game_files_from_manifest_with_pool, ensure_manifest_delta_with_pool,
    inspect_reuse_installations, read_local_game_files, resolve_file_reuse_roots,
    FileEnsureSummary, FileMaterializationConfig,
};
pub use files::vfs::{
    commit_vfs_manifests, download_vfs_resources, finish_vfs_plan, get_vfs_resource_info,
    plan_persistent_vfs_tasks, plan_vfs_tasks, prune_update_resources,
    read_resource_baseline_files, setup_persistent_vfs, ManagedResourceFile, PersistentVfsConfig,
    PersistentVfsFileSet, PersistentVfsPlan, PersistentVfsResult, ResourceIdentity,
    ResourceManifestIdentity, VfsFilePlanOptions, VfsManifestCommit, VfsTaskPlan, VfsUpdateResult,
};
pub use hash::ContentHash;
pub(crate) use hash::ContentHasher;
pub use http_download::{download_file, download_file_with_verify};
pub use install_change::{
    ensure_install_ready, finish_install_change, has_private_install_state, install_has_entries,
    read_install_change, start_install_change, InstallChangeKind, InstallChangeSource,
    InstallChangeStart, InstallChangeState, InstallWriteLock, INSTALL_CHANGE_STATE_NAME,
};
pub use integrity::{run_integrity_pool, IntegrityRunSummary, IntegritySelection};
pub use issues::{FileIssue, FileIssueKind};
pub use launcher::{GameProcess, Launcher, WineConfig};
pub use launcher_metadata::sync_launcher_metadata;
pub use local_install::{
    decrypt_config_ini, detect_local_install, resolve_install_path, resolve_named_path,
    LocalInstall, LocalInstallMetadata, ParsedConfigIni,
};
pub use local_report::{
    compute_launch_state, inspect_local, prepare_launch, query_remote_release, InstallSnapshot,
    LaunchPlan, LocalInstallInfo, RemoteReleaseInfo,
};
pub use media_cache::{
    cache_media_image, catalog_artwork_from_batch_bytes, fetch_catalog_artwork, fetch_game_icon,
    fetch_launcher_media, launcher_media_from_batch_bytes, launcher_media_from_yostar_bytes,
    safe_external_url, strip_html_tags, CachedGameIcon, CatalogArtwork, LauncherMedia, MediaLocale,
    NewsBanner, NewsItem, NewsSection,
};
pub use patch_apply::{
    available_space, check_patch_archives, discard_incomplete_patch_apply,
    get_patch_recovery_state, read_asset_storage_layout, read_predownload_stage_metadata,
    write_predownload_stage_metadata, AssetStorageLayout, PatchApplyOptions, PatchCheckReport,
    PatchPlan, PatchRecoveryState, PlannedPatchEntry, PlannedPatchSource, PredownloadStageMetadata,
    StagedArchivePart, ASSET_STORAGE_METADATA_NAME, PATCH_DEFERRED_DIR, PATCH_PLAN_NAME,
    PREDOWNLOAD_STAGE_METADATA_NAME,
};
pub(crate) use patch_apply::{
    build_patch_plan_with_probe_cache, entry_dependency_indices, entry_wave_indices,
    plan_patch_probes, write_patch_plan, PatchArtifactProbe, PatchProbePlan,
};
pub use paths::{
    griffr_archives_path, griffr_patch_path, griffr_path, griffr_predownload_path,
    is_griffr_private_path, is_launcher_metadata_path, is_resource_baseline_path,
    normalize_logical_path, persistent_path, resource_manifest_filename, resource_manifest_url,
    streaming_assets_path, vfs_path, ResourceManifestKind, DELETE_FILES_MANIFEST_NAME,
    GRIFFR_ARCHIVES_DIR, GRIFFR_DIR, GRIFFR_PATCH_DIR, GRIFFR_PREDOWNLOAD_DIR,
    PATCH_DIFF_STAGE_DIR, PATCH_FILES_STAGE_DIR, PATCH_MANIFEST_NAME, PATCH_STAGE_DIR,
    PERSISTENT_DIR, RESOURCE_GROUP_BASE, RESOURCE_GROUP_MAIN, STREAMING_ASSETS_DIR, VFS_DIR,
};
pub use progress::{
    PathAttemptKind, PathOutcome, PathOutcomeSummary, PathOutcomeTracker, PathReuseMethod,
    ProgressLane, ProgressPhase, ProgressReceiver, ProgressScope, ProgressSender, ProgressUnit,
    ProgressUpdate,
};
pub use update_plan::{
    estimate_content_delta, estimate_manifest_delta, patch_group_beats_manifest_sources,
    resolve_staged_patch_recovery_dir, select_archive_package, selected_archive_download,
    staged_patch_request_version, ArchiveDownloadSummary, ArchivePackageKind,
    ManifestDeltaEstimate,
};
pub use yostar_files::{
    check_yostar_file_metadata_with_pool, cleanup_yostar_obsolete_files,
    ensure_yostar_files_with_pool, verify_yostar_files_with_pool, YostarCleanupSummary,
};
pub use yostar_metadata::{
    build_yostar_metadata, read_yostar_metadata, validate_remote_yostar_manifest,
    write_yostar_metadata, YostarLauncherConfig, YostarLocalManifest, YostarLocalManifestEntry,
    YostarLocalMetadata, YOSTAR_LAUNCHER_CONFIG_NAME, YOSTAR_MANIFEST_NAME,
};
