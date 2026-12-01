mod apply;
mod apply_steps;

#[cfg(feature = "hdiff-patch")]
pub(crate) use apply::reclaim_hdiff_outputs;

pub(crate) use apply_steps::{
    apply_patch_deletes, clean_patch_apply, commit_deferred_patch_files, commit_hdiff_patch_entry,
    prepare_patch_apply, prepare_patch_entry, release_patch_base, PatchEntryPreparation,
};

#[cfg(test)]
mod tests {
    use crate::task_pool::{run_tasks, Task, TaskPoolConfig, TaskPoolResult};
    use std::path::Path;

    fn apply(install_root: &Path) -> TaskPoolResult {
        run_tasks(
            vec![Task::ApplyExtractedVfsPatchManifest {
                install_root: install_root.to_path_buf(),
            }],
            TaskPoolConfig::default(),
        )
        .unwrap()
    }
    #[cfg(feature = "hdiff-patch")]
    use crate::PATCH_DIFF_STAGE_DIR;
    use crate::{PATCH_MANIFEST_NAME, PATCH_STAGE_DIR};

    #[cfg(feature = "hdiff-patch")]
    #[test]
    fn extracted_patch_manifest_decodes_hdiff_with_compio() {
        extracted_hdiff_contract_case(false);
    }

    #[cfg(feature = "hdiff-patch")]
    #[test]
    fn unsupported_hdiff_extracted_manifest_preserves_pending_outputs() {
        extracted_hdiff_contract_case(true);
    }

