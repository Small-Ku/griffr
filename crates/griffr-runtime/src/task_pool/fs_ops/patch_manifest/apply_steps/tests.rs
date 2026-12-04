use super::*;
use crate::task_pool::verify::{file_md5, VerifiedArtifactCache};
use crate::{griffr_patch_path, PlannedPatchEntry, PlannedPatchSource};
use md5::Digest;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

fn plan(
    install_root: &Path,
    stage_root: &Path,
    entries: Vec<PlannedPatchEntry>,
    delete_paths: Vec<PathBuf>,
    deferred_paths: Vec<PathBuf>,
) -> PatchPlan {
    PatchPlan {
        schema_version: PatchPlan::SCHEMA_VERSION,
        install_root: install_root.to_path_buf(),
        stage_root: stage_root.to_path_buf(),
        vfs_base_path: PathBuf::from("Game_Data/StreamingAssets/VFS"),
        vfs_destination: install_root.join("Game_Data/StreamingAssets/VFS"),
        work_dir: None,
        entries,
        delete_paths,
        deferred_paths,
    }
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn resume_patch_apply_decodes_hdiff_with_compio() {
    resume_hdiff_contract_case(false);
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn unsupported_hdiff_recovery_rejects_before_mutation() {
    resume_hdiff_contract_case(true);
}

#[cfg(feature = "hdiff-patch")]
fn resume_hdiff_contract_case(unsupported: bool) {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("staging");
    let base = install_root.join("Game_Data/StreamingAssets/VFS/base.bin");
    let payload_relative = PathBuf::from("vfs_files/vfs_patch/output.hdiff");
    let payload = stage_root.join(&payload_relative);
    let destination = install_root.join("Game_Data/StreamingAssets/VFS/output.bin");
    std::fs::create_dir_all(base.parent().unwrap()).unwrap();
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    let old = (0..8192)
        .map(|i| ((i * 47 + 13) % 256) as u8)
        .collect::<Vec<_>>();
    let mut expected = old.clone();
    expected.extend((0..901).map(|i| ((i * 13 + 3) % 256) as u8));
    std::fs::write(&base, &old).unwrap();
    std::fs::write(
        &payload,
        if unsupported {
            &b"HDIFFSF20&zlib\0"[..]
        } else {
            &include_bytes!("../../../../patch_apply/hdiff_sf20_reference_tail.patch")[..]
        },
    )
    .unwrap();
    std::fs::write(install_root.join("obsolete.bin"), b"keep until accepted").unwrap();
    let expected_path = temp.path().join("expected.bin");
    std::fs::write(&expected_path, &expected).unwrap();
    let entry = PlannedPatchEntry {
        name: "output.bin".to_string(),
        destination: destination.clone(),
        expected_md5: file_md5(&expected_path).unwrap(),
        expected_size: expected.len() as u64,
        source: PlannedPatchSource::Hdiff {
            base: base.clone(),
            payload: payload_relative,
            base_md5: file_md5(&base).unwrap(),
            base_size: old.len() as u64,
        },
    };
    let existing = destination.with_file_name("already.bin");
    std::fs::write(&existing, &expected).unwrap();
    let already_committed = PlannedPatchEntry {
        name: "already.bin".to_string(),
        destination: existing,
        expected_md5: entry.expected_md5.clone(),
        expected_size: entry.expected_size,
        source: PlannedPatchSource::Hdiff {
            base: base.with_file_name("removed-base.bin"),
            payload: PathBuf::from("vfs_files/vfs_patch/removed-payload.hdiff"),
            base_md5: file_md5(&base).unwrap(),
            base_size: old.len() as u64,
        },
    };
    let plan = plan(
        &install_root,
        &stage_root,
        vec![already_committed, entry],
        vec![PathBuf::from("obsolete.bin")],
        Vec::new(),
    );

    write_patch_plan(&plan).unwrap();
    let result = crate::task_pool::run_tasks(
        vec![crate::task_pool::Task::ApplyExtractedVfsPatchManifest {
            install_root: install_root.clone(),
        }],
        crate::task_pool::TaskPoolConfig::default(),
    )
    .unwrap();
    if unsupported {
        assert!(result.metrics.graph.failed_nodes > 0, "{result:?}");
        assert!(format!("{:?}", result.outcomes).contains("unsupported HDiff format"));
        assert_eq!(
            std::fs::read(install_root.join("obsolete.bin")).unwrap(),
            b"keep until accepted"
        );
        assert_eq!(std::fs::read(&base).unwrap(), old);
        assert!(payload.exists());
        assert!(!destination.exists());
        return;
    }
    assert_eq!(result.metrics.graph.failed_nodes, 0, "{result:?}");
    let proofs = result
        .outcomes
        .into_iter()
        .filter_map(|outcome| match outcome {
            crate::task_pool::TaskOutcome::Committed { proof } => Some(proof),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(proofs.len(), 2);
    assert!(proofs
        .iter()
        .any(|proof| proof.source() == crate::ArtifactSource::Existing));
    assert_eq!(std::fs::read(destination).unwrap(), expected);
    assert!(!griffr_patch_path(&install_root).exists());
}

#[test]
fn patch_apply_defers_version_marker_and_preserves_final_output() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let output = install_root.join("Game_Data/StreamingAssets/VFS/final.bin");
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&stage_root).unwrap();
    std::fs::write(&output, b"final").unwrap();
    std::fs::write(stage_root.join("config.ini"), b"version=2").unwrap();
    std::fs::write(stage_root.join("top-level.bin"), b"replacement").unwrap();
    std::fs::write(install_root.join("config.ini"), b"version=1").unwrap();

    let plan = plan(
        &install_root,
        &stage_root,
        vec![PlannedPatchEntry {
            name: "final.bin".to_string(),
            destination: output.clone(),
            expected_md5: file_md5(&output).unwrap(),
            expected_size: 5,
            source: PlannedPatchSource::AlreadyPresent,
        }],
        Vec::new(),
        vec![PathBuf::from("config.ini")],
    );

    write_patch_plan(&plan).unwrap();
    let result = crate::task_pool::run_tasks(
        vec![crate::task_pool::Task::ApplyExtractedVfsPatchManifest {
            install_root: install_root.clone(),
        }],
        crate::task_pool::TaskPoolConfig::default(),
    )
    .unwrap();
    assert_eq!(result.metrics.graph.failed_nodes, 0, "{result:?}");
    let proofs = result
        .outcomes
        .into_iter()
        .filter_map(|outcome| match outcome {
            crate::task_pool::TaskOutcome::Committed { proof } => Some(proof),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(proofs.len(), 1);
    assert_eq!(
        proofs[0].logical_path(),
        "Game_Data/StreamingAssets/VFS/final.bin"
    );
    assert_eq!(proofs[0].source(), crate::ArtifactSource::Existing);
    assert_eq!(std::fs::read(&output).unwrap(), b"final");
    assert_eq!(
        std::fs::read(install_root.join("top-level.bin")).unwrap(),
        b"replacement"
    );
    assert_eq!(
        std::fs::read(install_root.join("config.ini")).unwrap(),
        b"version=2"
    );
    assert!(!stage_root.exists());
    assert!(!griffr_patch_path(&install_root).exists());
}

#[test]
fn plan_rejects_delete_manifest_conflict_with_output() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let output = install_root.join("Game_Data/StreamingAssets/VFS/final.bin");
    let plan = plan(
        &install_root,
        &stage_root,
        vec![PlannedPatchEntry {
            name: "final.bin".to_string(),
            destination: output,
            expected_md5: "a".to_string(),
            expected_size: 1,
            source: PlannedPatchSource::AlreadyPresent,
        }],
        vec![PathBuf::from("Game_Data/StreamingAssets/VFS/final.bin")],
        Vec::new(),
    );

    assert!(plan.validate().is_err());
}

#[test]
fn application_revalidates_persisted_base_metadata() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let base = install_root.join("Game_Data/StreamingAssets/VFS/base.bin");
    std::fs::create_dir_all(base.parent().unwrap()).unwrap();
    std::fs::write(&base, b"changed").unwrap();

    let entry = PlannedPatchEntry {
        name: "output.bin".to_string(),
        destination: install_root.join("Game_Data/StreamingAssets/VFS/output.bin"),
        expected_md5: "00000000000000000000000000000000".to_string(),
        expected_size: 1,
        source: PlannedPatchSource::Hdiff {
            base,
            payload: PathBuf::from("vfs_files/vfs_patch/output.patch"),
            base_md5: "11111111111111111111111111111111".to_string(),
            base_size: 7,
        },
    };
    let plan = plan(
        &install_root,
        &stage_root,
        vec![entry.clone()],
        Vec::new(),
        Vec::new(),
    );

    let error =
        prepare_planned_entry(&plan, &entry, &VerifiedArtifactCache::default(), None).unwrap_err();
    assert!(error
        .to_string()
        .contains("failed verification before applying"));
}

#[test]
fn prepared_hdiff_commit_preserves_bytes_and_integrity() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let destination = install_root.join("Game_Data/StreamingAssets/VFS/output.bin");
    let payload_relative = PathBuf::from("patch/output.hdiff");
    let payload = stage_root.join(&payload_relative);
    let prepared = destination.parent().unwrap().join("prepared.tmp");
    let bytes = b"phase-split-output";
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    std::fs::write(&payload, b"patch-payload").unwrap();
    std::fs::write(&prepared, bytes).unwrap();
    let entry = PlannedPatchEntry {
        name: "output.bin".to_string(),
        destination: destination.clone(),
        expected_md5: griffr_core::to_hex(&md5::Md5::digest(bytes)),
        expected_size: bytes.len() as u64,
        source: PlannedPatchSource::Hdiff {
            base: destination.parent().unwrap().join("base.bin"),
            payload: payload_relative,
            base_md5: "11".repeat(16),
            base_size: 1,
        },
    };
    let plan = plan(
        &install_root,
        &stage_root,
        vec![entry.clone()],
        Vec::new(),
        Vec::new(),
    );

    let proof = commit_prepared_hdiff_entry(&plan, &entry, &prepared, false).unwrap();

    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    assert_eq!(proof.source(), crate::ArtifactSource::HdiffPatch);
    assert_eq!(proof.observed_size(), bytes.len() as u64);
    assert!(!prepared.exists());
    assert!(payload.exists());
}

#[test]
fn prepared_hdiff_commit_primitive_preserves_inputs_for_caller_managed_retry() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let destination = install_root.join("Game_Data/StreamingAssets/VFS/output.bin");
    let payload_relative = PathBuf::from("patch/output.hdiff");
    let payload = stage_root.join(&payload_relative);
    let prepared = destination.parent().unwrap().join("prepared.tmp");
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    std::fs::write(&destination, b"old-output").unwrap();
    std::fs::write(&payload, b"patch-payload").unwrap();
    std::fs::write(&prepared, b"corrupt-output").unwrap();
    let entry = PlannedPatchEntry {
        name: "output.bin".to_string(),
        destination: destination.clone(),
        expected_md5: griffr_core::to_hex(&md5::Md5::digest(b"expected-output")),
        expected_size: b"expected-output".len() as u64,
        source: PlannedPatchSource::Hdiff {
            base: destination.parent().unwrap().join("base.bin"),
            payload: payload_relative,
            base_md5: "11".repeat(16),
            base_size: 1,
        },
    };
    let plan = plan(
        &install_root,
        &stage_root,
        vec![entry.clone()],
        Vec::new(),
        Vec::new(),
    );

    let error = commit_prepared_hdiff_entry(&plan, &entry, &prepared, false).unwrap_err();

    assert!(error.to_string().contains("failed verification"));
    assert_eq!(std::fs::read(&destination).unwrap(), b"old-output");
    assert!(prepared.exists());
    assert!(payload.exists());

    // The low-level primitive leaves both the prepared output and patch payload
    // intact while its caller retains ownership, so a caller-managed retry can
    // reuse that artifact. The production runner consumes the continuation
    // owner and cleans the prepared temp on failure; that ownership contract is
    // covered separately in runner tests.
    std::fs::write(&prepared, b"expected-output").unwrap();
    let proof = commit_prepared_hdiff_entry(&plan, &entry, &prepared, false).unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"expected-output");
    assert_eq!(proof.source(), crate::ArtifactSource::HdiffPatch);
    assert!(!prepared.exists());
    assert!(payload.exists());
}

