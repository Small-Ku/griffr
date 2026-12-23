use super::fs_ops::apply_delete_files_manifest_async;
use super::graph::TaskRun;
use super::types::{Task, WorkerEvent};

mod archive;
mod transfer;

pub(crate) fn run_blocking_task(
    task: Task,
    max_retries: u32,
    extraction_progress_buffer_bytes: usize,
    extract_shards: usize,
    event_tx: &flume::Sender<WorkerEvent>,
    observed_storage_read_bytes: &mut Option<u64>,
    direct_write_root: Option<&std::path::Path>,
) -> TaskRun {
    match task {
        Task::OpenArchive {
            action,
            base_name,
            source,
            dest,
            retention,
            password,
            patch_options,
            expected_files,
            excluded_commit_paths,
        } => archive::run_open_archive(
            action,
            base_name,
            source,
            dest,
            retention,
            password,
            patch_options,
            expected_files,
            excluded_commit_paths,
        ),
        Task::Verify {
            path,
            logical_path,
            expected_hash,
            expected_size,
            on_fail,
        } => {
            let (run, read_bytes) = super::verify::run_verify(
                &path,
                &logical_path,
                &expected_hash,
                expected_size,
                on_fail,
                event_tx,
            );
            *observed_storage_read_bytes = Some(read_bytes);
            run
        }
        Task::VerifyMetadata {
            path,
            logical_path,
            expected_hash,
            expected_size,
            on_fail,
        } => super::verify::run_metadata_verify(
            &path,
            &logical_path,
            &expected_hash,
            expected_size,
            on_fail,
            event_tx,
        ),
        task @ Task::Download { resume: None, .. } => {
            transfer::run_prepare_download(task, max_retries, event_tx, direct_write_root)
        }
        task @ Task::RepairFile { .. } => transfer::run_repair_file(task),
        Task::ExtractArchiveRepairFile { repair } => archive::run_extract_archive_repair_file(
            repair,
            extraction_progress_buffer_bytes,
            event_tx,
            direct_write_root,
        ),
        Task::VerifyReuseVolume {
            copy_only,
            candidates,
            logical_path,
            expected_hash,
            expected_size,
            group,
        } => transfer::run_verify_reuse_volume(
            copy_only,
            candidates,
            logical_path,
            expected_hash,
            expected_size,
            group,
        ),
        Task::DiscoverArchiveDirectory {
            work,
            required_range,
        } => archive::run_discover_archive_directory(work, required_range),
        Task::InspectArchiveIndex { work, directory } => {
            archive::run_read_archive_index(work, directory)
        }
        Task::ReadArchiveControls {
            work,
            archive_index,
        } => archive::run_read_archive_controls(work, archive_index, extract_shards, event_tx),
        Task::ProbePatchArtifact {
            patch_check,
            probe_index,
        } => archive::run_probe_patch_artifact(patch_check, probe_index),
        Task::MeasurePatchRelocation { patch_check } => {
            archive::run_measure_patch_relocation(patch_check)
        }
        Task::SavePatchPlan {
            work,
            archive_index,
            patch_check,
        } => archive::run_save_patch_plan(
            work,
            archive_index,
            patch_check,
            extract_shards,
            event_tx,
            direct_write_root,
        ),
        Task::ExtractArchiveShard { shard } => archive::run_extract_archive_shard(
            shard,
            extraction_progress_buffer_bytes,
            event_tx,
            direct_write_root,
        ),
        Task::RetainArchiveVolume { work, volume_index } => {
            archive::run_retain_archive_volume(work, volume_index, event_tx)
        }
        Task::FinishArchive { work } => archive::run_finish_archive(work),
        Task::PreparePatchApply { patch } => archive::run_prepare_patch_apply(patch, event_tx),
        Task::ApplyPatchEntry { patch, entry_index } => {
            archive::run_apply_patch_entry(patch, entry_index, event_tx, direct_write_root)
        }
        Task::CommitHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
        } => archive::run_commit_hdiff_patch_entry(patch, entry_index, prepared, event_tx),
        Task::ReleasePatchBase { patch, base } => archive::run_release_patch_base(patch, base),
        Task::ApplyPatchDeletes { patch } => archive::run_apply_patch_deletes(patch, event_tx),
        Task::CommitPatchDeferred { patch } => archive::run_commit_patch_deferred(patch, event_tx),
        Task::CleanPatchApply {
            patch,
            archive: archive_work,
        } => archive::run_clean_patch_apply(patch, archive_work),
        Task::CleanupArchive { work } => archive::run_clean_archive(work, event_tx),
        Task::ApplyExtractedVfsPatchManifest { install_root } => {
            run_apply_patch_manifest(install_root)
        }
        task @ Task::ReuseFile {
            copy_only: false, ..
        } => transfer::run_hardlink_reuse_file(task, event_tx),
        Task::Download {
            resume: Some(_), ..
        }
        | Task::FetchArchiveRepairFile { .. }
        | Task::FetchArchiveRange { .. }
        | Task::ReuseFile {
            copy_only: true, ..
        }
        | Task::ApplyDeleteManifest { .. }
        | Task::DecodeHdiffPatchEntry { .. } => {
            unreachable!("async I/O task routed to blocking runner")
        }
    }
}