    #[cfg(feature = "hdiff-patch")]
    fn extracted_hdiff_contract_case(unsupported: bool) {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let vfs_root = install_root.join("VFS");
        let base = vfs_root.join("base.bin");
        let stage_patch = install_root
            .join(PATCH_STAGE_DIR)
            .join(PATCH_DIFF_STAGE_DIR)
            .join("output.hdiff");
        std::fs::create_dir_all(base.parent().unwrap()).unwrap();
        std::fs::create_dir_all(stage_patch.parent().unwrap()).unwrap();
        let old = (0..8192)
            .map(|i| ((i * 47 + 13) % 256) as u8)
            .collect::<Vec<_>>();
        let mut expected = old.clone();
        expected.extend((0..901).map(|i| ((i * 13 + 3) % 256) as u8));
        use md5::Digest;
        let md5_hex = |bytes: &[u8]| {
            md5::Md5::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let old_md5 = md5_hex(&old);
        let expected_md5 = md5_hex(&expected);
        std::fs::write(&base, &old).unwrap();
        std::fs::write(
            &stage_patch,
            if unsupported {
                &b"HDIFFW26&\0"[..]
            } else {
                &include_bytes!("../../../patch_apply/hdiff_sf20_reference_tail.patch")[..]
            },
        )
        .unwrap();
        let mut manifest = griffr_hypergryph_api::ResourcePatch {
            version: "test".to_string(),
            vfs_base_path: "VFS".to_string(),
            files: vec![griffr_hypergryph_api::ResourcePatchEntry {
                name: "output.bin".to_string(),
                md5: expected_md5,
                size: expected.len() as u64,
                local_path: None,
                diff_type: 1,
                patch: vec![griffr_hypergryph_api::ResourcePatchDiff {
                    base_file: "base.bin".to_string(),
                    base_file_path: None,
                    base_md5: old_md5,
                    base_size: old.len() as u64,
                    patch: format!("{PATCH_DIFF_STAGE_DIR}/output.hdiff"),
                    patch_path: None,
                    patch_size: std::fs::metadata(&stage_patch).unwrap().len(),
                }],
            }],
        };
        let mut second = manifest.files[0].clone();
        second.name = "second.bin".to_string();
        manifest.files.push(second);
        let local_payload = install_root
            .join(PATCH_STAGE_DIR)
            .join("files/replacement.bin");
        std::fs::create_dir_all(local_payload.parent().unwrap()).unwrap();
        std::fs::write(&local_payload, b"replacement base").unwrap();
        for name in ["base.bin", "local-copy.bin"] {
            manifest.files.insert(
                0,
                griffr_hypergryph_api::ResourcePatchEntry {
                    name: name.to_string(),
                    md5: md5_hex(b"replacement base"),
                    size: 16,
                    local_path: Some("files/replacement.bin".to_string()),
                    diff_type: 0,
                    patch: Vec::new(),
                },
            );
        }
        std::fs::write(
            install_root.join(PATCH_MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let result = apply(&install_root);
        if unsupported {
            assert!(result.metrics.graph.failed_nodes > 0, "{result:?}");
            assert!(format!("{:?}", result.outcomes).contains("unsupported HDiff format"));
            assert_eq!(std::fs::read(&base).unwrap(), old);
            assert!(!vfs_root.join("output.bin").exists());
            assert!(!vfs_root.join("local-copy.bin").exists());
            assert!(stage_patch.exists());
            assert!(install_root.join(PATCH_MANIFEST_NAME).exists());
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

        assert_eq!(proofs.len(), 4);
        assert_eq!(
            std::fs::read(vfs_root.join("output.bin")).unwrap(),
            expected
        );
        assert_eq!(
            std::fs::read(vfs_root.join("second.bin")).unwrap(),
            expected
        );
        assert_eq!(std::fs::read(base).unwrap(), b"replacement base");
        assert_eq!(
            std::fs::read(vfs_root.join("local-copy.bin")).unwrap(),
            b"replacement base"
        );
        assert!(!install_root.join(PATCH_MANIFEST_NAME).exists());
        assert!(!install_root.join(PATCH_STAGE_DIR).exists());
    }

    #[test]
    fn corrupt_local_payload_does_not_replace_existing_vfs_file() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let destination =
            install_root.join("Arknights_Data/StreamingAssets/AB/Windows/ui/direct.ab");
        let staged_file = install_root
            .join(PATCH_STAGE_DIR)
            .join("files")
            .join("ui")
            .join("direct.ab");
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::create_dir_all(staged_file.parent().unwrap()).unwrap();
        std::fs::write(&destination, b"old usable bytes").unwrap();
        std::fs::write(&staged_file, b"corrupt bytes").unwrap();
        std::fs::write(
            install_root.join(PATCH_MANIFEST_NAME),
            r#"{
  "version": "75.0.0",
  "vfs_base_path": "Arknights_Data/StreamingAssets/AB/Windows",
  "files": [
    {
      "name": "ui/direct.ab",
      "md5": "75c4e133155014e946c3ef39652b0ba8",
      "size": 13,
      "local_path": "files/ui/direct.ab",
      "diffType": 0,
      "patch": []
    }
  ]
}"#,
        )
        .unwrap();

        let result = apply(&install_root);
        assert!(result.outcomes.iter().any(|outcome| matches!(
            outcome, crate::task_pool::TaskOutcome::Failed { reason, .. }
                if reason.contains("failed verification")
        )));
        assert_eq!(std::fs::read(destination).unwrap(), b"old usable bytes");
        assert!(staged_file.exists());
    }

    #[test]
    fn apply_extracted_vfs_patch_manifest_moves_local_files_and_cleans_staging() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let staged_file = install_root
            .join(PATCH_STAGE_DIR)
            .join("files")
            .join("ui")
            .join("direct.ab");
        std::fs::create_dir_all(staged_file.parent().unwrap()).unwrap();
        std::fs::write(&staged_file, b"patched bytes").unwrap();
        std::fs::write(
            install_root.join(PATCH_MANIFEST_NAME),
            r#"{
  "version": "75.0.0",
  "vfs_base_path": "Arknights_Data/StreamingAssets/AB/Windows",
  "files": [
    {
      "name": "ui/direct.ab",
      "md5": "75c4e133155014e946c3ef39652b0ba8",
      "size": 13,
      "local_path": "files/ui/direct.ab",
      "diffType": 0,
      "patch": []
    }
  ]
}"#,
        )
        .unwrap();

        let result = apply(&install_root);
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
            "Arknights_Data/StreamingAssets/AB/Windows/ui/direct.ab"
        );
        assert_eq!(proofs[0].source(), crate::ArtifactSource::LocalPatch);
        assert_eq!(
            std::fs::read(
                install_root.join("Arknights_Data/StreamingAssets/AB/Windows/ui/direct.ab")
            )
            .unwrap(),
            b"patched bytes"
        );
        assert!(!install_root.join(PATCH_MANIFEST_NAME).exists());
        assert!(!install_root.join(PATCH_STAGE_DIR).exists());
    }
}
