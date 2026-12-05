use std::path::Path;
#[cfg(feature = "hdiff-patch")]
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::{Error, Result};
use crate::{task_pool::types::PreparedHdiffPatchOutput, ArtifactProof};
use crate::{ArtifactExpectation, ArtifactSource};

use super::super::artifact::commit_observed_artifact;
use super::super::artifact::commit_verified_artifact;
use super::super::extract::copy_file_with_hash;
use super::super::reuse::make_temp_write_path;
fn stage_local_patch_output(dest_path: &Path) -> Result<PreparedHdiffPatchOutput> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(PreparedHdiffPatchOutput::create_local(
        make_temp_write_path(dest_path)?,
    )?)
}

#[cfg(feature = "hdiff-patch")]
pub(super) fn stage_hdiff_output(
    install_root: &Path,
    destination: &Path,
    work_dir: Option<&Path>,
) -> Result<PreparedHdiffPatchOutput> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let parent = work_dir.or_else(|| destination.parent()).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "HDiff output has no parent",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    let scope = hdiff_scope(install_root)?;
    let prefix = hdiff_directory_prefix(&scope);
    loop {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let directory = parent.join(format!("{prefix}{}-{counter}.tmp", std::process::id()));
        match PreparedHdiffPatchOutput::create_recoverable(directory, work_dir.is_some(), &scope) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => return Ok(result?),
        }
    }
}

#[cfg(feature = "hdiff-patch")]
fn hdiff_scope(install_root: &Path) -> Result<Vec<u8>> {
    let canonical = std::fs::canonicalize(install_root)?;
    let mut scope = b"griffr-hdiff-scratch-v1\0".to_vec();
    scope.extend_from_slice(canonical.as_os_str().as_encoded_bytes());
    Ok(scope)
}

#[cfg(feature = "hdiff-patch")]
fn hdiff_directory_prefix(scope: &[u8]) -> String {
    use md5::Digest;
    format!(
        ".griffr-hdiff-{}-",
        griffr_core::to_hex(&md5::Md5::digest(scope))
    )
}

#[cfg(feature = "hdiff-patch")]
pub(crate) fn reclaim_hdiff_outputs(plan: &crate::PatchPlan) -> Result<()> {
    use std::collections::BTreeSet;
    use std::io::ErrorKind;

    if plan.entries.is_empty() {
        return Ok(());
    }
    let scope = hdiff_scope(&plan.install_root)?;
    let prefix = hdiff_directory_prefix(&scope);
    let parents = plan
        .entries
        .iter()
        .filter_map(|entry| entry.destination.parent())
        .chain(plan.work_dir.as_deref())
        .collect::<BTreeSet<_>>();
    for parent in parents {
        let children = match std::fs::read_dir(parent) {
            Ok(children) => children,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for child in children {
            let child = child?;
            let name = child.file_name();
            let Some((pid, counter)) = name
                .to_str()
                .and_then(|name| name.strip_prefix(&prefix))
                .and_then(|name| name.strip_suffix(".tmp"))
                .and_then(|name| name.split_once('-'))
            else {
                continue;
            };
            if pid.parse::<u32>().is_err()
                || counter.parse::<usize>().is_err()
                || !child.file_type()?.is_dir()
            {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                if child.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    continue;
                }
            }
            PreparedHdiffPatchOutput::reclaim_orphan(&child.path(), &scope)?;
        }
    }
    Ok(())
}

pub(super) fn commit_local_patch_output(
    source: &Path,
    destination: &Path,
    expectation: &ArtifactExpectation,
    direct_write_root: Option<&Path>,
) -> Result<ArtifactProof> {
    if let Some(root) = direct_write_root {
        crate::task_pool::fs_ops::path_safety::check_direct_path(root, destination)?;
    }
    let temporary = stage_local_patch_output(destination)?;
    if std::fs::hard_link(source, temporary.path()).is_ok() {
        return commit_verified_artifact(
            temporary.path(),
            destination,
            expectation,
            ArtifactSource::LocalPatch,
        );
    }
    if let Some(root) = direct_write_root {
        drop(temporary);
        return copy_patch_output_direct(
            source,
            destination,
            expectation,
            ArtifactSource::LocalPatch,
            root,
        );
    }
    let copied = copy_file_with_hash(source, temporary.path(), expectation.expected_hash())?;
    commit_observed_artifact(
        temporary.path(),
        destination,
        expectation,
        ArtifactSource::LocalPatch,
        &copied,
    )
}

fn copy_patch_output_direct(
    source: &Path,
    destination: &Path,
    expectation: &ArtifactExpectation,
    artifact_source: ArtifactSource,
    root: &Path,
) -> Result<ArtifactProof> {
    crate::task_pool::fs_ops::path_safety::check_direct_path(root, destination)?;
    if crate::artifact::physical_path_key(source) == crate::artifact::physical_path_key(destination)
    {
        return super::super::artifact::verify_artifact(destination, expectation, artifact_source);
    }
    match std::fs::remove_file(destination) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let digest = copy_file_with_hash(source, destination, expectation.expected_hash())?;
    let result = commit_observed_artifact(
        destination,
        destination,
        expectation,
        artifact_source,
        &digest,
    );
    if result.is_err() {
        let _ = std::fs::remove_file(destination);
    }
    result
}

