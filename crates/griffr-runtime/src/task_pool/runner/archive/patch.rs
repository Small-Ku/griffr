use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::error::Result;
use crate::task_pool::fs_ops::{
    apply_patch_deletes, clean_patch_apply, commit_deferred_patch_files, commit_hdiff_patch_entry,
    prepare_patch_apply, prepare_patch_entry, release_patch_base, PatchEntryPreparation,
};
use crate::task_pool::graph::{GraphExpansion, TaskRun};
use crate::task_pool::types::{
    ArchiveWork, PatchApplyWork, PreparedHdiffPatchOutput, Task, WorkerEvent,
};
use crate::{entry_dependency_indices, entry_wave_indices, ArtifactSource, PlannedPatchSource};

pub(crate) fn schedule_patch_apply(
    archive: Option<Arc<ArchiveWork>>,
    patch: Arc<PatchApplyWork>,
) -> TaskRun {
    let result: Result<GraphExpansion> = (|| {
        let plan = patch.plan();
        let dependencies = entry_dependency_indices(plan)?;
        let waves = entry_wave_indices(plan)?;
        let mut expansion = GraphExpansion::new();
        let prepare = expansion.add_root(Task::PreparePatchApply {
            patch: patch.clone(),
        });
        let mut entry_nodes = vec![None; plan.entries.len()];
        let mut base_consumers = BTreeMap::<String, (PathBuf, Vec<_>)>::new();

        for wave in waves {
            for entry_index in wave {
                let mut prerequisites = vec![prepare];
                prerequisites.extend(
                    dependencies[entry_index]
                        .iter()
                        .filter_map(|index| entry_nodes[*index]),
                );
                let node = expansion.add_task(
                    Task::ApplyPatchEntry {
                        patch: patch.clone(),
                        entry_index,
                    },
                    prerequisites,
                )?;
                entry_nodes[entry_index] = Some(node);
                if let PlannedPatchSource::Hdiff { base, .. } = &plan.entries[entry_index].source {
                    base_consumers
                        .entry(crate::artifact::physical_path_key(base))
                        .or_insert_with(|| (base.clone(), Vec::new()))
                        .1
                        .push(node);
                }
            }
        }

        let mut final_entry_nodes = entry_nodes.into_iter().flatten().collect::<Vec<_>>();
        for (_, (base, consumers)) in base_consumers {
            let release = expansion.add_task(
                Task::ReleasePatchBase {
                    patch: patch.clone(),
                    base,
                },
                consumers,
            )?;
            final_entry_nodes.push(release);
        }
        if final_entry_nodes.is_empty() {
            final_entry_nodes.push(prepare);
        }
        let deletes = expansion.add_task(
            Task::ApplyPatchDeletes {
                patch: patch.clone(),
            },
            final_entry_nodes,
        )?;
        let deferred = expansion.add_task(
            Task::CommitPatchDeferred {
                patch: patch.clone(),
            },
            [deletes],
        )?;
        expansion.add_task(Task::CleanPatchApply { patch, archive }, [deferred])?;
        Ok(expansion)
    })();

    match result {
        Ok(expansion) => TaskRun::expand(expansion),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

pub(crate) fn run_prepare_patch_apply(
    patch: Arc<PatchApplyWork>,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    let total = patch.entry_count();
    if total > 0 {
        let _ = event_tx.send(WorkerEvent::progress(
            crate::ProgressPhase::Patch,
            String::new(),
            0,
            total as u64,
            false,
        ));
    }
    // Source-directed extraction already committed ordinary top-level files
    // and reported their commit progress. Patch preparation only relocates
    // deferred staged inputs into the private recovery area; do not reset the
    // public commit lane with a second 0..N sequence here.
    match prepare_patch_apply(patch.plan(), None) {
        Ok(()) => TaskRun::succeeded(),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

fn finish_patch_entry(
    patch: &PatchApplyWork,
    entry_index: usize,
    proof: crate::ArtifactProof,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    let Some(entry) = patch.entry(entry_index) else {
        return TaskRun::failed(format!("patch entry index {entry_index} is out of range"));
    };
    let (finished, report_progress) = patch.finish_entry();
    let logical = patch.plan().vfs_base_path.join(&entry.name);
    let path = logical.to_string_lossy().replace('\\', "/");
    if proof.source() != ArtifactSource::Existing {
        let _ = event_tx.send(WorkerEvent::changed(path.clone()));
    }
    let _ = event_tx.send(WorkerEvent::committed(proof));
    if report_progress {
        let _ = event_tx.send(WorkerEvent::progress(
            crate::ProgressPhase::Patch,
            path,
            finished as u64,
            patch.entry_count() as u64,
            false,
        ));
    }
    TaskRun::succeeded()
}

pub(crate) fn run_apply_patch_entry(
    patch: Arc<PatchApplyWork>,
    entry_index: usize,
    event_tx: &flume::Sender<WorkerEvent>,
    direct_write_root: Option<&std::path::Path>,
) -> TaskRun {
    match prepare_patch_entry(
        patch.plan(),
        entry_index,
        patch.verification_cache(),
        direct_write_root,
    ) {
        Ok(PatchEntryPreparation::Complete(proof)) => {
            finish_patch_entry(&patch, entry_index, proof, event_tx)
        }
        #[cfg(feature = "hdiff-patch")]
        Ok(PatchEntryPreparation::Hdiff(prepared)) => TaskRun::then(Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
            #[cfg(feature = "hdiff-patch")]
            checkpoint: Default::default(),
            #[cfg(feature = "hdiff-patch")]
            retained: None,
        }),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

#[cfg(feature = "hdiff-patch")]
pub(crate) async fn run_decode_hdiff_patch_entry(
    patch: Arc<PatchApplyWork>,
    entry_index: usize,
    prepared: PreparedHdiffPatchOutput,
    checkpoint: crate::patch_apply::hdiff_sf20::HdiffCheckpoint,
    retained: Option<crate::task_pool::scheduler::HdiffMemoryLease>,
) -> TaskRun {
    let Some(entry) = patch.entry(entry_index) else {
        return TaskRun::failed(format!("patch entry index {entry_index} is out of range"));
    };
    let PlannedPatchSource::Hdiff { base, payload, .. } = &entry.source else {
        return TaskRun::failed(format!("patch entry {entry_index} is not HDiff"));
    };
    let payload_path = patch.plan().stage_root.join(payload);
    match checkpoint
        .advance(
            base,
            &payload_path,
            prepared.path(),
            entry.expected_size,
            patch.hdiff_budget(),
        )
        .await
    {
        Ok(None) => TaskRun::then(Task::CommitHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
        }),
        Ok(Some(checkpoint)) => TaskRun::then(Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
            checkpoint,
            retained,
        }),
        Err(error) => TaskRun::failed(format!(
            "HDIFFSF20 decoding failed for {}: {error}",
            payload_path.display()
        )),
    }
}

#[cfg(not(feature = "hdiff-patch"))]
pub(crate) async fn run_decode_hdiff_patch_entry(
    _patch: Arc<PatchApplyWork>,
    _entry_index: usize,
    _prepared: PreparedHdiffPatchOutput,
) -> TaskRun {
    TaskRun::failed("HDiff patch feature is disabled")
}

pub(crate) fn run_commit_hdiff_patch_entry(
    patch: Arc<PatchApplyWork>,
    entry_index: usize,
    prepared: PreparedHdiffPatchOutput,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    match commit_hdiff_patch_entry(
        patch.plan(),
        entry_index,
        prepared.path(),
        prepared.copy_to_destination_temp(),
    ) {
        Ok(proof) => finish_patch_entry(&patch, entry_index, proof, event_tx),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

pub(crate) fn run_release_patch_base(patch: Arc<PatchApplyWork>, base: PathBuf) -> TaskRun {
    match release_patch_base(patch.plan(), &base) {
        Ok(()) => TaskRun::succeeded(),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

pub(crate) fn run_apply_patch_deletes(
    patch: Arc<PatchApplyWork>,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    let mut on_delete = |path: &std::path::Path, finished: usize, total: usize| {
        let normalized = path.to_string_lossy().replace('\\', "/");
        if finished > 0 {
            let _ = event_tx.send(WorkerEvent::changed(normalized.clone()));
        }
        if crate::task_pool::types::should_report_item_progress(finished, total) {
            let _ = event_tx.send(WorkerEvent::progress(
                crate::ProgressPhase::Delete,
                normalized,
                finished as u64,
                total as u64,
                false,
            ));
        }
    };
    match apply_patch_deletes(patch.plan(), Some(&mut on_delete)) {
        Ok(()) => TaskRun::succeeded(),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

pub(crate) fn run_commit_patch_deferred(
    patch: Arc<PatchApplyWork>,
    event_tx: &flume::Sender<WorkerEvent>,
) -> TaskRun {
    match commit_deferred_patch_files(patch.plan()) {
        Ok(()) => {
            // Deferred files become visible only here, after every patch output
            // and delete has succeeded. Report their changes at the actual
            // commit point rather than during private staging preparation.
            for path in &patch.plan().deferred_paths {
                let _ = event_tx.send(WorkerEvent::changed(
                    path.to_string_lossy().replace('\\', "/"),
                ));
            }
            TaskRun::succeeded()
        }
        Err(error) => TaskRun::failed(error.to_string()),
    }
}

pub(crate) fn run_clean_patch_apply(
    patch: Arc<PatchApplyWork>,
    archive: Option<Arc<ArchiveWork>>,
) -> TaskRun {
    if let Err(error) = clean_patch_apply(patch.plan()) {
        return TaskRun::failed(error.to_string());
    }
    let Some(archive) = archive else {
        return TaskRun::succeeded();
    };
    let mut expansion = GraphExpansion::new();
    match expansion.add_root_with_tokens(
        Task::CleanupArchive {
            work: archive.clone(),
        },
        archive.all_tokens(),
    ) {
        Ok(_) => TaskRun::expand(expansion),
        Err(error) => TaskRun::failed(error.to_string()),
    }
}
#[cfg(test)]
mod tests {
    use super::run_commit_hdiff_patch_entry;
    use crate::task_pool::graph::TaskRun;
    use crate::task_pool::types::{PatchApplyWork, PreparedHdiffPatchOutput};
    use crate::{PatchPlan, PlannedPatchEntry, PlannedPatchSource};
    use md5::Digest;
    use std::path::PathBuf;

    #[cfg(feature = "hdiff-patch")]
    #[compio::test]
    async fn native_hdiff_workunits_commit_official_reference_patch() {
        use super::{run_apply_patch_entry, run_decode_hdiff_patch_entry};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        let stage = temp.path().join("stage");
        let vfs = std::path::Path::new("Game_Data/StreamingAssets/VFS");
        let base = root.join(vfs).join("base.bin");
        let target = root.join(vfs).join("target.bin");
        let payload_rel = PathBuf::from("patch/reference.hdiff");
        let payload = stage.join(&payload_rel);
        std::fs::create_dir_all(base.parent().unwrap()).unwrap();
        std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
        let old = (0..8192)
            .map(|n| ((n * 47 + 13) % 256) as u8)
            .collect::<Vec<_>>();
        let mut expected = old.clone();
        for (i, value) in expected.iter_mut().enumerate().skip(2550).take(300) {
            *value = (((i - 2550) * 17) % 256) as u8;
        }
        std::fs::write(&base, &old).unwrap();
        std::fs::write(&target, b"previous-committed-output").unwrap();
        std::fs::write(
            &payload,
            include_bytes!("../../../patch_apply/hdiff_sf20_reference_zstd.patch"),
        )
        .unwrap();
        let patch = PatchApplyWork::new(PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: root.clone(),
            stage_root: stage,
            vfs_base_path: vfs.to_path_buf(),
            vfs_destination: root.join(vfs),
            work_dir: None,
            entries: vec![PlannedPatchEntry {
                name: "target.bin".into(),
                destination: target.clone(),
                expected_md5: griffr_core::to_hex(&md5::Md5::digest(&expected)),
                expected_size: expected.len() as u64,
                source: PlannedPatchSource::Hdiff {
                    base: base.clone(),
                    payload: payload_rel,
                    base_md5: griffr_core::to_hex(&md5::Md5::digest(&old)),
                    base_size: old.len() as u64,
                },
            }],
            delete_paths: Vec::new(),
            deferred_paths: Vec::new(),
        });
        let (tx, _rx) = flume::unbounded();
        let patch_for_graph = patch.clone();
        let next = run_apply_patch_entry(patch.clone(), 0, &tx, None);
        let TaskRun::Continue(crate::task_pool::types::Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
            checkpoint,
            ..
        }) = next
        else {
            panic!("HDiff stage must continue into compio decoder: {next:?}");
        };
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"previous-committed-output"
        );
        let temporary = prepared.path().to_path_buf();
        let decoded =
            run_decode_hdiff_patch_entry(patch, entry_index, prepared, checkpoint, None).await;
        let TaskRun::Continue(crate::task_pool::types::Task::CommitHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
        }) = decoded
        else {
            panic!("decoded output must continue into commit: {decoded:?}");
        };
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"previous-committed-output"
        );
        let committed = run_commit_hdiff_patch_entry(patch, entry_index, prepared, &tx);
        assert!(matches!(committed, TaskRun::Succeeded), "{committed:?}");
        assert_eq!(std::fs::read(&target).unwrap(), expected);
        assert!(!temporary.exists());
        assert!(payload.exists());

        // Exercise actual Dispatcher admission and same-node continuation,
        // not only the individual runner methods.
        std::fs::write(&target, b"outdated-output").unwrap();
        std::fs::write(
            &payload,
            include_bytes!("../../../patch_apply/hdiff_sf20_reference_zstd.patch"),
        )
        .unwrap();
        let patch_for_failure = patch_for_graph.clone();
        let result = crate::task_pool::run_tasks(
            vec![crate::task_pool::Task::ApplyPatchEntry {
                patch: patch_for_graph,
                entry_index: 0,
            }],
            crate::task_pool::TaskPoolConfig::default(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), expected);
        assert!(payload.exists());
        assert_eq!(result.metrics.graph.total_nodes, 1);
        assert_eq!(result.metrics.graph.succeeded_nodes, 1);
        assert_eq!(result.metrics.graph.failed_nodes, 0);

        // An invalid compressed frame must not replace a previously committed
        // destination, delete the recoverable patch input, or leak its temporary.
        std::fs::write(&target, b"keep-existing-output").unwrap();
        let mut damaged =
            include_bytes!("../../../patch_apply/hdiff_sf20_reference_zstd.patch").to_vec();
        let zstd_magic = [0x28, 0xb5, 0x2f, 0xfd];
        let offset = damaged
            .windows(4)
            .position(|window| window == zstd_magic)
            .unwrap();
        damaged[offset] = 0;
        std::fs::write(&payload, damaged).unwrap();
        let failure = crate::task_pool::run_tasks(
            vec![crate::task_pool::Task::ApplyPatchEntry {
                patch: patch_for_failure,
                entry_index: 0,
            }],
            crate::task_pool::TaskPoolConfig::default(),
        )
        .unwrap();
        assert_eq!(failure.metrics.graph.failed_nodes, 1);
        assert_eq!(std::fs::read(&target).unwrap(), b"keep-existing-output");
        assert!(payload.exists());
        let temporary_count = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".griffr.tmp."))
            .count();
        assert_eq!(temporary_count, 0);
    }

    #[cfg(feature = "hdiff-patch")]
    #[compio::test]
    async fn queued_decode_cancellation_removes_partial_candidate() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        let vfs = root.join("VFS");
        let stage = temp.path().join("stage");
        std::fs::create_dir_all(&vfs).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        let base = vfs.join("base.bin");
        let old = (0..8192)
            .map(|i| ((i * 47 + 13) % 256) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&base, &old).unwrap();
        let destination = vfs.join("target.bin");
        std::fs::write(&destination, b"existing").unwrap();
        let payload = stage.join("patch.hdiff");
        std::fs::write(
            &payload,
            include_bytes!("../../../patch_apply/hdiff_sf20_reference_tail.patch"),
        )
        .unwrap();
        let patch = PatchApplyWork::with_hdiff_budget(
            PatchPlan {
                schema_version: PatchPlan::SCHEMA_VERSION,
                install_root: root,
                stage_root: stage,
                vfs_base_path: PathBuf::from("VFS"),
                vfs_destination: vfs,
                work_dir: None,
                delete_paths: Vec::new(),
                deferred_paths: Vec::new(),
                entries: vec![PlannedPatchEntry {
                    name: "target.bin".to_string(),
                    destination: destination.clone(),
                    expected_md5: "0".repeat(32),
                    expected_size: 9093,
                    source: PlannedPatchSource::Hdiff {
                        base,
                        base_size: old.len() as u64,
                        base_md5: griffr_core::to_hex(&md5::Md5::digest(&old)),
                        payload: PathBuf::from("patch.hdiff"),
                    },
                }],
            },
            64,
        );
        let (tx, _rx) = flume::unbounded();
        let TaskRun::Continue(super::Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
            checkpoint,
            ..
        }) = super::run_apply_patch_entry(patch, 0, &tx, None)
        else {
            panic!("expected preparation to yield to decode");
        };
        let candidate = prepared.path().to_path_buf();
        let queued =
            super::run_decode_hdiff_patch_entry(patch, entry_index, prepared, checkpoint, None)
                .await;
        assert!(matches!(
            &queued,
            TaskRun::Continue(super::Task::DecodeHdiffPatchEntry { .. })
        ));
        assert!(std::fs::metadata(&candidate).unwrap().len() > 0);
        drop(queued);
        assert!(!candidate.parent().unwrap().exists());
        assert_eq!(std::fs::read(destination).unwrap(), b"existing");
        assert!(payload.exists());
    }

    #[test]
    fn hdiff_commit_runner_failure_cleans_prepared_and_preserves_regeneration_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let stage_root = temp.path().join("stage");
        let destination = install_root.join("Game_Data/StreamingAssets/VFS/output.bin");
        let payload_relative = PathBuf::from("patch/output.hdiff");
        let payload = stage_root.join(&payload_relative);
        let prepared = destination.parent().unwrap().join("prepared.tmp");
        let expected = b"expected-output";

        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
        std::fs::write(&destination, b"old-output").unwrap();
        std::fs::write(&payload, b"patch-payload").unwrap();
        std::fs::write(&prepared, b"corrupt-output").unwrap();

        let vfs_base_path = PathBuf::from("Game_Data/StreamingAssets/VFS");
        let patch = PatchApplyWork::new(PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: install_root.clone(),
            stage_root: stage_root.clone(),
            vfs_base_path: vfs_base_path.clone(),
            vfs_destination: install_root.join(&vfs_base_path),
            work_dir: None,
            entries: vec![PlannedPatchEntry {
                name: "output.bin".to_string(),
                destination: destination.clone(),
                expected_md5: griffr_core::to_hex(&md5::Md5::digest(expected)),
                expected_size: expected.len() as u64,
                source: PlannedPatchSource::Hdiff {
                    base: install_root.join("Game_Data/StreamingAssets/VFS/base.bin"),
                    payload: payload_relative,
                    base_md5: "11".repeat(16),
                    base_size: 1,
                },
            }],
            delete_paths: Vec::new(),
            deferred_paths: Vec::new(),
        });
        let (event_tx, _event_rx) = flume::unbounded();

        let failed = run_commit_hdiff_patch_entry(
            patch.clone(),
            0,
            PreparedHdiffPatchOutput::new(prepared.clone(), false),
            &event_tx,
        );

        assert!(matches!(failed, TaskRun::Failed { .. }));
        assert_eq!(std::fs::read(&destination).unwrap(), b"old-output");
        assert!(payload.exists());
        assert!(!prepared.exists());

        // A higher-level retry can regenerate phase A because the destination
        // and patch payload survived the failed phase-B continuation. Model the
        // regenerated prepared artifact and run the normal phase-B runner again.
        std::fs::write(&prepared, expected).unwrap();
        let retried = run_commit_hdiff_patch_entry(
            patch,
            0,
            PreparedHdiffPatchOutput::new(prepared.clone(), false),
            &event_tx,
        );

        assert!(matches!(retried, TaskRun::Succeeded));
        assert_eq!(std::fs::read(&destination).unwrap(), expected);
        assert!(payload.exists());
        assert!(!prepared.exists());
    }
}
