use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use griffr_core::BackendKind;
use griffr_hypergryph_api::client::ApiClient;
use griffr_hypergryph_api::types::{GetLatestGameResponse, PackFile, PrePatchInfo};
use griffr_runtime::task_pool::{Task, TaskOutcome, TaskPoolRunner, TaskProgress};
use griffr_runtime::{
    get_patch_recovery_state, griffr_predownload_path, read_install_change,
    write_predownload_stage_metadata, InstallChangeKind, PatchRecoveryState,
    PredownloadStageMetadata, ProgressLane, StagedArchivePart, DELETE_FILES_MANIFEST_NAME,
    PATCH_MANIFEST_NAME, PATCH_STAGE_DIR,
};

use crate::progress::{ArchiveProgress, CountAndByteProgress};
use crate::ui;
use crate::{GlobalOptions, InstallTargetOverrideArgs};
use griffr_runtime::{detect_local_install, LocalInstall};

pub(crate) fn default_stage_dir(
    install_path: &Path,
    request_version: &str,
    target_version: &str,
) -> PathBuf {
    griffr_predownload_path(install_path).join(format!("{}-{}", request_version, target_version))
}

pub(crate) fn stage_dir_for_request(
    install_path: &Path,
    version_info: &GetLatestGameResponse,
    current_version: &str,
    target_version: &str,
) -> PathBuf {
    let request_version = if version_info.request_version.is_empty() {
        current_version
    } else {
        version_info.request_version.as_str()
    };
    default_stage_dir(install_path, request_version, target_version)
}

fn predownload_total_size(pre_patch: &PrePatchInfo) -> u64 {
    pre_patch
        .package_size
        .parse::<u64>()
        .unwrap_or_else(|_| pre_patch.patches.iter().map(PackFile::size).sum())
}