#[cfg(feature = "hdiff-patch")]
pub(super) fn commit_hdiff_patch_output(
    install_root: &Path,
    temp_path: &Path,
    dest_path: &Path,
    logical_path: &str,
    expected_md5: &str,
    expected_size: u64,
    copy_to_destination_temp: bool,
) -> Result<ArtifactProof> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| Error::IoAt {
            action: "create directory",
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let expectation = ArtifactExpectation::new(logical_path, expected_md5, Some(expected_size));
    if temp_path == dest_path {
        return super::super::artifact::verify_artifact(
            dest_path,
            &expectation,
            ArtifactSource::HdiffPatch,
        );
    }
    if copy_to_destination_temp {
        let local_temp = stage_hdiff_output(install_root, dest_path, None)?;
        let digest =
            copy_file_with_hash(temp_path, local_temp.path(), expectation.expected_hash())?;
        return commit_observed_artifact(
            local_temp.path(),
            dest_path,
            &expectation,
            ArtifactSource::HdiffPatch,
            &digest,
        );
    }
    commit_verified_artifact(
        temp_path,
        dest_path,
        &expectation,
        ArtifactSource::HdiffPatch,
    )
}

#[cfg(not(feature = "hdiff-patch"))]
pub(super) fn commit_hdiff_patch_output(
    _install_root: &Path,
    _temp_path: &Path,
    _dest_path: &Path,
    _logical_path: &str,
    _expected_md5: &str,
    _expected_size: u64,
    _copy_to_destination_temp: bool,
) -> Result<ArtifactProof> {
    Err(Error::Message {
        context: "Patch support unavailable: ",
        detail: "griffr-runtime was built without the `hdiff-patch` feature".to_string(),
    })
}

#[cfg(all(test, feature = "hdiff-patch"))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn direct_patch_copy_preserves_source_and_shared_old_inode() {
        use md5::Digest;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("patch");
        let destination = temp.path().join("target");
        let peer = temp.path().join("peer");
        std::fs::write(&source, b"new-data").unwrap();
        std::fs::write(&peer, b"old-data").unwrap();
        std::fs::hard_link(&peer, &destination).unwrap();
        let expectation = ArtifactExpectation::new(
            "target",
            &griffr_core::to_hex(&md5::Md5::digest(b"new-data")),
            Some(8),
        );
        let proof = copy_patch_output_direct(
            &source,
            &destination,
            &expectation,
            ArtifactSource::LocalPatch,
            temp.path(),
        )
        .unwrap();
        assert!(proof.is_current());
        assert_eq!(std::fs::read(&destination).unwrap(), b"new-data");
        assert_eq!(std::fs::read(&peer).unwrap(), b"old-data");
        let invalid = ArtifactExpectation::new("target", &"00".repeat(16), Some(8));
        assert!(copy_patch_output_direct(
            &source,
            &destination,
            &invalid,
            ArtifactSource::LocalPatch,
            temp.path()
        )
        .is_err());
        assert!(!destination.exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"new-data");
    }

    #[test]
    fn recovery_reclaims_only_its_unlocked_output_after_process_termination() {
        const CHILD: &str = "GRIFFR_HDIFF_ORPHAN_TEST_ROOT";
        const SIGNAL: &str = "hdiff.after_preparing_private_output";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let output =
                stage_hdiff_output(&root.join("install"), &root.join("work/target"), None).unwrap();
            std::fs::write(output.path(), b"abandoned output").unwrap();
            std::fs::write(root.join("abandoned-path"), output.path().to_str().unwrap()).unwrap();
            crate::test_checkpoint::hit(SIGNAL);
            unreachable!("fixture must terminate abruptly");
        }

        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("install");
        let other_install = temp.path().join("other-install");
        let work = temp.path().join("work");
        let destination = work.join("target");
        std::fs::create_dir(&install).unwrap();
        std::fs::create_dir(&other_install).unwrap();
        let live = stage_hdiff_output(&install, &destination, None).unwrap();
        let foreign = stage_hdiff_output(&other_install, &destination, None).unwrap();
        std::fs::write(live.path(), b"active").unwrap();
        std::fs::write(foreign.path(), b"other install").unwrap();
        let ready = temp.path().join("ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "task_pool::fs_ops::patch_manifest::apply::tests::recovery_reclaims_only_its_unlocked_output_after_process_termination",
            ])
            .env(CHILD, temp.path())
            .env("GRIFFR_TEST_CHECKPOINT", SIGNAL)
            .env("GRIFFR_TEST_CHECKPOINT_READY", &ready)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut checkpoint_reached = false;
        while Instant::now() < deadline {
            if ready.is_file() {
                checkpoint_reached = true;
                break;
            }
            if child.try_wait().unwrap().is_some() {
                panic!("fixture exited before its checkpoint");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            checkpoint_reached,
            "isolated fixture did not reach its checkpoint"
        );

        let abandoned =
            PathBuf::from(std::fs::read_to_string(temp.path().join("abandoned-path")).unwrap());
        assert!(abandoned.is_file());
        let scope = hdiff_scope(&install).unwrap();
        let foreign_dir = foreign.path().parent().unwrap().to_path_buf();
        let plan = crate::PatchPlan {
            schema_version: crate::PatchPlan::SCHEMA_VERSION,
            install_root: install,
            stage_root: temp.path().join("stage"),
            vfs_base_path: "VFS".into(),
            vfs_destination: work.clone(),
            work_dir: Some(work),
            entries: vec![crate::PlannedPatchEntry {
                name: "target".into(),
                destination,
                expected_md5: String::new(),
                expected_size: 0,
                source: crate::PlannedPatchSource::AlreadyPresent,
            }],
            delete_paths: Vec::new(),
            deferred_paths: Vec::new(),
        };
        reclaim_hdiff_outputs(&plan).unwrap();
        assert!(!abandoned.parent().unwrap().exists());
        assert_eq!(std::fs::read(live.path()).unwrap(), b"active");
        assert_eq!(std::fs::read(foreign.path()).unwrap(), b"other install");
        assert!(foreign_dir.exists());
        assert!(live
            .path()
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(&hdiff_directory_prefix(&scope)));
    }
}
