use std::collections::BTreeSet;
use std::sync::Arc;

use crate::download::extractor::{ArchiveIndex, MultiVolumeExtractor};
use crate::error::{Error, Result};
use crate::task_pool::fs_ops::{commit_observed_artifact, create_extract_staging_dir};
use crate::task_pool::graph::TaskRun;
use crate::task_pool::types::{
    ArchiveFileRepairTask, ArchiveRepairSession, ArchiveWork, PreparedArchiveRepairGroup, Task,
    WorkerEvent,
};
use crate::{griffr_archives_path, ArtifactExpectation, ArtifactSource, PatchApplyOptions};

use super::install::prepare_remote_archive_range_work;

pub(crate) fn start_archive_repair_index(session: Arc<ArchiveRepairSession>) -> Vec<Task> {
    if !session.try_start_prepare() {
        return Vec::new();
    }

    let download_dir = griffr_archives_path(session.install_root());
    if let Err(error) = std::fs::create_dir_all(&download_dir) {
        for group_index in 0..session.group_specs().len() {
            session.set_group_failed(group_index);
        }
        tracing::warn!(
            path = %download_dir.display(),
            %error,
            "archive repair index is unavailable; direct repair remains active"
        );
        return Vec::new();
    }

    session
        .group_specs()
        .iter()
        .enumerate()
        .filter_map(|(group_index, spec)| {
            match prepare_remote_archive_range_work(
                spec.base_name.clone(),
                spec.parts.clone(),
                session.install_root().to_path_buf(),
                None,
                PatchApplyOptions::default(),
                session.expected_files().clone(),
                Arc::new(BTreeSet::new()),
                Arc::downgrade(&session),
                group_index,
            ) {
                Ok(work) => Some(Task::DiscoverArchiveDirectory {
                    work,
                    required_range: None,
                }),
                Err(error) => {
                    session.set_group_failed(group_index);
                    tracing::warn!(
                        archive = %spec.base_name,
                        %error,
                        "archive repair index is unavailable; direct repair remains active"
                    );
                    None
                }
            }
        })
        .collect()
}

pub(super) fn finish_archive_repair_index(
    work: Arc<ArchiveWork>,
    archive_index: Arc<ArchiveIndex>,
) -> Result<()> {
    let Some((session, group_index)) = work.repair_target() else {
        return Err(Error::Message {
            context: "Task pool error: ",
            detail: format!("archive {} is not repair metadata work", work.base_name),
        });
    };
    let Some(session) = session.upgrade() else {
        work.invalidate_range_cache();
        return Ok(());
    };
    let staging_dir = create_extract_staging_dir(
        session.install_root(),
        &format!("repair-{}", work.base_name),
        None,
    )?;
    let group = PreparedArchiveRepairGroup {
        work: work.clone(),
        archive_index,
        staging_dir: staging_dir.clone(),
    };
    if !session.set_group_ready(group_index, group) {
        let _ = std::fs::remove_dir_all(staging_dir);
        work.invalidate_range_cache();
    }
    Ok(())
}

fn direct_fallback(
    repair: ArchiveFileRepairTask,
    reason: impl std::fmt::Display,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    let _ = event_tx.send(WorkerEvent::Retried {
        path: repair.logical_path.clone(),
        reason: format!("archive repair failed; using individual file download: {reason}"),
    });
    let Some(url) = repair.download_url else {
        return TaskRun::failed(format!(
            "archive repair failed for {} and no individual download URL is available: {reason}",
            repair.logical_path
        ));
    };
    TaskRun::then(Task::Download {
        url,
        dest: repair.dest,
        logical_path: repair.logical_path,
        expected_hash: repair.expected_hash,
        expected_size: Some(repair.expected_size),
        retry_count: repair.retry_count,
        transfer_class: repair.transfer_class,
        archive_repair: None,
        resume: None,
    })
}

