use std::path::{Path, PathBuf};

use crate::task_pool::{
    archive_expected_files, plan_archive_groups, ArchiveRetention, ArchiveSource,
    InstallPayloadWriteMode, Task, TaskGraphBuilder, TaskOutcome, TaskPoolRunner, TaskProgress,
};
use crate::{
    ensure_game_files_from_manifest_with_pool, finish_install_change, finish_vfs_plan,
    griffr_archives_path, plan_vfs_tasks, resolve_file_reuse_roots, run_integrity_pool,
    start_install_change, streaming_assets_path, sync_launcher_metadata, ContentPlan,
    FileMaterializationConfig, GameManifestSnapshot, InstallChangeKind, InstallChangeSource,
    InstallChangeStart, InstallChangeState, InstallWriteLock, ProgressLane, VfsFilePlanOptions,
    VfsTaskPlan,
};
use anyhow::{Context, Result};
use griffr_core::{ChannelPair, GameId, GameTarget, RegionId};
use griffr_hypergryph_api::client::ApiClient;

use super::{format_bytes, InstallTargetOverrideArgs, OperationContext};
use crate::commands::archive_graph::{add_file_tasks, full_archive_excluded_paths};

/// Inputs shared by fresh install and re-entry into a matching pending install.
#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub overrides: InstallTargetOverrideArgs,
    pub force: bool,
    pub reuse_paths: Vec<PathBuf>,
    pub force_copy: bool,
}

pub async fn install_game(
    target: GameTarget,
    install_path: PathBuf,
    options: InstallOptions,
    ctx: OperationContext,
) -> Result<()> {
    target.validate()?;
    let InstallOptions {
        overrides,
        force,
        reuse_paths,
        force_copy,
    } = options;
    // Reject a populated foreign root before creating any private metadata.
    let has_entries = check_destination(&target, &install_path, force).await?;
    let (_write_lock, has_entries) = if ctx.is_dry_run() {
        (None, has_entries)
    } else {
        let lock = InstallWriteLock::acquire(&install_path).await?;
        let has_entries = check_destination(&target, &install_path, force).await?;
        (Some(lock), has_entries)
    };
    match target {
        GameTarget::Hypergryph {
            game,
            region,
            channels,
        } => {
            install_hypergryph(
                game,
                region,
                channels,
                overrides,
                install_path,
                has_entries,
                reuse_paths,
                force_copy,
                ctx,
            )
            .await
        }
        GameTarget::Yostar { game, region } => {
            super::yostar::install(
                game,
                region,
                install_path,
                has_entries,
                reuse_paths,
                force_copy,
                overrides,
                ctx,
            )
            .await
        }
    }
}

async fn check_destination(target: &GameTarget, path: &Path, force: bool) -> Result<bool> {
    let root = path.to_owned();
    let pending = crate::compat_fs::run_blocking("read install marker", move || {
        crate::read_install_change(&root)
    })
    .await?;
    let can_resume = pending.as_ref().is_some_and(|state| {
        state.kind == InstallChangeKind::Install && state.matches_install(target)
    });
    let has_entries = crate::install_has_entries(path).await?;
    if has_entries && !force && !can_resume {
        anyhow::bail!("Install path is not empty: {}", path.display());
    }
    Ok(has_entries)
}

