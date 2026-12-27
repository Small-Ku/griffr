use super::*;

#[test]
fn full_archive_commits_verified_entries_and_skips_owned_paths() {
    full_archive_commit_case(false);
}

#[test]
fn transaction_archive_writes_verified_payloads_directly() {
    full_archive_commit_case(true);
}

fn full_archive_commit_case(direct: bool) {
    let tmp = tempdir().unwrap();
    let source_dir = crate::griffr_archives_path(tmp.path());
    let install_dir = tmp.path().join("install");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&install_dir).unwrap();
    std::fs::write(install_dir.join("task-owned.bin"), b"owned by task").unwrap();

    let zip_path = tmp.path().join("full.zip");
    let zip_file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(zip_file);
    zip.start_file("archive.bin", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"archive output").unwrap();
    zip.start_file("task-owned.bin", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"must not be extracted").unwrap();
    zip.finish().unwrap();
    std::fs::copy(&zip_path, source_dir.join("full.zip.001")).unwrap();

    let expected = archive_expected_files(vec![
        griffr_hypergryph_api::GameFileEntry {
            path: "archive.bin".to_string(),
            md5: griffr_core::to_hex(&Md5::digest(b"archive output")),
            size: 14,
        },
        griffr_hypergryph_api::GameFileEntry {
            path: "task-owned.bin".to_string(),
            // Deliberately invalid. The archive branch must not read or verify
            // a path whose final writer is an independent file task.
            md5: "00000000000000000000000000000000".to_string(),
            size: 21,
        },
    ]);
    let tasks = vec![Task::OpenArchive {
        action: crate::task_pool::ArchiveAction::Extract,
        base_name: "full".to_string(),
        source: ArchiveSource::Local(vec![source_dir.join("full.zip.001")]),
        dest: install_dir.clone(),
        retention: ArchiveRetention::KeepFullVolumes,
        password: None,
        patch_options: crate::PatchApplyOptions::default(),
        expected_files: expected,
        excluded_commit_paths: std::sync::Arc::new(std::collections::BTreeSet::from([
            "task-owned.bin".to_string(),
        ])),
    }];

    let result = if direct {
        direct_install_marker(&install_dir);
        let peer = tmp.path().join("shared.bin");
        std::fs::write(&peer, b"old archive output").unwrap();
        std::fs::hard_link(&peer, install_dir.join("archive.bin")).unwrap();
        let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
        let result = runner
            .run_install_files(tasks, TaskProgress::disabled(), &install_dir)
            .unwrap();
        assert_eq!(std::fs::read(peer).unwrap(), b"old archive output");
        assert!(crate::read_install_change(&install_dir).unwrap().is_some());
        result
    } else {
        run_tasks(tasks, TaskPoolConfig::default()).unwrap()
    };

    assert!(result
        .outcomes
        .iter()
        .all(|outcome| !matches!(outcome, TaskOutcome::Failed { .. })));
    assert_eq!(
        std::fs::read(install_dir.join("archive.bin")).unwrap(),
        b"archive output"
    );
    assert_eq!(
        std::fs::read(install_dir.join("task-owned.bin")).unwrap(),
        b"owned by task"
    );
    assert!(result.outcomes.iter().any(|outcome| matches!(
        outcome,
        TaskOutcome::Changed { path } if path == "archive.bin"
    )));
    assert!(!result.outcomes.iter().any(|outcome| matches!(
        outcome,
        TaskOutcome::Changed { path } if path == "task-owned.bin"
    )));
}