pub(crate) async fn run_async_task(
    task: Task,
    max_retries: u32,
    download_progress_buffer_bytes: usize,
    user_agent: &str,
    event_tx: &flume::Sender<WorkerEvent>,
    direct_write_root: Option<&std::path::Path>,
) -> TaskRun {
    match task {
        Task::FetchArchiveRepairFile { repair } => {
            archive::run_fetch_archive_repair_file(
                repair,
                max_retries,
                download_progress_buffer_bytes,
                user_agent,
                event_tx,
            )
            .await
        }
        Task::FetchArchiveRange {
            work,
            request,
            retry_count,
            priority,
        } => {
            archive::run_fetch_archive_range(
                work,
                request,
                retry_count,
                priority,
                max_retries,
                download_progress_buffer_bytes,
                user_agent,
                event_tx,
            )
            .await
        }
        task @ Task::Download {
            resume: Some(_), ..
        } => {
            transfer::run_transfer_download(
                task,
                max_retries,
                download_progress_buffer_bytes,
                user_agent,
                event_tx,
                direct_write_root,
            )
            .await
        }
        task @ Task::ReuseFile {
            copy_only: true, ..
        } => transfer::run_copy_reuse_file(task, event_tx, direct_write_root).await,
        Task::ReuseFile {
            copy_only: false, ..
        } => unreachable!("hardlink reuse routed to async I/O runner"),
        Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
            #[cfg(feature = "hdiff-patch")]
            checkpoint,
            #[cfg(feature = "hdiff-patch")]
            retained,
            ..
        } => {
            archive::run_decode_hdiff_patch_entry(
                patch,
                entry_index,
                prepared,
                #[cfg(feature = "hdiff-patch")]
                checkpoint,
                #[cfg(feature = "hdiff-patch")]
                retained,
            )
            .await
        }
        Task::ApplyDeleteManifest { install_root } => {
            run_apply_delete_manifest(install_root, event_tx).await
        }
        _ => unreachable!("blocking task routed to async I/O runner"),
    }
}

fn run_apply_patch_manifest(install_root: std::path::PathBuf) -> TaskRun {
    let plan_path = crate::griffr_patch_path(&install_root).join(crate::PATCH_PLAN_NAME);
    let plan = if plan_path.is_file() {
        crate::patch_apply::read_patch_plan(&install_root).map(Some)
    } else {
        crate::patch_apply::plan_extracted_patch(&install_root)
    };
    match plan {
        Ok(Some(plan)) => {
            archive::schedule_patch_apply(None, super::types::PatchApplyWork::new(plan))
        }
        Ok(None) => TaskRun::then(Task::ApplyDeleteManifest { install_root }),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

async fn run_apply_delete_manifest(
    install_root: std::path::PathBuf,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    let result = apply_delete_files_manifest_async(
        &install_root,
        Some(|path: &std::path::Path, finished: usize, total: usize| {
            let normalized = path.to_string_lossy().replace('\\', "/");
            if finished > 0 {
                let _ = event_tx.send(WorkerEvent::changed(normalized.clone()));
            }
            let _ = event_tx.send(WorkerEvent::progress(
                crate::ProgressPhase::Delete,
                normalized,
                finished as u64,
                total as u64,
                false,
            ));
        }),
    )
    .await;
    match result {
        Ok(()) => TaskRun::succeeded(),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}