fn build_stage_metadata(
    local: &LocalInstall,
    pre_patch: &PrePatchInfo,
    source_version: &str,
) -> Result<PredownloadStageMetadata> {
    let game = local.require_known_game()?;
    let region = local.require_known_region()?;
    let channel = local.require_known_channel()?;
    let archives = pre_patch
        .patches
        .iter()
        .map(|patch| {
            Ok(StagedArchivePart {
                filename: patch
                    .filename()
                    .context("Failed to extract predownload archive filename")?
                    .to_string(),
                md5: patch.md5.clone(),
                size: patch.size(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(PredownloadStageMetadata {
        schema_version: PredownloadStageMetadata::SCHEMA_VERSION,
        game: game.to_string(),
        region: region.to_string(),
        channel: channel.channel().to_string(),
        sub_channel: channel.sub_channel().to_string(),
        source_version: source_version.to_string(),
        target_version: pre_patch.version.clone(),
        archives,
        created_at: chrono::Utc::now().to_rfc3339(),
    })
}

fn build_predownload_tasks(stage_dir: &Path, patches: &[PackFile]) -> Result<Vec<Task>> {
    let mut tasks = Vec::with_capacity(patches.len());
    for patch in patches {
        let filename = patch
            .filename()
            .context("Failed to extract predownload archive filename")?
            .to_string();
        let dest = stage_dir.join(&filename);
        tasks.push(Task::Verify {
            path: dest.clone(),
            logical_path: filename.clone(),
            expected_hash: griffr_runtime::ContentHash::from(&patch.md5),
            expected_size: Some(patch.size()),
            on_fail: Some(Box::new(Task::Download {
                url: patch.url.clone(),
                dest,
                logical_path: filename,
                expected_hash: griffr_runtime::ContentHash::from(&patch.md5),
                expected_size: Some(patch.size()),
                retry_count: 0,
                transfer_class: griffr_runtime::task_pool::TransferClass::General,
                archive_repair: None,
                resume: None,
            })),
        });
    }
    Ok(tasks)
}

async fn resolve_predownload_payload(
    path: &Path,
    overrides: InstallTargetOverrideArgs,
) -> Result<(
    LocalInstall,
    ApiClient,
    GetLatestGameResponse,
    PrePatchInfo,
    String,
)> {
    let local = detect_local_install(path).await?;
    if local.backend() == BackendKind::Yostar {
        anyhow::bail!("No YoStar pre-patch/predownload API was observed; staging is unsupported for this backend");
    }
    let current_version = local.require_config_ini_version()?.to_string();

    let game_id = local.require_known_game()?;
    let region_id = local.require_known_region()?;
    let channel_id = local.require_known_channel()?;
    let install_target = griffr_hypergryph_api::resolve_install_target(
        &game_id,
        region_id,
        &channel_id,
        &overrides.into(),
    )?;
    let api_client = ApiClient::new()?;
    let version_info = api_client
        .get_latest_game(&install_target.api, Some(&current_version))
        .await?;

    let pre_patch = version_info
        .pre_patch
        .as_ref()
        .filter(|pre_patch| !pre_patch.patches.is_empty())
        .cloned()
        .context("No predownload payload is available.")?;

    Ok((local, api_client, version_info, pre_patch, current_version))
}

async fn print_predownload_status(
    path: &Path,
    overrides: InstallTargetOverrideArgs,
) -> Result<(LocalInstall, GetLatestGameResponse, PrePatchInfo, String)> {
    let (local, _api_client, version_info, pre_patch, current_version) =
        resolve_predownload_payload(path, overrides).await?;
    let game_id = local.require_known_game()?;
    let region_id = local.require_known_region()?;
    let channel_id = local.require_known_channel()?;
    let stage_dir = stage_dir_for_request(
        &local.install_path,
        &version_info,
        &current_version,
        &pre_patch.version,
    );

    ui::print_phase(format!(
        "Inspecting staged update for {} (region={}, channel={}, sub-channel={}) at {}",
        game_id,
        region_id,
        channel_id.channel(),
        channel_id.sub_channel(),
        local.install_path.display()
    ));
    ui::print_info(format!(
        "Current version (config.ini): {} | Remote version: {}",
        current_version, version_info.version
    ));
    ui::print_info(format!(
        "Predownload target: {} | Parts: {} | Size: {}",
        pre_patch.version,
        pre_patch.patches.len(),
        ui::format_bytes(predownload_total_size(&pre_patch))
    ));
    ui::print_info(format!("Stage dir: {}", stage_dir.display()));

    Ok((local, version_info, pre_patch, current_version))
}

pub async fn check(
    path: PathBuf,
    overrides: InstallTargetOverrideArgs,
    _opts: GlobalOptions,
) -> Result<()> {
    let _ = print_predownload_status(&path, overrides).await?;
    Ok(())
}

pub async fn fetch(
    path: PathBuf,
    overrides: InstallTargetOverrideArgs,
    output_dir: Option<PathBuf>,
    opts: GlobalOptions,
) -> Result<()> {
    let root = griffr_runtime::resolve_install_path(&path).await?;
    if !griffr_runtime::path_is_dir_or_err(&root).await? {
        anyhow::bail!("Install directory does not exist: {}", root.display());
    }
    let _write_lock = if opts.is_dry_run() {
        None
    } else {
        Some(griffr_runtime::InstallWriteLock::acquire(&root).await?)
    };
    let (local, version_info, pre_patch, current_version) =
        print_predownload_status(&root, overrides).await?;
    let stage_dir = output_dir.unwrap_or_else(|| {
        stage_dir_for_request(
            &local.install_path,
            &version_info,
            &current_version,
            &pre_patch.version,
        )
    });

    if opts.is_dry_run() {
        opts.dry_run(format!(
            "Would stage {} update archive part(s) into {}",
            pre_patch.patches.len(),
            stage_dir.display()
        ));
        return Ok(());
    }

    compio::fs::create_dir_all(&stage_dir)
        .await
        .with_context(|| format!("Failed to create {}", stage_dir.display()))?;

    let task_pool_cfg = opts.task_pool_config();
    let mut task_pool_runner = TaskPoolRunner::new(task_pool_cfg)?;
    let tasks = build_predownload_tasks(&stage_dir, &pre_patch.patches)?;

    let progress =
        CountAndByteProgress::new("predownload.verify", "predownload.download", opts.verbose);
    let verify_lane = ProgressLane::PREDOWNLOAD_VERIFY;
    let download_lane = ProgressLane::PREDOWNLOAD_DOWNLOAD;
    let progress_session = progress.start(verify_lane, download_lane);
    let task_progress = TaskProgress::new(progress_session.sender())
        .with_verify(verify_lane, tasks.len())
        .with_download(download_lane);
    let result = task_pool_runner.run_batch(tasks, task_progress)?;
    progress_session.finish();
    progress.finish();

    let downloaded_parts = result
        .outcomes
        .iter()
        .filter(|event| matches!(event, TaskOutcome::Downloaded { .. }))
        .count();
    let failures = result
        .outcomes
        .iter()
        .filter_map(|event| match event {
            TaskOutcome::Failed { path, reason } => Some(format!("{} ({})", path, reason)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !failures.is_empty() {
        anyhow::bail!(
            "Predownload staging failed for {} item(s): {}",
            failures.len(),
            failures.join(", ")
        );
    }

    let metadata = build_stage_metadata(&local, &pre_patch, &current_version)?;
    write_predownload_stage_metadata(&stage_dir, &metadata)
        .context("Failed to persist predownload stage metadata")?;

    ui::print_success(format!(
        "Predownload staged: target={} parts={} downloaded_now={} stage_dir={}",
        pre_patch.version,
        pre_patch.patches.len(),
        downloaded_parts,
        stage_dir.display()
    ));

    Ok(())
}

pub async fn resume(path: PathBuf, opts: GlobalOptions) -> Result<()> {
    let root = griffr_runtime::resolve_install_path(&path).await?;
    if !griffr_runtime::path_is_dir_or_err(&root).await? {
        anyhow::bail!("Install directory does not exist: {}", root.display());
    }
    let _write_lock = if opts.is_dry_run() {
        None
    } else {
        Some(griffr_runtime::InstallWriteLock::acquire(&root).await?)
    };
    let mut runner = TaskPoolRunner::new(opts.task_pool_config())?;
    resume_with_pool(root, opts, &mut runner).await
}

pub(super) async fn resume_with_pool(
    path: PathBuf,
    opts: GlobalOptions,
    task_pool_runner: &mut TaskPoolRunner,
) -> Result<()> {
    let local = detect_local_install(&path).await?;
    let game_id = local.require_known_game()?;
    let region_id = local.require_known_region()?;
    let channel_id = local.require_known_channel()?;
    let install_root = local.install_path;
    let change = read_install_change(&install_root)?.context(
        "No install change marker found. Run `griffr update` to rebuild or resume the patch safely.",
    )?;
    if change.kind != InstallChangeKind::Update {
        anyhow::bail!(
            "Patch resume requires an update marker, found {} target {}",
            change.kind,
            change.target_version
        );
    }
    let persisted_target =
        griffr_core::GameTarget::hypergryph(game_id.clone(), region_id, channel_id.clone())?;
    if !change.matches_install(&persisted_target) {
        anyhow::bail!(
            "Patch resume marker belongs to {}, not {}",
            change.target,
            persisted_target
        );
    }
    let root_task = match get_patch_recovery_state(&install_root, None)? {
        PatchRecoveryState::ExtractedReady => Task::ApplyExtractedVfsPatchManifest {
            install_root: install_root.clone(),
        },
        PatchRecoveryState::DeletePending => Task::ApplyDeleteManifest {
            install_root: install_root.clone(),
        },
        PatchRecoveryState::ExtractedMissing { missing } => anyhow::bail!(
            "Extracted patch state is missing required data under {}. Missing recoverable payload/base for: {}",
            install_root.display(),
            missing.join(", ")
        ),
        PatchRecoveryState::Inconsistent { reasons } => anyhow::bail!(
            "Extracted patch state is inconsistent under {}: {}",
            install_root.display(),
            reasons.join("; ")
        ),
        PatchRecoveryState::ArchiveReady { stage_dir } => anyhow::bail!(
            "Archive-only state at {} must be applied with `update --stage-dir`, not `recover`.",
            stage_dir.display()
        ),
        PatchRecoveryState::Idle => anyhow::bail!(
            "No extracted local patch state found under {} (expected {}, {}, or {}).",
            install_root.display(),
            PATCH_MANIFEST_NAME,
            PATCH_STAGE_DIR,
            DELETE_FILES_MANIFEST_NAME
        ),
    };

    if opts.is_dry_run() {
        opts.dry_run(format!(
            "Would resume local extracted patch state at {}",
            install_root.display()
        ));
        return Ok(());
    }
    ui::print_phase(format!(
        "Resuming local extracted patch state at {}",
        install_root.display()
    ));

    let progress = ArchiveProgress::new("predownload.resume", opts.verbose);
    let verify_lane = ProgressLane::ARCHIVE_VERIFY;
    let download_lane = ProgressLane::ARCHIVE_DOWNLOAD;
    let extract_lane = ProgressLane::ARCHIVE_EXTRACT;
    let commit_lane = ProgressLane::ARCHIVE_COMMIT;
    let patch_lane = ProgressLane::ARCHIVE_PATCH;
    let delete_lane = ProgressLane::ARCHIVE_DELETE;
    let progress_session = progress.start(
        verify_lane,
        download_lane,
        extract_lane,
        commit_lane,
        patch_lane,
        delete_lane,
    );
    let task_progress = TaskProgress::new(progress_session.sender())
        .with_commit(commit_lane)
        .with_patch(patch_lane)
        .with_delete(delete_lane);
    let result = task_pool_runner.run_install_graph(
        griffr_runtime::task_pool::TaskGraph::from_tasks(vec![root_task]),
        task_progress,
        &install_root,
    )?;
    progress_session.finish();
    progress.finish();

    let failed_graph_nodes = result
        .metrics
        .graph
        .failed_nodes
        .saturating_add(result.metrics.graph.cancelled_nodes);
    let failures = result
        .outcomes
        .into_iter()
        .filter_map(|event| match event {
            TaskOutcome::Failed { path, reason } => Some(format!("{} ({})", path, reason)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !failures.is_empty() {
        anyhow::bail!(
            "Local patch resume failed for {} item(s): {}",
            failures.len(),
            failures.join(", ")
        );
    }

    if failed_graph_nodes > 0 {
        anyhow::bail!(
            "Local patch resume has {failed_graph_nodes} failed or cancelled graph node(s)"
        );
    }

    ui::print_success(
        "Local extracted patch state resumed; target integrity still needs verification",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::default_stage_dir;

    #[test]
    fn default_stage_dir_uses_private_predownload_root() {
        let install = std::path::Path::new("game");
        assert_eq!(
            default_stage_dir(install, "1.0", "1.1"),
            install.join(".griffr/predownload/1.0-1.1")
        );
    }
}
