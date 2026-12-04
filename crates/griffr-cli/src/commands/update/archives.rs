use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use griffr_hypergryph_api::types::GameFileEntry;
use griffr_runtime::task_pool::{
    plan_archive_groups, ArchiveRetention, ArchiveSource, Task, TaskGraphBuilder, TaskOutcome,
    TaskPoolRunner, TaskProgress,
};
use griffr_runtime::{
    griffr_archives_path, ArtifactClaim, ArtifactProof, PatchApplyOptions, ProgressLane,
};

use super::*;
use crate::commands::archive_graph::{
    add_file_tasks, full_archive_excluded_paths, protected_archive_paths,
};
use crate::progress::ArchiveProgress;
use crate::ui;
use crate::GlobalOptions;

#[derive(Debug, Default)]
pub(super) struct ArchiveRunResult {
    pub(super) modified_paths: Vec<String>,
    pub(super) verified_paths: Vec<ArtifactProof>,
}

fn collect_archive_result(
    outcomes: Vec<TaskOutcome>,
    expected_files: &BTreeMap<String, GameFileEntry>,
    failure_label: &str,
    failed_graph_nodes: usize,
) -> Result<ArchiveRunResult> {
    let mut modified_paths = BTreeSet::new();
    let mut verified_paths = BTreeMap::<String, ArtifactProof>::new();
    let mut failures = Vec::new();
    for event in outcomes {
        match event {
            TaskOutcome::Changed { path } => {
                modified_paths.insert(path);
            }
            TaskOutcome::ArchiveCheck { report, .. } => {
                modified_paths.extend(report.delegated_entries);
            }
            TaskOutcome::Committed { proof }
                if expected_files.contains_key(
                    &proof.logical_path().replace('\\', "/").to_ascii_lowercase(),
                ) =>
            {
                let key = proof.logical_path().replace('\\', "/").to_ascii_lowercase();
                verified_paths.insert(key, proof);
            }
            TaskOutcome::Failed { path, reason } => {
                failures.push(format!("{} ({})", path, reason));
            }
            _ => {}
        }
    }
    if !failures.is_empty() {
        anyhow::bail!(
            "{failure_label} failed for {} item(s): {}",
            failures.len(),
            failures.join(", ")
        );
    }
    if failed_graph_nodes > 0 {
        anyhow::bail!("{failure_label} has {failed_graph_nodes} failed or cancelled graph node(s)");
    }
    Ok(ArchiveRunResult {
        modified_paths: modified_paths.into_iter().collect(),
        verified_paths: verified_paths.into_values().collect(),
    })
}