#[test]
fn prepared_hdiff_external_work_commit_copies_then_commits() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let work_dir = temp.path().join("work");
    let destination = install_root.join("Game_Data/StreamingAssets/VFS/output.bin");
    let payload_relative = PathBuf::from("patch/output.hdiff");
    let payload = stage_root.join(&payload_relative);
    let prepared = work_dir.join("prepared.tmp");
    let bytes = b"external-work-output";
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    std::fs::write(&payload, b"patch-payload").unwrap();
    std::fs::write(&prepared, bytes).unwrap();
    let entry = PlannedPatchEntry {
        name: "output.bin".to_string(),
        destination: destination.clone(),
        expected_md5: griffr_core::to_hex(&md5::Md5::digest(bytes)),
        expected_size: bytes.len() as u64,
        source: PlannedPatchSource::Hdiff {
            base: install_root.join("Game_Data/StreamingAssets/VFS/base.bin"),
            payload: payload_relative,
            base_md5: "11".repeat(16),
            base_size: 1,
        },
    };
    let mut plan = plan(
        &install_root,
        &stage_root,
        vec![entry.clone()],
        Vec::new(),
        Vec::new(),
    );
    plan.work_dir = Some(work_dir);

    let proof = commit_prepared_hdiff_entry(&plan, &entry, &prepared, true).unwrap();

    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    assert_eq!(proof.source(), crate::ArtifactSource::HdiffPatch);
    assert!(prepared.exists());
    assert!(payload.exists());
}