#[allow(clippy::too_many_arguments)]
async fn install_hypergryph(
    game_id: GameId,
    region_id: RegionId,
    channel_id: ChannelPair,
    overrides: InstallTargetOverrideArgs,
    install_path: PathBuf,
    install_path_had_entries: bool,
    reuse_paths: Vec<PathBuf>,
    force_copy: bool,
    opts: OperationContext,
) -> Result<()> {
    if opts.is_dry_run() {
        opts.dry_run(format!(
            "Would install {:?} region={} {:?} into {}",
            game_id,
            region_id,
            channel_id,
            install_path.display()
        ));
        if opts.keep_pack_archives {
            opts.dry_run(
                "Would stream archive ranges during extraction, retain them, fill only missing gaps, verify each full volume, and keep the package archives.",
            );
        } else {
            opts.dry_run("Would stream required package byte ranges, verify extracted files, and remove the range cache after commit.");
        }
        if !reuse_paths.is_empty() {
            opts.dry_run(format!(
                "Would reuse files from: {}",
                reuse_paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        return Ok(());
    }

    compio::fs::create_dir_all(&install_path)
        .await
        .with_context(|| format!("Failed to create {}", install_path.display()))?;

    let api_client = ApiClient::new()?;
    let install_target = griffr_hypergryph_api::resolve_install_target(
        &game_id,
        region_id,
        &channel_id,
        &overrides.clone().into(),
    )?;
    let version_info = api_client
        .get_latest_game(&install_target.api, None)
        .await
        .context("Failed to fetch version information")?;

    let pkg = version_info
        .pkg
        .as_ref()
        .context("No package information available")?;
    let manifest_future = async {
        GameManifestSnapshot::fetch(&api_client, &version_info)
            .await
            .context("Failed to fetch the install manifest snapshot")
    };
    let vfs_future = async {
        if opts.resource_policy.uses_resource_index() {
            opts.events
                .phase("Planning VFS resources for the install DAG");
            opts.events.info(
                "VFS scope: StreamingAssets index-full (Persistent VFS setup is a separate command).",
            );
            let streaming_assets =
                streaming_assets_path(&install_path.join(install_target.data_root.clone()));
            let source_streaming_assets = reuse_paths
                .iter()
                .filter(|path| **path != install_path)
                .map(|path| streaming_assets_path(&path.join(install_target.data_root.clone())))
                .collect::<Vec<_>>();
            let rand_str = version_info.rand_str();
            match plan_vfs_tasks(
                &api_client,
                &install_target.api,
                &version_info.version,
                &rand_str,
                &streaming_assets,
                &VfsFilePlanOptions {
                    source_streaming_assets,
                    allow_repair: true,
                    allow_copy_fallback: force_copy,
                    prefer_reuse: false,
                },
            )
            .await
            .context("Failed to plan VFS tasks")?
            {
                Some(plan) => Ok(plan),
                None => {
                    opts.events.info("The selected target does not provide the launcher resource-index API. Skip VFS sync.");
                    Ok(VfsTaskPlan::default())
                }
            }
        } else {
            Ok(VfsTaskPlan::default())
        }
    };
    let (manifest_snapshot, mut vfs_plan) = futures_util::try_join!(manifest_future, vfs_future)
        .context("Failed to plan install target metadata")?;
    let total_size: u64 = pkg.packs.iter().map(|p| p.size()).sum();

    opts.events.phase(format!(
        "Installing {} (region={}, channel={}, sub-channel={}) into {}",
        game_id,
        region_id,
        channel_id.channel(),
        channel_id.sub_channel(),
        install_path.display()
    ));
    opts.events.info(format!(
        "Target version: {} | Archives: {} | Size: {}",
        version_info.version,
        pkg.packs.len(),
        format_bytes(total_size)
    ));
    if !reuse_paths.is_empty() {
        opts.events
            .info(format!("Reuse sources: {}", reuse_paths.len()));
    }

    let mut change_state = InstallChangeState::new(
        InstallChangeKind::Install,
        if opts.keep_pack_archives {
            InstallChangeSource::FullArchive
        } else {
            InstallChangeSource::Manifest
        },
        griffr_core::GameTarget::hypergryph(game_id.clone(), region_id, channel_id.clone())?,
        None,
        version_info.version.clone(),
        pkg.game_files_md5.clone(),
        if opts.keep_pack_archives {
            pkg.packs.iter().map(|part| part.md5.clone()).collect()
        } else {
            Vec::new()
        },
        opts.resource_policy.uses_resource_index(),
    );
    let task_pool_cfg = opts.task_pool_config();
    let mut task_pool = TaskPoolRunner::new(task_pool_cfg)?;

    change_state = change_state
        .with_game_files_path(manifest_snapshot.release.file_path.clone())
        .with_resource_identity(vfs_plan.identity.clone());

    let mut content_plan =
        ContentPlan::from_snapshot(&install_path, manifest_snapshot.clone(), &vfs_plan.claims)
            .context("Failed to build the install content plan")?;

    let change_start = start_install_change(&install_path, &change_state)?;
    content_plan
        .reclaim_payload_temps(change_state.sync_vfs, false)
        .await?;
    match change_start {
        InstallChangeStart::New => {}
        InstallChangeStart::Resume => {
            opts.events.info(format!(
                "Resuming unfinished install for target {}",
                change_state.target_version
            ));
        }
        InstallChangeStart::Advance => {
            opts.events.info(format!(
                "Advancing unfinished install to target {}",
                change_state.target_version
            ));
        }
    }

    // A matching marker means a previous run already selected this exact
    // release and source identity. Resume from the target manifest instead of
    // replaying every full-archive entry: correct files are verified in place,
    // missing files use reuse/archive/CDN fallbacks, and the marker remains if
    // any final path still cannot be repaired.
    if change_start == InstallChangeStart::Resume {
        opts.events
            .phase("Resuming install from the target manifest");
        let source_roots = resolve_file_reuse_roots(&game_id, &install_path, &reuse_paths).await?;
        content_plan
            .refresh_delivery(&api_client, &install_target.api)
            .await
            .context("Failed to refresh install delivery URLs")?;
        let summary = run_integrity_pool(
            &content_plan,
            crate::IntegritySelection::GameFiles,
            &[],
            true,
            InstallPayloadWriteMode::Direct,
            &source_roots,
            force_copy,
            false,
            std::mem::take(&mut vfs_plan.tasks),
            Some(&mut task_pool),
            opts.progress.clone(),
        )
        .await
        .context("Failed to resume install from the target manifest")?;
        if !summary.issues.is_empty() {
            anyhow::bail!(
                "Install resume kept the change marker because {} target file issue(s) remain",
                summary.issues.len()
            );
        }
        finish_install_change_and_metadata(
            &api_client,
            &install_target.api,
            &mut content_plan,
            &vfs_plan,
            &change_state,
        )
        .await?;
        opts.events.success("Install resume finished");
        return Ok(());
    }

    let mut already_verified_paths = Vec::new();
    if opts.keep_pack_archives {
        opts.events
            .phase("Downloading, extracting, and retaining full archives");
        let download_dir = griffr_archives_path(&install_path);
        compio::fs::create_dir_all(&download_dir)
            .await
            .with_context(|| format!("Failed to create {}", download_dir.display()))?;

        let archive_groups = plan_archive_groups(&pkg.packs, &download_dir)?;
        let expected_archive_files = archive_expected_files(manifest_snapshot.entries.clone());
        let excluded_commit_paths = full_archive_excluded_paths(
            &vfs_plan.tasks,
            &vfs_plan.claims,
            &install_path,
            expected_archive_files.as_ref(),
        );
        let archive_verify_count = pkg.packs.len();
        let mut graph = TaskGraphBuilder::new();
        let mut archive_nodes = Vec::with_capacity(archive_groups.len());
        for group in archive_groups {
            archive_nodes.push(graph.add_root(Task::OpenArchive {
                action: crate::task_pool::ArchiveAction::Extract,
                base_name: group.base_name,
                source: ArchiveSource::Remote(group.parts),
                dest: install_path.clone(),
                retention: ArchiveRetention::from_keep_full_volumes(opts.keep_pack_archives),
                password: None,
                patch_options: crate::PatchApplyOptions::default(),
                expected_files: expected_archive_files.clone(),
                excluded_commit_paths: excluded_commit_paths.clone(),
            }));
        }
        let archive_vfs_task_count = vfs_plan.tasks.len();
        let (parallel_vfs, dependent_vfs) = add_file_tasks(
            &mut graph,
            std::mem::take(&mut vfs_plan.tasks),
            &archive_nodes,
            &install_path,
            expected_archive_files.as_ref(),
            false,
        )?;
        opts.verbose(format!(
            "VFS/archive ownership: {parallel_vfs} independent task(s), {dependent_vfs} archive-dependent task(s)"
        ));

        let verify_lane = ProgressLane::ARCHIVE_VERIFY;
        let download_lane = ProgressLane::ARCHIVE_DOWNLOAD;
        let extract_lane = ProgressLane::ARCHIVE_EXTRACT;
        let commit_lane = ProgressLane::ARCHIVE_COMMIT;
        let patch_lane = ProgressLane::ARCHIVE_PATCH;
        let delete_lane = ProgressLane::ARCHIVE_DELETE;
        let task_progress = TaskProgress::new(opts.progress.clone())
            .with_verify(
                verify_lane,
                archive_verify_count
                    .saturating_add(
                        expected_archive_files
                            .keys()
                            .filter(|path| !excluded_commit_paths.contains(*path))
                            .count(),
                    )
                    .saturating_add(archive_vfs_task_count),
            )
            .with_download(download_lane)
            .with_extract(extract_lane)
            .with_commit(commit_lane)
            .with_patch(patch_lane)
            .with_delete(delete_lane);
        let result =
            task_pool.run_install_graph(graph.build_checked()?, task_progress, &install_path)?;

        for outcome in &result.outcomes {
            if let TaskOutcome::ArchiveCheck { report, .. } = outcome {
                opts.events.patch_check(report);
            }
        }

        let failed_graph_nodes = result
            .metrics
            .graph
            .failed_nodes
            .saturating_add(result.metrics.graph.cancelled_nodes);
        let mut failures = Vec::new();
        for event in result.outcomes {
            match event {
                TaskOutcome::Committed { proof }
                    if expected_archive_files.contains_key(
                        &proof.logical_path().replace('\\', "/").to_ascii_lowercase(),
                    ) =>
                {
                    already_verified_paths.push(proof);
                }
                TaskOutcome::Failed { path, reason } => {
                    failures.push(format!("{} ({})", path, reason));
                }
                _ => {}
            }
        }
        if failed_graph_nodes > 0 || !failures.is_empty() {
            anyhow::bail!(
                "Install archive work failed for {} reported item(s) and {} failed or cancelled graph node(s): {}",
                failures.len(),
                failed_graph_nodes,
                failures.join(", ")
            );
        }
    } else {
        opts.events.phase("Materializing target files");
        let source_roots = resolve_file_reuse_roots(&game_id, &install_path, &reuse_paths).await?;
        content_plan
            .refresh_delivery(&api_client, &install_target.api)
            .await
            .context("Failed to refresh install delivery URLs before file ensure")?;
        let core_game_entries = content_plan.core_game_entries();
        let files_path = content_plan.snapshot().package.file_path.clone();
        let ensured = ensure_game_files_from_manifest_with_pool(
            &install_path,
            &files_path,
            &core_game_entries,
            &FileMaterializationConfig {
                allow_copy_fallback: force_copy,
                dry_run: false,
                source_roots,
                archive_packs: content_plan.snapshot().package.packs.clone(),
                skip_destination_check: !install_path_had_entries,
                write_mode: InstallPayloadWriteMode::Direct,
            },
            Some(&mut task_pool),
            opts.progress.clone(),
        )
        .await
        .context("Failed to ensure files during install")?;
        opts.events.info(format!(
            "Ensured files: reused={} downloaded={}",
            ensured.reused_files, ensured.downloaded_files
        ));
        if !ensured.issues.is_empty() {
            anyhow::bail!(
                "Install file ensure work finished with {} issue(s)",
                ensured.issues.len()
            );
        }
        already_verified_paths.extend(ensured.verified_artifacts);
    }

    content_plan
        .refresh_delivery(&api_client, &install_target.api)
        .await
        .context("Failed to refresh final install delivery URLs")?;
    let summary = run_integrity_pool(
        &content_plan,
        crate::IntegritySelection::GameFiles,
        &already_verified_paths,
        true,
        InstallPayloadWriteMode::Direct,
        &[],
        false,
        false,
        std::mem::take(&mut vfs_plan.tasks),
        Some(&mut task_pool),
        opts.progress.clone(),
    )
    .await?;
    if !summary.issues.is_empty() {
        for issue in summary.issues.iter().take(20) {
            opts.events.warning(format!(
                "integrity issue path={} kind={:?} expected_size={} actual_size={:?} expected_md5={} actual_md5={:?}",
                issue.path,
                issue.kind,
                issue.expected_size,
                issue.actual_size,
                issue.expected_hash,
                issue.actual_hash
            ));
        }
        anyhow::bail!(
            "Post-install integrity still reports {} game-file issue(s)",
            summary.issues.len()
        );
    }

    finish_install_change_and_metadata(
        &api_client,
        &install_target.api,
        &mut content_plan,
        &vfs_plan,
        &change_state,
    )
    .await?;

    opts.events.success("Install finished");
    Ok(())
}

async fn finish_install_change_and_metadata(
    api_client: &ApiClient,
    api_target: &griffr_hypergryph_api::ApiTarget,
    content_plan: &mut ContentPlan,
    vfs_plan: &VfsTaskPlan,
    change_state: &InstallChangeState,
) -> Result<()> {
    let install_path = content_plan.install_root().to_path_buf();
    finish_vfs_plan(&install_path, vfs_plan, true)
        .await
        .context("Failed to finish the resource baseline after install verification")?;
    content_plan
        .refresh_delivery(api_client, api_target)
        .await
        .context("Failed to refresh launcher metadata URLs")?;
    sync_launcher_metadata(api_client, &install_path, content_plan.snapshot())
        .await
        .context("Failed to sync launcher metadata after install verification")?;
    content_plan
        .reclaim_payload_temps(change_state.sync_vfs, true)
        .await?;
    finish_install_change(&install_path, change_state)
        .context("Failed to remove the install change marker")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_entrypoint_rejects_foreign_destinations_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("keep"), b"existing folder").unwrap();
        let target = GameTarget::yostar(GameId::ARKNIGHTS, RegionId::En).unwrap();
        let result = compio::runtime::Runtime::new()
            .unwrap()
            .block_on(install_game(
                target,
                temp.path().to_owned(),
                InstallOptions::default(),
                OperationContext::default(),
            ));
        assert!(result.unwrap_err().to_string().contains("not empty"));
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
        assert_eq!(
            std::fs::read(temp.path().join("keep")).unwrap(),
            b"existing folder"
        );
    }

    #[test]
    fn shared_install_entrypoint_plans_both_providers_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = compio::runtime::Runtime::new().unwrap();
        let targets = [
            GameTarget::hypergryph(
                GameId::ENDFIELD,
                RegionId::Sg,
                ChannelPair::parse(RegionId::Sg, None, None).unwrap(),
            )
            .unwrap(),
            GameTarget::yostar(GameId::ARKNIGHTS, RegionId::En).unwrap(),
        ];
        for target in targets {
            let path = temp.path().join(target.game().as_str());
            let (events, receiver) = super::super::EventSender::channel();
            runtime
                .block_on(install_game(
                    target,
                    path.clone(),
                    InstallOptions::default(),
                    OperationContext {
                        dry_run: true,
                        events,
                        ..Default::default()
                    },
                ))
                .unwrap();
            assert!(!path.exists());
            assert!(matches!(
                receiver.try_recv(),
                Some(super::super::CommandEvent::DryRun(_))
            ));
        }
    }
}