/// Read the compatible patch's delete list without selecting its payload.
pub(super) fn read_patch_delete_paths(
    patch: &griffr_hypergryph_api::types::PatchInfo,
    install_path: &Path,
    task_pool_runner: &mut TaskPoolRunner,
) -> Result<Vec<PathBuf>> {
    let groups = plan_archive_groups(&patch.patches, &griffr_archives_path(install_path))?;
    let expected = groups.len();
    let tasks = groups
        .into_iter()
        .map(|group| Task::OpenArchive {
            action: griffr_runtime::task_pool::ArchiveAction::ReadDeleteList,
            base_name: group.base_name,
            source: ArchiveSource::Remote(group.parts),
            dest: install_path.to_path_buf(),
            retention: ArchiveRetention::Ephemeral,
            password: patch.cd_key.clone(),
            patch_options: Default::default(),
            expected_files: Default::default(),
            excluded_commit_paths: Default::default(),
        })
        .collect();
    let result = task_pool_runner.run_batch(tasks, TaskProgress::disabled())?;
    let mut paths = Vec::new();
    let mut lists = 0;
    for outcome in result.outcomes {
        match outcome {
            TaskOutcome::ArchiveDeletes { paths: list } => {
                paths.extend(list);
                lists += 1;
            }
            TaskOutcome::Failed { path, reason } => {
                anyhow::bail!("Failed to read official delete list for {path}: {reason}");
            }
            _ => {}
        }
    }
    if result.metrics.graph.failed_nodes != 0
        || result.metrics.graph.cancelled_nodes != 0
        || lists != expected
    {
        anyhow::bail!(
            "Official delete list read did not finish ({lists}/{expected} archive groups)"
        );
    }
    Ok(paths)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn download_and_extract_archives_from_dir(
    archives: &[griffr_hypergryph_api::types::PackFile],
    archive_dir: &Path,
    install_path: &Path,
    label: &str,
    keep_pack_archives: bool,
    archive_password: Option<&str>,
    mode: ArchiveAcquireMode,
    patch_options: &PatchApplyOptions,
    expected_files: Arc<BTreeMap<String, GameFileEntry>>,
    extra_tasks: Vec<Task>,
    extra_claims: &[ArtifactClaim],
    file_tasks_own_archive_paths: bool,
    opts: &GlobalOptions,
    task_pool_runner: &mut TaskPoolRunner,
) -> Result<ArchiveRunResult> {
    let total_size: u64 = archives.iter().map(|pack| pack.size()).sum();
    let phase_verb = match mode {
        ArchiveAcquireMode::DownloadIfMissing => "Downloading",
        ArchiveAcquireMode::RequireExisting => "Applying",
    };
    ui::print_phase(format!(
        "{phase_verb} {label} package archives ({})",
        ui::format_bytes(total_size)
    ));

    compio::fs::create_dir_all(archive_dir)
        .await
        .with_context(|| format!("Failed to create {}", archive_dir.display()))?;

    let archive_groups = plan_archive_groups(archives, archive_dir)?;

    if mode == ArchiveAcquireMode::RequireExisting {
        let excluded_commit_paths = if file_tasks_own_archive_paths {
            full_archive_excluded_paths(
                &extra_tasks,
                extra_claims,
                install_path,
                expected_files.as_ref(),
            )
        } else {
            Arc::new(protected_archive_paths())
        };
        let mut graph = TaskGraphBuilder::new();
        let mut archive_nodes = Vec::with_capacity(archive_groups.len());
        let mut verify_task_count = 0usize;
        for group in &archive_groups {
            opts.verbose(format!("queued staged update archive {}", group.base_name));
            let verify_nodes = group
                .parts
                .iter()
                .map(|part| {
                    verify_task_count = verify_task_count.saturating_add(1);
                    graph.add_root(Task::Verify {
                        path: part.dest.clone(),
                        logical_path: part.logical_path.clone(),
                        expected_hash: griffr_runtime::ContentHash::from(&part.expected_md5),
                        expected_size: Some(part.expected_size),
                        on_fail: None,
                    })
                })
                .collect::<Vec<_>>();
            archive_nodes.push(graph.add_task(
                Task::OpenArchive {
                    action: griffr_runtime::task_pool::ArchiveAction::Extract,
                    base_name: group.base_name.clone(),
                    source: ArchiveSource::Local(
                        group.parts.iter().map(|part| part.dest.clone()).collect(),
                    ),
                    dest: install_path.to_path_buf(),
                    retention: ArchiveRetention::from_keep_full_volumes(keep_pack_archives),
                    password: archive_password.map(str::to_owned),
                    patch_options: patch_options.clone(),
                    expected_files: expected_files.clone(),
                    excluded_commit_paths: excluded_commit_paths.clone(),
                },
                verify_nodes,
            )?);
        }
        let extra_task_count = extra_tasks.len();
        let (parallel_vfs, dependent_vfs) = add_file_tasks(
            &mut graph,
            extra_tasks,
            &archive_nodes,
            install_path,
            expected_files.as_ref(),
            !file_tasks_own_archive_paths,
        )?;
        opts.verbose(format!(
            "VFS/archive ownership: {parallel_vfs} independent task(s), {dependent_vfs} archive-dependent task(s)"
        ));

        let progress = ArchiveProgress::new(&format!("update.{label}.apply"), opts.verbose);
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
        let destination_verify_count = if file_tasks_own_archive_paths {
            expected_files
                .keys()
                .filter(|path| !excluded_commit_paths.contains(*path))
                .count()
        } else {
            0
        };
        let task_progress = TaskProgress::new(progress_session.sender())
            .with_verify(
                verify_lane,
                verify_task_count
                    .saturating_add(destination_verify_count)
                    .saturating_add(extra_task_count),
            )
            .with_download(download_lane)
            .with_extract(extract_lane)
            .with_commit(commit_lane)
            .with_patch(patch_lane)
            .with_delete(delete_lane);
        let result = task_pool_runner.run_install_graph(
            graph.build_checked()?,
            task_progress,
            install_path,
        )?;
        progress_session.finish();
        progress.finish();

        for outcome in &result.outcomes {
            if let TaskOutcome::ArchiveCheck { report, .. } = outcome {
                ui::print_patch_check(report);
            }
        }
        let failed_graph_nodes = result
            .metrics
            .graph
            .failed_nodes
            .saturating_add(result.metrics.graph.cancelled_nodes);
        return collect_archive_result(
            result.outcomes,
            expected_files.as_ref(),
            "Predownload archive DAG",
            failed_graph_nodes,
        );
    }

    let archive_group_count = archive_groups.len();
    let archive_verify_count = if keep_pack_archives {
        archives.len()
    } else {
        archive_group_count
    };
    let excluded_commit_paths = if file_tasks_own_archive_paths {
        full_archive_excluded_paths(
            &extra_tasks,
            extra_claims,
            install_path,
            expected_files.as_ref(),
        )
    } else {
        Arc::new(protected_archive_paths())
    };
    let mut graph = TaskGraphBuilder::new();
    let mut archive_nodes = Vec::with_capacity(archive_group_count);
    for group in archive_groups {
        opts.verbose(format!("queued archive state-machine {}", group.base_name));
        archive_nodes.push(graph.add_root(Task::OpenArchive {
            action: griffr_runtime::task_pool::ArchiveAction::Extract,
            base_name: group.base_name,
            source: ArchiveSource::Remote(group.parts),
            dest: install_path.to_path_buf(),
            retention: ArchiveRetention::from_keep_full_volumes(keep_pack_archives),
            password: archive_password.map(str::to_owned),
            patch_options: patch_options.clone(),
            expected_files: expected_files.clone(),
            excluded_commit_paths: excluded_commit_paths.clone(),
        }));
    }
    let extra_task_count = extra_tasks.len();
    let (parallel_vfs, dependent_vfs) = add_file_tasks(
        &mut graph,
        extra_tasks,
        &archive_nodes,
        install_path,
        expected_files.as_ref(),
        !file_tasks_own_archive_paths,
    )?;
    opts.verbose(format!(
        "VFS/archive ownership: {parallel_vfs} independent task(s), {dependent_vfs} archive-dependent task(s)"
    ));

    let progress = ArchiveProgress::new(&format!("update.{label}"), opts.verbose);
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
    let destination_verify_count = if file_tasks_own_archive_paths {
        expected_files
            .keys()
            .filter(|path| !excluded_commit_paths.contains(*path))
            .count()
    } else {
        0
    };
    let task_progress = TaskProgress::new(progress_session.sender())
        .with_verify(
            verify_lane,
            archive_verify_count
                .saturating_add(destination_verify_count)
                .saturating_add(extra_task_count),
        )
        .with_download(download_lane)
        .with_extract(extract_lane)
        .with_commit(commit_lane)
        .with_patch(patch_lane)
        .with_delete(delete_lane);
    let result =
        task_pool_runner.run_install_graph(graph.build_checked()?, task_progress, install_path)?;
    progress_session.finish();
    progress.finish();

    for outcome in &result.outcomes {
        if let TaskOutcome::ArchiveCheck { report, .. } = outcome {
            ui::print_patch_check(report);
        }
    }
    let failed_graph_nodes = result
        .metrics
        .graph
        .failed_nodes
        .saturating_add(result.metrics.graph.cancelled_nodes);
    collect_archive_result(
        result.outcomes,
        expected_files.as_ref(),
        "Update archive work",
        failed_graph_nodes,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn download_and_extract_archives(
    archives: &[griffr_hypergryph_api::types::PackFile],
    install_path: &Path,
    label: &str,
    keep_pack_archives: bool,
    archive_password: Option<&str>,
    patch_options: &PatchApplyOptions,
    expected_files: Arc<BTreeMap<String, GameFileEntry>>,
    extra_tasks: Vec<Task>,
    extra_claims: &[ArtifactClaim],
    file_tasks_own_archive_paths: bool,
    opts: &GlobalOptions,
    task_pool_runner: &mut TaskPoolRunner,
) -> Result<ArchiveRunResult> {
    let download_dir = griffr_archives_path(install_path);
    download_and_extract_archives_from_dir(
        archives,
        &download_dir,
        install_path,
        label,
        keep_pack_archives,
        archive_password,
        ArchiveAcquireMode::DownloadIfMissing,
        patch_options,
        expected_files,
        extra_tasks,
        extra_claims,
        file_tasks_own_archive_paths,
        opts,
        task_pool_runner,
    )
    .await
}

pub(super) async fn validate_patch_target(exe_name: &Path, install_path: &Path) -> Result<()> {
    let expected_exe = install_path.join(exe_name);
    match compio::fs::metadata(&expected_exe).await {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            anyhow::bail!("Patch target missing {}", expected_exe.display());
        }
        Err(error) => Err(error)
            .with_context(|| format!("Failed to stat patch target {}", expected_exe.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_result_includes_delegated_paths_in_integrity_selection() {
        let report = griffr_runtime::PatchCheckReport {
            archive_uncompressed_bytes: 0,
            planned_extract_bytes: 0,
            estimated_final_growth_bytes: 0,
            estimated_install_peak_bytes: 0,
            estimated_vfs_peak_bytes: 0,
            estimated_work_bytes: 0,
            available_install_bytes: None,
            available_vfs_bytes: None,
            available_work_bytes: None,
            patch_entries: 1,
            delegated_entries: vec!["data/streamingassets/vfs/missing".into()],
            delete_entries: 0,
        };
        let result = collect_archive_result(
            vec![TaskOutcome::ArchiveCheck {
                path: "patch".into(),
                report,
            }],
            &BTreeMap::new(),
            "update",
            0,
        )
        .unwrap();
        assert_eq!(result.modified_paths, ["data/streamingassets/vfs/missing"]);
    }

    #[test]
    fn archive_result_preserves_failure_reason() {
        let failure = TaskOutcome::Failed {
            path: "patch.zip".into(),
            reason: "invalid manifest base".into(),
        };
        let error =
            collect_archive_result(vec![failure], &BTreeMap::new(), "Update archive work", 1)
                .unwrap_err();
        assert!(error.to_string().contains("invalid manifest base"));
        assert!(error.to_string().contains("patch.zip"));
        let error = collect_archive_result(Vec::new(), &BTreeMap::new(), "Update archive work", 1)
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("1 failed or cancelled graph node(s)"));
    }
}