#[test]
fn dependency_order_uses_logical_path_for_external_assets() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let external = temp.path().join("external");
    let logical_base = install_root.join("Game_Data/StreamingAssets/VFS/intermediate.bin");
    let consumer = PlannedPatchEntry {
        name: "final.bin".to_string(),
        destination: external.join("final.bin"),
        expected_md5: "a".to_string(),
        expected_size: 1,
        source: PlannedPatchSource::Hdiff {
            base: logical_base,
            payload: PathBuf::from("vfs_files/vfs_patch/final.patch"),
            base_md5: "c".to_string(),
            base_size: 1,
        },
    };
    let writer = PlannedPatchEntry {
        name: "intermediate.bin".to_string(),
        destination: external.join("intermediate.bin"),
        expected_md5: "b".to_string(),
        expected_size: 1,
        source: PlannedPatchSource::Local {
            payload: PathBuf::from("vfs_files/files/intermediate.bin"),
        },
    };
    let mut plan = plan(
        &install_root,
        &stage_root,
        vec![writer, consumer],
        Vec::new(),
        Vec::new(),
    );
    plan.vfs_destination = external;

    let order = ordered_entries(&plan).unwrap();
    assert_eq!(order[0].name, "final.bin");
    assert_eq!(order[1].name, "intermediate.bin");
}