#[test]
fn full_archive_applies_deferred_delete_after_payload_commits() {
    let tmp = tempdir().unwrap();
    let source_dir = crate::griffr_archives_path(tmp.path());
    let install_dir = tmp.path().join("install");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&install_dir).unwrap();
    std::fs::write(install_dir.join("obsolete.bin"), b"remove after success").unwrap();

    let zip_path = tmp.path().join("forward-delete.zip");
    let zip_file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(zip_file);
    zip.start_file("payload.bin", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"new payload").unwrap();
    zip.start_file("delete_files.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"obsolete.bin\n").unwrap();
    zip.finish().unwrap();
    std::fs::copy(&zip_path, source_dir.join("forward-delete.zip.001")).unwrap();

    let tasks = vec![Task::OpenArchive {
        action: crate::task_pool::ArchiveAction::Extract,
        base_name: "forward-delete".to_string(),
        source: ArchiveSource::Local(vec![source_dir.join("forward-delete.zip.001")]),
        dest: install_dir.clone(),
        retention: ArchiveRetention::Ephemeral,
        password: None,
        patch_options: crate::PatchApplyOptions::default(),
        expected_files: archive_expected_files(vec![griffr_hypergryph_api::GameFileEntry {
            path: "payload.bin".to_string(),
            md5: griffr_core::to_hex(&Md5::digest(b"new payload")),
            size: 11,
        }]),
        excluded_commit_paths: std::sync::Arc::new(std::collections::BTreeSet::new()),
    }];

    let result = run_tasks(tasks, TaskPoolConfig::default()).unwrap();

    assert!(result
        .outcomes
        .iter()
        .all(|outcome| !matches!(outcome, TaskOutcome::Failed { .. })));
    assert_eq!(
        std::fs::read(install_dir.join("payload.bin")).unwrap(),
        b"new payload"
    );
    assert!(!install_dir.join("obsolete.bin").exists());
    assert!(!install_dir.join("delete_files.txt").exists());
}

#[test]
fn full_archive_keeps_earlier_commits_when_a_later_entry_fails() {
    let tmp = tempdir().unwrap();
    let source_dir = crate::griffr_archives_path(tmp.path());
    let install_dir = tmp.path().join("install");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&install_dir).unwrap();
    std::fs::write(install_dir.join("first.bin"), b"old first").unwrap();
    std::fs::write(install_dir.join("second.bin"), b"old second").unwrap();
    std::fs::write(install_dir.join("obsolete.bin"), b"keep on failed run").unwrap();

    let zip_path = tmp.path().join("forward.zip");
    let zip_file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(zip_file);
    zip.start_file("first.bin", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"new first").unwrap();
    zip.start_file("second.bin", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"new second").unwrap();
    zip.start_file("delete_files.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"obsolete.bin\n").unwrap();
    zip.finish().unwrap();
    std::fs::copy(&zip_path, source_dir.join("forward.zip.001")).unwrap();

    let expected = archive_expected_files(vec![
        griffr_hypergryph_api::GameFileEntry {
            path: "first.bin".to_string(),
            md5: griffr_core::to_hex(&Md5::digest(b"new first")),
            size: 9,
        },
        griffr_hypergryph_api::GameFileEntry {
            path: "second.bin".to_string(),
            md5: "00000000000000000000000000000000".to_string(),
            size: 10,
        },
    ]);
    let tasks = vec![Task::OpenArchive {
        action: crate::task_pool::ArchiveAction::Extract,
        base_name: "forward".to_string(),
        source: ArchiveSource::Local(vec![source_dir.join("forward.zip.001")]),
        dest: install_dir.clone(),
        retention: ArchiveRetention::Ephemeral,
        password: None,
        patch_options: crate::PatchApplyOptions::default(),
        expected_files: expected,
        excluded_commit_paths: std::sync::Arc::new(std::collections::BTreeSet::new()),
    }];
    let config = TaskPoolConfig {
        extract_slots: 1,
        extract_shards: 1,
        ..Default::default()
    };

    let result = run_tasks(tasks, config).unwrap();

    assert!(result
        .outcomes
        .iter()
        .any(|outcome| matches!(outcome, TaskOutcome::Failed { .. })));
    assert_eq!(
        std::fs::read(install_dir.join("first.bin")).unwrap(),
        b"new first"
    );
    assert_eq!(
        std::fs::read(install_dir.join("second.bin")).unwrap(),
        b"old second"
    );
    assert_eq!(
        std::fs::read(install_dir.join("obsolete.bin")).unwrap(),
        b"keep on failed run"
    );
    assert!(!install_dir.join("delete_files.txt").exists());
}

