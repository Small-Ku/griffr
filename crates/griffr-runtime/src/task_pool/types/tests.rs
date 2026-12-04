use super::{
    destination_or_repair_tasks, should_report_item_progress, ArchiveDirectCommitState,
    ArchiveRepairSession, ArchiveRetention, ArchiveWork, FileEnsureTask, PreparedArchive,
    PreparedHdiffPatchOutput, Task, TaskOutcome, TaskPoolConfig, TransferClass, WorkerEvent,
};
use crate::download::extractor::MultiVolumeLayout;
use crate::ContentHash;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

#[test]
fn prepared_hdiff_output_cleans_up_when_last_continuation_owner_drops() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("prepared-hdiff.tmp");
    std::fs::write(&path, b"prepared").unwrap();

    let prepared = PreparedHdiffPatchOutput::new(path.clone(), true);
    let clone = prepared.clone();
    drop(prepared);
    assert!(path.exists());
    drop(clone);
    assert!(!path.exists());
}

#[test]
fn transient_worker_progress_is_not_a_durable_outcome() {
    assert!(matches!(
        WorkerEvent::progress(
            crate::ProgressPhase::Download,
            "asset.bin".to_string(),
            64,
            128,
            false,
        ),
        WorkerEvent::Progress { .. }
    ));
    assert!(matches!(
        WorkerEvent::progress(
            crate::ProgressPhase::Patch,
            "patch.json".to_string(),
            1,
            2,
            false,
        ),
        WorkerEvent::Progress { .. }
    ));
}

#[test]
fn normal_file_ensure_starts_with_cpu_verification() {
    let task = Task::ensure_file(FileEnsureTask {
        dest: PathBuf::from("game/file.bin"),
        logical_path: "file.bin".to_string(),
        expected_hash: "00".repeat(16).into(),
        expected_size: 4,
        source_candidates: vec![PathBuf::from("reuse/file.bin")],
        download_url: Some("https://example.invalid/file.bin".to_string()),
        allow_copy_fallback: true,
        copy_only: false,
        prefer_reuse: false,
        retry_count: 0,
        transfer_class: TransferClass::General,
        archive_repair: None,
    });

    assert!(matches!(
        task,
        Task::Verify {
            on_fail: Some(repair),
            ..
        } if matches!(*repair, Task::RepairFile { .. })
    ));
}

#[test]
fn copy_only_file_ensure_preserves_copy_policy_in_repair_task() {
    let task = Task::ensure_file(FileEnsureTask {
        dest: PathBuf::from("game/file.bin"),
        logical_path: "file.bin".to_string(),
        expected_hash: "00".repeat(16).into(),
        expected_size: 4,
        source_candidates: vec![PathBuf::from("reuse/file.bin")],
        download_url: None,
        allow_copy_fallback: true,
        copy_only: true,
        prefer_reuse: false,
        retry_count: 0,
        transfer_class: TransferClass::Vfs,
        archive_repair: None,
    });

    assert!(matches!(
        task,
        Task::Verify {
            on_fail: Some(repair),
            ..
        } if matches!(*repair, Task::RepairFile { copy_only: true, .. })
    ));
}

#[test]
fn final_file_view_normalizes_static_file_task_fields() {
    let task = Task::Download {
        url: "https://example.invalid/file.bin".to_string(),
        dest: PathBuf::from("game/Data/file.bin"),
        logical_path: "Data/file.bin".to_string(),
        expected_hash: "00".repeat(16).into(),
        expected_size: Some(4),
        retry_count: 0,
        transfer_class: TransferClass::General,
        resume: None,
        archive_repair: None,
    };

    let file = task
        .final_file()
        .expect("download task must expose final file");
    assert_eq!(file.target(), std::path::Path::new("game/Data/file.bin"));
    assert_eq!(file.logical_path(), "Data/file.bin");
    assert_eq!(
        file.expected_hash(),
        &ContentHash::Md5("00000000000000000000000000000000".to_string())
    );
    assert_eq!(file.expected_size(), Some(4));
    assert_eq!(file.expectation().logical_path(), "Data/file.bin");
}

#[test]
fn explicit_relink_skips_target_verification() {
    let task = Task::ensure_file(FileEnsureTask {
        dest: PathBuf::from("game/file.bin"),
        logical_path: "file.bin".to_string(),
        expected_hash: "00".repeat(16).into(),
        expected_size: 4,
        source_candidates: vec![PathBuf::from("reuse/file.bin")],
        download_url: None,
        allow_copy_fallback: false,
        copy_only: false,
        prefer_reuse: true,
        retry_count: 0,
        transfer_class: TransferClass::Vfs,
        archive_repair: None,
    });

    assert!(matches!(
        task,
        Task::RepairFile {
            transfer_class: TransferClass::Vfs,
            ..
        }
    ));
}