#[test]
fn corrupt_local_payload_does_not_replace_existing_destination() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    let destination = install_root.join("Game_Data/StreamingAssets/VFS/output.bin");
    let payload = stage_root.join("vfs_files/files/output.bin");
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    std::fs::write(&destination, b"old output").unwrap();
    std::fs::write(&payload, b"corrupt payload").unwrap();

    let entry = PlannedPatchEntry {
        name: "output.bin".to_string(),
        destination: destination.clone(),
        expected_md5: griffr_core::to_hex(&md5::Md5::digest(b"expected payload")),
        expected_size: 16,
        source: PlannedPatchSource::Local {
            payload: PathBuf::from("vfs_files/files/output.bin"),
        },
    };
    let plan = plan(
        &install_root,
        &stage_root,
        vec![entry.clone()],
        Vec::new(),
        Vec::new(),
    );

    let error =
        prepare_planned_entry(&plan, &entry, &VerifiedArtifactCache::default(), None).unwrap_err();

    assert!(error.to_string().contains("failed verification"));
    assert_eq!(std::fs::read(&destination).unwrap(), b"old output");
    assert!(payload.exists());
}

#[test]
fn missing_deferred_marker_blocks_final_commit() {
    let temp = tempdir().unwrap();
    let install_root = temp.path().join("install");
    let stage_root = temp.path().join("stage");
    std::fs::create_dir_all(&stage_root).unwrap();
    let plan = plan(
        &install_root,
        &stage_root,
        Vec::new(),
        Vec::new(),
        vec![PathBuf::from("config.ini")],
    );

    let error = commit_deferred_files(&plan).unwrap_err();

    assert!(error.to_string().contains("Missing deferred patch file"));
    assert!(!install_root.join("config.ini").exists());
}