#[test]
fn extract_task_spawns_vfs_patch_and_delete_manifest_follow_up_tasks() {
    extract_patch_and_delete_manifest(false);
}

#[test]
fn root_relative_patch_extracts_and_applies_archive() {
    extract_patch_and_delete_manifest(true);
}

fn extract_patch_and_delete_manifest(root_relative: bool) {
    let tmp = tempdir().unwrap();
    let source_dir = crate::griffr_archives_path(tmp.path());
    let install_dir = tmp.path().join("install");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(install_dir.join("Endfield_Data/Plugins/x86_64")).unwrap();
    std::fs::write(
        install_dir.join("Endfield_Data/Plugins/x86_64/libHAPI.dll"),
        b"obsolete",
    )
    .unwrap();

    let zip_path = tmp.path().join("bundle.zip");
    let zip_file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(zip_file);
    zip.start_file("payload.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"updated payload").unwrap();
    zip.start_file("patch.json", FileOptions::<()>::default())
        .unwrap();
    let asset_root = "Arknights_Data/StreamingAssets/AB/Windows";
    let (base, name) = if root_relative {
        ("", format!("{asset_root}/ui/direct.ab"))
    } else {
        (asset_root, "ui/direct.ab".into())
    };
    let local_path = format!("vfs_files/files/{name}");
    let manifest = serde_json::json!({
        "version": "75.0.0",
        "vfs_base_path": base,
        "files": [{
            "name": name,
            "md5": "75c4e133155014e946c3ef39652b0ba8",
            "size": 13,
            "local_path": local_path,
            "diffType": 0,
            "patch": []
        }]
    });
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file(local_path, FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"patched bytes").unwrap();
    zip.start_file("delete_files.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"Endfield_Data/Plugins/x86_64/libHAPI.dll\n")
        .unwrap();
    zip.finish().unwrap();

    let zip_bytes = std::fs::read(&zip_path).unwrap();
    std::fs::write(source_dir.join("bundle.zip.001"), &zip_bytes).unwrap();

    let tasks = vec![Task::OpenArchive {
        action: crate::task_pool::ArchiveAction::Extract,
        base_name: "bundle".to_string(),
        source: ArchiveSource::Local(vec![source_dir.join("bundle.zip.001")]),
        dest: install_dir.clone(),
        retention: ArchiveRetention::KeepFullVolumes,
        password: None,
        patch_options: crate::PatchApplyOptions::default(),
        expected_files: crate::task_pool::archive_expected_files(Vec::new()),
        excluded_commit_paths: std::sync::Arc::new(std::collections::BTreeSet::new()),
    }];

    let (progress_sender, progress_receiver) = crate::ProgressSender::channel();
    let progress = TaskProgress::new(progress_sender)
        .with_commit(crate::ProgressLane::ARCHIVE_COMMIT)
        .with_patch(crate::ProgressLane::ARCHIVE_PATCH)
        .with_delete(crate::ProgressLane::ARCHIVE_DELETE);
    let result = run_tasks_with_progress(tasks, TaskPoolConfig::default(), progress).unwrap();
    let mut progress_updates = Vec::new();
    while let Some(update) = progress_receiver.try_recv() {
        progress_updates.push(update);
    }

    assert!(
        result
            .outcomes
            .iter()
            .all(|event| !matches!(event, TaskOutcome::Failed { .. })),
        "extract + delete manifest task should finish without failures: {:?}",
        result.outcomes
    );
    assert!(progress_updates.iter().any(|update| matches!(
        update,
        crate::ProgressUpdate::Advanced {
            lane: crate::ProgressLane::ARCHIVE_COMMIT,
            finished,
            total: Some(total),
            ..
        } if finished == total && *total > 0
    )));
    assert!(progress_updates.iter().any(|update| matches!(
        update,
        crate::ProgressUpdate::Advanced {
            lane: crate::ProgressLane::ARCHIVE_PATCH,
            finished: 1,
            total: Some(1),
            ..
        }
    )));
    assert!(progress_updates.iter().any(|update| matches!(
        update,
        crate::ProgressUpdate::Advanced {
            lane: crate::ProgressLane::ARCHIVE_DELETE,
            finished: 1,
            total: Some(1),
            ..
        }
    )));
    assert_eq!(
        std::fs::read_to_string(install_dir.join("payload.txt")).unwrap(),
        "updated payload"
    );
    assert_eq!(
        std::fs::read(install_dir.join("Arknights_Data/StreamingAssets/AB/Windows/ui/direct.ab"))
            .unwrap(),
        b"patched bytes"
    );
    assert!(!install_dir
        .join("Endfield_Data/Plugins/x86_64/libHAPI.dll")
        .exists());
    assert!(!install_dir.join("delete_files.txt").exists());
    assert!(!install_dir.join("patch.json").exists());
    assert!(!install_dir.join("vfs_files").exists());
}

#[test]
fn patch_archive_extracts_only_selected_payloads_and_direct_entries() {
    let tmp = tempdir().unwrap();
    let source_dir = crate::griffr_archives_path(tmp.path());
    let install_dir = tmp.path().join("install");
    let existing_vfs = install_dir.join("Arknights_Data/StreamingAssets/AB/Windows/ui/already.ab");
    std::fs::create_dir_all(existing_vfs.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(&existing_vfs, b"already correct").unwrap();
    std::fs::write(install_dir.join("task-owned.bin"), b"owned by task").unwrap();

    let zip_path = tmp.path().join("selected-patch.zip");
    let zip_file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(zip_file);
    zip.start_file("payload.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"updated payload").unwrap();
    zip.start_file("task-owned.bin", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"must stay excluded").unwrap();
    zip.start_file("patch.json", FileOptions::<()>::default())
        .unwrap();
    let existing_md5 = griffr_core::to_hex(&Md5::digest(b"already correct"));
    zip.write_all(
        format!(
            r#"{{
  "version": "75.0.0",
  "vfs_base_path": "Arknights_Data/StreamingAssets/AB/Windows",
  "files": [
    {{
      "name": "ui/already.ab",
      "md5": "{existing_md5}",
      "size": 15,
      "local_path": "files/ui/already.ab",
      "diffType": 0,
      "patch": []
    }}
  ]
}}"#
        )
        .as_bytes(),
    )
    .unwrap();
    let unused_payload = b"unused corrupt candidate";
    zip.start_file(
        "vfs_files/files/ui/already.ab",
        FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(unused_payload).unwrap();
    zip.finish().unwrap();

    let mut zip_bytes = std::fs::read(&zip_path).unwrap();
    let payload_offset = zip_bytes
        .windows(unused_payload.len())
        .position(|window| window == unused_payload)
        .expect("stored payload bytes should be present in ZIP");
    zip_bytes[payload_offset] ^= 0xff;
    std::fs::write(source_dir.join("selected-patch.zip.001"), zip_bytes).unwrap();

    let tasks = vec![Task::OpenArchive {
        action: crate::task_pool::ArchiveAction::Extract,
        base_name: "selected-patch".to_string(),
        source: ArchiveSource::Local(vec![source_dir.join("selected-patch.zip.001")]),
        dest: install_dir.clone(),
        retention: ArchiveRetention::Ephemeral,
        password: None,
        patch_options: crate::PatchApplyOptions::default(),
        expected_files: archive_expected_files(vec![griffr_hypergryph_api::GameFileEntry {
            path: "payload.txt".to_string(),
            md5: griffr_core::to_hex(&Md5::digest(b"updated payload")),
            size: 15,
        }]),
        excluded_commit_paths: std::sync::Arc::new(std::collections::BTreeSet::from([
            "task-owned.bin".to_string(),
        ])),
    }];

    let result = run_tasks(tasks, TaskPoolConfig::default()).unwrap();

    assert!(
        result
            .outcomes
            .iter()
            .all(|outcome| !matches!(outcome, TaskOutcome::Failed { .. })),
        "unused corrupt payload must not enter extraction: {:?}",
        result.outcomes
    );
    assert_eq!(
        std::fs::read_to_string(install_dir.join("payload.txt")).unwrap(),
        "updated payload"
    );
    assert_eq!(std::fs::read(&existing_vfs).unwrap(), b"already correct");
    assert_eq!(
        std::fs::read(install_dir.join("task-owned.bin")).unwrap(),
        b"owned by task"
    );
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn source_directed_hdiff_archive_applies_and_finishes_marker() {
    source_directed_hdiff_archive_case(false, false, false, false);
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn unsupported_hdiff_archive_preserves_install_before_direct_commit() {
    source_directed_hdiff_archive_case(true, false, false, false);
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn patch_archive_preserves_launcher_metadata_owned_by_transaction() {
    source_directed_hdiff_archive_case(false, true, false, false);
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn root_relative_hdiff_archive_preserves_transaction_metadata() {
    source_directed_hdiff_archive_case(false, true, true, false);
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn transaction_archive_hdiff_writes_independent_output() {
    source_directed_hdiff_archive_case(false, true, true, true);
}

#[cfg(feature = "hdiff-patch")]
fn source_directed_hdiff_archive_case(
    unsupported: bool,
    protect_metadata: bool,
    root_relative: bool,
    direct: bool,
) {
    let temp = tempdir().unwrap();
    let install = temp.path().join("install");
    let vfs = install.join("VFS");
    std::fs::create_dir_all(&vfs).unwrap();
    let base = (0..8192)
        .map(|i| ((i * 47 + 13) % 256) as u8)
        .collect::<Vec<_>>();
    let mut expected = base.clone();
    expected.extend((0..901).map(|i| ((i * 13 + 3) % 256) as u8));
    std::fs::write(vfs.join("base.bin"), &base).unwrap();
    std::fs::write(install.join("config.ini"), b"version=1").unwrap();

    std::fs::write(install.join("game_files"), b"old manifest").unwrap();
    std::fs::write(install.join("package_files"), b"old packages").unwrap();
    let archive = temp.path().join("patch.zip");
    let diff: &[u8] = if unsupported {
        b"HDIFF13&\0"
    } else {
        include_bytes!("../../patch_apply/hdiff_sf20_reference_tail.patch")
    };
    std::fs::write(install.join("ordinary.bin"), b"old ordinary").unwrap();
    std::fs::write(install.join("obsolete.bin"), b"old obsolete").unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    let controls = serde_json::json!({
        "version": "2", "vfs_base_path": if root_relative { "" } else { "VFS" }, "files": [{
            "name": if root_relative { "VFS/output.bin" } else { "output.bin" }, "md5": griffr_core::to_hex(&Md5::digest(&expected)),
            "size": expected.len(), "diffType": 1, "patch": [{
                "base_file": if root_relative { "VFS/base.bin" } else { "base.bin" }, "base_md5": griffr_core::to_hex(&Md5::digest(&base)),
                "base_size": base.len(), "patch": "output.patch", "patch_size": diff.len()
            }]
        }]
    });
    for (name, bytes) in [
        ("patch.json", serde_json::to_vec(&controls).unwrap()),
        ("vfs_files/vfs_patch/output.patch", diff.to_vec()),
        (
            "delete_files.txt",
            if protect_metadata {
                b"VFS/base.bin\nobsolete.bin\nconfig.ini\ngame_files\npackage_files\n".to_vec()
            } else {
                b"VFS/base.bin\nobsolete.bin\n".to_vec()
            },
        ),
        ("ordinary.bin", b"new ordinary".to_vec()),
        ("config.ini", b"version=2".to_vec()),
        ("game_files", b"new manifest".to_vec()),
        ("package_files", b"new packages".to_vec()),
    ] {
        zip.start_file(name, FileOptions::<()>::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap();
    let tasks = vec![Task::OpenArchive {
        action: crate::task_pool::ArchiveAction::Extract,
        base_name: "source-directed-patch".to_string(),
        source: ArchiveSource::Local(vec![archive]),
        dest: install.clone(),
        retention: ArchiveRetention::Ephemeral,
        password: None,
        patch_options: crate::PatchApplyOptions::default(),
        expected_files: archive_expected_files(Vec::new()),
        excluded_commit_paths: if protect_metadata {
            std::sync::Arc::new(
                ["config.ini", "game_files", "package_files"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            )
        } else {
            Default::default()
        },
    }];
    let result = if direct {
        direct_install_marker(&install);
        let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
        runner
            .run_install_files(tasks, TaskProgress::disabled(), &install)
            .unwrap()
    } else {
        run_tasks(tasks, TaskPoolConfig::default()).unwrap()
    };
    if unsupported {
        assert!(
            result.metrics.graph.failed_nodes > 0,
            "{:?}",
            result.outcomes
        );
        assert!(format!("{:?}", result.outcomes).contains("unsupported HDiff format"));
        assert_eq!(
            std::fs::read(install.join("ordinary.bin")).unwrap(),
            b"old ordinary"
        );
        assert_eq!(
            std::fs::read(install.join("obsolete.bin")).unwrap(),
            b"old obsolete"
        );
        assert_eq!(
            std::fs::read(install.join("config.ini")).unwrap(),
            b"version=1"
        );
        assert_eq!(std::fs::read(vfs.join("base.bin")).unwrap(), base);
        assert!(!vfs.join("output.bin").exists());
        return;
    }
    assert_eq!(
        result.metrics.graph.failed_nodes, 0,
        "{:?}",
        result.outcomes
    );
    assert_eq!(std::fs::read(vfs.join("output.bin")).unwrap(), expected);
    assert_eq!(
        std::fs::read(install.join("config.ini")).unwrap(),
        if protect_metadata {
            b"version=1"
        } else {
            b"version=2"
        }
    );
    assert_eq!(
        std::fs::read(install.join("game_files")).unwrap(),
        if protect_metadata {
            b"old manifest"
        } else {
            b"new manifest"
        }
    );
    assert_eq!(
        std::fs::read(install.join("package_files")).unwrap(),
        if protect_metadata {
            b"old packages"
        } else {
            b"new packages"
        }
    );
    assert!(!vfs.join("base.bin").exists());
    assert!(!crate::griffr_patch_path(&install).exists());
}

#[test]
fn failed_patch_apply_preserves_staging_for_siblings_and_recovery() {
    let temp = tempdir().unwrap();
    let install = temp.path().join("install");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join("config.ini"), b"version=1").unwrap();
    let archive = temp.path().join("patch.zip");
    let manifest = serde_json::json!({
        "version": "2", "vfs_base_path": "VFS", "files": [
            {"name": "bad.bin", "md5": griffr_core::to_hex(&Md5::digest(b"new")), "size": 3, "local_path": "files/bad.bin"},
            {"name": "good.bin", "md5": griffr_core::to_hex(&Md5::digest(b"good")), "size": 4, "local_path": "files/good.bin"}
        ]
    });
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for (name, bytes) in [
        ("patch.json", serde_json::to_vec(&manifest).unwrap()),
        ("vfs_files/files/bad.bin", b"bad".to_vec()),
        ("vfs_files/files/good.bin", b"good".to_vec()),
        ("config.ini", b"version=2".to_vec()),
    ] {
        zip.start_file(name, FileOptions::<()>::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap();
    let result = run_tasks(
        vec![Task::OpenArchive {
            action: crate::task_pool::ArchiveAction::Extract,
            base_name: "failed-apply".into(),
            source: ArchiveSource::Local(vec![archive]),
            dest: install.clone(),
            retention: ArchiveRetention::KeepFullVolumes,
            password: None,
            patch_options: crate::PatchApplyOptions::default(),
            expected_files: archive_expected_files(Vec::new()),
            excluded_commit_paths: Default::default(),
        }],
        TaskPoolConfig::default(),
    )
    .unwrap();
    assert!(result.metrics.graph.failed_nodes > 0);
    let plan = crate::patch_apply::read_patch_plan(&install).unwrap();
    assert_eq!(
        std::fs::read(plan.stage_root.join("vfs_files/files/bad.bin")).unwrap(),
        b"bad"
    );
    assert_eq!(
        std::fs::read(plan.stage_root.join("vfs_files/files/good.bin")).unwrap(),
        b"good"
    );
    assert_eq!(
        std::fs::read(install.join("VFS/good.bin")).unwrap(),
        b"good"
    );
    assert_eq!(
        std::fs::read(install.join("config.ini")).unwrap(),
        b"version=1"
    );
    assert_eq!(
        crate::get_patch_recovery_state(&install, None).unwrap(),
        crate::PatchRecoveryState::ExtractedReady
    );

    // Repair the deliberately bad fixture payload. Recovery must consume the
    // existing staged plan without reopening the archive or losing the sibling.
    std::fs::write(plan.stage_root.join("vfs_files/files/bad.bin"), b"new").unwrap();
    let recovered = run_tasks(
        vec![Task::ApplyExtractedVfsPatchManifest {
            install_root: install.clone(),
        }],
        TaskPoolConfig::default(),
    )
    .unwrap();
    assert_eq!(
        recovered.metrics.graph.failed_nodes, 0,
        "{:?}",
        recovered.outcomes
    );
    assert_eq!(recovered.metrics.graph.cancelled_nodes, 0);
    assert_eq!(std::fs::read(install.join("VFS/bad.bin")).unwrap(), b"new");
    assert_eq!(
        std::fs::read(install.join("VFS/good.bin")).unwrap(),
        b"good"
    );
    assert_eq!(
        std::fs::read(install.join("config.ini")).unwrap(),
        b"version=2"
    );
    assert!(!plan.stage_root.exists());
    assert!(!crate::griffr_patch_path(&install).exists());
}

#[cfg(feature = "hdiff-patch")]
#[test]
fn unavailable_hdiff_is_delegated_only_to_authoritative_closure() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("patch.zip");
    let base = (0..8192)
        .map(|i| ((i * 47 + 13) % 256) as u8)
        .collect::<Vec<_>>();
    let mut expected = base.clone();
    expected.extend((0..901).map(|i| ((i * 13 + 3) % 256) as u8));
    let fallback = b"target from independent provider";
    let diff = include_bytes!("../../patch_apply/hdiff_sf20_reference_tail.patch");
    let controls = serde_json::json!({
        "version": "2", "vfs_base_path": "VFS", "files": [
            {
                "name": "output.bin", "md5": griffr_core::to_hex(&Md5::digest(&expected)),
                "size": expected.len(), "diffType": 1, "patch": [{
                    "base_file": "base.bin", "base_md5": griffr_core::to_hex(&Md5::digest(&base)),
                    "base_size": base.len(), "patch": "output.patch", "patch_size": diff.len()
                }]
            }, {
                "name": "fallback.bin", "md5": griffr_core::to_hex(&Md5::digest(fallback)),
                "size": fallback.len(), "diffType": 1, "patch": [{
                    "base_file": "missing.bin", "base_md5": griffr_core::to_hex(&Md5::digest(b"old")),
                    "base_size": 3, "patch": "missing.patch", "patch_size": diff.len()
                }]
            }
        ]
    });
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for (name, bytes) in [
        ("patch.json", serde_json::to_vec(&controls).unwrap()),
        ("vfs_files/vfs_patch/output.patch", diff.to_vec()),
        ("vfs_files/vfs_patch/missing.patch", diff.to_vec()),
        ("config.ini", b"version=2".to_vec()),
    ] {
        zip.start_file(name, FileOptions::<()>::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap();

    for (case, delegated) in [("strict", false), ("covered", true), ("wrong-path", false)] {
        let root = temp.path().join(case);
        std::fs::create_dir_all(root.join("VFS")).unwrap();
        std::fs::write(root.join("VFS/base.bin"), &base).unwrap();
        std::fs::write(root.join("config.ini"), b"version=1").unwrap();
        let mut opts = crate::PatchApplyOptions::default();
        if delegated {
            opts.closure_paths.insert("vfs/fallback.bin".into());
        } else if case == "wrong-path" {
            opts.closure_paths.insert("other/fallback.bin".into());
        }
        let result = run_tasks(
            vec![Task::OpenArchive {
                action: crate::task_pool::ArchiveAction::Extract,
                base_name: case.into(),
                source: ArchiveSource::Local(vec![archive.clone()]),
                dest: root.clone(),
                retention: ArchiveRetention::KeepFullVolumes,
                password: None,
                patch_options: opts,
                expected_files: archive_expected_files(Vec::new()),
                excluded_commit_paths: std::sync::Arc::new(
                    ["config.ini".to_string()].into_iter().collect(),
                ),
            }],
            TaskPoolConfig::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(root.join("config.ini")).unwrap(),
            b"version=1"
        );
        if !delegated {
            assert!(
                result.metrics.graph.failed_nodes > 0,
                "{:?}",
                result.outcomes
            );
            assert!(!root.join("VFS/output.bin").exists());
            continue;
        }
        assert_eq!(
            result.metrics.graph.failed_nodes, 0,
            "{:?}",
            result.outcomes
        );
        assert_eq!(result.metrics.graph.cancelled_nodes, 0);
        assert_eq!(
            std::fs::read(root.join("VFS/output.bin")).unwrap(),
            expected
        );
        assert!(!root.join("VFS/fallback.bin").exists());
        let report = result
            .outcomes
            .iter()
            .find_map(|event| match event {
                TaskOutcome::ArchiveCheck { report, .. } => Some(report),
                _ => None,
            })
            .unwrap();
        assert_eq!(report.patch_entries, 1);
        assert_eq!(report.delegated_entries, ["vfs/fallback.bin"]);
        assert_eq!(report.planned_extract_bytes, diff.len() as u64);
        // The outer closure materializes precisely the omitted target and
        // verifies it before launcher metadata can be committed.
        let source = temp.path().join("verified-target.bin");
        std::fs::write(&source, fallback).unwrap();
        let closed = run_tasks(
            vec![Task::ensure_file(FileEnsureTask {
                dest: root.join("VFS/fallback.bin"),
                logical_path: "VFS/fallback.bin".into(),
                expected_hash: crate::ContentHash::from(griffr_core::to_hex(&Md5::digest(
                    fallback,
                ))),
                expected_size: fallback.len() as u64,
                source_candidates: vec![source],
                download_url: None,
                allow_copy_fallback: true,
                copy_only: true,
                prefer_reuse: false,
                retry_count: 0,
                transfer_class: TransferClass::Vfs,
                archive_repair: None,
            })],
            TaskPoolConfig::default(),
        )
        .unwrap();
        assert_eq!(
            closed.metrics.graph.failed_nodes, 0,
            "{:?}",
            closed.outcomes
        );
        assert_eq!(
            std::fs::read(root.join("VFS/fallback.bin")).unwrap(),
            fallback
        );
    }
}