#[test]
fn archive_repair_metadata_preparation_has_one_dynamic_owner() {
    let session =
        ArchiveRepairSession::new(Vec::new(), PathBuf::from("game"), Arc::new(BTreeMap::new()));

    assert!(session.try_start_prepare());
    assert!(!session.try_start_prepare());
}

#[test]
fn archive_repair_reuses_download_preparation_before_network_admission() {
    let session =
        ArchiveRepairSession::new(Vec::new(), PathBuf::from("game"), Arc::new(BTreeMap::new()));
    let tasks = destination_or_repair_tasks(
        PathBuf::from("game/file.bin"),
        "file.bin".to_string(),
        ContentHash::Md5("00".repeat(16)),
        4,
        Some("https://example.invalid/file.bin".to_string()),
        false,
        0,
        TransferClass::General,
        Some(session),
    )
    .unwrap();

    assert!(matches!(
        tasks.as_slice(),
        [Task::Download {
            archive_repair: Some(_),
            resume: None,
            ..
        }]
    ));
}

#[test]
fn relink_verifies_destination_before_repair_preparation() {
    let session =
        ArchiveRepairSession::new(Vec::new(), PathBuf::from("game"), Arc::new(BTreeMap::new()));
    let tasks = destination_or_repair_tasks(
        PathBuf::from("game/file.bin"),
        "file.bin".to_string(),
        ContentHash::Md5("00".repeat(16)),
        4,
        Some("https://example.invalid/file.bin".to_string()),
        true,
        0,
        TransferClass::General,
        Some(session),
    )
    .unwrap();

    assert!(matches!(
        tasks.as_slice(),
        [Task::Verify {
            on_fail: Some(route),
            ..
        }] if matches!(
            route.as_ref(),
            Task::Download {
                archive_repair: Some(_),
                resume: None,
                ..
            }
        )
    ));
}

#[test]
fn archive_commit_progress_is_batched_but_always_reports_completion() {
    let state = ArchiveDirectCommitState::new(33);
    for expected in 1..32 {
        assert_eq!(state.finish_file(), (expected, false));
    }
    assert_eq!(state.finish_file(), (32, true));
    assert_eq!(state.finish_file(), (33, true));
}

#[test]
fn item_progress_reports_start_batches_and_completion() {
    assert!(should_report_item_progress(0, 33));
    assert!(!should_report_item_progress(1, 33));
    assert!(should_report_item_progress(32, 33));
    assert!(should_report_item_progress(33, 33));
}

#[test]
fn changed_worker_facts_are_direct_task_outcomes() {
    assert!(matches!(
        WorkerEvent::changed("data/file.bin".to_string()),
        WorkerEvent::Outcome(TaskOutcome::Changed { path }) if path == "data/file.bin"
    ));
}

#[test]
fn durable_worker_facts_are_direct_task_outcomes() {
    assert!(matches!(
        WorkerEvent::downloaded("asset.bin".to_string(), 128),
        WorkerEvent::Outcome(TaskOutcome::Downloaded { path, bytes })
            if path == "asset.bin" && bytes == 128
    ));
}

#[test]
fn reuse_group_claims_first_verified_source_immediately() {
    let source = PathBuf::from("reuse/source.bin");
    let other = PathBuf::from("reuse/other.bin");
    let group = super::ReuseCandidateGroup::new(
        2,
        vec![vec![PathBuf::from("copy/source.bin")]],
        vec![source.clone(), other],
        PathBuf::from("game/file.bin"),
        "file.bin".to_string(),
        ContentHash::Md5("00".repeat(16)),
        4,
        None,
        true,
        false,
        0,
        TransferClass::General,
        None,
    );
    let tasks = group.finish_volume(false, Some(source.clone())).unwrap();
    assert!(matches!(
        tasks.as_slice(),
        [Task::ReuseFile { source: winner, copy_only: false, .. }] if winner == &source
    ));

    let late = group.finish_volume(false, None).unwrap();
    assert!(late.is_empty(), "late probes must not replace the winner");
}