pub(crate) async fn run_fetch_archive_repair_file(
    mut repair: ArchiveFileRepairTask,
    max_retries: u32,
    progress_buffer_bytes: usize,
    user_agent: &str,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    let requests = match repair
        .work
        .layout
        .missing_range_requests([repair.source_range.clone()])
    {
        Ok(requests) => requests,
        Err(error) => return direct_fallback(repair, error, event_tx),
    };
    let mut downloaded = 0u64;
    for request in requests {
        let logical_path = format!(
            "{}#volume-{:03}:{}-{}",
            repair.work.base_name,
            request.volume_index + 1,
            request.local_range.start,
            request.local_range.end
        );
        let mut fetched = None;
        for attempt in 0..=max_retries {
            match super::fetch::fetch_archive_range_once(
                &repair.work,
                &request,
                progress_buffer_bytes,
                user_agent,
                event_tx,
            )
            .await
            {
                Ok(bytes) => {
                    fetched = Some(bytes);
                    break;
                }
                Err(error) if attempt < max_retries => {
                    let _ = event_tx.send(WorkerEvent::Retried {
                        path: logical_path.clone(),
                        reason: format!("archive range attempt {} failed: {error}", attempt + 1),
                    });
                }
                Err(error) => {
                    repair.work.invalidate_range_cache();
                    return direct_fallback(repair, error, event_tx);
                }
            }
        }
        downloaded = downloaded
            .saturating_add(fetched.expect("archive range retry loop always returns or succeeds"));
    }
    repair.source_bytes = downloaded;
    TaskRun::then(Task::ExtractArchiveRepairFile { repair })
}

pub(crate) fn run_extract_archive_repair_file(
    repair: ArchiveFileRepairTask,
    progress_buffer_bytes: usize,
    event_tx: &flume::Sender<WorkerEvent>,
    direct_write_root: Option<&std::path::Path>,
) -> TaskRun {
    let extractor = MultiVolumeExtractor::from_layout(repair.work.layout.clone());
    let expectation = ArtifactExpectation::new(
        repair.logical_path.clone(),
        repair.expected_hash.clone(),
        Some(repair.expected_size),
    );
    let mut committed_proof = None;
    // The repair task may refer to a relocated resource. Only use the direct
    // archive path when it is the exact destination claimed by this task.
    let direct_write_root = direct_write_root.filter(|root| {
        crate::task_pool::fs_ops::path_safety::archive_direct_destination(
            Some(root),
            &repair.logical_path,
            repair
                .work
                .expected_files
                .get(&repair.logical_path.to_ascii_lowercase()),
        )
        .is_some_and(|path| path == repair.dest)
    });
    let result = extractor.extract_entries_with_progress_and_file(
        &repair.staging_dir,
        None,
        &repair.archive_index,
        &[repair.entry_index],
        &repair.work.expected_files,
        progress_buffer_bytes,
        |_| {},
        direct_write_root,
        |source, _normalized, digest| {
            let digest = digest.as_ref().ok_or_else(|| Error::Message {
                context: "Extraction error: ",
                detail: format!(
                    "Archive repair entry {} has no verified digest",
                    repair.logical_path
                ),
            })?;
            committed_proof = Some(commit_observed_artifact(
                source,
                &repair.dest,
                &expectation,
                ArtifactSource::ArchiveRepair,
                digest,
            )?);
            Ok(())
        },
    );
    if let Err(error) = result {
        repair.work.invalidate_range_cache();
        return direct_fallback(repair, error, event_tx);
    }
    let Some(proof) = committed_proof else {
        return direct_fallback(
            repair,
            "archive repair extraction did not commit an artifact",
            event_tx,
        );
    };

    crate::task_pool::fs_ops::retire_download_partial(&repair.dest);

    let _ = event_tx.send(WorkerEvent::downloaded(
        repair.logical_path.clone(),
        repair.source_bytes,
    ));
    let _ = event_tx.send(WorkerEvent::changed(repair.logical_path));
    let _ = event_tx.send(WorkerEvent::committed(proof));
    TaskRun::succeeded()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use crate::griffr_archives_path;
    use crate::task_pool::types::{
        ArchivePart, ArchiveRepairGroupSpec, ArchiveRepairSession, Task,
    };

    use super::start_archive_repair_index;

    #[test]
    fn repair_metadata_reuses_archive_discovery_and_starts_once() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("game");
        let session = ArchiveRepairSession::new(
            vec![ArchiveRepairGroupSpec {
                base_name: "bundle".to_string(),
                parts: vec![ArchivePart {
                    sequence: 1,
                    url: "https://example.invalid/bundle.zip.001".to_string(),
                    dest: griffr_archives_path(&install_root).join("bundle.zip.001"),
                    logical_path: "bundle.zip.001".to_string(),
                    expected_md5: "00".repeat(16),
                    expected_size: 16,
                }],
            }],
            install_root,
            Arc::new(BTreeMap::new()),
        );

        let first = start_archive_repair_index(session.clone());
        assert!(matches!(
            first.as_slice(),
            [Task::DiscoverArchiveDirectory {
                required_range: None,
                ..
            }]
        ));
        assert!(start_archive_repair_index(session).is_empty());
    }
}