#[test]
fn reuse_group_defers_cross_volume_copy_until_hardlink_probes_fail() {
    let copy_source = PathBuf::from("copy/source.bin");
    let group = super::ReuseCandidateGroup::new(
        2,
        vec![vec![copy_source.clone()]],
        vec![copy_source],
        PathBuf::from("game/file.bin"),
        "file.bin".to_string(),
        ContentHash::Md5("00".repeat(16)),
        4,
        None,
        true,
        false,
        0,
        TransferClass::General,
        None,
    );
    let first = group.finish_volume(false, None).unwrap();
    assert!(first.is_empty());
    let tasks = group.finish_volume(false, None).unwrap();
    assert!(matches!(
        tasks.as_slice(),
        [Task::VerifyReuseVolume {
            copy_only: true,
            ..
        }]
    ));
}

#[test]
fn archive_shard_state_waits_for_active_shards_before_cleanup() {
    let state = super::ArchiveShardRunState::new();
    state.try_begin().unwrap();
    state.try_begin().unwrap();

    let (report_failure, cleanup_staging) = state.finish(false);
    assert!(report_failure);
    assert!(!cleanup_staging);
    assert!(state.is_failed());

    let (report_failure, cleanup_staging) = state.finish(true);
    assert!(!report_failure);
    assert!(cleanup_staging);
}

#[test]
fn archive_shard_state_rejects_new_work_after_failure() {
    let state = super::ArchiveShardRunState::new();
    state.try_begin().unwrap();
    assert_eq!(state.finish(false), (true, true));
    assert_eq!(state.try_begin(), Err(true));
}

#[test]
fn archive_work_drop_removes_abandoned_staging() {
    let temp = tempfile::tempdir().unwrap();
    let volume = temp.path().join("archive.zip.001");
    std::fs::write(&volume, b"volume").unwrap();
    let staging = temp.path().join("staging");
    std::fs::create_dir(&staging).unwrap();
    std::fs::write(staging.join("partial.bin"), b"partial").unwrap();

    let layout = MultiVolumeLayout::from_expected(vec![(volume, 6)]).unwrap();
    let work = ArchiveWork::new(
        "archive".to_string(),
        layout,
        vec![None],
        temp.path().join("install"),
        ArchiveRetention::KeepFullVolumes,
        Vec::new(),
        None,
        crate::PatchApplyOptions::default(),
        std::sync::Arc::new(std::collections::BTreeMap::new()),
        std::sync::Arc::new(std::collections::BTreeSet::new()),
        crate::task_pool::ArchiveAction::Extract,
    )
    .unwrap();
    *work.prepared.lock().unwrap() = Some(PreparedArchive {
        staging_dir: staging.clone(),
        deferred_commit_paths: Vec::new(),
        patch_plan: None,
    });

    drop(work);
    assert!(!staging.exists());
}

#[test]
fn retained_remote_archive_requires_one_descriptor_per_volume() {
    let temp = tempfile::tempdir().unwrap();
    let layout = MultiVolumeLayout::from_remote(
        vec![(
            temp.path().join("archive.zip.001"),
            "https://example.invalid/archive.zip.001".to_string(),
            6,
        )],
        temp.path().join("cache"),
    )
    .unwrap();

    let error = ArchiveWork::new(
        "archive".to_string(),
        layout,
        vec![None],
        temp.path().join("install"),
        ArchiveRetention::KeepFullVolumes,
        Vec::new(),
        None,
        crate::PatchApplyOptions::default(),
        std::sync::Arc::new(std::collections::BTreeMap::new()),
        std::sync::Arc::new(std::collections::BTreeSet::new()),
        crate::task_pool::ArchiveAction::Extract,
    )
    .unwrap_err();

    assert!(error.to_string().contains("part descriptors for 1 volumes"));
}

#[test]
fn extract_slot_override_keeps_two_ready_shards_per_slot() {
    let one_slot = TaskPoolConfig::with_extract_slots(1);
    assert_eq!(one_slot.extract_slots, 1);
    assert_eq!(one_slot.extract_shards, 2);

    let two_slots = TaskPoolConfig::with_extract_slots(2);
    assert_eq!(two_slots.extract_slots, 2);
    assert_eq!(two_slots.extract_shards, 4);
}

#[test]
fn patch_output_owner_rejects_collision_without_removing_foreign_path() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("occupied");
    std::fs::create_dir(&directory).unwrap();
    let foreign = directory.join("output");
    std::fs::write(&foreign, b"foreign").unwrap();
    let error = PreparedHdiffPatchOutput::create(directory, false).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(foreign).unwrap(), b"foreign");
}
